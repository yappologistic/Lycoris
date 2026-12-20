//! Raw HTML between Markdown blocks: the elements GitHub keeps (`<details>`, `<p align>`,
//! `<table>`, lists, headings, `<pre>`, `<blockquote>`, `<hr>`) become blocks, Markdown
//! written between their tags lands inside them, and inline tags and text become
//! paragraphs.
//!
//! A pull request body often wraps Markdown in HTML:
//!
//! ```text
//! <details><summary>Logs</summary>
//!
//! **Markdown** here
//!
//! </details>
//! ```
//!
//! comrak sees two HTML blocks around a paragraph. [`BlockAssembler`] receives a
//! container's children in order (Markdown blocks and the tokens of each HTML block) and
//! keeps a stack of open HTML elements, so the paragraph lands inside the details. Elements
//! still open when the container ends are closed, as a browser does; end tags with nothing
//! to close are ignored. Elements nest at most [`MAX_DEPTH`] deep, counted from the top
//! of the document: a start tag at the limit opens nothing.

use crate::{
    document::{
        Alignment, Block, Cell, CodeBlock, Details, Inline, List, ListItem, MAX_DEPTH, Table,
    },
    html::{Tag, Token},
    inline::{InlineBuilder, ParagraphContent, Scope, alignment, plain_text},
};

/// Builds a container's blocks from Markdown blocks and HTML tokens.
#[derive(Debug)]
pub(crate) struct BlockAssembler {
    /// Open elements; the first is the container itself and is never popped.
    frames: Vec<Frame>,
    /// How deep the container's own blocks sit in the document ([`MAX_DEPTH`]).
    depth: usize,
}

#[derive(Debug)]
struct Frame {
    kind: Kind,
    /// The element's `align`, which wraps its result in [`Block::Aligned`].
    align: Option<Alignment>,
    blocks: Vec<Block>,
    /// How deep [`Self::blocks`] sit in the document; their inline content sits one deeper.
    depth: usize,
    /// Inline content not yet ended by a block boundary.
    inline: InlineBuilder,
}

#[derive(Debug)]
enum Kind {
    /// The Markdown container.
    Root,
    /// `<div>` without alignment: its content belongs to the parent.
    Transparent,
    /// `<p>`.
    Paragraph,
    /// `<div align>`: a block of aligned content, not ended by the blocks inside it.
    AlignedDiv,
    Heading(u8),
    Quote,
    Details {
        open: bool,
        summary: Vec<Inline>,
    },
    Summary,
    List {
        start: Option<u64>,
        items: Vec<ListItem>,
    },
    Item,
    Table {
        rows: Vec<Row>,
    },
    Row(Row),
    Cell {
        header: bool,
        align: Alignment,
    },
    /// `<pre>`: its text, kept exactly.
    Pre {
        language: Option<String>,
        code: String,
    },
}

/// A row of an HTML table while it is built.
#[derive(Debug, Default)]
struct Row {
    cells: Vec<(Cell, bool, Alignment)>,
}

impl Kind {
    /// The element name that ends this frame.
    fn closed_by(&self, name: &str) -> bool {
        match self {
            Self::Root => false,
            Self::Transparent | Self::AlignedDiv => name == "div",
            Self::Paragraph => name == "p",
            Self::Heading(level) => name.strip_prefix('h') == Some(&level.to_string()),
            Self::Quote => name == "blockquote",
            Self::Details { .. } => name == "details",
            Self::Summary => name == "summary",
            Self::List { start, .. } => name == if start.is_some() { "ol" } else { "ul" },
            Self::Item => name == "li",
            Self::Table { .. } => name == "table",
            Self::Row(_) => name == "tr",
            Self::Cell { header, .. } => name == if *header { "th" } else { "td" },
            Self::Pre { .. } => name == "pre",
        }
    }
}

