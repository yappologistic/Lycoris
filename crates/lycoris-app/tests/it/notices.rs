//! Notices in the app: the toast layer, banners by scope, notice actions, and the dialog
//! layer.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use bstr::BString;
use gpui::{
    AnyView, AppContext as _, Context, Entity, FocusHandle, Focusable, InteractiveElement as _,
    IntoElement, Modifiers, ParentElement as _, Render, Styled as _, TestAppContext,
    VisualTestContext, Window, div, px,
};
use lycoris_app::notices::{self, Banners, HandlerKind};
use lycoris_app::{Screen, Shell};
use lycoris_state::{
    InlineTarget, Job, NewNotice, Notice, NoticeAction, NoticeCenter, Placement, TOAST_DURATION,
};
use lycoris_store::RepoId;

use crate::support::{TestApp, active_model, app_state, notices as notice_center};

fn post(notices: &Entity<NoticeCenter>, notice: NewNotice, cx: &mut VisualTestContext) {
    notices.update(cx, |notices, cx| {
        notices.post(notice, cx);
    });
    cx.run_until_parked();
}

/// Draws the window again and returns the toast's bounds, if one shows.
fn toast_bounds(cx: &mut VisualTestContext) -> Option<gpui::Bounds<gpui::Pixels>> {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    cx.debug_bounds("toast")
}

#[gpui::test]
fn a_toast_shows_at_the_sheet_corner_and_expires(cx: &mut TestAppContext) {
    let (_app, cx) = TestApp::new(cx);
    let notices = notice_center(cx);
    assert!(toast_bounds(cx).is_none());

    post(&notices, NewNotice::info("Fetched origin"), cx);
    let toast = toast_bounds(cx).expect("the toast is drawn");
    let sheet = cx.debug_bounds("sheet").unwrap();
    // 16 px inside the sheet (which has no outline) from its left edge and from its bottom,
    // the top of the status bar.
    assert_eq!(toast.left(), sheet.left() + px(16.));
    assert_eq!(toast.bottom(), sheet.bottom() - px(16.));
    assert_eq!(toast.size.height, px(40.));

    cx.executor().advance_clock(
        TOAST_DURATION
            .checked_sub(Duration::from_millis(100))
            .unwrap(),
    );
    assert!(toast_bounds(cx).is_some(), "still within its time");
    cx.executor().advance_clock(Duration::from_millis(200));
    assert!(toast_bounds(cx).is_none(), "gone after TOAST_DURATION");
}

/// Delivers the next 60 Hz frame; whether anything had asked for it.
fn next_frame(cx: &mut VisualTestContext) -> bool {
    cx.executor().advance_clock(Duration::from_millis(16));
    let asked = cx.update(Window::simulate_next_frame) > 0;
    cx.run_until_parked();
    asked
}

/// How opaque the topmost fill in the toast layer's corner is: what a toast looks like while
/// it fades, whatever it is called.
fn corner(cx: &mut VisualTestContext) -> Option<f32> {
    let sheet = cx.debug_bounds("sheet").expect("the sheet is drawn");
    let corner = sheet.bottom_left() + gpui::point(px(16.), px(-16.));
    cx.update(|window, _| {
        let scale = window.scale_factor();
        window
            .painted_quads()
            .iter()
            .rev()
            .filter(|quad| quad.bounds.bottom_left() == corner.scale(scale))
            .find_map(|quad| quad.background.as_solid())
            .map(|fill| fill.a)
    })
}

#[gpui::test]
fn a_dismissed_toast_fades_out_and_then_asks_for_nothing(cx: &mut TestAppContext) {
    let (_app, cx) = TestApp::new(cx);
    let notices = notice_center(cx);
    post(&notices, NewNotice::info("Fetched origin"), cx);
    while next_frame(cx) {}
    let id = notices.read_with(cx, |notices, _| notices.current_toast().unwrap().id);
    assert_eq!(corner(cx), Some(1.), "the toast, opaque");

    notices.update(cx, |notices, cx| notices.dismiss(id, cx));
    cx.run_until_parked();
    let mut shown: Vec<f32> = corner(cx).into_iter().collect();
    assert!(shown[0] > 0.99, "it leaves from where it was: {shown:?}");
    while next_frame(cx) {
        shown.extend(corner(cx));
    }
    assert!(shown.len() >= 5, "{shown:?}");
    assert!(
        shown.windows(2).all(|pair| pair[0] >= pair[1]),
        "it only fades: {shown:?}"
    );
    assert_eq!(corner(cx), None, "nothing is left of it");
    assert!(!next_frame(cx), "and nothing asks for frames");
}

