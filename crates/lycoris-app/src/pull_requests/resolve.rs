//! "Resolve conflicts": a pull request that conflicts with its base, resolved here instead
//! of on github.com.
//!
//! [`resolve`] takes the user from the merge box to the conflict editor:
//!
//! 1. **Which clone.** A repository in Lycoris with a remote for the pull request's
//!    repository: one that has the head branch checked out, else the active one, else any
//!    other, which becomes active. One not opened since start-up is found by reading its
//!    remotes in the background. Without a clone the conflicts open on GitHub, and a notice
//!    offers to clone the repository.
//! 2. **Whether it makes sense.** A head the user cannot push to (a deleted fork, a fork that
//!    does not take edits from maintainers) and another operation in progress are said, and
//!    nothing starts. A merge already waiting on the head branch is simply shown.
//! 3. **Fetch**, as one cancellable network job: the latest base, then the head, with the
//!    remote and the tracking branch a checkout would make ([`super::checkout`]). Until it is
//!    done no branch moved and no file changed, so a failure or a cancel leaves
//!    everything as it was (at most a remote for the fork was added).
//! 4. **Check out** the head. A local branch behind it is fast-forwarded; one that diverged is
//!    checked out with "Pull" offered, and nothing is merged: a merge on top of it could not be
//!    pushed. Uncommitted changes are stashed first, after asking. A branch checked out in
//!    another worktree is resolved in that worktree.
//! 5. **Merge** the base, recorded for Undo like every merge. Conflicts open in the
//!    [`ConflictEditor`] over the Changes screen; a merge without conflicts says so.
//!
//! What follows (offering the push once the merge is concluded, the way back after an abort)
//! is in [`mod@track`]. Nothing here pushes by itself.
//!
//! Every step acts on the repository it started in. When the user switched to another one
//! meanwhile, nothing opens over it: a notice says where the conflicts wait.

mod stash;
pub(crate) mod track;

use std::path::PathBuf;

use bstr::{BString, ByteSlice as _};
use futures::channel::oneshot;
use gpui::{App, AppContext as _, AsyncApp, Entity, Global, Task};
use lycoris_git::{
    CaptureScope, CarryChanges, CheckoutOutcome, CheckoutTarget, Head, IntegrationOutcome,
    Interrupt, MergeRequest, Oid, OpKind, Operation, PullMode, PullOutcome, PullRequest, RefError,
    RemoteRepo, Repository,
};
use lycoris_github::{
    MergeFacts, MergeStateStatus, Mergeable, PullDetail, PullState, PullSummary, RepoRef,
};
use lycoris_state::{
    Job, JobOutcome, NewNotice, Notice, NoticeAction, RepoSnapshot, RepoState, RepositoryModel,
};
use lycoris_store::RepoId;

use super::checkout::{self, Fetched, Plan};
use super::context::{GitHubRepo, remote_repo};
use super::urls;
use crate::conflicts::{ConflictEditor, has_content};
use crate::github_status::open_web;
use crate::navigation::{in_main_window, navigate};
use crate::notices::HandlerKind;
use crate::screens::Screen;
use crate::screens::branches::{active_model, ops};
use crate::screens::pull_requests::detail::viewer_account;
use crate::sync::controller::network_access;
use crate::sync::verb::{name_on_remote, remote_of};
use crate::{AppState, git_jobs, notices};
use track::{Resolution, Resolutions};

/// The button of the notice shown when the pull request's repository is not in Lycoris.
pub const CLONE_ACTION: &str = "Clone repository…";

/// Said when another merge, rebase or the like is in progress.
const FINISH_FIRST: &str = "Finish the operation in progress first, then resolve the conflicts";

/// The repository each showing [`CLONE_ACTION`] notice offers to clone.
#[derive(Default)]
struct CloneOffer(Option<String>);

impl Global for CloneOffer {}

/// An open pull request that conflicts with its base: what resolving it takes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ConflictedPull {
    /// The repository the pull request belongs to (its base).
    repo: RemoteRepo,
    /// The pull request.
    pull: PullSummary,
    /// Whether the viewer may write to `repo`.
    writes: bool,
    /// Whether the viewer opened it.
    is_author: bool,
}

