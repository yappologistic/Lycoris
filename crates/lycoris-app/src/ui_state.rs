//! Interface state that comes back at the next launch without being a setting: where the
//! window was, whether the sidebar is collapsed, the screen each repository showed last.
//!
//! [`UiState`] keeps every remembered value in memory. Reading one ([`UiState::get`]) is a
//! map lookup, so views read it while they are built; changing one ([`UiState::set`]) updates
//! the map at once and schedules the write.
//!
//! # Launch
//!
//! The values come from [`lycoris_store::DataDb::ui_state_at_open`], which the store read
//! when it opened the database, before the event loop. `init` copies them, so
//! [`launch_window_bounds`] and [`crate::Shell::new`] restore from memory: no query runs
//! between [`crate::init`] and the first frame, and nothing restored arrives in a later one.
//!
//! # Saving
//!
//! Changes are written off the UI thread, [`SAVE_DELAY`] after the last one (one timer
//! while something is unsaved, one transaction per write, the latest value of a key wins),
//! and when the app quits. The task that writes starts with the first write: a launch that
//! changes nothing starts none. A write that fails is logged and tried again with the next
//! change or at quit: losing a remembered value only costs a default.
//!
//! # The window
//!
//! [`WindowGeometry`] is the window's size, its position and whether it was maximized. The
//! shell records it [`WINDOW_REST`] after the window last moved or resized
//! (`remember_window`), reading the window only then: a drag costs no write, and a
//! maximize is seen as one change even where the resize and the state change arrive apart.
//! While the window is maximized the last floating size is kept, so un-maximizing after a
//! restart gives the window its old size back; full screen is not remembered (the next
//! launch opens the window as it was before).
//!
//! [`fit_to_displays`] puts a remembered window onto the displays that exist now: a window
//! whose display is gone, or that would open partly outside every display, is moved (and
//! shrunk if it must be) onto the display it overlaps most, else centred on the primary one.
//!
//! **Wayland** gives a client neither its window's position nor a way to set one: there only
//! the size and the maximized state are remembered and restored, and the compositor places
//! the window. X11 restores the position too.
//!
//! # What else is remembered
//!
//! The same store keeps a few view choices for the screens that own them: the width of each
//! pane a splitter resizes (`pane_width`, by the splitter's id), the view switches
//! (`view_flag`: the folder tree in Changes, History's graph), which commits History walks
//! per repository (`repository_view`), and whether the merge box's "Delete the branch
//! after merging" was ticked at the last merge in a GitHub repository
//! (`merge_deletes_branch`). The merge method needs no memory here: GitHub reports the
//! viewer's last one per repository, and the merge box offers it first.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use futures::StreamExt as _;
use futures::channel::{mpsc, oneshot};
use gpui::{
    App, AppContext as _, Bounds, Context, Entity, Global, Pixels, Point, Size, Subscription, Task,
    Window, WindowBounds, point, px, size,
};
use lycoris_git::RemoteRepo;
use lycoris_store::{DataDb, RepoId, StoreError, UiScope, UiStateChange};
use lycoris_theme::metrics;

use crate::{Screen, SidebarMode};

/// How long after the last change the remembered values are written.
pub const SAVE_DELAY: Duration = Duration::from_millis(400);

/// How long the window must rest after a move or a resize before its place is recorded.
pub const WINDOW_REST: Duration = Duration::from_millis(200);

/// The app-wide key of the main window's [`WindowGeometry`].
const WINDOW_KEY: &str = "window";
/// The app-wide key of the sidebar choice (`sidebar_choice`).
const SIDEBAR_KEY: &str = "sidebar";
/// The per-repository key of the screen shown last.
const SCREEN_KEY: &str = "screen";

/// The compositor name GPUI reports on Wayland, where window positions are unknown.
const WAYLAND: &str = "Wayland";

type Key = (UiScope, String);

/// A batch on its way to the database: the keys in it, and where the write's result arrives.
type Sent = (Vec<Key>, oneshot::Receiver<Result<(), StoreError>>);

/// Changes handed to the writer: each key with its new value, `None` to forget it.
struct Batch {
    changes: Vec<(UiScope, String, Option<String>)>,
    done: oneshot::Sender<Result<(), StoreError>>,
}

/// The background task that writes batches, one transaction each, in the order they were
/// sent (two writes of one key must not overtake each other).
struct Writer {
    batches: mpsc::UnboundedSender<Batch>,
    _task: Task<()>,
}

