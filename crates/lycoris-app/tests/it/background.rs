//! Running without a window over the full app: with keep running off
//! (the default) closing the last window quits; with it on the process stays, goes quiet
//! and still raises desktop notifications, and a click on one or a second launch opens a
//! new main window; `--background` starts without a window only while keep running is on;
//! "Start in the background at login" writes the autostart entry exactly and removes it
//! again; and the two Settings rows describe what each setting does.
//!
//! Every file is under the test's temporary directory ([`Dirs`], `Paths::under`), windows
//! are the test platform's, and notifications never reach the real notification service.
//! (What the hidden app asks GitHub over an hour is `request_budget`'s row.)

use std::ffi::OsString;

use gpui::{SystemNotificationResponse, TestAppContext, VisualTestContext};
use lycoris_app::background::{self, AUTOSTART_ENTRY};
use lycoris_app::inbox::InboxScreen;
use lycoris_app::settings_screen::Page;
use lycoris_app::single_instance::{Raise, raise_main_window};
use lycoris_app::sync::SyncController;
use lycoris_app::{AppState, Screen};
use lycoris_state::{Job, JobKind, TaskId, TaskState};
use lycoris_store::{Paths, Settings, load_settings};

use crate::inbox::{key, listing, no_repositories, open_issue, open_pull, subjects, thread};
use crate::repositories::{open_app, sign_in, viewer};
use crate::settings_screen::{open_settings, show_page};
use crate::support::{Dirs, TestApp, active_model, app_state, init_app};

/// Changes the settings as the Settings screen does.
fn set(cx: &mut TestAppContext, change: impl FnOnce(&mut Settings)) {
    cx.update(|cx| {
        let settings = AppState::global(cx).settings.clone();
        settings.update(cx, |settings, cx| settings.update(change, cx));
    });
    cx.run_until_parked();
}

