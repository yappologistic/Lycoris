//! Real renders of the app through the headless GPU renderer, written as PNGs.
//!
//! Each feature's rows live in `screens/<feature>.rs` and draw through [`render_app`], which
//! starts the whole app (test services, a settings file with the theme) in a 1440 × 900
//! window, lets the feature set up its scene, and captures the frame. The files go to
//! `$LYCORIS_SCREENS_DIR` when set (`cargo xtask screenshot` points it at `.qa/screens/`),
//! otherwise to Cargo's per-target temporary directory. On a machine without a GPU adapter
//! the tests print `SKIPPED: no GPU adapter` and pass, unless `LYCORIS_REQUIRE_GPU=1` makes
//! that a failure (see [`can_render`]).
//!
//! Every row proves the state it is named for: [`assert_golden`] compares a render with its
//! committed golden (`tests/snapshots/`, see the `golden` module), and the other rows check
//! the pixels that state draws, in theme colours: [`assert_color`] at a point,
//! [`assert_band`] for a highlighted row or tab in a column, [`inked`] for text and icons
//! drawn in a colour.

mod actions;
mod branches;
mod changes;
mod density;
mod golden;
mod history;
mod image_diff;
mod inbox;
mod issues;
mod markdown;
mod merge_box;
mod navigation;
mod opening;
mod operations;
mod pull_request_detail;
mod pull_request_list;
mod pull_requests;
// The reactions row draws its emoji in colour.
mod reactions;
mod repositories;
mod reused_frames;
mod settings;
mod sheet;
mod shell;
mod small_windows;
mod split_commit;
mod stashes;
mod widths;
// The Code and Releases screens.
mod code;
// The review composer under lines of the Files tab.
mod line_comment;

use std::{
    ops::{Range, RangeInclusive},
    path::PathBuf,
    sync::Arc,
};

use gpui::{AppContext as _, Context, HeadlessAppContext, Rgba, Window, WindowHandle, px, size};
use lycoris_app::{ForceClientDecorations, Shell};
use lycoris_store::{Paths, Settings, ThemeSetting};
use lycoris_testkit::TestRepo;
use lycoris_theme::{ActiveTheme as _, Assets, Colors};

use crate::support::test_services;

pub(crate) use golden::assert_golden;

/// The render size, the design's reference window.
pub(crate) const WIDTH: u16 = 1440;
pub(crate) const HEIGHT: u16 = 900;

/// The environment variable that turns a missing GPU adapter into a failure, so a machine
/// meant to render (a GPU machine running `cargo xtask screenshot`) cannot pass every render test
/// by skipping.
const REQUIRE_GPU: &str = "LYCORIS_REQUIRE_GPU";

/// Whether this machine can render. Without a GPU adapter it prints `SKIPPED: no GPU adapter`
/// and returns `false`, or fails when `LYCORIS_REQUIRE_GPU=1`.
#[track_caller]
pub(crate) fn can_render() -> bool {
    let Err(error) = gpui_platform::current_headless_renderer() else {
        return true;
    };
    assert!(
        !gpu_required(),
        "no GPU adapter ({error:#}), and {REQUIRE_GPU}=1 requires one"
    );
    println!("SKIPPED: no GPU adapter ({error:#})");
    false
}

/// Whether `LYCORIS_REQUIRE_GPU=1` is set.
#[expect(
    clippy::disallowed_methods,
    reason = "requiring a GPU is the caller's choice"
)]
fn gpu_required() -> bool {
    std::env::var_os(REQUIRE_GPU).is_some_and(|value| value == "1")
}

