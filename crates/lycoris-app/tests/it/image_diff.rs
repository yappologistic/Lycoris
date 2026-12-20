//! Binary files in a diff over the full app, drawn in History's diff pane: a
//! modified PNG compares in 2-up, swipe and onion skin with each side's dimensions and size;
//! an added JPEG and a deleted PNG show alone; an animated GIF, a WebP and an SVG draw through
//! the media pipeline (the SVG with its source a toggle away); a video and a PDF show their
//! sizes on a card. git is the oracle for sizes (`git cat-file -s`).
//!
//! The same files from a pull request without the clone come from GitHub's contents API
//! (`image_diff_rest.json`, with its `source`): every exchange used, `Accept` as documented,
//! no request body.
//!
//! Speed guards: showing a file again reads and decodes nothing (cached → 0), switching modes
//! decodes nothing, and every picture box is drawn at its final size from the first frame
//! its image is known, before GPUI has decoded it (no layout jump).

use std::sync::Arc;

use gpui::{Entity, TestAppContext, VisualTestContext};
use lycoris_app::history::{HistoryScreen, Show};
use lycoris_app::{
    CompareMode, DiffFile, DiffPane, DiffSource, MediaKind, MediaLoads, MediaView, PullMedia,
    Screen, media_loads,
};
use lycoris_diff::{Content, FileDiff, FileStatus};
use lycoris_git::{Oid, RemoteRepo};
use lycoris_testkit::TestRepo;
use serde_json::Value;

use crate::repositories::{open_app, sign_in, viewer};
use crate::support::{TestApp, active_model};

const REST: &str = include_str!("../../../lycoris-github/tests/fixtures/image_diff_rest.json");

// ---------------------------------------------------------------------------------------
// Fixture files (shared with the screenshots)

/// A `width` × `height` PNG in `rgba`, its left quarter transparent so the checkerboard shows.
pub(crate) fn png(width: u32, height: u32, rgba: [u8; 4]) -> Vec<u8> {
    let image = image::RgbaImage::from_fn(width, height, |x, _| {
        if x < width / 4 {
            image::Rgba([0, 0, 0, 0])
        } else {
            image::Rgba(rgba)
        }
    });
    encode(
        &image::DynamicImage::ImageRgba8(image),
        image::ImageFormat::Png,
    )
}

/// A `width` × `height` JPEG of a gradient.
pub(crate) fn jpeg(width: u32, height: u32) -> Vec<u8> {
    let image = image::RgbImage::from_fn(width, height, |x, y| {
        image::Rgb([
            u8::try_from(x * 255 / width).unwrap(),
            u8::try_from(y * 255 / height).unwrap(),
            160,
        ])
    });
    encode(
        &image::DynamicImage::ImageRgb8(image),
        image::ImageFormat::Jpeg,
    )
}

/// A lossless `width` × `height` WebP.
pub(crate) fn webp(width: u32, height: u32, rgba: [u8; 4]) -> Vec<u8> {
    let image = image::RgbaImage::from_pixel(width, height, image::Rgba(rgba));
    encode(
        &image::DynamicImage::ImageRgba8(image),
        image::ImageFormat::WebP,
    )
}

/// A looping GIF of `frames` frames, each a shade of blue.
pub(crate) fn gif(width: u32, height: u32, frames: u8) -> Vec<u8> {
    let mut bytes = Vec::new();
    {
        let mut encoder = image::codecs::gif::GifEncoder::new(&mut bytes);
        encoder
            .set_repeat(image::codecs::gif::Repeat::Infinite)
            .unwrap();
        let frames = (0..frames).map(|index| {
            let shade = 80 + index * 40;
            image::Frame::new(image::RgbaImage::from_pixel(
                width,
                height,
                image::Rgba([0, shade / 2, shade, 255]),
            ))
        });
        encoder.encode_frames(frames).unwrap();
    }
    bytes
}

fn encode(image: &image::DynamicImage, format: image::ImageFormat) -> Vec<u8> {
    let mut bytes = Vec::new();
    image
        .write_to(&mut std::io::Cursor::new(&mut bytes), format)
        .unwrap();
    bytes
}