#[gpui::test]
fn under_reduced_motion_a_dismissed_toast_is_gone_at_once(cx: &mut TestAppContext) {
    let (_app, cx) = TestApp::new(cx);
    cx.update(|_, cx| cx.set_reduce_motion(true));
    let notices = notice_center(cx);
    post(&notices, NewNotice::info("Fetched origin"), cx);
    assert_eq!(corner(cx), Some(1.), "whole in its first frame");
    let id = notices.read_with(cx, |notices, _| notices.current_toast().unwrap().id);
    notices.update(cx, |notices, cx| notices.dismiss(id, cx));
    cx.run_until_parked();
    assert_eq!(corner(cx), None);
}

#[gpui::test]
fn hovering_a_toast_keeps_it(cx: &mut TestAppContext) {
    let (_app, cx) = TestApp::new(cx);
    let notices = notice_center(cx);
    post(&notices, NewNotice::info("Fetched origin"), cx);
    let toast = toast_bounds(cx).unwrap();

    cx.simulate_mouse_move(toast.center(), None, Modifiers::none());
    cx.executor().advance_clock(TOAST_DURATION * 3);
    assert!(
        toast_bounds(cx).is_some(),
        "paused while the pointer is over it"
    );

    cx.simulate_mouse_move(gpui::point(px(5.), px(5.)), None, Modifiers::none());
    cx.executor()
        .advance_clock(TOAST_DURATION + Duration::from_millis(100));
    assert!(toast_bounds(cx).is_none(), "leaving restarts the timer");
}

/// Shows the banners of one scope, for measuring.
struct BannerHost {
    scope: Option<RepoId>,
}

impl Render for BannerHost {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        div()
            .debug_selector(|| "banner-host".into())
            .w_full()
            .child(Banners::new(self.scope))
    }
}

/// How many banners a host for `scope` shows: each is 40 px high.
fn banner_count(app: &TestApp, scope: Option<RepoId>, cx: &mut VisualTestContext) -> f32 {
    let host = cx.update(|_, cx| cx.new(|_| BannerHost { scope }));
    app.shell.update_in(cx, |shell, window, cx| {
        shell.show_dialog_view(host.into(), window, cx);
    });
    cx.run_until_parked();
    let height = cx.debug_bounds("banner-host").unwrap().size.height;
    app.shell.update_in(cx, Shell::close_dialog);
    height / px(40.)
}

#[gpui::test]
fn banners_show_for_their_scope_only(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit first", cx);
    let active = active_model(cx).unwrap().read_with(cx, |model, _| model.id);
    let elsewhere = app_state(cx, |state, cx| {
        let other = tempfile::tempdir().unwrap();
        state
            .workspace
            .read(cx)
            .services()
            .db
            .add_repo(other.path(), chrono::Utc::now())
            .unwrap()
    });
    let notices = notice_center(cx);
    post(
        &notices,
        NewNotice::warning("Offline").placement(Placement::Banner),
        cx,
    );
    post(
        &notices,
        NewNotice::error("Push rejected")
            .placement(Placement::Banner)
            .scope(active),
        cx,
    );
    post(
        &notices,
        NewNotice::error("Rebase in progress")
            .placement(Placement::Banner)
            .scope(elsewhere),
        cx,
    );

    assert_eq!(banner_count(&app, None, cx), 1.0, "app-wide only");
    assert_eq!(
        banner_count(&app, Some(active), cx),
        2.0,
        "app-wide and its own"
    );
    assert_eq!(banner_count(&app, Some(elsewhere), cx), 2.0);
    assert!(toast_bounds(cx).is_none(), "banners never show as toasts");
}

/// The notices showing, newest last.
fn showing(notices: &Entity<NoticeCenter>, cx: &mut VisualTestContext) -> Vec<Notice> {
    notices.read_with(cx, |notices, _| notices.notices().to_vec())
}

