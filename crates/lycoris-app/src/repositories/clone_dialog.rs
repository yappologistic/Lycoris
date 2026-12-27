//! The clone dialog: pick one of your GitHub repositories or
//! type a URL, choose the folder, and watch the clone in place.
//!
//! The GitHub tab lists the signed-in account's repositories, cached ones first while the
//! fresh list streams in, filtered as you type. The URL tab takes an HTTPS or SSH URL, a local
//! path, or `owner/name`. "Local path" starts as the clone folder (or the one "Browse…"
//! chooses) plus the repository's name and follows the selection until the user edits it.
//! "Branch" checks out another branch than the remote's default (left empty, the default), and
//! "Include submodules" (on by default) clones and checks out the submodules too.
//!
//! Clone shows the progress in place; "Run in background" closes the dialog and the status
//! bar carries on (the clone belongs to [`Clones`], not to this view). Failures come back
//! inline with their cause: a folder that is in the way on the path field, an account without
//! access with "Sign in again".
//!
//! # Forking first
//!
//! Clone on a repository GitHub hosts first asks GitHub, once, whether the account may push
//! there (`GET /repos/{owner}/{repo}` as the account that repository's requests use,
//! `Session::client_for_repo`). Only when it may not, a question replaces the form
//! ([`CloneDialog::fork_question`]): fork it to the account and clone the fork, or clone it
//! as it is. Accepting creates the fork through the write queue and waits for it
//! ([`Forking`]; GitHub answers with the account's existing fork when it has one), then
//! clones the fork, and that clone adds the original as the remote `upstream`
//! ([`Clones::start_fork`]). Declining clones what the form asked for.
//!
//! Nothing is asked when the answer is known without GitHub: a local path or a URL that
//! names no hosted repository, a host nobody is signed in to, and a repository the account
//! owns. A read that fails, or that reports push access, starts the clone at once.
//!
//! # Focus
//!
//! The dialog draws one of three panes: the form, the fork question, the clone's progress.
//! The shell knows a dialog's focus only as it was when it opened, so the dialog moves focus
//! itself whenever one pane replaces another (`follow_pane`): into the pane's own handle for
//! the question and the progress, back into the form's first field for the form. Enter, Esc
//! and Tab therefore keep working after a clone failed and while the question is asked.
//!
//! # Threading
//!
//! The view lives on the UI thread. The permission read and the fork's requests run on the
//! background executor, as does the clone itself ([`Clones`]).

use chrono::Utc;
use std::path::PathBuf;

use gpui::{
    AnyWindowHandle, App, AppContext as _, Context, Entity, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, div,
    prelude::FluentBuilder as _,
};
use lycoris_git::{CloneOptions, RemoteRepo};
use lycoris_github::{Client, Fetched, Repo, RepoRef, RepoSummary};
use lycoris_state::{ForkState, Forking, RepoList};
use lycoris_store::AccountKey;
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::{
    Button, CheckState, Checkbox, Dialog, DialogWidth, LazyRow, ProgressBar, Segmented,
    StyledExt as _, Surface, TextInput, TextInputEvent, menu_actions,
};

use super::cloning::{self, CloneEvent, CloneRequest, CloneState, Clones};
use super::folders;
use super::repo_list_view;
use crate::navigation::in_main_window;
use crate::shell::{close_dialog, close_if_shown};
use crate::{AppState, Shell};

/// The host whose repositories the GitHub tab lists.
const GITHUB: &str = "github.com";

/// Where the repository comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// One of the signed-in account's repositories.
    GitHub,
    /// A URL, a path or `owner/name`.
    Url,
}

/// Where the fork question stands (see the module docs).
#[derive(Clone, Debug, PartialEq, Eq)]
enum ForkStep {
    /// Not asked: the form shows.
    Form,
    /// Clone was pressed and GitHub is being asked whether the account may push there.
    Checking,
    /// The account may not push: the question shows.
    Asking,
    /// Accepted: the fork is being created on GitHub, and the clone starts when it answers.
    Forking,
    /// The fork did not come about: the sentence under the question, whose buttons work
    /// again.
    Stopped(SharedString),
}

/// What the dialog draws (module docs, "Focus").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pane {
    /// The form: source, path, branch.
    Form,
    /// The fork question.
    Question,
    /// The running clone's progress.
    Progress,
}

/// What the fork question is about.
#[derive(Clone, Debug)]
struct ForkOffer {
    /// The clone the form asked for: the repository itself.
    request: CloneRequest,
    /// The repository, as GitHub names it now (after any rename or transfer).
    parent: RepoRef,
    /// The account that may not push there and would own the fork.
    account: AccountKey,
}

/// Opens the clone dialog, or brings back the running clone's progress.
pub(crate) fn open(cx: &mut App) {
    open_with(None, cx);
}

/// Opens the clone dialog on the URL tab with `url` filled in (Clone again, for a missing
/// repository).
pub(crate) fn open_with_url(url: String, cx: &mut App) {
    open_with(Some(url), cx);
}

fn open_with(url: Option<String>, cx: &mut App) {
    in_main_window(cx, move |window, cx| {
        Shell::open_dialog(window, cx, |window, cx| {
            CloneDialog::new(url.as_deref(), window, cx)
        });
    });
}

