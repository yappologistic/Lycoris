//! Interface state across restarts (`lycoris_app::ui_state`): the window reopens where it
//! was left and never outside the displays, the collapsed sidebar and each repository's last
//! screen come back, saving waits for the window to rest and happens once, and the launch
//! guards: everything restored is in the frame the window opens with, from the one read the
//! store made when it opened the database.
//!
//! A restart is a second app over the same directories.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    Bounds, Entity, Pixels, TestAppContext, VisualTestContext, WindowBounds, WindowHandle, point,
    px, size,
};
use lycoris_app::history::{HistoryScreen, Scope, ToggleGraph};
use lycoris_app::ui_state::{self, SAVE_DELAY, UiState, WINDOW_REST};
use lycoris_app::{Screen, Shell, SidebarMode};
use lycoris_git::Oid;
use lycoris_store::{DataDb, RepoId, UiScope, UiStateChange};
use lycoris_testkit::TestRepo;
use lycoris_theme::metrics;

use crate::support::{Dirs, app_state, test_services};

/// The test display GPUI gives every test: 1920×1080 at the origin.
const DISPLAY: (f32, f32) = (1920., 1080.);

fn rect(left: f32, top: f32, width: f32, height: f32) -> Bounds<Pixels> {
    Bounds {
        origin: point(px(left), px(top)),
        size: size(px(width), px(height)),
    }
}

/// One launch: the services over `dirs` (the database opens here), `after_open` on the open
/// database, the app, and the main window as `main` opens it. Nothing is parked: what the
/// caller reads next is the state of the frame the window opened with.
fn launch_with(
    dirs: &Dirs,
    home: &Path,
    after_open: impl FnOnce(&DataDb),
    cx: &mut TestAppContext,
) -> Launched {
    cx.update(|cx| {
        let services = test_services(Some(dirs.paths.clone()), Some(home), cx);
        let data = services.data.clone();
        after_open(&data);
        lycoris_app::init(services, cx);
        let window = lycoris_app::open_main_window(cx).expect("the main window opens");
        let shell = window.root(cx).expect("the window has its shell");
        Launched {
            window,
            shell,
            data,
        }
    })
}

fn launch(dirs: &Dirs, cx: &mut TestAppContext) -> Launched {
    let home = dirs.home();
    launch_with(dirs, &home, |_| {}, cx)
}

/// What a launch leaves the test with.
struct Launched {
    window: WindowHandle<Shell>,
    shell: Entity<Shell>,
    data: Arc<DataDb>,
}

impl Launched {
    fn sidebar_mode(&self, cx: &mut VisualTestContext) -> SidebarMode {
        self.shell.read_with(cx, |shell, _| shell.sidebar_mode())
    }

    fn screen(&self, cx: &mut VisualTestContext) -> Screen {
        self.shell.read_with(cx, |shell, _| shell.screen())
    }
}

/// Stores app-wide values before any launch, as an earlier run would have left them.
fn remembered(dirs: &Dirs, values: &[(&str, &str)]) {
    let db = DataDb::open(&dirs.paths).unwrap();
    let changes: Vec<UiStateChange<'_>> = values
        .iter()
        .map(|(key, value)| UiStateChange {
            scope: UiScope::App,
            key,
            value: Some(value),
        })
        .collect();
    db.write_ui_state(&changes).unwrap();
}

/// The value the database file holds now.
fn stored(data: &DataDb, scope: UiScope, key: &str) -> Option<String> {
    data.ui_state()
        .unwrap()
        .into_iter()
        .find(|entry| entry.scope == scope && entry.key == key)
        .map(|entry| entry.value)
}

fn window_bounds(cx: &mut VisualTestContext) -> Bounds<Pixels> {
    cx.update(|window, _| window.bounds())
}

fn writes(cx: &mut VisualTestContext) -> usize {
    cx.update(|_, cx| {
        UiState::global(cx)
            .expect("installed by init")
            .read(cx)
            .writes()
    })
}

