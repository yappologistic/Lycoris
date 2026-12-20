//! The application's models and the services under them, created once at startup.
//!
//! [`AppState`] is a GPUI global holding the long-lived entities every screen reads: the
//! workspace (repositories), the notice centre, the task centre, the GitHub session, the
//! settings, the sync service and the GitHub platform ([`GitHubContext`]: cache, write queue,
//! window activity). [`crate::init`] builds it from [`AppServices`]: `main`
//! passes [`AppServices::desktop`] (the Secret Service, HTTPS, the `gh` CLI, the user's git
//! configuration, the file watcher); tests pass a `MemoryStore`, a `ReplayTransport` and a
//! hermetic `GitEnv` over `Paths::under(tempdir)`, so they never touch the real keyring,
//! network or home directory.
//!
//! # Failure
//!
//! An app database SQLite reads as damaged is set aside and a new one started in its place
//! (the GitHub cache too, without a notice: it only costs refetching); an app database that
//! cannot be opened for another reason falls back to a session-only one
//! in the temporary directory, an HTTP client that cannot start leaves GitHub offline, and a
//! watcher that cannot start leaves refreshing to window focus and finished jobs. Each
//! fallback is posted as a notice once the notice centre exists. Only a temporary directory
//! that cannot hold a database either stops the app ([`AppServices::desktop`] fails).
//!
//! # Images
//!
//! [`AppState::new`] also gives GPUI its HTTP client: an [`AvatarClient`] over
//! [`AppServices::images`] (the same transport as GitHub's on the desktop), caching in the
//! GitHub cache's avatar directory. GPUI fetches nothing without
//! one, so every `img` with an avatar URL would fail to load. Its host allow-list
//! (`AvatarHosts`) follows the session's accounts.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use gpui::{AnyWindowHandle, App, AppContext as _, Entity, Global, WeakEntity};
use lycoris_git::{GitEnv, Repository, RepositoryOptions};
use lycoris_github::{HttpTransport, Request, Response, Scheduler, Transport, TransportError};
use lycoris_state::{
    AvatarClient, Capabilities, FsWatcher, GhCli, GhCliCommand, GitHubContext, GitHubWrites,
    NewNotice, NoticeCenter, Services, Session, SessionServices, SettingsModel, SyncService,
    TaskCenter, WindowActivity, Workspace,
};
use lycoris_store::{CacheDb, DataDb, KeyringStore, Paths, SecretStore, StoreError};

use crate::Shell;

/// What the application's models are built over.
pub struct AppServices {
    /// The user's directories; `None` when there is no home directory. Settings and the
    /// keymap are then defaults and are not saved, and credential sockets go to each
    /// repository's git directory.
    pub paths: Option<Paths>,
    /// The app database: the repository list and the undo history.
    pub data: Arc<DataDb>,
    /// The GitHub cache.
    pub cache: Arc<CacheDb>,
    /// Where account tokens are kept.
    pub secrets: Arc<dyn SecretStore>,
    /// How requests reach GitHub.
    pub transport: Arc<dyn Transport>,
    /// How avatar images are fetched (GPUI's HTTP client, see the module docs): the same
    /// transport as `transport` on the desktop; tests keep it apart so their GitHub
    /// exchanges stay exact.
    pub images: Arc<dyn Transport>,
    /// How to ask the GitHub CLI for its token.
    pub gh: Arc<dyn GhCli>,
    /// The git environment every repository opens with.
    pub options: RepositoryOptions,
    /// The file watcher, when it started.
    pub watcher: Option<FsWatcher>,
    /// Problems met while preparing the services, posted once the notice centre exists.
    pub problems: Vec<NewNotice>,
}

impl std::fmt::Debug for AppServices {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppServices")
            .field("paths", &self.paths)
            .field("data", &self.data.path())
            .field("cache", &self.cache.path())
            .field("watcher", &self.watcher.is_some())
            .field("problems", &self.problems.len())
            .finish_non_exhaustive()
    }
}

