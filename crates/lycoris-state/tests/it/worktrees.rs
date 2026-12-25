//! Worktree lists and the workspace's worktree grouping.

use std::path::{Path, PathBuf};

use gpui::{AppContext as _, Entity, TestAppContext};
use lycoris_git::command_log;
use lycoris_state::{RefreshScope, Workspace, WorktreeLists};
use lycoris_store::RepoId;
use lycoris_testkit::TestRepo;

use crate::support::RepoServices;

/// A repository with the branches `topic` and `other`, and a folder for its worktrees.
fn fixture() -> (TestRepo, tempfile::TempDir) {
    let repo = TestRepo::script(
        "write a.txt one
         commit first
         branch topic
         branch other",
    );
    (repo, tempfile::tempdir().unwrap())
}

/// Adds a linked worktree on `branch` with git itself and returns its canonical folder.
fn link(repo: &TestRepo, dir: &tempfile::TempDir, branch: &str) -> PathBuf {
    let path = dir.path().canonicalize().unwrap().join(branch);
    repo.git(&["worktree", "add", path.to_str().unwrap(), branch]);
    path
}

fn workspace(fixture: &RepoServices, cx: &mut TestAppContext) -> Entity<Workspace> {
    let services = fixture.services.clone();
    let workspace = cx.new(|cx| Workspace::new(services, cx));
    cx.run_until_parked();
    workspace
}

async fn add(workspace: &Entity<Workspace>, path: &Path, cx: &mut TestAppContext) -> RepoId {
    let added = workspace.update(cx, |workspace, cx| workspace.add(path.to_owned(), cx));
    let added = added.await.unwrap();
    cx.run_until_parked();
    added.id
}

/// The folders and branches `lists` holds for `id`.
fn listed(
    lists: &Entity<WorktreeLists>,
    id: RepoId,
    cx: &mut TestAppContext,
) -> Option<Vec<(PathBuf, Option<String>)>> {
    lists.read_with(cx, |lists, _| {
        lists.worktrees(id).map(|worktrees| {
            worktrees
                .iter()
                .map(|worktree| {
                    (
                        worktree.path.clone(),
                        worktree.branch_name().map(ToString::to_string),
                    )
                })
                .collect()
        })
    })
}

fn worktree_processes_since(since: u64) -> usize {
    command_log()
        .entries()
        .into_iter()
        .filter(|entry| entry.sequence > since && entry.line.contains("worktree"))
        .count()
}

#[gpui::test]
async fn the_list_is_read_when_the_repository_opens_and_again_when_refs_change(
    cx: &mut TestAppContext,
) {
    let (repo, dir) = fixture();
    let topic = link(&repo, &dir, "topic");
    let fixture = RepoServices::new(repo.home(), cx);
    let workspace = workspace(&fixture, cx);
    let lists = cx.new(|cx| WorktreeLists::new(workspace.clone(), cx));

    let id = add(&workspace, repo.path(), cx).await;

    let main = repo.git(&["branch", "--show-current"]).trim().to_owned();
    assert_eq!(
        listed(&lists, id, cx).unwrap(),
        [
            (repo.path().to_owned(), Some(main.clone())),
            (topic.clone(), Some("topic".to_owned())),
        ],
        "read at open, nobody asked"
    );
    assert_eq!(
        lists.read_with(cx, |lists, _| lists
            .checked_out_at(id, b"refs/heads/topic")
            .map(Path::to_owned)),
        Some(topic.clone())
    );
    assert_eq!(
        lists.read_with(cx, |lists, _| lists
            .checked_out_at(id, b"refs/heads/other")
            .map(Path::to_owned)),
        None
    );

    // Another worktree appears behind the app's back; the branch refresh the watcher's
    // event leads to brings the list up to date.
    let other = link(&repo, &dir, "other");
    let model = workspace.read_with(cx, |workspace, cx| workspace.repository(id, cx).cloned());
    model
        .unwrap()
        .update(cx, |model, cx| model.refresh(RefreshScope::BRANCHES, cx));
    cx.run_until_parked();

    // git lists the linked ones by the name it gave them.
    assert_eq!(
        listed(&lists, id, cx).unwrap(),
        [
            (repo.path().to_owned(), Some(main)),
            (other, Some("other".to_owned())),
            (topic, Some("topic".to_owned())),
        ]
    );
}