impl Writer {
    fn start(db: Arc<DataDb>, writes: Arc<AtomicUsize>, cx: &App) -> Writer {
        let (batches, mut received) = mpsc::unbounded::<Batch>();
        let task = cx.background_spawn(async move {
            while let Some(batch) = received.next().await {
                let changes: Vec<UiStateChange<'_>> = batch
                    .changes
                    .iter()
                    .map(|(scope, key, value)| UiStateChange {
                        scope: *scope,
                        key,
                        value: value.as_deref(),
                    })
                    .collect();
                let result = db.write_ui_state(&changes);
                writes.fetch_add(1, Ordering::SeqCst);
                let _ = batch.done.send(result);
            }
        });
        Writer {
            batches,
            _task: task,
        }
    }
}

/// The installed [`UiState`].
struct Installed(Entity<UiState>);

impl Global for Installed {}

/// The remembered interface state (module docs).
pub struct UiState {
    db: Arc<DataDb>,
    values: HashMap<Key, String>,
    /// Keys changed since the last write: saved if in `values`, else forgotten.
    unsaved: HashSet<Key>,
    /// The last change on the executor's clock; the save timer waits for it to be old enough.
    last_change: Option<Instant>,
    save_timer: Option<Task<()>>,
    /// Started by the first write.
    writer: Option<Writer>,
    writes: Arc<AtomicUsize>,
    _quit: Subscription,
}

impl std::fmt::Debug for UiState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UiState")
            .field("values", &self.values.len())
            .field("unsaved", &self.unsaved.len())
            .finish_non_exhaustive()
    }
}

/// Installs the [`UiState`] over `db`, holding what the database had when it was opened.
/// Reads nothing from disk. [`crate::init`] calls it before anything draws.
pub(crate) fn init(db: Arc<DataDb>, cx: &mut App) {
    let state = cx.new(|cx| UiState::new(db, cx));
    cx.set_global(Installed(state));
}

impl UiState {
    /// The state over `db`: the values it read at open, and a last write when the app quits.
    fn new(db: Arc<DataDb>, cx: &mut Context<'_, Self>) -> UiState {
        let values = db
            .ui_state_at_open()
            .iter()
            .map(|entry| ((entry.scope, entry.key.clone()), entry.value.clone()))
            .collect();
        let quit = cx.on_app_quit(|this, cx| {
            let sent = this.send_unsaved(cx);
            async move {
                if let Some((_, result)) = sent
                    && let Ok(Err(error)) = result.await
                {
                    tracing::warn!(%error, "could not save the interface state at quit");
                }
            }
        });
        UiState {
            db,
            values,
            unsaved: HashSet::new(),
            last_change: None,
            save_timer: None,
            writer: None,
            writes: Arc::new(AtomicUsize::new(0)),
            _quit: quit,
        }
    }

    /// The installed state; `None` before [`crate::init`].
    pub fn global(cx: &App) -> Option<Entity<UiState>> {
        cx.try_global::<Installed>()
            .map(|installed| installed.0.clone())
    }

    /// The remembered value of `key` in `scope`. Memory only.
    pub fn get(&self, scope: UiScope, key: &str) -> Option<&str> {
        self.values
            .get(&(scope, key.to_owned()))
            .map(String::as_str)
    }

    /// Remembers `value` for `key` in `scope`, or forgets the key with `None`, and schedules
    /// the write. Setting the value a key already has does nothing.
    pub fn set(
        &mut self,
        scope: UiScope,
        key: &str,
        value: Option<String>,
        cx: &mut Context<'_, Self>,
    ) {
        let key = (scope, key.to_owned());
        if self.values.get(&key) == value.as_ref() {
            return;
        }
        match value {
            Some(value) => self.values.insert(key.clone(), value),
            None => self.values.remove(&key),
        };
        self.unsaved.insert(key);
        self.last_change = Some(cx.background_executor().now());
        self.arm_save_timer(cx);
    }

    /// How many batches this state has written to the database (each one transaction).
    pub fn writes(&self) -> usize {
        self.writes.load(Ordering::SeqCst)
    }

    /// Whether a change waits to be written.
    pub fn has_unsaved(&self) -> bool {
        !self.unsaved.is_empty()
    }

    /// Writes every unsaved change now, without waiting for [`SAVE_DELAY`].
    pub fn save_now(&mut self, cx: &mut Context<'_, Self>) {
        self.save_timer = None;
        let Some((keys, result)) = self.send_unsaved(cx) else {
            return;
        };
        cx.spawn(async move |this, cx| {
            if let Ok(Err(error)) = result.await {
                tracing::warn!(%error, values = keys.len(), "could not save the interface state");
                // Kept unsaved: the next change or the quit writes them again.
                this.update(cx, |this, _| this.unsaved.extend(keys)).ok();
            }
        })
        .detach();
    }

