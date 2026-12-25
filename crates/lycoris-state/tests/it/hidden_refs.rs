//! The editable hidden ref namespaces: a new list reaches every repository, open or
//! opened later, with one read of the refs; the same list reads nothing; and the settings'
//! default list is the engine's.

use gpui::{AppContext as _, Entity, TestAppContext};
use lycoris_git::HiddenRefs;
use lycoris_state::{RepoState, RepositoryModel, Workspace};
use lycoris_store::GitSettings;
use lycoris_testkit::TestRepo;

use crate::support::RepoServices;

fn branch_names(model: &Entity<RepositoryModel>, cx: &mut TestAppContext) -> Vec<String> {
    model.read_with(cx, |model, _| {
        model
            .snapshot()
            .unwrap()
            .branches
            .iter()
            .map(|branch| branch.name.to_string())
            .collect()
    })
}

fn refs_generation(model: &Entity<RepositoryModel>, cx: &mut TestAppContext) -> u64 {
    model.read_with(cx, |model, _| model.snapshot().unwrap().refs_generation)
}

#[test]
fn the_settings_default_list_is_the_engines() {
    assert_eq!(GitSettings::DEFAULT_HIDDEN_REFS, HiddenRefs::DEFAULT);
    assert_eq!(
        HiddenRefs::new(GitSettings::default().hidden_ref_prefixes()),
        HiddenRefs::default()
    );
}

#[gpui::test]
async fn a_new_list_hides_the_refs_of_every_repository_with_one_read(cx: &mut TestAppContext) {
    let script = "write a.txt x\ncommit base\nbranch scratch/one\nbranch topic";
    let (first, second) = (TestRepo::script(script), TestRepo::script(script));
    let fixture = RepoServices::new(first.home(), cx);
    let services = fixture.services.clone();
    let workspace = cx.new(|cx| Workspace::new(services, cx));
    cx.run_until_parked();
    let mut models = Vec::new();
    for repo in [&first, &second] {
        let added = workspace.update(cx, |workspace, cx| {
            workspace.add(repo.path().to_owned(), cx)
        });
        let id = added.await.unwrap().id;
        cx.run_until_parked();
        models.push(workspace.read_with(cx, |workspace, cx| {
            workspace.repository(id, cx).cloned().unwrap()
        }));
    }
    for model in &models {
        assert_eq!(branch_names(model, cx), ["main", "scratch/one", "topic"]);
    }
    let before: Vec<u64> = models
        .iter()
        .map(|model| refs_generation(model, cx))
        .collect();

    let hidden = HiddenRefs::new(["refs/heads/scratch"]);
    workspace.update(cx, |workspace, cx| {
        workspace.set_hidden_refs(hidden.clone(), cx);
    });
    cx.run_until_parked();

    for (model, before) in models.iter().zip(&before) {
        assert_eq!(branch_names(model, cx), ["main", "topic"]);
        assert_eq!(
            refs_generation(model, cx),
            before + 1,
            "the refs were read once, so history pages are read again"
        );
        assert_eq!(
            model.read_with(cx, |model, _| model.state().clone()),
            RepoState::Open
        );
    }
    // Hidden, not gone: git still lists the branch.
    assert!(
        first
            .git(&["for-each-ref", "--format=%(refname)"])
            .contains("refs/heads/scratch/one")
    );

    // The same list again reads nothing (a settings save that leaves the list alone).
    workspace.update(cx, |workspace, cx| workspace.set_hidden_refs(hidden, cx));
    cx.run_until_parked();
    for (model, before) in models.iter().zip(&before) {
        assert_eq!(refs_generation(model, cx), before + 1);
    }

    // A repository added afterwards opens with the list.
    let third = TestRepo::script(script);
    let added = workspace.update(cx, |workspace, cx| {
        workspace.add(third.path().to_owned(), cx)
    });
    let id = added.await.unwrap().id;
    cx.run_until_parked();
    let model = workspace.read_with(cx, |workspace, cx| {
        workspace.repository(id, cx).cloned().unwrap()
    });
    assert_eq!(branch_names(&model, cx), ["main", "topic"]);

    // An empty list shows everything again.
    workspace.update(cx, |workspace, cx| {
        workspace.set_hidden_refs(HiddenRefs::new(Vec::<String>::new()), cx);
    });
    cx.run_until_parked();
    assert_eq!(branch_names(&model, cx), ["main", "scratch/one", "topic"]);
}

/// A list set while a repository is off the list, its removal still undoable, holds for it too
/// when it comes back.
#[gpui::test]
async fn a_repository_brought_back_has_the_list_set_meanwhile(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt x\ncommit base\nbranch scratch/one");
    let fixture = RepoServices::new(repo.home(), cx);
    let services = fixture.services.clone();
    let workspace = cx.new(|cx| Workspace::new(services, cx));
    cx.run_until_parked();
    let added = workspace.update(cx, |workspace, cx| {
        workspace.add(repo.path().to_owned(), cx)
    });
    let id = added.await.unwrap().id;
    cx.run_until_parked();

    let removal = workspace
        .update(cx, |workspace, cx| workspace.put_aside(id, cx))
        .unwrap();
    workspace.update(cx, |workspace, cx| {
        workspace.set_hidden_refs(HiddenRefs::new(["refs/heads/scratch"]), cx);
    });
    cx.run_until_parked();
    assert!(workspace.update(cx, |workspace, cx| workspace.bring_back(removal, cx)));
    cx.run_until_parked();

    let model = workspace.read_with(cx, |workspace, cx| {
        workspace.repository(id, cx).cloned().unwrap()
    });
    assert_eq!(branch_names(&model, cx), ["main"]);
}
