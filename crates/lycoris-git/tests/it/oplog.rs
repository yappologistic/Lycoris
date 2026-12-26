//! The operation log: for every kind, capture → operation → finish → undo restores the exact
//! prior refs, `HEAD`, index, files, stash list and branch settings, and redo (the undo of
//! the undo entry) restores the state after the operation. Plus refusals, keep-alive refs
//! and the record encoding.

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use bstr::BString;
use lycoris_git::{
    CaptureScope, CarryChanges, CheckoutTarget, CommitRequest, Discard, Head, IndexEntry, NewTag,
    Oid, OpKind, OpRecord, OperationId, OplogDecodeError, PatchTarget, PathSnapshot, PathState,
    RefMove, Repository, ResetMode, Snapshot, StashEntry, UndoBlocked, WorktreeState,
};
use lycoris_testkit::TestRepo;
use proptest::prelude::*;

use crate::support::open;

/// Everything undo promises to restore, read through git and the file system.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct State {
    head: String,
    refs: String,
    pub(crate) index: String,
    pub(crate) files: BTreeMap<String, (bool, Vec<u8>)>,
    stashes: String,
    branch_config: String,
}

fn stdout(repo: &TestRepo, args: &[&str]) -> String {
    String::from_utf8_lossy(&repo.git_output(args).stdout).into_owned()
}

pub(crate) fn state(repo: &TestRepo) -> State {
    let symbolic = stdout(repo, &["symbolic-ref", "-q", "HEAD"]);
    let head = if symbolic.is_empty() {
        stdout(repo, &["rev-parse", "HEAD"])
    } else {
        symbolic
    };
    let refs = stdout(repo, &["for-each-ref", "--format=%(refname) %(objectname)"])
        .lines()
        .filter(|line| !line.starts_with("refs/lycoris/") && !line.starts_with("refs/stash "))
        .flat_map(|line| [line, "\n"])
        .collect();
    let mut files = BTreeMap::new();
    walk(repo.path(), repo.path(), &mut files);
    State {
        head,
        refs,
        index: stdout(repo, &["ls-files", "-s"]),
        files,
        stashes: stdout(repo, &["stash", "list", "--format=%H %gs"]),
        branch_config: stdout(repo, &["config", "--local", "--get-regexp", "^branch\\."]),
    }
}

/// Every file below `dir` except `.git`: (executable, content or symlink target).
fn walk(root: &Path, dir: &Path, files: &mut BTreeMap<String, (bool, Vec<u8>)>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let relative = path
            .strip_prefix(root)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        if relative == ".git" {
            continue;
        }
        let metadata = std::fs::symlink_metadata(&path).unwrap();
        if metadata.is_symlink() {
            let target = std::fs::read_link(&path).unwrap();
            files.insert(
                format!("{relative} -> link"),
                (false, target.into_os_string().into_encoded_bytes()),
            );
        } else if metadata.is_dir() {
            walk(root, &path, files);
        } else {
            let executable = metadata.permissions().mode() & 0o100 != 0;
            files.insert(relative, (executable, std::fs::read(&path).unwrap()));
        }
    }
}

/// Captures, runs `operation`, finishes, then undoes (recorded as an undo entry) and redoes,
/// checking the state at each step. Records travel through their byte encoding, as they do
/// through the database.
pub(crate) fn round_trip(
    repo: &TestRepo,
    kind: OpKind,
    scope: &CaptureScope,
    operation: impl FnOnce(&Repository),
) {
    let engine = open(repo);
    let before = state(repo);
    let record = engine.capture(kind, scope).unwrap();
    let mut record = OpRecord::decode(&record.encode()).unwrap();
    operation(&engine);
    engine.finish_capture(&mut record).unwrap();
    let record = OpRecord::decode(&record.encode()).unwrap();
    let after = state(repo);
    assert_ne!(before, after, "{kind:?}: the operation changed nothing");

    let mut undo = engine
        .capture(OpKind::Undo, &CaptureScope::undo_of(&record))
        .unwrap();
    let plan = engine
        .plan_undo(&record)
        .unwrap_or_else(|blocked| panic!("{kind:?}: undo refused: {blocked:?}"));
    assert_eq!(plan.kind(), kind);
    engine.run_undo(&plan).unwrap();
    engine.finish_capture(&mut undo).unwrap();
    assert_eq!(
        state(repo),
        before,
        "{kind:?}: undo restores the state before"
    );

    let undo = OpRecord::decode(&undo.encode()).unwrap();
    assert_eq!(undo.recipe_kind(), kind);
    let redo = engine
        .plan_undo(&undo)
        .unwrap_or_else(|blocked| panic!("{kind:?}: redo refused: {blocked:?}"));
    engine.run_undo(&redo).unwrap();
    assert_eq!(
        state(repo),
        after,
        "{kind:?}: redo restores the state after"
    );
}

fn oid(repo: &TestRepo, rev: &str) -> Oid {
    repo.rev_parse(rev).parse().unwrap()
}

fn paths(list: &[&str]) -> Vec<BString> {
    list.iter().map(|path| BString::from(*path)).collect()
}

/// A repository with every kind of local change: staged, unstaged, both, untracked, deleted,
/// an executable bit, a symlink, and a file in a new directory.
const DIRTY: &str = "
    write staged.txt base
    write both.txt one\\ntwo
    write unstaged.txt base
    write deleted.txt doomed
    write script.sh echo hi
    commit base
    write staged.txt staged change
    add staged.txt
    write both.txt one\\nTWO
    add both.txt
    write both.txt one\\nTWO\\nthree
    write unstaged.txt unstaged change
    rm deleted.txt
    chmod +x script.sh
    symlink staged.txt link
    write dir/new.txt untracked in a new directory
    write untracked.txt untracked
";

#[test]
fn commit_undo_returns_the_changes_to_the_index() {
    let repo = TestRepo::script(
        "write a.txt one\ncommit first\nwrite a.txt two\nadd a.txt\nwrite b.txt untracked",
    );
    round_trip(&repo, OpKind::Commit, &CaptureScope::new(), |engine| {
        engine
            .create_commit(&CommitRequest {
                message: "second".to_owned(),
                ..CommitRequest::default()
            })
            .unwrap();
    });
}

#[test]
fn undoing_the_first_commit_leaves_the_branch_unborn_with_files_staged() {
    let repo = TestRepo::script("write a.txt one\nadd a.txt");
    round_trip(&repo, OpKind::Commit, &CaptureScope::new(), |engine| {
        engine
            .create_commit(&CommitRequest {
                message: "initial".to_owned(),
                ..CommitRequest::default()
            })
            .unwrap();
    });
    open(&repo).head().unwrap();
}

/// The files come back as the `.gitattributes` that comes back with them says, in whatever
/// order they were chosen.
#[test]
fn undoing_a_discard_applies_the_attributes_it_brings_back() {
    let repo = TestRepo::script("write .gitattributes #\nwrite a.txt one\ncommit first");
    repo.write(".gitattributes", "*.txt text eol=crlf\n");
    // `+` sorts before `.`.
    for name in ["a.txt", "+a.txt", "dir/a.md"] {
        repo.write(name, "two\r\n");
    }
    repo.write("dir/.gitattributes", "*.md text eol=crlf\n");
    repo.git(&["add", "--all"]);
    let paths = [
        "dir/a.md",
        "a.txt",
        "+a.txt",
        "dir/.gitattributes",
        ".gitattributes",
    ]
    .map(BString::from)
    .to_vec();
    let what = Discard::Paths(paths);
    let scope = CaptureScope::discard(&what);
    round_trip(&repo, OpKind::Discard, &scope, |engine| {
        engine.discard(&what).unwrap();
    });
}