    /// Starts the save timer unless it runs. It wakes [`SAVE_DELAY`] after the last change,
    /// sleeping again for the rest when something changed meanwhile, so a burst of changes
    /// costs one timer and one write.
    fn arm_save_timer(&mut self, cx: &mut Context<'_, Self>) {
        if self.save_timer.is_some() {
            return;
        }
        self.save_timer = Some(cx.spawn(async move |this, cx| {
            let mut wait = SAVE_DELAY;
            loop {
                cx.background_executor().timer(wait).await;
                let rest = this.update(cx, |this, cx| {
                    let now = cx.background_executor().now();
                    let idle = this
                        .last_change
                        .map_or(SAVE_DELAY, |at| now.saturating_duration_since(at));
                    if let Some(rest) = SAVE_DELAY.checked_sub(idle).filter(|rest| !rest.is_zero())
                    {
                        return Some(rest);
                    }
                    this.save_now(cx);
                    None
                });
                match rest {
                    Ok(Some(rest)) => wait = rest,
                    Ok(None) | Err(_) => return,
                }
            }
        }));
    }

    /// Hands every unsaved change to the writer, starting it at the first call. Returns the
    /// keys sent and where the write's result arrives; `None` when nothing was unsaved.
    fn send_unsaved(&mut self, cx: &App) -> Option<Sent> {
        if self.unsaved.is_empty() {
            return None;
        }
        let keys: Vec<Key> = self.unsaved.drain().collect();
        let changes = keys
            .iter()
            .map(|key| (key.0, key.1.clone(), self.values.get(key).cloned()))
            .collect();
        let (done, result) = oneshot::channel();
        let writer = self
            .writer
            .get_or_insert_with(|| Writer::start(self.db.clone(), self.writes.clone(), cx));
        if writer
            .batches
            .unbounded_send(Batch { changes, done })
            .is_err()
        {
            debug_assert!(false, "the interface state writer stopped before its state");
            return None;
        }
        Some((keys, result))
    }
}

/// Reads one remembered value; `None` also before [`crate::init`].
fn value(scope: UiScope, key: &str, cx: &App) -> Option<String> {
    let state = UiState::global(cx)?;
    state.read(cx).get(scope, key).map(str::to_owned)
}

/// Remembers or forgets one value; does nothing before [`crate::init`].
fn remember(scope: UiScope, key: &str, value: Option<String>, cx: &mut App) {
    if let Some(state) = UiState::global(cx) {
        state.update(cx, |state, cx| state.set(scope, key, value, cx));
    }
}

/// The main window's remembered size, place and maximized state.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindowGeometry {
    /// The top-left corner in the desktop's coordinates; `None` where the display server
    /// keeps it to itself (Wayland).
    pub origin: Option<Point<Pixels>>,
    /// The size of the floating (not maximized) window.
    pub size: Size<Pixels>,
    /// Whether the window was maximized; `origin` and `size` are then what it returns to.
    pub maximized: bool,
}

impl WindowGeometry {
    /// The stored text: `1280x800`, then `@100,50` when the position is known, then
    /// ` maximized`.
    pub fn encode(&self) -> String {
        let size = format!(
            "{}x{}",
            f32::from(self.size.width),
            f32::from(self.size.height)
        );
        let origin = self.origin.map_or_else(String::new, |origin| {
            format!("@{},{}", f32::from(origin.x), f32::from(origin.y))
        });
        let maximized = if self.maximized { " maximized" } else { "" };
        format!("{size}{origin}{maximized}")
    }

    /// Reads [`WindowGeometry::encode`]'s text. `None` for anything else, and for a size
    /// that is not a positive finite number: such a value is ignored and the window opens at
    /// its default.
    pub fn decode(text: &str) -> Option<WindowGeometry> {
        let (rect, maximized) = match text.strip_suffix(" maximized") {
            Some(rect) => (rect, true),
            None => (text, false),
        };
        let (size_text, origin_text) = match rect.split_once('@') {
            Some((size_text, origin_text)) => (size_text, Some(origin_text)),
            None => (rect, None),
        };
        let (width, height) = pair(size_text, 'x')?;
        if width <= 0. || height <= 0. {
            return None;
        }
        let origin = match origin_text {
            Some(origin_text) => {
                let (x, y) = pair(origin_text, ',')?;
                Some(point(px(x), px(y)))
            }
            None => None,
        };
        Some(WindowGeometry {
            origin,
            size: size(px(width), px(height)),
            maximized,
        })
    }

