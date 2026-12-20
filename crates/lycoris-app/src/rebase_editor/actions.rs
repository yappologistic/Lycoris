//! The rebase editor's actions: opening it, setting a row's verb, moving rows, starting and
//! cancelling.

use std::borrow::Cow;

use gpui::private::schemars::{JsonSchema, Schema, SchemaGenerator};
use gpui::{Action, actions};
use serde::Deserialize;

actions!(
    rebase_editor,
    [
        /// Keeps the selected commit as it is, then selects the next row.
        Pick,
        /// Gives the selected commit a new message, edited below the list.
        Reword,
        /// Stops after the selected commit so it can be amended, then selects the next row.
        Edit,
        /// Melds the selected commit into the one above it, keeping both messages, then
        /// selects the next row.
        Squash,
        /// Melds the selected commit into the one above it, dropping its message, then selects
        /// the next row.
        Fixup,
        /// Leaves the selected commit out, then selects the next row.
        Drop,
        /// Moves the selected commit up one row (earlier in the history).
        MoveUp,
        /// Moves the selected commit down one row (later in the history).
        MoveDown,
        /// Carries out the plan.
        Start,
        /// Closes the editor without changing anything.
        Cancel,
    ]
);

/// Which commits the editor opens with: those above `base` on the current branch.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EditBase {
    /// The commits not on the branch's upstream (the upstream's tip must be in the branch's
    /// history).
    #[default]
    Upstream,
    /// The commits above this commit (a full object id): "Edit history from here…" on a
    /// commit passes its parent.
    Above(String),
    /// The whole history, down to the root commit.
    Root,
}

/// Opens the rebase editor for the active repository's current branch.
#[expect(
    clippy::unsafe_derive_deserialize,
    reason = "the unsafe code is in the methods GPUI's `Action` derive adds, not in the data"
)]
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Action)]
#[action(namespace = rebase_editor)]
#[serde(default, deny_unknown_fields)]
pub struct Open {
    /// Where the edited range starts.
    pub base: EditBase,
}

/// Keymap files bind this action without parameters, so its schema accepts anything; GPUI
/// needs the trait to describe actions with data.
impl JsonSchema for Open {
    fn schema_name() -> Cow<'static, str> {
        "Open".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        Schema::default()
    }
}