#[gpui::test]
async fn retry_runs_a_failed_job_again(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit first", cx);
    let model = active_model(cx).unwrap();
    let job = Job::local("Staging later.txt", |job| {
        job.repository().stage(&[BString::from("later.txt")])
    });
    let failed = model.update(cx, |model, cx| model.enqueue(job, cx));
    cx.run_until_parked();
    assert!(failed.await.is_err(), "the file does not exist yet");
    let notices = notice_center(cx);
    let notice = showing(&notices, cx)
        .pop()
        .expect("the queue posted the failure");
    let retry = notice
        .actions
        .iter()
        .find(|action| matches!(action, NoticeAction::Retry(_)))
        .cloned()
        .expect("a failed job offers Retry");

    app.repo().write("later.txt", "now it exists");
    cx.update(|window, cx| notices::perform(&notice, &retry, window, cx));
    cx.run_until_parked();
    let staged = lycoris_testkit::porcelain_status(app.repo().path())
        .iter()
        .any(|entry| entry.path == "later.txt" && entry.xy.starts_with('A'));
    assert!(
        staged,
        "{:?}",
        lycoris_testkit::porcelain_status(app.repo().path())
    );
    assert!(
        showing(&notices, cx)
            .iter()
            .all(|shown| shown.id != notice.id),
        "the retried failure is dismissed"
    );
}

#[gpui::test]
fn copy_details_and_registered_handlers(cx: &mut TestAppContext) {
    let (_app, cx) = TestApp::new(cx);
    let notices = notice_center(cx);
    post(
        &notices,
        NewNotice::error("Couldn't push")
            .placement(Placement::Banner)
            .detail("! [rejected] main -> main (fetch first)")
            .action(NoticeAction::CopyDetails)
            .action(NoticeAction::Custom("Resolve".into())),
        cx,
    );
    let notice = showing(&notices, cx).pop().unwrap();

    cx.update(|window, cx| notices::perform(&notice, &NoticeAction::CopyDetails, window, cx));
    let copied = cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()));
    assert_eq!(
        copied.as_deref(),
        Some("! [rejected] main -> main (fetch first)")
    );

    let handled = Rc::new(Cell::new(0));
    let seen = handled.clone();
    cx.update(|_, cx| {
        notices::register(
            HandlerKind::Custom("Resolve".into()),
            move |_, _, _, _| seen.set(seen.get() + 1),
            cx,
        );
    });
    let resolve = NoticeAction::Custom("Resolve".into());
    cx.update(|window, cx| notices::perform(&notice, &resolve, window, cx));
    assert_eq!(handled.get(), 1);
    assert_eq!(
        showing(&notices, cx).len(),
        1,
        "the banner stays until resolved"
    );

    // A link that is not http or https is never opened, and the notice stays.
    let unsafe_link = NoticeAction::Open("file:///etc/passwd".into());
    cx.update(|window, cx| notices::perform(&notice, &unsafe_link, window, cx));
    assert!(cx.opened_url().is_none());
    assert_eq!(showing(&notices, cx).len(), 1);
}

#[gpui::test]
fn inline_notices_are_found_by_target(cx: &mut TestAppContext) {
    let (_app, cx) = TestApp::new(cx);
    let notices = notice_center(cx);
    let name = InlineTarget("publish.name".into());
    post(
        &notices,
        NewNotice::error("That name is taken").placement(Placement::Inline(name.clone())),
        cx,
    );
    let titles = |target: &InlineTarget, cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            notices::inline(target, cx)
                .into_iter()
                .map(|notice| notice.title.to_string())
                .collect::<Vec<_>>()
        })
    };
    assert_eq!(titles(&name, cx), ["That name is taken"]);
    assert_eq!(
        titles(&InlineTarget("sign_in.token".into()), cx),
        Vec::<String>::new()
    );
}

/// A focusable stand-in for a feature's dialog.
struct TestDialog {
    focus_handle: FocusHandle,
}

impl Focusable for TestDialog {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for TestDialog {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        div()
            .id("test-dialog")
            .track_focus(&self.focus_handle)
            .debug_selector(|| "test-dialog".into())
            .size_full()
    }
}

#[gpui::test]
fn the_dialog_layer_shows_one_dialog_and_restores_focus(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::new(cx);
    let before = cx.update(|window, cx| window.focused(cx));
    assert!(before.is_some(), "the first-run screen has focus");

    // Each dialog focuses itself while it is built, as a dialog with a first field does; the
    // shell must still remember the focus from before.
    let open = |cx: &mut VisualTestContext| {
        let dialog = cx.update(|window, cx| {
            Shell::open_dialog(window, cx, |window, cx| {
                let focus_handle = cx.focus_handle();
                focus_handle.focus(window, cx);
                TestDialog { focus_handle }
            })
            .unwrap()
        });
        cx.run_until_parked();
        let focused = cx.update(|window, cx| dialog.focus_handle(cx).is_focused(window));
        assert!(focused, "the dialog keeps the focus it took");
        dialog
    };
    let first = open(cx);
    let second = open(cx);
    let shown = app
        .shell
        .read_with(cx, |shell, _| shell.dialog().map(AnyView::entity_id));
    assert_eq!(
        shown,
        Some(second.entity_id()),
        "a new dialog replaces the open one"
    );
    assert_ne!(first.entity_id(), second.entity_id());

    // The palette does not open over a dialog.
    cx.simulate_keystrokes("ctrl-k");
    assert!(
        app.shell
            .read_with(cx, |shell, _| shell.palette().is_none())
    );

    app.shell.update_in(cx, Shell::close_dialog);
    cx.run_until_parked();
    assert!(app.shell.read_with(cx, |shell, _| shell.dialog().is_none()));
    let after = cx.update(|window, cx| window.focused(cx));
    assert_eq!(after, before, "focus goes back to where it was");
    assert!(cx.debug_bounds("test-dialog").is_none());
}

