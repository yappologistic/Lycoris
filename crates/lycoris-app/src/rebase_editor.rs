//! The interactive rebase editor.
//!
//! [`Open`] reads the plan of the current branch's commits above a base in the background
//! (`history_plan`, with `rebase.autoSquash` honoured) and shows it in [`RebaseEditor`], a
//! dialog listing the commits oldest first (or newest first, a toggle) with a verb each and the
//! resulting commits beside them. Starting hands the plan to [`run_history_edit`], which asks
//! before rewriting pushed commits and reports the outcome (a toast with Undo, or the
//! operation banner when the edit stops). A range with merge commits does not open: "Can't
//! edit history that contains merge commits".
//!
//! The history list opens it with [`EditBase::Above`] the parent of the chosen commit
//! ("Edit history from here…"), or [`EditBase::Root`] from the first commit; the palette's
//! "Edit unpushed history…" uses the branch's upstream.
//!
//! Other features open it with rows already set through [`open_prefilled`] (push protection:
//! `edit` on each commit holding a secret).
//!
//! Rows can be dragged: between rows to move a commit, onto a row to squash into it (`drag`).
//!
//! [`run_history_edit`]: crate::operations::run_history_edit

mod actions;
mod drag;
mod editor;
mod preview;

use std::rc::Rc;

use gpui::{App, AppContext as _, Entity, SharedString, Window};
use lycoris_git::{BranchKind, GitError, Head, Oid, PlanError, TodoList, UpstreamState, Verb};
use lycoris_state::{NewNotice, RepoSnapshot, RepositoryModel};

pub use actions::{
    Cancel, Drop, Edit, EditBase, Fixup, MoveDown, MoveUp, Open, Pick, Reword, Squash, Start,
};
pub use editor::RebaseEditor;
pub use preview::{ResultCommit, group_members, resulting_commits};

use crate::commands::{Availability, Category, Command, CommandRegistry};
use crate::navigation::in_main_window;
use crate::notices;
use crate::operations::{active_model, current_name};

/// Registers [`Open`]'s handler and the palette command. Called from [`crate::init`] before
/// the keymap loads.
pub(crate) fn init(cx: &mut App) {
    cx.on_action(|action: &Open, cx| {
        let base = action.base.clone();
        in_main_window(cx, move |window, cx| {
            if let Some(model) = active_model(cx) {
                open(&model, &base, window, cx);
            }
        });
    });
    CommandRegistry::register(
        Command::new(
            Open::default(),
            "Edit unpushed history…",
            Category::Operations,
        )
        .synonyms(&[
            "interactive rebase",
            "rebase interactive",
            "squash commits",
            "reword",
        ])
        .available(Availability::When(Rc::new(|_, cx| {
            active_model(cx).is_some_and(|model| {
                model
                    .read(cx)
                    .snapshot()
                    .is_some_and(|snapshot| matches!(snapshot.head, Head::Branch { .. }))
            })
        }))),
        cx,
    );
}

/// Reads the plan for the commits above `base` on `model`'s current branch and opens the
/// editor on it, or says why it cannot open.
pub fn open(model: &Entity<RepositoryModel>, base: &EditBase, window: &mut Window, cx: &mut App) {
    let repo = model.read(cx).id;
    let (Some(snapshot), Some(repository)) = (
        model.read(cx).snapshot().cloned(),
        model.read(cx).repository().cloned(),
    ) else {
        return;
    };
    let branch: SharedString = current_name(&snapshot.head).into();
    let upstream = match base {
        EditBase::Upstream => match upstream_tip(&snapshot) {
            Ok(upstream) => Some(upstream),
            Err(message) => {
                notices::post(NewNotice::info(message).scope(repo), cx);
                return;
            }
        },
        EditBase::Above(_) | EditBase::Root => None,
    };
    let base_oid = match base {
        EditBase::Upstream => upstream.as_ref().map(|(_, oid)| *oid),
        EditBase::Above(oid) => {
            let Ok(oid) = oid.parse::<Oid>() else {
                notices::post(
                    NewNotice::warning("That commit isn't on the current branch").scope(repo),
                    cx,
                );
                return;
            };
            Some(oid)
        }
        EditBase::Root => None,
    };
    let read = cx.background_spawn(async move { repository.history_plan(base_oid) });
    let (model, window_handle) = (model.clone(), window.window_handle());
    cx.spawn(async move |cx| {
        let plan = read.await;
        let _ = window_handle.update(cx, |_, window, cx| {
            match opened(plan, upstream.as_ref().map(|(name, _)| name.as_str())) {
                Ok(plan) => RebaseEditor::open(model, branch, plan, window, cx),
                Err(notice) => {
                    notices::post((*notice).scope(repo), cx);
                }
            }
        });
    })
    .detach();
}

