//! Math delimiters as GitHub finds them.
//!
//! GitHub looks for math after Markdown is parsed, in the text of the rendered HTML (see
//! [`inline`](crate::inline)), so backslash escapes are already gone (`$\{x\}$` is the TeX
//! `{x}`), emphasis wins over math (`$a*b*c$` is emphasis), and math never spans a line
//! break, a tag or a link. Its rules, checked against `POST /markdown` on 2026-12-04:
//!
//! - **Inline:** `$…$`. The opening `$` starts a text (after a tag, a code span or a line
//!   break counts), or follows whitespace or `(`; any other character before it makes it
//!   text (`x$y$`, `-$y$`, `[$y$` hold no math). It is followed by a character that is not
//!   whitespace. The next `$` closes it if it is not preceded by whitespace or a backslash
//!   and not followed by a letter, digit or `_`. Otherwise the opening `$` is plain text and
//!   the search goes on from the character after it (`$5 and $10` holds no math, `$ab$x`
//!   neither, and in `$a$b$c$` no `$` opens). A single `$` closes at the first `$` of a
//!   longer run: `$a$$b$` is the math `a`, then text. When both `$` are followed by `{`
//!   they are template placeholders, not math: `${a}/${b}` and
//!   `${{ matrix.shard }}/${{ inputs.shards }}` are text, `${a}/$ b` is math.
//! - `$$…$$` inside a line follows the same rules with doubled delimiters; it is inline math
//!   in TeX's display style. A run of three or more `$` is text.
//! - `` $`…`$ ``: a code span between a `$` and a `$` is math with the code's text kept
//!   exactly, escapes and all.
//! - **Not under emphasis:** text inside `_…_`, `*…*`, `<em>` or a raw `<b>`, at any depth,
//!   holds no math (`_$y$_` is `$y$` in italics); `**…**`, `<strong>`, `<i>`, `~~…~~` and
//!   the other tags do ([`Scope::NoMath`](crate::inline::Scope)).
//! - **Display:** a paragraph that is exactly `$$ … $$`, possibly over several lines
//!   ([`display_paragraph`]). A ```` ```math ```` block is display math too (the parser).

use crate::{
    document::Inline,
    inline::{Segment, plain_text},
};

/// The TeX source of a paragraph that is exactly `$$ … $$`, or `None`.
///
/// The paragraph's lines join with line breaks. Emphasis inside reads back as Markdown
/// (`_c_`, `**c**`) and code spans keep their backticks, which is what GitHub hands its math
/// renderer; any other inline node (a link, an image) means it is not math.
pub(crate) fn display_paragraph(segments: &[Segment]) -> Option<String> {
    let mut source = String::new();
    for segment in segments {
        match segment {
            Segment::Text(text) => source.push_str(text),
            Segment::Code(code) => {
                source.push('`');
                source.push_str(code);
                source.push('`');
            }
            Segment::Boundary => {}
            Segment::Node(Inline::SoftBreak | Inline::LineBreak) => source.push('\n'),
            Segment::Node(Inline::Emphasis(content)) => {
                source.push('_');
                source.push_str(&plain_text(content));
                source.push('_');
            }
            Segment::Node(Inline::Strong(content)) => {
                source.push_str("**");
                source.push_str(&plain_text(content));
                source.push_str("**");
            }
            Segment::Node(_) => return None,
        }
    }
    let source = source.trim();
    let inner = source.strip_prefix("$$")?.strip_suffix("$$")?;
    (!inner.trim().is_empty() && !inner.contains("$$")).then(|| inner.trim().to_owned())
}

/// `segments` with inline math split out of their text and `` $`…`$ `` code spans turned into
/// math.
pub(crate) fn inline_math(segments: Vec<Segment>) -> Vec<Segment> {
    let segments = code_math(segments);
    let mut out = Vec::with_capacity(segments.len());
    for segment in segments {
        match segment {
            Segment::Text(text) if text.contains('$') => split_math(&text, &mut out),
            segment => out.push(segment),
        }
    }
    out
}

