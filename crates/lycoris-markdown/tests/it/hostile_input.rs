//! Regression tests for hostile input: a comment anyone can post must not crash or stall the
//! app of whoever opens it.
//!
//! Each test failed, or aborted the process, before its fix. The nesting tests run on a
//! worker-sized stack, so a regression aborts the whole test binary rather than failing one
//! test: run them alone (`-E 'test(/hostile_input::/)' --no-capture`) under a memory cap
//! (`ulimit -v`) to see which.

use std::time::{Duration, Instant};

use lycoris_markdown::html::tokenize;
use lycoris_markdown::{Block, Document, Inline, MAX_DEPTH, math};

/// The stack of a GPUI background worker (Rust's default for spawned threads), where the app
/// parses Markdown.
const WORKER_STACK: usize = 2 * 1024 * 1024;

/// The longest body GitHub accepts for a comment, in characters.
const GITHUB_BODY_MAX: usize = 65_536;

/// Runs `work` on a thread with a worker's stack and returns how long it took.
fn on_worker(work: impl FnOnce() + Send + 'static) -> Duration {
    let started = Instant::now();
    std::thread::Builder::new()
        .stack_size(WORKER_STACK)
        .spawn(work)
        .unwrap()
        .join()
        .unwrap();
    started.elapsed()
}

/// A 24-byte formula asks for a width of a hundred million em, which the view
/// turns into a spacing string of hundreds of megabytes (`objects::spacing`) or a canvas of
/// that width (`display_math`).
#[test]
fn math_size_is_bounded() {
    let mut unbounded = Vec::new();
    for (tex, display) in [
        (r"\hspace{100000000em}x", false),
        (r"\hspace{100000em}x", true),
        (r"\rule{100000em}{1em}", true),
        (r"\kern{100000000em}x", false),
        (r"\rule{1em}{100000em}", true),
        (r"\raisebox{100000em}{x}", false),
    ] {
        match math::render(tex, display) {
            Ok(image) => {
                eprintln!(
                    "{tex:?} display={display}: width {} em, height {} em, svg {} bytes",
                    image.width,
                    image.height + image.depth,
                    image.svg.len()
                );
                if f64::from(image.width) > math::MAX_WIDTH_EM
                    || f64::from(image.height + image.depth) > math::MAX_HEIGHT_EM
                {
                    unbounded.push(tex);
                }
            }
            Err(error) => eprintln!("{tex:?} display={display}: refused ({error})"),
        }
    }
    assert!(unbounded.is_empty(), "unbounded formulas: {unbounded:?}");
}

/// Every `<` of an unclosed tag rescanned the rest of the input as attributes
/// (7.3 s for a 64 KB comment, optimized). Every shape of failed tag that scans far, alone
/// and with a `>` at the very end so that "no `>` follows" cannot shortcut it.
#[test]
fn unclosed_tags_tokenize_in_linear_time() {
    let mut last = Duration::ZERO;
    for count in [1_000, 2_000, 4_000, 8_000] {
        let input = "<a ".repeat(count);
        let started = Instant::now();
        let tokens = tokenize(&input);
        let took = started.elapsed();
        eprintln!(
            "tokenize(\"<a \" x {count}, {} bytes): {took:?} ({} tokens)",
            input.len(),
            tokens.len()
        );
        last = took;
    }
    for pattern in [
        "<a ",
        "<a b ",
        "</a ",
        "<! ",
        "<? ",
        "<a x=<a ",
        "<a x=\"",
        "<a x=' <b y=\"",
        "<a =",
        "<a x=y",
    ] {
        for end in ["", "=\"\">", " =\"\">"] {
            let input = pattern.repeat(GITHUB_BODY_MAX / pattern.len()) + end;
            let started = Instant::now();
            let tokens = tokenize(&input);
            let took = started.elapsed();
            eprintln!(
                "tokenize({pattern:?} up to 64 KB, then {end:?}): {took:?} ({} tokens)",
                tokens.len()
            );
            assert!(
                took < Duration::from_millis(250),
                "{pattern:?} up to 64 KB, then {end:?}, took {took:?}"
            );
        }
    }
    // End tags and declarations without a `>` look for one with a fast byte search, so the
    // rescans show only on more text: a megabyte, as GitHub's own HTML of a long thread can be.
    for pattern in ["</a ", "<! ", "<? "] {
        let input = pattern.repeat((1 << 20) / pattern.len());
        let started = Instant::now();
        let _ = tokenize(&input);
        let took = started.elapsed();
        eprintln!("tokenize({pattern:?} up to 1 MB): {took:?}");
        assert!(
            took < Duration::from_secs(1),
            "{pattern:?} up to 1 MB took {took:?}"
        );
    }
    // The largest comment GitHub accepts, through the real entry point (an HTML block).
    let body = format!("<div>{}", "<a ".repeat((GITHUB_BODY_MAX - 5) / 3));
    let took = on_worker(move || {
        let _ = lycoris_markdown::parse(&body);
    });
    eprintln!("parse(<div> + \"<a \" up to {GITHUB_BODY_MAX} bytes): {took:?}");
    assert!(
        took < Duration::from_millis(250),
        "a 64 KB comment took {took:?} (8,000 tags: {last:?})"
    );
}

