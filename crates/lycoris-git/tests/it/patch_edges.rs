//! The edges of restoring a file from a commit and of patch files, with
//! git as the oracle: what a restore replaces always comes back on undo (an
//! untracked file, a binary file, a CRLF checkout, a conflict, a path renamed since); a
//! mailbox carries binary files, renames, CRLF content and empty commits over unchanged; a
//! mailbox that cannot start or stops halfway leaves `HEAD`, the index and every file exactly
//! as they were once aborted; undoing an applied patch refuses rather than overwrite work
//! done since; and a path or tool name never reaches git as an option or a shell.

use bstr::{BStr, BString};
use lycoris_git::{
    CaptureScope, DiffApplyOutcome, DiffTarget, DiffToolOutcome, ImportOutcome, IntegrationOutcome,
    Interrupt, Oid, OpKind, OpRecord, Operation, PatchKind, RestoreOutcome, UndoBlocked,
};
use lycoris_testkit::TestRepo;

use crate::oplog::{round_trip, state};
use crate::support::open;

/// Three commits on `main` over a base, each changing a different file, and a branch `old`
/// at the base (the series of `patches.rs`).
const SERIES: &str = "
    write a.txt one\\ntwo\\nthree
    write b.txt bee
    commit base
    branch old
    write a.txt one\\nTWO\\nthree
    commit second
    write b.txt bee\\nbuzz
    commit third
    write c.txt sea
    commit fourth
";

fn oid(repo: &TestRepo, rev: &str) -> Oid {
    repo.rev_parse(rev).parse().unwrap()
}

fn path(text: &str) -> &BStr {
    text.into()
}

/// `repo`'s commits `revs` (newest first) as one mailbox.
fn mailbox(repo: &TestRepo, revs: &[&str]) -> Vec<u8> {
    let commits: Vec<Oid> = revs.iter().map(|rev| oid(repo, rev)).collect();
    open(repo)
        .format_patch(&commits, &Interrupt::new())
        .unwrap()
}

/// Restores `file` from `commit` and checks the outcome, the working file and the index
/// against git; then undoes and redoes it through the oplog.
fn restore_round_trip(repo: &TestRepo, commit: Oid, file: &str) {
    let scope = CaptureScope::restore_file(file);
    round_trip(repo, OpKind::RestoreFile, &scope, |engine| {
        assert_eq!(
            engine.restore_path(commit, path(file)).unwrap(),
            RestoreOutcome::Restored
        );
        assert_eq!(
            repo.git(&["rev-parse", &format!(":0:{file}")]),
            repo.git(&["rev-parse", &format!("{commit}:{file}")]),
            "the index holds the commit's blob"
        );
        assert_eq!(
            repo.git(&["--literal-pathspecs", "diff", "--name-only", "--", file]),
            "",
            "the working file is the index's"
        );
    });
}

// ---- restore: nothing it replaces is lost ----

#[test]
fn restoring_over_an_untracked_file_is_undone_with_its_content() {
    let repo =
        TestRepo::script("write notes.txt kept\ncommit first\ngit rm -q notes.txt\ncommit removed");
    // The path exists again, but git does not track it: only the file itself holds the work.
    repo.write("notes.txt", "untracked work\n");
    assert_eq!(repo.git(&["status", "--porcelain"]), "?? notes.txt\n");
    restore_round_trip(&repo, oid(&repo, "HEAD~1"), "notes.txt");
    assert_eq!(repo.git(&["status", "--porcelain"]), "A  notes.txt\n");
}

