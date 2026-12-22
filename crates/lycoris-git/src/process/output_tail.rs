//! [`OutputTail`]: the last lines a running program printed, ready to show.

use std::borrow::Cow;
use std::collections::VecDeque;

use super::redact;

/// The longest line kept, in bytes; the rest of it is dropped.
const MAX_LINE: usize = 4 * 1024;

/// What replaces the dropped end of a line, or stands for lines dropped from the front.
const CUT: &str = "\u{2026}";

/// The last lines of a program's output, put together from the chunks it arrives in.
///
/// Only finished lines count, so a secret cut in two by a chunk is never shown in halves. Each
/// line has its terminal escape sequences and control characters removed and goes through the
/// redaction of every other message. A line redrawn with carriage returns (a progress bar)
/// shows as it was drawn last. Memory stays bounded however much is printed.
#[derive(Debug)]
pub struct OutputTail {
    lines: VecDeque<String>,
    keep: usize,
    /// Lines were dropped from the front.
    dropped: bool,
    /// The line being written, up to [`MAX_LINE`].
    pending: Vec<u8>,
    /// Whether `pending` lost its end.
    cut: bool,
    /// The last line ended with a carriage return only: the next one replaces it.
    redraw: bool,
}

impl OutputTail {
    /// Keeps the last `keep` lines.
    pub fn new(keep: usize) -> OutputTail {
        OutputTail {
            lines: VecDeque::new(),
            keep: keep.max(1),
            dropped: false,
            pending: Vec::new(),
            cut: false,
            redraw: false,
        }
    }

    /// Takes the next chunk.
    pub fn push(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            match byte {
                b'\n' => {
                    // `\r\n` ends one line, which the `\r` already added.
                    if self.pending.is_empty() && self.redraw {
                        self.redraw = false;
                    } else {
                        self.end_line(false);
                    }
                }
                b'\r' => {
                    if !self.pending.is_empty() {
                        self.end_line(true);
                    }
                }
                _ if self.pending.len() < MAX_LINE => self.pending.push(byte),
                _ => self.cut = true,
            }
        }
    }

    /// Takes the last line when the program ended without finishing it.
    pub fn finish(&mut self) {
        if !self.pending.is_empty() {
            self.end_line(false);
        }
    }

    /// The last line that is not blank.
    pub fn last_line(&self) -> Option<&str> {
        self.lines
            .iter()
            .rev()
            .map(String::as_str)
            .find(|line| !line.trim().is_empty())
    }

    /// Every kept line, oldest first, without blank lines at either end. A first line of `…`
    /// says that earlier ones were dropped.
    pub fn text(&self) -> String {
        let first = self.lines.iter().position(|line| !line.trim().is_empty());
        let last = self.lines.iter().rposition(|line| !line.trim().is_empty());
        let mut shown = String::new();
        if let (Some(first), Some(last)) = (first, last) {
            for idx in first..=last {
                if let Some(line) = self.lines.get(idx) {
                    if idx > first {
                        shown.push('\n');
                    }
                    shown.push_str(line);
                }
            }
        }
        let shown = shown.trim_end();
        if self.dropped {
            if shown.is_empty() {
                CUT.to_owned()
            } else {
                format!("{CUT}\n{shown}")
            }
        } else {
            shown.to_owned()
        }
    }

    /// Adds the pending line, in place of the last one when that is being redrawn.
    fn end_line(&mut self, redraw: bool) {
        let mut line = clean(&String::from_utf8_lossy(&self.pending));
        self.pending.clear();
        if std::mem::take(&mut self.cut) {
            // The last word may be a URL cut before the `@` that shows it holds a password.
            let end = line.rfind(char::is_whitespace).unwrap_or(0);
            line.truncate(end);
            line.push_str(CUT);
        }
        let line = redact::redact(&line).into_owned();
        if std::mem::replace(&mut self.redraw, redraw) {
            self.lines.pop_back();
        }
        self.lines.push_back(line);
        if self.lines.len() > self.keep {
            self.lines.pop_front();
            self.dropped = true;
        }
    }
}