#[test]
fn a_commit_on_a_detached_head_is_undone() {
    let repo = TestRepo::script(
        "write a.txt one\ncommit first\ngit switch -q --detach\nwrite a.txt two\nadd a.txt",
    );
    round_trip(&repo, OpKind::Commit, &CaptureScope::new(), |engine| {
        engine
            .create_commit(&CommitRequest {
                message: "detached".to_owned(),
                ..CommitRequest::default()
            })
            .unwrap();
    });
}

#[test]
fn amend_undo() {
    let repo = TestRepo::script(
        "write a.txt one\ncommit first\nwrite a.txt two\ncommit second\nwrite a.txt three\nadd a.txt",
    );
    round_trip(&repo, OpKind::Amend, &CaptureScope::new(), |engine| {
        engine
            .create_commit(&CommitRequest {
                message: "second, amended".to_owned(),
                amend: true,
                ..CommitRequest::default()
            })
            .unwrap();
    });
}

#[test]
fn discard_undo_for_every_shape() {
    let discards = [
        Discard::Paths(paths(&[
            "staged.txt",
            "both.txt",
            "untracked.txt",
            "deleted.txt",
            "dir",
        ])),
        Discard::Paths(paths(&["script.sh", "link"])),
        Discard::Unstaged(paths(&["both.txt", "unstaged.txt", "untracked.txt"])),
        Discard::All,
    ];
    for what in discards {
        let repo = TestRepo::script(DIRTY);
        round_trip(
            &repo,
            OpKind::Discard,
            &CaptureScope::discard(&what),
            |engine| {
                engine.discard(&what).unwrap();
            },
        );
    }
}

#[test]
fn discarding_lines_is_undone() {
    let repo =
        TestRepo::script("write f one\\ntwo\\nthree\ncommit base\nwrite f ONE\\ntwo\\nTHREE");
    let engine = open(&repo);
    let file = engine
        .diff(
            &lycoris_git::DiffRequest::new(lycoris_git::DiffTarget::Unstaged),
            &lycoris_git::Interrupt::new(),
        )
        .unwrap()
        .files
        .remove(0);
    let mut first = lycoris_diff::LineSelection::new();
    first.insert(lycoris_diff::LineId { hunk: 0, line: 0 });
    first.insert(lycoris_diff::LineId { hunk: 0, line: 1 });
    let patch =
        lycoris_diff::selection_patch(&file, &first, lycoris_diff::PatchMode::Discard).unwrap();
    let what = Discard::Patch {
        path: BString::from("f"),
        patch,
    };
    round_trip(
        &repo,
        OpKind::Discard,
        &CaptureScope::discard(&what),
        |engine| {
            engine.discard(&what).unwrap();
        },
    );
}

#[test]
fn discard_returns_the_snapshots_it_took() {
    let repo = TestRepo::script(DIRTY);
    let snapshots = open(&repo)
        .discard(&Discard::Paths(paths(&["untracked.txt"])))
        .unwrap();
    let [Snapshot::Path(snapshot)] = snapshots.as_slice() else {
        panic!("{snapshots:?}");
    };
    let WorktreeState::File { oid, mode } = snapshot.before.worktree else {
        panic!("{snapshot:?}");
    };
    assert_eq!(mode, 0o100_644);
    assert_eq!(
        repo.git(&["cat-file", "blob", &oid.to_string()]),
        "untracked\n"
    );
    assert!(!repo.path().join("untracked.txt").exists());
}

#[test]
fn branch_create_undo() {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    round_trip(
        &repo,
        OpKind::BranchCreate,
        &CaptureScope::new().with_branch("topic"),
        |engine| {
            engine.create_branch("topic", None).unwrap();
        },
    );
}

#[test]
fn fast_forward_undo_moves_the_branch_back() {
    let repo = TestRepo::script(
        "write a.txt one\ncommit first\nbranch topic\nwrite b.txt two\ncommit second",
    );
    let target = oid(&repo, "main");
    round_trip(
        &repo,
        OpKind::FastForward,
        &CaptureScope::new().with_branch("topic"),
        |engine| {
            engine.fast_forward_branch("topic", target).unwrap();
        },
    );
}

#[test]
fn branch_rename_undo_of_the_current_branch_restores_head_and_settings() {
    let repo =
        TestRepo::script("write a.txt one\ncommit first\ngit config branch.main.description trunk");
    let scope = CaptureScope::new().with_branch("main").with_branch("trunk");
    round_trip(&repo, OpKind::BranchRename, &scope, |engine| {
        engine.rename_branch("main", "trunk").unwrap();
    });
}

#[test]
fn branch_delete_undo_restores_the_tip_and_upstream() {
    let repo = TestRepo::script(
        "
        write a.txt one
        commit first
        switch -c topic
        write b.txt unmerged
        commit topic work
        switch main
        git remote add origin /nonexistent
        git update-ref refs/remotes/origin/topic topic
        git branch --set-upstream-to=origin/topic topic
        ",
    );
    round_trip(
        &repo,
        OpKind::BranchDelete,
        &CaptureScope::new().with_branch("topic"),
        |engine| {
            engine
                .delete_branch("topic", lycoris_git::Unmerged::Delete)
                .unwrap();
        },
    );
}

#[test]
fn checkout_undo_carries_local_changes_back() {
    let repo = TestRepo::script(
        "
        write a.txt one
        write b.txt b
        commit first
        branch other
        write a.txt two
        commit second
        write b.txt local change
        write new.txt untracked
        ",
    );
    let target = CheckoutTarget::Branch(BString::from("other"));
    round_trip(
        &repo,
        OpKind::Checkout,
        &CaptureScope::checkout(&target, CarryChanges::Carry),
        |engine| {
            engine.checkout(&target, CarryChanges::Carry).unwrap();
        },
    );
}

#[test]
fn checkout_undo_deletes_the_tracking_branch_it_created() {
    let repo = TestRepo::script(
        "
        write a.txt one
        commit first
        git remote add origin /nonexistent
        switch -c feature/x
        write a.txt remote work
        commit remote work
        git update-ref refs/remotes/origin/feature/x feature/x
        switch main
        git branch -D feature/x
        ",
    );
    let target = CheckoutTarget::RemoteBranch {
        remote: BString::from("origin"),
        branch: BString::from("feature/x"),
    };
    round_trip(
        &repo,
        OpKind::Checkout,
        &CaptureScope::checkout(&target, CarryChanges::Carry),
        |engine| {
            engine.checkout(&target, CarryChanges::Carry).unwrap();
        },
    );
}

