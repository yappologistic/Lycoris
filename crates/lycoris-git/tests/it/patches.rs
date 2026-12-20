//! Restoring a file from a commit and patch files, with git as the oracle:
//! the restored content equals `git show`, a series made by `format_patch` rebuilds the same
//! tree through `git am`, and every restore and apply is undone and redone exactly through
//! the oplog (`OpKind::RestoreFile`, `OpKind::ApplyPatch`).

use bstr::{BStr, BString};
use lycoris_git::{
    CaptureScope, DiffApplyOutcome, DiffTarget, DiffToolOutcome, ImportOutcome, IntegrationOutcome,
    Interrupt, Oid, OpKind, Operation, PatchFile, PatchKind, RestoreOutcome,
};
use lycoris_testkit::TestRepo;

use crate::oplog::{round_trip, state};
use crate::support::open;

/// Three commits on `main` over a base, each changing a different file, and a branch `old`
/// at the base.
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

// ---- restore ----

#[test]
fn restoring_a_file_writes_the_commits_version_to_index_and_worktree() {
    let repo = TestRepo::script(SERIES);
    repo.write("a.txt", "local edit\n");
    let base = oid(&repo, "HEAD~3");
    let outcome = open(&repo).restore_path(base, path("a.txt")).unwrap();
    assert_eq!(outcome, RestoreOutcome::Restored);
    let expected = repo.git(&["show", &format!("{base}:a.txt")]);
    assert_eq!(String::from_utf8(repo.read("a.txt")).unwrap(), expected);
    assert_eq!(
        repo.git(&["rev-parse", ":a.txt"]),
        repo.git(&["rev-parse", &format!("{base}:a.txt")]),
        "the index holds the commit's blob"
    );
    assert_eq!(repo.git(&["status", "--porcelain"]), "M  a.txt\n");
}

#[test]
fn restoring_a_file_the_commit_lacks_changes_nothing() {
    let repo = TestRepo::script(SERIES);
    let before = state(&repo);
    let base = oid(&repo, "HEAD~3");
    let outcome = open(&repo).restore_path(base, path("c.txt")).unwrap();
    assert_eq!(outcome, RestoreOutcome::NotInCommit);
    // A directory is not a file either.
    repo.run("mkdir dir\nwrite dir/x.txt x\ncommit dir");
    let head = oid(&repo, "HEAD");
    let after_commit = state(&repo);
    assert_eq!(
        open(&repo).restore_path(head, path("dir")).unwrap(),
        RestoreOutcome::NotInCommit
    );
    assert_eq!(state(&repo), after_commit);
    assert_ne!(before, after_commit);
}

#[test]
fn restoring_a_file_is_undone_and_redone() {
    let repo = TestRepo::script(SERIES);
    // Staged and unstaged edits both come back on undo.
    repo.write("a.txt", "staged\n");
    repo.git(&["add", "a.txt"]);
    repo.write("a.txt", "staged\nand not\n");
    let base = oid(&repo, "HEAD~3");
    round_trip(
        &repo,
        OpKind::RestoreFile,
        &CaptureScope::restore_file("a.txt"),
        |engine| {
            assert_eq!(
                engine.restore_path(base, path("a.txt")).unwrap(),
                RestoreOutcome::Restored
            );
        },
    );
}

// ---- format-patch ----

#[test]
fn a_series_of_three_commits_rebuilds_the_same_tree_with_git_am() {
    let repo = TestRepo::script(SERIES);
    let engine = open(&repo);
    // Newest first, as History lists them.
    let commits = [
        oid(&repo, "HEAD"),
        oid(&repo, "HEAD~1"),
        oid(&repo, "HEAD~2"),
    ];
    let mailbox = engine.format_patch(&commits, &Interrupt::new()).unwrap();
    let summary = engine.patch_summary(&mailbox).unwrap();
    assert_eq!(summary.kind, PatchKind::Mailbox);
    assert_eq!(summary.subjects, ["second", "third", "fourth"]);

    repo.git(&["switch", "-q", "old"]);
    let outcome = engine.import_patch(&mailbox, PatchKind::Mailbox).unwrap();
    assert!(
        matches!(
            outcome,
            ImportOutcome::Mailbox(IntegrationOutcome::Done { .. })
        ),
        "{outcome:?}"
    );
    assert_eq!(
        repo.rev_parse("old^{tree}"),
        repo.rev_parse("main^{tree}"),
        "the same tree"
    );
    assert_eq!(
        repo.git(&["log", "--format=%s", "main~3..old"]),
        "fourth\nthird\nsecond\n"
    );
}

