//! The operation banner: one `Placement::Banner` notice per repository while a merge,
//! rebase, cherry-pick, revert, patch series or bisect is in progress, or while files are
//! conflicted.
//!
//! [`OperationTracker`] follows every repository in the workspace. Whenever a refresh replaces
//! a part of a snapshot the banner depends on (the operation, the status, `HEAD`, branches), it
//! derives the banner from the snapshot ([`describe::banner`]) and replaces the posted notice
//! when the text or buttons changed. The buttons: the next step as the primary
//! button (Resolve while files are conflicted, Continue once nothing blocks it), then Show
//! details, Skip and Abort;
//! what each button does is registered in one place, `operations.rs`. Because the operation
//! is read from the git directory, the banner survives restarts and appears for operations
//! started in a terminal. A banner the user
//! dismissed stays away until what it says changes.
//!
//! git calls a file resolved as soon as it is staged, markers and all. So while an operation
//! waits with no conflicted file, the tracker also reads which staged files still contain
//! conflict markers (one batched background check, the one Continue asks with, the latest
//! read winning) and the banner says so instead of "ready to continue". Until that read
//! answers, the banner shown stays as it was.
//!
//! It also keeps what git does not record but the session learned from an operation's outcome
//! ([`Stop`]: an `edit` stop, a failed commit and its output), and the most files that were
//! conflicted at once during the operation. Whether Abort would lose resolutions is read from
//! git first ([`abort_loses_work`]: the files against `AUTO_MERGE`, which holds across
//! restarts); that peak count is the fallback when git kept nothing to compare with.

use std::collections::HashMap;

use bstr::BString;
use gpui::{App, AppContext as _, Context, Entity, Global, Subscription, Task};
use lycoris_git::{Interrupt, Operation, ResolutionWork};
use lycoris_state::{
    NewNotice, NoticeAction, NoticeId, Placement, RefreshScope, RepositoryEvent, RepositoryModel,
    WorkspaceEvent,
};
use lycoris_store::RepoId;

use super::control::staged_files_with_markers;
use super::describe::{self, BannerAction, BannerSpec, Stop};
use crate::AppState;

/// The parts of a snapshot the banner is derived from.
fn banner_scope() -> RefreshScope {
    RefreshScope::OPERATION | RefreshScope::STATUS | RefreshScope::HEAD | RefreshScope::BRANCHES
}

/// What the tracker knows about one repository.
#[derive(Default)]
struct Tracked {
    /// Why the operation in progress stopped, when an outcome said so.
    stop: Option<Stop>,
    /// The most files conflicted at once during the operation in progress.
    peak_conflicts: usize,
    /// The banner posted for it, and what it shows.
    banner: Option<(BannerSpec, NoticeId)>,
    /// Staged files that still contain conflict markers, as last read.
    marked: Vec<BString>,
    /// Whether a marker read is under way for the latest snapshot.
    reading: bool,
    /// That read; replacing it drops (cancels) an older one.
    marker_read: Option<Task<()>>,
    /// Keeps the subscription to the repository's events.
    events: Option<Subscription>,
}

/// Posts and updates the operation banner of every repository. One entity per app, created by
/// `operations::init`; reach it with [`OperationTracker::global`].
pub struct OperationTracker {
    repos: HashMap<RepoId, Tracked>,
    _workspace: Subscription,
}

struct GlobalTracker(Entity<OperationTracker>);

impl Global for GlobalTracker {}

impl std::fmt::Debug for OperationTracker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OperationTracker")
            .field("repositories", &self.repos.len())
            .finish_non_exhaustive()
    }
}

impl OperationTracker {
    /// Creates the tracker, follows the repositories listed now and installs it as a global.
    pub(crate) fn install(cx: &mut App) {
        let workspace = AppState::global(cx).workspace.clone();
        let tracker = cx.new(|cx| {
            let subscription = cx.subscribe(&workspace, |tracker: &mut Self, _, event, cx| {
                if matches!(
                    event,
                    WorkspaceEvent::RepositoriesChanged | WorkspaceEvent::ActiveChanged
                ) {
                    tracker.follow_all(cx);
                }
            });
            let mut tracker = OperationTracker {
                repos: HashMap::new(),
                _workspace: subscription,
            };
            tracker.follow_all(cx);
            tracker
        });
        cx.set_global(GlobalTracker(tracker));
    }