#[test]
fn checkout_undo_pops_the_auto_stash() {
    let repo = TestRepo::script(
        "
        write a.txt one
        commit first
        branch other
        write a.txt two
        commit second
        write a.txt conflicting local change
        write staged.txt staged
        add staged.txt
        write new.txt untracked
        ",
    );
    let target = CheckoutTarget::Branch(BString::from("other"));
    round_trip(
        &repo,
        OpKind::Checkout,
        &CaptureScope::checkout(&target, CarryChanges::Stash),
        |engine| {
            engine.checkout(&target, CarryChanges::Stash).unwrap();
        },
    );
}

#[test]
fn detached_and_tag_checkouts_are_undone() {
    let repo =
        TestRepo::script("write a.txt one\ncommit first\ntag v1\nwrite a.txt two\ncommit second");
    for target in [
        CheckoutTarget::Tag(BString::from("v1")),
        CheckoutTarget::Detached(oid(&repo, "HEAD~1")),
    ] {
        round_trip(
            &repo,
            OpKind::Checkout,
            &CaptureScope::checkout(&target, CarryChanges::Carry),
            |engine| {
                engine.checkout(&target, CarryChanges::Carry).unwrap();
            },
        );
        open(&repo)
            .checkout(
                &CheckoutTarget::Branch(BString::from("main")),
                CarryChanges::Carry,
            )
            .unwrap();
    }
}

/// Three stash entries; the middle one has staged, unstaged and untracked parts.
const STASHES: &str = "
    write a.txt base
    write b.txt base
    commit base
    write a.txt oldest
    git stash push -q -m oldest
    write a.txt middle unstaged
    write b.txt middle staged
    add b.txt
    write new.txt middle untracked
    git stash push -q --include-untracked -m middle
    write b.txt newest
    git stash push -q -m newest
";

#[test]
fn stash_pop_undo_puts_the_entry_back_at_its_position() {
    for index in [0, 1] {
        let repo = TestRepo::script(STASHES);
        let stash = oid(&repo, &format!("stash@{{{index}}}"));
        round_trip(
            &repo,
            OpKind::StashPop,
            &CaptureScope::stash_pop(stash),
            |engine| {
                let outcome = engine
                    .stash_apply(stash, lycoris_git::StashUse::Pop)
                    .unwrap();
                assert_eq!(outcome, lycoris_git::StashOutcome::Applied);
            },
        );
    }
}

#[test]
fn stash_apply_undo_takes_the_changes_back_out_and_keeps_the_entry() {
    for index in [0, 1] {
        let repo = TestRepo::script(STASHES);
        let stash = oid(&repo, &format!("stash@{{{index}}}"));
        let list = repo.git(&["stash", "list", "--format=%H %gs"]);
        round_trip(
            &repo,
            OpKind::StashApply,
            &CaptureScope::stash_apply(stash),
            |engine| {
                let outcome = engine
                    .stash_apply(stash, lycoris_git::StashUse::Apply)
                    .unwrap();
                assert_eq!(outcome, lycoris_git::StashOutcome::Applied);
            },
        );
        assert_eq!(
            repo.git(&["stash", "list", "--format=%H %gs"]),
            list,
            "the entry never left the list"
        );
    }
}

#[test]
fn stash_apply_undo_does_not_depend_on_the_stash_list() {
    // A stash pushed after the apply does not block taking the apply back.
    let repo = TestRepo::script(STASHES);
    let engine = open(&repo);
    let stash = oid(&repo, "stash@{1}");
    let mut record = engine
        .capture(OpKind::StashApply, &CaptureScope::stash_apply(stash))
        .unwrap();
    engine
        .stash_apply(stash, lycoris_git::StashUse::Apply)
        .unwrap();
    engine.finish_capture(&mut record).unwrap();
    repo.write("other.txt", "later\n");
    repo.git(&[
        "stash",
        "push",
        "-q",
        "--include-untracked",
        "--",
        "other.txt",
    ]);
    let plan = engine.plan_undo(&record).unwrap();
    engine.run_undo(&plan).unwrap();
    assert_eq!(repo.git(&["status", "--porcelain"]), "");
    assert_eq!(repo.git(&["stash", "list"]).lines().count(), 4);
}

/// The scope the app records "Create branch from stash" with.
fn branch_from_stash_scope(name: &str) -> CaptureScope {
    CaptureScope::new().with_branch(name).with_stashes()
}

#[test]
fn branch_from_stash_undo_puts_the_entry_back_as_it_was() {
    // Back on main with the very entry, its message and its position (the
    // middle entry has staged, unstaged and untracked parts); redo creates the branch again.
    for index in [0, 1] {
        let repo = TestRepo::script(STASHES);
        let stash = oid(&repo, &format!("stash@{{{index}}}"));
        round_trip(
            &repo,
            OpKind::Checkout,
            &branch_from_stash_scope("wip-branch"),
            |engine| engine.stash_branch(stash, "wip-branch").unwrap(),
        );
    }
}

#[test]
fn branch_from_stash_undo_keeps_later_edits_under_the_original_message() {
    // Edited after the branch was made: the entry is new (it holds the edit too), but it keeps
    // the original message and position, and nothing is lost.
    let repo = TestRepo::script(STASHES);
    let engine = open(&repo);
    let stash = oid(&repo, "stash@{1}");
    let list = |repo: &TestRepo| repo.git(&["stash", "list", "--format=%gs"]);
    let messages = list(&repo);
    let mut record = engine
        .capture(OpKind::Checkout, &branch_from_stash_scope("wip-branch"))
        .unwrap();
    engine.stash_branch(stash, "wip-branch").unwrap();
    engine.finish_capture(&mut record).unwrap();
    repo.write("a.txt", "edited on the branch\n");

    let plan = engine.plan_undo(&record).unwrap();
    engine.run_undo(&plan).unwrap();
    assert_eq!(repo.git(&["branch", "--show-current"]), "main\n");
    assert_eq!(list(&repo), messages);
    let restored = oid(&repo, "stash@{1}");
    assert_ne!(
        restored, stash,
        "the edit is in the entry, so it is a new one"
    );
    assert_eq!(
        repo.git(&["show", "stash@{1}:a.txt"]),
        "edited on the branch\n"
    );
    assert_eq!(repo.git(&["status", "--porcelain"]), "");
}

#[test]
fn stash_drop_undo() {
    let repo = TestRepo::script(STASHES);
    let stash = oid(&repo, "stash@{1}");
    round_trip(
        &repo,
        OpKind::StashDrop,
        &CaptureScope::stash_drop(),
        |engine| {
            assert!(engine.stash_drop(stash).unwrap());
        },
    );
}

#[test]
fn ignore_undo_restores_or_removes_the_gitignore() {
    let edited = TestRepo::script(
        "write .gitignore target/\nwrite a.txt one\ncommit first\nwrite build.log x",
    );
    let created = TestRepo::script("write a.txt one\ncommit first\nwrite build.log x");
    for repo in [edited, created] {
        round_trip(&repo, OpKind::Ignore, &CaptureScope::ignore(), |engine| {
            engine.ignore(bstr::BStr::new("*.log")).unwrap();
        });
    }
}