#[gpui::test]
fn navigate_finds_the_main_window(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::new(cx);
    let screen_focus = cx.update(|window, cx| window.focused(cx));
    cx.update(Window::blur);
    // Called from inside the window's update, as a button handler would.
    let navigated = cx.update(|_, cx| lycoris_app::navigate(Screen::FirstRun, cx));
    assert!(navigated);
    cx.run_until_parked();
    assert_eq!(
        app.shell.read_with(cx, |shell, _| shell.screen()),
        Screen::FirstRun
    );
    assert_eq!(
        cx.update(|window, cx| window.focused(cx)),
        screen_focus,
        "the screen is shown and focused again"
    );
}

/// The bounds of the shell's banner area after a fresh draw.
fn shell_banners(cx: &mut VisualTestContext) -> gpui::Bounds<gpui::Pixels> {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    cx.debug_bounds("banners")
        .expect("the shell draws the banner area")
}

#[gpui::test]
fn a_banner_shows_on_every_screen(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit first", cx);
    let active = active_model(cx).unwrap().read_with(cx, |model, _| model.id);
    post(
        &notice_center(cx),
        NewNotice::error("Push rejected: origin has 2 commits you don't have")
            .placement(Placement::Banner)
            .scope(active),
        cx,
    );

    for screen in [
        Screen::Changes,
        Screen::History,
        Screen::Branches,
        Screen::Stashes,
        Screen::Settings,
    ] {
        app.shell
            .update_in(cx, |shell, window, cx| shell.navigate(screen, window, cx));
        let banners = shell_banners(cx);
        let sheet = cx.debug_bounds("sheet").unwrap();
        assert_eq!(banners.size.height, px(40.), "one banner on {screen:?}");
        // Across the full top of the sheet, which has no outline.
        assert_eq!(banners.top(), sheet.top(), "{screen:?}");
        assert_eq!(banners.size.width, sheet.size.width, "{screen:?}");
    }
}

#[gpui::test]
fn app_wide_banners_show_on_the_first_run_screen(cx: &mut TestAppContext) {
    let (_app, cx) = TestApp::new(cx);
    assert_eq!(shell_banners(cx).size.height, px(0.), "nothing to show yet");
    post(
        &notice_center(cx),
        NewNotice::warning("No keyring found").placement(Placement::Banner),
        cx,
    );
    assert_eq!(shell_banners(cx).size.height, px(40.));
}

#[gpui::test]
fn the_operation_banner_offers_resolve_and_abort_and_abort_ends_the_merge(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write a.txt base\ncommit first\nbranch feature\nswitch feature\nwrite a.txt feature\n\
         commit feature work\nswitch main\nwrite a.txt main\ncommit main work\n\
         git! merge feature",
        cx,
    );
    let notices = notice_center(cx);
    let banner = showing(&notices, cx)
        .into_iter()
        .find(|notice| notice.placement == Placement::Banner)
        .expect("the operation banner shows");
    let custom = |name: &'static str| NoticeAction::Custom(name.into());
    assert_eq!(
        banner.primary_action(),
        Some(&custom("Resolve conflicts")),
        "resolving is the next step"
    );
    assert_eq!(banner.secondary_actions(), [custom("Abort merge")]);
    assert_eq!(shell_banners(cx).size.height, px(40.));

    cx.update(|window, cx| notices::perform(&banner, &custom("Abort merge"), window, cx));
    cx.run_until_parked();
    assert!(
        !app.repo().path().join(".git/MERGE_HEAD").exists(),
        "Abort ended the merge"
    );
    assert_eq!(app.repo().read("a.txt"), b"main\n");
    assert!(
        showing(&notices, cx)
            .iter()
            .all(|notice| notice.placement != Placement::Banner),
        "the banner goes with the merge"
    );
}

