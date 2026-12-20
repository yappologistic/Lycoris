//! Settings → Appearance → "Lists and text" over the full app: density, dates, link
//! underline and the thousands separator.
//!
//! - Each setting applies live: the settings file changes (as the watcher would reload it, or
//!   by a click on the row's control) and the next frame draws rows at the new height, times
//!   in the new style and counts in the new format, with no restart.
//! - A density switch costs one frame and reads nothing: no git process, no new repository
//!   snapshot, no GitHub request.
//! - The first frame after start is drawn at the saved density.
//! - A change of density lets every measured and estimated row height go, so the
//!   conversation timeline's rows neither overlap nor clip at the new line height.

use std::cell::Cell;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Instant;

use gpui::{
    AppContext as _, BorrowAppContext as _, Bounds, Entity, Modifiers, Pixels, TestAppContext,
    VisualTestContext, point, px,
};
use lycoris_app::changes::Changes;
use lycoris_app::clock::DateStyle;
use lycoris_app::settings_screen::{DesktopFonts, FontQueries, Page, SettingsScreen};
use lycoris_app::{AppState, Screen, Shell, StatusSlot, UnderlineLinks};
use lycoris_github::TimelineItem;
use lycoris_store::{DateSetting, DensitySetting, load_settings};
use lycoris_testkit::TestRepo;
use lycoris_theme::{ActiveTheme as _, Density, Theme};

use crate::support::{Dirs, TestApp, active_model, test_services};
use crate::timeline_speed::comment;
use crate::timeline_stutter::{CountingText, app_with, body, settle, timeline_of};

/// The three densities as the settings file spells them, tightest first.
const DENSITIES: [(&str, Density); 3] = [
    ("compact", Density::Compact),
    ("default", Density::Default),
    ("comfortable", Density::Comfortable),
];

/// How many lines the changed file gains: enough to fill the diff pane at every density and
/// to need a thousands separator.
const ADDED_LINES: usize = 1500;

/// One commit, a stash made at the commit's time, and a tracked file rewritten with
/// [`ADDED_LINES`] lines.
fn repository() -> TestRepo {
    let repo = TestRepo::script(
        "write big.txt base
commit first
write a.txt one
add a.txt
git stash push -m parser",
    );
    let mut text = String::new();
    for line in 0..ADDED_LINES {
        writeln!(text, "line {line}").unwrap();
    }
    repo.write("big.txt", text);
    repo
}

/// Lets the clock run again when the test ends, whatever its outcome.
struct Pinned;

impl Drop for Pinned {
    fn drop(&mut self) {
        lycoris_app::clock::pin(None);
    }
}

/// Pins the clock three days after `repo`'s stash, so its age reads "3d".
fn three_days_after_the_stash(repo: &TestRepo) -> (Pinned, i64) {
    let stashed: i64 = repo
        .git(&["stash", "list", "--format=%ct"])
        .trim()
        .parse()
        .unwrap();
    lycoris_app::clock::pin(Some(stashed + 3 * 86_400));
    (Pinned, stashed)
}

/// Writes the `[appearance]` table `lines` as the settings file and reloads it the way the
/// file watcher would.
fn use_appearance(app: &TestApp, lines: &str, cx: &mut VisualTestContext) {
    app.dirs
        .write_settings(&format!("version = 1\n[appearance]\n{lines}\n"));
    cx.update(|_, cx| {
        AppState::global(cx)
            .settings
            .clone()
            .update(cx, lycoris_state::SettingsModel::reload);
    });
    cx.run_until_parked();
}

/// The bounds of `selector` in the frame on screen. Debug selectors are looked up by
/// `&'static str`; a test leaks a few short names.
fn bounds(selector: &str, cx: &mut VisualTestContext) -> Option<Bounds<Pixels>> {
    let selector: &'static str = selector.to_owned().leak();
    cx.debug_bounds(selector)
}

/// The height `selector` is drawn at.
fn height(selector: &str, cx: &mut VisualTestContext) -> f32 {
    bounds(selector, cx)
        .unwrap_or_else(|| panic!("`{selector}` is drawn"))
        .size
        .height
        .into()
}

fn show(app: &TestApp, screen: Screen, cx: &mut VisualTestContext) {
    app.shell
        .update_in(cx, |shell, window, cx| shell.navigate(screen, window, cx));
    cx.run_until_parked();
}