/// An SVG of a circle of `radius`.
pub(crate) fn svg(radius: u32) -> String {
    format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"48\" height=\"48\" viewBox=\"0 0 48 48\">\n  <circle cx=\"24\" cy=\"24\" r=\"{radius}\" fill=\"#7c5cff\"/>\n</svg>\n"
    )
}

/// `len` bytes that start like an MP4 (`ftyp` box) and are binary to git.
pub(crate) fn mp4(len: usize) -> Vec<u8> {
    let mut bytes = b"\0\0\0\x18ftypmp42\0\0\0\0mp42isom".to_vec();
    bytes.resize(len, 0);
    bytes
}

/// `len` bytes that start like a PDF and are binary to git.
pub(crate) fn pdf(len: usize, fill: u8) -> Vec<u8> {
    let mut bytes = b"%PDF-1.7\n%\xe2\xe3\xcf\xd3\n\0".to_vec();
    bytes.resize(len, fill);
    bytes
}

/// A repository whose last commit changes one file of every kind: a modified PNG (40 × 30
/// → 60 × 30), an added JPEG, a modified animated GIF, a modified WebP, a modified SVG, an
/// added MP4, a modified PDF and a deleted PNG.
pub(crate) fn media_repo() -> TestRepo {
    let repo = TestRepo::script("write README.md media\ncommit first");
    repo.write("assets/logo.png", png(40, 30, [220, 60, 60, 255]));
    repo.write("assets/old.png", png(24, 24, [60, 160, 90, 255]));
    repo.write("assets/spin.gif", gif(16, 16, 1));
    repo.write("assets/badge.webp", webp(20, 20, [40, 120, 220, 255]));
    repo.write("assets/icon.svg", svg(12));
    repo.write("docs/guide.pdf", pdf(2_000, b'a'));
    repo.run("commit Add media");
    repo.write("assets/logo.png", png(60, 30, [60, 90, 220, 255]));
    repo.write("assets/photo.jpg", jpeg(32, 24));
    repo.write("assets/spin.gif", gif(16, 16, 3));
    repo.write("assets/badge.webp", webp(28, 20, [240, 160, 40, 255]));
    repo.write("assets/icon.svg", svg(20));
    repo.write("media/demo.mp4", mp4(3 * 1024 * 1024 + 512));
    repo.write("docs/guide.pdf", pdf(3_500, b'b'));
    std::fs::remove_file(repo.path().join("assets/old.png")).unwrap();
    repo.run("commit Update media");
    repo
}

// ---------------------------------------------------------------------------------------
// Helpers

/// Shows the History screen and returns its diff pane, drawn in the window.
fn history_pane(app: &TestApp, cx: &mut VisualTestContext) -> Entity<DiffPane> {
    cx.dispatch_action(Show);
    cx.run_until_parked();
    let history = app
        .shell
        .read_with(cx, |shell, _| shell.screen_view(Screen::History))
        .expect("the screen was built")
        .downcast::<HistoryScreen>()
        .expect("a history screen");
    history.read_with(cx, HistoryScreen::diff_pane)
}

/// The most sides any test here reads: the fixtures hold a handful of files of two sides.
const READ_BOUND: usize = 64;

/// Fails the test as soon as the media views have started more than [`READ_BOUND`] reads. A
/// view that reads again what the pipeline already holds asks on every frame, each read
/// redrawing the view: `run_until_parked` then never returns, and without this bound the
/// test would spin until the runner's timeout (120 s) instead of failing where the count
/// passes it.
fn bound_reads(cx: &mut VisualTestContext) {
    cx.update(|_, cx| {
        cx.observe_global::<MediaLoads>(|cx| {
            let reads = media_loads(cx).reads;
            assert!(
                reads <= READ_BOUND,
                "the media views started {reads} reads (at most {READ_BOUND} expected): \
                 something is read again on every frame"
            );
        })
        .detach();
    });
}