/// Closes the main window, as its close button does. (A closed window has no focus; the
/// test platform would go on reporting it as the active one, so it is deactivated first.)
fn close_window(cx: &mut VisualTestContext) {
    cx.deactivate_window();
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

fn windows(cx: &mut TestAppContext) -> usize {
    cx.update(|cx| cx.windows().len())
}

fn quit_requested(cx: &mut TestAppContext) -> bool {
    cx.update(|cx| background::quit_requested(cx))
}

fn hidden(cx: &mut TestAppContext) -> bool {
    cx.update(|cx| background::is_hidden(cx))
}

fn autostart_file(paths: &Paths) -> std::path::PathBuf {
    paths.autostart_file().expect("the test's paths have one")
}

#[gpui::test]
fn closing_the_last_window_quits_unless_keep_running_is_on(cx: &mut TestAppContext) {
    let (_app, cx) = TestApp::new(cx);
    let defaults = cx.update(|_, cx| {
        AppState::global(cx)
            .settings
            .read(cx)
            .settings()
            .background
            .clone()
    });
    assert!(!defaults.keep_running, "keep running is off by default");
    assert!(!defaults.start_at_login, "start at login is off by default");
    assert!(!quit_requested(cx));

    close_window(cx);
    assert_eq!(windows(cx), 0);
    assert!(quit_requested(cx), "the last window closing quits");
    assert!(!hidden(cx));
}

#[gpui::test]
fn with_keep_running_a_notification_arrives_without_a_window_and_its_click_opens_one(
    cx: &mut TestAppContext,
) {
    let first = thread("51", "PullRequest", 418, "review_requested", true, 20);
    let review = thread("53", "Issue", 78, "review_requested", true, 40);
    let exchanges = vec![
        viewer(),
        listing(None, "W/\"e1\"", std::slice::from_ref(&first)),
        listing(Some("W/\"e1\""), "W/\"e2\"", &[review, first]),
        subjects(&[(78, open_issue())]),
        // The Inbox the click opens shows thread 51, whose state was never read.
        subjects(&[(418, open_pull())]),
        // Signing in on the first-run screen lists the account's repositories.
        no_repositories(),
    ];
    let (app, _transport, cx) = open_app(None, &exchanges, None, cx);
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    sign_in(cx);
    let controller = cx
        .update(|_, cx| SyncController::global(cx))
        .expect("the sync controller is installed");
    assert!(controller.read_with(cx, |controller, _| controller.auto_fetch_scheduled()));

    set(cx, |settings| settings.background.keep_running = true);
    close_window(cx);
    assert_eq!(windows(cx), 0);
    assert!(!quit_requested(cx), "the process stays");
    assert!(hidden(cx));
    // Quiet: nothing counts as visible, and no fetch timer is left.
    let visible = cx
        .cx
        .update(|cx| AppState::global(cx).github.activity.read(cx).visible());
    assert!(!visible, "the GitHub scopes stop polling");
    assert!(
        !controller.read_with(&cx.cx, |controller, _| controller.auto_fetch_scheduled()),
        "background fetching is held without a window"
    );

    // The inbox is still checked: the review request raises a desktop notification.
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(60));
    cx.run_until_parked();
    let shown = cx.shown_system_notifications();
    let [notification] = shown.as_slice() else {
        panic!("one notification, got {shown:?}");
    };
    assert_eq!(notification.title, "Review requested: Thread 53");

    // Its click opens a new main window on the thread.
    cx.simulate_system_notification_response(SystemNotificationResponse {
        tag: notification.tag.clone(),
        action_id: None,
    });
    cx.run_until_parked();
    assert_eq!(windows(cx), 1, "a new main window");
    assert!(!hidden(cx));
    assert!(!quit_requested(cx));
    let shell = cx
        .cx
        .update(|cx| AppState::global(cx).shell())
        .expect("the new window's shell");
    assert_ne!(
        shell.entity_id(),
        app.shell.entity_id(),
        "not the old shell"
    );
    assert_eq!(
        shell.read_with(&cx.cx, |shell, _| shell.screen()),
        Screen::Inbox
    );
    let screen = shell
        .read_with(&cx.cx, |shell, _| shell.screen_view(Screen::Inbox))
        .expect("the Inbox was opened")
        .downcast::<InboxScreen>()
        .unwrap();
    assert_eq!(
        screen.read_with(&cx.cx, |screen, _| screen.cursor().cloned()),
        Some(key("53"))
    );
    let visible = cx
        .cx
        .update(|cx| AppState::global(cx).github.activity.read(cx).visible());
    assert!(visible, "the scopes poll again");
    assert!(
        controller.read_with(&cx.cx, |controller, _| controller.auto_fetch_scheduled()),
        "background fetching is back"
    );

    // Closing that window hides again; it still does not quit.
    let window = cx
        .cx
        .update(|cx| AppState::global(cx).main_window())
        .unwrap();
    cx.cx
        .update(|cx| window.update(cx, |_, window, _| window.remove_window()))
        .unwrap();
    cx.run_until_parked();
    assert!(hidden(cx));
    assert!(!quit_requested(cx));

    // Turning keep running off while nothing is open quits: nothing would show that
    // Lycoris is still there.
    set(cx, |settings| settings.background.keep_running = false);
    assert!(quit_requested(cx));
}

#[gpui::test]
fn a_second_launch_opens_a_window_again_and_a_background_launch_does_not(cx: &mut TestAppContext) {
    let (_app, cx) = TestApp::new(cx);
    set(cx, |settings| settings.background.keep_running = true);

    // With a window open, a second launch only brings it forward.
    let raise = Raise::new(&[], None);
    cx.cx.update(|cx| raise_main_window(&raise, cx));
    cx.run_until_parked();
    assert_eq!(windows(cx), 1);

    close_window(cx);
    assert_eq!(windows(cx), 0);
    assert!(hidden(cx));

    // The autostart entry's launch, while Lycoris already runs: nothing opens.
    let from_login = Raise::new(&[OsString::from(background::BACKGROUND_FLAG)], None);
    cx.cx.update(|cx| raise_main_window(&from_login, cx));
    cx.run_until_parked();
    assert_eq!(windows(cx), 0, "a --background launch opens nothing");
    assert!(hidden(cx));

    // Starting Lycoris again opens a new main window.
    cx.cx.update(|cx| raise_main_window(&raise, cx));
    cx.run_until_parked();
    assert_eq!(windows(cx), 1, "the second launch opened a window");
    assert!(!hidden(cx));
    assert!(cx.cx.update(|cx| AppState::global(cx).shell()).is_some());
    assert!(!quit_requested(cx));
}

