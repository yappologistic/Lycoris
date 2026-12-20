//! [`SubmitReviewPanel`]: finishing a review. The summary, the choice of
//! Comment, Approve or Request changes, Submit review (Ctrl+Shift+Enter) and Discard review.
//!
//! - **Pending comments** live on GitHub in the viewer's pending review
//!   ([`PendingReview`]), so they survive a restart; the panel counts them.
//! - **Submit** sends the pending review as one review with the summary exactly as typed
//!   (trailing whitespace trimmed), or a review without comments when there is none. The
//!   button reads "Submitting…" in the same frame and stays so until GitHub answers. A refusal
//!   shows under the buttons in words, and the summary stays.
//! - **The summary is a draft** ([`DraftSlot::ReviewSummary`]): kept per pull request
//!   in the [`DraftStore`](lycoris_state::DraftStore), shown again in the first frame after a
//!   restart, cleared once the review is submitted or discarded.
//! - **Discard review** removes the pending review and its comments from GitHub; the list
//!   drops them at once, and the summary goes with them.

use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString, Styled as _,
    Subscription, Window, actions, div, prelude::FluentBuilder as _,
};
use lycoris_git::RemoteRepo;
use lycoris_github::ReviewEvent;
use lycoris_state::{
    Draft, DraftItem, DraftKey, DraftSlot, GitHubDraftKey, PendingReview, PendingReviewEvent,
};
use lycoris_theme::ActiveTheme as _;
use lycoris_ui::{Button, Radio, StyledExt as _, TextArea, TextAreaEvent};

use crate::AppState;
use crate::commands::{Availability, Category, Command, CommandRegistry};

actions!(
    review,
    [
        /// Submits the pending review with the chosen verdict and summary (Ctrl+Shift+Enter
        /// in the submit panel).
        SubmitReview,
        /// Discards the pending review and its comments.
        DiscardReview,
        /// Opens the panel that finishes the review (`R` in an open pull request): what
        /// the header's "Review changes" button opens.
        OpenReview,
    ]
);

/// The header button's and the palette's name for [`OpenReview`].
pub const REVIEW_CHANGES: &str = "Review changes";

/// Registers the submit panel's commands.
pub fn init(cx: &mut App) {
    for command in [
        Command::new(SubmitReview, "Submit review", Category::PullRequests)
            .synonyms(&["finish review", "approve", "request changes"])
            .available(Availability::InFocus),
        Command::new(DiscardReview, "Discard review", Category::PullRequests)
            .synonyms(&["delete pending review", "cancel review"])
            .available(Availability::InFocus),
        Command::new(OpenReview, REVIEW_CHANGES, Category::PullRequests)
            .synonyms(&[
                "start review",
                "finish your review",
                "approve",
                "request changes",
            ])
            .available(Availability::InFocus),
    ] {
        CommandRegistry::register(command, cx);
    }
}

/// The key context of the panel, where Ctrl+Shift+Enter submits.
pub const SUBMIT_CONTEXT: &str = "ReviewSubmit";

/// What the panel tells its owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubmitReviewEvent {
    /// GitHub took the review as this verdict.
    Submitted(ReviewEvent),
    /// The pending review was discarded.
    Discarded,
}

