//! Branch writes over real repositories, with git as the oracle: create (and its refusal of a
//! taken name), rename locally and on the remote, delete with Undo, the force step for an
//! unmerged branch, deleting on the remote, the switcher (remote branches, creating from the
//! filter, hidden namespaces), switching with uncommitted changes, and rebase onto a branch.
//! Also "Delete current branch…" (Ctrl+Shift+D), "Copy branch name", and the row menus of the
//! switcher and the Branches list.

use gpui::{Context, Entity, TestAppContext, VisualTestContext, Window};
use lycoris_app::branches::{
    CreateBranchDialog, DeleteBranchDialog, DeleteRemoteBranchDialog, RebaseDialog,
    RenameBranchDialog, SameNameDialog, SwitchDialog, switch_to,
};
use lycoris_app::{AppState, Screen, Shell};
use lycoris_git::{CarryChanges, CheckoutTarget, RebasePreview};
use lycoris_state::{NoticeAction, RepositoryModel};
use lycoris_store::SwitchWithChanges;
use lycoris_testkit::TestRepo;

use crate::operations::{banners, dialog, last_toast, press};
use crate::support::{TestApp, active_model};

/// `main` with one commit and a merged branch `feature` at the same commit.
const TWO_BRANCHES: &str = "write a.txt one\ncommit first\nbranch feature";

/// What the title bar's branch indicator (lycoris-state `SyncService`) asks GitHub once when
/// it starts following `branch` of `repo` (`owner/name`) whose pushed tip is `pushed`: the
/// branch's pull requests (none), then the check runs and combined status of the pushed
/// commit: one finished, passing check, so the checks poll stops after this one read
/// ("stopping when all checks are terminal") and advancing the clock asks
/// nothing more. Starting again (switching back to the branch) asks the pull requests again,
/// and the checks only if they had not settled.
pub(crate) fn quiet_branch(repo: &str, branch: &str, pushed: &str) -> Vec<String> {
    use crate::pull_requests::get;
    let api = format!("https://api.github.com/repos/{repo}");
    vec![
        no_branch_pulls(repo, branch),
        get(
            &format!("{api}/commits/{pushed}/check-runs?per_page=100"),
            serde_json::json!({ "total_count": 1, "check_runs": [{
                "name": "build",
                "status": "completed",
                "conclusion": "success",
                "started_at": "2026-12-03T10:00:00Z",
                "completed_at": "2026-12-03T10:01:12Z",
                "details_url": format!("https://github.com/{repo}/actions/runs/1/job/1"),
                "html_url": null,
                "app": { "slug": "github-actions" }
            }] }),
        ),
        get(
            &format!("{api}/commits/{pushed}/status?per_page=100"),
            serde_json::json!({ "state": "pending", "statuses": [] }),
        ),
    ]
}

/// The pull requests from `branch` of `repo` (`owner/name`) as the branch indicator asks for
/// them, on each start of following the branch: none.
pub(crate) fn no_branch_pulls(repo: &str, branch: &str) -> String {
    let owner = repo.split('/').next().unwrap_or(repo);
    crate::pull_requests::get(
        &format!(
            "https://api.github.com/repos/{repo}/pulls?head={owner}%3A{branch}\
             &state=all&sort=updated&direction=desc&per_page=10"
        ),
        serde_json::json!([]),
    )
}

/// [`quiet_branch`] plus the branch's rules (read once per branch per run): none.
pub(crate) fn quiet_followed_branch(repo: &str, branch: &str, pushed: &str) -> Vec<String> {
    let mut exchanges = quiet_branch(repo, branch, pushed);
    exchanges.push(crate::pull_requests::get(
        &format!("https://api.github.com/repos/{repo}/rules/branches/{branch}?per_page=100"),
        serde_json::json!([]),
    ));
    exchanges
}

fn keys(cx: &mut VisualTestContext, keys: &str) {
    cx.simulate_keystrokes(keys);
    cx.run_until_parked();
}

fn current_branch(repo: &TestRepo) -> String {
    repo.git(&["branch", "--show-current"]).trim().to_owned()
}

fn local_branches(repo: &TestRepo) -> Vec<String> {
    repo.git(&["branch", "--format=%(refname:short)"])
        .lines()
        .map(str::to_owned)
        .collect()
}

fn remote_refs(origin: &TestRepo) -> String {
    origin.git(&["ls-remote", "--heads", "."])
}

/// Opens a dialog the way the screen does: the shell records the focus from before the dialog
/// was built, so closing the dialog hands it back.
fn open<V: gpui::Render + gpui::Focusable + 'static>(
    cx: &mut VisualTestContext,
    build: impl FnOnce(Entity<RepositoryModel>, &mut Window, &mut Context<'_, V>) -> V,
) -> Entity<V> {
    let model = active_model(cx).expect("a repository is open");
    let view = cx.update(|window, cx| {
        Shell::open_dialog(window, cx, |window, cx| build(model, window, cx))
            .expect("the shell is open")
    });
    cx.run_until_parked();
    view
}

fn set_text(field: &Entity<lycoris_ui::TextInput>, text: &str, cx: &mut VisualTestContext) {
    let text = text.to_owned();
    field.update(cx, |field, cx| field.set_text(&text, cx));
}

#[gpui::test]
fn new_branch_creates_a_branch_and_switches_to_it(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(TWO_BRANCHES, cx);
    keys(cx, "ctrl-shift-n");
    let create = dialog::<CreateBranchDialog>(&app, cx).expect("the create dialog opens");

    // A taken name is refused in place, and nothing changes.
    let field = create.read_with(cx, |dialog, _| dialog.name_field().clone());
    set_text(&field, "feature", cx);
    create.update_in(cx, CreateBranchDialog::create);
    cx.run_until_parked();
    assert!(
        dialog::<CreateBranchDialog>(&app, cx).is_some(),
        "the dialog stays"
    );
    assert_eq!(current_branch(app.repo()), "main");

    set_text(&field, "parser/fast path", cx);
    create.update_in(cx, CreateBranchDialog::create);
    cx.run_until_parked();
    assert_eq!(
        current_branch(app.repo()),
        "parser/fast-path",
        "the name is made valid, then switched to"
    );
    assert!(dialog::<CreateBranchDialog>(&app, cx).is_none());

    // Closing the dialog handed the focus back, so the Workspace's Ctrl+Z reaches Undo and
    // reverses the switch.
    keys(cx, "ctrl-z");
    assert_eq!(current_branch(app.repo()), "main");
}

#[gpui::test]
fn rename_renames_the_branch_here_and_on_the_remote(cx: &mut TestAppContext) {
    let origin = TestRepo::new_bare();
    let seed = TestRepo::clone_of(&origin);
    seed.run("write a.txt one\ncommit first\ngit push -q origin HEAD");
    seed.run("branch topic\nswitch topic\ngit push -q -u origin topic");
    let repo = TestRepo::clone_of(&origin);
    repo.run("switch topic");
    let (app, cx) = TestApp::with(repo, cx);

    keys(cx, "ctrl-shift-r");
    let rename = dialog::<RenameBranchDialog>(&app, cx).expect("the rename dialog opens");
    let field = rename.read_with(cx, |dialog, _| dialog.name_field().clone());
    set_text(&field, "topic-renamed", cx);
    keys(cx, "enter");

    assert_eq!(current_branch(app.repo()), "topic-renamed");
    let refs = remote_refs(&origin);
    assert!(refs.contains("refs/heads/topic-renamed"), "{refs}");
    assert!(!refs.contains("refs/heads/topic\n"), "{refs}");
    assert_eq!(
        app.repo()
            .git(&["rev-parse", "--abbrev-ref", "topic-renamed@{upstream}"]),
        "origin/topic-renamed\n"
    );
}

