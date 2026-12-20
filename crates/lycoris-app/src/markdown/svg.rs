//! SVG images in Markdown bodies (status badges, bot icons), drawn without trusting them.
//!
//! GitHub shows an SVG `<img>` through its image proxy, and bodies are full of them: shields
//! badges, workflow badges, the icons review bots put in every comment. [`rasterize`] turns
//! one into a PNG at the display's scale with the SVG library GPUI already uses (`usvg`
//! parses, `resvg` draws), so GPUI decodes it like any other image and the decoded-size
//! limits of [`images`](super::images) apply to the pixels it produces.
//!
//! # Untrusted input
//!
//! Anyone who can comment chooses the SVG, so it is checked before `usvg` sees it and
//! parsed with options that reach nothing outside it:
//!
//! - At most [`MAX_SVG_BYTES`] of UTF-8 text with no document type declaration (so no
//!   entities), at most [`MAX_NODES`] XML nodes nested at most [`MAX_DEPTH`] deep. Those
//!   bounds are what cap the time spent parsing, since `usvg` cannot be interrupted (see
//!   the test `the_largest_documents_allowed_parse_in_bounded_time`).
//! - Drawing is bounded too, before any pixel is allocated: a small document can still
//!   cover the canvas thousands of times, or nest translucent groups that each take a
//!   canvas-sized layer. [`DrawCost`] adds up the pixels every shape, layer, filter pass,
//!   clip and mask touches; more than [`MAX_DRAW_WORK`], or layers alive at once beyond
//!   [`MAX_LAYER_PIXELS`], refuses the image.
//! - Only drawing elements are allowed ([`ALLOWED_ELEMENTS`]); anything else in the SVG
//!   namespace refuses the image: `script` and `foreignObject` (never run or shown anyway),
//!   animation, `marker` and `pattern` (which multiply their content), filter primitives
//!   that read other images or cost more than a few passes per pixel. An element in no
//!   namespace at all is SVG to `usvg` (an unprefixed child of a root written `<s:svg
//!   xmlns:s=…>`), so every check treats it as SVG ([`is_svg_namespace`]). Elements of other
//!   namespaces (an editor's metadata, or anything under `xmlns=""`) are ignored by `usvg`
//!   and allowed.
//! - Elements are found by every attribute named `id`, whatever its namespace: `usvg`
//!   resolves a `use` by the first such attribute and a `url(#…)` by one in no, the SVG, the
//!   `XLink` or the XML namespace, so a decoy `o:id` first never hides the element `usvg`
//!   links to. More ids than `usvg` sees only ever count more.
//! - A `use` may not point at anything that contains a `use`, so copies never multiply
//!   (the "billion laughs" of SVG), and a document has at most [`MAX_USES`]. Its link must
//!   be exactly `#id` of an element that exists, in `href` or `xlink:href` but not both, so
//!   the check and `usvg` always follow the same link.
//! - Copies and conversions count before anything is built ([`links`]): every element,
//!   plus every element each `use` copies, plus the content of every mask, clip path and
//!   filter once per element that references it (`usvg` converts them again for each), stays
//!   within [`MAX_NODES`] (256 copies of a group of 3,800 paths, an 87 KB document, would
//!   otherwise build a million paths; masks nested four deep, 8 KB, 24 million). Nothing
//!   referenced may hold an `image` (`usvg` parses an embedded SVG again for every copy), and
//!   a reference cycle refuses the image. Gradient stops, copied for every shape a gradient
//!   paints, stay within [`MAX_COPIED_STOPS`].
//! - Style sheets are rewritten into a plain form before `usvg` sees them ([`style`]), whose
//!   selector matching is cheap and counted ([`MAX_STYLE_WORK`]); a selector that would
//!   backtrack through the document's depth refuses the image.
//! - One `text` element holds at most [`MAX_TEXT_CHARS`] characters: text is laid out while
//!   parsing, in time that grows faster than its length.
//! - Nothing is fetched or read from disk: `image` elements load only `data:` URLs, raster
//!   ones within [`MAX_EMBEDDED_SIDE`], or an SVG that itself passes these checks and has no
//!   `image` or `use` of its own (a shields badge's logo). Any other `href` (a URL, a file path)
//!   draws nothing. `usvg` has no scripting, no CSS `@import` and no web fonts.
//! - Text is drawn with the app's own fonts only ([`font_database`]), never the system's.
//! - The picture is drawn at most at the size the caller allows (`fits`), checked before
//!   any pixel is allocated.
//!
//! # Threading
//!
//! Runs on the background executor, with the download that produced the bytes.

mod links;
mod style;

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::{Arc, LazyLock};

use gpui::ImageFormat;
use usvg::fontdb;
use usvg::roxmltree::{self, Node};

use super::image_size::{ImageSize, image_size};
use links::Ids;

/// The largest SVG document drawn: a badge is 1 to 10 KB, a bot's icon under 2 KB.
pub(crate) const MAX_SVG_BYTES: usize = 256 * 1024;

/// The most XML nodes (elements, text, comments) in a document, and the most elements once
/// every `use` is expanded into the elements it copies.
const MAX_NODES: u32 = 10_000;

/// The deepest element nesting allowed; `usvg` walks the tree recursively.
const MAX_DEPTH: usize = 64;

/// The most `use` elements in a document.
const MAX_USES: usize = 256;

/// The most characters of text in one `text` element: `usvg` lays text out into glyph
/// outlines while parsing, in time that grows faster than the text (250,000 characters took
/// 47 s). A badge's label has a few dozen.
const MAX_TEXT_CHARS: usize = 4096;

/// The most selector matching steps (and declarations applied) all style sheets may take
/// over every element built: about a tenth of a second.
const MAX_STYLE_WORK: u64 = 8_000_000;

/// The most gradient stops `usvg` may copy in all (12 bytes each).
const MAX_COPIED_STOPS: u64 = 1_000_000;

/// The widest or tallest raster image embedded in an SVG (a logo, an avatar).
const MAX_EMBEDDED_SIDE: u32 = 1024;

/// The most device pixels drawing may touch, all shapes, layers and filter passes counted.
/// A badge at twice its size touches under a million; a document just within the budget
/// draws in under half a second (measured in the tests, with optimized dependencies).
const MAX_DRAW_WORK: f64 = 96_000_000.0;

/// The most pixels of offscreen layers alive at once (translucent, clipped, masked or
/// filtered groups nest, and each holds a layer while its children draw): twice the
/// largest decoded image.
const MAX_LAYER_PIXELS: f64 = 24_000_000.0;

/// The SVG namespace; the root and every checked element are in it.
const SVG_NAMESPACE: &str = "http://www.w3.org/2000/svg";

/// The `xlink` namespace of SVG 1.1's `xlink:href`.
const XLINK_NAMESPACE: &str = "http://www.w3.org/1999/xlink";