/// Opens the editor on the commits above `base` of the active repository's current branch
/// with the rows of `edits` already set to their verbs (say, [`Verb::Edit`] on each commit
/// holding a secret); every other row is planned as in an editor opened by hand: `pick`, or,
/// with `rebase.autoSquash` set, `fixup!`/`squash!`/`amend!` commits moved under their
/// targets with their verbs. The user reviews and starts the edit: nothing is rewritten
/// here.
///
/// The same checks as [`open`] apply (a range with merges, a base that is not on the branch),
/// and a commit of `edits` that is not in the range refuses the whole request with a
/// sentence rather than opening an editor that silently lacks it.
pub fn open_prefilled(base: Oid, edits: Vec<(Oid, Verb)>, window: &mut Window, cx: &mut App) {
    if let Some(model) = active_model(cx) {
        open_prefilled_in(&model, Some(base), edits, window, cx);
    }
}

/// [`open_prefilled`] for a given repository; `base` `None` edits from the first commit.
pub fn open_prefilled_in(
    model: &Entity<RepositoryModel>,
    base: Option<Oid>,
    edits: Vec<(Oid, Verb)>,
    window: &mut Window,
    cx: &mut App,
) {
    let repo = model.read(cx).id;
    let (Some(snapshot), Some(repository)) = (
        model.read(cx).snapshot().cloned(),
        model.read(cx).repository().cloned(),
    ) else {
        return;
    };
    let branch: SharedString = current_name(&snapshot.head).into();
    let read = cx.background_spawn(async move { repository.history_plan(base) });
    let (model, window_handle) = (model.clone(), window.window_handle());
    cx.spawn(async move |cx| {
        let plan = read.await;
        let _ = window_handle.update(cx, |_, window, cx| {
            let plan = opened(plan, None).and_then(|plan| {
                prefilled(plan, &edits).map_err(|_| {
                    Box::new(NewNotice::warning(
                        "A commit to edit isn't in that part of the current branch",
                    ))
                })
            });
            match plan {
                Ok(plan) => RebaseEditor::open(model, branch, plan, window, cx),
                Err(notice) => {
                    notices::post((*notice).scope(repo), cx);
                }
            }
        });
    })
    .detach();
}

/// `plan` with the verb of each commit in `edits` set, or the first commit of `edits` the
/// plan does not hold.
fn prefilled(mut plan: TodoList, edits: &[(Oid, Verb)]) -> Result<TodoList, Oid> {
    for (commit, verb) in edits {
        let item = plan
            .items
            .iter_mut()
            .find(|item| item.commit == *commit)
            .ok_or(*commit)?;
        item.verb = verb.clone();
    }
    Ok(plan)
}

/// The plan to open, or the notice saying why the editor does not open. `upstream` names the
/// upstream when the range was "not on the upstream".
fn opened(
    plan: Result<TodoList, PlanError>,
    upstream: Option<&str>,
) -> Result<TodoList, Box<NewNotice>> {
    let notice = match plan {
        Ok(plan) if !plan.items.is_empty() => return Ok(plan),
        Ok(_) => NewNotice::info(match upstream {
            Some(upstream) => {
                format!("Every commit is on {upstream}; there is nothing unpushed to edit")
            }
            None => "There are no commits to edit".to_owned(),
        }),
        Err(PlanError::ContainsMerges { .. }) => {
            NewNotice::warning("Can't edit history that contains merge commits").detail(
                "Editing history would flatten the merges, so Lycoris doesn't edit ranges that \
                 contain them.",
            )
        }
        Err(PlanError::NotAnAncestor { .. }) => NewNotice::warning(match upstream {
            Some(upstream) => format!(
                "The branch and {upstream} have diverged; pull first, or edit history from a \
                 commit in History"
            ),
            None => "That commit isn't on the current branch".to_owned(),
        }),
        // A refusal is already a whole sentence saying what to do.
        Err(PlanError::Git(GitError::Refused { reason })) => NewNotice::warning(reason),
        Err(error) => NewNotice::error("Can't read the history to edit").detail(error.to_string()),
    };
    Err(Box::new(notice))
}

/// The name and tip of the current branch's upstream, or why there is none to edit above.
fn upstream_tip(snapshot: &RepoSnapshot) -> Result<(String, Oid), String> {
    let Head::Branch { name, .. } = &snapshot.head else {
        return Err("Switch to a branch to edit its unpushed history".to_owned());
    };
    let branch = String::from_utf8_lossy(name).into_owned();
    let no_upstream =
        || format!("{branch} has no upstream; edit history from a commit in History instead");
    let upstream = snapshot
        .branches
        .iter()
        .find(|candidate| candidate.kind == BranchKind::Local && candidate.is_head)
        .and_then(|local| local.upstream.as_ref())
        .ok_or_else(no_upstream)?;
    if upstream.state == UpstreamState::Gone {
        return Err(no_upstream());
    }
    snapshot
        .branches
        .iter()
        .find(|candidate| candidate.full_name == upstream.full_name)
        .map(|remote| {
            (
                String::from_utf8_lossy(&remote.name).into_owned(),
                remote.oid,
            )
        })
        .ok_or_else(no_upstream)
}
