//! Merge into current, the operation banner, Continue/Skip/Abort and "Stash and retry", over
//! real repositories; and the helpers the conflict, rebase editor and undo tests share.

use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext};
use lycoris_app::conflicts::ConflictPanel;
use lycoris_app::operations::{
    Abort, Continue, MergeIntoCurrent, MergePicker, PreviewState, STASH_AND_RETRY, preview_line,
};
use lycoris_app::undo::Undo;
use lycoris_git::{MergePreview, Resolution};
use lycoris_state::{Notice, NoticeAction, Placement};

use crate::support::{TestApp, notices};

/// The open dialog, if it is a `V`.
pub(crate) fn dialog<V: 'static>(app: &TestApp, cx: &mut VisualTestContext) -> Option<Entity<V>> {
    app.shell
        .read_with(cx, |shell, _| shell.dialog().cloned())
        .and_then(|view| view.downcast::<V>().ok())
}

/// The notices showing, oldest first.
pub(crate) fn all_notices(cx: &mut VisualTestContext) -> Vec<Notice> {
    let notices = notices(cx);
    notices.read_with(cx, |notices, _| notices.notices().to_vec())
}

/// The toasts showing, oldest first.
pub(crate) fn toasts(cx: &mut VisualTestContext) -> Vec<Notice> {
    all_notices(cx)
        .into_iter()
        .filter(|notice| notice.placement == Placement::Toast)
        .collect()
}

/// The newest toast.
pub(crate) fn last_toast(cx: &mut VisualTestContext) -> Option<Notice> {
    toasts(cx).pop()
}

/// The repository's banners, oldest first.
pub(crate) fn banners(cx: &mut VisualTestContext) -> Vec<Notice> {
    all_notices(cx)
        .into_iter()
        .filter(|notice| notice.placement == Placement::Banner && notice.scope.is_some())
        .collect()
}

/// Presses a notice's button.
pub(crate) fn press(notice: &Notice, action: &NoticeAction, cx: &mut VisualTestContext) {
    cx.update(|window, cx| lycoris_app::notices::perform(notice, action, window, cx));
    cx.run_until_parked();
}

/// Makes the app read the repository again (there is no file watcher in tests).
pub(crate) fn refresh(cx: &mut VisualTestContext) {
    cx.simulate_keystrokes("f5");
    cx.run_until_parked();
}

/// A conflict panel in the test window, following the active repository.
pub(crate) fn conflict_panel(cx: &mut VisualTestContext) -> Entity<ConflictPanel> {
    let panel = cx.update(|window, cx| cx.new(|cx| ConflictPanel::new(window, cx)));
    cx.run_until_parked();
    panel
}

/// `git rev-list --parents -n1 HEAD`: HEAD and its parents.
pub(crate) fn parents(app: &TestApp) -> Vec<String> {
    app.repo()
        .git(&["rev-list", "--parents", "-n1", "HEAD"])
        .split_whitespace()
        .map(str::to_owned)
        .collect()
}

/// `main` and `feature` diverged with a change each to different files.
const DIVERGED: &str = "write a.txt one
commit first
branch feature
switch feature
write b.txt feature
commit feature work
switch main
write c.txt main
commit main work";

/// `main` and `feature` both changed `a.txt` (and `b.txt` when `two` is set).
fn conflicting(two: bool) -> String {
    let mut script = String::from(
        "write a.txt base\nwrite b.txt base\ncommit first\nbranch feature\nswitch feature\n\
         write a.txt feature\n",
    );
    if two {
        script.push_str("write b.txt feature\n");
    }
    script.push_str("commit feature work\nswitch main\nwrite a.txt main\n");
    if two {
        script.push_str("write b.txt main\n");
    }
    script.push_str("commit main work\n");
    script
}

fn open_picker(app: &TestApp, branch: &str, cx: &mut VisualTestContext) -> Entity<MergePicker> {
    cx.dispatch_action(MergeIntoCurrent {
        branch: Some(branch.to_owned()),
    });
    cx.run_until_parked();
    dialog::<MergePicker>(app, cx).expect("the merge picker opens")
}

/// Merges `branch` into the current branch through the picker.
fn merge(app: &TestApp, branch: &str, cx: &mut VisualTestContext) {
    let picker = open_picker(app, branch, cx);
    picker.update_in(cx, MergePicker::merge);
    cx.run_until_parked();
}

