//! Images anyone can put in a comment that the checks in `markdown/images.rs`,
//! `markdown/image_size.rs` and `markdown/svg.rs` must refuse, because decoding or parsing
//! them takes gigabytes or pins a background thread. Each of the first five serves one such
//! image, small enough to be harmless here, and expects the calm failed card: the checks
//! refuse it before GPUI or `usvg` sees it (without them every one is drawn as loaded). The
//! last scrolls through a long body of screenshots and expects the ones scrolled past to
//! leave memory, keeping their boxes.

use std::fmt::Write as _;
use std::sync::Arc;

use gpui::{
    Context, InteractiveElement as _, IntoElement, ParentElement as _, Pixels, Render,
    ScrollHandle, StatefulInteractiveElement as _, Styled as _, TestAppContext, VisualTestContext,
    Window, div, point, px,
};
use lycoris_app::markdown::{self, LinkContext, MarkdownView, Rendered};
use lycoris_github::ReplayTransport;
use serde_json::json;

use crate::inbox::no_repositories;
use crate::repositories::{open_app, sign_in, viewer};

/// The `Range` every image download asks with: one byte past the 10 MB cap.
const RANGE: &str = "bytes=0-10485760";

/// Where the hostile image is served from: a file in a repository, which the app fetches
/// directly (`raw.githubusercontent.com` is one of GitHub's own hosts).
const URL: &str = "https://raw.githubusercontent.com/acme/widgets/main/hostile";

const SVG: &str =
    r#"xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink""#;

struct Host(Rendered);

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        div()
            .id("column")
            .w(px(800.))
            .h(px(600.))
            .child(MarkdownView::new("document", self.0.clone()))
    }
}

/// Signs in, shows `![x](URL)` with `body` served at [`URL`], and returns the state the
/// image ends in (`loaded` or `failed`), from its debug selector.
fn state_of(body: &[u8], cx: &mut TestAppContext) -> &'static str {
    let exchange = json!({
        "request": { "method": "GET", "url": URL, "headers": { "range": RANGE } },
        "response": { "status": 200, "body_bytes": body }
    });
    let (_app, _transport, cx): (_, Arc<ReplayTransport>, &mut VisualTestContext) = open_app(
        None,
        &[viewer(), no_repositories(), exchange.to_string()],
        None,
        cx,
    );
    sign_in(cx);
    let context = LinkContext::new("github.com", "acme", "widgets");
    let task = cx.update(|_, cx| markdown::render(format!("![x]({URL})"), context, cx));
    let rendered = cx.foreground_executor().block_test(task);
    let (_host, cx) = cx.add_window_view(move |_, _| Host(rendered));
    for _ in 0..3 {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }
    for state in ["loaded", "failed", "loading"] {
        let selector: &'static str = match state {
            "loaded" => "document-image-0 loaded",
            "failed" => "document-image-0 failed",
            _ => "document-image-0 loading",
        };
        if cx.debug_bounds(selector).is_some() {
            return state;
        }
    }
    "not drawn"
}

fn base64(bytes: &[u8]) -> String {
    const TABLE: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            out.push(if i <= chunk.len() {
                char::from(TABLE[usize::try_from((n >> (18 - 6 * i)) & 63).unwrap()])
            } else {
                '='
            });
        }
    }
    out
}

/// Two levels of `fan` copies of a group holding an embedded SVG of `paths` paths, `top`
/// times, every `use` written with `link(id)`.
fn copies_of_an_embedded_svg(link: impl Fn(&str) -> String, paths: usize, fan: usize) -> String {
    let inner = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><g>{}</g></svg>"#,
        r#"<path d="M0 0h1v1z"/>"#.repeat(paths)
    );
    let mut svg = format!(
        r#"<svg {SVG} width="20" height="20"><defs><rect id="s" width="1" height="1"/><g id="l0"><image width="10" height="10" href="data:image/svg+xml;base64,{}"/></g>"#,
        base64(inner.as_bytes())
    );
    for level in 1..=2 {
        write!(svg, r#"<g id="l{level}">"#).unwrap();
        for _ in 0..fan {
            svg.push_str(&link(&format!("l{}", level - 1)));
        }
        svg.push_str("</g>");
    }
    svg.push_str("</defs>");
    for _ in 0..fan {
        svg.push_str(&link("l2"));
    }
    svg.push_str("</svg>");
    svg
}

