//! Structural and safety invariants of `lycoris-markdown`:
//!
//! 1. No two adjacent `Inline::Text` nodes anywhere in a parsed `Document`, `parse_title` or
//!    `parse_commit_message`.
//! 2. Every `Table` row has `alignments.len()` cells (and `header` is either empty or has
//!    `alignments.len()` cells).
//! 3. `Document::footnotes` are numbered `1..=len` in order, and every `FootnoteReference`
//!    names a present footnote number.
//! 4. Every `Destination::Web(url)` starts with `http://` or `https://` (never `javascript:`,
//!    `data:`, `vbscript:` or `file:`).
//! 5. Nesting depth never exceeds `MAX_DEPTH + 2` on arbitrary mixed Markdown + HTML input.
//! 6. `parse_title` produces only `Inline::Text` and `Inline::Code`.
//! 7. Every `ListItem` with `task.is_some()` has a valid in-bounds UTF-8 `task_offset`, and
//!    `toggle_task` flips that task and no other.

use lycoris_markdown::{
    Block, Destination, Document, Inline, MAX_DEPTH, TaskState, parse, parse_commit_message,
    parse_title, parse_unverified, toggle_task,
};
use proptest::prelude::*;
use proptest::test_runner::Config;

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
        ..Config::default()
    }
}

fn check_destination(dest: &Destination) -> Result<(), TestCaseError> {
    if let Destination::Web(url) = dest {
        let lower = url.to_ascii_lowercase();
        prop_assert!(
            lower.starts_with("http://") || lower.starts_with("https://"),
            "Destination::Web must be http(s), got {:?}",
            url
        );
    }
    Ok(())
}

fn check_inlines(inlines: &[Inline], footnote_count: usize) -> Result<usize, TestCaseError> {
    let mut prev_text = false;
    let mut max_depth = 0;
    for inline in inlines {
        let is_text = matches!(inline, Inline::Text(_));
        prop_assert!(
            !(prev_text && is_text),
            "adjacent Inline::Text nodes found in {:?}",
            inlines
        );
        prev_text = is_text;

        let depth = 1 + match inline {
            Inline::Emphasis(inner)
            | Inline::Strong(inner)
            | Inline::Strikethrough(inner)
            | Inline::Superscript(inner)
            | Inline::Subscript(inner)
            | Inline::Keyboard(inner)
            | Inline::Inserted(inner)
            | Inline::Marked(inner) => check_inlines(inner, footnote_count)?,
            Inline::Link(link) => {
                check_destination(&link.destination)?;
                check_inlines(&link.content, footnote_count)?
            }
            Inline::Image(img) => {
                check_destination(&img.destination)?;
                if let Some(d) = &img.themed.dark {
                    check_destination(d)?;
                }
                if let Some(l) = &img.themed.light {
                    check_destination(l)?;
                }
                0
            }
            Inline::FootnoteReference { number, .. } => {
                prop_assert!(
                    *number >= 1 && (*number as usize) <= footnote_count,
                    "FootnoteReference {} outside 1..={}",
                    number,
                    footnote_count
                );
                0
            }
            _ => 0,
        };
        max_depth = max_depth.max(depth);
    }
    Ok(max_depth)
}

