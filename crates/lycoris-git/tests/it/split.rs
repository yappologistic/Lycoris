//! Splitting a commit: whatever goes into the first commit, the two together are the original
//! byte for byte, the commits above keep their content, and neither the index nor the
//! working tree is touched. git is the oracle throughout.

use bstr::{BStr, BString};
use lycoris_diff::{LineId, LineKind, LineSelection, PatchMode, selection_patch};
use lycoris_git::{
    CaptureScope, DiffRequest, DiffTarget, GitError, Interrupt, Oid, OpKind, PlanError,
    SplitMessage, SplitOutcome, SplitPart, SplitRequest,
};
use lycoris_testkit::TestRepo;

use crate::oplog::{round_trip, state};
use crate::sequencer::{fixture, message, oid};
use crate::support::open;

/// Author, author date and subject of the commits of `range`, newest first.
fn authorship(repo: &TestRepo, range: &str) -> String {
    repo.git(&["log", "--format=%an|%ae|%ad|%s", "--date=raw", range])
}

fn trees(repo: &TestRepo, range: &str) -> String {
    repo.git(&["log", "--format=%T", range])
}

fn request(commit: Oid, first: Vec<SplitPart>) -> SplitRequest {
    SplitRequest {
        commit,
        first,
        first_message: SplitMessage::Text("first half".into()),
        second_message: SplitMessage::Original,
    }
}

/// The part holding the lines of `path` in `commit` that `pick` chooses.
fn lines(
    repo: &TestRepo,
    commit: Oid,
    path: &str,
    pick: impl Fn(LineKind, &BStr) -> bool,
) -> SplitPart {
    let diff = open(repo)
        .diff(
            &DiffRequest::new(DiffTarget::Commit(commit)),
            &Interrupt::new(),
        )
        .unwrap();
    let file = diff
        .files
        .iter()
        .find(|file| file.path() == Some(path.into()))
        .unwrap();
    let mut selection = LineSelection::new();
    for (hunk, h) in file.hunks().iter().enumerate() {
        for (line, l) in h.lines.iter().enumerate() {
            if l.kind.is_change() && pick(l.kind, BStr::new(&l.text)) {
                selection.insert(LineId { hunk, line });
            }
        }
    }
    SplitPart::Lines {
        patch: selection_patch(file, &selection, PatchMode::Stage).unwrap(),
    }
}

fn whole(old: Option<&str>, new: Option<&str>) -> SplitPart {
    SplitPart::File {
        old_path: old.map(BString::from),
        new_path: new.map(BString::from),
    }
}