impl ConflictedPull {
    /// `pull` of `repo`, when it is open and GitHub says it conflicts with its base.
    pub(crate) fn of(
        repo: &RemoteRepo,
        pull: &PullDetail,
        summary: PullSummary,
    ) -> Option<ConflictedPull> {
        (pull.state == PullState::Open && has_conflicts(&pull.merge)).then(|| ConflictedPull {
            repo: repo.clone(),
            pull: summary,
            writes: pull.merge.viewer.merge,
            is_author: pull.viewer.is_author,
        })
    }

    /// Its page on GitHub, which identifies it.
    pub(crate) fn url(&self) -> &str {
        &self.pull.url
    }

    /// Its conflicts on GitHub.
    fn web(&self) -> String {
        format!("{}/conflicts", self.pull.url)
    }

    /// Whether `remote` points at `owner`/`name` on the pull request's host.
    fn is_at(&self, remote: &lycoris_git::Remote, owner: &str, name: &str) -> bool {
        remote_repo(remote).is_some_and(|hosted| {
            hosted.host.eq_ignore_ascii_case(&self.repo.host)
                && hosted.owner.eq_ignore_ascii_case(owner)
                && hosted.name.eq_ignore_ascii_case(name)
        })
    }

    /// The remote of `remotes` that points at the pull request's repository.
    fn base_remote(&self, remotes: &[lycoris_git::Remote]) -> Option<GitHubRepo> {
        let remote = remotes
            .iter()
            .find(|remote| self.is_at(remote, &self.repo.owner, &self.repo.name))?;
        Some(GitHubRepo {
            host: self.repo.host.clone(),
            repo: RepoRef::new(self.repo.owner.clone(), self.repo.name.clone()),
            remote: remote.name.to_str_lossy().into_owned(),
        })
    }

    /// Whether the current branch of `snapshot` tracks the head branch on the head
    /// repository.
    fn checked_out(&self, snapshot: &RepoSnapshot) -> bool {
        let (Some(head), Some(upstream)) = (&self.pull.head.repo, snapshot.current_upstream())
        else {
            return false;
        };
        let tracking = upstream.name.as_bstr();
        remote_of(tracking, &snapshot.remotes).is_some_and(|remote| {
            self.is_at(remote, &head.owner, &head.name)
                && name_on_remote(tracking, remote)
                    == Some(self.pull.head.branch.as_bytes().as_bstr())
        })
    }

    /// Why a resolution could not reach the pull request, if it could not; `login` is the
    /// viewer's.
    fn cannot_push(&self, login: Option<&str>) -> Option<&'static str> {
        let Some(head) = &self.pull.head.repo else {
            return Some("Its fork was deleted, so there is no branch to push the result to.");
        };
        let own = login.is_some_and(|login| login.eq_ignore_ascii_case(&head.owner));
        if own || self.is_author {
            return None;
        }
        let fork = !(head.owner.eq_ignore_ascii_case(&self.repo.owner)
            && head.name.eq_ignore_ascii_case(&self.repo.name));
        if fork && self.pull.maintainer_can_modify == Some(false) {
            return Some("Its author did not allow edits from maintainers.");
        }
        (!self.writes).then_some("You don't have write access to its repository.")
    }
}

/// Whether GitHub reports conflicts with the base.
fn has_conflicts(facts: &MergeFacts) -> bool {
    facts.mergeable == Mergeable::Conflicting || facts.state == MergeStateStatus::Dirty
}

/// Registers the notices' buttons and follows the resolutions. Called from [`super::init`].
pub(super) fn init(cx: &mut App) {
    track::init(cx);
    notices::register(
        HandlerKind::Custom(CLONE_ACTION.into()),
        |notice, _, _, cx| {
            dismiss(notice, cx);
            if let Some(url) = cx.default_global::<CloneOffer>().0.take() {
                crate::repositories::clone_dialog::open_with_url(url, cx);
            }
        },
        cx,
    );
}

/// Takes a notice whose button was pressed away.
fn dismiss(notice: &Notice, cx: &mut App) {
    let id = notice.id;
    let notices = AppState::global(cx).notices.clone();
    notices.update(cx, |notices, cx| notices.dismiss(id, cx));
}

