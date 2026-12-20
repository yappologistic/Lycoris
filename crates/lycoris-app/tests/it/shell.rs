//! Navigation, the sidebar, the status bar and the dialog layer: the first-run screen is shown
//! and focused; the sidebar collapses to the rail by key, by the status bar's button and by
//! window width, and shows the repository's screens and counts only while one is active; the
//! status bar shows only the current screen's summary; closing a dialog gives the focus back;
//! F10 opens the application menu under the palette trigger and F11 toggles full screen; and
//! the keyboard keeps working after a click on a button that then disappears (the pull
//! question, the gate's Locate, banner and toast buttons) or when the focused element goes.

use gpui::{
    Entity, Focusable as _, Modifiers, SharedString, TestAppContext, VisualTestContext, px, size,
};
use lycoris_app::{Screen, Shell, SidebarBadge, SidebarMode};
use lycoris_state::RepoState;
use lycoris_testkit::TestRepo;

use crate::operations::{banners, dialog, last_toast};
use crate::support::{TestApp, active_model, open_shell};

#[gpui::test]
fn first_run_is_shown_and_focused(cx: &mut TestAppContext) {
    let (shell, cx) = open_shell(None, cx);
    assert_eq!(
        shell.read_with(cx, |shell, _| shell.screen()),
        Screen::FirstRun
    );
    // Focus sits in the screen, inside the shell's `Workspace` context, so window-wide
    // bindings fire from the start.
    let (focused, shell_root) =
        cx.update(|window, cx| (window.focused(cx), shell.read(cx).focus_handle(cx)));
    let focused = focused.expect("something has focus");
    assert_ne!(
        focused, shell_root,
        "the screen, not the shell root, has focus"
    );
    assert!(cx.update(|window, cx| shell_root.contains_focused(window, cx)));
}

#[gpui::test]
fn ctrl_backslash_toggles_the_rail(cx: &mut TestAppContext) {
    let (shell, cx) = open_shell(None, cx);
    let width = |cx: &mut VisualTestContext| cx.debug_bounds("sidebar").unwrap().size.width;
    assert_eq!(width(cx), px(224.));

    cx.simulate_keystrokes("ctrl-\\");
    assert_eq!(
        shell.read_with(cx, |shell, _| shell.sidebar_mode()),
        SidebarMode::Rail
    );
    assert_eq!(width(cx), px(48.));
    // The sheet takes the space the sidebar gave up.
    assert_eq!(cx.debug_bounds("sheet").unwrap().origin.x, px(48.));

    cx.simulate_keystrokes("ctrl-\\");
    assert_eq!(width(cx), px(224.));
}

#[gpui::test]
fn the_status_bar_button_toggles_the_rail(cx: &mut TestAppContext) {
    let (shell, cx) = open_shell(None, cx);
    let width = |cx: &mut VisualTestContext| cx.debug_bounds("sidebar").unwrap().size.width;
    let click_toggle = |cx: &mut VisualTestContext| {
        let toggle = cx
            .debug_bounds("sidebar-toggle")
            .expect("the status bar shows the sidebar toggle");
        cx.simulate_click(toggle.center(), Modifiers::none());
        cx.run_until_parked();
    };
    let bar = cx.debug_bounds("status-bar").unwrap();
    let toggle = cx.debug_bounds("sidebar-toggle").unwrap();
    assert!(
        bar.contains(&toggle.center()) && toggle.left() - bar.left() < px(24.),
        "at the left end of the status bar"
    );

    click_toggle(cx);
    assert_eq!(
        shell.read_with(cx, |shell, _| shell.sidebar_mode()),
        SidebarMode::Rail
    );
    assert_eq!(width(cx), px(48.));
    click_toggle(cx);
    assert_eq!(width(cx), px(224.));
}

#[gpui::test]
fn narrow_windows_get_the_rail(cx: &mut TestAppContext) {
    let (shell, cx) = open_shell(None, cx);
    let mode = |cx: &mut VisualTestContext| shell.read_with(cx, |s, _| s.sidebar_mode());
    cx.simulate_resize(size(px(1000.), px(700.)));
    assert_eq!(mode(cx), SidebarMode::Rail);
    cx.simulate_resize(size(px(1200.), px(700.)));
    assert_eq!(mode(cx), SidebarMode::Expanded);
}

