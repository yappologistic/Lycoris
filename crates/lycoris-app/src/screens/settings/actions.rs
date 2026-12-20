//! The settings actions. Their palette entries are registered in [`super::init`].

use gpui::actions;

actions!(
    settings,
    [
        /// Shows the Settings screen.
        Show,
        /// Focuses the search field of the Settings screen, which filters every page.
        Search,
    ]
);
