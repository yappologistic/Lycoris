//! Submodules: each open repository's submodule list, the "Submodules are out of
//! date" banner, and the jobs behind Init, Update and Sync URL.
//!
//! # What is read, and when
//!
//! [`SubmoduleMonitor`] reads a repository's submodules in the background when it opens and
//! when `HEAD` changes (a checkout or a pull moved the recorded commits), and again after
//! one of the jobs here. A repository without submodules costs one look at its index:
//! `git submodule` is never started for it. The repository settings sheet draws the list
//! kept here, so it opens without waiting.
//!
//! # The banner
//!
//! When a checked-out submodule is **behind** the commit the repository records, and
//! `submodule.recurse` is not on (git then moves submodules itself), the repository shows a
//! banner "Submodules are out of date" with an "Update submodules" button. It never blocks
//! anything, and one the user dismissed stays away until the submodules are up to date
//! again. A submodule that was never initialized is not "out of date": leaving one out is a
//! choice, and the settings sheet is where it is initialized.
//!
//! # Behind, or moved on purpose
//!
//! git's `+` only says the checked-out commit is not the recorded one. That is true after a
//! pull moved the recorded commit forward, and just as true after the user committed inside
//! the submodule or checked out something else there. Updating the second kind checks out
//! the recorded commit and leaves the user's commits behind, on a detached `HEAD` reachable
//! only through the submodule's reflog.
//!
//! So a submodule counts as behind only when the commit it has checked out is an ancestor
//! of the recorded one ([`SubmoduleMonitor::is_behind`]): updating it then only moves it
//! forward and leaves nothing behind. Only those raise the banner, and only those are what
//! its button updates. A submodule that is ahead of the recorded commit, beside it, or whose
//! repository has not fetched the recorded commit yet (the two cannot be compared) gets no
//! banner; the settings sheet lists it as "On another commit" and still offers the checkout
//! there, by name.
//!
//! # Jobs
//!
//! Init and Sync URL are local jobs; Update is a network job (it may clone or fetch) with
//! the app's credentials. All run on the repository's queue.

use std::collections::HashMap;
use std::sync::Arc;

use bstr::{BStr, BString, ByteSlice as _};
use gpui::{App, AppContext as _, Context, Entity, Global, Subscription, Task};
use lycoris_git::{GitError, Repository, RepositoryOptions, Submodule, SubmoduleState};
use lycoris_state::{
    Job, NewNotice, NoticeAction, NoticeId, Placement, RefreshScope, RepositoryEvent,
    RepositoryModel, Workspace, WorkspaceEvent,
};
use lycoris_store::RepoId;

use crate::notices::{self, HandlerKind};
use crate::sync::controller::network_access;
use crate::{AppState, git_jobs};

/// The banner's button.
pub const UPDATE_SUBMODULES_ACTION: &str = "Update submodules";
/// The banner's sentence.
pub const OUT_OF_DATE_TITLE: &str = "Submodules are out of date";

/// What one background read found.
struct Read {
    submodules: Arc<[Submodule]>,
    /// The paths of the submodules that are behind the recorded commit.
    behind: Arc<[BString]>,
    /// git moves submodules itself (`submodule.recurse`).
    recurse: bool,
}

/// Each open repository's submodules and its out-of-date banner.
pub struct SubmoduleMonitor {
    workspace: Entity<Workspace>,
    lists: HashMap<RepoId, Arc<[Submodule]>>,
    /// Per repository, the paths of the submodules an update only moves forward.
    behind: HashMap<RepoId, Arc<[BString]>>,
    banners: HashMap<RepoId, NoticeId>,
    /// The running read per repository; a newer one replaces it.
    reads: HashMap<RepoId, Task<()>>,
    tracked: HashMap<RepoId, Subscription>,
    _workspace: Subscription,
}

impl std::fmt::Debug for SubmoduleMonitor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SubmoduleMonitor")
            .field("lists", &self.lists)
            .finish_non_exhaustive()
    }
}

struct Monitor(Entity<SubmoduleMonitor>);

impl Global for Monitor {}

/// Starts the monitor and registers the banner's button.
pub(crate) fn init(cx: &mut App) {
    let workspace = AppState::global(cx).workspace.clone();
    let monitor = cx.new(|cx| SubmoduleMonitor::new(workspace, cx));
    cx.set_global(Monitor(monitor));
    notices::register(
        HandlerKind::Custom(UPDATE_SUBMODULES_ACTION.into()),
        |notice, _, _, cx| {
            if let Some(repo) = notice.scope {
                update(repo, None, cx);
            }
        },
        cx,
    );
}

/// The monitor, once the app has started.
pub fn monitor(cx: &App) -> Option<Entity<SubmoduleMonitor>> {
    cx.try_global::<Monitor>().map(|global| global.0.clone())
}

