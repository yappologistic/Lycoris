//! The diff's context menu over the full app: a right click on a line or on a hunk header
//! opens one menu at the pointer, the same in every diff, with the entries that can act
//! there.
//!
//! In Changes git is the oracle: "Stage line" stages what `git apply --cached` of that one
//! line stages, "Stage hunk" and "Unstage hunk" move the whole hunk, checked lines are staged
//! together, and "Discard line…" asks before the working tree changes (and is still undone
//! by Ctrl+Z). A commit's diff in History offers copying and the "at this line" entries, and
//! nothing that writes. The pull request's side ("Comment on line N") is in
//! `line_comments.rs`, beside the composer it opens.

use gpui::{
    Entity, Modifiers, MouseButton, MouseDownEvent, PlatformInput, TestAppContext,
    VisualTestContext, point, px,
};
use lycoris_app::changes::Changes;
use lycoris_app::history::{HistoryScreen, ShowCommit};
use lycoris_app::{DiffFile, DiffPane, DiffSource, Screen};
use lycoris_testkit::TestRepo;
use lycoris_ui::{TextPoint, TextSide};

use crate::support::{TestApp, active_model};

/// Where row `row` of the diff in `pane` is drawn (row 0 is the first hunk's header, row 1
/// its first line): just inside the code of a line row.
fn line_at(
    pane: &Entity<DiffPane>,
    row: usize,
    cx: &mut VisualTestContext,
) -> gpui::Point<gpui::Pixels> {
    let at = pane
        .read_with(cx, |pane, cx| {
            pane.view()
                .read(cx)
                .text_position(TextPoint { row, offset: 0 }, TextSide::Unified)
        })
        .unwrap_or_else(|| panic!("row {row} is a line that is laid out"));
    point(at.x + px(1.), at.y)
}