    /// What to remember once the window reports `bounds`, given what was remembered before.
    /// `positions` says whether the display server tells a window where it is.
    ///
    /// A floating window is remembered as it is. A maximized one keeps the floating size
    /// remembered before (the platforms disagree on what a maximized window reports as its
    /// own). A full-screen window changes nothing: `None`.
    pub fn observed(
        previous: Option<WindowGeometry>,
        bounds: WindowBounds,
        positions: bool,
    ) -> Option<WindowGeometry> {
        match bounds {
            WindowBounds::Windowed(bounds) => Some(WindowGeometry {
                origin: positions.then_some(bounds.origin),
                size: bounds.size,
                maximized: false,
            }),
            WindowBounds::Maximized(bounds) => Some(WindowGeometry {
                maximized: true,
                ..previous.unwrap_or(WindowGeometry {
                    origin: None,
                    size: bounds.size,
                    maximized: true,
                })
            }),
            WindowBounds::Fullscreen(_) => None,
        }
    }
}

/// Two finite numbers around `separator`.
fn pair(text: &str, separator: char) -> Option<(f32, f32)> {
    let (first, second) = text.split_once(separator)?;
    let first: f32 = first.parse().ok()?;
    let second: f32 = second.parse().ok()?;
    (first.is_finite() && second.is_finite()).then_some((first, second))
}

/// Where a window remembered as `geometry` opens on `displays` (their usable areas, the
/// primary one first), so that it never opens outside them:
///
/// - its size is at least `min` and at most the display's (the display wins when it is
///   smaller than `min`);
/// - a window that lies within one display stays where it was;
/// - one that overlaps a display only partly is moved onto the display it overlaps most;
/// - one that overlaps none (its display is gone) is centred on the first display;
/// - without a remembered position it is centred on the largest display.
///
/// `slack` is how far a window may reach past its display's edges and still count as inside:
/// the transparent band a client-decorated window carries around its frame.
///
/// Displays without an area are ignored; with none left there is nothing to fit to, and the
/// window keeps its remembered place.
pub fn fit_to_displays(
    geometry: &WindowGeometry,
    displays: &[Bounds<Pixels>],
    min: Size<Pixels>,
    slack: Pixels,
) -> Bounds<Pixels> {
    let wanted = Rect {
        left: geometry.origin.map_or(0., |origin| f32::from(origin.x)),
        top: geometry.origin.map_or(0., |origin| f32::from(origin.y)),
        width: f32::from(geometry.size.width).max(f32::from(min.width)),
        height: f32::from(geometry.size.height).max(f32::from(min.height)),
    };
    let slack = f32::from(slack).max(0.);
    let displays: Vec<Rect> = displays
        .iter()
        .map(|display| Rect {
            left: f32::from(display.origin.x),
            top: f32::from(display.origin.y),
            width: f32::from(display.size.width),
            height: f32::from(display.size.height),
        })
        .filter(|display| display.width > 0. && display.height > 0.)
        .collect();
    let Some(first) = displays.first().copied() else {
        return wanted.bounds();
    };
    let (display, place) = if geometry.origin.is_some() {
        let most_overlapped = displays
            .iter()
            .map(|display| (display, display.overlap(&wanted)))
            .filter(|(_, overlap)| *overlap > 0.)
            // The first of equals, so the primary display wins a tie.
            .fold(None::<(&Rect, f32)>, |best, candidate| match best {
                Some(best) if best.1 >= candidate.1 => Some(best),
                _ => Some(candidate),
            });
        match most_overlapped {
            Some((display, _)) => (*display, Place::Keep),
            None => (first, Place::Centre),
        }
    } else {
        let largest = displays.iter().fold(first, |best, display| {
            if display.width * display.height > best.width * best.height {
                *display
            } else {
                best
            }
        });
        (largest, Place::Centre)
    };
    let width = wanted.width.min(display.width + 2. * slack);
    let height = wanted.height.min(display.height + 2. * slack);
    let (left, top) = match place {
        Place::Keep => (
            wanted
                .left
                .min(display.left + display.width + slack - width)
                .max(display.left - slack),
            wanted
                .top
                .min(display.top + display.height + slack - height)
                .max(display.top - slack),
        ),
        Place::Centre => (
            display.left + (display.width - width) / 2.,
            display.top + (display.height - height) / 2.,
        ),
    };
    Rect {
        left,
        top,
        width,
        height,
    }
    .bounds()
}

/// Whether [`fit_to_displays`] keeps the remembered corner (moved inside) or centres.
#[derive(Clone, Copy)]
enum Place {
    Keep,
    Centre,
}