#[gpui::test]
fn the_picker_previews_the_merge_and_merging_is_undoable(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(DIVERGED, cx);
    let before = app.repo().rev_parse("HEAD");
    let picker = open_picker(&app, "feature", cx);
    let (selected, preview) = picker.read_with(cx, |picker, _| {
        (
            picker
                .selection()
                .map(|candidate| candidate.name.to_string()),
            picker.preview().cloned(),
        )
    });
    assert_eq!(selected.as_deref(), Some("feature"));
    assert_eq!(
        preview,
        Some(PreviewState::Ready(MergePreview::Clean { commits: 1 }))
    );
    assert_eq!(
        preview_line(&MergePreview::Clean { commits: 1 }),
        "1 commit, no conflicts expected"
    );

    picker.update_in(cx, MergePicker::merge);
    cx.run_until_parked();
    assert!(
        dialog::<MergePicker>(&app, cx).is_none(),
        "merging closes the picker"
    );
    let merge = parents(&app);
    assert_eq!(merge.len(), 3, "a merge commit with two parents: {merge:?}");
    assert_eq!(merge[1], before);
    let toast = last_toast(cx).expect("a toast reports the merge");
    assert_eq!(toast.title.as_ref(), "Merged feature into main");
    assert!(toast.undo.is_some(), "the merge is undoable");

    cx.simulate_keystrokes("ctrl-z");
    cx.run_until_parked();
    assert_eq!(
        app.repo().rev_parse("HEAD"),
        before,
        "Ctrl+Z takes the merge back"
    );
}

#[gpui::test]
fn enter_in_the_picker_merges_once(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(DIVERGED, cx);
    open_picker(&app, "feature", cx);
    // The filter field has focus; Enter merges the selected branch.
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(parents(&app).len(), 3, "merged");
    let titles: Vec<String> = toasts(cx)
        .iter()
        .map(|toast| toast.title.to_string())
        .collect();
    assert_eq!(
        titles,
        ["Merged feature into main"],
        "one merge, one report"
    );
}

#[gpui::test]
fn no_ff_makes_a_merge_commit_where_a_fast_forward_would_do(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write a.txt one\ncommit first\nbranch feature\nswitch feature\nwrite b.txt two\n\
         commit feature work\nswitch main",
        cx,
    );
    let picker = open_picker(&app, "feature", cx);
    let preview = picker.read_with(cx, |picker, _| picker.preview().cloned());
    assert_eq!(
        preview,
        Some(PreviewState::Ready(MergePreview::FastForward {
            commits: 1
        }))
    );
    picker.update_in(cx, |picker, window, cx| {
        picker.set_no_ff(true, cx);
        picker.merge(window, cx);
    });
    cx.run_until_parked();
    assert_eq!(parents(&app).len(), 3, "--no-ff records a merge commit");
}