/// Runs "Resolve conflicts" for `pull` (module docs).
pub(crate) fn resolve(pull: &ConflictedPull, cx: &mut App) {
    if Resolutions::is_preparing(pull.url(), cx) {
        return;
    }
    if let Some(id) = open_clone(pull, cx) {
        continue_in(id, pull.clone(), cx);
        return;
    }
    // No open repository is its clone: look at the ones not read since start-up.
    let workspace = AppState::global(cx).workspace.read(cx);
    let options = workspace.services().options.clone();
    let unread: Vec<(RepoId, PathBuf)> = workspace
        .repositories()
        .iter()
        .map(|model| model.read(cx))
        .filter(|model| model.snapshot().is_none())
        .map(|model| (model.id, model.path().to_owned()))
        .collect();
    if unread.is_empty() {
        not_here(pull, cx);
        return;
    }
    let wanted = pull.clone();
    let found = cx.background_spawn(async move {
        unread.into_iter().find_map(|(id, path)| {
            let repository = Repository::discover_with(&path, options.clone()).ok()?;
            wanted.base_remote(&repository.remotes().ok()?)?;
            Some(id)
        })
    });
    let pull = pull.clone();
    let looking = Resolutions::prepare(pull.url(), cx);
    cx.spawn(async move |cx| {
        let found = found.await;
        drop(looking);
        cx.update(|cx| match found {
            Some(id) => continue_in(id, pull, cx),
            None => not_here(&pull, cx),
        });
    })
    .detach();
}

/// The open repository to resolve `pull` in: one with the head checked out, else the active
/// one, else the first that has a remote for the pull request's repository.
fn open_clone(pull: &ConflictedPull, cx: &App) -> Option<RepoId> {
    let workspace = AppState::global(cx).workspace.read(cx);
    let active = workspace.active(cx);
    let mut clones: Vec<(RepoId, bool)> = active
        .into_iter()
        .chain(
            workspace
                .repositories()
                .iter()
                .filter(|model| Some(*model) != active),
        )
        .filter_map(|model| {
            let model = model.read(cx);
            let snapshot = model.snapshot()?;
            pull.base_remote(&snapshot.remotes)?;
            Some((model.id, pull.checked_out(snapshot)))
        })
        .collect();
    clones.sort_by_key(|(_, checked_out)| !checked_out);
    clones.first().map(|(id, _)| *id)
}

/// The way out without a clone: the conflicts on GitHub, and an offer to clone.
fn not_here(pull: &ConflictedPull, cx: &mut App) {
    open_web(&pull.web(), cx);
    let repo = RepoRef::new(pull.repo.owner.clone(), pull.repo.name.clone());
    let clone = format!("{}.git", urls::repository(&pull.repo.host, &repo));
    cx.set_global(CloneOffer(Some(clone)));
    notices::post(
        NewNotice::info(format!(
            "{}/{} isn't in Lycoris, so its conflicts opened on GitHub",
            pull.repo.owner, pull.repo.name
        ))
        .action(NoticeAction::Custom(CLONE_ACTION.into())),
        cx,
    );
}

/// Makes repository `id` active and resolves `pull` there, once it has been read.
fn continue_in(id: RepoId, pull: ConflictedPull, cx: &mut App) {
    let workspace = AppState::global(cx).workspace.clone();
    let Some(model) = workspace.read(cx).repository(id, cx).cloned() else {
        return;
    };
    if active_model(cx).as_ref() != Some(&model) {
        workspace.update(cx, |workspace, cx| workspace.activate(id, cx));
    }
    if model.read(cx).snapshot().is_some() {
        begin(&model, pull, cx);
        return;
    }
    let read = opened(&model, cx);
    let looking = Resolutions::prepare(pull.url(), cx);
    cx.spawn(async move |cx| {
        let read = read.await;
        drop(looking);
        cx.update(|cx| {
            // Someone who went on to another repository meanwhile is left there.
            if read && active_model(cx).as_ref() == Some(&model) {
                begin(&model, pull, cx);
            }
        });
    })
    .detach();
}

/// Resolves once `model` has a snapshot (`true`), or cannot be opened (`false`: its own
/// screen says why).
fn opened(model: &Entity<RepositoryModel>, cx: &mut App) -> Task<bool> {
    let (sender, receiver) = oneshot::channel();
    let mut sender = Some(sender);
    let events = cx.subscribe(model, move |model, _, cx| {
        let model = model.read(cx);
        let read = model.snapshot().is_some();
        if (read || !matches!(model.state(), RepoState::Idle | RepoState::Opening))
            && let Some(sender) = sender.take()
        {
            sender.send(read).ok();
        }
    });
    cx.spawn(async move |_| {
        let read = receiver.await.unwrap_or(false);
        drop(events);
        read
    })
}