/// Writes `.git/index.lock` as git leaves it when it crashed a minute ago: older than
/// [`lycoris_app::operations::LOCK_QUIET`].
fn leave_lock(app: &TestApp) -> std::path::PathBuf {
    let lock = app.repo().path().join(".git/index.lock");
    std::fs::write(&lock, "").unwrap();
    let a_minute_ago = std::time::SystemTime::now() - Duration::from_secs(60);
    std::fs::File::options()
        .write(true)
        .open(&lock)
        .unwrap()
        .set_modified(a_minute_ago)
        .unwrap();
    lock
}

/// Stages `later.txt` while git finds `.git/index.lock` already there, and returns the
/// failure notice.
fn fail_on_a_leftover_lock(app: &TestApp, cx: &mut VisualTestContext) -> Notice {
    let model = active_model(cx).unwrap();
    app.repo().write("later.txt", "new");
    leave_lock(app);
    let job = Job::local("Staging later.txt", |job| {
        job.repository().stage(&[BString::from("later.txt")])
    });
    let _failed = model.update(cx, |model, cx| model.enqueue(job, cx));
    cx.run_until_parked();
    let notices = notice_center(cx);
    showing(&notices, cx)
        .pop()
        .expect("the queue posted the failure")
}

fn click_drawn(selector: &'static str, cx: &mut VisualTestContext) {
    let bounds = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} is drawn"));
    cx.simulate_click(bounds.center(), Modifiers::none());
    cx.run_until_parked();
}

/// Git's "index.lock: File exists" gets "Remove lock and retry", which asks
/// first, then removes the lock and runs the job again. Before, the notice offered only a
/// Retry that failed the same way.
#[gpui::test]
fn a_leftover_index_lock_is_removed_after_asking_and_the_job_runs_again(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit first", cx);
    let notice = fail_on_a_leftover_lock(&app, cx);
    let remove = NoticeAction::Custom(lycoris_state::REMOVE_LOCK_AND_RETRY.into());
    assert_eq!(
        notice.primary_action(),
        Some(&remove),
        "{:?}",
        notice.actions
    );
    let lock = app.repo().path().join(".git/index.lock");

    cx.update(|window, cx| notices::perform(&notice, &remove, window, cx));
    cx.run_until_parked();
    assert!(cx.debug_bounds("confirm-dialog").is_some(), "it asks first");
    assert!(lock.exists(), "nothing removed before the answer");

    click_drawn("confirm-accept", cx);
    assert!(!lock.exists(), "the lock is gone");
    let staged = lycoris_testkit::porcelain_status(app.repo().path())
        .iter()
        .any(|entry| entry.path == "later.txt" && entry.xy.starts_with('A'));
    assert!(staged, "the job ran again");
    let notices = notice_center(cx);
    assert!(
        showing(&notices, cx)
            .iter()
            .all(|shown| shown.id != notice.id),
        "the failure is dismissed"
    );
}

/// When the lock went away by itself, the button runs the job again without
/// asking about a file that is not there (before, it asked "Remove …?" and then removed
/// whatever was at the path by then).
#[gpui::test]
fn a_lock_already_gone_runs_the_job_again_without_asking(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit first", cx);
    let notice = fail_on_a_leftover_lock(&app, cx);
    std::fs::remove_file(app.repo().path().join(".git/index.lock")).unwrap();
    let remove = NoticeAction::Custom(lycoris_state::REMOVE_LOCK_AND_RETRY.into());

    cx.update(|window, cx| notices::perform(&notice, &remove, window, cx));
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("confirm-dialog").is_none(),
        "nothing to ask"
    );
    let staged = lycoris_testkit::porcelain_status(app.repo().path())
        .iter()
        .any(|entry| entry.path == "later.txt" && entry.xy.starts_with('A'));
    assert!(staged, "the job ran again");
    assert!(
        !says(lycoris_app::operations::LOCK_NOT_CHECKED, cx),
        "nothing refused"
    );
}

