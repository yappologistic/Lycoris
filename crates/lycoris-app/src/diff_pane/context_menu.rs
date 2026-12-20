//! The diff's context menu: what a right click on a line or a hunk header offers.
//!
//! `DiffView` reports the click (`DiffViewEvent::ContextMenu`) with the line cursor already
//! on the row clicked; the pane opens a [`Menu`] at the pointer. The same entries, in the
//! same order, in every diff, each present only where it can act:
//!
//! 1. "Comment on line N" (or on the range picked), where the host takes review comments
//!    ([`DiffPane::set_comment_lines`]);
//! 2. "Copy" (the selected text, with its key) and "Copy line" (the line clicked, without
//!    its marker);
//! 3. the host's entries ([`DiffPane::set_context_entries`]): Changes stages or unstages the
//!    line or the hunk; a commit's or a pull request's diff has none;
//! 4. the "at this line" entries of the more menu: blame, line history, open in the editor,
//!    copy link, open on GitHub;
//! 5. the host's destructive entries, last: Changes discards the line or the hunk, after a
//!    confirmation.
//!
//! The view options (wrap, whitespace, layout) stay in the more menu of the header, which
//! `Shift+F10` opens: they belong to the diff, not to a line.

use std::rc::Rc;
use std::sync::Arc;

use gpui::{App, ClipboardItem, Context, Entity, FocusHandle, Focusable as _, Window};
use lycoris_diff::{FileDiff, LineId, LineSelection};
use lycoris_ui::{Menu, MenuEntry, text_actions};

use super::{DiffPane, DiffSource, shortcut_text};

/// What a right click in a diff was on, with what the host's entries need to act on it. The
/// pane is being updated while the entries are built, so they read the diff from here, never
/// from the pane.
#[derive(Clone, Debug)]
pub struct DiffContext {
    /// The hunk line under the pointer; `None` on a hunk header and on a revealed context
    /// line.
    pub line: Option<LineId>,
    /// The hunk under the pointer; `None` on a revealed context line.
    pub hunk: Option<usize>,
    /// Where the diff shown comes from; `None` for a diff the caller holds, such as a pull
    /// request's patch.
    pub source: Option<DiffSource>,
    /// The diff shown.
    pub diff: Arc<FileDiff>,
    /// The lines checked in the selection gutter.
    pub selection: LineSelection,
    /// Whether `diff` can make patches: whitespace is not hidden
    /// ([`DiffPane::allows_patches`]) and `diff` is the finished read of the file `source`
    /// names ([`DiffPane::current_diff`]). While a read is in flight the view still shows
    /// the previous file, or this one as it was before the last write, so `diff` and
    /// `source` do not belong together and nothing may stage or discard from them.
    pub patches: bool,
    /// The diff view's focus, where the keys an entry shows are looked up.
    pub focus: FocusHandle,
}

/// Builds the host's entries for a click.
pub(super) type ContextEntries = Rc<dyn Fn(&DiffContext, &Window, &App) -> Vec<MenuEntry>>;

impl DiffPane {
    /// Sets the entries the host adds to the context menu for the line or hunk clicked
    /// (staging and discarding in Changes), after the copy entries. They are built when the
    /// menu opens, so each can say what it acts on ("Stage 3 selected lines").
    pub fn set_context_entries(
        &mut self,
        entries: impl Fn(&DiffContext, &Window, &App) -> Vec<MenuEntry> + 'static,
    ) {
        self.context_entries = Some(Rc::new(entries));
    }

    /// The context menu, while it is open.
    pub fn context_menu(&self) -> Option<&Entity<Menu>> {
        self.context_menu.as_ref().map(|(_, menu)| menu)
    }

    /// Opens the context menu for a right click on `line` or on `hunk`'s header, where the
    /// view was clicked. Nothing opens without a diff in the view.
    pub(super) fn open_context_menu(
        &mut self,
        line: Option<LineId>,
        hunk: Option<usize>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let view = self.view.read(cx);
        let (Some(position), Some(diff)) = (view.context_position(), view.file().cloned()) else {
            return;
        };
        let context = DiffContext {
            line,
            hunk,
            source: self.file.as_ref().map(|file| file.source.clone()),
            diff,
            selection: view.selection().clone(),
            patches: self.allows_patches() && self.current_diff(cx).is_some(),
            focus: self.view.focus_handle(cx),
        };
        let selected = view.selected_text();
        let line_text = view.context_line_text();
        let copy_key = shortcut_text(&text_actions::Copy, &context.focus, window, cx);
        // A comment goes on a line of the diff, not on a header or on revealed context.
        let comment = context
            .line
            .and_then(|_| self.comment_entry(window, cx))
            .filter(MenuEntry::is_enabled);
        let host = self
            .context_entries
            .as_ref()
            .map_or_default(|entries| entries(&context, window, cx));
        let targets = self.open_targets(cx);
        // A menu still open closes first, while it has the focus: closing it gives the
        // focus back to the diff, and the new menu then takes it and remembers the diff.
        // Closed afterwards, the old menu would take the focus away from the new one.
        if let Some((_, previous)) = self.context_menu.take() {
            previous.update(cx, |menu, cx| menu.dismiss(window, cx));
        }
        let menu = Menu::build(window, cx, |menu| {
            let mut menu = match comment {
                Some(entry) => menu.entry(entry).separator(),
                None => menu,
            };
            let can_copy = selected.is_some();
            let mut copy = MenuEntry::new("Copy", move |_, cx| {
                if let Some(text) = &selected {
                    cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                }
            })
            .disabled(!can_copy);
            if let Some(key) = copy_key {
                copy = copy.shortcut(key);
            }
            menu = menu.entry(copy);
            if let Some(text) = line_text {
                menu = menu.entry(MenuEntry::new("Copy line", move |_, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                }));
            }
            // Destructive commands go in the last section (`MenuEntry::destructive`).
            let (last, host): (Vec<_>, Vec<_>) =
                host.into_iter().partition(MenuEntry::is_destructive);
            if !host.is_empty() {
                menu = menu.separator();
            }
            for entry in host {
                menu = menu.entry(entry);
            }
            menu = targets.add_to(menu, None);
            if !last.is_empty() {
                menu = menu.separator();
            }
            for entry in last {
                menu = menu.entry(entry);
            }
            menu
        });
        cx.subscribe(&menu, |pane, dismissed, _: &gpui::DismissEvent, cx| {
            if pane
                .context_menu
                .as_ref()
                .is_some_and(|(_, open)| open == &dismissed)
            {
                pane.context_menu = None;
                cx.notify();
            }
        })
        .detach();
        self.context_menu = Some((position, menu));
        cx.notify();
    }
}