    /// The app's tracker, once `operations::init` has run.
    pub fn global(cx: &App) -> Option<Entity<OperationTracker>> {
        cx.try_global::<GlobalTracker>()
            .map(|tracker| tracker.0.clone())
    }

    /// Why the operation in progress in `repo` stopped, if an outcome said so.
    pub fn stop(&self, repo: RepoId) -> Option<&Stop> {
        self.repos
            .get(&repo)
            .and_then(|tracked| tracked.stop.as_ref())
    }

    /// The most files conflicted at once during the operation in progress in `repo`.
    pub fn peak_conflicts(&self, repo: RepoId) -> usize {
        self.repos
            .get(&repo)
            .map_or(0, |tracked| tracked.peak_conflicts)
    }

    /// Records why the operation in `model` stopped (or that the reason is unknown again) and
    /// updates its banner.
    pub(crate) fn set_stop(
        &mut self,
        model: &Entity<RepositoryModel>,
        stop: Option<Stop>,
        cx: &mut Context<'_, Self>,
    ) {
        let repo = model.read(cx).id;
        self.repos.entry(repo).or_default().stop = stop;
        self.sync(model, cx);
    }

    /// Subscribes to every listed repository not followed yet and forgets removed ones
    /// (dismissing their banners).
    fn follow_all(&mut self, cx: &mut Context<'_, Self>) {
        let models: Vec<Entity<RepositoryModel>> = AppState::global(cx)
            .workspace
            .read(cx)
            .repositories()
            .to_vec();
        let listed: Vec<RepoId> = models.iter().map(|model| model.read(cx).id).collect();
        let removed: Vec<RepoId> = self
            .repos
            .keys()
            .filter(|repo| !listed.contains(repo))
            .copied()
            .collect();
        for repo in removed {
            if let Some((_, notice)) = self.repos.remove(&repo).and_then(|tracked| tracked.banner) {
                dismiss(notice, cx);
            }
        }
        for model in models {
            let repo = model.read(cx).id;
            let tracked = self.repos.entry(repo).or_default();
            if tracked.events.is_some() {
                continue;
            }
            tracked.events = Some(cx.subscribe(&model, |tracker, model, event, cx| {
                let relevant = match event {
                    RepositoryEvent::StateChanged => true,
                    RepositoryEvent::SnapshotChanged(scope) => scope.intersects(banner_scope()),
                    RepositoryEvent::WatchLimited => false,
                };
                if relevant {
                    tracker.sync(&model, cx);
                }
            }));
            self.sync(&model, cx);
        }
    }

    /// Re-reads `model`'s marked files when the banner depends on them, and updates its
    /// banner.
    fn sync(&mut self, model: &Entity<RepositoryModel>, cx: &mut Context<'_, Self>) {
        self.read_markers(model, cx);
        self.post(model, cx);
    }

    /// Starts reading which staged files of `model` still contain conflict markers when an
    /// operation waits with nothing conflicted and no recorded stop; forgets them otherwise.
    fn read_markers(&mut self, model: &Entity<RepositoryModel>, cx: &mut Context<'_, Self>) {
        let repo = model.read(cx).id;
        let stopped = self.stop(repo).is_some();
        let needed = !stopped
            && model.read(cx).snapshot().is_some_and(|snapshot| {
                *snapshot.operation != Operation::None
                    && snapshot
                        .status
                        .entries
                        .iter()
                        .all(|entry| entry.conflict.is_none())
            });
        if !needed {
            let tracked = self.repos.entry(repo).or_default();
            tracked.marked.clear();
            tracked.reading = false;
            tracked.marker_read = None;
            return;
        }
        let marked = staged_files_with_markers(model, cx);
        let weak_model = model.downgrade();
        let read = cx.spawn(async move |tracker, cx| {
            let marked = marked.await;
            let _ = tracker.update(cx, |tracker, cx| {
                let Some(model) = weak_model.upgrade() else {
                    return;
                };
                if let Some(tracked) = tracker.repos.get_mut(&repo) {
                    tracked.marked = marked;
                    tracked.reading = false;
                }
                tracker.post(&model, cx);
            });
        });
        let tracked = self.repos.entry(repo).or_default();
        tracked.reading = true;
        tracked.marker_read = Some(read);
    }

