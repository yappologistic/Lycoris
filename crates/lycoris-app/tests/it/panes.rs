//! Panes: F6 / Shift+F6 cycle focus through the sidebar and the current screen's panes,
//! Ctrl+9 / Ctrl+8 resize the focused pane, Shift+F10 and Menu reach the focused list's
//! context menu, and the pane focus ring shows only after keyboard navigation. Every key is
//! pressed, never dispatched.

use std::cell::RefCell;
use std::rc::Rc;

use gpui::{
    Context, Entity, FocusHandle, Focusable as _, InteractiveElement as _, IntoElement, Modifiers,
    ParentElement as _, Pixels, Render, Styled as _, TestAppContext, VisualTestContext, Window,
    div, point, px,
};
use lycoris_app::changes::Changes;
use lycoris_app::panes::{self, ContextMenu, Pane};
use lycoris_app::{Screen, Shell};

use crate::support::TestApp;

/// The Changes screen of the app's shell.
fn changes(shell: &Entity<Shell>, cx: &mut VisualTestContext) -> Entity<Changes> {
    shell.read_with(cx, |shell, _| {
        shell
            .screen_view(Screen::Changes)
            .and_then(|view| view.downcast::<Changes>().ok())
            .expect("Changes is built")
    })
}

/// The Changes screen's file list and diff focus handles.
fn handles(changes: &Entity<Changes>, cx: &mut VisualTestContext) -> (FocusHandle, FocusHandle) {
    cx.update(|_, cx| {
        let changes = changes.read(cx);
        (
            changes.focus_handle(cx),
            changes.diff_pane().read(cx).focus_handle(cx),
        )
    })
}

/// Which of the sidebar, `list` and `diff` holds focus.
fn focused(list: &FocusHandle, diff: &FocusHandle, cx: &mut VisualTestContext) -> &'static str {
    let (in_diff, in_list) = cx.update(|window, cx| {
        (
            diff.contains_focused(window, cx),
            list.contains_focused(window, cx),
        )
    });
    if in_diff {
        "diff"
    } else if in_list {
        "list"
    } else if cx.debug_bounds("sidebar-cursor").is_some() {
        "sidebar"
    } else {
        "elsewhere"
    }
}

/// Replaces the panes the Changes screen registers with `panes` (an empty list makes the
/// screen a single stop), so these tests do not depend on what Changes lists.
fn register(changes: &Entity<Changes>, panes: Vec<Pane>, cx: &mut VisualTestContext) {
    changes.update(cx, |_, cx| {
        panes::register(cx, move |_, _| panes.clone());
    });
}

/// A repository with one changed file, so the Changes screen shows a list and a diff.
fn app_with_a_change(cx: &mut TestAppContext) -> (TestApp, &mut VisualTestContext) {
    TestApp::with_repo("write a.txt one\ncommit first\nwrite a.txt two", cx)
}

#[gpui::test]
fn f6_visits_the_sidebar_and_the_screen_and_shift_f6_goes_back(cx: &mut TestAppContext) {
    let (app, cx) = app_with_a_change(cx);
    let changes = changes(&app.shell, cx);
    let (list, diff) = handles(&changes, cx);
    register(&changes, Vec::new(), cx);
    assert_eq!(
        focused(&list, &diff, cx),
        "list",
        "Changes opens with its list focused"
    );

    // Without registered panes, the screen is a single stop after the sidebar.
    cx.simulate_keystrokes("f6");
    assert_eq!(focused(&list, &diff, cx), "sidebar");
    cx.simulate_keystrokes("f6");
    assert_eq!(focused(&list, &diff, cx), "list");
    cx.simulate_keystrokes("shift-f6");
    assert_eq!(focused(&list, &diff, cx), "sidebar");
    cx.simulate_keystrokes("shift-f6");
    assert_eq!(focused(&list, &diff, cx), "list");
}

#[gpui::test]
fn registered_panes_are_visited_in_order(cx: &mut TestAppContext) {
    let (app, cx) = app_with_a_change(cx);
    let changes = changes(&app.shell, cx);
    let (list, diff) = handles(&changes, cx);
    register(
        &changes,
        vec![
            Pane::new("Files", list.clone()),
            Pane::new("Diff", diff.clone()),
        ],
        cx,
    );

    cx.simulate_keystrokes("f6");
    assert_eq!(
        focused(&list, &diff, cx),
        "diff",
        "from the list to the next pane"
    );
    cx.simulate_keystrokes("f6");
    assert_eq!(focused(&list, &diff, cx), "sidebar");
    cx.simulate_keystrokes("f6");
    assert_eq!(focused(&list, &diff, cx), "list");
    cx.simulate_keystrokes("shift-f6 shift-f6");
    assert_eq!(
        focused(&list, &diff, cx),
        "diff",
        "backwards through the sidebar"
    );
}

