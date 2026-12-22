//! What follows a merge that [`super::resolve`] made: the push offered once the merge is
//! concluded, and the way back after an abort.
//!
//! [`Resolutions`] keeps one [`Resolution`] per repository, for the session. Whenever the
//! repository's operation, `HEAD` or branches change, it reads where the merge stands in the
//! background ([`Standing`]) and acts on it ([`next`]):
//!
//! - **concluded** (however: Continue, a commit, a terminal): a banner offers
//!   [`PUSH_ACTION`]. It pushes to the pull request's head branch by name, wherever a plain
//!   push of the local branch would go. The merge box offers the same button;
//! - **aborted**: a notice says that the pull request still conflicts and offers
//!   [`SWITCH_BACK_ACTION`] to the branch the user was on;
//! - **pushed**, undone, or the branch left behind: the offer goes away.
//!
//! Changes stashed on the head branch itself are offered back, once, when the merge is concluded
//! or aborted, or when there is nothing left to follow. After a restart the offer is gone, but the branch still shows what it has to push.

use std::collections::HashMap;

use gpui::{App, AppContext as _, Context, Entity, Global, Subscription, Task};
use lycoris_git::{CheckoutTarget, GitError, Oid, Operation, Repository};
use lycoris_state::{
    NewNotice, NoticeAction, NoticeId, Placement, RefreshScope, RepositoryEvent, RepositoryModel,
};
use lycoris_store::{OplogId, RepoId};

use super::{dismiss, tracking_ref};
use crate::notices::{self, HandlerKind};
use crate::sync::SyncController;
use crate::{AppState, screens};

/// The button that pushes a concluded resolution to the pull request's head branch.
pub const PUSH_ACTION: &str = "Push to pull request";

/// The button that returns to the branch checked out before an aborted resolution.
pub const SWITCH_BACK_ACTION: &str = "Switch back";

/// A merge of a pull request's base into its head.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Resolution {
    /// The pull request's page, which identifies it, and its number.
    pub(super) url: String,
    pub(super) number: u64,
    /// The local branch.
    pub(super) local: String,
    /// The remote and the branch there that the pull request comes from.
    pub(super) remote: String,
    pub(super) branch: String,
    /// The base as git resolves it (`origin/main`).
    pub(super) base: String,
    /// The local branch's commit before the merge, and the base commit merged.
    pub(super) before: Oid,
    pub(super) theirs: Oid,
    /// The branch the user was on, when it was another one.
    pub(super) back: Option<String>,
    /// Changes stashed on the head branch before the merge.
    pub(super) stashed: Option<Oid>,
}

/// How far a resolution is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// The merge waits for its conflicts.
    Waiting,
    /// The push is offered by this banner.
    Offered(NoticeId),
}

/// One repository's resolution, followed.
struct Followed {
    resolution: Resolution,
    phase: Phase,
    /// The read of where it stands; a newer one replaces it.
    reading: Option<Task<()>>,
    _events: Subscription,
}

/// The resolutions of this session. One entity per app; see the module docs.
#[derive(Default)]
pub(crate) struct Resolutions {
    followed: HashMap<RepoId, Followed>,
    /// The pull requests whose merge is being prepared, by page.
    preparing: Vec<String>,
    /// The branch each repository's "Switch back" returns to.
    backs: HashMap<RepoId, String>,
}

struct GlobalResolutions(Entity<Resolutions>);

impl Global for GlobalResolutions {}

/// Keeps a pull request marked as being prepared until it is dropped.
pub(super) struct Preparing {
    url: String,
    ended: Option<futures::channel::oneshot::Sender<()>>,
}

impl Drop for Preparing {
    fn drop(&mut self) {
        if let Some(ended) = self.ended.take() {
            ended.send(()).ok();
        }
    }
}

impl std::fmt::Debug for Preparing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Preparing").field(&self.url).finish()
    }
}

/// Where a repository stands to a resolution, read from git.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts of one git read, matched on together"
)]
struct Standing {
    /// An operation is in progress.
    busy: bool,
    /// The head branch is checked out.
    here: bool,
    /// `HEAD` is where it was before the merge.
    unmoved: bool,
    /// `HEAD` contains the base commit.
    merged: bool,
    /// The pull request's head on GitHub, as last seen, contains `HEAD`.
    pushed: bool,
}

