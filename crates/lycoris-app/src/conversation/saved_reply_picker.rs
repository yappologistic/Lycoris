//! `SavedReplyPicker`: the composer's list of the account's saved replies (Ctrl+.), a
//! filter field over their titles; Enter or a click hands the chosen one to the composer,
//! which inserts its text at the caret.
//!
//! The replies come from the app's one [`SavedReplies`] model (`model`): read from GitHub
//! once per account per run, at idle after the first composer was focused
//! ([`READ_DELAY`]), and kept in memory. The picker therefore draws its rows in the frame
//! it opens and asks nothing; opened before that read (or after it failed) it asks at once
//! and says "Loading…" until the answer is in. Saved replies cannot be created or changed
//! through GitHub's API, so the picker only reads; they are edited in GitHub's settings.

use std::sync::Arc;
use std::time::Duration;

use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable, Global,
    InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, Render, SharedString,
    Subscription, Window, div,
};
use lycoris_github::SavedReply;
use lycoris_state::{SavedReplies, SavedRepliesState};
use lycoris_store::AccountKey;
use lycoris_ui::{TextInput, TextInputEvent, text_actions};

use super::pickers::{Choice, Highlight, filter_field, frame, matches, move_highlight};
use crate::AppState;

/// How long after a composer is first focused the account's saved replies are read: long
/// enough that the request never competes with opening the conversation.
pub const READ_DELAY: Duration = Duration::from_secs(2);

/// The longest first line shown under a reply's title, in characters.
const PREVIEW_CHARS: usize = 80;

/// The app's one [`SavedReplies`] model.
struct Model(Entity<SavedReplies>);

impl Global for Model {}

/// The saved replies model, made over the session the first time it is asked for. `None`
/// before the app's state exists.
pub(super) fn model(cx: &mut App) -> Option<Entity<SavedReplies>> {
    if let Some(model) = cx.try_global::<Model>() {
        return Some(model.0.clone());
    }
    let session = cx.try_global::<AppState>()?.session.clone();
    let model = cx.new(|_| SavedReplies::new(session));
    cx.set_global(Model(model.clone()));
    Some(model)
}

/// What a [`SavedReplyPicker`] reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum SavedReplyPickerEvent {
    /// This reply was chosen; the picker is done.
    Chose(SavedReply),
    /// Esc or a click outside.
    Dismissed,
}

/// The list of one account's saved replies (module docs).
pub(super) struct SavedReplyPicker {
    /// Whose replies; `None` when the repository's host has no account.
    account: Option<AccountKey>,
    replies: Option<Entity<SavedReplies>>,
    input: Entity<TextInput>,
    highlight: Highlight,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<SavedReplyPickerEvent> for SavedReplyPicker {}

impl std::fmt::Debug for SavedReplyPicker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SavedReplyPicker")
            .field("account", &self.account)
            .finish_non_exhaustive()
    }
}

impl SavedReplyPicker {
    /// A picker over `account`'s saved replies. Reads them now when this run has not yet
    /// (or the read failed); otherwise sends nothing.
    pub(super) fn new(
        account: Option<AccountKey>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let input = filter_field("Filter saved replies", window, cx);
        let mut subscriptions =
            vec![
                cx.subscribe_in(&input, window, |this: &mut Self, _, event, _, cx| {
                    if *event == TextInputEvent::Changed {
                        this.highlight.reset();
                        cx.notify();
                    }
                }),
            ];
        let replies = model(cx);
        if let Some(replies) = &replies {
            subscriptions.push(cx.observe(replies, |_, _, cx| cx.notify()));
            if let Some(account) = &account {
                replies.update(cx, |replies, cx| replies.retry(account, cx));
            }
        }
        Self {
            account,
            replies,
            input,
            highlight: Highlight::default(),
            _subscriptions: subscriptions,
        }
    }

    fn state(&self, cx: &App) -> SavedRepliesState {
        match (&self.replies, &self.account) {
            (Some(replies), Some(account)) => replies.read(cx).state(account),
            _ => SavedRepliesState::Failed,
        }
    }

    /// The replies whose title or text contains what was typed, in GitHub's order.
    fn rows(&self, cx: &App) -> Vec<SavedReply> {
        let SavedRepliesState::Read(replies) = self.state(cx) else {
            return Vec::new();
        };
        let query = self.input.read(cx).text().trim().to_lowercase();
        filtered(&replies, &query)
    }

