//! Panes: moving focus between the regions of a screen and resizing them from the keyboard
//! ("Pane focus").
//!
//! # Keys
//!
//! - F6 / Shift+F6 ([`NextPane`], [`PreviousPane`]) cycle focus through the sidebar, then each
//!   pane the current screen registered, in order, then back to the sidebar. A screen that
//!   registered no panes counts as one pane: its own focus handle.
//! - Ctrl+9 / Ctrl+8 ([`GrowPane`], [`ShrinkPane`]) grow or shrink the focused pane by
//!   `metrics::PANE_RESIZE_STEP`, within its splitter's limits.
//! - Shift+F10 and Menu ([`ContextMenu`]) open the focused list's context menu.
//!
//! The shell handles the first four in the `Workspace` context. [`ContextMenu`] is bound in
//! `Workspace` too, but only lists handle it: a key press reaches the focused list first.
//!
//! # Registering a screen's panes
//!
//! A screen calls [`register`] once, in its constructor, with a function that lists its panes
//! as they are now, in visiting order (list before detail, left before right). The list is
//! read each time a pane key is pressed, so panes that come and go (a diff shown only while a
//! file is selected) are simply left out while they are absent.
//!
//! ```ignore
//! panes::register(cx, |screen: &MyScreen, _| {
//!     vec![
//!         Pane::new("Files", screen.list_focus.clone()).resizable({
//!             let screen = screen.weak.clone();
//!             move |delta, _, cx| {
//!                 // The pane's splitter computes the new size within its own limits.
//!                 let _ = screen.update(cx, |screen, cx| {
//!                     screen.list_width = screen.splitter().nudge(delta);
//!                     cx.notify();
//!                 });
//!             }
//!         }),
//!         Pane::new("Diff", screen.diff_focus.clone()),
//!     ]
//! });
//! ```
//!
//! Each pane's focus handle must be tracked by an element drawn in every state of the pane
//! (empty included), like any key-context handle; a pane that can be scrolled out of view
//! (a row of a virtual list) scrolls itself back in through [`Pane::reveal`] before it takes
//! focus. A pane that should show where focus went
//! adds [`ring`] as the last child of its `relative()` container: an inset accent outline
//! drawn while the pane holds focus that came from F6 / Shift+F6. Any mouse press in the
//! window hides it again.
//!
//! # Handling the context menu
//!
//! A list with a context menu handles [`ContextMenu`] with `.on_action(..)` on the element
//! that tracks its focus handle, and opens the same menu a right click opens, anchored at the
//! selected row (the first row when nothing is selected). A list without a menu does nothing.
//!
//! # Threading
//!
//! UI thread only; everything here is a lookup over a few panes.

use std::{collections::HashMap, rc::Rc};

use gpui::{
    AnyElement, App, Context, EntityId, FocusHandle, Global, IntoElement, Pixels, SharedString,
    Styled as _, Window, actions, div,
};
use lycoris_theme::{ActiveTheme as _, metrics};

use crate::commands::{Availability, Category, Command, CommandRegistry};

actions!(
    panes,
    [
        /// Moves focus to the next pane: sidebar, then the screen's panes in order (F6).
        NextPane,
        /// Moves focus to the previous pane (Shift+F6).
        PreviousPane,
        /// Grows the focused pane by one step within its limits (Ctrl+9).
        GrowPane,
        /// Shrinks the focused pane by one step within its limits (Ctrl+8).
        ShrinkPane,
        /// Opens the focused list's context menu at its selected row (Shift+F10, Menu).
        ContextMenu,
    ]
);

/// Resizes a pane by a signed amount: positive grows it.
type ResizeHandler = Rc<dyn Fn(Pixels, &mut Window, &mut App)>;

/// Brings a pane into view before it takes focus.
type RevealHandler = Rc<dyn Fn(&mut Window, &mut App)>;

