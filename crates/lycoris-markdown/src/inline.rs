//! Inline content: comrak's inline nodes and the raw HTML tags between them, turned into
//! [`Inline`]s with math, emoji and references found the way GitHub finds them.
//!
//! GitHub renders Markdown to HTML first and then runs filters over the HTML's text nodes:
//! the sanitizer (which keeps a list of tags and unwraps the rest), math, emoji, mentions and
//! references. This module follows that order on the render tree:
//!
//! 1. [`InlineBuilder`] collects pieces in source order: text, code spans, finished inline
//!    nodes (emphasis, links, breaks) and HTML tags. Allowed tags open and close frames
//!    (`<sub>…</sub>` becomes [`Inline::Subscript`]); others are unwrapped. Every tag is a
//!    text-node boundary, as it is in GitHub's HTML, so `<span>$</span>5` holds no math.
//! 2. [`dollars`](crate::dollars) finds math in each text node.
//! 3. The remaining text gets its emoji, mentions, issue and commit references, and adjacent
//!    text is merged.
//!
//! Nesting stops at [`MAX_DEPTH`]: a deeper tag is unwrapped, a deeper Markdown node becomes
//! its plain text.

use comrak::nodes::{AstNode, NodeValue};

use crate::{
    document::{Alignment, Destination, Image, Inline, Link, MAX_DEPTH, ThemedSources},
    dollars,
    emoji::replace_shortcodes,
    html::{Tag, Token, tokenize},
    references::{push_text, push_with_references},
};

/// Where inline content sits, which decides what is recognized in its text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Scope {
    /// Ordinary text: math, emoji, mentions and references.
    Text,
    /// A link's text: emoji only (GitHub finds no math or references inside a link).
    Link,
    /// Text inside emphasis (`_…_`, `<em>`) or a raw `<b>`: emoji, mentions and references
    /// but no math. GitHub's math is not found under these elements (`_$y$_` is the text
    /// `$y$` in italics), while `**$y$**`, `<strong>`, `<i>` and `~~` hold math.
    NoMath,
}

impl Scope {
    /// The scope of content nested in emphasis: a link stays a link, text loses math.
    fn without_math(self) -> Self {
        match self {
            Self::Text | Self::NoMath => Self::NoMath,
            Self::Link => Self::Link,
        }
    }
}

/// Inline content before math and references are found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Segment {
    /// Text of one HTML text node; adjacent text segments merge.
    Text(String),
    /// A code span, which `` $`…`$ `` turns into math.
    Code(String),
    /// A finished inline node.
    Node(Inline),
    /// An HTML tag between two text nodes.
    Boundary,
}

/// The result of finishing a paragraph's content.
pub(crate) enum ParagraphContent {
    /// Ordinary inline content.
    Inlines(Vec<Inline>),
    /// The whole paragraph was `$$ … $$`: display math with this TeX source.
    DisplayMath(String),
}

/// Collects inline pieces and HTML tags, and finishes them into [`Inline`]s.
#[derive(Debug)]
pub(crate) struct InlineBuilder {
    scope: Scope,
    /// Text from raw HTML blocks collapses its whitespace, as a browser shows it.
    collapse_whitespace: bool,
    /// Open frames; the first is the root and is never popped. At most
    /// [`MAX_DEPTH`] levels deep, counting [`Self::depth`]: a start tag at the limit opens
    /// nothing, so its content stays in the innermost frame.
    frames: Vec<Frame>,
    /// How deep the root's content sits in the document ([`MAX_DEPTH`]).
    depth: usize,
    /// How many open frames have [`Frame::no_math`], so closing a frame need not look at
    /// every frame above it.
    no_math_open: usize,
    /// How many `<picture>` elements are open.
    pictures_open: usize,
    /// The colour-scheme `<source>`s of the open `<picture>`, for the `<img>` inside it.
    picture: ThemedSources,
}

#[derive(Debug)]
struct Frame {
    kind: FrameKind,
    /// Opened by `<em>` or `<b>`, under which GitHub finds no math ([`Scope::NoMath`]).
    no_math: bool,
    segments: Vec<Segment>,
}

