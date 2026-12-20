//! The oracle: GitHub's own rendering of a body against this model of it.
//!
//! GitHub's API returns every body, comment and review rendered (`bodyHTML`), and its
//! `POST /markdown` endpoint renders any text the same way. Both that HTML and a
//! [`Rendered`] reduce here to one [`Node`] outline: the blocks and their nesting, and each
//! paragraph's visible text with its inline styles marked in one canonical order
//! (`[link]`, `**strong**`, `_emphasis_`, `~~struck~~`, `` `code` ``, `⟨math⟩`, `^(sup)`).
//! What only decides looks (classes, colours, anchors, alignment, image sizes) is left out,
//! so the outlines differ only where the reader would see different text or structure.
//!
//! The fixtures in `tests/fixtures/markdown/` pair a body (`.md`) with GitHub's HTML for it
//! (`.html`); `<name>.oracle` lists the differences that remain, each of them
//! something GitHub knows and an offline renderer cannot (which users, issues and
//! commits exist). [`corpus_report`] runs the same comparison over a JSON-lines dump of a
//! repository's pull requests and issues.

use std::fmt::Write as _;

use lycoris_markdown::html::{Tag, Token, tokenize};

use super::{ObjectKind, Rendered, RichText, ViewBlock, ViewCell, ViewImage, ViewItem, ViewLine};
use crate::markdown::LinkContext;

/// One line of an outline and the lines nested under it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Node {
    label: String,
    children: Vec<Node>,
}

impl Node {
    fn leaf(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            children: Vec::new(),
        }
    }
}

/// The outline as indented lines, two spaces per level.
pub(super) fn lines(nodes: &[Node]) -> Vec<String> {
    fn walk(nodes: &[Node], depth: usize, out: &mut Vec<String>) {
        for node in nodes {
            out.push(format!("{}{}", "  ".repeat(depth), node.label));
            walk(&node.children, depth + 1, out);
        }
    }
    let mut out = Vec::new();
    walk(nodes, 0, &mut out);
    out
}

// Inline style flags, in the order their marks open.
const LINK: u16 = 1;
const STRONG: u16 = 1 << 1;
const EMPHASIS: u16 = 1 << 2;
const STRUCK: u16 = 1 << 3;
const INSERTED: u16 = 1 << 4;
const MARKED: u16 = 1 << 5;
const KEYBOARD: u16 = 1 << 6;
const CODE: u16 = 1 << 7;

/// The marks of each flag, opening and closing.
const MARKS: [(u16, &str, &str); 8] = [
    (LINK, "[", "]"),
    (STRONG, "**", "**"),
    (EMPHASIS, "_", "_"),
    (STRUCK, "~~", "~~"),
    (INSERTED, "+", "+"),
    (MARKED, "=", "="),
    (KEYBOARD, "<kbd>", "</kbd>"),
    (CODE, "`", "`"),
];

/// Visible text with its flags, character by character. `'\n'` is a line break; an atom (an
/// object such as math) is one unit whose text never collapses.
#[derive(Clone, Debug, Default)]
struct Spans {
    units: Vec<(Unit, u16)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Unit {
    Char(char),
    Atom(String),
}

impl Spans {
    /// Appends text in which every whitespace character, newlines included, is a space.
    fn text(&mut self, text: &str, flags: u16) {
        for c in text.chars() {
            let c = if c == '\n' || c == '\t' || c == '\r' {
                ' '
            } else {
                c
            };
            self.units.push((Unit::Char(c), flags));
        }
    }

    fn line_break(&mut self) {
        self.units.push((Unit::Char('\n'), 0));
    }

    fn atom(&mut self, atom: String) {
        self.units.push((Unit::Atom(atom), 0));
    }

    /// The canonical text: spaces collapsed as a browser shows them, none around line
    /// breaks or at the ends, and the marks of each run of equal flags around it.
    fn canonical(&self) -> String {
        let mut kept: Vec<(Unit, u16)> = Vec::with_capacity(self.units.len());
        for (unit, flags) in &self.units {
            match unit {
                Unit::Char(' ') => {
                    let after_space = kept
                        .last()
                        .is_none_or(|(last, _)| matches!(last, Unit::Char(' ' | '\n')));
                    if !after_space {
                        kept.push((Unit::Char(' '), *flags));
                    }
                }
                Unit::Char('\n') => {
                    while matches!(kept.last(), Some((Unit::Char(' '), _))) {
                        kept.pop();
                    }
                    kept.push((Unit::Char('\n'), 0));
                }
                unit => kept.push((unit.clone(), *flags)),
            }
        }
        while matches!(kept.last(), Some((Unit::Char(' ' | '\n'), _))) {
            kept.pop();
        }
        let start = kept
            .iter()
            .position(|(unit, _)| !matches!(unit, Unit::Char('\n')))
            .unwrap_or(kept.len());
        let kept = &kept[start..];
        let mut out = String::new();
        let mut open = 0u16;
        for (index, (unit, flags)) in kept.iter().enumerate() {
            // A space takes the flags both its neighbours share, so `**a b**` is one run
            // and a space at the edge of a link or an emphasis falls outside it.
            let flags = if *unit == Unit::Char(' ') {
                let before = index.checked_sub(1).and_then(|i| kept.get(i));
                let after = kept.get(index + 1);
                match (before, after) {
                    (Some((_, before)), Some((_, after))) => flags & before & after,
                    _ => 0,
                }
            } else {
                *flags
            };
            if flags != open {
                close_marks(&mut out, open);
                open_marks(&mut out, flags);
                open = flags;
            }
            match unit {
                Unit::Char('\n') => out.push('⏎'),
                Unit::Char(c) => out.push(*c),
                Unit::Atom(atom) => out.push_str(atom),
            }
        }
        close_marks(&mut out, open);
        out
    }

