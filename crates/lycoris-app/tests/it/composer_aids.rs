//! The composer's Markdown writing aids, driven by the keys a user presses: the text
//! and the selection after each key, one Ctrl+Z per aid, the keys that keep their old
//! meaning outside a list, and the drafts rule (nothing is written while typing).

use std::cell::Cell;
use std::ops::Range;
use std::rc::Rc;

use gpui::{
    AppContext as _, Entity, Focusable as _, InteractiveElement as _, Keystroke,
    ParentElement as _, Styled as _, TestAppContext, VisualTestContext,
};
use lycoris_app::TogglePalette;
use lycoris_app::conversation::Composer;
use lycoris_git::RemoteRepo;
use lycoris_github::Actor;
use lycoris_state::Draft;
use lycoris_store::{CachedPull, CachedRepo};

use crate::drafts::{
    comment_key, kept, launch, launch_serving, open_composer, stop_typing, stored_drafts,
};
use crate::support::{Dirs, app_state};

/// A composer inside a `Workspace` key context, as every composer of the main window is;
/// counts the Ctrl+K presses that reach the workspace (they open the palette there).
struct Host {
    composer: Entity<Composer>,
    focus: gpui::FocusHandle,
    palette: Rc<Cell<usize>>,
}

impl gpui::Render for Host {
    fn render(
        &mut self,
        _: &mut gpui::Window,
        _: &mut gpui::Context<'_, Self>,
    ) -> impl gpui::IntoElement {
        let palette = self.palette.clone();
        gpui::div()
            .size_full()
            .key_context("Workspace")
            .track_focus(&self.focus)
            .on_action(move |_: &TogglePalette, _, _| palette.set(palette.get() + 1))
            .child(self.composer.clone())
    }
}

fn repository() -> RemoteRepo {
    RemoteRepo {
        host: "github.com".into(),
        owner: "ada".into(),
        name: "widgets".into(),
    }
}

/// An app with the default keymap and a focused composer in a workspace.
fn open(
    cx: &mut TestAppContext,
) -> (
    Entity<Host>,
    Entity<Composer>,
    Rc<Cell<usize>>,
    &mut VisualTestContext,
) {
    let dirs = Dirs::new();
    launch(&dirs, None, false, cx);
    let palette = Rc::new(Cell::new(0));
    let counted = palette.clone();
    let (host, cx) = cx.add_window_view(|window, cx| Host {
        composer: cx.new(|cx| Composer::new(repository(), window, cx)),
        focus: cx.focus_handle(),
        palette: counted,
    });
    let composer = host.read_with(cx, |host, _| host.composer.clone());
    cx.update(|window, cx| composer.focus_handle(cx).focus(window, cx));
    cx.run_until_parked();
    (host, composer, palette, cx)
}

fn press(cx: &mut VisualTestContext, keys: &str) {
    cx.simulate_keystrokes(keys);
    cx.run_until_parked();
}

fn type_text(cx: &mut VisualTestContext, text: &str) {
    cx.simulate_input(text);
    cx.run_until_parked();
}

/// The composer's text and selection.
fn state(composer: &Entity<Composer>, cx: &mut VisualTestContext) -> (String, Range<usize>) {
    composer.read_with(cx, |composer, cx| {
        (composer.text(cx).to_owned(), composer.selection(cx))
    })
}

/// [`state`] with a `&str`, for comparing.
macro_rules! assert_state {
    ($composer:expr, $cx:expr, $text:expr, $selection:expr) => {
        let (text, selection) = state($composer, $cx);
        assert_eq!((text.as_str(), selection), ($text, $selection));
    };
}

