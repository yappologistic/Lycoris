//! Watching the user's config directory for hand edits to `keymap.toml` and `settings.toml`.
//!
//! Editors commonly save files by writing a sibling temporary file and renaming it into place,
//! which replaces the inode. Watching the config **directory** (one non-recursive inotify
//! watch) catches direct writes, truncations, creations, deletions and atomic renames alike.
//!
//! # Linked files
//!
//! A dotfiles manager leaves `keymap.toml` in the config directory as a symbolic link to a
//! file kept elsewhere; an edit of that file changes nothing in the config directory. So for
//! each of the two files that is a link, the directory its target lives in is watched as well
//! (non-recursive, one watch per directory), and only the target itself counts there. The
//! links are resolved again after every change, so a link pointed somewhere else is followed.
//! A link whose target does not exist yet is picked up when the link itself next changes; a
//! config directory deleted and made again is not seen (the reload on window focus covers
//! both).
//!
//! # Threading and idle behaviour
//!
//! One dedicated OS thread blocks in `Receiver::recv` until inotify delivers an event: while
//! the watched directories are quiet the thread performs zero wake-ups and starts no timers.
//! Once an event touches `keymap.toml` or `settings.toml` (ignoring `Access` events so reading
//! the file never loops), events are coalesced for [`CONFIG_WATCH_DEBOUNCE`] (100 ms, capped at
//! [`MAX_COALESCE`]) before emitting one [`ConfigChange`] on the async channel. Dropping
//! [`ConfigWatcher`] stops the inotify watcher and ends the thread cleanly.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use notify::{Config, Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use parking_lot::Mutex;

use crate::watcher::WatcherError;

/// Trailing debounce window for coalescing a burst of writes/renames into one reload.
pub const CONFIG_WATCH_DEBOUNCE: Duration = Duration::from_millis(100);

/// Maximum time a continuous stream of writes can delay a reload.
const MAX_COALESCE: Duration = Duration::from_millis(500);

/// The config filenames watched inside the config directory.
const KEYMAP_FILE: &str = "keymap.toml";
const SETTINGS_FILE: &str = "settings.toml";

/// Which configuration files changed in a debounced batch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ConfigChange {
    /// `keymap.toml` was created, modified, renamed or removed.
    pub keymap: bool,
    /// `settings.toml` was created, modified, renamed or removed.
    pub settings: bool,
}

impl ConfigChange {
    /// Whether either watched file changed.
    pub fn any(self) -> bool {
        self.keymap || self.settings
    }

    /// Combines `other` into `self`.
    pub fn merge(&mut self, other: ConfigChange) {
        self.keymap |= other.keymap;
        self.settings |= other.settings;
    }
}

/// The inotify watcher, shared between [`ConfigWatcher`] (which empties it to stop) and the
/// watch thread (which moves the watches on linked files' directories).
type SharedWatcher = Arc<Mutex<Option<RecommendedWatcher>>>;

/// An active watch on the config directory, and on the directories its linked files live in.
///
/// Dropping this handle removes the watches and stops the debouncer thread.
pub struct ConfigWatcher {
    /// Emptied first on drop: that closes the raw channel and wakes the debouncer thread.
    watcher: SharedWatcher,
    thread: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for ConfigWatcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConfigWatcher")
            .field("running", &self.watcher.lock().is_some())
            .finish_non_exhaustive()
    }
}