    /// Whether nothing but spaces and line breaks is visible.
    fn is_blank(&self) -> bool {
        self.units
            .iter()
            .all(|(unit, _)| matches!(unit, Unit::Char(' ' | '\n')))
    }
}

fn open_marks(out: &mut String, flags: u16) {
    for (flag, open, _) in MARKS {
        if flags & flag != 0 {
            out.push_str(open);
        }
    }
}

fn close_marks(out: &mut String, flags: u16) {
    for (flag, _, close) in MARKS.iter().rev() {
        if flags & flag != 0 {
            out.push_str(close);
        }
    }
}

/// TeX as the outline shows it: whitespace collapsed.
fn math_atom(tex: &str) -> String {
    format!("⟨{}⟩", tex.split_whitespace().collect::<Vec<_>>().join(" "))
}

/// A code block's lines.
fn code_node(code: &str) -> Node {
    let code = code
        .strip_prefix('\n')
        .unwrap_or(code)
        .trim_end_matches('\n');
    Node {
        label: "pre".to_owned(),
        children: code
            .lines()
            .map(|line| Node::leaf(format!("| {line}")))
            .collect(),
    }
}

/// An image inside a line of text.
fn image_atom(alt: &str) -> String {
    let alt = alt.trim();
    format!("⟨img {}⟩", if alt.is_empty() { "Image" } else { alt })
}

fn image_node(alt: &str) -> Node {
    let alt = alt.trim();
    Node::leaf(format!(
        "img {}",
        if alt.is_empty() { "Image" } else { alt }
    ))
}

// ---------------------------------------------------------------------------------------
// The model's outline.

/// The outline of a rendered document.
pub(super) fn model_outline(rendered: &Rendered) -> Vec<Node> {
    model_blocks(rendered.blocks())
}

fn model_blocks(blocks: &[ViewBlock]) -> Vec<Node> {
    let mut out = Vec::new();
    for block in blocks {
        model_block(block, &mut out);
    }
    out
}

fn model_block(block: &ViewBlock, out: &mut Vec<Node>) {
    let node = |label: &str, children| Node {
        label: label.to_owned(),
        children,
    };
    match block {
        ViewBlock::Text { role, text } => {
            let tag = match role {
                super::TextRole::Paragraph => "p".to_owned(),
                super::TextRole::Heading(level) => format!("h{level}"),
            };
            let text = model_spans(text);
            // An empty heading is kept (GitHub's margins leave its gap); an empty
            // paragraph is never drawn.
            if !text.is_blank() || matches!(role, super::TextRole::Heading(_)) {
                out.push(Node::leaf(format!("{tag} {}", text.canonical())));
            }
        }
        ViewBlock::Code { code, .. } => out.push(code_node(code)),
        ViewBlock::Math(math) => {
            let suffix = if math.image.is_some() {
                ""
            } else {
                " (as code)"
            };
            out.push(Node::leaf(format!("math {}{suffix}", math_atom(&math.tex))));
        }
        ViewBlock::Quote(blocks) => out.push(node("blockquote", model_blocks(blocks))),
        ViewBlock::Alert { kind, blocks, .. } => out.push(node(
            &format!("alert {}", kind.title().to_lowercase()),
            model_blocks(blocks),
        )),
        ViewBlock::List { items, .. } => {
            out.push(node("list", items.iter().map(model_item).collect()));
        }
        ViewBlock::Table(table) => {
            let row = |cells: &[ViewCell]| {
                let mut label = "tr |".to_owned();
                for cell in cells {
                    let text = match cell {
                        ViewCell::Text(text) => model_spans(text).canonical(),
                        ViewCell::Images(images) => image_cell(images),
                        ViewCell::Lines(lines) => lines_spans(lines).canonical(),
                    };
                    let _ = write!(label, " {text} |");
                }
                Node::leaf(label)
            };
            let mut rows = Vec::new();
            if !table.header.is_empty() {
                rows.push(row(&table.header));
            }
            rows.extend(table.rows.iter().map(|cells| row(cells)));
            out.push(node("table", rows));
        }
        ViewBlock::Rule => out.push(Node::leaf("hr")),
        ViewBlock::Footnotes(footnotes) => out.push(node(
            "footnotes",
            footnotes
                .iter()
                .map(|footnote| {
                    node(
                        &format!("fn {}", footnote.number),
                        model_blocks(&footnote.blocks),
                    )
                })
                .collect(),
        )),
        ViewBlock::Images(images) => out.extend(images.iter().map(|image| image_node(&image.alt))),
        ViewBlock::Lines(lines) => {
            out.push(Node::leaf(format!("p {}", lines_spans(lines).canonical())));
        }
        // Compared as the paragraph it is written as: the media box GitHub draws for a video
        // is not part of the outline.
        ViewBlock::Attachment(attachment) => model_block(
            &ViewBlock::Text {
                role: super::TextRole::Paragraph,
                text: attachment.text.clone(),
            },
            out,
        ),
        ViewBlock::Details {
            summary, blocks, ..
        } => {
            let mut children = vec![Node::leaf(format!(
                "summary {}",
                model_spans(summary).canonical()
            ))];
            children.extend(model_blocks(blocks));
            out.push(node("details", children));
        }
        ViewBlock::Aligned { blocks, .. } => {
            for block in blocks {
                model_block(block, out);
            }
        }
        ViewBlock::HeadingBlocks { level, blocks } => {
            out.push(node(&format!("h{level}"), model_blocks(blocks)));
        }
    }
}

fn model_item(item: &ViewItem) -> Node {
    let label = match item.marker {
        super::Marker::Task(lycoris_markdown::TaskState::Done, _) => "li [x]",
        super::Marker::Task(lycoris_markdown::TaskState::Open, _) => "li [ ]",
        _ => "li",
    };
    Node {
        label: label.to_owned(),
        children: model_blocks(&item.blocks),
    }
}

/// An image-only table cell: its images.
fn image_cell(images: &[ViewImage]) -> String {
    let mut spans = Spans::default();
    for image in images {
        spans.atom(image_atom(&image.alt));
        spans.text(" ", 0);
    }
    spans.canonical()
}

/// The paragraph [`ViewLine`]s were split from: each row of images as its atoms, each text
/// as its spans, a line break between lines.
fn lines_spans(lines: &[ViewLine]) -> Spans {
    let mut spans = Spans::default();
    for (index, line) in lines.iter().enumerate() {
        if index > 0 {
            spans.line_break();
        }
        match line {
            ViewLine::Images(images) => {
                for image in images {
                    spans.atom(image_atom(&image.alt));
                    spans.text(" ", 0);
                }
            }
            ViewLine::Text(text) => {
                let line = model_spans(text);
                spans.units.extend(line.units);
            }
        }
    }
    spans
}

fn model_spans(text: &RichText) -> Spans {
    let mut spans = Spans::default();
    let mut objects = text.objects.iter().peekable();
    let mut skip_to = 0;
    for (at, c) in text.text.char_indices() {
        if at < skip_to {
            continue;
        }
        if let Some(object) = objects.next_if(|object| object.at == at) {
            spans.atom(match &object.kind {
                ObjectKind::Math(math) => math_atom(&math.tex),
                ObjectKind::Script { text, superscript } => {
                    let mark = if *superscript { '^' } else { '_' };
                    format!("{mark}({})", text.trim())
                }
                ObjectKind::Image(image) => image_atom(&image.alt),
            });
            skip_to = at + object.len;
            continue;
        }
        if c == '\n' {
            spans.line_break();
            continue;
        }
        let mut flags = 0;
        if let Some(run) = text.runs.iter().find(|run| run.range.contains(&at)) {
            let style = run.style;
            for (on, flag) in [
                (style.strong, STRONG),
                (style.emphasis, EMPHASIS),
                (style.strikethrough, STRUCK),
                (style.inserted, INSERTED),
                (style.marked, MARKED),
                (style.keyboard, KEYBOARD),
                (style.code, CODE),
            ] {
                if on {
                    flags |= flag;
                }
            }
        }
        if text.links.iter().any(|link| link.range.contains(&at)) {
            flags |= LINK;
        }
        let mut buffer = [0; 4];
        spans.text(c.encode_utf8(&mut buffer), flags);
    }
    spans
}

// ---------------------------------------------------------------------------------------
// GitHub's outline.

/// The outline of GitHub's HTML for a body.
pub(super) fn github_outline(html: &str) -> Vec<Node> {
    let mut walker = Walker {
        stack: vec![Frame {
            name: String::new(),
            kind: Kind::Container {
                node: Node::leaf(""),
                pending: TextBuffer::default(),
            },
        }],
    };
    for token in tokenize(html) {
        match token {
            Token::Text(text) => walker.text(&text),
            Token::Start(tag) => walker.start(&tag),
            Token::End(name) => walker.end(&name),
        }
    }
    while walker.stack.len() > 1 {
        walker.pop();
    }
    match walker.stack.pop() {
        Some(Frame {
            kind: Kind::Container { mut node, pending },
            ..
        }) => {
            node.children.extend(pending.finish("p"));
            node.children
        }
        _ => Vec::new(),
    }
}

/// Elements that have no end tag.
const VOID: &[&str] = &[
    "br", "img", "input", "hr", "source", "meta", "wbr", "col", "area", "embed", "link",
];

/// Inline content of a paragraph-like block, and what decides whether it is a paragraph at
/// all: a paragraph of only images is images, one of only display math is math.
#[derive(Debug, Default)]
struct TextBuffer {
    spans: Spans,
    /// The same text without the images' alt texts.
    without_images: Spans,
    images: Vec<String>,
    display_math: Option<String>,
}

impl TextBuffer {
    fn finish(self, tag: &str) -> Vec<Node> {
        if self.without_images.is_blank() {
            if let Some(tex) = self.display_math {
                return vec![Node::leaf(format!("math {}", math_atom(&tex)))];
            }
            if !self.images.is_empty() {
                return self.images.iter().map(|alt| image_node(alt)).collect();
            }
        }
        if self.spans.is_blank() && tag == "p" {
            return Vec::new();
        }
        vec![Node::leaf(format!("{tag} {}", self.spans.canonical()))]
    }
}

struct Frame {
    name: String,
    kind: Kind,
}

enum Kind {
    /// A block holding blocks; loose inline content in it becomes paragraphs.
    Container {
        node: Node,
        pending: TextBuffer,
    },
    /// A paragraph, heading or summary.
    Text {
        tag: String,
        buffer: TextBuffer,
    },
    Pre {
        code: String,
    },
    Table {
        rows: Vec<Vec<String>>,
    },
    Row {
        cells: Vec<String>,
    },
    Cell {
        buffer: TextBuffer,
    },
    /// An inline style.
    Style(u16),
    /// `<sup>` or `<sub>`: plain text drawn smaller.
    Script {
        superscript: bool,
        text: String,
    },
    Math {
        display: bool,
        text: String,
    },
    /// Content a reader does not see (icons, anchors, screen-reader text).
    Skip,
    Transparent,
}

struct Walker {
    stack: Vec<Frame>,
}

impl Walker {
    fn skipping(&self) -> bool {
        self.stack
            .iter()
            .any(|frame| matches!(frame.kind, Kind::Skip))
    }

