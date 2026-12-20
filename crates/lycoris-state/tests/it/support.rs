//! Shared test helpers.

use std::io;
use std::sync::Arc;

use gpui::AppContext as _;
use lycoris_store::Paths;
use parking_lot::Mutex;

/// A temporary directory with the app's directories under it (`Paths::under`). Keep the
/// `TempDir` alive for the test's duration.
pub(crate) fn temp_paths() -> (tempfile::TempDir, Paths) {
    let root = tempfile::tempdir().unwrap();
    let paths = Paths::under(root.path());
    (root, paths)
}

/// Runs `f` with a `tracing` subscriber that records every event, and returns the log text
/// (no colours, one event per line).
pub(crate) fn capture_logs(f: impl FnOnce()) -> String {
    let buffer = Arc::new(Mutex::new(Vec::new()));
    let sink = buffer.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || LogSink(sink.clone()))
        .finish();
    tracing::subscriber::with_default(subscriber, f);
    String::from_utf8(buffer.lock().clone()).unwrap()
}

struct LogSink(Arc<Mutex<Vec<u8>>>);

impl io::Write for LogSink {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A stand-in for the GitHub CLI: answers `gh auth token` with whatever token the test
/// sets, and counts how often it was asked.
#[derive(Debug, Default)]
pub(crate) struct FakeGh {
    token: Mutex<Option<String>>,
    asked: Mutex<usize>,
}

impl FakeGh {
    pub(crate) fn with_token(token: &str) -> Arc<FakeGh> {
        let gh = FakeGh::default();
        gh.set_token(Some(token));
        Arc::new(gh)
    }

    pub(crate) fn set_token(&self, token: Option<&str>) {
        *self.token.lock() = token.map(str::to_owned);
    }

    pub(crate) fn times_asked(&self) -> usize {
        *self.asked.lock()
    }
}

impl lycoris_state::GhCli for FakeGh {
    fn token(&self, _host: &str) -> Option<lycoris_github::Secret> {
        *self.asked.lock() += 1;
        self.token.lock().clone().map(lycoris_github::Secret::new)
    }
}

/// A replay transport serving `exchanges` (the `exchanges` array of a scenario file).
pub(crate) fn replay(exchanges: serde_json::Value) -> Arc<lycoris_github::ReplayTransport> {
    let mut scenario = serde_json::json!({});
    scenario["exchanges"] = exchanges;
    Arc::new(lycoris_github::ReplayTransport::from_json(&scenario.to_string()).unwrap())
}

/// `GET /user` answered for `login` when sent with `token`.
pub(crate) fn viewer_exchange(token: &str, login: &str) -> serde_json::Value {
    serde_json::json!({
        "request": {
            "method": "GET",
            "url": "https://api.github.com/user",
            "headers": { "authorization": format!("Bearer {token}") }
        },
        "response": {
            "status": 200,
            "headers": { "x-oauth-scopes": "repo, read:org, workflow" },
            "body": {
                "login": login,
                "id": 1,
                "name": null,
                "avatar_url": "https://avatars.githubusercontent.com/u/1?v=4"
            }
        }
    })
}

/// `GET /user` rejected with 401 when sent with `token`.
pub(crate) fn rejected_exchange(token: &str) -> serde_json::Value {
    serde_json::json!({
        "request": {
            "method": "GET",
            "url": "https://api.github.com/user",
            "headers": { "authorization": format!("Bearer {token}") }
        },
        "response": { "status": 401, "body": { "message": "Bad credentials" } }
    })
}

/// A notice centre and a session over the given services.
pub(crate) fn session(
    cx: &mut gpui::TestAppContext,
    secrets: Arc<dyn lycoris_store::SecretStore>,
    transport: Arc<dyn lycoris_github::Transport>,
    gh: Arc<dyn lycoris_state::GhCli>,
) -> (
    gpui::Entity<lycoris_state::NoticeCenter>,
    gpui::Entity<lycoris_state::Session>,
) {
    let notices = cx.new(|_| lycoris_state::NoticeCenter::new());
    let services = lycoris_state::SessionServices {
        secrets,
        transport,
        gh,
    };
    let for_session = notices.clone();
    let session = cx.new(|cx| lycoris_state::Session::new(services, for_session, cx));
    (notices, session)
}

/// What every repository model shares, over a temporary app database: the hermetic git
/// environment of a fixture's home and no file watcher (tests inject watcher events with
/// `RepositoryModel::on_watch_event`). Keep it alive for the test's duration.
pub(crate) struct RepoServices {
    pub(crate) services: lycoris_state::Services,
    _root: tempfile::TempDir,
}

impl RepoServices {
    pub(crate) fn new(home: &std::path::Path, cx: &mut gpui::TestAppContext) -> RepoServices {
        let (root, paths) = temp_paths();
        let services = lycoris_state::Services {
            db: Arc::new(lycoris_store::DataDb::open(&paths).unwrap()),
            options: lycoris_git::RepositoryOptions {
                env: lycoris_git::GitEnv::hermetic(home),
                ..lycoris_git::RepositoryOptions::default()
            },
            watcher: None,
            tasks: cx.new(|_| lycoris_state::TaskCenter::new()),
            notices: cx.new(|_| lycoris_state::NoticeCenter::new()),
        };
        RepoServices {
            services,
            _root: root,
        }
    }

    /// Lists `path` in the app database and creates its model, idle.
    pub(crate) fn model(
        &self,
        path: &std::path::Path,
        cx: &mut gpui::TestAppContext,
    ) -> gpui::Entity<lycoris_state::RepositoryModel> {
        let id = self.services.db.add_repo(path, chrono::Utc::now()).unwrap();
        let services = self.services.clone();
        let path = path.to_owned();
        cx.new(|_| lycoris_state::RepositoryModel::new(id, path, services))
    }

    /// Lists `path` and opens its model, running until the first snapshot is read.
    pub(crate) fn open(
        &self,
        path: &std::path::Path,
        cx: &mut gpui::TestAppContext,
    ) -> gpui::Entity<lycoris_state::RepositoryModel> {
        let model = self.model(path, cx);
        model.update(cx, lycoris_state::RepositoryModel::load);
        cx.run_until_parked();
        model
    }

    /// The titles of the active notices, oldest first.
    pub(crate) fn notice_titles(&self, cx: &mut gpui::TestAppContext) -> Vec<String> {
        self.services.notices.read_with(cx, |notices, _| {
            notices
                .notices()
                .iter()
                .map(|notice| notice.title.to_string())
                .collect()
        })
    }

    /// The task centre's tasks: unfinished in run order, then finished, newest first.
    pub(crate) fn tasks(&self, cx: &mut gpui::TestAppContext) -> Vec<lycoris_state::TaskEntry> {
        self.services
            .tasks
            .read_with(cx, |tasks, _| tasks.tasks().cloned().collect())
    }
}

/// Collects every event `entity` emits, in order.
pub(crate) fn record_events<T, E>(
    entity: &gpui::Entity<T>,
    cx: &mut gpui::TestAppContext,
) -> Arc<Mutex<Vec<E>>>
where
    T: gpui::EventEmitter<E> + 'static,
    E: Clone + 'static,
{
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    cx.update(|cx| {
        cx.subscribe(entity, move |_, event: &E, _| {
            sink.lock().push(event.clone());
        })
        .detach();
    });
    events
}

/// Moves the test clock forward by `millis` and runs everything that became ready.
pub(crate) fn advance(cx: &mut gpui::TestAppContext, millis: u64) {
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(millis));
    cx.run_until_parked();
}
