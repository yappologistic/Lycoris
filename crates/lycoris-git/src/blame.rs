//! Blame: which commit last changed each line of a file ([`Repository::blame`]).
//!
//! The answer is git's own (`git blame --incremental`), so moves inside a file, renames and
//! merges are attributed exactly as on the command line. git reports its findings as it
//! makes them, newest commits first and in no particular line order; each finding (a
//! [`BlameChunk`]: a run of lines from one commit) reaches the caller's sink the moment git
//! prints it, through `GitCommand::on_stdout`. A view draws the file at once
//! ([`Repository::blame_file`], one in-process read) and fills its margin as chunks arrive.
//!
//! Stepping back ("blame prior to this commit") is another blame, of
//! [`BlamePrevious::path`] at [`BlamePrevious::commit`]: git names both for every commit
//! that has a parent holding the file.
//!
//! Like the file history, blame never downloads: in a partial clone a missing file content
//! is [`BlameOutcome::MissingObjects`] (see `file_log`'s module docs).
//!
//! # Threading
//!
//! Blocking; run on a background executor. The sink is called on the calling thread. Setting
//! the [`Interrupt`] stops git (the whole process group) and returns
//! [`GitError::Cancelled`].

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use bstr::{BStr, BString, ByteSlice as _};

use crate::file_log::{HistoryRead, Records, unquote_path};
use crate::{GitError, Interrupt, Oid, Repository};

/// How much of a file git looks at to call it binary (a NUL byte in its first 8000 bytes).
const BINARY_SNIFF_BYTES: usize = 8000;

/// The commit a blamed line comes from, as far as blame reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlameCommit {
    /// The commit.
    pub oid: Oid,
    /// The author's name, after `.mailmap`.
    pub author: BString,
    /// The author's email address, without the angle brackets.
    pub author_mail: BString,
    /// When it was authored, in seconds since the Unix epoch.
    pub author_time: i64,
    /// The subject line.
    pub summary: BString,
    /// Where the file was just before this commit; `None` when the commit added the file.
    pub previous: Option<BlamePrevious>,
    /// The blame stopped here without looking further (the edge of a shallow clone): the
    /// lines may be older than this commit.
    pub boundary: bool,
}

/// The file one step back from a blamed commit: what "blame prior to this commit" blames.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlamePrevious {
    /// The parent commit that holds the earlier version.
    pub commit: Oid,
    /// The file's path there (another name before a rename).
    pub path: BString,
}

/// A run of consecutive lines that one commit last changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlameChunk {
    /// The commit, shared by every chunk it is blamed for.
    pub commit: Arc<BlameCommit>,
    /// The first line of the run in the blamed file, counting from 1.
    pub final_line: u32,
    /// The first line of the run in the commit's version of the file, counting from 1.
    pub original_line: u32,
    /// How many lines the run has.
    pub lines: u32,
    /// The file's path in that commit.
    pub path: BString,
}

/// How a blame ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlameOutcome {
    /// Every line was attributed.
    Done,
    /// The commit has no file at the path (nothing there, a directory, or a submodule).
    NotFound,
    /// The file is binary: there are no lines to attribute.
    Binary,
    /// A partial clone lacks file contents the blame needs. Chunks handed to the sink before
    /// that are right; the rest is unknown.
    MissingObjects,
}

/// A file as the blame view first shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BlameFile {
    /// The file's text.
    Text(Vec<u8>),
    /// The commit has no file at the path.
    NotFound,
    /// The file is binary.
    Binary,
    /// The partial clone does not have the file's contents.
    MissingObjects,
}

impl Repository {
    /// The contents of `path` in commit `at`, classified for a blame: one read of the object
    /// database, no subprocess. A blame of anything but [`BlameFile::Text`] would end in the
    /// outcome of the same name. Blocks.
    pub fn blame_file(&self, path: &BStr, at: Oid) -> Result<BlameFile, GitError> {
        let repo = self.gix();
        let Ok(relative) = path.to_path() else {
            return Ok(BlameFile::NotFound);
        };
        if path.is_empty() || relative.is_absolute() {
            return Ok(BlameFile::NotFound);
        }
        let tree = repo
            .find_commit(gix::ObjectId::from(at))
            .and_then(|commit| commit.tree())
            .map_err(|_| GitError::NotFound {
                what: format!("commit {at}"),
            })?;
        let entry = tree
            .lookup_entry_by_path(Path::new(relative))
            .map_err(|error| GitError::gix(format!("cannot look up {path}"), error))?;
        let Some(entry) = entry.filter(|entry| entry.mode().is_blob()) else {
            return Ok(BlameFile::NotFound);
        };
        let object = repo
            .try_find_object(entry.object_id())
            .map_err(|error| GitError::gix(format!("cannot read {path}"), error))?;
        let Some(object) = object else {
            // The tree names a blob the object database does not have.
            return if self.is_partial_clone() {
                Ok(BlameFile::MissingObjects)
            } else {
                Err(GitError::NotFound {
                    what: format!("the contents of {path} in {}", at.short(7)),
                })
            };
        };
        let data = object.detach().data;
        let sniffed = data.get(..BINARY_SNIFF_BYTES).unwrap_or(&data);
        if sniffed.contains(&0) {
            return Ok(BlameFile::Binary);
        }
        Ok(BlameFile::Text(data))
    }