/// An open HTML element that wraps inline content.
#[derive(Clone, Debug, PartialEq, Eq)]
enum FrameKind {
    Root,
    Strong,
    Emphasis,
    Strikethrough,
    Superscript,
    Subscript,
    Keyboard,
    Inserted,
    Marked,
    /// `<code>`, `<tt>`, `<samp>`: their text becomes a code span.
    Code,
    /// `<q>`: its content in quotation marks.
    Quote,
    /// `<a href>`.
    Link(Destination, Option<String>),
    /// An element that is unwrapped (`<span>`, `<a name>`, `<u>`, unknown ones), closed by
    /// its own end tag.
    Unwrapped(String),
}

impl FrameKind {
    /// The frame a start tag opens, or `None` for a tag with no content of its own.
    fn open(tag: &Tag<'_>) -> Self {
        match tag.name.as_str() {
            "b" | "strong" => Self::Strong,
            "i" | "em" | "var" => Self::Emphasis,
            "del" | "s" | "strike" => Self::Strikethrough,
            "sup" => Self::Superscript,
            "sub" => Self::Subscript,
            "kbd" => Self::Keyboard,
            "ins" => Self::Inserted,
            "mark" => Self::Marked,
            "code" | "tt" | "samp" => Self::Code,
            "q" => Self::Quote,
            "a" => match tag.attribute("href") {
                Some(href) if Destination::is_kept(href) => Self::Link(
                    Destination::new(href),
                    tag.attribute("title").map(str::to_owned),
                ),
                _ => Self::Unwrapped(tag.name.clone()),
            },
            name => Self::Unwrapped(name.to_owned()),
        }
    }

    /// Whether `name` is the end tag of this frame.
    fn closed_by(&self, name: &str) -> bool {
        match self {
            Self::Root => false,
            Self::Strong => matches!(name, "b" | "strong"),
            Self::Emphasis => matches!(name, "i" | "em" | "var"),
            Self::Strikethrough => matches!(name, "del" | "s" | "strike"),
            Self::Superscript => name == "sup",
            Self::Subscript => name == "sub",
            Self::Keyboard => name == "kbd",
            Self::Inserted => name == "ins",
            Self::Marked => name == "mark",
            Self::Code => matches!(name, "code" | "tt" | "samp"),
            Self::Quote => name == "q",
            Self::Link(..) => name == "a",
            Self::Unwrapped(open) => open == name,
        }
    }
}

/// Whether a start tag named `name` ends an open `<p>` in the HTML parser (the HTML
/// standard's list, less the tags GitHub's tag filter shows as text). GitHub parses its
/// rendered HTML, so `a <center>c</center> d` in a paragraph is the paragraph `a`, then
/// `c d` outside it ([`paragraph_before`]).
pub(crate) fn closes_paragraph(name: &str) -> bool {
    heading_level_name(name)
        || matches!(
            name,
            "address"
                | "article"
                | "aside"
                | "blockquote"
                | "center"
                | "details"
                | "dialog"
                | "dir"
                | "div"
                | "dl"
                | "fieldset"
                | "figcaption"
                | "figure"
                | "footer"
                | "form"
                | "header"
                | "hgroup"
                | "hr"
                | "listing"
                | "main"
                | "menu"
                | "nav"
                | "ol"
                | "p"
                | "pre"
                | "search"
                | "section"
                | "summary"
                | "table"
                | "ul"
        )
}

fn heading_level_name(name: &str) -> bool {
    matches!(name, "h1" | "h2" | "h3" | "h4" | "h5" | "h6")
}

/// Tags whose text GitHub shows literally (the GFM tag filter): `<script>` and its kin
/// appear as written, never as elements.
fn is_filtered(name: &str) -> bool {
    matches!(
        name,
        "title"
            | "textarea"
            | "style"
            | "xmp"
            | "iframe"
            | "noembed"
            | "noframes"
            | "script"
            | "plaintext"
    )
}

