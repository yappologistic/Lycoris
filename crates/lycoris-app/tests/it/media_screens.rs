//! Media in a Markdown body, rendered through the headless GPU renderer: a pasted screenshot
//! wider than the column, an image drawn at the size its attributes give, an animated GIF, a
//! video card, a file card and an image that failed to load, as one body would hold them.
//!
//! - Goldens at 1280 (dark) and 1920 (light) wide, tall enough to show the whole body
//!   (`media-<size>-<theme>`), with pixel checks
//!   that the screenshot fills the column (narrowed, proportions kept) and the sized image
//!   draws at its attributes.
//! - An ignored survey at every window size in both themes (`survey-media-<size>-<theme>`):
//!   `cargo nextest run -p lycoris-app --run-ignored only -E 'test(/media_screens::survey/)'`.
//!
//! Images come from the replay transport after a real sign-in, as solid-colour PNGs, so every
//! state is drawn by the same code the app runs. Reduced motion is on, so the GIF shows its
//! first frame and the capture is the same every run.

use std::sync::Arc;

use gpui::{
    AppContext as _, Context, HeadlessAppContext, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, Rgba, StatefulInteractiveElement as _, Styled as _, Task, Window,
    div, px, size,
};
use lycoris_app::AppState;
use lycoris_app::markdown::{self, LinkContext, MarkdownView, Rendered};
use lycoris_github::{Host, Secret};
use lycoris_store::{Paths, Settings, ThemeSetting};
use lycoris_theme::{ActiveTheme as _, Assets, Colors};
use serde_json::json;

use crate::repositories::{TOKEN, viewer};
use crate::screens::{assert_golden, can_render, count_matching, save};
use crate::support::test_services;

const SCREENSHOT: &str =
    "https://github.com/user-attachments/assets/19dca6e7-5cfa-46ba-852f-9652c7fd653a";
const DIAGRAM: &str = "https://raw.githubusercontent.com/acme/widgets/main/docs/diagram.png";
const SPINNER: &str = "https://raw.githubusercontent.com/acme/widgets/main/docs/spinner.gif";
const MISSING: &str = "https://raw.githubusercontent.com/acme/widgets/main/docs/graph.png";
const VIDEO: &str =
    "https://github.com/user-attachments/assets/31cf9b71-7bbb-488f-9039-7b15ee682d56";
const FILE: &str = "https://github.com/user-attachments/files/123/report.pdf";

/// The height of the golden windows: the whole body, so every state is on screen (an image
/// below the fold is not fetched).
const TALL: u16 = 1300;

/// The width of the reading column the body sits in.
const COLUMN: u16 = 760;

/// The body: every kind of media a pull request body holds.
fn body() -> String {
    format!(
        "### Before and after\n\n\
         The new export dialog, pasted from the clipboard:\n\n\
         <img width=\"1600\" height=\"900\" alt=\"Export dialog\" src=\"{SCREENSHOT}\">\n\n\
         The pipeline, drawn at the size its attributes ask for:\n\n\
         <img width=\"240\" height=\"120\" alt=\"Pipeline diagram\" src=\"{DIAGRAM}\">\n\n\
         Progress while it exports:\n\n\
         <img width=\"48\" height=\"48\" alt=\"Spinner\" src=\"{SPINNER}\">\n\n\
         A recording of the whole flow:\n\n\
         {VIDEO}\n\n\
         The measurements:\n\n\
         [report.pdf]({FILE})\n\n\
         And the build graph, which no longer loads:\n\n\
         ![Build graph]({MISSING})\n"
    )
}

/// The screenshot's colour: a deep blue, unlike any theme colour.
const SCREENSHOT_RGB: [u8; 3] = [40, 90, 200];

/// The diagram's colour: a warm orange.
const DIAGRAM_RGB: [u8; 3] = [230, 140, 40];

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

/// A 16 × 16 GIF of two frames (green, then white), 100 ms each, looping.
fn gif() -> Vec<u8> {
    let mut bytes = b"GIF89a\x10\x00\x10\x00\x80\x00\x00\x30\xa0\x50\xff\xff\xff".to_vec();
    bytes.extend_from_slice(b"\x21\xff\x0bNETSCAPE2.0\x03\x01\x00\x00\x00");
    for index in [0, 1] {
        bytes.extend_from_slice(b"\x21\xf9\x04\x00\x0a\x00\x00\x00");
        bytes.extend_from_slice(b"\x2c\x00\x00\x00\x00\x10\x00\x10\x00\x00");
        bytes.push(0x02);
        let data = solid_lzw(index, 16 * 16);
        for block in data.chunks(255) {
            bytes.push(u8::try_from(block.len()).unwrap());
            bytes.extend_from_slice(block);
        }
        bytes.push(0x00);
    }
    bytes.push(0x3b);
    bytes
}

/// The LZW data of `pixels` pixels of colour `index`, at a minimum code size of 2: a clear
/// code before every two pixels keeps every code three bits wide.
fn solid_lzw(index: u16, pixels: usize) -> Vec<u8> {
    const CLEAR: u16 = 4;
    const END: u16 = 5;
    let mut codes = Vec::new();
    for _ in 0..pixels / 2 {
        codes.extend([CLEAR, index, index]);
    }
    codes.push(END);
    let mut bytes = vec![0_u8; (codes.len() * 3).div_ceil(8)];
    for (n, code) in codes.iter().enumerate() {
        for bit in 0..3 {
            if code >> bit & 1 == 1 {
                let at = n * 3 + bit;
                bytes[at / 8] |= 1 << (at % 8);
            }
        }
    }
    bytes
}