#[test]
fn tag_create_and_delete_undo() {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let head = oid(&repo, "HEAD");
    round_trip(
        &repo,
        OpKind::TagCreate,
        &CaptureScope::new().with_tag("v1"),
        |engine| {
            engine
                .create_tag(&NewTag {
                    name: "v1".to_owned(),
                    target: head,
                    message: Some("release".to_owned()),
                })
                .unwrap();
        },
    );
    // The state comparison includes the ref's value, so undoing the deletion must bring back
    // the very same annotated tag object, not a new tag.
    assert_eq!(repo.git(&["cat-file", "-t", "refs/tags/v1"]), "tag\n");
    round_trip(
        &repo,
        OpKind::TagDelete,
        &CaptureScope::new().with_tag("v1"),
        |engine| {
            engine.delete_tag("v1").unwrap();
        },
    );
}

#[test]
fn reset_undo_for_every_mode_with_local_changes() {
    for mode in [ResetMode::Soft, ResetMode::Mixed, ResetMode::Hard] {
        let repo = TestRepo::script(
            "
            write a.txt one
            write gone-later.txt here
            commit first
            write a.txt two
            rm gone-later.txt
            write added.txt added
            commit second
            write a.txt local
            write staged.txt staged
            add staged.txt
            write untracked.txt untracked
            ",
        );
        let target = oid(&repo, "HEAD~1");
        round_trip(
            &repo,
            OpKind::Reset,
            &CaptureScope::reset(target, mode),
            |engine| {
                engine.reset(target, mode).unwrap();
            },
        );
    }
}

/// A branch `topic` diverged from `main`, with a local change in a file neither touches.
const DIVERGED: &str = "
    write base.txt base
    write side.txt side
    commit base
    switch -c topic
    write topic.txt topic one
    commit topic one
    write topic.txt topic two
    commit topic two
    switch main
    write main.txt main
    commit main work
    write side.txt local change
";

#[test]
fn merge_rebase_cherry_pick_and_revert_made_by_raw_git_are_undone() {
    let cases: [(OpKind, &[&str]); 4] = [
        (
            OpKind::Merge,
            &["merge", "-q", "--no-ff", "--no-edit", "topic"],
        ),
        (OpKind::Rebase, &["rebase", "-q", "--autostash", "topic"]),
        (OpKind::CherryPick, &["cherry-pick", "topic~1", "topic"]),
        (OpKind::Revert, &["revert", "--no-edit", "HEAD"]),
    ];
    for (kind, args) in cases {
        let repo = TestRepo::script(DIVERGED);
        round_trip(&repo, kind, &CaptureScope::new(), |_| {
            repo.git(args);
        });
    }
}

#[test]
fn a_history_edit_made_by_raw_git_is_undone() {
    let repo = TestRepo::script(DIVERGED);
    repo.git(&["switch", "-q", "topic"]);
    repo.write("forgotten.txt", "belongs to topic one\n");
    repo.git(&["add", "forgotten.txt"]);
    repo.git(&["commit", "-q", "--fixup=HEAD~1"]);
    // The fixture's sequence editor accepts the to-do list as `--autosquash` arranged it.
    round_trip(&repo, OpKind::HistoryEdit, &CaptureScope::new(), |_| {
        repo.git(&[
            "rebase",
            "-q",
            "-i",
            "--autosquash",
            "--autostash",
            "HEAD~3",
        ]);
    });
    assert_eq!(
        repo.git(&["rev-list", "--count", "main~1..topic"]),
        "2\n",
        "redo left the squash"
    );
}

#[test]
fn a_rebase_that_moved_another_branch_restores_it_too() {
    let repo = TestRepo::script(DIVERGED);
    repo.git(&["switch", "-q", "topic"]);
    repo.git(&["branch", "topic-base", "topic~1"]);
    let scope = CaptureScope::new().with_ref("refs/heads/topic-base");
    round_trip(&repo, OpKind::Rebase, &scope, |_| {
        repo.git(&["rebase", "-q", "--autostash", "--update-refs", "main"]);
    });
}

#[test]
fn undo_refuses_when_head_moved_since() {
    let repo = TestRepo::script("write a.txt one\ncommit first\nwrite a.txt two\nadd a.txt");
    let engine = open(&repo);
    let mut record = engine
        .capture(OpKind::Commit, &CaptureScope::new())
        .unwrap();
    repo.git(&["commit", "-q", "-m", "second"]);
    engine.finish_capture(&mut record).unwrap();
    repo.git(&["commit", "-q", "--allow-empty", "-m", "outside"]);
    assert!(matches!(
        engine.plan_undo(&record),
        Err(UndoBlocked::HeadMoved)
    ));
}

#[test]
fn undo_refuses_when_a_recorded_ref_moved() {
    let repo = TestRepo::script("write a.txt one\ncommit first\nwrite a.txt two\ncommit second");
    let engine = open(&repo);
    let scope = CaptureScope::new().with_branch("topic");
    let mut record = engine.capture(OpKind::BranchCreate, &scope).unwrap();
    engine.create_branch("topic", None).unwrap();
    engine.finish_capture(&mut record).unwrap();
    repo.git(&["branch", "-f", "topic", "HEAD~1"]);
    assert!(matches!(
        engine.plan_undo(&record),
        Err(UndoBlocked::RefMoved { name }) if name == "refs/heads/topic"
    ));
}

#[test]
fn undo_refuses_when_the_stash_list_changed() {
    // Undoing the drop rewrites the stash list; an entry stashed since is in no record, so
    // writing the list back would lose it.
    let repo = TestRepo::script(STASHES);
    let engine = open(&repo);
    let mut record = engine
        .capture(OpKind::StashDrop, &CaptureScope::stash_drop())
        .unwrap();
    engine.stash_drop(oid(&repo, "stash@{1}")).unwrap();
    engine.finish_capture(&mut record).unwrap();
    repo.write("a.txt", "stashed later\n");
    repo.git(&["stash", "push", "-q", "-m", "later"]);
    let list = repo.git(&["stash", "list", "--format=%H"]);
    assert!(matches!(
        engine.plan_undo(&record),
        Err(UndoBlocked::StashesChanged)
    ));
    assert_eq!(repo.git(&["stash", "list", "--format=%H"]), list);
}

#[test]
fn undo_refuses_to_overwrite_changes_made_since() {
    // A discarded file edited again since.
    let repo = TestRepo::script("write a.txt one\ncommit first\nwrite a.txt two");
    let engine = open(&repo);
    let what = Discard::Paths(paths(&["a.txt"]));
    let mut record = engine
        .capture(OpKind::Discard, &CaptureScope::discard(&what))
        .unwrap();
    engine.discard(&what).unwrap();
    engine.finish_capture(&mut record).unwrap();
    repo.write("a.txt", "edited again\n");
    assert!(matches!(
        engine.plan_undo(&record),
        Err(UndoBlocked::LocalChanges { paths }) if paths == ["a.txt"]
    ));
    assert_eq!(repo.read("a.txt"), b"edited again\n");

    // A merge whose files were changed since.
    let repo = TestRepo::script(DIVERGED);
    let engine = open(&repo);
    let mut record = engine.capture(OpKind::Merge, &CaptureScope::new()).unwrap();
    repo.git(&["merge", "-q", "--no-edit", "topic"]);
    engine.finish_capture(&mut record).unwrap();
    repo.write("topic.txt", "edited after the merge\n");
    assert!(matches!(
        engine.plan_undo(&record),
        Err(UndoBlocked::LocalChanges { paths }) if paths == ["topic.txt"]
    ));
}

