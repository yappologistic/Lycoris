//! The workspace: adding, removing, locating, the warm budget
//! and start-up.

use gpui::{AppContext as _, Entity, TestAppContext};
use lycoris_state::{
    AddError, Added, RepoState, RepositoryModel, WARM_REPOSITORIES, Workspace, WorkspaceEvent,
};
use lycoris_store::RepoId;
use lycoris_testkit::TestRepo;

use crate::support::{RepoServices, record_events};

fn workspace(fixture: &RepoServices, cx: &mut TestAppContext) -> Entity<Workspace> {
    let services = fixture.services.clone();
    let workspace = cx.new(|cx| Workspace::new(services, cx));
    cx.run_until_parked();
    workspace
}

async fn add(
    workspace: &Entity<Workspace>,
    path: &std::path::Path,
    cx: &mut TestAppContext,
) -> Result<Added, AddError> {
    let added = workspace.update(cx, |workspace, cx| workspace.add(path.to_owned(), cx));
    let added = added.await;
    cx.run_until_parked();
    added
}

fn model(
    workspace: &Entity<Workspace>,
    id: RepoId,
    cx: &mut TestAppContext,
) -> Entity<RepositoryModel> {
    workspace.read_with(cx, |workspace, cx| {
        workspace.repository(id, cx).cloned().unwrap()
    })
}

fn active(workspace: &Entity<Workspace>, cx: &mut TestAppContext) -> Option<RepoId> {
    workspace.read_with(cx, |workspace, cx| {
        workspace.active(cx).map(|model| model.read(cx).id)
    })
}

fn state(model: &Entity<RepositoryModel>, cx: &mut TestAppContext) -> RepoState {
    model.read_with(cx, |model, _| model.state().clone())
}

#[gpui::test]
async fn adding_a_subfolder_adds_the_repository_and_opens_it(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write src/main.rs fn\ncommit first");
    let fixture = RepoServices::new(repo.home(), cx);
    let workspace = workspace(&fixture, cx);
    let events = record_events(&workspace, cx);

    let added = add(&workspace, &repo.path().join("src"), cx).await.unwrap();

    assert!(added.from_subfolder);
    assert!(!added.already_listed);
    assert_eq!(active(&workspace, cx), Some(added.id));
    let model = model(&workspace, added.id, cx);
    assert_eq!(
        model.read_with(cx, |model, _| model.path().to_owned()),
        repo.path()
    );
    assert_eq!(state(&model, cx), RepoState::Open);
    assert!(model.read_with(cx, |model, _| model.is_warm()));
    let listed = fixture.services.db.repos().unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].path, repo.path());
    assert_eq!(
        *events.lock(),
        [
            WorkspaceEvent::RepositoriesChanged,
            WorkspaceEvent::ActiveChanged
        ]
    );
}

#[gpui::test]
async fn adding_a_listed_repository_activates_it(cx: &mut TestAppContext) {
    let first = TestRepo::script("write a.txt one\ncommit first");
    let second = TestRepo::script("write a.txt one\ncommit first");
    let fixture = RepoServices::new(first.home(), cx);
    let workspace = workspace(&fixture, cx);
    let one = add(&workspace, first.path(), cx).await.unwrap();
    add(&workspace, second.path(), cx).await.unwrap();

    let again = add(&workspace, first.path(), cx).await.unwrap();

    assert_eq!(again.id, one.id);
    assert!(again.already_listed);
    assert!(!again.from_subfolder);
    assert_eq!(active(&workspace, cx), Some(one.id));
    assert_eq!(
        workspace.read_with(cx, |workspace, _| workspace.repositories().len()),
        2
    );
}

#[gpui::test]
async fn a_folder_outside_any_repository_is_refused(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    let fixture = RepoServices::new(repo.home(), cx);
    let workspace = workspace(&fixture, cx);
    let plain = tempfile::tempdir().unwrap();

    let added = add(&workspace, plain.path(), cx).await;

    assert!(
        matches!(added, Err(AddError::NotARepository { .. })),
        "{added:?}"
    );
    assert_eq!(fixture.services.db.repos().unwrap().len(), 0);
}