#[gpui::test]
fn the_background_flag_starts_without_a_window_only_while_keep_running_is_on(
    cx: &mut TestAppContext,
) {
    let dirs = Dirs::new();
    cx.update(|cx| init_app(Some(dirs.paths.clone()), cx));
    let flag = [OsString::from(background::BACKGROUND_FLAG)];

    // An ordinary launch opens its window.
    assert!(!cx.update(|cx| background::start_hidden(&[], cx)));
    // Keep running is off: the flag is ignored, so the window opens.
    assert!(!cx.update(|cx| background::start_hidden(&flag, cx)));
    assert!(!hidden(cx));

    set(cx, |settings| settings.background.keep_running = true);
    assert!(!cx.update(|cx| background::start_hidden(&[], cx)));
    assert!(cx.update(|cx| background::start_hidden(&flag, cx)));
    assert!(hidden(cx));
    assert_eq!(windows(cx), 0);
    let scheduled = cx.update(|cx| {
        SyncController::global(cx)
            .is_some_and(|controller| controller.read(cx).auto_fetch_scheduled())
    });
    assert!(!scheduled, "no fetch timer without a window");

    // Starting Lycoris again brings up the window.
    let raise = Raise::new(&[], None);
    cx.update(|cx| raise_main_window(&raise, cx));
    cx.run_until_parked();
    assert_eq!(windows(cx), 1);
    assert!(!hidden(cx));
}

#[gpui::test]
fn start_at_login_writes_the_autostart_entry_exactly_and_either_switch_removes_it(
    cx: &mut TestAppContext,
) {
    let (app, cx) = TestApp::new(cx);
    let file = autostart_file(&app.dirs.paths);
    assert!(file.starts_with(app.dirs.paths.config.parent().unwrap()));
    assert!(file.ends_with("autostart/dev.lycoris.Lycoris.desktop"));
    assert!(!file.exists(), "nothing is written by default");

    // Start at login alone does nothing: it needs keep running.
    set(cx, |settings| settings.background.start_at_login = true);
    assert!(!file.exists());

    set(cx, |settings| settings.background.keep_running = true);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), AUTOSTART_ENTRY);
    assert!(
        AUTOSTART_ENTRY.contains("\nExec=lycoris --background\n"),
        "{AUTOSTART_ENTRY}"
    );
    let saved = load_settings(&app.dirs.paths).0.background;
    assert!(saved.keep_running && saved.start_at_login);

    set(cx, |settings| settings.background.start_at_login = false);
    assert!(!file.exists(), "turning it off removes the entry");

    set(cx, |settings| settings.background.start_at_login = true);
    assert!(file.exists());
    set(cx, |settings| settings.background.keep_running = false);
    assert!(!file.exists(), "so does turning keep running off");
}

#[gpui::test]
fn settings_written_while_lycoris_was_not_running_decide_the_entry_at_start(
    cx_a: &mut TestAppContext,
    cx_b: &mut TestAppContext,
) {
    let dirs = Dirs::new();
    let file = autostart_file(&dirs.paths);
    dirs.write_settings("[background]\nkeep_running = true\nstart_at_login = true\n");
    cx_a.update(|cx| init_app(Some(dirs.paths.clone()), cx));
    cx_a.run_until_parked();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), AUTOSTART_ENTRY);

    dirs.write_settings("[background]\nkeep_running = true\n");
    cx_b.update(|cx| init_app(Some(dirs.paths.clone()), cx));
    cx_b.run_until_parked();
    assert!(!file.exists(), "a stale entry is removed at start");
}

/// Clicks the toggle at the right end of settings row `id`.
fn toggle(id: &str, cx: &mut VisualTestContext) {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let selector: &'static str = Box::leak(format!("settings-row-{id}").into_boxed_str());
    let row = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} is drawn"));
    cx.simulate_click(
        gpui::point(row.right() - gpui::px(12.), row.center().y),
        gpui::Modifiers::none(),
    );
    cx.run_until_parked();
}

