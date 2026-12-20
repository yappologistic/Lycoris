//! Routing a parsed [`Command`] into the running application.
//!
//! Both a cold launch (`main`) and a second launch handed over through
//! [`crate::single_instance`] end up here, so the app reaches the same state either way.
//!
//! # Speed and threading
//!
//! - Known repositories are matched in memory against `Workspace::repositories()` and activated
//!   in the same tick, so the window draws the repository's cached snapshot in the very next
//!   frame without waiting on disk I/O.
//! - Unknown paths, file-vs-folder checks, nested-repository checks and abbreviated commit
//!   resolutions run on `cx.background_spawn`.
//! - During a cold start while `Workspace` is still loading its repository list from SQLite,
//!   routing waits on one observation until loading finishes, then runs.

use std::path::{Path, PathBuf};

use gpui::{App, AppContext as _, Entity, Global, Subscription, Task};
use lycoris_git::{RemoteRepo, Repository};
use lycoris_state::{AddError, NewNotice, RepositoryModel, github_remote};
use lycoris_store::RepoId;

use super::parse::{Command, Target};
use crate::goto::url::{self as goto_url, Link};
use crate::navigation::{in_main_window, links};
use crate::pull_requests::OpenPullRequest;
use crate::repositories::cloning::{CloneRequest, Clones, clone_url, default_options, folder_for};
use crate::screens::actions::OpenRun;
use crate::screens::history::ShowCommit;
use crate::screens::issues::OpenIssue;
use crate::screens::pull_requests::detail::files::OpenPullCommit;
use crate::{AppState, github_status, notices, repositories};

/// A route waiting for startup (`Workspace` loading) or an off-thread lookup (latest wins).
#[derive(Default)]
struct RouteState {
    /// One-shot observer waiting for `Workspace::is_loading()` to clear.
    pending: Option<(Command, Subscription)>,
    /// Background lookup for the latest CLI route.
    task: Option<Task<()>>,
}

impl Global for RouteState {}

/// Routes `command` into the running app: activates or adds repositories, starts clones, opens
/// pull requests, issues, runs, commits or files, or hands unknown URLs to the browser.
pub fn route(command: Command, cx: &mut App) {
    if matches!(command, Command::None) {
        return;
    }
    let workspace = AppState::global(cx).workspace.clone();
    if workspace.read(cx).is_loading() {
        let subscription = cx.observe(&workspace, |workspace, cx| {
            if workspace.read(cx).is_loading() {
                return;
            }
            let pending = cx
                .has_global::<RouteState>()
                .then(|| cx.global_mut::<RouteState>().pending.take())
                .flatten();
            if let Some((command, _subscription)) = pending {
                route_now(command, cx);
            }
        });
        cx.default_global::<RouteState>().pending = Some((command, subscription));
        return;
    }
    route_now(command, cx);
}

/// Routes `command` once the workspace list is loaded.
fn route_now(command: Command, cx: &mut App) {
    match command {
        Command::None => {}
        Command::OpenPath(path) => route_path(&path, cx),
        Command::Clone {
            target,
            branch,
            dest,
        } => route_clone(&target, branch, dest, cx),
        Command::PullRequest { target, cwd } => route_item(target, cwd, false, cx),
        Command::Issue { target, cwd } => route_item(target, cwd, true, cx),
        Command::OpenUrl(url) => open_github_url(&url, cx),
    }
}

/// Routes `lycoris [path]`: activates a known repository in memory in the same frame, adds an
/// unknown folder (with the existing "not a repository" offer), and opens a file path in the
/// Code screen.
fn route_path(path: &Path, cx: &mut App) {
    let path = normalize_path(path);
    if let Some(matched) = match_loaded_repository(&path, cx) {
        let workspace = AppState::global(cx).workspace.clone();
        let options = workspace.read(cx).services().options.clone();
        workspace.update(cx, |workspace, cx| workspace.activate(matched.id, cx));
        let Some(relative) = matched.relative else {
            return;
        };
        // A path inside a known repository: check off-thread whether it is a file or a
        // nested repository so the UI thread never blocks on `stat`.
        let repo_path = matched.repo_path;
        let check = cx.background_spawn(async move {
            let is_file = path.is_file();
            let discovered = Repository::discover_with(&path, options)
                .ok()
                .map(|repo| normalize_path(repo.work_dir()));
            (path, is_file, discovered)
        });
        let task = cx.spawn(async move |cx| {
            let (path, is_file, discovered) = check.await;
            cx.update(|cx| {
                if let Some(nested) = discovered
                    && nested != repo_path
                {
                    if is_file {
                        add_and_open_file(nested, path, cx);
                    } else {
                        repositories::add_path(nested, cx);
                    }
                } else if is_file {
                    open_code_file(repo_path, None, relative, None, cx);
                }
            });
        });
        cx.default_global::<RouteState>().task = Some(task);
        return;
    }

    // Not under any loaded repository: check off-thread whether `path` is a file so we pass
    // its parent folder to `Workspace::add`.
    let check = cx.background_spawn(async move {
        let is_file = path.is_file();
        let canonical = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        (canonical, is_file)
    });
    let task = cx.spawn(async move |cx| {
        let (path, is_file) = check.await;
        cx.update(|cx| {
            if is_file {
                let folder = path
                    .parent()
                    .map_or_else(|| path.clone(), Path::to_path_buf);
                add_and_open_file(folder, path, cx);
            } else {
                repositories::add_path(path, cx);
            }
        });
    });
    cx.default_global::<RouteState>().task = Some(task);
}