/// Lets the window rest and the save delay pass, and the write finish.
fn rest_and_save(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.executor()
        .advance_clock(WINDOW_REST + Duration::from_millis(10));
    cx.run_until_parked();
    cx.executor()
        .advance_clock(SAVE_DELAY + Duration::from_millis(10));
    cx.run_until_parked();
}

fn sidebar_width(cx: &mut VisualTestContext) -> Pixels {
    cx.debug_bounds("sidebar")
        .expect("the sidebar is drawn")
        .size
        .width
}

/// The size and the place round trip: a first run opens centred at the default size; the
/// resized window is stored once it rests; the next launch opens exactly there, in the frame
/// the window opens with (not re-centred, not at the default size first).
#[gpui::test]
fn the_window_reopens_with_the_size_and_place_it_was_left_at(
    first: &mut TestAppContext,
    second: &mut TestAppContext,
) {
    let dirs = Dirs::new();
    let app = launch(&dirs, first);
    let cx = &mut VisualTestContext::from_window(app.window.into(), first);
    assert_eq!(
        window_bounds(cx),
        rect(320., 140., 1280., 800.),
        "a first run: centred on the display at the default size"
    );
    assert_eq!(stored(&app.data, UiScope::App, "window"), None);

    cx.simulate_resize(size(px(1100.), px(640.)));
    rest_and_save(cx);
    assert_eq!(
        stored(&app.data, UiScope::App, "window").as_deref(),
        Some("1100x640@320,140")
    );

    let app = launch(&dirs, second);
    let cx = &mut VisualTestContext::from_window(app.window.into(), second);
    assert_eq!(
        window_bounds(cx),
        rect(320., 140., 1100., 640.),
        "where it was left: a centred 1100×640 window would be at 410,220"
    );
    // The frame the window opened with is laid out at the restored size.
    let sheet = cx.debug_bounds("sheet").expect("the first frame is drawn");
    assert!(sheet.right() <= px(1100.), "{sheet:?}");
    assert_eq!(writes(cx), 0, "restoring writes nothing");
}

/// A window that was maximized opens maximized, and returns to the floating size and place
/// it had before.
#[gpui::test]
fn a_maximized_window_opens_maximized_over_its_floating_size(cx: &mut TestAppContext) {
    let dirs = Dirs::new();
    remembered(&dirs, &[("window", "1000x700@200,120 maximized")]);

    // The headless platform cannot maximize a window, so this reads what the window would
    // open with instead of opening it.
    let bounds = cx.update(|cx| {
        let services = test_services(Some(dirs.paths.clone()), Some(&dirs.home()), cx);
        lycoris_app::init(services, cx);
        ui_state::launch_window_bounds(cx)
    });

    assert_eq!(
        bounds,
        WindowBounds::Maximized(rect(200., 120., 1000., 700.))
    );
}

/// Off-screen clamping, through the real launch on the one 1920×1080 test display: a window
/// left on a display that is gone is centred on the one that exists, a window partly outside
/// is moved inside, a window larger than the display shrinks to it, and a value that is not
/// a geometry gives the default.
#[gpui::test]
fn a_window_never_opens_outside_the_displays(
    gone: &mut TestAppContext,
    partly: &mut TestAppContext,
    larger: &mut TestAppContext,
    unreadable: &mut TestAppContext,
) {
    let (display_width, display_height) = DISPLAY;
    let display = rect(0., 0., display_width, display_height);
    let opens_at = |text: &str, cx: &mut TestAppContext| {
        let dirs = Dirs::new();
        remembered(&dirs, &[("window", text)]);
        let app = launch(&dirs, cx);
        let cx = &mut VisualTestContext::from_window(app.window.into(), cx);
        window_bounds(cx)
    };

    // It was on a second display to the right of this one.
    let bounds = opens_at("1200x800@2500,200", gone);
    assert_eq!(bounds, rect(360., 140., 1200., 800.));

    // Its right and bottom edges would be outside.
    let bounds = opens_at("1200x800@1500,700", partly);
    assert_eq!(bounds, rect(730., 290., 1200., 800.));
    let band = metrics::WINDOW_SHADOW_BAND;
    assert_eq!(
        bounds.intersect(&display.dilate(band)),
        bounds,
        "inside the display, give or take its own transparent band"
    );

    // Left on a larger display: no larger than this one (plus the band around its frame).
    let bounds = opens_at("4000x3000@100,100", larger);
    assert_eq!(bounds, rect(-10., -10., 1940., 1100.));

    let bounds = opens_at("wide and tall", unreadable);
    assert_eq!(bounds, rect(320., 140., 1280., 800.), "the default");
}

