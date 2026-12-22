//! The stash "Stash changes" left behind, offered back.
//!
//! Switching away with "Stash changes" (the switch dialog, or the setting) stashes the
//! branch's changes as `lycoris: auto-stash on <branch>` (`Repository::checkout`). Nothing
//! showed that stash again: someone returning to the branch saw it clean. Now a switch back
//! to that branch posts one quiet notice, "Your changes on `<branch>` are in a stash", with
//! [`RESTORE_STASH`], which pops the newest such stash (recorded for Undo, as the Stashes
//! screen pops). No new element: the notice centre's own toast.

use std::collections::HashMap;

use bstr::ByteSlice as _;
use gpui::{App, AppContext as _, Entity, Global};
use lycoris_git::{CheckoutOutcome, Oid};
use lycoris_state::{JobOutcome, NewNotice, Notice, NoticeAction, NoticeId, RepositoryModel};

use crate::AppState;
use crate::notices::{self, HandlerKind};

/// The button of the notice: pops the branch's stash.
pub const RESTORE_STASH: &str = "Restore stash";

/// The stash each showing notice restores.
#[derive(Default)]
struct Offers(HashMap<NoticeId, (Entity<RepositoryModel>, Oid)>);

impl Global for Offers {}

/// Registers [`RESTORE_STASH`].
pub(crate) fn init(cx: &mut App) {
    notices::register(
        HandlerKind::Custom(RESTORE_STASH.into()),
        |notice, action, _, cx| {
            if matches!(action, NoticeAction::Custom(_)) {
                restore(notice, cx);
            }
        },
        cx,
    );
}

/// The message `Repository::checkout` stashes `branch`'s changes under, as git records it
/// after "On <branch>: ".
fn auto_stash_message(branch: &str) -> String {
    format!("lycoris: auto-stash on {branch}")
}

/// After a switch, offers the stash "Stash changes" made when the user left the branch now
/// checked out, if there is one.
pub(crate) fn offer_on_return(
    model: &Entity<RepositoryModel>,
    outcome: &JobOutcome<CheckoutOutcome>,
    cx: &mut App,
) {
    if !matches!(outcome.value, CheckoutOutcome::Switched) {
        return;
    }
    let Some(branch) = outcome
        .head
        .as_ref()
        .and_then(|head| head.branch_name())
        .map(|name| name.to_str_lossy().into_owned())
    else {
        return;
    };
    let Some(repository) = model.read(cx).repository().cloned() else {
        return;
    };
    let wanted = auto_stash_message(&branch);
    let read = cx.background_spawn(async move {
        repository.stashes().ok().and_then(|stashes| {
            stashes
                .into_iter()
                .find(|stash| stash.message.ends_with(wanted.as_bytes()))
                .map(|stash| stash.oid)
        })
    });
    let model = model.clone();
    cx.spawn(async move |cx| {
        let Some(stash) = read.await else {
            return;
        };
        cx.update(|cx| offer(&model, &branch, stash, cx));
    })
    .detach();
}

/// Offers `stash`, the changes made on `branch`, back with [`RESTORE_STASH`].
pub(crate) fn offer(model: &Entity<RepositoryModel>, branch: &str, stash: Oid, cx: &mut App) {
    let repo = model.read(cx).id;
    let id = notices::post(
        NewNotice::info(format!("Your changes on {branch} are in a stash"))
            .action(NoticeAction::Custom(RESTORE_STASH.into()))
            .scope(repo),
        cx,
    );
    cx.default_global::<Offers>()
        .0
        .insert(id, (model.clone(), stash));
}

/// Pops the stash `notice` offers and dismisses it.
fn restore(notice: &Notice, cx: &mut App) {
    let Some((model, stash)) = cx.default_global::<Offers>().0.remove(&notice.id) else {
        return;
    };
    let notices = AppState::global(cx).notices.clone();
    notices.update(cx, |notices, cx| notices.dismiss(notice.id, cx));
    crate::screens::stashes::pop_stash(&model, stash, cx);
}