fn right_click_at(at: gpui::Point<gpui::Pixels>, cx: &mut VisualTestContext) {
    cx.simulate_mouse_down(at, MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(at, MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
}

/// Right-clicks the line drawn in row `row` of the diff in `pane`.
pub(crate) fn right_click_line(pane: &Entity<DiffPane>, row: usize, cx: &mut VisualTestContext) {
    let at = line_at(pane, row, cx);
    right_click_at(at, cx);
}

/// Right-clicks the header of the first hunk: the row above the first line, whose middle is
/// 20 px above that line's.
pub(crate) fn right_click_first_header(pane: &Entity<DiffPane>, cx: &mut VisualTestContext) {
    let first = line_at(pane, 1, cx);
    right_click_at(point(first.x, first.y - px(20.)), cx);
}

/// The open context menu's commands in order: label, whether it can run, whether it is
/// destructive. Empty while no menu is open.
fn entries(pane: &Entity<DiffPane>, cx: &mut VisualTestContext) -> Vec<(String, bool, bool)> {
    pane.read_with(cx, |pane, cx| {
        pane.context_menu().map_or_else(Vec::new, |menu| {
            menu.read(cx)
                .entries()
                .map(|entry| {
                    (
                        entry.label().to_string(),
                        entry.is_enabled(),
                        entry.is_destructive(),
                    )
                })
                .collect()
        })
    })
}

/// The labels of the open context menu's commands, in order.
pub(crate) fn labels(pane: &Entity<DiffPane>, cx: &mut VisualTestContext) -> Vec<String> {
    entries(pane, cx)
        .into_iter()
        .map(|(label, ..)| label)
        .collect()
}

/// Runs the command `label` of the open context menu with the keyboard: Down to it (the
/// arrows skip commands that cannot run), then Enter.
pub(crate) fn choose(pane: &Entity<DiffPane>, label: &str, cx: &mut VisualTestContext) {
    let steps = entries(pane, cx)
        .into_iter()
        .filter(|(_, enabled, _)| *enabled)
        .position(|(entry, ..)| entry == label)
        .unwrap_or_else(|| panic!("the menu offers `{label}`: {:?}", labels(pane, cx)));
    for _ in 0..=steps {
        cx.simulate_keystrokes("down");
    }
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(labels(pane, cx), Vec::<String>::new(), "the menu closed");
}

/// A repository opened on Changes with the first file's diff shown, and that diff's pane.
fn changes<'a>(
    script: &str,
    cx: &'a mut TestAppContext,
) -> (TestApp, Entity<DiffPane>, &'a mut VisualTestContext) {
    let (app, cx) = TestApp::with_repo(script, cx);
    cx.run_until_parked();
    let pane = app
        .shell
        .read_with(cx, |shell, _| shell.screen_view(Screen::Changes))
        .and_then(|view| view.downcast::<Changes>().ok())
        .expect("the Changes screen was built")
        .read_with(cx, |changes, _| changes.diff_pane().clone());
    (app, pane, cx)
}

/// The staged content of `path`.
fn index(repo: &TestRepo, path: &str) -> String {
    repo.git(&["show", &format!(":{path}")])
}

fn dialog_open(app: &TestApp, cx: &mut VisualTestContext) -> bool {
    app.shell.read_with(cx, |shell, _| shell.dialog().is_some())
}

const MODIFIED: &str = "write f.txt a\\nb\\nc\ncommit initial\nwrite f.txt a\\nB\\nc";

/// Rows: header, " a", "-b", "+B", " c". A right click on "+B" offers the whole menu in its
/// order, with the discards last and marked destructive, and "Stage line" stages exactly
/// that line, as `git apply --cached` of the one-line patch does.
#[gpui::test]
fn a_right_click_on_a_changed_line_stages_just_that_line(cx: &mut TestAppContext) {
    let (app, pane, cx) = changes(MODIFIED, cx);
    assert_eq!(labels(&pane, cx), Vec::<String>::new(), "no menu yet");
    right_click_line(&pane, 3, cx);
    let shown: Vec<_> = entries(&pane, cx)
        .into_iter()
        .map(|(label, enabled, destructive)| {
            let mark = match (enabled, destructive) {
                (false, _) => " (off)",
                (true, true) => " (destructive)",
                (true, false) => "",
            };
            format!("{label}{mark}")
        })
        .collect();
    assert_eq!(
        shown,
        [
            // No text is selected.
            "Copy (off)",
            "Copy line",
            "Stage line",
            "Stage hunk",
            "Blame this line",
            "Line history",
            "Open in editor at this line",
            "Open with default app",
            "Discard line\u{2026} (destructive)",
            "Discard hunk\u{2026} (destructive)",
        ]
    );
    choose(&pane, "Stage line", cx);

    let twin = TestRepo::script(MODIFIED);
    let patch =
        "diff --git a/f.txt b/f.txt\n--- a/f.txt\n+++ b/f.txt\n@@ -1,3 +1,4 @@\n a\n b\n+B\n c\n";
    twin.git_with_stdin(&["apply", "--cached"], patch.as_bytes());
    assert_eq!(index(app.repo(), "f.txt"), index(&twin, "f.txt"));
    assert_eq!(index(app.repo(), "f.txt"), "a\nb\nB\nc\n");
}

/// "Copy line" copies the line clicked without its marker, whatever the line cursor was on
/// before.
#[gpui::test]
fn copy_line_copies_the_line_under_the_pointer(cx: &mut TestAppContext) {
    let (_app, pane, cx) = changes(MODIFIED, cx);
    right_click_line(&pane, 2, cx);
    choose(&pane, "Copy line", cx);
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()),
        Some("b".to_owned())
    );
    right_click_line(&pane, 4, cx);
    choose(&pane, "Copy line", cx);
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()),
        Some("c".to_owned())
    );
}

/// A hunk header offers the hunk's entries and none for a line; "Stage hunk" stages that
/// hunk and leaves the other.
#[gpui::test]
fn a_right_click_on_a_hunk_header_stages_that_hunk(cx: &mut TestAppContext) {
    let (app, pane, cx) = changes(
        "write f.txt 1\\n2\\n3\\n4\\n5\\n6\\n7\\n8\\n9\\n10\\n11\\n12\ncommit initial\n\
         write f.txt one\\n2\\n3\\n4\\n5\\n6\\n7\\n8\\n9\\n10\\n11\\ntwelve",
        cx,
    );
    right_click_first_header(&pane, cx);
    assert_eq!(
        labels(&pane, cx),
        [
            "Copy",
            "Stage hunk",
            "Blame this line",
            "Line history",
            "Open in editor at this line",
            "Open with default app",
            "Discard hunk\u{2026}",
        ]
    );
    choose(&pane, "Stage hunk", cx);
    let staged = index(app.repo(), "f.txt");
    assert!(staged.starts_with("one\n"), "the first hunk is staged");
    assert!(staged.ends_with("\n12\n"), "the second is not");
}

const THREE_ADDED: &str = "write f.txt a\\nb\ncommit initial\nwrite f.txt a\\nb\\nc\\nd\\ne";