/// Adds `folder` to the workspace and, once added, opens `file` inside it in the Code screen.
fn add_and_open_file(folder: PathBuf, file: PathBuf, cx: &mut App) {
    let workspace = AppState::global(cx).workspace.clone();
    let adding = workspace.update(cx, |workspace, cx| workspace.add(folder, cx));
    let task = cx.spawn(async move |cx| {
        let result = adding.await;
        cx.update(|cx| match result {
            Ok(added) => {
                let repo_path = AppState::global(cx)
                    .workspace
                    .read(cx)
                    .repository(added.id, cx)
                    .map(|model| model.read(cx).path().to_owned());
                if let Some(repo_path) = repo_path
                    && let Some(relative) = relative_git_path(&repo_path, &file)
                {
                    open_code_file(repo_path, None, relative, None, cx);
                }
            }
            Err(AddError::NotARepository { path }) => repositories::add_path(path, cx),
            Err(error) => {
                notices::post(
                    NewNotice::error("Couldn't add the repository").caused_by(&error),
                    cx,
                );
            }
        });
    });
    cx.default_global::<RouteState>().task = Some(task);
}

/// Starts a background clone for `lycoris clone <url|owner/repo> [--branch b] [dir]`.
fn route_clone(target: &str, branch: Option<String>, dest: Option<PathBuf>, cx: &mut App) {
    let Some(url) = clone_url(target) else {
        notices::post(NewNotice::error("Nothing to clone"), cx);
        return;
    };
    let Some(folder_name) = folder_for(&url) else {
        notices::post(
            NewNotice::error(format!("Couldn't determine a folder name for {target}")),
            cx,
        );
        return;
    };
    let dest = dest.unwrap_or_else(|| repositories::clone_folder(cx).join(&folder_name));
    let mut options = default_options();
    options.branch = branch;
    let request = CloneRequest {
        name: folder_name.into(),
        url,
        dest,
        options,
    };
    let clones = Clones::global(cx);
    clones.update(cx, |clones, cx| {
        // A refused clone leaves the running one where it is (its dialog may be open).
        if clones.start(request, cx) {
            clones.send_to_background(cx);
        }
    });
}

/// Routes `lycoris pr <n|url>` and `lycoris issue <n|url>`.
fn route_item(target: Target, cwd: Option<PathBuf>, is_issue: bool, cx: &mut App) {
    match target {
        Target::Url(url) => open_github_url(&url, cx),
        Target::Number(number) => {
            if let Some((id, remote)) = remote_for_cwd(cwd.as_deref(), cx) {
                let workspace = AppState::global(cx).workspace.clone();
                workspace.update(cx, |workspace, cx| workspace.activate(id, cx));
                dispatch_item(remote, number, is_issue, cx);
                return;
            }
            let Some(dir) = cwd.or_else(|| {
                AppState::global(cx)
                    .workspace
                    .read(cx)
                    .active(cx)
                    .map(|model| model.read(cx).path().to_owned())
            }) else {
                notices::post(
                    NewNotice::info("Open a repository with a GitHub remote first"),
                    cx,
                );
                return;
            };
            let options = AppState::global(cx)
                .workspace
                .read(cx)
                .services()
                .options
                .clone();
            let lookup = cx.background_spawn(async move {
                let repo = Repository::discover_with(&dir, options).ok()?;
                let remotes = repo.remotes().ok()?;
                let remote = github_remote(&remotes)?;
                Some((normalize_path(repo.work_dir()), remote))
            });
            let task = cx.spawn(async move |cx| {
                let found = lookup.await;
                cx.update(|cx| match found {
                    Some((work_dir, remote)) => {
                        if let Some(matched) = match_loaded_repository(&work_dir, cx) {
                            let workspace = AppState::global(cx).workspace.clone();
                            workspace
                                .update(cx, |workspace, cx| workspace.activate(matched.id, cx));
                        }
                        dispatch_item(remote, number, is_issue, cx);
                    }
                    None => {
                        notices::post(
                            NewNotice::info("No GitHub repository found in that directory"),
                            cx,
                        );
                    }
                });
            });
            cx.default_global::<RouteState>().task = Some(task);
        }
    }
}

