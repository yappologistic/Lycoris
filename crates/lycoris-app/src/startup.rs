//! Starting up: the steps before the GPUI application starts, and the startup milestones.
//!
//! Before anything else `main` asks [`DisplayEnvironment::problem`] whether the display the
//! environment names can be reached. GPUI panics when it cannot (a stale `WAYLAND_DISPLAY`
//! in a terminal multiplexer or a service unit), which in a release build aborts and dumps
//! core; `main` prints the problem as one line and exits with a failure status instead.
//!
//! `main` calls [`Startup::prepare`], installs logging with the file it opened, then calls
//! [`Startup::log_problems`] so anything that went wrong before logging existed still
//! reaches the log. No step can stop the app: without directories it runs with defaults
//! and logs to stderr only.
//!
//! Every run records its startup [`milestone`]s on a [`Timeline`] (logged at `info` with
//! monotonic offsets) through [`watch_startup`]. The [`Measurement`] flags turn a run into a
//! measurement of the speed budgets that need a display: `--exit-after-first-frame` prints the
//! milestones and quits, `--measure-idle <seconds>` prints the CPU time and PSS of an idle
//! window and quits, and `--measure-frames <seconds>` (a build with the `profiler` feature)
//! prints how long frames took to draw and input took to reach the screen while the window
//! was used, then quits.

use std::cell::{Cell, RefCell};
use std::ffi::OsString;
use std::fs::File;
use std::os::linux::net::SocketAddrExt as _;
use std::os::unix::net::{SocketAddr, UnixStream};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{AnyWindowHandle, App, EntityId, Subscription, WindowHandle};
use lycoris_state::{RefreshScope, RepoState, WorkspaceEvent};
use lycoris_store::{Paths, StoreError};

use crate::{AppState, Shell};

/// The outcome of the steps before logging and GPUI start.
#[derive(Debug)]
pub struct Startup {
    /// The XDG directories, or `None` when they cannot be determined.
    pub paths: Option<Paths>,
    /// This run's log file, or `None` when it cannot be opened.
    pub log_file: Option<File>,
    problems: Vec<String>,
}

impl Startup {
    /// Takes the result of [`Paths::from_env`] and opens the log file under it.
    pub fn prepare(paths: Result<Paths, StoreError>) -> Self {
        let mut problems = Vec::new();
        let paths = paths
            .map_err(|error| {
                problems.push(format!(
                    "cannot determine the config and data directories ({error}); \
                     settings will not be saved"
                ));
            })
            .ok();
        let log_file = paths.as_ref().and_then(|paths| {
            crate::open_log_file(paths)
                .map_err(|error| problems.push(format!("{error:#}; logging to stderr only")))
                .ok()
        });
        Self {
            paths,
            log_file,
            problems,
        }
    }

    /// What went wrong before logging was installed, in plain words.
    pub fn problems(&self) -> &[String] {
        &self.problems
    }

    /// Logs every problem as a warning. Call it right after logging is installed.
    pub fn log_problems(&self) {
        for problem in &self.problems {
            tracing::warn!("{problem}");
        }
    }
}

/// The variables that name the display server, as GPUI reads them when it connects.
///
/// GPUI picks Wayland when `WAYLAND_DISPLAY` is set and X11 otherwise when `DISPLAY` is; with
/// neither it starts headless, with no window (the measurement scripts rely on that).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DisplayEnvironment {
    /// `WAYLAND_DISPLAY`: a socket name under `xdg_runtime_dir`, or an absolute path.
    pub wayland_display: Option<OsString>,
    /// `WAYLAND_SOCKET`: a connection to the compositor the parent process already opened.
    pub wayland_socket: Option<OsString>,
    /// `DISPLAY`: the X11 display name.
    pub x11_display: Option<OsString>,
    /// `XDG_RUNTIME_DIR`: where Wayland sockets live.
    pub xdg_runtime_dir: Option<OsString>,
}

impl DisplayEnvironment {
    /// Whether no display server is named at all, so GPUI starts headless.
    pub fn names_no_display(&self) -> bool {
        set(self.wayland_display.as_ref()).is_none() && set(self.x11_display.as_ref()).is_none()
    }