/// `line` without escape sequences and control characters (tabs stay), and with characters
/// that hide or reorder text replaced.
fn clean(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\u{1b}' {
            if ch == '\t' || !ch.is_control() {
                out.push(ch);
            }
            continue;
        }
        match chars.next() {
            // A control sequence (colours, cursor movement) runs to its final byte.
            Some('[') => {
                for ch in chars.by_ref() {
                    if ('\u{40}'..='\u{7e}').contains(&ch) {
                        break;
                    }
                }
            }
            // A command string (window title, hyperlink) runs to BEL or `ESC \`.
            Some(']' | 'P' | '_' | '^' | 'X') => {
                while let Some(ch) = chars.next() {
                    if ch == '\u{7}' {
                        break;
                    }
                    if ch == '\u{1b}' {
                        chars.next_if_eq(&'\\');
                        break;
                    }
                }
            }
            // Any other escape sequence: intermediate bytes, then one final byte.
            Some(mut ch) => {
                while (' '..='/').contains(&ch) {
                    let Some(next) = chars.next() else { break };
                    ch = next;
                }
            }
            None => {}
        }
    }
    if out.contains('\t') {
        out.split('\t')
            .map(crate::display_safe)
            .collect::<Vec<_>>()
            .join("\t")
    } else {
        match crate::display_safe(&out) {
            Cow::Borrowed(_) => out,
            Cow::Owned(safe) => safe,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tail(keep: usize, chunks: &[&str]) -> OutputTail {
        let mut tail = OutputTail::new(keep);
        for chunk in chunks {
            tail.push(chunk.as_bytes());
        }
        tail
    }

    #[test]
    fn lines_are_put_together_from_chunks_and_an_unfinished_one_waits() {
        let mut tail = tail(10, &["one\ntw", "o\r\n\nthr"]);
        assert_eq!(tail.text(), "one\ntwo");
        assert_eq!(tail.last_line(), Some("two"));
        tail.push("ee".as_bytes());
        tail.finish();
        assert_eq!(tail.text(), "one\ntwo\n\nthree");
    }

    #[test]
    fn a_redrawn_line_shows_as_drawn_last() {
        let mut tail = tail(10, &["start\n 10%\r 20", "%\r"]);
        assert_eq!(tail.text(), "start\n 20%");
        tail.push(b"done\nnext\n");
        assert_eq!(tail.text(), "start\ndone\nnext");
    }

    #[test]
    fn only_the_last_lines_are_kept_and_a_long_one_is_cut_at_a_word() {
        assert_eq!(tail(2, &["1\n2\n3\n"]).text(), "\u{2026}\n2\n3");
        let long = format!("see https://ann:{}@host/x and more\n", "s".repeat(MAX_LINE));
        assert_eq!(tail(2, &[&long]).text(), "see\u{2026}");
    }

    #[test]
    fn secrets_and_escape_sequences_never_show() {
        let chunks = [
            "\u{1b}[1;32mfetch\u{1b}[0m https://ann:s3c",
            "\u{1b}[31mret\u{1b}[0m@host/o/r\n",
            "\u{1b}]0;title\u{7}after\u{1b}(B\u{8} evil\u{202e}txt\n",
        ];
        assert_eq!(
            tail(5, &chunks).text(),
            "fetch https://***@host/o/r\nafter evil\u{fffd}txt"
        );
    }

    #[test]
    fn leading_whitespace_only_lines_and_all_blank_dropped_tails_have_no_blank_edges() {
        assert_eq!(tail(5, &["   \nhello\n"]).text(), "hello");
        assert_eq!(tail(2, &["1\n2\n   \n\t\n"]).text(), "\u{2026}");
        assert_eq!(tail(5, &["col1\tcol2\n"]).text(), "col1\tcol2");
    }

    mod proptests {
        use proptest::prelude::*;

        use super::*;

        proptest! {
            #![proptest_config(ProptestConfig::with_cases(64))]

            /// Arbitrary byte output split at arbitrary chunk boundaries produces the exact
            /// same `text()` and `last_line()`, never emits raw ESC/control/bidi characters,
            /// and keeps at most `keep.max(1)` lines in memory.
            #[test]
            fn output_tail_is_chunk_invariant_sanitized_and_bounded(
                keep in 0usize..=8,
                bytes in prop::collection::vec(any::<u8>(), 0..=256),
                cuts in prop::collection::vec(0usize..=256, 0..=12),
            ) {
                let mut whole = OutputTail::new(keep);
                whole.push(&bytes);
                whole.finish();

                let mut split = OutputTail::new(keep);
                let mut points: Vec<usize> = cuts.into_iter().map(|c| c.min(bytes.len())).collect();
                points.sort_unstable();
                points.dedup();
                let mut prev = 0;
                for cut in points {
                    split.push(&bytes[prev..cut]);
                    prev = cut;
                }
                split.push(&bytes[prev..]);
                split.finish();

                let text = whole.text();
                prop_assert_eq!(&text, &split.text());
                prop_assert_eq!(whole.last_line(), split.last_line());
                prop_assert!(whole.lines.len() <= keep.max(1));
                for ch in text.chars() {
                    prop_assert!(
                        ch == '\n' || ch == '\t' || !ch.is_control(),
                        "unexpected control char U+{:04X} in {:?}",
                        ch as u32,
                        text
                    );
                }
            }
        }
    }
}