/// The clone dialog.
pub struct CloneDialog {
    clones: Entity<Clones>,
    source: Source,
    filter: Entity<TextInput>,
    url: Entity<TextInput>,
    path: Entity<TextInput>,
    /// The branch to check out; empty means the remote's default.
    branch: Entity<TextInput>,
    /// Clone the submodules too.
    submodules: bool,
    /// The account's repositories, while one is signed in to github.com.
    list: Option<Entity<RepoList>>,
    /// The chosen repository on the GitHub tab.
    selected: Option<RepoSummary>,
    /// Keeps the selected repository in view.
    scroll: ScrollHandle,
    /// The user typed a path: stop filling it from the selection.
    path_edited: bool,
    /// The folder "Browse…" chose to clone into, instead of the clone folder.
    parent: Option<PathBuf>,
    /// Why the destination can't be used, shown on the path field.
    path_error: Option<SharedString>,
    browse: Option<Task<()>>,
    /// Where the fork question stands.
    fork: ForkStep,
    /// What the question is about, from the moment it is asked until it is answered.
    offer: Option<ForkOffer>,
    /// The permission read; dropped with the dialog, which forgets its answer.
    access: Option<Task<()>>,
    /// The fork being created; dropping it (with the dialog) stops its requests.
    forking: Option<Entity<Forking>>,
    forking_watch: Option<Subscription>,
    /// The pane that had focus moved into it last.
    pane: Pane,
    /// Holds focus while the question or the progress replaces the form, so Esc and Tab keep
    /// working.
    pane_focus: FocusHandle,
    /// The window the dialog is in, to move focus there.
    window: AnyWindowHandle,
    _subscriptions: Vec<Subscription>,
}

impl std::fmt::Debug for CloneDialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CloneDialog")
            .field("source", &self.source)
            .field("fork", &self.fork)
            .field(
                "selected",
                &self.selected.as_ref().map(|repo| &repo.full_name),
            )
            .finish_non_exhaustive()
    }
}

impl CloneDialog {
    /// A dialog on the GitHub tab when an account is signed in, else on the URL tab with
    /// `url` (or nothing) filled in. While a clone runs, the form holds that clone's URL and
    /// folder, so a failure shows against what was actually cloned and Clone retries it.
    pub fn new(url: Option<&str>, window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let clones = Clones::global(cx);
        clones.update(cx, |clones, cx| {
            clones.bring_to_foreground(cx);
            if !clones.is_running() {
                clones.dismiss_failure(cx);
            }
        });
        let running = clones.read(cx).run().map(|run| run.request.clone());
        let url = running.as_ref().map(|request| request.url.as_str()).or(url);
        let signed_in = AppState::global(cx)
            .session
            .read(cx)
            .client_for(GITHUB)
            .is_some();
        let list = signed_in.then(|| repo_list_view::repo_list(GITHUB, cx));
        let filter = cx.new(|cx| {
            TextInput::new(window, cx)
                .surface(Surface::Raised)
                .search()
                .placeholder("Filter your repositories")
        });
        let url_input = cx.new(|cx| {
            TextInput::new(window, cx)
                .surface(Surface::Raised)
                .placeholder("https://github.com/owner/name.git, git@host:path or owner/name")
                .with_text(url.unwrap_or_default())
        });
        let path = cx.new(|cx| TextInput::new(window, cx).surface(Surface::Raised));
        let branch = cx.new(|cx| {
            TextInput::new(window, cx)
                .surface(Surface::Raised)
                .placeholder("Default branch")
                .with_text(
                    running
                        .as_ref()
                        .and_then(|request| request.options.branch.as_deref())
                        .unwrap_or_default(),
                )
        });
        let submodules = running.as_ref().map_or_else(
            || cloning::default_options().recurse_submodules,
            |request| request.options.recurse_submodules,
        );
        let mut subscriptions = vec![
            cx.subscribe_in(&filter, window, Self::on_filter_event),
            cx.subscribe_in(&url_input, window, Self::on_url_event),
            cx.subscribe_in(&path, window, Self::on_path_event),
            cx.observe(&clones, |dialog, _, cx| dialog.clones_changed(cx)),
            cx.subscribe_in(&clones, window, |_, _, event, window, cx| match event {
                CloneEvent::Finished => close_if_shown(cx.entity_id(), window, cx),
            }),
        ];
        if let Some(list) = &list {
            subscriptions.push(cx.observe(list, |dialog, _, cx| dialog.keep_selection(cx)));
        }
        let source = if signed_in && url.is_none() {
            Source::GitHub
        } else {
            Source::Url
        };
        let mut dialog = CloneDialog {
            clones,
            source,
            filter,
            url: url_input,
            path,
            branch,
            submodules,
            list,
            selected: None,
            scroll: ScrollHandle::new(),
            path_edited: running.is_some(),
            parent: None,
            path_error: None,
            browse: None,
            fork: ForkStep::Form,
            offer: None,
            access: None,
            forking: None,
            forking_watch: None,
            pane: if running.is_some() {
                Pane::Progress
            } else {
                Pane::Form
            },
            pane_focus: cx.focus_handle(),
            window: window.window_handle(),
            _subscriptions: subscriptions,
        };
        match running {
            Some(request) => dialog.set_path_text(&request.dest, cx),
            None => dialog.suggest_path(cx),
        }
        dialog
    }