/// How many rows the Changes screen's diff drew in the last frame.
fn diff_rows_drawn(app: &TestApp, cx: &mut VisualTestContext) -> usize {
    let changes = app
        .shell
        .read_with(cx, |shell, _| shell.screen_view(Screen::Changes))
        .and_then(|view| view.downcast::<Changes>().ok())
        .expect("the Changes screen was built");
    changes.read_with(cx, |changes, cx| {
        changes
            .diff_pane()
            .read(cx)
            .view()
            .read(cx)
            .drawn_rows()
            .len()
    })
}

/// A list row, a commit row, a two-line row and the diff's lines follow the density while
/// the app runs: each step of the setting redraws Changes, History and Stashes at the
/// design's sizes.
#[gpui::test]
fn density_resizes_rows_and_diff_lines_without_a_restart(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with(repository(), cx);
    assert_eq!(height("changes-row-big.txt", cx), 28.);

    let mut diff_rows = Vec::new();
    for ((name, density), [list, commit, two_line]) in
        DENSITIES
            .into_iter()
            .zip([[24., 28., 48.], [28., 32., 56.], [32., 36., 64.]])
    {
        use_appearance(&app, &format!("density = \"{name}\""), cx);
        assert_eq!(cx.update(|_, cx| cx.theme().density()), density);

        show(&app, Screen::Changes, cx);
        assert_eq!(
            height("changes-row-big.txt", cx),
            list,
            "{name}: a file row"
        );
        // Counted in a frame at rest: the frame that shows a screen again draws a few more.
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        diff_rows.push(diff_rows_drawn(&app, cx));

        show(&app, Screen::History, cx);
        assert_eq!(
            height("history-working-copy", cx),
            commit,
            "{name}: a commit row"
        );

        show(&app, Screen::Stashes, cx);
        assert_eq!(
            height("stash-row-0", cx),
            two_line,
            "{name}: a two-line row"
        );
    }
    // The diff pane is as tall at every density, so tighter lines draw more of them.
    assert!(
        diff_rows[0] > diff_rows[1] && diff_rows[1] > diff_rows[2],
        "diff rows drawn, compact to comfortable: {diff_rows:?}"
    );
}

/// The date style, the link underline and the thousands separator apply in the frame after
/// the setting changes: a stash's age turns into its date and into both, the diff header's
/// count gains its separator, and the Markdown view is told to underline.
#[gpui::test]
fn dates_underline_and_separators_apply_without_a_restart(cx: &mut TestAppContext) {
    let repo = repository();
    let (_pinned, stashed) = three_days_after_the_stash(&repo);
    let (app, cx) = TestApp::with(repo, cx);
    // Three days before the pinned moment: the same year unless January has just begun.
    let at = chrono::DateTime::from_timestamp(stashed, 0).unwrap();
    let now = chrono::DateTime::from_timestamp(lycoris_app::clock::now(), 0).unwrap();
    let date = if chrono::Datelike::year(&at) == chrono::Datelike::year(&now) {
        at.format("%b %-d").to_string()
    } else {
        at.format("%b %-d, %Y").to_string()
    };

    // As shipped: ages, plain digits, links by colour alone.
    assert!(bounds("diff-header-added +1500", cx).is_some());
    assert!(!cx.update(|_, cx| cx.global::<UnderlineLinks>().0));
    show(&app, Screen::Stashes, cx);
    assert!(bounds("age 3d", cx).is_some(), "the stash's age");

    use_appearance(&app, "dates = \"absolute\"", cx);
    assert_eq!(
        cx.update(|_, cx| *cx.global::<DateStyle>()),
        DateStyle::Absolute
    );
    assert!(bounds("age 3d", cx).is_none(), "no age is left");
    assert!(
        bounds(&format!("age {date}"), cx).is_some(),
        "the stash's date, {date}"
    );

    use_appearance(&app, "dates = \"both\"", cx);
    assert!(
        bounds(&format!("age {date} · 3d"), cx).is_some(),
        "the date, then the age"
    );

    use_appearance(&app, "dates = \"relative\"\nunderline_links = true", cx);
    assert!(bounds("age 3d", cx).is_some(), "ages again");
    assert!(cx.update(|_, cx| cx.global::<UnderlineLinks>().0));

    use_appearance(&app, "thousands_separator = true", cx);
    assert!(
        !cx.update(|_, cx| cx.global::<UnderlineLinks>().0),
        "a key left out is its default again"
    );
    show(&app, Screen::Changes, cx);
    assert!(bounds("diff-header-added +1,500", cx).is_some());
    assert!(bounds("diff-header-added +1500", cx).is_none());
}