/// Turns every code span directly between a text ending in `$` and a text starting with `$`
/// into math, taking those two dollars.
fn code_math(segments: Vec<Segment>) -> Vec<Segment> {
    let mut out: Vec<Segment> = Vec::with_capacity(segments.len());
    let mut iter = segments.into_iter().peekable();
    while let Some(segment) = iter.next() {
        let Segment::Code(code) = segment else {
            out.push(segment);
            continue;
        };
        let opens = matches!(out.last(), Some(Segment::Text(text)) if ends_with_lone_dollar(text));
        let closes = matches!(iter.peek(), Some(Segment::Text(text)) if text.starts_with('$') && !text.starts_with("$$"));
        if !(opens && closes) {
            out.push(Segment::Code(code));
            continue;
        }
        if let Some(Segment::Text(text)) = out.last_mut() {
            text.pop();
        }
        out.push(Segment::Node(Inline::Math {
            tex: code,
            display: false,
        }));
        if let Some(Segment::Text(text)) = iter.next() {
            out.push(Segment::Text(text.get(1..).unwrap_or_default().to_owned()));
        }
    }
    out
}

/// Whether `text` ends with a `$` that may open math: not part of `$$`, and starting the
/// text or after whitespace or `(`.
fn ends_with_lone_dollar(text: &str) -> bool {
    text.strip_suffix('$').is_some_and(|before| {
        before
            .chars()
            .next_back()
            .is_none_or(|c| c.is_whitespace() || c == '(')
    })
}

/// Appends `text` split into text and inline math.
fn split_math(text: &str, out: &mut Vec<Segment>) {
    let bytes = text.as_bytes();
    let mut emitted = 0;
    let mut at = 0;
    while let Some(offset) = text.get(at..).and_then(|rest| rest.find('$')) {
        let open = at + offset;
        let run = dollar_run(bytes, open);
        let content_start = open + run;
        at = content_start;
        let opens_here = text
            .get(..open)
            .and_then(|before| before.chars().next_back())
            .is_none_or(|c| c.is_whitespace() || c == '(');
        let followed = text
            .get(content_start..)
            .and_then(|rest| rest.chars().next())
            .is_some_and(|c| !c.is_whitespace());
        if run > 2 || !opens_here || !followed {
            continue;
        }
        let Some(close) = text
            .get(content_start..)
            .and_then(|rest| rest.find('$'))
            .map(|offset| content_start + offset)
        else {
            break;
        };
        let after = close + run;
        // A single `$` closes at the first `$` of a longer run (`$a$$b$` holds `a`).
        let closes = (run == 1 || dollar_run(bytes, close) == run)
            && text
                .get(..close)
                .and_then(|before| before.chars().next_back())
                .is_some_and(|c| !c.is_whitespace() && c != '\\')
            && !text
                .get(after..)
                .and_then(|rest| rest.chars().next())
                .is_some_and(|c| c.is_alphanumeric() || c == '_');
        // Template placeholders, not math: `${a}/${b}`, `${{ matrix.x }}/${{ inputs.n }}`.
        let placeholders = text
            .get(content_start..)
            .is_some_and(|rest| rest.starts_with('{'))
            && text.get(after..).is_some_and(|rest| rest.starts_with('{'));
        if !closes || placeholders {
            continue;
        }
        if open > emitted {
            push_segment_text(out, text.get(emitted..open).unwrap_or_default());
        }
        out.push(Segment::Node(Inline::Math {
            tex: text
                .get(content_start..close)
                .unwrap_or_default()
                .to_owned(),
            display: run == 2,
        }));
        emitted = after;
        at = after;
    }
    push_segment_text(out, text.get(emitted..).unwrap_or_default());
}

/// The number of `$` in the run starting at `at`.
fn dollar_run(bytes: &[u8], at: usize) -> usize {
    bytes
        .get(at..)
        .map_or(0, |rest| rest.iter().take_while(|&&b| b == b'$').count())
}

fn push_segment_text(out: &mut Vec<Segment>, text: &str) {
    if !text.is_empty() {
        out.push(Segment::Text(text.to_owned()));
    }
}