#[test]
fn undo_refuses_during_an_operation_and_before_the_record_is_finished() {
    let repo = TestRepo::script(
        "
        write a.txt base
        commit base
        switch -c topic
        write a.txt topic
        commit topic
        switch main
        write a.txt main
        commit main
        ",
    );
    let engine = open(&repo);
    let mut record = engine
        .capture(OpKind::Commit, &CaptureScope::new())
        .unwrap();
    assert!(matches!(
        engine.plan_undo(&record),
        Err(UndoBlocked::Unfinished)
    ));
    engine.finish_capture(&mut record).unwrap();
    repo.git_output(&["merge", "topic"]);
    assert!(matches!(
        engine.plan_undo(&record),
        Err(UndoBlocked::OperationInProgress)
    ));
}

#[test]
fn keep_alive_refs_preserve_snapshot_objects_through_gc_until_cleared() {
    let repo = TestRepo::script(
        "
        write a.txt committed
        commit base
        git tag -a -m annotated v1
        write a.txt staged content
        add a.txt
        write a.txt worktree content
        write untracked.txt only in the worktree
        write b.txt stashed
        add b.txt
        git stash push -q -m stashed -- b.txt
        ",
    );
    let engine = open(&repo);
    let tag_object = repo.rev_parse("refs/tags/v1");
    let stash = repo.rev_parse("refs/stash");
    let scope = CaptureScope::discard(&Discard::All)
        .with_tag("v1")
        .with_stashes();
    let mut record = engine.capture(OpKind::Discard, &scope).unwrap();
    engine.discard(&Discard::All).unwrap();
    engine.delete_tag("v1").unwrap();
    engine.stash_drop(oid(&repo, "stash@{0}")).unwrap();
    engine.finish_capture(&mut record).unwrap();
    engine.keep_alive(41, &record).unwrap();
    engine.keep_alive(41, &record).unwrap();

    let mut needed = vec![tag_object, stash];
    for snapshot in &record.snapshots {
        if let Snapshot::Path(path) = snapshot {
            if let WorktreeState::File { oid, .. } = path.before.worktree {
                needed.push(oid.to_string());
            }
            needed.extend(path.before.index.iter().map(|entry| entry.oid.to_string()));
        }
    }
    assert!(needed.len() >= 5, "{needed:?}");
    let exists = |oid: &str| repo.git_output(&["cat-file", "-e", oid]).status.success();
    let gc = || {
        repo.git(&["reflog", "expire", "--expire=now", "--all"]);
        repo.git(&["gc", "-q", "--prune=now"]);
    };

    gc();
    for oid in &needed {
        assert!(exists(oid), "{oid} was pruned despite the keep-alive refs");
    }
    assert!(
        repo.git_output(&["log", "--all", "--oneline"])
            .status
            .success()
    );
    assert!(
        open(&repo)
            .branches()
            .unwrap()
            .iter()
            .all(|branch| !branch.full_name.starts_with(b"refs/lycoris/")),
        "keep-alive refs stay hidden"
    );
    // Undo still works after the gc.
    let plan = engine.plan_undo(&record).unwrap();
    engine.run_undo(&plan).unwrap();
    assert_eq!(repo.rev_parse("refs/tags/v1"), needed[0]);
    assert_eq!(repo.read("untracked.txt"), b"only in the worktree\n");

    engine.keep_alive(42, &record).unwrap();
    engine.release_oplog_ref(41).unwrap();
    assert_eq!(repo.git(&["for-each-ref", "refs/lycoris/oplog/41/"]), "");
    assert_ne!(repo.git(&["for-each-ref", "refs/lycoris/oplog/42/"]), "");
    engine.clear_oplog_refs().unwrap();
    assert_eq!(repo.git(&["for-each-ref", "refs/lycoris/"]), "");
}

#[test]
fn without_keep_alive_refs_gc_prunes_the_snapshots() {
    // The counterpart of the test above: proves the refs, not something else, kept them.
    let repo =
        TestRepo::script("write a.txt committed\ncommit base\nwrite untracked.txt only here");
    let engine = open(&repo);
    let what = Discard::Paths(paths(&["untracked.txt"]));
    let mut record = engine
        .capture(OpKind::Discard, &CaptureScope::discard(&what))
        .unwrap();
    engine.discard(&what).unwrap();
    engine.finish_capture(&mut record).unwrap();
    let Snapshot::Path(PathSnapshot {
        before:
            PathState {
                worktree: WorktreeState::File { oid, .. },
                ..
            },
        ..
    }) = &record.snapshots[0]
    else {
        panic!("{record:?}");
    };
    engine.keep_alive(7, &record).unwrap();
    engine.clear_oplog_refs().unwrap();
    repo.git(&["gc", "-q", "--prune=now"]);
    assert!(
        !repo
            .git_output(&["cat-file", "-e", &oid.to_string()])
            .status
            .success()
    );
}

#[test]
fn kind_names_are_unique_and_round_trip() {
    let mut names: Vec<&str> = OpKind::ALL.iter().map(|kind| kind.name()).collect();
    for kind in OpKind::ALL {
        assert_eq!(OpKind::from_name(kind.name()), Some(kind));
    }
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), OpKind::ALL.len());
    assert_eq!(OpKind::from_name("nope"), None);
}

#[test]
fn records_from_a_newer_build_or_damaged_bytes_fail_with_typed_errors() {
    let record = sample_record();
    let bytes = record.encode();
    let mut newer = bytes.clone();
    newer[4] = 4;
    assert_eq!(
        OpRecord::decode(&newer),
        Err(OplogDecodeError::NewerVersion { version: 4 })
    );
    assert_eq!(OpRecord::decode(b"nope"), Err(OplogDecodeError::NotARecord));
    for len in 0..bytes.len() {
        if len >= 4 {
            assert_eq!(
                OpRecord::decode(&bytes[..len]),
                Err(OplogDecodeError::Truncated),
                "cut at {len}"
            );
        }
    }
    let mut trailing = bytes;
    trailing.push(0);
    assert!(matches!(
        OpRecord::decode(&trailing),
        Err(OplogDecodeError::Invalid { .. })
    ));
}

/// The version a record is written as: 3 with a file left out by a sparse checkout, 2 when it
/// names the operation it was made in, 1 otherwise.
pub(crate) fn oldest_version(record: &OpRecord) -> u8 {
    let left_out = record.snapshots.iter().any(|snapshot| {
        let Snapshot::Path(path) = snapshot else {
            return false;
        };
        let states = [Some(&path.before), path.after.as_ref()];
        states
            .into_iter()
            .flatten()
            .any(|state| state.worktree == WorktreeState::LeftOut)
    });
    match (left_out, &record.made_in) {
        (true, _) => 3,
        (false, Some(_)) => 2,
        (false, None) => 1,
    }
}

/// A build that predates a version refuses the record, so an old version is kept where it will do.
#[test]
fn a_record_has_the_oldest_version_that_will_do() {
    let mut record = sample_record();
    assert_eq!((record.made_in.as_ref(), record.encode()[4]), (None, 1));
    let Some(Snapshot::Path(path)) = record
        .snapshots
        .iter_mut()
        .find(|snapshot| matches!(snapshot, Snapshot::Path(_)))
    else {
        panic!("a path in the sample");
    };
    path.before.worktree = WorktreeState::LeftOut;
    let bytes = record.encode();
    assert_eq!(bytes[4], 3);
    assert_eq!(OpRecord::decode(&bytes).unwrap(), record);
}