/// Void elements: never closed, so they open no frame.
fn is_void(name: &str) -> bool {
    matches!(
        name,
        "br" | "img"
            | "wbr"
            | "hr"
            | "source"
            | "input"
            | "meta"
            | "link"
            | "area"
            | "base"
            | "col"
            | "embed"
            | "param"
            | "track"
    )
}

impl InlineBuilder {
    /// A builder for inline content `depth` levels deep in the document ([`MAX_DEPTH`]).
    pub(crate) fn new(scope: Scope, depth: usize) -> Self {
        Self {
            scope,
            collapse_whitespace: false,
            frames: vec![Frame {
                kind: FrameKind::Root,
                no_math: false,
                segments: Vec::new(),
            }],
            depth,
            no_math_open: 0,
            pictures_open: 0,
            picture: ThemedSources::default(),
        }
    }

    /// A builder for the text of raw HTML blocks, whose whitespace collapses.
    pub(crate) fn for_html(scope: Scope, depth: usize) -> Self {
        Self {
            collapse_whitespace: true,
            ..Self::new(scope, depth)
        }
    }

    /// How deep content added now sits in the document: the root's depth plus one for each
    /// open element.
    pub(crate) fn depth(&self) -> usize {
        self.depth + self.frames.len().saturating_sub(1)
    }

    /// Whether nothing but whitespace has been collected.
    pub(crate) fn is_blank(&self) -> bool {
        self.frames.iter().all(|frame| {
            frame.segments.iter().all(|segment| match segment {
                Segment::Text(text) => text.trim().is_empty(),
                Segment::Boundary => true,
                Segment::Code(_) | Segment::Node(_) => false,
            })
        })
    }