/// A clone on `topic`, a branch its origin has too, and that origin.
fn clone_on_topic() -> (TestRepo, TestRepo) {
    let origin = TestRepo::new_bare();
    let seed = TestRepo::clone_of(&origin);
    seed.run("write a.txt one\ncommit first\ngit push -q origin HEAD");
    seed.run("branch topic\nswitch topic\ngit push -q -u origin topic");
    let repo = TestRepo::clone_of(&origin);
    repo.run("switch topic");
    (repo, origin)
}

/// Presses Enter and, before git has done anything, Escape.
fn confirm_then_cancel(cx: &mut VisualTestContext) {
    cx.update(|window, cx| {
        for key in ["enter", "escape"] {
            window.dispatch_keystroke(gpui::Keystroke::parse(key).unwrap(), cx);
        }
    });
    cx.run_until_parked();
}

/// Cancelled before the remote was asked, a rename leaves it alone, and says so.
#[gpui::test]
fn cancelling_a_rename_leaves_the_remote_alone_and_says_so(cx: &mut TestAppContext) {
    let (repo, origin) = clone_on_topic();
    let (app, cx) = TestApp::with(repo, cx);
    keys(cx, "ctrl-shift-r");
    let rename = dialog::<RenameBranchDialog>(&app, cx).expect("the rename dialog opens");
    let field = rename.read_with(cx, |dialog, _| dialog.name_field().clone());
    set_text(&field, "renamed", cx);
    drop(rename);
    confirm_then_cancel(cx);

    assert!(dialog::<RenameBranchDialog>(&app, cx).is_none());
    assert_eq!(current_branch(app.repo()), "renamed");
    let refs = remote_refs(&origin);
    assert!(refs.contains("refs/heads/topic"), "{refs}");
    assert!(!refs.contains("refs/heads/renamed"), "{refs}");
    let said = crate::operations::all_notices(cx);
    assert!(
        said.iter()
            .any(|notice| notice.title.starts_with("topic is still on origin. Only ")),
        "a notice says what is left: {said:?}"
    );
}

/// The same for a delete.
#[gpui::test]
fn cancelling_a_delete_leaves_the_remote_alone_and_says_so(cx: &mut TestAppContext) {
    let (repo, origin) = clone_on_topic();
    repo.run("switch main");
    let (app, cx) = TestApp::with(repo, cx);
    open(cx, |model, window, cx| {
        DeleteBranchDialog::new(model, "topic".to_owned(), window, cx)
    });
    // "Also delete origin/topic".
    let also = cx
        .debug_bounds("delete-on-remote")
        .expect("the box is drawn");
    let checkbox = gpui::point(also.left() + gpui::px(8.), also.center().y);
    cx.simulate_click(checkbox, gpui::Modifiers::none());
    let delete = dialog::<DeleteBranchDialog>(&app, cx).expect("the delete dialog opens");
    delete.update_in(cx, DeleteBranchDialog::delete);
    drop(delete);
    app.shell.update_in(cx, Shell::close_dialog);
    cx.run_until_parked();

    assert!(dialog::<DeleteBranchDialog>(&app, cx).is_none());
    assert_eq!(local_branches(app.repo()), ["main"]);
    let refs = remote_refs(&origin);
    assert!(refs.contains("refs/heads/topic"), "{refs}");
    let said = crate::operations::all_notices(cx);
    assert!(
        said.iter()
            .any(|notice| notice.title.starts_with("topic is still on origin. Only ")),
        "a notice says what is left: {said:?}"
    );
}

/// A branch git refused after the dialog was closed is not missed silently.
#[gpui::test]
fn a_branch_refused_after_the_dialog_closed_is_said(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(TWO_BRANCHES, cx);
    open(cx, |model, window, cx| {
        CreateBranchDialog::new(model, None, "main".into(), "feature", window, cx)
    });
    confirm_then_cancel(cx);
    assert!(dialog::<CreateBranchDialog>(&app, cx).is_none());

    let toast = last_toast(cx).expect("a notice says why");
    assert_eq!(
        toast.title.as_ref(),
        "Couldn't create the branch feature: A branch named \u{201c}feature\u{201d} already exists."
    );
}

#[gpui::test]
fn deleting_a_branch_can_be_undone(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(TWO_BRANCHES, cx);
    let before = app.repo().rev_parse("feature");
    open(cx, |model, window, cx| {
        DeleteBranchDialog::new(model, "feature".to_owned(), window, cx)
    });
    // Enter confirms (the dialog holds the focus), and closing it hands the focus back so
    // the Workspace's Ctrl+Z reaches Undo.
    keys(cx, "enter");
    assert_eq!(local_branches(app.repo()), ["main"]);
    assert!(dialog::<DeleteBranchDialog>(&app, cx).is_none());

    let toast = last_toast(cx).expect("a toast offers Undo");
    assert!(toast.title.contains("feature"), "{}", toast.title);
    assert!(
        toast
            .actions
            .iter()
            .any(|action| matches!(action, NoticeAction::Undo(_)))
    );
    keys(cx, "ctrl-z");
    assert_eq!(app.repo().rev_parse("feature"), before);
}

#[gpui::test]
fn an_unmerged_branch_needs_a_second_confirmation(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write a.txt one\ncommit first\nbranch spike\nswitch spike\nwrite b.txt two\n\
         commit spike work\nswitch main",
        cx,
    );
    let delete = open(cx, |model, window, cx| {
        DeleteBranchDialog::new(model, "spike".to_owned(), window, cx)
    });

    delete.update_in(cx, DeleteBranchDialog::delete);
    cx.run_until_parked();
    assert!(delete.read_with(cx, |dialog, _| dialog.is_asking_to_force()));
    assert_eq!(local_branches(app.repo()), ["main", "spike"], "git refused");

    keys(cx, "enter");
    assert_eq!(local_branches(app.repo()), ["main"]);
}

#[gpui::test]
fn deleting_a_remote_branch_removes_it_there(cx: &mut TestAppContext) {
    let origin = TestRepo::new_bare();
    let seed = TestRepo::clone_of(&origin);
    seed.run("write a.txt one\ncommit first\ngit push -q origin HEAD\ngit push -q origin HEAD:old");
    let repo = TestRepo::clone_of(&origin);
    let (_app, cx) = TestApp::with(repo, cx);
    assert!(remote_refs(&origin).contains("refs/heads/old"));

    open(cx, |model, window, cx| {
        DeleteRemoteBranchDialog::new(model, "origin".to_owned(), "old".to_owned(), window, cx)
    });
    keys(cx, "enter");

    let refs = remote_refs(&origin);
    assert!(!refs.contains("refs/heads/old"), "{refs}");
    assert!(refs.contains("refs/heads/main"), "{refs}");
}

#[gpui::test]
fn the_switcher_checks_out_a_remote_branch_as_a_tracking_branch(cx: &mut TestAppContext) {
    let origin = TestRepo::new_bare();
    let seed = TestRepo::clone_of(&origin);
    seed.run("write a.txt one\ncommit first\ngit push -q origin HEAD");
    seed.run(
        "branch review\nswitch review\nwrite r.txt r\ncommit review\ngit push -q origin review",
    );
    let repo = TestRepo::clone_of(&origin);
    let (app, cx) = TestApp::with(repo, cx);

    keys(cx, "ctrl-b");
    cx.simulate_input("review");
    cx.run_until_parked();
    keys(cx, "enter");

    assert_eq!(current_branch(app.repo()), "review");
    assert_eq!(
        app.repo()
            .git(&["rev-parse", "--abbrev-ref", "review@{upstream}"]),
        "origin/review\n"
    );
}