fn dispatch_in_main_window<A: gpui::Action + Clone>(action: A, cx: &mut App) {
    let fallback = action.clone();
    if !in_main_window(cx, move |window, cx| {
        window.dispatch_action(Box::new(action), cx);
    }) {
        cx.dispatch_action(&fallback);
    }
}

fn dispatch_item(repo: RemoteRepo, number: u64, is_issue: bool, cx: &mut App) {
    if is_issue {
        dispatch_in_main_window(OpenIssue { repo, number }, cx);
    } else {
        dispatch_in_main_window(OpenPullRequest { repo, number }, cx);
    }
}

/// Routes a GitHub URL through `goto::url::Link` and the link router (`navigation::links`):
///
/// - Pull requests, pull request commits, issues and workflow runs open in-app when an account
///   exists for the host (falling back to the browser otherwise).
/// - Commits open in History when a matching local clone is open.
/// - `/blob/<ref>/<path>#L<n>` and `/tree/<ref>` open in the Code screen at the matching local
///   clone (falling back to the browser when no local clone matches or the path is invalid).
/// - Any other URL opens in the browser (`github_status::open_web`).
pub fn open_github_url(url: &str, cx: &mut App) {
    let url = url.trim();
    if url.is_empty() {
        return;
    }
    // PR commit links (`/pull/<n>/commits/<sha>`) are recognized by `navigation::links`.
    if let Some(links::Target::PullRequest {
        repo,
        number,
        commit: Some(oid),
    }) = links::parse(url)
    {
        if has_account(&repo.host, cx) {
            let dispatched = in_main_window(cx, move |window, cx| {
                window.dispatch_action(Box::new(OpenPullCommit { repo, number, oid }), cx);
            });
            if !dispatched {
                github_status::open_web(url, cx);
            }
        } else {
            github_status::open_web(url, cx);
        }
        return;
    }

    let Some(parsed) = goto_url::parse(url) else {
        github_status::open_web(url, cx);
        return;
    };
    let repo = RemoteRepo {
        host: parsed.host.clone(),
        owner: parsed.owner.clone(),
        name: parsed.repo.clone(),
    };
    match parsed.link {
        Link::Pull(number) => {
            if has_account(&repo.host, cx) {
                dispatch_in_main_window(OpenPullRequest { repo, number }, cx);
            } else {
                github_status::open_web(url, cx);
            }
        }
        Link::Issue(number) => {
            let owned = url.to_owned();
            let opened = in_main_window(cx, move |window, cx| {
                links::open(&owned, window, cx);
            });
            if !opened {
                if has_account(&repo.host, cx) {
                    dispatch_in_main_window(OpenIssue { repo, number }, cx);
                } else {
                    github_status::open_web(url, cx);
                }
            }
        }
        Link::Run { run, job } => {
            let owned = url.to_owned();
            let opened = in_main_window(cx, move |window, cx| {
                links::open(&owned, window, cx);
            });
            if !opened {
                if has_account(&repo.host, cx) {
                    dispatch_in_main_window(
                        OpenRun {
                            repo,
                            run_id: run,
                            job_id: job,
                        },
                        cx,
                    );
                } else {
                    github_status::open_web(url, cx);
                }
            }
        }
        Link::Commit(sha) => route_commit_url(&repo, sha, url, cx),
        Link::Blob { rest, line } => route_blob_url(&repo, &rest, line, url, cx),
        Link::Tree(rest) => route_tree_url(&repo, &rest, url, cx),
    }
}