/// A rectangle in plain numbers, for [`fit_to_displays`]'s arithmetic.
#[derive(Clone, Copy)]
struct Rect {
    left: f32,
    top: f32,
    width: f32,
    height: f32,
}

impl Rect {
    /// The area shared with `other`; zero when they only touch or are apart.
    fn overlap(&self, other: &Rect) -> f32 {
        let width =
            (self.left + self.width).min(other.left + other.width) - self.left.max(other.left);
        let height =
            (self.top + self.height).min(other.top + other.height) - self.top.max(other.top);
        if width > 0. && height > 0. {
            width * height
        } else {
            0.
        }
    }

    fn bounds(&self) -> Bounds<Pixels> {
        Bounds {
            origin: point(px(self.left), px(self.top)),
            size: size(px(self.width), px(self.height)),
        }
    }
}

/// The main window's remembered geometry, if any was stored and can be read.
pub fn window_geometry(cx: &App) -> Option<WindowGeometry> {
    value(UiScope::App, WINDOW_KEY, cx)
        .as_deref()
        .and_then(WindowGeometry::decode)
}

/// How the main window opens: where it was (module docs), fitted to the displays connected
/// now, or centred on the primary display at its default size when nothing is remembered.
/// Reads memory only.
pub fn launch_window_bounds(cx: &App) -> WindowBounds {
    let Some(geometry) = window_geometry(cx) else {
        return WindowBounds::Windowed(Bounds::centered(None, metrics::WINDOW_DEFAULT_SIZE, cx));
    };
    let positions = positions_known(cx);
    let geometry = WindowGeometry {
        origin: geometry.origin.filter(|_| positions),
        ..geometry
    };
    let primary = cx.primary_display().map(|display| display.id());
    let mut displays = cx.displays();
    // The primary display first: it takes a window whose own display is gone.
    displays.sort_by_key(|display| Some(display.id()) != primary);
    let displays: Vec<Bounds<Pixels>> = displays
        .iter()
        .map(|display| display.visible_bounds())
        .collect();
    let bounds = fit_to_displays(
        &geometry,
        &displays,
        metrics::WINDOW_MIN_SIZE,
        metrics::WINDOW_SHADOW_BAND,
    );
    if geometry.maximized {
        WindowBounds::Maximized(bounds)
    } else {
        WindowBounds::Windowed(bounds)
    }
}

/// Records where `window` is now as the main window's geometry. The shell calls it once the
/// window has rested for [`WINDOW_REST`].
pub(crate) fn remember_window(window: &Window, cx: &mut App) {
    let observed = WindowGeometry::observed(
        window_geometry(cx),
        window.window_bounds(),
        positions_known(cx),
    );
    if let Some(geometry) = observed {
        remember(UiScope::App, WINDOW_KEY, Some(geometry.encode()), cx);
    }
}

/// Whether the display server tells a window where it is (every one but Wayland).
fn positions_known(cx: &App) -> bool {
    cx.compositor_name() != WAYLAND
}

/// The sidebar mode the user chose with the toggle, and whether the window was narrower than
/// the rail breakpoint when they did; `None` while the sidebar follows the window's width.
pub(crate) fn sidebar_choice(cx: &App) -> Option<(SidebarMode, bool)> {
    let text = value(UiScope::App, SIDEBAR_KEY, cx)?;
    let (mode, width) = text.split_once('@')?;
    let mode = match mode {
        "rail" => SidebarMode::Rail,
        "expanded" => SidebarMode::Expanded,
        _ => return None,
    };
    let narrow = match width {
        "narrow" => true,
        "wide" => false,
        _ => return None,
    };
    Some((mode, narrow))
}

/// Remembers the user's sidebar choice (see [`sidebar_choice`]), or forgets it with `None`.
pub(crate) fn remember_sidebar(choice: Option<(SidebarMode, bool)>, cx: &mut App) {
    let text = choice.map(|(mode, narrow)| {
        let mode = match mode {
            SidebarMode::Rail => "rail",
            SidebarMode::Expanded => "expanded",
        };
        let width = if narrow { "narrow" } else { "wide" };
        format!("{mode}@{width}")
    });
    remember(UiScope::App, SIDEBAR_KEY, text, cx);
}