impl Frame {
    fn new(kind: Kind, align: Option<Alignment>, depth: usize) -> Self {
        Self {
            kind,
            align,
            blocks: Vec::new(),
            depth,
            inline: InlineBuilder::for_html(Scope::Text, depth + 1),
        }
    }

    /// Takes the pending inline content, leaving an empty builder.
    fn take_inline(&mut self) -> InlineBuilder {
        std::mem::replace(
            &mut self.inline,
            InlineBuilder::for_html(Scope::Text, self.depth + 1),
        )
    }

    /// Ends the pending inline content as a paragraph (nothing when it is blank).
    fn flush(&mut self) {
        let inline = self.take_inline();
        if inline.is_blank() {
            return;
        }
        match inline.finish_paragraph() {
            ParagraphContent::Inlines(content) => self.blocks.push(Block::Paragraph(content)),
            ParagraphContent::DisplayMath(tex) => self.blocks.push(Block::Math(tex)),
        }
    }
}

impl BlockAssembler {
    /// An assembler for a container whose blocks sit `depth` levels deep ([`MAX_DEPTH`]).
    pub(crate) fn new(depth: usize) -> Self {
        Self {
            frames: vec![Frame::new(Kind::Root, None, depth)],
            depth,
        }
    }

    /// How deep a block added now sits in the document: the container's depth plus the
    /// levels each open element adds (one, or two for an aligned container).
    pub(crate) fn depth(&self) -> usize {
        self.frames.last().map_or(self.depth, |frame| frame.depth)
    }

