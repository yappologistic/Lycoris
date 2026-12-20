//! The sheet's corners on every screen and state: the rounded panel that holds the
//! current screen keeps all four corners round whatever the screen paints, at the smallest
//! window, 1280, 1920 and 2560 wide, in both themes. Ignored like the other surveys (it
//! draws a hundred frames):
//! `cargo nextest run -p lycoris-app --run-ignored only -E 'test(/sheet::/)'`. The History
//! and Branches goldens and every `widths::survey_*` check the corners on their renders too.
//!
//! A second survey draws every scene at the display scales 1.25, 1.5 and 2.0 (the smallest
//! window and 1280 wide), where the corner wedges' path coverage and the sheet's rounded
//! quad meet on fractional device pixels.

use std::panic::{AssertUnwindSafe, catch_unwind};

use lycoris_app::Screen;
use lycoris_store::ThemeSetting;
use lycoris_testkit::TestRepo;

use super::{assert_sheet_corners, at_scale, at_size, can_render, render_app, save};

/// Every survey size: the minimum window, then 1280, 1920 and 2560 wide.
const SIZES: [(&str, (u16, u16)); 4] = [
    ("min", (800, 500)),
    ("1280", (1280, 800)),
    ("1920", (1920, 1080)),
    ("2560", (2560, 1440)),
];

const THEMES: [(&str, ThemeSetting); 2] =
    [("dark", ThemeSetting::Dark), ("light", ThemeSetting::Light)];

/// A merge of `feature` into `main` stopped on two files.
const MERGE_STOPPED: &str = "write README.md base
write src/lib.rs base
commit Initial commit
branch feature
switch feature
write src/lib.rs feature
commit Parse quoted strings
switch main
write src/lib.rs main
commit Handle empty input
git! merge --no-edit feature";

/// Each scene: its name, the repository it opens (none for the first run) and the screen.
fn scenes() -> Vec<(&'static str, Option<TestRepo>, Option<Screen>)> {
    let clean = || TestRepo::script("write a.txt one\ncommit first");
    vec![
        ("first-run", None, None),
        ("changes-empty", Some(clean()), Some(Screen::Changes)),
        (
            "changes-files",
            Some(TestRepo::script(
                "write a.txt one\ncommit first\nwrite a.txt two\nwrite b.txt new",
            )),
            Some(Screen::Changes),
        ),
        (
            "changes-conflicts",
            Some(TestRepo::script(MERGE_STOPPED)),
            Some(Screen::Changes),
        ),
        ("history", Some(clean()), Some(Screen::History)),
        ("branches", Some(clean()), Some(Screen::Branches)),
        ("stashes-empty", Some(clean()), Some(Screen::Stashes)),
        (
            "stashes",
            Some(TestRepo::script(
                "write a.txt one\ncommit first\nwrite a.txt two\ngit stash push -q -m wip",
            )),
            Some(Screen::Stashes),
        ),
        ("pull-requests", Some(clean()), Some(Screen::PullRequests)),
        ("issues", Some(clean()), Some(Screen::Issues)),
        ("actions", Some(clean()), Some(Screen::Actions)),
        ("inbox", Some(clean()), Some(Screen::Inbox)),
        ("settings", Some(clean()), Some(Screen::Settings)),
    ]
}

/// Every scene at every size in both themes: saved as `corners-<scene>-<size>-<theme>`, and
/// every render whose sheet shows a square corner is named in the failure.
#[test]
#[ignore = "corner survey"]
fn survey_sheet_corners() {
    survey(1.0, &SIZES);
}

/// Every scene at the fractional and double display scales, the smallest window and 1280
/// wide, in both themes: saved as `corners-<scene>-<size>-<theme>@<scale>x`.
#[test]
#[ignore = "corner survey"]
fn survey_sheet_corners_at_every_scale() {
    for scale in [1.25, 1.5, 2.0] {
        survey(scale, &SIZES[..2]);
    }
}

/// Draws every scene at `sizes` in both themes at the display scale `scale` and checks the
/// sheet's corners, naming every render with a square one in the failure.
fn survey(scale: f32, sizes: &[(&str, (u16, u16))]) {
    if !can_render() {
        return;
    }
    let suffix = if (scale - 1.0).abs() < f32::EPSILON {
        String::new()
    } else {
        format!("@{scale}x")
    };
    let mut square = Vec::new();
    for (name, repo, screen) in scenes() {
        for &(size_name, size) in sizes {
            for (theme_name, theme) in THEMES {
                let file = format!("corners-{name}-{size_name}-{theme_name}{suffix}");
                let checked = at_scale(scale, || {
                    let (image, colors) = at_size(size, || {
                        render_app(theme, repo.as_ref(), |shell, window, cx| {
                            if let Some(screen) = screen {
                                shell.navigate(screen, window, cx);
                            }
                        })
                    });
                    save(&file, &image);
                    catch_unwind(AssertUnwindSafe(|| {
                        assert_sheet_corners(&file, &image, &colors);
                    }))
                });
                if let Err(failure) = checked {
                    let message = failure
                        .downcast_ref::<String>()
                        .cloned()
                        .unwrap_or_else(|| file.clone());
                    square.push(message);
                }
            }
        }
    }
    assert!(square.is_empty(), "square corners in {square:#?}");
}

/// On light, the sheet's contact shadow shows in its bottom corners as it does below its
/// bottom edge, not erased by the desk-coloured wedges; on dark, which has no shadow, the
/// corners are the plain desk.
#[test]
fn the_contact_shadow_reaches_the_bottom_corners_on_light_only() {
    use lycoris_theme::metrics;
    if !can_render() {
        return;
    }
    let repo = TestRepo::script("write a.txt one\ncommit first");
    for (theme_name, theme) in THEMES {
        let (image, colors) = at_size((1280, 800), || {
            render_app(theme, Some(&repo), |shell, window, cx| {
                shell.navigate(Screen::History, window, cx);
            })
        });
        let gray = |x: u32, y: u32| i16::from(image.get_pixel(x, y).0[1]);
        #[expect(clippy::cast_possible_truncation, reason = "a channel is 0..=255")]
        let desk = (gpui::Rgba::from(colors.bg_app).g * 255.).round() as i16;
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "the layout metrics are small whole positive lengths"
        )]
        let whole = |value: gpui::Pixels| f32::from(value) as u32;
        let bottom = 800 - whole(metrics::STATUS_BAR_HEIGHT) - 1;
        let right = 1280 - whole(metrics::SHEET_MARGIN) - 1;
        let left = whole(metrics::SIDEBAR_WIDTH);
        for (corner, x) in [("bottom left", left + 1), ("bottom right", right - 1)] {
            let shade = desk - gray(x, bottom);
            match theme {
                ThemeSetting::Light => assert!(
                    (1..=4).contains(&shade),
                    "{theme_name}: the {corner} corner is {shade} levels under the desk, not shaded"
                ),
                _ => assert!(
                    shade.abs() <= 1,
                    "{theme_name}: the {corner} corner is {shade} levels off the desk"
                ),
            }
        }
    }
}
