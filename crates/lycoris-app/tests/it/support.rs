//! Shared setup: a real `Paths` tree in a temporary directory, test services (in-memory
//! secrets, a replay transport, a hermetic git environment), an opened shell, and
//! [`TestApp`], a window over a fixture repository.
//!
//! **Strict replay in every app test.** A `#[gpui::test]` app never drops the services it was
//! given, so a `ReplayTransport`'s own drop check never runs here. [`test_services`], which
//! every app test goes through, therefore arms [`StrictReplayAtEnd`]: when the test ends,
//! every replay transport the test created that is still alive must have served all its
//! exchanges and met no unexpected request, unless it opted out with a reason
//! (`allow_unmatched`, `allow_unused`). That hook fires from the `#[gpui::test]` teardown; a
//! plain `#[test]` that builds its own dispatcher (no teardown drains it) holds a
//! [`ReplayCheckOnDrop`] instead.

use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Wake, Waker};
use std::time::Duration;

use gpui::{App, Entity, Global, TestAppContext, VisualTestContext};
use lycoris_app::{AppServices, AppState, Shell};
use lycoris_git::{GitEnv, RepositoryOptions};
use lycoris_github::ReplayTransport;
use lycoris_state::{GhCli, NoticeCenter, RepositoryModel};
use lycoris_store::{CacheDb, DataDb, MemoryStore, Paths};
use lycoris_testkit::TestRepo;
use tempfile::TempDir;

/// A temporary XDG tree. Keep it alive for the test: dropping it deletes the files.
pub(crate) struct Dirs {
    root: TempDir,
    pub(crate) paths: Paths,
}

impl Dirs {
    pub(crate) fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::under(root.path());
        Self { root, paths }
    }

    /// A home directory for the hermetic git environment (its `.gitconfig` need not exist).
    pub(crate) fn home(&self) -> std::path::PathBuf {
        let home = self.root.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        home
    }

    /// Writes the user keymap file.
    pub(crate) fn write_keymap(&self, text: &str) {
        let path = self.paths.keymap_file();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    /// Writes the settings file as raw text.
    pub(crate) fn write_settings(&self, text: &str) {
        let path = self.paths.settings_file();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
}

/// A `gh` that is never signed in.
#[derive(Debug)]
struct NoGh;

impl GhCli for NoGh {
    fn token(&self, _host: &str) -> Option<lycoris_github::Secret> {
        None
    }
}

/// Keeps a test's scratch directories alive as long as its app.
#[derive(Default)]
struct Scratch(Vec<TempDir>);

impl Global for Scratch {}

/// A temporary directory that lives as long as the test's app.
fn scratch_dir(cx: &mut App) -> std::path::PathBuf {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().to_owned();
    cx.default_global::<Scratch>().0.push(dir);
    path
}

/// Runs [`ReplayTransport::assert_live_strict`] when the test ends.
///
/// [`test_services`] polls a scheduler timer set [`NEVER`] with this as the waker, and keeps
/// the timer. The `#[gpui::test]` teardown drops every pending timer
/// (`TestDispatcher::drain_tasks`), which wakes this waker from plain scheduler code inside
/// the harness's `catch_unwind`, so a failed check fails that test. (Not a guard dropped with a
/// task: a panic while a task's future is dropped aborts the process.) Skipped while the test
/// is already failing.
///
/// The test clock can jump to the next timer when nothing else can run, so the timer may also
/// fire before the test ends. The waker tells the two apart by the clock (`deadline`): a timer
/// that fired fails the test with what happened instead of checking half a test.
struct StrictReplayAtEnd {
    /// The test clock's present (the scheduler's `now`).
    now: Box<dyn Fn() -> std::time::Instant + Send + Sync>,
    deadline: std::time::Instant,
}

impl Wake for StrictReplayAtEnd {
    fn wake(self: Arc<Self>) {
        if std::thread::panicking() {
            return;
        }
        assert!(
            (self.now)() < self.deadline,
            "the end-of-test replay check's timer fired during the test: the test clock jumped \
             past it, so the check cannot run at the end"
        );
        ReplayTransport::assert_live_strict();
    }
}

/// Runs [`ReplayTransport::assert_live_strict`] when dropped, for a plain `#[test]` that builds
/// its own `TestDispatcher`: nothing drains that dispatcher, so [`StrictReplayAtEnd`] never
/// fires there. Hold it in a local for the whole test (`let (cx, _check) = …`), not in a task.
/// Skipped while the test is already failing.
pub(crate) struct ReplayCheckOnDrop;

impl Drop for ReplayCheckOnDrop {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            ReplayTransport::assert_live_strict();
        }
    }
}