#[test]
fn one_commit_is_formatted_alone_and_none_is_empty() {
    let repo = TestRepo::script(SERIES);
    let engine = open(&repo);
    let one = engine
        .format_patch(&[oid(&repo, "HEAD~1")], &Interrupt::new())
        .unwrap();
    assert_eq!(engine.patch_summary(&one).unwrap().subjects, ["third"]);
    assert_eq!(
        engine.format_patch(&[], &Interrupt::new()).unwrap(),
        Vec::<u8>::new()
    );
}

#[test]
fn the_summary_lists_files_with_line_counts() {
    let repo = TestRepo::script(SERIES);
    let engine = open(&repo);
    let diff = repo.git(&["diff", "HEAD~3", "HEAD"]);
    let summary = engine.patch_summary(diff.as_bytes()).unwrap();
    assert_eq!(summary.kind, PatchKind::Diff);
    assert_eq!(summary.subjects, Vec::<String>::new());
    let file = |name: &str, lines| PatchFile {
        path: BString::from(name),
        old_path: None,
        lines: Some(lines),
    };
    assert_eq!(
        summary.files,
        [
            file("a.txt", (1, 1)),
            file("b.txt", (1, 0)),
            file("c.txt", (1, 0))
        ]
    );
    assert!(engine.patch_summary(b"not a patch at all\n").is_err());
}

// ---- apply ----

#[test]
fn applying_a_mailbox_is_undone_back_to_the_old_head() {
    let repo = TestRepo::script(SERIES);
    let engine = open(&repo);
    let mailbox = engine
        .format_patch(
            &[oid(&repo, "HEAD"), oid(&repo, "HEAD~1")],
            &Interrupt::new(),
        )
        .unwrap();
    repo.git(&["switch", "-q", "old"]);
    // An unrelated local change survives both directions (`reset --keep`).
    repo.write("local.txt", "mine\n");
    round_trip(&repo, OpKind::ApplyPatch, &CaptureScope::new(), |engine| {
        let outcome = engine.import_patch(&mailbox, PatchKind::Mailbox).unwrap();
        assert!(matches!(
            outcome,
            ImportOutcome::Mailbox(IntegrationOutcome::Done { .. })
        ));
    });
}

#[test]
fn applying_a_plain_diff_stages_it_and_is_undone() {
    let repo = TestRepo::script(SERIES);
    let engine = open(&repo);
    let diff = repo.git(&["diff", "HEAD~3", "HEAD"]);
    repo.git(&["switch", "-q", "old"]);
    repo.write("local.txt", "mine\n");
    let summary = engine.patch_summary(diff.as_bytes()).unwrap();
    let scope = CaptureScope::apply_patch(summary.touched_paths());
    round_trip(&repo, OpKind::ApplyPatch, &scope, |engine| {
        let outcome = engine
            .import_patch(diff.as_bytes(), PatchKind::Diff)
            .unwrap();
        assert_eq!(outcome, ImportOutcome::Diff(DiffApplyOutcome::Applied));
        assert_eq!(
            repo.git(&["write-tree"]),
            repo.rev_parse("main^{tree}") + "\n",
            "the index equals main's tree"
        );
    });
}

