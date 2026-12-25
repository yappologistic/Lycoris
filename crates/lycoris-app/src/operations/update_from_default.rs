//! Update from default branch (`Ctrl+Shift+U`): fetch the default branch of the
//! repository contributions go to, then bring it into the current branch.
//!
//! 1. **Which remote.** `upstream` when the clone has one (a fork's parent, as "Fork" sets it
//!    up), else `origin`, else the clone's only remote. When the user chose to contribute to
//!    the fork itself (`DataDb::contribution_target`), `origin` comes before
//!    `upstream`. The choice is read off the UI thread before the fetch is queued.
//! 2. **Fetch**, as a network job in the task centre (cancellable, authenticated like every
//!    fetch). The same job then reads what the next step needs, off the UI thread: the
//!    remote's default branch (`Repository::remote_default_branch`), whether to merge or
//!    rebase, and whether a rebase would rewrite pushed commits.
//! 3. **Merge or rebase**, per `[git] update_from_default`: `merge`, `rebase`, or `follow`
//!    (the default), which does what a pull would: rebase when git's `pull.rebase` is on,
//!    else merge. One destructive job (`OpKind::Merge` or `OpKind::Rebase`), so `Ctrl+Z`
//!    takes it back; conflicts raise the operation banner. A rebase that would rewrite
//!    pushed commits asks first, with the history edit's sentence.
//!
//! Nothing here runs git on the UI thread.

use std::rc::Rc;

use bstr::{BString, ByteSlice as _};
use gpui::{App, AppContext as _, Entity, SharedString, Window, actions};
use lycoris_git::{
    CaptureScope, FetchRequest, FetchTarget, GitError, Head, MergeRequest, Oid, OpKind,
    RebaseRequest, Remote, Repository,
};
use lycoris_state::{Job, NewNotice, RepositoryModel};
use lycoris_store::{ContributionTarget, UpdateFromDefault as Mode};

use super::history_edit::confirm_rewrite;
use super::report::{Rerun, report_integration};
use super::rewrite::is_idle;
use super::{active_model, current_name, still_checked_out};
use crate::commands::{Availability, Category, Command, CommandRegistry};
use crate::navigation::in_main_window;
use crate::sync::controller::network_access;
use crate::{AppState, git_jobs, notices};

actions!(
    operations,
    [
        /// Fetches the default branch of the repository contributions go to and merges it
        /// into the current branch, or rebases the current branch onto it
        /// (`[git] update_from_default`).
        UpdateFromDefault,
    ]
);

/// Registers [`UpdateFromDefault`] and its palette command. Called from [`super::init`].
pub(super) fn init(cx: &mut App) {
    cx.on_action(|_: &UpdateFromDefault, cx| {
        in_main_window(cx, |window, cx| {
            if let Some(model) = active_model(cx) {
                update_from_default(&model, window, cx);
            }
        });
    });
    CommandRegistry::register(
        Command::new(
            UpdateFromDefault,
            "Update from default branch",
            Category::Operations,
        )
        .synonyms(&[
            "sync with main",
            "merge main",
            "rebase onto main",
            "update branch",
            "upstream",
        ])
        .available(Availability::When(Rc::new(|_, cx| {
            active_model(cx).is_some_and(|model| {
                is_idle(&model, cx)
                    && model.read(cx).snapshot().is_some_and(|snapshot| {
                        matches!(snapshot.head, Head::Branch { .. }) && !snapshot.remotes.is_empty()
                    })
            })
        }))),
        cx,
    );
}

/// The remote the default branch is fetched from: `upstream`, else `origin`, else the first;
/// `origin` before `upstream` when contributions go to the fork itself (`target`).
pub fn source_remote(remotes: &[Remote], target: ContributionTarget) -> Option<&Remote> {
    let order = match target {
        ContributionTarget::Parent => ["upstream", "origin"],
        ContributionTarget::Fork => ["origin", "upstream"],
    };
    order
        .iter()
        .find_map(|name| remotes.iter().find(|remote| remote.name == *name))
        .or_else(|| remotes.first())
}

/// What the fetch job found for the next step.
struct Fetched {
    /// The default branch's short name (`upstream/main`) and its commit; `None` when
    /// the remote has none this clone knows.
    target: Option<(BString, Oid)>,
    /// Rebase rather than merge.
    rebase: bool,
    /// A rebase would rewrite commits a remote has.
    pushed: bool,
}