    /// Why the display server this environment names cannot be reached, in one sentence for
    /// the terminal; `None` when it can be, when none is named, or when that cannot be told
    /// cheaply (an X server on another host, a connection inherited through
    /// `WAYLAND_SOCKET`), in which case GPUI finds out.
    ///
    /// It connects to the display's socket and closes the connection again, which a display
    /// server treats as a client that left at once.
    pub fn problem(&self) -> Option<String> {
        if let Some(display) = set(self.wayland_display.as_ref()) {
            if set(self.wayland_socket.as_ref()).is_some() {
                return None;
            }
            let mut path = PathBuf::from(display);
            if !path.is_absolute() {
                let Some(runtime_dir) = set(self.xdg_runtime_dir.as_ref()) else {
                    return Some(format!(
                        "cannot reach the display: WAYLAND_DISPLAY is {} but XDG_RUNTIME_DIR \
                         is not set",
                        path.display()
                    ));
                };
                path = PathBuf::from(runtime_dir).join(path);
            }
            return UnixStream::connect(&path).err().map(|error| {
                format!(
                    "cannot reach the display: no Wayland compositor answers at {} ({error}). \
                     WAYLAND_DISPLAY may be left over from another session.",
                    path.display()
                )
            });
        }
        let display = set(self.x11_display.as_ref())?.to_str()?;
        let number = local_x11_display(display)?;
        let path = format!("/tmp/.X11-unix/X{number}");
        // An X server listens on the socket file, on the abstract socket of the same name,
        // or on both.
        let reachable = UnixStream::connect(&path).is_ok()
            || SocketAddr::from_abstract_name(&path)
                .and_then(|address| UnixStream::connect_addr(&address))
                .is_ok();
        (!reachable).then(|| {
            format!(
                "cannot reach the display: no X server answers at {path}. DISPLAY ({display}) \
                 may be left over from another session."
            )
        })
    }
}

/// A variable's value when it is set and not empty, which is how GPUI reads these.
fn set(value: Option<&OsString>) -> Option<&OsString> {
    value.filter(|value| !value.is_empty())
}

/// The display number of an X11 display name on this machine (`:1`, `:0.0`, `unix:2`);
/// `None` for a display on another host or a name in another form.
fn local_x11_display(display: &str) -> Option<u32> {
    let (host, rest) = display.split_once(':')?;
    if !(host.is_empty() || host == "unix") {
        return None;
    }
    let number = rest
        .split_once('.')
        .map_or(rest, |(number, _screen)| number);
    number.parse().ok()
}

/// Startup milestones, in order ("start → first frame", "start → status shown").
pub mod milestone {
    /// `main` began (the earliest point the process can observe).
    pub const PROCESS_START: &str = "process_start";
    /// The GPUI application is running and the app's models are initialized.
    pub const GPUI_INIT: &str = "gpui_init";
    /// The main window was created.
    pub const FIRST_WINDOW: &str = "first_window";
    /// The main window's first frame was drawn.
    pub const FIRST_FRAME: &str = "first_frame";
    /// The active repository's first snapshot arrived: its branch, history and refs show.
    /// The working tree may still be being read (a cold one takes seconds), so this is not
    /// "status shown"; [`STATUS_READY`] is.
    pub const REPO_READY: &str = "repo_ready";
    /// The active repository's working tree was read: the Changes list shows. This is the
    /// end of "start → status shown". Not recorded when the read fails.
    pub const STATUS_READY: &str = "status_ready";
}

/// A measurement the command line asked for instead of a normal run. Both need a
/// display: they open the real window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Measurement {
    /// A normal run.
    None,
    /// `--exit-after-first-frame`: print the startup milestones and quit once the first frame
    /// is drawn and the active repository (if any) is ready, its working tree read.
    ExitAfterFirstFrame,
    /// `--measure-idle <seconds>`: once started, stay idle that long, then print the CPU time
    /// used meanwhile and the memory in use (PSS) and quit.
    MeasureIdle(Duration),
    /// `--measure-frames <seconds>`: once started, record for that long while the window is
    /// used, then print the draw times and input latencies (median, 99th percentile, worst)
    /// and quit. Needs a build with the `profiler` feature.
    MeasureFrames(Duration),
}

