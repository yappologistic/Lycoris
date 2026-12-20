//! The tags feature's actions: creating a tag (from the switcher, the palette, or History with
//! a commit) and pushing the local tags.

use gpui::{Action, actions};
use lycoris_git::Oid;

actions!(
    tags,
    [
        /// Pushes every local tag to the default remote (`origin`, else the first one); tags
        /// the remote already has are left as they are.
        PushAll,
    ]
);

/// Copies the tag name `name` (a tagged commit's menu in History).
///
/// Dispatched in code only (it carries a name), so it cannot be built from a keymap file.
#[derive(Clone, Debug, Default, PartialEq, Eq, Action)]
#[action(namespace = tags, no_json)]
pub struct CopyTagName {
    /// The tag's short name (`v1.0`).
    pub name: String,
}

/// Deletes the local tag `name` in the active repository, with Undo (a tagged commit's menu
/// in History).
///
/// Dispatched in code only (it carries a name), so it cannot be built from a keymap file.
#[derive(Clone, Debug, Default, PartialEq, Eq, Action)]
#[action(namespace = tags, no_json)]
pub struct DeleteTag {
    /// The tag's short name (`v1.0`).
    pub name: String,
}

/// Opens the create-tag dialog for `target` ("Create tag here…" in History), or for `HEAD`
/// when `target` is `None`.
///
/// Dispatched in code only (it carries a commit), so it cannot be built from a keymap file.
#[derive(Clone, Debug, Default, PartialEq, Eq, Action)]
#[action(namespace = tags, no_json)]
pub struct CreateTag {
    /// The commit to tag; `None` for `HEAD`.
    pub target: Option<Oid>,
}