fn sample_record() -> OpRecord {
    let oid = |byte: u8| -> Oid { format!("{byte:02x}").repeat(20).parse().unwrap() };
    OpRecord {
        kind: OpKind::Undo,
        undoes: Some(OpKind::StashPop),
        started_at: 1_700_000_000,
        head_before: Head::Branch {
            name: BString::from("main"),
            oid: oid(1),
        },
        head_after: Some(Head::Detached { oid: oid(2) }),
        refs: vec![RefMove {
            name: BString::from("refs/heads/main"),
            before: Some(oid(1)),
            after: None,
        }],
        snapshots: vec![
            Snapshot::Path(PathSnapshot {
                path: BString::from("dir/a b.txt"),
                before: PathState {
                    index: vec![IndexEntry {
                        mode: 0o100_644,
                        oid: oid(3),
                        stage: 2,
                    }],
                    worktree: WorktreeState::File {
                        mode: 0o120_000,
                        oid: oid(4),
                    },
                },
                after: Some(PathState {
                    index: Vec::new(),
                    worktree: WorktreeState::MatchesIndex,
                }),
            }),
            Snapshot::Stashes {
                before: vec![StashEntry {
                    oid: oid(5),
                    message: BString::from("On main: x"),
                }],
                after: Some(Vec::new()),
            },
            Snapshot::BranchConfig {
                branch: BString::from("main"),
                entries: vec![(BString::from("remote"), BString::from("origin"))],
            },
        ],
        made_in: None,
    }
}

fn arb_oid() -> impl Strategy<Value = Oid> {
    proptest::array::uniform20(any::<u8>()).prop_map(|bytes| {
        bytes
            .iter()
            .fold(String::new(), |hex, byte| hex + &format!("{byte:02x}"))
            .parse()
            .unwrap()
    })
}

fn arb_bstring() -> impl Strategy<Value = BString> {
    proptest::collection::vec(any::<u8>(), 0..12).prop_map(BString::from)
}

fn arb_kind() -> impl Strategy<Value = OpKind> {
    proptest::sample::select(OpKind::ALL.to_vec())
}

fn arb_head() -> impl Strategy<Value = Head> {
    prop_oneof![
        (arb_bstring(), arb_oid()).prop_map(|(name, oid)| Head::Branch { name, oid }),
        arb_oid().prop_map(|oid| Head::Detached { oid }),
        arb_bstring().prop_map(|name| Head::Unborn { name }),
    ]
}

fn arb_state() -> impl Strategy<Value = PathState> {
    let entry = (any::<u32>(), arb_oid(), 0u8..4).prop_map(|(mode, oid, stage)| IndexEntry {
        mode,
        oid,
        stage,
    });
    let worktree = prop_oneof![
        Just(WorktreeState::Missing),
        Just(WorktreeState::MatchesIndex),
        Just(WorktreeState::Directory),
        Just(WorktreeState::LeftOut),
        Just(WorktreeState::Unrecorded),
        (any::<u32>(), arb_oid()).prop_map(|(mode, oid)| WorktreeState::File { mode, oid }),
    ];
    (proptest::collection::vec(entry, 0..3), worktree)
        .prop_map(|(index, worktree)| PathState { index, worktree })
}

fn arb_stash() -> impl Strategy<Value = StashEntry> {
    (arb_oid(), arb_bstring()).prop_map(|(oid, message)| StashEntry { oid, message })
}

fn arb_snapshot() -> impl Strategy<Value = Snapshot> {
    prop_oneof![
        (
            arb_bstring(),
            arb_state(),
            proptest::option::of(arb_state())
        )
            .prop_map(|(path, before, after)| Snapshot::Path(PathSnapshot {
                path,
                before,
                after
            })),
        (
            proptest::collection::vec(arb_stash(), 0..3),
            proptest::option::of(proptest::collection::vec(arb_stash(), 0..3))
        )
            .prop_map(|(before, after)| Snapshot::Stashes { before, after }),
        (
            arb_bstring(),
            proptest::collection::vec((arb_bstring(), arb_bstring()), 0..3)
        )
            .prop_map(|(branch, entries)| Snapshot::BranchConfig { branch, entries }),
    ]
}

fn arb_operation() -> impl Strategy<Value = OperationId> {
    prop_oneof![
        Just(OperationId::None),
        proptest::collection::vec(arb_oid(), 0..3).prop_map(|heads| OperationId::Merge { heads }),
        (proptest::option::of(arb_oid()), any::<u16>()).prop_map(|(onto, step)| {
            OperationId::Rebase {
                onto,
                step: step.into(),
            }
        }),
        proptest::option::of(arb_oid()).prop_map(|oid| OperationId::CherryPick { oid }),
        proptest::option::of(arb_oid()).prop_map(|oid| OperationId::Revert { oid }),
        Just(OperationId::Bisect),
        Just(OperationId::ApplyMailbox),
    ]
}

fn arb_record() -> impl Strategy<Value = OpRecord> {
    let moved = (
        arb_bstring(),
        proptest::option::of(arb_oid()),
        proptest::option::of(arb_oid()),
    )
        .prop_map(|(name, before, after)| RefMove {
            name,
            before,
            after,
        });
    (
        arb_kind(),
        proptest::option::of(arb_kind()),
        any::<i64>(),
        arb_head(),
        proptest::option::of(arb_head()),
        proptest::collection::vec(moved, 0..4),
        proptest::collection::vec(arb_snapshot(), 0..5),
        proptest::option::of(arb_operation()),
    )
        .prop_map(
            |(kind, undoes, started_at, head_before, head_after, refs, snapshots, made_in)| {
                OpRecord {
                    kind,
                    undoes,
                    started_at,
                    head_before,
                    head_after,
                    refs,
                    snapshots,
                    made_in,
                }
            },
        )
}

proptest! {
    #[test]
    fn encoding_round_trips(record in arb_record()) {
        prop_assert_eq!(OpRecord::decode(&record.encode()), Ok(record));
    }
}

#[test]
fn undoing_a_root_commit_makes_the_branch_unborn_with_the_index_intact_and_redoes() {
    let repo = TestRepo::script(
        "write a.txt one
         commit first
         write b.txt staged
         add b.txt
         write a.txt unstaged",
    );
    let root = oid(&repo, "HEAD");

    round_trip(&repo, OpKind::Reset, &CaptureScope::new(), |engine| {
        engine.uncommit_root(root).unwrap();
        // git agrees: no commit, the branch is unborn, the root's file and the staged file
        // are staged as new, the unstaged change is still unstaged.
        assert!(
            !repo
                .git_output(&["rev-parse", "--verify", "-q", "HEAD"])
                .status
                .success()
        );
        assert_eq!(
            repo.git(&["symbolic-ref", "HEAD"]).trim(),
            "refs/heads/main"
        );
        assert_eq!(repo.git(&["status", "--porcelain"]), "AM a.txt\nA  b.txt\n");
    });
}