/// Clicks the control of the settings row `row`, `from_left` px inside its left edge, or
/// that far inside its right edge when negative. The row is found by the search field, so it
/// is on screen whatever the page's length.
fn click_control(
    screen: &Entity<SettingsScreen>,
    search: &str,
    row: &str,
    from_left: f32,
    cx: &mut VisualTestContext,
) {
    screen.update_in(cx, SettingsScreen::start_search);
    let field = screen.read_with(cx, |screen, _| screen.search_field().clone());
    field.update(cx, |field, cx| field.set_text(search, cx));
    cx.run_until_parked();
    let control = bounds(&format!("settings-control-{row}"), cx)
        .unwrap_or_else(|| panic!("the control of `{row}` is drawn"));
    let x = if from_left < 0. {
        control.right() + px(from_left)
    } else {
        control.left() + px(from_left)
    };
    cx.simulate_click(point(x, control.center().y), Modifiers::none());
    cx.run_until_parked();
}

/// The four rows of Settings → Appearance → "Lists and text" apply their choice at once and
/// save it: the segmented controls by a click on a segment, the toggles by a click.
#[gpui::test]
fn the_settings_rows_apply_and_save_their_choice(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with(repository(), cx);
    cx.update(|_, cx| {
        cx.set_global(FontQueries::fixed(
            DesktopFonts {
                interface: None,
                monospace: None,
            },
            Vec::new(),
        ));
    });
    cx.simulate_keystrokes("ctrl-,");
    cx.run_until_parked();
    let screen = app
        .shell
        .read_with(cx, |shell, _| shell.screen_view(Screen::Settings))
        .and_then(|view| view.downcast::<SettingsScreen>().ok())
        .expect("the settings screen is shown");
    screen.update_in(cx, |screen, window, cx| {
        screen.show_page(Page::Appearance, window, cx);
    });
    cx.run_until_parked();
    let saved = |app: &TestApp| load_settings(&app.dirs.paths).0.appearance;

    // The first segment, then the last.
    click_control(&screen, "Density", "appearance-density", 12., cx);
    assert_eq!(saved(&app).density, DensitySetting::Compact);
    assert_eq!(cx.update(|_, cx| cx.theme().density()), Density::Compact);
    click_control(&screen, "Density", "appearance-density", -12., cx);
    assert_eq!(saved(&app).density, DensitySetting::Comfortable);
    assert_eq!(
        cx.update(|_, cx| cx.theme().density()),
        Density::Comfortable
    );

    click_control(&screen, "Dates", "appearance-dates", -12., cx);
    assert_eq!(saved(&app).dates, DateSetting::Both);
    assert_eq!(
        cx.update(|_, cx| *cx.global::<DateStyle>()),
        DateStyle::Both
    );

    click_control(
        &screen,
        "Underline links",
        "appearance-underline-links",
        -12.,
        cx,
    );
    assert!(saved(&app).underline_links);
    assert!(cx.update(|_, cx| cx.global::<UnderlineLinks>().0));

    click_control(
        &screen,
        "Thousands separator",
        "appearance-thousands",
        -12.,
        cx,
    );
    assert!(saved(&app).thousands_separator);

    // The lists behind Settings were redrawn with the choices.
    show(&app, Screen::Changes, cx);
    assert_eq!(height("changes-row-big.txt", cx), 32.);
    assert!(bounds("diff-header-added +1,500", cx).is_some());
}