/// `usvg` follows an unprefixed `href` over `xlink:href` whatever their order, while the
/// check read the first: a decoy `xlink:href` hid copies of an embedded SVG, which `usvg`
/// parses again for every copy (57 KB of this shape took 4 GB and aborted the process).
#[gpui::test]
fn an_svg_whose_use_hides_its_target_behind_a_decoy_href_is_refused(cx: &mut TestAppContext) {
    let svg = copies_of_an_embedded_svg(
        |id| format!(r##"<use xlink:href="#s" href="#{id}"/>"##),
        100,
        4,
    );
    assert_eq!(state_of(svg.as_bytes(), cx), "failed");
}

/// `usvg` reads `href=" #id"` as `#id`; the check did not recognise it as a link at all. It
/// now accepts only the exact form `#id`.
#[gpui::test]
fn an_svg_whose_use_link_has_spaces_is_refused(cx: &mut TestAppContext) {
    let svg = copies_of_an_embedded_svg(|id| format!(r#"<use href=" #{id}"/>"#), 100, 4);
    assert_eq!(state_of(svg.as_bytes(), cx), "failed");
}

/// A mask in the default `objectBoundingBox` units is converted again for every element
/// that uses it, and a mask's content may use another mask: copies multiply without any
/// `use` (8 KB of this shape, 30 per level and four levels, aborted at 3 GB).
#[gpui::test]
fn an_svg_whose_masks_nest_is_refused(cx: &mut TestAppContext) {
    let per = 12;
    let mut svg = format!(r#"<svg {SVG} width="20" height="20"><defs>"#);
    for level in 0..3 {
        write!(svg, r#"<mask id="m{level}">"#).unwrap();
        for _ in 0..per {
            if level == 0 {
                svg.push_str(r#"<rect width="1" height="1" fill="white"/>"#);
            } else {
                write!(
                    svg,
                    r#"<rect width="1" height="1" fill="white" mask="url(#m{})"/>"#,
                    level - 1
                )
                .unwrap();
            }
        }
        svg.push_str("</mask>");
    }
    svg.push_str("</defs>");
    for _ in 0..per {
        svg.push_str(r#"<rect width="10" height="10" mask="url(#m2)"/>"#);
    }
    svg.push_str("</svg>");
    assert_eq!(state_of(svg.as_bytes(), cx), "failed");
}

/// The style sheet's selector matching backtracks over every ancestor for each descendant
/// combinator: a rule that never matches costs C(depth, combinators) per element (seven
/// combinators over 60 groups took 39 s, ten would take days, and `usvg` cannot be stopped).
/// Style sheets now reach `usvg` only in a plain form whose cost is counted, and a selector
/// with more than two descendant combinators refuses the image (cheap sheets draw: the unit
/// tests in `svg.rs` show their rules applied).
#[gpui::test]
fn an_svg_whose_style_sheet_has_descendant_combinators_is_refused(cx: &mut TestAppContext) {
    let svg = format!(
        r#"<svg {SVG} width="20" height="20"><style>nomatch * * * *{{fill:red}}</style>{}<rect width="10" height="10"/>{}</svg>"#,
        "<g>".repeat(60),
        "</g>".repeat(60)
    );
    assert_eq!(state_of(svg.as_bytes(), cx), "failed");
}

/// A GIF's frames may be larger than its logical screen; the check read only the screen,
/// while GPUI's decoder allocates each frame at its own size with no limit (a 35-byte GIF
/// with a 1 × 1 screen and a 65535 × 65535 frame asks for 17 GB and aborts).
#[gpui::test]
fn a_gif_whose_frame_is_larger_than_its_screen_is_refused(cx: &mut TestAppContext) {
    let side: u16 = 12_000;
    let mut gif = b"GIF89a".to_vec();
    gif.extend(1u16.to_le_bytes());
    gif.extend(1u16.to_le_bytes());
    gif.extend([0x80, 0, 0, 0, 0, 0, 255, 255, 255]);
    gif.extend([0x2C, 0, 0, 0, 0]);
    gif.extend(side.to_le_bytes());
    gif.extend(side.to_le_bytes());
    gif.extend([0, 2, 2, 0x4C, 0x01, 0, 0x3B]);
    assert_eq!(state_of(&gif, cx), "failed");
}

/// A window showing a document in a column 800 wide and [`COLUMN`] tall that scrolls.
struct Scrolling {
    rendered: Rendered,
    scroll: ScrollHandle,
}

/// The height of [`Scrolling`]'s column.
const COLUMN: f32 = 600.;

impl Render for Scrolling {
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

/// A `side` × `side` PNG of one colour: tiny encoded, `side² × 4` bytes decoded.
fn png(side: u32) -> Vec<u8> {
    let mut bytes = Vec::new();
    image::RgbaImage::from_pixel(side, side, image::Rgba([200, 60, 60, 255]))
        .write_to(
            &mut std::io::Cursor::new(&mut bytes),
            image::ImageFormat::Png,
        )
        .unwrap();
    bytes
}

/// Rendering a body asked for every image in it, which counted each as
/// drawn, so a long description's screenshots stayed decoded for as long as it was open,
/// however far they were scrolled past. Now only an image painted on screen counts: five
/// screenshots of 16 MB decoded each (over the 64 MB budget), scrolled through in turn,
/// evict the first (the least recently on screen), which keeps the box its pixels gave it
/// while it waits and loads again when scrolled back to.
#[gpui::test]
fn screenshots_scrolled_past_in_one_long_body_are_evicted_and_keep_their_boxes(
    cx: &mut TestAppContext,
) {
    const LOADED: [&str; 5] = [
        "document-image-0 loaded",
        "document-image-1 loaded",
        "document-image-2 loaded",
        "document-image-3 loaded",
        "document-image-4 loaded",
    ];
    let urls: Vec<String> = (0..5)
        .map(|index| format!("https://raw.githubusercontent.com/acme/widgets/main/shot{index}.png"))
        .collect();
    let shot = png(2048);
    let download = |url: &str| {
        json!({
            "request": { "method": "GET", "url": url, "headers": { "range": RANGE } },
            "response": { "status": 200, "body_bytes": shot }
        })
        .to_string()
    };
    let mut exchanges = vec![viewer(), no_repositories()];
    exchanges.extend(urls.iter().map(|url| download(url)));
    // The first screenshot again, once scrolled back to.
    exchanges.push(download(&urls[0]));
    let (_app, transport, cx): (_, Arc<ReplayTransport>, &mut VisualTestContext) =
        open_app(None, &exchanges, None, cx);
    sign_in(cx);
    let text = urls
        .iter()
        .enumerate()
        .map(|(index, url)| {
            // The first has no size until it loads (its box comes from its pixels); the
            // others reserve theirs, so they come into view one at a time.
            if index == 0 {
                format!("![Shot {index}]({url})")
            } else {
                format!(r#"<img width="800" height="800" alt="Shot {index}" src="{url}">"#)
            }
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    let context = LinkContext::new("github.com", "acme", "widgets");
    let task = cx.update(|_, cx| markdown::render(text, context, cx));
    let rendered = cx.foreground_executor().block_test(task);
    let scroll = ScrollHandle::new();
    let handle = scroll.clone();
    let (_host, cx) = cx.add_window_view(move |_, _| Scrolling {
        rendered,
        scroll: handle,
    });
    let redraw = |cx: &mut VisualTestContext| {
        for _ in 0..2 {
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
        }
    };
    let fetched = |url: &str| {
        transport
            .requests()
            .iter()
            .filter(|request| request.url().as_str() == url)
            .count()
    };
    redraw(cx);
    let first = cx
        .debug_bounds(LOADED[0])
        .expect("the first screenshot loads");
    let first_height = first.size.height;
    assert!(
        first_height > px(400.),
        "drawn column-wide: {first_height:?}"
    );
    // Scroll each loaded screenshot just out of view, which brings the next one in.
    for index in 1..5 {
        let shown = cx
            .debug_bounds(LOADED[index - 1])
            .unwrap_or_else(|| panic!("screenshot {} is loaded", index - 1));
        let content_bottom = shown.bottom() - scroll.offset().y;
        scroll.set_offset(point(px(0.), -(content_bottom + px(1.))));
        redraw(cx);
        assert!(
            cx.debug_bounds(LOADED[index]).is_some(),
            "screenshot {index} loads once scrolled to"
        );
    }
    assert_eq!(fetched(&urls[0]), 1);
    let waiting = cx
        .debug_bounds("document-image-0 loading")
        .expect("the first screenshot, long scrolled past, was evicted");
    assert_eq!(
        waiting.size.height, first_height,
        "it keeps the box it had, so nothing below it moves"
    );
    assert!(
        cx.debug_bounds(LOADED[4]).is_some(),
        "what is on screen stays"
    );

    scroll.set_offset(point(px(0.), Pixels::ZERO));
    redraw(cx);
    assert!(
        cx.debug_bounds(LOADED[0]).is_some(),
        "scrolled back to, it loads again"
    );
    assert_eq!(fetched(&urls[0]), 2);
}