/// The elements of the SVG namespace a drawn SVG may contain: structure, shapes, text,
/// paint servers, clipping and masking, styles, embedded images, and the cheap filter
/// primitives badges use for their text shadow.
const ALLOWED_ELEMENTS: &[&str] = &[
    "svg",
    "g",
    "defs",
    "title",
    "desc",
    "metadata",
    "symbol",
    "use",
    "a",
    "style",
    "path",
    "rect",
    "circle",
    "ellipse",
    "line",
    "polyline",
    "polygon",
    "text",
    "tspan",
    "textPath",
    "linearGradient",
    "radialGradient",
    "stop",
    "clipPath",
    "mask",
    "image",
    "filter",
    "feGaussianBlur",
    "feOffset",
    "feFlood",
    "feComposite",
    "feMerge",
    "feMergeNode",
    "feBlend",
    "feColorMatrix",
    "feDropShadow",
    "feComponentTransfer",
    "feFuncR",
    "feFuncG",
    "feFuncB",
    "feFuncA",
];

/// An SVG drawn to pixels.
pub(crate) struct Raster {
    /// The PNG encoding of the pixels.
    pub(crate) png: Vec<u8>,
    /// The size in pixels.
    pub(crate) pixels: ImageSize,
    /// The size the SVG asks for, in logical pixels (its `width` and `height`, else its
    /// `viewBox`): what it draws at.
    pub(crate) width: f32,
    /// See [`Raster::width`].
    pub(crate) height: f32,
}

/// Whether `bytes` start like an XML or SVG document (after a byte-order mark and
/// whitespace). Only a hint for which decoder to try: [`rasterize`] decides.
pub(crate) fn looks_like_svg(bytes: &[u8]) -> bool {
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let start = bytes
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(bytes.len());
    let rest = bytes.get(start..).unwrap_or_default();
    rest.starts_with(b"<svg") || rest.starts_with(b"<?xml") || rest.starts_with(b"<!--")
}

/// `bytes` drawn as an SVG at `scale` device pixels per logical pixel, or `None` when they
/// are not an SVG, break a rule of the module docs, or would take more pixels than `fits`
/// allows. Runs on the background executor.
pub(crate) fn rasterize(
    bytes: &[u8],
    scale: f32,
    fits: impl Fn(ImageSize) -> bool,
) -> Option<Raster> {
    let tree = parse(bytes)?;
    let size = tree.size();
    let (width, height) = (size.width(), size.height());
    let scale = if scale.is_finite() {
        scale.clamp(1.0, 4.0)
    } else {
        1.0
    };
    let pixels = ImageSize {
        width: device_pixels(width * scale)?,
        height: device_pixels(height * scale)?,
        frames: 1,
    };
    if !fits(pixels) {
        tracing::debug!(?pixels, "an SVG image is too large to draw");
        return None;
    }
    let cost = DrawCost::of(&tree, scale, pixels);
    if cost.work > MAX_DRAW_WORK || cost.peak_layers > MAX_LAYER_PIXELS {
        tracing::debug!(
            work = cost.work,
            layers = cost.peak_layers,
            "an SVG image takes too long to draw"
        );
        return None;
    }
    let mut pixmap = resvg::tiny_skia::Pixmap::new(pixels.width, pixels.height)?;
    let transform = resvg::tiny_skia::Transform::from_scale(
        pixel_count(pixels.width) / width,
        pixel_count(pixels.height) / height,
    );
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    let png = pixmap
        .encode_png()
        .inspect_err(|error| tracing::debug!(%error, "an SVG image could not be encoded"))
        .ok()?;
    Some(Raster {
        png,
        pixels,
        width,
        height,
    })
}

/// What drawing a tree takes, in device pixels, estimated from its bounding boxes: each
/// shape touches its box (clipped to the canvas), each layer is allocated, filled and
/// composited, each filter primitive passes over its group's layer (a blur three times
/// each way), each clip or mask draws its content into a layer of its own.
#[derive(Debug, Default)]
struct DrawCost {
    /// Device pixels per user unit, squared.
    area_scale: f64,
    /// The canvas, in device pixels: no box covers more.
    canvas: f64,
    /// Pixels touched in all.
    work: f64,
    /// Pixels of the layers alive at this point of the walk.
    live_layers: f64,
    /// The most pixels of layers alive at once.
    peak_layers: f64,
}

impl DrawCost {
    fn of(tree: &usvg::Tree, scale: f32, pixels: ImageSize) -> DrawCost {
        let canvas = f64::from(pixels.width) * f64::from(pixels.height);
        let mut cost = DrawCost {
            area_scale: f64::from(scale) * f64::from(scale),
            canvas,
            live_layers: canvas,
            peak_layers: canvas,
            ..DrawCost::default()
        };
        cost.group(tree.root());
        cost
    }

    /// The device pixels of a box in canvas units, at most the canvas.
    fn area(&self, rect: usvg::Rect) -> f64 {
        let area = f64::from(rect.width()) * f64::from(rect.height()) * self.area_scale;
        if area.is_finite() {
            area.clamp(0.0, self.canvas)
        } else {
            self.canvas
        }
    }

    fn open_layer(&mut self, pixels: f64) {
        self.work += 2.0 * pixels;
        self.live_layers += pixels;
        self.peak_layers = self.peak_layers.max(self.live_layers);
    }

    fn group(&mut self, group: &usvg::Group) {
        let layer = group
            .should_isolate()
            .then(|| self.area(group.abs_layer_bounding_box().to_rect()));
        if let Some(layer) = layer {
            self.open_layer(layer);
            for filter in group.filters() {
                for primitive in filter.primitives() {
                    let passes = match primitive.kind() {
                        usvg::filter::Kind::GaussianBlur(_) | usvg::filter::Kind::DropShadow(_) => {
                            6.0
                        }
                        _ => 2.0,
                    };
                    self.work += passes * layer;
                }
            }
            if let Some(clip) = group.clip_path() {
                self.clip(clip, layer);
            }
            if let Some(mask) = group.mask() {
                self.mask(mask, layer);
            }
        }
        for child in group.children() {
            self.node(child);
        }
        if let Some(layer) = layer {
            self.live_layers -= layer;
        }
    }

    fn clip(&mut self, clip: &usvg::ClipPath, layer: f64) {
        self.open_layer(layer);
        self.group(clip.root());
        if let Some(inner) = clip.clip_path() {
            self.clip(inner, layer);
        }
        self.live_layers -= layer;
    }

    fn mask(&mut self, mask: &usvg::Mask, layer: f64) {
        self.open_layer(layer);
        self.group(mask.root());
        if let Some(inner) = mask.mask() {
            self.mask(inner, layer);
        }
        self.live_layers -= layer;
    }

    fn node(&mut self, node: &usvg::Node) {
        match node {
            usvg::Node::Group(group) => self.group(group),
            usvg::Node::Path(path) if path.is_visible() => {
                if path.fill().is_some() {
                    self.work += self.area(path.abs_bounding_box());
                }
                if path.stroke().is_some() {
                    self.work += self.area(path.abs_stroke_bounding_box());
                }
            }
            usvg::Node::Path(_) => {}
            usvg::Node::Image(image) => {
                let area = self.area(image.abs_bounding_box());
                // An embedded SVG draws each of its shapes into the image's box.
                let shapes = match image.kind() {
                    usvg::ImageKind::SVG(tree) => node_count(tree.root()),
                    _ => 1,
                };
                self.work += area * f64::from(shapes);
            }
            usvg::Node::Text(text) => self.group(text.flattened()),
        }
    }
}