fn redraw(cx: &mut VisualTestContext) {
    for _ in 0..3 {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }
}

/// Shows `path` of commit `oid` in `pane` and draws until everything has landed.
fn show(pane: &Entity<DiffPane>, oid: Oid, path: &str, cx: &mut VisualTestContext) {
    let model = active_model(cx).expect("a repository is active");
    pane.update(cx, |pane, cx| {
        pane.show(&model, DiffFile::new(DiffSource::Commit(oid), path), cx);
    });
    redraw(cx);
}

fn media(pane: &Entity<DiffPane>, cx: &mut VisualTestContext) -> Option<Entity<MediaView>> {
    pane.read_with(cx, |pane, cx| pane.media(cx).cloned())
}

/// A box side in whole pixels.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "box sides are small and positive"
)]
fn whole(side: f32) -> u32 {
    side.round() as u32
}

/// `git cat-file -s <rev>`.
fn git_size(repo: &TestRepo, rev: &str) -> u64 {
    repo.git(&["cat-file", "-s", rev]).trim().parse().unwrap()
}

/// The sizes of the boxes painted for the picture whose key ends with `suffix`.
fn boxes(
    view: &Entity<MediaView>,
    suffix: &str,
    cx: &mut VisualTestContext,
) -> Vec<(f32, f32, bool)> {
    view.read_with(cx, |view, _| {
        view.drawn_boxes()
            .into_iter()
            .filter(|drawn| drawn.key.ends_with(suffix))
            .map(|drawn| {
                (
                    drawn.bounds.size.width.as_f32(),
                    drawn.bounds.size.height.as_f32(),
                    drawn.decoded,
                )
            })
            .collect()
    })
}

// ---------------------------------------------------------------------------------------
// From the clone