#[gpui::test]
fn a_conflicted_merge_shows_the_banner_until_continue_finishes_it(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(&conflicting(false), cx);
    let before = app.repo().rev_parse("HEAD");
    let panel = conflict_panel(cx);
    merge(&app, "feature", cx);

    let banner = banners(cx).pop().expect("the operation banner shows");
    assert_eq!(
        banner.title.as_ref(),
        "Merging feature into main: 1 file has conflicts"
    );
    assert_eq!(
        banner.actions.first(),
        Some(&NoticeAction::Custom("Resolve conflicts".into()))
    );
    assert!(
        toasts(cx).iter().all(|toast| toast.undo.is_none()),
        "a stopped merge offers no undo"
    );
    // Take the incoming side through the panel.
    let (files, choice) = panel.read_with(cx, |panel, _| {
        (
            panel.files().len(),
            lycoris_app::conflicts::choices(panel.files()[0].kind, panel.sides()),
        )
    });
    assert_eq!(files, 1);
    assert_eq!(choice[1].label, "Use feature");
    panel.update(cx, |panel, cx| panel.resolve(Resolution::Theirs, cx));
    cx.run_until_parked();
    assert_eq!(app.repo().read("a.txt"), b"feature\n");
    assert_eq!(
        app.repo()
            .git(&["diff", "--cached", "--name-only", "--diff-filter=U"]),
        "",
        "the index has no conflicts left"
    );
    let banner = banners(cx)
        .pop()
        .expect("the banner stays until the merge ends");
    assert_eq!(
        banner.title.as_ref(),
        "Merging feature into main: ready to continue"
    );
    assert_eq!(
        banner.actions.first(),
        Some(&NoticeAction::Custom("Continue merge".into()))
    );
    assert!(panel.read_with(cx, |panel, _| panel.is_visible()));

    press(&banner, &banner.actions[0], cx);
    let merge = parents(&app);
    assert_eq!(merge.len(), 3, "Continue made the merge commit");
    assert!(
        banners(cx).is_empty(),
        "the banner goes once the merge is done"
    );
    assert_eq!(app.repo().git(&["status", "--porcelain"]), "");
    let toast = last_toast(cx).expect("a toast reports the finished merge");
    assert_eq!(toast.title.as_ref(), "Finished the merge");
    assert!(toast.undo.is_some());

    cx.dispatch_action(Undo);
    cx.run_until_parked();
    assert_eq!(
        app.repo().rev_parse("HEAD"),
        before,
        "undo takes the branch back to before the merge"
    );
    // The merge had one entry, held from the start: Continue recorded none of its own.
    cx.dispatch_action(Undo);
    cx.run_until_parked();
    assert_eq!(
        last_toast(cx)
            .map(|toast| toast.title.to_string())
            .as_deref(),
        Some("Nothing to undo")
    );
}

#[gpui::test]
fn continue_waits_for_every_conflict(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(&conflicting(true), cx);
    merge(&app, "feature", cx);
    cx.dispatch_action(Continue);
    cx.run_until_parked();
    assert!(
        app.repo().path().join(".git/MERGE_HEAD").exists(),
        "Continue does nothing while files are conflicted"
    );
    // Not even asking git: no continue job was queued.
    let labels: Vec<String> = cx.update(|_, cx| {
        lycoris_app::AppState::global(cx)
            .tasks
            .read(cx)
            .tasks()
            .map(|task| task.label.to_string())
            .collect()
    });
    assert!(
        labels.iter().all(|label| !label.starts_with("Continuing")),
        "{labels:?}"
    );
}

#[gpui::test]
fn aborting_after_resolving_asks_first(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(&conflicting(true), cx);
    let before = app.repo().rev_parse("HEAD");
    let panel = conflict_panel(cx);
    merge(&app, "feature", cx);
    panel.update(cx, |panel, cx| panel.resolve(Resolution::Ours, cx));
    cx.run_until_parked();

    cx.dispatch_action(Abort);
    cx.run_until_parked();
    assert!(
        app.shell.read_with(cx, |shell, _| shell.dialog().is_some()),
        "aborting would lose a resolution, so it asks"
    );
    assert!(app.repo().path().join(".git/MERGE_HEAD").exists());
    cx.dispatch_action(lycoris_ui::dialog::Confirm);
    cx.run_until_parked();
    assert!(!app.repo().path().join(".git/MERGE_HEAD").exists());
    assert_eq!(app.repo().rev_parse("HEAD"), before);
    assert_eq!(app.repo().git(&["status", "--porcelain"]), "");
}

#[gpui::test]
fn aborting_asks_about_resolutions_made_before_this_session(cx: &mut TestAppContext) {
    // The merge stopped and a file was edited before the app opened (or before a restart):
    // both files are still conflicted in the index, so no count of resolved files shows it.
    let script = format!(
        "{}git! merge feature\nwrite a.txt resolved by hand",
        conflicting(true)
    );
    let (app, cx) = TestApp::with_repo(&script, cx);
    cx.dispatch_action(Abort);
    cx.run_until_parked();
    assert!(
        app.shell.read_with(cx, |shell, _| shell.dialog().is_some()),
        "the edited file differs from what git left, so it asks"
    );
    assert!(app.repo().path().join(".git/MERGE_HEAD").exists());
}

#[gpui::test]
fn aborting_with_nothing_resolved_does_not_ask(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(&conflicting(false), cx);
    merge(&app, "feature", cx);
    cx.dispatch_action(Abort);
    cx.run_until_parked();
    assert!(app.shell.read_with(cx, |shell, _| shell.dialog().is_none()));
    assert!(!app.repo().path().join(".git/MERGE_HEAD").exists());
    assert_eq!(banners(cx), []);
}