/// Draws the window again so the debug bounds describe the current state.
fn redraw(cx: &mut VisualTestContext) {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

/// Whether the element with `selector` is drawn inside the status bar.
fn in_status_bar(cx: &mut VisualTestContext, selector: &'static str) -> bool {
    let bar = cx.debug_bounds("status-bar");
    assert!(bar.is_some(), "the status bar is drawn");
    bar.zip(cx.debug_bounds(selector))
        .is_some_and(|(bar, bounds)| bounds.size.width > px(0.) && bar.contains(&bounds.center()))
}

fn navigate(app: &TestApp, screen: Screen, cx: &mut VisualTestContext) {
    app.shell
        .update_in(cx, |shell, window, cx| shell.navigate(screen, window, cx));
    redraw(cx);
}

#[gpui::test]
fn the_status_bar_shows_only_the_current_screens_summary(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit first\nwrite b.txt new", cx);
    redraw(cx);
    assert_eq!(
        app.shell.read_with(cx, |shell, _| shell.screen()),
        Screen::Changes
    );
    assert!(in_status_bar(cx, "changes-summary"));
    assert!(!in_status_bar(cx, "history-summary"));
    assert!(!in_status_bar(cx, "first-run-status"));

    // Switching back and forth inside one update leaves no screen's text behind and lets no
    // screen wipe another's: the shell shows the status of the screen it ends on.
    app.shell.update_in(cx, |shell, window, cx| {
        shell.navigate(Screen::History, window, cx);
        shell.navigate(Screen::Changes, window, cx);
        shell.navigate(Screen::History, window, cx);
    });
    redraw(cx);
    assert!(in_status_bar(cx, "history-summary"));
    assert!(!in_status_bar(cx, "changes-summary"));

    navigate(&app, Screen::Settings, cx);
    assert!(
        !in_status_bar(cx, "history-summary"),
        "Settings has no summary"
    );
    assert!(!in_status_bar(cx, "changes-summary"));

    navigate(&app, Screen::Changes, cx);
    assert!(in_status_bar(cx, "changes-summary"));
    assert!(!in_status_bar(cx, "history-summary"));
}

#[gpui::test]
fn the_first_run_screen_shows_the_first_run_status(cx: &mut TestAppContext) {
    let (_app, cx) = TestApp::new(cx);
    redraw(cx);
    assert!(in_status_bar(cx, "first-run-status"));
}

#[gpui::test]
fn repository_screens_exist_only_while_a_repository_is_active(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::new(cx);
    redraw(cx);
    assert!(
        cx.debug_bounds("sidebar-group-Repository").is_none(),
        "no Repository group without a repository (as on first run)"
    );
    navigate(&app, Screen::History, cx);
    assert_eq!(
        app.shell.read_with(cx, |shell, _| shell.screen()),
        Screen::FirstRun,
        "a repository screen has nothing to show without a repository"
    );
    navigate(&app, Screen::Settings, cx);
    assert_eq!(
        app.shell.read_with(cx, |shell, _| shell.screen()),
        Screen::Settings
    );
}

#[gpui::test]
fn an_active_repository_shows_its_screens_in_the_sidebar(cx: &mut TestAppContext) {
    let (_app, cx) = TestApp::with_repo("write a.txt one\ncommit first", cx);
    redraw(cx);
    assert!(cx.debug_bounds("sidebar-group-Repository").is_some());
}

/// A window too short for every sidebar row keeps the footer (Settings) whole between the
/// title bar and the status bar, in the rail and in the full sidebar: the screens' rows give
/// way (they scroll), never the footer. Seen at the minimum window size at the comfortable
/// density once Code and Releases joined the sidebar: the account row ran into the status bar.
#[gpui::test]
fn a_short_window_keeps_the_sidebar_footer_above_the_status_bar(cx: &mut TestAppContext) {
    let (_app, cx) = TestApp::with_repo("write a.txt one\ncommit first", cx);
    for (width, mode) in [(800., SidebarMode::Rail), (1280., SidebarMode::Expanded)] {
        for height in [700., 240.] {
            cx.simulate_resize(size(px(width), px(height)));
            redraw(cx);
            let bar = cx.debug_bounds("status-bar").unwrap();
            let settings = cx.debug_bounds("nav-Settings").unwrap();
            let inbox = cx.debug_bounds("nav-Inbox").unwrap();
            assert!(
                settings.bottom() <= bar.top(),
                "{mode:?} at {height} px: Settings ({settings:?}) ends above the status bar \
                 ({bar:?})"
            );
            assert!(
                inbox.bottom() <= settings.top(),
                "{mode:?} at {height} px: the first row ({inbox:?}) stays above Settings \
                 ({settings:?})"
            );
        }
    }
}

/// In a window too short for the sidebar's rows, the keyboard cursor never lands
/// on a row scrolled out of view: each move scrolls the rows just enough to show it, down to
/// the last row above the footer and back up to the first.
#[gpui::test]
fn the_sidebar_cursor_scrolls_its_row_into_view_in_a_short_window(cx: &mut TestAppContext) {
    let (_app, cx) = TestApp::with_repo("write a.txt one\ncommit first", cx);
    cx.simulate_resize(size(px(1280.), px(240.)));
    redraw(cx);
    // Into the sidebar: the cursor starts on the current screen's row.
    cx.simulate_keystrokes("shift-f6");
    let rows = cx.debug_bounds("sidebar-screens").unwrap();
    let in_view = |cx: &mut VisualTestContext, step: &str| {
        let cursor = cx.debug_bounds("sidebar-cursor").unwrap();
        assert!(
            cursor.top() >= rows.top() - px(0.5) && cursor.bottom() <= rows.bottom() + px(0.5),
            "{step}: the cursor ({cursor:?}) is inside the sidebar's rows ({rows:?})"
        );
    };
    let mut steps = 0;
    for _ in 0..12 {
        cx.simulate_keystrokes("down");
        redraw(cx);
        let Some(settings) = cx.debug_bounds("nav-Settings") else {
            break;
        };
        let cursor = cx.debug_bounds("sidebar-cursor").unwrap();
        if settings.contains(&cursor.center()) {
            // The footer's row: below the scrolled rows by design.
            break;
        }
        in_view(cx, "down");
        steps += 1;
    }
    // More rows than the 240 px window shows above the footer.
    assert!(steps >= 4, "the cursor went down {steps} rows");
    cx.simulate_keystrokes("home");
    redraw(cx);
    in_view(cx, "home");
}

#[gpui::test]
fn the_changes_count_follows_the_repository_status(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write a.txt one\ncommit first\nwrite b.txt new\nwrite a.txt two",
        cx,
    );
    let badge = |cx: &mut VisualTestContext| cx.update(|_, cx| Screen::Changes.sidebar_badge(cx));
    assert_eq!(
        badge(cx),
        Some(SidebarBadge {
            count: 2,
            alert: false
        })
    );
    assert_eq!(cx.update(|_, cx| Screen::History.sidebar_badge(cx)), None);

    app.repo().write("c.txt", "three");
    let model = active_model(cx).unwrap();
    model.update(cx, |model, cx| {
        model.refresh(lycoris_state::RefreshScope::STATUS, cx);
    });
    cx.run_until_parked();
    assert_eq!(badge(cx).map(|badge| badge.count), Some(3));
}

