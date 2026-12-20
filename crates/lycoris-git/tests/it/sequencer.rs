//! Continue, skip and abort of every operation that can stop, and the helpers the
//! other history-rewriting test modules share.
//!
//! Every test that stops an operation configures `core.editor` and `sequence.editor` as a
//! script that fails: the engine must finish without ever launching an editor.

use lycoris_git::{IntegrationOutcome, Oid, Operation, Resolution};
use lycoris_testkit::TestRepo;

use crate::support::open;

/// `main` and `topic` both change `f.txt` from `base`; `topic` has a second commit adding
/// `t.txt`. Merging, rebasing or cherry-picking one onto the other conflicts in `f.txt`.
pub(crate) const DIVERGED: &str = "
    write f.txt base
    write h.txt base
    commit base
    switch -c topic
    write f.txt topic
    commit topic edit
    write t.txt topic
    commit topic add
    switch main
    write f.txt main
    commit main edit
";

/// The commit `rev` names.
pub(crate) fn oid(repo: &TestRepo, rev: &str) -> Oid {
    repo.rev_parse(rev).parse().unwrap()
}

/// HEAD's history as `subject<TAB>tree` lines, newest first: what two runs of the same
/// operation must agree on (commit ids differ because the fixture clock and the engine's fixed
/// date differ).
pub(crate) fn history(repo: &TestRepo) -> String {
    repo.git(&["log", "--format=%s%x09%T", "HEAD"])
}

/// The raw message of `rev`, byte for byte.
pub(crate) fn message(repo: &TestRepo, rev: &str) -> String {
    let raw = repo.git(&["cat-file", "commit", rev]);
    raw.split_once("\n\n").unwrap().1.to_owned()
}

/// Paths `git status` reports as unmerged.
pub(crate) fn unmerged(repo: &TestRepo) -> Vec<String> {
    repo.git(&["diff", "--name-only", "--diff-filter=U"])
        .lines()
        .map(str::to_owned)
        .collect()
}

/// Makes every editor git could open fail, so a test fails if the engine ever launches one.
pub(crate) fn forbid_editors(repo: &TestRepo) {
    repo.run(
        "printf .git/fail-editor #!/bin/sh\\nexit 1\\n
         chmod +x .git/fail-editor
         git config core.editor .git/fail-editor
         git config sequence.editor .git/fail-editor",
    );
}

/// A repository from `script` with editors forbidden.
pub(crate) fn fixture(script: &str) -> TestRepo {
    let repo = TestRepo::script(script);
    forbid_editors(&repo);
    repo
}

/// The `topic` conflict in `f.txt` resolved by taking git's "theirs" side.
fn resolve_theirs(repo: &TestRepo) {
    open(repo)
        .resolve("f.txt".into(), Resolution::Theirs)
        .unwrap();
}

/// HEAD, the status and the in-progress state must be exactly as before an aborted operation.
fn assert_restored(repo: &TestRepo, head: &str, status: &str) {
    assert_eq!(repo.rev_parse("HEAD"), head);
    assert_eq!(repo.git(&["status", "--porcelain=v2"]), status);
    assert_eq!(open(repo).operation().unwrap(), Operation::None);
}

#[test]
fn a_merge_continues_with_git_s_prepared_message() {
    let repo = fixture(DIVERGED);
    let engine = open(&repo);
    let stopped = engine
        .merge(&lycoris_git::MergeRequest {
            theirs: "topic".into(),
            no_ff: false,
            squash: false,
        })
        .unwrap();
    assert!(
        matches!(stopped, IntegrationOutcome::Stopped { .. }),
        "{stopped:?}"
    );
    resolve_theirs(&repo);
    let done = engine.continue_operation().unwrap();
    assert_eq!(
        done,
        IntegrationOutcome::Done {
            head: oid(&repo, "HEAD")
        }
    );
    assert_eq!(message(&repo, "HEAD"), "Merge branch 'topic'\n");
    assert_eq!(
        repo.git(&["rev-list", "--parents", "-1", "HEAD"])
            .split(' ')
            .count(),
        3
    );
    assert_eq!(repo.read("f.txt"), b"topic\n");
}