#[test]
fn restoring_a_binary_file_writes_the_commits_bytes_and_is_undone() {
    let repo = TestRepo::new();
    // Every byte value, NUL and both line endings among them.
    let old: Vec<u8> = (0..=255u8).cycle().take(4096).collect();
    repo.write("blob.bin", &old);
    repo.run("commit first");
    let new: Vec<u8> = old.iter().rev().copied().collect();
    repo.write("blob.bin", &new);
    repo.run("commit second");
    repo.write("blob.bin", b"\0local\r\n\0");
    let first = oid(&repo, "HEAD~1");
    let scope = CaptureScope::restore_file("blob.bin");
    round_trip(&repo, OpKind::RestoreFile, &scope, |engine| {
        assert_eq!(
            engine.restore_path(first, path("blob.bin")).unwrap(),
            RestoreOutcome::Restored
        );
        assert_eq!(repo.read("blob.bin"), old, "byte for byte");
    });
}

#[test]
fn restoring_in_a_crlf_checkout_is_undone_byte_for_byte() {
    let repo = TestRepo::new();
    repo.git(&["config", "core.autocrlf", "true"]);
    repo.write("a.txt", "one\r\ntwo\r\n");
    repo.run("commit first");
    repo.write("a.txt", "one\r\nTWO\r\n");
    repo.run("commit second");
    assert_eq!(
        repo.git(&["ls-files", "--eol", "a.txt"])
            .split_whitespace()
            .take(2)
            .collect::<Vec<_>>(),
        ["i/lf", "w/crlf"],
        "LF in the repository, CRLF in the working tree"
    );
    repo.write("a.txt", "local\r\nedit\r\n");
    let first = oid(&repo, "HEAD~1");
    let scope = CaptureScope::restore_file("a.txt");
    round_trip(&repo, OpKind::RestoreFile, &scope, |engine| {
        assert_eq!(
            engine.restore_path(first, path("a.txt")).unwrap(),
            RestoreOutcome::Restored
        );
        assert_eq!(
            repo.read("a.txt"),
            b"one\r\ntwo\r\n",
            "checked out with the working tree's line endings"
        );
        assert_eq!(repo.git(&["status", "--porcelain"]), "M  a.txt\n");
    });
}

#[test]
fn restoring_a_conflicted_file_is_undone_back_to_its_conflict() {
    let repo = TestRepo::script(
        "write a.txt base\ncommit base\nbranch topic\nwrite a.txt ours\ncommit ours\n\
         switch topic\nwrite a.txt theirs\ncommit theirs\nswitch main\ngit! merge topic",
    );
    assert_eq!(
        repo.git(&["ls-files", "-s", "a.txt"]).lines().count(),
        3,
        "base, ours and theirs"
    );
    let ours = oid(&repo, "HEAD");
    let scope = CaptureScope::restore_file("a.txt");
    round_trip(&repo, OpKind::RestoreFile, &scope, |engine| {
        assert_eq!(
            engine.restore_path(ours, path("a.txt")).unwrap(),
            RestoreOutcome::Restored
        );
        assert_eq!(repo.git(&["diff", "--name-only", "--diff-filter=U"]), "");
        assert_eq!(
            repo.read("a.txt"),
            repo.git(&["show", "HEAD:a.txt"]).as_bytes()
        );
    });
    assert!(
        matches!(open(&repo).operation().unwrap(), Operation::Merge { .. }),
        "the merge is still in progress"
    );
}

#[test]
fn restoring_a_path_renamed_since_brings_the_old_file_back_beside_the_new_one() {
    let repo = TestRepo::script(
        "write old.txt first\\nversion\ncommit first\ngit mv old.txt new.txt\ncommit renamed",
    );
    repo.write("new.txt", "edited since\n");
    let first = oid(&repo, "HEAD~1");
    restore_round_trip(&repo, first, "old.txt");
    assert_eq!(
        repo.git(&["status", "--porcelain"]),
        " M new.txt\nA  old.txt\n",
        "the renamed file and its local edit are untouched"
    );
    assert_eq!(repo.read("new.txt"), b"edited since\n");
    // The new name did not exist in that commit: nothing to restore, nothing deleted.
    assert_eq!(
        open(&repo).restore_path(first, path("new.txt")).unwrap(),
        RestoreOutcome::NotInCommit
    );
    assert_eq!(repo.read("new.txt"), b"edited since\n");
}

// ---- mailboxes carry every kind of commit ----

