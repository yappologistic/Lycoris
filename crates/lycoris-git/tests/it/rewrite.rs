//! The history rewrites against git: reverting several commits, amending an older commit,
//! moving commits to a new branch, cherry-picking onto a branch that is not checked out,
//! squash merges and partial stashes. Each one's oplog scope is undone and redone.

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt as _;
use std::time::SystemTime;

use bstr::BString;
use lycoris_git::{
    AmendOlder, CaptureScope, GitError, IntegrationOutcome, MergeRequest, MoveCommits, OpKind,
    OpRecord, Operation, OplogDecodeError, PathScope, PickOntoOutcome, PlanError, RefError,
};
use lycoris_testkit::{TestRepo, porcelain_status};

use crate::oplog::{round_trip, state};
use crate::sequencer::{fixture, history, message, oid};
use crate::support::open;

/// `main` with four commits, each adding a file; `topic` branches off the second one and
/// adds two files of its own.
const LINEAR: &str = "
    write a.txt a
    commit add a
    write b.txt b
    commit add b
    switch -c topic
    write t1.txt t1
    commit topic one
    write t2.txt t2
    commit topic two
    switch main
    write c.txt c
    commit add c
    write d.txt d
    commit add d
";

fn subjects(repo: &TestRepo, rev: &str) -> Vec<String> {
    repo.git(&["log", "--format=%s", rev])
        .lines()
        .map(str::to_owned)
        .collect()
}

