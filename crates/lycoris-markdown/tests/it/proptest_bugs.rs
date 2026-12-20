//! Property tests that generalise the Markdown bugs fixed so far:
//! nesting limits over every container GitHub allows,
//! math size limits, and task-list toggles.
//!
//! Case counts are small so the suite stays fast; `PROPTEST_CASES=<n>` raises every property
//! here for a long fuzz run. Failures are not persisted to files.

use lycoris_markdown::math::{self, MAX_HEIGHT_EM, MAX_WIDTH_EM};
use lycoris_markdown::{Block, Document, Inline, MAX_DEPTH, TaskState, parse, toggle_task};
use proptest::prelude::*;
use proptest::test_runner::Config;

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
        ..Config::default()
    }
}

// ---------------------------------------------------------------------------------------------
// Depth
// ---------------------------------------------------------------------------------------------

fn blocks_depth(blocks: &[Block]) -> usize {
    blocks.iter().map(block_depth).max().unwrap_or(0)
}

fn inlines_depth(inlines: &[Inline]) -> usize {
    inlines.iter().map(inline_depth).max().unwrap_or(0)
}

/// Levels of `block`, itself included: blocks inside blocks and inlines inside inlines, as
/// [`MAX_DEPTH`] counts them.
fn block_depth(block: &Block) -> usize {
    1 + match block {
        Block::Paragraph(inlines)
        | Block::Heading {
            content: inlines, ..
        } => inlines_depth(inlines),
        Block::Quote(blocks)
        | Block::Aligned { blocks, .. }
        | Block::HeadingBlocks { blocks, .. } => blocks_depth(blocks),
        Block::Alert(alert) => blocks_depth(&alert.blocks),
        Block::List(list) => list
            .items
            .iter()
            .map(|item| blocks_depth(&item.blocks))
            .max()
            .unwrap_or(0),
        Block::Table(table) => table
            .header
            .iter()
            .chain(table.rows.iter().flatten())
            .map(|cell| inlines_depth(cell))
            .max()
            .unwrap_or(0),
        Block::Details(details) => {
            inlines_depth(&details.summary).max(blocks_depth(&details.blocks))
        }
        Block::Code(_) | Block::Rule | Block::Math(_) => 0,
    }
}

fn inline_depth(inline: &Inline) -> usize {
    1 + match inline {
        Inline::Emphasis(inner)
        | Inline::Strong(inner)
        | Inline::Strikethrough(inner)
        | Inline::Superscript(inner)
        | Inline::Subscript(inner)
        | Inline::Keyboard(inner)
        | Inline::Inserted(inner)
        | Inline::Marked(inner) => inlines_depth(inner),
        Inline::Link(link) => inlines_depth(&link.content),
        _ => 0,
    }
}

fn document_depth(document: &Document) -> usize {
    let footnotes = document
        .footnotes
        .iter()
        .map(|footnote| blocks_depth(&footnote.blocks))
        .max()
        .unwrap_or(0);
    blocks_depth(&document.blocks).max(footnotes)
}

/// Openers of every container GitHub's Markdown and HTML allow-list nest: Markdown quotes,
/// lists and alerts, HTML block elements (aligned ones were once counted twice),
/// details, and inline HTML and emphasis.
const OPENERS: &[&str] = &[
    "> ",
    "- ",
    "1. ",
    "> [!NOTE]\n> ",
    "<blockquote>",
    "<blockquote align=\"center\">",
    "<div align=\"right\">",
    "<p align=\"center\">",
    "<h2 align=\"center\">",
    "<details><summary>s</summary>\n\n",
    "<ul><li>",
    "<table><tr><td>",
    "<i>",
    "<b>",
    "<sub>",
    "<ins>",
    "<kbd>",
    "<a href=\"https://example.com\">",
    "**",
    "_",
    "~~",
    "[",
];