/// Rows: header, " a", " b", "+c", "+d", "+e". With "+c" and "+d" checked, a right click on
/// one of them acts on both and says so; a right click on "+e" acts on that line alone.
#[gpui::test]
fn the_line_entry_takes_the_checked_lines_when_one_of_them_is_clicked(cx: &mut TestAppContext) {
    let (app, pane, cx) = changes(THREE_ADDED, cx);
    // Enter focuses the diff; Space checks the line under the cursor.
    cx.simulate_keystrokes("enter down down down space down space");
    cx.run_until_parked();

    right_click_line(&pane, 5, cx);
    assert_eq!(labels(&pane, cx)[2], "Stage line", "not one of the two");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(labels(&pane, cx), Vec::<String>::new(), "Esc closes it");
    assert_eq!(index(app.repo(), "f.txt"), "a\nb\n", "and stages nothing");

    right_click_line(&pane, 3, cx);
    let offered = labels(&pane, cx);
    assert_eq!(offered[2], "Stage 2 selected lines");
    assert_eq!(
        offered.last().map(String::as_str),
        Some("Discard hunk\u{2026}")
    );
    assert!(offered.contains(&"Discard 2 selected lines\u{2026}".to_owned()));
    choose(&pane, "Stage 2 selected lines", cx);
    assert_eq!(index(app.repo(), "f.txt"), "a\nb\nc\nd\n");
}

/// "Discard line…" asks first: nothing leaves the working tree until the question is
/// confirmed, Cancel keeps the line, and the discard is the undoable one.
#[gpui::test]
fn discarding_from_the_menu_asks_first_and_can_be_undone(cx: &mut TestAppContext) {
    let (app, pane, cx) = changes(THREE_ADDED, cx);
    let repo = app.repo();
    right_click_line(&pane, 3, cx);
    choose(&pane, "Discard line\u{2026}", cx);
    assert!(dialog_open(&app, cx), "the discard asks");
    assert_eq!(repo.read("f.txt"), b"a\nb\nc\nd\ne\n", "nothing went yet");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(!dialog_open(&app, cx));
    assert_eq!(repo.read("f.txt"), b"a\nb\nc\nd\ne\n", "Cancel keeps it");

    right_click_line(&pane, 3, cx);
    choose(&pane, "Discard line\u{2026}", cx);
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(!dialog_open(&app, cx));
    assert_eq!(repo.read("f.txt"), b"a\nb\nd\ne\n", "only the line clicked");
    cx.simulate_keystrokes("ctrl-z");
    cx.run_until_parked();
    assert_eq!(repo.read("f.txt"), b"a\nb\nc\nd\ne\n", "and it is undone");
}

/// A staged diff unstages and never discards: staged lines are unstaged first.
#[gpui::test]
fn a_staged_diff_offers_unstaging_and_no_discard(cx: &mut TestAppContext) {
    let (app, pane, cx) = changes(
        "write f.txt a\ncommit initial\nwrite f.txt b\nadd f.txt",
        cx,
    );
    assert_eq!(index(app.repo(), "f.txt"), "b\n");
    // Rows: header, "-a", "+b".
    right_click_line(&pane, 2, cx);
    assert_eq!(
        labels(&pane, cx),
        [
            "Copy",
            "Copy line",
            "Unstage line",
            "Unstage hunk",
            "Blame this line",
            "Line history",
            "Open in editor at this line",
            "Open with default app",
        ]
    );
    choose(&pane, "Unstage hunk", cx);
    assert_eq!(index(app.repo(), "f.txt"), "a\n");
    assert_eq!(
        app.repo().read("f.txt"),
        b"b\n",
        "the file keeps the change"
    );
}

/// A commit's diff in History has the same menu without the entries that write: copying and
/// the "at this line" entries, for the line clicked.
#[gpui::test]
fn a_commits_diff_offers_copying_and_the_line_entries_only(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write notes.txt 1\\n2\\n3\\n4\\n5
         commit first
         write notes.txt 1\\n2\\nthree\\n4\\n5
         commit second",
        cx,
    );
    cx.run_until_parked();
    let head = app.repo().rev_parse("HEAD").parse().unwrap();
    // Code-only (it carries a commit): no key to press.
    cx.dispatch_action(ShowCommit { oid: head });
    cx.run_until_parked();
    let pane = app
        .shell
        .read_with(cx, |shell, _| shell.screen_view(Screen::History))
        .and_then(|view| view.downcast::<HistoryScreen>().ok())
        .expect("a history screen")
        .read_with(cx, HistoryScreen::diff_pane);

    // Rows: header, " 1", " 2", "-3", "+three", " 4", " 5".
    right_click_line(&pane, 4, cx);
    assert_eq!(
        labels(&pane, cx),
        [
            "Copy",
            "Copy line",
            "Blame this line",
            "Line history",
            "Open in editor at this line",
            "Open with default app",
        ]
    );
    choose(&pane, "Copy line", cx);
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()),
        Some("three".to_owned())
    );
    assert_eq!(
        pane.read_with(cx, |pane, cx| {
            let view = pane.view().read(cx);
            let id = view.cursor_line()?;
            view.file()?
                .hunks()
                .get(id.hunk)?
                .lines
                .get(id.line)?
                .new_line
        }),
        Some(3),
        "the line cursor is on the line clicked, for the entries that act at it"
    );
}