/// Ctrl+B, Ctrl+I, Ctrl+K and Ctrl+E mark up the selection and select what the user goes on
/// with; each is undone by one Ctrl+Z, and none of them reaches the workspace's own Ctrl+K
/// (the palette), Ctrl+B or Ctrl+I.
#[gpui::test]
fn the_marking_keys_wrap_the_selection_and_one_undo_takes_one_aid_back(cx: &mut TestAppContext) {
    let (host, composer, palette, cx) = open(cx);

    type_text(cx, "docs");
    press(cx, "ctrl-a ctrl-b");
    assert_state!(&composer, cx, "**docs**", 2..6);
    press(cx, "ctrl-z");
    assert_state!(&composer, cx, "docs", 0..4);
    // A second press takes the markers away again, as its own step.
    press(cx, "ctrl-b ctrl-b");
    assert_state!(&composer, cx, "docs", 0..4);
    press(cx, "ctrl-z");
    assert_state!(&composer, cx, "**docs**", 2..6);
    press(cx, "ctrl-z");

    press(cx, "ctrl-i");
    assert_state!(&composer, cx, "_docs_", 1..5);
    press(cx, "ctrl-z");
    assert_state!(&composer, cx, "docs", 0..4);

    // The link's address is selected: typing replaces it, and that is a step of its own.
    press(cx, "ctrl-k");
    assert_state!(&composer, cx, "[docs](url)", 7..10);
    type_text(cx, "x");
    assert_state!(&composer, cx, "[docs](x)", 8..8);
    press(cx, "ctrl-z");
    assert_state!(&composer, cx, "[docs](url)", 7..10);
    press(cx, "ctrl-z");
    assert_state!(&composer, cx, "docs", 0..4);
    assert_eq!(palette.get(), 0, "Ctrl+K in the composer is the link aid");

    press(cx, "ctrl-e");
    assert_state!(&composer, cx, "`docs`", 1..5);
    press(cx, "ctrl-z");

    // Two lines: a fenced block. Enter outside a list is still a plain line break.
    press(cx, "end enter");
    type_text(cx, "more");
    assert_state!(&composer, cx, "docs\nmore", 9..9);
    press(cx, "ctrl-a ctrl-e");
    assert_state!(&composer, cx, "```\ndocs\nmore\n```", 4..13);
    press(cx, "ctrl-z");
    assert_state!(&composer, cx, "docs\nmore", 0..9);

    // Outside the composer's text the same key is the workspace's.
    cx.update(|window, cx| host.read(cx).focus.clone().focus(window, cx));
    press(cx, "ctrl-k");
    assert_eq!(palette.get(), 1);
    assert_state!(&composer, cx, "docs\nmore", 0..9);
}

/// Enter in a list item starts the next one (the next number, an unticked box); Enter on
/// an empty item ends the list; one Ctrl+Z brings the item back.
#[gpui::test]
fn enter_continues_a_list_and_an_empty_item_ends_it(cx: &mut TestAppContext) {
    let (_host, composer, _, cx) = open(cx);

    type_text(cx, "- one");
    press(cx, "enter");
    assert_state!(&composer, cx, "- one\n- ", 8..8);
    type_text(cx, "two");
    press(cx, "enter");
    assert_state!(&composer, cx, "- one\n- two\n- ", 14..14);
    press(cx, "enter");
    assert_state!(&composer, cx, "- one\n- two\n", 12..12);
    press(cx, "ctrl-z");
    assert_state!(&composer, cx, "- one\n- two\n- ", 14..14);
    press(cx, "ctrl-z");
    assert_state!(&composer, cx, "- one\n- two", 11..11);

    press(cx, "ctrl-a backspace");
    type_text(cx, "1. a");
    press(cx, "enter");
    assert_state!(&composer, cx, "1. a\n2. ", 8..8);

    press(cx, "ctrl-a backspace");
    type_text(cx, "- [x] a");
    press(cx, "enter");
    assert_state!(&composer, cx, "- [x] a\n- [ ] ", 14..14);

    // Not a list: the line break every text area makes.
    press(cx, "ctrl-a backspace");
    type_text(cx, "plain");
    press(cx, "enter");
    assert_state!(&composer, cx, "plain\n", 6..6);
}

/// Tab nests a list item and Shift+Tab brings it back, each one undo step; Shift+Tab at
/// the margin changes nothing and is no undo step; on any other line the aids do nothing.
#[gpui::test]
fn tab_nests_a_list_item_and_shift_tab_brings_it_back(cx: &mut TestAppContext) {
    let (_host, composer, _, cx) = open(cx);

    type_text(cx, "- one");
    press(cx, "tab");
    assert_state!(&composer, cx, "  - one", 7..7);
    press(cx, "tab");
    assert_state!(&composer, cx, "    - one", 9..9);
    press(cx, "ctrl-z");
    assert_state!(&composer, cx, "  - one", 7..7);
    press(cx, "shift-tab");
    assert_state!(&composer, cx, "- one", 5..5);
    press(cx, "shift-tab");
    assert_state!(&composer, cx, "- one", 5..5);
    press(cx, "ctrl-z");
    assert_state!(&composer, cx, "  - one", 7..7);

    // Not a list item: the aids leave the line alone. (The test platform types the
    // character of a key nothing handled, a tab; a real keyboard's Tab types nothing.)
    press(cx, "ctrl-a backspace");
    type_text(cx, "plain");
    press(cx, "tab shift-tab");
    let (text, _) = state(&composer, cx);
    assert_eq!(text.trim_end_matches('\t'), "plain");
}