impl Measurement {
    /// Reads the measurement flags from the command-line arguments (after the program name).
    /// Other arguments are left to the rest of the app.
    pub fn from_args(args: &[OsString]) -> Result<Measurement, String> {
        let mut measurement = Measurement::None;
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            if arg == "--exit-after-first-frame" {
                measurement = Measurement::ExitAfterFirstFrame;
            } else if arg == "--measure-idle" {
                let seconds = args
                    .next()
                    .and_then(|value| value.to_str()?.parse::<u64>().ok())
                    .filter(|&seconds| seconds > 0)
                    .ok_or("--measure-idle needs a number of seconds")?;
                measurement = Measurement::MeasureIdle(Duration::from_secs(seconds));
            } else if arg == "--measure-frames" {
                if !cfg!(feature = "profiler") {
                    return Err("--measure-frames needs a build with the profiler feature \
                         (cargo build --features profiler)"
                        .into());
                }
                let seconds = args
                    .next()
                    .and_then(|value| value.to_str()?.parse::<u64>().ok())
                    .filter(|&seconds| seconds > 0)
                    .ok_or("--measure-frames needs a number of seconds")?;
                measurement = Measurement::MeasureFrames(Duration::from_secs(seconds));
            }
        }
        Ok(measurement)
    }
}

/// The startup milestones reached so far, as offsets from [`milestone::PROCESS_START`] on the
/// monotonic clock. Each is also logged at `info`. Cheap to clone; UI thread only.
#[derive(Clone, Debug)]
pub struct Timeline {
    inner: Rc<RefCell<TimelineInner>>,
}

#[derive(Debug)]
struct TimelineInner {
    origin: Instant,
    marks: Vec<(&'static str, Duration)>,
}

impl Timeline {
    /// Starts the timeline now, at [`milestone::PROCESS_START`].
    pub fn start() -> Timeline {
        // The origin itself, so it reads exactly 0.
        tracing::info!(event = milestone::PROCESS_START, offset_ms = 0.0, "startup");
        Timeline {
            inner: Rc::new(RefCell::new(TimelineInner {
                origin: Instant::now(),
                marks: vec![(milestone::PROCESS_START, Duration::ZERO)],
            })),
        }
    }

    /// Records `event` now; an event already recorded keeps its first time.
    pub fn mark(&self, event: &'static str) {
        let mut inner = self.inner.borrow_mut();
        if inner.marks.iter().any(|(name, _)| *name == event) {
            return;
        }
        let offset = inner.origin.elapsed();
        inner.marks.push((event, offset));
        tracing::info!(event, offset_ms = offset.as_secs_f64() * 1_000.0, "startup");
    }

    /// Whether `event` was recorded.
    pub fn has(&self, event: &str) -> bool {
        self.inner
            .borrow()
            .marks
            .iter()
            .any(|(name, _)| *name == event)
    }