    /// Derives `model`'s banner from its snapshot and posts it if it changed.
    fn post(&mut self, model: &Entity<RepositoryModel>, cx: &mut Context<'_, Self>) {
        let model = model.read(cx);
        let repo = model.id;
        let Some(snapshot) = model.snapshot().cloned() else {
            return;
        };
        let conflicts = snapshot
            .status
            .entries
            .iter()
            .filter(|entry| entry.conflict.is_some())
            .count();
        let tracked = self.repos.entry(repo).or_default();
        let in_progress = *snapshot.operation != Operation::None;
        if !in_progress {
            // What the session learned belongs to the operation that just ended.
            tracked.stop = None;
        }
        tracked.peak_conflicts = if in_progress || conflicts > 0 {
            tracked.peak_conflicts.max(conflicts)
        } else {
            0
        };
        if tracked.reading {
            // Whether it is ready depends on the markers: keep what is shown until they are read.
            return;
        }
        let spec = describe::banner(
            &snapshot.operation,
            conflicts,
            &tracked.marked,
            tracked.stop.as_ref(),
            &snapshot.branches,
            &snapshot.head,
        );
        if tracked.banner.as_ref().map(|(shown, _)| shown) == spec.as_ref() {
            return;
        }
        let previous = tracked.banner.take().map(|(_, notice)| notice);
        let notices = AppState::global(cx).notices.clone();
        let posted = spec.map(|spec| {
            let id = notices.update(cx, |notices, cx| {
                if let Some(previous) = previous {
                    notices.dismiss(previous, cx);
                }
                notices.post(banner_notice(&spec, repo), cx)
            });
            (spec, id)
        });
        if posted.is_none()
            && let Some(previous) = previous
        {
            dismiss(previous, cx);
        }
        if let Some(tracked) = self.repos.get_mut(&repo) {
            tracked.banner = posted;
        }
    }
}

/// Whether aborting the operation in progress in `model` would throw away conflict
/// resolutions. git's record decides when it has one (`Repository::resolution_work`: the
/// files against the tree git wrote when it stopped); otherwise whether this session saw more
/// files conflicted at once than are conflicted now. Reads in the background.
pub(crate) fn abort_loses_work(model: &Entity<RepositoryModel>, cx: &App) -> Task<bool> {
    let model = model.read(cx);
    let Some(repository) = model.repository().cloned() else {
        return Task::ready(false);
    };
    let conflicts = model.snapshot().map_or(0, |snapshot| {
        snapshot
            .status
            .entries
            .iter()
            .filter(|entry| entry.conflict.is_some())
            .count()
    });
    let peak =
        OperationTracker::global(cx).map_or(0, |tracker| tracker.read(cx).peak_conflicts(model.id));
    cx.background_spawn(async move {
        match repository.resolution_work(&Interrupt::new()) {
            Ok(ResolutionWork::Untouched) => false,
            Ok(ResolutionWork::Changed { .. }) => true,
            Ok(ResolutionWork::Unknown) => peak > conflicts,
            // Asking costs a click; not asking can cost the resolutions.
            Err(error) => {
                tracing::warn!(%error, "couldn't compare the files with AUTO_MERGE");
                true
            }
        }
    })
}

/// The notice that shows `spec` for `repo`.
fn banner_notice(spec: &BannerSpec, repo: RepoId) -> NewNotice {
    let button = |action: &BannerAction| NoticeAction::Custom(action.label().into());
    let mut notice = NewNotice::new(spec.severity, spec.title.clone())
        .placement(Placement::Banner)
        .scope(repo);
    if let Some(action) = &spec.primary {
        notice = notice.primary(button(action));
    }
    for action in &spec.secondary {
        notice = notice.action(button(action));
    }
    if let Some(detail) = &spec.detail {
        notice = notice.detail(detail.clone());
    }
    notice
}

fn dismiss(notice: NoticeId, cx: &mut App) {
    let notices = AppState::global(cx).notices.clone();
    notices.update(cx, |notices, cx| {
        notices.dismiss(notice, cx);
    });
}
