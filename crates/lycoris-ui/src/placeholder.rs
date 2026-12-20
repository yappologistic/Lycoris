//! What a region draws while it has no content to show: a loading spinner, an empty state or a
//! problem with nothing cached.
//!
//! Every such message goes through [`Placeholder`]. It fills the region it stands in for (a
//! list's body, a detail page, a tab, a pane) and centres its message there, horizontally and
//! vertically, at every window size. The message is a narrow column
//! ([`metrics::HELP_TEXT_WIDTH`]) centred with auto margins, so on a region shorter than the
//! message it starts at the top instead of spilling over the header above it. One component
//! for every screen keeps the placement from drifting screen by screen.
//!
//! Skeleton rows are not placeholders: they stand where the rows will be, in the content's own
//! column, so the content replaces them without moving.
//!
//! Tests find a placeholder by its selector (the debug selector) and its message by
//! `<selector>:content`, and compare their bounds.

use std::fmt;

use gpui::{
    AnyElement, App, ElementId, FocusHandle, InteractiveElement as _, IntoElement,
    ParentElement as _, RenderOnce, SharedString, Styled as _, Window, div,
    prelude::FluentBuilder as _,
};
use lycoris_theme::metrics;

use crate::Spinner;

/// The debug selector of a placeholder's message: `<selector>:content`.
pub fn placeholder_content_selector(selector: &str) -> String {
    format!("{selector}:content")
}

/// A region's stand-in for its content: fills the region and centres the message in it.
///
/// Build one with [`Placeholder::new`] around an [`crate::EmptyState`] (or any message), or
/// with [`Placeholder::spinner`] while something loads. A view whose key context lives on its
/// content passes its focus handle with [`Placeholder::track_focus`], so the context still
/// works while the placeholder shows.
#[derive(IntoElement)]
pub struct Placeholder {
    selector: SharedString,
    message: AnyElement,
    focus: Option<FocusHandle>,
}

impl Placeholder {
    /// A placeholder findable as `selector`, showing `message` (usually an
    /// [`crate::EmptyState`]).
    pub fn new(selector: impl Into<SharedString>, message: impl IntoElement) -> Self {
        Self {
            selector: selector.into(),
            message: message.into_any_element(),
            focus: None,
        }
    }

    /// A placeholder findable as `selector`, showing a spinner with the element id
    /// `spinner_id`. The spinner waits [`lycoris_theme::motion::LOADING_DELAY`] before it
    /// shows, so quick work flashes nothing; keep the id while the work runs.
    pub fn spinner(selector: impl Into<SharedString>, spinner_id: impl Into<ElementId>) -> Self {
        Self::new(selector, Spinner::new(spinner_id))
    }

    /// Tracks `focus` on the placeholder, for a view whose key context must work in every
    /// state, this one included.
    #[must_use]
    pub fn track_focus(mut self, focus: &FocusHandle) -> Self {
        self.focus = Some(focus.clone());
        self
    }
}

impl fmt::Debug for Placeholder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Placeholder")
            .field("selector", &self.selector)
            .finish_non_exhaustive()
    }
}

impl RenderOnce for Placeholder {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let selector = self.selector.to_string();
        let content = placeholder_content_selector(&selector);
        div()
            .debug_selector(move || selector)
            .when_some(self.focus, |region, focus| region.track_focus(&focus))
            // Fills a flex parent along its main axis and any parent across it.
            .flex_1()
            .size_full()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .p(metrics::EMPTY_STATE_INSET)
            .child(
                // Auto margins centre the message and, unlike `justify_center`, start it at
                // the top when the region is shorter than the message.
                div()
                    .debug_selector(move || content)
                    .m_auto()
                    .flex()
                    .flex_col()
                    .items_center()
                    .max_w(metrics::HELP_TEXT_WIDTH)
                    .child(self.message),
            )
    }
}
