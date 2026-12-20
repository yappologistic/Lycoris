//! A compact, line-per-block text form of a [`Document`] for expect tests.

use std::fmt::Write as _;

use lycoris_markdown::{
    Alignment, Block, Destination, Document, Inline, IssueReference, Mention, TaskState,
};

/// Parses `markdown` and shows the result.
pub(crate) fn parsed(markdown: &str) -> String {
    show(&lycoris_markdown::parse(markdown))
}

/// The text form of `document`: one line per block, children indented by two spaces, then
/// the footnotes.
pub(crate) fn show(document: &Document) -> String {
    let mut out = String::new();
    blocks(&mut out, 0, &document.blocks);
    for footnote in &document.footnotes {
        line(
            &mut out,
            0,
            &format!("footnote {} ({}):", footnote.number, footnote.label),
        );
        blocks(&mut out, 1, &footnote.blocks);
    }
    out
}

fn line(out: &mut String, depth: usize, text: &str) {
    writeln!(out, "{}{text}", "  ".repeat(depth)).unwrap();
}

fn blocks(out: &mut String, depth: usize, blocks: &[Block]) {
    for block in blocks {
        self::block(out, depth, block);
    }
}

fn block(out: &mut String, depth: usize, block: &Block) {
    match block {
        Block::Paragraph(content) => line(out, depth, &format!("p: {}", inlines(content))),
        Block::Heading { level, content } => {
            line(out, depth, &format!("h{level}: {}", inlines(content)));
        }
        Block::Code(code) => {
            let language = code.language.as_deref().unwrap_or("-");
            line(out, depth, &format!("code {language}:"));
            for text in code.code.lines() {
                line(out, depth + 1, &format!("| {text}"));
            }
        }
        Block::Quote(children) => {
            line(out, depth, "quote:");
            blocks(out, depth + 1, children);
        }
        Block::Alert(alert) => {
            line(out, depth, &format!("alert {:?}:", alert.kind));
            blocks(out, depth + 1, &alert.blocks);
        }
        Block::Details(details) => {
            let open = if details.open { " open" } else { "" };
            line(
                out,
                depth,
                &format!("details{open}: {}", inlines(&details.summary)),
            );
            blocks(out, depth + 1, &details.blocks);
        }
        Block::Aligned {
            alignment,
            blocks: children,
        } => {
            line(out, depth, &format!("aligned {alignment:?}:"));
            blocks(out, depth + 1, children);
        }
        Block::HeadingBlocks {
            level,
            blocks: children,
        } => {
            line(out, depth, &format!("h{level} holding:"));
            blocks(out, depth + 1, children);
        }
        Block::List(list) => {
            let kind = list.start.map_or_else(
                || "bullet".to_owned(),
                |start| format!("ordered from {start}"),
            );
            let spacing = if list.tight { "tight" } else { "loose" };
            line(out, depth, &format!("list {kind} {spacing}:"));
            for item in &list.items {
                let marker = match item.task {
                    None => "-",
                    Some(TaskState::Open) => "- [ ]",
                    Some(TaskState::Done) => "- [x]",
                };
                line(out, depth + 1, marker);
                blocks(out, depth + 2, &item.blocks);
            }
        }
        Block::Table(table) => {
            let alignments: Vec<&str> = table
                .alignments
                .iter()
                .map(|alignment| match alignment {
                    Alignment::None => "none",
                    Alignment::Left => "left",
                    Alignment::Center => "center",
                    Alignment::Right => "right",
                })
                .collect();
            line(out, depth, &format!("table {}:", alignments.join(" ")));
            let row = |cells: &[Vec<Inline>]| {
                cells
                    .iter()
                    .map(|cell| inlines(cell))
                    .collect::<Vec<_>>()
                    .join(" | ")
            };
            line(out, depth + 1, &format!("header: {}", row(&table.header)));
            for cells in &table.rows {
                line(out, depth + 1, &format!("row: {}", row(cells)));
            }
        }
        Block::Rule => line(out, depth, "rule"),
        Block::Math(math) => line(out, depth, &format!("math: {math:?}")),
    }
}

/// Inline content on one line: text quoted, everything else named.
pub(crate) fn inlines(content: &[Inline]) -> String {
    content.iter().map(inline).collect::<Vec<_>>().join(" ")
}

fn inline(inline: &Inline) -> String {
    match inline {
        Inline::Text(text) => format!("{text:?}"),
        Inline::Code(code) => format!("code({code:?})"),
        Inline::Emphasis(content) => format!("em[{}]", inlines(content)),
        Inline::Strong(content) => format!("strong[{}]", inlines(content)),
        Inline::Strikethrough(content) => format!("del[{}]", inlines(content)),
        Inline::Superscript(content) => format!("sup[{}]", inlines(content)),
        Inline::Subscript(content) => format!("sub[{}]", inlines(content)),
        Inline::Keyboard(content) => format!("kbd[{}]", inlines(content)),
        Inline::Inserted(content) => format!("ins[{}]", inlines(content)),
        Inline::Marked(content) => format!("mark[{}]", inlines(content)),
        Inline::Link(link) => {
            let title = link
                .title
                .as_ref()
                .map_or_else(String::new, |title| format!(" {title:?}"));
            format!(
                "link({}{title})[{}]",
                destination(&link.destination),
                inlines(&link.content)
            )
        }
        Inline::Image(image) => {
            let size = match (image.width, image.height, image.width_percent) {
                (None, None, None) => String::new(),
                (width, height, None) => format!(" {width:?}x{height:?}"),
                (_, height, Some(percent)) => format!(" {percent}%x{height:?}"),
            };
            let themed = [("dark", &image.themed.dark), ("light", &image.themed.light)]
                .into_iter()
                .filter_map(|(scheme, source)| {
                    source
                        .as_ref()
                        .map(|source| format!(" {scheme}={}", destination(source)))
                })
                .collect::<String>();
            format!(
                "image({}, {:?}{size}{themed})",
                destination(&image.destination),
                image.alt
            )
        }
        Inline::Mention(Mention::User(login)) => format!("@{login}"),
        Inline::Mention(Mention::Team { org, team }) => format!("@{org}/{team}"),
        Inline::Issue(IssueReference {
            number,
            prefix: Some(prefix),
            ..
        }) => format!("{prefix}{number}"),
        Inline::Issue(IssueReference {
            repository,
            number,
            prefix: None,
        }) => match repository {
            None => format!("#{number}"),
            Some(repository) => format!("{}/{}#{number}", repository.owner, repository.name),
        },
        Inline::Commit(commit) => match &commit.repository {
            None => format!("commit({})", commit.sha),
            Some(repository) => format!("commit({repository}@{})", commit.sha),
        },
        Inline::FootnoteReference { label, number } => format!("^{number}({label})"),
        Inline::Math { tex, display } => {
            let kind = if *display { "displaymath" } else { "math" };
            format!("{kind}({tex:?})")
        }
        Inline::SoftBreak => "soft".to_owned(),
        Inline::LineBreak => "hard".to_owned(),
    }
}

fn destination(destination: &Destination) -> String {
    match destination {
        Destination::Web(url) => format!("web {url}"),
        Destination::Other(url) => format!("other {url}"),
    }
}