    /// The URL field.
    pub fn url_input(&self) -> &Entity<TextInput> {
        &self.url
    }

    /// The local path field.
    pub fn path_input(&self) -> &Entity<TextInput> {
        &self.path
    }

    /// The branch field.
    pub fn branch_input(&self) -> &Entity<TextInput> {
        &self.branch
    }

    /// Whether the submodules are cloned too.
    pub fn includes_submodules(&self) -> bool {
        self.submodules
    }

    /// Turns cloning the submodules on or off.
    pub fn set_includes_submodules(&mut self, include: bool, cx: &mut Context<'_, Self>) {
        self.submodules = include;
        cx.notify();
    }

    /// The filter of the GitHub tab.
    pub fn filter_input(&self) -> &Entity<TextInput> {
        &self.filter
    }

    /// Why the destination can't be used (a folder in the way), shown on the path field.
    pub fn path_error(&self) -> Option<&SharedString> {
        self.path_error.as_ref()
    }

    /// The tab showing.
    pub fn source(&self) -> Source {
        self.source
    }

    /// Switches to `source` and focuses its field.
    pub fn set_source(&mut self, source: Source, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.source = source;
        self.suggest_path(cx);
        self.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    /// The repositories the GitHub tab lists for the filter, best first.
    pub fn shown(&self, cx: &App) -> Vec<RepoSummary> {
        let Some(list) = &self.list else {
            return Vec::new();
        };
        let query = self.filter.read(cx).text();
        list.read(cx).filter(query).into_iter().cloned().collect()
    }

    /// Chooses `repo` on the GitHub tab.
    pub fn select(&mut self, repo: Option<RepoSummary>, cx: &mut Context<'_, Self>) {
        self.selected = repo;
        self.suggest_path(cx);
        cx.notify();
    }

    /// What Clone would clone, once the form names a repository and a folder.
    pub fn request(&self, cx: &App) -> Option<CloneRequest> {
        let (name, url): (SharedString, String) = match self.source {
            Source::GitHub => {
                let repo = self.selected.as_ref()?;
                (repo.full_name.to_string().into(), repo.clone_url.clone())
            }
            Source::Url => {
                let url = cloning::clone_url(self.url.read(cx).text())?;
                let name = cloning::folder_for(&url).unwrap_or_else(|| url.clone());
                (name.into(), url)
            }
        };
        let path = self.path.read(cx).text().trim().to_owned();
        if path.is_empty() {
            return None;
        }
        let dest = folders::destination(&path, cx);
        let branch = self.branch.read(cx).text().trim();
        let options = CloneOptions {
            branch: (!branch.is_empty()).then(|| branch.to_owned()),
            recurse_submodules: self.submodules,
            ..cloning::default_options()
        };
        Some(CloneRequest {
            name,
            url,
            dest,
            options,
        })
    }

    /// Starts the clone; its progress replaces the form. A repository on GitHub that the
    /// account does not own is asked about first (module docs): the clone then starts when
    /// GitHub has answered, unless the account may not push there, which shows the fork
    /// question instead. Ignored while that answer or the question is pending.
    pub fn clone_repository(&mut self, cx: &mut Context<'_, Self>) {
        if self.fork != ForkStep::Form {
            return;
        }
        let Some(request) = self.request(cx) else {
            return;
        };
        self.set_path_error(None, cx);
        let Some((client, account, hosted)) = unknown_access(&request.url, cx) else {
            self.clones
                .update(cx, |clones, cx| clones.start(request, cx));
            return;
        };
        self.fork = ForkStep::Checking;
        cx.notify();
        let read = cx
            .background_spawn(async move { client.repo(&hosted.owner, &hosted.name, None).await });
        self.access = Some(cx.spawn(async move |this, cx| {
            let parent = match read.await {
                Ok(Fetched::Fresh { value, .. }) => Some(value),
                Ok(Fetched::NotModified) => None,
                Err(error) => {
                    tracing::debug!(%error, "the repository to clone could not be read");
                    None
                }
            };
            let _ = this.update(cx, |dialog, cx| {
                dialog.access_known(request, parent, account, cx);
            });
        }));
    }

    /// GitHub answered (`parent`), or didn't (`None`), about the repository `request` clones.
    /// Asks the fork question when `account` may not push there; otherwise clones.
    fn access_known(
        &mut self,
        request: CloneRequest,
        parent: Option<Repo>,
        account: AccountKey,
        cx: &mut Context<'_, Self>,
    ) {
        if self.fork != ForkStep::Checking {
            return;
        }
        self.fork = ForkStep::Form;
        cx.notify();
        // The form changed while GitHub was asked: the answer is about another clone, and
        // Clone asks again.
        if self.request(cx).as_ref() != Some(&request) {
            return;
        }
        let read_only = parent.filter(|parent| {
            parent
                .permissions
                .is_some_and(|permissions| !permissions.push)
        });
        match read_only {
            Some(parent) => {
                self.offer = Some(ForkOffer {
                    request,
                    parent: parent.full_name,
                    account,
                });
                self.fork = ForkStep::Asking;
            }
            None => {
                // A refused clone says so in a notice; the form stays.
                self.clones
                    .update(cx, |clones, cx| clones.start(request, cx));
            }
        }
        self.follow_pane(cx);
    }

    /// The question, while it is asked.
    pub fn fork_question(&self) -> Option<String> {
        let offer = self.offer.as_ref()?;
        Some(format!(
            "You don't have permission to push to {}. Fork it to your account and clone the \
             fork?",
            offer.parent
        ))
    }

    /// The remotes the fork's clone will have, one per line: `origin → ada/widgets (your
    /// fork)`. Empty while nothing is asked.
    pub fn fork_remotes(&self) -> Vec<String> {
        self.offer.as_ref().map_or_else(Vec::new, |offer| {
            vec![
                format!(
                    "origin → {}/{} (your fork)",
                    offer.account.login, offer.parent.name
                ),
                format!("{} → {}", cloning::UPSTREAM, offer.parent),
            ]
        })
    }

    /// The fork's progress or why it stopped, under the question.
    pub fn fork_status(&self) -> Option<SharedString> {
        match &self.fork {
            ForkStep::Forking => Some("Creating the fork on GitHub…".into()),
            ForkStep::Stopped(why) => Some(why.clone()),
            ForkStep::Form | ForkStep::Checking | ForkStep::Asking => None,
        }
    }

    /// Accepts the question: forks the repository into the account and waits for the fork,
    /// then clones it with the original as `upstream`.
    pub fn fork_and_clone(&mut self, cx: &mut Context<'_, Self>) {
        if !matches!(self.fork, ForkStep::Asking | ForkStep::Stopped(_)) {
            return;
        }
        let Some(offer) = &self.offer else {
            return;
        };
        let state = AppState::global(cx);
        let (session, writes) = (state.session.clone(), state.github.writes.clone());
        let (account, parent) = (offer.account.clone(), offer.parent.clone());
        let forking = cx.new(|cx| Forking::start(session, &writes, account, &parent, None, cx));
        self.forking_watch = Some(cx.observe(&forking, |dialog, forking, cx| {
            let state = forking.read(cx).state().clone();
            dialog.fork_changed(state, cx);
        }));
        self.forking = Some(forking);
        self.fork = ForkStep::Forking;
        cx.notify();
    }

    fn fork_changed(&mut self, state: ForkState, cx: &mut Context<'_, Self>) {
        if self.fork != ForkStep::Forking {
            return;
        }
        let stopped = match state {
            ForkState::Requesting | ForkState::Creating { .. } => return,
            ForkState::Ready(fork) => return self.clone_fork(&fork, cx),
            ForkState::Refused(why) => why,
            ForkState::TimedOut(_) => {
                "GitHub is still creating the fork. Try again in a moment.".to_owned()
            }
            ForkState::Cancelled => "Stopped.".to_owned(),
        };
        self.forking = None;
        self.forking_watch = None;
        self.fork = ForkStep::Stopped(stopped.into());
        cx.notify();
    }

    /// The fork exists: clones it, reached the way the original would have been (over HTTPS
    /// or over SSH), into the folder the form named; the clone adds the original as
    /// `upstream`. The form is back behind the clone's progress.
    fn clone_fork(&mut self, fork: &Repo, cx: &mut Context<'_, Self>) {
        self.forking = None;
        self.forking_watch = None;
        self.fork = ForkStep::Form;
        cx.notify();
        let Some(offer) = self.offer.take() else {
            return;
        };
        let CloneRequest {
            url: upstream,
            dest,
            options,
            ..
        } = offer.request;
        let url = if upstream.starts_with("http") {
            fork.clone_url.clone()
        } else {
            fork.ssh_url.clone()
        };
        let request = CloneRequest {
            name: fork.full_name.to_string().into(),
            url,
            dest,
            options,
        };
        self.clones
            .update(cx, |clones, cx| clones.start_fork(request, upstream, cx));
        self.follow_pane(cx);
    }

    /// Declines the question: clones the repository itself, as the form asked.
    pub fn clone_without_forking(&mut self, cx: &mut Context<'_, Self>) {
        if !matches!(self.fork, ForkStep::Asking | ForkStep::Stopped(_)) {
            return;
        }
        let Some(offer) = self.offer.take() else {
            return;
        };
        self.fork = ForkStep::Form;
        cx.notify();
        self.clones
            .update(cx, |clones, cx| clones.start(offer.request, cx));
        self.follow_pane(cx);
    }

    /// Leaves the question for the form without cloning. A fork still being waited for is no
    /// longer asked about (one GitHub already accepted still appears there).
    pub fn back_to_form(&mut self, cx: &mut Context<'_, Self>) {
        if let Some(forking) = self.forking.take() {
            forking.update(cx, Forking::cancel);
        }
        self.forking_watch = None;
        self.offer = None;
        self.fork = ForkStep::Form;
        cx.notify();
        self.follow_pane(cx);
    }

    /// Moves a failure about the destination onto the path field.
    fn clones_changed(&mut self, cx: &mut Context<'_, Self>) {
        let on_path = self.clones.read(cx).run().and_then(|run| match &run.state {
            CloneState::Failed(failure) if failure.on_path => Some(failure.message.clone()),
            _ => None,
        });
        if let Some(message) = on_path {
            self.set_path_error(Some(message), cx);
            self.clones.update(cx, Clones::dismiss_failure);
        }
        cx.notify();
        self.follow_pane(cx);
    }

    /// The pane `render` draws now.
    fn showing(&self, cx: &App) -> Pane {
        if self.clones.read(cx).is_running() {
            Pane::Progress
        } else if self.offer.is_some() {
            Pane::Question
        } else {
            Pane::Form
        }
    }

    /// Moves focus into the pane now showing when it replaced another, before the next
    /// frame (module docs, "Focus"). Without it focus stays on a control that is no longer
    /// drawn, the shell takes it, and the keyboard does nothing in the dialog until a click.
    /// Nothing moves once the dialog is no longer the one shown (a finished clone closes it).
    fn follow_pane(&mut self, cx: &mut Context<'_, Self>) {
        let pane = self.showing(cx);
        if pane == self.pane {
            return;
        }
        self.pane = pane;
        let (focus, window, this) = (self.focus_handle(cx), self.window, cx.entity_id());
        cx.defer(move |cx| {
            let shown = AppState::global(cx).shell().is_some_and(|shell| {
                shell
                    .read(cx)
                    .dialog()
                    .is_some_and(|view| view.entity_id() == this)
            });
            if shown {
                // The window is gone only while the app quits.
                let _ = window.update(cx, |_, window, cx| focus.focus(window, cx));
            }
        });
    }

    fn set_path_error(&mut self, error: Option<SharedString>, cx: &mut Context<'_, Self>) {
        self.path_error.clone_from(&error);
        self.path.update(cx, |path, cx| path.set_error(error, cx));
    }

    /// The folder the selection suggests: the clone folder, or the one "Browse…" chose, plus
    /// the repository's name. Left alone once the user typed a path.
    fn suggest_path(&mut self, cx: &mut Context<'_, Self>) {
        if self.path_edited {
            return;
        }
        let folder = self
            .parent
            .clone()
            .unwrap_or_else(|| folders::clone_folder(cx));
        let name = match self.source {
            Source::GitHub => self
                .selected
                .as_ref()
                .map(|repo| repo.full_name.name.clone()),
            Source::Url => cloning::clone_url(self.url.read(cx).text())
                .and_then(|url| cloning::folder_for(&url)),
        };
        let dest = name.map_or_else(|| folder.clone(), |name| folder.join(name));
        self.set_path_text(&dest, cx);
    }

    /// Shows `dest` in the path field, with `~` for the home folder.
    fn set_path_text(&mut self, dest: &std::path::Path, cx: &mut Context<'_, Self>) {
        let shown = folders::home_dir(cx).map_or_else(
            || dest.display().to_string(),
            |home| folders::shown_path(dest, &home),
        );
        self.path.update(cx, |path, cx| path.set_text(&shown, cx));
    }

    /// Keeps the selection on the same repository as the list streams in, or the first row.
    fn keep_selection(&mut self, cx: &mut Context<'_, Self>) {
        let shown = self.shown(cx);
        let kept = self.selected.as_ref().and_then(|selected| {
            shown
                .iter()
                .find(|repo| repo.full_name == selected.full_name)
                .cloned()
        });
        if kept.is_none() && self.selected.is_some() {
            self.select(shown.first().cloned(), cx);
        } else {
            cx.notify();
        }
    }

    fn move_selection(&mut self, delta: isize, cx: &mut Context<'_, Self>) {
        let shown = self.shown(cx);
        if shown.is_empty() {
            return;
        }
        let current = self.selected.as_ref().and_then(|selected| {
            shown
                .iter()
                .position(|repo| repo.full_name == selected.full_name)
        });
        let row = match current {
            None => 0,
            Some(row) => row.saturating_add_signed(delta).min(shown.len() - 1),
        };
        self.scroll.scroll_to_item(row);
        self.select(shown.get(row).cloned(), cx);
    }

    // The field handlers below only follow edits: Enter and Esc in a field reach the
    // `Dialog`, which clones or closes.

    fn on_filter_event(
        &mut self,
        _: &Entity<TextInput>,
        event: &TextInputEvent,
        _: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if let TextInputEvent::Changed = event {
            let first = self.shown(cx).into_iter().next();
            self.select(first, cx);
        }
    }

    fn on_url_event(
        &mut self,
        _: &Entity<TextInput>,
        event: &TextInputEvent,
        _: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if let TextInputEvent::Changed = event {
            self.suggest_path(cx);
            cx.notify();
        }
    }

    fn on_path_event(
        &mut self,
        _: &Entity<TextInput>,
        event: &TextInputEvent,
        _: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if let TextInputEvent::Changed = event {
            self.path_edited = true;
            self.set_path_error(None, cx);
            cx.notify();
        }
    }

    /// Asks for the parent folder; the repository's folder name is kept below it.
    fn browse(&mut self, cx: &mut Context<'_, Self>) {
        let answer = cx.prompt_for_paths(super::add::folder_prompt("Choose where to clone"));
        self.browse = Some(cx.spawn(async move |this, cx| {
            let Some(parent) = super::add::chosen_folder(answer.await, cx) else {
                return;
            };
            let _ = this.update(cx, |dialog, cx| {
                // A folder name typed by hand is kept, also before there is a URL.
                let typed = dialog.path.read(cx).text().trim().to_owned();
                let typed = (dialog.path_edited && !typed.is_empty())
                    .then(|| folders::destination(&typed, cx))
                    .and_then(|dest| dest.file_name().map(ToOwned::to_owned));
                if let Some(name) = typed {
                    dialog.set_path_text(&parent.join(name), cx);
                } else {
                    dialog.parent = Some(parent);
                    dialog.path_edited = false;
                    dialog.suggest_path(cx);
                }
                dialog.set_path_error(None, cx);
                cx.notify();
            });
        }));
    }

    /// The form's error line and its action, for a clone that failed.
    fn render_failure(&self, cx: &mut Context<'_, Self>) -> Option<gpui::AnyElement> {
        let run = self.clones.read(cx).run()?;
        let CloneState::Failed(failure) = &run.state else {
            return None;
        };
        if failure.on_path {
            // Shown on the path field instead.
            return None;
        }
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = &theme.typography;
        Some(
            div()
                .debug_selector(|| "clone-error".into())
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .type_style(typography.sm())
                        .text_color(colors.danger)
                        .child(failure.message.clone()),
                )
                .children(failure.detail.clone().map(|detail| {
                    div()
                        .type_style(typography.code_sm())
                        .text_color(colors.text_tertiary)
                        .max_h_16()
                        .overflow_hidden()
                        .child(detail)
                }))
                .when(failure.offer_sign_in, |line| {
                    line.child(
                        div().child(
                            Button::new("clone-sign-in", "Sign in again")
                                .on_click(|_, _, cx| crate::accounts::open_sign_in(cx)),
                        ),
                    )
                })
                .into_any_element(),
        )
    }