    fn choose(&mut self, index: usize, _: &mut Window, cx: &mut Context<'_, Self>) {
        if let Some(reply) = self.rows(cx).into_iter().nth(index) {
            cx.emit(SavedReplyPickerEvent::Chose(reply));
        }
    }

    /// What stands in place of the rows when there are none.
    fn empty_text(&self, cx: &App) -> SharedString {
        if self.account.is_none() {
            return "Sign in to use saved replies.".into();
        }
        match self.state(cx) {
            SavedRepliesState::Unread | SavedRepliesState::Reading => "Loading…".into(),
            SavedRepliesState::Failed => "Couldn't load saved replies.".into(),
            SavedRepliesState::Read(replies) if replies.is_empty() => {
                "No saved replies. Add them in your GitHub settings.".into()
            }
            SavedRepliesState::Read(_) => "No saved reply matches.".into(),
        }
    }
}

/// `replies` narrowed to those whose title or text contains `query` (lower case).
fn filtered(replies: &Arc<[SavedReply]>, query: &str) -> Vec<SavedReply> {
    replies
        .iter()
        .filter(|reply| matches(&reply.title, query) || matches(&reply.body, query))
        .cloned()
        .collect()
}

/// The first line of a reply with text on it, shortened to [`PREVIEW_CHARS`].
fn preview(body: &str) -> SharedString {
    let line = body
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    let mut shown: String = line.chars().take(PREVIEW_CHARS).collect();
    if line.chars().count() > PREVIEW_CHARS {
        shown.push('…');
    }
    shown.into()
}

impl Focusable for SavedReplyPicker {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.focus_handle(cx)
    }
}

impl Render for SavedReplyPicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let rows = self.rows(cx);
        let count = rows.len();
        let empty = Some(self.empty_text(cx));
        let choices: Vec<Choice> = rows
            .into_iter()
            .map(|reply| Choice {
                id: format!("saved-reply-{}", reply.id).into(),
                leading: None,
                secondary: Some(preview(&reply.body)),
                label: reply.title.into(),
                checked: false,
            })
            .collect();
        self.highlight.follow(&choices);
        div()
            .on_action(
                cx.listener(|this: &mut Self, _: &text_actions::Confirm, window, cx| {
                    if let Some(index) = this.highlight.index() {
                        this.choose(index, window, cx);
                    }
                }),
            )
            .on_action(cx.listener(|_, _: &text_actions::Cancel, _, cx| {
                cx.emit(SavedReplyPickerEvent::Dismissed);
            }))
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                if move_highlight(event, &mut this.highlight, count) {
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .on_mouse_down_out(cx.listener(|_, _, _, cx| {
                cx.emit(SavedReplyPickerEvent::Dismissed);
            }))
            .child(frame(
                "saved-reply-picker",
                "Saved replies",
                &self.input,
                choices,
                &self.highlight,
                empty,
                |this: &mut Self, index, window, cx| this.choose(index, window, cx),
                cx,
            ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(title: &str, body: &str) -> SavedReply {
        SavedReply {
            id: title.to_owned(),
            title: title.to_owned(),
            body: body.to_owned(),
        }
    }

    #[test]
    fn the_filter_reads_titles_and_text_and_keeps_the_order() {
        let replies: Arc<[SavedReply]> = vec![
            reply("Needs a reproduction", "Could you add the steps?"),
            reply("Duplicate", "Duplicate of #"),
            reply("Thanks", "Merged; reproduction no longer needed."),
        ]
        .into();
        let titles = |query: &str| -> Vec<String> {
            filtered(&replies, query)
                .into_iter()
                .map(|reply| reply.title)
                .collect()
        };
        assert_eq!(titles("").len(), 3);
        assert_eq!(titles("reproduction"), ["Needs a reproduction", "Thanks"]);
        assert_eq!(titles("duplicate of"), ["Duplicate"]);
        assert_eq!(titles("nothing like it"), Vec::<String>::new());
    }

    #[test]
    fn the_preview_is_the_first_line_with_text_and_ends_in_an_ellipsis_when_cut() {
        assert_eq!(preview("\n\n  Thanks!  \nMore").as_ref(), "Thanks!");
        assert_eq!(preview("").as_ref(), "");
        let long = "é".repeat(PREVIEW_CHARS + 5);
        let shown = preview(&long);
        assert_eq!(shown.chars().count(), PREVIEW_CHARS + 1);
        assert!(shown.ends_with('…'));
    }
}