#[test]
fn a_series_with_a_binary_file_and_a_rename_rebuilds_the_same_tree() {
    let repo = TestRepo::new();
    let logo: Vec<u8> = (0..=255u8).cycle().take(2048).collect();
    repo.write("logo.bin", &logo);
    repo.write("a.txt", "one\ntwo\nthree\nfour\nfive\n");
    repo.run("commit base\nbranch old");
    repo.write("logo.bin", logo.iter().rev().copied().collect::<Vec<u8>>());
    repo.run("commit Redraw the logo");
    repo.run("git mv a.txt b.txt");
    repo.write("b.txt", "one\ntwo\nthree\nfour\nFIVE\n");
    repo.run("commit Rename a to b");
    let patch = mailbox(&repo, &["HEAD", "HEAD~1"]);
    let engine = open(&repo);
    let summary = engine.patch_summary(&patch).unwrap();
    assert_eq!(summary.subjects, ["Redraw the logo", "Rename a to b"]);
    let logo_file = &summary.files[0];
    assert_eq!(
        (logo_file.path.as_slice(), logo_file.lines),
        (&b"logo.bin"[..], None)
    );
    assert_eq!(
        summary.touched_paths(),
        [
            BString::from("logo.bin"),
            BString::from("a.txt"),
            BString::from("b.txt")
        ],
        "both sides of the rename"
    );

    repo.git(&["switch", "-q", "old"]);
    let outcome = engine.import_patch(&patch, PatchKind::Mailbox).unwrap();
    assert!(
        matches!(
            outcome,
            ImportOutcome::Mailbox(IntegrationOutcome::Done { .. })
        ),
        "{outcome:?}"
    );
    assert_eq!(repo.rev_parse("old^{tree}"), repo.rev_parse("main^{tree}"));
}

/// A file committed with CRLF line endings (no conversion configured): its patch holds the
/// carriage returns, and `git am` would strip them (it treats a mailbox as mail) unless told
/// to keep them.
#[test]
fn a_mailbox_of_a_file_with_crlf_line_endings_applies_to_the_same_tree() {
    let repo = TestRepo::new();
    repo.write("a.txt", "one\r\ntwo\r\nthree\r\n");
    repo.run("commit base\nbranch old");
    repo.write("a.txt", "one\r\nTWO\r\nthree\r\n");
    repo.run("commit second");
    let patch = mailbox(&repo, &["HEAD"]);
    repo.git(&["switch", "-q", "old"]);
    let outcome = open(&repo)
        .import_patch(&patch, PatchKind::Mailbox)
        .unwrap();
    assert!(
        matches!(
            outcome,
            ImportOutcome::Mailbox(IntegrationOutcome::Done { .. })
        ),
        "{outcome:?}"
    );
    assert_eq!(repo.rev_parse("old^{tree}"), repo.rev_parse("main^{tree}"));
    assert_eq!(repo.read("a.txt"), b"one\r\nTWO\r\nthree\r\n");
}

/// A mailbox that went through mail has CRLF on every line, headers included: there the
/// carriage returns are transport, and stripping them (git's default) is right.
#[test]
fn a_mailbox_with_crlf_on_every_line_still_applies_to_an_lf_file() {
    let repo = TestRepo::script(SERIES);
    let patch = mailbox(&repo, &["HEAD~2"]);
    let mailed: Vec<u8> = String::from_utf8(patch)
        .unwrap()
        .replace('\n', "\r\n")
        .into();
    repo.git(&["switch", "-q", "old"]);
    let outcome = open(&repo)
        .import_patch(&mailed, PatchKind::Mailbox)
        .unwrap();
    assert!(
        matches!(
            outcome,
            ImportOutcome::Mailbox(IntegrationOutcome::Done { .. })
        ),
        "{outcome:?}"
    );
    assert_eq!(repo.read("a.txt"), b"one\nTWO\nthree\n");
}