fn check_blocks(
    blocks: &[Block],
    source: &str,
    footnote_count: usize,
) -> Result<usize, TestCaseError> {
    let mut max_depth = 0;
    for block in blocks {
        let depth = 1 + match block {
            Block::Paragraph(inlines) => check_inlines(inlines, footnote_count)?,
            Block::Heading { level, content } => {
                prop_assert!((1..=6).contains(level), "invalid heading level {}", level);
                check_inlines(content, footnote_count)?
            }
            Block::Quote(inner) | Block::Aligned { blocks: inner, .. } => {
                check_blocks(inner, source, footnote_count)?
            }
            Block::HeadingBlocks {
                level,
                blocks: inner,
            } => {
                prop_assert!((1..=6).contains(level), "invalid heading level {}", level);
                check_blocks(inner, source, footnote_count)?
            }
            Block::Alert(alert) => check_blocks(&alert.blocks, source, footnote_count)?,
            Block::List(list) => {
                let mut inner_max = 0;
                for item in &list.items {
                    if item.task.is_some() {
                        let offset = item.task_offset;
                        prop_assert!(offset.is_some(), "task item must carry task_offset");
                        if let Some(off) = offset {
                            prop_assert!(
                                off < source.len() && source.is_char_boundary(off),
                                "invalid task_offset {} for len {}",
                                off,
                                source.len()
                            );
                        }
                    } else {
                        prop_assert_eq!(item.task_offset, None);
                    }
                    inner_max = inner_max.max(check_blocks(&item.blocks, source, footnote_count)?);
                }
                inner_max
            }
            Block::Table(table) => {
                let cols = table.alignments.len();
                prop_assert!(
                    table.header.is_empty() || table.header.len() == cols,
                    "table header len {} != alignments len {}",
                    table.header.len(),
                    cols
                );
                let mut inner_max = 0;
                for cell in &table.header {
                    inner_max = inner_max.max(check_inlines(cell, footnote_count)?);
                }
                for row in &table.rows {
                    prop_assert_eq!(row.len(), cols, "table row len != alignments len");
                    for cell in row {
                        inner_max = inner_max.max(check_inlines(cell, footnote_count)?);
                    }
                }
                inner_max
            }
            Block::Details(details) => {
                let s = check_inlines(&details.summary, footnote_count)?;
                let b = check_blocks(&details.blocks, source, footnote_count)?;
                s.max(b)
            }
            Block::Code(_) | Block::Rule | Block::Math(_) => 0,
        };
        max_depth = max_depth.max(depth);
    }
    Ok(max_depth)
}

fn check_document(doc: &Document, source: &str) -> Result<(), TestCaseError> {
    let fn_count = doc.footnotes.len();
    for (idx, footnote) in doc.footnotes.iter().enumerate() {
        prop_assert_eq!(
            footnote.number as usize,
            idx + 1,
            "footnotes must be numbered 1..=len in order"
        );
        let d = check_blocks(&footnote.blocks, source, fn_count)?;
        prop_assert!(d <= MAX_DEPTH + 2, "footnote depth {} exceeded bound", d);
    }
    let d = check_blocks(&doc.blocks, source, fn_count)?;
    prop_assert!(d <= MAX_DEPTH + 2, "document depth {} exceeded bound", d);
    Ok(())
}

fn mixed_markdown() -> impl Strategy<Value = String> {
    let fragment = prop_oneof![
        Just("# Heading\n\n".to_owned()),
        Just(
            "Plain text with *em*, **strong**, ~~del~~, `code`, :tada:, @octocat, #42.\n"
                .to_owned()
        ),
        Just(
            "[safe](https://example.com/a) [js](javascript:alert(1)) [data](data:text/html,x)\n"
                .to_owned()
        ),
        Just(
            "![pic](https://example.com/i.png) <img src=\"javascript:x\" width=\"50%\">\n"
                .to_owned()
        ),
        Just("| a | b |\n| --- | :---: |\n| 1 | 2 |\n| 3 |\n\n".to_owned()),
        Just("<table><tr><th>A</th><th>B</th></tr><tr><td>1</td></tr></table>\n\n".to_owned()),
        Just("> [!NOTE]\n> quoted line\n\n".to_owned()),
        Just("- [ ] open task\n- [x] done task\n- plain item\n\n".to_owned()),
        Just("<details><summary>more</summary>\n\nbody\n\n</details>\n\n".to_owned()),
        Just("Ref[^1] and[^2].\n\n[^1]: first\n[^unused]: dropped\n[^2]: second\n\n".to_owned()),
        Just("```rust\n- [ ] not a task\n```\n\n".to_owned()),
        Just("$$x^2 + y^2 = z^2$$\n\n".to_owned()),
        Just("<p align=\"center\"><a href=\"vbscript:foo\">x</a></p>\n\n".to_owned()),
        Just("Deadbeef a1b2c3d4 and 12345678 and octocat/repo@abcdef1\n".to_owned()),
        "\\PC{0,32}",
    ];
    prop::collection::vec(fragment, 0..16).prop_map(|parts| parts.concat())
}