/// Checks that resolving `pull` in `model` makes sense now, then fetches (module docs, 2
/// and 3).
fn begin(model: &Entity<RepositoryModel>, pull: ConflictedPull, cx: &mut App) {
    let repo = model.read(cx).id;
    let Some(snapshot) = model.read(cx).snapshot().cloned() else {
        return;
    };
    let conflicted = snapshot
        .status
        .entries
        .iter()
        .any(|entry| entry.conflict.is_some());
    let merging = matches!(*snapshot.operation, Operation::Merge { .. });
    if pull.checked_out(&snapshot) && (merging || conflicted) {
        let first = snapshot
            .status
            .entries
            .iter()
            .find(|entry| entry.conflict.is_some_and(has_content))
            .map(|entry| entry.path.clone());
        show(first, cx);
        return;
    }
    if *snapshot.operation != Operation::None || conflicted {
        notices::post(NewNotice::warning(FINISH_FIRST).scope(repo), cx);
        return;
    }
    let login = viewer_account(&pull.repo, cx).map(|(_, viewer)| viewer.login);
    if let Some(why) = pull.cannot_push(login.as_deref()) {
        notices::post(
            NewNotice::warning(format!(
                "You can't push to #{}'s branch, so its conflicts can't be resolved here",
                pull.pull.number
            ))
            .detail(why)
            .action(NoticeAction::Open(pull.web().into()))
            .scope(repo),
            cx,
        );
        return;
    }
    let Some(github) = pull.base_remote(&snapshot.remotes) else {
        return;
    };
    let plan = checkout::plan(&snapshot, &github, &pull.pull);
    let Plan::Track {
        remote,
        branch,
        local,
        ..
    } = plan.clone()
    else {
        return;
    };
    let steps = Steps {
        model: model.clone(),
        theirs: format!("{}/{}", github.remote, pull.pull.base),
        pull,
        remote,
        branch,
        local,
        back: snapshot
            .head
            .branch_name()
            .map(|name| name.to_str_lossy().into_owned()),
    };
    steps.fetch(plan, github, cx);
}

/// Shows a merge that waits on conflicts: `first` in the conflict editor over the Changes
/// screen, or that screen alone when no file has both sides to compare.
fn show(first: Option<BString>, cx: &mut App) {
    navigate(Screen::Changes, cx);
    if let Some(path) = first {
        ConflictEditor::open(path, cx);
    }
}

/// What the fetch found.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Prepared {
    /// Ready to check out and merge.
    Ready {
        /// How the local branch stands to the head.
        head: Fetched,
        /// Whether tracked files have uncommitted changes.
        dirty: bool,
    },
    /// An operation started, or files are conflicted, since the user asked.
    Busy,
    /// The head branch is checked out in the worktree at this path.
    Elsewhere(PathBuf),
}

/// How the merge job ended.
struct Merged {
    /// git's answer; `None` when the branch or the operation changed before the job ran, so
    /// nothing was merged.
    outcome: Option<IntegrationOutcome>,
    /// The commit the branch was at, and the base's.
    before: Oid,
    theirs: Oid,
    /// The first conflicted file with content on both sides.
    first: Option<BString>,
    /// Whether the head on GitHub already has everything the branch has.
    pushed: bool,
}

/// One resolution on its way: the repository, the pull request, and the names in it.
#[derive(Clone)]
struct Steps {
    model: Entity<RepositoryModel>,
    pull: ConflictedPull,
    /// The base as git resolves it (`origin/main`).
    theirs: String,
    /// The head repository's remote, the branch's name there, and the local branch.
    remote: String,
    branch: String,
    local: String,
    /// The branch checked out when the user asked.
    back: Option<String>,
}

impl Steps {
    fn repo(&self, cx: &App) -> RepoId {
        self.model.read(cx).id
    }

    fn is_active(&self, cx: &App) -> bool {
        active_model(cx).as_ref() == Some(&self.model)
    }

    fn post(&self, notice: NewNotice, cx: &mut App) {
        let repo = self.repo(cx);
        notices::post(notice.scope(repo), cx);
    }

    /// Whether the head branch is checked out here.
    fn is_current(&self, cx: &App) -> bool {
        self.model.read(cx).snapshot().is_some_and(|snapshot| {
            snapshot
                .head
                .branch_name()
                .is_some_and(|name| name == self.local.as_str())
        })
    }