/// Stashes shows its count, without the alert colour, and follows a stash made outside the
/// app at the next stash refresh: a stash made on a branch switch was easy to forget.
#[gpui::test]
fn the_stashes_count_follows_the_stash_list(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write a.txt one\ncommit first\nwrite a.txt two\ngit stash",
        cx,
    );
    let shown = |cx: &mut VisualTestContext| {
        app.shell
            .read_with(cx, |shell, _| shell.shown_badge(Screen::Stashes))
    };
    assert_eq!(
        shown(cx),
        Some(SidebarBadge {
            count: 1,
            alert: false
        })
    );

    app.repo().write("a.txt", "three");
    app.repo().git(&["stash"]);
    let model = active_model(cx).unwrap();
    model.update(cx, |model, cx| {
        model.refresh(lycoris_state::RefreshScope::STASHES, cx);
    });
    cx.run_until_parked();
    assert_eq!(shown(cx).map(|badge| badge.count), Some(2));
}

#[gpui::test]
fn conflicts_mark_the_changes_count(cx: &mut TestAppContext) {
    let (_app, cx) = TestApp::with_repo(
        "write a.txt base\ncommit first\nbranch feature\nswitch feature\nwrite a.txt feature\n\
         commit feature work\nswitch main\nwrite a.txt main\ncommit main work\n\
         git! merge feature",
        cx,
    );
    let badge = cx.update(|_, cx| Screen::Changes.sidebar_badge(cx));
    assert_eq!(
        badge,
        Some(SidebarBadge {
            count: 1,
            alert: true
        })
    );
}