#[test]
fn continuing_with_unresolved_conflicts_stops_again() {
    let repo = fixture(DIVERGED);
    repo.run("git! merge topic");
    let outcome = open(&repo).continue_operation().unwrap();
    let IntegrationOutcome::Stopped {
        operation,
        conflicts,
    } = outcome
    else {
        panic!("{outcome:?}");
    };
    assert!(matches!(operation, Operation::Merge { .. }));
    assert_eq!(conflicts, ["f.txt"]);
}

#[test]
fn aborting_a_merge_restores_the_branch() {
    let repo = fixture(DIVERGED);
    let (head, status) = (
        repo.rev_parse("HEAD"),
        repo.git(&["status", "--porcelain=v2"]),
    );
    repo.run("git! merge topic");
    resolve_theirs(&repo);
    open(&repo).abort_operation().unwrap();
    assert_restored(&repo, &head, &status);
}

#[test]
fn skipping_a_merge_is_refused() {
    let repo = fixture(DIVERGED);
    repo.run("git! merge topic");
    assert!(matches!(
        open(&repo).skip_step(),
        Err(lycoris_git::GitError::NotFound { .. })
    ));
    assert!(matches!(
        open(&repo).operation().unwrap(),
        Operation::Merge { .. }
    ));
}

#[test]
fn a_rebase_continues_skips_and_aborts() {
    // Continue: the resolved commit is replayed, then the rest.
    let repo = fixture(DIVERGED);
    repo.run("switch topic\ngit! rebase main");
    resolve_theirs(&repo);
    let done = open(&repo).continue_operation().unwrap();
    assert_eq!(
        done,
        IntegrationOutcome::Done {
            head: oid(&repo, "HEAD")
        }
    );
    assert_eq!(
        repo.git(&["log", "--format=%s", "main..topic"]),
        "topic add\ntopic edit\n"
    );

    // Skip: the conflicting commit is dropped.
    let repo = fixture(DIVERGED);
    repo.run("switch topic\ngit! rebase main");
    let done = open(&repo).skip_step().unwrap();
    assert_eq!(
        done,
        IntegrationOutcome::Done {
            head: oid(&repo, "HEAD")
        }
    );
    assert_eq!(
        repo.git(&["log", "--format=%s", "main..topic"]),
        "topic add\n"
    );
    assert_eq!(repo.read("f.txt"), b"main\n");

    // Abort: back to the original branch tip.
    let repo = fixture(DIVERGED);
    repo.run("switch topic");
    let (head, status) = (
        repo.rev_parse("HEAD"),
        repo.git(&["status", "--porcelain=v2"]),
    );
    repo.run("git! rebase main");
    open(&repo).abort_operation().unwrap();
    assert_restored(&repo, &head, &status);
    assert_eq!(repo.git(&["branch", "--show-current"]), "topic\n");
}

#[test]
fn a_cherry_pick_continues_skips_and_aborts() {
    let repo = fixture(DIVERGED);
    let topic_edit = oid(&repo, "topic~1");
    let engine = open(&repo);
    let stopped = engine.cherry_pick(&[topic_edit], false).unwrap();
    assert!(matches!(
        stopped,
        IntegrationOutcome::Stopped {
            operation: Operation::CherryPick { .. },
            ..
        }
    ));
    resolve_theirs(&repo);
    assert_eq!(
        engine.continue_operation().unwrap(),
        IntegrationOutcome::Done {
            head: oid(&repo, "HEAD")
        }
    );
    assert_eq!(
        message(&repo, "HEAD"),
        "topic edit\n",
        "the picked message is kept"
    );

    let repo = fixture(DIVERGED);
    let engine = open(&repo);
    let head = repo.rev_parse("HEAD");
    engine
        .cherry_pick(&[oid(&repo, "topic~1"), oid(&repo, "topic")], false)
        .unwrap();
    let skipped = engine.skip_step().unwrap();
    assert_eq!(
        skipped,
        IntegrationOutcome::Done {
            head: oid(&repo, "HEAD")
        }
    );
    assert_eq!(
        repo.git(&["log", "--format=%s", &format!("{head}..HEAD")]),
        "topic add\n"
    );

    let repo = fixture(DIVERGED);
    let (head, status) = (
        repo.rev_parse("HEAD"),
        repo.git(&["status", "--porcelain=v2"]),
    );
    open(&repo)
        .cherry_pick(&[oid(&repo, "topic~1"), oid(&repo, "topic")], false)
        .unwrap();
    open(&repo).abort_operation().unwrap();
    assert_restored(&repo, &head, &status);
}