/// Splits and returns the two commits.
fn split(repo: &TestRepo, request: &SplitRequest) -> (Oid, Oid) {
    let outcome = open(repo).split_commit(request).unwrap();
    let SplitOutcome::Done {
        first,
        second,
        head,
    } = outcome
    else {
        panic!("not split: {outcome:?}");
    };
    assert_eq!(head, oid(repo, "HEAD"));
    let leftovers: Vec<_> = std::fs::read_dir(repo.path().join(".git"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.contains("scratch") || name.contains("sharedindex"))
        .collect();
    assert_eq!(leftovers, Vec::<String>::new());
    repo.git(&["fsck", "--strict", "--no-dangling"]);
    (first, second)
}

/// The paths `rev` changes, without rename detection.
fn changed(repo: &TestRepo, rev: Oid) -> Vec<String> {
    repo.git(&[
        "diff-tree",
        "-r",
        "--root",
        "--no-commit-id",
        "--name-only",
        "--no-renames",
        &rev.to_string(),
    ])
    .lines()
    .map(str::to_owned)
    .collect()
}

/// Three commits; the middle one changes two places of `a.txt` and adds `b.txt`.
const MIDDLE: &str = "
    printf a.txt 1\\n2\\n3\\n4\\n5\\n6\\n7\\n8\\n9\\n
    commit base
    printf a.txt one\\n2\\n3\\n4\\n5\\n6\\n7\\n8\\nnine\\n
    write b.txt b
    commit two things
    write c.txt c
    commit above
    write d.txt d
    commit top
";

#[test]
fn chosen_lines_go_first_and_everything_else_is_kept() {
    let repo = fixture(MIDDLE);
    repo.git(&[
        "commit",
        "-q",
        "--amend",
        "--author=Ada L <ada@example.invalid>",
        "--date=1600000000 +0530",
        "-m",
        "top\n\nwith a body",
    ]);
    // Staged, unstaged and untracked changes, one of them to a file of the split commit.
    repo.write("a.txt", "staged\n");
    repo.git(&["add", "a.txt"]);
    repo.write("a.txt", "unstaged\n");
    repo.write("new.txt", "untracked\n");

    let target = oid(&repo, "HEAD~2");
    let part = lines(&repo, target, "a.txt", |_, text| {
        text == "one" || text == "1"
    });
    let (before_state, before_trees) = (state(&repo), trees(&repo, "HEAD"));
    let before_authors = authorship(&repo, "HEAD");
    let index = std::fs::read(repo.path().join(".git/index")).unwrap();

    round_trip(&repo, OpKind::HistoryEdit, &CaptureScope::new(), |engine| {
        let outcome = engine.split_commit(&request(target, vec![part])).unwrap();
        assert!(matches!(outcome, SplitOutcome::Done { .. }), "{outcome:?}");
        assert_eq!(
            std::fs::read(repo.path().join(".git/index")).unwrap(),
            index,
            "the index file is not written"
        );
    });

    // `round_trip` ends with the redo, so this is the split history.
    let after_state = state(&repo);
    assert_eq!(after_state.index, before_state.index);
    assert_eq!(after_state.files, before_state.files);
    assert_eq!(
        repo.git(&["show", "HEAD~3:a.txt"]),
        "one\n2\n3\n4\n5\n6\n7\n8\n9\n"
    );
    assert_eq!(changed(&repo, oid(&repo, "HEAD~3")), ["a.txt"]);
    // Without the first half the history reads as before: same trees, authors and dates.
    let without_first = |text: String| -> Vec<String> {
        let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
        lines.remove(3);
        lines
    };
    assert_eq!(
        without_first(trees(&repo, "HEAD")),
        before_trees.lines().collect::<Vec<_>>()
    );
    let after_authors = authorship(&repo, "HEAD");
    let first_line = after_authors.lines().nth(3).unwrap().to_owned();
    assert_eq!(
        without_first(after_authors),
        before_authors.lines().collect::<Vec<_>>()
    );
    // The first half has the original's author and date too.
    let original = before_authors.lines().nth(2).unwrap();
    assert_eq!(
        first_line.rsplit_once('|').unwrap(),
        (original.rsplit_once('|').unwrap().0, "first half")
    );
    assert_eq!(message(&repo, "HEAD"), "top\n\nwith a body\n");
}

#[test]
fn a_root_commit_splits_into_a_new_root_and_its_child() {
    let repo = fixture("write a.txt a\nwrite b.txt b\ncommit root\nwrite c.txt c\ncommit next");
    let target = oid(&repo, "HEAD~1");
    let tree = repo.rev_parse("HEAD~1^{tree}");
    let (first, second) = split(&repo, &request(target, vec![whole(None, Some("a.txt"))]));
    assert_eq!(changed(&repo, first), ["a.txt"]);
    assert_eq!(repo.git(&["rev-list", "--count", "HEAD"]), "3\n");
    assert_eq!(repo.rev_parse(&format!("{second}^{{tree}}")), tree);
    assert_eq!(repo.git(&["status", "--porcelain"]), "");
}

/// One commit doing one thing of every kind.
fn every_kind() -> TestRepo {
    let repo = fixture(
        "
        write deleted.txt gone
        write moved.txt a file long enough to be seen as moved
        write mode.sh echo
        write link.txt target
        write shape was a file
        printf crlf.txt 1\\r\\n2\\r\\n3\\r\\n
        printf eof.txt 1\\n2
        printf latin.txt caf\\xE9\\nth\\xE9\\n
        write folder/inner.txt inner
        commit base
        rm deleted.txt
        mv moved.txt dir/renamed.txt
        chmod +x mode.sh
        rm link.txt
        rm shape
        write shape/inside.txt now a folder
        printf crlf.txt one\\r\\n2\\r\\nthree\\r\\n
        printf eof.txt 1\\n2\\n3
        printf latin.txt cr\\xE8me\\nth\\xE8\\n
        printf binary.bin \\x00\\x01\\xFF
        write new.txt new
        printf empty.txt
        ",
    );
    std::os::unix::fs::symlink("mode.sh", repo.path().join("link.txt")).unwrap();
    repo.git(&["add", "-A"]);
    let submodule = oid(&repo, "HEAD");
    repo.git(&[
        "update-index",
        "--add",
        "--cacheinfo",
        &format!("160000,{submodule},vendored"),
    ]);
    // A setting that hides submodule changes must not lose one.
    repo.git(&["config", "diff.ignoreSubmodules", "all"]);
    repo.git(&["commit", "-q", "-m", "everything"]);
    repo
}

#[test]
fn every_kind_of_change_can_go_first_alone_and_nothing_is_lost() {
    let cases: &[(Option<&str>, Option<&str>, &[&str])] = &[
        (Some("deleted.txt"), None, &["deleted.txt"]),
        (
            Some("moved.txt"),
            Some("dir/renamed.txt"),
            &["dir/renamed.txt", "moved.txt"],
        ),
        (Some("mode.sh"), Some("mode.sh"), &["mode.sh"]),
        (Some("link.txt"), Some("link.txt"), &["link.txt"]),
        // The folder cannot exist beside the file it replaces, so the file goes with it.
        (
            None,
            Some("shape/inside.txt"),
            &["shape", "shape/inside.txt"],
        ),
        (Some("crlf.txt"), Some("crlf.txt"), &["crlf.txt"]),
        (Some("eof.txt"), Some("eof.txt"), &["eof.txt"]),
        (Some("latin.txt"), Some("latin.txt"), &["latin.txt"]),
        (None, Some("binary.bin"), &["binary.bin"]),
        (None, Some("new.txt"), &["new.txt"]),
        (None, Some("empty.txt"), &["empty.txt"]),
        (None, Some("vendored"), &["vendored"]),
    ];
    let repo = every_kind();
    let original = oid(&repo, "HEAD");
    let tree = repo.rev_parse("HEAD^{tree}");
    let all = changed_with_submodules(&repo, original);
    for (old, new, paths) in cases {
        repo.git(&["update-ref", "HEAD", &original.to_string()]);
        let (first, second) = split(&repo, &request(original, vec![whole(*old, *new)]));
        assert_eq!(changed_with_submodules(&repo, first), *paths);
        assert_eq!(repo.rev_parse(&format!("{second}^{{tree}}")), tree);
        let rest: Vec<String> = all
            .iter()
            .filter(|path| !paths.contains(&path.as_str()))
            .cloned()
            .collect();
        assert_eq!(changed_with_submodules(&repo, second), rest, "{paths:?}");
        // What went first is in its final state already.
        for path in *paths {
            let entry = |rev: Oid| repo.git(&["ls-tree", &rev.to_string(), "--", path]);
            assert_eq!(entry(first), entry(original), "{path}");
        }
    }
}

fn changed_with_submodules(repo: &TestRepo, rev: Oid) -> Vec<String> {
    repo.git(&[
        "diff-tree",
        "-r",
        "--no-commit-id",
        "--name-only",
        "--no-renames",
        "--ignore-submodules=none",
        &rev.to_string(),
    ])
    .lines()
    .map(str::to_owned)
    .collect()
}

#[test]
fn single_lines_of_awkward_files_go_first_byte_for_byte() {
    /// The path, the lines to pick, and the file in the first commit.
    type Case = (&'static str, &'static [&'static [u8]], &'static [u8]);
    let cases: &[Case] = &[
        ("crlf.txt", &[b"1\r", b"one\r"], b"one\r\n2\r\n3\r\n"),
        // The old last line has no newline and the new "2" has one.
        ("eof.txt", &[b"2"], b"1\n2\n"),
        // The removal that is not picked stays where the diff has it, before the added lines.
        (
            "latin.txt",
            &[b"caf\xE9", b"cr\xE8me"],
            b"th\xE9\ncr\xE8me\n",
        ),
        ("deleted.txt", &[b"gone"], b""),
        ("new.txt", &[b"new"], b"new\n"),
    ];
    let repo = every_kind();
    let original = oid(&repo, "HEAD");
    let tree = repo.rev_parse("HEAD^{tree}");
    for (path, picked, expected) in cases {
        repo.git(&["update-ref", "HEAD", &original.to_string()]);
        let part = lines(&repo, original, path, |_, text| {
            picked.iter().any(|line| text == BStr::new(line))
        });
        let (first, second) = split(&repo, &request(original, vec![part]));
        let shown = repo.git_output(&["show", &format!("{first}:{path}")]);
        assert_eq!(BStr::new(&shown.stdout), BStr::new(expected), "{path}");
        assert_eq!(changed(&repo, first), [*path]);
        assert_eq!(repo.rev_parse(&format!("{second}^{{tree}}")), tree);
    }
}

#[test]
fn part_of_a_renamed_file_takes_the_rename_along_and_leaves_the_mode() {
    let repo = fixture(
        "
        printf old.sh 1\\n2\\n3\\n4\\n5\\n6\\n7\\n8\\n9\\n
        commit base
        mv old.sh new.sh
        printf new.sh one\\n2\\n3\\n4\\n5\\n6\\n7\\n8\\nnine\\n
        chmod +x new.sh
        commit rename and edit
        ",
    );
    let target = oid(&repo, "HEAD");
    let part = lines(&repo, target, "new.sh", |_, text| {
        text == "1" || text == "one"
    });
    let (first, second) = split(&repo, &request(target, vec![part]));
    assert_eq!(
        repo.git(&["show", &format!("{first}:new.sh")]),
        "one\n2\n3\n4\n5\n6\n7\n8\n9\n"
    );
    assert_eq!(changed(&repo, first), ["new.sh", "old.sh"]);
    let mode = |rev: Oid| repo.git(&["ls-tree", "--format=%(objectmode)", &rev.to_string()]);
    assert_eq!(mode(first), "100644\n");
    assert_eq!(mode(second), "100755\n");
}

#[test]
fn an_empty_half_or_message_is_refused_and_changes_nothing() {
    let repo = fixture(MIDDLE);
    let target = oid(&repo, "HEAD~2");
    let everything = vec![
        whole(Some("a.txt"), Some("a.txt")),
        whole(None, Some("b.txt")),
    ];
    let before = state(&repo);
    let run = |request: &SplitRequest| open(&repo).split_commit(request).unwrap();
    assert_eq!(run(&request(target, Vec::new())), SplitOutcome::EmptyFirst);
    assert_eq!(run(&request(target, everything)), SplitOutcome::EmptySecond);
    let mut blank = request(target, vec![whole(None, Some("b.txt"))]);
    blank.first_message = SplitMessage::Text(" \n\n ".into());
    assert_eq!(run(&blank), SplitOutcome::EmptyMessage);
    assert_eq!(state(&repo), before);
}

#[test]
fn merges_foreign_commits_and_busy_repositories_are_refused() {
    let repo = fixture(
        "
        write a.txt a
        write b.txt b
        commit base
        switch -c topic
        write t.txt t
        commit topic
        switch main
        write m.txt m
        commit main
        git merge -q --no-ff -m merged topic
        switch -c other HEAD~1
        write o.txt o
        write p.txt p
        commit elsewhere
        switch main
        ",
    );
    let before = state(&repo);
    let engine = open(&repo);
    let merge = oid(&repo, "HEAD");
    assert_eq!(
        engine.split_commit(&request(merge, Vec::new())).unwrap(),
        SplitOutcome::IsMerge
    );
    let root = oid(&repo, "HEAD~2");
    let below = engine.split_commit(&request(root, vec![whole(None, Some("a.txt"))]));
    assert!(
        matches!(&below, Err(PlanError::ContainsMerges { merges }) if *merges == [merge]),
        "{below:?}"
    );
    let foreign = oid(&repo, "other");
    let elsewhere = engine.split_commit(&request(foreign, vec![whole(None, Some("o.txt"))]));
    assert!(
        matches!(elsewhere, Err(PlanError::NotAnAncestor { .. })),
        "{elsewhere:?}"
    );
    assert_eq!(state(&repo), before);

    repo.git(&["switch", "-q", "other"]);
    repo.write("m.txt", "different\n");
    repo.git(&["commit", "-qam", "conflicting"]);
    repo.write("m.txt", "again\n");
    repo.git(&["commit", "-qam", "again"]);
    let stopped = repo.git_output(&["revert", "--no-edit", "HEAD~1"]);
    assert!(!stopped.status.success());
    let busy = open(&repo)
        .split_commit(&request(foreign, vec![whole(None, Some("o.txt"))]))
        .unwrap();
    assert_eq!(busy, SplitOutcome::OperationInProgress);
}

#[test]
fn messages_keep_their_encoding_and_typed_ones_are_utf8() {
    let repo =
        fixture("write a.txt a\ncommit base\nwrite b.txt b\nwrite c.txt c\nadd b.txt\nadd c.txt");
    repo.git(&["config", "i18n.commitEncoding", "ISO-8859-1"]);
    let file = repo.home().join("latin-message");
    std::fs::write(&file, b"caf\xE9\n").unwrap();
    repo.git(&["commit", "-q", "-F", file.to_str().unwrap()]);
    let raw = |rev: Oid| {
        repo.git_output(&["cat-file", "commit", &rev.to_string()])
            .stdout
    };
    let mut split_request = request(oid(&repo, "HEAD"), vec![whole(None, Some("b.txt"))]);
    split_request.first_message = SplitMessage::Text("thé  \n\n\n# kept\n\n".into());
    let (first, second) = split(&repo, &split_request);

    let second = raw(second);
    assert!(second.ends_with(b"\nencoding ISO-8859-1\n\ncaf\xE9\n"));
    let first = String::from_utf8(raw(first)).unwrap();
    assert!(first.ends_with("\n\nthé\n\n# kept\n"), "{first}");
    assert!(!first.contains("encoding"), "{first}");
}

#[test]
fn every_new_commit_is_signed_when_commits_are_and_a_failing_signer_changes_nothing() {
    let repo = fixture(MIDDLE);
    let signer = repo.home().join("signer");
    let install = |script: &str| {
        std::fs::write(&signer, script).unwrap();
        let mode = std::os::unix::fs::PermissionsExt::from_mode(0o755);
        std::fs::set_permissions(&signer, mode).unwrap();
    };
    repo.git(&["config", "commit.gpgSign", "true"]);
    repo.git(&["config", "gpg.program", signer.to_str().unwrap()]);
    let target = oid(&repo, "HEAD~2");
    let half = || request(target, vec![whole(None, Some("b.txt"))]);

    install("#!/bin/sh\necho 'No pinentry' >&2\nexit 2\n");
    let before = state(&repo);
    let failed = open(&repo).split_commit(&half());
    assert!(
        matches!(failed, Err(PlanError::Git(GitError::Failed { .. }))),
        "{failed:?}"
    );
    assert_eq!(state(&repo), before);

    install(
        "#!/bin/sh\ncat >/dev/null\nprintf '\\n[GNUPG:] SIG_CREATED D\\n' >&2\n\
         printf -- '-----BEGIN PGP SIGNATURE-----\\nfake\\n-----END PGP SIGNATURE-----\\n'\n",
    );
    split(&repo, &half());
    for rev in ["HEAD", "HEAD~1", "HEAD~2", "HEAD~3"] {
        let commit = repo.git(&["cat-file", "commit", rev]);
        assert!(commit.contains("\ngpgsig "), "{rev}: {commit}");
    }
}

#[test]
fn notes_follow_and_another_worktree_on_the_branch_stays_clean() {
    let repo = fixture(MIDDLE);
    repo.git(&["config", "notes.rewriteRef", "refs/notes/commits"]);
    repo.git(&["notes", "add", "-m", "about the top", "HEAD"]);
    let other = repo.home().join("second-worktree");
    repo.git(&[
        "worktree",
        "add",
        "-q",
        "--force",
        other.to_str().unwrap(),
        "main",
    ]);
    split(
        &repo,
        &request(oid(&repo, "HEAD~2"), vec![whole(None, Some("b.txt"))]),
    );
    assert_eq!(repo.git(&["notes", "show", "HEAD"]), "about the top\n");
    assert_eq!(
        lycoris_testkit::porcelain_status(&other),
        Vec::new(),
        "the tip's tree is the same, so the other checkout has nothing to update"
    );
}

#[test]
fn a_shallow_clones_first_commit_is_not_taken_for_a_root() {
    let origin = fixture(MIDDLE);
    let clone = TestRepo::new();
    let url = format!("file://{}", origin.path().display());
    clone.git(&["fetch", "-q", "--depth=3", &url, "main"]);
    clone.git(&["reset", "-q", "--hard", "FETCH_HEAD"]);
    let target = oid(&clone, "HEAD~2");
    let before = clone.rev_parse("HEAD");
    let refused = open(&clone).split_commit(&request(target, vec![whole(None, Some("b.txt"))]));
    assert!(
        matches!(refused, Err(PlanError::Git(GitError::NotFound { .. }))),
        "{refused:?}"
    );
    assert_eq!(clone.rev_parse("HEAD"), before);
}

mod proptests {
    use std::fmt::Write as _;

    use lycoris_git::SplitOutcome;
    use proptest::prelude::*;

    use super::*;

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(16))]

        /// For any subset of files changed in a commit and any number of commits above it:
        /// - empty or full subsets refuse cleanly with `EmptyFirst`/`EmptySecond` and leave `HEAD` untouched;
        /// - proper non-empty subsets produce `second` whose tree equals the original commit's tree,
        ///   a new `HEAD` whose tree equals the old `HEAD`'s tree, and increase commit count by 1.
        #[test]
        fn split_commit_preserves_trees_and_above_commits_for_any_subset(
            mask in 0u8..16,
            above_count in 0usize..=3,
        ) {
            let mut script = String::from("write base.txt base\ncommit base\n");
            // Target commit changes 4 files: add f0, add f1, add f2, modify base.txt.
            script.push_str(
                "write f0.txt zero\nwrite f1.txt one\nwrite f2.txt two\nwrite base.txt changed\ncommit target\n",
            );
            for i in 0..above_count {
                writeln!(script, "write top{i}.txt top{i}\ncommit top{i}").unwrap();
            }
            let repo = TestRepo::script(&script);
            let head_before = oid(&repo, "HEAD");
            let head_tree_before = repo.rev_parse("HEAD^{tree}");
            let target_rev = if above_count == 0 {
                "HEAD".to_owned()
            } else {
                format!("HEAD~{above_count}")
            };
            let target = oid(&repo, &target_rev);
            let target_tree = repo.rev_parse(&format!("{target}^{{tree}}"));
            let count_before: usize = repo.git(&["rev-list", "--count", "HEAD"]).trim().parse().unwrap();

            let mut parts = Vec::new();
            if mask & 1 != 0 {
                parts.push(whole(None, Some("f0.txt")));
            }
            if mask & 2 != 0 {
                parts.push(whole(None, Some("f1.txt")));
            }
            if mask & 4 != 0 {
                parts.push(whole(None, Some("f2.txt")));
            }
            if mask & 8 != 0 {
                parts.push(whole(Some("base.txt"), Some("base.txt")));
            }

            let outcome = open(&repo).split_commit(&request(target, parts)).unwrap();
            if mask == 0 {
                prop_assert_eq!(outcome, SplitOutcome::EmptyFirst);
                prop_assert_eq!(oid(&repo, "HEAD"), head_before);
            } else if mask == 15 {
                prop_assert_eq!(outcome, SplitOutcome::EmptySecond);
                prop_assert_eq!(oid(&repo, "HEAD"), head_before);
            } else {
                let SplitOutcome::Done { first, second, head } = outcome else {
                    prop_assert!(false, "expected Done, got {outcome:?}");
                    return Ok(());
                };
                prop_assert_eq!(oid(&repo, "HEAD"), head);
                prop_assert_eq!(repo.rev_parse(&format!("{second}^{{tree}}")), target_tree);
                prop_assert_eq!(repo.rev_parse("HEAD^{tree}"), head_tree_before);
                prop_assert_eq!(repo.rev_parse(&format!("{second}^")), first.to_string());
                let count_after: usize = repo.git(&["rev-list", "--count", "HEAD"]).trim().parse().unwrap();
                prop_assert_eq!(count_after, count_before + 1);
            }
        }
    }
}