/// Far enough that no test's clock reaches it by advancing.
const NEVER: Duration = Duration::from_hours(100 * 365 * 24);

/// The armed [`StrictReplayAtEnd`] timers of a test's app: kept so that only the teardown
/// ends them.
#[derive(Default)]
struct StrictReplayTimers(Vec<Pin<Box<dyn Future<Output = ()>>>>);

impl Global for StrictReplayTimers {}

/// Arms [`StrictReplayAtEnd`] for the test running `cx`.
fn check_replay_at_end(cx: &mut App) {
    let executor = cx.background_executor().scheduler_executor();
    let deadline = executor.now() + NEVER;
    let mut timer: Pin<Box<dyn Future<Output = ()>>> = Box::pin(executor.timer(NEVER));
    let waker = Waker::from(Arc::new(StrictReplayAtEnd {
        now: Box::new(move || executor.now()),
        deadline,
    }));
    let armed = timer
        .as_mut()
        .poll(&mut Context::from_waker(&waker))
        .is_pending();
    assert!(armed, "the end-of-test replay check is armed");
    cx.default_global::<StrictReplayTimers>().0.push(timer);
}

/// Services that never leave the test: databases under `paths` (or a scratch directory when
/// `None`), in-memory secrets, a replay transport with no exchanges (and another for avatar
/// images, which then show initials), no `gh` session, git
/// configured only by `home` (a scratch directory when `None`), and no file watcher.
pub(crate) fn test_services(
    paths: Option<Paths>,
    home: Option<&Path>,
    cx: &mut App,
) -> AppServices {
    let databases = match &paths {
        Some(paths) => paths.clone(),
        None => Paths::under(&scratch_dir(cx)),
    };
    let home = home.map_or_else(|| scratch_dir(cx), Path::to_owned);
    check_replay_at_end(cx);
    let images = Arc::new(ReplayTransport::new(Vec::new()));
    // Intentional: default test image transport serves no avatars so tests render deterministic initials.
    images.allow_unmatched("default test image transport serves no avatars so tests draw initials");
    AppServices {
        paths,
        data: Arc::new(DataDb::open(&databases).unwrap()),
        cache: Arc::new(CacheDb::open(&databases).unwrap()),
        secrets: Arc::new(MemoryStore::new()),
        transport: Arc::new(ReplayTransport::from_json(r#"{ "exchanges": [] }"#).unwrap()),
        images,
        gh: Arc::new(NoGh),
        options: RepositoryOptions {
            env: GitEnv::hermetic(&home),
            ..RepositoryOptions::default()
        },
        watcher: None,
        problems: Vec::new(),
    }
}

/// Initializes the app with test services over `paths` (see [`test_services`]).
pub(crate) fn init_app(paths: Option<Paths>, cx: &mut App) {
    let services = test_services(paths, None, cx);
    lycoris_app::init(services, cx);
}

/// Initializes the app with `paths` and opens the shell in a test window.
pub(crate) fn open_shell(
    paths: Option<Paths>,
    cx: &mut TestAppContext,
) -> (Entity<Shell>, &mut VisualTestContext) {
    cx.update(|cx| init_app(paths, cx));
    let (shell, cx) = cx.add_window_view(Shell::new);
    cx.run_until_parked();
    (shell, cx)
}

/// A main window over the full application state, optionally with one fixture repository
/// listed and active. Keep it alive for the test.
pub(crate) struct TestApp {
    pub(crate) dirs: Dirs,
    /// The repository listed in the app database, when the test has one.
    pub(crate) repo: Option<TestRepo>,
    pub(crate) shell: Entity<Shell>,
}

impl TestApp {
    /// A first run: empty data directory, no repository.
    pub(crate) fn new(cx: &mut TestAppContext) -> (TestApp, &mut VisualTestContext) {
        Self::open(Dirs::new(), None, cx)
    }

    /// A repository built by `script` (testkit script syntax), listed as the most recently
    /// opened, so the workspace activates it once the list loads. git runs with the
    /// repository's hermetic home.
    pub(crate) fn with_repo<'a>(
        script: &str,
        cx: &'a mut TestAppContext,
    ) -> (TestApp, &'a mut VisualTestContext) {
        Self::open(Dirs::new(), Some(TestRepo::script(script)), cx)
    }

    /// Like [`TestApp::with_repo`] over a repository the test built.
    pub(crate) fn with(
        repo: TestRepo,
        cx: &mut TestAppContext,
    ) -> (TestApp, &mut VisualTestContext) {
        Self::open(Dirs::new(), Some(repo), cx)
    }

    fn open(
        dirs: Dirs,
        repo: Option<TestRepo>,
        cx: &mut TestAppContext,
    ) -> (TestApp, &mut VisualTestContext) {
        let paths = dirs.paths.clone();
        let home = repo
            .as_ref()
            .map_or_else(|| dirs.home(), |repo| repo.home().to_owned());
        cx.update(|cx| {
            let services = test_services(Some(paths), Some(&home), cx);
            if let Some(repo) = &repo {
                let id = services
                    .data
                    .add_repo(repo.path(), chrono::Utc::now())
                    .unwrap();
                services.data.mark_opened(id, chrono::Utc::now()).unwrap();
            }
            lycoris_app::init(services, cx);
        });
        let (shell, cx) = cx.add_window_view(Shell::new);
        cx.run_until_parked();
        (TestApp { dirs, repo, shell }, cx)
    }

    /// The fixture repository.
    pub(crate) fn repo(&self) -> &TestRepo {
        self.repo.as_ref().expect("built with a repository")
    }
}

/// Reads the application state.
pub(crate) fn app_state<R>(
    cx: &mut VisualTestContext,
    read: impl FnOnce(&AppState, &App) -> R,
) -> R {
    cx.update(|_, cx| read(AppState::global(cx), cx))
}

/// The notice centre.
pub(crate) fn notices(cx: &mut VisualTestContext) -> Entity<NoticeCenter> {
    app_state(cx, |state, _| state.notices.clone())
}

/// The active repository's model.
pub(crate) fn active_model(cx: &mut VisualTestContext) -> Option<Entity<RepositoryModel>> {
    app_state(cx, |state, cx| state.workspace.read(cx).active(cx).cloned())
}

/// Every write to GitHub so far with how often `path` was read after it, before the next write.
///
/// Each confirmed write starts a read of what it changed and drops one still running, which may
/// predate it. So of two writes confirmed close together the first can go without a read of its
/// own, depending on the order the tasks run in; the last one never does. The app sends writes a
/// second apart; the replayed answers come at once.
pub(crate) fn reads_after_writes(transport: &ReplayTransport, path: &str) -> Vec<(String, usize)> {
    let mut writes: Vec<(String, usize)> = Vec::new();
    for request in transport.requests() {
        let (method, asked) = (request.method().as_str(), request.url().path());
        if method != "GET" && asked != "/graphql" {
            writes.push((format!("{method} {asked}"), 0));
        } else if asked == path
            && let Some((_, reads)) = writes.last_mut()
        {
            *reads += 1;
        }
    }
    writes
}

/// Double-clicks at `position`, with the app idle again before the second click.
pub(crate) fn double_click_at(position: gpui::Point<gpui::Pixels>, cx: &mut VisualTestContext) {
    let (button, modifiers) = (gpui::MouseButton::Left, gpui::Modifiers::none());
    for click_count in [1, 2] {
        cx.simulate_event(gpui::MouseDownEvent {
            position,
            modifiers,
            button,
            click_count,
            first_mouse: false,
        });
        cx.simulate_event(gpui::MouseUpEvent {
            position,
            modifiers,
            button,
            click_count,
        });
        cx.run_until_parked();
    }
}

/// [`double_click_at`] the centre of what is drawn as `selector`.
pub(crate) fn double_click(selector: &'static str, cx: &mut VisualTestContext) {
    let bounds = cx.debug_bounds(selector);
    let bounds = bounds.unwrap_or_else(|| panic!("`{selector}` is drawn"));
    double_click_at(bounds.center(), cx);
}