/// Opens `/commit/<sha>` in History when a matching local clone is open, else in the browser.
fn route_commit_url(repo: &RemoteRepo, sha: String, url: &str, cx: &mut App) {
    let Some(model) = find_local_clone(repo, cx) else {
        github_status::open_web(url, cx);
        return;
    };
    let id = model.read(cx).id;
    let repository = model.read(cx).repository().cloned();
    let repo_path = model.read(cx).path().to_owned();
    let options = AppState::global(cx)
        .workspace
        .read(cx)
        .services()
        .options
        .clone();
    let fallback_url = url.to_owned();
    let resolve = cx.background_spawn(async move {
        let repository = match repository {
            Some(repository) => repository,
            None => std::sync::Arc::new(Repository::discover_with(&repo_path, options).ok()?),
        };
        repository.resolve_commit(&sha).ok().flatten()
    });
    let task = cx.spawn(async move |cx| {
        let oid = resolve.await;
        cx.update(|cx| match oid {
            Some(oid) => {
                let workspace = AppState::global(cx).workspace.clone();
                workspace.update(cx, |workspace, cx| workspace.activate(id, cx));
                dispatch_in_main_window(ShowCommit { oid }, cx);
            }
            None => github_status::open_web(&fallback_url, cx),
        });
    });
    cx.default_global::<RouteState>().task = Some(task);
}

/// Opens `/blob/<ref>/<path>#L<n>` in the Code screen of the matching local clone, else in the
/// browser.
fn route_blob_url(repo: &RemoteRepo, rest: &str, line: Option<u32>, url: &str, cx: &mut App) {
    let Some(model) = find_local_clone(repo, cx) else {
        github_status::open_web(url, cx);
        return;
    };
    let (id, repo_path, known_refs) = clone_refs(&model, cx);
    let (rev, raw_path) = goto_url::split_ref(rest, |candidate| {
        known_refs.iter().any(|name| name == candidate)
    });
    let Some(path) = goto_url::repository_path(raw_path) else {
        github_status::open_web(url, cx);
        return;
    };
    let workspace = AppState::global(cx).workspace.clone();
    workspace.update(cx, |workspace, cx| workspace.activate(id, cx));
    open_code_file(repo_path, Some(rev.to_owned()), path, line, cx);
}

/// Opens `/tree/<ref>[/<dir>]` in the Code screen of the matching local clone, else in the
/// browser.
fn route_tree_url(repo: &RemoteRepo, rest: &str, url: &str, cx: &mut App) {
    let Some(model) = find_local_clone(repo, cx) else {
        github_status::open_web(url, cx);
        return;
    };
    let (id, repo_path, known_refs) = clone_refs(&model, cx);
    let (rev, raw_path) = goto_url::split_ref(rest, |candidate| {
        known_refs.iter().any(|name| name == candidate)
    });
    let path = if raw_path.is_empty() {
        String::new()
    } else {
        let Some(clean) = goto_url::repository_path(raw_path) else {
            github_status::open_web(url, cx);
            return;
        };
        clean
    };
    let workspace = AppState::global(cx).workspace.clone();
    workspace.update(cx, |workspace, cx| workspace.activate(id, cx));
    open_code_file(repo_path, Some(rev.to_owned()), path, None, cx);
}

/// Opens a file or directory in the Code screen (`browse::OpenCode`).
fn open_code_file(
    repo_path: PathBuf,
    rev: Option<String>,
    path: String,
    line: Option<u32>,
    cx: &mut App,
) {
    dispatch_in_main_window(
        crate::browse::OpenCode {
            repo_path,
            rev,
            path: bstr::BString::from(path),
            line,
        },
        cx,
    );
}

/// A loaded repository matched in memory against a path.
struct MatchedRepo {
    id: RepoId,
    repo_path: PathBuf,
    /// Relative path inside the repository using `/` separators, or `None` for the root itself.
    relative: Option<String>,
}

