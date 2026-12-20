//! `Repository::operation` for every in-progress state git can leave behind.

use lycoris_git::{Oid, Operation};
use lycoris_testkit::TestRepo;

use crate::support::open;

/// `main` and `topic` both edit `f.txt` from a shared base, so replaying one on the other
/// conflicts. `topic` has three commits; only the second touches `f.txt`.
const DIVERGED: &str = "
    write f.txt base
    commit base
    switch -c topic
    write t1.txt one
    commit topic one
    write f.txt topic
    commit topic two
    write t3.txt three
    commit topic three
    switch main
    write f.txt main
    commit main edit
";

fn oid(repo: &TestRepo, rev: &str) -> Oid {
    repo.rev_parse(rev).parse().unwrap()
}

#[test]
fn a_clean_repository_has_no_operation() {
    let repo = TestRepo::script(DIVERGED);
    assert_eq!(open(&repo).operation().unwrap(), Operation::None);
}

#[test]
fn a_conflicting_merge_reports_its_head_and_message() {
    let repo = TestRepo::script(DIVERGED);
    repo.run("git! merge topic");
    assert_eq!(
        open(&repo).operation().unwrap(),
        Operation::Merge {
            heads: vec![oid(&repo, "topic")],
            message: Some("Merge branch 'topic'".into()),
        }
    );
}

#[test]
fn a_stopped_rebase_reports_step_total_branch_and_onto() {
    let repo = TestRepo::script(DIVERGED);
    repo.run("switch topic\ngit! rebase main");
    let stopped_at = oid(&repo, "topic~1");
    assert_eq!(
        open(&repo).operation().unwrap(),
        Operation::Rebase {
            step: 2,
            total: 3,
            head_name: Some("topic".into()),
            onto: Some(oid(&repo, "main")),
            stopped_at: Some(stopped_at),
            awaits_commit: true,
        }
    );
}

/// Whether amending is safe during a stopped rebase: not while the pick it stopped at still
/// has its commit to make (`HEAD` is the commit below it), which lasts from the conflict
/// until the resolution is committed.
#[test]
fn a_rebase_stopped_on_conflicts_awaits_its_commit_until_the_resolution_is_committed() {
    let awaits = |repo: &TestRepo| match open(repo).operation().unwrap() {
        Operation::Rebase { awaits_commit, .. } => awaits_commit,
        other => panic!("{other:?}"),
    };
    let repo = TestRepo::script(DIVERGED);
    repo.run("switch topic\ngit! rebase main");
    assert!(awaits(&repo), "stopped on the conflict");
    repo.run("write f.txt resolved\nadd f.txt");
    assert!(awaits(&repo), "resolved and staged, not committed");
    repo.run("git commit -q -m resolved");
    assert!(
        !awaits(&repo),
        "the resolution is committed: HEAD is the step's own commit"
    );

    // The apply backend has no `edit` stop: a stop there always awaits its commit.
    let repo = TestRepo::script(DIVERGED);
    repo.run("switch topic\ngit! rebase --apply main");
    assert!(awaits(&repo), "the apply backend");
}

#[test]
fn exec_lines_count_as_rebase_steps() {
    let repo = TestRepo::script(DIVERGED);
    repo.run("switch topic\ngit! rebase --exec false main");
    let operation = open(&repo).operation().unwrap();
    assert!(
        matches!(
            operation,
            Operation::Rebase {
                step: 2,
                total: 6,
                ..
            }
        ),
        "{operation:?}"
    );
}

#[test]
fn an_apply_backend_rebase_reports_its_progress() {
    let repo = TestRepo::script(DIVERGED);
    repo.run("switch topic\ngit! rebase --apply main");
    let operation = open(&repo).operation().unwrap();
    assert!(
        matches!(
            &operation,
            Operation::Rebase { step: 2, total: 3, head_name: Some(name), .. } if name == "topic"
        ),
        "{operation:?}"
    );
}

#[test]
fn cherry_picks_report_the_commit_and_whether_more_follow() {
    let repo = TestRepo::script(DIVERGED);
    repo.run("git! cherry-pick topic~1");
    assert_eq!(
        open(&repo).operation().unwrap(),
        Operation::CherryPick {
            oid: Some(oid(&repo, "topic~1")),
            sequence: false
        }
    );

    let repo = TestRepo::script(DIVERGED);
    repo.run("git! cherry-pick topic~1 topic");
    assert_eq!(
        open(&repo).operation().unwrap(),
        Operation::CherryPick {
            oid: Some(oid(&repo, "topic~1")),
            sequence: true
        }
    );
}

#[test]
fn a_conflicting_revert_is_reported() {
    let repo = TestRepo::script(
        "
        write f.txt one
        commit one
        write f.txt two
        commit two
        write f.txt three
        commit three
        git! revert --no-edit HEAD~1
        ",
    );
    assert_eq!(
        open(&repo).operation().unwrap(),
        Operation::Revert {
            oid: Some(oid(&repo, "HEAD~1")),
            sequence: false
        }
    );
}

#[test]
fn a_bisect_session_is_reported() {
    let repo = TestRepo::script(DIVERGED);
    repo.run("git bisect start\ngit bisect bad\ngit bisect good HEAD~1");
    assert_eq!(open(&repo).operation().unwrap(), Operation::Bisect);
}

#[test]
fn applying_a_mailbox_is_reported() {
    let repo = TestRepo::script(DIVERGED);
    let patch = repo.git(&["format-patch", "--stdout", "-1", "topic~1"]);
    let mailbox = repo.home().join("topic.patch");
    std::fs::write(&mailbox, patch).unwrap();
    let am = repo.git_output(&["am", mailbox.to_str().unwrap()]);
    assert!(!am.status.success(), "the patch must conflict");
    assert_eq!(open(&repo).operation().unwrap(), Operation::ApplyMailbox);
}

#[test]
fn the_origin_is_where_head_was_when_the_operation_started() {
    let repo = TestRepo::script(DIVERGED);
    assert_eq!(open(&repo).operation_origin().unwrap(), None);

    // A rebase records the branch's tip, though HEAD is detached elsewhere by now.
    let repo = TestRepo::script(DIVERGED);
    let topic = oid(&repo, "topic");
    repo.run("switch topic\ngit! rebase main");
    assert_ne!(oid(&repo, "HEAD"), topic);
    assert_eq!(open(&repo).operation_origin().unwrap(), Some(topic));

    let repo = TestRepo::script(DIVERGED);
    let main = oid(&repo, "main");
    repo.run("git! merge topic");
    assert_eq!(open(&repo).operation_origin().unwrap(), Some(main));

    // A sequence of picks commits the first before stopping on the second.
    let repo = TestRepo::script(DIVERGED);
    let main = oid(&repo, "main");
    repo.run("git! cherry-pick topic~2 topic~1");
    assert_ne!(oid(&repo, "HEAD"), main);
    assert_eq!(open(&repo).operation_origin().unwrap(), Some(main));

    let repo = TestRepo::script(DIVERGED);
    let main = oid(&repo, "main");
    repo.run("git! cherry-pick topic~1");
    assert_eq!(open(&repo).operation_origin().unwrap(), Some(main));
}