/// A settings file that says `density = "compact"` is in force before the first window
/// exists, so the first frame draws compact rows: no frame at the default density first.
#[gpui::test]
fn the_first_frame_is_drawn_at_the_saved_density(cx: &mut TestAppContext) {
    let dirs = Dirs::new();
    dirs.write_settings("version = 1\n[appearance]\ndensity = \"compact\"\n");
    let repo = repository();
    let paths = dirs.paths.clone();
    cx.update(|cx| {
        let services = test_services(Some(paths), Some(repo.home()), cx);
        let id = services
            .data
            .add_repo(repo.path(), chrono::Utc::now())
            .unwrap();
        services.data.mark_opened(id, chrono::Utc::now()).unwrap();
        lycoris_app::init(services, cx);
        assert_eq!(cx.theme().density(), Density::Compact);
    });
    let (shell, cx) = cx.add_window_view(Shell::new);
    let frames = count_frames(&shell, cx);
    cx.run_until_parked();
    let _app = TestApp {
        dirs,
        repo: Some(repo),
        shell,
    };
    assert!(frames.get() > 0, "the window drew");
    assert_eq!(height("changes-row-big.txt", cx), 24.);
    assert_eq!(cx.update(|_, cx| cx.theme().density()), Density::Compact);
}

/// Counts the frames the window draws: a status-bar slot view the shell draws in every frame.
struct FrameProbe(Rc<Cell<usize>>);

impl gpui::Render for FrameProbe {
    fn render(
        &mut self,
        _: &mut gpui::Window,
        _: &mut gpui::Context<'_, Self>,
    ) -> impl gpui::IntoElement {
        self.0.set(self.0.get() + 1);
        gpui::div()
    }
}

/// Puts a [`FrameProbe`] in `shell`'s status bar and returns its count.
fn count_frames(shell: &Entity<Shell>, cx: &mut VisualTestContext) -> Rc<Cell<usize>> {
    let frames = Rc::new(Cell::new(0));
    let probe = cx.update(|_, cx| cx.new(|_| FrameProbe(Rc::clone(&frames))));
    shell.update(cx, |shell, cx| {
        shell.set_status_slot(StatusSlot::BackgroundWork, Some(probe.into()), cx);
    });
    frames
}

/// Makes every git process run with `repo`'s home log its start to a file, and returns the
/// file. The app runs git with that home.
fn trace_git(repo: &TestRepo) -> PathBuf {
    let log = repo.home().join("git-trace.log");
    let config = repo.home().join(".gitconfig");
    let mut text = std::fs::read_to_string(&config).unwrap_or_default();
    writeln!(text, "[trace2]\n\tnormalTarget = {}", log.display()).unwrap();
    std::fs::write(&config, text).unwrap();
    log
}

/// How many git processes have started since [`trace_git`].
fn git_started(log: &Path) -> usize {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .filter(|line| line.contains(" start "))
        .count()
}

/// The speed budget of a setting ("a setting applies in one frame"): with a
/// pull request's conversation open over a local repository, each density switch draws
/// exactly one frame, starts no git process, installs no new repository snapshot and sends
/// no request to GitHub.
#[gpui::test]
fn a_density_switch_draws_one_frame_and_reads_nothing(cx: &mut TestAppContext) {
    let (app, transport, cx) =
        crate::pull_request_detail::signed_in(crate::pull_request_detail::conversation(), cx);
    crate::pull_request_detail::open(cx);
    cx.run_until_parked();
    assert!(bounds("timeline-row-0", cx).is_some(), "the conversation");

    let trace = trace_git(app.repo());
    let model = active_model(cx).expect("a repository is active");
    let frames = count_frames(&app.shell, cx);
    cx.run_until_parked();

    for (name, density) in [DENSITIES[0], DENSITIES[2], DENSITIES[1]] {
        let snapshot = model.read_with(cx, |model, _| model.snapshot().cloned());
        let started = git_started(&trace);
        let asked = transport.requests().len();
        frames.set(0);

        let at = Instant::now();
        use_appearance(&app, &format!("density = \"{name}\""), cx);
        let took = at.elapsed();

        assert_eq!(cx.update(|_, cx| cx.theme().density()), density);
        assert_eq!(frames.get(), 1, "{name}: one frame shows the new density");
        assert_eq!(git_started(&trace), started, "{name}: no git process");
        // Git also runs in process: any read of the repository installs a new snapshot.
        let unread = model.read_with(cx, |model, _| match (model.snapshot(), snapshot.as_ref()) {
            (Some(now), Some(before)) => std::sync::Arc::ptr_eq(now, before),
            (None, None) => true,
            _ => false,
        });
        assert!(unread, "{name}: the repository was not read again");
        assert_eq!(
            transport.requests().len(),
            asked,
            "{name}: no request to GitHub: {:?}",
            transport.requests()
        );
        println!("density -> {name}: reloaded and drawn in {took:.1?}");
    }
}