#[test]
fn a_conflicting_mailbox_stops_and_abort_restores_head() {
    let repo = TestRepo::script(SERIES);
    let engine = open(&repo);
    let mailbox = engine
        .format_patch(&[oid(&repo, "HEAD~2")], &Interrupt::new())
        .unwrap();
    repo.git(&["switch", "-q", "old"]);
    repo.run("write a.txt one\\nother\\nthree\ncommit clash");
    let head = repo.rev_parse("HEAD");
    let before = state(&repo);

    let outcome = engine.import_patch(&mailbox, PatchKind::Mailbox).unwrap();
    let ImportOutcome::Mailbox(IntegrationOutcome::Stopped {
        operation,
        conflicts,
    }) = outcome
    else {
        panic!("expected a stop, got {outcome:?}");
    };
    assert_eq!(operation, Operation::ApplyMailbox);
    assert_eq!(conflicts, [BString::from("a.txt")]);
    assert_eq!(
        engine.operation_origin().unwrap(),
        Some(head.parse().unwrap())
    );

    engine.abort_operation().unwrap();
    assert_eq!(engine.operation().unwrap(), Operation::None);
    assert_eq!(repo.rev_parse("HEAD"), head);
    assert_eq!(state(&repo), before, "abort leaves everything as before");
}

#[test]
fn a_conflicting_plain_diff_leaves_conflicts_and_is_undone() {
    let repo = TestRepo::script(SERIES);
    let engine = open(&repo);
    let diff = repo.git(&["diff", "HEAD~3", "HEAD~2"]);
    repo.git(&["switch", "-q", "old"]);
    repo.run("write a.txt one\\nother\\nthree\ncommit clash");
    let summary = engine.patch_summary(diff.as_bytes()).unwrap();
    let scope = CaptureScope::apply_patch(summary.touched_paths());
    round_trip(&repo, OpKind::ApplyPatch, &scope, |engine| {
        let outcome = engine
            .import_patch(diff.as_bytes(), PatchKind::Diff)
            .unwrap();
        assert_eq!(
            outcome,
            ImportOutcome::Diff(DiffApplyOutcome::Conflicted {
                paths: vec![BString::from("a.txt")],
            })
        );
    });
}

#[test]
fn a_diff_that_does_not_apply_is_rejected_and_changes_nothing() {
    let repo = TestRepo::script(SERIES);
    let engine = open(&repo);
    let before = state(&repo);
    let patch = b"diff --git a/missing.txt b/missing.txt\n--- a/missing.txt\n+++ b/missing.txt\n@@ -1 +1 @@\n-gone\n+here\n";
    let outcome = engine.import_patch(patch, PatchKind::Diff).unwrap();
    let ImportOutcome::Diff(DiffApplyOutcome::Rejected { message }) = outcome else {
        panic!("expected a refusal, got {outcome:?}");
    };
    assert!(message.contains("missing.txt"), "{message}");
    assert_eq!(state(&repo), before);
}

#[test]
fn applied_patch_kinds_have_stable_names() {
    for kind in [OpKind::RestoreFile, OpKind::ApplyPatch] {
        assert!(OpKind::ALL.contains(&kind));
        assert_eq!(OpKind::from_name(kind.name()), Some(kind));
    }
    assert_eq!(OpKind::RestoreFile.name(), "restore-file");
    assert_eq!(OpKind::ApplyPatch.name(), "apply-patch");
}

// ---- diff tool ----

/// Sets up a diff tool `fake` that appends its arguments' contents to `log.txt` beside the
/// repository: `<old side>|<new side>|<path>`.
fn fake_tool(repo: &TestRepo) -> std::path::PathBuf {
    let log = repo.home().join("difftool.log");
    let command = format!(
        "printf '%s|%s|%s\\n' \"$(cat \"$LOCAL\")\" \"$(cat \"$REMOTE\")\" \"$MERGED\" >> '{}'",
        log.display()
    );
    repo.git(&["config", "difftool.fake.cmd", &command]);
    log
}