/// While the `@` list is open Enter and Tab take the highlighted name, also inside a list
/// item; the list aids come back once it is closed.
#[gpui::test]
fn the_completion_list_keeps_enter_and_tab_inside_a_list_item(cx: &mut TestAppContext) {
    let (_host, composer, _, cx) = open(cx);
    composer.update(cx, |composer, cx| {
        composer.set_participants(
            vec![Actor {
                login: "grace".into(),
                avatar_url: String::new(),
                is_bot: false,
            }],
            cx,
        );
    });

    type_text(cx, "- @gr");
    press(cx, "enter");
    assert_state!(&composer, cx, "- @grace ", 9..9);
    type_text(cx, "@gr");
    press(cx, "tab");
    assert_state!(&composer, cx, "- @grace @grace ", 16..16);
    press(cx, "enter");
    assert_state!(&composer, cx, "- @grace @grace \n- ", 19..19);
}

/// Puts a new composer in place of the host's, with pull request 418 in the cache, and
/// presses `keys` before that composer has read the cache; then lets the read end.
fn type_before_the_cache_is_read(
    host: &Entity<Host>,
    keys: &[&'static str],
    cx: &mut VisualTestContext,
) -> Entity<Composer> {
    let cache = app_state(cx, |state, _| state.cache.clone());
    let now = chrono::Utc::now();
    let repo = cache
        .upsert_repo(&CachedRepo {
            host: "github.com".into(),
            owner: "ada".into(),
            name: "widgets".into(),
            node_id: None,
            json: "{}".into(),
            synced_at: now,
        })
        .unwrap();
    cache
        .upsert_pull(&CachedPull {
            repo,
            number: 418,
            node_id: None,
            state: "open".into(),
            is_draft: false,
            title: "Mend the widget".into(),
            author: None,
            head_ref: None,
            head_oid: None,
            updated_at: now,
            review_decision: None,
            checks_state: None,
            list_json: "{}".into(),
        })
        .unwrap();
    let composer = cx.update(|window, cx| {
        let composer = cx.new(|cx| Composer::new(repository(), window, cx));
        composer.update(cx, |composer, cx| {
            let people = ["grace", "grant"].map(|login| Actor {
                login: login.into(),
                avatar_url: String::new(),
                is_bot: false,
            });
            composer.set_participants(people.to_vec(), cx);
        });
        host.update(cx, |host, cx| {
            host.composer = composer.clone();
            cx.notify();
        });
        composer.focus_handle(cx).focus(window, cx);
        composer
    });
    for key in keys {
        // Not `simulate_keystrokes`, which would let the read end first.
        cx.update(|window, cx| {
            window.dispatch_keystroke(Keystroke::parse(key).unwrap(), cx);
        });
    }
    cx.run_until_parked();
    composer
}

/// A `#` typed before the cached pull requests are read offers them once they are.
#[gpui::test]
fn references_read_after_the_hash_was_typed_are_offered(cx: &mut TestAppContext) {
    let (host, _, _, cx) = open(cx);
    let composer = type_before_the_cache_is_read(&host, &["#"], cx);
    press(cx, "enter");
    assert_state!(&composer, cx, "#418 ", 5..5);
}

/// They open no list that Esc closed or the caret left, and do not touch the one for `@`.
#[gpui::test]
fn references_read_late_leave_every_other_list_alone(cx: &mut TestAppContext) {
    let (host, _, _, cx) = open(cx);
    let composer = type_before_the_cache_is_read(&host, &["#", "escape"], cx);
    press(cx, "enter");
    assert_state!(&composer, cx, "#\n", 2..2);

    let composer = type_before_the_cache_is_read(&host, &["#", "left"], cx);
    press(cx, "enter");
    assert_state!(&composer, cx, "\n#", 1..1);

    let composer = type_before_the_cache_is_read(&host, &["@", "g", "r", "down"], cx);
    press(cx, "enter");
    assert_state!(&composer, cx, "@grant ", 7..7);
}

/// An aid is kept as the draft like typed text: in memory at once, on disk only after
/// typing stops (no database write while typing).
#[gpui::test]
fn an_aid_is_kept_as_the_draft_and_written_only_after_typing_stops(cx: &mut TestAppContext) {
    let dirs = Dirs::new();
    // Signed in; the composer, never focused in the inactive test window, asks nothing.
    let (_, _, cx) = launch_serving(&dirs, None, true, &[], cx);
    let (composer, _, cx) = open_composer(cx);

    type_text(cx, "docs");
    press(cx, "ctrl-a ctrl-b end enter");
    type_text(cx, "- a");
    press(cx, "enter tab");
    assert_state!(&composer, cx, "**docs**\n- a\n  - ", 17..17);
    assert_eq!(
        kept(&comment_key(), cx).as_ref().and_then(Draft::body),
        Some("**docs**\n- a\n  - ")
    );
    assert_eq!(stored_drafts(&dirs), 0, "nothing is written while typing");

    stop_typing(cx);
    assert_eq!(stored_drafts(&dirs), 1);
}
