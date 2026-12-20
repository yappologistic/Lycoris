//! The operations feature's actions: controlling the operation in progress and merging another
//! branch into the current one.

use std::borrow::Cow;

use gpui::private::schemars::{JsonSchema, Schema, SchemaGenerator};
use gpui::{Action, actions};
use serde::Deserialize;

actions!(
    operations,
    [
        /// Goes on with the merge, rebase, cherry-pick or revert in progress once its conflicts
        /// are resolved (or after an `edit` stop or a failed commit).
        Continue,
        /// Drops the commit the rebase, cherry-pick or revert stopped at and goes on.
        Skip,
        /// Abandons the operation in progress and returns to where it started.
        Abort,
    ]
);

/// Merges a branch into the current one: opens the branch picker with its preview,
/// with `branch` selected when given (a local branch such as `main`, or a remote-tracking
/// branch such as `origin/main`). Ctrl+Shift+M opens it with nothing selected.
#[expect(
    clippy::unsafe_derive_deserialize,
    reason = "the unsafe code is in the methods GPUI's `Action` derive adds, not in the data"
)]
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Action)]
#[action(namespace = operations)]
#[serde(default, deny_unknown_fields)]
pub struct MergeIntoCurrent {
    /// The branch to select, by the name the branch list shows.
    pub branch: Option<String>,
}

/// Keymap files bind this action without parameters, so its schema accepts anything; GPUI
/// needs the trait to describe actions with data.
impl JsonSchema for MergeIntoCurrent {
    fn schema_name() -> Cow<'static, str> {
        "MergeIntoCurrent".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        Schema::default()
    }
}