/// Every dialog a Workspace key opens gives the focus back when it closes, also the ones
/// that focus their first field while they are built: Escape closes it, and the next key
/// reaches the screen again (here Ctrl+K, the palette).
#[gpui::test]
fn closing_a_dialog_gives_the_focus_back_to_the_screen(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit first\nbranch topic", cx);
    let screen_focus = cx
        .update(|window, cx| window.focused(cx))
        .expect("the Changes screen has focus");
    // New branch, rename branch, rebase onto, merge into current, create and clone a
    // repository.
    for key in [
        "ctrl-shift-n",
        "ctrl-shift-r",
        "ctrl-shift-e",
        "ctrl-shift-m",
        "ctrl-n",
        "ctrl-shift-o",
    ] {
        cx.simulate_keystrokes(key);
        cx.run_until_parked();
        let open = app.shell.read_with(cx, |shell, _| shell.dialog().is_some());
        assert!(open, "{key} opens a dialog");

        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        let open = app.shell.read_with(cx, |shell, _| shell.dialog().is_some());
        assert!(!open, "Escape closes the dialog {key} opened");
        let focused = cx.update(|window, cx| window.focused(cx));
        assert_eq!(
            focused.as_ref(),
            Some(&screen_focus),
            "closing the dialog {key} opened gives the focus back"
        );

        cx.simulate_keystrokes("ctrl-k");
        let palette = app
            .shell
            .read_with(cx, |shell, _| shell.palette().is_some());
        assert!(
            palette,
            "after the dialog {key} opened, keys reach the screen"
        );
        cx.simulate_keystrokes("escape");
    }
}

/// Whether the application menu is open.
fn app_menu_open(shell: &Entity<Shell>, cx: &mut VisualTestContext) -> bool {
    shell.read_with(cx, |shell, _| shell.app_menu().is_some())
}

#[gpui::test]
fn f10_opens_the_application_menu_under_the_palette_trigger(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::new(cx);
    cx.simulate_keystrokes("f10");
    assert!(app_menu_open(&app.shell, cx));
    let trigger = cx
        .debug_bounds("palette-trigger")
        .expect("the trigger is drawn");
    let menu = cx.debug_bounds("app-menu").expect("the menu is drawn");
    assert!(
        menu.origin.y >= trigger.bottom(),
        "{menu:?} under {trigger:?}"
    );
    assert!(
        menu.origin.x >= trigger.origin.x && menu.origin.x <= trigger.right(),
        "{menu:?} under {trigger:?}"
    );
    // Opened from the keyboard, the first entry is highlighted; Down walks the rest.
    let mut labels: Vec<SharedString> = Vec::new();
    for step in 0..7 {
        if step > 0 {
            cx.simulate_keystrokes("down");
        }
        let label = app.shell.read_with(cx, |shell, cx| {
            shell
                .app_menu()
                .and_then(|menu| menu.read(cx).highlighted_label())
        });
        labels.extend(label);
    }
    assert_eq!(
        labels,
        [
            "Add local repository…",
            "Clone repository…",
            "New repository…",
            "Settings",
            "Keyboard shortcuts",
            "Show logs",
            "Quit",
        ]
    );

    // Down then Enter on a fresh menu runs the second entry: the clone dialog.
    cx.simulate_keystrokes("escape f10 down enter");
    cx.run_until_parked();
    assert!(!app_menu_open(&app.shell, cx));
    assert!(dialog::<lycoris_app::repositories::CloneDialog>(&app, cx).is_some());
}

#[gpui::test]
fn f10_twice_closes_the_menu(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::new(cx);
    cx.simulate_keystrokes("f10");
    assert!(app_menu_open(&app.shell, cx));
    cx.simulate_keystrokes("escape");
    assert!(!app_menu_open(&app.shell, cx));
}

#[gpui::test]
fn f11_toggles_full_screen(cx: &mut TestAppContext) {
    let (_app, cx) = TestApp::new(cx);
    assert!(!cx.update(|window, _| window.is_fullscreen()));
    cx.simulate_keystrokes("f11");
    assert!(cx.update(|window, _| window.is_fullscreen()));
    cx.simulate_keystrokes("f11");
    assert!(!cx.update(|window, _| window.is_fullscreen()));
}

