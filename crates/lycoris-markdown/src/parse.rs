//! Parsing with comrak and converting its AST into the render tree.

use comrak::{
    Arena, Options,
    nodes::{AlertType, AstNode, LineColumn, ListType, NodeValue, TableAlignment},
};

use crate::{
    document::{
        Alert, AlertKind, Alignment, Block, Cell, CodeBlock, CommitReference, Document, Footnote,
        Inline, List, ListItem, MAX_DEPTH, Table, TaskState,
    },
    html::{Token, tokenize},
    html_blocks::BlockAssembler,
    inline::{
        ParagraphContent, Scope, closes_paragraph, descendant_text, inlines, paragraph,
        paragraph_before, push_node,
    },
};

/// Parses GitHub-flavoured Markdown into a [`Document`], as GitHub renders comments, issue
/// and pull request bodies.
///
/// The extensions are GitHub's: tables, task lists, strikethrough, autolinked URLs and
/// `www.` addresses, footnotes and alerts. On top of the Markdown, GitHub's later passes are
/// followed: the HTML tags it keeps become structure and the rest is unwrapped (see the
/// crate docs), math is found in text by GitHub's dollar rules, emoji shortcodes become
/// emoji, and outside code and links
/// `@mentions`, `#123` references and commit hashes are recognized.
///
/// Parsing never fails: any input is some document. It takes time linear in the input
/// (about a millisecond for a typical pull request body), so callers on the UI thread run it
/// on a background task.
///
/// GitHub links a commit hash only when the commit exists; with nothing to ask, this keeps
/// the hashes that [look like one](CommitReference::looks_like_hash). A caller with a clone
/// uses [`parse_unverified`] and looks them up.
pub fn parse(markdown: &str) -> Document {
    let mut document = parse_unverified(markdown);
    document.retain_commits(CommitReference::looks_like_hash);
    document
}

/// [`parse`], but with every 7 to 40 digit hexadecimal word kept as an [`Inline::Commit`]
/// (`1234567` and `deadbeef` too), for a caller that can tell which commits exist: it
/// looks up [`Document::commits`] and drops the rest with [`Document::retain_commits`].
pub fn parse_unverified(markdown: &str) -> Document {
    let arena = Arena::new();
    let root = comrak::parse_document(&arena, markdown, &options());
    let source = Source::new(markdown);
    let mut document = Document::default();
    let mut assembler = BlockAssembler::new(0);
    for child in root.children() {
        match &child.data().value {
            NodeValue::FootnoteDefinition(definition) => {
                // comrak lists the referenced definitions last, in reference order.
                let number = u32::try_from(document.footnotes.len() + 1).unwrap_or(u32::MAX);
                document.footnotes.push(Footnote {
                    label: definition.name.clone(),
                    number,
                    blocks: blocks(child, &source, 1),
                });
            }
            _ => push_block(child, &source, &mut assembler),
        }
    }
    document.blocks = assembler.finish();
    document
}

/// comrak's options for GitHub's dialect. Math is off here: GitHub finds it after parsing,
/// with different rules from comrak's (see [`dollars`](crate::dollars)).
fn options() -> Options<'static> {
    let mut options = Options::default();
    let extension = &mut options.extension;
    extension.strikethrough = true;
    extension.table = true;
    extension.autolink = true;
    extension.tasklist = true;
    extension.footnotes = true;
    extension.alerts = true;
    options
}

/// The parsed text, for turning comrak's line and column positions into byte offsets.
struct Source<'t> {
    text: &'t str,
    /// The byte offset where each line starts; line 1 starts at 0.
    line_starts: Vec<usize>,
}

impl<'t> Source<'t> {
    fn new(text: &'t str) -> Self {
        let line_starts = std::iter::once(0)
            .chain(text.match_indices('\n').map(|(index, _)| index + 1))
            .collect();
        Self { text, line_starts }
    }

    /// The byte offset of the character between a task item's brackets, checked against
    /// the text: `None` unless it is the one character inside `[` and `]`.
    fn task_offset(&self, position: LineColumn) -> Option<usize> {
        let line_start = *self.line_starts.get(position.line.checked_sub(1)?)?;
        let offset = line_start.checked_add(position.column.checked_sub(1)?)?;
        let bytes = self.text.as_bytes();
        let inside = *bytes.get(offset)?;
        let bracketed = offset > 0
            && bytes.get(offset - 1) == Some(&b'[')
            && bytes.get(offset + 1) == Some(&b']');
        (bracketed && inside.is_ascii()).then_some(offset)
    }
}