/// Branches visited in the order alpha, beta, gamma, then back on main; zulu never.
const VISITED: &str = "write a.txt one
     commit first
     branch alpha
     branch beta
     branch gamma
     branch zulu
     switch alpha
     switch beta
     switch gamma
     switch main";

#[gpui::test]
fn ctrl_b_down_enter_typed_at_once_goes_back_to_the_previous_branch(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(VISITED, cx);

    // One burst: nothing runs between the keys, so the list must be right in its first frame.
    keys(cx, "ctrl-b down enter");
    assert_eq!(
        current_branch(app.repo()),
        "gamma",
        "the branch I left last"
    );

    keys(cx, "ctrl-b down enter");
    assert_eq!(current_branch(app.repo()), "main", "and back again");
}

#[gpui::test]
fn the_switcher_selection_follows_its_branch_when_the_recent_list_reloads(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(VISITED, cx);
    // Checkouts in a terminal reorder the recent branches behind the app's back (tests have
    // no watcher): alpha is now the most recent, which the switcher learns only on opening.
    app.repo().run("switch alpha\nswitch main");

    // ↓ selects gamma, first in the list as last known; the reload then moves rows under it.
    keys(cx, "ctrl-b down");
    keys(cx, "enter");

    assert_eq!(
        current_branch(app.repo()),
        "gamma",
        "Enter runs the branch that was selected, wherever its row moved"
    );
}

#[gpui::test]
fn the_switcher_filter_creates_a_branch_and_hidden_refs_never_match(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write a.txt one\ncommit first\ngit update-ref refs/t3/checkpoint HEAD\n\
         git update-ref refs/claude/checkpoint HEAD",
        cx,
    );
    let head = app.repo().rev_parse("HEAD");

    keys(cx, "ctrl-b");
    // Nothing visible matches, so the only row is "Create branch “checkpoint”".
    cx.simulate_input("checkpoint");
    cx.run_until_parked();
    keys(cx, "enter");

    assert_eq!(current_branch(app.repo()), "checkpoint");
    assert_eq!(app.repo().rev_parse("checkpoint"), head);
}

/// `main` and `feature` both changed `a.txt`; `main` has an uncommitted edit of `b.txt` (which
/// carries over) or of `a.txt` (which a switch would overwrite).
fn diverged_with_changes(edit: &str) -> String {
    format!(
        "write a.txt base\nwrite b.txt base\ncommit first\nbranch feature\nswitch feature\n\
         write a.txt feature\ncommit feature work\nswitch main\nwrite {edit} edited"
    )
}

/// git switches nothing during a merge. The toast says so instead of only that it failed, and
/// shows the whole sentence: one line cut it off.
#[gpui::test]
fn a_refused_switch_says_why_in_the_toast(cx: &mut TestAppContext) {
    let script = "write a.txt base\ncommit first\nswitch -c feature\nwrite b.txt b\ncommit more\n\
                  switch main\nwrite c.txt c\ncommit moved\nmerge -q --no-ff --no-commit feature";
    let (app, cx) = TestApp::with_repo(script, cx);
    set_on_switch(SwitchWithChanges::Bring, cx);
    switch_to_feature(cx);

    assert_eq!(current_branch(app.repo()), "main");
    let titles: Vec<String> = crate::operations::toasts(cx)
        .iter()
        .map(|toast| toast.title.to_string())
        .collect();
    assert_eq!(
        titles,
        [
            "A merge, rebase, cherry-pick or revert is in progress. Finish or abort it, then \
             switch branches."
        ]
    );
    let toast = cx.debug_bounds("toast").expect("the toast is drawn");
    assert!(
        toast.size.height > lycoris_theme::metrics::TOAST_HEIGHT,
        "it goes on in a second line: {toast:?}"
    );
}

fn switch_to_feature(cx: &mut VisualTestContext) {
    let model = active_model(cx).expect("a repository is open");
    cx.update(|_, cx| switch_to(&model, CheckoutTarget::Branch("feature".into()), cx));
    cx.run_until_parked();
}

fn set_on_switch(setting: SwitchWithChanges, cx: &mut VisualTestContext) {
    cx.update(|_, cx| {
        let settings = AppState::global(cx).settings.clone();
        settings.update(cx, |settings, cx| {
            settings.update(
                |settings| settings.behaviour.on_switch_with_changes = setting,
                cx,
            );
        });
    });
    cx.run_until_parked();
}

#[gpui::test]
fn switching_with_changes_asks_and_can_stash_them(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(&diverged_with_changes("b.txt"), cx);
    switch_to_feature(cx);
    let ask = dialog::<SwitchDialog>(&app, cx).expect("the switch asks what to do");
    assert_eq!(
        current_branch(app.repo()),
        "main",
        "nothing happens before the answer"
    );

    ask.update_in(cx, |dialog, window, cx| {
        dialog.go(CarryChanges::Stash, window, cx);
    });
    cx.run_until_parked();

    assert_eq!(current_branch(app.repo()), "feature");
    assert_eq!(app.repo().git(&["status", "--porcelain"]), "");
    assert_eq!(app.repo().git(&["stash", "list"]).lines().count(), 1);
}

/// Back on a branch left with "Stash changes", one quiet notice says its
/// changes are in a stash and "Restore stash" pops it. Before, nothing showed the stash again.
#[gpui::test]
fn returning_to_a_branch_left_with_stash_changes_offers_the_stash_back(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(&diverged_with_changes("b.txt"), cx);
    let changed = app.repo().git(&["status", "--porcelain"]);
    switch_to_feature(cx);
    let ask = dialog::<SwitchDialog>(&app, cx).expect("the switch asks what to do");
    ask.update_in(cx, |dialog, window, cx| {
        dialog.go(CarryChanges::Stash, window, cx);
    });
    cx.run_until_parked();
    let restore = NoticeAction::Custom(lycoris_app::branches::RESTORE_STASH.into());
    assert!(
        last_toast(cx).is_none_or(|toast| !toast.actions.contains(&restore)),
        "nothing to offer on the branch the changes did not come from"
    );

    let model = active_model(cx).expect("a repository is open");
    cx.update(|_, cx| switch_to(&model, CheckoutTarget::Branch("main".into()), cx));
    cx.run_until_parked();
    assert_eq!(current_branch(app.repo()), "main");
    let toast = last_toast(cx).expect("the stash is offered back");
    assert_eq!(toast.title.as_ref(), "Your changes on main are in a stash");
    assert!(toast.actions.contains(&restore), "{:?}", toast.actions);
    assert_eq!(
        app.repo().git(&["status", "--porcelain"]),
        "",
        "not restored unasked"
    );

    press(&toast, &restore, cx);
    assert_eq!(
        app.repo().git(&["status", "--porcelain"]),
        changed,
        "the changes are back"
    );
    assert_eq!(
        app.repo().git(&["stash", "list"]),
        "",
        "and the stash is gone"
    );
}

#[gpui::test]
fn the_setting_brings_changes_along_without_asking(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(&diverged_with_changes("b.txt"), cx);
    set_on_switch(SwitchWithChanges::Bring, cx);
    switch_to_feature(cx);

    assert!(dialog::<SwitchDialog>(&app, cx).is_none());
    assert_eq!(current_branch(app.repo()), "feature");
    assert_eq!(app.repo().git(&["status", "--porcelain"]), " M b.txt\n");
}

#[gpui::test]
fn changes_a_switch_would_overwrite_are_listed(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(&diverged_with_changes("a.txt"), cx);
    set_on_switch(SwitchWithChanges::Bring, cx);
    switch_to_feature(cx);

    assert_eq!(current_branch(app.repo()), "main");
    let banners = banners(cx);
    let banner = banners
        .iter()
        .find(|notice| notice.title.contains("would be overwritten"))
        .expect("the overwrite banner shows");
    assert!(banner.title.contains("a.txt"), "{}", banner.title);

    // "Stash and retry" stashes the edit and switches.
    let retry = banner
        .actions
        .iter()
        .find(|action| matches!(action, NoticeAction::Custom(_)))
        .cloned()
        .expect("the banner offers to stash and retry");
    press(banner, &retry, cx);
    assert_eq!(current_branch(app.repo()), "feature");
}