#[test]
fn uncommit_root_refuses_a_commit_with_parents_or_a_detached_head() {
    let repo = TestRepo::script("write a.txt one\ncommit first\nwrite a.txt two\ncommit second");
    let engine = open(&repo);

    assert!(matches!(
        engine.uncommit_root(oid(&repo, "HEAD")),
        Err(lycoris_git::GitError::NotFound { .. })
    ));
    repo.run("git switch -q --detach HEAD~1");
    assert!(matches!(
        engine.uncommit_root(oid(&repo, "HEAD")),
        Err(lycoris_git::GitError::NotFound { .. })
    ));
    assert_eq!(repo.rev_parse("main"), repo.rev_parse("HEAD@{1}"));
}

// Stage actions (`OpKind::Stage`): the index alone is recorded, undone and redone.

/// `git ls-files -s`: every index entry as mode, object, stage and path.
fn ls_files(repo: &TestRepo) -> String {
    stdout(repo, &["ls-files", "-s"])
}

/// The paths a record holds snapshots of, in order.
fn recorded_paths(record: &OpRecord) -> Vec<String> {
    record
        .snapshots
        .iter()
        .filter_map(|snapshot| match snapshot {
            Snapshot::Path(path) => Some(path.path.to_string()),
            Snapshot::Stashes { .. } | Snapshot::BranchConfig { .. } => None,
        })
        .collect()
}

/// Runs `action` recorded as a stage action and returns its record, which travelled through
/// its byte encoding as it does through the database.
fn record_stage(repo: &TestRepo, action: impl FnOnce(&Repository)) -> Option<OpRecord> {
    let engine = open(repo);
    let capture = engine.capture_index().unwrap();
    action(&engine);
    let record = engine.finish_index_capture(capture).unwrap()?;
    Some(OpRecord::decode(&record.encode()).unwrap())
}

/// Undoes `record` the way the state layer does (the reversal captured first, run, then
/// finished) and returns the reversal, whose undo is the redo.
fn take_back(repo: &TestRepo, record: &OpRecord) -> OpRecord {
    let engine = open(repo);
    let plan = engine
        .plan_undo(record)
        .unwrap_or_else(|blocked| panic!("undo refused: {blocked:?}"));
    assert_eq!(plan.kind(), OpKind::Stage);
    let mut reversal = engine
        .capture(OpKind::Undo, &CaptureScope::undo_of(record))
        .unwrap();
    engine.run_undo(&plan).unwrap();
    engine.finish_capture(&mut reversal).unwrap();
    OpRecord::decode(&reversal.encode()).unwrap()
}

/// Records `action`, which must change exactly `changes` in the index, then undoes and redoes
/// it with `git ls-files -s` as the oracle: undo brings back the index before, entry for
/// entry, and redo the index after. Every file the action staged is edited in between, and
/// no file may change after that: undo and redo never read or write the working tree.
fn stage_round_trip(
    repo: &TestRepo,
    what: &str,
    changes: &[&str],
    action: impl FnOnce(&Repository),
) {
    let before = ls_files(repo);
    let untouched = state(repo).files;
    let record = record_stage(repo, action).unwrap_or_else(|| panic!("{what}: nothing recorded"));
    let after = ls_files(repo);
    assert_ne!(before, after, "{what}: the action changed the index");
    assert_eq!(
        state(repo).files,
        untouched,
        "{what}: staging writes no file"
    );
    assert_eq!(record.kind, OpKind::Stage, "{what}");
    assert_eq!(
        recorded_paths(&record),
        changes,
        "{what}: the paths recorded"
    );
    for snapshot in &record.snapshots {
        let Snapshot::Path(path) = snapshot else {
            panic!("{what}: only paths are recorded");
        };
        assert_eq!(path.before.worktree, WorktreeState::Unrecorded, "{what}");
        assert_ne!(Some(&path.before), path.after.as_ref(), "{what}");
    }

    // Edits made since do not stand in the way, and stay.
    for path in changes {
        if repo.path().join(path).is_file() {
            let mut edited = repo.read(path);
            edited.extend_from_slice(b"edited since\n");
            repo.write(path, edited);
        }
    }
    let files = state(repo).files;

    let reversal = take_back(repo, &record);
    assert_eq!(ls_files(repo), before, "{what}: undo restores the index");
    assert_eq!(state(repo).files, files, "{what}: undo writes no file");
    assert_eq!(reversal.recipe_kind(), OpKind::Stage, "{what}");

    take_back(repo, &reversal);
    assert_eq!(ls_files(repo), after, "{what}: redo restores the index");
    assert_eq!(state(repo).files, files, "{what}: redo writes no file");
}

/// A modified, a deleted, a new and a partly changed file, and a new directory.
const STAGEABLE: &str = "
    write mod.txt one
    write gone.txt doomed
    write lines.txt a\\nb\\nc
    write hunks.txt 1\\n2\\n3\\n4\\n5\\n6\\n7\\n8\\n9\\n10\\n11\\n12
    commit base
    write mod.txt two
    rm gone.txt
    write new.txt fresh
    write dir/x.txt x
    write dir/sub/y.txt y
    write lines.txt a\\nB\\nc
    write hunks.txt one\\n2\\n3\\n4\\n5\\n6\\n7\\n8\\n9\\n10\\n11\\ntwelve
";

/// The first of the two hunks of `hunks.txt`.
const FIRST_HUNK: &str = "diff --git a/hunks.txt b/hunks.txt\n--- a/hunks.txt\n+++ b/hunks.txt\n\
    @@ -1,4 +1,4 @@\n-1\n+one\n 2\n 3\n 4\n";

/// One line of the hunk of `lines.txt`: `B` is added, `b` stays.
const ONE_LINE: &str = "diff --git a/lines.txt b/lines.txt\n--- a/lines.txt\n+++ b/lines.txt\n\
    @@ -1,3 +1,4 @@\n a\n b\n+B\n c\n";