/// Saving waits for the window to rest and is one write: a drag of many resize events
/// stores nothing while it lasts, however long, and the size it ends on once it rests. A
/// bounds event that changes nothing writes nothing.
#[gpui::test]
fn a_resize_drag_is_saved_once_after_the_window_rests(cx: &mut TestAppContext) {
    let dirs = Dirs::new();
    let app = launch(&dirs, cx);
    let data = app.data.clone();
    let cx = &mut VisualTestContext::from_window(app.window.into(), cx);
    cx.run_until_parked();

    // Forty events 50 ms apart: two seconds, several times the rest and the save delay.
    for step in 0..40_u8 {
        cx.simulate_resize(size(px(900. + f32::from(step) * 5.), px(600.)));
        cx.executor().advance_clock(Duration::from_millis(50));
        cx.run_until_parked();
        assert_eq!(writes(cx), 0, "nothing is written during the drag");
        assert!(
            cx.update(|_, cx| ui_state::window_geometry(cx)).is_none(),
            "the window is not even read while it keeps changing"
        );
    }
    assert_eq!(stored(&data, UiScope::App, "window"), None);

    // The window rests: its place is recorded in memory, and written after the save delay.
    cx.executor()
        .advance_clock(WINDOW_REST.saturating_sub(Duration::from_millis(50)));
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, cx| ui_state::window_geometry(cx))
            .map(|geometry| geometry.encode())
            .as_deref(),
        Some("1095x600@320,140")
    );
    assert_eq!(writes(cx), 0, "not written before the save delay");
    cx.executor()
        .advance_clock(SAVE_DELAY + Duration::from_millis(10));
    cx.run_until_parked();
    assert_eq!(writes(cx), 1, "one write for the whole drag");
    assert_eq!(
        stored(&data, UiScope::App, "window").as_deref(),
        Some("1095x600@320,140")
    );

    // The same size again (a move that ends where it began): nothing to save.
    cx.simulate_resize(size(px(1095.), px(600.)));
    rest_and_save(cx);
    assert_eq!(writes(cx), 1);
}

/// A change made just before quitting is written at quit, without the save delay.
#[gpui::test]
fn quitting_saves_what_the_delay_had_not_written(cx: &mut TestAppContext) {
    let dirs = Dirs::new();
    let app = launch(&dirs, cx);
    let cx = &mut VisualTestContext::from_window(app.window.into(), cx);
    cx.run_until_parked();

    cx.simulate_keystrokes("ctrl-\\");
    assert_eq!(app.sidebar_mode(cx), SidebarMode::Rail);
    assert_eq!(stored(&app.data, UiScope::App, "sidebar"), None);

    cx.cx.update(gpui::App::shutdown);

    assert_eq!(
        stored(&app.data, UiScope::App, "sidebar").as_deref(),
        Some("rail@wide")
    );
}