#[gpui::test]
fn every_kind_of_binary_file_shows_the_way_github_shows_it(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with(media_repo(), cx);
    bound_reads(cx);
    let pane = history_pane(&app, cx);
    let head: Oid = app.repo().rev_parse("HEAD").trim().parse().unwrap();
    let repo = app.repo();

    // A modified PNG: 2-up by default, both sides at their own size, sizes from git.
    show(&pane, head, "assets/logo.png", cx);
    let view = media(&pane, cx).expect("a binary image draws as media");
    view.read_with(cx, |view, _| {
        assert_eq!(view.kind(), Some(MediaKind::Image));
        assert_eq!(view.mode(), CompareMode::TwoUp, "2-up is the default");
        assert_eq!(
            view.sizes(),
            (
                Some(git_size(repo, "HEAD~1:assets/logo.png")),
                Some(git_size(repo, "HEAD:assets/logo.png"))
            )
        );
    });
    let sizes: std::collections::BTreeSet<(u32, u32)> = boxes(&view, "assets/logo.png", cx)
        .into_iter()
        .map(|(width, height, _)| (whole(width), whole(height)))
        .collect();
    assert_eq!(
        sizes,
        [(40, 30), (60, 30)].into_iter().collect(),
        "each side at its natural size (the stage is larger)"
    );

    // An added JPEG and a deleted PNG: one side each.
    show(&pane, head, "assets/photo.jpg", cx);
    let view = media(&pane, cx).unwrap();
    view.read_with(cx, |view, _| {
        assert_eq!(
            view.sizes(),
            (None, Some(git_size(repo, "HEAD:assets/photo.jpg")))
        );
    });
    assert!(
        boxes(&view, "assets/photo.jpg", cx)
            .iter()
            .any(|&(w, h, _)| (w, h) == (32., 24.))
    );

    show(&pane, head, "assets/old.png", cx);
    let view = media(&pane, cx).unwrap();
    view.read_with(cx, |view, _| {
        assert_eq!(
            view.sizes(),
            (Some(git_size(repo, "HEAD~1:assets/old.png")), None)
        );
    });
    assert!(
        boxes(&view, "assets/old.png", cx)
            .iter()
            .any(|&(w, h, _)| (w, h) == (24., 24.))
    );

    // An animated GIF and a WebP go through the same pipeline.
    show(&pane, head, "assets/spin.gif", cx);
    let view = media(&pane, cx).unwrap();
    assert!(
        boxes(&view, "assets/spin.gif", cx)
            .iter()
            .any(|&(w, h, _)| (w, h) == (16., 16.))
    );
    show(&pane, head, "assets/badge.webp", cx);
    let view = media(&pane, cx).unwrap();
    assert!(
        boxes(&view, "assets/badge.webp", cx)
            .iter()
            .any(|&(w, h, _)| (w, h) == (28., 20.))
    );

    // An SVG is text to git: drawn as an image (its own 48 × 48), the source a toggle away.
    show(&pane, head, "assets/icon.svg", cx);
    let view = media(&pane, cx).expect("an SVG draws as an image");
    assert_eq!(
        view.read_with(cx, |view, _| view.kind()),
        Some(MediaKind::Svg)
    );
    assert!(
        boxes(&view, "assets/icon.svg", cx)
            .iter()
            .any(|&(w, h, _)| (w, h) == (48., 48.))
    );
    pane.update(cx, |pane, cx| pane.set_svg_source(true, cx));
    redraw(cx);
    assert!(media(&pane, cx).is_none(), "the source diff: lines again");
    let lines = pane.read_with(cx, |pane, cx| {
        pane.diff(cx)
            .map(|diff| matches!(diff.content, Content::Text(_)))
    });
    assert_eq!(lines, Some(true));
    pane.update(cx, |pane, cx| pane.set_svg_source(false, cx));
    redraw(cx);
    assert!(media(&pane, cx).is_some());

    // A video and a PDF: their sizes, nothing decoded.
    let decodes = cx.update(|_, cx| media_loads(cx).decodes);
    show(&pane, head, "media/demo.mp4", cx);
    let view = media(&pane, cx).unwrap();
    view.read_with(cx, |view, _| {
        assert_eq!(view.kind(), Some(MediaKind::Video));
        assert_eq!(
            view.sizes(),
            (None, Some(git_size(repo, "HEAD:media/demo.mp4")))
        );
    });
    show(&pane, head, "docs/guide.pdf", cx);
    let view = media(&pane, cx).unwrap();
    view.read_with(cx, |view, _| {
        assert_eq!(view.kind(), Some(MediaKind::Other));
        assert_eq!(view.sizes(), (Some(2_000), Some(3_500)));
    });
    assert_eq!(
        cx.update(|_, cx| media_loads(cx).decodes),
        decodes,
        "a video or a PDF is never read for its bytes"
    );
}

#[gpui::test]
fn the_working_tree_shows_its_images_too(cx: &mut TestAppContext) {
    let repo = media_repo();
    repo.write("assets/logo.png", png(80, 40, [30, 200, 120, 255]));
    let (_app, cx) = TestApp::with(repo, cx);
    bound_reads(cx);
    let changes_pane = cx.update(|_, cx| {
        lycoris_app::navigate(Screen::Changes, cx);
        lycoris_app::AppState::global(cx)
            .shell()
            .and_then(|shell| shell.read(cx).screen_view(Screen::Changes))
            .and_then(|view| view.downcast::<lycoris_app::changes::Changes>().ok())
            .map(|changes| changes.read(cx).diff_pane().clone())
    });
    let pane = changes_pane.expect("the Changes screen");
    let model = active_model(cx).unwrap();
    pane.update(cx, |pane, cx| {
        pane.show(
            &model,
            DiffFile::new(DiffSource::Unstaged, "assets/logo.png"),
            cx,
        );
    });
    redraw(cx);
    let view = media(&pane, cx).expect("an unstaged image draws as media");
    let size = std::fs::metadata(work_dir(&model, cx).join("assets/logo.png"))
        .unwrap()
        .len();
    view.read_with(cx, |view, _| {
        assert_eq!(view.sizes().1, Some(size), "the file on disk");
    });
    assert!(
        view.read_with(cx, |view, _| view.drawn_boxes())
            .iter()
            .any(|drawn| (drawn.bounds.size.width.as_f32() - 80.).abs() < 0.5),
        "the working tree's picture"
    );
}

