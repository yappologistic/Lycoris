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
    let mut run: Option<UrlRun> = None;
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
        let current = match run.take() {
            Some(run) if start < run.end => run.starting_at(text, start),
            _ => UrlRun::new(text, start),
        };
        let end = current.url_end(text);
        run = Some(current);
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

/// The unbroken text a URL is cut from: up to whitespace or a character that cannot be part
/// of one. A URL is the run without its trailing punctuation and unbalanced closing
/// parentheses, as GitHub's autolinker ends it.
///
/// Several `http` in one run can each be tried as the start of a URL, so what they share is
/// worked out once: a run is read once however many there are.
struct UrlRun {
    /// Where the run is read from: the URL tried now.
    start: usize,
    end: usize,
    /// The run's end without any trailing punctuation or closing parenthesis.
    core: usize,
    /// How many closing parentheses stand between `core` and `end`.
    trailing: usize,
    /// How many opening and closing parentheses stand between `start` and `end`.
    opening: usize,
    closing: usize,
}

/// Punctuation that ends a sentence rather than the URL before it.
const PUNCTUATION: [char; 10] = ['.', ',', ':', ';', '!', '?', '\'', '*', '_', '~'];

impl UrlRun {
    fn new(text: &str, start: usize) -> UrlRun {
        let rest = text.get(start..).unwrap_or_default();
        let run = rest
            .find(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '`'))
            .and_then(|end| rest.get(..end))
            .unwrap_or(rest);
        let core = run.trim_end_matches(|c| c == ')' || PUNCTUATION.contains(&c));
        UrlRun {
            start,
            end: start + run.len(),
            core: start + core.len(),
            trailing: count(run.get(core.len()..), ')'),
            opening: count(Some(run), '('),
            closing: count(Some(run), ')'),
        }
    }

    /// The same run read from a later `start`.
    fn starting_at(mut self, text: &str, start: usize) -> UrlRun {
        let passed = text.get(self.start..start);
        self.opening -= count(passed, '(').min(self.opening);
        self.closing -= count(passed, ')').min(self.closing);
        self.start = start;
        self
    }

    /// Where the URL starting at `start` ends.
    fn url_end(&self, text: &str) -> usize {
        // Each closing parenthesis without an opening one is cut from the end.
        let mut unbalanced = self.closing.saturating_sub(self.opening);
        if unbalanced >= self.trailing {
            return self.core;
        }
        let mut url = text.get(self.start..self.end).unwrap_or_default();
        loop {
            url = url.trim_end_matches(PUNCTUATION);
            match url.strip_suffix(')') {
                Some(shorter) if unbalanced > 0 => url = shorter,
                _ => return self.start + url.len(),
            }
            unbalanced -= 1;
        }
    }
}

fn count(text: Option<&str>, wanted: char) -> usize {
    text.unwrap_or_default().matches(wanted).count()
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    /// The rule as first written: the end of the URL starting `text`, read from scratch.
    fn url_length(text: &str) -> usize {
        let end = text
            .find(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '`'))
            .unwrap_or(text.len());
        let mut url = &text[..end];
        loop {
            let trimmed = url.trim_end_matches(PUNCTUATION);
            let trimmed = if trimmed.ends_with(')')
                && trimmed.matches(')').count() > trimmed.matches('(').count()
            {
                &trimmed[..trimmed.len() - 1]
            } else {
                trimmed
            };
            if trimmed.len() == url.len() {
                return url.len();
            }
            url = trimmed;
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(4096))]

        /// A run read once ends every URL in it where reading it from each start does.
        #[test]
        fn every_url_of_a_run_ends_where_the_rule_says(
            pieces in proptest::collection::vec(
                prop::sample::select(vec![
                    "http://", "https://", "(", ")", "))", ".", "?!", ":", "/", "a", "é", " ",
                    "<", "_",
                ]),
                0..24,
            )
        ) {
            let text = pieces.concat();
            let mut run: Option<UrlRun> = None;
            for (start, _) in text.match_indices("http") {
                let current = match run.take() {
                    Some(run) if start < run.end => run.starting_at(&text, start),
                    _ => UrlRun::new(&text, start),
                };
                prop_assert_eq!(
                    current.url_end(&text),
                    start + url_length(&text[start..]),
                    "{:?} from {}", text, start
                );
                run = Some(current);
            }
        }
    }
}