impl Standing {
    fn read(repository: &Repository, resolution: &Resolution) -> Result<Standing, GitError> {
        let busy = repository.operation()? != Operation::None;
        let head = repository.head()?;
        let here = head
            .branch_name()
            .is_some_and(|name| name == resolution.local.as_str());
        let contains = |tip: Oid, commit: Oid| {
            Ok::<bool, GitError>(repository.merge_base(tip, commit)? == Some(commit))
        };
        let Some(at) = head.oid() else {
            return Ok(Standing {
                busy,
                here,
                ..Standing::default()
            });
        };
        let tracking = tracking_ref(&format!("{}/{}", resolution.remote, resolution.branch));
        let pushed = match repository.resolve_commit(&tracking)? {
            Some(tip) => contains(tip, at)?,
            None => false,
        };
        Ok(Standing {
            busy,
            here,
            unmoved: at == resolution.before,
            merged: contains(at, resolution.theirs)?,
            pushed,
        })
    }
}

/// What to do about a resolution.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    /// Nothing yet.
    Keep,
    /// The merge is concluded: offer the push.
    Offer,
    /// The merge was aborted: say so and offer the way back.
    Aborted,
    /// The merge was reopened (its commit undone): the push waits again.
    Reopened,
    /// Nothing is left to offer.
    Forget,
}

/// The step for a resolution that `offered` its push or not.
fn next(offered: bool, standing: &Standing) -> Step {
    match standing {
        Standing { busy: true, .. } if offered => Step::Reopened,
        Standing { busy: true, .. } => Step::Keep,
        Standing { here: false, .. } => Step::Forget,
        Standing {
            pushed: false,
            merged: true,
            ..
        } if offered => Step::Keep,
        Standing {
            pushed: false,
            merged: true,
            ..
        } => Step::Offer,
        Standing {
            unmoved: true,
            merged: false,
            ..
        } if !offered => Step::Aborted,
        _ => Step::Forget,
    }
}

/// Creates the entity and registers the notices' buttons.
pub(super) fn init(cx: &mut App) {
    let resolutions = cx.new(|_| Resolutions::default());
    cx.set_global(GlobalResolutions(resolutions));
    notices::register(
        HandlerKind::Custom(PUSH_ACTION.into()),
        |notice, _, _, cx| {
            let url = notice.scope.and_then(|repo| {
                let resolutions = Resolutions::global(cx)?.read(cx);
                Some(resolutions.followed.get(&repo)?.resolution.url.clone())
            });
            if let Some(url) = url {
                Resolutions::push(&url, cx);
            }
        },
        cx,
    );
    notices::register(
        HandlerKind::Custom(SWITCH_BACK_ACTION.into()),
        |notice, _, _, cx| {
            dismiss(notice, cx);
            let Some(repo) = notice.scope else {
                return;
            };
            let back = Resolutions::global(cx).and_then(|resolutions| {
                resolutions.update(cx, |resolutions, _| resolutions.backs.remove(&repo))
            });
            let model = AppState::global(cx)
                .workspace
                .read(cx)
                .repository(repo, cx)
                .cloned();
            if let (Some(back), Some(model)) = (back, model) {
                let target = CheckoutTarget::Branch(back.into());
                screens::branches::switch_to(&model, target, cx);
            }
        },
        cx,
    );
}

/// The repository changes that can move a resolution on.
fn watched() -> RefreshScope {
    RefreshScope::OPERATION | RefreshScope::HEAD | RefreshScope::BRANCHES
}

impl Resolutions {
    /// The app's resolutions, once [`init`] has run.
    pub(crate) fn global(cx: &App) -> Option<Entity<Resolutions>> {
        cx.try_global::<GlobalResolutions>()
            .map(|resolutions| resolutions.0.clone())
    }

    /// Whether the merge of the pull request at `url` is being prepared.
    pub(crate) fn is_preparing(url: &str, cx: &App) -> bool {
        Resolutions::global(cx).is_some_and(|resolutions| {
            let resolutions = resolutions.read(cx);
            resolutions.preparing.iter().any(|known| known == url)
        })
    }