fn work_dir(
    model: &Entity<lycoris_state::RepositoryModel>,
    cx: &mut VisualTestContext,
) -> std::path::PathBuf {
    model.read_with(cx, |model, _| {
        model.repository().unwrap().work_dir().to_owned()
    })
}

/// The speed guard: showing a file again reads and decodes nothing, switching modes decodes
/// nothing, and a picture's box never changes size between the frame that first draws it
/// (header known, pixels not decoded yet) and the frames after GPUI decoded it.
#[gpui::test]
fn showing_again_reads_nothing_and_boxes_never_jump(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with(media_repo(), cx);
    bound_reads(cx);
    let pane = history_pane(&app, cx);
    let head: Oid = app.repo().rev_parse("HEAD").trim().parse().unwrap();

    let before = cx.update(|_, cx| media_loads(cx));
    show(&pane, head, "assets/logo.png", cx);
    let first = cx.update(|_, cx| media_loads(cx));
    assert_eq!(first.decodes - before.decodes, 2, "one decode per side");

    // No layout jump: every box of a side has one size, and the first is drawn before its
    // pixels are decoded.
    let view = media(&pane, cx).unwrap();
    let drawn = view.read_with(cx, |view, _| view.drawn_boxes());
    let keys = drawn
        .iter()
        .map(|drawn| drawn.key.clone())
        .collect::<std::collections::BTreeSet<_>>();
    // The checks below run per drawn side: with nothing drawn they would pass on nothing
    // (a hollow guard). Both sides of the commit's change are drawn.
    assert_eq!(
        keys.iter()
            .filter(|key| key.ends_with(":assets/logo.png"))
            .count(),
        2,
        "both sides of the shown file drew their boxes: {keys:?}"
    );
    for key in keys {
        let side: Vec<_> = drawn.iter().filter(|drawn| drawn.key == key).collect();
        assert!(
            side.iter().all(|drawn| drawn.bounds == side[0].bounds),
            "{key}: the box moved: {side:?}"
        );
        assert!(
            !side[0].decoded && side.iter().any(|drawn| drawn.decoded),
            "{key}: drawn at its size before the pixels landed, then with them: {side:?}"
        );
        assert!(side[0].bounds.size.width.as_f32() > 0.);
    }

    // Modes redraw what is held.
    for mode in [
        CompareMode::Swipe,
        CompareMode::OnionSkin,
        CompareMode::TwoUp,
    ] {
        view.update(cx, |view, cx| view.set_mode(mode, cx));
        redraw(cx);
    }
    assert_eq!(
        cx.update(|_, cx| media_loads(cx)),
        first,
        "switching modes reads nothing"
    );

    // Another file, then this one again: cached, so nothing is read or decoded.
    show(&pane, head, "assets/photo.jpg", cx);
    let second = cx.update(|_, cx| media_loads(cx));
    show(&pane, head, "assets/logo.png", cx);
    assert_eq!(
        cx.update(|_, cx| media_loads(cx)),
        second,
        "showing a file again reads and decodes nothing"
    );
    assert!(media(&pane, cx).is_some());
}

// ---------------------------------------------------------------------------------------
// From GitHub

const BASE: &str = "c3f1a7e2d4b5968a0b1c2d3e4f5a6b7c8d9e0f1a";
const HEAD: &str = "6dcb09b5b57875f334f61aebed695e2e4193db5e";

/// The exchanges of `image_diff_rest.json`.
fn rest_exchanges() -> Vec<String> {
    let scenario: Value = serde_json::from_str(REST).unwrap();
    scenario["exchanges"]
        .as_array()
        .unwrap()
        .iter()
        .map(Value::to_string)
        .collect()
}