#[gpui::test]
async fn an_ordinary_repository_is_listed_without_a_worktree_process(cx: &mut TestAppContext) {
    let (repo, _dir) = fixture();
    let fixture = RepoServices::new(repo.home(), cx);
    let workspace = workspace(&fixture, cx);
    let lists = cx.new(|cx| WorktreeLists::new(workspace.clone(), cx));
    let since = command_log().recorded();

    let id = add(&workspace, repo.path(), cx).await;

    let list = listed(&lists, id, cx).unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].0, repo.path());
    assert_eq!(worktree_processes_since(since), 0);
}

#[gpui::test]
async fn uncommitted_changes_are_read_only_when_asked(cx: &mut TestAppContext) {
    let (repo, dir) = fixture();
    let topic = link(&repo, &dir, "topic");
    let other = link(&repo, &dir, "other");
    std::fs::write(topic.join("scratch.txt"), "untracked").unwrap();
    let fixture = RepoServices::new(repo.home(), cx);
    let workspace = workspace(&fixture, cx);
    let lists = cx.new(|cx| WorktreeLists::new(workspace.clone(), cx));
    let id = add(&workspace, repo.path(), cx).await;

    let dirty = |lists: &Entity<WorktreeLists>, path: &Path, cx: &mut TestAppContext| {
        lists.read_with(cx, |lists, _| lists.is_dirty(path))
    };
    assert_eq!(
        dirty(&lists, &topic, cx),
        None,
        "nothing read before it is asked for"
    );

    lists.update(cx, |lists, cx| lists.refresh_dirty(id, cx));
    // The repository that is open answers from its snapshot, in the same update.
    assert_eq!(dirty(&lists, repo.path(), cx), Some(false));
    assert_eq!(
        dirty(&lists, &topic, cx),
        None,
        "the others arrive from the background"
    );
    cx.run_until_parked();

    assert_eq!(dirty(&lists, &topic, cx), Some(true));
    assert_eq!(dirty(&lists, &other, cx), Some(false));
}

/// A worktree that is in the repository list but parked is watched by nothing: its snapshot
/// says how it was when it was last used, which showed a worktree with work in it as clean.
#[gpui::test]
async fn a_parked_worktree_is_read_for_uncommitted_changes(cx: &mut TestAppContext) {
    let (repo, dir) = fixture();
    let topic = link(&repo, &dir, "topic");
    let fixture = RepoServices::new(repo.home(), cx);
    let workspace = workspace(&fixture, cx);
    let lists = cx.new(|cx| WorktreeLists::new(workspace.clone(), cx));
    let id = add(&workspace, repo.path(), cx).await;
    let linked = add(&workspace, &topic, cx).await;
    workspace
        .read_with(cx, |workspace, cx| {
            workspace.repository(linked, cx).cloned()
        })
        .unwrap()
        .update(cx, |model, cx| model.set_warm(false, cx));
    std::fs::write(topic.join("scratch.txt"), "untracked").unwrap();

    lists.update(cx, |lists, cx| lists.refresh_dirty(id, cx));
    cx.run_until_parked();

    assert_eq!(
        lists.read_with(cx, |lists, _| lists.is_dirty(&topic)),
        Some(true)
    );
}

/// A worktree just being opened publishes its branch before its changes were read: until then
/// its snapshot lists none, which is not "clean".
#[gpui::test]
async fn a_worktree_still_being_opened_is_not_taken_for_clean(cx: &mut TestAppContext) {
    let (repo, dir) = fixture();
    let topic = link(&repo, &dir, "topic");
    std::fs::write(topic.join("scratch.txt"), "untracked").unwrap();
    let fixture = RepoServices::new(repo.home(), cx);
    let workspace = workspace(&fixture, cx);
    let lists = cx.new(|cx| WorktreeLists::new(workspace.clone(), cx));
    let id = add(&workspace, repo.path(), cx).await;
    workspace
        .update(cx, |workspace, cx| workspace.add(topic.clone(), cx))
        .detach();
    let opened = |cx: &mut TestAppContext| {
        workspace.read_with(cx, |workspace, cx| {
            let model = workspace.repository_at(&topic, cx)?.read(cx);
            model.is_warm().then(|| model.snapshot().cloned())?
        })
    };
    // One task at a time, up to the first snapshot.
    let first = loop {
        if let Some(snapshot) = opened(cx) {
            break snapshot;
        }
        assert!(cx.executor().tick(), "the worktree never opened");
    };
    assert!(first.status_pending);

    lists.update(cx, |lists, cx| lists.refresh_dirty(id, cx));
    cx.run_until_parked();

    assert_eq!(
        lists.read_with(cx, |lists, _| lists.is_dirty(&topic)),
        Some(true)
    );
}

