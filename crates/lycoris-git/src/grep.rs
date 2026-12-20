//! Searching the text of a commit's files ([`Repository::grep`]), streamed from
//! `git grep`.
//!
//! The search is git's own (`git grep -n -I --column -z`), so what it finds at a commit is
//! exactly what the command line finds: binary files are skipped (`-I`), and each matching
//! line comes with its line number and the column of its first match. Every match is handed
//! to the caller's sink the moment git prints it, through `GitCommand::on_stdout`: a view
//! shows the first results while git is still reading the rest of the tree.
//!
//! - **The pattern** is a fixed string (`-F`) unless [`GrepQuery::regex`] asks for an
//!   extended regular expression (`-E`); a pattern git rejects is an outcome
//!   ([`GrepOutcome::InvalidPattern`]) with git's own words, not an error.
//! - **The limit** bounds what a broad pattern can produce: at `limit` matching lines the
//!   read stops git and reports [`GrepOutcome::Capped`]. Lines are also cut at
//!   [`MAX_LINE_BYTES`], so one minified file cannot hold megabytes of previews.
//! - **The tree** is a commit, searched from the object database (never the working tree),
//!   so the result does not depend on what is checked out.
//!
//! # Threading
//!
//! Blocking; run on a background executor. The sink is called on the calling thread.
//! Setting the [`Interrupt`] stops git (the whole process group) and returns
//! [`GitError::Cancelled`]; matches already handed to the sink stay valid. Reaching the
//! limit sets the same flag, so one flag serves one search.

use bstr::{BStr, BString, ByteSlice as _};

use crate::{GitError, Interrupt, Oid, Repository};

/// The longest line preview kept, in bytes; a longer matching line is cut there (at a
/// character boundary when it is UTF-8) and marked [`GrepMatch::truncated`].
pub const MAX_LINE_BYTES: usize = 1024;

/// What to search for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GrepQuery {
    /// The text or pattern. An empty pattern matches nothing: the search ends at once.
    pub pattern: String,
    /// Whether `pattern` is an extended regular expression (`-E`) instead of a fixed string
    /// (`-F`).
    pub regex: bool,
    /// Whether letter case matters; when it does not, the search runs with `-i`.
    pub case_sensitive: bool,
}

/// One matching line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GrepMatch {
    /// The file, relative to the repository's root.
    pub path: BString,
    /// The line's number, 1-based.
    pub line: u32,
    /// The byte column of the line's first match, 1-based.
    pub column: u32,
    /// The line's text without its line ending, at most [`MAX_LINE_BYTES`] long.
    pub text: BString,
    /// Whether `text` was cut.
    pub truncated: bool,
}

/// How a search ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GrepOutcome {
    /// git searched every file; the sink has every matching line.
    Done,
    /// The limit was reached and git was stopped: there may be more matches.
    Capped,
    /// git rejected the pattern (an unbalanced parenthesis, a bad range), in git's words.
    InvalidPattern(String),
}

impl Repository {
    /// Searches the files of commit `commit` for `query`, handing each matching line to
    /// `sink` as git prints it, up to `limit` lines: `git grep -n -I --column -z [-i] -F|-E
    /// -e <pattern> <commit> --`.
    ///
    /// A background read that takes no locks and downloads nothing. Blocks; see the module
    /// docs for cancellation.
    pub fn grep(
        &self,
        commit: Oid,
        query: &GrepQuery,
        limit: usize,
        mut sink: impl FnMut(GrepMatch),
        interrupt: &Interrupt,
    ) -> Result<GrepOutcome, GitError> {
        if query.pattern.is_empty() || limit == 0 {
            return Ok(GrepOutcome::Done);
        }
        let mut parser = GrepParser::default();
        let mut delivered = 0usize;
        let mut capped = false;
        let mut command =
            self.blob_read()
                .args(["grep", "-n", "-I", "--column", "-z", "--no-color"]);
        if !query.case_sensitive {
            command = command.arg("-i");
        }
        let result = command
            .arg(if query.regex { "-E" } else { "-F" })
            .arg("-e")
            .arg(&query.pattern)
            // A full object id never reads as an option, and `--` ends the trees.
            .arg(commit.to_string())
            .arg("--")
            .on_stdout(|chunk| {
                if capped {
                    return;
                }
                parser.push(chunk, &mut |found| {
                    if delivered < limit {
                        delivered += 1;
                        sink(found);
                    }
                    if delivered == limit && !capped {
                        capped = true;
                        interrupt.interrupt();
                    }
                });
            })
            .run(interrupt);
        if capped {
            // git was stopped on purpose (or ended just as the limit was reached).
            return Ok(GrepOutcome::Capped);
        }
        let output = result?;
        match output.code() {
            // 0: matches; 1: none.
            Some(0 | 1) => Ok(GrepOutcome::Done),
            _ => match invalid_pattern(output.stderr.as_bstr()) {
                Some(reason) => Ok(GrepOutcome::InvalidPattern(reason)),
                None => Err(output.into_failure()),
            },
        }
    }
}

/// git's complaint about the pattern, from `fatal: -e option, '<pattern>': <reason>` (older
/// gits say `command line, '<pattern>': <reason>`).
fn invalid_pattern(stderr: &BStr) -> Option<String> {
    let line = stderr
        .lines()
        .find(|line| line.contains_str("-e option, '") || line.contains_str("command line, '"))?;
    let (_, reason) = line.rsplit_once_str("': ")?;
    Some(reason.to_str_lossy().trim().to_owned())
}