    fn flags(&self) -> u16 {
        self.stack.iter().fold(0, |flags, frame| match frame.kind {
            Kind::Style(flag) => flags | flag,
            _ => flags,
        })
    }

    /// The innermost frame that takes text.
    fn target(&mut self) -> Option<&mut Kind> {
        self.stack
            .iter_mut()
            .rev()
            .map(|frame| &mut frame.kind)
            .find(|kind| {
                matches!(
                    kind,
                    Kind::Container { .. }
                        | Kind::Text { .. }
                        | Kind::Pre { .. }
                        | Kind::Cell { .. }
                        | Kind::Script { .. }
                        | Kind::Math { .. }
                )
            })
    }

    fn buffer(&mut self) -> Option<&mut TextBuffer> {
        match self.target()? {
            Kind::Container { pending, .. } => Some(pending),
            Kind::Text { buffer, .. } | Kind::Cell { buffer } => Some(buffer),
            _ => None,
        }
    }

    fn text(&mut self, text: &str) {
        if self.skipping() {
            return;
        }
        // GitHub keeps a form feed in its HTML; a browser draws it as nothing.
        let without_form_feeds;
        let text = if text.contains('\u{c}') {
            without_form_feeds = text.replace('\u{c}', "");
            without_form_feeds.as_str()
        } else {
            text
        };
        let flags = self.flags();
        match self.target() {
            Some(Kind::Pre { code }) => code.push_str(text),
            Some(
                Kind::Script {
                    text: collected, ..
                }
                | Kind::Math {
                    text: collected, ..
                },
            ) => {
                collected.push_str(text);
            }
            Some(
                Kind::Container {
                    pending: buffer, ..
                }
                | Kind::Text { buffer, .. }
                | Kind::Cell { buffer },
            ) => {
                buffer.spans.text(text, flags);
                buffer.without_images.text(text, flags);
            }
            _ => {}
        }
    }