/// Whether a pull would rebase: git's `pull.rebase` set to anything but `false`.
fn pull_rebases(repository: &Repository) -> Result<bool, GitError> {
    Ok(repository
        .config_value("pull.rebase")?
        .is_some_and(|value| !matches!(value.trim(), "" | "false" | "no" | "off" | "0")))
}

/// Fetches the default branch's remote, then merges it into the current branch of `model`
/// or rebases the branch onto it (module docs). Says so and does nothing on a detached
/// `HEAD`, during an operation, and without a remote.
pub fn update_from_default(model: &Entity<RepositoryModel>, window: &mut Window, cx: &mut App) {
    let repo = model.read(cx).id;
    let Some(snapshot) = model.read(cx).snapshot().cloned() else {
        return;
    };
    let refusal = if !matches!(snapshot.head, Head::Branch { .. }) {
        Some("Switch to a branch to update it from the default branch")
    } else if !is_idle(model, cx) {
        Some("Finish the operation in progress first")
    } else if snapshot.remotes.is_empty() {
        Some("This repository has no remote to update from")
    } else {
        None
    };
    if let Some(sentence) = refusal {
        notices::post(NewNotice::info(sentence).scope(repo), cx);
        return;
    }
    let data = AppState::global(cx)
        .workspace
        .read(cx)
        .services()
        .db
        .clone();
    let (model, window_handle) = (model.clone(), window.window_handle());
    cx.spawn(async move |cx| {
        let target = cx
            .background_spawn(async move { data.contribution_target(repo) })
            .await
            .unwrap_or_else(|error| {
                tracing::debug!(%error, "reading the contribution target failed");
                ContributionTarget::Parent
            });
        let _ = window_handle.update(cx, |_, window, cx| {
            if let Some(remote) = source_remote(&snapshot.remotes, target) {
                let remote = remote.name.to_str_lossy().into_owned();
                fetch_and_update(&model, remote, &snapshot.head, window, cx);
            }
        });
    })
    .detach();
}

/// Queues the fetch of `remote` and, when it is done, the merge or rebase (module docs).
fn fetch_and_update(
    model: &Entity<RepositoryModel>,
    remote: String,
    head: &Head,
    window: &mut Window,
    cx: &mut App,
) {
    let repo = model.read(cx).id;
    let current: SharedString = current_name(head).into();
    let mode = AppState::global(cx)
        .settings
        .read(cx)
        .settings()
        .git
        .update_from_default;
    let (access, runtime) = network_access(cx);
    let fetched_remote = remote.clone();
    let job = git_jobs::network_job(
        format!("Fetching {remote}"),
        access,
        runtime,
        move |job, net| {
            let repository = job.repository();
            let request = FetchRequest {
                target: FetchTarget::Remote(fetched_remote.clone()),
                prune: true,
            };
            repository.fetch(
                &request,
                net,
                |progress| job.report(progress),
                job.interrupt(),
            )?;
            let target = repository.remote_default_branch(&fetched_remote)?;
            let rebase = match mode {
                Mode::Merge => false,
                Mode::Rebase => true,
                Mode::Follow => pull_rebases(repository)?,
            };
            let pushed = match (&target, rebase) {
                (Some((_, onto)), true) => {
                    let preview = repository.rebase_preview(*onto)?;
                    preview.onto_ahead > 0 && preview.already_pushed
                }
                _ => false,
            };
            Ok::<Fetched, GitError>(Fetched {
                target,
                rebase,
                pushed,
            })
        },
    );
    let task = model.update(cx, |model, cx| model.enqueue(job, cx));
    let (model, window_handle) = (model.clone(), window.window_handle());
    cx.spawn(async move |cx| {
        // A failed or cancelled fetch was reported by the queue.
        let Ok(outcome) = task.await else {
            return;
        };
        let _ = window_handle.update(cx, |_, window, cx| {
            let fetched = outcome.value;
            let Some((name, onto)) = fetched.target else {
                notices::post(
                    NewNotice::warning(format!("{remote} has no default branch to update from"))
                        .detail(format!(
                            "Lycoris looked for {remote}/HEAD, {remote}/main and \
                             {remote}/master."
                        ))
                        .scope(repo),
                    cx,
                );
                return;
            };
            let update = Update {
                current,
                name: name.to_str_lossy().into_owned().into(),
                onto,
            };
            match (fetched.rebase, fetched.pushed) {
                (false, _) => merge(&model, update, window, cx),
                (true, false) => rebase(&model, &update, window, cx),
                (true, true) => confirm_rewrite(
                    move |window, cx| rebase(&model, &update, window, cx),
                    window,
                    cx,
                ),
            }
        });
    })
    .detach();
}