/// The stash entries' subjects, newest first.
fn stash_list(app: &TestApp) -> Vec<String> {
    app.repo()
        .git(&["stash", "list", "--format=%s"])
        .lines()
        .map(str::to_owned)
        .collect()
}

#[gpui::test]
fn stash_and_retry_merges_then_puts_the_local_changes_back(cx: &mut TestAppContext) {
    // `feature` changes the first line of a.txt; the local edit changes the last one.
    let (app, cx) = TestApp::with_repo(
        "write a.txt one\\ntwo\\nthree\ncommit first\nbranch feature\nswitch feature\n\
         write a.txt ONE\\ntwo\\nthree\ncommit feature work\nswitch main\n\
         write c.txt main\ncommit main work",
        cx,
    );
    let before = app.repo().rev_parse("HEAD");
    app.repo().write("a.txt", "one\ntwo\nTHREE\n");
    refresh(cx);
    merge(&app, "feature", cx);

    let banner = banners(cx)
        .pop()
        .expect("a banner names the files in the way");
    assert_eq!(
        banner.title.as_ref(),
        "Local changes would be overwritten in 1 file: a.txt"
    );
    let retry = NoticeAction::Custom(STASH_AND_RETRY.into());
    assert!(banner.actions.contains(&retry));
    assert_eq!(app.repo().rev_parse("HEAD"), before, "nothing merged yet");

    press(&banner, &retry, cx);
    let merge = parents(&app);
    assert_eq!(merge.len(), 3, "the retry merged");
    assert_eq!(merge[1], before);
    assert_eq!(
        app.repo().read("a.txt"),
        b"ONE\ntwo\nTHREE\n",
        "the local change is back on top of the merge"
    );
    assert_eq!(
        stash_list(&app),
        Vec::<String>::new(),
        "the stash was popped"
    );
    assert_eq!(banners(cx), []);
}

/// An ignored file in the way of a fast-forward is named; "Stash and retry" keeps it in
/// Stashes and says so.
#[gpui::test]
fn stash_and_retry_keeps_an_ignored_file_the_merge_replaces(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write .gitignore /local.conf\ncommit first\nswitch -c feature\n\
         write local.conf shared\ngit add -f local.conf\ngit commit -q -m track\n\
         switch main\nwrite local.conf mine",
        cx,
    );
    merge(&app, "feature", cx);
    assert_eq!(app.repo().read("local.conf"), b"mine\n");
    let banner = banners(cx).pop().expect("a banner names the file");
    assert_eq!(
        banner.title.as_ref(),
        "Local changes would be overwritten in 1 file: local.conf"
    );

    press(&banner, &NoticeAction::Custom(STASH_AND_RETRY.into()), cx);
    assert_eq!(app.repo().read("local.conf"), b"shared\n");
    assert_eq!(
        app.repo().git(&["show", "stash@{0}^3:local.conf"]),
        "mine\n"
    );
    let said = notices(cx).read_with(cx, |notices, _| {
        notices.notices().iter().any(|notice| {
            notice.title.as_ref()
                == "Files that git ignores here were in the way; they're in Stashes"
        })
    });
    assert!(said);
}

#[gpui::test]
fn stash_and_retry_keeps_the_stash_when_the_changes_conflict(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write a.txt base\ncommit first\nbranch feature\nswitch feature\nwrite a.txt feature\n\
         commit feature work\nswitch main\nwrite c.txt main\ncommit main work",
        cx,
    );
    app.repo().write("a.txt", "local edit\n");
    refresh(cx);
    merge(&app, "feature", cx);
    let banner = banners(cx).pop().expect("the banner");
    press(&banner, &NoticeAction::Custom(STASH_AND_RETRY.into()), cx);

    assert_eq!(parents(&app).len(), 3, "the retry merged");
    assert_eq!(
        stash_list(&app),
        ["On main: Stashed by Lycoris before retrying"],
        "git kept the stash"
    );
    assert_eq!(
        app.repo().git(&["diff", "--name-only", "--diff-filter=U"]),
        "a.txt\n",
        "the conflict is in the working tree to resolve"
    );
    assert!(
        all_notices(cx).iter().any(|notice| notice.title.as_ref()
            == "Your local changes conflict with the result; the stash was kept"),
        "a notice says so"
    );
}

