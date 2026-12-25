//! The app's releases being saved with files ([`ReleaseUploads`]) and what is said about
//! them: the list is read again and a notice tells how each ended.
//!
//! An editor that shows a job says itself what went wrong ([`watch`]); a job whose dialog was
//! closed says it in a notice, with Retry.

use std::collections::HashMap;
use std::rc::{Rc, Weak};

use gpui::{App, AppContext as _, Entity, Global};
use lycoris_state::{
    Draft, DraftKey, NewNotice, NoticeAction, ReleaseDone, ReleaseDraft, ReleaseJobId,
    ReleaseUploads, ReleaseUploadsEvent,
};

use super::editor::{SaveKind, refusal};
use crate::{AppState, notices};

/// Held by an editor for as long as it shows a job.
pub(super) struct Watching;

#[derive(Default)]
struct Watched(HashMap<ReleaseJobId, Weak<Watching>>);

impl Global for Watched {}

/// The kept form each job sends, and where it is kept.
#[derive(Default)]
struct Sending(HashMap<ReleaseJobId, (DraftKey, ReleaseDraft)>);

impl Global for Sending {}

struct UploadsGlobal(Entity<ReleaseUploads>);

impl Global for UploadsGlobal {}

/// The releases being saved with files, made on first use.
pub fn uploads(cx: &mut App) -> Entity<ReleaseUploads> {
    if let Some(global) = cx.try_global::<UploadsGlobal>() {
        return global.0.clone();
    }
    let state = AppState::global(cx);
    let (github, tasks) = (state.github.clone(), state.tasks.clone());
    let uploads = cx.new(|_| ReleaseUploads::new(github, tasks));
    cx.subscribe(&uploads, |uploads, event, cx| on_event(&uploads, event, cx))
        .detach();
    cx.set_global(UploadsGlobal(uploads.clone()));
    uploads
}

/// Marks `job` as shown by an editor until the answer is dropped.
pub(super) fn watch(job: ReleaseJobId, cx: &mut App) -> Rc<Watching> {
    let watching = Rc::new(Watching);
    let watched = &mut cx.default_global::<Watched>().0;
    watched.retain(|_, editor| editor.strong_count() > 0);
    watched.insert(job, Rc::downgrade(&watching));
    watching
}

/// Drops the draft of `key` once GitHub saved `job`'s form, also when no editor shows the job
/// by then. A draft typed since, no longer `form`, stays.
pub(super) fn forget_when_saved(
    job: ReleaseJobId,
    key: DraftKey,
    form: ReleaseDraft,
    cx: &mut App,
) {
    let uploads = uploads(cx);
    let mut sending = std::mem::take(&mut cx.default_global::<Sending>().0);
    sending.retain(|job, _| uploads.read(cx).job(*job).is_some());
    sending.insert(job, (key, form));
    cx.set_global(Sending(sending));
}

fn forget_draft(job: ReleaseJobId, cx: &mut App) {
    let Some((key, form)) = cx.default_global::<Sending>().0.remove(&job) else {
        return;
    };
    let drafts = AppState::global(cx).drafts.clone();
    if drafts.read(cx).get(&key) == Some(&Draft::Release(form)) {
        drafts.update(cx, |drafts, cx| drafts.clear(&key, cx));
    }
}

fn is_watched(job: ReleaseJobId, cx: &mut App) -> bool {
    cx.default_global::<Watched>()
        .0
        .get(&job)
        .is_some_and(|editor| editor.strong_count() > 0)
}

fn on_event(uploads: &Entity<ReleaseUploads>, event: &ReleaseUploadsEvent, cx: &mut App) {
    match event {
        // The write itself refreshed the list.
        ReleaseUploadsEvent::Saved(job) => forget_draft(*job, cx),
        ReleaseUploadsEvent::SaveRefused(job, error) => {
            if !is_watched(*job, cx) {
                notices::post(
                    NewNotice::error("Couldn't save the release")
                        .detail(refusal(error, "saving a release").to_string()),
                    cx,
                );
            }
        }
        ReleaseUploadsEvent::Stopped(job) => {
            let Some((repo, tag, task, problem)) = uploads.read(cx).job(*job).map(|job| {
                (
                    job.repo.clone(),
                    job.tag.clone(),
                    job.task(),
                    job.problem().unwrap_or_default(),
                )
            }) else {
                return;
            };
            super::reread(&repo, cx);
            if !is_watched(*job, cx) {
                notices::post(
                    NewNotice::error(format!("Not every file of {tag} was uploaded"))
                        .detail(problem.to_string())
                        .action(NoticeAction::Retry(task)),
                    cx,
                );
            }
        }
        ReleaseUploadsEvent::Done(ReleaseDone {
            repo,
            release,
            published,
            ..
        }) => {
            super::reread(repo, cx);
            let kind = match (published, release.draft) {
                (true, _) => SaveKind::Publish,
                (false, true) => SaveKind::SaveDraft,
                (false, false) => SaveKind::Update,
            };
            notices::post(
                NewNotice::success(kind.done(&release.tag_name))
                    .action(NoticeAction::Open(release.html_url.clone().into())),
                cx,
            );
        }
    }
}
