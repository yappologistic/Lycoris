//! Opening a repository: a repository with an unreadable ref or a
//! failing part still opens, what was left out is said once and not on every refresh, and
//! the first snapshot is published before the working tree is read.

use std::sync::Arc;

use gpui::{Entity, TestAppContext};
use lycoris_git::{Head, LogQuery, LogScope};
use lycoris_state::{
    Notice, Placement, RefreshScope, RepoSnapshot, RepoState, RepositoryEvent, RepositoryModel,
    Severity,
};
use lycoris_testkit::TestRepo;

use crate::support::{RepoServices, record_events};

/// An object id no fixture contains.
const MISSING: &str = "1111111111111111111111111111111111111111";

/// A clone named `repo` with local `main` (current) and `feature`, remote-tracking
/// `origin/main` and `origin/feature`, a tag, and one modified file.
fn fixture() -> (TestRepo, TestRepo) {
    let origin = TestRepo::script(
        "
        write a.txt one
        commit first
        branch feature
        tag v1.0
        ",
    );
    let clone = TestRepo::clone_of(&origin);
    clone.run(
        "
        git branch -q --track feature origin/feature
        write a.txt changed
        ",
    );
    (origin, clone)
}

fn snapshot(model: &Entity<RepositoryModel>, cx: &mut TestAppContext) -> Arc<RepoSnapshot> {
    model.read_with(cx, |model, _| model.snapshot().cloned().unwrap())
}

fn state(model: &Entity<RepositoryModel>, cx: &mut TestAppContext) -> RepoState {
    model.read_with(cx, |model, _| model.state().clone())
}

fn notices(fixture: &RepoServices, cx: &mut TestAppContext) -> Vec<Notice> {
    fixture
        .services
        .notices
        .read_with(cx, |notices, _| notices.notices().to_vec())
}

fn branch_names(snapshot: &RepoSnapshot) -> Vec<String> {
    snapshot
        .branches
        .iter()
        .map(|branch| branch.full_name.to_string())
        .collect()
}

/// A poll: what window focus and "Try again" ask for.
fn refresh(model: &Entity<RepositoryModel>, cx: &mut TestAppContext) {
    model.update(cx, |model, cx| model.refresh(RefreshScope::ALL, cx));
    cx.run_until_parked();
}

/// The number of commits a walk over every ref reads.
fn history(model: &Entity<RepositoryModel>, cx: &mut TestAppContext) -> usize {
    let query = LogQuery {
        scope: LogScope::All,
        offset: 0,
        limit: 50,
    };
    let page = model.update(cx, |model, cx| model.log(query, cx));
    cx.run_until_parked();
    cx.foreground_executor()
        .block_test(page)
        .unwrap()
        .commits
        .len()
}

/// What each of the three unreadable-ref cases must give: the repository opens with the
/// other refs and its working tree, history reads, and one banner names the ref, however
/// often the repository is polled afterwards.
fn opens_despite(broken_ref: &str, content: &str, title: &str, cx: &mut TestAppContext) {
    let (_origin, repo) = fixture();
    repo.write(&format!(".git/{broken_ref}"), content);
    let services = RepoServices::new(repo.home(), cx);

    let model = services.open(repo.path(), cx);

    assert_eq!(state(&model, cx), RepoState::Open, "{broken_ref}");
    let first = snapshot(&model, cx);
    assert!(matches!(&first.head, Head::Branch { name, .. } if name == "main"));
    let branches = branch_names(&first);
    assert!(!branches.contains(&broken_ref.to_owned()), "{branches:?}");
    assert!(branches.contains(&"refs/heads/main".to_owned()));
    assert!(branches.contains(&"refs/remotes/origin/main".to_owned()));
    assert_eq!(first.tags.len(), 1);
    assert!(!first.status_pending);
    assert_eq!(first.status.entries.len(), 1, "the working tree was read");
    assert_eq!(history(&model, cx), 1);
    assert!(
        model.read_with(cx, |model, _| model.unread_parts().is_empty()),
        "leaving a ref out is not a failed part"
    );

    let posted = notices(&services, cx);
    assert_eq!(posted.len(), 1, "{posted:?}");
    let notice = &posted[0];
    assert_eq!(notice.title, title);
    assert_eq!(notice.severity, Severity::Warning);
    assert_eq!(notice.placement, Placement::Banner);
    assert_eq!(notice.scope, Some(model.read_with(cx, |model, _| model.id)));
    let detail = notice.detail.clone().unwrap();
    assert!(detail.contains(broken_ref), "{detail}");

    // Polled three times: still that one notice, never counted as repeated.
    for _ in 0..3 {
        refresh(&model, cx);
    }
    let after = notices(&services, cx);
    assert_eq!(after.len(), 1, "{after:?}");
    assert_eq!(after[0].id, notice.id);
    assert_eq!(after[0].repeats, 1, "posted once, not once per poll");

    // Dismissed by the user: a poll that meets the same problem does not bring it back.
    services
        .services
        .notices
        .update(cx, |notices, cx| notices.dismiss(notice.id, cx));
    refresh(&model, cx);
    assert_eq!(notices(&services, cx).len(), 0);
}