/// The sidebar the user collapsed is the rail in the first frame of the next launch, and
/// expanding it again is remembered the same way. Crossing the width where the sidebar
/// collapses by itself forgets the choice, as it does within a run.
#[gpui::test]
fn the_sidebar_the_user_chose_survives_a_restart(
    first: &mut TestAppContext,
    second: &mut TestAppContext,
    third: &mut TestAppContext,
) {
    let dirs = Dirs::new();

    let app = launch(&dirs, first);
    let cx = &mut VisualTestContext::from_window(app.window.into(), first);
    assert_eq!(sidebar_width(cx), px(224.), "a first run: expanded");
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-\\");
    assert_eq!(app.sidebar_mode(cx), SidebarMode::Rail);
    rest_and_save(cx);
    assert_eq!(
        stored(&app.data, UiScope::App, "sidebar").as_deref(),
        Some("rail@wide")
    );

    let app = launch(&dirs, second);
    let cx = &mut VisualTestContext::from_window(app.window.into(), second);
    assert_eq!(app.sidebar_mode(cx), SidebarMode::Rail);
    assert_eq!(
        sidebar_width(cx),
        px(48.),
        "the rail in the frame the window opens with"
    );
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-\\");
    assert_eq!(app.sidebar_mode(cx), SidebarMode::Expanded);
    rest_and_save(cx);
    assert_eq!(
        stored(&app.data, UiScope::App, "sidebar").as_deref(),
        Some("expanded@wide")
    );
    // Collapse it again, then make the window narrow and wide: the layout that fits, and
    // the choice is forgotten for the next launch too.
    cx.simulate_keystrokes("ctrl-\\");
    cx.simulate_resize(size(px(1000.), px(700.)));
    assert_eq!(app.sidebar_mode(cx), SidebarMode::Rail);
    cx.simulate_resize(size(px(1280.), px(800.)));
    assert_eq!(app.sidebar_mode(cx), SidebarMode::Expanded);
    rest_and_save(cx);
    assert_eq!(stored(&app.data, UiScope::App, "sidebar"), None);

    let app = launch(&dirs, third);
    let cx = &mut VisualTestContext::from_window(app.window.into(), third);
    assert_eq!(app.sidebar_mode(cx), SidebarMode::Expanded);
    assert_eq!(sidebar_width(cx), px(224.));
}

/// The choice belongs to the width it was made at: a sidebar expanded in a narrow window is
/// expanded again when the window opens narrow.
#[gpui::test]
fn a_sidebar_expanded_in_a_narrow_window_is_expanded_again(cx: &mut TestAppContext) {
    let dirs = Dirs::new();
    remembered(
        &dirs,
        &[
            ("sidebar", "expanded@narrow"),
            ("window", "900x600@100,100"),
        ],
    );

    let app = launch(&dirs, cx);
    let cx = &mut VisualTestContext::from_window(app.window.into(), cx);

    assert_eq!(app.sidebar_mode(cx), SidebarMode::Expanded);
    assert_eq!(sidebar_width(cx), px(224.));
}

/// A choice made at the other width waits for it. This is the maximized launch: the window
/// opens at its narrow floating size, the compositor then makes it wide, and the rail the
/// user chose in the wide window comes back instead of being lost at that first resize.
#[gpui::test]
fn a_rail_chosen_in_a_wide_window_comes_back_when_a_narrow_launch_turns_wide(
    cx: &mut TestAppContext,
) {
    let dirs = Dirs::new();
    remembered(
        &dirs,
        &[("sidebar", "rail@wide"), ("window", "900x600@100,100")],
    );
    let app = launch(&dirs, cx);
    let cx = &mut VisualTestContext::from_window(app.window.into(), cx);
    assert_eq!(
        app.sidebar_mode(cx),
        SidebarMode::Rail,
        "narrow: the rail by itself"
    );

    cx.simulate_resize(size(px(1600.), px(900.)));
    assert_eq!(
        app.sidebar_mode(cx),
        SidebarMode::Rail,
        "wide again: the rail the user chose there, not the default"
    );
    rest_and_save(cx);
    assert_eq!(
        stored(&app.data, UiScope::App, "sidebar").as_deref(),
        Some("rail@wide"),
        "and it stays remembered"
    );

    // Crossing back is a resize within the run: the choice goes, as always.
    cx.simulate_resize(size(px(1000.), px(700.)));
    cx.simulate_resize(size(px(1600.), px(900.)));
    assert_eq!(app.sidebar_mode(cx), SidebarMode::Expanded);
    rest_and_save(cx);
    assert_eq!(stored(&app.data, UiScope::App, "sidebar"), None);
}

