//! The two places GitHub renders text that is not Markdown: titles and commit messages.
//!
//! Checked against the `titleHTML`, `messageHeadlineHTML` and `messageBodyHTML` GitHub's
//! API returns for every pull request and commit of a busy repository (2026-12-04):
//!
//! - A **title** shows its code spans in the code font and nothing else: `#253`, `@user`,
//!   emphasis and URLs stay text.
//! - A **commit message** is plain text: backticks, asterisks and HTML stay as typed and
//!   its lines and blank lines are kept. URLs, `#123`, `owner/repo#123`, `GH-123`, `@user`
//!   and commit hashes become links, by the same rules as in Markdown.

use crate::document::{CommitReference, Destination, Inline, Link, retain};
use crate::references::{push_text, push_with_references};

/// A title's inline content: text and code spans.
pub fn parse_title(title: &str) -> Vec<Inline> {
    let mut out = Vec::new();
    let mut rest = title;
    while let Some(start) = rest.find('`') {
        let (before, from) = rest.split_at(start);
        let run = backtick_run(from);
        let after = from.get(run..).unwrap_or_default();
        let Some(close) = closing_run(after, run) else {
            // No closing run of the same length: the backticks are text.
            push_text(&mut out, rest.get(..start + run).unwrap_or(rest));
            rest = after;
            continue;
        };
        push_text(&mut out, before);
        let (content, closing) = after.split_at(close);
        out.push(Inline::Code(code_span_text(content)));
        rest = closing.get(run..).unwrap_or_default();
    }
    push_text(&mut out, rest);
    out
}

/// A commit message's inline content: its text with line breaks kept, and links. Commit
/// hashes are kept when they [look like one](CommitReference::looks_like_hash).
pub fn parse_commit_message(message: &str) -> Vec<Inline> {
    let mut out = Vec::new();
    for (index, line) in message.trim_end().lines().enumerate() {
        if index > 0 {
            out.push(Inline::LineBreak);
        }
        push_with_urls(line, &mut out);
    }
    retain(&mut out, &mut CommitReference::looks_like_hash);
    out
}

/// The number of backticks starting `text`.
fn backtick_run(text: &str) -> usize {
    text.bytes().take_while(|&b| b == b'`').count()
}

/// The offset in `text` of the next run of exactly `length` backticks.
fn closing_run(text: &str, length: usize) -> Option<usize> {
    let mut at = 0;
    while let Some(offset) = text.get(at..)?.find('`') {
        let start = at + offset;
        let run = backtick_run(text.get(start..).unwrap_or_default());
        if run == length {
            return Some(start);
        }
        at = start + run;
    }
    None
}

/// A code span's content as `CommonMark` shows it: one space stripped from each end when
/// both ends have one and the content is not only spaces.
fn code_span_text(content: &str) -> String {
    let stripped = content
        .strip_prefix(' ')
        .and_then(|inner| inner.strip_suffix(' '))
        .filter(|_| !content.trim().is_empty());
    stripped.unwrap_or(content).to_owned()
}

/// Appends `text` with its bare `http`/`https` URLs as links and the rest scanned for
/// references.
fn push_with_urls(text: &str, out: &mut Vec<Inline>) {
    let mut emitted = 0;
    let mut cursor = 0;
    while let Some(offset) = text.get(cursor..).and_then(|rest| rest.find("http")) {
        let start = cursor + offset;
        cursor = start + 4;
        let (before, rest) = text.split_at(start);
        if !(rest.starts_with("https://") || rest.starts_with("http://")) {
            continue;
        }
        if before
            .chars()
            .next_back()
            .is_some_and(char::is_alphanumeric)
        {
            continue;
        }
        let end = start + url_length(rest);
        let url = text.get(start..end).unwrap_or_default();
        if url.ends_with("://") {
            continue;
        }
        push_with_references(text.get(emitted..start).unwrap_or_default(), out);
        out.push(Inline::Link(Link {
            destination: Destination::new(url),
            title: None,
            content: vec![Inline::Text(url.to_owned())],
        }));
        emitted = end;
        cursor = end;
    }
    push_with_references(text.get(emitted..).unwrap_or_default(), out);
}

/// The length of the URL starting `text`: up to whitespace or a character that cannot be
/// part of one, without trailing punctuation or an unbalanced closing parenthesis, as
/// GitHub's autolinker ends it.
fn url_length(text: &str) -> usize {
    let end = text
        .find(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '`'))
        .unwrap_or(text.len());
    let mut url = text.get(..end).unwrap_or(text);
    loop {
        let trimmed = url.trim_end_matches(['.', ',', ':', ';', '!', '?', '\'', '*', '_', '~']);
        let trimmed = if trimmed.ends_with(')')
            && trimmed.matches(')').count() > trimmed.matches('(').count()
        {
            trimmed.strip_suffix(')').unwrap_or(trimmed)
        } else {
            trimmed
        };
        if trimmed.len() == url.len() {
            return url.len();
        }
        url = trimmed;
    }
}