    /// Whether the resolution of the pull request at `url` is concluded and waits to be
    /// pushed.
    pub(crate) fn is_ready_to_push(url: &str, cx: &App) -> bool {
        Resolutions::global(cx).is_some_and(|resolutions| {
            resolutions.read(cx).followed.values().any(|followed| {
                followed.resolution.url == url && matches!(followed.phase, Phase::Offered(_))
            })
        })
    }

    /// Marks the pull request at `url` as being prepared until the value returned is dropped.
    pub(super) fn prepare(url: &str, cx: &mut App) -> Preparing {
        let (ended, end) = futures::channel::oneshot::channel();
        if let Some(resolutions) = Resolutions::global(cx) {
            resolutions.update(cx, |resolutions, cx| {
                resolutions.preparing.push(url.to_owned());
                cx.notify();
                let url = url.to_owned();
                cx.spawn(async move |this, cx| {
                    end.await.ok();
                    this.update(cx, |this, cx| {
                        if let Some(at) = this.preparing.iter().position(|known| *known == url) {
                            this.preparing.remove(at);
                        }
                        cx.notify();
                    })
                    .ok();
                })
                .detach();
            });
        }
        Preparing {
            url: url.to_owned(),
            ended: Some(ended),
        }
    }

    /// Follows `resolution`, whose merge stopped on conflicts in `model`.
    pub(super) fn wait(model: &Entity<RepositoryModel>, resolution: Resolution, cx: &mut App) {
        if let Some(resolutions) = Resolutions::global(cx) {
            resolutions.update(cx, |this, cx| {
                this.follow(model, resolution, Phase::Waiting, cx);
            });
        }
    }

    /// Offers the push of `resolution`, whose merge needs nothing more, saying `title`.
    /// `merge` is the merge's entry for Undo.
    pub(super) fn offer(
        model: &Entity<RepositoryModel>,
        mut resolution: Resolution,
        title: String,
        merge: Option<OplogId>,
        cx: &mut App,
    ) {
        super::offer_stash(model, &resolution, cx);
        resolution.stashed = None;
        if let Some(resolutions) = Resolutions::global(cx) {
            resolutions.update(cx, |this, cx| {
                let notice = post_offer(model.read(cx).id, title, merge, cx);
                this.follow(model, resolution, Phase::Offered(notice), cx);
            });
        }
    }

    /// Pushes the concluded resolution of the pull request at `url` to its head branch.
    pub(crate) fn push(url: &str, cx: &mut App) {
        let Some(resolutions) = Resolutions::global(cx) else {
            return;
        };
        let found = resolutions
            .read(cx)
            .followed
            .iter()
            .find(|(_, followed)| {
                followed.resolution.url == url && matches!(followed.phase, Phase::Offered(_))
            })
            .map(|(repo, followed)| (*repo, followed.resolution.clone()));
        let Some((repo, resolution)) = found else {
            return;
        };
        let model = AppState::global(cx)
            .workspace
            .read(cx)
            .repository(repo, cx)
            .cloned();
        if let (Some(model), Some(controller)) = (model, SyncController::global(cx)) {
            controller.update(cx, |controller, cx| {
                controller.push_branch_to(
                    &model,
                    &resolution.local,
                    &resolution.remote,
                    &resolution.branch,
                    cx,
                );
            });
        }
    }

    fn follow(
        &mut self,
        model: &Entity<RepositoryModel>,
        resolution: Resolution,
        phase: Phase,
        cx: &mut Context<'_, Self>,
    ) {
        let repo = model.read(cx).id;
        self.forget(repo, cx);
        let events = cx.subscribe(model, |this, model, event, cx| {
            if let RepositoryEvent::SnapshotChanged(scope) = event
                && scope.intersects(watched())
            {
                this.look(&model, cx);
            }
        });
        self.followed.insert(
            repo,
            Followed {
                resolution,
                phase,
                reading: None,
                _events: events,
            },
        );
        self.look(model, cx);
        cx.notify();
    }

    /// Stops following `repo`'s resolution and takes its offer away.
    fn forget(&mut self, repo: RepoId, cx: &mut Context<'_, Self>) {
        if let Some(followed) = self.followed.remove(&repo) {
            take_back(followed.phase, cx);
            cx.notify();
        }
    }

