//! The watcher thread: owns the app's single inotify instance and each repository's watches.
//!
//! inotify reports raw paths on `notify`'s own thread. The event handler there classifies each
//! path for every registered repository (`lycoris_git::classify`, pure and cheap) and adds it
//! to the repository's batch; the batch thread sends each repository one [`WatchEvent`] per
//! window (see `batch`). Installing watches walks the working tree and runs `git ls-files`,
//! so it happens on a dedicated thread that receives commands over a channel; the UI thread
//! only sends commands and receives events.
//!
//! Rescans back off under a sustained storm of new directories: each one asked for within
//! [`RESCAN_QUIET`] of the last doubles the wait, up to [`MAX_RESCAN_DELAY`], so a long
//! `mkdir` storm does not walk the tree every 150 ms and hold up other repositories.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use lycoris_git::{GitEnv, Invalidation, RepoLayout, classify};
use notify::event::{CreateKind, ModifyKind, RemoveKind, RenameMode};
use notify::{Config, Event, EventKind, EventKindMask, RecommendedWatcher, RecursiveMode, Watcher};
use parking_lot::{Mutex, RwLock};

use super::batch::{Pending, Signal};
use super::table::{TableOp, WatchTable};
use super::watch_set::{git_dir_watches, work_tree_dirs};
use super::{WatchEvent, WatchKey};

/// How long the thread gathers requests to recompute watch sets before acting on them: a
/// checkout that creates a thousand directories recomputes once.
const RESCAN_DELAY: Duration = Duration::from_millis(150);

/// A rescan asked for within this long after the last one counts as the same storm.
const RESCAN_QUIET: Duration = Duration::from_secs(1);

/// The longest a storm stretches the wait before a rescan.
const MAX_RESCAN_DELAY: Duration = Duration::from_secs(2);

/// The wait before the next rescan: [`RESCAN_DELAY`], doubled from `previous` while rescans
/// keep coming (`since_last`, the time since the last rescan ran, is under [`RESCAN_QUIET`]),
/// up to [`MAX_RESCAN_DELAY`].
fn rescan_delay(previous: Duration, since_last: Option<Duration>) -> Duration {
    match since_last {
        Some(since) if since < RESCAN_QUIET => previous
            .saturating_mul(2)
            .clamp(RESCAN_DELAY, MAX_RESCAN_DELAY),
        _ => RESCAN_DELAY,
    }
}