/// The stored name of a repository screen; `None` for a screen that does not belong to a
/// repository, which is never remembered for one. The names are part of the stored format:
/// a renamed screen keeps its name here.
fn screen_name(screen: Screen) -> Option<&'static str> {
    match screen {
        Screen::Changes => Some("changes"),
        Screen::History => Some("history"),
        Screen::Branches => Some("branches"),
        Screen::Stashes => Some("stashes"),
        Screen::Code => Some("code"),
        Screen::PullRequests => Some("pull-requests"),
        Screen::Issues => Some("issues"),
        Screen::Actions => Some("actions"),
        Screen::Releases => Some("releases"),
        Screen::FirstRun | Screen::Settings | Screen::Inbox | Screen::Search => None,
    }
}

/// The repository screen stored as `name`; `None` for a name this build does not know.
fn screen_named(name: &str) -> Option<Screen> {
    Screen::ALL
        .iter()
        .copied()
        .find(|screen| screen_name(*screen) == Some(name))
}

/// The screen each repository showed last, as remembered.
pub(crate) fn last_screens(cx: &App) -> HashMap<RepoId, Screen> {
    let Some(state) = UiState::global(cx) else {
        return HashMap::new();
    };
    state
        .read(cx)
        .values
        .iter()
        .filter_map(|((scope, key), name)| match scope {
            UiScope::Repository(id) if key == SCREEN_KEY => Some((*id, screen_named(name)?)),
            _ => None,
        })
        .collect()
}

/// Remembers `screen` as the one `repo` showed last. Screens that do not belong to a
/// repository are not remembered.
pub(crate) fn remember_screen(repo: RepoId, screen: Screen, cx: &mut App) {
    if let Some(name) = screen_name(screen) {
        remember(
            UiScope::Repository(repo),
            SCREEN_KEY,
            Some(name.to_owned()),
            cx,
        );
    }
}

/// The remembered width of the pane that the splitter `id` resizes, kept within `range`
/// (the splitter's own limits, which may have changed since); `default` when none is
/// remembered.
pub(crate) fn pane_width(id: &str, default: Pixels, range: (Pixels, Pixels), cx: &App) -> Pixels {
    value(UiScope::App, &pane_key(id), cx)
        .and_then(|text| text.parse::<f32>().ok())
        .filter(|width| width.is_finite())
        .map_or(default, |width| px(width).clamp(range.0, range.1))
}

/// Remembers the width of the pane that the splitter `id` resizes. Called for every step of
/// a drag: the value changes in memory and is written once the drag rests.
pub(crate) fn remember_pane_width(id: &str, width: Pixels, cx: &mut App) {
    let width = f32::from(width).to_string();
    remember(UiScope::App, &pane_key(id), Some(width), cx);
}

fn pane_key(id: &str) -> String {
    format!("pane/{id}")
}

/// A remembered view switch (the folder tree in Changes, History's graph); `None` when the
/// user never touched it.
pub(crate) fn view_flag(name: &str, cx: &App) -> Option<bool> {
    match value(UiScope::App, &view_key(name), cx)?.as_str() {
        "on" => Some(true),
        "off" => Some(false),
        _ => None,
    }
}

/// Remembers a view switch (see [`view_flag`]).
pub(crate) fn remember_view_flag(name: &str, on: bool, cx: &mut App) {
    let text = if on { "on" } else { "off" };
    remember(UiScope::App, &view_key(name), Some(text.to_owned()), cx);
}

/// A view choice remembered for one repository (which commits History walks), as the text
/// its owner stored.
pub(crate) fn repository_view(repo: RepoId, name: &str, cx: &App) -> Option<String> {
    value(UiScope::Repository(repo), &view_key(name), cx)
}

/// Remembers a view choice for one repository (see [`repository_view`]).
pub(crate) fn remember_repository_view(repo: RepoId, name: &str, choice: &str, cx: &mut App) {
    remember(
        UiScope::Repository(repo),
        &view_key(name),
        Some(choice.to_owned()),
        cx,
    );
}

fn view_key(name: &str) -> String {
    format!("view/{name}")
}

/// Whether the merge box's "Delete the branch after merging" was ticked at the last merge
/// sent for the GitHub repository `repo`.
pub(crate) fn merge_deletes_branch(repo: &RemoteRepo, cx: &App) -> bool {
    value(UiScope::App, &merge_delete_key(repo), cx).is_some()
}

/// Remembers the tick of [`merge_deletes_branch`]; unticked is the default and stores
/// nothing.
pub(crate) fn remember_merge_deletes_branch(repo: &RemoteRepo, ticked: bool, cx: &mut App) {
    remember(
        UiScope::App,
        &merge_delete_key(repo),
        ticked.then(|| "on".to_owned()),
        cx,
    );
}