    /// The milestones on one line: `process_start 0.0 ms → gpui_init 41.2 ms → …`.
    pub fn report(&self) -> String {
        self.inner
            .borrow()
            .marks
            .iter()
            .map(|(name, offset)| format!("{name} {:.1} ms", offset.as_secs_f64() * 1_000.0))
            .collect::<Vec<_>>()
            .join(" → ")
    }
}

/// How long a measurement waits for the active repository before reporting without it.
const REPO_READY_TIMEOUT: Duration = Duration::from_secs(15);

/// Records [`milestone::FIRST_FRAME`], [`milestone::REPO_READY`] and
/// [`milestone::STATUS_READY`] for `window`, and carries out `measurement`: when it ends,
/// `finish` gets the report and the app quits. In a normal run it only records the
/// milestones. The watch lets go of the workspace and the repository once the milestones are
/// in (or the repository cannot open, or its working tree cannot be read).
///
/// `first_frame` comes from the window's next frame, so a milestone already on `timeline`
/// counts too: the test platform delivers no frames and the tests mark it themselves.
pub fn watch_startup(
    window: &WindowHandle<Shell>,
    timeline: &Timeline,
    measurement: Measurement,
    finish: impl FnOnce(String) + 'static,
    cx: &mut App,
) {
    let watch = Rc::new(StartupWatch {
        window: (*window).into(),
        timeline: timeline.clone(),
        measurement,
        finish: RefCell::new(Some(Box::new(finish))),
        idle_started: Cell::new(false),
        subscriptions: RefCell::new(Vec::new()),
        observed_model: Cell::new(None),
    });
    let first_frame = Rc::clone(&watch);
    let _ = window.update(cx, |_, window, _| {
        window.on_next_frame(move |_, cx| {
            first_frame.timeline.mark(milestone::FIRST_FRAME);
            first_frame.check(cx);
        });
    });
    let workspace = AppState::global(cx).workspace.clone();
    let on_event = Rc::clone(&watch);
    let on_change = Rc::clone(&watch);
    let subscriptions = [
        cx.subscribe(&workspace, move |_, _: &WorkspaceEvent, cx| {
            on_event.check(cx);
        }),
        cx.observe(&workspace, move |_, cx| on_change.check(cx)),
    ];
    watch.subscriptions.borrow_mut().extend(subscriptions);
    if measurement != Measurement::None {
        let on_timeout = Rc::clone(&watch);
        cx.spawn(async move |cx| {
            cx.background_executor().timer(REPO_READY_TIMEOUT).await;
            cx.update(|cx| on_timeout.started(cx));
        })
        .detach();
    }
    // The workspace may have settled already, with no event left to come.
    watch.check(cx);
}

/// What [`watch_startup`] hands the report to.
type Finish = Box<dyn FnOnce(String)>;

/// The state of [`watch_startup`].
struct StartupWatch {
    /// The main window, whose frames `--measure-frames` reports.
    window: AnyWindowHandle,
    timeline: Timeline,
    measurement: Measurement,
    finish: RefCell<Option<Finish>>,
    idle_started: Cell<bool>,
    /// The workspace and repository observers, dropped once startup has settled.
    subscriptions: RefCell<Vec<Subscription>>,
    /// The repository already observed, so each one is observed once.
    observed_model: Cell<Option<EntityId>>,
}

impl StartupWatch {
    /// Looks at the active repository: records `repo_ready` once its first snapshot is in
    /// and `status_ready` once that snapshot holds the working tree, and moves on once the
    /// window and the repository (if any) are both ready.
    ///
    /// The first snapshot is published before the working tree is read, so it alone does not
    /// settle startup: a measurement that stopped there would report "status shown" for a
    /// window that still says "Reading changes…".
    fn check(self: &Rc<Self>, cx: &mut App) {
        let workspace = AppState::global(cx).workspace.read(cx);
        let (active, loading) = (workspace.active(cx).cloned(), workspace.is_loading());
        let settled = match active {
            Some(model) => {
                let model_ref = model.read(cx);
                let settled = match model_ref.snapshot() {
                    Some(snapshot) => {
                        self.timeline.mark(milestone::REPO_READY);
                        if !snapshot.status_pending {
                            self.timeline.mark(milestone::STATUS_READY);
                        }
                        // A working tree that could not be read is settled without its
                        // milestone: nothing more is coming.
                        !snapshot.status_pending
                            || model_ref.unread_parts().contains(RefreshScope::STATUS)
                    }
                    // A repository that cannot open (missing, failed) is settled without a
                    // snapshot.
                    None => matches!(
                        model_ref.state(),
                        RepoState::Missing | RepoState::Untrusted { .. } | RepoState::Failed { .. }
                    ),
                };
                // Watch this model until its snapshot and its status arrive.
                if !settled && self.observed_model.get() != Some(model.entity_id()) {
                    self.observed_model.set(Some(model.entity_id()));
                    let watch = Rc::clone(self);
                    let subscription = cx.observe(&model, move |_, cx| watch.check(cx));
                    self.subscriptions.borrow_mut().push(subscription);
                }
                settled
            }
            None => !loading,
        };
        if settled && self.timeline.has(milestone::FIRST_FRAME) {
            // Taken out first: the observers hold this watch, and one may be running now.
            let subscriptions = self.subscriptions.take();
            drop(subscriptions);
            self.started(cx);
        }
    }

