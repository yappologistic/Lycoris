//! The composer's side of saved replies: reading them at idle after the first focus, and
//! the picker (Ctrl+.) whose chosen reply goes in at the caret. See
//! [`saved_reply_picker`](crate::conversation::saved_reply_picker) for the rules.

use gpui::{AppContext as _, Context, Entity, Focusable as _, Subscription, Task, Window};
use lycoris_store::AccountKey;

use super::{Composer, RevealComposer};
use crate::AppState;
use crate::conversation::InsertSavedReply;
use crate::conversation::saved_reply_picker::{
    self, READ_DELAY, SavedReplyPicker, SavedReplyPickerEvent,
};

/// What the composer keeps for saved replies.
#[derive(Default)]
pub(super) struct Replies {
    /// The open picker and the subscription to its events.
    picker: Option<(Entity<SavedReplyPicker>, Subscription)>,
    /// Whether this composer already asked for the idle read.
    asked: bool,
    /// The wait before the idle read; dropped with the composer.
    read: Option<Task<()>>,
}

impl Replies {
    /// The open picker, for drawing.
    pub(super) fn picker(&self) -> Option<&Entity<SavedReplyPicker>> {
        self.picker.as_ref().map(|(picker, _)| picker)
    }
}

impl Composer {
    /// The account whose saved replies this composer offers: the one the repository's
    /// requests use.
    fn replies_account(&self, cx: &Context<'_, Self>) -> Option<AccountKey> {
        cx.try_global::<AppState>()?
            .session
            .read(cx)
            .account_for_repo(&self.repo)
            .map(|account| account.key.clone())
    }

    /// The first time the composer's text is focused: reads the account's saved replies
    /// [`READ_DELAY`] later, unless this run already did. Nothing is sent in the frame of
    /// the focus.
    pub(super) fn read_replies_when_idle(&mut self, cx: &mut Context<'_, Self>) {
        if std::mem::replace(&mut self.replies.asked, true) {
            return;
        }
        let (Some(account), Some(model)) =
            (self.replies_account(cx), saved_reply_picker::model(cx))
        else {
            return;
        };
        let wait = cx.background_executor().timer(READ_DELAY);
        self.replies.read = Some(cx.spawn(async move |_, cx| {
            wait.await;
            model.update(cx, |model, cx| model.load(&account, cx));
        }));
    }

    /// Ctrl+. (`InsertSavedReply`): opens the saved-reply picker over the composer, after
    /// asking the page to scroll the composer into view (`RevealComposer`); a second press
    /// closes it.
    pub fn on_insert_saved_reply(
        &mut self,
        _: &InsertSavedReply,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.locked.is_some() {
            return;
        }
        if self.replies.picker.is_some() {
            self.close_reply_picker(window, cx);
            return;
        }
        self.close_completion(cx);
        let account = self.replies_account(cx);
        let picker = cx.new(|cx| SavedReplyPicker::new(account, window, cx));
        let subscription = cx.subscribe_in(
            &picker,
            window,
            |this, _, event: &SavedReplyPickerEvent, window, cx| match event {
                SavedReplyPickerEvent::Chose(reply) => {
                    this.close_reply_picker(window, cx);
                    this.insert_at_caret(&reply.body, window, cx);
                }
                SavedReplyPickerEvent::Dismissed => this.close_reply_picker(window, cx),
            },
        );
        picker.focus_handle(cx).focus(window, cx);
        self.replies.picker = Some((picker, subscription));
        // The picker is drawn anchored to the composer: bring the composer into view first.
        cx.emit(RevealComposer);
        cx.notify();
    }

    /// Closes the picker and gives the focus back to the text.
    fn close_reply_picker(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.replies.picker.take().is_some() {
            self.editor.focus_handle(cx).focus(window, cx);
            cx.notify();
        }
    }

    /// Replaces the selection with `text` and puts the caret after it: one undo step.
    pub(super) fn insert_at_caret(
        &mut self,
        text: &str,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.editor.update(cx, |editor, cx| {
            let selection = editor.selection();
            let caret = selection.start + text.len();
            editor.replace_range(selection, text, caret..caret, window, cx);
        });
    }
}