/// What was read about a removed worktree goes with it: one made again in the same folder
/// starts unknown.
#[gpui::test]
async fn a_removed_worktree_takes_its_uncommitted_changes_mark_with_it(cx: &mut TestAppContext) {
    let (repo, dir) = fixture();
    let topic = link(&repo, &dir, "topic");
    std::fs::write(topic.join("scratch.txt"), "untracked").unwrap();
    let fixture = RepoServices::new(repo.home(), cx);
    let workspace = workspace(&fixture, cx);
    let lists = cx.new(|cx| WorktreeLists::new(workspace.clone(), cx));
    let id = add(&workspace, repo.path(), cx).await;
    lists.update(cx, |lists, cx| lists.refresh_dirty(id, cx));
    cx.run_until_parked();
    let dirty = |cx: &mut TestAppContext| lists.read_with(cx, |lists, _| lists.is_dirty(&topic));
    assert_eq!(dirty(cx), Some(true));

    repo.git(&["worktree", "remove", "--force", topic.to_str().unwrap()]);
    lists.update(cx, |lists, cx| lists.refresh(id, cx));
    cx.run_until_parked();
    assert_eq!(dirty(cx), None);

    link(&repo, &dir, "topic");
    lists.update(cx, |lists, cx| lists.refresh(id, cx));
    cx.run_until_parked();
    assert_eq!(dirty(cx), None, "a new worktree, not read yet");
}

#[gpui::test]
async fn a_linked_worktree_is_grouped_under_its_listed_main_repository(cx: &mut TestAppContext) {
    let (repo, dir) = fixture();
    let topic = link(&repo, &dir, "topic");
    let unrelated = TestRepo::script("write b.txt one\ncommit first");
    let fixture = RepoServices::new(repo.home(), cx);
    let workspace_entity = workspace(&fixture, cx);

    // The linked worktree first: its main repository is not listed yet.
    let linked = add(&workspace_entity, &topic, cx).await;
    let main_of = |id: RepoId, cx: &mut TestAppContext| {
        workspace_entity.read_with(cx, |workspace, cx| workspace.main_worktree(id, cx))
    };
    assert_eq!(main_of(linked, cx), None);
    assert!(workspace_entity.read_with(cx, |workspace, _| workspace.is_linked_worktree(linked)));

    let main = add(&workspace_entity, repo.path(), cx).await;
    let other = add(&workspace_entity, unrelated.path(), cx).await;
    assert_eq!(main_of(linked, cx), Some(main));
    assert_eq!(main_of(main, cx), None);
    assert_eq!(main_of(other, cx), None);

    // Nothing about it is stored: a new workspace over the same database works it out again.
    let reloaded = workspace(&fixture, cx);
    assert_eq!(
        reloaded.read_with(cx, |workspace, cx| workspace.main_worktree(linked, cx)),
        Some(main)
    );
    let columns = fixture.services.db.repos().unwrap();
    assert_eq!(columns.len(), 3);
}

/// A read still out when its repository leaves the list does not bring the mark back,
/// whichever of the two ends first.
#[gpui::test(iterations = 12)]
async fn a_worktree_read_while_it_leaves_the_list_gets_no_mark(cx: &mut TestAppContext) {
    let (repo, dir) = fixture();
    let topic = link(&repo, &dir, "topic");
    std::fs::write(topic.join("scratch.txt"), "untracked").unwrap();
    let fixture = RepoServices::new(repo.home(), cx);
    let workspace = workspace(&fixture, cx);
    let lists = cx.new(|cx| WorktreeLists::new(workspace.clone(), cx));
    let id = add(&workspace, repo.path(), cx).await;
    cx.run_until_parked();

    lists.update(cx, |lists, cx| lists.refresh_dirty(id, cx));
    workspace
        .update(cx, |workspace, cx| workspace.remove(id, cx))
        .await
        .unwrap();
    cx.run_until_parked();

    assert_eq!(lists.read_with(cx, |lists, _| lists.is_dirty(&topic)), None);
}
