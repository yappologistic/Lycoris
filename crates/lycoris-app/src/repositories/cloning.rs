//! The clone that is running: its progress, cancelling it, and what happens when it
//! ends. One clone runs at a time; it belongs to the [`Clones`] entity rather than to the
//! dialog, so closing the dialog ("Run in background") keeps it going.
//!
//! A clone is not a queued job (there is no repository model until it ends), so it runs
//! `Repository::clone_with` directly on the background executor, authenticating through a
//! credential listener of its own, and reports to the task centre as an external task
//! (`TaskCenter::start_external`): the status bar shows it running, the task popover can
//! cancel it, and a failed clone can be retried there. On success the folder is added to the
//! list and becomes active, and the clone folder setting remembers its parent. Cancelling
//! interrupts git, and the engine removes what the clone created.
//!
//! A clone sent to the background does not take the user out of the repository they went on
//! with: it is only added to the list, and the toast offers "Open repository".
//!
//! A clone of a fork ([`Clones::start_fork`]) also adds the repository it was forked
//! from as the remote `upstream`, in the same background task and before the folder is added
//! to the list, so the first snapshot already has both remotes.
//!
//! A clone asked for while another runs is not started, and a notice says so
//! ([`Clones::start`]).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use futures::StreamExt as _;
use gpui::{App, AppContext as _, Context, Entity, EventEmitter, Global, SharedString, Task};
use lycoris_git::{CloneError, CloneOptions, GitError, Interrupt, Progress, Repository};
use lycoris_state::{JobKind, NewNotice, NoticeAction, NoticeId, TaskId, TaskState};
use lycoris_store::RepoId;

use crate::AppState;
use crate::notices::HandlerKind;

/// The remote a fork's clone gets for the repository it was forked from.
pub(crate) const UPSTREAM: &str = "upstream";

/// What to clone, and where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloneRequest {
    /// What the user calls it: `owner/name` or the folder name.
    pub name: SharedString,
    /// The URL (or path) git clones from.
    pub url: String,
    /// The new folder.
    pub dest: PathBuf,
    /// The branch to check out, whether to clone the submodules, and the commit-graph.
    pub options: CloneOptions,
}

/// What a clone does unless the user chooses otherwise: the remote's default branch, with
/// the submodules cloned too (most projects with submodules don't build without them). Every
/// clone also gets a commit-graph that its fetches keep current, so History is fast from the
/// first open; a repository the user opens instead is never changed that way.
pub(crate) fn default_options() -> CloneOptions {
    CloneOptions {
        branch: None,
        recurse_submodules: true,
        write_commit_graph: true,
    }
}

/// Why a clone stopped, in the words the dialog shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloneFailure {
    /// The plain-words reason.
    pub message: SharedString,
    /// git's own output, behind "Details".
    pub detail: Option<SharedString>,
    /// The destination is the problem (shown on the path field).
    pub on_path: bool,
    /// Signing in again may help.
    pub offer_sign_in: bool,
}

/// Where the current clone stands.
#[derive(Debug, Clone, PartialEq)]
pub enum CloneState {
    /// git is running; the latest progress line, once there is one.
    Running(Option<Progress>),
    /// It failed; nothing was left behind.
    Failed(CloneFailure),
}

/// The current clone.
#[derive(Debug, Clone, PartialEq)]
pub struct CloneRun {
    /// What is being cloned.
    pub request: CloneRequest,
    /// Where it stands.
    pub state: CloneState,
}

/// What the clone tells the views that show it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CloneEvent {
    /// The clone finished and its folder is the active repository.
    Finished,
}