proptest! {
    #![proptest_config(config(96))]

    /// Any nesting of any containers, to any depth, parses into a document no deeper than
    /// [`MAX_DEPTH`] (plus the element at the limit and its text), without overflowing the
    /// stack on the way.
    ///
    /// Covers: unbounded HTML nesting (O(D²) stalls and stack-overflow aborts), an aligned
    /// container that counted one level and produced two, and the
    /// `>`-repeated and `<i>`-repeated examples of `hostile_input.rs`.
    #[test]
    fn any_nesting_stays_within_the_depth_limit(
        runs in prop::collection::vec((0..OPENERS.len(), 1usize..160), 1..5),
        newline_every in prop::option::of(1usize..40),
    ) {
        // Runs of one opener repeated, as the original examples were: mixed openers alone
        // rarely nest deep, because an inline opener ends the block nesting.
        let openers: Vec<usize> = runs.iter().flat_map(|&(opener, count)| std::iter::repeat_n(opener, count)).collect();
        let mut text = String::new();
        for (index, opener) in openers.iter().enumerate() {
            text.push_str(OPENERS[*opener]);
            if newline_every.is_some_and(|every| index % every == every - 1) {
                text.push('\n');
            }
        }
        text.push_str("x\n");
        let document = parse(&text);
        let depth = document_depth(&document);
        // + 2: the element at the limit and its text.
        prop_assert!(depth <= MAX_DEPTH + 2, "depth {} for {} openers", depth, openers.len());
    }
}

// ---------------------------------------------------------------------------------------------
// Math
// ---------------------------------------------------------------------------------------------

/// TeX pieces that grow a formula: rules and kerns of any size, size switches, nested
/// fractions, roots, scripts, arrays and big operators.
fn tex() -> impl Strategy<Value = String> {
    let leaf = prop_oneof![
        Just("x".to_owned()),
        (1u32..100_000).prop_map(|n| format!("\\rule{{{n}em}}{{1em}}")),
        (1u32..100_000).prop_map(|n| format!("\\rule{{1em}}{{{n}em}}")),
        (1u32..100_000).prop_map(|n| format!("\\kern{{{n}em}}")),
        (1u32..100_000).prop_map(|n| format!("\\hspace{{{n}em}}")),
        (1u32..10_000).prop_map(|n| format!("\\raisebox{{{n}em}}{{x}}")),
        Just("\\Huge x".to_owned()),
        Just("\\sum_{i=0}^{n}".to_owned()),
    ];
    leaf.prop_recursive(6, 64, 4, |inner| {
        prop_oneof![
            (inner.clone(), inner.clone()).prop_map(|(a, b)| format!("\\frac{{{a}}}{{{b}}}")),
            inner.clone().prop_map(|a| format!("\\sqrt{{{a}}}")),
            (inner.clone(), inner.clone()).prop_map(|(a, b)| format!("{{{a}}}^{{{b}}}")),
            prop::collection::vec(inner.clone(), 1..4).prop_map(|items| items.join(" ")),
            prop::collection::vec(inner.clone(), 1..4)
                .prop_map(|rows| format!("\\begin{{matrix}}{}\\end{{matrix}}", rows.join("\\\\"))),
            inner.prop_map(|a| format!("\\left({a}\\right)")),
        ]
    })
}

