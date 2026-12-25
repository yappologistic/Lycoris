//! Pull requests and CI: create a pull
//! request for the current branch, see its state and checks in the title bar, re-run failed
//! checks, and list, open and check out the repository's open pull requests from the branch
//! switcher.
//!
//! - [`Create`] and [`Preview`] open the create dialog ([`CreatePullRequestDialog`]) on its
//!   Write or Changes tab. Both need the current branch, a GitHub remote and an account for
//!   its host.
//! - [`collaborators`] is the seam the commit composer reads co-author suggestions from.
//! - Data comes from `lycoris_state`'s `SyncService` (the followed branch's pull request and
//!   checks, the open pull requests) and `Collaborators` (reviewers, co-authors).

mod actions;
pub(crate) mod checkout;
mod checks;
pub(crate) mod collaborators;
pub(crate) mod context;
mod create;
mod indicator;
mod list;
mod pages;
pub(crate) mod resolve;
pub(crate) mod stack;
pub(crate) mod urls;
/// The pull request dashboard, the Inbox's "Pull requests" segment; declared here so
/// its files stay under `dashboard/`.
mod dashboard {
    pub(crate) mod saved;
    pub(crate) mod sections;
    pub(crate) mod view;
}

use std::rc::Rc;

use gpui::{App, AppContext as _, Entity, Global, WeakEntity, Window};
use lycoris_state::RepositoryModel;

pub use actions::{
    Back, ChangeBase, Close, Comment, ConvertToDraft, CopyLink, Create, EditTitle, LinkToStack,
    MarkReady, Merge, OpenOnGitHub, OpenPullRequest, Preview, Reopen, ResolveConflicts, ShowChecks,
    ShowCommits, ShowConversation, StackDown, StackUp, Unstack,
};
pub use collaborators::collaborators;
pub(crate) use create::remote_branches;
pub use create::{CreatePullRequestDialog, FormError, Tab};
pub use dashboard::saved::SavedQueryDialog;
pub use dashboard::view::Dashboard;
pub(crate) use list::{check_out, empty_text, listed_repo, matches, pull_row};
pub(crate) use pages::{branch_page, compare_page};
pub use resolve::CLONE_ACTION;
pub use resolve::track::{PUSH_ACTION, SWITCH_BACK_ACTION};

use crate::commands::{Availability, Category, Command, CommandRegistry};
use crate::navigation::in_main_window;
use crate::screens::Opening;
use crate::screens::branches::active_model;
use crate::{AppState, Shell, TitlebarSlot};
use context::{GitHubRepo, HeadBranch, github_repo, head_branch};

/// The main window's indicator, for [`ShowChecks`].
struct InstalledIndicator(WeakEntity<indicator::PullRequestIndicator>);

impl Global for InstalledIndicator {}

/// Shows `action`'s pull request in the Pull requests screen's detail and marks it viewed
/// (the list's unread dot). Without a GitHub repository active there is no Pull requests
/// screen, so GitHub's page opens instead.
fn open_pull_request(action: OpenPullRequest, cx: &mut App) {
    let OpenPullRequest { repo, number } = action;
    if crate::active_github_repository(cx).is_none() {
        crate::github_status::open_web(
            &format!(
                "https://{}/{}/{}/pull/{number}",
                repo.host, repo.owner, repo.name
            ),
            cx,
        );
        return;
    }
    let db = AppState::global(cx)
        .workspace
        .read(cx)
        .services()
        .db
        .clone();
    let viewed = repo.clone();
    let at = chrono::DateTime::from_timestamp(crate::clock::now(), 0).unwrap_or_default();
    cx.background_spawn(async move {
        if let Err(error) = lycoris_state::mark_pull_viewed(&db, &viewed, number, at) {
            tracing::warn!(%error, "could not mark the pull request viewed");
        }
    })
    .detach();
    in_main_window(cx, move |window, cx| {
        let Some(shell) = AppState::global(cx).shell() else {
            return;
        };
        let (from, screen) = shell.update(cx, |shell, cx| {
            let from = shell.screen();
            shell.navigate(crate::Screen::PullRequests, window, cx);
            let screen = (shell.screen() == crate::Screen::PullRequests)
                .then(|| shell.screen_view(crate::Screen::PullRequests))
                .flatten();
            (from, screen)
        });
        let screen = screen.and_then(|view| {
            view.downcast::<crate::screens::pull_requests::PullRequestsScreen>()
                .ok()
        });
        if let Some(screen) = screen {
            screen.update(cx, |screen, cx| {
                screen.open_detail(repo, number, Opening::ByUser, window, cx);
                // Back returns to the Inbox (or wherever it was opened from).
                screen.set_origin(from);
            });
        }
    });
}

/// The name of [`Create`] wherever it shows: the palette command, the branch's palette
/// actions and the title bar's button. The ellipsis says the dialog asks for more.
pub(crate) const CREATE_NAME: &str = "Create pull request…";