/// The rows the timeline drew, top to bottom: `(row, content)` bounds by row index.
fn drawn_rows(count: usize, cx: &mut VisualTestContext) -> Vec<(Bounds<Pixels>, Bounds<Pixels>)> {
    (0..count)
        .filter_map(|index| {
            Some((
                bounds(&format!("timeline-row-{index}"), cx)?,
                bounds(&format!("timeline-content-{index}"), cx)?,
            ))
        })
        .collect()
}

/// A change of density reaches every height the conversation timeline holds:
/// the rows on screen are laid out again at the new code line height, each ends where the
/// next begins and holds its content, and the heights kept for rows off screen (measured or
/// estimated) are let go, so the scroll extent is the new density's, and the old one's again
/// on the way back, with nothing left over from the density between.
///
/// After each measurement the timeline is wheeled to its end and back, so every row has been
/// measured at that density before the next change: rows off screen then hold measured
/// heights, which a change must let go of too (without the sweep only the rows
/// on screen were ever measured, and the guard could not see stale off-screen heights).
#[gpui::test]
fn a_density_change_lays_the_timeline_out_again() {
    const COMMENTS: usize = 40;
    let (mut app, _dispatcher) = app_with(CountingText::new());
    let items: Vec<TimelineItem> = (0..COMMENTS)
        .map(|index| TimelineItem::Comment(comment(&format!("IC_{index}"), &body(index))))
        .collect();
    let (timeline, cx) = timeline_of(comment("PR_1", &body(1000)), items, 1000., &mut app);
    cx.run_until_parked();
    settle(cx);

    let measure = |density: Density, cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            cx.update_global::<Theme, _>(|theme, _| theme.typography.density = density);
        });
        cx.run_until_parked();
        settle(cx);
        let rows = drawn_rows(COMMENTS + 1, cx);
        assert!(rows.len() > 1, "{density:?}: several rows are on screen");
        for (index, pair) in rows.windows(2).enumerate() {
            let ((row, content), (next, _)) = (pair[0], pair[1]);
            assert!(
                (row.bottom() - next.top()).abs() < px(0.5),
                "{density:?}: row {index} ends at {:?}, the next begins at {:?}",
                row.bottom(),
                next.top()
            );
            assert!(
                content.bottom() <= row.bottom() + px(0.5) && content.top() >= row.top() - px(0.5),
                "{density:?}: row {index} ({row:?}) holds its content ({content:?})"
            );
        }
        let first: f32 = rows[0].0.size.height.into();
        let extent: f32 = timeline
            .read_with(cx, |timeline, _| timeline.scroll_extent())
            .into();
        // Measure every row at this density: wheel down to the end, then back to the top.
        let start = timeline.read_with(cx, |timeline, _| timeline.scroll_offset());
        for dy in [-700., 700.] {
            for _ in 0..80 {
                cx.update(|window, cx| {
                    window.dispatch_event(
                        gpui::PlatformInput::Scroll(gpui::ScrollEvent {
                            position: point(px(500.), px(450.)),
                            delta: gpui::ScrollDelta::Pixels(point(px(0.), px(dy))),
                            ..Default::default()
                        }),
                        cx,
                    );
                });
                cx.run_until_parked();
            }
            settle(cx);
            if dy < 0. {
                let end = timeline.read_with(cx, |timeline, _| timeline.scroll_offset());
                assert!(
                    end > start + px(1000.),
                    "{density:?}: the wheel scrolled the timeline down ({start:?} -> {end:?})"
                );
            }
        }
        (first, extent)
    };

    let default = measure(Density::Default, cx);
    let compact = measure(Density::Compact, cx);
    let comfortable = measure(Density::Comfortable, cx);
    // Every body has a code block, whose lines are the only heights density changes here.
    assert!(
        compact.0 < default.0 && default.0 < comfortable.0,
        "the first row's height: {compact:?} {default:?} {comfortable:?}"
    );
    assert!(
        compact.1 < default.1 && default.1 < comfortable.1,
        "the scroll extent: {compact:?} {default:?} {comfortable:?}"
    );
    assert_eq!(
        measure(Density::Default, cx),
        default,
        "back at the default density, nothing of another density is left"
    );
}