/// The panel that finishes the viewer's review of one pull request.
pub struct SubmitReviewPanel {
    focus: FocusHandle,
    pending: Entity<PendingReview>,
    summary: Entity<TextArea>,
    verdict: ReviewEvent,
    error: Option<SharedString>,
    /// Where the summary is kept; `None` while signed out of the host.
    draft: Option<DraftKey>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<SubmitReviewEvent> for SubmitReviewPanel {}

impl std::fmt::Debug for SubmitReviewPanel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SubmitReviewPanel")
            .field("verdict", &self.verdict)
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

impl SubmitReviewPanel {
    /// The panel for pull request `number` of `repo`, whose pending review is `pending`. A
    /// summary kept from before shows at once.
    pub fn new(
        repo: &RemoteRepo,
        number: u64,
        pending: Entity<PendingReview>,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let summary = cx.new(|cx| {
            TextArea::new(cx)
                .placeholder("Leave a comment (optional)")
                .rows(4, 12)
        });
        let state = AppState::global(cx);
        let draft = state
            .session
            .read(cx)
            .account_for_repo(repo)
            .map(|account| {
                DraftKey::GitHub(GitHubDraftKey {
                    account: account.key.clone(),
                    repo: repo.clone(),
                    item: DraftItem::Pull(number),
                    slot: DraftSlot::ReviewSummary,
                })
            });
        if let Some(body) = draft
            .as_ref()
            .and_then(|key| state.drafts.read(cx).get(key))
            .and_then(Draft::body)
            .map(str::to_owned)
        {
            summary.update(cx, |summary, cx| summary.set_text(&body, cx));
        }
        let subscriptions = vec![
            cx.subscribe(&summary, |this, _, event: &TextAreaEvent, cx| {
                if *event == TextAreaEvent::Changed {
                    this.error = None;
                    this.keep_summary(cx);
                    cx.notify();
                }
            }),
            cx.subscribe(&pending, Self::on_pending_event),
            cx.observe(&pending, |_, _, cx| cx.notify()),
        ];
        Self {
            focus: cx.focus_handle(),
            pending,
            summary,
            verdict: ReviewEvent::Comment,
            error: None,
            draft,
            _subscriptions: subscriptions,
        }
    }

    /// The summary field.
    pub fn summary_field(&self) -> &Entity<TextArea> {
        &self.summary
    }

    /// The verdict chosen.
    pub fn verdict(&self) -> ReviewEvent {
        self.verdict
    }

    /// Chooses the verdict.
    pub fn set_verdict(&mut self, verdict: ReviewEvent, cx: &mut Context<'_, Self>) {
        self.verdict = verdict;
        cx.notify();
    }

    /// The message under the buttons after a refusal.
    pub fn error(&self) -> Option<&SharedString> {
        self.error.as_ref()
    }

    /// Submits the review; the panel reads "Submitting…" at once.
    pub fn submit(&mut self, cx: &mut Context<'_, Self>) {
        let body = self.summary.read(cx).text().to_owned();
        let verdict = self.verdict;
        let result = self
            .pending
            .update(cx, |pending, cx| pending.submit(verdict, &body, cx));
        self.error = result.err().map(|error| error.to_string().into());
        cx.notify();
    }

    /// Discards the pending review and its comments.
    pub fn discard(&mut self, cx: &mut Context<'_, Self>) {
        let result = self.pending.update(cx, PendingReview::discard);
        self.error = result.err().map(|error| error.to_string().into());
        cx.notify();
    }

    fn keep_summary(&self, cx: &mut Context<'_, Self>) {
        let Some(key) = self.draft.clone() else {
            return;
        };
        let text = self.summary.read(cx).text().to_owned();
        let store = AppState::global(cx).drafts.clone();
        store.update(cx, |store, cx| store.set(key, Draft::text(text), cx));
    }

    /// The review was sent or thrown away: its summary goes, from the field and the drafts.
    fn forget_summary(&self, cx: &mut Context<'_, Self>) {
        if let Some(key) = &self.draft {
            let store = AppState::global(cx).drafts.clone();
            store.update(cx, |store, cx| store.clear(key, cx));
        }
        self.summary
            .update(cx, |summary, cx| summary.set_text("", cx));
    }

    fn on_pending_event(
        &mut self,
        _: Entity<PendingReview>,
        event: &PendingReviewEvent,
        cx: &mut Context<'_, Self>,
    ) {
        match event {
            PendingReviewEvent::Submitted(verdict) => {
                self.forget_summary(cx);
                self.verdict = ReviewEvent::Comment;
                self.error = None;
                cx.emit(SubmitReviewEvent::Submitted(*verdict));
            }
            PendingReviewEvent::Discarded => {
                self.forget_summary(cx);
                self.error = None;
                cx.emit(SubmitReviewEvent::Discarded);
            }
            PendingReviewEvent::Failed(error) => {
                self.error = Some(error.to_string().into());
            }
            // The reply goes back under its thread (the detail does that), a comment on
            // lines under its lines (the Files tab does that).
            PendingReviewEvent::ReplyFailed { .. }
            | PendingReviewEvent::ReplyUnsure { .. }
            | PendingReviewEvent::CommentFailed { .. }
            | PendingReviewEvent::CommentUnsure { .. }
            | PendingReviewEvent::Commented(_) => {}
        }
        cx.notify();
    }

