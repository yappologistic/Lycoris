//! Golden snapshots: renders compared with the PNGs committed under `tests/snapshots/`.
//!
//! [`assert_golden`] compares a capture with `tests/snapshots/<name>.png`. Two renders of the
//! same scene differ slightly between GPU drivers (anti-aliasing, blending rounding), so the
//! comparison has two tolerances: a pixel counts as different only when one of its channels
//! differs by more than [`CHANNEL_TOLERANCE`], and the test fails only when more than
//! [`DIFFERENT_PIXELS`] of the pixels differ (0.1 %: a changed word, icon or border fails it;
//! driver noise does not). A failure writes `<name>-expected.png`, `<name>-actual.png` and
//! `<name>-diff.png` to `target/snapshot-diffs/` and says where they are.
//!
//! `LYCORIS_UPDATE_SNAPSHOTS=1` writes the capture as the new golden instead of comparing.
//! Goldens are stored as opaque RGB at the best PNG compression, and all of them together
//! stay under [`BUDGET_BYTES`] (5 MB; checked by a test), so only one representative state
//! per screen and theme is golden and every other row stays a plain screenshot.
//!
//! The renders come from [`render_app`](super::render_app), which prints `SKIPPED` and
//! returns before capturing on a machine without a GPU adapter; such a test passes without
//! reaching the comparison.

use std::path::{Path, PathBuf};

use image::{
    ImageEncoder as _, Rgb, RgbImage, RgbaImage,
    codecs::png::{CompressionType, FilterType, PngEncoder},
};

/// A channel may differ by this much (of 255) before its pixel counts as different.
const CHANNEL_TOLERANCE: u8 = 3;

/// The share of pixels that may differ before the comparison fails.
const DIFFERENT_PIXELS: f64 = 0.001;

/// The most the committed goldens may weigh together.
const BUDGET_BYTES: u64 = 5 * 1024 * 1024;

/// The row filter of every PNG written here. A screen is flat colour and text, whose rows
/// deflate better as they are than predicted (8 % smaller than the adaptive filter on
/// `stashes-dark.png`; the committed set is recompressed further, still unfiltered).
const PNG_FILTER: FilterType = FilterType::NoFilter;

/// The environment variable that turns comparison into rewriting.
const UPDATE_VARIABLE: &str = "LYCORIS_UPDATE_SNAPSHOTS";

/// The moment golden scenes are seen at: 2026-12-03 14:32:08 UTC. Fixtures that show ages
/// date their commits before it.
pub(crate) const GOLDEN_NOW: i64 = 1_796_308_328;

/// Runs `render` with this thread's clock pinned at [`GOLDEN_NOW`] and dates shown in UTC
/// (see `lycoris_app::clock`), so the ages and dates a render shows do not depend on the day
/// or on the machine's time zone.
pub(crate) fn at_golden_now<T>(render: impl FnOnce() -> T) -> T {
    /// Lets the clock run again however `render` ends.
    struct Release;
    impl Drop for Release {
        fn drop(&mut self) {
            lycoris_app::clock::pin(None);
        }
    }
    lycoris_app::clock::pin(Some(GOLDEN_NOW));
    let _release = Release;
    render()
}

/// Where the goldens live: `crates/lycoris-app/tests/snapshots/`.
fn snapshots_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("snapshots")
}

/// Where failed comparisons leave their images: `target/snapshot-diffs/`.
fn diffs_dir() -> PathBuf {
    // `CARGO_TARGET_TMPDIR` is `<target>/tmp`.
    let tmp = Path::new(env!("CARGO_TARGET_TMPDIR"));
    tmp.parent().unwrap_or(tmp).join("snapshot-diffs")
}

/// Whether this run rewrites goldens.
#[expect(
    clippy::disallowed_methods,
    reason = "the update switch is the caller's choice"
)]
fn updating() -> bool {
    std::env::var_os(UPDATE_VARIABLE).is_some_and(|value| value == "1")
}

/// Compares `image` with the golden `tests/snapshots/<name>.png` (see the module docs), or
/// rewrites the golden when `LYCORIS_UPDATE_SNAPSHOTS=1`.
///
/// # Panics
///
/// When the golden is missing, has another size, or more than 0.1 % of its pixels differ;
/// the message names the images written to `target/snapshot-diffs/`.
#[track_caller]
pub(crate) fn assert_golden(name: &str, image: &RgbaImage) {
    let golden = snapshots_dir().join(format!("{name}.png"));
    if updating() {
        write_png(&golden, &opaque(image));
        println!("updated golden {}", golden.display());
        return;
    }
    let Ok(expected) = image::open(&golden) else {
        let actual = write_failure(name, "actual", &opaque(image));
        panic!(
            "{name}: no golden at {}; the render is at {}. Run with {UPDATE_VARIABLE}=1 to \
             accept it.",
            golden.display(),
            actual.display()
        );
    };
    let expected = expected.to_rgb8();
    let actual = opaque(image);
    if expected.dimensions() != actual.dimensions() {
        let path = write_failure(name, "actual", &actual);
        panic!(
            "{name}: the render is {:?} but the golden is {:?}; the render is at {}",
            actual.dimensions(),
            expected.dimensions(),
            path.display()
        );
    }
    let comparison = compare(&expected, &actual);
    if comparison.fails() {
        let expected_path = write_failure(name, "expected", &expected);
        let actual_path = write_failure(name, "actual", &actual);
        let diff_path = write_failure(name, "diff", &comparison.diff);
        panic!(
            "{name}: {} of {} pixels differ (more than {:.1} %).\n  expected: {}\n  actual:   {}\n  \
             diff:     {}\nRun with {UPDATE_VARIABLE}=1 to accept the new render.",
            comparison.different,
            comparison.total,
            DIFFERENT_PIXELS * 100.,
            expected_path.display(),
            actual_path.display(),
            diff_path.display()
        );
    }
}