/// While a git process works in the repository, the lock is in use: the button says so and
/// removes nothing.
#[gpui::test]
fn a_lock_git_still_holds_is_never_removed(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit first", cx);
    let notice = fail_on_a_leftover_lock(&app, cx);
    #[expect(
        clippy::disallowed_methods,
        reason = "a stand-in git process working in the repository, as a running git would"
    )]
    let mut git = std::process::Command::new("git")
        .args(["cat-file", "--batch"])
        .current_dir(app.repo().path())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let remove = NoticeAction::Custom(lycoris_state::REMOVE_LOCK_AND_RETRY.into());

    cx.update(|window, cx| notices::perform(&notice, &remove, window, cx));
    cx.run_until_parked();
    git.kill().ok();
    git.wait().ok();
    assert!(
        cx.debug_bounds("confirm-dialog").is_none(),
        "nothing to ask"
    );
    assert!(app.repo().path().join(".git/index.lock").exists());
    let notices = notice_center(cx);
    assert!(
        showing(&notices, cx)
            .iter()
            .any(|shown| shown.title.as_ref() == lycoris_app::operations::GIT_STILL_RUNNING),
        "it says why"
    );
}

/// Whether the notice titled `title` shows.
fn says(title: &str, cx: &mut VisualTestContext) -> bool {
    let notices = notice_center(cx);
    showing(&notices, cx)
        .iter()
        .any(|shown| shown.title.as_ref() == title)
}

/// A program that is not git, working from elsewhere, with the lock open (an
/// editor's git integration writing the index itself): the button refuses.
#[gpui::test]
fn a_lock_another_program_has_open_is_never_removed(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit first", cx);
    let notice = fail_on_a_leftover_lock(&app, cx);
    let lock = app.repo().path().join(".git/index.lock");
    #[expect(
        clippy::disallowed_methods,
        reason = "a stand-in program that holds the lock open, as a tool writing the index would"
    )]
    let mut holder = std::process::Command::new("sleep")
        .arg("30")
        .current_dir(app.repo().home())
        .stdin(std::fs::File::open(&lock).unwrap())
        .spawn()
        .unwrap();
    let remove = NoticeAction::Custom(lycoris_state::REMOVE_LOCK_AND_RETRY.into());

    cx.update(|window, cx| notices::perform(&notice, &remove, window, cx));
    cx.run_until_parked();
    holder.kill().ok();
    holder.wait().ok();
    assert!(
        cx.debug_bounds("confirm-dialog").is_none(),
        "nothing to ask"
    );
    assert!(lock.exists(), "the lock in use stays");
    assert!(
        says(lycoris_app::operations::LOCK_HELD_OPEN, cx),
        "it says why"
    );
}

/// A lock written seconds ago may belong to a writer Lycoris cannot see (another
/// user's, a container's): the button refuses until it has been quiet a while.
#[gpui::test]
fn a_lock_that_just_changed_is_never_removed(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit first", cx);
    let notice = fail_on_a_leftover_lock(&app, cx);
    let lock = app.repo().path().join(".git/index.lock");
    std::fs::write(&lock, "").unwrap();
    let remove = NoticeAction::Custom(lycoris_state::REMOVE_LOCK_AND_RETRY.into());

    cx.update(|window, cx| notices::perform(&notice, &remove, window, cx));
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("confirm-dialog").is_none(),
        "nothing to ask"
    );
    assert!(lock.exists());
    assert!(
        says(lycoris_app::operations::LOCK_CHANGED_RECENTLY, cx),
        "it says why"
    );
}

/// The lock the dialog asked about was released and another taken while it was
/// open: that one is someone's live lock, and stays.
#[gpui::test]
fn a_lock_replaced_while_asking_is_not_removed(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit first", cx);
    let notice = fail_on_a_leftover_lock(&app, cx);
    let remove = NoticeAction::Custom(lycoris_state::REMOVE_LOCK_AND_RETRY.into());
    cx.update(|window, cx| notices::perform(&notice, &remove, window, cx));
    cx.run_until_parked();
    assert!(cx.debug_bounds("confirm-dialog").is_some(), "it asks first");

    // Another lock, also older than the quiet time: only its identity (inode, or the time it
    // was written when the inode is reused) tells them apart.
    let lock = app.repo().path().join(".git/index.lock");
    std::fs::remove_file(&lock).unwrap();
    leave_lock(&app);
    click_drawn("confirm-accept", cx);

    assert!(lock.exists(), "the new lock stays");
    assert!(
        says(lycoris_app::operations::LOCK_CHANGED_RECENTLY, cx),
        "it says why"
    );
    let staged = lycoris_testkit::porcelain_status(app.repo().path())
        .iter()
        .any(|entry| entry.path == "later.txt" && entry.xy.starts_with('A'));
    assert!(!staged, "the job did not run again");
}