/// Clicks the operation banner's button labelled `label`, as drawn by the shell.
fn click_banner_button(label: &str, cx: &mut VisualTestContext) {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let selector: &'static str = Box::leak(format!("banner-action:{label}").into_boxed_str());
    let button = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("the banner shows {label}"));
    cx.simulate_click(button.center(), gpui::Modifiers::none());
    cx.run_until_parked();
}

/// Resolves `a.txt` in a terminal, as the user might: writes `contents` and stages it.
fn resolve_outside(app: &TestApp, contents: Option<&str>, cx: &mut VisualTestContext) {
    if let Some(contents) = contents {
        app.repo().write("a.txt", contents);
    }
    app.repo().git(&["add", "a.txt"]);
    cx.simulate_keystrokes("f5");
    cx.run_until_parked();
}

#[gpui::test]
fn the_operation_banners_buttons_work_when_clicked(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(&conflicting(false), cx);
    merge(&app, "feature", cx);
    app.shell.update_in(cx, |shell, window, cx| {
        shell.navigate(lycoris_app::Screen::History, window, cx);
    });
    click_banner_button("Resolve conflicts", cx);
    assert_eq!(
        app.shell.read_with(cx, |shell, _| shell.screen()),
        lycoris_app::Screen::Changes,
        "Resolve shows the conflicted files"
    );

    resolve_outside(&app, Some("merged\n"), cx);
    click_banner_button("Continue merge", cx);
    assert_eq!(parents(&app).len(), 3, "Continue made the merge commit");
    assert_eq!(banners(cx), [], "the merge finished, so its banner is gone");
}

#[gpui::test]
fn the_banners_abort_button_aborts(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(&conflicting(false), cx);
    let before = app.repo().rev_parse("HEAD");
    merge(&app, "feature", cx);
    click_banner_button("Abort merge", cx);
    assert!(!app.repo().path().join(".git/MERGE_HEAD").exists());
    assert_eq!(app.repo().rev_parse("HEAD"), before);
    assert_eq!(app.repo().read("a.txt"), b"main\n");
}

#[gpui::test]
fn continue_asks_first_when_a_staged_file_still_has_conflict_markers(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(&conflicting(false), cx);
    merge(&app, "feature", cx);
    // Staged as git left it, markers and all.
    resolve_outside(&app, None, cx);
    let dialog_open =
        |cx: &mut VisualTestContext| app.shell.read_with(cx, |shell, _| shell.dialog().is_some());

    click_banner_button("Continue merge", cx);
    assert!(dialog_open(cx), "Continue asks first");
    assert!(app.repo().path().join(".git/MERGE_HEAD").exists());
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(!dialog_open(cx));
    assert!(
        app.repo().path().join(".git/MERGE_HEAD").exists(),
        "Cancel leaves the merge stopped"
    );

    click_banner_button("Continue merge", cx);
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(parents(&app).len(), 3, "Continue anyway commits");
    let committed = app.repo().git(&["show", "HEAD:a.txt"]);
    assert!(committed.contains("<<<<<<<"), "{committed}");
}

#[gpui::test]
fn continue_does_not_ask_when_the_markers_are_gone(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(&conflicting(false), cx);
    merge(&app, "feature", cx);
    resolve_outside(&app, Some("merged\n"), cx);
    click_banner_button("Continue merge", cx);
    assert!(app.shell.read_with(cx, |shell, _| shell.dialog().is_none()));
    assert_eq!(parents(&app).len(), 3);
}

#[gpui::test]
fn a_staged_file_that_still_has_conflict_markers_keeps_the_merge_from_ready(
    cx: &mut TestAppContext,
) {
    let (app, cx) = TestApp::with_repo(&conflicting(false), cx);
    merge(&app, "feature", cx);
    // git counts a staged file as resolved, markers and all.
    app.repo().git(&["add", "a.txt"]);
    refresh(cx);
    assert_eq!(
        app.repo()
            .git(&["diff", "--cached", "--name-only", "--diff-filter=U"]),
        ""
    );
    let banner = banners(cx)
        .pop()
        .expect("the banner stays while the merge waits");
    assert_eq!(
        banner.title.as_ref(),
        "Merging feature into main: 1 staged file still has conflict markers"
    );
    assert_eq!(
        banner.primary_action(),
        None,
        "continuing would commit the markers"
    );
    assert_eq!(
        banner.secondary_actions(),
        [
            NoticeAction::Custom("Continue merge".into()),
            NoticeAction::Custom("Abort merge".into())
        ]
    );

    app.repo().write("a.txt", "merged by hand\n");
    app.repo().git(&["add", "a.txt"]);
    refresh(cx);
    let banner = banners(cx)
        .pop()
        .expect("the banner stays until the merge ends");
    assert_eq!(
        banner.title.as_ref(),
        "Merging feature into main: ready to continue"
    );
    assert_eq!(
        banner.primary_action(),
        Some(&NoticeAction::Custom("Continue merge".into()))
    );
}