/// One focusable region of a screen, as the screen lists it in [`register`].
#[derive(Clone)]
pub struct Pane {
    label: SharedString,
    focus: FocusHandle,
    resize: Option<ResizeHandler>,
    reveal: Option<RevealHandler>,
}

impl Pane {
    /// A pane named `label` ("Files", "Diff") whose list or editor tracks `focus`.
    pub fn new(label: impl Into<SharedString>, focus: FocusHandle) -> Self {
        Self {
            label: label.into(),
            focus,
            resize: None,
            reveal: None,
        }
    }

    /// Lets Ctrl+9 / Ctrl+8 resize the pane: `resize` receives `metrics::PANE_RESIZE_STEP`
    /// (grow) or its negation (shrink) and applies it through the pane's splitter
    /// (`Splitter::nudge`), which keeps the size within its limits.
    #[must_use]
    pub fn resizable(mut self, resize: impl Fn(Pixels, &mut Window, &mut App) + 'static) -> Self {
        self.resize = Some(Rc::new(resize));
        self
    }

    /// Runs `reveal` each time F6 / Shift+F6 moves focus to the pane, just before it does:
    /// for a pane that may be scrolled out of view, such as a composer at the end of a long
    /// conversation, which is not drawn (and so cannot keep focus) until scrolled to.
    #[must_use]
    pub fn reveal(mut self, reveal: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.reveal = Some(Rc::new(reveal));
        self
    }

    /// Brings the pane into view, when it registered a way to ([`Pane::reveal`]).
    pub(crate) fn bring_into_view(&self, window: &mut Window, cx: &mut App) {
        if let Some(reveal) = &self.reveal {
            reveal(window, cx);
        }
    }

    /// The pane's name.
    pub fn label(&self) -> &SharedString {
        &self.label
    }

    /// The focus handle F6 moves to.
    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus
    }

    /// Whether focus is on the pane or inside it.
    pub(crate) fn contains_focus(&self, window: &Window, cx: &App) -> bool {
        self.focus.contains_focused(window, cx)
    }

    /// Grows (positive `delta`) or shrinks the pane; returns whether it is resizable.
    pub(crate) fn resize(&self, delta: Pixels, window: &mut Window, cx: &mut App) -> bool {
        match &self.resize {
            Some(resize) => {
                resize(delta, window, cx);
                true
            }
            None => false,
        }
    }
}

impl std::fmt::Debug for Pane {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pane")
            .field("label", &self.label)
            .field("resizable", &self.resize.is_some())
            .field("reveals", &self.reveal.is_some())
            .finish_non_exhaustive()
    }
}

/// Lists a host's panes, or nothing once the host is gone.
type PaneLister = Rc<dyn Fn(&App) -> Vec<Pane>>;

/// The registered pane lists by host entity, and whether the latest focus move came from
/// the pane keys (which is when [`ring`] shows).
#[derive(Default)]
struct Registry {
    hosts: HashMap<EntityId, PaneLister>,
    keyboard: bool,
}

impl Global for Registry {}

/// Registers the panes of the view `cx` belongs to (usually a screen), listed by `panes` each
/// time a pane key is pressed. Call it once, in the view's constructor; the registration ends
/// when the view is released.
pub fn register<V: 'static>(
    cx: &mut Context<'_, V>,
    panes: impl Fn(&V, &App) -> Vec<Pane> + 'static,
) {
    let id = cx.entity_id();
    let view = cx.weak_entity();
    let lister: PaneLister = Rc::new(move |cx: &App| {
        view.upgrade()
            .map_or_else(Vec::new, |view| panes(view.read(cx), cx))
    });
    cx.default_global::<Registry>().hosts.insert(id, lister);
    cx.on_release(move |_, cx| {
        if cx.has_global::<Registry>() {
            cx.global_mut::<Registry>().hosts.remove(&id);
        }
    })
    .detach();
}