/// Two repositories, each left on its own screen. After a restart the active one shows the
/// screen it was left on as its first screen (the home screen is never built on the way),
/// and switching to the other shows that one's.
#[gpui::test]
fn each_repository_comes_back_on_the_screen_it_was_left_on(
    first: &mut TestAppContext,
    second: &mut TestAppContext,
) {
    let dirs = Dirs::new();
    let alpha = TestRepo::script("write a.txt one\ncommit first");
    let beta = TestRepo::script("write b.txt one\ncommit first");
    let gamma = TestRepo::script("write c.txt one\ncommit first");
    let (alpha_id, beta_id, gamma_id) = {
        let db = DataDb::open(&dirs.paths).unwrap();
        let now = chrono::Utc::now();
        let alpha_id = db.add_repo(alpha.path(), now).unwrap();
        let beta_id = db.add_repo(beta.path(), now).unwrap();
        let gamma_id = db.add_repo(gamma.path(), now).unwrap();
        db.mark_opened(gamma_id, now - chrono::Duration::minutes(3))
            .unwrap();
        db.mark_opened(beta_id, now - chrono::Duration::minutes(2))
            .unwrap();
        // The most recently opened: the workspace activates it.
        db.mark_opened(alpha_id, now - chrono::Duration::minutes(1))
            .unwrap();
        (alpha_id, beta_id, gamma_id)
    };
    let activate = |id: RepoId, cx: &mut VisualTestContext| {
        let workspace = app_state(cx, |state, _| state.workspace.clone());
        cx.update(|_, cx| workspace.update(cx, |workspace, cx| workspace.activate(id, cx)));
        cx.run_until_parked();
    };

    let app = launch_with(&dirs, alpha.home(), |_| {}, first);
    let cx = &mut VisualTestContext::from_window(app.window.into(), first);
    cx.run_until_parked();
    assert_eq!(app.screen(cx), Screen::Changes, "nothing remembered yet");
    cx.simulate_keystrokes("ctrl-2");
    cx.run_until_parked();
    assert_eq!(app.screen(cx), Screen::History);
    activate(beta_id, cx);
    assert_eq!(
        app.screen(cx),
        Screen::History,
        "a repository with nothing remembered keeps the screen showing"
    );
    app.shell.update_in(cx, |shell, window, cx| {
        shell.navigate(Screen::Stashes, window, cx);
    });
    cx.run_until_parked();
    assert_eq!(app.screen(cx), Screen::Stashes);
    // Gamma is only switched to: the screen it kept showing is its last one.
    activate(gamma_id, cx);
    assert_eq!(app.screen(cx), Screen::Stashes);
    // Leave alpha active, on History.
    activate(alpha_id, cx);
    assert_eq!(app.screen(cx), Screen::History);
    rest_and_save(cx);
    assert_eq!(
        stored(&app.data, UiScope::Repository(gamma_id), "screen").as_deref(),
        Some("stashes")
    );
    assert_eq!(
        stored(&app.data, UiScope::Repository(alpha_id), "screen").as_deref(),
        Some("history")
    );
    assert_eq!(
        stored(&app.data, UiScope::Repository(beta_id), "screen").as_deref(),
        Some("stashes")
    );

    let app = launch_with(&dirs, alpha.home(), |_| {}, second);
    let cx = &mut VisualTestContext::from_window(app.window.into(), second);
    assert_eq!(
        app.screen(cx),
        Screen::FirstRun,
        "the repository list is still loading"
    );
    cx.run_until_parked();
    assert_eq!(app.screen(cx), Screen::History);
    assert!(
        app.shell
            .read_with(cx, |shell, _| shell.screen_view(Screen::Changes))
            .is_none(),
        "History is the first repository screen shown: the home screen was never built"
    );

    activate(beta_id, cx);
    assert_eq!(app.screen(cx), Screen::Stashes);
    activate(alpha_id, cx);
    assert_eq!(app.screen(cx), Screen::History);
    rest_and_save(cx);
    assert_eq!(writes(cx), 0, "restoring writes nothing");
}