#[gpui::test]
fn the_notifications_page_has_both_rows_with_their_notes_and_login_waits_for_keep_running(
    cx: &mut TestAppContext,
) {
    const KEEP_RUNNING: &str = "Inbox notifications keep arriving. While the window is closed \
        Lycoris only checks the inbox, about once a minute. Quit from the app menu or with \
        Ctrl+Q.";
    const START_AT_LOGIN: &str =
        "Adds Lycoris to your desktop's autostart list. Turning this off removes it.";

    let (app, cx) = TestApp::new(cx);
    let file = autostart_file(&app.dirs.paths);
    let screen = open_settings(&app, cx);
    show_page(&screen, Page::Notifications, cx);
    let rows = screen.update(cx, |screen, cx| screen.visible_rows(cx));
    assert_eq!(
        rows[rows.len() - 2..],
        ["background-keep-running", "background-start-at-login"],
        "{rows:?}"
    );

    // The search matches a row on its whole note, so finding it proves the copy.
    let found = |text: &str, cx: &mut VisualTestContext| {
        screen.update_in(
            cx,
            lycoris_app::settings_screen::SettingsScreen::start_search,
        );
        let field = screen.read_with(cx, |screen, _| screen.search_field().clone());
        field.update(cx, |field, cx| field.set_text(text, cx));
        cx.run_until_parked();
        let rows = screen.update(cx, |screen, cx| screen.visible_rows(cx));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        rows
    };
    assert_eq!(found(KEEP_RUNNING, cx), ["background-keep-running"]);
    assert_eq!(
        found("Keep running after the window closes", cx),
        ["background-keep-running"]
    );
    assert_eq!(
        found("Start in the background at login", cx),
        ["background-start-at-login"]
    );
    assert_eq!(
        found(START_AT_LOGIN, cx),
        Vec::<&str>::new(),
        "while it is disabled the row says what it waits for"
    );
    assert_eq!(
        found("Turn on keep running first", cx),
        ["background-start-at-login"]
    );

    // Disabled until keep running is on: a click changes nothing.
    show_page(&screen, Page::Notifications, cx);
    toggle("background-start-at-login", cx);
    let saved = load_settings(&app.dirs.paths).0.background;
    assert!(!saved.start_at_login && !saved.keep_running);
    assert!(!file.exists());

    toggle("background-keep-running", cx);
    assert!(load_settings(&app.dirs.paths).0.background.keep_running);
    assert!(!file.exists(), "keep running alone writes no entry");
    assert_eq!(found(START_AT_LOGIN, cx), ["background-start-at-login"]);

    show_page(&screen, Page::Notifications, cx);
    toggle("background-start-at-login", cx);
    assert!(load_settings(&app.dirs.paths).0.background.start_at_login);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), AUTOSTART_ENTRY);

    toggle("background-start-at-login", cx);
    assert!(!load_settings(&app.dirs.paths).0.background.start_at_login);
    assert!(!file.exists());
}

/// The navigation history kept a watch on every shell ever built, so each window reopened
/// from background mode added one that was never let go.
#[gpui::test]
fn reopening_the_window_from_the_background_keeps_no_watch_on_the_old_ones(
    cx: &mut TestAppContext,
) {
    let (app, cx) = TestApp::new(cx);
    // The test's own handle would keep the first shell alive; the app holds none.
    let TestApp {
        dirs: _dirs,
        repo: _repo,
        shell,
    } = app;
    drop(shell);
    set(cx, |settings| settings.background.keep_running = true);
    let watched =
        |cx: &mut VisualTestContext| cx.cx.update(|cx| lycoris_app::navigation_watched_len(cx));
    let first = watched(cx);
    assert!(first >= 1, "the shell is watched");

    let raise = Raise::new(&[], None);
    for _ in 0..4 {
        let window = cx
            .cx
            .update(|cx| AppState::global(cx).main_window())
            .unwrap();
        cx.cx
            .update(|cx| window.update(cx, |_, window, _| window.remove_window()))
            .unwrap();
        cx.run_until_parked();
        cx.cx.update(|cx| raise_main_window(&raise, cx));
        cx.run_until_parked();
        // Showing another screen reads the place again, after the old shell was released.
        cx.cx
            .update(|cx| lycoris_app::navigate(Screen::Settings, cx));
        cx.run_until_parked();
    }
    assert_eq!(windows(cx), 1);
    assert_eq!(
        watched(cx),
        first,
        "only the open window's shell is watched, however often it was reopened"
    );
}