    #[expect(
        clippy::indexing_slicing,
        reason = "never empty: the root is pushed back above"
    )]
    fn top(&mut self) -> &mut Vec<Segment> {
        if self.frames.is_empty() {
            debug_assert!(false, "the root frame is never popped");
            self.frames.push(Frame {
                kind: FrameKind::Root,
                no_math: false,
                segments: Vec::new(),
            });
        }
        let last = self.frames.len() - 1;
        &mut self.frames[last].segments
    }

    /// Appends text, merging it into a text segment already at the end.
    pub(crate) fn text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let collapse = self.collapse_whitespace;
        let segments = self.top();
        let text = if collapse {
            collapse_spaces(text)
        } else {
            text.to_owned()
        };
        if let Some(Segment::Text(last)) = segments.last_mut() {
            if collapse && last.ends_with(' ') {
                last.push_str(text.trim_start_matches(' '));
            } else {
                last.push_str(&text);
            }
        } else {
            segments.push(Segment::Text(text));
        }
    }

    pub(crate) fn code(&mut self, code: &str) {
        self.top().push(Segment::Code(code.to_owned()));
    }

    pub(crate) fn node(&mut self, inline: Inline) {
        self.top().push(Segment::Node(inline));
    }

    /// Handles one HTML token met in inline content.
    pub(crate) fn token(&mut self, token: &Token<'_>) {
        match token {
            Token::Text(text) => self.text(text),
            Token::Start(tag) => self.start(tag),
            Token::End(name) => self.end(name),
        }
    }

    fn start(&mut self, tag: &Tag<'_>) {
        if is_filtered(&tag.name) {
            self.text(tag.source);
            return;
        }
        self.top().push(Segment::Boundary);
        match tag.name.as_str() {
            "br" => self.node(Inline::LineBreak),
            "img" => {
                let mut image = image(tag);
                if self.in_picture() {
                    image.themed = std::mem::take(&mut self.picture);
                }
                self.node(Inline::Image(image));
            }
            "source" if self.in_picture() => self.picture_source(tag),
            name if is_void(name) || tag.self_closing => {}
            // At the depth limit the element is unwrapped: its content joins the open one.
            _ if self.depth() >= MAX_DEPTH => {}
            name => {
                let no_math = matches!(name, "em" | "b");
                self.no_math_open += usize::from(no_math);
                self.pictures_open += usize::from(name == "picture");
                self.frames.push(Frame {
                    kind: FrameKind::open(tag),
                    no_math,
                    segments: Vec::new(),
                });
            }
        }
    }

    /// Whether a `<picture>` is open.
    fn in_picture(&self) -> bool {
        self.pictures_open > 0
    }

    /// Records a `<source>` of the open `<picture>` that names a colour scheme: its `media`
    /// is `(prefers-color-scheme: dark)` or `light`, and the first candidate of its `srcset`
    /// (a browser picks among candidates by pixel density; the first is the one written for
    /// the base density). The first source for a scheme wins, as in a browser.
    fn picture_source(&mut self, tag: &Tag<'_>) {
        let media = tag
            .attribute("media")
            .unwrap_or_default()
            .to_ascii_lowercase()
            .replace(' ', "");
        let slot = if media.contains("prefers-color-scheme:dark") {
            &mut self.picture.dark
        } else if media.contains("prefers-color-scheme:light") {
            &mut self.picture.light
        } else {
            return;
        };
        let first = tag
            .attribute("srcset")
            .and_then(|srcset| srcset.split(',').next())
            .and_then(|candidate| candidate.split_whitespace().next());
        if let (None, Some(url)) = (slot.as_ref(), first) {
            *slot = Some(Destination::new(url));
        }
    }

    fn end(&mut self, name: &str) {
        if is_filtered(name) {
            self.text(&format!("</{name}>"));
            return;
        }
        if name == "picture" {
            self.picture = ThemedSources::default();
        }
        if let Some(index) = self.frames.iter().rposition(|f| f.kind.closed_by(name)) {
            while self.frames.len() > index {
                self.close_top();
            }
        }
        self.top().push(Segment::Boundary);
    }

    /// Closes the innermost frame into a node of its parent.
    fn close_top(&mut self) {
        if self.frames.len() < 2 {
            return;
        }
        let Some(frame) = self.frames.pop() else {
            return;
        };
        self.no_math_open -= usize::from(frame.no_math);
        self.pictures_open -=
            usize::from(matches!(&frame.kind, FrameKind::Unwrapped(name) if name == "picture"));
        let under_no_math = frame.no_math || self.no_math_open > 0;
        let scope = match frame.kind {
            FrameKind::Link(..) => Scope::Link,
            _ if under_no_math => self.scope.without_math(),
            _ => self.scope,
        };
        let content = finish_segments(frame.segments, scope);
        let parent = self.top();
        parent.push(Segment::Boundary);
        match frame.kind {
            FrameKind::Root => {}
            FrameKind::Unwrapped(_) => {
                parent.extend(content.into_iter().map(Segment::Node));
            }
            FrameKind::Code => parent.push(Segment::Node(Inline::Code(plain_text(&content)))),
            FrameKind::Quote => {
                parent.push(Segment::Text("\u{201C}".to_owned()));
                parent.push(Segment::Boundary);
                parent.extend(content.into_iter().map(Segment::Node));
                parent.push(Segment::Boundary);
                parent.push(Segment::Text("\u{201D}".to_owned()));
            }
            FrameKind::Link(destination, title) => {
                parent.push(Segment::Node(Inline::Link(Link {
                    destination,
                    title,
                    content,
                })));
            }
            FrameKind::Strong => parent.push(Segment::Node(Inline::Strong(content))),
            FrameKind::Emphasis => parent.push(Segment::Node(Inline::Emphasis(content))),
            FrameKind::Strikethrough => {
                parent.push(Segment::Node(Inline::Strikethrough(content)));
            }
            FrameKind::Superscript => parent.push(Segment::Node(Inline::Superscript(content))),
            FrameKind::Subscript => parent.push(Segment::Node(Inline::Subscript(content))),
            FrameKind::Keyboard => parent.push(Segment::Node(Inline::Keyboard(content))),
            FrameKind::Inserted => parent.push(Segment::Node(Inline::Inserted(content))),
            FrameKind::Marked => parent.push(Segment::Node(Inline::Marked(content))),
        }
        parent.push(Segment::Boundary);
    }

    /// Closes every open frame and returns the root's segments.
    fn into_segments(mut self) -> Vec<Segment> {
        while self.frames.len() > 1 {
            self.close_top();
        }
        let mut segments = self
            .frames
            .pop()
            .map_or_else(Vec::new, |frame| frame.segments);
        if self.collapse_whitespace {
            trim_edges(&mut segments);
        }
        segments
    }

    /// The finished inline content.
    pub(crate) fn finish(self) -> Vec<Inline> {
        let scope = self.scope;
        finish_segments(self.into_segments(), scope)
    }

    /// The finished content of a paragraph: display math when it is exactly `$$ … $$`.
    pub(crate) fn finish_paragraph(self) -> ParagraphContent {
        let scope = self.scope;
        let segments = self.into_segments();
        if scope == Scope::Text
            && let Some(tex) = dollars::display_paragraph(&segments)
        {
            return ParagraphContent::DisplayMath(tex);
        }
        ParagraphContent::Inlines(finish_segments(segments, scope))
    }
}

