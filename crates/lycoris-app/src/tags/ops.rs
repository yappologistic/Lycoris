//! Tag writes as write-queue jobs: create, delete locally (undoable), push one or
//! all, and delete on the remote.

use gpui::{App, AppContext as _, Entity, SharedString, Task};
use lycoris_git::{CaptureScope, NewTag, Oid, OpKind, PushOutcome, PushRequest, TagOutcome};
use lycoris_state::{Job, NewNotice, RepositoryModel};

use crate::AppState;
use crate::screens::branches::ops::{ref_error_text, run_push};

/// Why creating a tag did not work, for the dialog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CreateError {
    /// The name, or the job: shown under the name field.
    Name(SharedString),
    /// Signing the annotated tag failed; git's output, shown under the message.
    Signing(SharedString),
}

/// Creates the tag `tag`. Quiet: the failure comes back for the dialog.
pub(crate) fn create(
    model: &Entity<RepositoryModel>,
    tag: NewTag,
    cx: &mut App,
) -> Task<Result<(), CreateError>> {
    let scope = CaptureScope::new().with_tag(&tag.name);
    let job = Job::local(format!("Creating tag {}", tag.name), move |job| {
        job.repository().create_tag(&tag)
    })
    .destructive(OpKind::TagCreate, scope)
    .quiet();
    let task = model.update(cx, |model, cx| model.enqueue(job, cx));
    cx.background_spawn(async move {
        match task.await {
            Ok(outcome) => match outcome.value {
                TagOutcome::Created => Ok(()),
                TagOutcome::SigningFailed { output } => Err(CreateError::Signing(output.into())),
            },
            Err(error) => Err(CreateError::Name(ref_error_text(&error, "tag"))),
        }
    })
}

/// Deletes the local tag `name`, with a toast offering Undo.
pub(crate) fn delete_local(model: &Entity<RepositoryModel>, name: String, cx: &mut App) {
    let scope = CaptureScope::new().with_tag(&name);
    let job = {
        let name = name.clone();
        Job::local(format!("Deleting tag {name}"), move |job| {
            job.repository().delete_tag(&name)
        })
        .destructive(OpKind::TagDelete, scope)
    };
    let repo = model.read(cx).id;
    let task = model.update(cx, |model, cx| model.enqueue(job, cx));
    let notices = AppState::global(cx).notices.clone();
    cx.spawn(async move |cx| {
        let Ok(outcome) = task.await else {
            return;
        };
        if let Some(entry) = outcome.oplog {
            notices.update(cx, |notices, cx| {
                notices.post(
                    NewNotice::success(format!("Deleted tag {name}"))
                        .undo(entry)
                        .scope(repo),
                    cx,
                );
            });
        }
    })
    .detach();
}

/// Pushes the tags `names` to `remote`; a refusal shows as the push-rejected banner.
pub(crate) fn push(
    model: &Entity<RepositoryModel>,
    remote: String,
    names: Vec<String>,
    cx: &mut App,
) -> Task<Option<PushOutcome>> {
    let label = match names.as_slice() {
        [name] => format!("Pushing tag {name} to {remote}"),
        _ => format!("Pushing {} tags to {remote}", names.len()),
    };
    let request = PushRequest {
        remote,
        tags: names,
        ..PushRequest::default()
    };
    run_push(model, label, request, cx)
}

/// Deletes the tag `name` on `remote`; the local tag stays.
pub(crate) fn delete_on_remote(
    model: &Entity<RepositoryModel>,
    remote: String,
    name: String,
    cx: &mut App,
) -> Task<Option<PushOutcome>> {
    let label = format!("Deleting tag {name} on {remote}");
    let request = PushRequest {
        remote,
        delete_tags: vec![name],
        ..PushRequest::default()
    };
    run_push(model, label, request, cx)
}

/// The commit a new tag or branch points at when none is given: `HEAD`.
pub(crate) fn head_commit(model: &Entity<RepositoryModel>, cx: &App) -> Option<Oid> {
    model.read(cx).snapshot()?.head.oid()
}
