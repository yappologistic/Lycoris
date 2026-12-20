//! Squash merge (`Ctrl+Shift+H`): another branch's changes staged as one commit for the user
//! to write.
//!
//! [`SquashMerge`] opens the merge picker in its squash form (the same branch list and
//! preview line as "Merge into current"). Confirming runs `git merge --squash` as one
//! destructive job (`OpKind::Merge`, recording the paths that differ from the branch, so
//! `Ctrl+Z` takes the staged changes back out), then shows Changes with the commit fields
//! filled: a summary naming the branch, and "Squashed commits:" with each commit's subject,
//! oldest first. Nothing is committed: the branch is not marked as merged until the user
//! commits, and git records no merge then either (one ordinary commit).
//!
//! Conflicts leave the conflicted files for the conflicts panel, as git does; the message is
//! filled in all the same. Local changes in the way are refused with "Stash and retry".

use std::borrow::Cow;
use std::rc::Rc;

use bstr::{BString, ByteSlice as _};
use gpui::private::schemars::{JsonSchema, Schema, SchemaGenerator};
use gpui::{Action, App, Entity, SharedString, Window};
use lycoris_git::{CaptureScope, IntegrationOutcome, MergeRequest, OpKind, PathScope};
use lycoris_state::{Job, JobOutcome, RepositoryModel};
use serde::Deserialize;

use super::active_model;
use super::branch_picker::Candidate;
use super::merge::MergePicker;
use super::report::{Rerun, report_integration};
use super::rewrite::is_idle;
use crate::commands::{Availability, Category, Command, CommandRegistry};
use crate::navigation::in_main_window;

/// Squash-merges a branch into the current one: opens the branch picker with its preview,
/// with `branch` selected when given. Ctrl+Shift+H opens it with nothing selected.
#[expect(
    clippy::unsafe_derive_deserialize,
    reason = "the unsafe code is in the methods GPUI's `Action` derive adds, not in the data"
)]
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Action)]
#[action(namespace = operations)]
#[serde(default, deny_unknown_fields)]
pub struct SquashMerge {
    /// The branch to select, by the name the branch list shows.
    pub branch: Option<String>,
}

/// Keymap files bind this action without parameters, so its schema accepts anything; GPUI
/// needs the trait to describe actions with data.
impl JsonSchema for SquashMerge {
    fn schema_name() -> Cow<'static, str> {
        "SquashMerge".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        Schema::default()
    }
}

/// Registers [`SquashMerge`] and its palette command. Called from [`super::init`].
pub(super) fn init(cx: &mut App) {
    cx.on_action(|action: &SquashMerge, cx| {
        let branch = action.branch.clone();
        in_main_window(cx, move |window, cx| {
            if let Some(model) = active_model(cx).filter(|model| is_idle(model, cx)) {
                MergePicker::open_squash(&model, branch.as_deref(), window, cx);
            }
        });
    });
    CommandRegistry::register(
        Command::new(
            SquashMerge::default(),
            "Squash merge into current branch…",
            Category::Operations,
        )
        .synonyms(&["merge --squash", "squash branch", "combine branch"])
        .available(Availability::When(Rc::new(|_, cx| {
            active_model(cx).is_some_and(|model| is_idle(&model, cx))
        }))),
        cx,
    );
}

/// The commit message a squash of `theirs` starts from: a summary naming the branch, then
/// "Squashed commits:" and each subject of `summaries` (newest first, as git lists them),
/// written oldest first.
pub fn squash_message(theirs: &str, summaries: &[BString]) -> String {
    let mut message = format!("Squash merge {theirs}\n\nSquashed commits:\n");
    for summary in summaries.iter().rev() {
        message.push_str("\n- ");
        message.push_str(&summary.to_str_lossy());
    }
    message
}

/// Queues the squash merge of `theirs` into `current` and reports its outcome; when changes
/// were staged (or conflicted), Changes opens with the message filled in. "Stash and retry"
/// queues it again.
pub(super) fn start_squash(
    model: &Entity<RepositoryModel>,
    theirs: Candidate,
    current: &SharedString,
    window: &mut Window,
    cx: &mut App,
) {
    let repo = model.read(cx).id;
    let request = MergeRequest {
        theirs: theirs.name.as_bytes().into(),
        no_ff: false,
        squash: true,
    };
    let oid = theirs.oid;
    let job = Job::local(
        format!("Squash merging {} into {current}", theirs.name),
        move |job| {
            let repository = job.repository();
            // Read before the merge stages anything: what the branch has that HEAD lacks.
            let summaries = repository.squash_summaries(oid)?;
            repository
                .merge(&request)
                .map(|outcome| (outcome, summaries))
        },
    )
    .destructive(
        OpKind::Merge,
        CaptureScope::new().with_paths(PathScope::ResetTo(oid)),
    );
    let task = model.update(cx, |model, cx| model.enqueue(job, cx));
    let rerun: Rerun = {
        let (model, theirs, current) = (model.clone(), theirs.clone(), current.clone());
        Rc::new(move |window, cx| {
            start_squash(&model, theirs.clone(), &current, window, cx);
        })
    };
    let (model, window_handle) = (model.clone(), window.window_handle());
    cx.spawn(async move |cx| {
        // A failure was posted by the queue.
        let Ok(outcome) = task.await else {
            return;
        };
        let _ = window_handle.update(cx, |_, window, cx| {
            let (value, summaries) = outcome.value;
            let staged = matches!(
                value,
                IntegrationOutcome::Done { .. } | IntegrationOutcome::Stopped { .. }
            );
            let outcome = JobOutcome {
                value,
                head: outcome.head,
                oplog: outcome.oplog,
                task: outcome.task,
            };
            let label = format!(
                "Staged the changes of {}; commit to finish the squash merge",
                theirs.name
            );
            report_integration(&model, label, &outcome, Some(rerun), window, cx);
            if staged {
                let message = squash_message(&theirs.name, &summaries);
                crate::screens::changes::compose_message(repo, message, cx);
            }
        });
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_message_lists_the_squashed_commits_oldest_first() {
        let summaries = [BString::from("second"), BString::from("first")];
        assert_eq!(
            squash_message("feature", &summaries),
            "Squash merge feature\n\nSquashed commits:\n\n- first\n- second"
        );
    }
}