#[gpui::test]
async fn a_bare_repository_is_refused(cx: &mut TestAppContext) {
    let bare = TestRepo::new_bare();
    let fixture = RepoServices::new(bare.home(), cx);
    let workspace = workspace(&fixture, cx);

    let added = add(&workspace, bare.path(), cx).await;

    assert!(matches!(added, Err(AddError::Bare { .. })), "{added:?}");
}

#[gpui::test]
async fn removing_the_active_repository_activates_the_previous_one(cx: &mut TestAppContext) {
    let first = TestRepo::script("write a.txt one\ncommit first");
    let second = TestRepo::script("write a.txt one\ncommit first");
    let fixture = RepoServices::new(first.home(), cx);
    let workspace = workspace(&fixture, cx);
    let one = add(&workspace, first.path(), cx).await.unwrap();
    let two = add(&workspace, second.path(), cx).await.unwrap();

    let removed = workspace.update(cx, |workspace, cx| workspace.remove(two.id, cx));
    removed.await.unwrap();

    assert_eq!(active(&workspace, cx), Some(one.id));
    let listed: Vec<RepoId> = fixture
        .services
        .db
        .repos()
        .unwrap()
        .iter()
        .map(|entry| entry.id)
        .collect();
    assert_eq!(listed, [one.id]);
    assert!(
        second.path().join(".git").exists(),
        "the files are never touched"
    );
}

#[gpui::test]
async fn a_removed_repository_stops_being_warm(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let fixture = RepoServices::new(repo.home(), cx);
    let workspace = workspace(&fixture, cx);
    let added = add(&workspace, repo.path(), cx).await.unwrap();
    // A view still holds the model.
    let held = model(&workspace, added.id, cx);
    assert!(held.read_with(cx, |model, _| model.is_warm()));

    let removed = workspace.update(cx, |workspace, cx| workspace.remove(added.id, cx));
    removed.await.unwrap();

    assert!(
        !held.read_with(cx, |model, _| model.is_warm()),
        "a removed repository is no longer watched"
    );
    assert_eq!(active(&workspace, cx), None);
}

/// Quitting while a removal could still be undone keeps it removed.
#[gpui::test]
async fn a_repository_put_aside_is_gone_after_a_quit(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let fixture = RepoServices::new(repo.home(), cx);
    let workspace = workspace(&fixture, cx);
    let added = add(&workspace, repo.path(), cx).await.unwrap();

    workspace.update(cx, |workspace, cx| workspace.put_aside(added.id, cx));
    cx.run_until_parked();
    assert_eq!(fixture.services.db.repos().unwrap().len(), 1, "undoable");
    cx.quit();
    assert_eq!(fixture.services.db.repos().unwrap(), Vec::new());
}

/// Adding the folder again while its removal could still be undone brings it back, and it is
/// not deleted behind the user's back afterwards.
#[gpui::test]
async fn adding_a_repository_put_aside_brings_it_back(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let fixture = RepoServices::new(repo.home(), cx);
    let workspace = workspace(&fixture, cx);
    let added = add(&workspace, repo.path(), cx).await.unwrap();
    workspace
        .update(cx, |workspace, cx| {
            workspace.set_alias(added.id, "Mine", cx)
        })
        .await
        .unwrap();

    let removal = workspace
        .update(cx, |workspace, cx| workspace.put_aside(added.id, cx))
        .unwrap();
    let again = add(&workspace, repo.path(), cx).await.unwrap();
    assert_eq!(again.id, added.id);
    let forgotten = workspace.update(cx, |workspace, cx| workspace.forget(removal, cx));
    forgotten.await.unwrap();

    assert_eq!(active(&workspace, cx), Some(added.id));
    assert_eq!(fixture.services.db.repos().unwrap().len(), 1);
    let alias = workspace.read_with(cx, |workspace, _| workspace.alias(added.id).cloned());
    assert_eq!(alias.as_deref(), Some("Mine"));
}