/// What has the keyboard focus, as its key contexts from the window inward.
fn focused_contexts(cx: &mut VisualTestContext) -> String {
    cx.update(|window, _| {
        window
            .context_stack()
            .iter()
            .map(|context| format!("{context:?}"))
            .collect::<Vec<_>>()
            .join(" > ")
    })
}

#[gpui::test]
fn ctrl_enter_in_the_changes_list_continues_the_merge_and_commits_once_it_is_done(
    cx: &mut TestAppContext,
) {
    let (app, cx) = TestApp::with_repo(&format!("{}git! merge feature", conflicting(false)), cx);
    app.repo().write("a.txt", "merged by hand\n");
    app.repo().git(&["add", "a.txt"]);
    refresh(cx);
    // With only conflicts the panel took the focus; the resolved file is now a row to click.
    let row = cx
        .debug_bounds("changes-row-a.txt")
        .expect("the resolved file is listed");
    cx.simulate_click(row.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    let focus = focused_contexts(cx);
    assert!(
        focus.contains("ChangesList"),
        "the changes list has focus: {focus}"
    );

    cx.simulate_keystrokes("ctrl-enter");
    cx.run_until_parked();
    assert_eq!(parents(&app).len(), 3, "Ctrl+Enter continued the merge");
    assert!(banners(cx).is_empty(), "the merge is done");

    // Without an operation, Ctrl+Enter in the list commits again.
    app.repo().write("b.txt", "after the merge\n");
    refresh(cx);
    cx.simulate_keystrokes("space ctrl-g");
    cx.simulate_input("After the merge");
    cx.run_until_parked();
    let row = cx
        .debug_bounds("changes-row-b.txt")
        .expect("the staged file is listed");
    cx.simulate_click(row.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    let focus = focused_contexts(cx);
    assert!(
        focus.contains("ChangesList"),
        "the click focused the list: {focus}"
    );
    cx.simulate_keystrokes("ctrl-enter");
    cx.run_until_parked();
    assert_eq!(
        app.repo().git(&["log", "-1", "--format=%s"]),
        "After the merge\n"
    );
}

#[gpui::test]
fn ctrl_enter_in_the_conflicts_panel_continues_the_merge(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(&format!("{}git! merge feature", conflicting(false)), cx);
    app.repo().write("a.txt", "merged by hand\n");
    app.repo().git(&["add", "a.txt"]);
    refresh(cx);
    let panel = cx
        .debug_bounds("conflict-panel")
        .expect("the panel offers Continue for the resolved merge");
    cx.simulate_click(panel.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    let focus = focused_contexts(cx);
    assert!(
        focus.contains("Conflicts"),
        "the click focused the panel: {focus}"
    );

    cx.simulate_keystrokes("ctrl-enter");
    cx.run_until_parked();
    assert_eq!(parents(&app).len(), 3, "Ctrl+Enter continued the merge");
}

/// A tag with the branch's name is what git takes for it when it is given the short name.
#[gpui::test]
fn the_picker_merges_the_branch_and_not_a_tag_of_the_same_name(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(&format!("{DIVERGED}\ntag feature main~1"), cx);
    let feature = app.repo().rev_parse("refs/heads/feature");
    merge(&app, "feature", cx);
    assert_eq!(parents(&app).get(2), Some(&feature));
    assert_eq!(
        app.repo().git(&["log", "-1", "--format=%s"]),
        "Merge branch 'feature'\n"
    );
    let toast = last_toast(cx).expect("a toast reports the merge");
    assert_eq!(toast.title.as_ref(), "Merged feature into main");
}