/// A commit message is parsed while its view is drawn. Each closing parenthesis cut from the
/// end of a URL counted all of them again, and each `http://` that starts no URL read the text
/// after it again (17 s for 256 KB, optimized).
#[test]
fn urls_in_a_commit_message_parse_in_linear_time() {
    for (repeated, link) in [
        (")", Some("http://example.com/a".to_owned())),
        (".)", Some("http://example.com/a".to_owned())),
        (
            "()",
            Some(format!("http://example.com/a{}", "()".repeat(1 << 19))),
        ),
        ("http://", None),
        ("http://)", None),
        ("https://(http://).", None),
    ] {
        let start = if link.is_some() {
            "http://example.com/a"
        } else {
            ""
        };
        let count = (1 << 20) / repeated.len();
        let message = format!("see {start}{} end", repeated.repeat(count));
        let started = Instant::now();
        let inlines = lycoris_markdown::parse_commit_message(&message);
        let took = started.elapsed();
        eprintln!("{repeated:?} up to 1 MB: {took:?}");
        if let Some(expected) = link {
            let found = matches!(
                inlines.get(1),
                Some(Inline::Link(link)) if link.content == [Inline::Text(expected)]
            );
            assert!(found, "{repeated:?}: {} pieces", inlines.len());
        }
        assert!(
            took < Duration::from_secs(1),
            "{repeated:?} up to 1 MB took {took:?}"
        );
    }
}