/// Runs of whitespace as single spaces.
fn collapse_spaces(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut space = false;
    for c in text.chars() {
        if c.is_ascii_whitespace() {
            if !space {
                out.push(' ');
            }
            space = true;
        } else {
            out.push(c);
            space = false;
        }
    }
    out
}

/// Drops the leading and trailing spaces of collapsed HTML text.
fn trim_edges(segments: &mut Vec<Segment>) {
    if let Some(Segment::Text(text)) = segments.iter_mut().find(|s| *s != &Segment::Boundary) {
        *text = text.trim_start().to_owned();
    }
    if let Some(Segment::Text(text)) = segments.iter_mut().rev().find(|s| *s != &Segment::Boundary)
    {
        *text = text.trim_end().to_owned();
    }
    segments.retain(|segment| !matches!(segment, Segment::Text(text) if text.is_empty()));
}

/// Finds math in `segments` (in text scope), then emoji and references in the remaining
/// text, merging adjacent text.
fn finish_segments(segments: Vec<Segment>, scope: Scope) -> Vec<Inline> {
    let segments = match scope {
        Scope::Text => dollars::inline_math(segments),
        Scope::Link | Scope::NoMath => segments,
    };
    let mut out = Vec::new();
    for segment in segments {
        match segment {
            Segment::Text(text) => {
                let text = replace_shortcodes(&text);
                match scope {
                    Scope::Text | Scope::NoMath => push_with_references(&text, &mut out),
                    Scope::Link => push_text(&mut out, &text),
                }
            }
            Segment::Code(code) => out.push(Inline::Code(code)),
            Segment::Node(Inline::Text(text)) => push_text(&mut out, &text),
            Segment::Node(node) => out.push(node),
            Segment::Boundary => {}
        }
    }
    out
}

/// An `<img>` tag as an image.
fn image(tag: &Tag<'_>) -> Image {
    let width = tag.attribute("width").and_then(dimension);
    let height = tag.attribute("height").and_then(dimension);
    Image {
        destination: Destination::new(tag.attribute("src").unwrap_or_default()),
        alt: tag.attribute("alt").unwrap_or_default().to_owned(),
        width: width.and_then(Dimension::pixels),
        // A percentage height resolves against a height nothing sets, so a browser draws
        // the image at its own proportions, as with no height at all.
        height: height.and_then(Dimension::pixels),
        width_percent: width.and_then(Dimension::percent),
        themed: ThemedSources::default(),
    }
}

/// A `width` or `height` attribute's value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dimension {
    /// CSS pixels.
    Pixels(u32),
    /// A percentage of the containing block, 1 to 100 (more is capped by `max-width: 100%`).
    Percent(u8),
}

impl Dimension {
    fn pixels(self) -> Option<u32> {
        match self {
            Self::Pixels(pixels) => Some(pixels),
            Self::Percent(_) => None,
        }
    }

    fn percent(self) -> Option<u8> {
        match self {
            Self::Percent(percent) => Some(percent),
            Self::Pixels(_) => None,
        }
    }
}