/// Case 1: a zero-length `refs/heads/x`.
#[gpui::test]
fn a_repository_with_an_empty_branch_file_opens_and_says_so_once(cx: &mut TestAppContext) {
    opens_despite("refs/heads/x", "", "Couldn't read 1 branch in repo", cx);
}

/// Case 2: `refs/heads/dangling` names a missing object.
#[gpui::test]
fn a_repository_with_a_dangling_branch_opens_and_says_so_once(cx: &mut TestAppContext) {
    opens_despite(
        "refs/heads/dangling",
        &format!("{MISSING}\n"),
        "Couldn't read 1 branch in repo",
        cx,
    );
}

/// Case 3: a zero-length `refs/remotes/origin/feature`.
#[gpui::test]
fn a_repository_with_an_empty_remote_branch_file_opens_and_says_so_once(cx: &mut TestAppContext) {
    opens_despite(
        "refs/remotes/origin/feature",
        "",
        "Couldn't read 1 branch in repo",
        cx,
    );
}

/// Tags count too, and a repaired ref takes the banner down by itself; a ref that breaks
/// afterwards is a new problem and is said again.
#[gpui::test]
fn the_banner_follows_the_refs_that_cannot_be_read(cx: &mut TestAppContext) {
    let (_origin, repo) = fixture();
    repo.write(".git/refs/heads/x", "");
    repo.write(".git/refs/tags/broken", "");
    let services = RepoServices::new(repo.home(), cx);
    let model = services.open(repo.path(), cx);
    assert_eq!(services.notice_titles(cx), ["Couldn't read 2 refs in repo"]);

    std::fs::remove_file(repo.path().join(".git/refs/heads/x")).unwrap();
    refresh(&model, cx);
    assert_eq!(services.notice_titles(cx), ["Couldn't read 1 tag in repo"]);

    std::fs::remove_file(repo.path().join(".git/refs/tags/broken")).unwrap();
    refresh(&model, cx);
    assert!(
        services.notice_titles(cx).is_empty(),
        "repaired: taken down"
    );

    repo.write(".git/refs/heads/y", "");
    repo.write(".git/refs/heads/z", "");
    refresh(&model, cx);
    assert_eq!(
        services.notice_titles(cx),
        ["Couldn't read 2 branches in repo"]
    );
    assert_eq!(snapshot(&model, cx).tags.len(), 1);
}

/// The first snapshot is published, with the repository open and its branch and refs
/// readable, before the working tree read is looked at. The status then arrives as a refresh
/// of its own.
#[gpui::test]
fn the_first_snapshot_is_published_before_the_working_tree_is_read(cx: &mut TestAppContext) {
    let (_origin, repo) = fixture();
    let services = RepoServices::new(repo.home(), cx);
    let model = services.model(repo.path(), cx);
    let events = record_events(&model, cx);
    model.update(cx, RepositoryModel::load);

    // One task at a time, up to the first snapshot.
    while model.read_with(cx, |model, _| model.snapshot().is_none()) {
        assert!(cx.executor().tick(), "the open never published a snapshot");
    }

    assert_eq!(state(&model, cx), RepoState::Open);
    let first = snapshot(&model, cx);
    assert!(first.status_pending, "published before the status");
    assert_eq!(first.status.entries.len(), 0);
    assert_eq!(first.status_generation, 0);
    assert!(matches!(&first.head, Head::Branch { name, .. } if name == "main"));
    assert_eq!(first.branches.len(), 4);
    assert_eq!(first.tags.len(), 1);
    assert_eq!(first.remotes.len(), 1);
    let first_stage = RefreshScope::ALL.without(RefreshScope::STATUS);
    assert_eq!(
        *events.lock(),
        [
            RepositoryEvent::StateChanged,
            RepositoryEvent::StateChanged,
            RepositoryEvent::SnapshotChanged(first_stage),
        ],
        "opening, open, and the parts of the first stage"
    );
    // History is readable at once: it needs the refs, not the working tree.
    assert_eq!(history(&model, cx), 1);

    cx.run_until_parked();
    let whole = snapshot(&model, cx);
    assert!(!whole.status_pending);
    assert_eq!(whole.status.entries.len(), 1);
    assert_eq!(whole.status_generation, 1);
    assert_eq!(whole.refs_generation, first.refs_generation);
    assert!(Arc::ptr_eq(&whole.branches, &first.branches));
    assert_eq!(
        events.lock().last(),
        Some(&RepositoryEvent::SnapshotChanged(RefreshScope::STATUS))
    );
    assert_eq!(events.lock().len(), 4, "{:?}", events.lock());
    assert_eq!(services.notice_titles(cx), Vec::<String>::new());
}