    /// Fetches the base and the head, then goes on with what they show.
    fn fetch(self, plan: Plan, github: GitHubRepo, cx: &mut App) {
        let (access, runtime) = network_access(cx);
        let number = self.pull.pull.number;
        let base = self.pull.pull.base.clone();
        let local = self.local.clone();
        let theirs = tracking_ref(&self.theirs);
        let job = git_jobs::network_job(
            format!("Fetching pull request #{number} and {base}"),
            access,
            runtime,
            move |job, net| {
                let repository = job.repository();
                if is_busy(repository)? {
                    return Ok(Prepared::Busy);
                }
                if let Some(path) = worktree_with(repository, &local)? {
                    return Ok(Prepared::Elsewhere(path));
                }
                // The base first: nothing local is made until everything arrived.
                repository.fetch_pull_request(
                    &github.remote,
                    number,
                    Some(&base),
                    net,
                    |progress| job.report(progress),
                    job.interrupt(),
                )?;
                if repository.resolve_commit(&theirs)?.is_none() {
                    return Err(RefError::NotFound { name: base.clone() });
                }
                let head = checkout::fetch_head(&plan, job, net)?;
                let dirty = ops::has_tracked_changes(&repository.status(job.interrupt())?);
                Ok(Prepared::Ready { head, dirty })
            },
        );
        let fetching = self.model.update(cx, |model, cx| model.enqueue(job, cx));
        let preparing = Resolutions::prepare(self.pull.url(), cx);
        cx.spawn(async move |cx| {
            // A failed or cancelled fetch was reported by the queue; nothing changed.
            if let Ok(outcome) = fetching.await {
                self.go_on(outcome.value, cx).await;
            }
            drop(preparing);
        })
        .detach();
    }

    async fn go_on(self, prepared: Prepared, cx: &mut AsyncApp) {
        match prepared {
            Prepared::Busy => cx.update(|cx| self.post(NewNotice::warning(FINISH_FIRST), cx)),
            Prepared::Elsewhere(path) => cx.update(|cx| self.go_to_worktree(path, cx)),
            Prepared::Ready {
                head: Fetched::Diverged { upstream },
                ..
            } => cx.update(|cx| {
                self.post(checkout::diverged_notice(&self.local, &upstream), cx);
                if !self.is_current(cx) {
                    let target = CheckoutTarget::Branch(self.local.as_str().into());
                    crate::screens::branches::switch_to(&self.model, target, cx);
                }
            }),
            Prepared::Ready { head, dirty: true } => cx.update(|cx| self.ask_to_stash(head, cx)),
            Prepared::Ready { head, dirty: false } => {
                self.check_out_and_merge(head, false, cx).await;
            }
        }
    }

    /// Resolves the pull request in the worktree at `path`, which has the head checked out.
    fn go_to_worktree(self, path: PathBuf, cx: &mut App) {
        if !self.is_active(cx) {
            self.post(
                NewNotice::info(format!(
                    "{} is checked out in another worktree; resolve the conflicts there",
                    self.local
                )),
                cx,
            );
            return;
        }
        let workspace = AppState::global(cx).workspace.clone();
        let adding = workspace.update(cx, |workspace, cx| workspace.add(path, cx));
        cx.spawn(async move |cx| {
            let added = adding.await;
            cx.update(|cx| match added {
                Ok(added) => continue_in(added.id, self.pull, cx),
                Err(error) => {
                    notices::post(
                        NewNotice::error(format!(
                            "Couldn't open the worktree {} is checked out in",
                            self.local
                        ))
                        .caused_by(&error),
                        cx,
                    );
                }
            });
        })
        .detach();
    }

    /// Asks to stash the uncommitted changes, then goes on. A user who is in another
    /// repository by now is told instead.
    fn ask_to_stash(self, head: Fetched, cx: &mut App) {
        if !self.is_active(cx) {
            self.post(
                NewNotice::warning(format!(
                    "Commit or stash your changes, then resolve the conflicts of #{}",
                    self.pull.pull.number
                )),
                cx,
            );
            return;
        }
        let number = self.pull.pull.number;
        stash::ask(
            number,
            move |cx| {
                let steps = self.clone();
                let head = head.clone();
                let preparing = Resolutions::prepare(steps.pull.url(), cx);
                cx.spawn(async move |cx| {
                    steps.check_out_and_merge(head, true, cx).await;
                    drop(preparing);
                })
                .detach();
            },
            cx,
        );
    }