fn collect_tasks(blocks: &[Block], out: &mut Vec<(TaskState, usize)>) {
    for block in blocks {
        match block {
            Block::List(list) => {
                for item in &list.items {
                    if let (Some(state), Some(offset)) = (item.task, item.task_offset) {
                        out.push((state, offset));
                    }
                    collect_tasks(&item.blocks, out);
                }
            }
            Block::Quote(b)
            | Block::Aligned { blocks: b, .. }
            | Block::HeadingBlocks { blocks: b, .. } => {
                collect_tasks(b, out);
            }
            Block::Alert(a) => collect_tasks(&a.blocks, out),
            Block::Details(d) => collect_tasks(&d.blocks, out),
            _ => {}
        }
    }
}

proptest! {
    #![proptest_config(config(128))]

    #[test]
    fn mixed_markdown_satisfies_all_document_invariants(input in mixed_markdown()) {
        let doc = parse(&input);
        check_document(&doc, &input)?;

        let unverified = parse_unverified(&input);
        check_document(&unverified, &input)?;
    }

    #[test]
    fn arbitrary_utf8_never_panics_and_keeps_title_and_commit_invariants(input in "\\PC{0,256}") {
        let doc = parse(&input);
        check_document(&doc, &input)?;

        let title = parse_title(&input);
        let mut prev_text = false;
        for inline in &title {
            prop_assert!(
                matches!(inline, Inline::Text(_) | Inline::Code(_)),
                "parse_title must emit only Text and Code, got {:?}",
                inline
            );
            let is_text = matches!(inline, Inline::Text(_));
            prop_assert!(!(prev_text && is_text), "adjacent Text in parse_title");
            prev_text = is_text;
        }

        let commit = parse_commit_message(&input);
        check_inlines(&commit, 0)?;
    }

    #[test]
    fn task_toggle_flips_only_target_and_double_toggle_restores_all_states(
        items in prop::collection::vec(
            prop_oneof![
                Just("- [ ] todo".to_owned()),
                Just("- [x] done".to_owned()),
                Just("- [X] upper".to_owned()),
                Just("  - [ ] nested".to_owned()),
                Just("- plain".to_owned()),
                Just("```\n- [ ] inside code\n```".to_owned()),
            ],
            1..12,
        ),
        pick in any::<usize>(),
    ) {
        let doc_text = items.join("\n");
        let parsed = parse(&doc_text);
        let mut tasks = Vec::new();
        collect_tasks(&parsed.blocks, &mut tasks);
        if tasks.is_empty() {
            return Ok(());
        }
        let target = pick % tasks.len();
        let (orig_state, offset) = tasks[target];

        let flipped_text = toggle_task(&doc_text, offset)
            .expect("valid task_offset from parse must toggle");
        let after = parse(&flipped_text);
        let mut after_tasks = Vec::new();
        collect_tasks(&after.blocks, &mut after_tasks);
        prop_assert_eq!(after_tasks.len(), tasks.len());
        for (i, ((before_s, _), (after_s, _))) in tasks.iter().zip(&after_tasks).enumerate() {
            if i == target {
                let want = match orig_state {
                    TaskState::Open => TaskState::Done,
                    TaskState::Done => TaskState::Open,
                };
                prop_assert_eq!(*after_s, want);
            } else {
                prop_assert_eq!(after_s, before_s);
            }
        }

        // Toggling a second time restores every task state.
        let (_, offset2) = after_tasks[target];
        let back_text = toggle_task(&flipped_text, offset2)
            .expect("second toggle must succeed");
        let back = parse(&back_text);
        let mut back_tasks = Vec::new();
        collect_tasks(&back.blocks, &mut back_tasks);
        let before_states: Vec<TaskState> = tasks.iter().map(|(s, _)| *s).collect();
        let back_states: Vec<TaskState> = back_tasks.iter().map(|(s, _)| *s).collect();
        prop_assert_eq!(back_states, before_states);
    }
}
