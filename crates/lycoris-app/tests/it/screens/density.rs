//! Changes, History and a pull request at each row density.
//!
//! Every density is rendered from a settings file that asks for it, so the frame captured
//! is the first one the app draws, and Changes and History prove their row heights in
//! pixels: the selected file row (a list row) and the selected commit row.
//!
//! - Goldens: Compact and Comfortable in dark and Compact in light, in the smallest window
//!   ([`SIZE`]), where density matters most and nine goldens fit the snapshot budget. The
//!   default density is the golden of each screen's own module at the reference size; here
//!   it is rendered, measured and saved. The pull request is shown on its Commits tab.
//! - An ignored survey of the same screens, the conversation and Stashes at every density,
//!   in both themes and two window sizes, for design reviews:
//!   `cargo nextest run -p lycoris-app --run-ignored only -E 'test(/density::survey/)'`.

use lycoris_app::Screen;
use lycoris_app::pull_request_list::DetailTab;
use lycoris_app::settings_screen::{DesktopFonts, FontQueries, Page, SettingsScreen};
use lycoris_store::{DensitySetting, ThemeSetting};
use lycoris_theme::Colors;

use super::golden::{GOLDEN_NOW, assert_golden, at_golden_now};
use super::{
    assert_band, assert_color, at_density, at_size, can_render, matches, pixel, render_app, save,
};

/// The golden window: the smallest the app allows.
const SIZE: (u16, u16) = (800, 500);

/// A scene drawn in a theme.
type Scene = fn(ThemeSetting) -> image::RgbaImage;

/// A density as the settings file names it, with its list row and commit row heights.
#[derive(Clone, Copy)]
struct Step {
    name: &'static str,
    density: DensitySetting,
    list_row: u16,
    commit_row: u16,
}

const STEPS: [Step; 3] = [
    Step {
        name: "compact",
        density: DensitySetting::Compact,
        list_row: 24,
        commit_row: 28,
    },
    Step {
        name: "default",
        density: DensitySetting::Default,
        list_row: 28,
        commit_row: 32,
    },
    Step {
        name: "comfortable",
        density: DensitySetting::Comfortable,
        list_row: 32,
        commit_row: 36,
    },
];

/// The renders of one screen: every density in dark, then Compact in light. The golden ones
/// are those the screen's own module does not already hold at the default density.
const RENDERS: [(usize, &str, ThemeSetting, bool); 4] = [
    (0, "dark", ThemeSetting::Dark, true),
    (1, "dark", ThemeSetting::Dark, false),
    (2, "dark", ThemeSetting::Dark, true),
    (0, "light", ThemeSetting::Light, true),
];

fn colors(theme: ThemeSetting) -> Colors {
    match theme {
        ThemeSetting::Light => Colors::light(),
        ThemeSetting::Dark | ThemeSetting::System => Colors::dark(),
    }
}

/// The commit list's rows, from under the title bar to above the status bar.
const COMMIT_ROWS: std::ops::Range<u16> = 40..472;

/// The file list's rows, from under its header at the tallest density (whose hairline is
/// drawn in the selection's colour) to above the commit box.
const FILE_ROWS: std::ops::Range<u16> = 90..266;

/// A column through the file list between the paths and the status letters, where the
/// selected row is a flat fill.
const FILE_COLUMN: u16 = 300;

/// A column through the commit list between the graph's lanes and the avatars.
const COMMIT_COLUMN: u16 = 92;

/// Renders `scene` in `theme` at `density` in a window of `size`, on a thread of its own:
/// the conversation timeline keeps glyphs waiting to be prepared per thread, and a second app
/// on the same thread would be handed the first one's font ids.
fn render(
    scene: Scene,
    theme: ThemeSetting,
    density: DensitySetting,
    size: (u16, u16),
) -> image::RgbaImage {
    std::thread::scope(|scope| {
        scope
            .spawn(|| at_density(density, || at_size(size, || scene(theme))))
            .join()
    })
    .expect("the render finished")
}

/// Renders `scene` at every row of [`RENDERS`], saved as `density-<screen>-<density>-<theme>`
/// and compared with its golden where it has one; `measure` checks the row heights the
/// screen draws at a density.
fn at_each_density(
    screen: &str,
    scene: Scene,
    measure: impl Fn(&str, &image::RgbaImage, Step, &Colors),
) {
    if !can_render() {
        return;
    }
    for (step, theme_name, theme, golden) in RENDERS {
        let step = STEPS[step];
        let image = render(scene, theme, step.density, SIZE);
        let name = format!("density-{screen}-{}-{theme_name}", step.name);
        save(&name, &image);
        let colors = colors(theme);
        measure(&name, &image, step, &colors);
        if golden {
            assert_golden(&name, &image);
        }
    }
}

fn render_changes(theme: ThemeSetting) -> image::RgbaImage {
    let (repo, _origin) = super::changes::fixture(true);
    at_golden_now(|| {
        render_app(theme, Some(&repo), |shell, window, cx| {
            super::changes::open_fetch_and_type(shell, super::changes::Then::Stay, window, cx);
        })
        .0
    })
}