/// The blocks among `node`'s children, `depth` levels deep in the document, with raw HTML
/// between them assembled. At [`MAX_DEPTH`], the children are one paragraph of their plain
/// text.
fn blocks<'a>(node: &'a AstNode<'a>, source: &Source<'_>, depth: usize) -> Vec<Block> {
    if depth >= MAX_DEPTH {
        let text = descendant_text(node);
        return if text.trim().is_empty() {
            Vec::new()
        } else {
            vec![Block::Paragraph(vec![Inline::Text(text)])]
        };
    }
    let mut assembler = BlockAssembler::new(depth);
    for child in node.children() {
        push_block(child, source, &mut assembler);
    }
    assembler.finish()
}

/// Whether `node` sits directly in an item of a tight list.
fn in_tight_item<'a>(node: &'a AstNode<'a>) -> bool {
    node.parent()
        .filter(|item| {
            matches!(
                item.data().value,
                NodeValue::Item(_) | NodeValue::TaskItem(_)
            )
        })
        .and_then(comrak::arena_tree::Node::parent)
        .is_some_and(|list| matches!(&list.data().value, NodeValue::List(list) if list.tight))
}

/// Converts one block node into `assembler`: a block, the tokens of a raw HTML block, or
/// the blocks of a container this tree does not model.
fn push_block<'a>(node: &'a AstNode<'a>, source: &Source<'_>, assembler: &mut BlockAssembler) {
    if matches!(node.data().value, NodeValue::Paragraph)
        && let Some(end) = block_tag(node)
    {
        return split_paragraph(node, end, assembler);
    }
    // Inside an HTML element at the limit, a Markdown container is its plain text, as the
    // children of one are in `blocks`: built as a container it would sit one level deeper
    // than the limit allows.
    if assembler.depth() >= MAX_DEPTH
        && matches!(
            node.data().value,
            NodeValue::BlockQuote
                | NodeValue::MultilineBlockQuote(_)
                | NodeValue::Alert(_)
                | NodeValue::List(_)
        )
    {
        let text = descendant_text(node);
        if !text.trim().is_empty() {
            assembler.block(Block::Paragraph(vec![Inline::Text(text)]));
        }
        return;
    }
    // How deep the content of a block added here sits.
    let inner = assembler.depth() + 1;
    let block = match &node.data().value {
        // A tight list item has no `<p>` in GitHub's HTML, and display math needs one:
        // `- $$x$$` is inline math.
        NodeValue::Paragraph if in_tight_item(node) => {
            Block::Paragraph(inlines(node, Scope::Text, inner))
        }
        NodeValue::Paragraph => match paragraph(node, inner) {
            ParagraphContent::Inlines(content) => Block::Paragraph(content),
            ParagraphContent::DisplayMath(tex) => Block::Math(tex),
        },
        NodeValue::Heading(heading) => Block::Heading {
            level: heading.level,
            content: inlines(node, Scope::Text, inner),
        },
        NodeValue::CodeBlock(code) => {
            let language = code.info.split_whitespace().next().map(str::to_owned);
            let text = code
                .literal
                .strip_suffix('\n')
                .unwrap_or(&code.literal)
                .to_owned();
            if language.as_deref() == Some("math") {
                Block::Math(text.trim().to_owned())
            } else {
                Block::Code(CodeBlock {
                    language,
                    code: text,
                })
            }
        }
        NodeValue::BlockQuote | NodeValue::MultilineBlockQuote(_) => {
            Block::Quote(blocks(node, source, inner))
        }
        NodeValue::Alert(alert) => alert_block(node, alert, source, inner),
        NodeValue::List(list) => Block::List(List {
            start: (list.list_type == ListType::Ordered)
                .then(|| u64::try_from(list.start).unwrap_or(u64::MAX)),
            tight: list.tight,
            items: node
                .children()
                .map(|item| list_item(item, source, inner + 1))
                .collect(),
        }),
        NodeValue::Table(table) => {
            Block::Table(self::table(node, table.alignments.as_slice(), inner + 1))
        }
        NodeValue::ThematicBreak(_) => Block::Rule,
        NodeValue::HtmlBlock(html) => return assembler.html(&tokenize(&html.literal)),
        // Containers of extensions this parser leaves off; keep whatever they hold.
        _ => {
            for child in node.children() {
                push_block(child, source, assembler);
            }
            return;
        }
    };
    assembler.block(block);
}

/// The first raw HTML tag among a paragraph's own children that ends the paragraph in the
/// HTML parser (`<center>`, `<div>`, `<h1>`; [`closes_paragraph`]). Tags nested in emphasis
/// or a link are not looked at: the parser's repair of those is not modelled.
fn block_tag<'a>(node: &'a AstNode<'a>) -> Option<&'a AstNode<'a>> {
    node.children().find(|child| match &child.data().value {
        NodeValue::HtmlInline(html) => tokenize(html)
            .iter()
            .any(|token| matches!(token, Token::Start(tag) if closes_paragraph(&tag.name))),
        _ => false,
    })
}

