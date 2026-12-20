//! "Dismiss review…": a maintainer sets a submitted approval or change request aside, with
//! the message GitHub requires and shows in the review's place.
//!
//! The review's More menu offers it to a viewer with write access
//! ([`Timeline::set_can_dismiss_reviews`]). Dismiss stays off until the message holds text;
//! Enter sends from the field, Esc cancels. The dialog only asks: the timeline emits
//! [`TimelineEvent::DismissReview`], and the screen sends the write (`PullChange::DismissReview`
//! in `lycoris-state`), which shows the review dismissed at once and brings it back if
//! GitHub refuses.

use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable, IntoElement, ParentElement as _,
    Render, Styled as _, Subscription, WeakEntity, Window, div,
};
use lycoris_github::ReviewState;
use lycoris_theme::ActiveTheme as _;
use lycoris_ui::{Button, Dialog, StyledExt as _, Surface, TextInput};

use super::{Timeline, TimelineEvent};
use crate::Shell;
use crate::shell::{close_dialog, dialog_handler};

/// Opens the dialog for the review `review` (node id) by `login`, whose verdict is `state`;
/// its answer goes to `timeline`.
pub(crate) fn open(
    timeline: WeakEntity<Timeline>,
    review: String,
    login: String,
    state: ReviewState,
    window: &mut Window,
    cx: &mut App,
) {
    Shell::open_dialog(window, cx, move |window, cx| {
        DismissReviewDialog::new(timeline, review, login, state, window, cx)
    });
}

/// The dialog.
pub struct DismissReviewDialog {
    timeline: WeakEntity<Timeline>,
    review: String,
    login: String,
    state: ReviewState,
    field: Entity<TextInput>,
    /// Redraws as the message is typed, so Dismiss turns on and off with it.
    _typing: Subscription,
}

impl std::fmt::Debug for DismissReviewDialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DismissReviewDialog")
            .field("review", &self.review)
            .field("login", &self.login)
            .finish_non_exhaustive()
    }
}

impl DismissReviewDialog {
    fn new(
        timeline: WeakEntity<Timeline>,
        review: String,
        login: String,
        state: ReviewState,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let field = cx.new(|cx| {
            TextInput::new(window, cx)
                .surface(Surface::Raised)
                .placeholder("Why the review no longer applies")
        });
        field.focus_handle(cx).focus(window, cx);
        let typing = cx.observe(&field, |_, _, cx| cx.notify());
        DismissReviewDialog {
            timeline,
            review,
            login,
            state,
            field,
            _typing: typing,
        }
    }

    /// The message field.
    pub fn field(&self) -> &Entity<TextInput> {
        &self.field
    }

    /// The message as it will be sent: the field's text, trimmed.
    fn message(&self, cx: &App) -> String {
        self.field.read(cx).text().trim().to_owned()
    }

    /// Dismisses the review with the message and closes; does nothing while the message is
    /// empty (GitHub requires one).
    pub fn dismiss(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let message = self.message(cx);
        if message.is_empty() {
            return;
        }
        let review = self.review.clone();
        self.timeline
            .update(cx, |_, cx| {
                cx.emit(TimelineEvent::DismissReview { review, message });
            })
            .ok();
        close_dialog(window, cx);
    }
}

impl Focusable for DismissReviewDialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.field.focus_handle(cx)
    }
}

impl Render for DismissReviewDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let verdict = match self.state {
            ReviewState::ChangesRequested => "change request no longer blocks merging",
            _ => "approval no longer counts toward merging",
        };
        let note = div()
            .type_style(theme.typography.sm())
            .text_color(theme.colors.text_tertiary)
            .child(format!(
                "{}\u{2019}s {verdict}. GitHub shows this message in its place.",
                self.login
            ));
        let ready = !self.message(cx).is_empty();
        Dialog::new("review-dismiss", "Dismiss review")
            .on_confirm(dialog_handler(cx, Self::dismiss))
            .on_cancel(close_dialog)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(self.field.clone())
                    .child(note),
            )
            .footer(
                Button::new("review-dismiss-cancel", "Cancel")
                    .ghost()
                    .on_click(|_, window, cx| close_dialog(window, cx)),
            )
            .footer(
                Button::new("review-dismiss-confirm", "Dismiss review")
                    .primary()
                    .disabled(!ready)
                    .on_click(cx.listener(|this, _, window, cx| this.dismiss(window, cx))),
            )
    }
}