// ---------------------------------------------------------------------------------------------
// The keyboard survives clicks on buttons that disappear.

/// Clicks the middle of the element drawn with debug selector `selector` (a button's id).
fn click(selector: &str, cx: &mut VisualTestContext) {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let selector: &'static str = Box::leak(selector.to_owned().into_boxed_str());
    let bounds = cx.debug_bounds(selector);
    assert!(bounds.is_some(), "`{selector}` is drawn");
    if let Some(bounds) = bounds {
        cx.simulate_click(bounds.center(), Modifiers::none());
        cx.run_until_parked();
    }
}

/// Ctrl+2 shows History and Ctrl+1 Changes again: window-wide shortcuts still fire.
fn assert_shortcuts_work(app: &TestApp, cx: &mut VisualTestContext) {
    let screen = |cx: &mut VisualTestContext| app.shell.read_with(cx, |shell, _| shell.screen());
    cx.simulate_keystrokes("ctrl-2");
    assert_eq!(screen(cx), Screen::History, "Ctrl+2 still works");
    cx.simulate_keystrokes("ctrl-1");
    assert_eq!(screen(cx), Screen::Changes, "Ctrl+1 still works");
}

/// An app on a clone whose `main` and the remote's diverged, with the pull question asked.
fn asking_how_to_pull(cx: &mut TestAppContext) -> (TestRepo, TestApp, &mut VisualTestContext) {
    let origin = TestRepo::new_bare();
    let seed = TestRepo::clone_of(&origin);
    seed.run("write a.txt one\ncommit first\ngit push -q origin HEAD");
    let (app, cx) = TestApp::with(TestRepo::clone_of(&origin), cx);
    app.repo().run("write mine.txt mine\ncommit mine");
    seed.run("write theirs.txt theirs\ncommit theirs\ngit push -q origin HEAD");
    cx.simulate_keystrokes("ctrl-shift-down");
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("sync-ask-rebase").is_some(),
        "a diverged pull asks first"
    );
    (origin, app, cx)
}

#[gpui::test]
fn keys_work_after_answering_the_pull_question_with_rebase(cx: &mut TestAppContext) {
    let (origin, app, cx) = asking_how_to_pull(cx);
    click("sync-ask-rebase", cx);
    assert_eq!(app.repo().rev_parse("HEAD~1"), origin.rev_parse("main"));
    assert_shortcuts_work(&app, cx);
}

#[gpui::test]
fn keys_work_after_answering_the_pull_question_with_merge(cx: &mut TestAppContext) {
    let (origin, app, cx) = asking_how_to_pull(cx);
    click("sync-ask-merge", cx);
    assert_eq!(app.repo().rev_parse("HEAD^2"), origin.rev_parse("main"));
    assert_shortcuts_work(&app, cx);
}

#[gpui::test]
fn keys_work_after_cancelling_the_pull_question(cx: &mut TestAppContext) {
    let (_origin, app, cx) = asking_how_to_pull(cx);
    click("sync-ask-cancel", cx);
    assert!(
        cx.debug_bounds("sync-ask-cancel").is_none(),
        "the question closed"
    );
    assert_shortcuts_work(&app, cx);
}

#[gpui::test]
fn keys_work_after_locating_a_moved_repository(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit first", cx);
    let moved = app.dirs.home().join("moved");
    std::fs::rename(app.repo().path(), &moved).unwrap();
    cx.simulate_keystrokes("f5");
    cx.run_until_parked();
    let model = active_model(cx).unwrap();
    assert_eq!(
        model.read_with(cx, |model, _| model.state().clone()),
        RepoState::Missing
    );

    click("gate-locate", cx);
    let target = moved.clone();
    cx.simulate_path_prompt_response(move |_| Some(vec![target]));
    cx.run_until_parked();
    assert!(cx.debug_bounds("gate-locate").is_none(), "the gate is gone");
    assert_shortcuts_work(&app, cx);
    // Put the folder back so the fixture cleans up after itself.
    std::fs::rename(&moved, app.repo().path()).unwrap();
}

