//! [`run_history_edit`]: carries out a planned history edit, for the rebase editor and
//! for the history list's quick actions (reword, squash, fixup, drop, move).
//!
//! 1. The plan is validated; an unworkable one is refused with a sentence.
//! 2. If any commit in the edited range is on a remote, the user confirms first ("This
//!    rewrites pushed history; you'll need to force push"), read with `rebase_preview` in the
//!    background.
//! 3. `edit_history` runs as a destructive job (`OpKind::HistoryEdit`). The refusals a user can
//!    meet (the branch moved since the plan was made, merges in the range) come back as
//!    values and are shown as toasts; a finished edit posts a toast with Undo.

use std::path::{Path, PathBuf};

use bstr::ByteSlice as _;
use gpui::{App, AppContext as _, Entity, Window};
use lycoris_git::{
    CaptureScope, GitError, Oid, OpKind, PlanError, TodoError, TodoItem, TodoList, Verb,
};
use lycoris_state::{Job, JobOutcome, NewNotice, RepositoryModel};

use super::dialog::ConfirmDialog;
use super::report::report_integration;
use crate::AppState;
use crate::app_state::scratch_dir;
use crate::notices;

/// Why a history edit was refused before it changed anything.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The branch moved since the plan was made.
    Stale,
    /// The range holds merge commits.
    ContainsMerges,
    /// The plan cannot be carried out.
    Invalid(TodoError),
    /// The plan's base is not on the current branch.
    NotAnAncestor,
    /// The engine refused, in its own words: a whole sentence saying what to do (the range
    /// holds the commit a shallow clone is cut at).
    Engine(String),
}

impl Refusal {
    /// The sentence the toast shows.
    pub fn message(&self) -> String {
        match self {
            Refusal::Stale => "The branch changed; try again".to_owned(),
            Refusal::ContainsMerges => "Can't edit history that contains merge commits".to_owned(),
            Refusal::Invalid(error) => todo_error_message(error),
            Refusal::NotAnAncestor => "That commit isn't on the current branch".to_owned(),
            Refusal::Engine(reason) => reason.clone(),
        }
    }

    /// The refusal behind `error`, or `None` when it is a real failure.
    pub(crate) fn of(error: &PlanError) -> Option<Refusal> {
        Some(match error {
            PlanError::Stale => Refusal::Stale,
            PlanError::ContainsMerges { .. } => Refusal::ContainsMerges,
            PlanError::Invalid(error) => Refusal::Invalid(error.clone()),
            PlanError::NotAnAncestor { .. } => Refusal::NotAnAncestor,
            PlanError::Git(GitError::Refused { reason }) => Refusal::Engine(reason.clone()),
            PlanError::UnsafeScratch { .. } | PlanError::Scratch { .. } | PlanError::Git(_) => {
                return None;
            }
        })
    }
}

/// A plan problem in plain words, for the editor's validation line and refusal toasts.
pub fn todo_error_message(error: &TodoError) -> String {
    match error {
        TodoError::NothingToDo => "There are no commits to edit".to_owned(),
        TodoError::LeadingSquash { .. } => {
            "The first commit can't be squashed or fixed up: there is no commit above it to meld \
             into"
                .to_owned()
        }
        TodoError::AllDropped => "Every commit is dropped; keep at least one".to_owned(),
        TodoError::EmptyMessage { index } => format!("Commit {} needs a message", index + 1),
        TodoError::OutOfRange { .. } | TodoError::InvalidItems { .. } => {
            "That change doesn't fit this history".to_owned()
        }
    }
}