/// Why the file watcher could not start.
#[derive(Debug, thiserror::Error)]
pub enum WatcherError {
    /// The inotify instance could not be created (for example `max_user_instances` reached).
    #[error("cannot start the file watcher")]
    Notify(#[source] notify::Error),
    /// The watcher thread could not be spawned.
    #[error("cannot start the file watcher thread")]
    Thread(#[source] std::io::Error),
}

/// The app's file watcher: one inotify instance and one thread for every open repository.
///
/// Cheap to clone; the thread stops when the last clone and the last [`RepoWatcher`] are
/// dropped. Without a watcher (start-up failed, or in tests) repositories still refresh on
/// window focus and after their own jobs.
#[derive(Clone, Debug)]
pub struct FsWatcher {
    handle: Arc<Handle>,
}

/// The registration of one repository with the [`FsWatcher`]; dropping it removes the
/// repository's watches.
#[derive(Debug)]
pub struct RepoWatcher {
    key: WatchKey,
    handle: Arc<Handle>,
}

#[derive(Debug)]
struct Handle {
    commands: Sender<Command>,
    next_key: AtomicU64,
}

impl Drop for Handle {
    fn drop(&mut self) {
        // The thread may already be gone; then there is nothing to stop.
        self.commands.send(Command::Shutdown).ok();
    }
}

impl Drop for RepoWatcher {
    fn drop(&mut self) {
        self.handle.commands.send(Command::Unwatch(self.key)).ok();
    }
}

enum Command {
    Watch {
        key: WatchKey,
        layout: RepoLayout,
        env: GitEnv,
        events: UnboundedSender<WatchEvent>,
    },
    Unwatch(WatchKey),
    /// Recompute a repository's watch set: a directory appeared or went, ignore rules changed,
    /// or an operation directory appeared.
    Rescan(WatchKey),
    Shutdown,
}

/// Where the event handler gathers a repository's events, and where its batches go.
struct Route {
    key: WatchKey,
    layout: RepoLayout,
    events: UnboundedSender<WatchEvent>,
    pending: Mutex<Pending>,
}

type Routes = Arc<RwLock<Vec<Route>>>;

impl FsWatcher {
    /// Creates the inotify instance and starts the watcher thread.
    pub fn start() -> Result<FsWatcher, WatcherError> {
        let (commands, receiver) = mpsc::channel();
        let routes = Routes::default();
        let signal = Arc::new(Signal::default());
        let handler = {
            let routes = Arc::clone(&routes);
            let signal = Arc::clone(&signal);
            move |result: notify::Result<Event>| handle_event(result, &routes, &signal)
        };
        // Access events are left out: our own reads open files in watched directories, and
        // reacting to them would refresh forever.
        let config = Config::default().with_event_kinds(EventKindMask::CORE);
        let watcher = RecommendedWatcher::new(handler, config).map_err(WatcherError::Notify)?;
        {
            let routes = Arc::clone(&routes);
            let signal = Arc::clone(&signal);
            let commands = commands.clone();
            std::thread::Builder::new()
                .name("lycoris-watch-batch".to_owned())
                .spawn(move || send_batches(&routes, &signal, &commands))
                .map_err(WatcherError::Thread)?;
        }
        let service = Service {
            watcher,
            routes,
            repos: HashMap::new(),
            table: WatchTable::default(),
            signal: Arc::clone(&signal),
        };
        if let Err(error) = std::thread::Builder::new()
            .name("lycoris-watcher".to_owned())
            .spawn(move || service.run(&receiver))
        {
            signal.stop();
            return Err(WatcherError::Thread(error));
        }
        Ok(FsWatcher {
            handle: Arc::new(Handle {
                commands,
                next_key: AtomicU64::new(1),
            }),
        })
    }

    /// Starts watching a repository; its events arrive on the returned receiver until the
    /// [`RepoWatcher`] is dropped.
    pub fn watch(
        &self,
        layout: RepoLayout,
        env: GitEnv,
    ) -> (RepoWatcher, UnboundedReceiver<WatchEvent>) {
        let key = WatchKey(self.handle.next_key.fetch_add(1, Ordering::Relaxed));
        let (events, receiver) = unbounded();
        self.handle
            .commands
            .send(Command::Watch {
                key,
                layout,
                env,
                events,
            })
            .ok();
        let watcher = RepoWatcher {
            key,
            handle: Arc::clone(&self.handle),
        };
        (watcher, receiver)
    }
}

/// The batch thread: sends each repository what gathered, once per window, until the watcher
/// stops.
fn send_batches(routes: &Routes, signal: &Signal, commands: &Sender<Command>) {
    while signal.wait_for_batch() {
        for route in routes.read().iter() {
            let (event, rescan) = route.pending.lock().take();
            if rescan {
                commands.send(Command::Rescan(route.key)).ok();
            }
            if let Some(event) = event {
                route.events.unbounded_send(event).ok();
            }
        }
    }
}

/// Runs on `notify`'s thread for every inotify event: classifies it and adds it to each
/// repository's batch.
fn handle_event(result: notify::Result<Event>, routes: &Routes, signal: &Signal) {
    let event = match result {
        Ok(event) => event,
        Err(error) => {
            tracing::warn!(%error, "file watcher error");
            return;
        }
    };
    let routes = routes.read();
    if event.need_rescan() {
        // The kernel queue overflowed: any repository may have missed events.
        for route in routes.iter() {
            route.pending.lock().mark_overflow();
        }
        signal.notify();
        return;
    }
    let mut added = false;
    let structural = changes_directories(&event);
    for route in routes.iter() {
        let changes: Vec<(PathBuf, Invalidation)> = event
            .paths
            .iter()
            .map(|path| (path.clone(), classify(path, &route.layout)))
            .filter(|(_, invalidation)| *invalidation != Invalidation::None)
            .collect();
        if changes.is_empty() {
            continue;
        }
        let reshapes = structural
            || changes
                .iter()
                .any(|(_, inv)| matches!(inv, Invalidation::Ignore | Invalidation::Operation));
        let mut pending = route.pending.lock();
        if reshapes {
            pending.mark_rescan();
        }
        pending.add(changes);
        added = true;
    }
    if added {
        signal.notify();
    }
}

/// Whether the event created, removed or moved a directory, which changes the watch set.
fn changes_directories(event: &Event) -> bool {
    match event.kind {
        EventKind::Create(CreateKind::Folder) | EventKind::Remove(RemoveKind::Folder) => true,
        EventKind::Modify(ModifyKind::Name(
            RenameMode::To | RenameMode::Both | RenameMode::Any,
        )) => event.paths.last().is_some_and(|path| path.is_dir()),
        _ => false,
    }
}

/// The watcher thread's state.
struct Service {
    watcher: RecommendedWatcher,
    routes: Routes,
    repos: HashMap<WatchKey, Watched>,
    table: WatchTable,
    /// Stops the batch thread when this thread ends.
    signal: Arc<Signal>,
}

impl Drop for Service {
    fn drop(&mut self) {
        self.signal.stop();
    }
}

/// One registered repository.
struct Watched {
    layout: RepoLayout,
    env: GitEnv,
    events: UnboundedSender<WatchEvent>,
    /// The directories this repository holds in the table.
    holds: Vec<(PathBuf, RecursiveMode)>,
    /// The watch limit was reached: only the git dir is watched from now on.
    limited: bool,
}

impl Service {
    fn run(mut self, commands: &Receiver<Command>) {
        let mut rescans: HashSet<WatchKey> = HashSet::new();
        let mut rescan_at: Option<Instant> = None;
        let mut delay = RESCAN_DELAY;
        let mut last_rescan: Option<Instant> = None;
        loop {
            let command = match rescan_at {
                Some(due) => {
                    match commands.recv_timeout(due.saturating_duration_since(Instant::now())) {
                        Ok(command) => Some(command),
                        Err(RecvTimeoutError::Timeout) => None,
                        Err(RecvTimeoutError::Disconnected) => return,
                    }
                }
                None => match commands.recv() {
                    Ok(command) => Some(command),
                    Err(_) => return,
                },
            };
            match command {
                None => {
                    for key in rescans.drain() {
                        self.install(key);
                    }
                    rescan_at = None;
                    last_rescan = Some(Instant::now());
                }
                Some(Command::Watch {
                    key,
                    layout,
                    env,
                    events,
                }) => {
                    self.routes.write().push(Route {
                        key,
                        layout: layout.clone(),
                        events: events.clone(),
                        pending: Mutex::new(Pending::default()),
                    });
                    self.repos.insert(
                        key,
                        Watched {
                            layout,
                            env,
                            events,
                            holds: Vec::new(),
                            limited: false,
                        },
                    );
                    self.install(key);
                }
                Some(Command::Unwatch(key)) => {
                    self.routes.write().retain(|route| route.key != key);
                    rescans.remove(&key);
                    if let Some(watched) = self.repos.remove(&key) {
                        for (path, _) in watched.holds {
                            self.release(key, &path);
                        }
                    }
                }
                Some(Command::Rescan(key)) => {
                    rescans.insert(key);
                    if rescan_at.is_none() {
                        delay = rescan_delay(delay, last_rescan.map(|at| at.elapsed()));
                        rescan_at = Some(Instant::now() + delay);
                    }
                }
                Some(Command::Shutdown) => return,
            }
        }
    }

    /// Computes the repository's watch set and moves its watches to it.
    fn install(&mut self, key: WatchKey) {
        let Some(watched) = self.repos.get(&key) else {
            return;
        };
        let git_dir = git_dir_watches(&watched.layout);
        let git_dir_wanted: Vec<(PathBuf, RecursiveMode)> = git_dir
            .recursive
            .into_iter()
            .map(|path| (path, RecursiveMode::Recursive))
            .chain(
                git_dir
                    .non_recursive
                    .into_iter()
                    .map(|path| (path, RecursiveMode::NonRecursive)),
            )
            .collect();
        let tree_wanted: Vec<(PathBuf, RecursiveMode)> = if watched.limited {
            Vec::new()
        } else {
            match work_tree_dirs(&watched.layout, &watched.env) {
                Ok(dirs) => dirs
                    .into_iter()
                    .map(|path| (path, RecursiveMode::NonRecursive))
                    .collect(),
                Err(error) => {
                    tracing::warn!(
                        work_dir = %watched.layout.work_dir.display(),
                        %error,
                        "cannot list the working tree's directories; watching the git dir only"
                    );
                    Vec::new()
                }
            }
        };

        let previous: HashSet<(PathBuf, RecursiveMode)> = watched.holds.iter().cloned().collect();
        let next: HashSet<&(PathBuf, RecursiveMode)> =
            git_dir_wanted.iter().chain(&tree_wanted).collect();
        for (path, mode) in &previous {
            if !next.contains(&(path.clone(), *mode)) {
                self.release(key, path);
            }
        }
        let (mut holds, _) = self.hold_all(key, git_dir_wanted, &previous);
        let (tree_holds, limit_reached) = self.hold_all(key, tree_wanted, &previous);
        if limit_reached {
            // Keep the git dir: refs, HEAD and the index still refresh, and window focus
            // covers the working tree.
            for (path, _) in tree_holds {
                self.release(key, &path);
            }
        } else {
            holds.extend(tree_holds);
        }
        if let Some(watched) = self.repos.get_mut(&key) {
            watched.holds = holds;
            if limit_reached && !watched.limited {
                watched.limited = true;
                tracing::warn!(
                    work_dir = %watched.layout.work_dir.display(),
                    "inotify watch limit reached; watching the git dir only"
                );
                watched
                    .events
                    .unbounded_send(WatchEvent::WatchLimitReached)
                    .ok();
            }
        }
    }

    /// Holds each wanted directory not held already. Stops at the watch limit and says so;
    /// directories that vanished since the walk are skipped.
    fn hold_all(
        &mut self,
        key: WatchKey,
        wanted: Vec<(PathBuf, RecursiveMode)>,
        previous: &HashSet<(PathBuf, RecursiveMode)>,
    ) -> (Vec<(PathBuf, RecursiveMode)>, bool) {
        let mut holds = Vec::with_capacity(wanted.len());
        for (path, mode) in wanted {
            if previous.contains(&(path.clone(), mode)) {
                holds.push((path, mode));
                continue;
            }
            match self.acquire(key, &path, mode) {
                Ok(()) => holds.push((path, mode)),
                Err(notify::ErrorKind::MaxFilesWatch) => return (holds, true),
                Err(_) => {}
            }
        }
        (holds, false)
    }

    fn acquire(
        &mut self,
        key: WatchKey,
        path: &std::path::Path,
        mode: RecursiveMode,
    ) -> Result<(), notify::ErrorKind> {
        match self.table.acquire(key, path, mode) {
            Some(op) => {
                let result = self.apply(&op);
                if result.is_err() {
                    // Not watched after all: forget the hold so a later rescan retries.
                    self.table.release(key, path);
                }
                result
            }
            None => Ok(()),
        }
    }

    fn release(&mut self, key: WatchKey, path: &std::path::Path) {
        if let Some(op) = self.table.release(key, path) {
            // A directory that was deleted lost its watch with it; nothing to undo.
            self.apply(&op).ok();
        }
    }

    fn apply(&mut self, op: &TableOp) -> Result<(), notify::ErrorKind> {
        let result = match op {
            TableOp::Watch(path, mode) => self.watcher.watch(path, *mode),
            TableOp::Unwatch(path) => self.watcher.unwatch(path),
        };
        result.map_err(|error| {
            tracing::debug!(?op, %error, "watch change failed");
            error.kind
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rescans_back_off_while_a_storm_lasts_and_reset_after_quiet() {
        let soon = Some(Duration::from_millis(200));
        assert_eq!(rescan_delay(RESCAN_DELAY, None), RESCAN_DELAY, "the first");
        let mut delay = RESCAN_DELAY;
        let mut seen = Vec::new();
        for _ in 0..6 {
            delay = rescan_delay(delay, soon);
            seen.push(delay.as_millis());
        }
        assert_eq!(seen, [300, 600, 1200, 2000, 2000, 2000]);
        assert_eq!(
            rescan_delay(delay, Some(RESCAN_QUIET)),
            RESCAN_DELAY,
            "a quiet second ends the storm"
        );
    }
}