/// A merge of `feature` into `main` stopped on `a.txt`, started outside the app.
const MERGE_STOPPED: &str = "write a.txt base
commit first
branch feature
switch feature
write a.txt feature
commit feature work
switch main
write a.txt main
commit main work
git! merge --no-edit feature";

#[gpui::test]
fn keys_work_after_aborting_from_the_banner(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(MERGE_STOPPED, cx);
    click("banner-action:Abort merge", cx);
    assert_eq!(banners(cx), [], "the merge was aborted");
    assert_shortcuts_work(&app, cx);
}

#[gpui::test]
fn keys_work_after_continuing_from_the_banner(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(MERGE_STOPPED, cx);
    app.repo().write("a.txt", "merged\n");
    app.repo().git(&["add", "a.txt"]);
    cx.simulate_keystrokes("f5");
    cx.run_until_parked();
    click("banner-action:Continue merge", cx);
    assert_eq!(banners(cx), [], "the merge was committed");
    assert_shortcuts_work(&app, cx);
}

/// `feature`'s two commits both change `a.txt`, as `main` did: the rebase stopped at the first.
const REBASE_STOPPED: &str = "write a.txt base
commit first
branch feature
switch feature
write a.txt feature one
commit feature one
write a.txt feature two
commit feature two
switch main
write a.txt main
commit main work
switch feature
git! rebase main";

#[gpui::test]
fn keys_work_after_skipping_from_the_banner(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(REBASE_STOPPED, cx);
    // Skip shows once the stop's conflicts are resolved.
    app.repo().write("a.txt", "resolved\n");
    app.repo().git(&["add", "a.txt"]);
    cx.simulate_keystrokes("f5");
    cx.run_until_parked();
    let first = banners(cx).pop().map(|banner| banner.title);
    click("banner-action:Skip commit", cx);
    assert_ne!(
        banners(cx).pop().map(|banner| banner.title),
        first,
        "Skip moved on to the next commit"
    );
    assert_shortcuts_work(&app, cx);
}

#[gpui::test]
fn keys_work_after_undoing_from_a_toast(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit first\nwrite a.txt two", cx);
    cx.simulate_keystrokes("delete");
    cx.run_until_parked();
    assert_eq!(app.repo().read("a.txt"), b"one\n");
    let toast = last_toast(cx).expect("the discard offers undo");
    let undo: &'static str = Box::leak(format!("toast-{:?}-action", toast.id).into_boxed_str());
    click(undo, cx);
    assert_eq!(
        app.repo().read("a.txt"),
        b"two\n",
        "Undo brought the change back"
    );
    assert!(
        cx.debug_bounds(undo).is_none(),
        "the button went with its toast"
    );
    assert_shortcuts_work(&app, cx);
}

#[gpui::test]
fn the_screen_takes_focus_back_when_the_focused_element_is_gone(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit first\nwrite a.txt two", cx);
    // Focus an element that is no longer drawn, as when a click removed the focused one.
    cx.update(|window, cx| {
        let gone = cx.focus_handle();
        window.focus(&gone, cx);
    });
    cx.run_until_parked();
    let shell = app.shell.clone();
    assert!(
        cx.update(|window, cx| shell.read(cx).focus_handle(cx).contains_focused(window, cx)),
        "focus is back inside the shell"
    );
    assert_shortcuts_work(&app, cx);
}

#[gpui::test]
fn an_open_dialog_takes_focus_back_when_the_focused_element_is_gone(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::new(cx);
    cx.simulate_keystrokes("ctrl-shift-o");
    cx.run_until_parked();
    assert!(dialog::<lycoris_app::repositories::CloneDialog>(&app, cx).is_some());
    cx.update(|window, cx| {
        let gone = cx.focus_handle();
        window.focus(&gone, cx);
    });
    cx.run_until_parked();
    // The dialog has focus again, so Esc reaches it rather than the window behind.
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(dialog::<lycoris_app::repositories::CloneDialog>(&app, cx).is_none());
}