/// Carries out `plan` on `model`'s repository: validates it, asks first when it rewrites
/// pushed commits, runs it as a job and reports the outcome (module docs).
pub fn run_history_edit(
    model: &Entity<RepositoryModel>,
    plan: TodoList,
    window: &mut Window,
    cx: &mut App,
) {
    let repo = model.read(cx).id;
    if let Err(error) = plan.validate() {
        notices::post(
            NewNotice::warning(Refusal::Invalid(error).message()).scope(repo),
            cx,
        );
        return;
    }
    let Some(repository) = model.read(cx).repository().cloned() else {
        return;
    };
    // From the root there is no base for the preview: each commit of the plan is asked
    // instead. Never the plan's first item alone: after a reorder it can be a local commit
    // while the pushed ones moved below it.
    let onto = plan.base;
    let from_root: Vec<Oid> = if onto.is_none() {
        plan.items.iter().map(|item| item.commit).collect()
    } else {
        Vec::new()
    };
    let pushed = cx.background_spawn(async move {
        let range_pushed = onto.is_some_and(|onto| {
            repository
                .rebase_preview(onto)
                .is_ok_and(|preview| preview.already_pushed)
        });
        // One read for the whole plan, not one per commit.
        range_pushed || repository.any_on_remote(&from_root).unwrap_or(false)
    });
    let (model, window_handle) = (model.clone(), window.window_handle());
    cx.spawn(async move |cx| {
        let pushed = pushed.await;
        let _ = window_handle.update(cx, |_, window, cx| {
            if pushed {
                confirm_rewrite(
                    move |window, cx| enqueue(&model, plan.clone(), window, cx),
                    window,
                    cx,
                );
            } else {
                enqueue(&model, plan, window, cx);
            }
        });
    })
    .detach();
}