    /// Startup is over (or timed out): report now, or start the idle window.
    fn started(self: &Rc<Self>, cx: &mut App) {
        match self.measurement {
            Measurement::None => {}
            Measurement::ExitAfterFirstFrame => self.report(self.timeline.report(), cx),
            Measurement::MeasureIdle(window) => {
                if self.idle_started.replace(true) {
                    return;
                }
                let before = IdleSample::now();
                let watch = Rc::clone(self);
                cx.spawn(async move |cx| {
                    cx.background_executor().timer(window).await;
                    let report = match (before, IdleSample::now()) {
                        (Ok(before), Ok(after)) => idle_report(&before, &after),
                        (Err(error), _) | (_, Err(error)) => {
                            format!("cannot measure: {error}")
                        }
                    };
                    cx.update(|cx| watch.report(report, cx));
                })
                .detach();
            }
            Measurement::MeasureFrames(span) => {
                if self.idle_started.replace(true) {
                    return;
                }
                let watch = Rc::clone(self);
                cx.spawn(async move |cx| {
                    cx.background_executor().timer(span).await;
                    cx.update(|cx| {
                        let report = frame_report(watch.window, cx);
                        watch.report(report, cx);
                    });
                })
                .detach();
            }
        }
    }

    /// Hands `report` to the caller once, logs it and quits.
    fn report(&self, report: String, cx: &mut App) {
        let Some(finish) = self.finish.borrow_mut().take() else {
            return;
        };
        tracing::info!(%report, "measurement");
        finish(report);
        cx.quit();
    }
}

/// The main window's frame times and input latencies since it opened, as
/// `--measure-frames` prints them.
#[cfg(feature = "profiler")]
fn frame_report(window: AnyWindowHandle, cx: &mut App) -> String {
    // Each line: how many samples, and their median, 99th percentile and worst.
    macro_rules! spread {
        ($what:expr, $histogram:expr) => {{
            let histogram = &$histogram;
            let ms = |nanos: u64| std::time::Duration::from_nanos(nanos).as_secs_f64() * 1e3;
            format!(
                "{}: {} samples, median {:.1} ms, p99 {:.1} ms, worst {:.1} ms",
                $what,
                histogram.len(),
                ms(histogram.value_at_quantile(0.5)),
                ms(histogram.value_at_quantile(0.99)),
                ms(histogram.max()),
            )
        }};
    }
    window
        .update(cx, |_, window, _| {
            let frames = window.frame_duration_snapshot();
            let input = window.input_latency_snapshot();
            [
                spread!("draw", frames.draw_duration_histogram),
                spread!("change to screen", frames.dirty_to_present_histogram),
                spread!("input to frame", input.latency_histogram),
            ]
            .join("\n")
        })
        .unwrap_or_else(|_| "cannot measure: the window closed".to_owned())
}

/// Without the profiler there is nothing to report; `--measure-frames` is refused before.
#[cfg(not(feature = "profiler"))]
fn frame_report(_: AnyWindowHandle, _: &mut App) -> String {
    "cannot measure: built without the profiler feature".to_owned()
}

/// The process's CPU time and memory at one moment.
#[derive(Clone, Copy, Debug)]
struct IdleSample {
    at: Instant,
    /// utime + stime in clock ticks.
    cpu_ticks: u64,
    /// Proportional set size in kB.
    pss_kb: u64,
}

impl IdleSample {
    fn now() -> Result<IdleSample, String> {
        let stat = std::fs::read_to_string("/proc/self/stat").map_err(|e| e.to_string())?;
        let rollup =
            std::fs::read_to_string("/proc/self/smaps_rollup").map_err(|e| e.to_string())?;
        Ok(IdleSample {
            at: Instant::now(),
            cpu_ticks: cpu_ticks(&stat).ok_or("unreadable /proc/self/stat")?,
            pss_kb: pss_kb(&rollup).ok_or("no Pss in /proc/self/smaps_rollup")?,
        })
    }
}

/// `/proc` reports CPU time in `USER_HZ` ticks, which Linux fixes at 100 per second for user
/// space on every architecture.
const TICKS_PER_SECOND: f64 = 100.0;

/// "idle 60.0 s: CPU 0.02 % (1 ticks), PSS 128.4 MB".
#[expect(
    clippy::cast_precision_loss,
    reason = "tick and kilobyte counts stay far below 2^52"
)]
fn idle_report(before: &IdleSample, after: &IdleSample) -> String {
    let elapsed = after.at.duration_since(before.at).as_secs_f64();
    let ticks = after.cpu_ticks.saturating_sub(before.cpu_ticks);
    let cpu = ticks as f64 / TICKS_PER_SECOND / elapsed.max(f64::EPSILON) * 100.0;
    format!(
        "idle {elapsed:.1} s: CPU {cpu:.2} % ({ticks} ticks), PSS {:.1} MB",
        after.pss_kb as f64 / 1024.0
    )
}

