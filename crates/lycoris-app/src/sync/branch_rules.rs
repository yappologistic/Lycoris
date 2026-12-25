//! Branch rules awareness: saying "You can't push to main directly" before a
//! commit is made there, and refusing a new branch name a rule forbids.
//!
//! The rules come from [`BranchRulesCache`]: asked once per (repository, branch) per run,
//! whenever the branch the sync service follows changes (a repository opened, a branch
//! switched to), and never polled. A repository whose rules cannot be read shows nothing.
//!
//! - [`direct_push_note`] is the sentence of the note above the commit box (drawn by the
//!   Changes composer's note stack), with "Create a branch and commit there" ([`BranchOff`]):
//!   the create dialog, whose switch brings the uncommitted changes along, staged ones still
//!   staged.
//! - [`name_refusal`] is what the create and rename dialogs check a new name against: the
//!   name rules already read for the current branch. The remote stays the judge at push
//!   time; rules that only apply to other names, and regular expressions, are its to
//!   enforce.
//!
//! GitHub does not say whether the signed-in account may bypass a rule, so the note is a
//! note: committing stays possible.

use std::sync::Arc;

use gpui::{App, AppContext as _, Entity, Global, SharedString, Subscription};
use lycoris_git::{PushRoute, RemoteRepo};
use lycoris_github::BranchRules;
use lycoris_state::{BranchRulesCache, BranchTarget, RepositoryModel};

use super::actions::BranchOff;
use crate::navigation::in_main_window;
use crate::screens::branches::CreateBranchDialog;
use crate::{AppState, Shell};

/// The name of the command that moves the work to a new branch, as the note's button and the
/// palette say it.
pub const BRANCH_OFF: &str = "Create a branch and commit there";

/// The app's branch rules and what keeps them current.
struct Rules {
    cache: Entity<BranchRulesCache>,
    _subscriptions: [Subscription; 2],
}

impl Global for Rules {}

/// Creates the rules model, follows the sync service's branch, and registers [`BranchOff`].
pub(super) fn init(cx: &mut App) {
    let state = AppState::global(cx);
    let (session, store, activity, sync) = (
        state.session.clone(),
        state.cache.clone(),
        state.github.activity.clone(),
        state.sync.clone(),
    );
    let cache = cx.new(|_| BranchRulesCache::new(session, store, activity));
    let follow = {
        let cache = cache.clone();
        // The branch followed at the last notification: a different one (a switch, another
        // repository) lets a failed read be asked again; the same one never repeats it.
        let mut followed: Option<BranchTarget> = None;
        cx.observe(&sync, move |sync, cx| {
            let Some(target) = sync.read(cx).target().cloned() else {
                return;
            };
            let switched = followed.as_ref() != Some(&target);
            cache.update(cx, |cache, cx| {
                if switched {
                    cache.forget_failed();
                }
                cache.load(&remote_repo(&target), &target.branch, cx);
            });
            followed = Some(target);
        })
    };
    // The note is drawn by the Changes screen, which does not observe this model.
    let redraw = cx.observe(&cache, |_, cx| cx.refresh_windows());
    cx.set_global(Rules {
        cache,
        _subscriptions: [follow, redraw],
    });
    cx.on_action(|_: &BranchOff, cx| branch_off(cx));
}

fn remote_repo(target: &BranchTarget) -> RemoteRepo {
    RemoteRepo {
        host: target.host.clone(),
        owner: target.repo.owner.clone(),
        name: target.repo.name.clone(),
    }
}

/// The followed branch and the rules known for it.
fn current(cx: &App) -> Option<(BranchTarget, Arc<BranchRules>)> {
    let rules = cx.try_global::<Rules>()?;
    let target = AppState::global(cx).sync.read(cx).target()?.clone();
    let known = rules
        .cache
        .read(cx)
        .rules(&remote_repo(&target), &target.branch)?;
    Some((target, known))
}

/// The sentence of the note above the commit box, when a rule keeps direct pushes off the
/// current branch: "You can't push to main directly".
pub fn direct_push_note(cx: &App) -> Option<SharedString> {
    let (target, rules) = current(cx)?;
    rules
        .blocks_direct_push()
        .then(|| format!("You can't push to {} directly", target.branch).into())
}

/// Whether GitHub's rules, as already read, keep direct pushes off the branch `route` leads
/// to on `model`'s remote: the push guard asks before a push lands there under another name. Only
/// rules read earlier count (the branch was checked out this run); nothing is asked of
/// GitHub here.
pub(crate) fn protects(model: &Entity<RepositoryModel>, route: &PushRoute, cx: &App) -> bool {
    let Some(rules) = cx.try_global::<Rules>() else {
        return false;
    };
    let Some(repo) = crate::forks::remote_repo(model, &route.remote, cx) else {
        return false;
    };
    rules
        .cache
        .read(cx)
        .rules(&repo, &route.destination)
        .is_some_and(|rules| rules.blocks_direct_push())
}

/// Whether [`BranchOff`] has something to act on.
pub(super) fn offers_branch_off(cx: &App) -> bool {
    direct_push_note(cx).is_some()
}

/// Opens the create dialog for a branch at `HEAD` of the active repository whose switch
/// brings the uncommitted changes along.
fn branch_off(cx: &mut App) {
    let Some(model) = AppState::global(cx).workspace.read(cx).active(cx).cloned() else {
        return;
    };
    let from: SharedString = model
        .read(cx)
        .snapshot()
        .and_then(|snapshot| snapshot.head.branch_name().map(ToString::to_string))
        .unwrap_or_else(|| "HEAD".to_owned())
        .into();
    in_main_window(cx, move |window, cx| {
        Shell::open_dialog(window, cx, |window, cx| {
            CreateBranchDialog::new(model, None, from, "", window, cx).carrying_changes()
        });
    });
}

/// Why a branch of `model`'s repository may not be called `name`, when a name rule read for
/// its current branch refuses it: "A rule on octocat/Hello-World says branch names must
/// start with feature/". `None` when no known rule refuses it, or `model` is not the
/// repository the rules were read for.
pub(crate) fn name_refusal(
    model: &Entity<RepositoryModel>,
    name: &str,
    cx: &App,
) -> Option<SharedString> {
    let active = AppState::global(cx).workspace.read(cx).active(cx)?;
    if active.entity_id() != model.entity_id() {
        return None;
    }
    let (target, rules) = current(cx)?;
    let pattern = rules.refuses_name(name)?;
    Some(
        format!(
            "A rule on {} says branch names {}",
            target.repo,
            pattern.describe()
        )
        .into(),
    )
}