    /// Attributes every line of `path` as it is in commit `at`: `git blame --incremental <at>
    /// -- <path>`, each run of lines handed to `sink` as git finds it (newest commits first,
    /// in no line order). Together the chunks cover every line exactly once.
    ///
    /// A background read that takes no locks and downloads nothing. Blocks.
    pub fn blame(
        &self,
        path: &BStr,
        at: Oid,
        mut sink: impl FnMut(BlameChunk),
        interrupt: &Interrupt,
    ) -> Result<BlameOutcome, GitError> {
        match self.blame_file(path, at)? {
            BlameFile::Text(_) => {}
            BlameFile::NotFound => return Ok(BlameOutcome::NotFound),
            BlameFile::Binary => return Ok(BlameOutcome::Binary),
            BlameFile::MissingObjects => return Ok(BlameOutcome::MissingObjects),
        }
        let mut parser = BlameParser::default();
        let read = HistoryRead::Blame {
            path: path.to_owned(),
            at,
        };
        let output = self
            .blob_read()
            .args(read.args())
            .on_stdout(|chunk| parser.push(chunk, &mut sink))
            .run(interrupt)?;
        parser.finish(&mut sink);
        if output.success() {
            return Ok(BlameOutcome::Done);
        }
        if self.is_missing_objects(&output) {
            return Ok(BlameOutcome::MissingObjects);
        }
        Err(output.into_failure())
    }
}

/// The entry being read: its header line's numbers and, for a commit seen for the first
/// time, the commit's details so far.
#[derive(Debug)]
struct Entry {
    oid: Oid,
    original_line: u32,
    final_line: u32,
    lines: u32,
    /// `Some` while the commit's details are being read (its first entry).
    details: Option<BlameCommit>,
}

/// Parses `git blame --incremental`: per entry a header line `<id> <original line> <final
/// line> <count>`, tagged detail lines the first time a commit appears, and a closing
/// `filename <path>` line. Unknown tags are skipped, as git's documentation asks.
#[derive(Debug)]
struct BlameParser {
    records: Records,
    commits: HashMap<Oid, Arc<BlameCommit>>,
    entry: Option<Entry>,
}

impl Default for BlameParser {
    fn default() -> Self {
        BlameParser {
            records: Records::new(b'\n'),
            commits: HashMap::new(),
            entry: None,
        }
    }
}

impl BlameParser {
    fn push(&mut self, chunk: &[u8], sink: &mut impl FnMut(BlameChunk)) {
        // The splitter is moved out so its callback can borrow the rest of the parser.
        let mut records = std::mem::replace(&mut self.records, Records::new(b'\n'));
        records.push(chunk, |line| self.line(line, sink));
        self.records = records;
    }

    fn finish(&mut self, sink: &mut impl FnMut(BlameChunk)) {
        let tail = self.records.finish();
        if !tail.is_empty() {
            self.line(&tail, sink);
        }
    }

    fn line(&mut self, line: &[u8], sink: &mut impl FnMut(BlameChunk)) {
        let Some(entry) = self.entry.as_mut() else {
            self.entry = self.header(line);
            return;
        };
        let (tag, value) = line.split_once_str(" ").unwrap_or((line, b""));
        if tag == b"filename" {
            let Some(entry) = self.entry.take() else {
                return;
            };
            let commit = match entry.details {
                Some(details) => {
                    let commit = Arc::new(details);
                    self.commits.insert(entry.oid, Arc::clone(&commit));
                    commit
                }
                None => match self.commits.get(&entry.oid) {
                    Some(commit) => Arc::clone(commit),
                    // git gives a commit's details with its first entry; without them the
                    // entry cannot be shown.
                    None => return,
                },
            };
            sink(BlameChunk {
                commit,
                final_line: entry.final_line,
                original_line: entry.original_line,
                lines: entry.lines,
                path: unquote_path(value),
            });
            return;
        }
        let Some(details) = entry.details.as_mut() else {
            return;
        };
        match tag {
            b"author" => details.author = value.into(),
            b"author-mail" => {
                let mail = value.strip_prefix(b"<").unwrap_or(value);
                details.author_mail = mail.strip_suffix(b">").unwrap_or(mail).into();
            }
            b"author-time" => {
                details.author_time = value
                    .to_str()
                    .ok()
                    .and_then(|time| time.parse().ok())
                    .unwrap_or(0);
            }
            b"summary" => details.summary = value.into(),
            b"boundary" => details.boundary = true,
            b"previous" => {
                details.previous = value.split_once_str(" ").and_then(|(hex, path)| {
                    Some(BlamePrevious {
                        commit: hex.to_str().ok()?.parse().ok()?,
                        path: unquote_path(path),
                    })
                });
            }
            _ => {}
        }
    }