    /// Reads where `model`'s resolution stands and acts on it; the latest read wins.
    fn look(&mut self, model: &Entity<RepositoryModel>, cx: &mut Context<'_, Self>) {
        let repo = model.read(cx).id;
        let (Some(followed), Some(repository)) = (
            self.followed.get_mut(&repo),
            model.read(cx).repository().cloned(),
        ) else {
            return;
        };
        let resolution = followed.resolution.clone();
        let read = cx.background_spawn(async move { Standing::read(&repository, &resolution) });
        let model = model.clone();
        followed.reading = Some(cx.spawn(async move |this, cx| {
            let standing = read.await;
            this.update(cx, |this, cx| match standing {
                Ok(standing) => this.act(&model, &standing, cx),
                Err(error) => {
                    tracing::warn!(%error, "couldn't read where the merge stands");
                }
            })
            .ok();
        }));
    }

    fn act(
        &mut self,
        model: &Entity<RepositoryModel>,
        standing: &Standing,
        cx: &mut Context<'_, Self>,
    ) {
        let repo = model.read(cx).id;
        let Some(followed) = self.followed.get_mut(&repo) else {
            return;
        };
        let resolution = followed.resolution.clone();
        match next(matches!(followed.phase, Phase::Offered(_)), standing) {
            Step::Keep => {}
            Step::Offer => {
                let title = format!(
                    "Resolved the conflicts of #{}. Push {} to update the pull request",
                    resolution.number, resolution.local
                );
                followed.phase = Phase::Offered(post_offer(repo, title, None, cx));
                // Offered back once: undoing and concluding again must not ask twice.
                followed.resolution.stashed = None;
                super::offer_stash(model, &resolution, cx);
                cx.notify();
            }
            Step::Reopened => {
                take_back(followed.phase, cx);
                followed.phase = Phase::Waiting;
                cx.notify();
            }
            Step::Aborted => {
                let mut notice = NewNotice::info(format!(
                    "#{} still conflicts with {}; you're on {}",
                    resolution.number, resolution.base, resolution.local
                ))
                .scope(repo);
                if let Some(back) = &resolution.back {
                    self.backs.insert(repo, back.clone());
                    notice = notice.action(NoticeAction::Custom(SWITCH_BACK_ACTION.into()));
                }
                notices::post(notice, cx);
                super::offer_stash(model, &resolution, cx);
                self.forget(repo, cx);
            }
            Step::Forget => {
                super::offer_stash(model, &resolution, cx);
                self.forget(repo, cx);
            }
        }
    }
}

/// Posts the banner that offers the push.
fn post_offer(repo: RepoId, title: String, merge: Option<OplogId>, cx: &mut App) -> NoticeId {
    let mut notice = NewNotice::success(title)
        .placement(Placement::Banner)
        .primary(NoticeAction::Custom(PUSH_ACTION.into()))
        .scope(repo);
    if let Some(merge) = merge {
        notice = notice.undo(merge);
    }
    notices::post(notice, cx)
}

/// Takes the banner of an offered push away.
fn take_back(phase: Phase, cx: &mut App) {
    if let Phase::Offered(notice) = phase {
        let notices = AppState::global(cx).notices.clone();
        notices.update(cx, |notices, cx| notices.dismiss(notice, cx));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_resolution_moves_on_with_what_git_says() {
        let on_branch = Standing {
            here: true,
            ..Standing::default()
        };
        let merging = Standing {
            busy: true,
            unmoved: true,
            ..on_branch
        };
        let aborted = Standing {
            unmoved: true,
            ..on_branch
        };
        let merged = Standing {
            merged: true,
            ..on_branch
        };
        let pushed = Standing {
            pushed: true,
            ..merged
        };
        let left = Standing {
            merged: true,
            ..Standing::default()
        };
        assert_eq!(next(false, &merging), Step::Keep);
        assert_eq!(next(false, &merged), Step::Offer);
        assert_eq!(next(false, &aborted), Step::Aborted);
        assert_eq!(next(false, &pushed), Step::Forget, "pushed from a terminal");
        assert_eq!(next(false, &on_branch), Step::Forget, "moved elsewhere");
        assert_eq!(next(true, &merged), Step::Keep, "offered once");
        assert_eq!(next(true, &pushed), Step::Forget);
        assert_eq!(
            next(true, &merging),
            Step::Reopened,
            "its commit was undone"
        );
        assert_eq!(next(true, &aborted), Step::Forget, "the merge was undone");
        assert_eq!(next(true, &left), Step::Forget, "another branch");
    }
}