/// Where the PNGs go (created).
#[expect(
    clippy::disallowed_methods,
    reason = "the output directory is chosen by the caller"
)]
pub(crate) fn out_dir() -> PathBuf {
    let dir = std::env::var_os("LYCORIS_SCREENS_DIR").map_or_else(
        || PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("screens"),
        PathBuf::from,
    );
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Saves `image` as `<name>.png` in [`out_dir`].
pub(crate) fn save(name: &str, image: &image::RgbaImage) {
    let path = out_dir().join(format!("{name}.png"));
    image.save(&path).unwrap();
    println!("wrote {}", path.display());
}

/// Renders the app at 1440 × 900 in `theme` and returns the image and the colours it was drawn
/// with. With `repo`, that repository is listed and active, and the render waits until it has
/// been read. `setup` runs on the main window's shell once the app has settled; anything it
/// starts in the background finishes before the capture.
pub(crate) fn render_app(
    theme: ThemeSetting,
    repo: Option<&TestRepo>,
    setup: impl FnOnce(&mut Shell, &mut Window, &mut Context<'_, Shell>),
) -> (image::RgbaImage, Colors) {
    render_app_with(theme, repo, &[], setup)
}

/// [`render_app`] with GitHub answering `exchanges` (replay exchange JSON objects).
pub(crate) fn render_app_with(
    theme: ThemeSetting,
    repo: Option<&TestRepo>,
    exchanges: &[String],
    setup: impl FnOnce(&mut Shell, &mut Window, &mut Context<'_, Shell>),
) -> (image::RgbaImage, Colors) {
    render_app_sized(theme, repo, exchanges, SIZE.get(), setup)
}

thread_local! {
    /// The window size [`render_app`] and [`render_app_with`] draw at on this thread: the
    /// reference size unless [`at_size`] says otherwise.
    static SIZE: std::cell::Cell<(u16, u16)> = const { std::cell::Cell::new((WIDTH, HEIGHT)) };
}

/// Runs `render` with every [`render_app`] and [`render_app_with`] in it drawing a window of
/// `width` × `height`, so a scene written for the reference size can be seen at other window
/// widths (the multi-width rows of `widths.rs`).
pub(crate) fn at_size<T>(size: (u16, u16), render: impl FnOnce() -> T) -> T {
    /// Puts the reference size back however `render` ends.
    struct Restore;
    impl Drop for Restore {
        fn drop(&mut self) {
            SIZE.set((WIDTH, HEIGHT));
        }
    }
    SIZE.set(size);
    let _restore = Restore;
    render()
}

thread_local! {
    /// The display scale [`render_app_sized`] draws at on this thread: 1.0 unless
    /// [`at_scale`] says otherwise.
    static SCALE: std::cell::Cell<f32> = const { std::cell::Cell::new(1.0) };
}

/// Runs `render` with every render in it drawn at the display scale `scale` (1.25, 1.5, 2.0),
/// so the image is `scale` times the window's size in each direction. Checks that read
/// the image in device pixels ([`assert_sheet_corners`]) follow the same scale while inside.
pub(crate) fn at_scale<T>(scale: f32, render: impl FnOnce() -> T) -> T {
    /// Puts scale 1.0 back however `render` ends.
    struct Restore;
    impl Drop for Restore {
        fn drop(&mut self) {
            SCALE.set(1.0);
        }
    }
    SCALE.set(scale);
    let _restore = Restore;
    render()
}

thread_local! {
    /// The row density [`render_app_sized`] writes to the settings file on this thread: the
    /// default unless [`at_density`] says otherwise.
    static DENSITY: std::cell::Cell<lycoris_store::DensitySetting> =
        const { std::cell::Cell::new(lycoris_store::DensitySetting::Default) };
}

/// Runs `render` with every render in it started from a settings file that asks for
/// `density` (Settings → Appearance → Density), so the first frame is drawn at it.
pub(crate) fn at_density<T>(
    density: lycoris_store::DensitySetting,
    render: impl FnOnce() -> T,
) -> T {
    /// Puts the default density back however `render` ends.
    struct Restore;
    impl Drop for Restore {
        fn drop(&mut self) {
            DENSITY.set(lycoris_store::DensitySetting::Default);
        }
    }
    DENSITY.set(density);
    let _restore = Restore;
    render()
}

/// `logical` window pixels in device pixels at the current [`at_scale`], rounded the way the
/// renderer sizes its target.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "window sizes and scales are small and positive"
)]
fn device(logical: u16) -> u32 {
    (f32::from(logical) * SCALE.get()).round() as u32
}

/// [`render_app_with`] in a window of `width` × `height` instead of the reference size.
pub(crate) fn render_app_sized(
    theme: ThemeSetting,
    repo: Option<&TestRepo>,
    exchanges: &[String],
    (width, height): (u16, u16),
    setup: impl FnOnce(&mut Shell, &mut Window, &mut Context<'_, Shell>),
) -> (image::RgbaImage, Colors) {
    let (mut cx, window, _root) = open_app_sized(theme, repo, exchanges, (width, height), setup);
    let image = cx
        .capture_screenshot(window.into())
        .expect("headless render");
    assert_eq!(
        (image.width(), image.height()),
        (device(width), device(height))
    );
    let colors = cx.update(|cx| cx.theme().colors);
    (image, colors)
}

/// The app [`render_app_sized`] captures, drawn until nothing moves, with the directory its
/// settings live in.
fn open_app_sized(
    theme: ThemeSetting,
    repo: Option<&TestRepo>,
    exchanges: &[String],
    (width, height): (u16, u16),
    setup: impl FnOnce(&mut Shell, &mut Window, &mut Context<'_, Shell>),
) -> (HeadlessAppContext, WindowHandle<Shell>, tempfile::TempDir) {
    // Only the bundled fonts, so the render does not depend on what the machine has
    // installed.
    let text_system = Arc::new(gpui_wgpu::CosmicTextSystem::new_without_system_fonts(
        lycoris_assets::UI_FONT_FAMILY,
    ));
    let mut cx = HeadlessAppContext::with_platform(text_system, Arc::new(Assets), || {
        gpui_platform::current_headless_renderer()
    });
    // The theme comes from a real settings file, the way the app starts.
    let root = tempfile::tempdir().unwrap();
    let paths = Paths::under(root.path());
    let mut settings = Settings::default();
    settings.appearance.theme = theme;
    settings.appearance.density = DENSITY.get();
    lycoris_store::save_settings(&paths, &settings).unwrap();
    cx.update(|cx| {
        cx.set_global(ForceClientDecorations(true));
        // Enter animations (toast, dialog) draw their end state, as the capture is immediate.
        cx.set_reduce_motion(true);
        let mut services = test_services(Some(paths), repo.map(TestRepo::home), cx);
        services.transport = Arc::new(
            lycoris_github::ReplayTransport::from_json(&format!(
                r#"{{ "exchanges": [{}] }}"#,
                exchanges.join(",")
            ))
            .unwrap(),
        );
        let images = IMAGES.take();
        if !images.is_empty() {
            services.images = Arc::new(
                lycoris_github::ReplayTransport::from_json(&format!(
                    r#"{{ "exchanges": [{}] }}"#,
                    images.join(",")
                ))
                .unwrap(),
            );
        }
        if let Some(repo) = repo {
            let id = services
                .data
                .add_repo(repo.path(), chrono::Utc::now())
                .unwrap();
            services.data.mark_opened(id, chrono::Utc::now()).unwrap();
        }
        lycoris_app::init(services, cx);
    });

    let window = cx
        .open_window(
            size(px(f32::from(width)), px(f32::from(height))),
            |window, cx| cx.new(|cx| Shell::new(window, cx)),
        )
        .unwrap();
    cx.simulate_window_scale_factor_change(window.into(), SCALE.get());
    // The repository list and the first read happen in the background.
    cx.allow_parking();
    cx.run_until_parked();
    cx.update_window(window.into(), |root, window, cx| {
        let shell = root.downcast::<Shell>().unwrap();
        shell.update(cx, |shell, cx| setup(shell, window, cx));
    })
    .unwrap();
    // Icons rasterize on the background executor: let those tasks finish, then draw again.
    cx.run_until_parked();
    cx.update_window(window.into(), |_, window, _| window.refresh())
        .unwrap();
    cx.run_until_parked();
    (cx, window, root)
}

/// The pixel at (`x`, `y`).
pub(crate) fn pixel(image: &image::RgbaImage, x: u16, y: u16) -> image::Rgba<u8> {
    *image.get_pixel(u32::from(x), u32::from(y))
}

/// Asserts that the pixel at (`x`, `y`) shows `want`.
#[track_caller]
pub(crate) fn assert_color(
    name: &str,
    what: &str,
    image: &image::RgbaImage,
    (x, y): (u16, u16),
    want: gpui::Hsla,
) {
    let got = pixel(image, x, y);
    assert!(
        matches(got, want),
        "{name}: {what} at ({x}, {y}) is {got:?}, expected {:?}",
        Rgba::from(want)
    );
}

/// Whether a rendered pixel shows `want`, within rounding of the colour conversions.
pub(crate) fn matches(got: image::Rgba<u8>, want: gpui::Hsla) -> bool {
    let want = Rgba::from(want);
    let close = |channel: u8, want: f32| (f32::from(channel) / 255. - want).abs() < 0.02;
    close(got[0], want.r) && close(got[1], want.g) && close(got[2], want.b)
}

/// The rows `ys` of column `x` that show `want`.
pub(crate) fn rows_matching(
    image: &image::RgbaImage,
    x: u16,
    ys: Range<u16>,
    want: gpui::Hsla,
) -> Vec<u16> {
    ys.filter(|&y| matches(pixel(image, x, y), want)).collect()
}

/// How many pixels of the rectangle `xs` × `ys` show `want`.
pub(crate) fn count_matching(
    image: &image::RgbaImage,
    xs: Range<u16>,
    ys: Range<u16>,
    want: gpui::Hsla,
) -> usize {
    xs.flat_map(|x| ys.clone().map(move |y| (x, y)))
        .filter(|&(x, y)| matches(pixel(image, x, y), want))
        .count()
}

/// Asserts that column `x` crosses exactly one unbroken band of `want` within `ys`, between
/// `heights` pixels tall (a highlighted row, a selection, a tab underline), and returns its
/// first and last row. Pick a column clear of text, where the band is a flat fill.
#[track_caller]
pub(crate) fn assert_band(
    name: &str,
    what: &str,
    image: &image::RgbaImage,
    x: u16,
    ys: Range<u16>,
    want: gpui::Hsla,
    heights: RangeInclusive<u16>,
) -> (u16, u16) {
    let rows = rows_matching(image, x, ys.clone(), want);
    let (Some(&top), Some(&bottom)) = (rows.first(), rows.last()) else {
        panic!(
            "{name}: no {what} at x {x} between y {} and {} (expected {:?})",
            ys.start,
            ys.end,
            Rgba::from(want)
        );
    };
    let height = bottom - top + 1;
    assert_eq!(
        usize::from(height),
        rows.len(),
        "{name}: one {what} at x {x}, got rows {rows:?}"
    );
    assert!(
        heights.contains(&height),
        "{name}: the {what} at x {x} is {height} px tall (y {top}–{bottom}), expected {heights:?}"
    );
    (top, bottom)
}

/// How many pixels of the rectangle `xs` × `ys` show `want` drawn over `over` with at least
/// half coverage: the text and icons drawn in `want`, whatever their anti-aliasing, where
/// [`matches`] would only find the few fully covered pixels of a thin stroke.
pub(crate) fn inked(
    image: &image::RgbaImage,
    xs: Range<u16>,
    ys: Range<u16>,
    want: gpui::Hsla,
    over: gpui::Hsla,
) -> usize {
    let channels = |color: gpui::Hsla| {
        let color = Rgba::from(color);
        [color.r, color.g, color.b]
    };
    let (want, over) = (channels(want), channels(over));
    let step: [f32; 3] = std::array::from_fn(|i| want[i] - over[i]);
    let length: f32 = step.iter().map(|d| d * d).sum();
    assert!(length > 0., "a colour cannot be inked over itself");
    xs.flat_map(|x| ys.clone().map(move |y| (x, y)))
        .filter(|&(x, y)| {
            let got = pixel(image, x, y);
            let got: [f32; 3] = std::array::from_fn(|i| f32::from(got[i]) / 255.);
            // How far along the line from `over` to `want` the pixel is, and how far off it.
            let coverage = (0..3).map(|i| (got[i] - over[i]) * step[i]).sum::<f32>() / length;
            coverage >= 0.5
                && (0..3).all(|i| (got[i] - (over[i] + coverage * step[i])).abs() < 0.04)
        })
        .count()
}

/// Asserts that, in the strip of tabs whose underline row falls in `ys`, the tab over column
/// `selected` carries the selected tab's neutral underline and the tabs over `others` do not.
#[track_caller]
pub(crate) fn assert_tab_selected(
    name: &str,
    image: &image::RgbaImage,
    ys: Range<u16>,
    selected: u16,
    others: &[u16],
    colors: &Colors,
) {
    assert_band(
        name,
        "selected tab's underline",
        image,
        selected,
        ys.clone(),
        colors.text_primary,
        1..=3,
    );
    for &x in others {
        let rows = rows_matching(image, x, ys.clone(), colors.text_primary);
        assert!(
            rows.is_empty(),
            "{name}: the tab at x {x} is underlined too (rows {rows:?})"
        );
    }
}

/// Asserts that at least `least` pixels of `xs` × `ys` are inked in `want` over `over` (see
/// [`inked`]).
#[track_caller]
pub(crate) fn assert_inked(
    name: &str,
    what: &str,
    image: &image::RgbaImage,
    xs: Range<u16>,
    ys: Range<u16>,
    want: gpui::Hsla,
    over: gpui::Hsla,
    least: usize,
) {
    let count = inked(image, xs.clone(), ys.clone(), want, over);
    assert!(
        count >= least,
        "{name}: {what} inks {count} pixels in x {xs:?}, y {ys:?}, expected at least {least} in \
         {:?}",
        Rgba::from(want)
    );
}

/// Asserts that the sheet (the rounded panel that holds the current screen) shows all four
/// corners round: at each corner of its bounds, the first pixel row and column of the wedge
/// outside its rounded outline show the desk, not the sheet's or a screen's fill. The
/// sheet lies between the title bar, the status bar, the sidebar (full or rail) and the
/// right margin; the side its left edge is on is found from the pixels. Inside [`at_scale`]
/// the image is read in that scale's device pixels, the edges landing on fractional pixels
/// at 1.25 and 1.5.
///
/// The bottom corners may read a few levels darker than the desk: on light, the sheet's
/// contact shadow falls into them as it does along the bottom edge.
#[track_caller]
pub(crate) fn assert_sheet_corners(name: &str, image: &image::RgbaImage, colors: &Colors) {
    use lycoris_theme::metrics;
    let scale = SCALE.get();
    let desk = Rgba::from(colors.bg_app);
    #[expect(
        clippy::cast_possible_truncation,
        reason = "a colour channel is 0..=1, so 0..=255"
    )]
    let to_u8 = |channel: f32| (channel * 255.).round() as i16;
    let want = [to_u8(desk.r), to_u8(desk.g), to_u8(desk.b)];
    // Within `darker` levels below the desk and 3 above it, in every channel.
    let near_desk = |x: u32, y: u32, darker: i16| {
        let pixel = image.get_pixel(x, y).0;
        (0..3).all(|channel| (-darker..=3).contains(&(i16::from(pixel[channel]) - want[channel])))
    };
    let is_desk = |x: u32, y: u32| near_desk(x, y, 3);
    let device = |value: gpui::Pixels| f32::from(value) * scale;
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "the layout metrics are small positive lengths"
    )]
    let (floor, ceil) = (
        |value: f32| value.floor() as u32,
        |value: f32| value.ceil() as u32,
    );
    let radius = device(metrics::RADIUS_SHEET);
    // The first device pixel row and column touching the sheet's bounds on each side.
    let top = floor(device(metrics::TITLEBAR_HEIGHT));
    #[expect(
        clippy::cast_precision_loss,
        reason = "an image is a few thousand pixels wide"
    )]
    let (width, height) = (image.width() as f32, image.height() as f32);
    let bottom = ceil(height - device(metrics::STATUS_BAR_HEIGHT)) - 1;
    let right = ceil(width - device(metrics::SHEET_MARGIN)) - 1;
    let probe = top + ceil(radius * 3.);
    let past_shadow = ceil(5. * scale);
    let left = [metrics::SIDEBAR_WIDTH, metrics::SIDEBAR_RAIL_WIDTH]
        .map(device)
        .into_iter()
        // A few pixels out, past the light theme's soft shadow along the edge.
        .find(|&left| is_desk(floor(left) - past_shadow, probe) && !is_desk(ceil(left), probe))
        .map_or_else(
            || panic!("{name}: the sheet's left edge is not where the sidebar ends"),
            floor,
        );
    let inset = ceil(radius * 3.);
    assert!(
        !is_desk(left + inset, top + 1) && !is_desk(right - inset, bottom - 1),
        "{name}: the sheet is not drawn between x {left}..={right}, y {top}..={bottom}"
    );
    // How many pixels from a corner along its first row (and column) lie wholly outside the
    // rounded outline, less one for an edge that lands mid-pixel: the circle reaches the
    // row's far side `radius - sqrt(2 radius - 1)` from the corner.
    let wedge = floor(radius - (2. * radius - 1.).sqrt())
        .saturating_sub(1)
        .max(1);
    for (corner, x, y, (dx, dy), darker) in [
        ("top left", left, top, (1, 1), 3),
        ("top right", right, top, (-1, 1), 3),
        ("bottom left", left, bottom, (1, -1), 8),
        ("bottom right", right, bottom, (-1, -1), 8),
    ] {
        let step = |from: u32, by: i32, k: u32| {
            if by < 0 { from - k } else { from + k }
        };
        for (px, py) in (0..wedge).flat_map(|k| [(step(x, dx, k), y), (x, step(y, dy, k))]) {
            assert!(
                near_desk(px, py, darker),
                "{name}: the sheet's {corner} corner is square: ({px}, {py}) is {:?}, not the \
                 desk {want:?}",
                image.get_pixel(px, py).0
            );
        }
    }
}

thread_local! {
    /// What the avatar client is served on this thread's next render ([`with_images`]).
    static IMAGES: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Runs `render` with the next [`render_app`] in it serving `exchanges` (replay exchange JSON
/// objects) to the avatar client, so a scene can show pictures.
pub(crate) fn with_images<T>(exchanges: Vec<String>, render: impl FnOnce() -> T) -> T {
    IMAGES.set(exchanges);
    let result = render();
    IMAGES.take();
    result
}