/// A paragraph that a block tag (`end`) ends partway, as GitHub's HTML parser ends it:
/// `a <center>c</center> d` is the paragraph `a`, then `c d` in the blocks the tags open,
/// or a paragraph of its own (GitHub leaves it outside any `<p>`). The rest of the
/// paragraph is read like a raw HTML block, so an `<h1>` left open holds the blocks after
/// it, as it does on GitHub. A tight list item has no `<p>`, but its text and the block
/// read the same way: `- a <h2>t</h2> b` is `a`, the heading `t`, then `b`, in the item.
fn split_paragraph<'a>(
    node: &'a AstNode<'a>,
    end: &'a AstNode<'a>,
    assembler: &mut BlockAssembler,
) {
    match paragraph_before(node, end, !in_tight_item(node), assembler.depth() + 1) {
        Some(ParagraphContent::Inlines(content)) => assembler.block(Block::Paragraph(content)),
        Some(ParagraphContent::DisplayMath(tex)) => assembler.block(Block::Math(tex)),
        None => {}
    }
    for child in node
        .children()
        .skip_while(|child| !std::ptr::eq(*child, end))
    {
        if let NodeValue::HtmlInline(html) = &child.data().value {
            assembler.paragraph_tokens(&tokenize(html));
        } else {
            assembler.markdown_inline(|inline| push_node(child, Scope::Text, inline));
        }
    }
    assembler.end_text();
}

/// An alert, or the plain quote GitHub shows when text follows the marker on its line
/// (`> [!NOTE] Heads up`): the marker line then starts the first paragraph.
fn alert_block<'a>(
    node: &'a AstNode<'a>,
    alert: &comrak::nodes::NodeAlert,
    source: &Source<'_>,
    depth: usize,
) -> Block {
    let kind = alert_kind(alert.alert_type);
    let mut content = blocks(node, source, depth);
    let Some(title) = alert
        .title
        .as_deref()
        .filter(|title| !title.trim().is_empty())
    else {
        return Block::Alert(Alert {
            kind,
            blocks: content,
        });
    };
    let marker = format!("[!{}] {}", kind.title().to_ascii_uppercase(), title.trim());
    match content.first_mut() {
        Some(Block::Paragraph(first)) => {
            first.splice(0..0, [Inline::Text(marker), Inline::SoftBreak]);
        }
        _ => content.insert(0, Block::Paragraph(vec![Inline::Text(marker)])),
    }
    Block::Quote(content)
}

/// A list item whose blocks sit `depth` levels deep, with its checkbox (and where the
/// checkbox sits in the text) when it is a task item.
fn list_item<'a>(node: &'a AstNode<'a>, source: &Source<'_>, depth: usize) -> ListItem {
    let (task, task_offset) = match &node.data().value {
        NodeValue::TaskItem(task) => (
            Some(match task.symbol {
                None => TaskState::Open,
                Some(_) => TaskState::Done,
            }),
            source.task_offset(task.symbol_sourcepos.start),
        ),
        _ => (None, None),
    };
    ListItem {
        task,
        task_offset,
        blocks: blocks(node, source, depth),
    }
}

/// A table whose cells' content sits `depth` levels deep: the header row, then the body
/// rows, each padded or cut to the column count.
fn table<'a>(node: &'a AstNode<'a>, alignments: &[TableAlignment], depth: usize) -> Table {
    let alignments: Vec<Alignment> = alignments.iter().map(|&a| alignment(a)).collect();
    let mut header = Vec::new();
    let mut rows = Vec::new();
    for row in node.children() {
        let is_header = matches!(&row.data().value, NodeValue::TableRow(row) if row.header);
        let mut cells: Vec<Cell> = row
            .children()
            .map(|cell| inlines(cell, Scope::Text, depth))
            .collect();
        cells.resize_with(alignments.len(), Vec::new);
        if is_header {
            header = cells;
        } else {
            rows.push(cells);
        }
    }
    Table {
        alignments,
        header,
        rows,
    }
}

fn alignment(alignment: TableAlignment) -> Alignment {
    match alignment {
        TableAlignment::None => Alignment::None,
        TableAlignment::Left => Alignment::Left,
        TableAlignment::Center => Alignment::Center,
        TableAlignment::Right => Alignment::Right,
    }
}

fn alert_kind(alert: AlertType) -> AlertKind {
    match alert {
        AlertType::Tip => AlertKind::Tip,
        AlertType::Important => AlertKind::Important,
        AlertType::Warning => AlertKind::Warning,
        AlertType::Caution => AlertKind::Caution,
        // `Note`, and any kind a later comrak release adds: the most neutral one.
        _ => AlertKind::Note,
    }
}