/// A process started elsewhere that works on the repository through `GIT_DIR`
/// (a hook's child, `GIT_DIR=… git`) counts as git running there; one pointing at another
/// repository does not.
#[test]
fn a_process_pointed_at_the_repository_counts_as_git_running_there() {
    let repo = lycoris_testkit::TestRepo::script("write a.txt one\ncommit first");
    let other = lycoris_testkit::TestRepo::script("write a.txt one\ncommit first");
    let dirs = [repo.path().join(".git"), repo.path().to_path_buf()];
    let spawn = |git_dir: &std::path::Path| {
        #[expect(
            clippy::disallowed_methods,
            reason = "a stand-in process working on a repository through GIT_DIR"
        )]
        std::process::Command::new("sleep")
            .arg("30")
            .current_dir(repo.home())
            .env("GIT_DIR", git_dir)
            .spawn()
            .unwrap()
    };
    let mut elsewhere = spawn(&other.path().join(".git"));
    let unrelated = lycoris_app::operations::git_process_in(&dirs).unwrap();
    elsewhere.kill().ok();
    elsewhere.wait().ok();
    let mut here = spawn(&repo.path().join(".git"));
    let pointed = lycoris_app::operations::git_process_in(&dirs).unwrap();
    here.kill().ok();
    here.wait().ok();
    assert!(!unrelated, "a process on another repository does not count");
    assert!(pointed, "a process with GIT_DIR inside counts");
}

/// `GIT_DIR=repo/.git` set by a process working one folder up names the
/// repository as surely as an absolute path; one naming another repository does not count.
#[test]
fn a_process_pointed_at_the_repository_by_a_relative_path_counts_as_git_running_there() {
    let repo = lycoris_testkit::TestRepo::script("write a.txt one\ncommit first");
    let other = lycoris_testkit::TestRepo::script("write a.txt one\ncommit first");
    let dirs = [repo.path().join(".git"), repo.path().to_path_buf()];
    let spawn = |repository: &std::path::Path| {
        let parent = repository.parent().unwrap();
        let relative = std::path::Path::new(repository.file_name().unwrap()).join(".git");
        #[expect(
            clippy::disallowed_methods,
            reason = "a stand-in process working on a repository through a relative GIT_DIR"
        )]
        std::process::Command::new("sleep")
            .arg("30")
            .current_dir(parent)
            .env("GIT_DIR", relative)
            .spawn()
            .unwrap()
    };
    let mut elsewhere = spawn(other.path());
    let unrelated = lycoris_app::operations::git_process_in(&dirs).unwrap();
    elsewhere.kill().ok();
    elsewhere.wait().ok();
    let mut here = spawn(repo.path());
    let pointed = lycoris_app::operations::git_process_in(&dirs).unwrap();
    here.kill().ok();
    here.wait().ok();
    assert!(!unrelated, "a process on another repository does not count");
    assert!(pointed, "a relative GIT_DIR inside counts");
}

/// Writes an empty file at `path` last changed a minute ago, as a lock git left behind.
fn write_old_file(path: &std::path::Path) {
    std::fs::write(path, "").unwrap();
    std::fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(std::time::SystemTime::now() - Duration::from_secs(60))
        .unwrap();
}