impl SubmoduleMonitor {
    fn new(workspace: Entity<Workspace>, cx: &mut Context<'_, Self>) -> SubmoduleMonitor {
        let subscription = cx.subscribe(&workspace, |this, _, event, cx| {
            if *event == WorkspaceEvent::RepositoriesChanged {
                this.track(cx);
            }
        });
        let mut monitor = SubmoduleMonitor {
            workspace,
            lists: HashMap::new(),
            behind: HashMap::new(),
            banners: HashMap::new(),
            reads: HashMap::new(),
            tracked: HashMap::new(),
            _workspace: subscription,
        };
        monitor.track(cx);
        monitor
    }

    /// Repository `id`'s submodules as last read; `None` until its first read ends.
    pub fn submodules(&self, id: RepoId) -> Option<&Arc<[Submodule]>> {
        self.lists.get(&id)
    }

    /// Whether repository `id`'s submodule at `path` is behind the recorded commit: the
    /// commit it has checked out is an ancestor of it, so an update leaves nothing behind.
    /// `false` for one the user moved elsewhere, and until the first read ends.
    pub fn is_behind(&self, id: RepoId, path: &BStr) -> bool {
        self.behind
            .get(&id)
            .is_some_and(|behind| behind.iter().any(|candidate| candidate == path))
    }

    /// Whether a read of repository `id` is running.
    pub fn is_reading(&self, id: RepoId) -> bool {
        self.reads.contains_key(&id)
    }

    /// Reads repository `id`'s submodules again. Nothing happens while it is not open.
    pub fn check(&mut self, id: RepoId, cx: &mut Context<'_, Self>) {
        let repository = self
            .workspace
            .read(cx)
            .repository(id, cx)
            .and_then(|model| model.read(cx).repository().cloned());
        if let Some(repository) = repository {
            self.read(id, repository, cx);
        }
    }

    /// Follows every listed repository, reads those already open, and forgets the ones that
    /// left the list.
    fn track(&mut self, cx: &mut Context<'_, Self>) {
        let models: Vec<Entity<RepositoryModel>> = self.workspace.read(cx).repositories().to_vec();
        let mut listed = Vec::with_capacity(models.len());
        for model in models {
            let id = model.read(cx).id;
            listed.push(id);
            if self.tracked.contains_key(&id) {
                continue;
            }
            let subscription = cx.subscribe(&model, |this, model, event, cx| {
                let RepositoryEvent::SnapshotChanged(scope) = event else {
                    return;
                };
                if !scope.intersects(RefreshScope::HEAD) {
                    return;
                }
                let model = model.read(cx);
                let id = model.id;
                if let Some(repository) = model.repository().cloned() {
                    this.read(id, repository, cx);
                }
            });
            self.tracked.insert(id, subscription);
            if let Some(repository) = model.read(cx).repository().cloned() {
                self.read(id, repository, cx);
            }
        }
        self.tracked.retain(|id, _| listed.contains(id));
        self.lists.retain(|id, _| listed.contains(id));
        self.behind.retain(|id, _| listed.contains(id));
        self.reads.retain(|id, _| listed.contains(id));
    }

    /// Reads the submodules in the background, then updates the list and the banner.
    fn read(&mut self, id: RepoId, repository: Arc<Repository>, cx: &mut Context<'_, Self>) {
        let task = cx.spawn(async move |this, cx| {
            let read = cx
                .background_spawn(async move {
                    let submodules: Arc<[Submodule]> = repository.submodules()?.into();
                    let behind: Arc<[BString]> = submodules
                        .iter()
                        .filter(|submodule| is_behind(&repository, submodule))
                        .map(|submodule| submodule.path.clone())
                        .collect();
                    // Only a repository with a submodule to move asks git for the setting.
                    let recurse = !behind.is_empty()
                        && repository
                            .config_origin("submodule.recurse")?
                            .is_some_and(|origin| is_true(&origin.value));
                    Ok::<_, GitError>(Read {
                        submodules,
                        behind,
                        recurse,
                    })
                })
                .await;
            this.update(cx, |this, cx| {
                this.reads.remove(&id);
                match read {
                    Ok(read) => this.apply(id, read, cx),
                    Err(error) => tracing::debug!(%error, "couldn't read the submodules"),
                }
                cx.notify();
            })
            .ok();
        });
        self.reads.insert(id, task);
    }

    /// Records the list and makes the repository's banner match it.
    fn apply(&mut self, id: RepoId, read: Read, cx: &mut Context<'_, Self>) {
        let wanted = !read.behind.is_empty() && !read.recurse;
        self.lists.insert(id, read.submodules);
        self.behind.insert(id, read.behind);
        if wanted == self.banners.contains_key(&id) {
            return;
        }
        let center = AppState::global(cx).notices.clone();
        if let Some(old) = self.banners.remove(&id) {
            center.update(cx, |center, cx| center.dismiss(old, cx));
            return;
        }
        let notice = NewNotice::info(OUT_OF_DATE_TITLE)
            .primary(NoticeAction::Custom(UPDATE_SUBMODULES_ACTION.into()))
            .placement(Placement::Banner)
            .scope(id);
        let posted = center.update(cx, |center, cx| center.post(notice, cx));
        self.banners.insert(id, posted);
    }
}

