//! The reply field of a review thread: the conversation [`Composer`], keeping its unsent text
//! per thread across item switches and restarts (`DraftSlot::Reply`).
//!
//! The page holding the pending review passes [`reply_composers`] to
//! [`ReviewThreads::set_reply_field`](super::ReviewThreads::set_reply_field), with what to do
//! with a sent reply (add it to the pending review). This is the only place reply composers
//! are built, so every thread's reply keeps its draft the same way.

use std::rc::Rc;

use gpui::{AnyView, App, AppContext as _, Focusable as _, Window};
use lycoris_git::RemoteRepo;
use lycoris_state::{DraftItem, DraftSlot};

use super::ReplyField;
use crate::conversation::{Composer, ComposerEvent};

/// What to do with a reply sent from a thread: the thread's node id and the reply's text.
pub type ReplySend = Rc<dyn Fn(&str, String, &mut Window, &mut App)>;

/// Reply fields for the threads of pull request `number` of `repo`: a composer per thread,
/// focused when it opens, whose draft is kept under the thread; `send` gets what is sent.
pub fn reply_composers(repo: RemoteRepo, number: u64, send: ReplySend) -> ReplyField {
    Rc::new(move |thread: &str, window: &mut Window, cx: &mut App| {
        let thread = thread.to_owned();
        let composer = cx.new(|cx| {
            let mut composer = Composer::new(repo.clone(), window, cx);
            composer.keep_drafts(
                DraftItem::Pull(number),
                DraftSlot::Reply(thread.clone()),
                window,
                cx,
            );
            composer
        });
        let send = send.clone();
        window
            .subscribe(
                &composer,
                cx,
                move |_, event: &ComposerEvent, window, cx| {
                    let ComposerEvent::Submit { body, .. } = event;
                    send(&thread, body.clone(), window, cx);
                },
            )
            .detach();
        window.focus(&composer.focus_handle(cx), cx);
        AnyView::from(composer)
    })
}