/// utime + stime (fields 14 and 15) of a `/proc/<pid>/stat` line. The command name (field 2)
/// may contain spaces and parentheses, so fields are counted after its last `)`.
fn cpu_ticks(stat: &str) -> Option<u64> {
    let (_, after_name) = stat.rsplit_once(')')?;
    let mut fields = after_name.split_whitespace();
    // `after_name` starts at field 3 (state): utime is the 12th field from there.
    let utime: u64 = fields.nth(11)?.parse().ok()?;
    let stime: u64 = fields.next()?.parse().ok()?;
    Some(utime + stime)
}

/// The `Pss:` line of `/proc/<pid>/smaps_rollup`, in kB.
fn pss_kb(rollup: &str) -> Option<u64> {
    rollup
        .lines()
        .find_map(|line| line.strip_prefix("Pss:"))
        .and_then(|value| value.trim().strip_suffix("kB")?.trim().parse().ok())
}

#[cfg(test)]
mod tests {
    use std::os::unix::net::UnixListener;

    use super::*;

    fn wayland(
        display: impl Into<OsString>,
        runtime_dir: Option<&std::path::Path>,
    ) -> DisplayEnvironment {
        DisplayEnvironment {
            wayland_display: Some(display.into()),
            xdg_runtime_dir: runtime_dir.map(Into::into),
            ..DisplayEnvironment::default()
        }
    }

    #[test]
    fn a_wayland_display_nobody_listens_on_is_a_problem() {
        let dir = tempfile::tempdir().unwrap();
        // No socket at all, by name and by absolute path.
        let missing = wayland("wayland-9", Some(dir.path())).problem().unwrap();
        assert!(missing.starts_with("cannot reach the display: no Wayland compositor answers"));
        assert!(missing.contains(&dir.path().join("wayland-9").display().to_string()));
        assert!(!missing.contains('\n'), "one line: {missing}");
        assert!(wayland(dir.path().join("gone"), None).problem().is_some());
        // A socket file whose compositor has exited.
        let stale = dir.path().join("wayland-1");
        drop(UnixListener::bind(&stale).unwrap());
        assert!(stale.exists());
        assert!(wayland("wayland-1", Some(dir.path())).problem().is_some());
        // A name with nowhere to look it up.
        let no_dir = wayland("wayland-1", None).problem().unwrap();
        assert!(no_dir.contains("XDG_RUNTIME_DIR is not set"), "{no_dir}");
    }

    #[test]
    fn a_wayland_display_that_answers_is_no_problem() {
        let dir = tempfile::tempdir().unwrap();
        let _compositor = UnixListener::bind(dir.path().join("wayland-1")).unwrap();
        assert_eq!(wayland("wayland-1", Some(dir.path())).problem(), None);
        assert_eq!(wayland(dir.path().join("wayland-1"), None).problem(), None);
        // An inherited connection is used instead of the name, so the name is not probed.
        let inherited = DisplayEnvironment {
            wayland_socket: Some("5".into()),
            ..wayland("wayland-9", Some(dir.path()))
        };
        assert_eq!(inherited.problem(), None);
    }

