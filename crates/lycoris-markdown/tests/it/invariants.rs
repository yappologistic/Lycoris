//! Core invariants for `lycoris-markdown`: sanitizer allow-list, hostile URL schemes, and
//! code-span reference isolation.

use lycoris_markdown::{Block, Destination, Inline, parse, parse_commit_message, parse_title};
use proptest::prelude::*;

fn config(default: u32) -> ProptestConfig {
    ProptestConfig::with_cases(default)
}

fn check_no_hostile_destination(dest: &Destination) -> Result<(), TestCaseError> {
    match dest {
        Destination::Web(url) => {
            let lower = url.to_ascii_lowercase();
            prop_assert!(
                lower.starts_with("http://") || lower.starts_with("https://"),
                "Destination::Web must strictly be http(s)://, got {url:?}"
            );
        }
        Destination::Other(url) => {
            // `web_url()` must always refuse non-Web destinations.
            prop_assert_eq!(dest.web_url(), None);
            let _ = url;
        }
    }
    Ok(())
}

fn walk_inlines(inlines: &[Inline]) -> Result<(), TestCaseError> {
    for inline in inlines {
        match inline {
            Inline::Link(link) => {
                check_no_hostile_destination(&link.destination)?;
                walk_inlines(&link.content)?;
            }
            Inline::Image(img) => {
                check_no_hostile_destination(&img.destination)?;
                if let Some(d) = &img.themed.dark {
                    check_no_hostile_destination(d)?;
                }
                if let Some(l) = &img.themed.light {
                    check_no_hostile_destination(l)?;
                }
            }
            Inline::Emphasis(c)
            | Inline::Strong(c)
            | Inline::Strikethrough(c)
            | Inline::Superscript(c)
            | Inline::Subscript(c)
            | Inline::Keyboard(c)
            | Inline::Inserted(c)
            | Inline::Marked(c) => walk_inlines(c)?,
            Inline::Text(_)
            | Inline::Code(_)
            | Inline::SoftBreak
            | Inline::LineBreak
            | Inline::Math { .. }
            | Inline::Mention(_)
            | Inline::Issue(_)
            | Inline::Commit(_)
            | Inline::FootnoteReference { .. } => {}
        }
    }
    Ok(())
}

fn walk_blocks(blocks: &[Block]) -> Result<(), TestCaseError> {
    for block in blocks {
        match block {
            Block::Paragraph(content) | Block::Heading { content, .. } => {
                walk_inlines(content)?;
            }
            Block::Quote(b)
            | Block::Aligned { blocks: b, .. }
            | Block::HeadingBlocks { blocks: b, .. } => walk_blocks(b)?,
            Block::Alert(alert) => walk_blocks(&alert.blocks)?,
            Block::Details(details) => {
                walk_inlines(&details.summary)?;
                walk_blocks(&details.blocks)?;
            }
            Block::List(list) => {
                for item in &list.items {
                    walk_blocks(&item.blocks)?;
                }
            }
            Block::Table(table) => {
                for cell in &table.header {
                    walk_inlines(cell)?;
                }
                for row in &table.rows {
                    for cell in row {
                        walk_inlines(cell)?;
                    }
                }
            }
            Block::Code(_) | Block::Math(_) | Block::Rule => {}
        }
    }
    Ok(())
}

fn contains_mention_or_issue(inlines: &[Inline]) -> bool {
    inlines.iter().any(|inline| match inline {
        Inline::Mention(_) | Inline::Issue(_) | Inline::Commit(_) => true,
        Inline::Link(l) => contains_mention_or_issue(&l.content),
        Inline::Emphasis(c)
        | Inline::Strong(c)
        | Inline::Strikethrough(c)
        | Inline::Superscript(c)
        | Inline::Subscript(c)
        | Inline::Keyboard(c)
        | Inline::Inserted(c)
        | Inline::Marked(c) => contains_mention_or_issue(c),
        _ => false,
    })
}