    fn render_github(&self, cx: &mut Context<'_, Self>) -> gpui::AnyElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = &theme.typography;
        let Some(list) = &self.list else {
            return div()
                .flex()
                .flex_col()
                .items_start()
                .gap_2()
                .child(
                    div()
                        .type_style(typography.md())
                        .text_color(colors.text_secondary)
                        .child("Sign in to GitHub to list your repositories, or clone from a URL."),
                )
                .child(
                    Button::new("clone-github-sign-in", "Sign in with browser")
                        .icon(lycoris_assets::IconName::LogIn)
                        .on_click(|_, _, cx| crate::accounts::open_sign_in(cx)),
                )
                .into_any_element();
        };
        let state = list.read(cx).state().clone();
        let shown = self.shown(cx);
        let filtered = !self.filter.read(cx).text().trim().is_empty();
        let message = repo_list_view::list_message(&state, shown.len(), filtered);
        let now = Utc::now();
        let selected = self.selected.as_ref().map(|repo| repo.full_name.clone());
        let row_height = cx.theme().list_row_height();
        let rows: Vec<_> = shown
            .into_iter()
            .enumerate()
            .map(|(index, repo)| {
                let is_selected = selected.as_ref() == Some(&repo.full_name);
                let dialog = cx.weak_entity();
                div()
                    .debug_selector(move || format!("clone-repo-{index}"))
                    .flex_none()
                    .child(LazyRow::new(row_height, move |_, cx| {
                        let id = ("clone-repo", index);
                        let row = repo_list_view::repo_row(id, &repo, is_selected, now, cx)
                            .debug_selector(|| format!("clone-repo-row-{index}"));
                        Some(row.on_click(move |_, _, cx| {
                            let chosen = Some(repo.clone());
                            // A dialog that is gone has nothing to choose for.
                            dialog
                                .update(cx, |dialog, cx| dialog.select(chosen, cx))
                                .ok();
                        }))
                    }))
            })
            .collect();
        let description = self
            .selected
            .as_ref()
            .and_then(|repo| repo.description.clone());
        div()
            .key_context("Menu")
            .on_action(cx.listener(|dialog, _: &menu_actions::SelectNext, _, cx| {
                dialog.move_selection(1, cx);
            }))
            .on_action(
                cx.listener(|dialog, _: &menu_actions::SelectPrevious, _, cx| {
                    dialog.move_selection(-1, cx);
                }),
            )
            .on_action(cx.listener(|dialog, _: &menu_actions::Confirm, _, cx| {
                dialog.clone_repository(cx);
            }))
            .on_action(cx.listener(|_, _: &menu_actions::Cancel, window, cx| {
                close_dialog(window, cx);
            }))
            .flex()
            .flex_col()
            .gap_2()
            .child(self.filter.clone())
            .child(
                div()
                    .id("clone-repos")
                    .debug_selector(|| "clone-repos".into())
                    .h(metrics::CLONE_LIST_HEIGHT)
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .flex()
                    .flex_col()
                    .children(rows)
                    .children(message.map(|message| {
                        div()
                            .p_2()
                            .type_style(typography.sm())
                            .text_color(colors.text_tertiary)
                            .child(message)
                    })),
            )
            .child(
                div()
                    .h_4()
                    .type_style(typography.sm())
                    .text_color(colors.text_tertiary)
                    .children(description),
            )
            .into_any_element()
    }