/// The nodes in a group, the group included, counted up to `u32::MAX`.
fn node_count(group: &usvg::Group) -> u32 {
    group.children().iter().fold(1_u32, |count, child| {
        count.saturating_add(match child {
            usvg::Node::Group(inner) => node_count(inner),
            usvg::Node::Text(text) => node_count(text.flattened()),
            usvg::Node::Path(_) | usvg::Node::Image(_) => 1,
        })
    })
}

/// A whole number of pixels covering `length`, or `None` for an empty or absurd length.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "checked to be finite, positive and below u32::MAX before the cast"
)]
fn device_pixels(length: f32) -> Option<u32> {
    let pixels = length.ceil();
    (1.0..16_777_216.0)
        .contains(&pixels)
        .then_some(pixels as u32)
}

#[expect(
    clippy::cast_precision_loss,
    reason = "pixel counts are below 2^24, exact in f32"
)]
fn pixel_count(pixels: u32) -> f32 {
    pixels as f32
}

/// The checked document parsed into a `usvg` tree.
fn parse(bytes: &[u8]) -> Option<usvg::Tree> {
    tree(checked_text(bytes)?, Nesting::Outer, &options())
}

/// `text` checked by [`check`] and parsed into a `usvg` tree, with its style sheets in their
/// plain form ([`style`]): when one differs from what the author wrote, the document is
/// rewritten with it and checked again, so `usvg` only ever sees checked text.
fn tree(text: &str, nesting: Nesting, options: &usvg::Options<'_>) -> Option<usvg::Tree> {
    let document = parse_xml(text)?;
    let rewrites = check(&document, nesting)?;
    if rewrites.is_empty() {
        return build(&document, options);
    }
    let rewritten = rewrite(text, &rewrites);
    let document = parse_xml(&rewritten)?;
    if !check(&document, nesting)?.is_empty() {
        debug_assert!(false, "a plain style sheet is its own plain form");
        return None;
    }
    build(&document, options)
}

fn build(document: &roxmltree::Document<'_>, options: &usvg::Options<'_>) -> Option<usvg::Tree> {
    usvg::Tree::from_xmltree(document, options)
        .inspect_err(|error| tracing::debug!(%error, "an SVG image does not parse"))
        .ok()
}

/// `bytes` as UTF-8 text within [`MAX_SVG_BYTES`], without a byte-order mark.
fn checked_text(bytes: &[u8]) -> Option<&str> {
    if bytes.len() > MAX_SVG_BYTES {
        return None;
    }
    let text = std::str::from_utf8(bytes).ok()?;
    Some(text.strip_prefix('\u{feff}').unwrap_or(text))
}

/// `text` parsed as XML with no document type declaration and at most [`MAX_NODES`] nodes.
fn parse_xml(text: &str) -> Option<roxmltree::Document<'_>> {
    let options = roxmltree::ParsingOptions {
        allow_dtd: false,
        nodes_limit: MAX_NODES,
        ..roxmltree::ParsingOptions::default()
    };
    roxmltree::Document::parse_with_options(text, options)
        .inspect_err(|error| tracing::debug!(%error, "an SVG image is not well-formed XML"))
        .ok()
}

/// Whether an element in `namespace` is SVG to `usvg` 0.49 (`parse_tag_name`): the SVG
/// namespace, or none at all.
fn is_svg_namespace(namespace: Option<&str>) -> bool {
    matches!(namespace, None | Some(SVG_NAMESPACE))
}

/// The values of every attribute of `node` named `id`, in any namespace (module docs): a
/// superset of the ids `usvg` resolves links with.
fn id_values<'a>(node: Node<'a, '_>) -> impl Iterator<Item = &'a str> {
    node.attributes()
        .filter(|attribute| attribute.name() == "id")
        .map(|attribute| attribute.value())
}

/// Whether a document is the one downloaded or an SVG embedded in it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Nesting {
    Outer,
    /// An SVG inside an `image` of the outer one: it may not embed images itself, so
    /// nesting stops at one level, and it may not `use` anything, since the outer document's
    /// copies are already counted against its own budget alone.
    Embedded,
}

/// A style element to replace: its byte range in the text, and the style sheet to put in
/// its place (nothing when it keeps no rule).
type Rewrite = (Range<usize>, String);

/// Checks the rules of the module docs on a parsed document; `None` refuses it. Otherwise
/// the style elements whose sheets differ from their plain form, to rewrite before `usvg`
/// sees the document (none for a checked rewrite).
fn check(document: &roxmltree::Document<'_>, nesting: Nesting) -> Option<Vec<Rewrite>> {
    let root = document.root_element();
    if root.tag_name().name() != "svg" || root.tag_name().namespace() != Some(SVG_NAMESPACE) {
        return None;
    }
    let mut uses = Vec::new();
    let mut styles = Vec::new();
    let mut ids: Ids<'_, '_> = HashMap::new();
    let mut deepest = 0_usize;
    let mut pending = vec![(root, 1_usize)];
    while let Some((node, depth)) = pending.pop() {
        if depth > MAX_DEPTH {
            tracing::debug!("an SVG image is nested too deeply");
            return None;
        }
        deepest = deepest.max(depth);
        for id in id_values(node) {
            ids.entry(id).or_default().push(node);
        }
        let name = node.tag_name();
        // `usvg` reads a style sheet from any element named `style`, whatever its namespace.
        if name.name() == "style" {
            styles.push(node);
        }
        if is_svg_namespace(name.namespace()) {
            let local = name.name();
            if !ALLOWED_ELEMENTS.contains(&local)
                || (matches!(local, "image" | "use") && nesting == Nesting::Embedded)
            {
                tracing::debug!(element = local, "an SVG image has an element not drawn");
                return None;
            }
            if local == "use" {
                uses.push(node);
            }
            if local == "text" && text_chars(node) > MAX_TEXT_CHARS {
                tracing::debug!("an SVG image has too much text in one element");
                return None;
            }
        }
        pending.extend(
            node.children()
                .filter(Node::is_element)
                .map(|child| (child, depth + 1)),
        );
    }
    if uses.len() > MAX_USES {
        return None;
    }
    let mut targets = Vec::with_capacity(uses.len());
    for node in &uses {
        match links::use_target(*node, &ids) {
            Ok(target) => targets.extend(target),
            Err(why) => {
                tracing::debug!(?why, "an SVG image has a use whose link is refused");
                return None;
            }
        }
    }
    // Every element that has a `use` inside it (or is one) may not be the target of a
    // `use`: then no copy contains another copy.
    let holds_use: HashSet<&str> = uses
        .iter()
        .flat_map(Node::ancestors)
        .flat_map(id_values)
        .collect();
    if targets.iter().any(|id| holds_use.contains(id)) {
        return None;
    }
    let expansion = links::Expansion::of(document, &ids)?;
    if expansion.elements > u64::from(MAX_NODES) {
        tracing::debug!(
            elements = expansion.elements,
            "an SVG image builds too many elements"
        );
        return None;
    }
    let depth = u64::try_from(deepest).unwrap_or(u64::MAX);
    let mut rewrites = Vec::new();
    let mut style_work = 0_u64;
    let mut paint_links = Vec::new();
    styles.sort_by_key(|node| node.range().start);
    let mut rewritten_to = 0;
    for node in styles {
        if node
            .attribute("type")
            .is_some_and(|kind| kind != "text/css")
        {
            // `usvg` reads only CSS style sheets.
            continue;
        }
        let written = node.text().unwrap_or_default();
        let plain = style::sheet(written, depth)?;
        style_work = style_work.saturating_add(plain.work_per_element);
        paint_links.extend(plain.paint_links);
        let range = node.range();
        if plain.text != written && range.start >= rewritten_to {
            rewritten_to = range.end;
            let replacement = if plain.text.is_empty() {
                String::new()
            } else {
                format!("<style>{}</style>", escaped(&plain.text))
            };
            rewrites.push((range, replacement));
        }
    }
    if style_work.saturating_mul(expansion.elements) > MAX_STYLE_WORK {
        tracing::debug!(
            work = style_work,
            "an SVG image's style sheets cost too much to apply"
        );
        return None;
    }
    if copied_stops(document, &ids, &paint_links).saturating_mul(expansion.elements)
        > MAX_COPIED_STOPS
    {
        tracing::debug!("an SVG image copies too many gradient stops");
        return None;
    }
    Some(rewrites)
}