/// `topic` has two commits (`topic-base` points at the first) on top of `first`; `main` moved
/// on by one commit.
const BEHIND_MAIN: &str = "write a.txt one
commit first
branch topic
switch topic
write t.txt one
commit topic one
branch topic-base
write t.txt two
commit topic two
switch main
write m.txt main
commit main moved
switch topic";

#[gpui::test]
fn rebasing_onto_a_branch_previews_moves_dependents_and_undoes(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(BEHIND_MAIN, cx);
    let before = app.repo().rev_parse("topic");
    let model = active_model(cx).expect("a repository is open");
    cx.update(|_, cx| RebaseDialog::open(model, Some("main".to_owned()), cx));
    cx.run_until_parked();
    let rebase = dialog::<RebaseDialog>(&app, cx).expect("the rebase dialog opens");

    let preview: Option<RebasePreview> =
        rebase.read_with(cx, |dialog, _| dialog.preview().cloned());
    let preview = preview.expect("the preview is read");
    assert_eq!((preview.commits, preview.onto_ahead), (2, 1));
    assert_eq!(preview.dependent_branches, ["topic-base"]);
    assert_eq!(
        rebase.read_with(cx, |dialog, _| dialog.warnings()),
        Vec::<gpui::SharedString>::new(),
        "nothing pushed and no merges: no warnings"
    );

    keys(cx, "enter");

    let main = app.repo().rev_parse("main");
    assert_eq!(app.repo().rev_parse("topic~2"), main);
    assert_eq!(
        app.repo().rev_parse("topic-base"),
        app.repo().rev_parse("topic~1"),
        "the dependent branch moved along"
    );

    keys(cx, "ctrl-z");
    assert_eq!(app.repo().rev_parse("topic"), before);
}

#[gpui::test]
fn the_rebase_picker_filters_as_you_type_and_enter_rebases_onto_the_match(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(BEHIND_MAIN, cx);

    keys(cx, "ctrl-shift-e");
    cx.simulate_input("mai");
    cx.run_until_parked();
    let rebase = dialog::<RebaseDialog>(&app, cx).expect("Ctrl+Shift+E opens the rebase picker");
    let ahead = rebase.read_with(cx, |dialog, _| dialog.preview().map(|p| p.onto_ahead));
    assert_eq!(ahead, Some(1), "typing selected main and read its preview");
    keys(cx, "enter");

    assert_eq!(
        app.repo().rev_parse("topic~2"),
        app.repo().rev_parse("main")
    );
}

#[gpui::test]
fn rebasing_pushed_commits_with_a_merge_warns_about_both(cx: &mut TestAppContext) {
    let origin = TestRepo::new_bare();
    let seed = TestRepo::clone_of(&origin);
    seed.run("write a.txt one\ncommit first\ngit push -q origin HEAD");
    let repo = TestRepo::clone_of(&origin);
    // `topic` is pushed, then gains a merge of `side`; `main` moves on locally.
    repo.run(
        "branch topic\nswitch topic\nwrite t.txt one\ncommit topic one\n\
         git push -q -u origin topic\nbranch side\nswitch side\nwrite s.txt side\n\
         commit side work\nswitch topic\nwrite u.txt two\ncommit topic two\n\
         merge --no-ff side\nswitch main\nwrite m.txt main\ncommit main moved\nswitch topic",
    );
    let (app, cx) = TestApp::with(repo, cx);
    let before = app.repo().rev_parse("topic");

    // Ctrl+Shift+E opens the picker with nothing chosen yet.
    keys(cx, "ctrl-shift-e");
    let picker = dialog::<RebaseDialog>(&app, cx).expect("Ctrl+Shift+E opens the rebase picker");
    assert!(picker.read_with(cx, |dialog, _| dialog.preview().is_none()));
    keys(cx, "escape");

    let model = active_model(cx).expect("a repository is open");
    cx.update(|_, cx| RebaseDialog::open(model, Some("main".to_owned()), cx));
    cx.run_until_parked();
    let rebase = dialog::<RebaseDialog>(&app, cx).expect("the rebase dialog opens");
    let preview = rebase
        .read_with(cx, |dialog, _| dialog.preview().cloned())
        .expect("the preview is read");
    assert!(preview.already_pushed);
    assert_eq!(preview.merges, 1);

    let warnings = rebase.read_with(cx, |dialog, _| dialog.warnings());
    assert_eq!(warnings.len(), 2, "{warnings:?}");
    assert!(warnings[0].contains("already pushed"), "{warnings:?}");
    assert!(
        warnings[1].contains("1 merge commit") && warnings[1].contains("flattened"),
        "{warnings:?}"
    );
    assert_eq!(
        app.repo().rev_parse("topic"),
        before,
        "warning changes nothing"
    );
}

#[gpui::test]
fn the_switcher_asks_in_place_and_enter_brings_the_changes(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(&diverged_with_changes("b.txt"), cx);
    keys(cx, "ctrl-b");
    cx.simulate_input("feature");
    cx.run_until_parked();
    keys(cx, "enter");
    assert_eq!(
        current_branch(app.repo()),
        "main",
        "the switcher asks before switching"
    );
    assert!(
        cx.debug_bounds("switcher-stash").is_some(),
        "the question shows in the popover"
    );

    // Enter again answers with the primary button: bring the changes along.
    keys(cx, "enter");
    assert_eq!(current_branch(app.repo()), "feature");
    assert_eq!(app.repo().git(&["status", "--porcelain"]), " M b.txt\n");
    assert!(
        cx.debug_bounds("branch-switcher").is_none(),
        "the popover closed"
    );
}

/// What is asked for right after a new branch lands on it, not on the one that is left.
#[gpui::test]
fn work_asked_for_behind_a_new_branch_lands_on_that_branch(cx: &mut TestAppContext) {
    let (_app, cx) = TestApp::with_repo("write a.txt one\ncommit first", cx);
    cx.simulate_keystrokes("ctrl-b");
    cx.run_until_parked();
    cx.simulate_input("topic");
    cx.run_until_parked();
    let model = active_model(cx).unwrap();
    let on = cx.update(|window, cx| {
        window.dispatch_keystroke(gpui::Keystroke::parse("enter").unwrap(), cx);
        let next = lycoris_state::Job::local("Asking where it runs", |job| job.repository().head());
        model.update(cx, |model, cx| model.enqueue(next, cx))
    });
    cx.run_until_parked();
    let head = cx.foreground_executor().block_test(on).unwrap().value;
    let name = head.branch_name().map(ToString::to_string);
    assert_eq!(name.as_deref(), Some("topic"));
}