#[gpui::test]
fn keys_keep_working_when_focus_lands_on_a_live_element_that_is_not_drawn(cx: &mut TestAppContext) {
    // A screen focused a handle its current page does not draw (the Issues list's,
    // behind the detail), a dialog took it as the place to give focus back to, and closing
    // the dialog left every shortcut dead. A live handle that is not drawn, focused directly
    // or given back by a dialog, must leave a key context and working shortcuts.
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit first\nwrite a.txt two", cx);
    let undrawn = cx.update(|window, cx| {
        let undrawn = cx.focus_handle();
        window.focus(&undrawn, cx);
        undrawn
    });
    cx.run_until_parked();
    assert!(
        !cx.update(|window, _| window.context_stack()).is_empty(),
        "a key context applies again"
    );
    assert_shortcuts_work(&app, cx);

    // The same through a dialog that remembers the undrawn handle as its origin.
    cx.update(|window, cx| window.focus(&undrawn, cx));
    cx.simulate_keystrokes("ctrl-shift-o");
    cx.run_until_parked();
    assert!(dialog::<lycoris_app::repositories::CloneDialog>(&app, cx).is_some());
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(dialog::<lycoris_app::repositories::CloneDialog>(&app, cx).is_none());
    assert_shortcuts_work(&app, cx);
    drop(undrawn);
}

/// A badge update redraws the window only when a sidebar count changed:
/// a poll that finds nothing new draws nothing. (A changed count is drawn by the refresh
/// that changed it, which redraws the window and records what the sidebar showed.)
#[gpui::test]
fn a_badge_update_that_changes_no_count_draws_nothing(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit c0\nwrite b.txt new", cx);
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let redraws = std::rc::Rc::new(std::cell::Cell::new(0));
    let counter = std::rc::Rc::clone(&redraws);
    let _watch =
        cx.update(|_, cx| cx.observe(&app.shell, move |_, _| counter.set(counter.get() + 1)));
    for _ in 0..3 {
        app.shell.update(cx, Shell::badges_changed);
        cx.run_until_parked();
    }
    assert_eq!(redraws.get(), 0, "no count changed");
}

/// Counts the frames the window draws: a status-bar slot view the shell draws in every frame.
struct FrameProbe(std::rc::Rc<std::cell::Cell<usize>>);

impl gpui::Render for FrameProbe {
    fn render(
        &mut self,
        _: &mut gpui::Window,
        _: &mut gpui::Context<'_, Self>,
    ) -> impl gpui::IntoElement {
        self.0.set(self.0.get() + 1);
        gpui::div()
    }
}

/// An idle poll of the sidebar's GitHub counts that changes no count draws no frame.
/// The shell draws badge counts it keeps, updated when a source says
/// a count changed, and never reads the sources' sync entities while drawing: a read there
/// would redraw the window at every poll's start and answer.
#[gpui::test]
fn an_idle_poll_that_changes_no_badge_draws_no_frame(cx: &mut TestAppContext) {
    use crate::actions::{run, runs_on_main};
    use lycoris_state::RUN_LIST_IDLE_POLL;

    let runs = [run(31, 5, "completed", Some("failure"))];
    // Two polls: one idle interval for the first count, one more for the poll under test.
    let mut exchanges = vec![crate::repositories::viewer()];
    exchanges.extend((0..2).map(|_| runs_on_main(&runs)));
    let (app, transport, cx) = crate::repositories::open_app(
        Some(crate::pull_request_list::widgets()),
        &exchanges,
        None,
        cx,
    );
    crate::repositories::sign_in(cx);
    cx.run_until_parked();
    // The badge shows its watch after one idle interval, and the first answer sets the count.
    cx.executor().advance_clock(RUN_LIST_IDLE_POLL);
    cx.run_until_parked();
    let badge = cx.update(|_, cx| Screen::Actions.sidebar_badge(cx));
    assert_eq!(
        badge.map(|badge| badge.count),
        Some(1),
        "{:?}",
        transport.requests()
    );

    let frames = std::rc::Rc::new(std::cell::Cell::new(0));
    let probe =
        cx.update(|_, cx| gpui::AppContext::new(cx, |_| FrameProbe(std::rc::Rc::clone(&frames))));
    app.shell.update(cx, |shell, cx| {
        shell.set_status_slot(
            lycoris_app::StatusSlot::BackgroundWork,
            Some(probe.into()),
            cx,
        );
    });
    cx.run_until_parked();
    frames.set(0);
    let asked = transport.requests().len();
    cx.executor().advance_clock(RUN_LIST_IDLE_POLL);
    cx.run_until_parked();
    assert!(
        transport.requests().len() > asked,
        "the runs were polled again: {:?}",
        transport.requests()
    );
    assert_eq!(frames.get(), 0, "the same failing run: no frame is drawn");
}