    /// The entry a header line starts; `None` for a line that is not one.
    fn header(&self, line: &[u8]) -> Option<Entry> {
        let mut fields = line.split_str(" ");
        let oid: Oid = fields.next()?.to_str().ok()?.parse().ok()?;
        let mut number = || fields.next()?.to_str().ok()?.parse::<u32>().ok();
        let original_line = number()?;
        let final_line = number()?;
        let lines = number()?;
        Some(Entry {
            oid,
            original_line,
            final_line,
            lines,
            details: (!self.commits.contains_key(&oid)).then(|| BlameCommit {
                oid,
                author: BString::default(),
                author_mail: BString::default(),
                author_time: 0,
                summary: BString::default(),
                previous: None,
                boundary: false,
            }),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIRST: &str = "1111111111111111111111111111111111111111";
    const SECOND: &str = "2222222222222222222222222222222222222222";

    fn sample() -> String {
        format!(
            "{SECOND} 7 7 1\nauthor Ada\nauthor-mail <ada@example.invalid>\nauthor-time 1700000000\n\
             author-tz +0100\ncommitter Bob\nsummary second change\n\
             previous {FIRST} old name.txt\nfilename \"new\\tname.txt\"\n\
             {FIRST} 1 1 6\nauthor Ada\nauthor-mail <ada@example.invalid>\nauthor-time 1600000000\n\
             summary first\nboundary\nfilename old name.txt\n\
             {FIRST} 8 8 2\nfilename old name.txt\n"
        )
    }

    fn parse(chunks: &[&[u8]]) -> Vec<BlameChunk> {
        let mut parser = BlameParser::default();
        let mut seen = Vec::new();
        let mut sink = |chunk: BlameChunk| seen.push(chunk);
        for chunk in chunks {
            parser.push(chunk, &mut sink);
        }
        parser.finish(&mut sink);
        seen
    }

    #[test]
    fn entries_carry_their_commit_details_from_the_first_appearance() {
        let chunks = parse(&[sample().as_bytes()]);
        assert_eq!(chunks.len(), 3);
        let second = &chunks[0];
        assert_eq!(second.commit.oid.to_string(), SECOND);
        assert_eq!(
            (second.final_line, second.original_line, second.lines),
            (7, 7, 1)
        );
        assert_eq!(second.path, "new\tname.txt");
        assert_eq!(second.commit.author, "Ada");
        assert_eq!(second.commit.author_mail, "ada@example.invalid");
        assert_eq!(second.commit.author_time, 1_700_000_000);
        assert_eq!(second.commit.summary, "second change");
        let previous = second.commit.previous.as_ref().unwrap();
        assert_eq!(previous.commit.to_string(), FIRST);
        assert_eq!(previous.path, "old name.txt");
        assert!(!second.commit.boundary);
        // The third entry repeats no details: it shares the second entry's commit.
        assert!(Arc::ptr_eq(&chunks[1].commit, &chunks[2].commit));
        assert!(chunks[1].commit.boundary);
        assert_eq!(chunks[1].commit.previous, None);
        assert_eq!((chunks[2].final_line, chunks[2].lines), (8, 2));
    }

    #[test]
    fn output_cut_anywhere_parses_the_same() {
        let text = sample();
        let whole = parse(&[text.as_bytes()]);
        for cut in 0..=text.len() {
            let (left, right) = text.as_bytes().split_at(cut);
            assert_eq!(parse(&[left, right]), whole, "cut at {cut}");
        }
    }

    #[test]
    fn a_final_entry_without_its_newline_still_counts() {
        let text = sample();
        let trimmed = text.trim_end_matches('\n');
        assert_eq!(parse(&[trimmed.as_bytes()]), parse(&[text.as_bytes()]));
    }
}