/// Closing the switcher while git still makes the branch (it waits for a fetch, say) left the
/// new branch unused: the next commit landed on the old one.
#[gpui::test]
fn closing_the_switcher_while_a_branch_is_made_still_switches_to_it(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit first", cx);
    cx.simulate_keystrokes("ctrl-b");
    cx.run_until_parked();
    cx.simulate_input("topic");
    cx.run_until_parked();
    cx.update(|window, cx| {
        for key in ["enter", "escape"] {
            window.dispatch_keystroke(gpui::Keystroke::parse(key).unwrap(), cx);
        }
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("branch-switcher").is_none());
    assert_eq!(
        app.repo().git(&["branch", "--show-current"]).trim(),
        "topic"
    );
}

/// A failing post-checkout hook does not undo git's switch: the branch stays, the switcher
/// closes, and a notice repeats what the hook said.
#[gpui::test]
fn a_new_branch_stays_when_the_hook_after_the_switch_fails(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write a.txt one\ncommit first\n\
         write .git/hooks/post-checkout #!/bin/sh\\necho HOOK-SAYS-NO >&2\\nexit 2\\n\n\
         chmod +x .git/hooks/post-checkout",
        cx,
    );
    cx.simulate_keystrokes("ctrl-b");
    cx.run_until_parked();
    cx.simulate_input("topic");
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(current_branch(app.repo()), "topic");
    let said: Vec<String> = crate::operations::all_notices(cx)
        .into_iter()
        .map(|notice| notice.title.to_string())
        .collect();
    assert_eq!(
        said,
        ["Switched to topic, but git reported a problem: HOOK-SAYS-NO"]
    );
    assert!(cx.debug_bounds("branch-switcher").is_none());
}

#[gpui::test]
fn the_switchers_stash_button_stashes_and_switches(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(&diverged_with_changes("b.txt"), cx);
    keys(cx, "ctrl-b");
    cx.simulate_input("feature");
    cx.run_until_parked();
    keys(cx, "enter");

    let stash = cx
        .debug_bounds("switcher-stash")
        .expect("the popover offers to stash");
    cx.simulate_click(stash.center(), gpui::Modifiers::none());
    cx.run_until_parked();

    assert_eq!(current_branch(app.repo()), "feature");
    assert_eq!(app.repo().git(&["status", "--porcelain"]), "");
    assert_eq!(app.repo().git(&["stash", "list"]).lines().count(), 1);
}

#[gpui::test]
fn deleting_the_checked_out_branch_explains_instead(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(TWO_BRANCHES, cx);
    app.shell.update_in(cx, |shell, window, cx| {
        shell.navigate(Screen::Branches, window, cx);
    });
    cx.run_until_parked();
    // The list opens on the checked-out branch.
    keys(cx, "delete");
    assert_eq!(local_branches(app.repo()), ["feature", "main"]);
    let notices = crate::operations::all_notices(cx);
    assert!(
        notices
            .iter()
            .any(|notice| notice.title.contains("main is checked out")),
        "{:?}",
        notices.iter().map(|n| &n.title).collect::<Vec<_>>()
    );
}

/// A clone whose local `review` sits one commit behind `origin/review` (and, when `diverge`,
/// also has a commit of its own), with `main` checked out.
fn same_name_clone(diverge: bool) -> TestRepo {
    let origin = TestRepo::new_bare();
    let seed = TestRepo::clone_of(&origin);
    seed.run("write a.txt one\ncommit first\ngit push -q origin HEAD");
    seed.run(
        "branch review\nswitch review\nwrite r.txt r\ncommit review one\nwrite r.txt rr\ncommit review two\ngit push -q origin review",
    );
    let repo = TestRepo::clone_of(&origin);
    repo.git(&["branch", "review", "origin/review~1"]);
    if diverge {
        repo.run("switch review\nwrite l.txt l\ncommit local only\nswitch main");
    }
    repo
}

fn check_out_origin_review(app: &TestApp, cx: &mut VisualTestContext) -> Entity<SameNameDialog> {
    let model = active_model(cx).expect("a repository is open");
    cx.update(|_, cx| {
        switch_to(
            &model,
            CheckoutTarget::RemoteBranch {
                remote: "origin".into(),
                branch: "review".into(),
            },
            cx,
        );
    });
    cx.run_until_parked();
    dialog::<SameNameDialog>(app, cx).expect("the same-name choice opens")
}

#[gpui::test]
fn checking_out_a_remote_branch_whose_name_is_taken_can_fast_forward(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with(same_name_clone(false), cx);
    let remote_tip = app.repo().git(&["rev-parse", "origin/review"]);

    let choice = check_out_origin_review(&app, cx);
    choice.update_in(cx, SameNameDialog::fast_forward);
    cx.run_until_parked();

    assert!(dialog::<SameNameDialog>(&app, cx).is_none());
    assert_eq!(current_branch(app.repo()), "review");
    assert_eq!(app.repo().git(&["rev-parse", "review"]), remote_tip);
    assert_eq!(
        app.repo()
            .git(&["rev-parse", "--abbrev-ref", "review@{upstream}"]),
        "origin/review\n"
    );
}

#[gpui::test]
fn a_diverged_same_name_branch_resets_with_undo_or_gets_a_new_name(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with(same_name_clone(true), cx);
    let local_tip = app.repo().git(&["rev-parse", "review"]);
    let remote_tip = app.repo().git(&["rev-parse", "origin/review"]);

    // Diverged: fast-forward is not on offer and does nothing.
    let choice = check_out_origin_review(&app, cx);
    choice.update_in(cx, SameNameDialog::fast_forward);
    cx.run_until_parked();
    assert_eq!(current_branch(app.repo()), "main");
    assert_eq!(app.repo().git(&["rev-parse", "review"]), local_tip);

    choice.update_in(cx, SameNameDialog::reset);
    cx.run_until_parked();
    assert_eq!(current_branch(app.repo()), "review");
    assert_eq!(app.repo().git(&["rev-parse", "review"]), remote_tip);

    let notices = crate::operations::all_notices(cx);
    assert!(
        notices
            .iter()
            .any(|notice| notice.title.as_ref() == "Reset review to origin/review"),
        "{:?}",
        notices.iter().map(|n| &n.title).collect::<Vec<_>>()
    );

    // Ctrl+Z switches back, then puts the branch back where it was.
    keys(cx, "ctrl-z");
    assert_eq!(current_branch(app.repo()), "main");
    keys(cx, "ctrl-z");
    assert_eq!(app.repo().git(&["rev-parse", "review"]), local_tip);

    // Creating another branch leaves `review` alone.
    let choice = check_out_origin_review(&app, cx);
    choice.update_in(cx, SameNameDialog::create_new);
    cx.run_until_parked();
    assert_eq!(current_branch(app.repo()), "review-2");
    assert_eq!(app.repo().git(&["rev-parse", "review-2"]), remote_tip);
    assert_eq!(app.repo().git(&["rev-parse", "review"]), local_tip);
    assert_eq!(
        app.repo()
            .git(&["rev-parse", "--abbrev-ref", "review-2@{upstream}"]),
        "origin/review\n"
    );
}

/// The status bar counts what the list shows: a remote branch a local branch tracks has no
/// row of its own, nor has the remote's `HEAD`, so neither is counted, and the remote count
/// matches the remote's section (it read one more than the section on a large clone).
#[gpui::test]
fn the_branch_counts_match_the_rows_listed(cx: &mut TestAppContext) {
    let origin = TestRepo::new_bare();
    let seed = TestRepo::clone_of(&origin);
    seed.run("write a.txt one\ncommit first\ngit push -q origin HEAD");
    seed.run(
        "branch review\nswitch review\nwrite r.txt r\ncommit review\ngit push -q origin review",
    );
    let repo = TestRepo::clone_of(&origin);
    let (app, cx) = TestApp::with(repo, cx);
    app.shell.update_in(cx, |shell, window, cx| {
        shell.navigate(Screen::Branches, window, cx);
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("branches-summary 1 local branch, 1 remote")
            .is_some(),
        "origin/main is main's upstream and listed under it; origin/review is the one remote row"
    );
}

// OPEN leftover: a switch made while the working tree is still being read

/// The main window over `repo` with its snapshot published and the status still pending:
/// the first status read fails on a garbage index (so nothing ends the pending state by
/// itself; tests have no file watcher), and the index is put back before the test acts.
fn with_pending_status<'a>(
    repo: TestRepo,
    settings: &str,
    cx: &'a mut TestAppContext,
) -> (TestApp, &'a mut VisualTestContext) {
    let index = repo.path().join(".git/index");
    let good = std::fs::read(&index).unwrap();
    std::fs::write(&index, b"not an index").unwrap();
    let dirs = crate::support::Dirs::new();
    dirs.write_settings(settings);
    let paths = dirs.paths.clone();
    cx.update(|cx| {
        let services = crate::support::test_services(Some(paths), Some(repo.home()), cx);
        let now = chrono::Utc::now();
        let id = services.data.add_repo(repo.path(), now).unwrap();
        services.data.mark_opened(id, now).unwrap();
        lycoris_app::init(services, cx);
    });
    let (shell, cx) = cx.add_window_view(Shell::new);
    let app = TestApp {
        dirs,
        repo: Some(repo),
        shell,
    };
    cx.run_until_parked();
    std::fs::write(&index, good).unwrap();
    let pending = active_model(cx)
        .expect("the repository is open")
        .read_with(cx, |model, _| model.snapshot().unwrap().status_pending);
    assert!(pending, "the test acts inside the pending window");
    (app, cx)
}