    fn render_verdicts(&self, submitting: bool, cx: &mut Context<'_, Self>) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .gap_1()
            .children(ReviewEvent::ALL.into_iter().map(|verdict| {
                let id = format!("review-verdict-{}", verdict.graphql_name());
                // Tests click a verdict by this debug selector (a radio row records none).
                let selector = id.clone();
                div().debug_selector(move || selector).child(
                    Radio::new(SharedString::from(id), verdict == self.verdict)
                        .label(verdict.label())
                        .disabled(submitting)
                        .on_select({
                            let view = cx.entity().downgrade();
                            move |_, cx| {
                                view.update(cx, |this, cx| this.set_verdict(verdict, cx))
                                    .ok();
                            }
                        }),
                )
            }))
            .into_any_element()
    }
}

/// The submit button's words: "Submitting…" from the click until GitHub answers.
pub fn submit_label(submitting: Option<ReviewEvent>) -> &'static str {
    match submitting {
        Some(_) => "Submitting…",
        None => "Submit review",
    }
}

/// "1 pending comment", "3 pending comments", or nothing for none.
pub fn pending_count_text(count: usize) -> Option<String> {
    match count {
        0 => None,
        1 => Some("1 pending comment".to_owned()),
        count => Some(format!("{count} pending comments")),
    }
}

impl Focusable for SubmitReviewPanel {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.summary.focus_handle(cx)
    }
}

impl Render for SubmitReviewPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let pending = self.pending.read(cx);
        let submitting = pending.submitting();
        let count = pending.comment_count(cx);
        let has_review = pending.has_review(cx);
        let theme = cx.theme();
        let (colors, typography) = (theme.colors, theme.typography.clone());
        div()
            .id("review-submit")
            .track_focus(&self.focus)
            .key_context(SUBMIT_CONTEXT)
            .on_action(cx.listener(|this, _: &SubmitReview, _, cx| this.submit(cx)))
            .on_action(cx.listener(|this, _: &DiscardReview, _, cx| this.discard(cx)))
            .flex()
            .flex_col()
            .gap_3()
            .p_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .type_style(typography.md_medium())
                            .text_color(colors.text_primary)
                            .child("Finish your review"),
                    )
                    .when_some(pending_count_text(count), |row, text| {
                        row.child(
                            div()
                                .type_style(typography.sm())
                                .text_color(colors.text_secondary)
                                .child(text),
                        )
                    }),
            )
            .child(self.summary.clone())
            .child(self.render_verdicts(submitting.is_some(), cx))
            .when_some(self.error.clone(), |panel, error| {
                panel.child(
                    div()
                        .type_style(typography.sm())
                        .text_color(colors.danger)
                        .child(error),
                )
            })
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .when(has_review, |row| {
                        row.child(
                            Button::new("review-discard", "Discard review")
                                .ghost()
                                .disabled(submitting.is_some())
                                .on_click(cx.listener(|this, _, _, cx| this.discard(cx))),
                        )
                    })
                    .child(
                        Button::new("review-submit-button", submit_label(submitting))
                            .primary()
                            .loading(submitting.is_some())
                            .disabled(submitting.is_some())
                            .tooltip("Submit review", Some("Ctrl+Shift+Enter".into()))
                            .on_click(cx.listener(|this, _, _, cx| this.submit(cx))),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_words_follow_the_state() {
        assert_eq!(submit_label(None), "Submit review");
        assert_eq!(submit_label(Some(ReviewEvent::Approve)), "Submitting…");
        assert_eq!(pending_count_text(0), None);
        assert_eq!(pending_count_text(1).as_deref(), Some("1 pending comment"));
        assert_eq!(pending_count_text(3).as_deref(), Some("3 pending comments"));
    }
}