fn blocks_contain_reference(blocks: &[Block]) -> bool {
    blocks.iter().any(|block| match block {
        Block::Paragraph(content) | Block::Heading { content, .. } => {
            contains_mention_or_issue(content)
        }
        Block::Quote(b)
        | Block::Aligned { blocks: b, .. }
        | Block::HeadingBlocks { blocks: b, .. } => blocks_contain_reference(b),
        Block::Alert(a) => blocks_contain_reference(&a.blocks),
        Block::Details(d) => {
            contains_mention_or_issue(&d.summary) || blocks_contain_reference(&d.blocks)
        }
        Block::List(l) => l.items.iter().any(|i| blocks_contain_reference(&i.blocks)),
        Block::Table(t) => {
            t.header.iter().any(|c| contains_mention_or_issue(c))
                || t.rows
                    .iter()
                    .any(|r| r.iter().any(|c| contains_mention_or_issue(c)))
        }
        Block::Code(_) | Block::Math(_) | Block::Rule => false,
    })
}

proptest! {
    #![proptest_config(config(64))]

    /// Invariant: no hostile URL scheme (`javascript:`, `vbscript:`, `data:`, `file:`, mixed case
    /// or leading whitespace) ever enters `Destination::Web` or survives `Destination::is_kept`,
    /// whether written in Markdown link/image syntax or raw HTML `<a href>` / `<img src>`.
    #[test]
    fn hostile_url_schemes_and_html_tags_never_become_web_destinations(
        prefix_ws in "[ \t]{0,3}",
        scheme in prop_oneof![
            Just("javascript"),
            Just("JaVaScRiPt"),
            Just("vbscript"),
            Just("data"),
            Just("file"),
            Just("blob"),
            Just("about"),
        ],
        payload in "[a-zA-Z0-9_()/.;,=%+-]{1,24}",
        tag in prop_oneof![Just("script"), Just("iframe"), Just("object"), Just("svg"), Just("style")],
    ) {
        let hostile_url = format!("{prefix_ws}{scheme}:{payload}");
        prop_assert!(
            !Destination::is_kept(&hostile_url),
            "hostile URL must not be kept: {hostile_url:?}"
        );
        let dest = Destination::new(&hostile_url);
        prop_assert_eq!(dest.web_url(), None);

        let md = format!(
            "[click]({hostile_url})\n\n\
             ![img]({hostile_url})\n\n\
             <a href=\"{hostile_url}\" onclick=\"alert(1)\">link</a>\n\n\
             <img src=\"{hostile_url}\" onerror=\"alert(1)\" alt=\"x\">\n\n\
             <{tag} onload=\"x\">hello</{tag}>"
        );
        let doc = parse(&md);
        walk_blocks(&doc.blocks)?;
        for foot in &doc.footnotes {
            walk_blocks(&foot.blocks)?;
        }
        // `parse_title` and `parse_commit_message` must also keep every destination safe.
        walk_inlines(&parse_title(&md))?;
        walk_inlines(&parse_commit_message(&md))?;
    }

    /// Invariant: GitHub references (`@user`, `#123`, `owner/repo#45`, 40-char commit hashes)
    /// inside inline code spans or fenced code blocks are never promoted to `Inline::Mention`,
    /// `Inline::Issue`, or `Inline::Commit`.
    #[test]
    fn references_inside_code_spans_and_fences_are_never_linked(
        user in "[a-z][a-z0-9]{1,8}",
        number in 1u64..=99_999,
        hex in "[0-9a-f]{40}",
    ) {
        let inline_code = format!("`@{user} #{number} org/repo#{number} {hex}`");
        let fenced_code = format!("```\n@{user} #{number} org/repo#{number} {hex}\n```");
        let doc_inline = parse(&inline_code);
        let doc_fenced = parse(&fenced_code);
        prop_assert!(
            !blocks_contain_reference(&doc_inline.blocks),
            "inline code span must not emit references: {doc_inline:?}"
        );
        prop_assert!(
            !blocks_contain_reference(&doc_fenced.blocks),
            "fenced code block must not emit references: {doc_fenced:?}"
        );
    }
}