/// Finds the loaded repository with the longest path matching or containing `path`, in memory.
fn match_loaded_repository(path: &Path, cx: &App) -> Option<MatchedRepo> {
    let workspace = AppState::global(cx).workspace.read(cx);
    let mut best: Option<(usize, MatchedRepo)> = None;
    for model in workspace.repositories() {
        let model = model.read(cx);
        let repo_path = normalize_path(model.path());
        let Ok(stripped) = path.strip_prefix(&repo_path) else {
            continue;
        };
        let depth = repo_path.as_os_str().len();
        if best
            .as_ref()
            .is_some_and(|(best_depth, _)| *best_depth >= depth)
        {
            continue;
        }
        let relative = if stripped.as_os_str().is_empty() {
            None
        } else {
            Some(
                stripped
                    .components()
                    .map(|component| component.as_os_str().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("/"),
            )
        };
        best = Some((
            depth,
            MatchedRepo {
                id: model.id,
                repo_path,
                relative,
            },
        ));
    }
    best.map(|(_, matched)| matched)
}

/// The loaded repository and its GitHub remote for `cwd` (or the active repository when `cwd`
/// is `None`), read from memory without touching disk.
fn remote_for_cwd(cwd: Option<&Path>, cx: &App) -> Option<(RepoId, RemoteRepo)> {
    let workspace = AppState::global(cx).workspace.read(cx);
    let model = match cwd {
        Some(cwd) => {
            let matched = match_loaded_repository(&normalize_path(cwd), cx)?;
            workspace.repository(matched.id, cx)?
        }
        None => workspace.active(cx)?,
    };
    let model = model.read(cx);
    let remote = model
        .snapshot()
        .and_then(|snapshot| github_remote(&snapshot.remotes))?;
    Some((model.id, remote))
}

/// Finds a loaded repository whose GitHub remote matches `target` (host, owner and name,
/// ignoring ASCII case). Prefers the active repository when more than one clone matches.
pub(crate) fn find_local_clone(target: &RemoteRepo, cx: &App) -> Option<Entity<RepositoryModel>> {
    let workspace = AppState::global(cx).workspace.read(cx);
    let matches = |model: &Entity<RepositoryModel>| {
        model
            .read(cx)
            .snapshot()
            .and_then(|snapshot| github_remote(&snapshot.remotes))
            .is_some_and(|remote| same_remote(&remote, target))
    };
    if let Some(active) = workspace.active(cx)
        && matches(active)
    {
        return Some(active.clone());
    }
    workspace
        .repositories()
        .iter()
        .find(|model| matches(model))
        .cloned()
}

/// The GitHub remote of a listed repository that is `owner/name` (ASCII case ignored), read
/// from memory: what `owner/name#12` typed into "Open GitHub URL…" means. The active
/// repository wins when several hosts have a repository of that name.
pub(crate) fn known_remote(owner: &str, name: &str, cx: &App) -> Option<RemoteRepo> {
    let workspace = AppState::global(cx).workspace.read(cx);
    let remote_of = |model: &Entity<RepositoryModel>| {
        model
            .read(cx)
            .snapshot()
            .and_then(|snapshot| github_remote(&snapshot.remotes))
            .filter(|remote| {
                remote.owner.eq_ignore_ascii_case(owner) && remote.name.eq_ignore_ascii_case(name)
            })
    };
    workspace
        .active(cx)
        .and_then(remote_of)
        .or_else(|| workspace.repositories().iter().find_map(remote_of))
}

/// Whether two [`RemoteRepo`] values refer to the same hosted repository.
pub(crate) fn same_remote(a: &RemoteRepo, b: &RemoteRepo) -> bool {
    a.host.eq_ignore_ascii_case(&b.host)
        && a.owner.eq_ignore_ascii_case(&b.owner)
        && a.name.eq_ignore_ascii_case(&b.name)
}

/// The id, working folder and known local/tag ref names of `model`, for splitting `/blob/` and
/// `/tree/` URLs whose ref contains `/`.
fn clone_refs(model: &Entity<RepositoryModel>, cx: &App) -> (RepoId, PathBuf, Vec<String>) {
    let model = model.read(cx);
    let mut names = Vec::new();
    if let Some(snapshot) = model.snapshot() {
        for branch in snapshot.branches.iter() {
            let name = branch.name.to_string();
            names.push(name);
        }
        for tag in snapshot.tags.iter() {
            names.push(tag.name.to_string());
        }
    }
    (model.id, model.path().to_owned(), names)
}

/// Whether the session has a signed-in account for `host`.
fn has_account(host: &str, cx: &App) -> bool {
    AppState::global(cx)
        .session
        .read(cx)
        .account_for_host(host)
        .is_some()
}

/// The path of `file` relative to `repo_path` with `/` separators.
fn relative_git_path(repo_path: &Path, file: &Path) -> Option<String> {
    let stripped = normalize_path(file)
        .strip_prefix(normalize_path(repo_path))
        .ok()?
        .to_path_buf();
    let rel = stripped
        .components()
        .map(|component| component.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/");
    (!rel.is_empty()).then_some(rel)
}

/// `path` without `.` components, trailing slashes or `..` (each takes back the component
/// before it; [`super::parse::normalize`]), so path comparisons match and a path that climbs
/// out of a repository (`<repo>/../other`) is never taken for one inside it.
fn normalize_path(path: &Path) -> PathBuf {
    super::parse::normalize(path)
}
