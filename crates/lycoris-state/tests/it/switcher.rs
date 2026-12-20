//! What the repository switcher shows beyond the branch and changes: how far the
//! current branch is ahead of and behind its upstream, read from local refs only, and the
//! "Recent" group ordered by when each repository was last opened, across restarts.

use chrono::{Duration, Utc};
use gpui::{AppContext as _, Entity, TestAppContext};
use lycoris_git::{AheadBehind, UpstreamState};
use lycoris_state::{RefreshScope, RepositoryModel, Workspace};
use lycoris_store::RepoId;
use lycoris_testkit::TestRepo;

use crate::support::RepoServices;

fn upstream(model: &Entity<RepositoryModel>, cx: &mut TestAppContext) -> Option<UpstreamState> {
    model.read_with(cx, |model, _| {
        model
            .snapshot()
            .and_then(|snapshot| snapshot.current_upstream().map(|upstream| upstream.state))
    })
}

#[gpui::test]
fn ahead_and_behind_come_from_local_refs_and_never_fetch(cx: &mut TestAppContext) {
    let origin = TestRepo::script("write a.txt one\ncommit first");
    let clone = TestRepo::clone_of(&origin);
    clone.run("write b.txt mine\ncommit mine\nwrite b.txt more\ncommit more");
    origin.run("write c.txt theirs\ncommit theirs");
    clone.git(&["fetch", "-q"]);
    let fixture = RepoServices::new(clone.home(), cx);
    let model = fixture.open(clone.path(), cx);
    let counts = UpstreamState::Tracking(AheadBehind {
        ahead: 2,
        behind: 1,
    });
    assert_eq!(upstream(&model, cx), Some(counts));
    // git agrees.
    assert_eq!(
        clone
            .git(&["rev-list", "--left-right", "--count", "HEAD...@{upstream}"])
            .trim(),
        "2\t1"
    );

    // A new commit on the remote is not counted until the user fetches: refreshing reads
    // local refs only.
    origin.run("write c.txt later\ncommit later");
    model.update(cx, |model, cx| model.refresh(RefreshScope::ALL, cx));
    cx.run_until_parked();
    assert_eq!(upstream(&model, cx), Some(counts));

    clone.git(&["checkout", "-q", "--detach"]);
    model.update(cx, |model, cx| model.refresh(RefreshScope::ALL, cx));
    cx.run_until_parked();
    assert_eq!(upstream(&model, cx), None, "detached: no branch, no counts");
}

#[gpui::test]
fn a_branch_without_an_upstream_has_no_counts(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    assert_eq!(upstream(&model, cx), None);
}

fn recent(workspace: &Entity<Workspace>, limit: usize, cx: &mut TestAppContext) -> Vec<RepoId> {
    workspace.read_with(cx, |workspace, cx| {
        workspace
            .recent_repositories(limit, cx)
            .iter()
            .map(|model| model.read(cx).id)
            .collect()
    })
}

#[gpui::test]
fn recent_repositories_follow_when_they_were_last_opened(cx: &mut TestAppContext) {
    let repos: Vec<TestRepo> = (0..4)
        .map(|_| TestRepo::script("write a.txt one\ncommit first"))
        .collect();
    let fixture = RepoServices::new(repos[0].home(), cx);
    let db = &fixture.services.db;
    let now = Utc::now();
    let ids: Vec<RepoId> = repos
        .iter()
        .map(|repo| db.add_repo(repo.path(), now).unwrap())
        .collect();
    let [a, b, c, never] = ids[..] else {
        panic!("four repositories")
    };
    db.mark_opened(a, now - Duration::hours(3)).unwrap();
    db.mark_opened(b, now - Duration::hours(1)).unwrap();
    db.mark_opened(c, now - Duration::hours(2)).unwrap();

    let services = fixture.services.clone();
    let workspace = cx.new(|cx| Workspace::new(services, cx));
    cx.run_until_parked();
    // Start-up opens the last used one (b) again; the never-opened one is not recent.
    assert_eq!(recent(&workspace, 10, cx), [b, c, a]);
    assert!(workspace.read_with(cx, |workspace, _| workspace.last_opened(never).is_none()));

    workspace.update(cx, |workspace, cx| workspace.activate(a, cx));
    cx.run_until_parked();
    assert_eq!(recent(&workspace, 10, cx), [a, b, c]);
    assert_eq!(recent(&workspace, 2, cx), [a, b]);

    // The next start reads the same order back from the app database.
    drop(workspace);
    let services = fixture.services.clone();
    let restarted = cx.new(|cx| Workspace::new(services, cx));
    cx.run_until_parked();
    assert_eq!(recent(&restarted, 10, cx), [a, b, c]);

    let removed = restarted.update(cx, |workspace, cx| workspace.remove(c, cx));
    cx.run_until_parked();
    cx.foreground_executor().block_test(removed).unwrap();
    assert_eq!(recent(&restarted, 10, cx), [a, b]);
}