/// Removed, added and removed again before the first removal ended: its end leaves alone what
/// the second one can still bring back.
#[gpui::test]
async fn the_end_of_a_removal_keeps_what_a_later_one_can_undo(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let fixture = RepoServices::new(repo.home(), cx);
    let workspace = workspace(&fixture, cx);
    let id = add(&workspace, repo.path(), cx).await.unwrap().id;
    let named = workspace.update(cx, |workspace, cx| workspace.set_alias(id, "Mine", cx));
    named.await.unwrap();

    let put_aside = |cx: &mut TestAppContext| {
        workspace
            .update(cx, |workspace, cx| workspace.put_aside(id, cx))
            .unwrap()
    };
    let first = put_aside(cx);
    add(&workspace, repo.path(), cx).await.unwrap();
    let second = put_aside(cx);
    let forgotten = workspace.update(cx, |workspace, cx| workspace.forget(first, cx));
    forgotten.await.unwrap();

    assert_eq!(fixture.services.db.repos().unwrap().len(), 1);
    assert!(!workspace.update(cx, |workspace, cx| workspace.bring_back(first, cx)));
    assert!(workspace.update(cx, |workspace, cx| workspace.bring_back(second, cx)));
    let alias = workspace.read_with(cx, |workspace, _| workspace.alias(id).cloned());
    assert_eq!(alias.as_deref(), Some("Mine"));

    let last = put_aside(cx);
    let forgotten = workspace.update(cx, |workspace, cx| workspace.forget(last, cx));
    forgotten.await.unwrap();
    assert_eq!(fixture.services.db.repos().unwrap(), Vec::new());
}

#[gpui::test]
async fn a_moved_repository_is_located(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let fixture = RepoServices::new(repo.home(), cx);
    let workspace = workspace(&fixture, cx);
    let added = add(&workspace, repo.path(), cx).await.unwrap();
    let model = model(&workspace, added.id, cx);
    let moved = repo.path().with_file_name("moved");

    std::fs::rename(repo.path(), &moved).unwrap();
    workspace.update(cx, Workspace::window_activated);
    cx.run_until_parked();
    assert_eq!(state(&model, cx), RepoState::Missing);

    let located = workspace.update(cx, |workspace, cx| {
        workspace.locate(added.id, moved.clone(), cx)
    });
    located.await.unwrap();
    cx.run_until_parked();

    assert_eq!(state(&model, cx), RepoState::Open);
    assert_eq!(
        model.read_with(cx, |model, _| model.path().to_owned()),
        moved
    );
    assert_eq!(
        fixture.services.db.repo(added.id).unwrap().unwrap().path,
        moved
    );
}

/// "Locate…" on a subfolder of a repository whose removal can still be undone ends that
/// removal: one folder is one repository in the list.
#[gpui::test]
async fn locating_through_a_subfolder_ends_the_removal_of_that_folder(cx: &mut TestAppContext) {
    let moved = TestRepo::script("write a.txt one\ncommit first");
    let removed = TestRepo::script("write src/main.rs fn\ncommit first");
    let fixture = RepoServices::new(moved.home(), cx);
    let workspace = workspace(&fixture, cx);
    let id = add(&workspace, moved.path(), cx).await.unwrap().id;
    let other = add(&workspace, removed.path(), cx).await.unwrap().id;
    let removal = workspace
        .update(cx, |workspace, cx| workspace.put_aside(other, cx))
        .unwrap();

    let folder = removed.path().join("src");
    let located = workspace.update(cx, |workspace, cx| workspace.locate(id, folder, cx));
    located.await.unwrap();
    cx.run_until_parked();

    let model = model(&workspace, id, cx);
    assert_eq!(
        model.read_with(cx, |model, _| model.path().to_owned()),
        removed.path()
    );
    assert!(!workspace.update(cx, |workspace, cx| workspace.bring_back(removal, cx)));
    assert_eq!(fixture.services.db.repos().unwrap().len(), 1);
}