/// Asks before a rewrite of pushed commits, with the one sentence every such rewrite uses
/// ("This rewrites pushed history; you'll need to force push."); `on_confirm` runs when the
/// user agrees.
pub(crate) fn confirm_rewrite(
    on_confirm: impl Fn(&mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    ConfirmDialog::open(
        "Rewrite pushed history?",
        PUSHED_HISTORY_WARNING,
        "Rewrite history",
        on_confirm,
        window,
        cx,
    );
}

/// The sentence of `confirm_rewrite`.
pub const PUSHED_HISTORY_WARNING: &str = "This rewrites pushed history; you'll need to force push.";

/// Queues the edit and reports its outcome.
fn enqueue(model: &Entity<RepositoryModel>, plan: TodoList, window: &mut Window, cx: &mut App) {
    let repo = model.read(cx).id;
    let label = describe_plan(&plan);
    let runtime: Option<PathBuf> = AppState::global(cx).runtime_dir().map(Path::to_path_buf);
    let job = Job::local("Editing history", move |job| {
        // The runtime directory may not exist yet (nothing else has needed it this session);
        // when it cannot be made, the git directory holds the todo file instead.
        let runtime = runtime
            .as_deref()
            .filter(|dir| std::fs::create_dir_all(dir).is_ok());
        let scratch = scratch_dir(runtime, job.repository());
        match job.repository().edit_history(&plan, &scratch) {
            Ok(outcome) => Ok(Ok(outcome)),
            Err(error) => match Refusal::of(&error) {
                Some(refusal) => Ok(Err(refusal)),
                None => Err(error),
            },
        }
    })
    .destructive(OpKind::HistoryEdit, CaptureScope::new());
    let task = model.update(cx, |model, cx| model.enqueue(job, cx));
    let (model, window_handle) = (model.clone(), window.window_handle());
    cx.spawn(async move |cx| {
        let Ok(outcome) = task.await else {
            // The queue posted the failure.
            return;
        };
        let _ = window_handle.update(cx, |_, window, cx| match outcome.value {
            Ok(value) => {
                let outcome = JobOutcome {
                    value,
                    head: outcome.head,
                    oplog: outcome.oplog,
                    task: outcome.task,
                };
                report_integration(&model, label, &outcome, None, window, cx);
            }
            Err(refusal) => {
                notices::post(NewNotice::warning(refusal.message()).scope(repo), cx);
            }
        });
    })
    .detach();
}

/// What a finished edit says it did, in the past tense: "Squashed 3 commits", "Dropped “Fix
/// typo”", "Reworded “Add parser”"; "Rewrote history" for a mix.
pub fn describe_plan(plan: &TodoList) -> String {
    let items = &plan.items;
    let quoted = |item: &TodoItem| format!("“{}”", item.summary.to_str_lossy());
    let drops: Vec<&TodoItem> = items
        .iter()
        .filter(|item| item.verb == Verb::Drop)
        .collect();
    let melds: Vec<usize> = items
        .iter()
        .enumerate()
        .filter(|(_, item)| item.verb.melds())
        .map(|(index, _)| index)
        .collect();
    let heads = group_heads(items, &melds);
    let rewords: Vec<&TodoItem> = items
        .iter()
        .enumerate()
        .filter(|(index, item)| matches!(item.verb, Verb::Reword(_)) && !heads.contains(index))
        .map(|(_, item)| item)
        .collect();
    let edits = items.iter().any(|item| item.verb == Verb::Edit);
    if edits {
        return "Rewrote history".to_owned();
    }
    match (melds.len(), drops.len(), rewords.len()) {
        (0, 0, 0) => "Reordered commits".to_owned(),
        (0, 1, 0) => format!(
            "Dropped {}",
            drops.first().map_or_else(String::new, |item| quoted(item))
        ),
        (0, dropped, 0) => format!("Dropped {dropped} commits"),
        (0, 0, 1) => format!(
            "Reworded {}",
            rewords
                .first()
                .map_or_else(String::new, |item| quoted(item))
        ),
        (melded, 0, 0) => {
            let all_fixups = melds.iter().all(|&index| {
                items
                    .get(index)
                    .is_some_and(|item| item.verb == Verb::Fixup)
            });
            match (all_fixups, melds.first(), heads.first()) {
                (true, Some(&meld), Some(&head)) if melded == 1 => format!(
                    "Fixed up {} into {}",
                    items.get(meld).map_or_else(String::new, quoted),
                    items.get(head).map_or_else(String::new, quoted)
                ),
                (true, ..) => format!("Fixed up {melded} commits"),
                _ => format!("Squashed {} commits", melded + heads.len()),
            }
        }
        _ => "Rewrote history".to_owned(),
    }
}

/// The distinct commits the melding items at `melds` meld into: for each, the nearest earlier
/// item that is kept and does not meld itself.
fn group_heads(items: &[TodoItem], melds: &[usize]) -> Vec<usize> {
    let mut heads: Vec<usize> = melds
        .iter()
        .filter_map(|&meld| {
            (0..meld).rev().find(|&index| {
                items
                    .get(index)
                    .is_some_and(|item| !item.verb.melds() && item.verb != Verb::Drop)
            })
        })
        .collect();
    heads.dedup();
    heads
}

#[cfg(test)]
mod tests {
    use super::*;
    use lycoris_git::Oid;

    fn plan(verbs: &[Verb]) -> TodoList {
        let oid = |n: usize| -> Oid { format!("{n:040x}").parse().unwrap() };
        TodoList {
            base: None,
            head: oid(99),
            items: verbs
                .iter()
                .enumerate()
                .map(|(index, verb)| TodoItem {
                    verb: verb.clone(),
                    commit: oid(index),
                    summary: format!("c{index}").into(),
                })
                .collect(),
        }
    }

    #[test]
    fn single_quick_actions_name_the_commit() {
        use Verb::*;
        assert_eq!(describe_plan(&plan(&[Pick, Drop, Pick])), "Dropped “c1”");
        assert_eq!(
            describe_plan(&plan(&[Pick, Reword("new".into())])),
            "Reworded “c1”"
        );
        assert_eq!(
            describe_plan(&plan(&[Pick, Fixup, Pick])),
            "Fixed up “c1” into “c0”"
        );
    }

    #[test]
    fn groups_and_mixes_are_counted() {
        use Verb::*;
        assert_eq!(
            describe_plan(&plan(&[Reword("all".into()), Squash, Squash])),
            "Squashed 3 commits"
        );
        assert_eq!(
            describe_plan(&plan(&[Pick, Drop, Drop])),
            "Dropped 2 commits"
        );
        assert_eq!(describe_plan(&plan(&[Pick, Pick])), "Reordered commits");
        assert_eq!(
            describe_plan(&plan(&[Pick, Drop, Reword("x".into())])),
            "Rewrote history"
        );
        assert_eq!(describe_plan(&plan(&[Pick, Edit])), "Rewrote history");
    }

    #[test]
    fn refusals_read_as_sentences() {
        assert_eq!(Refusal::Stale.message(), "The branch changed; try again");
        assert_eq!(
            Refusal::ContainsMerges.message(),
            "Can't edit history that contains merge commits"
        );
        assert_eq!(
            Refusal::Invalid(TodoError::AllDropped).message(),
            "Every commit is dropped; keep at least one"
        );
        assert_eq!(
            todo_error_message(&TodoError::EmptyMessage { index: 1 }),
            "Commit 2 needs a message"
        );
    }
}