impl Drop for ConfigWatcher {
    fn drop(&mut self) {
        // Dropping the watcher drops the callback holding the channel sender, which makes the
        // debouncer thread's `recv` return `Disconnected` and exit.
        let watcher = self.watcher.lock().take();
        drop(watcher);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl ConfigWatcher {
    /// Watches `config_dir` (creating it if it does not exist yet) with a single non-recursive
    /// inotify watch and [`CONFIG_WATCH_DEBOUNCE`] trailing debounce, plus one watch for each
    /// directory a linked config file lives in (module docs). Touches the disk: call it off
    /// the UI thread.
    pub fn start(
        config_dir: &Path,
    ) -> Result<(ConfigWatcher, UnboundedReceiver<ConfigChange>), WatcherError> {
        Self::start_with_debounce(config_dir, CONFIG_WATCH_DEBOUNCE)
    }

    /// Like [`ConfigWatcher::start`] with an explicit debounce duration (for fast tests).
    pub fn start_with_debounce(
        config_dir: &Path,
        debounce: Duration,
    ) -> Result<(ConfigWatcher, UnboundedReceiver<ConfigChange>), WatcherError> {
        if !config_dir.exists() {
            std::fs::create_dir_all(config_dir).map_err(WatcherError::Thread)?;
        }
        // Events name files under the path that was watched, so watch the directory's real
        // path: a linked file's target is compared with what the events say.
        let config_dir = std::fs::canonicalize(config_dir).map_err(WatcherError::Thread)?;
        let (raw_tx, raw_rx) = mpsc::channel::<notify::Result<Event>>();
        let mut watcher = RecommendedWatcher::new(
            move |event| {
                let _ = raw_tx.send(event);
            },
            Config::default(),
        )
        .map_err(WatcherError::Notify)?;
        watcher
            .watch(&config_dir, RecursiveMode::NonRecursive)
            .map_err(WatcherError::Notify)?;

        let watcher: SharedWatcher = Arc::new(Mutex::new(Some(watcher)));
        let mut links = Links::new(config_dir, watcher.clone());
        links.refresh();
        let (events_tx, events_rx) = unbounded();
        let thread = std::thread::Builder::new()
            .name("lycoris-cfg-w".into())
            .spawn(move || run_debouncer(&raw_rx, &events_tx, debounce, &mut links))
            .map_err(WatcherError::Thread)?;

        Ok((
            ConfigWatcher {
                watcher,
                thread: Some(thread),
            },
            events_rx,
        ))
    }
}

/// Where the two config files really are when they are symbolic links, and the watches on
/// the directories they point into (module docs, "Linked files").
struct Links {
    /// The config directory's real path.
    config_dir: PathBuf,
    watcher: SharedWatcher,
    /// What `keymap.toml` points at, when it is a link to a file that exists.
    keymap: Option<PathBuf>,
    /// What `settings.toml` points at, when it is a link to a file that exists.
    settings: Option<PathBuf>,
}

impl Links {
    /// No links known yet; [`Links::refresh`] finds them.
    fn new(config_dir: PathBuf, watcher: SharedWatcher) -> Links {
        Links {
            config_dir,
            watcher,
            keymap: None,
            settings: None,
        }
    }

    /// Resolves both files again and moves the watches to the directories they point into
    /// now. Two `lstat` calls when neither file is a link.
    fn refresh(&mut self) {
        let keymap = link_target(&self.config_dir.join(KEYMAP_FILE));
        let settings = link_target(&self.config_dir.join(SETTINGS_FILE));
        if keymap == self.keymap && settings == self.settings {
            return;
        }
        let before = self.linked_dirs();
        self.keymap = keymap;
        self.settings = settings;
        let now = self.linked_dirs();
        let mut watcher = self.watcher.lock();
        let Some(watcher) = watcher.as_mut() else {
            return;
        };
        for dir in before.difference(&now) {
            // The directory may be gone already, which ends its watch as well.
            let _ = watcher.unwatch(dir);
        }
        for dir in now.difference(&before) {
            if let Err(error) = watcher.watch(dir, RecursiveMode::NonRecursive) {
                tracing::warn!(%error, "could not watch a linked config file's directory");
            }
        }
    }

    /// The directories, other than the config directory, that linked files live in.
    fn linked_dirs(&self) -> BTreeSet<PathBuf> {
        [&self.keymap, &self.settings]
            .into_iter()
            .flatten()
            .filter_map(|target| target.parent())
            .filter(|dir| *dir != self.config_dir)
            .map(Path::to_path_buf)
            .collect()
    }

    /// Classifies one `notify` delivery; errors trigger a rescan of both files so nothing is
    /// lost.
    fn classify(&self, result: notify::Result<Event>) -> ConfigChange {
        match result {
            Ok(event) => classify_paths(&event, |path| self.change_at(path)),
            Err(error) => {
                tracing::warn!(%error, "config directory watch error; reloading config");
                ConfigChange {
                    keymap: true,
                    settings: true,
                }
            }
        }
    }

    /// What a change of `path` means: one of the two files in the config directory by name,
    /// or a linked file's target. Anything else in a linked file's directory means nothing,
    /// whatever it is called.
    fn change_at(&self, path: &Path) -> ConfigChange {
        let mut change = if path.parent() == Some(self.config_dir.as_path()) {
            named(path)
        } else {
            ConfigChange::default()
        };
        change.keymap |= self.keymap.as_deref() == Some(path);
        change.settings |= self.settings.as_deref() == Some(path);
        change
    }
}

/// The real path of the file `path` points at, when `path` is a symbolic link and its target
/// exists.
fn link_target(path: &Path) -> Option<PathBuf> {
    let is_link = std::fs::symlink_metadata(path)
        .ok()?
        .file_type()
        .is_symlink();
    if !is_link {
        return None;
    }
    std::fs::canonicalize(path).ok()
}

/// Blocks on `raw_rx` until a relevant event arrives (zero wake-ups while idle), coalesces
/// bursts for `debounce`, and forwards each [`ConfigChange`] to `events_tx`. The links are
/// resolved again before each change goes out, so whoever reloads on it is already watched
/// at the files' new places.
fn run_debouncer(
    raw_rx: &mpsc::Receiver<notify::Result<Event>>,
    events_tx: &UnboundedSender<ConfigChange>,
    debounce: Duration,
    links: &mut Links,
) {
    while let Ok(first) = raw_rx.recv() {
        let mut pending = links.classify(first);
        if !pending.any() {
            continue;
        }
        let start = Instant::now();
        let cap = start + MAX_COALESCE.max(debounce);
        let mut deadline = (start + debounce).min(cap);
        loop {
            let wait = deadline.saturating_duration_since(Instant::now());
            if wait.is_zero() {
                break;
            }
            match raw_rx.recv_timeout(wait) {
                Ok(next) => {
                    let change = links.classify(next);
                    if change.any() {
                        pending.merge(change);
                        deadline = (Instant::now() + debounce).min(cap);
                    }
                }
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => {
                    let _ = events_tx.unbounded_send(pending);
                    return;
                }
            }
        }
        links.refresh();
        if events_tx.unbounded_send(pending).is_err() {
            return;
        }
    }
}

/// Turns one filesystem event on the config directory into a [`ConfigChange`].
///
/// Read-only `Access` events are ignored so opening or reading either file never triggers a
/// reload loop. Rescan / queue-overflow events flag both files.
pub fn classify_event(event: &Event) -> ConfigChange {
    classify_paths(event, named)
}

/// [`classify_event`] with `change_at` deciding what each of the event's paths means.
fn classify_paths(event: &Event, change_at: impl Fn(&Path) -> ConfigChange) -> ConfigChange {
    if event.need_rescan() {
        return ConfigChange {
            keymap: true,
            settings: true,
        };
    }
    if matches!(event.kind, EventKind::Access(_)) {
        return ConfigChange::default();
    }
    let mut change = ConfigChange::default();
    for path in &event.paths {
        change.merge(change_at(path));
    }
    change
}

/// Which config file `path` is, going by its name alone.
fn named(path: &Path) -> ConfigChange {
    let name = path.file_name().and_then(OsStr::to_str);
    ConfigChange {
        keymap: name == Some(KEYMAP_FILE),
        settings: name == Some(SETTINGS_FILE),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    use notify::event::{AccessKind, CreateKind, ModifyKind, RenameMode};

    #[test]
    fn classify_event_matches_keymap_and_settings_and_ignores_reads() {
        let write_keymap = Event::new(EventKind::Modify(ModifyKind::Data(
            notify::event::DataChange::Content,
        )))
        .add_path(PathBuf::from("/cfg/keymap.toml"));
        assert_eq!(
            classify_event(&write_keymap),
            ConfigChange {
                keymap: true,
                settings: false
            }
        );

        let rename_settings = Event::new(EventKind::Modify(ModifyKind::Name(RenameMode::To)))
            .add_path(PathBuf::from("/cfg/settings.toml"));
        assert_eq!(
            classify_event(&rename_settings),
            ConfigChange {
                keymap: false,
                settings: true
            }
        );

        let read_keymap = Event::new(EventKind::Access(AccessKind::Read))
            .add_path(PathBuf::from("/cfg/keymap.toml"));
        assert_eq!(classify_event(&read_keymap), ConfigChange::default());

        let unrelated = Event::new(EventKind::Create(CreateKind::File))
            .add_path(PathBuf::from("/cfg/other.toml"));
        assert_eq!(classify_event(&unrelated), ConfigChange::default());

        let overflow = Event::new(EventKind::Any).set_flag(notify::event::Flag::Rescan);
        assert_eq!(
            classify_event(&overflow),
            ConfigChange {
                keymap: true,
                settings: true
            }
        );
    }

    #[test]
    fn watcher_catches_direct_writes_and_atomic_renames() {
        let dir = tempfile::tempdir().unwrap();
        let (_watcher, mut rx) =
            ConfigWatcher::start_with_debounce(dir.path(), Duration::from_millis(50)).unwrap();

        // Direct write to keymap.toml.
        std::fs::write(dir.path().join("keymap.toml"), "# v1\n").unwrap();
        let change = recv_within(&mut rx, Duration::from_secs(2)).expect("direct write delivered");
        assert_eq!(
            change,
            ConfigChange {
                keymap: true,
                settings: false
            }
        );

        // Atomic save by rename (write temp file, rename over settings.toml).
        let tmp = dir.path().join("settings.toml.tmp");
        std::fs::write(&tmp, "version = 1\n").unwrap();
        std::fs::rename(&tmp, dir.path().join("settings.toml")).unwrap();
        let change = recv_within(&mut rx, Duration::from_secs(2)).expect("atomic rename delivered");
        assert!(change.settings, "expected settings change: {change:?}");
    }

    /// A write of `name` under the config directory `/cfg`, as inotify reports it.
    fn write_of(name: &str) -> Event {
        Event::new(EventKind::Modify(ModifyKind::Data(
            notify::event::DataChange::Content,
        )))
        .add_path(PathBuf::from("/cfg").join(name))
    }

    /// Runs the debouncer over hand-made events with the production debounce, with no
    /// inotify behind it: what comes out depends on the debouncer alone.
    fn debouncer() -> (
        mpsc::Sender<notify::Result<Event>>,
        UnboundedReceiver<ConfigChange>,
        JoinHandle<()>,
    ) {
        let (raw_tx, raw_rx) = mpsc::channel();
        let (events_tx, events_rx) = unbounded();
        let thread = std::thread::spawn(move || {
            let mut links = Links::new(PathBuf::from("/cfg"), Arc::new(Mutex::new(None)));
            run_debouncer(&raw_rx, &events_tx, CONFIG_WATCH_DEBOUNCE, &mut links);
        });
        (raw_tx, events_rx, thread)
    }

    #[test]
    fn a_burst_is_one_change_and_arrives_one_debounce_after_its_last_event() {
        assert_eq!(CONFIG_WATCH_DEBOUNCE, Duration::from_millis(100));
        let (raw_tx, mut rx, thread) = debouncer();
        // An editor's save: several events on one file, then the other file right after.
        for name in ["keymap.toml", "keymap.toml", "other.toml", "keymap.toml"] {
            raw_tx.send(Ok(write_of(name))).unwrap();
        }
        raw_tx.send(Ok(write_of("settings.toml"))).unwrap();
        let last = Instant::now();
        let change = recv_within(&mut rx, Duration::from_secs(5)).expect("the burst is reported");
        let waited = last.elapsed();
        assert_eq!(
            change,
            ConfigChange {
                keymap: true,
                settings: true
            },
            "one change names both files"
        );
        assert!(
            waited >= CONFIG_WATCH_DEBOUNCE,
            "reported {waited:?} after the last event: the debounce did not wait"
        );

        // Nothing else comes out of that burst, and a later write is a change of its own.
        assert_eq!(recv_within(&mut rx, CONFIG_WATCH_DEBOUNCE * 3), None);
        raw_tx.send(Ok(write_of("settings.toml"))).unwrap();
        assert_eq!(
            recv_within(&mut rx, Duration::from_secs(5)),
            Some(ConfigChange {
                keymap: false,
                settings: true
            })
        );
        drop(raw_tx);
        thread.join().unwrap();
    }

    #[test]
    fn writes_that_never_pause_are_still_reported_while_they_go_on() {
        let (raw_tx, mut rx, thread) = debouncer();
        // A write every 20 ms never leaves the 100 ms debounce a quiet moment; the cap
        // reports the change anyway, long before the writes end.
        let writes = std::thread::spawn(move || {
            for _ in 0..150 {
                if raw_tx.send(Ok(write_of("keymap.toml"))).is_err() {
                    return;
                }
                #[expect(
                    clippy::disallowed_methods,
                    reason = "paces hand-made events for the debouncer thread in a unit test"
                )]
                std::thread::sleep(Duration::from_millis(20));
            }
        });
        let reported = recv_within(&mut rx, Duration::from_secs(2));
        assert!(
            !writes.is_finished(),
            "the writes were over before the check: the machine stalled, not the debouncer"
        );
        assert_eq!(
            reported,
            Some(ConfigChange {
                keymap: true,
                settings: false
            }),
            "three seconds of writes are reported within two"
        );
        // Nobody listens any more: the debouncer ends at its next report, and the writes
        // with it.
        drop(rx);
        writes.join().unwrap();
        thread.join().unwrap();
    }

    #[test]
    fn a_linked_keymap_is_seen_when_the_file_it_points_at_changes() {
        let config = tempfile::tempdir().unwrap();
        let dotfiles = tempfile::tempdir().unwrap();
        let target = dotfiles.path().join("keys.toml");
        std::fs::write(&target, "# v1\n").unwrap();
        std::os::unix::fs::symlink(&target, config.path().join("keymap.toml")).unwrap();
        let (_watcher, mut rx) =
            ConfigWatcher::start_with_debounce(config.path(), Duration::from_millis(50)).unwrap();

        // A direct write of the target: nothing changes in the config directory.
        std::fs::write(&target, "# v2\n").unwrap();
        assert_eq!(
            recv_within(&mut rx, Duration::from_secs(2)),
            Some(ConfigChange {
                keymap: true,
                settings: false
            }),
            "a write of the link's target"
        );

        // An editor's atomic save of the target.
        let tmp = dotfiles.path().join("keys.toml.tmp");
        std::fs::write(&tmp, "# v3\n").unwrap();
        std::fs::rename(&tmp, &target).unwrap();
        let change = recv_within(&mut rx, Duration::from_secs(2)).expect("an atomic save");
        assert!(change.keymap && !change.settings, "{change:?}");

        // Another file beside the target means nothing, even one called `settings.toml`.
        std::fs::write(dotfiles.path().join("settings.toml"), "x = 1\n").unwrap();
        assert_eq!(recv_within(&mut rx, Duration::from_millis(400)), None);
    }

    #[test]
    fn a_link_pointed_somewhere_else_is_followed() {
        let config = tempfile::tempdir().unwrap();
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let link = config.path().join("settings.toml");
        std::fs::write(first.path().join("settings.toml"), "a = 1\n").unwrap();
        std::fs::write(second.path().join("work.toml"), "a = 2\n").unwrap();
        std::os::unix::fs::symlink(first.path().join("settings.toml"), &link).unwrap();
        let (_watcher, mut rx) =
            ConfigWatcher::start_with_debounce(config.path(), Duration::from_millis(50)).unwrap();

        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(second.path().join("work.toml"), &link).unwrap();
        let change = recv_within(&mut rx, Duration::from_secs(2)).expect("the link changed");
        assert!(change.settings, "{change:?}");

        std::fs::write(second.path().join("work.toml"), "a = 3\n").unwrap();
        assert_eq!(
            recv_within(&mut rx, Duration::from_secs(2)),
            Some(ConfigChange {
                keymap: false,
                settings: true
            }),
            "a write where the link points now"
        );
        std::fs::write(first.path().join("settings.toml"), "a = 4\n").unwrap();
        assert_eq!(
            recv_within(&mut rx, Duration::from_millis(400)),
            None,
            "where it pointed before is no longer watched"
        );
    }

    fn recv_within(
        rx: &mut UnboundedReceiver<ConfigChange>,
        limit: Duration,
    ) -> Option<ConfigChange> {
        let deadline = Instant::now() + limit;
        while Instant::now() < deadline {
            if let Ok(change) = rx.try_recv() {
                return Some(change);
            }
            #[expect(
                clippy::disallowed_methods,
                reason = "waits on a real OS inotify thread in a unit test"
            )]
            std::thread::sleep(Duration::from_millis(5));
        }
        None
    }
}