/// "Locate…" on a folder that is no repository any more leaves the removal of the one that was
/// there undoable.
#[gpui::test]
async fn a_failed_locate_ends_no_removal(cx: &mut TestAppContext) {
    let moved = TestRepo::script("write a.txt one\ncommit first");
    let removed = TestRepo::script("write a.txt one\ncommit first");
    let fixture = RepoServices::new(moved.home(), cx);
    let workspace = workspace(&fixture, cx);
    let id = add(&workspace, moved.path(), cx).await.unwrap().id;
    let other = add(&workspace, removed.path(), cx).await.unwrap().id;
    let removal = workspace
        .update(cx, |workspace, cx| workspace.put_aside(other, cx))
        .unwrap();
    let git = removed.path().join(".git");
    std::fs::rename(&git, removed.path().join("no-git")).unwrap();

    let folder = removed.path().to_owned();
    let located = workspace.update(cx, |workspace, cx| workspace.locate(id, folder, cx));
    assert!(located.await.is_err(), "no repository is there");

    assert!(workspace.update(cx, |workspace, cx| workspace.bring_back(removal, cx)));
}

#[gpui::test]
async fn only_the_most_recently_active_repositories_stay_warm(cx: &mut TestAppContext) {
    let repos: Vec<TestRepo> = (0..=WARM_REPOSITORIES)
        .map(|_| TestRepo::script("write a.txt one\ncommit first"))
        .collect();
    let fixture = RepoServices::new(repos[0].home(), cx);
    let workspace = workspace(&fixture, cx);
    let mut ids = Vec::new();
    for repo in &repos {
        ids.push(add(&workspace, repo.path(), cx).await.unwrap().id);
    }

    let warm: Vec<bool> = ids
        .iter()
        .map(|id| model(&workspace, *id, cx).read_with(cx, |model, _| model.is_warm()))
        .collect();
    assert_eq!(warm, [false, true, true, true], "the oldest is parked");
    let parked = model(&workspace, ids[0], cx);
    assert!(
        parked.read_with(cx, |model, _| model.snapshot().is_some()),
        "a parked repository keeps its snapshot"
    );

    workspace.update(cx, |workspace, cx| workspace.activate(ids[0], cx));
    cx.run_until_parked();
    let warm: Vec<bool> = ids
        .iter()
        .map(|id| model(&workspace, *id, cx).read_with(cx, |model, _| model.is_warm()))
        .collect();
    assert_eq!(warm, [true, false, true, true]);
}

#[gpui::test]
fn start_up_lists_the_saved_repositories_and_opens_the_last_used(cx: &mut TestAppContext) {
    let first = TestRepo::script("write a.txt one\ncommit first");
    let second = TestRepo::script("write a.txt one\ncommit first");
    let fixture = RepoServices::new(first.home(), cx);
    let db = &fixture.services.db;
    let one = db.add_repo(first.path(), chrono::Utc::now()).unwrap();
    let two = db.add_repo(second.path(), chrono::Utc::now()).unwrap();
    db.mark_opened(two, chrono::Utc::now()).unwrap();

    let workspace = workspace(&fixture, cx);

    assert_eq!(
        workspace.read_with(cx, |workspace, _| workspace.repositories().len()),
        2
    );
    assert_eq!(active(&workspace, cx), Some(two));
    assert_eq!(state(&model(&workspace, two, cx), cx), RepoState::Open);
    assert_eq!(
        state(&model(&workspace, one, cx), cx),
        RepoState::Idle,
        "the others open when they are needed"
    );
}