    /// Checks the head out at its latest commit and merges the base into it, stashing the
    /// uncommitted changes first when `stash`. Every step is its own undoable job, and each
    /// stops the rest when it does not do its part.
    async fn check_out_and_merge(self, head: Fetched, stash: bool, cx: &mut AsyncApp) {
        let mut stashed = None;
        if cx.update(|cx| self.is_current(cx)) {
            if stash {
                let label = format!("lycoris: auto-stash on {}", self.local);
                let job = Job::local("Stashing local changes", move |job| {
                    job.repository().stash_push(Some(&label), true)
                });
                let stashing = cx.update(|cx| self.enqueue(job, cx));
                let Ok(outcome) = stashing.await else {
                    return;
                };
                stashed = outcome.value;
            }
            if matches!(head, Fetched::Behind { .. }) && !self.pull_forward(cx).await {
                self.give_back(stashed, cx);
                return;
            }
        } else {
            if let Fetched::Behind { head } = head {
                // Runs before the switch, which queues behind it.
                cx.update(|cx| checkout::fast_forward(&self.model, &self.local, head, cx));
            }
            let target = CheckoutTarget::Branch(self.local.as_str().into());
            let carry = if stash {
                CarryChanges::Stash
            } else {
                CarryChanges::Carry
            };
            let switched = cx
                .update(|cx| ops::checkout(&self.model, target, carry, cx))
                .await;
            match switched.map(|outcome| outcome.value) {
                Some(CheckoutOutcome::Switched) => {}
                // Untracked files the head has too: they can only be stashed.
                Some(CheckoutOutcome::WouldOverwrite { .. }) => {
                    cx.update(|cx| self.ask_to_stash(Fetched::Ready, cx));
                    return;
                }
                None => return,
            }
        }
        self.merge(stashed, cx).await;
    }

    fn enqueue<T, E>(
        &self,
        job: Job<T, E>,
        cx: &mut App,
    ) -> Task<Result<JobOutcome<T>, lycoris_state::JobError<E>>>
    where
        T: Send + 'static,
        E: lycoris_state::JobFailure,
    {
        self.model.update(cx, |model, cx| model.enqueue(job, cx))
    }

    /// Fast-forwards the checked-out head branch to the head on GitHub. `false` when it did
    /// not get there.
    async fn pull_forward(&self, cx: &mut AsyncApp) -> bool {
        let pulling = cx.update(|cx| {
            let (access, runtime) = network_access(cx);
            let request = PullRequest {
                mode: PullMode::FastForwardOnly,
            };
            let label = format!("Fast-forwarding {}", self.local);
            let job = git_jobs::network_job(label, access, runtime, move |job, net| {
                job.repository().pull(
                    &request,
                    net,
                    |progress| job.report(progress),
                    job.interrupt(),
                )
            })
            .destructive(OpKind::Merge, CaptureScope::new());
            self.enqueue(job, cx)
        });
        let Ok(outcome) = pulling.await else {
            return false;
        };
        let forward = matches!(
            outcome.value,
            PullOutcome::UpToDate | PullOutcome::FastForwarded { .. }
        );
        if !forward {
            cx.update(|cx| {
                self.post(
                    NewNotice::warning(format!(
                        "Couldn't bring {} up to date; pull it, then resolve the conflicts",
                        self.local
                    )),
                    cx,
                );
            });
        }
        forward
    }

    /// Offers `stashed` back after a step that stopped before the merge.
    fn give_back(&self, stashed: Option<Oid>, cx: &mut AsyncApp) {
        if let Some(stash) = stashed {
            cx.update(|cx| {
                crate::screens::branches::auto_stash::offer(&self.model, &self.local, stash, cx);
            });
        }
    }

    /// Merges the base into the checked-out head branch and shows what came of it.
    async fn merge(self, stashed: Option<Oid>, cx: &mut AsyncApp) {
        let (theirs, local) = (self.theirs.clone(), self.local.clone());
        let head = tracking_ref(&format!("{}/{}", self.remote, self.branch));
        let job = Job::local(format!("Merging {theirs} into {local}"), move |job| {
            merge_base_into(job.repository(), &local, &theirs, &head, job.interrupt())
        })
        .destructive(OpKind::Merge, CaptureScope::new());
        let merging = cx.update(|cx| self.enqueue(job, cx));
        let Ok(outcome) = merging.await else {
            // git's own words were posted by the queue; the head stays checked out.
            self.give_back(stashed, cx);
            return;
        };
        cx.update(|cx| self.report(stashed, &outcome, cx));
    }