/// The running clone, if any. One per app; get it with [`Clones::global`].
pub struct Clones {
    run: Option<CloneRun>,
    /// The dialog was closed while it runs: finishing posts a toast instead.
    in_background: bool,
    /// Its folder becomes the active repository even so: it was asked for from a terminal.
    opens: bool,
    /// The toasts that offer a clone finished in the background, and its repository.
    offered: HashMap<NoticeId, RepoId>,
    /// The URL the current clone adds as [`UPSTREAM`] once git is done (a fork's parent).
    upstream: Option<String>,
    interrupt: Interrupt,
    /// The clone's entry in the task centre.
    task_id: Option<TaskId>,
    task: Option<Task<()>>,
    progress: Option<Task<()>>,
}

struct GlobalClones(Entity<Clones>);

impl Global for GlobalClones {}

impl EventEmitter<CloneEvent> for Clones {}

impl std::fmt::Debug for Clones {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Clones")
            .field("run", &self.run)
            .field("in_background", &self.in_background)
            .finish_non_exhaustive()
    }
}

impl Clones {
    /// The app's clone entity, created on first use.
    pub fn global(cx: &mut App) -> Entity<Clones> {
        if let Some(clones) = cx.try_global::<GlobalClones>() {
            return clones.0.clone();
        }
        let clones = cx.new(|_| Clones {
            run: None,
            in_background: false,
            opens: false,
            offered: HashMap::new(),
            upstream: None,
            interrupt: Interrupt::new(),
            task_id: None,
            task: None,
            progress: None,
        });
        cx.set_global(GlobalClones(clones.clone()));
        clones
    }

    /// The current clone, running or failed.
    pub fn run(&self) -> Option<&CloneRun> {
        self.run.as_ref()
    }

    /// Whether git is running.
    pub fn is_running(&self) -> bool {
        matches!(
            self.run,
            Some(CloneRun {
                state: CloneState::Running(_),
                ..
            })
        )
    }

    /// Whether the clone runs with its dialog closed.
    pub fn in_background(&self) -> bool {
        self.in_background
    }

    /// Starts cloning `request` and says whether it started. While another clone runs nothing
    /// starts, and a notice names both (one clone runs at a time).
    pub fn start(&mut self, request: CloneRequest, cx: &mut Context<'_, Self>) -> bool {
        self.begin(request, None, cx)
    }

    /// Starts cloning the fork `request` names and, once git is done, adds `upstream` (the
    /// URL of the repository it was forked from) as the remote `upstream`. A
    /// clone that worked but could not get the remote still opens, with a notice. Like
    /// [`start`](Self::start), nothing starts while another clone runs; says whether it started.
    pub fn start_fork(
        &mut self,
        request: CloneRequest,
        upstream: String,
        cx: &mut Context<'_, Self>,
    ) -> bool {
        self.begin(request, Some(upstream), cx)
    }