/// Installs the collaborator cache and registers the pull request actions and commands.
pub(crate) fn init(cx: &mut App) {
    collaborators::install(cx);
    resolve::init(cx);
    cx.observe_new(|shell: &mut Shell, window: Option<&mut Window>, cx| {
        let Some(window) = window else {
            return;
        };
        let indicator = cx.new(|cx| indicator::PullRequestIndicator::new(window, cx));
        cx.set_global(InstalledIndicator(indicator.downgrade()));
        shell.set_titlebar_slot(
            TitlebarSlot::PullRequestIndicator,
            Some(indicator.into()),
            cx,
        );
    })
    .detach();
    cx.on_action(|_: &Create, cx| open_create(Tab::Write, cx));
    cx.on_action(|_: &Preview, cx| open_create(Tab::Changes, cx));
    cx.on_action(|action: &OpenPullRequest, cx| open_pull_request(action.clone(), cx));
    cx.on_action(|_: &ShowChecks, cx| {
        let Some(indicator) = cx
            .try_global::<InstalledIndicator>()
            .and_then(|installed| installed.0.upgrade())
        else {
            return;
        };
        in_main_window(cx, move |window, cx| {
            indicator.update(cx, |indicator, cx| indicator.toggle_checks(window, cx));
        });
    });
    cx.on_action(|_: &OpenOnGitHub, cx| {
        if let Some(url) = current_pull_url(cx) {
            // GitHub's `html_url`: any scheme an Enterprise Server (or a token holder) sends.
            crate::github_status::open_web(&url, cx);
        }
    });
    let can_create = Availability::When(Rc::new(|_, cx| creatable(cx).is_some()));
    CommandRegistry::register(
        Command::new(Create, CREATE_NAME, Category::PullRequests)
            .synonyms(&["new pull request", "open pull request", "pr"])
            .available(can_create.clone()),
        cx,
    );
    CommandRegistry::register(
        Command::new(Preview, "Preview pull request", Category::PullRequests)
            .synonyms(&["compare with base", "pr changes", "pull request diff"])
            .available(can_create),
        cx,
    );
    CommandRegistry::register(
        Command::new(ShowChecks, "Show checks", Category::PullRequests)
            .synonyms(&["ci status", "checks", "re-run failed jobs"])
            .available(Availability::When(Rc::new(|_, cx| {
                AppState::global(cx).sync.read(cx).branch().checks.is_some()
            }))),
        cx,
    );
    CommandRegistry::register(
        Command::new(
            OpenOnGitHub,
            "Open pull request on GitHub",
            Category::PullRequests,
        )
        .synonyms(&["view pull request", "pr in browser"])
        .available(Availability::When(Rc::new(|_, cx| {
            current_pull_url(cx).is_some()
        }))),
        cx,
    );
    for command in [
        Command::new(Close, "Close pull request", Category::PullRequests)
            .synonyms(&["close pr", "decline"])
            .available(Availability::InFocus),
        Command::new(Reopen, "Reopen pull request", Category::PullRequests)
            .synonyms(&["reopen pr"])
            .available(Availability::InFocus),
        Command::new(Comment, "Comment on pull request", Category::PullRequests)
            .synonyms(&["reply", "write comment", "composer"])
            .available(Availability::InFocus),
        Command::new(Merge, "Merge pull request…", Category::PullRequests)
            .synonyms(&["merge pr", "squash and merge", "rebase and merge", "land"])
            .available(Availability::InFocus),
        Command::new(
            MarkReady,
            "Mark pull request ready for review",
            Category::PullRequests,
        )
        .synonyms(&["undraft", "publish draft", "leave draft"])
        .available(Availability::InFocus),
        Command::new(
            ConvertToDraft,
            "Convert pull request to draft",
            Category::PullRequests,
        )
        .synonyms(&["mark as draft", "work in progress", "wip"])
        .available(Availability::InFocus),
        Command::new(EditTitle, "Edit pull request title", Category::PullRequests)
            .synonyms(&["rename pull request", "change title"])
            .available(Availability::InFocus),
        Command::new(ChangeBase, "Change base branch…", Category::PullRequests)
            .synonyms(&["edit base", "retarget pull request", "merge into"])
            .available(Availability::InFocus),
        Command::new(
            ResolveConflicts,
            "Resolve pull request conflicts",
            Category::PullRequests,
        )
        .synonyms(&["merge base", "fix conflicts", "resolve conflicts"])
        .available(Availability::InFocus),
        Command::new(
            StackUp,
            "Pull request above in the stack",
            Category::PullRequests,
        )
        .synonyms(&["stack up", "next in stack", "upstack"])
        .available(Availability::InFocus),
        Command::new(
            StackDown,
            "Pull request below in the stack",
            Category::PullRequests,
        )
        .synonyms(&["stack down", "previous in stack", "downstack"])
        .available(Availability::InFocus),
        Command::new(
            LinkToStack,
            "Stack on the pull request below",
            Category::PullRequests,
        )
        .synonyms(&["add to stack", "create stack", "stacked pull requests"])
        .available(Availability::InFocus),
        Command::new(Unstack, "Dissolve stack…", Category::PullRequests)
            .synonyms(&["unstack", "remove stack"])
            .available(Availability::InFocus),
        Command::new(CopyLink, "Copy pull request link", Category::PullRequests)
            .synonyms(&["url", "share", "copy pr link"])
            .available(Availability::InFocus),
    ] {
        CommandRegistry::register(command, cx);
    }
}

/// The active repository, its GitHub repository and current branch, when a pull request can
/// be created from it: on a branch, with a GitHub remote and an account for its host.
fn creatable(cx: &App) -> Option<(Entity<RepositoryModel>, GitHubRepo, HeadBranch)> {
    let model = active_model(cx)?;
    let snapshot = model.read(cx).snapshot()?;
    let github = github_repo(snapshot)?;
    let head = head_branch(snapshot)?;
    github.has_account(cx).then_some(())?;
    Some((model, github, head))
}

/// Opens the create dialog for the current branch on `tab`.
fn open_create(tab: Tab, cx: &mut App) {
    let Some((model, github, head)) = creatable(cx) else {
        return;
    };
    in_main_window(cx, move |window, cx| {
        Shell::open_dialog(window, cx, |window, cx| {
            CreatePullRequestDialog::new(model, github, head, tab, window, cx)
        });
    });
}

/// The page of the pull request the title bar shows.
fn current_pull_url(cx: &App) -> Option<String> {
    AppState::global(cx)
        .sync
        .read(cx)
        .branch()
        .pull
        .as_ref()
        .map(|pull| pull.url.clone())
}