    fn report(self, stashed: Option<Oid>, job: &JobOutcome<Merged>, cx: &mut App) {
        let Merged {
            outcome,
            before,
            theirs,
            first,
            pushed,
        } = &job.value;
        let number = self.pull.pull.number;
        let resolution = Resolution {
            url: self.pull.url().to_owned(),
            number,
            local: self.local.clone(),
            remote: self.remote.clone(),
            branch: self.branch.clone(),
            base: self.theirs.clone(),
            before: *before,
            theirs: *theirs,
            back: self.back.clone().filter(|back| *back != self.local),
            stashed,
        };
        let Some(outcome) = outcome else {
            self.post(
                NewNotice::warning(format!(
                    "{} is no longer checked out; nothing was merged",
                    self.local
                )),
                cx,
            );
            offer_stash(&self.model, &resolution, cx);
            return;
        };
        match outcome {
            IntegrationOutcome::Done { .. } => {
                let title = format!(
                    "Merged {} into {} without conflicts. Push it to update #{number}",
                    self.theirs, self.local
                );
                Resolutions::offer(&self.model, resolution, title, job.oplog, cx);
            }
            IntegrationOutcome::UpToDate | IntegrationOutcome::Empty if *pushed => {
                self.post(
                    NewNotice::info(format!(
                        "#{number} already has the latest {}; GitHub may take a moment to \
                         notice",
                        self.theirs
                    )),
                    cx,
                );
                offer_stash(&self.model, &resolution, cx);
            }
            IntegrationOutcome::UpToDate | IntegrationOutcome::Empty => {
                let title = format!(
                    "{} already has the latest {}. Push it to update #{number}",
                    self.local, self.theirs
                );
                Resolutions::offer(&self.model, resolution, title, None, cx);
            }
            IntegrationOutcome::Stopped { .. } | IntegrationOutcome::CommitFailed { .. } => {
                let stopped = matches!(outcome, IntegrationOutcome::Stopped { .. });
                self.report_stop(outcome.clone(), job, cx);
                Resolutions::wait(&self.model, resolution, cx);
                if self.is_active(cx) {
                    show(first.clone().filter(|_| stopped), cx);
                } else {
                    let name = self.model.read(cx).name().clone();
                    notices::post(
                        NewNotice::info(format!(
                            "The conflicts of #{number} are waiting in {name}"
                        )),
                        cx,
                    );
                }
            }
            // The user's own files are in the way of the base's: they can only be stashed.
            IntegrationOutcome::WouldOverwrite { .. } => {
                // What was stashed before is a stash of its own, which the next one would hide.
                offer_stash(&self.model, &resolution, cx);
                self.ask_to_stash(Fetched::Ready, cx);
            }
        }
    }

    /// Hands the stop to the operation banner, as every merge does.
    fn report_stop(&self, outcome: IntegrationOutcome, job: &JobOutcome<Merged>, cx: &mut App) {
        let label = format!("Merged {} into {}", self.theirs, self.local);
        let report = JobOutcome {
            value: outcome,
            head: job.head.clone(),
            oplog: job.oplog,
            task: job.task,
        };
        let model = self.model.clone();
        in_main_window(cx, move |window, cx| {
            crate::operations::report_integration(&model, label, &report, None, window, cx);
        });
    }
}

/// Offers the changes `resolution` stashed on the head branch back, if it stashed any.
fn offer_stash(model: &Entity<RepositoryModel>, resolution: &Resolution, cx: &mut App) {
    if let Some(stash) = resolution.stashed {
        crate::screens::branches::auto_stash::offer(model, &resolution.local, stash, cx);
    }
}

/// The full name of the remote-tracking branch `name` (`origin/main`).
fn tracking_ref(name: &str) -> String {
    format!("refs/remotes/{name}")
}

/// Whether an operation is in progress or files are conflicted.
fn is_busy(repository: &Repository) -> Result<bool, RefError> {
    Ok(repository.operation()? != Operation::None
        || repository
            .status(&Interrupt::new())?
            .entries
            .iter()
            .any(|entry| entry.conflict.is_some()))
}