impl AppServices {
    /// The services of the desktop app over `paths`: the Secret Service, HTTPS, the `gh` CLI,
    /// the user's git configuration and the file watcher. Opens (and migrates) both databases,
    /// so call it before the event loop runs. Fails only when not even the temporary
    /// directory can hold the app database.
    pub fn desktop(paths: Option<Paths>) -> Result<AppServices, StoreError> {
        let mut problems = Vec::new();
        let paths = paths.map(with_private_runtime);
        // Session-only files for whatever cannot live in the user's directories, made on
        // first need in a fresh private directory: a predictable name in the shared temporary
        // directory could be created first by another local user.
        let mut session: Option<Paths> = None;
        let mut session_paths = || -> Result<Paths, StoreError> {
            if let Some(paths) = &session {
                return Ok(paths.clone());
            }
            let paths = Paths::session(&std::env::temp_dir())?;
            session = Some(paths.clone());
            Ok(paths)
        };
        let data = match paths
            .as_ref()
            .and_then(|paths| open_data(paths, &mut problems))
        {
            Some(data) => data,
            None => DataDb::open(&session_paths()?)?,
        };
        // A damaged cache is set aside and a new one started in its place (it only costs
        // refetching), so it says nothing; keeping it would leave every launch session-only.
        let cache = match paths.as_ref().map(CacheDb::open_or_set_aside) {
            Some(Ok((cache, _))) => cache,
            other => {
                if let Some(Err(error)) = other {
                    // The cache is disposable: a fresh one only costs refetching.
                    tracing::warn!(%error, "GitHub cache unavailable; using a session-only one");
                }
                CacheDb::open(&session_paths()?)?
            }
        };
        let transport: Arc<dyn Transport> = match HttpTransport::new() {
            // Every GitHub request is paced per host and held back while rate-limited.
            Ok(transport) => {
                let clock = Arc::new(transport.clock());
                Arc::new(Scheduler::new(Arc::new(transport), clock))
            }
            Err(error) => {
                problems.push(
                    NewNotice::error("Couldn't start the network client; GitHub is unavailable")
                        .caused_by(&error),
                );
                Arc::new(NoNetwork)
            }
        };
        let watcher = match FsWatcher::start() {
            Ok(watcher) => Some(watcher),
            Err(error) => {
                // Repositories still refresh on focus and after every job.
                tracing::warn!(%error, "file watcher unavailable");
                None
            }
        };
        Ok(AppServices {
            paths,
            data: Arc::new(data),
            cache: Arc::new(cache),
            secrets: Arc::new(KeyringStore::new()),
            images: transport.clone(),
            transport,
            gh: Arc::new(GhCliCommand),
            options: RepositoryOptions {
                env: desktop_git_env(),
                ..RepositoryOptions::default()
            },
            watcher,
            problems,
        })
    }
}

/// The transport when the HTTP client could not start: every request fails to connect, so
/// the session reports GitHub as offline.
#[derive(Debug)]
struct NoNetwork;

impl Transport for NoNetwork {
    fn send(&self, _: Request) -> BoxFuture<'static, Result<Response, TransportError>> {
        futures::future::ready(Err(TransportError::Connect(
            "the network client could not start".into(),
        )))
        .boxed()
    }
}

/// The application's long-lived models. A GPUI global installed by [`crate::init`]; read it
/// with [`AppState::global`].
pub struct AppState {
    /// The repositories and which one is active.
    pub workspace: Entity<Workspace>,
    /// Every user-facing outcome: toasts, banners, inline messages.
    pub notices: Entity<NoticeCenter>,
    /// Running and finished jobs.
    pub tasks: Entity<TaskCenter>,
    /// GitHub accounts and git credentials.
    pub session: Entity<Session>,
    /// `settings.toml`.
    pub settings: Entity<SettingsModel>,
    /// The current branch's pull request and checks.
    pub sync: Entity<SyncService>,
    /// Cached GitHub data (the user's repository list for the clone dialog).
    pub cache: Arc<CacheDb>,
    /// What GitHub screens build on: the session, the cache, the write queue and the window's
    /// activity (the shell reports focus and visibility to it).
    pub github: GitHubContext,
    /// The user's directories, when there are any.
    pub paths: Option<Paths>,
    /// Unsent composer text: comments, replies, review summaries, new items and commit
    /// messages, kept across item switches and restarts.
    pub drafts: Entity<lycoris_state::DraftStore>,
    /// The main window and its shell, once it has opened.
    main_window: Option<(AnyWindowHandle, WeakEntity<Shell>)>,
}

impl Global for AppState {}

impl std::fmt::Debug for AppState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppState")
            .field("paths", &self.paths)
            .field(
                "main_window",
                &self.main_window.as_ref().map(|(window, _)| window),
            )
            .finish_non_exhaustive()
    }
}