fn render_history(theme: ThemeSetting) -> image::RgbaImage {
    let repo = super::history::fixture_at(GOLDEN_NOW);
    at_golden_now(|| {
        render_app(theme, Some(&repo), |shell, window, cx| {
            super::history::show(shell, window, cx);
        })
        .0
    })
}

fn render_stashes(theme: ThemeSetting) -> image::RgbaImage {
    let repo = lycoris_testkit::TestRepo::script(
        "write a.txt base
commit first
write a.txt one
git stash push -m 'half-done parser'
write b.txt two
add b.txt
git stash push",
    );
    render_app(theme, Some(&repo), |shell, window, cx| {
        shell.navigate(Screen::Stashes, window, cx);
    })
    .0
}

fn render_pull_request(theme: ThemeSetting) -> image::RgbaImage {
    super::pull_request_detail::render(theme, |_, _, _| {})
}

/// The pull request's Commits tab: its two-line rows are what density changes on a pull
/// request's first screen (the conversation is prose, at one size at every density).
fn render_pull_commits(theme: ThemeSetting) -> image::RgbaImage {
    super::pull_request_detail::render_commits(theme, |screen, window, cx| {
        let detail = screen.read(cx).detail().cloned();
        if let Some(detail) = detail {
            detail.update(cx, |detail, cx| {
                detail.show_tab(DetailTab::Commits, window, cx);
            });
        }
    })
}

#[test]
fn changes_at_each_density() {
    at_each_density("changes", render_changes, |name, image, step, colors| {
        // The summary field has the focus, so the open file's row is the unfocused selection.
        assert_band(
            name,
            "selected file row",
            image,
            FILE_COLUMN,
            FILE_ROWS,
            colors.sel_panel,
            step.list_row..=step.list_row,
        );
    });
}

#[test]
fn history_at_each_density() {
    at_each_density("history", render_history, |name, image, step, colors| {
        assert_band(
            name,
            "selected commit row",
            image,
            COMMIT_COLUMN,
            COMMIT_ROWS,
            colors.accent_subtle,
            step.commit_row..=step.commit_row,
        );
    });
}

#[test]
fn a_pull_request_at_each_density() {
    at_each_density("pr-detail", render_pull_commits, |_, _, _, _| {});
}

/// Settings → Appearance in a window tall enough for the whole page, started from a settings
/// file that asks for the Comfortable density: the "Lists and text" rows, with the Density
/// control on its last segment.
#[test]
fn the_lists_and_text_rows_in_both_themes() {
    if !can_render() {
        return;
    }
    for (name, theme) in [
        ("settings-lists-and-text-dark", ThemeSetting::Dark),
        ("settings-lists-and-text-light", ThemeSetting::Light),
    ] {
        let (image, colors) = at_density(DensitySetting::Comfortable, || {
            at_size((1280, 1800), || {
                render_app(theme, None, |shell, window, cx| {
                    cx.set_global(FontQueries::fixed(
                        DesktopFonts {
                            interface: Some("Cantarell".to_owned()),
                            monospace: Some("Adwaita Mono".to_owned()),
                        },
                        Vec::new(),
                    ));
                    shell.navigate(Screen::Settings, window, cx);
                    let screen = shell
                        .screen_view(Screen::Settings)
                        .and_then(|view| view.downcast::<SettingsScreen>().ok())
                        .expect("the settings screen is shown");
                    screen.update(cx, |screen, cx| {
                        screen.show_page(Page::Appearance, window, cx);
                    });
                })
            })
        });
        save(name, &image);
        // The Density control: its last segment carries the selected fill, its first does not.
        let (compact, comfortable) = ((922, 1401), (1061, 1401));
        assert_color(
            name,
            "Comfortable segment",
            &image,
            comfortable,
            colors.control_selected,
        );
        assert!(
            !matches(pixel(&image, compact.0, compact.1), colors.control_selected),
            "{name}: the Compact segment is selected too"
        );
    }
}

/// Every density in both themes at the smallest window and 1280 wide, saved as
/// `survey-density-<screen>-<density>-<size>-<theme>`.
#[test]
#[ignore = "survey"]
fn survey_density() {
    if !can_render() {
        return;
    }
    let scenes: [(&str, Scene); 5] = [
        ("changes", render_changes),
        ("history", render_history),
        ("stashes", render_stashes),
        ("pr-detail", render_pull_request),
        ("pr-commits", render_pull_commits),
    ];
    for (screen, scene) in scenes {
        for step in STEPS {
            for (size_name, size) in [("min", (800, 500)), ("1280", (1280, 800))] {
                for (theme_name, theme) in
                    [("dark", ThemeSetting::Dark), ("light", ThemeSetting::Light)]
                {
                    let image = render(scene, theme, step.density, size);
                    let name = format!(
                        "survey-density-{screen}-{}-{size_name}-{theme_name}",
                        step.name
                    );
                    save(&name, &image);
                    super::assert_sheet_corners(&name, &image, &colors(theme));
                }
            }
        }
    }
}