/// Lists `repo` as the most recently opened repository, so a launch activates it.
fn listed(dirs: &Dirs, repo: &TestRepo) -> RepoId {
    let db = DataDb::open(&dirs.paths).unwrap();
    let now = chrono::Utc::now();
    let id = db.add_repo(repo.path(), now).unwrap();
    db.mark_opened(id, now).unwrap();
    id
}

/// The width of the Changes file list, measured on the row of `notes.txt`.
fn file_list_width(cx: &mut VisualTestContext) -> Pixels {
    cx.debug_bounds("changes-row-notes.txt")
        .expect("the row is drawn")
        .size
        .width
}

/// A pane resized with its splitter (here by the keyboard, which moves the same width) is
/// as wide at the next launch, in the first frame that draws the screen.
#[gpui::test]
fn a_resized_pane_keeps_its_width_after_a_restart(
    first: &mut TestAppContext,
    second: &mut TestAppContext,
) {
    let dirs = Dirs::new();
    let repo = TestRepo::script("write keep.txt k\ncommit initial\nwrite notes.txt n");
    listed(&dirs, &repo);

    let app = launch_with(&dirs, repo.home(), |_| {}, first);
    let cx = &mut VisualTestContext::from_window(app.window.into(), first);
    cx.run_until_parked();
    let default = file_list_width(cx);
    cx.simulate_keystrokes("ctrl-9 ctrl-9");
    cx.run_until_parked();
    let widened = file_list_width(cx);
    assert_eq!(widened, default + metrics::PANE_RESIZE_STEP * 2.);
    assert_eq!(writes(cx), 0, "the write waits for the resizing to rest");
    rest_and_save(cx);
    assert_eq!(writes(cx), 1);
    assert!(
        stored(&app.data, UiScope::App, "pane/changes-splitter").is_some(),
        "stored under the splitter's id"
    );

    let app = launch_with(&dirs, repo.home(), |_| {}, second);
    let cx = &mut VisualTestContext::from_window(app.window.into(), second);
    cx.run_until_parked();
    assert_eq!(file_list_width(cx), widened);
    rest_and_save(cx);
    assert_eq!(writes(cx), 0, "restoring writes nothing");
}

/// A remembered width outside the splitter's limits (they changed, or the file was edited)
/// is brought inside them: the pane opens at its widest, not wider.
#[gpui::test]
fn a_remembered_pane_width_is_kept_within_the_splitters_limits(cx: &mut TestAppContext) {
    let dirs = Dirs::new();
    let repo = TestRepo::script("write keep.txt k\ncommit initial\nwrite notes.txt n");
    listed(&dirs, &repo);
    remembered(&dirs, &[("pane/changes-splitter", "99999")]);

    let app = launch_with(&dirs, repo.home(), |_| {}, cx);
    let cx = &mut VisualTestContext::from_window(app.window.into(), cx);
    cx.run_until_parked();
    let opened = file_list_width(cx);
    assert!(opened < px(DISPLAY.0), "not the stored width");
    cx.simulate_keystrokes("ctrl-9");
    cx.run_until_parked();
    assert_eq!(file_list_width(cx), opened, "already at the widest");
    cx.simulate_keystrokes("ctrl-8");
    cx.run_until_parked();
    assert_eq!(file_list_width(cx), opened - metrics::PANE_RESIZE_STEP);
}

