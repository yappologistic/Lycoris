//! Property tests that generalise the media hardening bugs fixed so far:
//! hostile SVGs built from every trick the reviews
//! found, and raster headers that lie about their size.
//!
//! One app is opened per test and signed in; its transport serves each generated image at a
//! fresh URL, and a Markdown body showing that image is drawn in a test window. The image ends
//! `loaded` or `failed` (its debug selector). For SVGs, `usvg` itself is the oracle: whatever the
//! app drew must expand to a tree within the node budget, however its links, masks, clip paths,
//! namespaces and ids were written.
//!
//! Case counts are small so the suite stays fast; `PROPTEST_CASES=<n>` raises them for a long
//! fuzz run. Failures are not persisted to files.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::Arc;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use gpui::http_client::http::{HeaderMap, StatusCode};
use gpui::{
    Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _, Render, Styled as _,
    TestAppContext, VisualTestContext, Window, div, px,
};
use lycoris_app::Shell;
use lycoris_app::markdown::{self, LinkContext, MarkdownView, Rendered};
use lycoris_github::{ReplayTransport, Request, Response, Transport, TransportError};
use parking_lot::Mutex;
use proptest::prelude::*;
use proptest::test_runner::{Config, TestError, TestRunner};

use crate::repositories::{quiet_inbox, sign_in, viewer};
use crate::support::{Dirs, test_services};

/// `default` cases, or `PROPTEST_CASES` when set; no failure files.
#[expect(
    clippy::disallowed_methods,
    reason = "`PROPTEST_CASES` is proptest's own knob for a longer run, read by its tests"
)]
fn config(default: u32) -> Config {
    let cases = std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default);
    Config {
        cases,
        failure_persistence: None,
        max_shrink_iters: 256,
        ..Config::default()
    }
}

/// Where generated images are served: a file in a repository, which the app fetches directly.
const PREFIX: &str = "https://raw.githubusercontent.com/acme/widgets/main/case-";

/// Serves images put in its map, and everything else (signing in) from a replay.
struct Served {
    images: Mutex<HashMap<String, Vec<u8>>>,
    replay: ReplayTransport,
}

impl Transport for Served {
    fn send(&self, request: Request) -> BoxFuture<'static, Result<Response, TransportError>> {
        let url = request.url().as_str().to_owned();
        if let Some(body) = self.images.lock().get(&url).cloned() {
            let response = Response {
                status: StatusCode::OK,
                headers: HeaderMap::new(),
                body: body.into(),
            };
            return async move { Ok(response) }.boxed();
        }
        self.replay.send(request)
    }
}

struct Host(Option<Rendered>);

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        let column = div().id("column").w(px(800.)).h(px(600.));
        match &self.0 {
            Some(rendered) => column.child(MarkdownView::new("document", rendered.clone())),
            None => column,
        }
    }
}

/// A signed-in app with a window to draw bodies in.
struct Harness<'a> {
    cx: &'a mut VisualTestContext,
    host: Entity<Host>,
    served: Arc<Served>,
    next: usize,
    _dirs: Dirs,
}

impl<'a> Harness<'a> {
    fn open(cx: &'a mut TestAppContext) -> Harness<'a> {
        let dirs = Dirs::new();
        let replay = ReplayTransport::from_json(&format!(
            r#"{{ "exchanges": [{}, {}] }}"#,
            viewer(),
            quiet_inbox()
        ))
        .unwrap();
        let served = Arc::new(Served {
            images: Mutex::new(HashMap::new()),
            replay,
        });
        let home = dirs.home();
        let paths = dirs.paths.clone();
        let transport = served.clone();
        cx.update(|cx| {
            let mut services = test_services(Some(paths), Some(&home), cx);
            services.transport = transport;
            lycoris_app::init(services, cx);
        });
        let (_shell, cx) = cx.add_window_view(Shell::new);
        cx.run_until_parked();
        sign_in(cx);
        let (host, cx) = cx.add_window_view(|_, _| Host(None));
        Harness {
            cx,
            host,
            served,
            next: 0,
            _dirs: dirs,
        }
    }

    /// Shows `![x](url)` with `bytes` served at a fresh URL and returns where the image ended:
    /// `loaded`, `failed`, `loading` or `not drawn`.
    fn state_of(&mut self, bytes: &[u8]) -> &'static str {
        self.next += 1;
        let url = format!("{PREFIX}{}", self.next);
        self.served
            .images
            .lock()
            .insert(url.clone(), bytes.to_vec());
        let context = LinkContext::new("github.com", "acme", "widgets");
        let task = self
            .cx
            .update(|_, cx| markdown::render(format!("![x]({url})"), context, cx));
        let rendered = self.cx.foreground_executor().block_test(task);
        self.host.update(self.cx, |host, cx| {
            host.0 = Some(rendered);
            cx.notify();
        });
        for _ in 0..3 {
            self.cx.update(|window, _| window.refresh());
            self.cx.run_until_parked();
        }
        self.served.images.lock().remove(&url);
        for (state, selector) in [
            ("loaded", "document-image-0 loaded"),
            ("failed", "document-image-0 failed"),
            ("loading", "document-image-0 loading"),
        ] {
            if self.cx.debug_bounds(selector).is_some() {
                return state;
            }
        }
        "not drawn"
    }
}