/// With the status unknown, "ask" still asks: the switch reads the working tree first
/// instead of taking the empty placeholder for a clean tree. git would have carried this
/// change over without a word (both branches have the same `b.txt`).
#[gpui::test]
fn a_switch_before_the_status_is_read_still_asks_about_changes(cx: &mut TestAppContext) {
    let (app, cx) = with_pending_status(
        TestRepo::script(&diverged_with_changes("b.txt")),
        "[behaviour]\non_switch_with_changes = \"ask\"\n",
        cx,
    );

    switch_to_feature(cx);

    let ask = dialog::<SwitchDialog>(&app, cx).expect("the switch asks what to do");
    assert_eq!(
        current_branch(app.repo()),
        "main",
        "nothing happens before the answer"
    );
    ask.update_in(cx, |dialog, window, cx| {
        dialog.go(CarryChanges::Stash, window, cx);
    });
    cx.run_until_parked();
    assert_eq!(current_branch(app.repo()), "feature");
    assert_eq!(app.repo().git(&["status", "--porcelain"]), "");
    assert_eq!(app.repo().git(&["stash", "list"]).lines().count(), 1);
}

/// The same window with "stash": the changes are stashed, not carried along.
#[gpui::test]
fn a_switch_before_the_status_is_read_stashes_when_the_setting_says_so(cx: &mut TestAppContext) {
    let (app, cx) = with_pending_status(
        TestRepo::script(&diverged_with_changes("b.txt")),
        "[behaviour]\non_switch_with_changes = \"stash\"\n",
        cx,
    );

    switch_to_feature(cx);

    assert!(dialog::<SwitchDialog>(&app, cx).is_none());
    assert_eq!(current_branch(app.repo()), "feature");
    assert_eq!(
        app.repo().git(&["status", "--porcelain"]),
        "",
        "the change stayed behind in a stash"
    );
    assert_eq!(app.repo().git(&["stash", "list"]).lines().count(), 1);
}

/// A clean tree in the same window switches at once, whatever the setting.
#[gpui::test]
fn a_switch_before_the_status_is_read_goes_ahead_on_a_clean_tree(cx: &mut TestAppContext) {
    let (app, cx) = with_pending_status(
        TestRepo::script(TWO_BRANCHES),
        "[behaviour]\non_switch_with_changes = \"ask\"\n",
        cx,
    );

    switch_to_feature(cx);

    assert!(dialog::<SwitchDialog>(&app, cx).is_none());
    assert_eq!(current_branch(app.repo()), "feature");
    assert_eq!(app.repo().git(&["stash", "list"]), "");
}

// The pull request badge of a branch row

/// A cached pull request of `number` in `state` whose head branch is `head`.
fn cached_pull(
    repo: lycoris_store::CachedRepoId,
    number: u32,
    state: &str,
    head: &str,
) -> lycoris_store::CachedPull {
    lycoris_store::CachedPull {
        repo,
        number,
        node_id: None,
        state: state.to_owned(),
        is_draft: false,
        title: format!("Pull request {number}"),
        author: None,
        head_ref: Some(head.to_owned()),
        head_oid: None,
        updated_at: chrono::Utc::now(),
        review_decision: None,
        checks_state: None,
        list_json: "{}".to_owned(),
    }
}

/// The rows of branches whose pull requests the cache knows show the number, drawn from the
/// cache alone: showing the Branches screen sends GitHub nothing.
#[gpui::test]
fn branch_rows_show_their_cached_pull_requests_without_asking_github(cx: &mut TestAppContext) {
    let (repo, _bare) = crate::pull_requests::fixture(true);
    repo.git(&["branch", "done"]);
    let pushed = repo.rev_parse("feature");
    let mut exchanges = vec![crate::repositories::viewer()];
    exchanges.extend(quiet_followed_branch("ada/widgets", "feature", &pushed));
    let (app, transport, cx) = crate::repositories::open_app(Some(repo), &exchanges, None, cx);
    crate::repositories::sign_in(cx);
    cx.run_until_parked();
    let cache =
        crate::support::app_state(cx, |state, _| std::sync::Arc::clone(&state.github.cache));
    let id = match cache.repo_id("github.com", "ada", "widgets").unwrap() {
        Some(id) => id,
        None => cache
            .upsert_repo(&lycoris_store::CachedRepo {
                host: "github.com".to_owned(),
                owner: "ada".to_owned(),
                name: "widgets".to_owned(),
                node_id: None,
                json: "{}".to_owned(),
                synced_at: chrono::Utc::now(),
            })
            .unwrap(),
    };
    cache
        .upsert_pull(&cached_pull(id, 12, "open", "feature"))
        .unwrap();
    cache
        .upsert_pull(&cached_pull(id, 7, "merged", "done"))
        .unwrap();
    let asked = transport.requests().len();

    app.shell.update_in(cx, |shell, window, cx| {
        shell.navigate(Screen::Branches, window, cx);
    });
    cx.run_until_parked();

    assert!(cx.debug_bounds("branch-pull-12").is_some(), "the open one");
    assert!(cx.debug_bounds("branch-pull-7").is_some(), "the merged one");
    assert_eq!(
        transport.requests().len(),
        asked,
        "no request for the badges"
    );
}

// "Delete current branch…" (Ctrl+Shift+D) and "Copy branch name"

/// `feature` checked out at the same commit as `main`.
const ON_FEATURE: &str = "write a.txt one\ncommit first\nbranch feature\nswitch feature";

fn clipboard(cx: &mut VisualTestContext) -> Option<String> {
    cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()))
}

fn has_undo(notice: &lycoris_state::Notice) -> bool {
    notice
        .actions
        .iter()
        .any(|action| matches!(action, NoticeAction::Undo(_)))
}

#[gpui::test]
fn ctrl_shift_d_asks_to_delete_the_current_branch_and_undo_brings_it_back(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(ON_FEATURE, cx);
    let before = app.repo().rev_parse("feature");

    keys(cx, "ctrl-shift-d");
    let delete = dialog::<DeleteBranchDialog>(&app, cx).expect("Ctrl+Shift+D asks first");
    assert_eq!(
        delete.read_with(cx, |dialog, _| dialog.switches_to().map(str::to_owned)),
        Some("main".to_owned()),
        "the dialog names the branch it switches to"
    );
    assert!(
        cx.debug_bounds("delete-branch-switch-first").is_some(),
        "and says so in a line of its own"
    );
    assert_eq!(
        current_branch(app.repo()),
        "feature",
        "nothing happens before the answer"
    );

    keys(cx, "enter");
    assert!(dialog::<DeleteBranchDialog>(&app, cx).is_none());
    assert_eq!(current_branch(app.repo()), "main");
    assert_eq!(local_branches(app.repo()), ["main"]);
    let toast = last_toast(cx).expect("a toast offers Undo");
    assert!(toast.title.contains("feature"), "{}", toast.title);
    assert!(has_undo(&toast));

    // One step back: the branch exists again and is checked out.
    keys(cx, "ctrl-z");
    assert_eq!(current_branch(app.repo()), "feature");
    assert_eq!(app.repo().rev_parse("feature"), before);
    assert_eq!(local_branches(app.repo()), ["feature", "main"]);
}