#[test]
fn the_diff_tool_gets_the_sides_of_the_diff_on_screen() {
    let repo = TestRepo::script(SERIES);
    let log = fake_tool(&repo);
    let engine = open(&repo);
    let run = |target: &DiffTarget, file: &str| {
        engine
            .run_diff_tool("fake", target, path(file), &Interrupt::new())
            .unwrap()
    };

    // A commit against its parent.
    assert_eq!(
        run(&DiffTarget::Commit(oid(&repo, "HEAD~1")), "b.txt"),
        DiffToolOutcome::Closed
    );
    // Staged, then unstaged changes.
    repo.write("b.txt", "staged\n");
    repo.git(&["add", "b.txt"]);
    repo.write("b.txt", "unstaged\n");
    assert_eq!(run(&DiffTarget::Staged, "b.txt"), DiffToolOutcome::Closed);
    assert_eq!(run(&DiffTarget::Unstaged, "b.txt"), DiffToolOutcome::Closed);
    // Two commits.
    let range = DiffTarget::Range {
        from: oid(&repo, "HEAD~3"),
        to: oid(&repo, "HEAD"),
    };
    assert_eq!(run(&range, "a.txt"), DiffToolOutcome::Closed);
    assert_eq!(
        std::fs::read_to_string(&log).unwrap(),
        "bee|bee\nbuzz|b.txt\n\
         bee\nbuzz|staged|b.txt\n\
         staged|unstaged|b.txt\n\
         one\ntwo\nthree|one\nTWO\nthree|a.txt\n"
    );
    let logged = lycoris_git::command_log().entries();
    assert!(
        logged.iter().any(|entry| entry
            .line
            .contains("difftool --no-prompt --tool=fake --cached -- b.txt")),
        "the process log shows the run"
    );
}

#[test]
fn the_diff_tool_refuses_what_it_cannot_open() {
    let repo = TestRepo::script(SERIES);
    let log = fake_tool(&repo);
    let engine = open(&repo);
    let untracked = DiffTarget::Untracked {
        path: BString::from("new.txt"),
    };
    repo.write("new.txt", "new\n");
    let outcome = engine
        .run_diff_tool("fake", &untracked, path("new.txt"), &Interrupt::new())
        .unwrap();
    assert_eq!(outcome, DiffToolOutcome::Unsupported);
    let outcome = engine
        .run_diff_tool(
            "../evil",
            &DiffTarget::Unstaged,
            path("a.txt"),
            &Interrupt::new(),
        )
        .unwrap();
    assert!(matches!(
        outcome,
        DiffToolOutcome::Failed { code: None, .. }
    ));
    repo.write("a.txt", "changed\n");
    let outcome = engine
        .run_diff_tool(
            "nosuchtool",
            &DiffTarget::Unstaged,
            path("a.txt"),
            &Interrupt::new(),
        )
        .unwrap();
    let DiffToolOutcome::Failed { message, .. } = outcome else {
        panic!("expected a failure, got {outcome:?}");
    };
    assert_eq!(
        message,
        Some(BString::from(
            "error: difftool.nosuchtool.cmd not set for tool 'nosuchtool'"
        ))
    );
    assert!(!log.exists(), "the fake tool never ran");
}

// ---- signing key ----

#[test]
fn the_signing_key_is_named_from_git_config() {
    use lycoris_git::SigningKey;
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let engine = || open(&repo);
    assert_eq!(engine().signing_key().unwrap(), None, "nothing configured");

    repo.git(&["config", "user.signingKey", "0x3262EFF25BA0D270"]);
    assert_eq!(
        engine().signing_key().unwrap(),
        Some(SigningKey::OpenPgp("0x3262EFF25BA0D270".to_owned()))
    );

    let line = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIGnV ada@laptop";
    repo.git(&["config", "gpg.format", "ssh"]);
    repo.git(&["config", "user.signingKey", &format!("key::{line}")]);
    assert_eq!(
        engine().signing_key().unwrap(),
        Some(SigningKey::Ssh(line.to_owned()))
    );

    // A private key path finds the public key beside it; `~` is expanded as git does.
    let ssh = repo.home().join(".ssh");
    std::fs::create_dir_all(&ssh).unwrap();
    std::fs::write(
        ssh.join("id_ed25519"),
        "-----BEGIN OPENSSH PRIVATE KEY-----\n",
    )
    .unwrap();
    std::fs::write(ssh.join("id_ed25519.pub"), format!("{line}\n")).unwrap();
    repo.git(&["config", "user.signingKey", "~/.ssh/id_ed25519"]);
    assert_eq!(
        engine().signing_key().unwrap(),
        Some(SigningKey::Ssh(line.to_owned()))
    );

    repo.git(&["config", "gpg.format", "x509"]);
    assert_eq!(engine().signing_key().unwrap(), None);
}