    /// The fork question, in place of the form.
    fn render_question(&self, cx: &mut Context<'_, Self>) -> Dialog {
        let theme = cx.theme();
        let colors = theme.colors;
        let forking = self.fork == ForkStep::Forking;
        let stopped = matches!(self.fork, ForkStep::Stopped(_));
        let entity = cx.entity().downgrade();
        // No Enter default: forking changes the account on GitHub, so it is confirmed on
        // its button.
        Dialog::new("clone-dialog", "Fork and clone")
            .width(DialogWidth::Md)
            .on_cancel(move |window, cx| {
                entity.update(cx, CloneDialog::back_to_form).ok();
                close_dialog(window, cx);
            })
            .child(
                div()
                    .id("clone-fork-question")
                    .debug_selector(|| "clone-fork-question".into())
                    .track_focus(&self.pane_focus)
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .type_style(theme.typography.md())
                            .text_color(colors.text_secondary)
                            .children(self.fork_question()),
                    )
                    .child(
                        div()
                            .debug_selector(|| "clone-fork-remotes".into())
                            .flex()
                            .flex_col()
                            .gap_1()
                            .font_family(theme.typography.code_family.clone())
                            .type_style(theme.typography.code_sm())
                            .children(self.fork_remotes()),
                    )
                    .children(self.fork_status().map(|status| {
                        div()
                            .debug_selector(|| "clone-fork-status".into())
                            .type_style(theme.typography.sm())
                            .text_color(if stopped {
                                colors.danger
                            } else {
                                colors.text_secondary
                            })
                            .child(status)
                    })),
            )
            .footer(
                Button::new("clone-fork-back", "Back")
                    .ghost()
                    .on_click(cx.listener(|dialog, _, _, cx| dialog.back_to_form(cx))),
            )
            .footer(
                Button::new("clone-original", "Clone without forking")
                    .disabled(forking)
                    .on_click(cx.listener(|dialog, _, _, cx| dialog.clone_without_forking(cx))),
            )
            .footer(
                Button::new("clone-fork", "Fork and clone")
                    .primary()
                    .loading(forking)
                    .on_click(cx.listener(|dialog, _, _, cx| dialog.fork_and_clone(cx))),
            )
    }

    fn render_progress(
        &self,
        request: &CloneRequest,
        progress: Option<&lycoris_git::Progress>,
        cx: &mut Context<'_, Self>,
    ) -> Dialog {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = &theme.typography;
        let (fraction, label) = progress_text(progress);
        let clones = self.clones.clone();
        let cancel = self.clones.clone();
        Dialog::new("clone-dialog", format!("Cloning {}", request.name))
            .width(DialogWidth::Md)
            .on_cancel(move |window, cx| {
                clones.update(cx, Clones::send_to_background);
                close_dialog(window, cx);
            })
            .child(
                div()
                    .id("clone-progress")
                    .debug_selector(|| "clone-progress".into())
                    .track_focus(&self.pane_focus)
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(ProgressBar::new("clone-progress-bar", fraction).label(label))
                    .child(
                        div()
                            .type_style(typography.sm())
                            .text_color(colors.text_tertiary)
                            .child(format!("Into {}", self.path.read(cx).text())),
                    ),
            )
            .footer(
                Button::new("clone-background", "Run in background")
                    .ghost()
                    .on_click(cx.listener(|dialog, _, window, cx| {
                        dialog.clones.update(cx, Clones::send_to_background);
                        close_dialog(window, cx);
                    })),
            )
            .footer(
                Button::new("clone-cancel", "Cancel")
                    .ghost()
                    .on_click(move |_, _, cx| {
                        cancel.update(cx, Clones::cancel);
                    }),
            )
    }
}