    #[expect(
        clippy::indexing_slicing,
        reason = "never empty: the root is pushed back above"
    )]
    fn top(&mut self) -> &mut Frame {
        if self.frames.is_empty() {
            debug_assert!(false, "the root frame is never popped");
            self.frames.push(Frame::new(Kind::Root, None, self.depth));
        }
        let last = self.frames.len() - 1;
        &mut self.frames[last]
    }

    /// Adds a Markdown block where the open HTML elements put it.
    pub(crate) fn block(&mut self, block: Block) {
        let top = self.top();
        if let Kind::Pre { code, .. } = &mut top.kind {
            code.push_str(&plain_text(&flatten(&[block])));
        } else {
            top.flush();
            top.blocks.push(block);
        }
    }

    /// Adds the tokens of a raw HTML block.
    pub(crate) fn html(&mut self, tokens: &[Token<'_>]) {
        for token in tokens {
            self.token(token);
        }
        // A raw HTML block ends at a blank line, which also ends a paragraph of its text.
        self.end_text();
    }

    /// Adds the tokens of an HTML tag met inside a Markdown paragraph that a block tag has
    /// already ended ([`crate::inline::paragraph_before`]); the text between such tags comes
    /// in through [`Self::markdown_inline`], and [`Self::end_text`] ends the paragraph.
    pub(crate) fn paragraph_tokens(&mut self, tokens: &[Token<'_>]) {
        for token in tokens {
            self.token(token);
        }
    }

    /// Adds Markdown inline content where the open elements put it: `push` adds it to the
    /// inline content, or inside `<pre>` its plain text joins the code.
    pub(crate) fn markdown_inline(&mut self, push: impl FnOnce(&mut InlineBuilder)) {
        let top = self.top();
        if let Kind::Pre { code, .. } = &mut top.kind {
            let mut builder = InlineBuilder::new(Scope::Link, top.depth + 1);
            push(&mut builder);
            code.push_str(&plain_text(&builder.finish()));
        } else {
            push(&mut top.inline);
        }
    }

    /// Ends the pending text as a paragraph, unless the open element keeps inline content
    /// across blocks (a summary, heading, cell or `<pre>`).
    pub(crate) fn end_text(&mut self) {
        let top = self.top();
        if !matches!(
            top.kind,
            Kind::Summary | Kind::Heading(_) | Kind::Cell { .. } | Kind::Pre { .. }
        ) {
            top.flush();
        }
    }

    fn token(&mut self, token: &Token<'_>) {
        if let Kind::Pre { code, .. } = &mut self.top().kind {
            match token {
                Token::Text(text) => {
                    code.push_str(text);
                    return;
                }
                Token::End(name) if name == "pre" => {}
                _ => return,
            }
        }
        match token {
            Token::Start(tag) => self.start(tag),
            Token::End(name) => self.end(name),
            Token::Text(_) => self.inline_token(token),
        }
    }

    fn start(&mut self, tag: &Tag<'_>) {
        let align = alignment(tag);
        let kind = match tag.name.as_str() {
            "div" if align.is_none() => Kind::Transparent,
            "div" => Kind::AlignedDiv,
            "p" => Kind::Paragraph,
            "blockquote" => Kind::Quote,
            "details" => Kind::Details {
                open: tag.attribute("open").is_some(),
                summary: Vec::new(),
            },
            "summary" => Kind::Summary,
            "ul" => Kind::List {
                start: None,
                items: Vec::new(),
            },
            "ol" => Kind::List {
                start: Some(
                    tag.attribute("start")
                        .and_then(|start| start.trim().parse().ok())
                        .unwrap_or(1),
                ),
                items: Vec::new(),
            },
            "li" => Kind::Item,
            "table" => Kind::Table { rows: Vec::new() },
            "tr" => Kind::Row(Row::default()),
            "td" | "th" => Kind::Cell {
                header: tag.name == "th",
                align: align.unwrap_or(Alignment::None),
            },
            "pre" => Kind::Pre {
                language: tag.attribute("lang").map(str::to_owned),
                code: String::new(),
            },
            "hr" => {
                self.close_open_text(false);
                let top = self.top();
                top.flush();
                top.blocks.push(Block::Rule);
                return;
            }
            name => match heading_level(name) {
                Some(level) => Kind::Heading(level),
                None => return self.inline_token(&Token::Start(tag.clone())),
            },
        };
        let align = match kind {
            Kind::Cell { .. } => None,
            _ => align,
        };
        // An aligned container takes two levels: the `Aligned` block, then the container's
        // own block inside it (`<blockquote align>` is `Aligned { [Quote(..)] }`). The other
        // kinds hand their blocks to the `Aligned` block directly.
        let levels = if align.is_some()
            && !matches!(
                kind,
                Kind::Transparent | Kind::Paragraph | Kind::AlignedDiv | Kind::Item
            ) {
            2
        } else {
            1
        };
        // At the depth limit the element is unwrapped: its content joins the open one.
        if self.depth() + levels > MAX_DEPTH {
            return;
        }
        if !matches!(
            kind,
            Kind::Cell { .. } | Kind::Row(_) | Kind::Item | Kind::Summary
        ) {
            self.close_open_text(matches!(kind, Kind::Heading(_)));
        }
        self.top().flush();
        let depth = self.depth() + levels;
        self.frames.push(Frame::new(kind, align, depth));
    }

    /// Ends an open paragraph before a block starts, as the HTML parser ends a `<p>` at a
    /// `<div>`, and an open heading before another heading. Any other block stays inside a
    /// heading (`<h6><details>…</details></h6>`), as it does on GitHub.
    fn close_open_text(&mut self, heading_starts: bool) {
        while self.frames.len() > 1
            && matches!(
                self.frames.last().map(|frame| &frame.kind),
                Some(Kind::Paragraph)
            )
        {
            self.close_top();
        }
        if heading_starts
            && self.frames.len() > 1
            && matches!(
                self.frames.last().map(|frame| &frame.kind),
                Some(Kind::Heading(_))
            )
        {
            self.close_top();
        }
    }

    fn end(&mut self, name: &str) {
        let Some(index) = self.frames.iter().rposition(|f| f.kind.closed_by(name)) else {
            // `</p>` with no open paragraph, or an inline end tag.
            return self.inline_token(&Token::End(name.to_owned()));
        };
        while self.frames.len() > index {
            self.close_top();
        }
    }

    fn inline_token(&mut self, token: &Token<'_>) {
        self.top().inline.token(token);
    }

    /// Closes the innermost element into its parent.
    fn close_top(&mut self) {
        if self.frames.len() < 2 {
            return;
        }
        let Some(mut frame) = self.frames.pop() else {
            return;
        };
        // A heading that holds more than text keeps its blocks.
        let holds_blocks = matches!(frame.kind, Kind::Heading(_))
            && frame
                .blocks
                .iter()
                .any(|block| !matches!(block, Block::Paragraph(_)));
        let inline_only = !holds_blocks
            && matches!(
                frame.kind,
                Kind::Summary | Kind::Heading(_) | Kind::Cell { .. }
            );
        if !inline_only {
            frame.flush();
        }
        let inline = frame.take_inline();
        let mut produced = Vec::new();
        match frame.kind {
            Kind::Root => {}
            Kind::Transparent | Kind::Paragraph | Kind::AlignedDiv | Kind::Item => {
                produced = frame.blocks;
            }
            Kind::Heading(level) if holds_blocks => produced.push(Block::HeadingBlocks {
                level,
                blocks: frame.blocks,
            }),
            Kind::Heading(level) => {
                let mut content = flatten(&frame.blocks);
                content.extend(inline.finish());
                // An empty heading stays, as on GitHub, where its margins leave a gap; only
                // its blank text goes.
                let blank = content
                    .iter()
                    .all(|inline| matches!(inline, Inline::Text(text) if text.trim().is_empty()));
                if blank {
                    content.clear();
                }
                produced.push(Block::Heading { level, content });
            }
            Kind::Quote => produced.push(Block::Quote(frame.blocks)),
            Kind::Details { open, summary } => produced.push(Block::Details(Details {
                open,
                summary,
                blocks: frame.blocks,
            })),
            Kind::Summary => {
                let mut content = flatten(&frame.blocks);
                content.extend(inline.finish());
                if let Some(Kind::Details { summary, .. }) =
                    self.frames.last_mut().map(|f| &mut f.kind)
                {
                    *summary = content;
                } else {
                    produced.push(Block::Paragraph(content));
                }
            }
            Kind::List { start, items } => produced.push(Block::List(List {
                start,
                tight: true,
                items,
            })),
            Kind::Table { rows } => produced.push(Block::Table(table(rows))),
            Kind::Row(row) => {
                if let Some(Kind::Table { rows }) = self.frames.last_mut().map(|f| &mut f.kind) {
                    rows.push(row);
                }
            }
            Kind::Cell { header, align } => {
                let mut content = flatten(&frame.blocks);
                content.extend(inline.finish());
                match self.frames.last_mut().map(|f| &mut f.kind) {
                    Some(Kind::Row(row)) => row.cells.push((content, header, align)),
                    // A cell outside a row (`<table><td>`): it starts one.
                    Some(Kind::Table { rows }) => rows.push(Row {
                        cells: vec![(content, header, align)],
                    }),
                    _ => produced.push(Block::Paragraph(content)),
                }
            }
            Kind::Pre { language, code } => produced.push(Block::Code(CodeBlock {
                language,
                code: code
                    .strip_prefix('\n')
                    .unwrap_or(&code)
                    .trim_end_matches('\n')
                    .to_owned(),
            })),
        }
        if let Some(alignment) = frame.align
            && !produced.is_empty()
        {
            produced = vec![Block::Aligned {
                alignment,
                blocks: produced,
            }];
        }
        let Some(parent) = self.frames.last_mut() else {
            return;
        };
        match &mut parent.kind {
            Kind::List { items, .. } => {
                if !produced.is_empty() {
                    items.push(ListItem {
                        task: None,
                        task_offset: None,
                        blocks: produced,
                    });
                }
            }
            _ => parent.blocks.extend(produced),
        }
    }

    /// Closes everything still open and returns the container's blocks.
    pub(crate) fn finish(mut self) -> Vec<Block> {
        while self.frames.len() > 1 {
            self.close_top();
        }
        let Some(mut root) = self.frames.pop() else {
            return Vec::new();
        };
        root.flush();
        root.blocks
    }
}

fn heading_level(name: &str) -> Option<u8> {
    let level = name.strip_prefix('h')?.parse::<u8>().ok()?;
    (1..=6).contains(&level).then_some(level)
}

/// An HTML table from its rows: the first row is the header when every cell in it is a
/// `<th>`; columns take the alignment of the first row's cells; short rows are padded.
fn table(rows: Vec<Row>) -> Table {
    let columns = rows.iter().map(|row| row.cells.len()).max().unwrap_or(0);
    let alignments: Vec<Alignment> = (0..columns)
        .map(|column| {
            rows.first()
                .and_then(|row| row.cells.get(column))
                .map_or(Alignment::None, |(_, _, align)| *align)
        })
        .collect();
    let mut rows = rows.into_iter();
    let mut header = Vec::new();
    let mut body = Vec::new();
    if let Some(first) = rows.next() {
        let is_header = !first.cells.is_empty() && first.cells.iter().all(|(_, th, _)| *th);
        let mut cells: Vec<Cell> = first.cells.into_iter().map(|(cell, ..)| cell).collect();
        cells.resize_with(columns, Vec::new);
        if is_header {
            header = cells;
        } else {
            body.push(cells);
        }
    }
    for row in rows {
        let mut cells: Vec<Cell> = row.cells.into_iter().map(|(cell, ..)| cell).collect();
        cells.resize_with(columns, Vec::new);
        body.push(cells);
    }
    Table {
        alignments,
        header,
        rows: body,
    }
}

/// Blocks as inline content, for places that hold only inline content (a table cell, a
/// summary, a heading): paragraphs and other blocks one per line, nothing dropped.
pub(crate) fn flatten(blocks: &[Block]) -> Vec<Inline> {
    let mut out = Vec::new();
    for block in blocks {
        let start = out.len();
        match block {
            Block::Paragraph(content) | Block::Heading { content, .. } => {
                out.extend(content.iter().cloned());
            }
            Block::Code(code) => out.push(Inline::Code(code.code.clone())),
            Block::Math(tex) => out.push(Inline::Math {
                tex: tex.clone(),
                display: true,
            }),
            Block::Quote(blocks)
            | Block::Aligned { blocks, .. }
            | Block::HeadingBlocks { blocks, .. } => out.extend(flatten(blocks)),
            Block::Alert(alert) => out.extend(flatten(&alert.blocks)),
            Block::Details(details) => {
                out.extend(details.summary.iter().cloned());
                out.extend(flatten(&details.blocks));
            }
            Block::List(list) => {
                for item in &list.items {
                    if out.len() > start {
                        out.push(Inline::LineBreak);
                    }
                    out.extend(flatten(&item.blocks));
                }
            }
            Block::Table(table) => {
                for cell in table.header.iter().chain(table.rows.iter().flatten()) {
                    if out.len() > start {
                        out.push(Inline::Text(" ".to_owned()));
                    }
                    out.extend(cell.iter().cloned());
                }
            }
            Block::Rule => {}
        }
        if out.len() > start && start > 0 {
            out.insert(start, Inline::LineBreak);
        }
    }
    merge_text(out)
}

/// `content` with adjacent text runs merged.
fn merge_text(content: Vec<Inline>) -> Vec<Inline> {
    let mut out = Vec::with_capacity(content.len());
    for inline in content {
        match inline {
            Inline::Text(text) => crate::references::push_text(&mut out, &text),
            inline => out.push(inline),
        }
    }
    out
}