#[gpui::test]
fn deleting_the_current_branch_with_unmerged_commits_changes_nothing_until_forced(
    cx: &mut TestAppContext,
) {
    let (app, cx) = TestApp::with_repo(
        "write a.txt one\ncommit first\nbranch spike\nswitch spike\nwrite b.txt two\n\
         commit spike work",
        cx,
    );
    let before = app.repo().rev_parse("spike");

    keys(cx, "ctrl-shift-d");
    let delete = dialog::<DeleteBranchDialog>(&app, cx).expect("Ctrl+Shift+D asks first");
    keys(cx, "enter");
    assert!(delete.read_with(cx, |dialog, _| dialog.is_asking_to_force()));
    assert_eq!(
        current_branch(app.repo()),
        "spike",
        "the refusal comes before the switch"
    );
    assert_eq!(local_branches(app.repo()), ["main", "spike"]);

    keys(cx, "enter");
    assert_eq!(current_branch(app.repo()), "main");
    assert_eq!(local_branches(app.repo()), ["main"]);

    keys(cx, "ctrl-z");
    assert_eq!(current_branch(app.repo()), "spike");
    assert_eq!(
        app.repo().rev_parse("spike"),
        before,
        "the commits are back"
    );
}

#[gpui::test]
fn ctrl_shift_d_on_the_default_branch_explains_instead(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(TWO_BRANCHES, cx);
    keys(cx, "ctrl-shift-d");
    assert!(dialog::<DeleteBranchDialog>(&app, cx).is_none());
    assert_eq!(local_branches(app.repo()), ["feature", "main"]);
    let notices = crate::operations::all_notices(cx);
    assert!(
        notices
            .iter()
            .any(|notice| notice.title.contains("main is the default branch")),
        "{:?}",
        notices.iter().map(|n| &n.title).collect::<Vec<_>>()
    );
}

/// `feature` checked out at `main`'s commit with an uncommitted edit of `b.txt`.
const ON_FEATURE_WITH_CHANGES: &str = "write a.txt base\nwrite b.txt base\ncommit first\n\
     branch feature\nswitch feature\nwrite b.txt edited";

#[gpui::test]
fn deleting_the_current_branch_brings_uncommitted_changes_to_the_default_branch(
    cx: &mut TestAppContext,
) {
    let (app, cx) = TestApp::with_repo(ON_FEATURE_WITH_CHANGES, cx);
    keys(cx, "ctrl-shift-d");
    assert!(dialog::<DeleteBranchDialog>(&app, cx).is_some());
    assert!(
        dialog::<SwitchDialog>(&app, cx).is_none(),
        "the delete dialog is the only question"
    );
    keys(cx, "enter");

    assert_eq!(current_branch(app.repo()), "main");
    assert_eq!(local_branches(app.repo()), ["main"]);
    assert_eq!(app.repo().git(&["status", "--porcelain"]), " M b.txt\n");
    assert_eq!(app.repo().git(&["stash", "list"]), "");
}

#[gpui::test]
fn deleting_the_current_branch_stashes_changes_when_the_setting_says_so(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(ON_FEATURE_WITH_CHANGES, cx);
    set_on_switch(SwitchWithChanges::Stash, cx);
    keys(cx, "ctrl-shift-d");
    keys(cx, "enter");

    assert_eq!(current_branch(app.repo()), "main");
    assert_eq!(local_branches(app.repo()), ["main"]);
    assert_eq!(app.repo().git(&["status", "--porcelain"]), "");
    assert_eq!(app.repo().git(&["stash", "list"]).lines().count(), 1);

    // Undo is still one step: the branch, the switch and the changes all come back.
    keys(cx, "ctrl-z");
    assert_eq!(current_branch(app.repo()), "feature");
    assert_eq!(app.repo().git(&["status", "--porcelain"]), " M b.txt\n");
    assert_eq!(app.repo().git(&["stash", "list"]), "");
}

#[gpui::test]
fn changes_the_default_branch_would_overwrite_stop_the_delete_in_the_dialog(
    cx: &mut TestAppContext,
) {
    // `main` moved on in `a.txt`, which has an uncommitted edit on `feature`.
    let (app, cx) = TestApp::with_repo(
        "write a.txt base\ncommit first\nbranch feature\nwrite a.txt main\ncommit main work\n\
         switch feature\nwrite a.txt edited",
        cx,
    );
    keys(cx, "ctrl-shift-d");
    let delete = dialog::<DeleteBranchDialog>(&app, cx).expect("Ctrl+Shift+D asks first");
    keys(cx, "enter");

    assert!(
        dialog::<DeleteBranchDialog>(&app, cx).is_some(),
        "the dialog stays"
    );
    let error = delete
        .read_with(cx, |dialog, _| dialog.error().cloned())
        .expect("the dialog says why");
    assert!(error.contains("a.txt") && error.contains("main"), "{error}");
    assert_eq!(current_branch(app.repo()), "feature");
    assert_eq!(local_branches(app.repo()), ["feature", "main"]);
    assert_eq!(app.repo().git(&["status", "--porcelain"]), " M a.txt\n");
}

/// A clone whose local default branch was deleted: only `origin/main` stands for it. The
/// switch then creates the local branch again, and Undo takes that back too.
#[gpui::test]
fn deleting_the_current_branch_checks_out_the_remote_default_branch_when_no_local_one_exists(
    cx: &mut TestAppContext,
) {
    let origin = TestRepo::new_bare();
    let seed = TestRepo::clone_of(&origin);
    seed.run("write a.txt one\ncommit first\ngit push -q origin HEAD");
    let repo = TestRepo::clone_of(&origin);
    repo.run("branch feature\nswitch feature");
    repo.git(&["branch", "-D", "main"]);
    let (app, cx) = TestApp::with(repo, cx);

    keys(cx, "ctrl-shift-d");
    let delete = dialog::<DeleteBranchDialog>(&app, cx).expect("Ctrl+Shift+D asks first");
    assert_eq!(
        delete.read_with(cx, |dialog, _| dialog.switches_to().map(str::to_owned)),
        Some("main".to_owned())
    );
    keys(cx, "enter");
    assert_eq!(current_branch(app.repo()), "main");
    assert_eq!(local_branches(app.repo()), ["main"]);
    assert_eq!(
        app.repo()
            .git(&["rev-parse", "--abbrev-ref", "main@{upstream}"]),
        "origin/main\n"
    );

    keys(cx, "ctrl-z");
    assert_eq!(current_branch(app.repo()), "feature");
    assert_eq!(local_branches(app.repo()), ["feature"]);
}

