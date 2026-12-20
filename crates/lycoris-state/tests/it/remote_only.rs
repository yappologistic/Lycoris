//! The history graph's "show remote-only branches" choice, remembered per repository across
//! sessions through the app database.

use gpui::{AppContext as _, TestAppContext};
use lycoris_state::{RemoteOnlyBranches, RepositoryModel};
use lycoris_testkit::TestRepo;

use crate::support::RepoServices;

#[gpui::test]
fn the_choice_is_read_when_the_repository_opens_and_kept_for_the_next_session(
    cx: &mut TestAppContext,
) {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let other = TestRepo::script("write a.txt one\ncommit first");
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.model(repo.path(), cx);
    let neighbour = fixture.open(other.path(), cx);
    model.read_with(cx, |model, _| {
        assert_eq!(model.remote_only_branches(), None);
    });

    model.update(cx, RepositoryModel::load);
    cx.run_until_parked();
    model.read_with(cx, |model, _| {
        assert_eq!(
            model.remote_only_branches(),
            Some(RemoteOnlyBranches::Automatic),
            "nothing chosen yet"
        );
    });

    model.update(cx, |model, cx| {
        model.set_remote_only_branches(RemoteOnlyBranches::Hidden, cx);
    });
    model.read_with(cx, |model, _| {
        assert_eq!(
            model.remote_only_branches(),
            Some(RemoteOnlyBranches::Hidden)
        );
    });
    cx.run_until_parked();

    // The next session: a new model of the same repository reads the choice back.
    let (id, path) = model.read_with(cx, |model, _| (model.id, model.path().to_owned()));
    let services = fixture.services.clone();
    let next = cx.new(|_| RepositoryModel::new(id, path, services));
    next.update(cx, RepositoryModel::load);
    cx.run_until_parked();
    next.read_with(cx, |model, _| {
        assert_eq!(
            model.remote_only_branches(),
            Some(RemoteOnlyBranches::Hidden)
        );
    });
    neighbour.read_with(cx, |model, _| {
        assert_eq!(
            model.remote_only_branches(),
            Some(RemoteOnlyBranches::Automatic),
            "per repository"
        );
    });
}

#[gpui::test]
fn a_choice_made_while_the_repository_opens_wins_over_the_stored_one(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.model(repo.path(), cx);
    let id = model.read_with(cx, |model, _| model.id);
    fixture
        .services
        .db
        .set_remote_only_branches(id, RemoteOnlyBranches::Shown)
        .unwrap();

    model.update(cx, RepositoryModel::load);
    model.update(cx, |model, cx| {
        model.set_remote_only_branches(RemoteOnlyBranches::Hidden, cx);
    });
    cx.run_until_parked();
    model.read_with(cx, |model, _| {
        assert_eq!(
            model.remote_only_branches(),
            Some(RemoteOnlyBranches::Hidden)
        );
    });
    assert_eq!(
        fixture.services.db.remote_only_branches(id).unwrap(),
        RemoteOnlyBranches::Hidden
    );
}

/// Each toggle writes in the background and the test executor runs background work in a
/// different order for each seed: whatever the order, the last choice is the stored one.
#[gpui::test(iterations = 30)]
fn quick_toggles_store_the_last_choice(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let fixture = RepoServices::new(repo.home(), cx);
    let model = fixture.open(repo.path(), cx);
    let id = model.read_with(cx, |model, _| model.id);

    model.update(cx, |model, cx| {
        for choice in [
            RemoteOnlyBranches::Shown,
            RemoteOnlyBranches::Hidden,
            RemoteOnlyBranches::Shown,
            RemoteOnlyBranches::Hidden,
        ] {
            model.set_remote_only_branches(choice, cx);
        }
    });
    // The repository is closed before the writes ran: they still finish.
    drop(model);
    cx.run_until_parked();
    assert_eq!(
        fixture.services.db.remote_only_branches(id).unwrap(),
        RemoteOnlyBranches::Hidden
    );
}
