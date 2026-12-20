//! The shell's side of the pane keys (`panes`): cycling focus through the sidebar and the
//! current screen's panes, resizing the focused pane, and the sidebar's own keyboard cursor.
//!
//! The sidebar is the first stop. While it has focus, ↑/↓ move a cursor over its rows (the
//! `Menu` context's keys) and Enter shows the screen under the cursor, which takes focus.

use gpui::{Context, FocusHandle, Window};
use lycoris_theme::metrics;
use lycoris_ui::menu_actions::{Confirm, SelectFirst, SelectLast, SelectNext, SelectPrevious};

use super::Shell;
use crate::panes::{self, GrowPane, NextPane, Pane, PreviousPane, ShrinkPane};
use crate::screens::Screen;

impl Shell {
    /// The pane stops after the sidebar: the current screen's registered panes, or the
    /// screen itself when it registered none.
    fn screen_panes(&self, cx: &Context<'_, Self>) -> Vec<Pane> {
        let Some(view) = self.built(self.screen) else {
            return Vec::new();
        };
        let registered = panes::panes_of(view.view.entity_id(), cx);
        if registered.is_empty() {
            let label = self
                .screen
                .sidebar_entry()
                .map_or_else(|| "Screen".into(), |entry| entry.label);
            vec![Pane::new(label, view.focus.clone())]
        } else {
            registered
        }
    }

    /// Moves focus to the next (or previous) stop: sidebar, the screen's panes, sidebar.
    pub(super) fn cycle_pane(
        &mut self,
        forward: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let panes = self.screen_panes(cx);
        let current = if self.sidebar_focus.contains_focused(window, cx) {
            Some(0)
        } else {
            // The last pane holding focus: a pane listed inside another one comes after it.
            panes
                .iter()
                .rposition(|pane| pane.contains_focus(window, cx))
                .map(|index| index + 1)
        };
        let stop = panes::next_stop(current, panes.len() + 1, forward);
        let pane = stop.checked_sub(1).and_then(|index| panes.get(index));
        let target: FocusHandle = if let Some(pane) = pane {
            pane.bring_into_view(window, cx);
            pane.focus_handle().clone()
        } else {
            self.sidebar_cursor = Some(self.screen);
            self.sidebar_scroll.reveal_cursor();
            self.sidebar_focus.clone()
        };
        panes::set_keyboard_navigation(true, cx);
        target.focus(window, cx);
        cx.notify();
    }

    pub(super) fn on_next_pane(
        &mut self,
        _: &NextPane,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.cycle_pane(true, window, cx);
    }

    pub(super) fn on_previous_pane(
        &mut self,
        _: &PreviousPane,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.cycle_pane(false, window, cx);
    }

    /// Resizes the focused pane by `delta`, when it is resizable.
    fn resize_focused_pane(
        &mut self,
        delta: gpui::Pixels,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let focused = self
            .screen_panes(cx)
            .into_iter()
            .rfind(|pane| pane.contains_focus(window, cx));
        if let Some(pane) = focused {
            pane.resize(delta, window, cx);
        }
    }

    pub(super) fn on_grow_pane(
        &mut self,
        _: &GrowPane,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.resize_focused_pane(metrics::PANE_RESIZE_STEP, window, cx);
    }

    pub(super) fn on_shrink_pane(
        &mut self,
        _: &ShrinkPane,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.resize_focused_pane(-metrics::PANE_RESIZE_STEP, window, cx);
    }

    /// The screens the sidebar lists, top to bottom, as the sidebar draws them.
    pub(super) fn sidebar_screens(cx: &Context<'_, Self>) -> Vec<Screen> {
        super::sidebar::screens(cx)
    }

    /// The sidebar row the keyboard cursor is on, while the sidebar has focus.
    pub(super) fn sidebar_cursor(&self, window: &Window, cx: &Context<'_, Self>) -> Option<Screen> {
        if !self.sidebar_focus.is_focused(window) {
            return None;
        }
        let screens = Self::sidebar_screens(cx);
        let cursor = self.sidebar_cursor.unwrap_or(self.screen);
        if screens.contains(&cursor) {
            Some(cursor)
        } else {
            screens.first().copied()
        }
    }

    /// Moves the sidebar cursor to the row `pick` chooses from the current row's index and
    /// the row count.
    fn move_sidebar_cursor(
        &mut self,
        pick: impl FnOnce(Option<usize>, usize) -> usize,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let screens = Self::sidebar_screens(cx);
        if screens.is_empty() {
            return;
        }
        let current = self
            .sidebar_cursor(window, cx)
            .and_then(|cursor| screens.iter().position(|screen| *screen == cursor));
        let index = pick(current, screens.len()).min(screens.len() - 1);
        self.sidebar_cursor = screens.get(index).copied();
        self.sidebar_scroll.reveal_cursor();
        cx.notify();
    }

    pub(super) fn on_sidebar_next(
        &mut self,
        _: &SelectNext,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.move_sidebar_cursor(
            |current, count| current.map_or(0, |index| (index + 1) % count),
            window,
            cx,
        );
    }

    pub(super) fn on_sidebar_previous(
        &mut self,
        _: &SelectPrevious,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.move_sidebar_cursor(
            |current, count| current.map_or(count - 1, |index| (index + count - 1) % count),
            window,
            cx,
        );
    }

    pub(super) fn on_sidebar_first(
        &mut self,
        _: &SelectFirst,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.move_sidebar_cursor(|_, _| 0, window, cx);
    }

    pub(super) fn on_sidebar_last(
        &mut self,
        _: &SelectLast,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.move_sidebar_cursor(|_, count| count - 1, window, cx);
    }

    /// Enter in the sidebar: shows the screen under the cursor, which takes focus.
    pub(super) fn on_sidebar_confirm(
        &mut self,
        _: &Confirm,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if let Some(screen) = self.sidebar_cursor(window, cx) {
            self.navigate(screen, window, cx);
        }
    }
}