    fn begin(
        &mut self,
        request: CloneRequest,
        upstream: Option<String>,
        cx: &mut Context<'_, Self>,
    ) -> bool {
        if let Some(running) = self.run.as_ref().filter(|_| self.is_running()) {
            crate::notices::post(already_cloning(&running.request, &request), cx);
            return false;
        }
        let state = AppState::global(cx);
        let tasks = state.tasks.clone();
        let access = state.session.read(cx).git_access();
        let runtime_dir = state
            .runtime_dir()
            .map_or_else(std::env::temp_dir, Path::to_path_buf);
        let options = state.workspace.read(cx).services().options.clone();
        self.interrupt = Interrupt::new();
        self.in_background = false;
        self.opens = false;
        self.upstream.clone_from(&upstream);
        self.run = Some(CloneRun {
            request: request.clone(),
            state: CloneState::Running(None),
        });
        let label = SharedString::from(format!("Cloning {}", request.name));
        let interrupt = self.interrupt.clone();
        self.task_id = Some(tasks.update(cx, |tasks, cx| {
            tasks.start_external(label, JobKind::Network, Some(interrupt), cx)
        }));
        cx.notify();

        let (sender, mut receiver) = futures::channel::mpsc::unbounded::<Progress>();
        let interrupt = self.interrupt.clone();
        let CloneRequest {
            url,
            dest,
            options: clone_options,
            ..
        } = request;
        let clone = cx.background_spawn(async move {
            let net = access
                .network_env(&runtime_dir, &options.env)
                .map_err(CloneError::Git)?;
            let repository = Repository::clone_with(
                &url,
                &dest,
                options.clone(),
                &clone_options,
                &net.env,
                |progress| {
                    // The receiver lives as long as the clone; a send fails only after it
                    // ended.
                    let _ = sender.unbounded_send(progress);
                },
                &interrupt,
            )?;
            // The clone is whole from here on: a remote that can't be added is reported
            // beside it, never as a failed clone.
            Ok(upstream.and_then(|url| repository.add_remote(UPSTREAM, &url).err()))
        });
        self.progress = Some(cx.spawn(async move |this, cx| {
            while let Some(progress) = receiver.next().await {
                let alive = this.update(cx, |clones, cx| clones.progressed(progress, cx));
                if alive.is_err() {
                    return;
                }
            }
        }));
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = clone.await;
            let _ = this.update(cx, |clones, cx| clones.ended(result, cx));
        }));
        true
    }

    /// Stops the clone; git is interrupted and its folder removed.
    pub fn cancel(&mut self, cx: &mut Context<'_, Self>) {
        if self.is_running() {
            self.interrupt.interrupt();
        }
        cx.notify();
    }

    /// Forgets a failed clone, so the dialog shows its form again.
    pub fn dismiss_failure(&mut self, cx: &mut Context<'_, Self>) {
        if !self.is_running() {
            self.run = None;
            cx.notify();
        }
    }

    /// The dialog closed while the clone runs: its progress moves to the status bar, and the
    /// end is announced with a toast.
    pub fn send_to_background(&mut self, cx: &mut Context<'_, Self>) {
        if self.is_running() {
            self.in_background = true;
            cx.notify();
        }
    }

    /// [`send_to_background`](Self::send_to_background) for `lycoris clone`: the user left the
    /// app for it, so the new repository opens when it is there.
    pub(crate) fn run_and_open(&mut self, cx: &mut Context<'_, Self>) {
        self.send_to_background(cx);
        self.opens = true;
    }

    /// The dialog opened again.
    pub fn bring_to_foreground(&mut self, cx: &mut Context<'_, Self>) {
        self.in_background = false;
        cx.notify();
    }

    fn progressed(&mut self, progress: Progress, cx: &mut Context<'_, Self>) {
        if let Some(CloneRun {
            state: CloneState::Running(latest),
            ..
        }) = &mut self.run
        {
            *latest = Some(progress.clone());
            cx.notify();
        }
        if let Some(id) = self.task_id {
            AppState::global(cx)
                .tasks
                .clone()
                .update(cx, |tasks, cx| tasks.external_progress(id, progress, cx));
        }
    }

    /// The clone's task ended: `Ok` when git cloned, with the error of adding [`UPSTREAM`]
    /// if that was asked for and failed.
    fn ended(&mut self, result: Result<Option<GitError>, CloneError>, cx: &mut Context<'_, Self>) {
        self.task = None;
        self.progress = None;
        let upstream = self.upstream.take();
        let Some(run) = self.run.take() else {
            return;
        };
        if let Some(id) = self.task_id.take() {
            Self::report(id, &result, &run.request, upstream, cx);
        }
        let background = std::mem::take(&mut self.in_background);
        match result {
            Ok(no_upstream) => self.finished(run.request, background, no_upstream, cx),
            Err(CloneError::Cancelled) => {}
            Err(error) => {
                let failure = failure(&error, &run.request);
                if background {
                    let mut notice =
                        NewNotice::error(format!("Couldn't clone {}", run.request.name));
                    notice = notice.detail(failure.detail.clone().unwrap_or(failure.message));
                    crate::notices::post(notice, cx);
                } else {
                    self.run = Some(CloneRun {
                        request: run.request,
                        state: CloneState::Failed(failure),
                    });
                }
            }
        }
        cx.notify();
    }

    /// Ends the clone's task-centre entry. A failed or cancelled clone can be retried from
    /// there: it starts the same clone again, with the same `upstream` to add.
    fn report(
        id: TaskId,
        result: &Result<Option<GitError>, CloneError>,
        request: &CloneRequest,
        upstream: Option<String>,
        cx: &mut Context<'_, Self>,
    ) {
        let state = match result {
            Ok(_) => TaskState::Succeeded,
            Err(CloneError::Cancelled) => TaskState::Cancelled,
            Err(error) => {
                let failure = failure(error, request);
                TaskState::Failed {
                    message: failure.message,
                    output: failure.detail,
                }
            }
        };
        let request = request.clone();
        let retry: lycoris_state::Retry = Box::new(move |cx| {
            Clones::global(cx).update(cx, |clones, cx| {
                // No dialog shows it, so a toast says how it ends.
                if clones.begin(request, upstream, cx) {
                    clones.send_to_background(cx);
                }
            });
        });
        AppState::global(cx).tasks.clone().update(cx, |tasks, cx| {
            tasks.finish_external(id, state, Some(retry), cx);
        });
    }

    /// Adds the new folder (it becomes active, unless the user went on with something else) and
    /// remembers its parent as the clone folder.
    /// `no_upstream` is why a fork's clone did not get its [`UPSTREAM`] remote, if it didn't.
    fn finished(
        &mut self,
        request: CloneRequest,
        background: bool,
        no_upstream: Option<GitError>,
        cx: &mut Context<'_, Self>,
    ) {
        if let Some(parent) = request.dest.parent() {
            super::folders::remember_clone_folder(parent, cx);
        }
        let workspace = AppState::global(cx).workspace.clone();
        let dest = request.dest.clone();
        let behind = background && !std::mem::take(&mut self.opens);
        let adding = workspace.update(cx, |workspace, cx| {
            if behind {
                workspace.add_behind(dest, cx)
            } else {
                workspace.add(dest, cx)
            }
        });
        cx.emit(CloneEvent::Finished);
        if let Some(error) = no_upstream {
            crate::notices::post(
                NewNotice::warning(format!(
                    "Cloned {}, but couldn't add the {UPSTREAM} remote",
                    request.name
                ))
                .caused_by(&error),
                cx,
            );
        }
        let name = request.name;
        cx.spawn(async move |this, cx| {
            let result = adding.await;
            cx.update(|cx| match result {
                Ok(added) if background => {
                    let notice = NewNotice::success(format!("Cloned {name}"));
                    let is_active = workspace
                        .read(cx)
                        .active(cx)
                        .is_some_and(|model| model.read(cx).id == added.id);
                    if is_active {
                        crate::notices::post(notice, cx);
                        return;
                    }
                    let open = NoticeAction::Custom(OPEN_REPOSITORY.into());
                    let id = crate::notices::post(notice.action(open), cx);
                    this.update(cx, |clones, _| clones.offered.insert(id, added.id))
                        .ok();
                }
                Ok(_) => {}
                Err(error) => {
                    crate::notices::post(
                        NewNotice::error(format!("Cloned {name}, but couldn't open it"))
                            .caused_by(&error),
                        cx,
                    );
                }
            });
        })
        .detach();
    }
}