/// The panes the view `host` registered, in visiting order; empty when it registered none.
pub(crate) fn panes_of(host: EntityId, cx: &App) -> Vec<Pane> {
    cx.try_global::<Registry>()
        .and_then(|registry| registry.hosts.get(&host).cloned())
        .map_or_else(Vec::new, |lister| lister(cx))
}

/// Records whether focus last moved by the pane keys (`true`) or the pointer (`false`).
pub(crate) fn set_keyboard_navigation(keyboard: bool, cx: &mut App) {
    let registry = cx.default_global::<Registry>();
    if registry.keyboard != keyboard {
        registry.keyboard = keyboard;
        cx.refresh_windows();
    }
}

/// Whether a pane that holds focus shows its ring: focus last moved by the pane keys.
pub(crate) fn keyboard_navigation(cx: &App) -> bool {
    cx.try_global::<Registry>()
        .is_some_and(|registry| registry.keyboard)
}

/// The focus ring of a pane tracking `focus`: a 2 px `accent.focus` outline just inside the
/// pane's edges, while the pane holds focus that F6 / Shift+F6 moved there. Add it as the
/// last child of the pane's `relative()` container; it takes no space and no clicks.
pub fn ring(focus: &FocusHandle, window: &Window, cx: &App) -> Option<AnyElement> {
    let shown = keyboard_navigation(cx) && focus.contains_focused(window, cx);
    shown.then(|| {
        div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .border(metrics::FOCUS_RING_WIDTH)
            .border_color(cx.theme().colors.accent_focus)
            .into_any_element()
    })
}

/// The stop to move to among `count` stops (the sidebar is stop 0) from `current`, the stop
/// that holds focus (`None` when focus is elsewhere, such as the screen's root). Forward from
/// nowhere starts at the first stop after the sidebar; backward from nowhere at the last.
pub(crate) fn next_stop(current: Option<usize>, count: usize, forward: bool) -> usize {
    if count == 0 {
        return 0;
    }
    match (current, forward) {
        (Some(current), true) => (current + 1) % count,
        (Some(current), false) => (current + count - 1) % count,
        (None, true) => 1 % count,
        (None, false) => count - 1,
    }
}

/// Registers the pane commands in the palette.
pub(crate) fn init(cx: &mut App) {
    for command in [
        Command::new(NextPane, "Focus next pane", Category::View)
            .synonyms(&["f6", "cycle focus"])
            .available(Availability::InFocus),
        Command::new(PreviousPane, "Focus previous pane", Category::View)
            .synonyms(&["cycle focus"])
            .available(Availability::InFocus),
        Command::new(GrowPane, "Grow pane", Category::View)
            .synonyms(&["resize", "wider", "larger pane"])
            .available(Availability::InFocus),
        Command::new(ShrinkPane, "Shrink pane", Category::View)
            .synonyms(&["resize", "narrower", "smaller pane"])
            .available(Availability::InFocus),
        Command::new(ContextMenu, "Open context menu", Category::View)
            .synonyms(&["right click", "menu"])
            .available(Availability::InFocus),
    ] {
        CommandRegistry::register(command, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stops_cycle_through_the_sidebar_and_back() {
        // Sidebar + two panes.
        assert_eq!(next_stop(Some(0), 3, true), 1);
        assert_eq!(next_stop(Some(1), 3, true), 2);
        assert_eq!(next_stop(Some(2), 3, true), 0, "wraps to the sidebar");
        assert_eq!(next_stop(Some(0), 3, false), 2, "wraps to the last pane");
        assert_eq!(next_stop(Some(2), 3, false), 1);
    }

    #[test]
    fn focus_outside_every_stop_enters_from_the_nearest_end() {
        assert_eq!(next_stop(None, 3, true), 1, "first pane after the sidebar");
        assert_eq!(next_stop(None, 3, false), 2, "last pane");
        assert_eq!(next_stop(None, 1, true), 0, "only the sidebar");
        assert_eq!(next_stop(None, 0, true), 0);
    }
}
