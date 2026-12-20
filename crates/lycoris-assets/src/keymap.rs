//! The default keymap, embedded as text.
//!
//! The file is `assets/keymap/default.toml`. `lycoris-app` parses it, resolves each action
//! name, and merges it with the user's `keymap.toml`. This crate only carries the bytes.

/// The default key bindings in the keymap TOML format (`[[binding]]` entries with `keys`,
/// `action` and an optional `context`).
pub fn default_keymap() -> &'static str {
    include_str!("../../../assets/keymap/default.toml")
}
