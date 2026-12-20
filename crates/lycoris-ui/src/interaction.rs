//! Shared pieces of control states: the surface a control sits on, forced interaction looks,
//! the keyboard focus ring, and the rule that a pointer
//! press on a button leaves keyboard focus where it is.

use gpui::{
    App, Div, ElementId, FocusHandle, Hsla, InteractiveElement, MouseButton, Pixels, Styled,
    Window, div,
};
use lycoris_theme::{Colors, metrics};

/// The surface a control sits on, which decides its hover, pressed and selection fills.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Surface {
    /// The desk: title bar, sidebar, status bar (`bg.app`).
    Desk,
    /// The sheet (`bg.panel`).
    #[default]
    Panel,
    /// Menus, popovers, the palette and dialogs (`bg.raised`).
    Raised,
}

impl Surface {
    /// The background colour of this surface.
    pub fn background(self, colors: &Colors) -> Hsla {
        match self {
            Self::Desk => colors.bg_app,
            Self::Panel => colors.bg_panel,
            Self::Raised => colors.bg_raised,
        }
    }

    /// The hover fill of rows and ghost controls on this surface.
    pub fn hover(self, colors: &Colors) -> Hsla {
        match self {
            Self::Desk => colors.hover_app,
            Self::Panel => colors.hover_panel,
            Self::Raised => colors.hover_raised,
        }
    }

    /// The fill of a text field, select, segmented track or secondary button on this
    /// surface: controls are told apart by fill, not by an outline.
    pub fn field(self, colors: &Colors) -> Hsla {
        match self {
            Self::Desk => colors.bg_field_app,
            Self::Panel => colors.bg_field,
            Self::Raised => colors.bg_field_raised,
        }
    }

    /// The hover fill of a filled control on this surface.
    pub fn field_hover(self, colors: &Colors) -> Hsla {
        match self {
            Self::Desk => colors.field_hover_app,
            Self::Panel => colors.field_hover,
            Self::Raised => colors.field_hover_raised,
        }
    }

    /// The fill of a selected row in the focused panel (or the keyboard highlight in a menu).
    pub fn selection(self, colors: &Colors) -> Hsla {
        match self {
            Self::Desk | Self::Panel => colors.accent_subtle,
            Self::Raised => colors.accent_subtle_raised,
        }
    }
}

/// An interaction state a control can be told to show regardless of the pointer and focus.
///
/// Screens use [`Interaction::Pressed`] for a trigger whose popover is open; the
/// component gallery uses the others to show every state side by side.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Interaction {
    /// The pointer is over the control.
    Hovered,
    /// The control is held down, or its popover is open.
    Pressed,
    /// The control has keyboard focus (the focus ring shows).
    FocusVisible,
}

/// A persistent focus handle for a stateless component with id `id`, so it can take part in
/// Tab navigation and show a focus ring.
pub(crate) fn component_focus(id: &ElementId, window: &mut Window, cx: &mut App) -> FocusHandle {
    window
        .use_keyed_state(id.clone(), cx, |_, cx| cx.focus_handle().tab_stop(true))
        .read(cx)
        .clone()
}

/// Keeps keyboard focus where it is when the pointer presses `button`.
///
/// GPUI moves focus to a focusable element on mouse-down. A button is a Tab stop, so without
/// this a click would move focus onto it; when the click then removes the button (a toast's
/// action, a popover's choice, a banner's Continue) the focused element is gone and every
/// shortcut stops working. Buttons only take focus from the keyboard (Tab), as on other
/// desktops; a click acts and leaves the list or field the user was in focused. Preventing
/// the default also stops a focusable parent from taking focus for the same press.
pub(crate) fn keep_focus_on_press<E: InteractiveElement>(button: E) -> E {
    button.on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
}

/// Whether `handle` has focus that came from the keyboard, the only case that shows a ring.
pub(crate) fn is_focus_visible(handle: &FocusHandle, window: &Window) -> bool {
    handle.is_focused(window) && window.last_input_was_keyboard()
}

/// The keyboard focus ring: a 2 px `accent.focus` line outside the control with a 1 px gap,
/// its radius concentric with the control's `radius`. Add it as a child of a `relative()`
/// control whose border is `border` wide (absolute children are placed from inside the
/// border, so the ring steps out by it); it does not take part in layout or hit-testing.
pub(crate) fn focus_ring(radius: Pixels, border: Pixels, colors: &Colors) -> Div {
    let offset = -(metrics::FOCUS_RING_OFFSET + border);
    div()
        .absolute()
        .top(offset)
        .left(offset)
        .right(offset)
        .bottom(offset)
        .rounded(radius + metrics::FOCUS_RING_OFFSET)
        .border(metrics::FOCUS_RING_WIDTH)
        .border_color(colors.accent_focus)
}