/// Whether `submodule` is behind the commit `repository` records for it: it is on another
/// commit, and that commit is an ancestor of the recorded one (see the module docs). One
/// `git merge-base` inside the submodule, and only for a submodule git marks `+`. A
/// submodule that cannot be opened or does not have the recorded commit is not behind:
/// nothing shows that an update would leave nothing behind. Blocks.
fn is_behind(repository: &Repository, submodule: &Submodule) -> bool {
    if submodule.state != SubmoduleState::OutOfDate {
        return false;
    }
    let (Some(recorded), Some(checked_out)) = (submodule.recorded, submodule.checked_out) else {
        return false;
    };
    let options = RepositoryOptions {
        env: repository.env().clone(),
        hidden_refs: repository.hidden_refs().clone(),
    };
    let folder = repository.work_dir().join(submodule.path.to_path_lossy());
    let Ok(inner) = Repository::discover_with(&folder, options) else {
        return false;
    };
    matches!(inner.merge_base(checked_out, recorded), Ok(Some(base)) if base == checked_out)
}

/// Whether a configuration value reads as true to git.
fn is_true(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "true" | "yes" | "on" | "1"
    )
}

/// Repository `repo`'s model, if it is listed.
fn model_of(repo: RepoId, cx: &App) -> Option<Entity<RepositoryModel>> {
    AppState::global(cx)
        .workspace
        .read(cx)
        .repository(repo, cx)
        .cloned()
}

/// After a submodule job: the working tree's status changed, and the list is read again.
fn settle(repo: RepoId, model: &Entity<RepositoryModel>, cx: &mut App) {
    model.update(cx, |model, cx| {
        model.refresh(RefreshScope::STATUS | RefreshScope::CONFIG, cx);
    });
    if let Some(monitor) = monitor(cx) {
        monitor.update(cx, |monitor, cx| monitor.check(repo, cx));
    }
}

/// Runs `job` on `model`'s queue and settles afterwards, whether it worked or not (a failed
/// update may have moved some submodules). The task ends when the list has been asked for
/// again.
fn run_then_settle(
    repo: RepoId,
    model: Entity<RepositoryModel>,
    job: Job<(), GitError>,
    cx: &mut App,
) -> Task<()> {
    let run = model.update(cx, |model, cx| model.enqueue(job, cx));
    cx.spawn(async move |cx| {
        // A failed job has reported itself in the notice centre.
        let _ = run.await;
        cx.update(|cx| settle(repo, &model, cx));
    })
}

/// Checks out the recorded commit in the submodule at `path` of repository `repo`, or with
/// `None` in every submodule that is behind it ([`SubmoduleMonitor::is_behind`]; one the user
/// moved on purpose is left where it is), as a network job (`git submodule update --init`).
pub fn update(repo: RepoId, path: Option<BString>, cx: &mut App) {
    update_task(repo, path, cx).detach();
}

/// [`update`], with the task that ends when the job did.
pub(crate) fn update_task(repo: RepoId, path: Option<BString>, cx: &mut App) -> Task<()> {
    let Some(model) = model_of(repo, cx) else {
        return Task::ready(());
    };
    let paths: Vec<BString> = match path {
        Some(path) => vec![path],
        None => monitor(cx)
            .and_then(|monitor| monitor.read(cx).behind.get(&repo).cloned())
            .map_or_else(Vec::new, |behind| behind.to_vec()),
    };
    if paths.is_empty() {
        return Task::ready(());
    }
    let (access, runtime) = network_access(cx);
    let job = git_jobs::network_job("Updating submodules", access, runtime, move |job, net| {
        let paths: Vec<&BStr> = paths.iter().map(|path| path.as_bstr()).collect();
        job.repository()
            .update_submodules(&paths, net, job.interrupt(), |progress| {
                job.report(progress);
            })
    });
    run_then_settle(repo, model, job, cx)
}

/// Registers the submodule at `path` in the repository's configuration (`git submodule
/// init`), as a job.
pub(crate) fn init_task(repo: RepoId, path: BString, cx: &mut App) -> Task<()> {
    let Some(model) = model_of(repo, cx) else {
        return Task::ready(());
    };
    let job = Job::local("Initializing submodule", move |job| {
        job.repository().init_submodule(path.as_bstr())
    });
    run_then_settle(repo, model, job, cx)
}

/// Copies the submodule's URL from `.gitmodules` into the configuration (`git submodule
/// sync`), as a job.
pub(crate) fn sync_task(repo: RepoId, path: BString, cx: &mut App) -> Task<()> {
    let Some(model) = model_of(repo, cx) else {
        return Task::ready(());
    };
    let job = Job::local("Syncing submodule URL", move |job| {
        job.repository().sync_submodule(path.as_bstr())
    });
    run_then_settle(repo, model, job, cx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_truth_values_are_recognized() {
        for value in ["true", "True", "yes", "on", "1", " true "] {
            assert!(is_true(value), "{value}");
        }
        for value in ["false", "no", "off", "0", "", "check"] {
            assert!(!is_true(value), "{value}");
        }
    }
}