fn merge_delete_key(repo: &RemoteRepo) -> String {
    let RemoteRepo { host, owner, name } = repo;
    format!("merge-delete/{host}/{owner}/{name}")
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: Size<Pixels> = Size {
        width: px(800.),
        height: px(500.),
    };

    fn rect(left: f32, top: f32, width: f32, height: f32) -> Bounds<Pixels> {
        Bounds {
            origin: point(px(left), px(top)),
            size: size(px(width), px(height)),
        }
    }

    fn at(left: f32, top: f32, width: f32, height: f32) -> WindowGeometry {
        WindowGeometry {
            origin: Some(point(px(left), px(top))),
            size: size(px(width), px(height)),
            maximized: false,
        }
    }

    fn fit(geometry: &WindowGeometry, displays: &[Bounds<Pixels>]) -> Bounds<Pixels> {
        fit_to_displays(geometry, displays, MIN, px(0.))
    }

    #[test]
    fn geometry_round_trips_through_its_text() {
        let floating = at(100., -50.5, 1280., 800.);
        assert_eq!(floating.encode(), "1280x800@100,-50.5");
        assert_eq!(WindowGeometry::decode(&floating.encode()), Some(floating));

        let maximized = WindowGeometry {
            maximized: true,
            ..floating
        };
        assert_eq!(maximized.encode(), "1280x800@100,-50.5 maximized");
        assert_eq!(WindowGeometry::decode(&maximized.encode()), Some(maximized));

        let no_position = WindowGeometry {
            origin: None,
            size: size(px(1437.5), px(900.)),
            maximized: true,
        };
        assert_eq!(no_position.encode(), "1437.5x900 maximized");
        assert_eq!(
            WindowGeometry::decode(&no_position.encode()),
            Some(no_position)
        );
    }

    #[test]
    fn text_that_is_not_a_geometry_is_ignored() {
        for text in [
            "",
            "maximized",
            "1280",
            "1280x",
            "x800",
            "0x800",
            "1280x-1",
            "NaNx800",
            "infx800",
            "1280x800@",
            "1280x800@5",
            "1280x800@a,b",
            "1280x800@inf,0",
            "1280x800 fullscreen",
        ] {
            assert_eq!(WindowGeometry::decode(text), None, "{text:?}");
        }
    }

    #[test]
    fn a_window_inside_a_display_stays_where_it_was() {
        let displays = [rect(0., 0., 1920., 1080.), rect(1920., 0., 2560., 1440.)];
        assert_eq!(
            fit(&at(100., 60., 1200., 800.), &displays),
            rect(100., 60., 1200., 800.)
        );
        // On the second display too, and when it fills its display exactly.
        assert_eq!(
            fit(&at(2000., 300., 2000., 1000.), &displays),
            rect(2000., 300., 2000., 1000.)
        );
        assert_eq!(
            fit(&at(0., 0., 1920., 1080.), &displays),
            rect(0., 0., 1920., 1080.)
        );
    }

    #[test]
    fn a_window_past_an_edge_is_moved_onto_the_display_it_overlaps_most() {
        let displays = [rect(0., 0., 1920., 1080.), rect(1920., 0., 2560., 1440.)];
        // Past the right and bottom edges of the only display it touches.
        assert_eq!(
            fit(&at(1000., 700., 1200., 800.), &displays[..1]),
            rect(720., 280., 1200., 800.)
        );
        // Past the left and top edges.
        assert_eq!(
            fit(&at(-300., -40., 1200., 800.), &displays),
            rect(0., 0., 1200., 800.)
        );
        // Across two displays: onto the one that holds most of it.
        assert_eq!(
            fit(&at(1500., 100., 1200., 800.), &displays),
            rect(1920., 100., 1200., 800.)
        );
        assert_eq!(
            fit(&at(1000., 100., 1200., 800.), &displays),
            rect(720., 100., 1200., 800.)
        );
    }

    #[test]
    fn a_window_whose_display_is_gone_is_centred_on_the_primary_one() {
        let laptop = [rect(0., 0., 1920., 1080.)];
        // It was on an external display to the right, and one above.
        assert_eq!(
            fit(&at(2500., 200., 1200., 800.), &laptop),
            rect(360., 140., 1200., 800.)
        );
        assert_eq!(
            fit(&at(100., -1300., 1200., 800.), &laptop),
            rect(360., 140., 1200., 800.)
        );
        // Touching an edge from outside is not on the display.
        assert_eq!(
            fit(&at(1920., 0., 1200., 800.), &laptop),
            rect(360., 140., 1200., 800.)
        );
    }

    #[test]
    fn a_window_larger_than_its_display_shrinks_to_it_and_never_below_the_minimum() {
        let small = [rect(0., 0., 1366., 768.)];
        assert_eq!(
            fit(&at(50., 50., 2400., 1300.), &small),
            rect(0., 0., 1366., 768.)
        );
        // A stored size under the minimum grows to it.
        assert_eq!(
            fit(&at(10., 10., 300., 200.), &small),
            rect(10., 10., 800., 500.)
        );
        // A display smaller than the minimum wins: the window must fit on it.
        let tiny = [rect(0., 0., 640., 480.)];
        assert_eq!(
            fit(&at(0., 0., 1280., 800.), &tiny),
            rect(0., 0., 640., 480.)
        );
    }

    #[test]
    fn without_a_position_the_window_is_centred_on_the_largest_display() {
        let displays = [rect(0., 0., 1920., 1080.), rect(1920., 0., 2560., 1440.)];
        let stored = WindowGeometry {
            origin: None,
            size: size(px(2200.), px(1200.)),
            maximized: false,
        };
        assert_eq!(fit(&stored, &displays), rect(2100., 120., 2200., 1200.));
        let too_large = WindowGeometry {
            size: size(px(4000.), px(3000.)),
            ..stored
        };
        assert_eq!(fit(&too_large, &displays), rect(1920., 0., 2560., 1440.));
    }

    #[test]
    fn the_shadow_band_may_reach_past_the_displays_edges() {
        let display = [rect(0., 0., 1920., 1080.)];
        let band = px(10.);
        // Snapped to the left edge: its transparent band lies outside, and it stays put.
        let snapped = at(-10., 200., 980., 600.);
        assert_eq!(
            fit_to_displays(&snapped, &display, MIN, band),
            rect(-10., 200., 980., 600.)
        );
        // Further out it is moved back, up to the band.
        let outside = at(-200., 200., 980., 600.);
        assert_eq!(
            fit_to_displays(&outside, &display, MIN, band),
            rect(-10., 200., 980., 600.)
        );
        // A window as large as the display plus its band on every side still fits.
        let filling = at(-10., -10., 1940., 1100.);
        assert_eq!(
            fit_to_displays(&filling, &display, MIN, band),
            rect(-10., -10., 1940., 1100.)
        );
    }

    #[test]
    fn with_no_usable_display_the_window_keeps_its_place() {
        let stored = at(300., 200., 1200., 800.);
        assert_eq!(fit(&stored, &[]), rect(300., 200., 1200., 800.));
        assert_eq!(
            fit(&stored, &[rect(0., 0., 0., 0.)]),
            rect(300., 200., 1200., 800.)
        );
    }

    #[test]
    fn a_maximized_window_keeps_the_floating_size_remembered_before() {
        let floating = rect(100., 60., 1200., 800.);
        let screen = rect(0., 0., 1920., 1080.);
        let before = WindowGeometry::observed(None, WindowBounds::Windowed(floating), true);
        assert_eq!(before, Some(at(100., 60., 1200., 800.)));

        let maximized = WindowGeometry::observed(before, WindowBounds::Maximized(screen), true);
        assert_eq!(
            maximized,
            Some(WindowGeometry {
                maximized: true,
                ..at(100., 60., 1200., 800.)
            })
        );
        // Full screen changes nothing that is remembered.
        assert_eq!(
            WindowGeometry::observed(maximized, WindowBounds::Fullscreen(screen), true),
            None
        );
        // Floating again: remembered as it is now.
        assert_eq!(
            WindowGeometry::observed(maximized, WindowBounds::Windowed(floating), true),
            before
        );
        // Maximized with nothing remembered: the reported size, no position.
        assert_eq!(
            WindowGeometry::observed(None, WindowBounds::Maximized(screen), true),
            Some(WindowGeometry {
                origin: None,
                size: screen.size,
                maximized: true,
            })
        );
    }

    #[test]
    fn where_positions_are_unknown_none_is_remembered() {
        let reported = rect(0., 0., 1200., 800.);
        assert_eq!(
            WindowGeometry::observed(None, WindowBounds::Windowed(reported), false),
            Some(WindowGeometry {
                origin: None,
                size: reported.size,
                maximized: false,
            })
        );
    }

    #[test]
    fn every_repository_screen_has_a_stored_name_and_no_other_screen_does() {
        let mut names = HashSet::new();
        for screen in Screen::ALL.iter().copied() {
            let name = screen_name(screen);
            assert_eq!(name.is_some(), screen.needs_repository(), "{screen:?}");
            if let Some(name) = name {
                assert_eq!(screen_named(name), Some(screen));
                assert!(names.insert(name), "{name} names two screens");
            }
        }
        assert_eq!(screen_named("no-such-screen"), None);
    }
}