/// The image downloads, each one ranged `GET`.
fn exchanges() -> Vec<String> {
    let image = |url: &str, status: u16, body: Vec<u8>| {
        json!({
            "request": { "method": "GET", "url": url,
                         "headers": { "range": "bytes=0-10485760" } },
            "response": { "status": status, "body_bytes": body }
        })
        .to_string()
    };
    vec![
        viewer(),
        image(SCREENSHOT, 200, png(1600, 900, SCREENSHOT_RGB)),
        image(DIAGRAM, 200, png(480, 240, DIAGRAM_RGB)),
        image(SPINNER, 200, gif()),
        image(MISSING, 404, Vec::new()),
    ]
}

/// The page around the document: the panel colour and the reading column, scrolling.
struct Page {
    rendered: Rendered,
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
                    .w(px(f32::from(COLUMN)))
                    .py(px(32.))
                    .child(MarkdownView::new("body", self.rendered.clone())),
            )
    }
}

/// Renders the body `width` × `height` in `theme`, signed in so its images load.
fn render(theme: ThemeSetting, (width, height): (u16, u16)) -> (image::RgbaImage, Colors) {
    let text_system = Arc::new(gpui_wgpu::CosmicTextSystem::new_without_system_fonts(
        lycoris_assets::UI_FONT_FAMILY,
    ));
    let mut cx = HeadlessAppContext::with_platform(text_system, Arc::new(Assets), || {
        gpui_platform::current_headless_renderer()
    });
    let root = tempfile::tempdir().unwrap();
    let paths = Paths::under(root.path());
    let mut settings = Settings::default();
    settings.appearance.theme = theme;
    lycoris_store::save_settings(&paths, &settings).unwrap();
    let mut all = vec![crate::pull_requests::get(
        "https://api.github.com/notifications?all=true&is_done=false&per_page=50",
        json!([]),
    )];
    all.extend(exchanges());
    let exchanges = all;
    let (task, signing_in) = cx.update(|cx| {
        cx.set_reduce_motion(true);
        let mut services = test_services(Some(paths), None, cx);
        services.transport = Arc::new(
            lycoris_github::ReplayTransport::from_json(&format!(
                r#"{{ "exchanges": [{}] }}"#,
                exchanges.join(",")
            ))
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
        let task = markdown::render(
            body(),
            LinkContext::new("github.com", "acme", "widgets"),
            cx,
        );
        (task, signing_in)
    });
    cx.allow_parking();
    cx.run_until_parked();
    drop(signing_in);
    let window = cx
        .open_window(
            size(px(f32::from(width)), px(f32::from(height))),
            |_, cx| {
                cx.new(|cx| Page {
                    rendered: Rendered::default(),
                    _render: cx.spawn(async move |page, cx| {
                        let rendered = task.await;
                        page.update(cx, |page: &mut Page, cx| {
                            page.rendered = rendered;
                            cx.notify();
                        })
                        .ok();
                    }),
                })
            },
        )
        .unwrap();
    cx.simulate_window_scale_factor_change(window.into(), 1.0);
    // The first frames lay the body out and start the downloads of the images on screen;
    // the downloads, their decoding and the icons finish in the background.
    for _ in 0..4 {
        cx.run_until_parked();
        cx.update_window(window.into(), |_, window, _| window.refresh())
            .unwrap();
    }
    cx.run_until_parked();
    let image = cx
        .capture_screenshot(window.into())
        .expect("headless render");
    let colors = cx.update(|cx| cx.theme().colors);
    (image, colors)
}

fn rgb([r, g, b]: [u8; 3]) -> Hsla {
    Rgba {
        r: f32::from(r) / 255.,
        g: f32::from(g) / 255.,
        b: f32::from(b) / 255.,
        a: 1.,
    }
    .into()
}

/// Checks that the screenshot fills the column at its own proportions (760 × 427.5 of its
/// 1600 × 900) and that the diagram draws at its attributes (240 × 120, not its 480 × 240
/// pixels).
fn assert_sizes(name: &str, image: &image::RgbaImage) {
    let width = u16::try_from(image.width()).unwrap();
    let height = u16::try_from(image.height()).unwrap();
    let screenshot = count_matching(image, 0..width, 0..height, rgb(SCREENSHOT_RGB));
    let wanted = 760. * 427.5;
    assert!(
        (f64::from(u32::try_from(screenshot).unwrap()) - wanted).abs() < wanted * 0.03,
        "{name}: the screenshot covers {screenshot} pixels, about {wanted} expected"
    );
    let diagram = count_matching(image, 0..width, 0..height, rgb(DIAGRAM_RGB));
    let wanted = 240. * 120.;
    assert!(
        (f64::from(u32::try_from(diagram).unwrap()) - wanted).abs() < wanted * 0.05,
        "{name}: the diagram covers {diagram} pixels, about {wanted} expected"
    );
}

#[test]
fn mixed_media_at_two_widths() {
    if !can_render() {
        return;
    }
    for (name, window, theme) in [
        ("media-1280-dark", (1280, TALL), ThemeSetting::Dark),
        ("media-1920-light", (1920, TALL), ThemeSetting::Light),
    ] {
        let (image, _) = render(theme, window);
        save(name, &image);
        assert_sizes(name, &image);
        assert_golden(name, &image);
    }
}

#[test]
#[ignore = "survey"]
fn survey_mixed_media() {
    if !can_render() {
        return;
    }
    for (size_name, window) in [
        ("min", (800, 500)),
        ("1280", (1280, 800)),
        ("1920", (1920, 1080)),
        ("2560", (2560, 1440)),
    ] {
        for (theme_name, theme) in [("dark", ThemeSetting::Dark), ("light", ThemeSetting::Light)] {
            let (image, _) = render(theme, window);
            save(&format!("survey-media-{size_name}-{theme_name}"), &image);
        }
    }
}