/// A window opened anew while a task runs says so in its status bar at once: nothing changes
/// then that would have it drawn later.
#[gpui::test]
fn a_window_opened_anew_shows_the_task_that_still_runs(cx: &mut TestAppContext) {
    let (_app, cx) = TestApp::new(cx);
    set(cx, |settings| settings.background.keep_running = true);
    let tasks = app_state(cx, |state, _| state.tasks.clone());
    tasks.update(cx, |tasks, cx| {
        tasks.start_external("Watch".into(), JobKind::Local, None, cx)
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("task-indicator").is_some());

    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
    cx.cx
        .update(|cx| raise_main_window(&Raise::new(&[], None), cx));
    cx.run_until_parked();
    let window = cx
        .cx
        .update(|cx| AppState::global(cx).main_window())
        .expect("the window is back");
    let anew = &mut VisualTestContext::from_window(window, &cx.cx);
    anew.run_until_parked();
    assert!(anew.debug_bounds("task-indicator").is_some());
}

/// A task that quitting must not cut off, running until the test ends it.
fn holding_task(cx: &mut VisualTestContext) -> TaskId {
    let tasks = app_state(cx, |state, _| state.tasks.clone());
    let id = tasks.update(cx, |tasks, cx| {
        let id = tasks.start_external("Pushing main".into(), JobKind::Network, None, cx);
        tasks.hold_quit(id);
        id
    });
    cx.run_until_parked();
    id
}

fn finish(task: TaskId, state: TaskState, cx: &mut VisualTestContext) {
    let tasks = app_state(cx, |state, _| state.tasks.clone());
    tasks.update(cx, |tasks, cx| tasks.finish_external(task, state, None, cx));
    pass_a_second(cx);
}

fn pass_a_second(cx: &mut VisualTestContext) {
    for _ in 0..20 {
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(50));
        cx.run_until_parked();
    }
}

/// Ctrl+Q in the middle of a push or a rebase cut it off without a word.
#[gpui::test]
fn quitting_waits_for_work_that_still_runs_and_says_so(cx: &mut TestAppContext) {
    let (_app, cx) = TestApp::new(cx);
    let task = holding_task(cx);
    cx.simulate_keystrokes("ctrl-q");
    cx.run_until_parked();
    assert!(!quit_requested(cx));
    assert!(cx.debug_bounds("quit-now").is_none(), "most work ends soon");
    pass_a_second(cx);
    assert!(cx.debug_bounds("quit-now").is_some(), "this one does not");
    assert!(!quit_requested(cx));
    finish(task, TaskState::Succeeded, cx);
    assert!(quit_requested(cx));
}

#[gpui::test]
fn escape_or_a_failure_calls_the_quit_off_and_quit_now_does_not_wait(cx: &mut TestAppContext) {
    let (_app, cx) = TestApp::new(cx);
    let task = holding_task(cx);
    cx.simulate_keystrokes("ctrl-q");
    pass_a_second(cx);
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(cx.debug_bounds("quit-now").is_none());
    finish(task, TaskState::Succeeded, cx);
    assert!(!quit_requested(cx), "the user stayed");

    let task = holding_task(cx);
    cx.simulate_keystrokes("ctrl-q");
    pass_a_second(cx);
    let failed = TaskState::Failed {
        message: "The push was refused".into(),
        output: None,
    };
    finish(task, failed, cx);
    assert!(!quit_requested(cx), "what went wrong is still to be read");
    assert!(cx.debug_bounds("quit-now").is_none());

    holding_task(cx);
    cx.simulate_keystrokes("ctrl-q");
    pass_a_second(cx);
    let now = cx.debug_bounds("quit-now").expect("it can still be forced");
    cx.simulate_click(now.center(), gpui::Modifiers::none());
    assert!(quit_requested(cx));
}

/// Closing the last window is quitting too; work that may stop at any time, such as a
/// download, holds neither up.
#[gpui::test]
fn the_last_window_stays_while_work_runs(cx: &mut TestAppContext) {
    let (_app, cx) = TestApp::new(cx);
    let tasks = app_state(cx, |state, _| state.tasks.clone());
    tasks.update(cx, |tasks, cx| {
        tasks.start_external("Downloading".into(), JobKind::Network, None, cx)
    });
    let task = holding_task(cx);
    assert!(!cx.simulate_close(), "a push runs");
    assert!(!quit_requested(cx));
    finish(task, TaskState::Succeeded, cx);
    assert!(quit_requested(cx));
    assert!(cx.simulate_close(), "nothing holds it now");
}

/// A job of a repository's write queue holds the quit from the moment it is asked for.
#[gpui::test]
fn a_write_asked_for_just_before_quitting_is_done(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit first", cx);
    let model = active_model(cx).unwrap();
    cx.update(|window, cx| {
        let job = Job::local("Creating branch topic", |job| {
            job.repository().create_branch("topic", None)
        });
        model
            .update(cx, |model, cx| model.enqueue(job, cx))
            .detach();
        window.dispatch_action(Box::new(lycoris_app::Quit), cx);
    });
    cx.update(|_, cx| assert!(!background::quit_requested(cx)));
    pass_a_second(cx);
    assert_eq!(app.repo().rev_parse("topic"), app.repo().rev_parse("HEAD"));
    assert!(quit_requested(cx));
}