#[test]
fn an_empty_commit_in_a_series_is_applied_as_an_empty_commit() {
    let repo = TestRepo::script("write a.txt one\ncommit base\nbranch old");
    repo.git(&["commit", "-q", "--allow-empty", "-m", "Mark the release"]);
    repo.run("write a.txt two\ncommit Change a");
    let patch = mailbox(&repo, &["HEAD", "HEAD~1"]);
    repo.git(&["switch", "-q", "old"]);
    let engine = open(&repo);
    let outcome = engine.import_patch(&patch, PatchKind::Mailbox).unwrap();
    assert!(
        matches!(
            outcome,
            ImportOutcome::Mailbox(IntegrationOutcome::Done { .. })
        ),
        "{outcome:?}"
    );
    assert_eq!(engine.operation().unwrap(), Operation::None);
    assert_eq!(
        repo.git(&["log", "--format=%s", "main~2..old"]),
        "Change a\nMark the release\n"
    );
    assert_eq!(repo.rev_parse("old^{tree}"), repo.rev_parse("main^{tree}"));
}

/// A merge has no patch of its own. Selecting one must not export some other commit in its
/// place (what `format-patch -1 <merge>` does: it walks on to the first commit that is not a
/// merge).
#[test]
fn merge_commits_alone_make_no_patch() {
    let repo = TestRepo::script(
        "write a.txt one\ncommit base\nbranch topic\nwrite b.txt bee\ncommit on main\n\
         switch topic\nwrite c.txt sea\ncommit on topic\nswitch main\ngit merge -q --no-edit topic",
    );
    assert_eq!(mailbox(&repo, &["HEAD"]), Vec::<u8>::new());
    // Beside other commits it is left out, and they are exported as themselves.
    let both = mailbox(&repo, &["HEAD", "HEAD~1"]);
    let summary = open(&repo).patch_summary(&both).unwrap();
    assert_eq!(summary.subjects, ["on main"]);
    assert_eq!(
        String::from_utf8(mailbox(&repo, &["HEAD~1"])).unwrap(),
        repo.git(&["format-patch", "--stdout", "-1", "HEAD~1"]),
        "one ordinary commit is still exactly `format-patch -1`"
    );
}

/// A mailbox of nothing but an empty commit has no diff at all: it is still previewed (its
/// subject, no files) and applied as that commit.
#[test]
fn a_mailbox_of_only_an_empty_commit_is_previewed_and_applied() {
    let repo = TestRepo::script("write a.txt one\ncommit base\nbranch old");
    repo.git(&["commit", "-q", "--allow-empty", "-m", "Mark the release"]);
    let patch = mailbox(&repo, &["HEAD"]);
    repo.git(&["switch", "-q", "old"]);
    let engine = open(&repo);
    let summary = engine.patch_summary(&patch).unwrap();
    assert_eq!(summary.kind, PatchKind::Mailbox);
    assert_eq!(summary.subjects, ["Mark the release"]);
    assert_eq!(summary.files, []);
    let outcome = engine.import_patch(&patch, PatchKind::Mailbox).unwrap();
    assert!(
        matches!(
            outcome,
            ImportOutcome::Mailbox(IntegrationOutcome::Done { .. })
        ),
        "{outcome:?}"
    );
    assert_eq!(
        repo.git(&["log", "--format=%s", "main~1..old"]),
        "Mark the release\n"
    );
    // Text that is neither mail nor a diff is still not a patch.
    assert!(engine.patch_summary(b"just some notes\n").is_err());
}