    fn atom(&mut self, atom: String) {
        if let Some(buffer) = self.buffer() {
            buffer.spans.atom(atom.clone());
            buffer.without_images.atom(atom);
        }
    }

    fn push(&mut self, tag: &Tag<'_>, kind: Kind) {
        self.stack.push(Frame {
            name: tag.name.clone(),
            kind,
        });
    }

    /// The nearest container's label.
    fn container_label(&self) -> Option<&str> {
        self.stack.iter().rev().find_map(|frame| match &frame.kind {
            Kind::Container { node, .. } => Some(node.label.as_str()),
            _ => None,
        })
    }

    fn start(&mut self, tag: &Tag<'_>) {
        let class = tag.attribute("class").unwrap_or_default();
        let has_class = |name: &str| class.split_whitespace().any(|c| c == name);
        let void = VOID.contains(&tag.name.as_str()) || tag.self_closing;
        if self.skipping() {
            if !void {
                self.push(tag, Kind::Transparent);
            }
            return;
        }
        let skip = matches!(
            tag.name.as_str(),
            "svg" | "clipboard-copy" | "button" | "template"
        ) || has_class("anchor")
            || has_class("sr-only")
            || has_class("markdown-alert-title")
            || has_class("data-footnote-backref")
            || has_class("js-render-enrichment-loader");
        if skip {
            if !void {
                self.push(tag, Kind::Skip);
            }
            return;
        }
        let container = |label: &str| Kind::Container {
            node: Node::leaf(label),
            pending: TextBuffer::default(),
        };
        match tag.name.as_str() {
            "br" => {
                if let Some(buffer) = self.buffer() {
                    buffer.spans.line_break();
                    buffer.without_images.line_break();
                }
            }
            "hr" => {
                self.flush();
                self.add_node(Node::leaf("hr"));
            }
            "img" => {
                let alt = tag.attribute("alt").unwrap_or_default().to_owned();
                if has_class("emoji") {
                    let flags = self.flags();
                    if let Some(buffer) = self.buffer() {
                        buffer.spans.text(&alt, flags);
                        buffer.without_images.text(&alt, flags);
                    }
                    return;
                }
                // An image inside a script is the script's; math holds no images.
                match self.target() {
                    Some(Kind::Script { text, .. }) => {
                        text.push_str(&image_atom(&alt));
                        return;
                    }
                    Some(Kind::Math { .. }) => return,
                    _ => {}
                }
                if let Some(buffer) = self.buffer() {
                    buffer.spans.atom(image_atom(&alt));
                    buffer.images.push(alt);
                }
            }
            "input" => {
                if tag.attribute("type") == Some("checkbox") {
                    let checked = tag.attribute("checked").is_some();
                    let item =
                        self.stack
                            .iter_mut()
                            .rev()
                            .find_map(|frame| match &mut frame.kind {
                                Kind::Container { node, .. } if node.label == "li" => Some(node),
                                _ => None,
                            });
                    if let Some(item) = item {
                        item.label = if checked { "li [x]" } else { "li [ ]" }.to_owned();
                    }
                }
            }
            _ if void => {}
            "p" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "summary" => {
                self.flush();
                let tag_name = if tag.name == "summary" {
                    "summary".to_owned()
                } else {
                    tag.name.clone()
                };
                self.push(
                    tag,
                    Kind::Text {
                        tag: tag_name,
                        buffer: TextBuffer::default(),
                    },
                );
            }
            "pre" => {
                self.flush();
                self.push(
                    tag,
                    Kind::Pre {
                        code: String::new(),
                    },
                );
            }
            "ul" | "ol" => {
                self.flush();
                if self.container_label() == Some("footnotes") {
                    self.push(tag, Kind::Transparent);
                } else {
                    self.push(tag, container("list"));
                }
            }
            "li" => {
                self.flush();
                let label = if self.container_label() == Some("footnotes") {
                    let number = self.footnote_count() + 1;
                    format!("fn {number}")
                } else {
                    "li".to_owned()
                };
                self.push(tag, container(&label));
            }
            "blockquote" => {
                self.flush();
                self.push(tag, container("blockquote"));
            }
            "details" => {
                self.flush();
                self.push(tag, container("details"));
            }
            "section" if has_class("footnotes") => {
                self.flush();
                self.push(tag, container("footnotes"));
            }
            "div" if has_class("markdown-alert") => {
                self.flush();
                let kind = class
                    .split_whitespace()
                    .find_map(|c| c.strip_prefix("markdown-alert-"))
                    .unwrap_or("note")
                    .to_owned();
                self.push(tag, container(&format!("alert {kind}")));
            }
            "table" => {
                self.flush();
                self.push(tag, Kind::Table { rows: Vec::new() });
            }
            "tr" => self.push(tag, Kind::Row { cells: Vec::new() }),
            "td" | "th" => self.push(
                tag,
                Kind::Cell {
                    buffer: TextBuffer::default(),
                },
            ),
            "strong" | "b" => self.push(tag, Kind::Style(STRONG)),
            "em" | "i" | "var" => self.push(tag, Kind::Style(EMPHASIS)),
            "del" | "s" | "strike" => self.push(tag, Kind::Style(STRUCK)),
            "ins" => self.push(tag, Kind::Style(INSERTED)),
            "mark" => self.push(tag, Kind::Style(MARKED)),
            "kbd" => self.push(tag, Kind::Style(KEYBOARD)),
            "code" | "tt" | "samp" => self.push(tag, Kind::Style(CODE)),
            "a" if tag.attribute("href").is_some() => self.push(tag, Kind::Style(LINK)),
            "sup" | "sub" => self.push(
                tag,
                Kind::Script {
                    superscript: tag.name == "sup",
                    text: String::new(),
                },
            ),
            "math-renderer" => self.push(
                tag,
                Kind::Math {
                    display: has_class("js-display-math"),
                    text: String::new(),
                },
            ),
            "q" => {
                self.push(tag, Kind::Transparent);
                self.text("“");
            }
            // A `<div>` is a block: the text before, inside and after it are separate
            // lines (bots lay out findings as one `<div>` per line).
            "div" => {
                self.flush();
                self.push(tag, Kind::Transparent);
            }
            _ => self.push(tag, Kind::Transparent),
        }
    }