impl AppState {
    /// Builds every model over `services`, installs the avatar-loading HTTP client (module
    /// docs), posts the problems met while preparing them, and starts loading the repository
    /// list and the stored GitHub accounts in the background.
    pub fn new(services: AppServices, cx: &mut App) -> AppState {
        let AppServices {
            paths,
            data,
            cache,
            secrets,
            transport,
            images,
            gh,
            options,
            watcher,
            problems,
        } = services;
        let notices = cx.new(|_| NoticeCenter::new());
        notices.update(cx, |notices, cx| {
            for problem in problems {
                notices.post(problem, cx);
            }
        });
        let tasks = cx.new(|_| TaskCenter::new());
        // Avatars load through GPUI's HTTP client, over `images` (on the desktop the same
        // paced transport as every other request).
        // Avatars load from GitHub's avatar host and the hosts of the accounts added
        // (`AvatarHosts`, following the session below).
        let avatar_hosts = lycoris_state::AvatarHosts::default();
        cx.set_http_client(Arc::new(
            AvatarClient::new(images, cache.avatar_dir().to_owned()).hosts(avatar_hosts.clone()),
        ));
        // Decoded, they stay within one budget wherever they are drawn.
        crate::avatar_images::images(cx);
        let settings = cx.new(|cx| SettingsModel::load(paths.clone(), notices.clone(), cx));
        let session = cx.new(|cx| {
            let services = SessionServices {
                secrets,
                transport,
                gh,
            };
            let mut session = Session::new(services, notices.clone(), cx);
            session.discover(cx);
            session
        });
        avatar_hosts.follow(&session, cx).detach();
        let sync = cx.new(|cx| SyncService::new(session.clone(), cache.clone(), cx));
        let writes = cx.new(|cx| {
            let mut writes = GitHubWrites::new(session.clone(), data.clone());
            writes.load(cx);
            writes
        });
        let github = GitHubContext {
            session: session.clone(),
            cache: cache.clone(),
            writes,
            activity: cx.new(|_| WindowActivity::new()),
            capabilities: cx.new(|_| Capabilities::new()),
        };
        // Cache eviction (old responses, closed items' details, logs over budget) runs
        // once at start, off the UI thread, and daily after (`maintenance::evict_cache_daily`);
        // a failure only leaves old rows behind.
        let evicting = cache.clone();
        cx.background_spawn(async move {
            match evicting.evict(chrono::Utc::now()) {
                Ok(evicted) => tracing::debug!(?evicted, "evicted old GitHub cache entries"),
                Err(error) => tracing::warn!(%error, "could not evict old GitHub cache entries"),
            }
        })
        .detach();
        let drafts = cx.new(|cx| lycoris_state::DraftStore::new(data.clone(), cx));
        let workspace = cx.new(|cx| {
            let services = Services {
                db: data,
                options,
                watcher,
                tasks: tasks.clone(),
                notices: notices.clone(),
            };
            Workspace::new(services, cx)
        });
        AppState {
            workspace,
            notices,
            tasks,
            session,
            settings,
            sync,
            cache,
            github,
            paths,
            drafts,
            main_window: None,
        }
    }

    /// The installed state.
    ///
    /// # Panics
    ///
    /// When called before [`crate::init`].
    pub fn global(cx: &App) -> &AppState {
        cx.global::<AppState>()
    }

    /// Where credential sockets go: `$XDG_RUNTIME_DIR/lycoris`, else the private `cache/run`
    /// (`with_private_runtime`); `None` only when neither exists.
    pub fn runtime_dir(&self) -> Option<&Path> {
        self.paths
            .as_ref()
            .and_then(|paths| paths.runtime.as_deref())
    }

    /// Where a network job for `repository` keeps its credential socket: the runtime
    /// directory, else the repository's git directory.
    pub fn scratch_dir(&self, repository: &Repository) -> PathBuf {
        scratch_dir(self.runtime_dir(), repository)
    }

    /// The main window, once its shell exists.
    pub fn main_window(&self) -> Option<AnyWindowHandle> {
        self.main_window.as_ref().map(|(window, _)| *window)
    }

    /// The main window's shell, while it lives.
    pub fn shell(&self) -> Option<Entity<Shell>> {
        self.main_window
            .as_ref()
            .and_then(|(_, shell)| shell.upgrade())
    }