/// The button of a toast about a clone that finished in the background.
const OPEN_REPOSITORY: &str = "Open repository";

/// Registers what "Open repository" on such a toast does. Called from
/// [`super::init`](crate::repositories::init).
pub(super) fn init(cx: &mut App) {
    crate::notices::register(
        HandlerKind::Custom(OPEN_REPOSITORY.into()),
        |notice, _, _, cx| {
            let id = notice.id;
            let offered = Clones::global(cx).update(cx, |clones, _| clones.offered.remove(&id));
            let state = AppState::global(cx);
            let (workspace, notices) = (state.workspace.clone(), state.notices.clone());
            if let Some(repo) = offered {
                workspace.update(cx, |workspace, cx| workspace.activate(repo, cx));
            }
            notices.update(cx, |notices, cx| notices.dismiss(id, cx));
        },
        cx,
    );
}

/// The notice for a clone asked for while `running` is being cloned: `asked` did not start.
fn already_cloning(running: &CloneRequest, asked: &CloneRequest) -> NewNotice {
    if running == asked {
        return NewNotice::info(format!("{} is already being cloned", running.name));
    }
    NewNotice::warning(format!("{} wasn't cloned", asked.name)).detail(format!(
        "{} is still being cloned, and one clone runs at a time. Clone it again when that ends.",
        running.name
    ))
}