    /// How many footnotes the innermost footnotes section holds so far.
    fn footnote_count(&self) -> usize {
        self.stack
            .iter()
            .rev()
            .find_map(|frame| match &frame.kind {
                Kind::Container { node, .. } if node.label == "footnotes" => {
                    Some(node.children.len())
                }
                _ => None,
            })
            .unwrap_or(0)
    }

    fn end(&mut self, name: &str) {
        let Some(depth) = self.stack.iter().rposition(|frame| frame.name == name) else {
            return;
        };
        if depth == 0 {
            return;
        }
        while self.stack.len() > depth {
            self.pop();
        }
    }

    /// Turns the nearest container's loose inline content into a paragraph. A block starting
    /// inside a heading stays in it (the HTML parser does not end a heading there), so the
    /// heading becomes a container whose text so far is its first paragraph.
    fn flush(&mut self) {
        if let Some(kind) = self.target()
            && let Kind::Text { tag, buffer } = kind
            && tag.len() == 2
            && tag.starts_with('h')
        {
            let heading = Kind::Container {
                node: Node {
                    label: std::mem::take(tag),
                    children: Vec::new(),
                },
                pending: std::mem::take(buffer),
            };
            *kind = heading;
        }
        if let Some(Kind::Container { node, pending }) = self.target() {
            let pending = std::mem::take(pending);
            node.children.extend(pending.finish("p"));
        }
    }