/// The outcome of comparing two images of the same size.
struct Comparison {
    /// Pixels with a channel beyond the tolerance.
    different: u64,
    /// All pixels.
    total: u64,
    /// The actual image dimmed, with every different pixel in pure red.
    diff: RgbImage,
}

impl Comparison {
    fn fails(&self) -> bool {
        #[expect(
            clippy::cast_precision_loss,
            reason = "pixel counts of a screenshot are far below f64's exact range"
        )]
        let share = self.different as f64 / self.total.max(1) as f64;
        share > DIFFERENT_PIXELS
    }
}

/// Compares two images of the same size pixel by pixel.
fn compare(expected: &RgbImage, actual: &RgbImage) -> Comparison {
    let mut diff = RgbImage::new(actual.width(), actual.height());
    let mut different = 0;
    for ((want, got), out) in expected
        .pixels()
        .zip(actual.pixels())
        .zip(diff.pixels_mut())
    {
        let differs = want
            .0
            .iter()
            .zip(got.0)
            .any(|(&a, b)| a.abs_diff(b) > CHANNEL_TOLERANCE);
        *out = if differs {
            different += 1;
            Rgb([255, 0, 0])
        } else {
            // A quarter of the brightness: the layout stays readable around the red.
            Rgb(got.0.map(|channel| channel / 4))
        };
    }
    Comparison {
        different,
        total: u64::from(actual.width()) * u64::from(actual.height()),
        diff,
    }
}

/// The render without its alpha channel: captures are opaque, and RGB files are smaller.
fn opaque(image: &RgbaImage) -> RgbImage {
    RgbImage::from_fn(image.width(), image.height(), |x, y| {
        let [r, g, b, _] = image.get_pixel(x, y).0;
        Rgb([r, g, b])
    })
}

/// Writes `image` to `target/snapshot-diffs/<name>-<kind>.png` and returns the path.
fn write_failure(name: &str, kind: &str, image: &RgbImage) -> PathBuf {
    let path = diffs_dir().join(format!("{name}-{kind}.png"));
    write_png(&path, image);
    path
}

/// Writes `image` as a PNG ([`encode_png`]), creating the directory.
fn write_png(path: &Path, image: &RgbImage) {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(path, encode_png(image, PNG_FILTER)).unwrap();
}

/// `image` as a PNG at the best compression with `filter` on every row.
fn encode_png(image: &RgbImage, filter: FilterType) -> Vec<u8> {
    let mut bytes = Vec::new();
    PngEncoder::new_with_quality(&mut bytes, CompressionType::Best, filter)
        .write_image(
            image.as_raw(),
            image.width(),
            image.height(),
            image::ExtendedColorType::Rgb8,
        )
        .unwrap();
    bytes
}

#[test]
fn a_screen_is_written_smaller_than_with_adaptive_filters() {
    let Ok(screen) = image::open(snapshots_dir().join("stashes-dark.png")) else {
        return;
    };
    let screen = screen.into_rgb8();
    let written = encode_png(&screen, PNG_FILTER);
    let adaptive = encode_png(&screen, FilterType::Adaptive);
    assert_eq!(
        image::load_from_memory(&written).unwrap().into_rgb8(),
        screen,
        "lossless"
    );
    assert!(
        written.len() * 20 < adaptive.len() * 19,
        "a golden is written at {} bytes, adaptive filters give {}: keep the smaller",
        written.len(),
        adaptive.len()
    );
}

#[test]
fn a_pixel_differs_only_beyond_the_channel_tolerance() {
    let base = RgbImage::from_pixel(100, 100, Rgb([40, 40, 40]));
    let mut noisy = base.clone();
    for pixel in noisy.pixels_mut() {
        *pixel = Rgb([43, 37, 40]);
    }
    let comparison = compare(&base, &noisy);
    assert_eq!(comparison.different, 0, "a difference of 3 is noise");
    assert!(!comparison.fails());

    let mut changed = base.clone();
    changed.put_pixel(5, 5, Rgb([44, 40, 40]));
    let comparison = compare(&base, &changed);
    assert_eq!(comparison.different, 1, "a difference of 4 counts");
    assert_eq!(*comparison.diff.get_pixel(5, 5), Rgb([255, 0, 0]));
    assert_eq!(*comparison.diff.get_pixel(0, 0), Rgb([10, 10, 10]));
}

#[test]
fn the_comparison_fails_above_a_tenth_of_a_percent_of_pixels() {
    // 10,000 pixels: 10 may differ, 11 may not.
    let base = RgbImage::from_pixel(100, 100, Rgb([0, 0, 0]));
    let with_changes = |count: u32| {
        let mut image = base.clone();
        for x in 0..count {
            image.put_pixel(x, 0, Rgb([255, 255, 255]));
        }
        compare(&base, &image)
    };
    assert!(!with_changes(10).fails());
    assert!(with_changes(11).fails());
}

#[test]
fn the_committed_goldens_stay_within_their_budget() {
    let Ok(entries) = std::fs::read_dir(snapshots_dir()) else {
        return;
    };
    let mut total = 0;
    for entry in entries {
        let entry = entry.unwrap();
        if entry.path().extension().is_some_and(|ext| ext == "png") {
            total += entry.metadata().unwrap().len();
        }
    }
    assert!(
        total <= BUDGET_BYTES,
        "the goldens weigh {total} bytes, over the {BUDGET_BYTES}-byte budget: keep one \
         representative state per screen and theme"
    );
}