/// The preview lists the subjects the commits will have: `format-patch` encodes a subject
/// that is not ASCII for mail and folds it, and a message body may quote a `Subject:` line.
#[test]
fn the_preview_reads_subjects_as_the_commits_will_have_them() {
    let repo = TestRepo::script("write a.txt one\ncommit base\nbranch old");
    let subject = "Gr\u{f6}\u{df}e \u{1f389} of the header: a subject long enough that the mail header is folded twice";
    repo.write("a.txt", "two\n");
    repo.git(&["add", "-A"]);
    repo.git(&[
        "commit",
        "-q",
        "-m",
        subject,
        "-m",
        "The mail said:\nSubject: quoted from another mail\nFrom there on it is body text.",
    ]);
    let patch = mailbox(&repo, &["HEAD"]);
    repo.git(&["switch", "-q", "old"]);
    let engine = open(&repo);
    assert_eq!(engine.patch_summary(&patch).unwrap().subjects, [subject]);
    engine.import_patch(&patch, PatchKind::Mailbox).unwrap();
    assert_eq!(
        repo.git(&["log", "-1", "--format=%s", "old"]).trim_end(),
        subject,
        "and that is the subject git gives the commit"
    );
}

// ---- a mailbox that cannot start, or stops, gives everything back ----

/// Staged changes: `git am` refuses, but only after it has set its state up, and continuing
/// from there would commit the staged changes under the patch's message. The engine refuses
/// before git starts.
#[test]
fn a_mailbox_over_staged_changes_is_refused_before_it_starts() {
    let repo = TestRepo::script(SERIES);
    let patch = mailbox(&repo, &["HEAD", "HEAD~1", "HEAD~2"]);
    repo.git(&["switch", "-q", "old"]);
    repo.write("b.txt", "bee\nstaged work\n");
    repo.git(&["add", "b.txt"]);
    repo.write("notes.txt", "untracked\n");
    let before = state(&repo);
    let engine = open(&repo);
    let outcome = engine.import_patch(&patch, PatchKind::Mailbox).unwrap();
    assert_eq!(
        outcome,
        ImportOutcome::Mailbox(IntegrationOutcome::WouldOverwrite {
            paths: vec![BString::from("b.txt")],
        })
    );
    assert_eq!(
        engine.operation().unwrap(),
        Operation::None,
        "no `am` left in progress"
    );
    assert_eq!(state(&repo), before, "nothing changed");
}

/// git would stop here with `am` in progress and nothing to continue;
/// the engine refuses before git starts and names the file.
#[test]
fn a_mailbox_over_an_unstaged_edit_of_its_file_is_refused_before_it_starts() {
    let repo = TestRepo::script(SERIES);
    let patch = mailbox(&repo, &["HEAD~2"]);
    repo.git(&["switch", "-q", "old"]);
    repo.write("a.txt", "one\ntwo\nthree\nlocal work\n");
    let before = state(&repo);
    let engine = open(&repo);
    let outcome = engine.import_patch(&patch, PatchKind::Mailbox).unwrap();
    assert_eq!(
        outcome,
        ImportOutcome::Mailbox(IntegrationOutcome::WouldOverwrite {
            paths: vec![BString::from("a.txt")],
        })
    );
    assert_eq!(
        engine.operation().unwrap(),
        Operation::None,
        "no `am` left in progress"
    );
    assert_eq!(state(&repo), before, "nothing changed");
}

/// Local work on files the mailbox does not touch is no reason to refuse: it applies, and
/// the work is as it was.
#[test]
fn a_mailbox_over_local_changes_to_other_files_applies_and_keeps_them() {
    let repo = TestRepo::script(SERIES);
    let patch = mailbox(&repo, &["HEAD~2"]);
    assert_eq!(
        repo.git(&["show", "--format=", "--name-only", "HEAD~2"]),
        "a.txt\n",
        "the patch touches a.txt alone"
    );
    repo.git(&["switch", "-q", "old"]);
    repo.write("b.txt", "bee\nlocal work\n");
    repo.write("notes.txt", "untracked\n");
    let head = oid(&repo, "HEAD");
    let engine = open(&repo);
    let outcome = engine.import_patch(&patch, PatchKind::Mailbox).unwrap();
    assert!(
        matches!(
            outcome,
            ImportOutcome::Mailbox(IntegrationOutcome::Done { .. })
        ),
        "{outcome:?}"
    );
    assert_eq!(oid(&repo, "HEAD~1"), head, "one commit was added");
    assert_eq!(repo.read("b.txt"), b"bee\nlocal work\n");
    assert_eq!(repo.read("notes.txt"), b"untracked\n");
}

