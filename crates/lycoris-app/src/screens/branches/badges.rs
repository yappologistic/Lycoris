//! The pull request badge of a branch row: the pull request's state icon, `#123` and
//! its checks, and a click that opens it in the app.
//!
//! Nothing here asks GitHub. A branch's open pull request comes from the list the sync
//! service already holds in memory ([`lycoris_state::SyncService::open_pulls`]); a branch
//! without one shows the newest pull request the cache has for its name, read once each time
//! the Branches screen opens, off the UI thread ([`read_cached`]).
//!
//! A pull request belongs to a branch by its head branch's name alone, which is all a cached
//! row records: a pull request from a fork whose head branch shares the name shows too, and
//! the click says which one it is.

use std::collections::HashMap;

use gpui::{
    AnyElement, App, InteractiveElement as _, IntoElement as _, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, div,
};
use lycoris_git::RemoteRepo;
use lycoris_github::{PullState, PullSummary, RollupState};
use lycoris_store::{CacheDb, CachedPull};
use lycoris_theme::{ActiveTheme as _, Typography, metrics};
use lycoris_ui::github::{CiDot, CiState, ItemState, StateIcon};

use crate::AppState;
use crate::pull_requests::OpenPullRequest;

/// What a row says about its branch's pull request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Badge {
    /// The pull request's number.
    pub number: u64,
    /// Open, draft, merged or closed.
    pub state: ItemState,
    /// The combined checks of its head commit, when known.
    pub checks: Option<CiState>,
}

impl Badge {
    fn of_open(pull: &PullSummary) -> Self {
        Badge {
            number: pull.number,
            state: match (pull.state, pull.draft) {
                (PullState::Open, true) => ItemState::PullDraft,
                (PullState::Open, false) => ItemState::PullOpen,
                (PullState::Merged, _) => ItemState::PullMerged,
                (PullState::Closed, _) => ItemState::PullClosed,
            },
            checks: pull.checks.map(|checks| match checks {
                RollupState::Success => CiState::Passing,
                RollupState::Failure => CiState::Failing,
                RollupState::Pending => CiState::Pending,
            }),
        }
    }

    fn of_cached(pull: &CachedPull) -> Self {
        Badge {
            number: u64::from(pull.number),
            state: match (pull.state.as_str(), pull.is_draft) {
                ("open", true) => ItemState::PullDraft,
                ("open", false) => ItemState::PullOpen,
                ("merged", _) => ItemState::PullMerged,
                _ => ItemState::PullClosed,
            },
            checks: match pull.checks_state.as_deref() {
                Some("SUCCESS") => Some(CiState::Passing),
                Some("FAILURE") => Some(CiState::Failing),
                Some("PENDING") => Some(CiState::Pending),
                _ => None,
            },
        }
    }
}

/// The badges of the followed repository's branches, by branch name.
#[derive(Debug, Default)]
pub(crate) struct Badges {
    /// The repository the pull requests are in.
    repo: Option<RemoteRepo>,
    /// Open pull requests, from memory.
    open: HashMap<String, Badge>,
    /// The newest cached pull request of the branches without an open one.
    cached: HashMap<String, Badge>,
}

impl Badges {
    /// The badge of the local branch `name`: its open pull request, else the newest cached one.
    pub(crate) fn of(&self, name: &str) -> Option<Badge> {
        self.open
            .get(name)
            .or_else(|| self.cached.get(name))
            .copied()
    }

    /// The repository the pull requests are in: the one the sync service follows.
    pub(crate) fn repo(&self) -> Option<&RemoteRepo> {
        self.repo.as_ref()
    }

    /// Takes the followed repository and its open pull requests from the sync service's
    /// memory. A repository other than the last one drops what was read from the cache.
    pub(crate) fn read_open(&mut self, cx: &App) {
        let sync = AppState::global(cx).sync.read(cx);
        let repo = sync.target().map(|target| RemoteRepo {
            host: target.host.clone(),
            owner: target.repo.owner.clone(),
            name: target.repo.name.clone(),
        });
        if repo != self.repo {
            self.cached.clear();
            self.repo = repo;
        }
        self.open.clear();
        if self.repo.is_none() {
            return;
        }
        // Newest first: the first pull request of a branch is the one to show.
        for pull in &sync.open_pulls().pulls {
            self.open
                .entry(pull.head.branch.clone())
                .or_insert_with(|| Badge::of_open(pull));
        }
    }

    /// The local branches among `names` whose badge the cache has to answer.
    pub(crate) fn without_open<'a>(&self, names: impl Iterator<Item = &'a str>) -> Vec<String> {
        names
            .filter(|name| !self.open.contains_key(*name))
            .map(str::to_owned)
            .collect()
    }

    /// Stores what [`read_cached`] found for `repo`, unless another repository is followed
    /// by now.
    pub(crate) fn set_cached(&mut self, repo: &RemoteRepo, cached: HashMap<String, Badge>) {
        if self.repo.as_ref() == Some(repo) {
            self.cached = cached;
        }
    }
}

/// The newest cached pull request of each of `branches` in `repo`. Blocking: call it off the
/// UI thread. A repository the cache does not know, or a read that fails, gives no badges.
pub(crate) fn read_cached(
    cache: &CacheDb,
    repo: &RemoteRepo,
    branches: &[String],
) -> HashMap<String, Badge> {
    let Ok(Some(id)) = cache.repo_id(&repo.host, &repo.owner, &repo.name) else {
        return HashMap::new();
    };
    branches
        .iter()
        .filter_map(|branch| {
            let pulls = cache.pulls_for_head(id, branch).ok()?;
            Some((branch.clone(), Badge::of_cached(pulls.first()?)))
        })
        .collect()
}

/// Draws `badge` for row `index`: the state's icon, the number, and the checks. A click opens
/// the pull request in the app and leaves the row's selection alone.
pub(crate) fn element(index: usize, badge: Badge, repo: &RemoteRepo, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let repo = repo.clone();
    let number = badge.number;
    div()
        .id(("branches-pull", index))
        .debug_selector(move || format!("branch-pull-{number}"))
        .flex()
        .flex_none()
        .items_center()
        .gap_1()
        .cursor_pointer()
        .text_color(theme.colors.text_secondary)
        .hover(|style| style.text_color(theme.colors.text_primary))
        .child(StateIcon::new(badge.state).size(metrics::ICON_SM))
        .child(
            div()
                .font_features(Typography::tabular_features())
                .child(format!("#{number}")),
        )
        .children(badge.checks.map(CiDot::new))
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            window.dispatch_action(
                Box::new(OpenPullRequest {
                    repo: repo.clone(),
                    number,
                }),
                cx,
            );
        })
        .into_any_element()
}
