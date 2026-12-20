//! T3 Code #49564 drawn as github.com draws it: the bodies of a real pull request whose
//! screenshots sit in tables (`tests/fixtures/markdown/t3code-49564.json`, recorded with
//! `gh api`; its `source` says how).
//!
//! - The description's table holds, in each of two cells, a linked 230 px screenshot and a
//!   linked 140 px crop side by side (`<a><img width></a> <a><img width></a>`), a `<br>` and a
//!   caption, and a 1280 px screenshot with no size alone in a cell under them. GitHub draws
//!   the thumbnails at their widths, bottoms aligned, the caption under them, the big
//!   screenshot shrunk to its cell, and shares the columns out by content (label column
//!   narrow, the screenshot's column widest).
//! - The evidence comment's table puts nine 1280 px screenshots with no size in two columns
//!   beside a column of labels: GitHub fits it to the column.
//!
//! [`t3code_49564_lays_out_as_github_does`] renders both through the headless GPU renderer
//! (golden `media-49564-1280-dark`), with each picture served by the replay transport as a
//! PNG of one colour at its real size, and checks every picture's box against GitHub's
//! layout. [`thumbnails_keep_their_width_while_they_load`] checks, without a GPU, that the
//! thumbnails' boxes are as wide as they end up before the pictures land, and that nothing
//! moves once every picture's size is known.

use std::collections::HashMap;
use std::sync::Arc;

use gpui::{
    AppContext as _, Bounds, Context, HeadlessAppContext, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, Render, StatefulInteractiveElement as _, Styled as _, Task,
    TestAppContext, VisualTestContext, Window, div, px, size,
};
use lycoris_app::AppState;
use lycoris_app::markdown::{self, LinkContext, MarkdownView, Rendered};
use lycoris_github::{Host, ReplayTransport, Secret};
use lycoris_store::{Paths, Settings, ThemeSetting};
use lycoris_theme::{ActiveTheme as _, Assets};
use serde_json::{Value, json};

use crate::inbox::no_repositories;
use crate::repositories::{TOKEN, open_app, sign_in, viewer};
use crate::screens::{assert_golden, can_render, save};
use crate::support::test_services;

/// The fixture: the description and the evidence comment, Markdown and GitHub's HTML.
const FIXTURE: &str = include_str!("../fixtures/markdown/t3code-49564.json");

/// The width of the conversation's reading column.
const COLUMN: f32 = 760.;

/// The window of the golden: both bodies whole, so every picture is fetched.
const WINDOW: (f32, f32) = (1280., 3400.);

/// The gap between the two bodies.
const BETWEEN: f32 = 48.;

