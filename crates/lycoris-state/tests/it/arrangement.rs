//! The user's arrangement in the workspace: pins, manual order,
//! aliases, branch order and branch pins change in memory at once and survive a restart.

use gpui::{AppContext as _, Entity, TestAppContext};
use lycoris_state::{BranchSort, Workspace};
use lycoris_store::RepoId;
use lycoris_testkit::TestRepo;

use crate::support::RepoServices;

fn workspace(fixture: &RepoServices, cx: &mut TestAppContext) -> Entity<Workspace> {
    let services = fixture.services.clone();
    let workspace = cx.new(|cx| Workspace::new(services, cx));
    cx.run_until_parked();
    workspace
}

async fn add(workspace: &Entity<Workspace>, repo: &TestRepo, cx: &mut TestAppContext) -> RepoId {
    let added = workspace.update(cx, |workspace, cx| {
        workspace.add(repo.path().to_owned(), cx)
    });
    let added = added.await.unwrap();
    cx.run_until_parked();
    added.id
}

fn order(workspace: &Entity<Workspace>, cx: &mut TestAppContext) -> Vec<RepoId> {
    workspace.read_with(cx, |workspace, cx| {
        workspace
            .repositories()
            .iter()
            .map(|model| model.read(cx).id)
            .collect()
    })
}

/// Three repositories, listed in the order added (a, b, c).
async fn three(
    cx: &mut TestAppContext,
) -> ([TestRepo; 3], RepoServices, Entity<Workspace>, [RepoId; 3]) {
    let repos = [(); 3].map(|()| TestRepo::script("write a.txt one\ncommit first"));
    let fixture = RepoServices::new(repos[0].home(), cx);
    let workspace = workspace(&fixture, cx);
    let mut ids = Vec::new();
    for repo in &repos {
        ids.push(add(&workspace, repo, cx).await);
    }
    let ids = [ids[0], ids[1], ids[2]];
    assert_eq!(order(&workspace, cx), ids);
    (repos, fixture, workspace, ids)
}

#[gpui::test]
async fn pinning_and_moving_change_the_list_at_once_and_survive_a_restart(cx: &mut TestAppContext) {
    let (_repos, fixture, workspace, [a, b, c]) = three(cx).await;

    // Shown in the same update, before any background write runs.
    workspace.update(cx, |workspace, cx| {
        workspace.set_pinned(c, true, cx).detach();
        assert!(workspace.is_pinned(c));
        let shown: Vec<RepoId> = workspace
            .repositories()
            .iter()
            .map(|model| model.read(cx).id)
            .collect();
        assert_eq!(shown, [c, a, b], "pinned first");
    });
    cx.run_until_parked();
    // An unpinned repository cannot move above the pinned group.
    workspace.update(cx, |workspace, cx| {
        let save = workspace.move_repository(b, 0, cx);
        assert!(save.is_some());
        save.into_iter().for_each(gpui::Task::detach);
    });
    assert_eq!(
        order(&workspace, cx),
        [c, b, a],
        "b moved to the top of its group"
    );
    workspace.update(cx, |workspace, cx| {
        assert!(
            workspace.move_repository(b, 1, cx).is_none(),
            "already there"
        );
    });
    cx.run_until_parked();

    let restarted = self::workspace(&fixture, cx);

    assert_eq!(order(&restarted, cx), [c, b, a]);
    assert!(restarted.read_with(cx, |workspace, _| workspace.is_pinned(c)));

    // Unpinning puts it at the start of the others; that survives too.
    restarted.update(cx, |workspace, cx| {
        workspace.set_pinned(c, false, cx).detach();
    });
    cx.run_until_parked();
    assert_eq!(order(&self::workspace(&fixture, cx), cx), [c, b, a]);
    assert!(!fixture.services.db.repo(c).unwrap().unwrap().pinned);
}

#[gpui::test]
async fn aliases_branch_order_and_branch_pins_survive_a_restart(cx: &mut TestAppContext) {
    let (_repos, fixture, workspace, [a, b, _]) = three(cx).await;

    workspace.update(cx, |workspace, cx| {
        workspace.set_alias(a, "  web app  ", cx).detach();
        workspace.set_branch_sort(a, BranchSort::Date, cx).detach();
        workspace
            .set_branch_pinned(a, "refs/heads/main", true, cx)
            .detach();
        workspace
            .set_branch_pinned(a, "refs/heads/dev", true, cx)
            .detach();
        workspace
            .set_branch_pinned(b, "refs/heads/x", true, cx)
            .detach();
        workspace
            .branch_renamed(b, "refs/heads/x", "refs/heads/y", cx)
            .detach();
        // All of it shows before the writes run.
        assert_eq!(workspace.alias(a).map(AsRef::as_ref), Some("web app"));
        let model = workspace.repository(a, cx).unwrap().read(cx);
        assert_eq!(workspace.display_name(model), "web app");
        assert_eq!(workspace.branch_sort(a), BranchSort::Date);
    });
    cx.run_until_parked();

    let restarted = self::workspace(&fixture, cx);

    restarted.read_with(cx, |workspace, cx| {
        assert_eq!(workspace.alias(a).map(AsRef::as_ref), Some("web app"));
        assert_eq!(workspace.alias(b), None);
        let model = workspace.repository(b, cx).unwrap().read(cx);
        assert_eq!(
            workspace.display_name(model),
            *model.name(),
            "the folder name"
        );
        assert_eq!(workspace.branch_sort(a), BranchSort::Date);
        assert_eq!(workspace.branch_sort(b), BranchSort::Name);
        assert_eq!(
            workspace.branch_pins(a),
            ["refs/heads/main", "refs/heads/dev"]
        );
        assert_eq!(workspace.branch_pins(b), ["refs/heads/y"]);
    });

    // Clearing comes back cleared.
    restarted.update(cx, |workspace, cx| {
        workspace.set_alias(a, "   ", cx).detach();
        workspace.set_branch_sort(a, BranchSort::Name, cx).detach();
        workspace
            .set_branch_pinned(a, "refs/heads/main", false, cx)
            .detach();
    });
    cx.run_until_parked();
    self::workspace(&fixture, cx).read_with(cx, |workspace, _| {
        assert_eq!(workspace.alias(a), None);
        assert_eq!(workspace.branch_sort(a), BranchSort::Name);
        assert_eq!(workspace.branch_pins(a), ["refs/heads/dev"]);
    });
}

#[gpui::test]
async fn removing_a_repository_forgets_its_arrangement(cx: &mut TestAppContext) {
    let (_repos, fixture, workspace, [a, b, c]) = three(cx).await;
    workspace.update(cx, |workspace, cx| {
        workspace.set_pinned(b, true, cx).detach();
        workspace.set_alias(b, "pinned one", cx).detach();
        workspace
            .set_branch_pinned(b, "refs/heads/main", true, cx)
            .detach();
    });
    cx.run_until_parked();

    workspace.update(cx, |workspace, cx| workspace.remove(b, cx).detach());
    cx.run_until_parked();

    workspace.read_with(cx, |workspace, _| {
        assert!(!workspace.is_pinned(b));
        assert_eq!(workspace.alias(b), None);
        assert_eq!(workspace.branch_pins(b), [] as [String; 0]);
    });
    assert_eq!(order(&workspace, cx), [a, c]);
    assert!(fixture.services.db.branch_pins().unwrap().is_empty());
}