    fn add_node(&mut self, child: Node) {
        let container = self
            .stack
            .iter_mut()
            .rev()
            .find_map(|frame| match &mut frame.kind {
                Kind::Container { node, .. } => Some(node),
                _ => None,
            });
        if let Some(container) = container {
            container.children.push(child);
        }
    }

    fn pop(&mut self) {
        let Some(frame) = self.stack.pop() else {
            return;
        };
        if frame.name == "q" {
            self.text("”");
        }
        if frame.name == "div" {
            self.flush();
        }
        match frame.kind {
            Kind::Container { mut node, pending } => {
                node.children.extend(pending.finish("p"));
                self.flush();
                self.add_node(node);
            }
            Kind::Text { tag, buffer } => {
                for node in buffer.finish(&tag) {
                    self.add_node(node);
                }
            }
            Kind::Pre { code } => self.add_node(code_node(&code)),
            Kind::Table { rows } => self.add_node(Node {
                label: "table".to_owned(),
                children: rows
                    .into_iter()
                    .map(|cells| {
                        let mut label = "tr |".to_owned();
                        for cell in cells {
                            let _ = write!(label, " {cell} |");
                        }
                        Node::leaf(label)
                    })
                    .collect(),
            }),
            Kind::Row { cells } => {
                if let Some(Frame {
                    kind: Kind::Table { rows },
                    ..
                }) = self
                    .stack
                    .iter_mut()
                    .rev()
                    .find(|frame| matches!(frame.kind, Kind::Table { .. }))
                {
                    rows.push(cells);
                }
            }
            Kind::Cell { buffer } => {
                let text = buffer.spans.canonical();
                if let Some(Frame {
                    kind: Kind::Row { cells },
                    ..
                }) = self
                    .stack
                    .iter_mut()
                    .rev()
                    .find(|frame| matches!(frame.kind, Kind::Row { .. }))
                {
                    cells.push(text);
                }
            }
            Kind::Script { superscript, text } => {
                let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
                let only_images = text.contains("⟨img")
                    && text.split('⟩').all(|part| {
                        part.trim().is_empty() || part.trim_start().starts_with("⟨img")
                    });
                if only_images {
                    // A script of images draws the images (a status badge in `<sup>`).
                    self.atom(text);
                } else if !text.is_empty() {
                    let mark = if superscript { '^' } else { '_' };
                    self.atom(format!("{mark}({text})"));
                }
            }
            Kind::Math { display, text } => {
                let tex = strip_math_delimiters(&text);
                let at_block_level = matches!(self.target(), Some(Kind::Container { .. }));
                if display && at_block_level {
                    self.flush();
                    self.add_node(Node::leaf(format!("math {}", math_atom(tex))));
                } else if display {
                    if let Some(buffer) = self.buffer() {
                        buffer.display_math = Some(tex.to_owned());
                    }
                } else {
                    self.atom(math_atom(tex));
                }
            }
            Kind::Style(_) | Kind::Skip | Kind::Transparent => {}
        }
    }
}

/// The TeX inside `$…$` or `$$…$$` as GitHub writes it into a `<math-renderer>`.
fn strip_math_delimiters(text: &str) -> &str {
    let text = text.trim();
    for delimiter in ["$$", "$"] {
        if let Some(inner) = text
            .strip_prefix(delimiter)
            .and_then(|rest| rest.strip_suffix(delimiter))
        {
            return inner;
        }
    }
    text
}

// ---------------------------------------------------------------------------------------
// Comparing.

/// The lines that differ between GitHub's outline (`-`) and the model's (`+`), with no
/// context: empty when they agree.
pub(super) fn differences(github: &[String], model: &[String]) -> Vec<String> {
    let (n, m) = (github.len(), model.len());
    // Longest common subsequence, filled from the end.
    let mut table = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            table[i][j] = if github[i] == model[j] {
                table[i + 1][j + 1] + 1
            } else {
                table[i + 1][j].max(table[i][j + 1])
            };
        }
    }
    let (mut i, mut j) = (0, 0);
    let mut out = Vec::new();
    while i < n || j < m {
        if i < n && j < m && github[i] == model[j] {
            i += 1;
            j += 1;
        } else if j < m && (i == n || table[i][j + 1] >= table[i + 1][j]) {
            out.push(format!("+ {}", model[j]));
            j += 1;
        } else {
            out.push(format!("- {}", github[i]));
            i += 1;
        }
    }
    out
}