/// The other worktree that has the local branch `local` checked out.
fn worktree_with(repository: &Repository, local: &str) -> Result<Option<PathBuf>, RefError> {
    let here = repository
        .head()?
        .branch_name()
        .is_some_and(|name| name == local);
    if here {
        return Ok(None);
    }
    Ok(repository
        .worktrees()?
        .into_iter()
        .find(|worktree| {
            worktree.prunable.is_none() && worktree.branch_name().is_some_and(|name| name == local)
        })
        .map(|worktree| worktree.path))
}

/// The merge job: merges `theirs` into `local`, only while that branch is still the one
/// checked out and nothing else is in progress. `head` is the tracking ref of the head on
/// GitHub.
fn merge_base_into(
    repository: &Repository,
    local: &str,
    theirs: &str,
    head: &str,
    interrupt: &Interrupt,
) -> Result<Merged, RefError> {
    let not_found = |name: &str| RefError::NotFound {
        name: name.to_owned(),
    };
    let at = repository.head()?;
    let before = at.oid().ok_or_else(|| not_found(local))?;
    let base = repository
        .resolve_commit(&tracking_ref(theirs))?
        .ok_or_else(|| not_found(theirs))?;
    let mut merged = Merged {
        outcome: None,
        before,
        theirs: base,
        first: None,
        pushed: false,
    };
    let here = matches!(&at, Head::Branch { .. })
        && at.branch_name().is_some_and(|name| name == local)
        && repository.operation()? == Operation::None;
    if !here {
        return Ok(merged);
    }
    // The user asked for this merge, whatever `merge.ff` says about others. The full name: a
    // tag may be called `origin/main` too.
    let outcome = repository.merge(&MergeRequest {
        theirs: tracking_ref(theirs).into(),
        no_ff: true,
        squash: false,
    })?;
    match &outcome {
        IntegrationOutcome::Stopped { .. } => {
            merged.first = repository
                .status(interrupt)?
                .entries
                .iter()
                .find(|entry| entry.conflict.is_some_and(has_content))
                .map(|entry| entry.path.clone());
        }
        IntegrationOutcome::UpToDate | IntegrationOutcome::Empty => {
            merged.pushed = match repository.resolve_commit(head)? {
                Some(pushed) => repository.merge_base(before, pushed)? == Some(before),
                None => false,
            };
        }
        _ => {}
    }
    merged.outcome = Some(outcome);
    Ok(merged)
}

#[cfg(test)]
mod tests {
    use lycoris_github::PullHead;

    use super::*;

    /// #7 of octocat/Hello-World, from `head` (owner, name), `None` for a deleted fork.
    fn pull(head: Option<(&str, &str)>, maintainers: bool, writes: bool) -> ConflictedPull {
        ConflictedPull {
            repo: RemoteRepo {
                host: "github.com".into(),
                owner: "octocat".into(),
                name: "Hello-World".into(),
            },
            pull: PullSummary {
                number: 7,
                title: "Fix".into(),
                state: PullState::Open,
                draft: false,
                url: "https://github.com/octocat/Hello-World/pull/7".into(),
                author: Some("bob".into()),
                base: "main".into(),
                head: PullHead {
                    branch: "fix".into(),
                    sha: "1".repeat(40),
                    repo: head.map(|(owner, name)| RepoRef::new(owner, name)),
                },
                updated_at: chrono::DateTime::default(),
                maintainer_can_modify: Some(maintainers),
                review_decision: None,
                checks: None,
            },
            writes,
            is_author: false,
        }
    }

    #[test]
    fn a_head_the_viewer_cannot_push_to_says_why() {
        let same = Some(("octocat", "hello-world"));
        let fork = Some(("bob", "Hello-World"));
        let refused = |pull: &ConflictedPull, login| pull.cannot_push(Some(login)).is_some();
        assert!(!refused(&pull(same, false, true), "ada"));
        assert!(refused(&pull(same, false, false), "ada"), "read access");
        assert!(!refused(&pull(fork, true, true), "ada"), "edits allowed");
        assert!(refused(&pull(fork, true, false), "ada"), "not a maintainer");
        assert!(!refused(&pull(fork, false, false), "Bob"), "their own fork");
        assert_eq!(
            pull(fork, false, true).cannot_push(Some("ada")),
            Some("Its author did not allow edits from maintainers.")
        );
        assert!(refused(&pull(None, true, true), "bob"), "a deleted fork");
        let mut author = pull(fork, false, false);
        author.is_author = true;
        assert!(!refused(&author, "ada"), "an organisation's fork");
    }
}