#[gpui::test]
fn the_sidebar_cursor_moves_with_arrows_and_enter_opens_its_screen(cx: &mut TestAppContext) {
    let (app, cx) = app_with_a_change(cx);
    // Back from the screen's first pane to the sidebar; the cursor starts on the current
    // screen's row.
    cx.simulate_keystrokes("shift-f6");
    let cursor = cx.debug_bounds("sidebar-cursor").unwrap();
    assert_eq!(cursor, cx.debug_bounds("nav-Changes").unwrap());

    cx.simulate_keystrokes("down");
    assert_eq!(
        cx.debug_bounds("sidebar-cursor").unwrap(),
        cx.debug_bounds("nav-History").unwrap()
    );
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(
        app.shell.read_with(cx, |shell, _| shell.screen()),
        Screen::History
    );
    assert!(
        cx.debug_bounds("sidebar-cursor").is_none(),
        "the cursor shows only while the sidebar has focus"
    );

    // Up from the first row wraps to the footer.
    cx.simulate_keystrokes("shift-f6 home up");
    assert_eq!(
        cx.debug_bounds("sidebar-cursor").unwrap(),
        cx.debug_bounds("nav-Settings").unwrap()
    );
}

#[gpui::test]
fn ctrl_9_and_ctrl_8_resize_the_focused_pane(cx: &mut TestAppContext) {
    let (app, cx) = app_with_a_change(cx);
    let changes = changes(&app.shell, cx);
    let (list, diff) = handles(&changes, cx);
    let resized: Rc<RefCell<Vec<Pixels>>> = Rc::default();
    let record = resized.clone();
    register(
        &changes,
        vec![
            Pane::new("Files", list.clone())
                .resizable(move |delta, _, _| record.borrow_mut().push(delta)),
            Pane::new("Diff", diff.clone()),
        ],
        cx,
    );

    cx.simulate_keystrokes("ctrl-9 ctrl-9 ctrl-8");
    assert_eq!(*resized.borrow(), [px(16.), px(16.), px(-16.)]);

    // The diff is not resizable, and nothing else is resized for it.
    cx.simulate_keystrokes("f6 ctrl-9");
    assert_eq!(focused(&list, &diff, cx), "diff");
    assert_eq!(resized.borrow().len(), 3);
}

#[gpui::test]
fn the_focus_ring_shows_after_f6_until_the_pointer_is_used(cx: &mut TestAppContext) {
    let (app, cx) = app_with_a_change(cx);
    let changes = changes(&app.shell, cx);
    let (list, diff) = handles(&changes, cx);
    register(&changes, Vec::new(), cx);
    let ring = |cx: &mut VisualTestContext| {
        cx.update(|window, cx| panes::ring(&list, window, cx).is_some())
    };
    assert!(!ring(cx), "no ring for the initial focus");

    cx.simulate_keystrokes("f6 f6");
    assert_eq!(focused(&list, &diff, cx), "list");
    assert!(ring(cx), "focus came from the keyboard");

    cx.simulate_click(point(px(700.), px(450.)), Modifiers::none());
    assert!(!ring(cx), "a pointer press hides it");
}

/// A list with a context menu: counts the [`ContextMenu`] actions it receives. It sits in a
/// `Workspace` context like every view of the main window.
struct MenuList {
    focus: FocusHandle,
    opened: usize,
}

impl Render for MenuList {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        div().key_context("Workspace").size_full().child(
            div()
                .track_focus(&self.focus)
                .on_action(cx.listener(|list, _: &ContextMenu, _, _| list.opened += 1))
                .size_full(),
        )
    }
}

#[gpui::test]
fn shift_f10_and_menu_reach_the_focused_list(cx: &mut TestAppContext) {
    let (_app, cx) = app_with_a_change(cx);
    let (list, cx) = cx.add_window_view(|_, cx| MenuList {
        focus: cx.focus_handle(),
        opened: 0,
    });
    let focus = list.read_with(cx, |list, _| list.focus.clone());
    cx.update(|window, cx| focus.focus(window, cx));
    cx.simulate_keystrokes("shift-f10");
    cx.simulate_keystrokes("menu");
    assert_eq!(list.read_with(cx, |list, _| list.opened), 2);
}