/// The step after the fetch: the current branch, the default branch's short name
/// (`upstream/main`) and its commit.
#[derive(Clone)]
struct Update {
    current: SharedString,
    name: SharedString,
    onto: Oid,
}

/// Merges the default branch into the current one.
fn merge(model: &Entity<RepositoryModel>, update: Update, window: &mut Window, cx: &mut App) {
    let request = MergeRequest {
        theirs: format!("refs/remotes/{}", update.name).into(),
        no_ff: false,
        squash: false,
    };
    let job = Job::local(
        format!("Merging {} into {}", update.name, update.current),
        {
            let current = update.current.clone();
            move |job| {
                still_checked_out(job.repository(), Some(&current), "merged")?;
                job.repository().merge(&request)
            }
        },
    )
    .destructive(OpKind::Merge, CaptureScope::new());
    let label = format!("Updated {} from {}", update.current, update.name);
    let rerun: Rerun = {
        let model = model.clone();
        Rc::new(move |window, cx| merge(&model, update.clone(), window, cx))
    };
    run(model, job, label, Some(rerun), window, cx);
}

/// Rebases the current branch onto the default branch, carrying local changes along.
fn rebase(model: &Entity<RepositoryModel>, update: &Update, window: &mut Window, cx: &mut App) {
    let request = RebaseRequest {
        onto: update.onto,
        update_refs: false,
        autostash: true,
    };
    let job = Job::local(
        format!("Rebasing {} onto {}", update.current, update.name),
        {
            let current = update.current.clone();
            move |job| {
                still_checked_out(job.repository(), Some(&current), "rebased")?;
                job.repository().rebase(&request)
            }
        },
    )
    .destructive(
        OpKind::Rebase,
        CaptureScope::new().with_branch(update.current.as_ref()),
    );
    let label = format!("Rebased {} onto {}", update.current, update.name);
    run(model, job, label, None, window, cx);
}

/// Queues `job` and reports its outcome with `label` as the success toast.
fn run(
    model: &Entity<RepositoryModel>,
    job: Job<lycoris_git::IntegrationOutcome>,
    label: String,
    rerun: Option<Rerun>,
    window: &mut Window,
    cx: &mut App,
) {
    let task = model.update(cx, |model, cx| model.enqueue(job, cx));
    let (model, window_handle) = (model.clone(), window.window_handle());
    cx.spawn(async move |cx| {
        // A failure was posted by the queue.
        let Ok(outcome) = task.await else {
            return;
        };
        let _ = window_handle.update(cx, |_, window, cx| {
            report_integration(&model, label, &outcome, rerun, window, cx);
        });
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn remote(name: &str) -> Remote {
        Remote {
            name: name.into(),
            fetch_url: "https://example.invalid/r.git".into(),
            push_url: "https://example.invalid/r.git".into(),
        }
    }

    #[test]
    fn a_forks_parent_is_preferred_then_origin_then_the_first_remote() {
        let name = |remotes: &[Remote]| {
            source_remote(remotes, ContributionTarget::Parent).map(|remote| remote.name.to_string())
        };
        assert_eq!(
            name(&[remote("origin"), remote("upstream")]).as_deref(),
            Some("upstream")
        );
        assert_eq!(
            name(&[remote("backup"), remote("origin")]).as_deref(),
            Some("origin")
        );
        assert_eq!(name(&[remote("backup")]).as_deref(), Some("backup"));
        assert_eq!(name(&[]), None);
    }

    /// Contributing to the fork itself updates from the fork's default branch.
    #[test]
    fn contributing_to_the_fork_prefers_origin_over_the_parent() {
        let name = |remotes: &[Remote]| {
            source_remote(remotes, ContributionTarget::Fork).map(|remote| remote.name.to_string())
        };
        assert_eq!(
            name(&[remote("upstream"), remote("origin")]).as_deref(),
            Some("origin")
        );
        assert_eq!(name(&[remote("upstream")]).as_deref(), Some("upstream"));
        assert_eq!(name(&[remote("backup")]).as_deref(), Some("backup"));
    }
}
