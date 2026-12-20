//! Media in Markdown bodies, through a signed-in app and the replay transport: an uploaded
//! screenshot reserves its box and loads with one ranged `GET` (the token only for the
//! host's own attachments), a failed image is a card that opens it on GitHub, videos and
//! files are cards that open in the browser and download nothing, images below the fold wait
//! until they are scrolled to, a `<picture>` loads the source for the theme, and an
//! attachment whose stable address fails loads from the signed URL in GitHub's HTML.

use std::sync::Arc;

use gpui::{
    Bounds, Context, InteractiveElement as _, IntoElement, Modifiers, ParentElement as _, Pixels,
    Render, ScrollHandle, StatefulInteractiveElement as _, Styled as _, TestAppContext,
    VisualTestContext, Window, div, point, px, size,
};
use lycoris_app::AppState;
use lycoris_app::markdown::{self, LinkContext, MarkdownView, Rendered};
use lycoris_github::ReplayTransport;
use serde_json::json;

use crate::inbox::no_repositories;
use crate::repositories::{TOKEN, open_app, sign_in, viewer};
use crate::support::TestApp;

/// The `Range` every image download asks with: one byte past the 10 MB cap.
const RANGE: &str = "bytes=0-10485760";

/// An uploaded screenshot's stable address, and the signed URL GitHub's HTML gives it.
const UUID: &str = "19dca6e7-5cfa-46ba-852f-9652c7fd653a";

fn stable() -> String {
    format!("https://github.com/user-attachments/assets/{UUID}")
}

fn signed() -> String {
    format!(
        "https://private-user-images.githubusercontent.com/7352075/730457650-{UUID}.png?jwt=eyJ.a.b"
    )
}

/// The height of the scrolling column the document sits in.
const COLUMN: f32 = 600.;

/// A window showing `rendered` in a scrolling column 800 wide and [`COLUMN`] tall.
struct Host {
    rendered: Rendered,
    scroll: ScrollHandle,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        div().size_full().child(
            div()
                .id("column")
                .w(px(800.))
                .h(px(COLUMN))
                .overflow_y_scroll()
                .track_scroll(&self.scroll)
                .child(MarkdownView::new("document", self.rendered.clone())),
        )
    }
}

/// An app whose transport serves the sign-in, the first-run screen's list of the account's
/// repositories (every test here signs in there), then `exchanges`; not signed in yet.
fn signed_out<'a>(
    exchanges: &[serde_json::Value],
    cx: &'a mut TestAppContext,
) -> (TestApp, Arc<ReplayTransport>, &'a mut VisualTestContext) {
    let mut all = vec![viewer(), no_repositories()];
    all.extend(exchanges.iter().map(serde_json::Value::to_string));
    open_app(None, &all, None, cx)
}

/// [`signed_out`], signed in.
fn signed_in<'a>(
    exchanges: &[serde_json::Value],
    cx: &'a mut TestAppContext,
) -> (TestApp, Arc<ReplayTransport>, &'a mut VisualTestContext) {
    let (app, transport, cx) = signed_out(exchanges, cx);
    sign_in(cx);
    (app, transport, cx)
}

/// Switches the app to the `light` or dark theme, as the settings file does.
fn theme(app: &TestApp, light: bool, cx: &mut VisualTestContext) {
    let name = if light { "light" } else { "dark" };
    app.dirs
        .write_settings(&format!("version = 1\n[appearance]\ntheme = \"{name}\"\n"));
    cx.update(|_, cx| {
        AppState::global(cx)
            .settings
            .clone()
            .update(cx, lycoris_state::SettingsModel::reload);
    });
    cx.run_until_parked();
}

/// Renders `text` (with GitHub's `html` for it, when given) and shows it in a new window.
/// Returns that window and its scroll handle.
fn show<'a>(
    text: &str,
    html: Option<&str>,
    cx: &'a mut VisualTestContext,
) -> (&'a mut VisualTestContext, ScrollHandle) {
    let context = LinkContext::new("github.com", "acme", "widgets");
    let task = cx.update(|_, cx| match html {
        Some(html) => markdown::render_with_html(text, html, context, cx),
        None => markdown::render(text, context, cx),
    });
    let rendered = cx.foreground_executor().block_test(task);
    let scroll = ScrollHandle::new();
    let handle = scroll.clone();
    let (_host, cx) = cx.add_window_view(move |_, _| Host {
        rendered,
        scroll: handle,
    });
    redraw(cx);
    (cx, scroll)
}