/// The dialog's words for a failed clone.
fn failure(error: &CloneError, request: &CloneRequest) -> CloneFailure {
    let plain = |message: String| CloneFailure {
        message: message.into(),
        detail: None,
        on_path: false,
        offer_sign_in: false,
    };
    match error {
        CloneError::DestinationNotEmpty { path } => CloneFailure {
            on_path: true,
            ..plain(format!("{} already exists and isn't empty", path.display()))
        },
        CloneError::Io { path, source } => CloneFailure {
            on_path: true,
            detail: Some(source.to_string().into()),
            ..plain(format!("Can't use {}", path.display()))
        },
        CloneError::NotFound { output } => CloneFailure {
            detail: Some(output.clone().into()),
            offer_sign_in: is_github(&request.url),
            ..plain(format!(
                "{} wasn't found, or your account has no access to it",
                request.name
            ))
        },
        CloneError::AuthenticationFailed { output } => CloneFailure {
            detail: Some(output.clone().into()),
            offer_sign_in: is_github(&request.url),
            ..plain(format!(
                "Authentication failed. Check that your account can access {}.",
                request.name
            ))
        },
        CloneError::Cancelled => plain("The clone was cancelled".to_owned()),
        CloneError::Git(source) => CloneFailure {
            detail: Some(source.to_string().into()),
            // No network, usually: say which server, not that git failed.
            ..plain(match lycoris_git::unreachable_host(source) {
                Some(host) => format!("Couldn't reach {host}. Check the network connection."),
                None => "git couldn't clone the repository".to_owned(),
            })
        },
        CloneError::Open(source) => CloneFailure {
            detail: Some(source.to_string().into()),
            ..plain("The clone finished but couldn't be opened".to_owned())
        },
    }
}

/// Whether `url` points at github.com, where signing in may grant access.
fn is_github(url: &str) -> bool {
    lycoris_git::parse_remote_url(bstr::BStr::new(url))
        .is_some_and(|remote| remote.host == "github.com")
}

/// What git clones for `input`: `owner/name` means that repository on github.com (HTTPS);
/// URLs (`https://`, `ssh://`, `git@host:path`) and local paths are used as typed.
///
/// Two things people paste instead of a clone URL are read for the repository they name:
/// a whole command (`git clone <url>`, `gh repo clone <owner/name>`), and the address of a
/// page inside a repository on github.com (`https://github.com/octo/hello/tree/main`, with a
/// `?query` or `#fragment`, or without its `https://`). git would take the first for a path
/// named "git clone …" and ask github.com for a repository called `tree/main`.
pub(crate) fn clone_url(input: &str) -> Option<String> {
    let input = pasted_command_target(input.trim());
    if input.is_empty() {
        return None;
    }
    let is_shorthand = {
        let mut parts = input.split('/');
        let (owner, name, rest) = (parts.next(), parts.next(), parts.next());
        rest.is_none()
            && [owner, name].into_iter().flatten().count() == 2
            && [owner, name].into_iter().flatten().all(is_github_name)
    };
    if is_shorthand {
        let name = input.strip_suffix(".git").unwrap_or(input);
        return Some(format!("https://github.com/{name}.git"));
    }
    Some(github_page_repository(input).unwrap_or_else(|| input.to_owned()))
}