/// Runs `test` over `strategy` with proptest's runner (so failures shrink) inside one app.
fn run_in_app<S: Strategy>(
    cx: &mut TestAppContext,
    cases: u32,
    strategy: S,
    test: impl Fn(&mut Harness<'_>, &S::Value) -> Result<(), TestCaseError>,
) where
    S::Value: std::fmt::Debug,
{
    let harness = RefCell::new(Harness::open(cx));
    let mut runner = TestRunner::new(config(cases));
    let result = runner.run(&strategy, |value| test(&mut harness.borrow_mut(), &value));
    match result {
        Ok(()) => {}
        Err(TestError::Fail(reason, value)) => {
            panic!("{reason}\nminimal failing input: {value:#?}")
        }
        Err(TestError::Abort(reason)) => panic!("aborted: {reason}"),
    }
}

// ---------------------------------------------------------------------------------------------
// SVG
// ---------------------------------------------------------------------------------------------

const SVG_NS: &str = "http://www.w3.org/2000/svg";
const XLINK_NS: &str = "http://www.w3.org/1999/xlink";

/// The budget the module docs promise (`svg.rs` `MAX_NODES`), with room for the few groups
/// `usvg` adds on its own: anything accepted must expand to fewer tree nodes than this.
const NODE_LIMIT: usize = 2 * 10_000 + 64;

/// How one level of the document refers to the level below it.
#[derive(Debug, Clone, Copy)]
enum Link {
    /// `<g id=lN>` holding `<use>` copies of level N-1.
    Use,
    /// `<mask id=lN>` whose shapes each use mask N-1.
    Mask,
    /// `<clipPath id=lN>` whose shapes each use clip path N-1.
    Clip,
    /// `<filter id=lN>` with a blur, used by shapes inside a group of level N-1 copies.
    Filter,
}

/// A generated SVG: tricks that once hid copies from the checks, over a tower of levels that
/// multiply.
#[derive(Debug, Clone)]
struct SvgCase {
    /// 0: plain root; 1: a prefixed root whose unprefixed children (in no namespace) `usvg`
    /// reads as SVG; 2: the levels inside a `<g xmlns="">`.
    root: u8,
    /// 0 `href`, 1 `xlink:href`, 2 a decoy `xlink:href` before the real `href`,
    /// 3 `href=" #id"` with a space.
    href: u8,
    /// Each referenced element also carries a foreign-namespace `o:id`, first.
    decoy_ids: bool,
    /// Paths in the bottom level.
    leaf: u16,
    /// How many references each level makes to the one below.
    fan: u8,
    levels: Vec<Link>,
    /// Descendant combinators in a style sheet over nested groups, 0 for none.
    combinators: u8,
    /// A `<text>` of this many characters.
    text: u16,
}

fn svg_case() -> impl Strategy<Value = SvgCase> {
    let link = prop_oneof![
        Just(Link::Use),
        Just(Link::Mask),
        Just(Link::Clip),
        Just(Link::Filter)
    ];
    (
        0u8..3,
        0u8..4,
        any::<bool>(),
        1u16..200,
        1u8..9,
        prop::collection::vec(link, 0..5),
        prop_oneof![4 => Just(0u8), 1 => 1u8..14],
        prop_oneof![4 => Just(0u16), 1 => 1u16..9000],
    )
        .prop_map(
            |(root, href, decoy_ids, leaf, fan, levels, combinators, text)| SvgCase {
                root,
                href,
                decoy_ids,
                leaf,
                fan,
                levels,
                combinators,
                text,
            },
        )
}

impl SvgCase {
    fn link_attr(&self, id: &str) -> String {
        match self.href {
            0 => format!(r##"href="#{id}""##),
            1 => format!(r##"xlink:href="#{id}""##),
            2 => format!(r##"xlink:href="#l0" href="#{id}""##),
            _ => format!(r#"href=" #{id}""#),
        }
    }

    fn id_attr(&self, id: &str) -> String {
        if self.decoy_ids {
            format!(r#"o:id="decoy-{id}" id="{id}""#)
        } else {
            format!(r#"id="{id}""#)
        }
    }

    /// The document.
    fn document(&self) -> String {
        let mut body = String::new();
        let shape = r#"<path d="M0 0h4v4z"/>"#;
        // Level 0: a group of plain paths (also a mask, clip path or filter target below).
        let leaf = shape.repeat(usize::from(self.leaf));
        write!(body, "<g {}>{leaf}</g>", self.id_attr("l0")).unwrap();
        write!(body, "<mask {}>{leaf}</mask>", self.id_attr("m0")).unwrap();
        write!(body, "<clipPath {}>{leaf}</clipPath>", self.id_attr("c0")).unwrap();
        let fan = usize::from(self.fan);
        for (index, link) in self.levels.iter().enumerate() {
            let level = index + 1;
            let below = index;
            match link {
                Link::Use => {
                    write!(body, "<g {}>", self.id_attr(&format!("l{level}"))).unwrap();
                    for _ in 0..fan {
                        write!(body, "<use {}/>", self.link_attr(&format!("l{below}"))).unwrap();
                    }
                    body.push_str("</g>");
                }
                Link::Mask => {
                    write!(body, "<mask {}>", self.id_attr(&format!("m{level}"))).unwrap();
                    for _ in 0..fan {
                        write!(
                            body,
                            r#"<rect width="4" height="4" mask="url(#m{below})"/>"#
                        )
                        .unwrap();
                    }
                    body.push_str("</mask>");
                    write!(body, "<g {}>", self.id_attr(&format!("l{level}"))).unwrap();
                    write!(
                        body,
                        r#"<rect width="4" height="4" mask="url(#m{level})"/>"#
                    )
                    .unwrap();
                    body.push_str("</g>");
                }
                Link::Clip => {
                    write!(body, "<clipPath {}>", self.id_attr(&format!("c{level}"))).unwrap();
                    for _ in 0..fan {
                        write!(
                            body,
                            r#"<rect width="4" height="4" clip-path="url(#c{below})"/>"#
                        )
                        .unwrap();
                    }
                    body.push_str("</clipPath>");
                    write!(body, "<g {}>", self.id_attr(&format!("l{level}"))).unwrap();
                    write!(
                        body,
                        r#"<rect width="4" height="4" clip-path="url(#c{level})"/>"#
                    )
                    .unwrap();
                    body.push_str("</g>");
                }
                Link::Filter => {
                    write!(
                        body,
                        r#"<filter {}><feGaussianBlur stdDeviation="1"/></filter>"#,
                        self.id_attr(&format!("f{level}"))
                    )
                    .unwrap();
                    write!(body, "<g {}>", self.id_attr(&format!("l{level}"))).unwrap();
                    for _ in 0..fan {
                        write!(
                            body,
                            r#"<g filter="url(#f{level})"><use {}/></g>"#,
                            self.link_attr(&format!("l{below}"))
                        )
                        .unwrap();
                    }
                    body.push_str("</g>");
                }
            }
        }
        let top = self.levels.len();
        let mut drawn = String::new();
        for _ in 0..fan {
            write!(drawn, "<use {}/>", self.link_attr(&format!("l{top}"))).unwrap();
        }
        if self.combinators > 0 {
            let selector = vec!["g"; usize::from(self.combinators)].join(" ");
            write!(drawn, "<style>{selector} path {{ fill: red }}</style>").unwrap();
            drawn.push_str(&"<g>".repeat(40));
            drawn.push_str(shape);
            drawn.push_str(&"</g>".repeat(40));
        }
        if self.text > 0 {
            write!(
                drawn,
                r#"<text x="0" y="10">{}</text>"#,
                "W".repeat(usize::from(self.text))
            )
            .unwrap();
        }
        let defs = match self.root {
            2 => format!(r#"<g xmlns="">{body}</g>"#),
            _ => body,
        };
        let open = match self.root {
            1 => format!(
                r#"<s:svg xmlns:s="{SVG_NS}" xmlns:xlink="{XLINK_NS}" xmlns:o="urn:o" width="20" height="20">"#
            ),
            _ => format!(
                r#"<svg xmlns="{SVG_NS}" xmlns:xlink="{XLINK_NS}" xmlns:o="urn:o" width="20" height="20">"#
            ),
        };
        let close = if self.root == 1 { "</s:svg>" } else { "</svg>" };
        format!("{open}<defs>{defs}</defs>{drawn}{close}")
    }
}

/// Nodes of a `usvg` group, every copy, mask, clip path and text outline counted where it is
/// used (as `usvg` built them).
fn count_group(group: &usvg::Group) -> usize {
    let mut count = 1;
    if let Some(clip) = group.clip_path() {
        count += count_clip(clip);
    }
    if let Some(mask) = group.mask() {
        count += count_mask(mask);
    }
    for filter in group.filters() {
        count += filter.primitives().len();
    }
    for child in group.children() {
        count += match child {
            usvg::Node::Group(group) => count_group(group),
            usvg::Node::Path(_) => 1,
            usvg::Node::Image(image) => {
                1 + match image.kind() {
                    usvg::ImageKind::SVG(tree) => count_group(tree.root()),
                    _ => 0,
                }
            }
            usvg::Node::Text(text) => 1 + count_group(text.flattened()),
        };
    }
    count
}

fn count_clip(clip: &usvg::ClipPath) -> usize {
    count_group(clip.root()) + clip.clip_path().map_or(0, count_clip)
}

fn count_mask(mask: &usvg::Mask) -> usize {
    count_group(mask.root()) + mask.mask().map_or(0, count_mask)
}

/// Whether a case can expand past what the test itself may build with `usvg` (a broken check
/// lets the app draw it; the oracle must still be cheap).
fn oracle_affordable(case: &SvgCase) -> bool {
    let fan = u64::from(case.fan);
    let copies = fan.saturating_pow(u32::try_from(case.levels.len() + 1).unwrap_or(u32::MAX));
    copies.saturating_mul(u64::from(case.leaf)) <= 3_000_000
}

/// Any SVG built from the tricks the reviews found is either refused or drawn within budget:
/// `usvg`'s own tree of an image the app drew stays under the node limit, and every image
/// ends loaded or failed (no hang, no crash).
///
/// Covers: `<use>` expansion past the node budget, decoy `xlink:href` and ` #id` links,
/// nested masks multiplying with no `use`, descendant combinators backtracking, long text, a
/// prefixed root whose unprefixed children skipped every check, and a foreign `o:id` decoy
/// hiding a mask from the counts.
#[gpui::test]
fn any_hostile_svg_is_refused_or_drawn_within_budget(cx: &mut TestAppContext) {
    run_in_app(
        cx,
        128,
        svg_case().prop_filter("oracle affordable", oracle_affordable),
        |harness, case| {
            let svg = case.document();
            let state = harness.state_of(svg.as_bytes());
            prop_assert!(state == "loaded" || state == "failed", "ended {}", state);
            if state == "loaded" {
                let tree = usvg::Tree::from_data(svg.as_bytes(), &usvg::Options::default());
                if let Ok(tree) = tree {
                    let nodes = count_group(tree.root());
                    prop_assert!(nodes <= NODE_LIMIT, "drawn with {} nodes:\n{}", nodes, svg);
                }
            }
            Ok(())
        },
    );
}

// ---------------------------------------------------------------------------------------------
// Raster headers
// ---------------------------------------------------------------------------------------------

/// A GIF whose logical screen and frames declare sizes the data does not hold: the shape of
/// a 35-byte GIF whose frame was larger than its screen.
#[derive(Debug, Clone)]
struct GifCase {
    screen: (u16, u16),
    frames: Vec<(u16, u16, u16, u16)>,
}

fn gif_case() -> impl Strategy<Value = GifCase> {
    let side = prop_oneof![1u16..64, 64u16..4097];
    (
        (side.clone(), side.clone()),
        prop::collection::vec((0u16..4097, 0u16..4097, side.clone(), side), 1..4),
    )
        .prop_map(|(screen, frames)| GifCase { screen, frames })
}

impl GifCase {
    fn bytes(&self) -> Vec<u8> {
        let mut out = b"GIF89a".to_vec();
        out.extend_from_slice(&self.screen.0.to_le_bytes());
        out.extend_from_slice(&self.screen.1.to_le_bytes());
        // A global colour table of two entries.
        out.extend_from_slice(&[0x80, 0, 0, 0, 0, 0, 0xff, 0xff, 0xff]);
        for (left, top, width, height) in &self.frames {
            out.push(0x2c);
            for value in [left, top, width, height] {
                out.extend_from_slice(&value.to_le_bytes());
            }
            out.push(0);
            // LZW minimum code size 2, one sub-block: clear, one pixel, end.
            out.extend_from_slice(&[2, 2, 0x44, 0x01, 0]);
        }
        out.push(0x3b);
        out
    }

    /// Whether every frame lies inside the logical screen and the whole animation fits the
    /// decoded-size caps (`images.rs`: 8,192 a side, 48 MiB decoded).
    fn within_limits(&self) -> bool {
        let (width, height) = (u64::from(self.screen.0), u64::from(self.screen.1));
        let inside = self.frames.iter().all(|(left, top, w, h)| {
            u64::from(*left) + u64::from(*w) <= width && u64::from(*top) + u64::from(*h) <= height
        });
        let decoded = width * height * 4 * u64::try_from(self.frames.len()).unwrap();
        inside && width <= 8192 && height <= 8192 && decoded <= 48 * 1024 * 1024
    }
}

/// A GIF drawn is one whose every frame lies inside its screen and whose decoded size fits the
/// caps; anything else is refused before GPUI allocates for it.
///
/// Covers: a frame larger than its logical screen (it bypassed every limit: 35 bytes asked
/// for 17 GB) and the per-image cap, over any screen and frame geometry (kept
/// under 4,096 a side, so a broken check costs this test at most a few hundred MB).
#[gpui::test]
fn a_gif_that_lies_about_its_frames_is_refused(cx: &mut TestAppContext) {
    run_in_app(cx, 128, gif_case(), |harness, case| {
        let state = harness.state_of(&case.bytes());
        prop_assert!(state == "loaded" || state == "failed", "ended {}", state);
        if state == "loaded" {
            prop_assert!(case.within_limits(), "drawn: {:?}", case);
        }
        Ok(())
    });
}

/// Control: the harness draws what the checks accept, so the properties above see `loaded`
/// images at all: a small plain SVG, a generated one with a level of copies, and a GIF whose one
/// frame fills its screen.
#[gpui::test]
fn control_images_within_the_rules_load(cx: &mut TestAppContext) {
    let mut harness = Harness::open(cx);
    let plain = format!(
        r#"<svg xmlns="{SVG_NS}" width="20" height="20"><rect width="4" height="4"/></svg>"#
    );
    assert_eq!(harness.state_of(plain.as_bytes()), "loaded");
    let copies = SvgCase {
        root: 0,
        href: 0,
        decoy_ids: false,
        leaf: 3,
        fan: 2,
        levels: vec![Link::Use],
        combinators: 0,
        text: 0,
    };
    assert_eq!(
        harness.state_of(copies.document().as_bytes()),
        "failed",
        "a use of a use"
    );
    let flat = SvgCase {
        levels: Vec::new(),
        ..copies
    };
    assert_eq!(
        harness.state_of(flat.document().as_bytes()),
        "loaded",
        "{}",
        flat.document()
    );
    let gif = GifCase {
        screen: (1, 1),
        frames: vec![(0, 0, 1, 1)],
    };
    assert_eq!(harness.state_of(&gif.bytes()), "loaded");
}