/// The characters of text inside a `text` element, nested elements included.
fn text_chars(node: Node<'_, '_>) -> usize {
    node.descendants()
        .filter(Node::is_text)
        .filter_map(|text| text.text())
        .map(|text| text.chars().count())
        .sum()
}

/// An upper bound on the gradient stops `usvg` copies for each element: a gradient in its
/// default `objectBoundingBox` units is copied, stops and all, for every shape it paints,
/// and `fill` and `stroke` are inherited, so every element may copy the largest gradient
/// anything references, twice.
fn copied_stops(
    document: &roxmltree::Document<'_>,
    ids: &Ids<'_, '_>,
    sheet_links: &[String],
) -> u64 {
    let stops = |gradient: Node<'_, '_>| {
        let own = gradient
            .children()
            .filter(|child| links::is_svg(*child, "stop"))
            .count();
        u64::try_from(own).unwrap_or(u64::MAX)
    };
    let largest_stops = document
        .descendants()
        .filter(|node| {
            links::is_svg(*node, "linearGradient") || links::is_svg(*node, "radialGradient")
        })
        .map(stops)
        .max()
        .unwrap_or(0);
    let referenced: HashSet<&str> = document
        .descendants()
        .filter(Node::is_element)
        .flat_map(|node| node.attributes())
        .flat_map(|attribute| links::url_ids(attribute.value()))
        .chain(sheet_links.iter().map(String::as_str))
        .collect();
    let referenced = referenced
        .into_iter()
        .filter_map(|id| ids.get(id))
        .flatten()
        .filter(|node| {
            links::is_svg(**node, "linearGradient") || links::is_svg(**node, "radialGradient")
        })
        .map(|gradient| {
            // A gradient without stops of its own takes another's through its `href`.
            match stops(*gradient) {
                0 => largest_stops,
                own => own,
            }
        })
        .max()
        .unwrap_or(0);
    referenced.saturating_mul(2)
}

/// `text` with the characters XML treats specially escaped.
fn escaped(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// `text` with each range replaced; the ranges are in order and do not overlap.
fn rewrite(text: &str, rewrites: &[Rewrite]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    for (range, replacement) in rewrites {
        out.push_str(text.get(copied..range.start).unwrap_or_default());
        out.push_str(replacement);
        copied = range.end;
    }
    out.push_str(text.get(copied..).unwrap_or_default());
    out
}

/// `usvg`'s options: the app's fonts, and images only from checked `data:` URLs.
fn options() -> usvg::Options<'static> {
    let resolve_data: usvg::ImageHrefDataResolverFn<'static> = Box::new(embedded_image);
    usvg::Options {
        font_family: lycoris_assets::UI_FONT_FAMILY.to_owned(),
        fontdb: font_database(),
        font_resolver: usvg::FontResolver {
            select_font: Box::new(select_font),
            select_fallback: usvg::FontResolver::default_fallback_selector(),
        },
        image_href_resolver: usvg::ImageHrefResolver {
            resolve_data,
            // A URL or a file path: never fetched, never read.
            resolve_string: Box::new(|_, _| None),
        },
        ..usvg::Options::default()
    }
}

/// The image of a `data:` URL inside an SVG: a PNG, JPEG, GIF or WebP within
/// [`MAX_EMBEDDED_SIDE`], or an SVG that passes [`check`] as an embedded one. Its signature
/// is `usvg`'s resolver's, which hands over the bytes.
#[expect(
    clippy::needless_pass_by_value,
    reason = "the signature usvg::ImageHrefDataResolverFn asks for"
)]
fn embedded_image(
    mime: &str,
    data: Arc<Vec<u8>>,
    options: &usvg::Options<'_>,
) -> Option<usvg::ImageKind> {
    let raster = |format, kind: fn(Arc<Vec<u8>>) -> usvg::ImageKind| {
        let size = image_size(format, &data)?;
        let fits = size.width.max(size.height) <= MAX_EMBEDDED_SIDE && size.frames <= 1;
        fits.then(|| kind(Arc::clone(&data)))
    };
    match mime {
        "image/png" => raster(ImageFormat::Png, usvg::ImageKind::PNG),
        "image/jpeg" | "image/jpg" => raster(ImageFormat::Jpeg, usvg::ImageKind::JPEG),
        "image/gif" => raster(ImageFormat::Gif, usvg::ImageKind::GIF),
        "image/webp" => raster(ImageFormat::Webp, usvg::ImageKind::WEBP),
        "image/svg+xml" => {
            tree(checked_text(&data)?, Nesting::Embedded, options).map(usvg::ImageKind::SVG)
        }
        _ => None,
    }
}

/// The font for an SVG `<text>`: the one its families name if the app has it, else the
/// interface font in the asked weight and style (badges ask for `Verdana` or `DejaVu Sans`).
fn select_font(font: &usvg::Font, database: &mut Arc<fontdb::Database>) -> Option<fontdb::ID> {
    usvg::FontResolver::default_font_selector()(font, database).or_else(|| {
        let style = match font.style() {
            usvg::FontStyle::Normal => fontdb::Style::Normal,
            usvg::FontStyle::Italic => fontdb::Style::Italic,
            usvg::FontStyle::Oblique => fontdb::Style::Oblique,
        };
        database.query(&fontdb::Query {
            families: &[fontdb::Family::SansSerif],
            weight: fontdb::Weight(font.weight()),
            style,
            ..fontdb::Query::default()
        })
    })
}