/// Deleting a branch also deletes its `branch.<name>.*` settings; Undo puts the upstream back
/// with the branch. The remote branch is left alone unless the checkbox says otherwise.
#[gpui::test]
fn undoing_the_delete_of_the_current_branch_restores_its_upstream(cx: &mut TestAppContext) {
    let origin = TestRepo::new_bare();
    let seed = TestRepo::clone_of(&origin);
    seed.run("write a.txt one\ncommit first\ngit push -q origin HEAD");
    seed.run("branch topic\nswitch topic\ngit push -q -u origin topic");
    let repo = TestRepo::clone_of(&origin);
    repo.run("switch topic");
    let (app, cx) = TestApp::with(repo, cx);
    let upstream = |repo: &TestRepo| repo.git(&["rev-parse", "--abbrev-ref", "topic@{upstream}"]);
    assert_eq!(upstream(app.repo()), "origin/topic\n");

    keys(cx, "ctrl-shift-d");
    keys(cx, "enter");
    assert_eq!(current_branch(app.repo()), "main");
    assert_eq!(local_branches(app.repo()), ["main"]);
    assert!(
        remote_refs(&origin).contains("refs/heads/topic"),
        "the remote branch stays"
    );

    keys(cx, "ctrl-z");
    assert_eq!(current_branch(app.repo()), "topic");
    assert_eq!(upstream(app.repo()), "origin/topic\n");
}

#[gpui::test]
fn copy_branch_name_puts_the_current_branch_on_the_clipboard(cx: &mut TestAppContext) {
    let (_app, cx) = TestApp::with_repo(ON_FEATURE, cx);
    // The command has no key of its own: run it from the palette.
    keys(cx, "ctrl-k");
    cx.simulate_input("Copy branch name");
    cx.run_until_parked();
    keys(cx, "enter");
    assert_eq!(clipboard(cx).as_deref(), Some("feature"));
}

// The row menus of the switcher and the Branches list

/// Opens the switcher, filters to `filter` and opens the selected row's menu (Shift+F10).
fn switcher_menu(filter: &str, cx: &mut VisualTestContext) {
    keys(cx, "ctrl-b");
    cx.simulate_input(filter);
    cx.run_until_parked();
    keys(cx, "shift-f10");
}

#[gpui::test]
fn the_switchers_row_menu_copies_renames_and_deletes(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(TWO_BRANCHES, cx);
    let before = app.repo().rev_parse("feature");

    // Copy name (type-ahead "co" skips "Check out").
    switcher_menu("feature", cx);
    keys(cx, "c o enter");
    assert_eq!(clipboard(cx).as_deref(), Some("feature"));
    assert!(
        cx.debug_bounds("branch-switcher").is_none(),
        "copying is done with the popover"
    );

    // Rename… opens the Branches screen's dialog over the closed popover.
    switcher_menu("feature", cx);
    keys(cx, "r enter");
    assert!(cx.debug_bounds("branch-switcher").is_none());
    let rename = dialog::<RenameBranchDialog>(&app, cx).expect("Rename… opens the rename dialog");
    let field = rename.read_with(cx, |dialog, _| dialog.name_field().clone());
    set_text(&field, "topic", cx);
    keys(cx, "enter");
    assert_eq!(local_branches(app.repo()), ["main", "topic"]);

    // Delete… asks in the delete dialog, and Undo brings the branch back.
    switcher_menu("topic", cx);
    keys(cx, "d enter");
    assert!(dialog::<DeleteBranchDialog>(&app, cx).is_some());
    keys(cx, "enter");
    assert_eq!(local_branches(app.repo()), ["main"]);
    keys(cx, "ctrl-z");
    assert_eq!(app.repo().rev_parse("topic"), before);
}

#[gpui::test]
fn the_switchers_row_menu_checks_out_and_deletes_the_current_branch_by_switching_first(
    cx: &mut TestAppContext,
) {
    let (app, cx) = TestApp::with_repo(TWO_BRANCHES, cx);

    switcher_menu("feature", cx);
    keys(cx, "c h enter");
    assert_eq!(current_branch(app.repo()), "feature");

    // The checked-out branch has no "Check out"; its Delete… is "Delete current branch…".
    switcher_menu("feature", cx);
    keys(cx, "d enter");
    let delete = dialog::<DeleteBranchDialog>(&app, cx).expect("Delete… asks first");
    assert_eq!(
        delete.read_with(cx, |dialog, _| dialog.switches_to().map(str::to_owned)),
        Some("main".to_owned())
    );
    keys(cx, "enter");
    assert_eq!(current_branch(app.repo()), "main");
    assert_eq!(local_branches(app.repo()), ["main"]);
}

#[gpui::test]
fn the_switchers_tag_menu_copies_the_tag_name(cx: &mut TestAppContext) {
    let (_app, cx) = TestApp::with_repo("write a.txt one\ncommit first\ngit tag v1.2.0", cx);
    keys(cx, "ctrl-b ctrl-tab");
    keys(cx, "shift-f10");
    keys(cx, "c o enter");
    assert_eq!(clipboard(cx).as_deref(), Some("v1.2.0"));
}

#[gpui::test]
fn a_published_branchs_menu_opens_it_on_github_from_the_switcher(cx: &mut TestAppContext) {
    let (repo, _bare) = crate::pull_requests::fixture(true);
    let (_app, cx) = TestApp::with(repo, cx);

    switcher_menu("feature", cx);
    keys(cx, "o enter");
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://github.com/ada/widgets/tree/feature")
    );
    assert!(cx.debug_bounds("branch-switcher").is_none());

    // "Copy link", after "Copy name", copies the same address.
    switcher_menu("feature", cx);
    keys(cx, "c o p y down enter");
    assert_eq!(
        clipboard(cx).as_deref(),
        Some("https://github.com/ada/widgets/tree/feature")
    );
}

#[gpui::test]
fn the_branches_lists_menu_opens_a_published_branch_on_github_and_copies_a_tag_name(
    cx: &mut TestAppContext,
) {
    let (repo, _bare) = crate::pull_requests::fixture(true);
    repo.git(&["tag", "v0.9.0"]);
    let (app, cx) = TestApp::with(repo, cx);
    app.shell.update_in(cx, |shell, window, cx| {
        shell.navigate(Screen::Branches, window, cx);
    });
    cx.run_until_parked();

    // The list opens on the checked-out branch, `feature`, which tracks `origin/feature`.
    keys(cx, "shift-f10");
    keys(cx, "o enter");
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://github.com/ada/widgets/tree/feature")
    );
    // "Copy link", after "Copy name", copies that address.
    keys(cx, "shift-f10");
    keys(cx, "c o p y down enter");
    assert_eq!(
        clipboard(cx).as_deref(),
        Some("https://github.com/ada/widgets/tree/feature")
    );

    // Tags are folded until the filter names one: click the filter field (the list's
    // header) and type the tag's name, which leaves the tag as the selected row.
    let screen = cx.debug_bounds("branches").expect("the screen is drawn");
    cx.simulate_click(
        gpui::point(screen.left() + gpui::px(80.), screen.top() + gpui::px(18.)),
        gpui::Modifiers::none(),
    );
    cx.simulate_input("v0.9.0");
    cx.run_until_parked();
    keys(cx, "shift-f10");
    keys(cx, "c o enter");
    assert_eq!(clipboard(cx).as_deref(), Some("v0.9.0"));
}

/// The next tag is selected in place of the deleted one; it stays.
#[gpui::test]
fn a_double_click_on_delete_takes_one_tag(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write a.txt one\ncommit first\ntag v1.0\ntag v1.1\ntag v1.2",
        cx,
    );
    app.shell.update_in(cx, |shell, window, cx| {
        shell.navigate(Screen::Branches, window, cx);
    });
    cx.run_until_parked();
    // Tags are folded until the filter names one (the field in the list's header).
    let screen = cx.debug_bounds("branches").expect("the screen is drawn");
    cx.simulate_click(
        gpui::point(screen.left() + gpui::px(80.), screen.top() + gpui::px(18.)),
        gpui::Modifiers::none(),
    );
    cx.simulate_input("v1.");
    cx.run_until_parked();
    crate::support::double_click("tag-delete", cx);
    assert_eq!(app.repo().git(&["tag", "-l"]).lines().count(), 2);
}