/// Reads a dimension attribute the way the HTML standard's rules for parsing dimension
/// values do (what a browser makes of what GitHub's sanitizer keeps): leading whitespace,
/// then digits, an ignored fraction, and a `%` making it a percentage; anything after that
/// is ignored, so `"230px"` is 230 pixels and `"50%"` half the column. No digits, or zero,
/// is no dimension.
fn dimension(value: &str) -> Option<Dimension> {
    let value = value.trim_start_matches(|c: char| c.is_ascii_whitespace());
    let digits = value.bytes().take_while(u8::is_ascii_digit).count();
    let whole = value.get(..digits)?;
    if whole.is_empty() {
        return None;
    }
    let rest = &value[digits..];
    let rest = rest.strip_prefix('.').map_or(rest, |fraction| {
        fraction.trim_start_matches(|c: char| c.is_ascii_digit())
    });
    // Saturates: a value past `u32` is as absurd as `u32::MAX`, which the view bounds.
    let number = whole.parse::<u32>().unwrap_or(u32::MAX);
    if number == 0 {
        return None;
    }
    if rest.starts_with('%') {
        Some(Dimension::Percent(
            u8::try_from(number.min(100)).unwrap_or(100),
        ))
    } else {
        Some(Dimension::Pixels(number))
    }
}

/// The alignment an `align` attribute asks for: only centre and right change anything.
pub(crate) fn alignment(tag: &Tag<'_>) -> Option<Alignment> {
    match tag.attribute("align")?.trim().to_ascii_lowercase().as_str() {
        "center" | "middle" => Some(Alignment::Center),
        "right" => Some(Alignment::Right),
        _ => None,
    }
}

/// The inline content of `node`'s children, `depth` levels deep in the document.
pub(crate) fn inlines<'a>(node: &'a AstNode<'a>, scope: Scope, depth: usize) -> Vec<Inline> {
    collect(node, scope, depth).finish()
}

/// The content of a paragraph node whose content is `depth` levels deep.
pub(crate) fn paragraph<'a>(node: &'a AstNode<'a>, depth: usize) -> ParagraphContent {
    collect(node, Scope::Text, depth).finish_paragraph()
}

/// The content of a paragraph's children before `end`, the child whose tag ends the
/// paragraph ([`closes_paragraph`]), without the space before that tag; `None` when it is
/// blank. Elements still open at `end` close with the paragraph, as the HTML parser closes
/// them. `$$ … $$` alone is display math only when `display_math` (a real paragraph).
pub(crate) fn paragraph_before<'a>(
    node: &'a AstNode<'a>,
    end: &'a AstNode<'a>,
    display_math: bool,
    depth: usize,
) -> Option<ParagraphContent> {
    let mut builder = InlineBuilder::new(Scope::Text, depth);
    for child in node
        .children()
        .take_while(|child| !std::ptr::eq(*child, end))
    {
        push_node(child, Scope::Text, &mut builder);
    }
    if builder.is_blank() {
        return None;
    }
    let content = if display_math {
        builder.finish_paragraph()
    } else {
        ParagraphContent::Inlines(builder.finish())
    };
    Some(match content {
        ParagraphContent::Inlines(mut content) => {
            if let Some(Inline::Text(text)) = content.last_mut() {
                text.truncate(text.trim_end().len());
                if text.is_empty() {
                    content.pop();
                }
            }
            ParagraphContent::Inlines(content)
        }
        math @ ParagraphContent::DisplayMath(_) => math,
    })
}

fn collect<'a>(node: &'a AstNode<'a>, scope: Scope, depth: usize) -> InlineBuilder {
    let mut builder = InlineBuilder::new(scope, depth);
    for child in node.children() {
        push_node(child, scope, &mut builder);
    }
    builder
}