/// An untracked file where the mailbox creates one is local work in the way too.
#[test]
fn a_mailbox_over_an_untracked_file_it_would_create_is_refused_before_it_starts() {
    let repo = TestRepo::script(
        "write a.txt one\ncommit base\nbranch old\nwrite new.txt made\ncommit added",
    );
    let patch = mailbox(&repo, &["HEAD"]);
    repo.git(&["switch", "-q", "old"]);
    repo.write("new.txt", "mine\n");
    let before = state(&repo);
    let engine = open(&repo);
    let outcome = engine.import_patch(&patch, PatchKind::Mailbox).unwrap();
    assert_eq!(
        outcome,
        ImportOutcome::Mailbox(IntegrationOutcome::WouldOverwrite {
            paths: vec![BString::from("new.txt")],
        })
    );
    assert_eq!(engine.operation().unwrap(), Operation::None);
    assert_eq!(state(&repo), before, "nothing changed");
}

/// The first patch lands, the second conflicts: `HEAD` has moved, and the start of the
/// operation is the commit before the first patch, not `HEAD`.
#[test]
fn a_series_that_stops_on_its_second_patch_remembers_where_it_started() {
    let repo = TestRepo::script(SERIES);
    let patch = mailbox(&repo, &["HEAD", "HEAD~1", "HEAD~2"]);
    repo.git(&["switch", "-q", "old"]);
    repo.run("write b.txt other\ncommit clash");
    repo.write("notes.txt", "untracked\n");
    let head = repo.rev_parse("HEAD");
    let before = state(&repo);
    let engine = open(&repo);

    let outcome = engine.import_patch(&patch, PatchKind::Mailbox).unwrap();
    assert_eq!(
        outcome,
        ImportOutcome::Mailbox(IntegrationOutcome::Stopped {
            operation: Operation::ApplyMailbox,
            conflicts: vec![BString::from("b.txt")],
        })
    );
    assert_eq!(
        repo.git(&["log", "--format=%s", &format!("{head}..HEAD")]),
        "second\n",
        "the first patch is committed"
    );
    assert_eq!(
        engine.operation_origin().unwrap(),
        Some(head.parse().unwrap()),
        "the series started before its first patch"
    );

    engine.abort_operation().unwrap();
    assert_eq!(engine.operation().unwrap(), Operation::None);
    assert_eq!(
        repo.rev_parse("HEAD"),
        head,
        "the whole series is taken back"
    );
    assert_eq!(state(&repo), before, "abort leaves everything as before");
}

#[test]
fn a_patch_for_a_file_deleted_here_stops_and_abort_returns_exactly() {
    let repo = TestRepo::script(SERIES);
    let patch = mailbox(&repo, &["HEAD~2"]);
    repo.git(&["switch", "-q", "old"]);
    repo.run("git rm -q a.txt\ncommit gone");
    let before = state(&repo);
    let engine = open(&repo);
    let outcome = engine.import_patch(&patch, PatchKind::Mailbox).unwrap();
    assert_eq!(
        outcome,
        ImportOutcome::Mailbox(IntegrationOutcome::Stopped {
            operation: Operation::ApplyMailbox,
            conflicts: vec![BString::from("a.txt")],
        }),
        "changed there, deleted here: a conflict to resolve"
    );
    engine.abort_operation().unwrap();
    assert_eq!(state(&repo), before, "abort leaves everything as before");

    // The same change as a plain diff has no commit to merge from: git refuses it whole
    // (the file is not in the index) and nothing changes.
    let diff = repo.git(&["diff", "main~3", "main~2"]);
    let outcome = engine
        .import_patch(diff.as_bytes(), PatchKind::Diff)
        .unwrap();
    assert!(
        matches!(
            outcome,
            ImportOutcome::Diff(DiffApplyOutcome::Rejected { .. })
        ),
        "{outcome:?}"
    );
    assert_eq!(state(&repo), before, "nothing changed");
}