fn redraw(cx: &mut VisualTestContext) {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

/// Where the element with `selector` was drawn, after a redraw.
fn drawn(selector: &'static str, cx: &mut VisualTestContext) -> Option<Bounds<Pixels>> {
    redraw(cx);
    cx.debug_bounds(selector)
}

/// Every image download so far, as `METHOD URL`: requests to anything but the API.
fn downloads(transport: &ReplayTransport) -> Vec<String> {
    transport
        .requests()
        .iter()
        .filter(|request| request.url().host_str() != Some("api.github.com"))
        .map(|request| format!("{} {}", request.method(), request.url()))
        .collect()
}

/// Whether the download of `url` carried the account's token.
fn authorized(transport: &ReplayTransport, url: &str) -> bool {
    transport
        .requests()
        .iter()
        .filter(|request| request.url().as_str() == url)
        .any(|request| {
            request
                .headers()
                .get("authorization")
                .is_some_and(|value| value.to_str().is_ok_and(|v| v.contains(TOKEN)))
        })
}

/// A `width` × `height` PNG.
fn png(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = Vec::new();
    image::RgbaImage::from_pixel(width, height, image::Rgba([200, 60, 60, 255]))
        .write_to(
            &mut std::io::Cursor::new(&mut bytes),
            image::ImageFormat::Png,
        )
        .unwrap();
    bytes
}

/// A ranged `GET` of `url` answered with `status` and `body`.
fn image(url: &str, status: u16, body: &[u8]) -> serde_json::Value {
    json!({
        "request": { "method": "GET", "url": url, "headers": { "range": RANGE } },
        "response": { "status": status, "body_bytes": body }
    })
}

#[gpui::test]
fn an_uploaded_screenshot_reserves_its_box_and_loads_with_one_ranged_get(cx: &mut TestAppContext) {
    // Signed out, nothing can load: the box stays reserved, at the size of the attributes.
    let (_app, transport, cx) = signed_out(&[image(&stable(), 200, &png(8, 6))], cx);
    let text = format!(
        r#"<img width="400" height="300" alt="Shot" src="{}">"#,
        stable()
    );
    let (cx, _) = show(&text, None, cx);
    let reserved = drawn("document-image-0 loading", cx).expect("the box is drawn");
    assert_eq!(
        reserved.size,
        size(px(400.), px(300.)),
        "reserved from the attributes"
    );
    assert_eq!(downloads(&transport), Vec::<String>::new());

    sign_in(cx);
    redraw(cx);
    let loaded = drawn("document-image-0 loaded", cx).expect("the image lands");
    assert_eq!(
        loaded.size,
        size(px(400.), px(300.)),
        "drawn at the size GitHub gives it, not its 8 × 6 pixels; the page did not move"
    );
    assert_eq!(
        downloads(&transport),
        [format!("GET {}", stable())],
        "one request"
    );
    assert!(
        authorized(&transport, &stable()),
        "the host's own attachment gets the token"
    );
    let unmatched: Vec<String> = transport
        .unmatched()
        .into_iter()
        .filter(|line| !line.contains("api.github.com"))
        .collect();
    assert_eq!(
        unmatched,
        Vec::<String>::new(),
        "the download matched its range"
    );
}

#[gpui::test]
fn a_failed_image_is_a_card_that_opens_it_on_github(cx: &mut TestAppContext) {
    let (_app, transport, cx) = signed_in(&[image(&stable(), 404, &[])], cx);
    let text = format!("![The chart]({})", stable());
    let (cx, _) = show(&text, None, cx);

    let card = drawn("document-image-0 failed", cx).expect("a calm card, never a blank");
    assert!(card.size.height > px(0.) && card.size.width > px(0.));
    cx.simulate_click(card.center(), Modifiers::none());
    cx.run_until_parked();
    assert_eq!(
        cx.opened_url(),
        Some(stable()),
        "the card opens the image on GitHub"
    );
    assert_eq!(
        downloads(&transport).len(),
        1,
        "a failed image is not asked for again"
    );
    redraw(cx);
    assert_eq!(downloads(&transport).len(), 1);
}

#[gpui::test]
fn videos_and_files_are_cards_that_open_in_the_browser(cx: &mut TestAppContext) {
    let (_app, transport, cx) = signed_in(&[], cx);
    let video = "https://github.com/user-attachments/assets/31cf9b71-7bbb-488f-9039-7b15ee682d56";
    let file = "https://github.com/user-attachments/files/123/report.pdf";
    let text = format!("{video}\n\n[report.pdf]({file})");
    let (cx, _) = show(&text, None, cx);

    let video_card = drawn("document-attachment-0 video", cx).expect("a video card");
    let file_card = drawn("document-attachment-1 file", cx).expect("a file card");
    cx.simulate_click(video_card.center(), Modifiers::none());
    cx.run_until_parked();
    assert_eq!(cx.opened_url().as_deref(), Some(video));
    cx.simulate_click(file_card.center(), Modifiers::none());
    cx.run_until_parked();
    assert_eq!(cx.opened_url().as_deref(), Some(file));
    assert_eq!(
        downloads(&transport),
        Vec::<String>::new(),
        "nothing is downloaded"
    );
}

#[gpui::test]
fn images_below_the_fold_are_fetched_only_once_scrolled_to(cx: &mut TestAppContext) {
    let top = "https://raw.githubusercontent.com/acme/widgets/main/top.png";
    let below = "https://raw.githubusercontent.com/acme/widgets/main/below.png";
    // The top image has its attributes' proportions, so it is drawn 2000 px tall (an image
    // is never stretched to attributes in other proportions).
    let (_app, transport, cx) = signed_in(
        &[image(top, 200, &png(1, 20)), image(below, 200, &png(4, 4))],
        cx,
    );
    let text = format!(
        "<img width=\"100\" height=\"2000\" alt=\"Top\" src=\"{top}\">\n\n\
         <img width=\"100\" height=\"100\" alt=\"Below\" src=\"{below}\">"
    );
    let (cx, scroll) = show(&text, None, cx);
    redraw(cx);
    assert_eq!(
        downloads(&transport),
        [format!("GET {top}")],
        "the image below the fold waits"
    );

    scroll.set_offset(point(px(0.), px(-(2_200. - COLUMN))));
    redraw(cx);
    redraw(cx);
    assert_eq!(
        downloads(&transport),
        [format!("GET {top}"), format!("GET {below}")],
        "scrolled into view, it loads"
    );
    assert!(drawn("document-image-1 loaded", cx).is_some());
}

/// Shows a `<picture>` with a dark and a light source in the `light` or dark theme and
/// checks that only the source for the theme is downloaded and drawn.
fn picture_in_theme(light: bool, cx: &mut TestAppContext) {
    let dark_source = "https://raw.githubusercontent.com/acme/widgets/main/dark.png";
    let light_source = "https://raw.githubusercontent.com/acme/widgets/main/light.png";
    let text = format!(
        "<picture><source media=\"(prefers-color-scheme: dark)\" srcset=\"{dark_source}\">\
         <source media=\"(prefers-color-scheme: light)\" srcset=\"{light_source}\">\
         <img alt=\"Logo\" src=\"{light_source}\"></picture>"
    );
    let wanted = if light { light_source } else { dark_source };
    let (app, transport, cx) = signed_in(&[image(wanted, 200, &png(4, 4))], cx);
    theme(&app, light, cx);
    let (cx, _) = show(&text, None, cx);
    assert!(drawn("document-image-0 loaded", cx).is_some());
    assert_eq!(downloads(&transport), [format!("GET {wanted}")]);
}

#[gpui::test]
fn a_picture_loads_its_dark_source_in_the_dark_theme(cx: &mut TestAppContext) {
    picture_in_theme(false, cx);
}

#[gpui::test]
fn a_picture_loads_its_light_source_in_the_light_theme(cx: &mut TestAppContext) {
    picture_in_theme(true, cx);
}

#[gpui::test]
fn an_attachment_whose_stable_address_fails_loads_from_its_signed_url(cx: &mut TestAppContext) {
    let (_app, transport, cx) = signed_in(
        &[
            image(&stable(), 404, &[]),
            image(&signed(), 200, &png(4, 4)),
        ],
        cx,
    );
    let text = format!(
        r#"<img width="300" height="200" alt="Before" src="{}">"#,
        stable()
    );
    let html = format!(
        r#"<p dir="auto"><a target="_blank" rel="noopener noreferrer" href="{0}"><img src="{0}" alt="Before" style="max-width: 100%;"></a></p>"#,
        signed().replace('&', "&amp;")
    );
    let (cx, _) = show(&text, Some(&html), cx);

    assert!(
        drawn("document-image-0 loaded", cx).is_some(),
        "the signed URL loads"
    );
    assert_eq!(
        downloads(&transport),
        [format!("GET {}", stable()), format!("GET {}", signed())],
        "the stable address first, then the signed one"
    );
    assert!(authorized(&transport, &stable()));
    assert!(
        !authorized(&transport, &signed()),
        "the token never goes to the signed URL's host"
    );
}

/// A "Before | After" table of two 1600 × 900 screenshots, as T3 Code pull requests hold
/// them (#41982): GitHub fits the table to the column and shrinks each screenshot to its
/// cell, side by side, instead of drawing them at full size in a table that scrolls.
#[gpui::test]
fn screenshots_side_by_side_in_a_table_fit_the_column(cx: &mut TestAppContext) {
    let before = "https://github.com/user-attachments/assets/0e8bde90-85c1-4454-87b0-4b46996b74ab";
    let after = "https://github.com/user-attachments/assets/ce5970b8-6ab9-4383-8ce1-2ed1dacf24c4";
    let (_app, _transport, cx) = signed_in(
        &[
            image(before, 200, &png(1600, 900)),
            image(after, 200, &png(1600, 900)),
        ],
        cx,
    );
    let text = format!("| Before | After |\n| --- | --- |\n| ![]({before}) | ![]({after}) |\n");
    let (cx, _) = show(&text, None, cx);
    redraw(cx);
    let left = drawn("document-image-0 loaded", cx).expect("the first screenshot lands");
    let right = drawn("document-image-1 loaded", cx).expect("the second screenshot lands");
    for shot in [left, right] {
        assert!(
            shot.size.width > px(300.) && shot.size.width < px(400.),
            "each fills about half of the 800 px column: {shot:?}"
        );
        let ratio = shot.size.width / shot.size.height;
        assert!(
            (ratio - 16. / 9.).abs() < 0.02,
            "proportions kept: {shot:?}"
        );
    }
    assert!(
        right.origin.x >= left.origin.x + left.size.width,
        "side by side"
    );
    assert!(
        right.origin.x + right.size.width <= px(800.),
        "within the column"
    );
}

/// A description whose screenshots together pass the decoded budget, all on
/// screen at once (T3 Code #49141: thirteen phone screenshots in tables, through Camo;
/// #14871: attached screenshots, `user-attachments` redirecting to S3). Each is downloaded
/// once and drawn. Images on screen are never evicted, so none is fetched again; when a
/// second fetch was refused (the replay answers each once, as a spent download budget or a
/// flaky network would), the screenshots ended as failed cards instead.
#[gpui::test]
fn screenshots_on_screen_past_the_budget_load_once_and_stay_drawn(cx: &mut TestAppContext) {
    let camo: Vec<String> = (0..3)
        .map(|index| format!("https://camo.githubusercontent.com/{index:064x}/73686f74"))
        .collect();
    let attached: Vec<String> = [
        "0e8bde90-85c1-4454-87b0-4b46996b74ab",
        "ce5970b8-6ab9-4383-8ce1-2ed1dacf24c4",
        "5e6f7a8b-1c2d-4e3f-9a0b-1c2d3e4f5a6b",
    ]
    .iter()
    .map(|uuid| format!("https://github.com/user-attachments/assets/{uuid}"))
    .collect();
    // 2048 × 2048: 16 MB each once decoded, 96 MB for the six (the budget is 64 MB).
    let shot = png(2048, 2048);
    let urls: Vec<&String> = camo.iter().chain(&attached).collect();
    let exchanges: Vec<serde_json::Value> = urls.iter().map(|url| image(url, 200, &shot)).collect();
    let (_app, transport, cx) = signed_in(&exchanges, cx);
    let cell = |url: &String| format!("![Shot]({url})");
    let row = |urls: &[&String]| {
        format!(
            "| {} |\n",
            urls.iter()
                .map(|url| cell(url))
                .collect::<Vec<_>>()
                .join(" | ")
        )
    };
    let text = format!(
        "| One | Two | Three |\n| --- | --- | --- |\n{}{}",
        row(&urls[..3]),
        row(&urls[3..])
    );
    let (cx, _) = show(&text, None, cx);
    // Downloads land between frames, as they do over a real network.
    for _ in 0..6 {
        redraw(cx);
    }
    let selectors = [
        "document-image-0 loaded",
        "document-image-1 loaded",
        "document-image-2 loaded",
        "document-image-3 loaded",
        "document-image-4 loaded",
        "document-image-5 loaded",
    ];
    for (selector, url) in selectors.iter().zip(&urls) {
        assert!(drawn(selector, cx).is_some(), "{url} is drawn");
    }
    for url in &urls {
        let fetched = downloads(&transport)
            .iter()
            .filter(|download| download.ends_with(url.as_str()))
            .count();
        assert_eq!(fetched, 1, "{url} downloaded once");
    }
    assert!(
        authorized(&transport, &attached[0]),
        "the token goes to github.com's attachments"
    );
    assert!(!authorized(&transport, &camo[0]), "never to Camo");
}
