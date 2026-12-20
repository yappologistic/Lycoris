//! Actions and default key bindings of keyboard-navigable lists: menus, selects and the
//! command palette.
//!
//! The actions are named `menu::*` in keymaps and bound in the `Menu` key context, so a view
//! that sets `key_context("Menu")` on its list (or on a field that drives a list) gets ↑/↓,
//! Home/End, Page Up/Down, Enter and Esc. A view that holds a [`TextInput`] can leave Enter
//! and Esc to the field's own events and handle only the movement actions.
//!
//! [`TextInput`]: crate::TextInput

use gpui::{KeyBinding, actions};

actions!(
    menu,
    [
        /// Moves the highlight to the next item.
        SelectNext,
        /// Moves the highlight to the previous item.
        SelectPrevious,
        /// Moves the highlight to the first item.
        SelectFirst,
        /// Moves the highlight to the last item.
        SelectLast,
        /// Activates the highlighted item.
        Confirm,
        /// Closes the menu.
        Cancel,
    ]
);

/// The default bindings in the `Menu` context.
pub(crate) fn bindings() -> Vec<KeyBinding> {
    let context = Some("Menu");
    vec![
        KeyBinding::new("down", SelectNext, context),
        KeyBinding::new("up", SelectPrevious, context),
        KeyBinding::new("home", SelectFirst, context),
        KeyBinding::new("pageup", SelectFirst, context),
        KeyBinding::new("end", SelectLast, context),
        KeyBinding::new("pagedown", SelectLast, context),
        KeyBinding::new("enter", Confirm, context),
        KeyBinding::new("escape", Cancel, context),
    ]
}