/// A plain diff that renames a file removes the old path: undo has to bring it back, so the
/// old path belongs to what is recorded. (`git apply --numstat` names only the new path.)
#[test]
fn a_diff_that_renames_a_file_is_undone_with_the_old_file_back() {
    let repo = TestRepo::new();
    repo.write("a.txt", "one\ntwo\nthree\nfour\nfive\n");
    repo.run("commit base\nbranch old");
    repo.run("git mv a.txt b.txt");
    repo.write("b.txt", "one\ntwo\nthree\nfour\nFIVE\n");
    repo.run("commit Rename a to b");
    let diff = repo.git(&["diff", "-M", "old", "main"]);
    repo.git(&["switch", "-q", "old"]);
    let touched = open(&repo)
        .patch_summary(diff.as_bytes())
        .unwrap()
        .touched_paths();
    assert_eq!(touched, [BString::from("a.txt"), BString::from("b.txt")]);
    round_trip(
        &repo,
        OpKind::ApplyPatch,
        &CaptureScope::apply_patch(touched),
        |engine| {
            let outcome = engine
                .import_patch(diff.as_bytes(), PatchKind::Diff)
                .unwrap();
            assert_eq!(outcome, ImportOutcome::Diff(DiffApplyOutcome::Applied));
            assert_eq!(repo.git(&["status", "--porcelain"]), "R  a.txt -> b.txt\n");
        },
    );
}

#[test]
fn a_diff_over_an_unstaged_edit_of_its_file_is_rejected_and_changes_nothing() {
    let repo = TestRepo::script(SERIES);
    let diff = repo.git(&["diff", "HEAD~3", "HEAD~2"]);
    repo.git(&["switch", "-q", "old"]);
    repo.write("a.txt", "one\ntwo\nthree\nlocal work\n");
    let before = state(&repo);
    let outcome = open(&repo)
        .import_patch(diff.as_bytes(), PatchKind::Diff)
        .unwrap();
    assert!(
        matches!(
            outcome,
            ImportOutcome::Diff(DiffApplyOutcome::Rejected { .. })
        ),
        "{outcome:?}"
    );
    assert_eq!(state(&repo), before, "nothing changed");
}

// ---- undo never overwrites work done since ----

#[test]
fn undoing_an_applied_mailbox_refuses_over_an_edit_made_since() {
    let repo = TestRepo::script(SERIES);
    let patch = mailbox(&repo, &["HEAD", "HEAD~1", "HEAD~2"]);
    repo.git(&["switch", "-q", "old"]);
    let engine = open(&repo);
    let record = engine
        .capture(OpKind::ApplyPatch, &CaptureScope::new())
        .unwrap();
    let mut record = OpRecord::decode(&record.encode()).unwrap();
    let outcome = engine.import_patch(&patch, PatchKind::Mailbox).unwrap();
    assert!(matches!(
        outcome,
        ImportOutcome::Mailbox(IntegrationOutcome::Done { .. })
    ));
    engine.finish_capture(&mut record).unwrap();

    // Work on a file the series changed: going back would have to overwrite it.
    repo.write("a.txt", "one\nTWO\nthree\nwork since\n");
    let after = state(&repo);
    match engine.plan_undo(&record) {
        Err(UndoBlocked::LocalChanges { paths }) => {
            assert_eq!(paths, [BString::from("a.txt")]);
        }
        other => panic!("the undo must be refused for a.txt, got {other:?}"),
    }
    assert_eq!(state(&repo), after, "nothing was touched");

    // An edit elsewhere is carried across the undo (`reset --keep`).
    repo.git(&["checkout", "-q", "--", "a.txt"]);
    repo.write("local.txt", "mine\n");
    let plan = engine.plan_undo(&record).unwrap();
    engine.run_undo(&plan).unwrap();
    assert_eq!(repo.rev_parse("HEAD"), repo.rev_parse("main~3"));
    assert_eq!(repo.read("local.txt"), b"mine\n");
}