/// The commands of `labels` that write: staging, unstaging and discarding.
fn writes(labels: &[String]) -> Vec<&str> {
    labels
        .iter()
        .map(String::as_str)
        .filter(|label| {
            ["Stage", "Unstage", "Discard"]
                .iter()
                .any(|verb| label.starts_with(verb))
        })
        .collect()
}

/// While the pane reads another file the view still shows the diff it had, under the new
/// file's source. A menu opened then has nothing that builds a patch, as the keys have
/// (`DiffPane::current_diff`): here the staged diff of `f.txt` is on screen while the
/// unstaged diff of `g.txt` is read, and "Discard hunk…" made from it would take a staged
/// change out of the working tree. Once the read has finished the entries are back, for the
/// file shown.
#[gpui::test]
fn a_menu_opened_while_another_file_is_read_stages_and_discards_nothing(cx: &mut TestAppContext) {
    let (app, pane, cx) = changes(
        "write f.txt a\nwrite g.txt 1\ncommit initial\n\
         write f.txt b\nadd f.txt\nwrite g.txt 2",
        cx,
    );
    let model = active_model(cx).expect("a repository is active");
    pane.update(cx, |pane, cx| {
        pane.show(&model, DiffFile::new(DiffSource::Staged, "f.txt"), cx);
    });
    cx.run_until_parked();
    // Rows: header, "-a", "+b".
    let added = line_at(&pane, 2, cx);

    // From here to the assertions nothing runs the executor, so the read stays in flight:
    // the press is dispatched in the window, not simulated (which would run until parked).
    pane.update(cx, |pane, cx| {
        pane.show(&model, DiffFile::new(DiffSource::Unstaged, "g.txt"), cx);
    });
    cx.update(|window, cx| {
        window.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Right,
                position: added,
                modifiers: Modifiers::none(),
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
    });
    let during = labels(&pane, cx);
    assert!(
        pane.read_with(cx, |pane, cx| {
            let shown = pane
                .diff(cx)
                .and_then(|diff| diff.path().map(ToString::to_string));
            pane.is_loading() && shown.as_deref() == Some("f.txt")
        }),
        "g.txt is being read and the view still shows f.txt"
    );
    assert!(
        during.contains(&"Copy line".to_owned()),
        "the menu opened on the line: {during:?}"
    );
    assert_eq!(
        writes(&during),
        Vec::<&str>::new(),
        "nothing writes from a diff that is not the shown file's"
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(labels(&pane, cx), Vec::<String>::new(), "Esc closes it");

    // The read has finished. Rows: header, "-1", "+2".
    right_click_line(&pane, 2, cx);
    assert_eq!(
        writes(&labels(&pane, cx)),
        [
            "Stage line",
            "Stage hunk",
            "Discard line\u{2026}",
            "Discard hunk\u{2026}",
        ],
        "g.txt's own diff stages and discards"
    );
    assert_eq!(app.repo().read("f.txt"), b"b\n");
    assert_eq!(app.repo().read("g.txt"), b"2\n");
}

/// Whether the diff view of `pane` has the keyboard focus.
fn diff_focused(pane: &Entity<DiffPane>, cx: &mut VisualTestContext) -> bool {
    cx.update(|window, cx| {
        gpui::Focusable::focus_handle(pane.read(cx).view().read(cx), cx).is_focused(window)
    })
}

/// The open menu holds the keyboard, and closing it with Esc gives it to the diff that was
/// clicked, so the keys that follow act on the line the menu was opened on.
#[gpui::test]
fn closing_the_menu_gives_the_keyboard_to_the_diff(cx: &mut TestAppContext) {
    let (_app, pane, cx) = changes(MODIFIED, cx);
    right_click_line(&pane, 3, cx);
    assert!(!labels(&pane, cx).is_empty(), "the menu is open");
    assert!(!diff_focused(&pane, cx), "the menu has the keyboard");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(labels(&pane, cx), Vec::<String>::new(), "Esc closes it");
    assert!(diff_focused(&pane, cx), "and the diff has the keyboard");
}

/// The context menu open in `pane`.
fn open_menu(pane: &Entity<DiffPane>, cx: &mut VisualTestContext) -> Entity<lycoris_ui::Menu> {
    pane.read_with(cx, |pane, _| pane.context_menu().cloned())
        .expect("a context menu is open")
}

/// Whether `menu` has the keyboard focus.
fn menu_focused(menu: &Entity<lycoris_ui::Menu>, cx: &mut VisualTestContext) -> bool {
    cx.update(|window, cx| gpui::Focusable::focus_handle(menu.read(cx), cx).is_focused(window))
}

/// A right click on another line while the menu is open closes that menu and opens the one
/// of the new line, which holds the keyboard. The same holds when the view asks for a menu
/// while one is open that no click closed: the open menu closes first, so the new one keeps
/// the keyboard and Esc gives it back to the diff, not to the menu that is gone.
#[gpui::test]
fn asking_for_the_menu_again_replaces_the_open_one_and_keeps_the_keyboard(cx: &mut TestAppContext) {
    let (_app, pane, cx) = changes(MODIFIED, cx);
    right_click_line(&pane, 3, cx);
    let first = open_menu(&pane, cx);
    assert!(menu_focused(&first, cx));

    // Row 1 is above the menu, which hangs below the pointer: a click outside it.
    right_click_line(&pane, 1, cx);
    let second = open_menu(&pane, cx);
    assert_ne!(
        first.entity_id(),
        second.entity_id(),
        "a menu for the new line"
    );
    assert!(menu_focused(&second, cx), "which has the keyboard");

    // The view asks again with that menu still open.
    let view = pane.read_with(cx, |pane, _| pane.view().clone());
    view.update(cx, |_, cx| {
        cx.emit(lycoris_ui::DiffViewEvent::ContextMenu {
            line: None,
            hunk: Some(0),
        });
    });
    cx.run_until_parked();
    let third = open_menu(&pane, cx);
    assert_ne!(
        second.entity_id(),
        third.entity_id(),
        "the open menu is replaced"
    );
    assert!(menu_focused(&third, cx), "and the new one has the keyboard");

    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(labels(&pane, cx), Vec::<String>::new(), "Esc closes it");
    assert!(diff_focused(&pane, cx), "and the diff has the keyboard");
}

/// Shift+F10 (and the Menu key) on a focused diff opens the menu of the line under the line
/// cursor, as a right click on that line does, below the row; the keyboard alone reaches
/// "Copy line" and the confirmation before a discard.
#[gpui::test]
fn shift_f10_opens_the_menu_of_the_line_under_the_cursor(cx: &mut TestAppContext) {
    let (_app, pane, cx) = changes(MODIFIED, cx);
    // The diff gets the keyboard with its cursor on "-b"; Down moves it to "+B".
    right_click_line(&pane, 2, cx);
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(diff_focused(&pane, cx));
    cx.simulate_keystrokes("down");
    cx.run_until_parked();

    cx.simulate_keystrokes("shift-f10");
    cx.run_until_parked();
    let shown = labels(&pane, cx);
    assert!(
        shown.iter().any(|label| label == "Copy line"),
        "the line's menu, not the header's: {shown:?}"
    );
    let below = line_at(&pane, 3, cx);
    let opened_at = pane
        .read_with(cx, |pane, cx| pane.view().read(cx).context_position())
        .expect("the menu has a place");
    assert!(
        opened_at.y > below.y,
        "it opens below the cursor's row: {opened_at:?} under {below:?}"
    );
    // Opened from the keyboard, the menu starts on its first command, so Enter runs it.
    let highlighted = pane.read_with(cx, |pane, cx| {
        pane.context_menu()
            .and_then(|menu| menu.read(cx).highlighted_label())
    });
    assert_eq!(highlighted.as_deref(), Some("Copy line"));
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(labels(&pane, cx), Vec::<String>::new(), "the menu closed");
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()),
        Some("B".to_owned()),
        "the line under the cursor"
    );

    cx.simulate_keystrokes("menu");
    cx.run_until_parked();
    assert!(
        labels(&pane, cx).iter().any(|label| label == "Copy line"),
        "the Menu key does the same"
    );
}
