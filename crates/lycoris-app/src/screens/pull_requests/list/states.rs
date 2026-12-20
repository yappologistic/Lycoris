//! The states only pull request lists show: signed out and no access. The Pull requests
//! screen and the dashboard share them; every other state (loading, empty, problems) is
//! [`crate::github_status`]'s.

use gpui::{AnyElement, App, IntoElement, Window};
use lycoris_ui::{Button, ButtonSize};

use crate::accounts::SignIn;
use crate::github_status::empty;

/// "Sign in to see pull requests." with Sign in.
pub(crate) fn signed_out(id: &'static str) -> AnyElement {
    empty(
        "pull-list-signed-out",
        "Sign in to see pull requests.",
        None,
        Some(
            Button::new(id, "Sign in")
                .size(ButtonSize::Sm)
                .on_click(|_, window: &mut Window, cx: &mut App| {
                    window.dispatch_action(Box::new(SignIn), cx);
                })
                .into_any_element(),
        ),
    )
}

/// The token cannot see `what` (a repository's pull requests, or searches).
pub(crate) fn no_access(what: &str) -> AnyElement {
    empty(
        "pull-list-no-access",
        format!("This account can't see {what}."),
        Some("Ask for access, or sign in with an account that has it.".to_owned()),
        None,
    )
}