/// Who to ask whether the account may push to the repository `url` names, when that is not
/// known without asking: the client and account that repository's requests use, and the
/// repository. `None` for a URL that names no hosted repository, a host without an active
/// account, and a repository the account owns (its owner can always push).
fn unknown_access(url: &str, cx: &App) -> Option<(Client, AccountKey, RemoteRepo)> {
    let hosted = lycoris_git::parse_remote_url(bstr::BStr::new(url))?;
    let session = AppState::global(cx).session.read(cx);
    let account = session.account_for_repo(&hosted)?.key.clone();
    if account.login.eq_ignore_ascii_case(&hosted.owner) {
        return None;
    }
    let client = session.client_for_repo(&hosted)?;
    Some((client, account, hosted))
}

/// The bar's fill and its label for the latest progress line: "Receiving objects 1,204 of
/// 3,118", or the phase alone while git only counts.
pub(crate) fn progress_text(progress: Option<&lycoris_git::Progress>) -> (f32, String) {
    let Some(progress) = progress else {
        return (0.0, "Connecting…".to_owned());
    };
    match progress.total {
        // A line with no count at all, such as a hook's output while committing: shown as is.
        None if progress.done == 0 && progress.bytes.is_none() => (0.0, progress.phase.clone()),
        Some(total) if total > 0 => {
            #[expect(
                clippy::cast_precision_loss,
                reason = "a progress fraction needs no more than f32 precision"
            )]
            let fraction = progress.done as f32 / total as f32;
            (
                fraction,
                format!(
                    "{} {} of {}",
                    progress.phase,
                    thousands(progress.done),
                    thousands(total)
                ),
            )
        }
        _ => (
            0.0,
            format!("{} {}", progress.phase, thousands(progress.done)),
        ),
    }
}