    /// Records the main window; [`Shell::new`] calls it.
    pub(crate) fn set_main_window(window: AnyWindowHandle, shell: WeakEntity<Shell>, cx: &mut App) {
        if cx.has_global::<AppState>() {
            cx.global_mut::<AppState>().main_window = Some((window, shell));
        }
    }
}

/// `paths` with a private directory for credential sockets: `$XDG_RUNTIME_DIR`'s when the
/// session has one, else `cache/run` under the user's own cache directory, created `0700`.
/// Without it a session with no runtime directory (a bare X11 session) would share
/// `/tmp/lycoris` with every other user of the machine, where another user's directory of
/// that name stops clone and publish. When `cache/run` cannot be created the
/// runtime directory stays unset, and network jobs use the repository's git directory.
pub(crate) fn with_private_runtime(mut paths: Paths) -> Paths {
    if paths.runtime.is_none() {
        let run = paths.cache.join("run");
        match lycoris_store::create_private_dir(&run) {
            Ok(()) => paths.runtime = Some(run),
            Err(error) => tracing::warn!(%error, "no private directory for credential sockets"),
        }
    }
    paths
}

/// `runtime_dir`, else `repository`'s git directory: where a credential socket may go.
pub(crate) fn scratch_dir(runtime_dir: Option<&Path>, repository: &Repository) -> PathBuf {
    runtime_dir.map_or_else(|| repository.layout().git_dir.clone(), Path::to_path_buf)
}

/// The git environment of the desktop app: the user's, over their login shell's environment,
/// whose read starts now on a background thread.
fn desktop_git_env() -> GitEnv {
    match lycoris_git::LoginShell::of_user() {
        Some(shell) => {
            shell.warm();
            GitEnv::user().with_login_shell(shell)
        }
        None => GitEnv::user(),
    }
}

/// Opens the app database in the data directory. A file SQLite reads as damaged is set aside
/// and a new database started in its place, and that is said once: before, the
/// damaged file stayed and every launch ran on a session-only database. Any other failure is
/// said as well and gives `None`, so the caller falls back to a session-only database.
fn open_data(paths: &Paths, problems: &mut Vec<NewNotice>) -> Option<DataDb> {
    match DataDb::open_or_set_aside(paths) {
        Ok((data, None)) => Some(data),
        Ok((data, Some(aside))) => {
            problems.push(
                NewNotice::warning("The app database was damaged, so Lycoris started a new one")
                    .detail(format!(
                        "The damaged file was kept as {}. Add your repositories again.",
                        aside.display()
                    )),
            );
            Some(data)
        }
        Err(error) => {
            problems.push(
                NewNotice::error(
                    "Couldn't open the app database; repositories added now won't be kept",
                )
                .caused_by(&error),
            );
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    #[test]
    fn without_a_runtime_directory_sockets_go_to_a_private_one_in_the_cache() {
        let root = tempfile::tempdir().unwrap();
        let mut paths = Paths::under(root.path());
        paths.runtime = None;
        let paths = with_private_runtime(paths);
        let run = root.path().join("cache").join("run");
        assert_eq!(paths.runtime.as_deref(), Some(run.as_path()));
        let mode = std::fs::metadata(&run).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700, "only the user may enter it");
    }

    #[test]
    fn the_sessions_runtime_directory_is_kept() {
        let root = tempfile::tempdir().unwrap();
        let paths = with_private_runtime(Paths::under(root.path()));
        assert_eq!(paths.runtime, Some(root.path().join("runtime")));
        assert!(!root.path().join("cache").join("run").exists());
    }

    #[test]
    fn a_damaged_app_database_is_replaced_and_said_once() {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::under(root.path());
        let file = paths.data_db_file();
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, vec![b'x'; 8192]).unwrap();

        let mut problems = Vec::new();
        let data = open_data(&paths, &mut problems).expect("a new database in the data directory");
        assert_eq!(data.path(), file.as_path(), "not a session-only one");
        assert_eq!(problems.len(), 1);
        let said = format!("{:?}", problems[0]);
        assert!(
            said.contains("started a new one") && said.contains(".bad-"),
            "{said}"
        );
        drop(data);

        let mut again = Vec::new();
        assert!(open_data(&paths, &mut again).is_some());
        assert!(again.is_empty(), "said only once: {again:?}");
    }
}