fn scratch(repo: &TestRepo) -> std::path::PathBuf {
    let dir = repo.home().join("rewrite-scratch");
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// The modification time of every file in the working tree (not `.git`).
fn mtimes(repo: &TestRepo) -> BTreeMap<String, SystemTime> {
    repo.git(&["ls-files"])
        .lines()
        .map(|path| {
            let modified = std::fs::metadata(repo.path().join(path))
                .unwrap()
                .modified()
                .unwrap();
            (path.to_owned(), modified)
        })
        .collect()
}

// ---- revert_many ----

#[test]
fn reverting_three_commits_makes_three_reverts_newest_first_like_git() {
    let repo = fixture(LINEAR);
    // Given oldest first; git must be handed them newest first.
    let given = [
        oid(&repo, "HEAD~2"),
        oid(&repo, "HEAD~1"),
        oid(&repo, "HEAD"),
    ];
    let outcome = open(&repo).revert_many(&given).unwrap();
    assert_eq!(
        outcome,
        IntegrationOutcome::Done {
            head: oid(&repo, "HEAD")
        }
    );
    assert_eq!(
        subjects(&repo, "HEAD")[..3],
        [
            "Revert \"add b\"".to_owned(),
            "Revert \"add c\"".to_owned(),
            "Revert \"add d\"".to_owned()
        ]
    );
    let twin = TestRepo::script(&format!(
        "{LINEAR}\ngit revert --no-edit HEAD HEAD~1 HEAD~2"
    ));
    assert_eq!(history(&repo), history(&twin));
}

#[test]
fn a_conflicting_revert_stops_the_sequence_with_the_rest_pending() {
    let repo = fixture(
        "
        write f.txt one
        commit first
        write f.txt two
        commit second
        write f.txt three
        commit third
        write g.txt g
        commit fourth
    ",
    );
    // Reverting `second` after `fourth` conflicts: `third` changed the same line since.
    let outcome = open(&repo)
        .revert_many(&[oid(&repo, "HEAD~2"), oid(&repo, "HEAD")])
        .unwrap();
    let IntegrationOutcome::Stopped {
        operation,
        conflicts,
    } = outcome
    else {
        panic!("expected a stop, got {outcome:?}");
    };
    assert!(matches!(operation, Operation::Revert { .. }));
    assert_eq!(conflicts, [BString::from("f.txt")]);
    assert_eq!(subjects(&repo, "HEAD")[0], "Revert \"fourth\"");
}

#[test]
fn reverting_nothing_is_empty_and_the_whole_run_is_one_undo() {
    let repo = fixture(LINEAR);
    assert_eq!(
        open(&repo).revert_many(&[]).unwrap(),
        IntegrationOutcome::Empty
    );
    let commits = [oid(&repo, "HEAD"), oid(&repo, "HEAD~1")];
    round_trip(&repo, OpKind::Revert, &CaptureScope::new(), |engine| {
        engine.revert_many(&commits).unwrap();
    });
}

// ---- amend_older ----

#[test]
fn amending_an_older_commit_folds_the_staged_change_in_and_replays_the_rest() {
    let repo = fixture(LINEAR);
    repo.write("b.txt", "b amended\n");
    repo.git(&["add", "b.txt"]);
    repo.write("d.txt", "d with an unstaged edit\n");
    let target = oid(&repo, "HEAD~2");
    let head_message = message(&repo, "HEAD");
    let outcome = open(&repo).amend_older(target, &scratch(&repo)).unwrap();
    assert_eq!(
        outcome,
        AmendOlder::Edited(IntegrationOutcome::Done {
            head: oid(&repo, "HEAD")
        })
    );
    assert_eq!(
        subjects(&repo, "HEAD"),
        ["add d", "add c", "add b", "add a"],
        "no fixup commit is left"
    );
    assert_eq!(repo.git(&["show", "HEAD~2:b.txt"]), "b amended\n");
    assert_eq!(
        repo.git(&["show", "--stat", "--format=", "HEAD~2"]),
        " b.txt | 1 +\n 1 file changed, 1 insertion(+)\n"
    );
    assert_eq!(message(&repo, "HEAD"), head_message);
    assert_eq!(
        repo.git(&["status", "--porcelain"]),
        " M d.txt\n",
        "the unstaged edit is back and nothing is staged"
    );
    assert!(std::fs::read_dir(scratch(&repo)).unwrap().next().is_none());
}

#[test]
fn amending_older_leaves_other_fixup_commits_alone_whatever_autosquash_says() {
    let repo = fixture(LINEAR);
    repo.git(&["config", "rebase.autoSquash", "true"]);
    repo.write("x.txt", "x\n");
    repo.git(&["add", "x.txt"]);
    repo.git(&["commit", "-q", "-m", "fixup! add a"]);
    repo.write("c.txt", "c amended\n");
    repo.git(&["add", "c.txt"]);
    let outcome = open(&repo)
        .amend_older(oid(&repo, "HEAD~2"), &scratch(&repo))
        .unwrap();
    assert!(matches!(
        outcome,
        AmendOlder::Edited(IntegrationOutcome::Done { .. })
    ));
    assert_eq!(
        subjects(&repo, "HEAD")[..3],
        ["fixup! add a", "add d", "add c"]
    );
    assert_eq!(repo.git(&["show", "HEAD~2:c.txt"]), "c amended\n");
}

#[test]
fn amending_older_refuses_before_changing_anything() {
    let repo = fixture(LINEAR);
    let head = oid(&repo, "HEAD");
    let engine = open(&repo);
    assert_eq!(
        engine
            .amend_older(oid(&repo, "HEAD~1"), &scratch(&repo))
            .unwrap(),
        AmendOlder::NothingStaged
    );
    repo.write("a.txt", "a staged\n");
    repo.git(&["add", "a.txt"]);
    assert_eq!(
        engine
            .amend_older(oid(&repo, "topic"), &scratch(&repo))
            .unwrap(),
        AmendOlder::NotOnBranch
    );
    repo.git(&["stash", "-q"]);
    repo.git(&["merge", "-q", "--no-edit", "topic"]);
    repo.git(&["stash", "pop", "-q", "--index"]);
    let merged = oid(&repo, "HEAD");
    let refused = engine.amend_older(oid(&repo, "HEAD~2"), &scratch(&repo));
    assert!(
        matches!(refused, Err(PlanError::ContainsMerges { .. })),
        "{refused:?}"
    );
    assert_eq!(oid(&repo, "HEAD"), merged, "no fixup commit was made");
    assert_eq!(repo.git(&["status", "--porcelain"]), "M  a.txt\n");
    assert_ne!(head, merged);
}

#[test]
fn a_refused_fixup_commit_changes_nothing_and_says_what_the_hook_said() {
    let repo = fixture(LINEAR);
    repo.run(
        "printf .git/hooks/pre-commit #!/bin/sh\\necho no thanks >&2\\nexit 1\\n
         chmod +x .git/hooks/pre-commit",
    );
    repo.write("b.txt", "b amended\n");
    repo.git(&["add", "b.txt"]);
    let head = oid(&repo, "HEAD");
    let outcome = open(&repo)
        .amend_older(oid(&repo, "HEAD~2"), &scratch(&repo))
        .unwrap();
    let AmendOlder::CommitRefused { output } = outcome else {
        panic!("expected a refused commit, got {outcome:?}");
    };
    assert!(output.contains("no thanks"), "{output}");
    assert_eq!(oid(&repo, "HEAD"), head);
    assert_eq!(repo.git(&["status", "--porcelain"]), "M  b.txt\n");
}

#[test]
fn amending_older_is_undone_to_the_staged_change_and_redone() {
    let repo = fixture(LINEAR);
    repo.write("b.txt", "b amended\n");
    repo.git(&["add", "b.txt"]);
    repo.write("d.txt", "d with an unstaged edit\n");
    let target = oid(&repo, "HEAD~2");
    let dir = scratch(&repo);
    round_trip(&repo, OpKind::Amend, &CaptureScope::new(), |engine| {
        engine.amend_older(target, &dir).unwrap();
    });
}

/// An amend of an older commit that stops on a conflict and is
/// then aborted leaves no `fixup!` commit behind: the branch is where it was, the change is
/// staged again and the unstaged edit is back.
#[test]
fn aborting_a_stopped_amend_older_takes_the_fixup_commit_back() {
    let repo = fixture(
        "write a.txt a
         commit add a
         write b.txt b
         commit add b
         write b.txt b two
         commit change b",
    );
    let head = oid(&repo, "HEAD");
    repo.write("b.txt", "b amended\n");
    repo.git(&["add", "b.txt"]);
    repo.write("a.txt", "a with an unstaged edit\n");
    let engine = open(&repo);
    let outcome = engine
        .amend_older(oid(&repo, "HEAD~1"), &scratch(&repo))
        .unwrap();
    assert!(
        matches!(
            outcome,
            AmendOlder::Edited(IntegrationOutcome::Stopped { .. })
        ),
        "{outcome:?}"
    );
    engine.abort_operation().unwrap();
    assert_eq!(engine.operation().unwrap(), Operation::None);
    assert_eq!(oid(&repo, "HEAD"), head, "the fixup commit is gone");
    assert_eq!(
        subjects(&repo, "HEAD"),
        ["change b", "add b", "add a"],
        "no fixup commit is left"
    );
    assert_eq!(
        repo.git(&["status", "--porcelain"]),
        " M a.txt\nM  b.txt\n",
        "the change is staged again and the unstaged edit is back"
    );
    assert_eq!(repo.git(&["show", ":b.txt"]), "b amended\n");
}

/// A history edit of the user's own `fixup!` commit is not an amend of an older commit:
/// aborting it keeps that commit.
#[test]
fn aborting_another_rebase_keeps_a_fixup_commit_the_user_made() {
    let repo = fixture(
        "write a.txt a
         commit add a
         write b.txt b
         commit add b
         write b.txt b two
         commit change b",
    );
    repo.write("b.txt", "b amended\n");
    repo.git(&["add", "b.txt"]);
    repo.git(&["commit", "-q", "--fixup=HEAD~1"]);
    let fixup = oid(&repo, "HEAD");
    let stopped = repo.git_output(&["rebase", "-q", "-i", "--autosquash", "HEAD~3"]);
    assert!(!stopped.status.success(), "the rebase stops on a conflict");
    let engine = open(&repo);
    engine.abort_operation().unwrap();
    assert_eq!(oid(&repo, "HEAD"), fixup);
}

// ---- move_commits_to_branch ----

#[test]
fn moving_commits_switches_to_the_new_branch_without_touching_a_file() {
    let repo = fixture(LINEAR);
    repo.write("d.txt", "local edit\n");
    repo.write("untracked.txt", "u\n");
    let (tip, keep) = (oid(&repo, "HEAD"), oid(&repo, "HEAD~2"));
    let status = porcelain_status(repo.path());
    let before = mtimes(&repo);
    let outcome = open(&repo)
        .move_commits_to_branch("rescue", keep, true)
        .unwrap();
    assert_eq!(outcome, MoveCommits::Moved);
    assert_eq!(repo.git(&["symbolic-ref", "HEAD"]), "refs/heads/rescue\n");
    assert_eq!(oid(&repo, "rescue"), tip);
    assert_eq!(oid(&repo, "main"), keep);
    assert_eq!(porcelain_status(repo.path()), status);
    assert_eq!(mtimes(&repo), before, "no file was rewritten");
    assert!(
        repo.git_output(&["config", "--get-regexp", "^branch\\.rescue\\."])
            .stdout
            .is_empty(),
        "the new branch has no upstream"
    );
}

#[test]
fn moving_commits_and_staying_rewinds_the_files_and_carries_local_changes() {
    let repo = fixture(LINEAR);
    repo.write("a.txt", "local edit\n");
    let (tip, keep) = (oid(&repo, "HEAD"), oid(&repo, "HEAD~2"));
    let outcome = open(&repo)
        .move_commits_to_branch("rescue", keep, false)
        .unwrap();
    assert_eq!(outcome, MoveCommits::Moved);
    assert_eq!(repo.git(&["symbolic-ref", "HEAD"]), "refs/heads/main\n");
    assert_eq!(oid(&repo, "rescue"), tip);
    assert_eq!(oid(&repo, "HEAD"), keep);
    assert!(!repo.path().join("d.txt").exists());
    assert_eq!(repo.git(&["status", "--porcelain"]), " M a.txt\n");
}

#[test]
fn a_move_that_would_overwrite_local_changes_or_cannot_be_named_changes_nothing() {
    let repo = fixture(LINEAR);
    repo.write("d.txt", "local edit in a file the rewind removes\n");
    let (tip, keep) = (oid(&repo, "HEAD"), oid(&repo, "HEAD~2"));
    let engine = open(&repo);
    let outcome = engine
        .move_commits_to_branch("rescue", keep, false)
        .unwrap();
    assert_eq!(
        outcome,
        MoveCommits::WouldOverwrite {
            paths: vec![BString::from("d.txt")]
        }
    );
    assert_eq!(oid(&repo, "HEAD"), tip);
    assert_eq!(repo.git(&["branch", "--list", "rescue"]), "");

    assert!(matches!(
        engine.move_commits_to_branch("topic", keep, true),
        Err(RefError::Exists { .. })
    ));
    assert!(matches!(
        engine.move_commits_to_branch("bad name", keep, true),
        Err(RefError::InvalidName { .. })
    ));
    assert!(matches!(
        engine.move_commits_to_branch("rescue", oid(&repo, "topic"), true),
        Err(RefError::Git(GitError::NotFound { .. }))
    ));
    assert!(matches!(
        engine.move_commits_to_branch("rescue", tip, true),
        Err(RefError::Git(GitError::NotFound { .. }))
    ));
    assert_eq!(repo.git(&["branch", "--list", "rescue"]), "");
    assert_eq!(repo.git(&["symbolic-ref", "HEAD"]), "refs/heads/main\n");
}

#[test]
fn moving_commits_is_undone_and_redone_either_way() {
    for switch in [true, false] {
        let repo = fixture(LINEAR);
        repo.write("a.txt", "local edit\n");
        repo.git(&["branch", "-q", "--set-upstream-to=topic"]);
        let keep = oid(&repo, "HEAD~2");
        let mut scope = CaptureScope::new()
            .with_branch("main")
            .with_branch("rescue");
        if !switch {
            scope = scope.with_paths(PathScope::ResetTo(keep));
        }
        round_trip(&repo, OpKind::MoveCommits, &scope, |engine| {
            engine
                .move_commits_to_branch("rescue", keep, switch)
                .unwrap();
        });
    }
}

// ---- pick_onto ----

#[test]
fn picking_onto_another_branch_matches_git_and_touches_nothing_checked_out() {
    let repo = fixture(LINEAR);
    repo.write("a.txt", "local edit\n");
    repo.git(&["add", "a.txt"]);
    repo.write("untracked.txt", "u\n");
    let (head, status, before) = (
        oid(&repo, "HEAD"),
        porcelain_status(repo.path()),
        mtimes(&repo),
    );
    let index_before = std::fs::metadata(repo.path().join(".git/index"))
        .unwrap()
        .modified()
        .unwrap();
    // Given newest first; applied oldest first.
    let commits = [oid(&repo, "main"), oid(&repo, "main~1")];
    let outcome = open(&repo)
        .pick_onto(&commits, "topic".into(), false)
        .unwrap();
    assert_eq!(
        outcome,
        PickOntoOutcome::Done {
            tip: oid(&repo, "topic"),
            picked: 2
        }
    );
    // Before the oracle's `git status`, which refreshes the index itself.
    assert_eq!(
        std::fs::metadata(repo.path().join(".git/index"))
            .unwrap()
            .modified()
            .unwrap(),
        index_before,
        "the index was not rewritten"
    );
    assert_eq!(oid(&repo, "HEAD"), head);
    assert_eq!(repo.git(&["symbolic-ref", "HEAD"]), "refs/heads/main\n");
    assert_eq!(porcelain_status(repo.path()), status);
    assert_eq!(mtimes(&repo), before, "no tracked file was rewritten");

    let twin = TestRepo::script(&format!(
        "{LINEAR}\nswitch topic\ngit cherry-pick main~1 main"
    ));
    assert_eq!(
        repo.git(&["log", "--format=%s%x09%T%x09%an%x09%ae%x09%ad", "topic"]),
        twin.git(&["log", "--format=%s%x09%T%x09%an%x09%ae%x09%ad", "topic"]),
        "subjects, trees and authorship equal git's cherry-pick"
    );
    assert_eq!(message(&repo, "topic"), message(&twin, "topic"));
    assert!(
        repo.git(&["reflog", "show", "topic", "-1", "--format=%gs"])
            .starts_with("cherry-pick: 2 commits onto topic"),
    );
}

#[test]
fn the_picked_commit_keeps_its_author_and_gets_the_origin_line_git_writes() {
    let repo = fixture(LINEAR);
    repo.write("e.txt", "e\n");
    repo.git(&["add", "e.txt"]);
    repo.git(&[
        "-c",
        "user.name=Grace <H>",
        "-c",
        "user.email=grace@example.invalid",
        "commit",
        "-q",
        "--date=2001-02-03T04:05:06+0730",
        "-m",
        "add e\n\nbody text\n\nSigned-off-by: G <g@example.invalid>",
    ]);
    repo.write("f.txt", "f\n");
    repo.git(&["add", "f.txt"]);
    repo.git(&["commit", "-q", "-m", "add f"]);
    let commits = [oid(&repo, "HEAD~1"), oid(&repo, "HEAD")];
    let outcome = open(&repo)
        .pick_onto(&commits, "topic".into(), true)
        .unwrap();
    assert!(matches!(outcome, PickOntoOutcome::Done { picked: 2, .. }));
    repo.git(&["branch", "-q", "ours", "topic"]);
    repo.git(&["branch", "-q", "-f", "topic", "topic~2"]);
    repo.git(&["switch", "-q", "topic"]);
    repo.git(&["cherry-pick", "-x", "main~1", "main"]);
    for rev in ["~1", ""] {
        assert_eq!(
            message(&repo, &format!("ours{rev}")),
            message(&repo, &format!("topic{rev}"))
        );
        assert_eq!(
            repo.git(&["log", "-1", "--format=%an <%ae> %ad", &format!("ours{rev}")]),
            repo.git(&[
                "log",
                "-1",
                "--format=%an <%ae> %ad",
                &format!("topic{rev}")
            ]),
        );
    }
    assert!(
        repo.git(&["log", "-1", "--format=%ad", "--date=iso-strict", "ours~1"])
            .starts_with("2001-02-03T04:05:06+07:30")
    );
}

#[test]
fn a_conflict_moves_no_ref_and_names_the_commit_and_the_files() {
    let repo = fixture(
        "
        write f.txt base
        write g.txt base
        commit base
        switch -c topic
        write f.txt topic
        commit topic edit
        switch main
        write h.txt h
        commit clean pick
        write f.txt main
        write g.txt main
        commit conflicting pick
    ",
    );
    let before = state(&repo);
    let outcome = open(&repo)
        .pick_onto(
            &[oid(&repo, "main~1"), oid(&repo, "main")],
            "topic".into(),
            false,
        )
        .unwrap();
    assert_eq!(
        outcome,
        PickOntoOutcome::Conflicts {
            commit: oid(&repo, "main"),
            paths: vec![BString::from("f.txt")]
        }
    );
    assert_eq!(
        state(&repo),
        before,
        "the clean first pick did not move the branch either"
    );
}

#[test]
fn picks_the_branch_already_has_are_left_out_and_a_checked_out_branch_is_refused() {
    let repo = fixture(LINEAR);
    let engine = open(&repo);
    repo.git(&["branch", "-q", "copy", "main"]);
    assert_eq!(
        engine
            .pick_onto(&[oid(&repo, "main")], "copy".into(), false)
            .unwrap(),
        PickOntoOutcome::Empty
    );
    assert_eq!(
        engine
            .pick_onto(&[oid(&repo, "topic")], "main".into(), false)
            .unwrap(),
        PickOntoOutcome::CheckedOut
    );
    assert!(matches!(
        engine.pick_onto(&[oid(&repo, "topic")], "missing".into(), false),
        Err(GitError::NotFound { .. })
    ));
    repo.git(&["switch", "-q", "topic"]);
    repo.git(&["merge", "-q", "--no-edit", "main"]);
    repo.git(&["switch", "-q", "main"]);
    assert!(
        matches!(
            engine.pick_onto(&[oid(&repo, "topic")], "copy".into(), false),
            Err(GitError::NotFound { .. })
        ),
        "a merge has no single parent to pick against"
    );
}

#[test]
fn a_pick_onto_another_branch_is_undone_and_redone() {
    let repo = fixture(LINEAR);
    repo.write("a.txt", "local edit\n");
    // Staged work stays staged: `HEAD` never moved, so the undo must not reset the index.
    repo.write("b.txt", "staged edit\n");
    repo.git(&["add", "b.txt"]);
    let commits = [oid(&repo, "main~1"), oid(&repo, "main")];
    let scope = CaptureScope::new().with_branch("topic");
    round_trip(&repo, OpKind::CherryPick, &scope, |engine| {
        engine.pick_onto(&commits, "topic".into(), false).unwrap();
    });
}

// ---- squash merge ----

fn squash(theirs: &str) -> MergeRequest {
    MergeRequest {
        theirs: theirs.into(),
        no_ff: false,
        squash: true,
    }
}

#[test]
fn a_squash_merge_stages_what_git_stages_and_commits_nothing() {
    let repo = fixture(LINEAR);
    let head = oid(&repo, "HEAD");
    let engine = open(&repo);
    assert_eq!(
        engine.squash_summaries(oid(&repo, "topic")).unwrap(),
        [BString::from("topic two"), BString::from("topic one")]
    );
    let outcome = engine.merge(&squash("topic")).unwrap();
    assert_eq!(outcome, IntegrationOutcome::Done { head });
    assert_eq!(oid(&repo, "HEAD"), head);
    assert_eq!(engine.operation().unwrap(), Operation::None);
    let twin = TestRepo::script(&format!("{LINEAR}\ngit merge --squash topic"));
    assert_eq!(
        repo.git(&["write-tree"]),
        twin.git(&["write-tree"]),
        "the index equals git's"
    );
    assert_eq!(
        repo.git(&["status", "--porcelain"]),
        "A  t1.txt\nA  t2.txt\n"
    );
    assert_eq!(
        engine.merge(&squash("main~1")).unwrap(),
        IntegrationOutcome::UpToDate,
        "nothing to squash from an ancestor"
    );
}

#[test]
fn a_conflicting_squash_reports_the_files_with_no_operation_in_progress() {
    let repo = fixture(crate::sequencer::DIVERGED);
    let outcome = open(&repo).merge(&squash("topic")).unwrap();
    assert_eq!(
        outcome,
        IntegrationOutcome::Stopped {
            operation: Operation::None,
            conflicts: vec![BString::from("f.txt")]
        }
    );
}

#[test]
fn a_squash_merge_is_undone_and_redone_with_local_changes_kept() {
    let repo = fixture(LINEAR);
    repo.write("a.txt", "local edit\n");
    let theirs = oid(&repo, "topic");
    let scope = CaptureScope::new().with_paths(PathScope::ResetTo(theirs));
    round_trip(&repo, OpKind::Merge, &scope, |engine| {
        engine.merge(&squash("topic")).unwrap();
    });
}

// ---- stash_paths, stash_staged ----

const CHANGES: &str = "
    write one.txt base
    write two.txt base
    write three.txt base
    commit base
    write one.txt changed
    write two.txt changed
    write three.txt staged
    add three.txt
    write new.txt untracked
";

#[test]
fn stashing_paths_takes_only_those_paths() {
    let repo = TestRepo::script(CHANGES);
    let engine = open(&repo);
    let paths = [BString::from("one.txt"), BString::from("new.txt")];
    let stash = engine.stash_paths(Some("two files"), &paths).unwrap();
    assert_eq!(stash, Some(oid(&repo, "stash@{0}")));
    assert_eq!(
        repo.git(&[
            "stash",
            "show",
            "--include-untracked",
            "--name-only",
            "stash@{0}"
        ]),
        "new.txt\none.txt\n",
        "not three.txt, although it is staged"
    );
    assert_eq!(
        repo.git(&["diff", "--name-only", "stash@{0}^1", "stash@{0}^2"]),
        "",
        "the entry's index part holds nothing of the other files"
    );
    assert_eq!(
        repo.git(&["status", "--porcelain"]),
        "M  three.txt\n M two.txt\n"
    );
    assert_eq!(
        repo.git(&["diff", "--cached"]).lines().last(),
        Some("+staged")
    );
    assert!(
        std::fs::read_dir(repo.path().join(".git"))
            .unwrap()
            .all(|entry| !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with("lycoris-scratch-index")),
        "the scratch index is gone"
    );
    assert_eq!(
        repo.git(&["stash", "list", "--format=%gs"]),
        "On main: two files\n"
    );
    assert_eq!(engine.stash_paths(None, &[]).unwrap(), None);
    assert_eq!(
        engine
            .stash_paths(None, &[BString::from("one.txt")])
            .unwrap(),
        None,
        "a path without changes makes no entry"
    );
}

/// A file changed in the instant the index was written, to as many bytes as before, looks
/// unchanged in a copy of the index that is younger. Beside other staged files the stash is
/// made from such a copy.
#[test]
fn a_change_as_old_as_the_index_is_stashed_beside_other_staged_files() {
    let repo = TestRepo::script(
        "write one.txt one\nwrite two.txt x\ncommit base\nwrite two.txt staged\nadd two.txt",
    );
    repo.git(&["config", "core.trustctime", "false"]);
    let then = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
    let date = |path: &str| {
        let file = std::fs::File::options()
            .append(true)
            .open(repo.path().join(path))
            .unwrap();
        file.set_modified(then).unwrap();
    };
    date("one.txt");
    repo.git(&["update-index", "-q", "--refresh"]);
    let as_many = String::from_utf8(repo.read("one.txt"))
        .unwrap()
        .replace("one", "six");
    repo.write("one.txt", &as_many);
    date("one.txt");
    date(".git/index");
    let stash = open(&repo)
        .stash_paths(None, &[BString::from("one.txt")])
        .unwrap();
    assert!(stash.is_some(), "the change is seen");
    assert_eq!(repo.git(&["show", "stash:one.txt"]), as_many);
    assert_eq!(repo.git(&["status", "--porcelain"]), "M  two.txt\n");
}

/// git replaces the index and never writes to it, so one that is read-only is no obstacle. As
/// root nothing is, and this test shows nothing.
#[test]
fn a_read_only_index_does_not_stop_a_stash_beside_other_staged_files() {
    let repo = TestRepo::script(
        "write one.txt one\nwrite two.txt x\ncommit base\nwrite two.txt staged\nadd two.txt\n\
         write one.txt changed",
    );
    let index = repo.path().join(".git/index");
    std::fs::set_permissions(&index, std::fs::Permissions::from_mode(0o444)).unwrap();
    let stash = open(&repo)
        .stash_paths(None, &[BString::from("one.txt")])
        .unwrap();
    assert!(stash.is_some());
    assert_eq!(repo.git(&["status", "--porcelain"]), "M  two.txt\n");
}

#[test]
fn stashing_staged_changes_leaves_everything_else() {
    let repo = TestRepo::script(CHANGES);
    let engine = open(&repo);
    let stash = engine.stash_staged(None).unwrap();
    assert_eq!(stash, Some(oid(&repo, "stash@{0}")));
    assert_eq!(
        repo.git(&["stash", "show", "--name-only", "stash@{0}"]),
        "three.txt\n"
    );
    assert_eq!(
        repo.git(&["status", "--porcelain"]),
        " M one.txt\n M two.txt\n?? new.txt\n"
    );
    assert_eq!(
        engine.stash_staged(None).unwrap(),
        None,
        "nothing is staged now"
    );
    assert_eq!(repo.git(&["stash", "list"]).lines().count(), 1);
}

#[test]
fn stashing_a_staged_path_beside_other_staged_files_unstages_only_that_path() {
    let repo = TestRepo::script(
        "
        write one.txt base
        write three.txt base
        mkdir dir
        write dir/in.txt base
        commit base
        write one.txt staged one
        add one.txt
        write one.txt staged one, then edited
        write three.txt staged three
        add three.txt
        write dir/in.txt staged in dir
        add dir/in.txt
        write added.txt a new staged file
        add added.txt
    ",
    );
    let engine = open(&repo);
    let paths = [BString::from("one.txt"), BString::from("dir")];
    let stash = engine.stash_paths(None, &paths).unwrap();
    assert!(stash.is_some());
    assert_eq!(
        repo.git(&["status", "--porcelain"]),
        "A  added.txt\nM  three.txt\n"
    );
    assert_eq!(repo.read("one.txt"), b"base\n");
    assert_eq!(
        repo.git(&["stash", "show", "--name-only", "stash@{0}"]),
        "dir/in.txt\none.txt\n"
    );
    // The entry comes back as it went, once the other files are committed (git does not pop
    // over staged changes): one.txt staged with its later edit unstaged.
    repo.git(&["commit", "-q", "-m", "the other files"]);
    repo.git(&["stash", "pop", "-q", "--index"]);
    assert_eq!(
        repo.git(&["status", "--porcelain"]),
        "M  dir/in.txt\nMM one.txt\n"
    );
}

// ---- Remote-tracking refs that cannot be read ----

/// An object id no test repository holds.
const MISSING: &str = "1111111111111111111111111111111111111111";

/// A remote-tracking ref naming a missing object, and an empty one: `git rev-list --remotes`
/// is fatal on both ("bad object origin/dangling"), while `git for-each-ref` and the branch
/// list skip them. The "is this pushed?" checks skip them too, so a history edit can still
/// be previewed and still asks before rewriting what the readable remote branches hold.
#[test]
fn unreadable_remote_refs_do_not_break_the_pushed_checks() {
    let origin = TestRepo::script("write a.txt one\ncommit root\nwrite a.txt two\ncommit second");
    let clone = TestRepo::clone_of(&origin);
    clone.run("write a.txt local\ncommit local");
    clone.write(".git/refs/remotes/origin/dangling", format!("{MISSING}\n"));
    clone.write(".git/refs/remotes/origin/empty", "");
    let engine = open(&clone);
    let (local, pushed, root) = (
        oid(&clone, "HEAD"),
        oid(&clone, "HEAD~1"),
        oid(&clone, "HEAD~2"),
    );

    let unpushed_only = engine.rebase_preview(pushed).unwrap();
    assert_eq!(unpushed_only.commits, 1);
    assert!(!unpushed_only.already_pushed, "`local` is on no remote");
    let reaching_pushed = engine.rebase_preview(root).unwrap();
    assert_eq!(reaching_pushed.commits, 2);
    assert!(reaching_pushed.already_pushed, "`second` is on origin/main");

    assert!(!engine.any_on_remote(&[local]).unwrap());
    assert!(engine.any_on_remote(&[local, pushed]).unwrap());
}

#[test]
fn a_chain_of_records_round_trips_and_one_record_reads_as_a_chain_of_one() {
    let repo = TestRepo::script(LINEAR);
    let engine = open(&repo);
    let mut branch = engine
        .capture(
            OpKind::BranchCreate,
            &CaptureScope::new().with_branch("new"),
        )
        .unwrap();
    repo.git(&["branch", "new"]);
    engine.finish_capture(&mut branch).unwrap();
    repo.write("e.txt", "e\n");
    repo.git(&["add", "-A"]);
    let mut commit = engine
        .capture(OpKind::Commit, &CaptureScope::new())
        .unwrap();
    repo.git(&["commit", "-qm", "add e"]);
    engine.finish_capture(&mut commit).unwrap();
    assert_ne!(branch, commit);

    let steps = [branch.clone(), commit.clone()];
    let chain = OpRecord::encode_chain(&steps);
    assert_eq!(OpRecord::decode_chain(&chain).unwrap(), steps);
    // What every entry before chains holds reads as a chain of one, byte for byte the same.
    assert_eq!(
        OpRecord::decode_chain(&commit.encode()).unwrap(),
        [commit.clone()]
    );
    assert_eq!(
        OpRecord::encode_chain(&steps[..1]).len(),
        branch.encode().len() + 12
    );

    // A chain is never taken for a record, and a damaged one is refused whole.
    assert!(matches!(
        OpRecord::decode(&chain),
        Err(OplogDecodeError::NotARecord)
    ));
    assert!(matches!(
        OpRecord::decode_chain(&chain[..chain.len() - 1]),
        Err(OplogDecodeError::Truncated)
    ));
    let mut trailing = chain;
    trailing.push(0);
    assert!(OpRecord::decode_chain(&trailing).is_err());
    assert!(OpRecord::decode_chain(&OpRecord::encode_chain(&[])).is_err());
    assert!(matches!(
        OpRecord::decode_chain(b"nonsense"),
        Err(OplogDecodeError::NotARecord)
    ));
}

#[test]
fn the_tips_another_commit_does_not_reach_are_found_in_one_read() {
    let repo = TestRepo::script(LINEAR);
    let engine = open(&repo);
    let [d, c, b, a] = ["main", "main~1", "main~2", "main~3"].map(|rev| oid(&repo, rev));
    let (topic, t1) = (oid(&repo, "topic"), oid(&repo, "topic~1"));

    let unreached = engine
        .not_reachable_from(&[d, c, b, a, t1, topic], topic)
        .unwrap();
    assert_eq!(unreached, [d, c].into_iter().collect());
    assert!(engine.not_reachable_from(&[], topic).unwrap().is_empty());
    // A tip whose object is gone is skipped, not fatal.
    let missing = MISSING.parse().unwrap();
    assert_eq!(
        engine.not_reachable_from(&[missing, d], topic).unwrap(),
        [d].into_iter().collect()
    );
}

// Direct tests of the two reads the app's update and stash comparison rely on.

/// The default branch of a remote: the one `refs/remotes/<remote>/HEAD` names, else
/// `<remote>/main`, else `<remote>/master`, else none; never another remote's.
#[test]
fn the_remote_default_branch_follows_head_then_main_then_master() {
    let origin = TestRepo::script(
        "write a.txt one
         commit c0
         git branch trunk
         git branch master",
    );
    let repo = TestRepo::clone_of(&origin);
    let opened = open(&repo);
    let named = |remote: &str| {
        opened
            .remote_default_branch(remote)
            .unwrap()
            .map(|(name, commit)| (name.to_string(), commit))
    };
    let head = oid(&repo, "HEAD");

    // A fresh clone has `origin/HEAD` → `origin/main`.
    assert_eq!(named("origin"), Some(("origin/main".to_owned(), head)));

    // `origin/HEAD` naming another branch wins over `main`.
    repo.git(&["remote", "set-head", "origin", "trunk"]);
    assert_eq!(named("origin"), Some(("origin/trunk".to_owned(), head)));

    // Without `origin/HEAD`: `main`, then `master`.
    repo.git(&["remote", "set-head", "origin", "--delete"]);
    assert_eq!(named("origin"), Some(("origin/main".to_owned(), head)));
    repo.git(&["update-ref", "-d", "refs/remotes/origin/main"]);
    assert_eq!(named("origin"), Some(("origin/master".to_owned(), head)));
    repo.git(&["update-ref", "-d", "refs/remotes/origin/master"]);
    assert_eq!(named("origin"), None, "fetch first");
    assert_eq!(named("upstream"), None, "a remote the clone does not have");
}

/// The working tree as a commit: `HEAD` itself with no change; with changes, a commit whose
/// tree holds the edited tracked file (not the untracked one), and nothing else moves: no
/// ref, no stash entry, the same status.
#[test]
fn the_worktree_snapshot_is_a_commit_of_the_tracked_files_that_changes_nothing() {
    let repo = TestRepo::script("write a.txt one\ncommit c0");
    let opened = open(&repo);
    assert_eq!(opened.worktree_snapshot().unwrap(), oid(&repo, "HEAD"));

    repo.run("write a.txt edited\nwrite new.txt untracked");
    let refs = repo.git(&["for-each-ref"]);
    let status = porcelain_status(repo.path());
    let snapshot = opened.worktree_snapshot().unwrap();

    assert_ne!(snapshot, oid(&repo, "HEAD"));
    let shown = |path: &str| repo.git(&["show", &format!("{snapshot}:{path}")]);
    assert_eq!(shown("a.txt"), "edited\n");
    assert!(
        repo.git_output(&["cat-file", "-e", &format!("{snapshot}:new.txt")])
            .status
            .code()
            != Some(0),
        "untracked files are not part of it"
    );
    assert_eq!(repo.git(&["for-each-ref"]), refs, "no ref was made");
    assert_eq!(
        repo.git(&["stash", "list"]),
        "",
        "the stash list is untouched"
    );
    assert_eq!(porcelain_status(repo.path()), status);
}