/// `n` with thousands separated by commas: 3,118.
fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

impl Focusable for CloneDialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        if self.pane != Pane::Form {
            return self.pane_focus.clone();
        }
        match self.source {
            Source::GitHub if self.list.is_some() => self.filter.focus_handle(cx),
            Source::GitHub => self.path.focus_handle(cx),
            Source::Url => self.url.focus_handle(cx),
        }
    }
}

impl Render for CloneDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let run = self.clones.read(cx).run().cloned();
        if let Some(run) = &run
            && let CloneState::Running(progress) = &run.state
        {
            return self.render_progress(&run.request, progress.as_ref(), cx);
        }
        if self.offer.is_some() {
            return self.render_question(cx);
        }
        let can_clone = self.request(cx).is_some();
        let source = match self.source {
            Source::GitHub => self.render_github(cx),
            Source::Url => div()
                .flex()
                .flex_col()
                .gap_1p5()
                .child(field_label("URL or owner/name", cx))
                .child(self.url.clone())
                .into_any_element(),
        };
        let failure = self.render_failure(cx);
        let entity = cx.entity().downgrade();
        let tabs = entity.clone();
        Dialog::new("clone-dialog", "Clone a repository")
            .width(DialogWidth::Md)
            .on_confirm(move |_, cx| {
                entity.update(cx, CloneDialog::clone_repository).ok();
            })
            .on_cancel(close_dialog)
            .child(
                // A flex row, so the control hugs its segments instead of filling the width.
                div().flex().child(
                    Segmented::new("clone-source")
                        .surface(Surface::Raised)
                        .segment("GitHub")
                        .segment("URL")
                        .selected(match self.source {
                            Source::GitHub => 0,
                            Source::Url => 1,
                        })
                        .on_select(move |index, window, cx| {
                            let source = if index == 0 {
                                Source::GitHub
                            } else {
                                Source::Url
                            };
                            tabs.update(cx, |dialog, cx| dialog.set_source(source, window, cx))
                                .ok();
                        }),
                ),
            )
            .child(source)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(field_label("Local path", cx))
                    .child(
                        div()
                            .flex()
                            .items_start()
                            .gap_2()
                            .child(div().flex_1().child(self.path.clone()))
                            .child(
                                Button::new("clone-browse", "Browse…")
                                    .on_click(cx.listener(|dialog, _, _, cx| dialog.browse(cx))),
                            ),
                    ),
            )
            .child(
                div()
                    .debug_selector(|| "clone-options".into())
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(field_label("Branch", cx))
                    .child(self.branch.clone())
                    .child(
                        div().debug_selector(|| "clone-submodules".into()).child(
                            Checkbox::new("clone-submodules", CheckState::from(self.submodules))
                                .label("Include submodules")
                                .on_change({
                                    let dialog = cx.entity().downgrade();
                                    move |state, _, cx| {
                                        dialog
                                            .update(cx, |dialog, cx| {
                                                dialog.set_includes_submodules(
                                                    state == CheckState::Checked,
                                                    cx,
                                                );
                                            })
                                            .ok();
                                    }
                                }),
                        ),
                    ),
            )
            .children(failure)
            .footer(
                Button::new("clone-cancel", "Cancel")
                    .ghost()
                    .on_click(|_, window, cx| {
                        close_dialog(window, cx);
                    }),
            )
            .footer(
                Button::new("clone-confirm", "Clone")
                    .primary()
                    .disabled(!can_clone)
                    // GitHub is being asked whether the account may push there.
                    .loading(self.fork == ForkStep::Checking)
                    .on_click(cx.listener(|dialog, _, _, cx| dialog.clone_repository(cx))),
            )
    }
}

/// The label above a form field.
pub(crate) fn field_label(text: &'static str, cx: &App) -> impl IntoElement + use<> {
    let theme = cx.theme();
    div()
        .type_style(theme.typography.sm())
        .text_color(theme.colors.text_secondary)
        .child(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_reads_like_git() {
        let progress = lycoris_git::Progress {
            phase: "Receiving objects".to_owned(),
            done: 1204,
            total: Some(3118),
            bytes: None,
            finished: false,
        };
        let (fraction, label) = progress_text(Some(&progress));
        assert_eq!(label, "Receiving objects 1,204 of 3,118");
        assert!((fraction - 0.386).abs() < 0.001);
        let counting = lycoris_git::Progress {
            phase: "Counting objects".to_owned(),
            done: 12,
            total: None,
            bytes: None,
            finished: false,
        };
        assert_eq!(
            progress_text(Some(&counting)),
            (0.0, "Counting objects 12".to_owned())
        );
        assert_eq!(progress_text(None).1, "Connecting…");
        assert_eq!(thousands(1_234_567), "1,234,567");
        assert_eq!(thousands(999), "999");
    }
}