proptest! {
    #![proptest_config(config(128))]

    /// Any formula either fails calmly or renders within the documented size: finite, at
    /// most [`MAX_WIDTH_EM`] wide and [`MAX_HEIGHT_EM`] tall, with a bounded SVG.
    ///
    /// Covers: unbounded math dimensions (the view allocated until the process aborted) and
    /// its fix (the em caps), over every construct that grows a box.
    #[test]
    fn any_formula_renders_within_its_size_caps(tex in tex(), display in any::<bool>()) {
        if let Ok(image) = math::render(&tex, display) {
            prop_assert!(image.width.is_finite() && image.height.is_finite() && image.depth.is_finite());
            #[expect(clippy::cast_possible_truncation, reason = "the caps are small whole numbers")]
            let (max_width, max_height) = (MAX_WIDTH_EM as f32, MAX_HEIGHT_EM as f32);
            prop_assert!(image.width <= max_width, "width {} for {}", image.width, tex);
            prop_assert!(image.height + image.depth <= max_height, "height {} + {} for {}", image.height, image.depth, tex);
            prop_assert!(image.svg.len() <= 4 * 1024 * 1024, "svg of {} bytes for {}", image.svg.len(), tex);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Task lists
// ---------------------------------------------------------------------------------------------

/// Every task box of a document with its state, in document order.
fn tasks(blocks: &[Block], out: &mut Vec<(usize, TaskState)>) {
    for block in blocks {
        match block {
            Block::List(list) => {
                for item in &list.items {
                    if let (Some(offset), Some(state)) = (item.task_offset, item.task) {
                        out.push((offset, state));
                    }
                    tasks(&item.blocks, out);
                }
            }
            Block::Quote(blocks)
            | Block::Aligned { blocks, .. }
            | Block::HeadingBlocks { blocks, .. } => {
                tasks(blocks, out);
            }
            Block::Alert(alert) => tasks(&alert.blocks, out),
            Block::Details(details) => tasks(&details.blocks, out),
            _ => {}
        }
    }
}

/// A line of a task-heavy body: tasks at several depths and markers, ticked either way, and
/// look-alikes that are not tasks (in code, in prose, in a table).
fn task_line() -> impl Strategy<Value = &'static str> {
    prop_oneof![
        Just("- [ ] open"),
        Just("- [x] done"),
        Just("- [X] Done"),
        Just("* [ ] star"),
        Just("1. [ ] numbered"),
        Just("  - [ ] nested"),
        Just("    - [x] deeper"),
        Just("> - [ ] quoted"),
        Just("- [ ]"),
        Just("- `[ ]` code"),
        Just("text [ ] not a task"),
        Just("| [ ] | cell |"),
        Just("```"),
        Just(""),
        Just("- é [ ] after"),
    ]
}

proptest! {
    #![proptest_config(config(256))]

    /// In any task-heavy body, toggling any task changes exactly that box's one byte, and the
    /// result parses to the same tasks at the same offsets with only that one flipped.
    ///
    /// Covers: task toggles (a toggle must edit only its own box, so
    /// concurrent text elsewhere is never rewritten) and the task offsets the view clicks on.
    #[test]
    fn toggling_a_task_flips_exactly_that_task(lines in prop::collection::vec(task_line(), 1..12), pick in any::<prop::sample::Index>()) {
        let text = lines.join("\n");
        let mut before = Vec::new();
        tasks(&parse(&text).blocks, &mut before);
        prop_assume!(!before.is_empty());
        let chosen = pick.index(before.len());
        let (offset, state) = before[chosen];
        let toggled = toggle_task(&text, offset).expect("a parsed task offset toggles");
        prop_assert_eq!(toggled.len(), text.len());
        let changed: Vec<usize> = text.bytes().zip(toggled.bytes()).enumerate().filter(|(_, (a, b))| a != b).map(|(i, _)| i).collect();
        prop_assert_eq!(changed, vec![offset]);
        let mut after = Vec::new();
        tasks(&parse(&toggled).blocks, &mut after);
        let flipped = if state == TaskState::Done { TaskState::Open } else { TaskState::Done };
        let mut expected = before.clone();
        expected[chosen] = (offset, flipped);
        prop_assert_eq!(after, expected, "{:?}", toggled);
    }
}

/// The limit's own promise for a Markdown container directly inside an HTML block element
/// at the limit: deeper Markdown containers "become their plain text", so the document is
/// at most [`MAX_DEPTH`] + 2 deep (the element at the limit and its text).
///
/// A counterexample found by
/// `any_nesting_stays_within_the_depth_limit`: 64 `<details>` (or `<blockquote>`, or
/// `<div align>`), each followed by a blank line, then `> x` was 67 deep, because
/// `push_block` built the quote at the limit and flattened only its children. Such a
/// container is now one paragraph of its text, and the text is still there.
#[test]
fn a_markdown_container_inside_html_at_the_limit_is_plain_text() {
    for opener in [
        "<details>\n\n",
        "<blockquote>\n\n",
        "<div align=\"right\">\n\n",
    ] {
        for inner in ["> x\n", "- x\n"] {
            let text = format!("{}{inner}", opener.repeat(100));
            let document = parse(&text);
            let depth = document_depth(&document);
            assert!(
                depth <= MAX_DEPTH + 2,
                "{opener:?} x100 then {inner:?}: depth {depth}"
            );
            assert!(
                format!("{document:?}").contains("Text(\"x\")"),
                "{opener:?} x100 then {inner:?}: the container's text is kept"
            );
        }
    }
}