#[test]
fn a_revert_continues_skips_and_aborts() {
    // Reverting `base` conflicts with `main edit`, which changed the same line since.
    let script = format!("{DIVERGED}\nwrite f.txt main again\ncommit main again");
    let repo = fixture(&script);
    let engine = open(&repo);
    let stopped = engine.revert(oid(&repo, "main~1"), None).unwrap();
    assert!(
        matches!(
            stopped,
            IntegrationOutcome::Stopped {
                operation: Operation::Revert { .. },
                ..
            }
        ),
        "{stopped:?}"
    );
    repo.write("f.txt", "resolved\n");
    open(&repo)
        .resolve("f.txt".into(), Resolution::MarkResolved)
        .unwrap();
    assert_eq!(
        engine.continue_operation().unwrap(),
        IntegrationOutcome::Done {
            head: oid(&repo, "HEAD")
        }
    );
    assert!(message(&repo, "HEAD").starts_with("Revert \"main edit\"\n"));

    let repo = fixture(&script);
    let head = repo.rev_parse("HEAD");
    open(&repo).revert(oid(&repo, "main~1"), None).unwrap();
    let skipped = open(&repo).skip_step().unwrap();
    assert_eq!(
        skipped,
        IntegrationOutcome::Done {
            head: head.parse().unwrap()
        }
    );
    assert_eq!(open(&repo).operation().unwrap(), Operation::None);

    let repo = fixture(&script);
    let (head, status) = (
        repo.rev_parse("HEAD"),
        repo.git(&["status", "--porcelain=v2"]),
    );
    open(&repo).revert(oid(&repo, "main~1"), None).unwrap();
    open(&repo).abort_operation().unwrap();
    assert_restored(&repo, &head, &status);
}

#[test]
fn a_cherry_pick_that_becomes_empty_after_resolution_is_dropped() {
    let repo = fixture(DIVERGED);
    let head = repo.rev_parse("HEAD");
    open(&repo)
        .cherry_pick(&[oid(&repo, "topic~1")], false)
        .unwrap();
    open(&repo)
        .resolve("f.txt".into(), Resolution::Ours)
        .unwrap();
    assert_eq!(
        open(&repo).continue_operation().unwrap(),
        IntegrationOutcome::Empty
    );
    assert_eq!(repo.rev_parse("HEAD"), head);
    assert_eq!(open(&repo).operation().unwrap(), Operation::None);
}

#[test]
fn a_rejected_merge_commit_is_a_value_and_continues_once_fixed() {
    let repo = fixture(&format!(
        "{DIVERGED}\nswitch -c clean main~1\nwrite c.txt clean\ncommit clean\nswitch main"
    ));
    repo.run(
        "printf .git/hooks/commit-msg #!/bin/sh\\necho 'commit-msg says no' >&2\\nexit 1\\n
         chmod +x .git/hooks/commit-msg",
    );
    let engine = open(&repo);
    let outcome = engine
        .merge(&lycoris_git::MergeRequest {
            theirs: "clean".into(),
            no_ff: false,
            squash: false,
        })
        .unwrap();
    let IntegrationOutcome::CommitFailed { operation, output } = outcome else {
        panic!("{outcome:?}");
    };
    assert!(matches!(operation, Operation::Merge { .. }));
    assert!(output.contains("commit-msg says no"), "{output}");

    repo.run("rm .git/hooks/commit-msg");
    assert_eq!(
        engine.continue_operation().unwrap(),
        IntegrationOutcome::Done {
            head: oid(&repo, "HEAD")
        }
    );
    assert_eq!(message(&repo, "HEAD"), "Merge branch 'clean'\n");
}

#[test]
fn controls_with_nothing_in_progress_do_nothing() {
    let repo = fixture(DIVERGED);
    let head = repo.rev_parse("HEAD");
    let engine = open(&repo);
    assert_eq!(
        engine.continue_operation().unwrap(),
        IntegrationOutcome::UpToDate
    );
    assert_eq!(engine.skip_step().unwrap(), IntegrationOutcome::UpToDate);
    engine.abort_operation().unwrap();
    assert_eq!(repo.rev_parse("HEAD"), head);
}