#[test]
fn staging_and_unstaging_are_undone_and_redone() {
    let repo = TestRepo::script(STAGEABLE);
    let stage = |paths: Vec<BString>| move |engine: &Repository| engine.stage(&paths).unwrap();
    let unstage = |paths: Vec<BString>| move |engine: &Repository| engine.unstage(&paths).unwrap();
    let patch = |patch: &'static str, target| {
        move |engine: &Repository| engine.apply_patch(patch.as_bytes(), target).unwrap()
    };

    // Whole files: a modified one, a new one, a deleted one, and a directory given as a path.
    stage_round_trip(
        &repo,
        "a modified file",
        &["mod.txt"],
        stage(paths(&["mod.txt"])),
    );
    stage_round_trip(
        &repo,
        "a new file",
        &["new.txt"],
        stage(paths(&["new.txt"])),
    );
    stage_round_trip(
        &repo,
        "a deleted file",
        &["gone.txt"],
        stage(paths(&["gone.txt"])),
    );
    stage_round_trip(
        &repo,
        "a directory",
        &["dir/sub/y.txt", "dir/x.txt"],
        stage(paths(&["dir"])),
    );

    // A hunk and a line, staged; then the line unstaged again.
    stage_round_trip(
        &repo,
        "a hunk",
        &["hunks.txt"],
        patch(FIRST_HUNK, PatchTarget::Index),
    );
    assert_eq!(
        repo.git(&["show", ":hunks.txt"]),
        "one\n2\n3\n4\n5\n6\n7\n8\n9\n10\n11\n12\n"
    );
    stage_round_trip(
        &repo,
        "a line",
        &["lines.txt"],
        patch(ONE_LINE, PatchTarget::Index),
    );
    assert_eq!(repo.git(&["show", ":lines.txt"]), "a\nb\nB\nc\n");
    stage_round_trip(
        &repo,
        "a line unstaged",
        &["lines.txt"],
        patch(ONE_LINE, PatchTarget::IndexReverse),
    );
    assert_eq!(repo.git(&["show", ":lines.txt"]), "a\nb\nc\n");

    // A whole file unstaged, then everything staged and everything unstaged.
    stage_round_trip(
        &repo,
        "a file unstaged",
        &["mod.txt"],
        unstage(paths(&["mod.txt"])),
    );
    // Every file edited in the round trips above differs from the index again.
    stage_round_trip(
        &repo,
        "stage all",
        &[
            "dir/sub/y.txt",
            "dir/x.txt",
            "hunks.txt",
            "lines.txt",
            "mod.txt",
            "new.txt",
        ],
        stage(paths(&["."])),
    );
    stage_round_trip(
        &repo,
        "unstage all",
        &[
            "dir/sub/y.txt",
            "dir/x.txt",
            "gone.txt",
            "hunks.txt",
            "lines.txt",
            "mod.txt",
            "new.txt",
        ],
        unstage(paths(&["."])),
    );
    assert_eq!(repo.git(&["diff", "--cached", "--name-only"]), "");
}

#[test]
fn a_stage_action_that_changes_nothing_has_no_record() {
    let repo = TestRepo::script(STAGEABLE);
    repo.git(&["add", "mod.txt"]);
    // Staged already, and an unstage of a path with nothing staged.
    assert!(record_stage(&repo, |engine| engine.stage(&paths(&["mod.txt"])).unwrap()).is_none());
    assert!(
        record_stage(&repo, |engine| engine
            .unstage(&paths(&["lines.txt"]))
            .unwrap())
        .is_none()
    );
    assert!(record_stage(&repo, |_| {}).is_none());
}

#[test]
fn unstaging_a_staged_rename_records_both_names() {
    let repo = TestRepo::script(
        "write old.txt 1\\n2\\n3\\n4\\n5\ncommit base\ngit mv old.txt new.txt\n\
         write unrelated.txt u",
    );
    stage_round_trip(
        &repo,
        "a staged rename unstaged",
        &["new.txt", "old.txt"],
        |engine| engine.unstage(&paths(&["new.txt"])).unwrap(),
    );
}

#[test]
fn staging_a_conflicted_file_is_undone_with_its_conflict_stages() {
    let repo = TestRepo::script(
        "write f.txt base\ncommit base\nswitch -c topic\nwrite f.txt theirs\ncommit theirs\n\
         switch main\nwrite f.txt ours\ncommit ours\ngit! merge topic",
    );
    let stages = |repo: &TestRepo| -> Vec<String> {
        ls_files(repo)
            .lines()
            .filter_map(|line| line.split_whitespace().nth(2).map(str::to_owned))
            .collect()
    };
    assert_eq!(stages(&repo), ["1", "2", "3"], "the merge left a conflict");
    repo.write("f.txt", "resolved\n");
    // Undone while the merge is still in progress: a stage action changed only paths.
    stage_round_trip(&repo, "a conflicted file", &["f.txt"], |engine| {
        engine.stage(&paths(&["f.txt"])).unwrap();
    });
    assert_eq!(stages(&repo), ["0"], "redone: resolved again");
}

#[test]
fn undoing_a_stage_refuses_when_the_path_is_staged_differently_now() {
    let repo = TestRepo::script(STAGEABLE);
    let record = record_stage(&repo, |engine| {
        engine.stage(&paths(&["mod.txt", "new.txt"])).unwrap();
    })
    .unwrap();
    let engine = open(&repo);

    // Another path staged outside, and the staged files edited: neither is in the way.
    repo.git(&["add", "lines.txt"]);
    repo.write("mod.txt", "three\n");
    assert!(engine.plan_undo(&record).is_ok());

    // One of its own paths unstaged outside: refused, naming it, and nothing is written.
    repo.git(&["restore", "--staged", "mod.txt"]);
    let outside = ls_files(&repo);
    assert!(matches!(
        engine.plan_undo(&record),
        Err(UndoBlocked::StagedSince { paths }) if paths == ["mod.txt"]
    ));
    assert_eq!(ls_files(&repo), outside);

    // Staged again with other content: still not what the action left.
    repo.git(&["add", "mod.txt"]);
    assert!(matches!(
        engine.plan_undo(&record),
        Err(UndoBlocked::StagedSince { paths }) if paths == ["mod.txt"]
    ));
    assert_eq!(
        UndoBlocked::StagedSince { paths: Vec::new() }.to_string(),
        "what is staged changed since"
    );

    // A commit made outside moves `HEAD`: refused before the index is even compared.
    let repo = TestRepo::script(STAGEABLE);
    let record = record_stage(&repo, |engine| engine.stage(&paths(&["mod.txt"])).unwrap()).unwrap();
    repo.git(&["commit", "-q", "-m", "outside"]);
    assert!(matches!(
        open(&repo).plan_undo(&record),
        Err(UndoBlocked::HeadMoved)
    ));
}

#[test]
fn a_stage_entry_needs_keep_alive_refs_only_for_content_the_index_alone_held() {
    let repo = TestRepo::script(STAGEABLE);
    let engine = open(&repo);
    // Modified and new files staged: `HEAD` and the index hold everything the record names.
    let plain = record_stage(&repo, |engine| {
        engine
            .stage(&paths(&["mod.txt", "new.txt", "gone.txt"]))
            .unwrap();
    })
    .unwrap();
    assert!(!engine.stage_needs_keep_alive(&plain).unwrap());

    // Staged content replaced by a restage, and staged content unstaged: only the index
    // held it.
    repo.write("mod.txt", "three\n");
    let restaged = record_stage(&repo, |engine| engine.stage(&paths(&["mod.txt"])).unwrap());
    assert!(engine.stage_needs_keep_alive(&restaged.unwrap()).unwrap());
    let unstaged = record_stage(&repo, |engine| {
        engine.unstage(&paths(&["mod.txt"])).unwrap();
    })
    .unwrap();
    assert!(engine.stage_needs_keep_alive(&unstaged).unwrap());

    // With the refs the unstaged content survives a prune, and the undo stages it again.
    engine.keep_alive(1, &unstaged).unwrap();
    repo.git(&["gc", "-q", "--prune=now"]);
    take_back(&repo, &unstaged);
    assert_eq!(repo.git(&["show", ":mod.txt"]), "three\n");

    // On an unborn branch nothing is in `HEAD`: an unstage there needs the refs too.
    let repo = TestRepo::new();
    repo.write("a.txt", "one\n");
    repo.git(&["add", "a.txt"]);
    let unstaged = record_stage(&repo, |engine| engine.unstage(&paths(&["a.txt"])).unwrap());
    assert!(
        open(&repo)
            .stage_needs_keep_alive(&unstaged.unwrap())
            .unwrap()
    );
}