/// A refresh asked for while the working tree of the open is still being read takes over
/// its scope: the status still arrives, once, with what the refresh asked for.
#[gpui::test]
fn a_refresh_during_the_first_status_read_takes_it_over(cx: &mut TestAppContext) {
    let (_origin, repo) = fixture();
    let services = RepoServices::new(repo.home(), cx);
    let model = services.model(repo.path(), cx);
    model.update(cx, RepositoryModel::load);
    while model.read_with(cx, |model, _| model.snapshot().is_none()) {
        assert!(cx.executor().tick());
    }
    let events = record_events(&model, cx);

    model.update(cx, |model, cx| model.refresh(RefreshScope::STASHES, cx));
    cx.run_until_parked();

    assert_eq!(
        *events.lock(),
        [RepositoryEvent::SnapshotChanged(
            RefreshScope::STATUS | RefreshScope::STASHES
        )]
    );
    let whole = snapshot(&model, cx);
    assert!(!whole.status_pending);
    assert_eq!(whole.status.entries.len(), 1);
}

/// A part that cannot be read does not stop the repository from opening or the other parts
/// from refreshing. Here the index is garbage, so the working tree cannot be read: the
/// repository opens with its branches, the status stays pending (not "clean"), the model
/// names the part, and one notice says so however often the repository is polled. Once the
/// index is readable again the status arrives and the notice goes.
#[gpui::test]
fn a_part_that_cannot_be_read_is_kept_out_and_said_once(cx: &mut TestAppContext) {
    let (_origin, repo) = fixture();
    let index = repo.path().join(".git/index");
    let good = std::fs::read(&index).unwrap();
    std::fs::write(&index, b"not an index").unwrap();
    let services = RepoServices::new(repo.home(), cx);

    let model = services.open(repo.path(), cx);

    assert_eq!(state(&model, cx), RepoState::Open);
    let first = snapshot(&model, cx);
    assert!(first.status_pending, "unknown, not clean");
    assert_eq!(first.branches.len(), 4);
    assert_eq!(
        model.read_with(cx, |model, _| model.unread_parts()),
        RefreshScope::STATUS
    );
    let posted = notices(&services, cx);
    assert_eq!(posted.len(), 1, "{posted:?}");
    assert_eq!(posted[0].title, "Couldn't read the changes of repo");
    assert_eq!(posted[0].severity, Severity::Warning);
    assert!(
        posted[0]
            .detail
            .as_ref()
            .is_some_and(|detail| !detail.is_empty())
    );

    // The other parts still refresh while the status keeps failing, and nothing is re-posted.
    repo.git(&["update-ref", "refs/heads/later", "refs/heads/feature"]);
    for _ in 0..3 {
        refresh(&model, cx);
    }
    let polled = snapshot(&model, cx);
    assert_eq!(polled.branches.len(), 5, "{:?}", branch_names(&polled));
    assert!(polled.status_pending);
    let after = notices(&services, cx);
    assert_eq!(after.len(), 1, "{after:?}");
    assert_eq!(after[0].repeats, 1);

    std::fs::write(&index, good).unwrap();
    refresh(&model, cx);
    let repaired = snapshot(&model, cx);
    assert!(!repaired.status_pending);
    assert_eq!(repaired.status.entries.len(), 1);
    assert!(model.read_with(cx, |model, _| model.unread_parts().is_empty()));
    assert!(
        services.notice_titles(cx).is_empty(),
        "readable again: taken down"
    );
}

/// A refresh that cannot read one part keeps what the snapshot showed for it and updates the
/// rest, instead of dropping the whole refresh.
#[gpui::test]
fn a_refresh_keeps_the_parts_it_could_read(cx: &mut TestAppContext) {
    let (_origin, repo) = fixture();
    let services = RepoServices::new(repo.home(), cx);
    let model = services.open(repo.path(), cx);
    let before = snapshot(&model, cx);
    assert_eq!(before.status.entries.len(), 1);

    std::fs::write(repo.path().join(".git/index"), b"not an index").unwrap();
    repo.git(&["update-ref", "refs/heads/later", "refs/heads/feature"]);
    refresh(&model, cx);

    let after = snapshot(&model, cx);
    assert_eq!(after.branches.len(), before.branches.len() + 1);
    assert!(
        Arc::ptr_eq(&after.status, &before.status),
        "the status it could not read again is the one it had"
    );
    assert_eq!(after.status_generation, before.status_generation);
    assert!(!after.status_pending, "it was read once");
    assert_eq!(
        services.notice_titles(cx),
        ["Couldn't read the changes of repo"]
    );
}

/// `HEAD` on a branch whose ref file is empty (a crash during a commit): the repository
/// opens on that branch as unborn, with the other branches listed.
#[gpui::test]
fn a_repository_whose_current_branch_is_unreadable_still_opens(cx: &mut TestAppContext) {
    let (_origin, repo) = fixture();
    repo.write(".git/refs/heads/main", "");
    let services = RepoServices::new(repo.home(), cx);

    let model = services.open(repo.path(), cx);

    assert_eq!(state(&model, cx), RepoState::Open);
    let first = snapshot(&model, cx);
    assert_eq!(
        first.head,
        Head::Unborn {
            name: "main".into()
        }
    );
    assert!(branch_names(&first).contains(&"refs/heads/feature".to_owned()));
    assert!(
        services
            .notice_titles(cx)
            .contains(&"Couldn't read 1 branch in repo".to_owned())
    );
}