/// What the check cannot read refuses. Before, unreadable lock metadata read
/// as "the lock is gone", an unreadable process list as "no process", and a repository no
/// longer loaded (no directories) as "no git there".
#[test]
fn the_lock_check_refuses_what_it_cannot_read() {
    use lycoris_app::operations::{LOCK_NOT_CHECKED, check_lock, check_lock_in};
    use std::os::unix::fs::PermissionsExt as _;
    let repo = lycoris_testkit::TestRepo::script("write a.txt one\ncommit first");
    let dirs = [repo.path().join(".git"), repo.path().to_path_buf()];
    let lock = repo.path().join(".git/index.lock");
    write_old_file(&lock);
    let now = std::time::SystemTime::now();
    assert!(
        matches!(check_lock(&lock, &dirs, false, now), Ok(Some(_))),
        "a lock left a minute ago, with everything readable, may go"
    );

    assert_eq!(
        check_lock(&lock, &[], false, now),
        Err(LOCK_NOT_CHECKED),
        "no repository to check against"
    );
    let missing = repo.home().join("no-proc");
    assert_eq!(
        check_lock_in(&missing, &lock, &dirs, false, now),
        Err(LOCK_NOT_CHECKED),
        "a process list that cannot be read"
    );
    let empty = repo.home().join("empty-proc");
    std::fs::create_dir(&empty).unwrap();
    assert_eq!(
        check_lock_in(&empty, &lock, &dirs, false, now),
        Err(LOCK_NOT_CHECKED),
        "a process list without this process"
    );

    // A lock whose folder cannot be searched: its metadata cannot be read.
    let shut = repo.home().join("shut");
    std::fs::create_dir(&shut).unwrap();
    let hidden = shut.join("index.lock");
    write_old_file(&hidden);
    std::fs::set_permissions(&shut, std::fs::Permissions::from_mode(0o600)).unwrap();
    let unreadable = check_lock(&hidden, &dirs, false, now);
    std::fs::set_permissions(&shut, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(
        unreadable,
        Err(LOCK_NOT_CHECKED),
        "metadata that cannot be read"
    );

    std::fs::remove_file(&lock).unwrap();
    assert_eq!(
        check_lock(&lock, &dirs, false, now),
        Ok(None),
        "only a missing file reads as gone"
    );
}

/// A lock that is a symbolic link is not a lock git left; the check refuses it
/// (its own time and identity say nothing of the file it points at).
#[test]
fn a_lock_that_is_a_link_is_never_removed() {
    let repo = lycoris_testkit::TestRepo::script("write a.txt one\ncommit first");
    let dirs = [repo.path().join(".git"), repo.path().to_path_buf()];
    let target = repo.home().join("elsewhere.lock");
    write_old_file(&target);
    let lock = repo.path().join(".git/index.lock");
    std::os::unix::fs::symlink(&target, &lock).unwrap();
    assert_eq!(
        lycoris_app::operations::check_lock(&lock, &dirs, false, std::time::SystemTime::now()),
        Err(lycoris_app::operations::LOCK_NOT_A_FILE)
    );
}

/// The names in `.git` that a removal moved the lock to.
fn set_aside(repo: &lycoris_testkit::TestRepo) -> Vec<String> {
    std::fs::read_dir(repo.path().join(".git"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("index.lock."))
        .collect()
}

/// The removal deletes only the file it checked. Another lock made in its place
/// since stays, as the same file, and nothing is left beside it; a missing lock is left
/// missing.
#[test]
fn only_the_lock_that_was_checked_is_removed() {
    use lycoris_app::operations::{
        LOCK_CHANGED_RECENTLY, Removal, check_lock, remove_if_unchanged,
    };
    use std::os::unix::fs::MetadataExt as _;
    let repo = lycoris_testkit::TestRepo::script("write a.txt one\ncommit first");
    let dirs = [repo.path().join(".git"), repo.path().to_path_buf()];
    let lock = repo.path().join(".git/index.lock");
    write_old_file(&lock);
    let checked = check_lock(&lock, &dirs, false, std::time::SystemTime::now())
        .unwrap()
        .unwrap();

    std::fs::remove_file(&lock).unwrap();
    write_old_file(&lock);
    let replacement = std::fs::metadata(&lock).unwrap().ino();
    let kept = remove_if_unchanged(&lock, checked);
    assert!(
        matches!(kept, Removal::Kept(LOCK_CHANGED_RECENTLY)),
        "{kept:?}"
    );
    assert_eq!(
        std::fs::metadata(&lock).unwrap().ino(),
        replacement,
        "the other lock is back in place"
    );
    assert_eq!(set_aside(&repo), Vec::<String>::new());

    let current = check_lock(&lock, &dirs, false, std::time::SystemTime::now())
        .unwrap()
        .unwrap();
    let removed = remove_if_unchanged(&lock, current);
    assert!(matches!(removed, Removal::Removed), "{removed:?}");
    assert!(!lock.exists());
    assert_eq!(set_aside(&repo), Vec::<String>::new());

    let gone = remove_if_unchanged(&lock, current);
    assert!(matches!(gone, Removal::Gone), "{gone:?}");
    assert!(!lock.exists(), "nothing made");
}

/// Other failures keep their notice as it was: no lock button.
#[test]
fn only_an_existing_index_lock_is_read_as_one() {
    let output = "fatal: Unable to create '/r/.git/index.lock': File exists.\n\nAnother git \
                  process seems to be running in this repository";
    assert_eq!(
        lycoris_state::stale_index_lock(output),
        Some(std::path::PathBuf::from("/r/.git/index.lock"))
    );
    for other in [
        "fatal: Unable to create '/r/.git/HEAD.lock': File exists.",
        "fatal: Unable to create 'relative/index.lock': File exists.",
        "fatal: Unable to create '/r/.git/index.lock': Permission denied",
        "error: pathspec 'x' did not match any file(s) known to git",
    ] {
        assert_eq!(lycoris_state::stale_index_lock(other), None, "{other}");
    }
}