/// A pull request patch GitHub sent without a `patch` (a binary file).
fn rest_binary(path: &str, status: FileStatus) -> Arc<FileDiff> {
    let path = Some(bstr::BString::from(path));
    Arc::new(FileDiff {
        old_path: (status != FileStatus::Added)
            .then(|| path.clone())
            .flatten(),
        new_path: (status != FileStatus::Deleted).then_some(path).flatten(),
        status,
        old_mode: None,
        new_mode: None,
        similarity: None,
        content: Content::Binary {
            old_size: None,
            new_size: None,
        },
    })
}

fn pull_media() -> PullMedia {
    PullMedia {
        repo: RemoteRepo {
            host: "github.com".to_owned(),
            owner: "octocat".to_owned(),
            name: "Hello-World".to_owned(),
        },
        base: BASE.to_owned(),
        head: HEAD.to_owned(),
    }
}

#[gpui::test]
fn a_pull_request_without_the_clone_reads_its_binary_files_from_github(cx: &mut TestAppContext) {
    let mut exchanges = vec![viewer()];
    exchanges.extend(rest_exchanges());
    let (app, transport, cx) = open_app(
        Some(TestRepo::script("write a.txt a\ncommit first")),
        &exchanges,
        None,
        cx,
    );
    sign_in(cx);
    let pane = history_pane(&app, cx);
    let api_requests = || {
        transport
            .requests()
            .into_iter()
            .filter(|request| request.url().path().contains("/contents/"))
            .collect::<Vec<_>>()
    };

    let show_rest = |path: &str, status: FileStatus, cx: &mut VisualTestContext| {
        let diff = rest_binary(path, status);
        pane.update(cx, |pane, cx| {
            pane.show_pull_diff(diff, Some(pull_media()), cx);
        });
        redraw(cx);
    };

    show_rest("assets/logo.png", FileStatus::Modified, cx);
    let view = media(&pane, cx).expect("a pull request's image draws as media");
    view.read_with(cx, |view, _| {
        assert_eq!(view.kind(), Some(MediaKind::Image));
        assert_eq!(view.sizes(), (Some(REST_OLD_LOGO), Some(REST_NEW_LOGO)));
    });
    let drawn: std::collections::BTreeSet<(u32, u32)> = view
        .read_with(cx, |view, _| view.drawn_boxes())
        .iter()
        .map(|drawn| {
            (
                whole(drawn.bounds.size.width.as_f32()),
                whole(drawn.bounds.size.height.as_f32()),
            )
        })
        .collect();
    assert_eq!(drawn, [(4, 3), (6, 3)].into_iter().collect());

    show_rest("media/demo.mp4", FileStatus::Added, cx);
    let view = media(&pane, cx).unwrap();
    view.read_with(cx, |view, _| {
        assert_eq!(view.kind(), Some(MediaKind::Video));
        assert_eq!(
            view.sizes(),
            (None, Some(5_242_880)),
            "the size without the video"
        );
    });

    show_rest("docs/guide.pdf", FileStatus::Modified, cx);
    let view = media(&pane, cx).unwrap();
    view.read_with(cx, |view, _| {
        assert_eq!(view.sizes(), (Some(1_843_200), Some(2_516_582)));
    });

    // Shown again: nothing more is asked of GitHub.
    let asked = api_requests().len();
    show_rest("assets/logo.png", FileStatus::Modified, cx);
    assert_eq!(api_requests().len(), asked, "cached: no request");

    assert_eq!(transport.unmatched(), Vec::<String>::new());
    assert_eq!(transport.unused(), Vec::<String>::new());
    let accepts: Vec<String> = api_requests()
        .iter()
        .map(|request| {
            assert!(request.body_bytes().is_empty(), "a GET has no body");
            request
                .headers()
                .get("accept")
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
                .to_owned()
        })
        .collect();
    assert_eq!(
        accepts,
        [
            "application/vnd.github.raw+json",
            "application/vnd.github.raw+json",
            "application/vnd.github.object+json",
            "application/vnd.github.object+json",
            "application/vnd.github.object+json",
        ]
    );
}

/// The PNG sizes in `image_diff_rest.json`.
const REST_OLD_LOGO: u64 = 75;
const REST_NEW_LOGO: u64 = 75;