/// The differences between GitHub's HTML for `body` and this model of it.
pub(super) fn compare(
    body: &str,
    html: &str,
    context: &LinkContext,
    clone: Option<&lycoris_git::Repository>,
) -> Vec<String> {
    let mut document = lycoris_markdown::parse_unverified(body);
    crate::markdown::commits::verify(&mut document, context, clone);
    let rendered = Rendered::new(&document, context);
    differences(
        &lines(&github_outline(html)),
        &lines(&model_outline(&rendered)),
    )
}

/// Compares every body in a JSON-lines dump (one pull request or issue per line, with
/// `number`, `body`, `bodyHTML`, and `comments.nodes` and `reviews.nodes` holding the same
/// fields, as the GraphQL API returns them) and writes a report of every difference.
/// Commit hashes are looked up in `clone` when there is one, as the app does with a clone
/// open. Returns how many bodies were compared and how many agreed.
pub(super) fn corpus_report(
    dump: &str,
    context: &LinkContext,
    clone: Option<&lycoris_git::Repository>,
    report: &mut String,
) -> (usize, usize) {
    let mut compared = 0;
    let mut agreed = 0;
    for line in dump.lines() {
        let Ok(record) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let number = record["number"].as_u64().unwrap_or(0);
        let mut bodies = vec![("body".to_owned(), &record)];
        for (field, name) in [("comments", "comment"), ("reviews", "review")] {
            if let Some(nodes) = record[field]["nodes"].as_array() {
                for (index, node) in nodes.iter().enumerate() {
                    bodies.push((format!("{name} {index}"), node));
                    if let Some(inner) = node["comments"]["nodes"].as_array() {
                        for (inner_index, inner_node) in inner.iter().enumerate() {
                            bodies.push((
                                format!("{name} {index} comment {inner_index}"),
                                inner_node,
                            ));
                        }
                    }
                }
            }
        }
        for (what, value) in bodies {
            let (Some(body), Some(html)) = (value["body"].as_str(), value["bodyHTML"].as_str())
            else {
                continue;
            };
            if body.trim().is_empty() {
                continue;
            }
            compared += 1;
            let found = compare(body, html, context, clone);
            if found.is_empty() {
                agreed += 1;
            } else {
                let _ = writeln!(report, "## #{number} {what}");
                for difference in found {
                    let _ = writeln!(report, "{difference}");
                }
                report.push('\n');
            }
        }
    }
    (compared, agreed)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn fixtures() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/markdown")
    }

    /// Whether `LYCORIS_UPDATE_ORACLE=1` asks to rewrite the expected differences.
    #[expect(
        clippy::disallowed_methods,
        reason = "updating goldens is the caller's choice"
    )]
    fn updating() -> bool {
        std::env::var_os("LYCORIS_UPDATE_ORACLE").is_some_and(|value| value == "1")
    }

    /// Compares one fixture with GitHub's rendering of it, against the committed list of
    /// differences that remain.
    fn check(name: &str, context: &LinkContext) {
        let dir = fixtures();
        let body = std::fs::read_to_string(dir.join(format!("{name}.md"))).unwrap();
        let html = std::fs::read_to_string(dir.join(format!("{name}.html"))).unwrap();
        let mut found = compare(&body, &html, context, None).join("\n");
        if !found.is_empty() {
            found.push('\n');
        }
        let expected_path = dir.join(format!("{name}.oracle"));
        if updating() {
            std::fs::write(&expected_path, &found).unwrap();
            return;
        }
        let expected = std::fs::read_to_string(&expected_path).unwrap_or_default();
        assert_eq!(
            found, expected,
            "{name}: the differences from GitHub's rendering changed (`-` GitHub, `+` model); \
             rerun with LYCORIS_UPDATE_ORACLE=1 once each one is understood"
        );
    }

    fn paperkit() -> LinkContext {
        LinkContext::new("github.com", "acme", "paperkit")
    }

    /// A pull request body with headings, lists, inline code and long lines in code blocks.
    #[test]
    fn a_pull_request_with_code_blocks_matches_github() {
        check("cui-181", &LinkContext::new("github.com", "acme", "cui"));
    }

    /// A pull request body with tables, task lists, emphasis and a generated summary below
    /// hidden comments.
    #[test]
    fn a_pull_request_with_tables_and_tasks_matches_github() {
        check("paperkit-4142", &paperkit());
    }

    /// Every GitHub Flavored Markdown feature, the HTML GitHub allows, and its autolinks.
    #[test]
    fn the_gfm_fixture_matches_github() {
        check("gfm", &paperkit());
    }

    /// Where dollar signs start and end math, by GitHub's rules.
    #[test]
    fn the_math_fixture_matches_github() {
        check("math", &paperkit());
    }

    /// The fixtures reduce to whole outlines, so agreeing means something.
    #[test]
    fn fixture_outlines_hold_every_block() {
        let html = std::fs::read_to_string(fixtures().join("cui-181.html")).unwrap();
        let outline = lines(&github_outline(&html));
        for expected in [
            "h2 What and why",
            "list",
            "  li",
            "    p `9af661e` moves the log view's private `cui__utf8_cut` from `cui_tools.c` \
             next to the other UTF-8 helpers in `cui_core.c`, so the tooltip can share it. No \
             behavior change.",
            "pre",
            "  | Author:       AI agent",
        ] {
            assert!(
                outline.iter().any(|line| line == expected),
                "{expected:?} in {outline:#?}"
            );
        }
        assert!(outline.len() > 40, "{outline:#?}");
    }

    #[test]
    fn canonical_text_collapses_spaces_and_marks_runs_in_one_order() {
        let mut spans = Spans::default();
        spans.text("  a \n ", 0);
        spans.text("b c", STRONG | LINK);
        spans.line_break();
        spans.text(" d  ", EMPHASIS);
        spans.atom(math_atom(" x  ^2 "));
        assert_eq!(spans.canonical(), "a [**b c**]⏎_d_ ⟨x ^2⟩");
    }

    #[test]
    fn differences_list_only_changed_lines() {
        let a: Vec<String> = ["p a", "p b", "p c"].map(String::from).to_vec();
        let b: Vec<String> = ["p a", "p B", "p c", "hr"].map(String::from).to_vec();
        assert_eq!(differences(&a, &b), ["+ p B", "- p b", "+ hr"]);
        assert_eq!(differences(&a, &a), Vec::<String>::new());
    }

    /// Runs the comparison over a dump of a repository's bodies: point
    /// `LYCORIS_ORACLE_CORPUS` at the JSON lines and `LYCORIS_ORACLE_REPORT` at where the
    /// report goes; `LYCORIS_ORACLE_REPO` is `owner/name` (`acme/paperkit` if unset).
    /// `LYCORIS_ORACLE_CLONE`, a local clone of that repository, checks commit hashes the way
    /// the app does with the clone open; without it the offline rule decides.
    #[test]
    #[ignore = "needs a corpus dump downloaded from GitHub"]
    #[expect(
        clippy::disallowed_methods,
        reason = "the corpus location is the caller's choice"
    )]
    fn corpus() {
        let corpus = std::env::var("LYCORIS_ORACLE_CORPUS").expect("LYCORIS_ORACLE_CORPUS");
        let out = std::env::var("LYCORIS_ORACLE_REPORT").expect("LYCORIS_ORACLE_REPORT");
        let repo =
            std::env::var("LYCORIS_ORACLE_REPO").unwrap_or_else(|_| "acme/paperkit".to_owned());
        let (owner, name) = repo.split_once('/').expect("owner/name");
        let context = LinkContext::new("github.com", owner, name);
        let clone = std::env::var_os("LYCORIS_ORACLE_CLONE")
            .map(|path| lycoris_git::Repository::discover(std::path::Path::new(&path)).unwrap());
        let mut report = String::new();
        let mut totals = (0, 0);
        for path in corpus.split(',') {
            let dump = std::fs::read_to_string(path).unwrap();
            let (compared, agreed) = corpus_report(&dump, &context, clone.as_ref(), &mut report);
            totals.0 += compared;
            totals.1 += agreed;
        }
        let summary = format!("{} bodies compared, {} identical\n\n", totals.0, totals.1);
        std::fs::write(&out, summary.clone() + &report).unwrap();
        println!("{summary}");
    }
}