/// The bodies, in order: (Markdown, GitHub's HTML).
fn bodies() -> Vec<(String, String)> {
    let fixture: Value = serde_json::from_str(FIXTURE).unwrap();
    assert!(
        fixture["source"]
            .as_str()
            .is_some_and(|s| s.contains("gh api")),
        "the fixture says where it came from"
    );
    fixture["bodies"]
        .as_array()
        .unwrap()
        .iter()
        .map(|body| {
            (
                body["body"].as_str().unwrap().to_owned(),
                body["bodyHTML"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

/// One picture of the bodies: where the app fetches it (the Camo address in GitHub's HTML)
/// and the address written in the Markdown.
#[derive(Clone, Debug)]
struct Picture {
    camo: String,
    canonical: String,
}

impl Picture {
    /// The picture's real size (read from the files on 2026-12-05): the crops of the
    /// picker are 714 × 240, every other screenshot 1280 × 800.
    fn real_size(&self) -> (u32, u32) {
        if self.canonical.ends_with("-crop.png") {
            (714, 240)
        } else {
            (1280, 800)
        }
    }
}

/// Every distinct picture of `html`, in order: the `src` and `data-canonical-src` of each
/// `<img>`.
fn pictures(html: &str) -> Vec<Picture> {
    let attribute = |tag: &str, name: &str| {
        let start = tag.find(&format!(" {name}=\""))? + name.len() + 3;
        let end = tag[start..].find('"')? + start;
        Some(tag[start..end].replace("&amp;", "&"))
    };
    let mut found: Vec<Picture> = Vec::new();
    for tag in html.split("<img").skip(1) {
        let tag = &tag[..tag.find('>').unwrap_or(tag.len())];
        let (Some(camo), Some(canonical)) =
            (attribute(tag, "src"), attribute(tag, "data-canonical-src"))
        else {
            continue;
        };
        if !found.iter().any(|picture| picture.camo == camo) {
            found.push(Picture { camo, canonical });
        }
    }
    found
}

/// The colour picture `index` is drawn in: distinct, saturated, unlike any theme colour.
fn colour(index: usize) -> [u8; 3] {
    let step = u8::try_from(index).unwrap();
    [200 - step * 9, 40 + step * 11, 90 + step * 7]
}

/// A `width` × `height` PNG of one colour.
fn png(width: u32, height: u32, [r, g, b]: [u8; 3]) -> Vec<u8> {
    let mut bytes = Vec::new();
    image::RgbaImage::from_pixel(width, height, image::Rgba([r, g, b, 255]))
        .write_to(
            &mut std::io::Cursor::new(&mut bytes),
            image::ImageFormat::Png,
        )
        .unwrap();
    bytes
}

/// The image downloads of `pictures`, each one ranged `GET` of its Camo address answered
/// with its PNG.
fn downloads(pictures: &[Picture]) -> Vec<String> {
    pictures
        .iter()
        .enumerate()
        .map(|(index, picture)| {
            let (width, height) = picture.real_size();
            json!({
                "request": { "method": "GET", "url": picture.camo,
                             "headers": { "range": "bytes=0-10485760" } },
                "response": { "status": 200, "body_bytes": png(width, height, colour(index)) }
            })
            .to_string()
        })
        .collect()
}

/// The bodies one under the other in the reading column, on the panel colour.
struct Page {
    rendered: Vec<Rendered>,
    _render: Task<()>,
}

impl Render for Page {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let colors = cx.theme().colors;
        div()
            .id("page")
            .size_full()
            .overflow_y_scroll()
            .bg(colors.bg_panel)
            .flex()
            .justify_center()
            .child(
                div()
                    .w(px(COLUMN))
                    .py(px(32.))
                    .flex()
                    .flex_col()
                    .gap(px(BETWEEN))
                    .children(self.rendered.iter().enumerate().map(|(index, rendered)| {
                        MarkdownView::new(("body", index), rendered.clone())
                    })),
            )
    }
}

/// Renders the bodies in the dark theme with every picture served, and returns the capture.
fn render(pictures: &[Picture]) -> image::RgbaImage {
    let text_system = Arc::new(gpui_wgpu::CosmicTextSystem::new_without_system_fonts(
        lycoris_assets::UI_FONT_FAMILY,
    ));
    let mut cx = HeadlessAppContext::with_platform(text_system, Arc::new(Assets), || {
        gpui_platform::current_headless_renderer()
    });
    let root = tempfile::tempdir().unwrap();
    let paths = Paths::under(root.path());
    let mut settings = Settings::default();
    settings.appearance.theme = ThemeSetting::Dark;
    lycoris_store::save_settings(&paths, &settings).unwrap();
    let mut exchanges = vec![
        viewer(),
        crate::pull_requests::get(
            "https://api.github.com/notifications?all=true&is_done=false&per_page=50",
            json!([]),
        ),
    ];
    exchanges.extend(downloads(pictures));
    let (tasks, signing_in) = cx.update(|cx| {
        cx.set_reduce_motion(true);
        let mut services = test_services(Some(paths), None, cx);
        services.transport = Arc::new(
            ReplayTransport::from_json(&format!(r#"{{ "exchanges": [{}] }}"#, exchanges.join(",")))
                .unwrap(),
        );
        lycoris_app::init(services, cx);
        let session = AppState::global(cx).session.clone();
        let signing_in = session.update(cx, |session, cx| {
            session.sign_in_with_token(
                Host::new("github.com").unwrap(),
                Secret::new(TOKEN.to_owned()),
                cx,
            )
        });
        let context = LinkContext::new("github.com", "pingdotgg", "t3code");
        let tasks: Vec<Task<Rendered>> = bodies()
            .into_iter()
            .map(|(body, html)| markdown::render_with_html(body, html, context.clone(), cx))
            .collect();
        (tasks, signing_in)
    });
    cx.allow_parking();
    cx.run_until_parked();
    drop(signing_in);
    let window = cx
        .open_window(size(px(WINDOW.0), px(WINDOW.1)), |_, cx| {
            cx.new(|cx| Page {
                rendered: Vec::new(),
                _render: cx.spawn(async move |page, cx| {
                    let mut rendered = Vec::new();
                    for task in tasks {
                        rendered.push(task.await);
                    }
                    page.update(cx, |page: &mut Page, cx| {
                        page.rendered = rendered;
                        cx.notify();
                    })
                    .ok();
                }),
            })
        })
        .unwrap();
    cx.simulate_window_scale_factor_change(window.into(), 1.0);
    for _ in 0..6 {
        cx.run_until_parked();
        cx.update_window(window.into(), |_, window, _| window.refresh())
            .unwrap();
    }
    cx.run_until_parked();
    cx.capture_screenshot(window.into())
        .expect("headless render")
}

/// Where a picture was drawn: the box around its pixels and how many there are.
#[derive(Clone, Copy, Debug)]
struct Drawn {
    left: u32,
    top: u32,
    right: u32,
    bottom: u32,
    pixels: u32,
}

impl Drawn {
    fn width(self) -> u32 {
        self.right - self.left + 1
    }

    fn height(self) -> u32 {
        self.bottom - self.top + 1
    }
}

/// Where each colour of `wanted` was drawn in `image` (exact colours: the pictures are
/// solid and drawn at whole pixels, their rounded corners aside).
fn drawn(image: &image::RgbaImage, wanted: &[[u8; 3]]) -> HashMap<[u8; 3], Drawn> {
    let mut found: HashMap<[u8; 3], Drawn> = HashMap::new();
    for (x, y, pixel) in image.enumerate_pixels() {
        let rgb = [pixel[0], pixel[1], pixel[2]];
        if !wanted.contains(&rgb) {
            continue;
        }
        found
            .entry(rgb)
            .and_modify(|box_| {
                box_.left = box_.left.min(x);
                box_.right = box_.right.max(x);
                box_.top = box_.top.min(y);
                box_.bottom = box_.bottom.max(y);
                box_.pixels += 1;
            })
            .or_insert(Drawn {
                left: x,
                top: y,
                right: x,
                bottom: y,
                pixels: 1,
            });
    }
    found
}

/// Asserts that `got` is within `slack` of `want`.
#[track_caller]
fn about(what: &str, got: u32, want: f32, slack: f32) {
    assert!(
        (f64::from(got) - f64::from(want)).abs() <= f64::from(slack),
        "{what}: {got}, GitHub draws about {want}"
    );
}

#[test]
#[expect(
    clippy::cast_precision_loss,
    reason = "pixel coordinates far below 2^23"
)]
fn t3code_49564_lays_out_as_github_does() {
    if !can_render() {
        return;
    }
    let bodies = bodies();
    let description = pictures(&bodies[0].1);
    let evidence = pictures(&bodies[1].1);
    assert_eq!(
        (description.len(), evidence.len()),
        (5, 9),
        "the description holds 4 thumbnails and a screenshot, the evidence 9 screenshots"
    );
    let all: Vec<Picture> = description.iter().chain(&evidence).cloned().collect();
    let image = render(&all);
    let name = "media-49564-1280-dark";
    save(name, &image);
    let colours: Vec<[u8; 3]> = (0..all.len()).map(colour).collect();
    let boxes = drawn(&image, &colours);
    let at = |index: usize| {
        *boxes
            .get(&colour(index))
            .unwrap_or_else(|| panic!("{name}: {} is not drawn", all[index].canonical))
    };
    let column_left = (WINDOW.0 - COLUMN) / 2.;
    let column_right = column_left + COLUMN;

    // The description: before (0), before crop (1), after (2), after crop (3), failure (4).
    let (before, before_crop, after, after_crop, failure) = (at(0), at(1), at(2), at(3), at(4));
    // The "Before" cell is wider than its 230 px thumbnail; the "After" cell, about 220 px
    // inside (243 on GitHub's wider column), narrows its thumbnail, proportions kept.
    about("before thumbnail width", before.width(), 230., 2.);
    about("before thumbnail height", before.height(), 143.75, 2.);
    assert!(
        after.width() > 180 && after.width() <= 230,
        "{name}: the after thumbnail fits its cell: {after:?}"
    );
    about(
        "after thumbnail height",
        after.height(),
        after.width() as f32 * 800. / 1280.,
        2.,
    );
    for (what, crop) in [("before crop", before_crop), ("after crop", after_crop)] {
        about(&format!("{what} width"), crop.width(), 140., 2.);
        about(&format!("{what} height"), crop.height(), 47.25, 2.);
    }
    // GitHub's "Before" column is wide enough for both side by side, bottoms on one line;
    // the narrower "After" column wraps its crop under its thumbnail.
    assert!(
        before_crop.left > before.right && before_crop.left - before.right < 12,
        "{name}: the before crop stands beside its thumbnail: {before:?} {before_crop:?}"
    );
    about(
        "the before crop's bottom on the thumbnail's line",
        before_crop.bottom,
        before.bottom as f32,
        2.,
    );
    assert!(
        after_crop.top > after.bottom,
        "{name}: the after crop wraps under its thumbnail: {after:?} {after_crop:?}"
    );
    assert!(
        after.left > before_crop.right,
        "{name}: the after column is right of the before column"
    );
    // The screenshot with no size shrinks to its cell, the "Before" column: wider than
    // both thumbnails, narrower than the column, proportions kept.
    assert!(
        failure.width() > 360 && (failure.width() as f32) < COLUMN / 1.5,
        "{name}: the failure screenshot fills its cell: {failure:?}"
    );
    about(
        "the failure screenshot's height",
        failure.height(),
        failure.width() as f32 * 800. / 1280.,
        3.,
    );
    about(
        "the failure screenshot starts where the before thumbnail does",
        failure.left,
        before.left as f32,
        2.,
    );

    // The evidence: a label column, then before and after screenshots, each shrunk to its
    // cell, the table inside the column. The "Before" column is the wider (its result
    // lines are long), and each cell is centred in its row, as on GitHub.
    let shots: Vec<Drawn> = (5..all.len()).map(at).collect();
    for shot in &shots {
        assert!(
            (shot.left as f32) >= column_left && (shot.right as f32) <= column_right,
            "{name}: an evidence screenshot stays inside the column: {shot:?}"
        );
        assert!(
            shot.width() > 220 && shot.width() < 400,
            "{name}: an evidence screenshot shares the column with its pair: {shot:?}"
        );
        about(
            "an evidence screenshot's height",
            shot.height(),
            shot.width() as f32 * 800. / 1280.,
            3.,
        );
    }
    for pair in shots.chunks(2) {
        if let [before, after] = pair {
            assert!(
                after.left > before.right,
                "{name}: before | after side by side"
            );
            assert!(
                before.width() >= after.width(),
                "{name}: the before column is the wider: {before:?} {after:?}"
            );
            about(
                "a row's screenshots centred on one line",
                before.top + before.bottom,
                (after.top + after.bottom) as f32,
                2.,
            );
        }
    }
    assert_golden(name, &image);
}

/// A window showing the description in a column [`COLUMN`] wide and tall enough for it.
struct Column {
    rendered: Rendered,
}

impl Render for Column {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        div().size_full().child(
            div()
                .id("column")
                .w(px(COLUMN))
                .h(px(WINDOW.1))
                .overflow_y_scroll()
                .child(MarkdownView::new("document", self.rendered.clone())),
        )
    }
}

/// Where the element with `selector` was drawn on the last frame.
fn bounds(selector: &'static str, cx: &mut VisualTestContext) -> Bounds<Pixels> {
    cx.debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} is drawn"))
}

/// The description's thumbnails have only a `width` (`<img width="230">`), so while they
/// load their boxes are already that wide: when the pictures land only their heights grow,
/// and the rows of thumbnails keep their widths. (The screenshot with no size changes how
/// the columns are shared out when it lands, as in a browser; its size is not in the
/// HTML.) Once every picture's size is known, from the header read off the UI thread
/// before any pixel is decoded, nothing moves on later frames.
#[gpui::test]
fn thumbnails_keep_their_width_while_they_load(cx: &mut TestAppContext) {
    let (body, html) = bodies().swap_remove(0);
    let pictures = pictures(&html);
    let mut exchanges = vec![viewer(), no_repositories()];
    exchanges.extend(downloads(&pictures));
    let (_app, transport, cx) = open_app(None, &exchanges, None, cx);
    // Signed out, nothing loads yet: every picture keeps its loading box.
    let context = LinkContext::new("github.com", "pingdotgg", "t3code");
    let task = cx.update(|_, cx| markdown::render_with_html(body, html, context, cx));
    let rendered = cx.foreground_executor().block_test(task);
    let (_host, cx) = cx.add_window_view(move |_, _| Column { rendered });
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let thumbnails = [
        "document-image-0",
        "document-image-1",
        "document-image-2",
        "document-image-3",
    ];
    let loading: Vec<Bounds<Pixels>> = [
        "document-image-0 loading",
        "document-image-1 loading",
        "document-image-2 loading",
        "document-image-3 loading",
    ]
    .into_iter()
    .map(|selector| bounds(selector, cx))
    .collect();
    for (selector, (shown, width)) in thumbnails
        .iter()
        .zip(loading.iter().zip([230., 140., 230., 140.]))
    {
        assert_eq!(
            shown.size.width,
            px(width),
            "{selector}: the loading box is as wide as its `width`"
        );
    }

    sign_in(cx);
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let loaded: Vec<Bounds<Pixels>> = [
        "document-image-0 loaded",
        "document-image-1 loaded",
        "document-image-2 loaded",
        "document-image-3 loaded",
    ]
    .into_iter()
    .map(|selector| bounds(selector, cx))
    .collect();
    for ((selector, before), after) in thumbnails.iter().zip(&loading).zip(&loaded) {
        assert_eq!(
            before.size.width, after.size.width,
            "{selector}: the same width before and after it lands"
        );
    }
    let all_loaded = |cx: &mut VisualTestContext| -> Vec<Bounds<Pixels>> {
        [
            "document-image-0 loaded",
            "document-image-1 loaded",
            "document-image-2 loaded",
            "document-image-3 loaded",
            "document-image-4 loaded",
        ]
        .into_iter()
        .map(|selector| bounds(selector, cx))
        .collect()
    };
    let settled = all_loaded(cx);
    for _ in 0..3 {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        assert_eq!(
            all_loaded(cx),
            settled,
            "nothing moves once the sizes are known"
        );
    }
    assert!(
        transport
            .requests()
            .iter()
            .filter(|request| request.url().host_str() == Some("camo.githubusercontent.com"))
            .count()
            >= 4,
        "the thumbnails were fetched"
    );
}