/// How deep `document` nests, counting every block inside a block and every inline inside
/// an inline, walked without recursion so that a too-deep tree fails the assertion rather
/// than the test's own stack.
fn depth(document: &Document) -> usize {
    enum Node<'d> {
        Block(&'d Block),
        Inline(&'d Inline),
    }
    let mut stack: Vec<(Node<'_>, usize)> = document
        .blocks
        .iter()
        .chain(document.footnotes.iter().flat_map(|f| &f.blocks))
        .map(|block| (Node::Block(block), 1))
        .collect();
    let mut deepest = 0;
    while let Some((node, level)) = stack.pop() {
        deepest = deepest.max(level);
        let (blocks, inlines): (Vec<&Block>, Vec<&Inline>) = match node {
            Node::Block(block) => match block {
                Block::Paragraph(content) | Block::Heading { content, .. } => {
                    (vec![], content.iter().collect())
                }
                Block::Quote(blocks)
                | Block::Aligned { blocks, .. }
                | Block::HeadingBlocks { blocks, .. } => (blocks.iter().collect(), vec![]),
                Block::Alert(alert) => (alert.blocks.iter().collect(), vec![]),
                Block::List(list) => (list.items.iter().flat_map(|i| &i.blocks).collect(), vec![]),
                Block::Details(details) => (
                    details.blocks.iter().collect(),
                    details.summary.iter().collect(),
                ),
                Block::Table(table) => (
                    vec![],
                    table
                        .header
                        .iter()
                        .chain(table.rows.iter().flatten())
                        .flatten()
                        .collect(),
                ),
                Block::Code(_) | Block::Rule | Block::Math(_) => (vec![], vec![]),
            },
            Node::Inline(inline) => match inline {
                Inline::Emphasis(content)
                | Inline::Strong(content)
                | Inline::Strikethrough(content)
                | Inline::Superscript(content)
                | Inline::Subscript(content)
                | Inline::Keyboard(content)
                | Inline::Inserted(content)
                | Inline::Marked(content) => (vec![], content.iter().collect()),
                Inline::Link(link) => (vec![], link.content.iter().collect()),
                _ => (vec![], vec![]),
            },
        };
        stack.extend(blocks.into_iter().map(|b| (Node::Block(b), level + 1)));
        stack.extend(inlines.into_iter().map(|i| (Node::Inline(i), level + 1)));
    }
    deepest
}

/// Parses `body` on a worker's stack, drops the document there too (dropping recurses),
/// and checks that the tree stays within the crate's depth limit.
fn parses_shallow(name: &str, body: String) {
    let label = name.to_owned();
    let took = on_worker(move || {
        let name = label;
        let document = lycoris_markdown::parse(&body);
        let deepest = depth(&document);
        eprintln!("parse({name}): {deepest} deep");
        assert!(
            deepest <= MAX_DEPTH + 2,
            "nests {deepest} deep, past the limit of {MAX_DEPTH}"
        );
        drop(document);
    });
    eprintln!("parse({name}): {took:?}");
    assert!(took < Duration::from_secs(1), "{name} took {took:?}");
}

/// Inline: unclosed `<i>` tags nested without a limit; closing them was
/// quadratic and the resulting tree deep enough to overflow a worker's stack.
#[test]
fn deep_inline_html_parses_on_a_worker_stack() {
    for count in [1_000, 5_000, 20_000] {
        parses_shallow(&format!("<i> x {count}"), "<i>".repeat(count));
        parses_shallow(
            &format!("<em><picture> x {count}"),
            "<em><picture>".repeat(count) + "$x$" + &"</picture></em>".repeat(count),
        );
    }
}

/// Blocks: the same for block-level HTML.
#[test]
fn deep_block_html_parses_on_a_worker_stack() {
    for count in [1_000, 5_000, 20_000] {
        parses_shallow(
            &format!("<blockquote> x {count}"),
            "<blockquote>".repeat(count),
        );
        parses_shallow(
            &format!("<details><ul><li> x {count}"),
            "<details><ul><li>".repeat(count) + "x",
        );
        // An aligned container is two levels (`Aligned`, then the
        // container), which the budget once counted as one (130 deep).
        for opener in [
            "<blockquote align=center>",
            "<details align=center>",
            "<h2 align=center><blockquote>",
            "<table align=center><tr><td>",
        ] {
            parses_shallow(&format!("{opener} x {count}"), opener.repeat(count) + "x");
        }
    }
}

/// Markdown: nesting written in Markdown itself (quotes, lists, emphasis,
/// images inside image text) builds a tree as deep as the input; comrak allows any depth.
/// The limit is one budget for all kinds together.
#[test]
fn deep_markdown_parses_on_a_worker_stack() {
    let count = 5_000;
    let cases = [
        ("quotes", "> ".repeat(count) + "x"),
        (
            "lists",
            (0..count)
                .flat_map(|level| ["  ".repeat(level), "- x\n".to_owned()])
                .collect(),
        ),
        (
            "emphasis",
            format!("{}x{}", "*".repeat(count), "*".repeat(count)),
        ),
        (
            "images",
            format!("{}x{}", "![".repeat(count), "](u)".repeat(count)),
        ),
        (
            "links",
            format!("{}x{}", "[".repeat(count), "](u)".repeat(count)),
        ),
        (
            "everything at once",
            format!(
                "{}{}{}{}x{}",
                "<div>\n\n<blockquote>\n\n".repeat(30),
                "> ".repeat(30),
                "<i>".repeat(30),
                "*".repeat(30),
                "*".repeat(30),
            ),
        ),
    ];
    for (name, body) in cases {
        parses_shallow(name, body);
    }
}
