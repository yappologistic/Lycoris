//! The refs Lycoris keeps in a repository are pruned, and never one an undo entry
//! still needs.

use chrono::{DateTime, Duration, Utc};
use gpui::TestAppContext;
use lycoris_state::Pruned;
use lycoris_testkit::TestRepo;

use crate::support::RepoServices;

/// The refs under `prefix`, by full name.
fn refs(repo: &TestRepo, prefix: &str) -> Vec<String> {
    repo.git(&["for-each-ref", "--format=%(refname)", prefix])
        .lines()
        .map(str::to_owned)
        .collect()
}

/// A commit of `repo`'s tree whose committer date is `at` (Unix seconds).
fn commit_dated(repo: &TestRepo, at: i64) -> String {
    #[expect(
        clippy::disallowed_methods,
        reason = "the fixture's own git with one variable changed"
    )]
    let output = std::process::Command::new("git")
        .current_dir(repo.path())
        .env("GIT_CONFIG_GLOBAL", repo.home().join(".gitconfig"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Pruning Test")
        .env("GIT_AUTHOR_EMAIL", "test@lycoris.invalid")
        .env("GIT_COMMITTER_NAME", "Pruning Test")
        .env("GIT_COMMITTER_EMAIL", "test@lycoris.invalid")
        .env("GIT_AUTHOR_DATE", format!("@{at} +0000"))
        .env("GIT_COMMITTER_DATE", format!("@{at} +0000"))
        .args(["commit-tree", "HEAD^{tree}", "-m", "pull request head"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

#[gpui::test]
fn pruning_releases_only_refs_undo_can_no_longer_reach(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    let id = model.read_with(cx, |model, _| model.id);
    // The fixture's commits are dated 1 700 000 000 (git's hermetic date).
    let now = DateTime::<Utc>::UNIX_EPOCH + Duration::seconds(1_700_000_000) + Duration::days(40);
    let record = |at: DateTime<Utc>| {
        fixture
            .services
            .db
            .record_op(&lycoris_store::NewOplogEntry {
                repo: id,
                kind: "commit",
                recorded_at: at,
                record: b"",
            })
            .unwrap()
            .get()
    };
    // 210 entries a month old, oldest first; the second is a day old.
    let mut ids = Vec::new();
    for n in 0..210 {
        let at = if n == 1 {
            now - Duration::days(1)
        } else {
            now - Duration::days(30)
        };
        ids.push(record(at));
    }
    let (oldest, recent, newest) = (ids[0], ids[1], ids[209]);
    let another_worktrees = newest + 1000;
    for kept in [oldest, recent, newest, another_worktrees] {
        repo.git(&[
            "update-ref",
            &format!("refs/lycoris/oplog/{kept}/0"),
            "HEAD",
        ]);
    }
    // A pull request head fetched long ago and one updated five days before `now`.
    repo.git(&["update-ref", "refs/lycoris/pr/1", "HEAD"]);
    let fresh = commit_dated(&repo, (now - Duration::days(5)).timestamp());
    repo.git(&["update-ref", "refs/lycoris/pr/2", &fresh]);

    let task = model.update(cx, |model, cx| model.prune_kept_refs(now, cx));
    cx.run_until_parked();
    let pruned = cx.foreground_executor().block_test(task);

    assert_eq!(
        pruned,
        Some(Pruned {
            oplog: vec![oldest],
            pull_requests: vec!["refs/lycoris/pr/1".to_owned()],
        })
    );
    let mut left = refs(&repo, "refs/lycoris/oplog/");
    left.sort();
    let mut kept: Vec<String> = [another_worktrees, newest, recent]
        .iter()
        .map(|id| format!("refs/lycoris/oplog/{id}/0"))
        .collect();
    kept.sort();
    assert_eq!(
        left, kept,
        "past the undo depth and old: released; recent, reachable or not ours: kept"
    );
    assert_eq!(refs(&repo, "refs/lycoris/pr/"), ["refs/lycoris/pr/2"]);
}