/// Whether `part` can be an owner or a repository name on GitHub: letters, digits, `-`, `_`
/// and `.`, not starting with a dot.
fn is_github_name(part: &str) -> bool {
    !part.is_empty()
        && !part.starts_with('.')
        && part
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
}

/// The commands people copy a clone from, each followed by what to clone.
const CLONE_COMMANDS: [&str; 2] = ["git clone ", "gh repo clone "];

/// What a pasted clone command clones: the first word after the command that is not an
/// option (`git clone --recursive <url> [folder]`). Anything that is not such a command comes
/// back as it is, a path with spaces included.
fn pasted_command_target(input: &str) -> &str {
    CLONE_COMMANDS
        .iter()
        .find_map(|command| input.strip_prefix(command))
        .and_then(|arguments| {
            arguments
                .split_whitespace()
                .find(|word| !word.starts_with('-'))
        })
        .unwrap_or(input)
}

/// The clone URL of the repository a github.com web address belongs to, when `input` is one
/// that git could not clone as typed: a page below the repository (`/tree/main`, `/pull/7`),
/// an address with a query or a fragment, one on `www.github.com`, or one without a scheme.
/// `None` for everything else, an ordinary `https://github.com/owner/name[.git]` included,
/// which is cloned as typed.
fn github_page_repository(input: &str) -> Option<String> {
    let scheme = ["https://", "http://"].into_iter().find(|scheme| {
        input
            .get(..scheme.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(scheme))
    });
    let rest = &input[scheme.map_or(0, str::len)..];
    let (host, path) = rest.split_once('/')?;
    let www = host.eq_ignore_ascii_case("www.github.com");
    if !(www || host.eq_ignore_ascii_case("github.com")) {
        return None;
    }
    let (path, decorated) = match path.find(['?', '#']) {
        Some(at) => (&path[..at], true),
        None => (path, false),
    };
    let mut segments = path.split('/').filter(|segment| !segment.is_empty());
    let (owner, name) = (segments.next()?, segments.next()?);
    let below = segments.next().is_some();
    if scheme.is_some() && !www && !decorated && !below {
        return None;
    }
    let name = name.strip_suffix(".git").unwrap_or(name);
    (is_github_name(owner) && is_github_name(name))
        .then(|| format!("https://github.com/{owner}/{name}.git"))
}

/// The folder name a clone of `url` gets: its last path segment without `.git`.
pub(crate) fn folder_for(url: &str) -> Option<String> {
    let trimmed = url.trim().trim_end_matches('/');
    let last = trimmed.rsplit(['/', ':', '\\']).next()?;
    let name = last.strip_suffix(".git").unwrap_or(last);
    (!name.is_empty() && name != "." && name != "..").then(|| name.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shorthand_means_github_and_urls_pass_through() {
        assert_eq!(
            clone_url(" octo/hello-world ").as_deref(),
            Some("https://github.com/octo/hello-world.git")
        );
        assert_eq!(
            clone_url("octo/hello.git").as_deref(),
            Some("https://github.com/octo/hello.git")
        );
        for url in [
            "https://gitlab.com/a/b.git",
            "git@github.com:octo/hello.git",
            "ssh://git@host/x/y",
            "/srv/git/project.git",
            "../relative/project",
        ] {
            assert_eq!(clone_url(url).as_deref(), Some(url), "{url}");
        }
        assert_eq!(clone_url("   "), None);
    }

    #[test]
    fn the_folder_is_the_last_segment_without_git() {
        assert_eq!(
            folder_for("https://github.com/octo/hello.git").as_deref(),
            Some("hello")
        );
        assert_eq!(
            folder_for("git@github.com:octo/hello").as_deref(),
            Some("hello")
        );
        assert_eq!(
            folder_for("/srv/git/project.git/").as_deref(),
            Some("project")
        );
        assert_eq!(folder_for("host:").as_deref(), None);
        assert_eq!(folder_for("..").as_deref(), None);
    }
}