/// Parses `git grep -n --column -z <commit>` output as it arrives: records of
/// `<commit>:<path> NUL <line> NUL <column> NUL <text> LF`. A record cut by a chunk boundary
/// waits for the rest.
#[derive(Debug, Default)]
struct GrepParser {
    /// The bytes of the record not yet complete.
    pending: Vec<u8>,
}

impl GrepParser {
    fn push(&mut self, chunk: &[u8], sink: &mut dyn FnMut(GrepMatch)) {
        self.pending.extend_from_slice(chunk);
        let mut consumed = 0;
        while let Some(record) = self.pending.get(consumed..) {
            let Some((found, length)) = parse_record(record) else {
                break;
            };
            consumed += length;
            if let Some(found) = found {
                sink(found);
            }
        }
        self.pending.drain(..consumed);
    }
}

/// The first complete record of `bytes` and its length with the line ending, or `None`
/// while the record is incomplete. A record this parser cannot read (never printed by a
/// supported git) is skipped: `Some((None, length))`.
fn parse_record(bytes: &[u8]) -> Option<(Option<GrepMatch>, usize)> {
    // The three NULs come first; a path cannot contain NUL, but the text can hold anything
    // except the line feed that ends it.
    let name_end = bytes.find_byte(0)?;
    let line_end = name_end + 1 + bytes.get(name_end + 1..)?.find_byte(0)?;
    let column_end = line_end + 1 + bytes.get(line_end + 1..)?.find_byte(0)?;
    let text_end = column_end + 1 + bytes.get(column_end + 1..)?.find_byte(b'\n')?;
    let length = text_end + 1;
    let number = |range: std::ops::Range<usize>| -> Option<u32> {
        bytes.get(range)?.to_str().ok()?.parse().ok()
    };
    let found = (|| {
        // `<commit>:<path>`: the commit is hexadecimal, so the first colon ends it.
        let (_, path) = bytes.get(..name_end)?.split_once_str(":")?;
        let line = number(name_end + 1..line_end)?;
        let column = number(line_end + 1..column_end)?;
        let full = bytes.get(column_end + 1..text_end)?;
        let full = full.strip_suffix(b"\r").unwrap_or(full);
        let (text, truncated) = preview(full);
        Some(GrepMatch {
            path: path.into(),
            line,
            column,
            text: text.into(),
            truncated,
        })
    })();
    Some((found, length))
}

/// `line` cut to [`MAX_LINE_BYTES`], at a character boundary when it is UTF-8 there.
fn preview(line: &[u8]) -> (&[u8], bool) {
    if line.len() <= MAX_LINE_BYTES {
        return (line, false);
    }
    let mut end = MAX_LINE_BYTES;
    // A UTF-8 continuation byte is `10xxxxxx`: step back to the start of its character.
    while end > MAX_LINE_BYTES - 4 && line.get(end).is_some_and(|byte| byte & 0xC0 == 0x80) {
        end -= 1;
    }
    (line.get(..end).unwrap_or(line), true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collect(chunks: &[&[u8]]) -> Vec<GrepMatch> {
        let mut parser = GrepParser::default();
        let mut found = Vec::new();
        for chunk in chunks {
            parser.push(chunk, &mut |one| found.push(one));
        }
        found
    }

    #[test]
    fn records_split_anywhere_parse_the_same() {
        let output: &[u8] =
            b"abc123:src/a b.rs\x002\x005\x00    let x = \"a:b\";\nabc123:d/c.txt\x0010\x001\x00let y\r\n";
        let whole = collect(&[output]);
        assert_eq!(whole.len(), 2);
        assert_eq!(whole[0].path, "src/a b.rs");
        assert_eq!((whole[0].line, whole[0].column), (2, 5));
        assert_eq!(whole[0].text, "    let x = \"a:b\";");
        assert_eq!(whole[1].path, "d/c.txt");
        assert_eq!((whole[1].line, whole[1].column), (10, 1));
        assert_eq!(whole[1].text, "let y", "a carriage return is not text");
        for cut in 1..output.len() {
            let (head, tail) = output.split_at(cut);
            assert_eq!(collect(&[head, tail]), whole, "cut at {cut}");
        }
    }

    #[test]
    fn a_long_line_is_cut_at_a_character_boundary() {
        let mut line = "x".repeat(MAX_LINE_BYTES - 1);
        line.push('é');
        line.push_str("tail");
        let (text, truncated) = preview(line.as_bytes());
        assert!(truncated);
        assert_eq!(
            text.len(),
            MAX_LINE_BYTES - 1,
            "the two-byte character is left out whole"
        );
        assert!(text.to_str().is_ok());
        assert_eq!(preview(b"short"), (b"short".as_slice(), false));
    }

    #[test]
    fn gits_pattern_complaint_is_read_from_either_wording() {
        assert_eq!(
            invalid_pattern(b"fatal: -e option, '(': Unmatched ( or \\(\n".as_bstr()),
            Some("Unmatched ( or \\(".to_owned())
        );
        assert_eq!(
            invalid_pattern(b"fatal: command line, '[': Unmatched [, [^\n".as_bstr()),
            Some("Unmatched [, [^".to_owned())
        );
        assert_eq!(
            invalid_pattern(b"fatal: bad object deadbeef\n".as_bstr()),
            None
        );
    }
}