/// The app's own fonts, shared by every SVG: the interface font for every generic family
/// but monospace, which is the code font. The system's fonts are never read.
fn font_database() -> Arc<fontdb::Database> {
    static DATABASE: LazyLock<Arc<fontdb::Database>> = LazyLock::new(|| {
        let mut database = fontdb::Database::new();
        for font in lycoris_assets::fonts() {
            database.load_font_source(fontdb::Source::Binary(Arc::new(font)));
        }
        let ui = lycoris_assets::UI_FONT_FAMILY;
        database.set_sans_serif_family(ui);
        database.set_serif_family(ui);
        database.set_cursive_family(ui);
        database.set_fantasy_family(ui);
        database.set_monospace_family(lycoris_assets::CODE_FONT_FAMILY);
        Arc::new(database)
    });
    DATABASE.clone()
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;
    use std::path::PathBuf;
    use std::time::Instant;

    use super::*;

    fn fixture(name: &str) -> Vec<u8> {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/markdown/svg")
            .join(name);
        std::fs::read(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
    }

    fn any_size(_: ImageSize) -> bool {
        true
    }

    /// The PNG's pixels, unpremultiplied RGBA.
    fn pixels(raster: &Raster) -> image::RgbaImage {
        image::load_from_memory_with_format(&raster.png, image::ImageFormat::Png)
            .unwrap()
            .to_rgba8()
    }

    /// The share of pixels in the picture with any ink.
    #[expect(clippy::cast_precision_loss, reason = "a test picture's pixel count")]
    fn inked(image: &image::RgbaImage) -> f32 {
        let inked = image.pixels().filter(|pixel| pixel.0[3] > 0).count();
        inked as f32 / (image.width() * image.height()) as f32
    }

    #[test]
    fn real_badges_draw_at_the_display_scale() {
        let badges = [
            // Shields: text with a shadow filter, a logo as an embedded SVG.
            ("shields-flat-logo.svg", 83.0, 20.0),
            ("shields-flat-square.svg", 88.0, 20.0),
            ("shields-for-the-badge.svg", 233.0, 28.0),
            // A workflow status badge and a docs badge.
            ("actions-badge.svg", 90.0, 20.0),
            ("docsrs-badge.svg", 86.0, 20.0),
            // Icons shaped like the ones review bots put in comments (written for these
            // tests): even-odd fills, nested clip paths, a viewBox.
            ("status-icon.svg", 20.0, 20.0),
            ("status-icon-clipped.svg", 14.0, 14.0),
            ("warning-icon.svg", 16.0, 16.0),
        ];
        for (name, width, height) in badges {
            let raster = rasterize(&fixture(name), 2.0, any_size)
                .unwrap_or_else(|| panic!("{name} is drawn"));
            assert_eq!((raster.width, raster.height), (width, height), "{name}");
            assert_eq!(
                (raster.pixels.width, raster.pixels.height),
                (
                    device_pixels(width * 2.0).unwrap(),
                    device_pixels(height * 2.0).unwrap()
                ),
                "{name} is drawn at twice its size"
            );
            let image = pixels(&raster);
            assert_eq!(
                image.dimensions(),
                (raster.pixels.width, raster.pixels.height)
            );
            assert!(inked(&image) > 0.2, "{name} has ink");
        }
        let at_one = rasterize(&fixture("shields-flat-square.svg"), 1.0, any_size).unwrap();
        assert_eq!((at_one.pixels.width, at_one.pixels.height), (88, 20));
    }

    #[test]
    fn badge_text_is_drawn_with_the_apps_font() {
        // The right half of a shields badge is green with white text: text pixels are
        // near white, so the text was laid out although no Verdana is available.
        let raster = rasterize(&fixture("shields-flat-square.svg"), 2.0, any_size).unwrap();
        let image = pixels(&raster);
        let white = image
            .pixels()
            .filter(|pixel| pixel.0[0] > 230 && pixel.0[1] > 230 && pixel.0[2] > 230)
            .count();
        assert!(white > 100, "{white} white pixels of text");
    }

    #[test]
    fn the_shields_logo_inside_a_badge_is_drawn() {
        // The logo is an SVG in a data URL at x 5..19; the badge's left part behind it is
        // grey (#555), the logo whitesmoke.
        let raster = rasterize(&fixture("shields-flat-logo.svg"), 2.0, any_size).unwrap();
        let image = pixels(&raster);
        let light_in_logo = (10..38)
            .flat_map(|x| (6..34).map(move |y| (x, y)))
            .filter(|&(x, y)| image.get_pixel(x, y).0[0] > 200)
            .count();
        assert!(
            light_in_logo > 50,
            "{light_in_logo} light pixels in the logo"
        );
    }

    #[test]
    fn the_size_limit_is_checked_before_drawing() {
        let asked = std::cell::Cell::new(None);
        let refused = rasterize(&fixture("actions-badge.svg"), 2.0, |size| {
            asked.set(Some(size));
            false
        });
        assert!(refused.is_none());
        assert_eq!(
            asked.get(),
            Some(ImageSize {
                width: 180,
                height: 40,
                frames: 1
            })
        );
    }

    fn svg(body: &str) -> Vec<u8> {
        format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="20" height="20">{body}</svg>"#
        )
        .into_bytes()
    }

    #[test]
    fn hostile_svgs_are_refused() {
        let deep = format!(
            "{}{}",
            "<g>".repeat(MAX_DEPTH + 1),
            "</g>".repeat(MAX_DEPTH + 1)
        );
        let laughs = r##"<defs><g id="a"><rect width="1" height="1"/></g>
            <g id="b"><use href="#a"/><use href="#a"/></g></defs>
            <g id="c"><use href="#b"/><use href="#b"/></g>"##;
        let cases: [(&str, Vec<u8>); 9] = [
            ("not XML", b"<svg".to_vec()),
            (
                "not SVG",
                b"<html xmlns=\"http://www.w3.org/1999/xhtml\"/>".to_vec(),
            ),
            (
                "a DTD with entities",
                format!(
                    "<!DOCTYPE svg [<!ENTITY a \"aaaa\">]>{}",
                    String::from_utf8(svg("<text>&a;</text>")).unwrap()
                )
                .into_bytes(),
            ),
            ("too deep", svg(&deep)),
            ("too many nodes", svg(&"<rect/>".repeat(MAX_NODES as usize))),
            ("a script", svg("<script>alert(1)</script>")),
            (
                "foreign content",
                svg("<foreignObject><p>hi</p></foreignObject>"),
            ),
            ("uses of uses", svg(laughs)),
            (
                "too large",
                svg(&format!("<desc>{}</desc>", "a".repeat(MAX_SVG_BYTES))),
            ),
        ];
        for (what, bytes) in cases {
            let started = Instant::now();
            assert!(rasterize(&bytes, 2.0, any_size).is_none(), "{what}");
            assert!(started.elapsed().as_secs() < 2, "{what} is refused quickly");
        }
        // A `use` of a plain element is fine.
        let single = svg(r##"<defs><rect id="a" width="20" height="20"/></defs><use href="#a"/>"##);
        assert!(rasterize(&single, 1.0, any_size).is_some());
    }

    /// Two hostile documents: both pass every other
    /// check, and `usvg` would build them into a million paths (563 MB) and into four
    /// million paths per 64 copies (an allocation failure that aborts), so both are refused
    /// by [`check`] before any tree is built.
    #[test]
    fn copies_are_counted_before_the_tree_is_built() {
        let copies = |target: &str, count| format!(r##"<use href="#{target}"/>"##).repeat(count);
        let multiplied_paths = svg(&format!(
            r#"<defs><g id="a">{}</g></defs>{}"#,
            r#"<path d="M0 0h1v1z"/>"#.repeat(3_800),
            copies("a", 256)
        ));
        let inner = svg(&format!(
            r#"<defs><g id="a">{}</g></defs>{}"#,
            r#"<path d="M0 0h1v1z"/>"#.repeat(2_000),
            copies("a", 32)
        ));
        let multiplied_images = svg(&format!(
            r#"<defs><g id="b"><image href="data:image/svg+xml;base64,{}"/></g></defs>{}"#,
            base64(&inner),
            copies("b", 256)
        ));
        let one_image = svg(&format!(
            r#"<defs><image id="b" width="20" height="20" href="data:image/svg+xml;base64,{}"/></defs>{}"#,
            base64(&svg(r#"<rect width="20" height="20"/>"#)),
            copies("b", 1)
        ));
        for (what, bytes) in [
            ("multiplied paths", &multiplied_paths),
            ("multiplied images", &multiplied_images),
            ("an image copied once", &one_image),
        ] {
            assert!(
                bytes.len() <= MAX_SVG_BYTES,
                "{what} is within the size limit"
            );
            let text = checked_text(bytes).unwrap();
            let document = parse_xml(text).expect("within the node limit");
            assert!(check(&document, Nesting::Outer).is_none(), "{what}");
            let started = Instant::now();
            assert!(rasterize(bytes, 2.0, any_size).is_none(), "{what}");
            assert!(
                started.elapsed().as_millis() < 500,
                "{what} is refused quickly"
            );
        }
        // The inner document alone copies 64,000 elements; as an embedded one any `use` is
        // refused.
        let document = parse_xml(checked_text(&inner).unwrap()).unwrap();
        assert!(check(&document, Nesting::Outer).is_none());
        let small = svg(r##"<defs><rect id="a" width="20" height="20"/></defs><use href="#a"/>"##);
        let document = parse_xml(checked_text(&small).unwrap()).unwrap();
        assert!(check(&document, Nesting::Outer).is_some());
        assert!(check(&document, Nesting::Embedded).is_none());
        // Copies within the budget draw: a small group copied as many times as allowed.
        let within = svg(&format!(
            r#"<defs><g id="a">{}</g></defs>{}"#,
            r#"<rect width="20" height="20"/>"#.repeat(30),
            copies("a", 256)
        ));
        assert!(rasterize(&within, 1.0, any_size).is_some());
    }

    #[test]
    fn the_largest_documents_allowed_parse_in_bounded_time() {
        // Text is the costliest thing to parse (it is shaped into paths): as many text runs
        // as the size limit allows, each a separate shaping job.
        let mut runs = String::new();
        let mut index = 0;
        while runs.len() < MAX_SVG_BYTES - 200 {
            write!(
                runs,
                r#"<text x="{}" y="{}" font-size="9">badge {index:05}</text>"#,
                index % 40 * 25,
                index / 40 % 100 * 10
            )
            .unwrap();
            index += 1;
        }
        let bytes = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="1000" height="1000">{runs}</svg>"#
        );
        assert!(bytes.len() <= MAX_SVG_BYTES);
        let started = Instant::now();
        assert!(parse(bytes.as_bytes()).is_some(), "within every limit");
        let elapsed = started.elapsed();
        assert!(elapsed.as_secs() < 10, "{index} text runs took {elapsed:?}");
    }

    #[test]
    fn documents_that_take_too_long_to_draw_are_refused_before_drawing() {
        // Thousands of translucent shapes covering a large canvas.
        let mut covers = String::new();
        while covers.len() < 20_000 {
            covers.push_str(r#"<path d="M0 0H1000V1000H0Z" fill="red" opacity=".5"/>"#);
        }
        // Translucent groups nested deep: each holds a canvas-sized layer.
        let layers = format!(
            "{}<rect width=\"1000\" height=\"1000\"/>{}",
            r#"<g opacity=".9">"#.repeat(MAX_DEPTH - 2),
            "</g>".repeat(MAX_DEPTH - 2)
        );
        // A blur over the canvas, many times over.
        let blurs = format!(
            r#"<filter id="f">{}</filter><rect width="1000" height="1000" filter="url(#f)"/>"#,
            r#"<feGaussianBlur stdDeviation="30"/>"#.repeat(40)
        );
        for (what, body) in [("covers", covers), ("layers", layers), ("blurs", blurs)] {
            let bytes = format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="1000" height="1000">{body}</svg>"#
            );
            let started = Instant::now();
            assert!(
                rasterize(bytes.as_bytes(), 2.0, any_size).is_none(),
                "{what}"
            );
            let elapsed = started.elapsed();
            assert!(elapsed.as_secs() < 2, "{what} was refused in {elapsed:?}");
        }
        // Within the budget: six translucent covers of a 2000 × 2000 pixel canvas
        // (a layer filled and composited each) and a blurred quarter. It draws, and quickly.
        let within = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="1000" height="1000">{}<filter id="f"><feGaussianBlur stdDeviation="3"/></filter><rect width="500" height="500" filter="url(#f)"/></svg>"#,
            r#"<path d="M0 0H1000V1000H0Z" fill="red" opacity=".5"/>"#.repeat(6)
        );
        let started = Instant::now();
        assert!(rasterize(within.as_bytes(), 2.0, any_size).is_some());
        let elapsed = started.elapsed();
        assert!(
            elapsed.as_secs() < 5,
            "drawing within the budget took {elapsed:?}"
        );
    }

    #[test]
    fn huge_dimensions_are_refused_by_the_size_limit() {
        let huge = br#"<svg xmlns="http://www.w3.org/2000/svg" width="100000" height="100000"><rect width="1" height="1"/></svg>"#;
        let fits = |size: ImageSize| size.width <= 8192 && size.height <= 8192;
        assert!(rasterize(huge, 1.0, fits).is_none());
        let absurd = br#"<svg xmlns="http://www.w3.org/2000/svg" width="1e30" height="1"><rect width="1" height="1"/></svg>"#;
        assert!(rasterize(absurd, 1.0, any_size).is_none());
    }

    #[test]
    fn external_references_draw_nothing() {
        // A real image on disk and a URL: neither is read nor fetched, so the picture
        // stays transparent where they would be.
        let dir = tempfile::tempdir().unwrap();
        let red = dir.path().join("red.png");
        image::RgbaImage::from_pixel(4, 4, image::Rgba([255, 0, 0, 255]))
            .save(&red)
            .unwrap();
        for href in [
            red.display().to_string(),
            format!("file://{}", red.display()),
        ] {
            let bytes = svg(&format!(
                r#"<image width="20" height="20" href="{href}"/><image width="20" height="20" xlink:href="https://example.com/a.png"/>"#
            ));
            let raster = rasterize(&bytes, 1.0, any_size).expect("the rest still draws");
            assert_eq!(inked(&pixels(&raster)), 0.0, "{href} was loaded");
        }
        // The same image as a data URL is drawn.
        let mut png = Vec::new();
        image::RgbaImage::from_pixel(4, 4, image::Rgba([255, 0, 0, 255]))
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let data = format!(
            r#"<image width="20" height="20" href="data:image/png;base64,{}"/>"#,
            base64(&png)
        );
        let raster = rasterize(&svg(&data), 1.0, any_size).unwrap();
        assert!(inked(&pixels(&raster)) > 0.9);
    }

    #[test]
    fn embedded_images_are_limited() {
        // A raster wider than the limit, and an SVG nested twice, draw nothing.
        let mut png = Vec::new();
        image::RgbaImage::new(MAX_EMBEDDED_SIDE + 1, 1)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let wide = format!(
            r#"<image width="20" height="20" href="data:image/png;base64,{}"/>"#,
            base64(&png)
        );
        let inner = svg(r#"<rect width="20" height="20"/>"#);
        let middle = svg(&format!(
            r#"<image width="20" height="20" href="data:image/svg+xml;base64,{}"/>"#,
            base64(&inner)
        ));
        let twice = format!(
            r#"<image width="20" height="20" href="data:image/svg+xml;base64,{}"/>"#,
            base64(&middle)
        );
        let once = format!(
            r#"<image width="20" height="20" href="data:image/svg+xml;base64,{}"/>"#,
            base64(&inner)
        );
        for (what, body, ink) in [
            ("wide", &wide, false),
            ("twice", &twice, false),
            ("once", &once, true),
        ] {
            let raster = rasterize(&svg(body), 1.0, any_size).unwrap();
            assert_eq!(inked(&pixels(&raster)) > 0.9, ink, "{what}");
        }
    }

    /// Standard base64 with padding, for data URLs in tests.
    fn base64(bytes: &[u8]) -> String {
        const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for chunk in bytes.chunks(3) {
            let b = [
                chunk[0],
                *chunk.get(1).unwrap_or(&0),
                *chunk.get(2).unwrap_or(&0),
            ];
            let n = u32::from(b[0]) << 16 | u32::from(b[1]) << 8 | u32::from(b[2]);
            for i in 0..4 {
                if i <= chunk.len() {
                    out.push(ALPHABET[(n >> (18 - 6 * i) & 63) as usize] as char);
                } else {
                    out.push('=');
                }
            }
        }
        out
    }

    /// Whether `body` (inside a 20 × 20 SVG) passes [`check`], timed.
    /// `usvg` builds an element in no namespace as SVG (an unprefixed
    /// child of a root written with a prefix), and links a `url(#…)` by an `id` that a decoy
    /// in another namespace may precede. The checks read both the way `usvg` does.
    #[test]
    fn elements_in_no_namespace_and_decoy_ids_are_checked_as_usvg_reads_them() {
        let prefixed = |body: &str| {
            format!(
                r#"<?xml version="1.0"?><s:svg xmlns:s="http://www.w3.org/2000/svg" width="20" height="20">{body}</s:svg>"#
            )
            .into_bytes()
        };
        assert!(
            rasterize(
                &prefixed(r#"<rect width="20" height="20" fill="red"/>"#),
                1.0,
                any_size
            )
            .is_some(),
            "a plain shape under a prefixed root draws"
        );
        let laughs = r##"<defs><g id="a"><rect width="1" height="1"/></g><g id="b"><use href="#a"/><use href="#a"/></g></defs><use href="#b"/>"##;
        for (what, body) in [
            ("a script", "<script>alert(1)</script>"),
            ("a pattern", r#"<pattern id="p" width="2" height="2"/>"#),
            ("uses of uses", laughs),
            (
                "long text",
                &format!("<text>{}</text>", "W".repeat(MAX_TEXT_CHARS + 1)),
            ),
        ] {
            assert!(
                rasterize(&prefixed(body), 1.0, any_size).is_none(),
                "{what} in no namespace"
            );
        }
        let checked = |body: &str| {
            let text = format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:o="urn:o" width="20" height="20">{body}</svg>"#
            );
            let document = parse_xml(&text).expect("well-formed");
            check(&document, Nesting::Outer).is_some()
        };
        assert!(
            checked(
                r#"<mask o:id="d" id="m"><rect width="5" height="5"/></mask><rect mask="url(#m)" width="5" height="5"/>"#
            ),
            "a decoy id alone is harmless"
        );
        assert!(
            !checked(
                r#"<mask o:id="d" id="m"><rect mask="url(#m)" width="5" height="5"/></mask><rect mask="url(#m)" width="5" height="5"/>"#
            ),
            "the mask behind a decoy id is found: its cycle refuses the image"
        );
    }

    fn passes(body: &str) -> bool {
        let bytes = svg(body);
        let document = parse_xml(checked_text(&bytes).unwrap()).expect("well-formed");
        check(&document, Nesting::Outer).is_some()
    }

    /// `usvg` follows an unprefixed `href` over `xlink:href` whatever their
    /// order, and reads `" #id "` as `#id`; the check reads links exactly as written and
    /// refuses any other form, so it never counts a different target from `usvg`'s.
    #[test]
    fn use_links_are_followed_as_usvg_follows_them_or_refused() {
        let defs = r#"<defs><rect id="s" width="1" height="1"/><g id="g"><rect width="2" height="2"/></g></defs>"#;
        for (what, link, ok) in [
            ("an exact href", r##"href="#g""##, true),
            ("an exact xlink:href", r##"xlink:href="#g""##, true),
            ("no link", "", true),
            ("both, decoy first", r##"xlink:href="#s" href="#g""##, false),
            ("both, decoy last", r##"href="#g" xlink:href="#s""##, false),
            ("spaces around", r#"href=" #g ""#, false),
            ("a space inside", r##"href="#g s""##, false),
            ("not a fragment", r#"href="g""#, false),
            ("a missing target", r##"href="#nowhere""##, false),
        ] {
            assert_eq!(passes(&format!("{defs}<use {link}/>")), ok, "{what}");
        }
        // An `href` in another namespace is not a link to `usvg`; it does not count.
        assert!(passes(&format!(
            r##"{defs}<use xmlns:o="urn:other" o:href="#s" href="#g"/>"##
        )));
    }

    /// A mask in its default units is converted again for every element that
    /// references it, and its content may reference another mask: conversions multiply with
    /// no `use` at all. They are counted before `usvg` builds anything.
    #[test]
    fn nested_masks_and_clips_are_counted_before_the_tree_is_built() {
        let nested = |per: usize, levels: usize, link: &dyn Fn(usize) -> String| {
            let mut body = String::from("<defs>");
            for level in 0..levels {
                write!(body, r#"<mask id="m{level}">"#).unwrap();
                for _ in 0..per {
                    if level == 0 {
                        body.push_str(r#"<rect width="1" height="1" fill="white"/>"#);
                    } else {
                        write!(body, r#"<rect width="1" height="1" {}/>"#, link(level - 1))
                            .unwrap();
                    }
                }
                body.push_str("</mask>");
            }
            body.push_str("</defs>");
            for _ in 0..per {
                write!(
                    body,
                    r#"<rect width="10" height="10" {}/>"#,
                    link(levels - 1)
                )
                .unwrap();
            }
            body
        };
        let attribute = |level: usize| format!(r#"mask="url(#m{level})""#);
        let style = |level: usize| format!(r#"style="fill:#fff; mask: url( '#m{level}' )""#);
        // The hostile document: 30 per level, four levels, 24 million rectangles.
        let audited = nested(30, 4, &attribute);
        assert!(audited.len() < 9_000);
        let started = Instant::now();
        assert!(!passes(&audited), "nested masks");
        assert!(started.elapsed().as_millis() < 500, "refused quickly");
        assert!(
            !passes(&nested(12, 3, &style)),
            "masks set in style attributes"
        );
        // A clip path or a filter referenced by many elements counts the same way.
        let clips = format!(
            r#"<defs><clipPath id="c" clipPathUnits="objectBoundingBox">{}</clipPath></defs>{}"#,
            r#"<rect width="1" height="1"/>"#.repeat(200),
            r#"<rect width="9" height="9" clip-path="url(#c)"/>"#.repeat(60)
        );
        assert!(!passes(&clips), "clip path content times its references");
        // A mask that references itself, or holds an embedded image, refuses the image.
        assert!(!passes(
            r#"<mask id="m"><rect width="1" height="1" mask="url(#m)"/></mask><rect mask="url(#m)" width="5" height="5"/>"#
        ));
        let image = format!(
            r#"<mask id="m"><image width="9" height="9" href="data:image/svg+xml;base64,{}"/></mask><rect mask="url(#m)" width="5" height="5"/>"#,
            base64(&svg(r#"<rect width="20" height="20"/>"#))
        );
        assert!(!passes(&image), "an embedded image converted per reference");
        // What badges and icons do passes: one level, a few references.
        assert!(passes(&nested(5, 2, &attribute)));
        for name in [
            "status-icon-clipped.svg",
            "shields-flat-logo.svg",
            "docsrs-badge.svg",
        ] {
            let bytes = fixture(name);
            let document = parse_xml(checked_text(&bytes).unwrap()).unwrap();
            assert!(check(&document, Nesting::Outer).is_some(), "{name}");
        }
    }

    /// `usvg`'s selector matching backtracks over every ancestor for each
    /// descendant combinator. A costly selector refuses the image; a cheap style sheet is
    /// rewritten into its plain form and applies as written.
    #[test]
    fn style_sheets_are_applied_in_their_plain_form_or_refused() {
        let deep = |css: &str| {
            format!(
                r#"<style>{css}</style>{}<rect width="20" height="20"/>{}"#,
                "<g>".repeat(60),
                "</g>".repeat(60)
            )
        };
        for stars in [4, 7, 10] {
            let css = format!("nomatch{}{{fill:red}}", " *".repeat(stars));
            let started = Instant::now();
            assert!(
                rasterize(&svg(&deep(&css)), 1.0, any_size).is_none(),
                "{stars} combinators"
            );
            assert!(
                started.elapsed().as_millis() < 500,
                "{stars} combinators refused quickly"
            );
        }
        // Cheap rules cost too, by the element: ten thousand over five thousand elements
        // would apply fifty million times.
        let many = format!(
            "<style>{}</style>{}",
            "*{fill:red}".repeat(10_000),
            r#"<rect width="1" height="1"/>"#.repeat(5_000)
        );
        assert!(many.len() <= MAX_SVG_BYTES);
        let started = Instant::now();
        assert!(rasterize(&svg(&many), 1.0, any_size).is_none());
        assert!(
            started.elapsed().as_millis() < 500,
            "many rules refused quickly"
        );
        // Kept rules apply: a class, a descendant selector, a CDATA section.
        let red = |raster: Raster| {
            let image = pixels(&raster);
            let pixel = image.get_pixel(10, 10).0;
            pixel[0] > 200 && pixel[1] < 50 && pixel[3] == 255
        };
        for css in [
            ".a{fill:red}",
            "g rect{fill:#f00}",
            "<![CDATA[ svg > g rect { fill : red } ]]>",
            "/* note */ @import url(x.css); g g rect { fill: red; mask: url(#m) }",
        ] {
            let body = format!(
                r#"<mask id="m"><rect width="1" height="1" fill="white"/></mask><style>{css}</style><g><g><rect class="a" width="20" height="20"/></g></g>"#
            );
            let raster = rasterize(&svg(&body), 1.0, any_size).unwrap_or_else(|| panic!("{css}"));
            assert!(
                red(raster),
                "{css} applies (and the mask from the sheet does not)"
            );
        }
        // A sheet `usvg` would read differently from the check never reaches it: here a
        // brace inside a string would hide a costly rule.
        let hidden = deep(r#"[a="{"] * * * * * * * * * * {fill:red}"#);
        let started = Instant::now();
        assert!(rasterize(&svg(&hidden), 1.0, any_size).is_some());
        assert!(started.elapsed().as_millis() < 500);
        // A style element in another namespace is a style sheet to `usvg` too.
        let foreign = format!(
            r#"<o:style xmlns:o="urn:other">nomatch * * * * * *{{fill:red}}</o:style>{}"#,
            deep("")
        );
        assert!(rasterize(&svg(&foreign), 1.0, any_size).is_none());
    }

    /// One long `text` takes `usvg` a minute to lay out.
    #[test]
    fn long_text_in_one_element_is_refused() {
        let text = |chars: usize| format!(r#"<text font-size="1">{}</text>"#, "W".repeat(chars));
        let started = Instant::now();
        assert!(!passes(&text(MAX_TEXT_CHARS + 1)));
        assert!(!passes(&format!(
            r#"<text font-size="1">{}</text>"#,
            "<tspan>WW</tspan>".repeat(MAX_TEXT_CHARS / 2 + 1)
        )));
        assert!(started.elapsed().as_millis() < 500, "refused before layout");
        assert!(passes(&text(MAX_TEXT_CHARS)));
    }

    /// Gradients in their default units are copied, stops and all, for every shape they
    /// paint.
    #[test]
    fn gradient_stops_copied_per_shape_are_bounded() {
        let gradient = |stops: usize| {
            format!(
                r#"<linearGradient id="g">{}</linearGradient>"#,
                r#"<stop offset="0"/>"#.repeat(stops)
            )
        };
        let painted = |stops: usize, shapes: usize, paint: &str| {
            format!(
                "{}{}",
                gradient(stops),
                format!(r#"<rect width="1" height="1" {paint}/>"#).repeat(shapes)
            )
        };
        assert!(!passes(&painted(4_000, 2_000, r#"fill="url(#g)""#)));
        assert!(!passes(&format!(
            "<style>rect{{fill:url(#g)}}</style>{}",
            painted(4_000, 2_000, "")
        )));
        assert!(passes(&painted(3, 2_000, r#"fill="url(#g)""#)));
    }

    #[test]
    fn only_svg_looking_bytes_are_tried() {
        assert!(looks_like_svg(
            b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>"
        ));
        assert!(looks_like_svg(
            b"\xef\xbb\xbf  <?xml version=\"1.0\"?><svg/>"
        ));
        assert!(!looks_like_svg(b"\x89PNG\r\n\x1a\n"));
        assert!(!looks_like_svg(b"GIF89a"));
        assert!(!looks_like_svg(b""));
    }
}