/// The History screen of a launch, shown through the shell.
fn history(app: &Launched, cx: &mut VisualTestContext) -> Entity<HistoryScreen> {
    app.shell.update_in(cx, |shell, window, cx| {
        shell.navigate(Screen::History, window, cx);
    });
    cx.run_until_parked();
    app.shell
        .read_with(cx, |shell, _| shell.screen_view(Screen::History))
        .expect("the screen was built")
        .downcast::<HistoryScreen>()
        .expect("a history screen")
}

/// Where the row of `src/notes.txt` is drawn in the Changes list: one row lower when the
/// tree gives its folder a row of its own.
fn notes_row_top(cx: &mut VisualTestContext) -> Pixels {
    cx.debug_bounds("changes-row-src/notes.txt")
        .expect("the row is drawn")
        .origin
        .y
}

/// Dispatches the action `name` (one the crate does not export) to the focused view.
fn act(name: &str, cx: &mut VisualTestContext) {
    let action = cx.update(|_, cx| cx.build_action(name, None)).unwrap();
    cx.update(|window, cx| window.dispatch_action(action, cx));
    cx.run_until_parked();
}

/// The view switches come back as they were left: the folder tree in Changes, History's
/// graph, and (per repository) which commits History walks. A repository that was never
/// switched keeps the default scope.
#[gpui::test]
fn the_tree_the_graph_and_the_scope_survive_a_restart(
    first: &mut TestAppContext,
    second: &mut TestAppContext,
) {
    let dirs = Dirs::new();
    let repo = TestRepo::script(
        "write src/notes.txt one
         commit initial
         git checkout -q -b side
         write side.txt s
         commit on-side
         git checkout -q -
         write src/notes.txt two",
    );
    let other = TestRepo::script(
        "write b.txt one
         commit first
         git checkout -q -b side
         write side.txt s
         commit on-side
         git checkout -q -",
    );
    let side: Oid = repo.rev_parse("side").parse().unwrap();
    let other_side: Oid = other.rev_parse("side").parse().unwrap();
    let (repo_id, other_id) = {
        let other_id = listed(&dirs, &other);
        (listed(&dirs, &repo), other_id)
    };
    let walks_side = |history: &Entity<HistoryScreen>, cx: &mut VisualTestContext| {
        cx.run_until_parked();
        history
            .read_with(cx, HistoryScreen::loaded_commits)
            .contains(&side)
    };

    let app = launch_with(&dirs, repo.home(), |_| {}, first);
    let cx = &mut VisualTestContext::from_window(app.window.into(), first);
    cx.run_until_parked();
    let flat = notes_row_top(cx);
    act("changes::ToggleTree", cx);
    let tree = notes_row_top(cx);
    assert!(
        tree > flat,
        "the tree has a row for the folder above the file"
    );

    let screen = history(&app, cx);
    assert!(!walks_side(&screen, cx), "the current branch by default");
    assert!(screen.read_with(cx, HistoryScreen::shows_graph));
    cx.dispatch_action(ToggleGraph);
    cx.run_until_parked();
    assert!(!screen.read_with(cx, HistoryScreen::shows_graph));
    screen.update(cx, |screen, cx| screen.set_scope(Scope::All, cx));
    assert!(walks_side(&screen, cx));
    rest_and_save(cx);
    assert_eq!(
        stored(
            &app.data,
            UiScope::Repository(repo_id),
            "view/history-scope"
        )
        .as_deref(),
        Some("all")
    );
    assert_eq!(
        stored(
            &app.data,
            UiScope::Repository(other_id),
            "view/history-scope"
        ),
        None
    );

    let app = launch_with(&dirs, repo.home(), |_| {}, second);
    let cx = &mut VisualTestContext::from_window(app.window.into(), second);
    cx.run_until_parked();
    assert_eq!(app.screen(cx), Screen::History, "the screen it was left on");
    let screen = history(&app, cx);
    assert!(walks_side(&screen, cx), "all branches, as it was left");
    assert!(
        !screen.read_with(cx, HistoryScreen::shows_graph),
        "no graph, as it was left"
    );
    app.shell.update_in(cx, |shell, window, cx| {
        shell.navigate(Screen::Changes, window, cx);
    });
    cx.run_until_parked();
    assert_eq!(notes_row_top(cx), tree, "the tree, as it was left");

    // The scope is the repository's own: the other one opens on its current branch.
    let workspace = app_state(cx, |state, _| state.workspace.clone());
    cx.update(|_, cx| workspace.update(cx, |workspace, cx| workspace.activate(other_id, cx)));
    cx.run_until_parked();
    let screen = history(&app, cx);
    cx.run_until_parked();
    let loaded = screen.read_with(cx, HistoryScreen::loaded_commits);
    assert!(
        !loaded.is_empty(),
        "the other repository's history is shown"
    );
    assert!(
        !loaded.contains(&other_side),
        "its current branch only: the first repository's choice is not its own"
    );
    rest_and_save(cx);
    assert_eq!(
        stored(
            &app.data,
            UiScope::Repository(other_id),
            "view/history-scope"
        ),
        None,
        "looking at a repository chooses nothing for it"
    );
}