// ---- nothing reaches git as an option, or a shell ----

#[test]
fn a_file_named_like_an_option_is_restored_and_diffed_as_a_file() {
    let repo = TestRepo::new();
    repo.write("-x", "first\n");
    repo.write("--output=owned.txt", "first\n");
    repo.git(&["add", "--", "-x", "--output=owned.txt"]);
    repo.run("commit first");
    repo.write("-x", "second\n");
    repo.write("--output=owned.txt", "second\n");
    repo.git(&["add", "--", "-x", "--output=owned.txt"]);
    repo.run("commit second");
    let first = oid(&repo, "HEAD~1");
    let engine = open(&repo);
    for file in ["-x", "--output=owned.txt"] {
        assert_eq!(
            engine.restore_path(first, path(file)).unwrap(),
            RestoreOutcome::Restored
        );
        assert_eq!(repo.read(file), b"first\n");
    }
    assert!(!repo.path().join("owned.txt").exists());

    // The diff tool gets the file, and only the file.
    let log = repo.home().join("difftool.log");
    let command = format!("printf '%s\\n' \"$MERGED\" >> '{}'", log.display());
    repo.git(&["config", "difftool.fake.cmd", &command]);
    let outcome = engine
        .run_diff_tool("fake", &DiffTarget::Staged, path("-x"), &Interrupt::new())
        .unwrap();
    assert_eq!(outcome, DiffToolOutcome::Closed);
    assert_eq!(std::fs::read_to_string(&log).unwrap(), "-x\n");
    assert!(!repo.path().join("owned.txt").exists());
}

#[test]
fn a_diff_tool_setting_with_shell_syntax_never_runs() {
    let repo = TestRepo::script("write a.txt one\ncommit first\nwrite a.txt two");
    let marker = repo.home().join("owned");
    let engine = open(&repo);
    for tool in [
        format!("meld; touch {}", marker.display()),
        format!("$(touch {})", marker.display()),
        format!("`touch {}`", marker.display()),
        format!("meld && touch {}", marker.display()),
        "meld --help".to_owned(),
        "../../bin/sh".to_owned(),
        ".hidden".to_owned(),
        String::new(),
    ] {
        let outcome = engine
            .run_diff_tool(
                &tool,
                &DiffTarget::Unstaged,
                path("a.txt"),
                &Interrupt::new(),
            )
            .unwrap();
        assert!(
            matches!(outcome, DiffToolOutcome::Failed { code: None, .. }),
            "{tool:?} must be refused before git runs: {outcome:?}"
        );
    }
    assert!(!marker.exists(), "nothing ran");
    let logged = lycoris_git::command_log().entries();
    assert!(
        !logged
            .iter()
            .any(|entry| entry.line.contains("difftool") && entry.line.contains("touch")),
        "git was never started with such a tool"
    );
}

/// A file whose name is a pattern to git (`*.txt`, `:(top)a.txt`) is restored as that one
/// file: nothing else the pattern would match is touched.
#[test]
fn a_file_named_like_a_pattern_restores_only_itself() {
    let repo = TestRepo::new();
    for name in ["*.txt", ":(top)a.txt", "a.txt", "b.txt"] {
        repo.write(name, "old\n");
    }
    repo.run("commit first");
    for name in ["*.txt", ":(top)a.txt", "a.txt", "b.txt"] {
        repo.write(name, "new\n");
    }
    repo.run("commit second");
    for name in ["*.txt", ":(top)a.txt", "a.txt", "b.txt"] {
        repo.write(name, "local\n");
    }
    let first = oid(&repo, "HEAD~1");
    for name in ["*.txt", ":(top)a.txt"] {
        restore_round_trip(&repo, first, name);
        assert_eq!(repo.read("a.txt"), b"local\n", "after restoring {name}");
        assert_eq!(repo.read("b.txt"), b"local\n", "after restoring {name}");
    }
}
