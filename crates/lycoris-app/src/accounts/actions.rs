//! The accounts actions. Their palette entries are registered in [`super::init`].

use gpui::actions;

actions!(
    accounts,
    [
        /// Opens the sign-in dialog: the GitHub CLI session, a pasted token, or the device
        /// flow when a client ID is configured.
        SignIn,
        /// Opens or closes the sidebar's account menu: switch the active repository's
        /// account, add an account, sign out.
        ToggleAccountMenu,
    ]
);