/// The launch guard against a late restore. With no task run since the window opened (no
/// background read can have finished), the frame the window opened with already has the
/// remembered size, place and sidebar. A restore that arrived in a later frame would show
/// the defaults here.
#[gpui::test]
fn the_first_frame_already_has_what_was_remembered(cx: &mut TestAppContext) {
    let dirs = Dirs::new();
    remembered(
        &dirs,
        &[("window", "1300x720@40,60"), ("sidebar", "rail@wide")],
    );

    let app = launch(&dirs, cx);
    // Nothing is parked or advanced between the launch and these reads.
    let cx = &mut VisualTestContext::from_window(app.window.into(), cx);

    assert_eq!(window_bounds(cx), rect(40., 60., 1300., 720.));
    assert_eq!(sidebar_width(cx), px(48.));
    assert_eq!(app.sidebar_mode(cx), SidebarMode::Rail);
}

/// The launch guard against a read on the way to the first frame. The store reads the
/// remembered state once, when it opens the database; the launch (`init`, the window, the
/// shell) restores from that and asks the database nothing. So a value that reaches the file
/// after the database was opened is not what this launch opens with; it would be if opening
/// the window queried the database.
#[gpui::test]
fn the_launch_restores_from_the_read_made_when_the_database_opened(
    first: &mut TestAppContext,
    second: &mut TestAppContext,
) {
    let dirs = Dirs::new();
    remembered(
        &dirs,
        &[("window", "1300x720@40,60"), ("sidebar", "rail@wide")],
    );
    let home = dirs.home();
    let later = |data: &DataDb| {
        data.write_ui_state(&[
            UiStateChange {
                scope: UiScope::App,
                key: "window",
                value: Some("900x600@500,300"),
            },
            UiStateChange {
                scope: UiScope::App,
                key: "sidebar",
                value: None,
            },
        ])
        .unwrap();
    };

    let app = launch_with(&dirs, &home, later, first);
    let cx = &mut VisualTestContext::from_window(app.window.into(), first);
    assert_eq!(
        stored(&app.data, UiScope::App, "window").as_deref(),
        Some("900x600@500,300"),
        "the file has the later value"
    );
    assert_eq!(
        window_bounds(cx),
        rect(40., 60., 1300., 720.),
        "the launch used what was read at open"
    );
    assert_eq!(sidebar_width(cx), px(48.));
    cx.run_until_parked();
    assert_eq!(writes(cx), 0);

    // The next launch reads the file again, once, at open.
    let app = launch(&dirs, second);
    let cx = &mut VisualTestContext::from_window(app.window.into(), second);
    assert_eq!(window_bounds(cx), rect(500., 300., 900., 600.));
    assert_eq!(sidebar_width(cx), px(48.), "narrow: the rail by itself");
}