    #[test]
    fn wayland_wins_over_x11_and_nothing_named_starts_headless() {
        let dir = tempfile::tempdir().unwrap();
        // GPUI connects to Wayland when it is named, whatever DISPLAY says.
        let both = DisplayEnvironment {
            x11_display: Some(":0".into()),
            ..wayland("wayland-9", Some(dir.path()))
        };
        assert!(both.problem().unwrap().contains("Wayland"));
        assert!(!both.names_no_display());
        let none = DisplayEnvironment::default();
        assert_eq!(none.problem(), None);
        assert!(none.names_no_display());
        // Empty counts as unset, as in GPUI.
        let empty = DisplayEnvironment {
            wayland_display: Some(OsString::new()),
            x11_display: Some(OsString::new()),
            ..DisplayEnvironment::default()
        };
        assert_eq!(empty.problem(), None);
        assert!(empty.names_no_display());
    }

    #[test]
    fn only_local_x11_displays_are_probed() {
        assert_eq!(local_x11_display(":0"), Some(0));
        assert_eq!(local_x11_display(":12.1"), Some(12));
        assert_eq!(local_x11_display("unix:3"), Some(3));
        assert_eq!(local_x11_display("example.org:0"), None);
        assert_eq!(local_x11_display("/tmp/launch/org.x:0"), None);
        assert_eq!(local_x11_display("nonsense"), None);
        // No X server runs display 4000 on a test machine.
        let stale = DisplayEnvironment {
            x11_display: Some(":4000".into()),
            ..DisplayEnvironment::default()
        };
        let problem = stale.problem().unwrap();
        assert!(
            problem.contains("no X server answers at /tmp/.X11-unix/X4000"),
            "{problem}"
        );
        let remote = DisplayEnvironment {
            x11_display: Some("example.org:0".into()),
            ..DisplayEnvironment::default()
        };
        assert_eq!(remote.problem(), None);
    }

    #[test]
    fn measure_frames_takes_seconds_and_needs_the_profiler() {
        let args = |list: &[&str]| list.iter().map(OsString::from).collect::<Vec<_>>();
        let parsed = Measurement::from_args(&args(&["--measure-frames", "5"]));
        if cfg!(feature = "profiler") {
            assert_eq!(
                parsed,
                Ok(Measurement::MeasureFrames(Duration::from_secs(5)))
            );
            assert!(Measurement::from_args(&args(&["--measure-frames"])).is_err());
            assert!(Measurement::from_args(&args(&["--measure-frames", "0"])).is_err());
        } else {
            assert!(parsed.is_err_and(|error| error.contains("profiler")));
        }
    }

    #[test]
    fn cpu_ticks_add_utime_and_stime_after_the_command_name() {
        // A command name with a space and a parenthesis; utime 1234, stime 56.
        let stat = "4242 (my (odd) app) S 1 4242 4242 0 -1 4194560 2000 0 0 0 1234 56 0 0 \
                    20 0 12 0 9999 123456789 3000 18446744073709551615";
        assert_eq!(cpu_ticks(stat), Some(1290));
        assert_eq!(cpu_ticks("garbage"), None);
    }

    #[test]
    fn pss_is_read_in_kilobytes() {
        let rollup = "55d0c0de0000-7ffd00000000 ---p 00000000 00:00 0  [rollup]\n\
                      Rss:              201000 kB\n\
                      Pss:              131072 kB\n\
                      Pss_Anon:          90000 kB\n";
        assert_eq!(pss_kb(rollup), Some(131_072));
        assert_eq!(pss_kb("Rss: 1 kB\n"), None);
    }

    #[test]
    fn the_idle_report_gives_cpu_as_a_share_of_the_window() {
        let at = Instant::now();
        let before = IdleSample {
            at,
            cpu_ticks: 500,
            pss_kb: 100_000,
        };
        let after = IdleSample {
            at: at + Duration::from_secs(60),
            cpu_ticks: 506,
            pss_kb: 131_072,
        };
        // 6 ticks = 60 ms of CPU in 60 s = 0.1 %.
        assert_eq!(
            idle_report(&before, &after),
            "idle 60.0 s: CPU 0.10 % (6 ticks), PSS 128.0 MB"
        );
    }
}