/// Converts one comrak inline node into `builder`. A node with content of its own at the
/// depth limit ([`MAX_DEPTH`]) adds its plain text instead.
pub(crate) fn push_node<'a>(node: &'a AstNode<'a>, scope: Scope, builder: &mut InlineBuilder) {
    if builder.depth() >= MAX_DEPTH && node.first_child().is_some() {
        builder.text(&descendant_text(node));
        return;
    }
    let inner = builder.depth() + 1;
    match &node.data().value {
        NodeValue::Text(text) => builder.text(text),
        NodeValue::SoftBreak => builder.node(Inline::SoftBreak),
        NodeValue::LineBreak => builder.node(Inline::LineBreak),
        NodeValue::Code(code) => builder.code(&code.literal),
        NodeValue::HtmlInline(html) => {
            for token in tokenize(html) {
                builder.token(&token);
            }
        }
        NodeValue::Emph(_) => {
            builder.node(Inline::Emphasis(inlines(node, scope.without_math(), inner)));
        }
        NodeValue::Strong(_) => builder.node(Inline::Strong(inlines(node, scope, inner))),
        NodeValue::Strikethrough(_) => {
            builder.node(Inline::Strikethrough(inlines(node, scope, inner)));
        }
        // A link GitHub's sanitizer drops (`file:///…`) shows its text.
        NodeValue::Link(link) if !Destination::is_kept(&link.url) => {
            for inline in inlines(node, Scope::Link, inner) {
                builder.node(inline);
            }
        }
        NodeValue::Link(link) => builder.node(Inline::Link(Link {
            destination: Destination::new(link.url.clone()),
            title: Some(link.title.clone()).filter(|title| !title.is_empty()),
            content: inlines(node, Scope::Link, inner),
        })),
        NodeValue::Image(image) => builder.node(Inline::Image(Image {
            destination: Destination::new(image.url.clone()),
            alt: plain_text(&inlines(node, Scope::Link, inner)),
            width: None,
            height: None,
            width_percent: None,
            themed: ThemedSources::default(),
        })),
        NodeValue::FootnoteReference(reference) => builder.node(Inline::FootnoteReference {
            label: reference.name.clone(),
            number: reference.ix,
        }),
        // Inlines of extensions this parser leaves off; keep their content.
        _ => {
            for child in node.children() {
                push_node(child, scope, builder);
            }
        }
    }
}

/// The text of every node below `node`, without recursion: what Markdown nested deeper than
/// [`MAX_DEPTH`] shows. comrak's traversal walks the tree by its links, so any depth is safe.
pub(crate) fn descendant_text<'a>(node: &'a AstNode<'a>) -> String {
    let mut text = String::new();
    for descendant in node.descendants().skip(1) {
        match &descendant.data().value {
            NodeValue::Text(literal) => text.push_str(literal),
            NodeValue::Code(code) => text.push_str(&code.literal),
            NodeValue::CodeBlock(code) => text.push_str(&code.literal),
            NodeValue::SoftBreak | NodeValue::LineBreak => text.push(' '),
            NodeValue::Paragraph | NodeValue::Heading(_) if !text.is_empty() => text.push(' '),
            _ => {}
        }
    }
    text
}

/// The text of inline content without any formatting (an image's alt text, a `<code>`
/// element's code).
pub(crate) fn plain_text(content: &[Inline]) -> String {
    let mut text = String::new();
    push_plain(content, &mut text);
    text
}

fn push_plain(content: &[Inline], out: &mut String) {
    for inline in content {
        match inline {
            Inline::Text(text) | Inline::Code(text) => out.push_str(text),
            Inline::Math { tex, .. } => out.push_str(tex),
            Inline::Emphasis(content)
            | Inline::Strong(content)
            | Inline::Strikethrough(content)
            | Inline::Superscript(content)
            | Inline::Subscript(content)
            | Inline::Keyboard(content)
            | Inline::Inserted(content)
            | Inline::Marked(content) => push_plain(content, out),
            Inline::Link(link) => push_plain(&link.content, out),
            Inline::Image(image) => out.push_str(&image.alt),
            Inline::Mention(mention) => out.push_str(&mention.to_string()),
            Inline::Issue(reference) => out.push_str(&reference.to_string()),
            Inline::Commit(commit) => out.push_str(&commit.sha),
            Inline::FootnoteReference { number, .. } => out.push_str(&number.to_string()),
            Inline::SoftBreak | Inline::LineBreak => out.push(' '),
        }
    }
}