#[gpui::test]
async fn window_focus_refreshes_warm_repositories(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let fixture = RepoServices::new(repo.home(), cx);
    let workspace = workspace(&fixture, cx);
    let added = add(&workspace, repo.path(), cx).await.unwrap();
    let model = model(&workspace, added.id, cx);
    let events = record_events(&workspace, cx);

    repo.write("a.txt", "two\n");
    workspace.update(cx, Workspace::window_activated);
    cx.run_until_parked();

    let changed = model.read_with(cx, |model, _| {
        model.snapshot().unwrap().status.entries.len()
    });
    assert_eq!(changed, 1);
    assert_eq!(*events.lock(), [WorkspaceEvent::Focused]);
}

/// A repository located after it moved serves no history page or diff cached
/// before: its snapshot keeps numbering after the old one, so the caches keyed on the old
/// generations never answer again. git is the oracle for what the
/// folder holds now.
#[gpui::test]
async fn a_located_repository_serves_no_history_or_diff_cached_before(cx: &mut TestAppContext) {
    use lycoris_git::{DiffRequest, DiffTarget, LogQuery, LogScope};

    let repo = TestRepo::script("write a.txt v1\ncommit first");
    repo.write("a.txt", "v1-dirty\n");
    let fixture = RepoServices::new(repo.home(), cx);
    let workspace = workspace(&fixture, cx);
    let added = add(&workspace, repo.path(), cx).await.unwrap();
    let model = model(&workspace, added.id, cx);
    let query = LogQuery {
        scope: LogScope::All,
        offset: 0,
        limit: 50,
    };
    let before = model
        .update(cx, |model, cx| model.log(query.clone(), cx))
        .await
        .unwrap();
    assert_eq!(before.commits.len(), 1);
    let diff = model
        .update(cx, |model, cx| {
            model.diff(DiffRequest::new(DiffTarget::Unstaged), cx)
        })
        .await
        .unwrap();
    assert!(format!("{diff:?}").contains("v1-dirty"));
    let generations = |model: &Entity<RepositoryModel>, cx: &mut TestAppContext| {
        model.read_with(cx, |model, _| {
            let snapshot = model.snapshot().unwrap();
            (snapshot.refs_generation, snapshot.status_generation)
        })
    };
    let (refs_before, status_before) = generations(&model, cx);

    // It moves away and goes missing; meanwhile it gets a commit and a new edit (made while
    // back at its old path, where the fixture's git runs), then moves away again.
    let moved = repo.path().with_file_name("moved");
    std::fs::rename(repo.path(), &moved).unwrap();
    workspace.update(cx, Workspace::window_activated);
    cx.run_until_parked();
    assert_eq!(state(&model, cx), RepoState::Missing);
    std::fs::rename(&moved, repo.path()).unwrap();
    repo.write("a.txt", "v2\n");
    repo.git(&["add", "a.txt"]);
    repo.git(&["commit", "-q", "-m", "second"]);
    repo.write("a.txt", "v2-fresh-edit\n");
    std::fs::rename(repo.path(), &moved).unwrap();

    let located = workspace.update(cx, |workspace, cx| {
        workspace.locate(added.id, moved.clone(), cx)
    });
    located.await.unwrap();
    cx.run_until_parked();
    assert_eq!(state(&model, cx), RepoState::Open);

    let (refs_after, status_after) = generations(&model, cx);
    assert!(
        refs_after > refs_before && status_after > status_before,
        "generations only increase: refs {refs_before} → {refs_after}, status {status_before} → {status_after}"
    );
    let after = model
        .update(cx, |model, cx| model.log(query, cx))
        .await
        .unwrap();
    assert_eq!(
        after.commits.len(),
        2,
        "the new commit, not the cached page"
    );
    let diff = model
        .update(cx, |model, cx| {
            model.diff(DiffRequest::new(DiffTarget::Unstaged), cx)
        })
        .await
        .unwrap();
    assert!(
        format!("{diff:?}").contains("v2-fresh-edit"),
        "the edit made while it was away, not the cached diff: {diff:?}"
    );
}
