//! History search: a query language over commits ([`CommitQuery`]) and the read
//! that streams the commits of a history that match it ([`Repository::search_commits`]).
//!
//! # The query
//!
//! Words are separated by spaces and every one of them must match (AND). `or` between two
//! groups of words matches either group; a leading `-` excludes; quotes keep words together
//! (`"merge branch"`) and make `or`, `-` or a qualifier plain text.
//!
//! | Term | Matches |
//! |---|---|
//! | `word` | the message (subject and body) contains it, in any letter case; a word of 7 to 40 hexadecimal digits also matches the commit whose id starts with it |
//! | `author:ann` | the author's name or email (`Name <email>`, after `.mailmap`) contains it |
//! | `committer:ann` | the same for the committer |
//! | `sha:1a2b3c` | the commit's id starts with it |
//! | `before:2024-05-01`, `before:3d` | committed before that day began, or more than that long ago |
//! | `after:2024-05-01`, `after:2w` | committed on or after that day, or within that time (`d`, `w`, `m` of 30 days, `y` of 365) |
//! | `path:src/main.rs` | changed that file or anything under that folder (taken literally) |
//! | `content:needle` | added or removed an occurrence of that text (git's pickaxe, `-S`) |
//!
//! An unknown qualifier (`fix:typo`) is plain text. A qualifier without a value is ignored,
//! so a query is never an error merely because it is still being typed. What cannot be
//! searched is an error with a sentence to show ([`QueryError`]), never a panic.
//!
//! Dates are the committer's, as `git log --before` and `--after` read them, and days begin
//! at midnight in the time zone of [`SearchDates`].
//!
//! # The read
//!
//! - **Message, people, id and dates** are matched in process over the history walk of the
//!   scope, in History's order ([`crate::LogWalk`]): one thread walks, a few others read and
//!   match the commits, and the matches reach the sink in walk order, batch after batch,
//!   while the walk goes on. On a history of 80,000 commits this is faster than `git log
//!   --grep`, and the first matches arrive after the first few hundred commits. Without a
//!   commit-graph, the walk reads every commit once, matching as it reads, and the matches
//!   follow when the whole history has been read.
//! - **`path:`** without `content:` is answered in process when the commit-graph has
//!   changed-path Bloom filters and the path is a plain relative path: a walk over the graph
//!   (and the commits above it) that simplifies history for the path as `git log --
//!   <path>` does, the filters only ruling out commits. The matches follow when the walk is
//!   done.
//! - **Otherwise `path:`, and `content:`** are git's own (`git log -- <path>`, `git log
//!   -S<text>`), streamed through `GitCommand::on_stdout` as git prints each commit; the
//!   other terms are then matched in process on those commits.
//!
//! A commit can also be judged from what a loaded row holds ([`CommitQuery::decide`]), for
//! showing the matches among the rows in memory before the read has started.
//!
//! # Reads never download
//!
//! `path:` and `content:` run with `GIT_NO_LAZY_FETCH=1` and take no locks. A partial clone
//! that lacks the file contents a pickaxe needs ends the read with
//! [`SearchEnd::MissingObjects`]; what was found before stays valid.
//!
//! # Threading
//!
//! [`Repository::search_commits`] blocks; run it on a background executor. The sink is
//! called on the calling thread. Setting the [`Interrupt`] stops the walk, its readers and
//! git (the whole process group) and returns [`GitError::Cancelled`].

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;
use std::sync::mpsc;

use bstr::{BString, ByteSlice as _, Finder};
use parking_lot::Mutex;

use crate::bloom::{self, BloomChain, BloomKey};
use crate::file_log::is_simple_repo_path;
use crate::graph::HybridGraph;
use crate::history::{CommitReader, IdWalk, Walked};
use crate::{CommitSummary, GitError, Head, Interrupt, LogRefs, LogScope, Oid, Repository};

/// Commits per unit of work handed to a reader, after the first few units.
const BATCH: usize = 512;
/// Commits in the first unit of work: small, so the first matches are out after a handful of
/// reads whatever the history's size.
const FIRST_BATCH: usize = 64;
/// How many units of work may wait for a reader. The walk runs ahead of the readers by at
/// most this much, which bounds the memory a search holds on a very large history.
const QUEUE: usize = 256;
/// The most reader threads one search starts.
const MAX_READERS: usize = 8;
/// The fewest hexadecimal digits of a plain word that also match a commit id.
const MIN_SHA_WORD: usize = 7;
/// Seconds in a day.
const DAY: i64 = 86_400;

/// A parsed search: see the module docs for the language.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CommitQuery {
    /// The groups between `or`s; a commit matches when every term of one group does. Empty
    /// when the query has no term of its own (only `path:` or `content:`, or nothing).
    any: Vec<Vec<Term>>,
    /// The `path:` term.
    path: Option<BString>,
    /// The `content:` term.
    content: Option<BString>,
}

/// One term of a query and whether it excludes.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Term {
    negated: bool,
    test: Test,
}

/// What a term looks at.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Test {
    /// A plain word: the message, or the id's start for a word of hexadecimal digits.
    Text(Needle),
    Author(Needle),
    Committer(Needle),
    /// The lower-case hexadecimal start of the commit's id, pre-decoded into raw bytes for
    /// zero-allocation binary prefix matching.
    Sha(ShaPrefix),
    Before(DateBound),
    After(DateBound),
}

/// Pre-decoded hexadecimal commit-id prefix for O(1) binary comparison against `oid.as_bytes()`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ShaPrefix {
    hex: String,
    /// Full leading bytes (every pair of hex digits).
    bytes: Vec<u8>,
    /// High nibble (`0x00..=0xF0`) of a trailing odd hex digit, if any.
    odd_high_nibble: Option<u8>,
}

impl ShaPrefix {
    fn new(lower_hex: String) -> ShaPrefix {
        let mut bytes = Vec::with_capacity(lower_hex.len() / 2);
        let raw = lower_hex.as_bytes();
        let mut i = 0;
        while i + 1 < raw.len() {
            if let (Some(&hi), Some(&lo)) = (raw.get(i), raw.get(i + 1)) {
                bytes.push((hex_nibble(hi) << 4) | hex_nibble(lo));
            }
            i += 2;
        }
        let odd_high_nibble = raw.get(i).map(|&b| hex_nibble(b) << 4);
        ShaPrefix {
            hex: lower_hex,
            bytes,
            odd_high_nibble,
        }
    }

    /// Whether raw object-id bytes start with this prefix (no hex formatting).
    fn matches_oid(&self, oid: &gix::hash::oid) -> bool {
        let raw = oid.as_bytes();
        if !raw.starts_with(&self.bytes) {
            return false;
        }
        match self.odd_high_nibble {
            Some(hi) => raw
                .get(self.bytes.len())
                .is_some_and(|&byte| (byte & 0xf0) == hi),
            None => true,
        }
    }
}

fn hex_nibble(byte: u8) -> u8 {
    match byte {
        b'0'..=b'9' => byte - b'0',
        b'a'..=b'f' => byte - b'a' + 10,
        b'A'..=b'F' => byte - b'A' + 10,
        _ => 0,
    }
}

/// A moment a `before:` or `after:` term names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DateBound {
    /// Midnight at the start of this day, in the searcher's time zone.
    Day { year: i32, month: u32, day: u32 },
    /// This many seconds before now.
    Ago(i64),
}

/// Text to find in any letter case: kept in lower case and searched in lower-cased text.
#[derive(Clone, Debug)]
struct Needle {
    lower: String,
    finder: Finder<'static>,
}

impl PartialEq for Needle {
    fn eq(&self, other: &Self) -> bool {
        self.lower == other.lower
    }
}

impl Eq for Needle {}

impl Needle {
    fn new(text: &str) -> Needle {
        let lower = text.to_lowercase();
        Needle {
            finder: Finder::new(lower.as_bytes()).into_owned(),
            lower,
        }
    }

    /// Whether `lowered` (text already in lower case) contains the needle.
    fn found_in(&self, lowered: &[u8]) -> bool {
        self.finder.find(lowered).is_some()
    }

    /// The needle as the start of a commit id, when it is 7 to 40 hexadecimal digits.
    fn as_sha(&self) -> Option<&str> {
        let hex = (MIN_SHA_WORD..=40).contains(&self.lower.len())
            && self.lower.bytes().all(|byte| byte.is_ascii_hexdigit());
        hex.then_some(self.lower.as_str())
    }
}

/// Why a query cannot be searched, as a sentence to show under the search field.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct QueryError {
    message: String,
}

impl QueryError {
    fn new(message: impl Into<String>) -> QueryError {
        QueryError {
            message: message.into(),
        }
    }

    /// The sentence.
    pub fn message(&self) -> &str {
        &self.message
    }
}

/// The clock a search reads `before:` and `after:` by.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SearchDates {
    /// Now, in seconds since the Unix epoch.
    pub now: i64,
    /// The searcher's time zone as an offset from UTC in seconds: where a named day begins.
    pub utc_offset_seconds: i32,
}

impl DateBound {
    /// The moment in seconds since the Unix epoch.
    fn at(self, dates: SearchDates) -> i64 {
        match self {
            DateBound::Day { year, month, day } => {
                days_from_civil(year, month, day) * DAY - i64::from(dates.utc_offset_seconds)
            }
            DateBound::Ago(seconds) => dates.now.saturating_sub(seconds),
        }
    }
}

/// Days from 1970-01-01 to the given day of the proleptic Gregorian calendar (Howard
/// Hinnant's `days_from_civil`).
fn days_from_civil(year: i32, month: u32, day: u32) -> i64 {
    let year = i64::from(year) - i64::from(month <= 2);
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let month = i64::from(month);
    let day_of_year =
        (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + i64::from(day) - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// How many days `month` of `year` has; 0 for a month that does not exist.
fn days_in_month(year: i32, month: u32) -> u32 {
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => 0,
    }
}

/// A date as `before:` and `after:` take it: `2024-05-01`, or an age like `3d`, `2w`, `6m`,
/// `1y`.
fn parse_date(text: &str) -> Option<DateBound> {
    if let Some((count, unit)) = text
        .char_indices()
        .next_back()
        .map(|(last, unit)| (text.get(..last).unwrap_or_default(), unit))
        && let Ok(count) = count.parse::<u32>()
    {
        let days = match unit.to_ascii_lowercase() {
            'd' => 1,
            'w' => 7,
            'm' => 30,
            'y' => 365,
            _ => return None,
        };
        return Some(DateBound::Ago(i64::from(count) * days * DAY));
    }
    let mut parts = text.splitn(3, '-');
    let year = parts.next()?;
    let (month, day) = (parts.next()?, parts.next()?);
    let digits = |part: &str, len: usize| {
        (part.len() == len && part.bytes().all(|byte| byte.is_ascii_digit())).then_some(())
    };
    digits(year, 4)?;
    digits(month, 2)?;
    digits(day, 2)?;
    let (year, month, day) = (year.parse().ok()?, month.parse().ok()?, day.parse().ok()?);
    (1..=days_in_month(year, month))
        .contains(&day)
        .then_some(DateBound::Day { year, month, day })
}

/// One word of a query as typed: its `-`, its qualifier when it names a known one, its value
/// without the quotes, and whether any of it was quoted.
#[derive(Debug, PartialEq, Eq)]
struct Word {
    negated: bool,
    qualifier: Option<Qualifier>,
    value: String,
    quoted: bool,
}

/// The qualifiers of the language.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Qualifier {
    Author,
    Committer,
    Sha,
    Path,
    Before,
    After,
    Content,
}

impl Qualifier {
    fn named(name: &str) -> Option<Qualifier> {
        Some(match name.to_ascii_lowercase().as_str() {
            "author" => Qualifier::Author,
            "committer" => Qualifier::Committer,
            "sha" => Qualifier::Sha,
            "path" => Qualifier::Path,
            "before" => Qualifier::Before,
            "after" => Qualifier::After,
            "content" => Qualifier::Content,
            _ => return None,
        })
    }

    fn name(self) -> &'static str {
        match self {
            Qualifier::Author => "author:",
            Qualifier::Committer => "committer:",
            Qualifier::Sha => "sha:",
            Qualifier::Path => "path:",
            Qualifier::Before => "before:",
            Qualifier::After => "after:",
            Qualifier::Content => "content:",
        }
    }
}

/// Splits `text` into words at the spaces outside quotes. An unclosed quote runs to the end.
fn words(text: &str) -> Vec<Word> {
    let mut words = Vec::new();
    let mut chars = text.chars().peekable();
    loop {
        while chars.next_if(|next| next.is_whitespace()).is_some() {}
        if chars.peek().is_none() {
            return words;
        }
        // A `-` typed outside quotes, before anything else, excludes what follows it.
        let dash = chars.next_if_eq(&'-').is_some();
        let mut raw = String::new();
        let mut quoted = false;
        let mut in_quotes = false;
        // The position in `raw` of the first `:` typed outside quotes, with nothing quoted
        // before it: where a qualifier ends.
        let mut colon = None;
        while let Some(next) = chars.next_if(|next| in_quotes || !next.is_whitespace()) {
            if next == '"' {
                in_quotes = !in_quotes;
                quoted = true;
            } else {
                if next == ':' && !in_quotes && !quoted && colon.is_none() {
                    colon = Some(raw.len());
                }
                raw.push(next);
            }
        }
        // A lone `-` is a word still being typed: it has no value and excludes nothing.
        let negated = dash && !raw.is_empty();
        let qualified = colon
            .and_then(|colon| Some((raw.get(..colon)?, raw.get(colon + 1..)?)))
            .and_then(|(name, value)| Some((Qualifier::named(name)?, value)));
        let word = match qualified {
            Some((qualifier, value)) => Word {
                negated,
                qualifier: Some(qualifier),
                value: value.to_owned(),
                quoted,
            },
            None => Word {
                negated,
                qualifier: None,
                value: raw,
                quoted,
            },
        };
        words.push(word);
    }
}

impl CommitQuery {
    /// Parses `text` (module docs). Pure: dates stay as written until a search reads them by
    /// its [`SearchDates`].
    pub fn parse(text: &str) -> Result<CommitQuery, QueryError> {
        let mut query = CommitQuery::default();
        let mut group: Vec<Term> = Vec::new();
        let mut alternatives = false;
        for word in words(text) {
            let Word {
                negated,
                qualifier,
                value,
                quoted,
            } = word;
            let Some(qualifier) = qualifier else {
                if !quoted && !negated && value.eq_ignore_ascii_case("or") {
                    alternatives = true;
                    if !group.is_empty() {
                        query.any.push(std::mem::take(&mut group));
                    }
                } else if !value.is_empty() {
                    group.push(Term {
                        negated,
                        test: Test::Text(Needle::new(&value)),
                    });
                }
                continue;
            };
            if value.is_empty() {
                // Still being typed.
                continue;
            }
            let name = qualifier.name();
            let test = match qualifier {
                Qualifier::Author => Test::Author(Needle::new(&value)),
                Qualifier::Committer => Test::Committer(Needle::new(&value)),
                Qualifier::Sha => {
                    let hex =
                        value.len() <= 40 && value.bytes().all(|byte| byte.is_ascii_hexdigit());
                    if !hex {
                        return Err(QueryError::new(
                            "sha: takes the first characters of a commit id (0–9, a–f)",
                        ));
                    }
                    Test::Sha(ShaPrefix::new(value.to_ascii_lowercase()))
                }
                Qualifier::Before | Qualifier::After => {
                    let bound = parse_date(&value).ok_or_else(|| {
                        QueryError::new(format!(
                            "{name} takes a date like 2024-05-01, or an age like 3d or 2w"
                        ))
                    })?;
                    if qualifier == Qualifier::Before {
                        Test::Before(bound)
                    } else {
                        Test::After(bound)
                    }
                }
                Qualifier::Path | Qualifier::Content => {
                    if negated {
                        return Err(QueryError::new(format!("{name} can't be excluded with -")));
                    }
                    let slot = if qualifier == Qualifier::Path {
                        &mut query.path
                    } else {
                        &mut query.content
                    };
                    if slot.replace(BString::from(value)).is_some() {
                        return Err(QueryError::new(format!("Only one {name} can be searched")));
                    }
                    continue;
                }
            };
            group.push(Term { negated, test });
        }
        if !group.is_empty() {
            query.any.push(group);
        }
        if alternatives && query.needs_git() {
            return Err(QueryError::new(
                "path: and content: can't be combined with or",
            ));
        }
        Ok(query)
    }

    /// Whether the query asks for nothing: every commit matches.
    pub fn is_empty(&self) -> bool {
        self.any.is_empty() && !self.needs_git()
    }

    /// The `path:` term: a file or a folder, relative to the repository's root.
    pub fn path(&self) -> Option<&bstr::BStr> {
        self.path.as_ref().map(|path| path.as_bstr())
    }

    /// The `content:` term: the text of the pickaxe.
    pub fn content(&self) -> Option<&bstr::BStr> {
        self.content.as_ref().map(|content| content.as_bstr())
    }

    /// Whether the search runs `git log` (`path:` or `content:`) rather than reading the
    /// history in process.
    pub fn needs_git(&self) -> bool {
        self.path.is_some() || self.content.is_some()
    }

    /// Judges `commit` from what a loaded row holds: its subject, its author and its id.
    ///
    /// [`Verdict::Yes`] and [`Verdict::No`] are what the search itself will say. The body, the
    /// committer, the committer's date and the changed files are not in a row, so a query
    /// that needs them to decide is [`Verdict::Unknown`] for that commit: a word the subject
    /// lacks may be in the body, and a phrase the subject shows may be an artefact of its
    /// folded line breaks.
    pub fn decide(&self, commit: &CommitSummary) -> Verdict {
        let mut scratch = Scratch::default();
        scratch.lower(Field::Message, &commit.summary);
        scratch.person(Field::Author, &commit.author);
        let oid = commit.oid.to_string();
        let term = |term: &Term| {
            let verdict = match &term.test {
                Test::Text(needle) => {
                    let phrase = needle.lower.contains(char::is_whitespace);
                    if needle.as_sha().is_some_and(|sha| oid.starts_with(sha))
                        || (!phrase && needle.found_in(&scratch.message))
                    {
                        Verdict::Yes
                    } else {
                        Verdict::Unknown
                    }
                }
                Test::Author(needle) => Verdict::of(needle.found_in(&scratch.author)),
                Test::Sha(sha) => Verdict::of(oid.starts_with(sha.hex.as_str())),
                Test::Committer(_) | Test::Before(_) | Test::After(_) => Verdict::Unknown,
            };
            if term.negated { verdict.not() } else { verdict }
        };
        let own = if self.any.is_empty() {
            Verdict::Yes
        } else {
            self.any
                .iter()
                .map(|group| group.iter().map(term).fold(Verdict::Yes, Verdict::and))
                .fold(Verdict::No, Verdict::or)
        };
        if self.needs_git() {
            own.and(Verdict::Unknown)
        } else {
            own
        }
    }

    /// What the in-process terms need read of each commit.
    fn needs(&self) -> Needs {
        let mut needs = Needs::default();
        for term in self.any.iter().flatten() {
            match term.test {
                Test::Text(_) => needs.message = true,
                Test::Author(_) => needs.author = true,
                Test::Committer(_) => needs.committer = true,
                Test::Before(_) | Test::After(_) => needs.time = true,
                Test::Sha(_) => {}
            }
        }
        needs
    }

    /// Whether `(oid, commit_time)` can possibly satisfy at least one OR-group of this query
    /// without decoding the commit.
    ///
    /// Returns `false` only when every OR-group contains a definitively false `sha:`,
    /// `before:`, or `after:` term. `commit_time` is the committer time parsed from the
    /// commit object itself, when the caller has it; never the commit-graph's, which keeps
    /// only the low 34 bits of git's date and so cannot place a commit dated before 1697 or
    /// after 2514 (`GraphTopo::next`).
    fn can_match_metadata(
        &self,
        oid: &gix::hash::oid,
        commit_time: Option<i64>,
        dates: SearchDates,
    ) -> bool {
        if self.any.is_empty() {
            return true;
        }
        self.any.iter().any(|group| {
            group.iter().all(|term| match &term.test {
                Test::Sha(sha) => sha.matches_oid(oid) != term.negated,
                Test::Before(bound) => {
                    commit_time.is_none_or(|t| (t < bound.at(dates)) != term.negated)
                }
                Test::After(bound) => {
                    commit_time.is_none_or(|t| (t >= bound.at(dates)) != term.negated)
                }
                Test::Text(_) | Test::Author(_) | Test::Committer(_) => true,
            })
        })
    }

    /// Safe raw-byte ASCII prefilter needles (the soundness rule): non-empty only
    /// when the query is a single positive AND group with at least one ASCII `Text` needle
    /// that is NOT 7–40 hex digits (so it cannot match via commit id).
    fn ascii_prefilter(&self) -> Vec<&[u8]> {
        if self.any.len() != 1 {
            return Vec::new();
        }
        let Some(group) = self.any.first() else {
            return Vec::new();
        };
        group
            .iter()
            .filter_map(|term| {
                if term.negated {
                    return None;
                }
                let Test::Text(needle) = &term.test else {
                    return None;
                };
                if !needle.lower.is_empty() && needle.lower.is_ascii() && needle.as_sha().is_none()
                {
                    Some(needle.lower.as_bytes())
                } else {
                    None
                }
            })
            .collect()
    }

    /// Whether the in-process terms match `commit`, read as `oid`. `path:` and `content:`
    /// are git's to decide.
    fn matches(
        &self,
        oid: &gix::hash::oid,
        commit: &gix::objs::CommitRef<'_>,
        reader: &CommitReader,
        dates: SearchDates,
        needs: Needs,
        scratch: &mut Scratch,
    ) -> bool {
        if self.any.is_empty() {
            return true;
        }
        // A text the commit lacks (an undecodable header) is empty, never the last commit's.
        scratch.clear();
        if needs.message {
            scratch.lower(Field::Message, commit.message);
        }
        if needs.author
            && let Ok(author) = commit.author()
        {
            scratch.person(Field::Author, &reader.person(author));
        }
        let mut time = 0;
        if (needs.committer || needs.time)
            && let Ok(committer) = commit.committer()
        {
            time = committer.time().map_or(0, |time| time.seconds);
            if needs.committer {
                scratch.person(Field::Committer, &reader.person(committer));
            }
        }
        let test = |term: &Term, scratch: &mut Scratch| {
            let matched = match &term.test {
                Test::Text(needle) => {
                    needle.found_in(&scratch.message)
                        || needle
                            .as_sha()
                            .is_some_and(|sha| scratch.oid(oid).starts_with(sha))
                }
                Test::Author(needle) => needle.found_in(&scratch.author),
                Test::Committer(needle) => needle.found_in(&scratch.committer),
                Test::Sha(sha) => sha.matches_oid(oid),
                Test::Before(bound) => time < bound.at(dates),
                Test::After(bound) => time >= bound.at(dates),
            };
            matched != term.negated
        };
        self.any
            .iter()
            .any(|group| group.iter().all(|term| test(term, scratch)))
    }
}

/// What a query's in-process terms read of a commit, so nothing else is decoded.
#[derive(Clone, Copy, Debug, Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "four independent facts about a query, each read on its own"
)]
struct Needs {
    message: bool,
    author: bool,
    committer: bool,
    time: bool,
}

/// What [`CommitQuery::decide`] can say about a commit from its row alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// The commit matches.
    Yes,
    /// The commit does not match.
    No,
    /// The row does not hold what the query needs to decide.
    Unknown,
}

impl Verdict {
    fn of(matched: bool) -> Verdict {
        if matched { Verdict::Yes } else { Verdict::No }
    }

    fn not(self) -> Verdict {
        match self {
            Verdict::Yes => Verdict::No,
            Verdict::No => Verdict::Yes,
            Verdict::Unknown => Verdict::Unknown,
        }
    }

    fn and(self, other: Verdict) -> Verdict {
        match (self, other) {
            (Verdict::No, _) | (_, Verdict::No) => Verdict::No,
            (Verdict::Yes, Verdict::Yes) => Verdict::Yes,
            _ => Verdict::Unknown,
        }
    }

    fn or(self, other: Verdict) -> Verdict {
        match (self, other) {
            (Verdict::Yes, _) | (_, Verdict::Yes) => Verdict::Yes,
            (Verdict::No, Verdict::No) => Verdict::No,
            _ => Verdict::Unknown,
        }
    }
}

/// Which of a commit's texts a [`Scratch`] buffer holds.
#[derive(Clone, Copy)]
enum Field {
    Message,
    Author,
    Committer,
}

/// The lower-cased texts of the commit being matched, in buffers kept between commits so a
/// search allocates per reader, not per commit.
#[derive(Default)]
struct Scratch {
    message: Vec<u8>,
    author: Vec<u8>,
    committer: Vec<u8>,
    /// The commit's id in hexadecimal, written the first time a term asks for it.
    oid: String,
}

impl Scratch {
    fn buffer(&mut self, field: Field) -> &mut Vec<u8> {
        match field {
            Field::Message => &mut self.message,
            Field::Author => &mut self.author,
            Field::Committer => &mut self.committer,
        }
    }

    /// Empties every buffer, before the next commit's texts.
    fn clear(&mut self) {
        self.message.clear();
        self.author.clear();
        self.committer.clear();
        self.oid.clear();
    }

    /// Puts `text` in lower case into `field`'s buffer. ASCII text, nearly every commit's, is
    /// lowered in place; anything else goes through Unicode (invalid UTF-8 read leniently).
    fn lower(&mut self, field: Field, text: &[u8]) {
        let buffer = self.buffer(field);
        buffer.clear();
        if text.is_ascii() {
            buffer.extend_from_slice(text);
            buffer.make_ascii_lowercase();
        } else {
            buffer.extend_from_slice(text.to_str_lossy().to_lowercase().as_bytes());
        }
    }

    /// Puts `person` as `name <email>` in lower case into `field`'s buffer: what `git log
    /// --author` matches against.
    fn person(&mut self, field: Field, person: &crate::Signature) {
        let mut text = Vec::with_capacity(person.name.len() + person.email.len() + 3);
        text.extend_from_slice(&person.name);
        text.extend_from_slice(b" <");
        text.extend_from_slice(&person.email);
        text.push(b'>');
        self.lower(field, &text);
    }

    /// `oid` in hexadecimal.
    fn oid(&mut self, oid: &gix::hash::oid) -> &str {
        if self.oid.is_empty() {
            self.oid = oid.to_string();
        }
        &self.oid
    }
}

/// The matches found since the last batch, and how far the search has come.
#[derive(Clone, Copy, Debug)]
pub struct SearchBatch<'a> {
    /// The commits that match, in the history's order, after every earlier batch's.
    pub matches: &'a [CommitSummary],
    /// How many commits have been looked at so far: of the walk for an in-process search,
    /// of the commits git has printed for `path:` and `content:`.
    pub scanned: usize,
    /// How many commits the scope's history has, once the walk has reached its end (it runs
    /// ahead of the reading); `None` before that. For `path:` answered in process, how many
    /// commits touch the path; `None` when git walks (`content:`, or `path:` without Bloom
    /// filters).
    pub total: Option<usize>,
}

/// How a search ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchEnd {
    /// The whole history of the scope was searched.
    Done {
        /// How many commits were looked at.
        scanned: usize,
    },
    /// The sink asked to stop.
    Stopped,
    /// A partial clone lacks file contents `content:` needs. The matches handed to the sink
    /// before that are right; the list is incomplete.
    MissingObjects,
}

impl Repository {
    /// Streams the commits of `scope`'s history that match `query` to `sink`, in History's
    /// order (`git log --topo-order`), reading the refs from disk and dates by the system
    /// clock in UTC. See [`Repository::search_commits_with`].
    pub fn search_commits(
        &self,
        query: &CommitQuery,
        scope: &LogScope,
        mut sink: impl FnMut(SearchBatch<'_>) -> ControlFlow<()>,
        interrupt: &Interrupt,
    ) -> Result<SearchEnd, GitError> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| {
                i64::try_from(since.as_secs()).unwrap_or(i64::MAX)
            });
        let dates = SearchDates {
            now,
            utc_offset_seconds: 0,
        };
        // For `LogScope::Head` + `path:` (without `content:`), resolve only HEAD (0.05 ms)
        // and decorate only the matched commits instead of scanning all refs up front.
        if matches!(scope, LogScope::Head) && query.path().is_some() && query.content().is_none() {
            let head = self.head()?;
            if let Some(end) =
                self.search_path_bloom_head(query, &head, dates, &mut sink, interrupt)?
            {
                return Ok(end);
            }
        }
        self.search_commits_with(query, scope, self.log_refs()?, dates, sink, interrupt)
    }

    /// Streams the commits of `scope`'s history, walked from `refs` (a snapshot's, so the
    /// search covers the history the list shows: [`LogRefs::new`]), that match `query`, with
    /// `before:` and `after:` read by `dates`.
    ///
    /// `sink` gets the matches in History's order, a batch at a time, while the search goes
    /// on (module docs); returning [`ControlFlow::Break`] ends the search. A batch may hold
    /// no match: it then only reports progress. An empty query matches every commit.
    ///
    /// A background read: no locks, no downloads. Blocks. `interrupt` stops it with
    /// [`GitError::Cancelled`]; it is this search's own, and may be left set when the sink
    /// breaks a `path:` or `content:` search (that is what stops git, when git walks).
    pub fn search_commits_with(
        &self,
        query: &CommitQuery,
        scope: &LogScope,
        refs: LogRefs,
        dates: SearchDates,
        mut sink: impl FnMut(SearchBatch<'_>) -> ControlFlow<()>,
        interrupt: &Interrupt,
    ) -> Result<SearchEnd, GitError> {
        if query.needs_git() {
            if query.path().is_some()
                && query.content().is_none()
                && let Some(end) =
                    self.search_path_bloom(query, scope, &refs, dates, &mut sink, interrupt)?
            {
                return Ok(end);
            }
            return self.search_through_git(query, scope, refs, dates, &mut sink, interrupt);
        }
        // Without a commit-graph, avoid double-inflating every commit (once in gix's Topo
        // walk and a second time in reader threads) by inflating and matching in one pass.
        let has_graph = self
            .gix()
            .commit_graph_if_enabled()
            .ok()
            .flatten()
            .is_some();
        if !has_graph {
            return self.search_graphless(query, scope, refs, dates, &mut sink, interrupt);
        }
        let (ids, reader) = self.log_walk_with(scope, refs)?.split();
        search_walk(ids, &reader, query, dates, &mut sink, interrupt)
    }

    /// The `path:` and `content:` search: `git log --topo-order --format=%H -z [-S<text>]
    /// --stdin [-- <path>]` over the scope's tips, each printed commit read and matched
    /// against the query's other terms as it arrives.
    ///
    /// git stops only by `interrupt`, so a sink that breaks sets it: a caller gives each
    /// search an interrupt of its own.
    fn search_through_git(
        &self,
        query: &CommitQuery,
        scope: &LogScope,
        refs: LogRefs,
        dates: SearchDates,
        sink: &mut dyn FnMut(SearchBatch<'_>) -> ControlFlow<()>,
        interrupt: &Interrupt,
    ) -> Result<SearchEnd, GitError> {
        let tips = refs.tips(scope);
        if tips.is_empty() {
            return Ok(SearchEnd::Done { scanned: 0 });
        }
        let mut revisions = String::with_capacity(tips.len() * 41);
        for tip in &tips {
            revisions.push_str(&tip.to_string());
            revisions.push('\n');
        }
        let reader = CommitReader::new(self, refs);
        let mut command = self
            .blob_read()
            // `-S` compares the raw contents, as the content search shows them: no `textconv`
            // program from the repository's configuration runs.
            .args(["log", "--topo-order", "--no-textconv", "--format=%H", "-z"]);
        if let Some(content) = query.content() {
            let mut pickaxe = BString::from("-S");
            pickaxe.extend_from_slice(content);
            command = command.arg(pickaxe.to_os_str_lossy());
        }
        command = command.arg("--stdin").stdin(revisions);
        if let Some(path) = query.path() {
            command = command.arg("--").arg(path.to_os_str_lossy());
        }
        let needs = query.needs();
        let mut scratch = Scratch::default();
        let mut buffer = Vec::new();
        let mut tail: Vec<u8> = Vec::new();
        let mut matches: Vec<CommitSummary> = Vec::new();
        let mut scanned = 0;
        let mut stopped = false;
        let mut failure = None;
        let stop = interrupt.clone();
        let output = command
            .on_stdout(|chunk| {
                if stopped || failure.is_some() || stop.is_interrupted() {
                    return;
                }
                tail.extend_from_slice(chunk);
                let complete = tail.rfind_byte(0).map_or(0, |last| last + 1);
                matches.clear();
                let printed = tail.get(..complete).unwrap_or_default();
                for hex in printed
                    .split(|&byte| byte == 0)
                    .filter(|hex| !hex.is_empty())
                {
                    scanned += 1;
                    let read = parse_oid(hex).and_then(|oid| {
                        let id = gix::ObjectId::from(oid);
                        let commit = reader.read(&id, &mut buffer)?;
                        if !query.matches(&id, &commit, &reader, dates, needs, &mut scratch) {
                            return Ok(None);
                        }
                        let parents = commit.parents().map(Oid::from).collect();
                        reader.summary(oid, parents, &commit).map(Some)
                    });
                    match read {
                        Ok(Some(commit)) => matches.push(commit),
                        Ok(None) => {}
                        Err(error) => {
                            failure = Some(error);
                            stop.interrupt();
                            return;
                        }
                    }
                }
                tail.drain(..complete);
                let batch = SearchBatch {
                    matches: &matches,
                    scanned,
                    total: None,
                };
                if sink(batch).is_break() {
                    stopped = true;
                    stop.interrupt();
                }
            })
            .run(interrupt);
        if let Some(error) = failure {
            return Err(error);
        }
        if stopped {
            return Ok(SearchEnd::Stopped);
        }
        let output = output?;
        if interrupt.is_interrupted() {
            // Set after git's last output: the answer may be whole, but nobody wants it.
            return Err(GitError::Cancelled {
                what: "history search".to_owned(),
            });
        }
        if output.success() {
            return Ok(SearchEnd::Done { scanned });
        }
        if self.is_missing_objects(&output) {
            return Ok(SearchEnd::MissingObjects);
        }
        Err(output.into_failure())
    }

    /// In-process Bloom-filtered `path:` search for `LogScope::Head`, decorating only the
    /// matched commits via [`Repository::log_refs_for_commits`].
    fn search_path_bloom_head(
        &self,
        query: &CommitQuery,
        head: &Head,
        dates: SearchDates,
        sink: &mut dyn FnMut(SearchBatch<'_>) -> ControlFlow<()>,
        interrupt: &Interrupt,
    ) -> Result<Option<SearchEnd>, GitError> {
        let Some(head_oid) = head.oid() else {
            return Ok(Some(SearchEnd::Done { scanned: 0 }));
        };
        let Some((matched_ids, hybrid)) =
            self.walk_path_bloom_ids(query, &[head_oid], interrupt)?
        else {
            return Ok(None);
        };
        if interrupt.is_interrupted() {
            return Err(GitError::Cancelled {
                what: "history search".to_owned(),
            });
        }
        // Filter with in-process terms first so we decorate only final matches.
        let bare_reader = CommitReader::new(self, LogRefs::head_only(Some(head_oid)));
        let needs = query.needs();
        let prefilter = query.ascii_prefilter();
        let mut scratch = Scratch::default();
        let mut buffer = Vec::new();
        let mut matched: Vec<CommitSummary> = Vec::new();
        let mut matched_set: HashSet<Oid> = HashSet::new();
        let mut scanned = 0_usize;
        for oid in matched_ids {
            if interrupt.is_interrupted() {
                return Err(GitError::Cancelled {
                    what: "history search".to_owned(),
                });
            }
            scanned += 1;
            let id = gix::ObjectId::from(oid);
            if !query.can_match_metadata(&id, None, dates) {
                continue;
            }
            let raw = bare_reader.read_raw(&id, &mut buffer)?;
            if !passes_raw_ascii_prefilter(raw, &prefilter) {
                continue;
            }
            let commit = bare_reader.decode(&id, raw)?;
            if !query.matches(&id, &commit, &bare_reader, dates, needs, &mut scratch) {
                continue;
            }
            let parents = commit.parents().map(Oid::from).collect();
            matched.push(bare_reader.summary(oid, parents, &commit)?);
            matched_set.insert(oid);
        }
        if !matched_set.is_empty() {
            let refs = self.log_refs_for_commits(head, &matched_set, hybrid.commit_graph())?;
            for summary in &mut matched {
                if let Some(labels) = refs.labels_for(&summary.oid) {
                    summary.refs = labels.to_vec();
                }
            }
        }
        if matched.is_empty() {
            let batch = SearchBatch {
                matches: &[],
                scanned,
                total: Some(scanned),
            };
            if sink(batch).is_break() {
                return Ok(Some(SearchEnd::Stopped));
            }
        } else {
            for chunk in matched.chunks(FIRST_BATCH) {
                if interrupt.is_interrupted() {
                    return Err(GitError::Cancelled {
                        what: "history search".to_owned(),
                    });
                }
                let batch = SearchBatch {
                    matches: chunk,
                    scanned,
                    total: Some(scanned),
                };
                if sink(batch).is_break() {
                    return Ok(Some(SearchEnd::Stopped));
                }
            }
        }
        if interrupt.is_interrupted() {
            return Err(GitError::Cancelled {
                what: "history search".to_owned(),
            });
        }
        Ok(Some(SearchEnd::Done { scanned }))
    }

    /// In-process Bloom-filtered `path:` search using `refs` already held by the caller.
    fn search_path_bloom(
        &self,
        query: &CommitQuery,
        scope: &LogScope,
        refs: &LogRefs,
        dates: SearchDates,
        sink: &mut dyn FnMut(SearchBatch<'_>) -> ControlFlow<()>,
        interrupt: &Interrupt,
    ) -> Result<Option<SearchEnd>, GitError> {
        let tips = refs.tips(scope);
        if tips.is_empty() {
            return Ok(Some(SearchEnd::Done { scanned: 0 }));
        }
        let Some((matched_ids, _)) = self.walk_path_bloom_ids(query, &tips, interrupt)? else {
            return Ok(None);
        };
        let reader = CommitReader::new(self, refs.clone());
        let needs = query.needs();
        let prefilter = query.ascii_prefilter();
        let mut scratch = Scratch::default();
        let mut buffer = Vec::new();
        let mut matches = Vec::new();
        let mut scanned = 0_usize;
        let total = matched_ids.len();
        for oid in matched_ids {
            if interrupt.is_interrupted() {
                return Err(GitError::Cancelled {
                    what: "history search".to_owned(),
                });
            }
            scanned += 1;
            let id = gix::ObjectId::from(oid);
            if !query.can_match_metadata(&id, None, dates) {
                continue;
            }
            let raw = reader.read_raw(&id, &mut buffer)?;
            if !passes_raw_ascii_prefilter(raw, &prefilter) {
                continue;
            }
            let commit = reader.decode(&id, raw)?;
            if !query.matches(&id, &commit, &reader, dates, needs, &mut scratch) {
                continue;
            }
            let parents = commit.parents().map(Oid::from).collect();
            matches.push(reader.summary(oid, parents, &commit)?);
            if matches.len() >= FIRST_BATCH {
                let batch = SearchBatch {
                    matches: &matches,
                    scanned,
                    total: Some(total),
                };
                if sink(batch).is_break() {
                    return Ok(Some(SearchEnd::Stopped));
                }
                matches.clear();
            }
        }
        if !matches.is_empty() || scanned == 0 {
            let batch = SearchBatch {
                matches: &matches,
                scanned,
                total: Some(total),
            };
            if sink(batch).is_break() {
                return Ok(Some(SearchEnd::Stopped));
            }
        }
        if interrupt.is_interrupted() {
            return Err(GitError::Cancelled {
                what: "history search".to_owned(),
            });
        }
        Ok(Some(SearchEnd::Done { scanned }))
    }

    /// Walks `tips` with [`HybridGraph`] + [`BloomChain`] to produce the exact commit ids of
    /// `git log --topo-order <tips> -- <path>`.
    /// Returns `Ok(None)` when Bloom filters or the hybrid graph cannot be used.
    #[expect(
        clippy::indexing_slicing,
        reason = "all node indices come from HybridGraph::load or parents and are < hybrid.len()"
    )]
    fn walk_path_bloom_ids(
        &self,
        query: &CommitQuery,
        tips: &[Oid],
        interrupt: &Interrupt,
    ) -> Result<Option<(Vec<Oid>, HybridGraph)>, GitError> {
        const NO_PARENT: u32 = u32::MAX;
        const MULTI_PARENT: u32 = u32::MAX - 1;

        let Some(path) = query.path() else {
            return Ok(None);
        };
        if !is_simple_repo_path(path.as_ref()) || self.is_partial_clone() {
            return Ok(None);
        }
        if interrupt.is_interrupted() {
            return Err(GitError::Cancelled {
                what: "history search".to_owned(),
            });
        }
        let repo = self.gix();
        let Some(mut hybrid) = HybridGraph::open(&repo) else {
            return Ok(None);
        };
        let Some(bloom) = BloomChain::open(&repo, hybrid.commit_graph()) else {
            return Ok(None);
        };
        // Load all tips into the hybrid graph first so `hybrid.len()` covers the full reachable DAG.
        let mut tip_nodes = Vec::with_capacity(tips.len());
        let mut seen_tips = HashSet::with_capacity(tips.len());
        for &tip in tips {
            let Ok(node) = hybrid.load(tip, interrupt)? else {
                return Ok(None);
            };
            if seen_tips.insert(node) {
                tip_nodes.push(node);
            }
        }
        let n = hybrid.len();
        if n >= MULTI_PARENT as usize {
            return Ok(None);
        }
        // Sort tips descending by the date git orders them by (stable, matching
        // `commit_list_sort_by_date`): unsigned, so a pre-1970 tip sorts first, as in git.
        tip_nodes.sort_by_key(|&n| Reverse(hybrid.git_date(n)));

        let graph_len = hybrid.graph_len();
        let odb = repo.objects.clone();
        let object_hash = repo.object_hash();
        let key = BloomKey::new(path.as_ref());

        // Step 1: discover simplified parent graph, matches, and indegrees in one pass.
        let mut visited = vec![false; n];
        let mut is_match = vec![false; n];
        let mut indegree = vec![0_u32; n];
        let mut first_parent = vec![NO_PARENT; n];
        // Overrides only when a non-TREESAME merge keeps multiple parents.
        let mut simplified: HashMap<u32, Vec<u32>> = HashMap::new();
        let mut stack: Vec<u32> = Vec::with_capacity(tip_nodes.len());
        for &tip in &tip_nodes {
            visited[tip as usize] = true;
            stack.push(tip);
        }
        let mut any_match = false;
        let mut parents = Vec::new();
        let mut tree_buf = Vec::new();
        let mut steps = 0_usize;

        while let Some(node) = stack.pop() {
            steps += 1;
            if steps.is_multiple_of(4_096) && interrupt.is_interrupted() {
                return Err(GitError::Cancelled {
                    what: "history search".to_owned(),
                });
            }
            // Fast Bloom prune: guaranteed TREESAME to first parent (or absent in root).
            if node < graph_len && !bloom.maybe_changed(node, &key) {
                let Ok(p0) = hybrid.first_parent(node) else {
                    return Ok(None);
                };
                if let Some(p0) = p0 {
                    first_parent[node as usize] = p0;
                    indegree[p0 as usize] += 1;
                    if !visited[p0 as usize] {
                        visited[p0 as usize] = true;
                        stack.push(p0);
                    }
                }
                continue;
            }
            if hybrid.parents(node, &mut parents).is_err() {
                return Ok(None);
            }
            let Ok(cur_tree) = hybrid.root_tree(node) else {
                return Ok(None);
            };
            let cur_entry =
                bloom::tree_entry(&odb, object_hash, cur_tree, path.as_ref(), &mut tree_buf);
            if parents.is_empty() {
                if cur_entry.is_some() {
                    is_match[node as usize] = true;
                    any_match = true;
                }
            } else if parents.len() == 1 {
                let p0 = parents[0];
                let Ok(p0_tree) = hybrid.root_tree(p0) else {
                    return Ok(None);
                };
                let p0_entry =
                    bloom::tree_entry(&odb, object_hash, p0_tree, path.as_ref(), &mut tree_buf);
                if cur_entry != p0_entry {
                    is_match[node as usize] = true;
                    any_match = true;
                }
                first_parent[node as usize] = p0;
                indegree[p0 as usize] += 1;
                if !visited[p0 as usize] {
                    visited[p0 as usize] = true;
                    stack.push(p0);
                }
            } else {
                // Merge commit: first TREESAME parent prunes all others; otherwise match & keep all.
                let mut treesame = None;
                for &p in &parents {
                    let Ok(p_tree) = hybrid.root_tree(p) else {
                        return Ok(None);
                    };
                    if bloom::tree_entry(&odb, object_hash, p_tree, path.as_ref(), &mut tree_buf)
                        == cur_entry
                    {
                        treesame = Some(p);
                        break;
                    }
                }
                if let Some(tp) = treesame {
                    first_parent[node as usize] = tp;
                    indegree[tp as usize] += 1;
                    if !visited[tp as usize] {
                        visited[tp as usize] = true;
                        stack.push(tp);
                    }
                } else {
                    is_match[node as usize] = true;
                    any_match = true;
                    first_parent[node as usize] = MULTI_PARENT;
                    for &p in &parents {
                        indegree[p as usize] += 1;
                        if !visited[p as usize] {
                            visited[p as usize] = true;
                            stack.push(p);
                        }
                    }
                    simplified.insert(node, parents.clone());
                }
            }
        }

        // Fast path: if no commit matched, skip topo ordering completely.
        if !any_match {
            return Ok(Some((Vec::new(), hybrid)));
        }

        // Step 2: Kahn's LIFO `--topo-order` over the simplified parent graph.
        // Push zero-indegree tips in reverse so newest tip pops first (matching GraphTopo).
        let mut ready: Vec<u32> = tip_nodes
            .iter()
            .copied()
            .rev()
            .filter(|&tip| indegree[tip as usize] == 0)
            .collect();
        let mut out = Vec::new();
        while let Some(node) = ready.pop() {
            if is_match[node as usize] {
                out.push(hybrid.oid(node));
            }
            match first_parent[node as usize] {
                NO_PARENT => {}
                MULTI_PARENT => {
                    if let Some(list) = simplified.get(&node) {
                        for &p in list {
                            indegree[p as usize] -= 1;
                            if indegree[p as usize] == 0 {
                                ready.push(p);
                            }
                        }
                    }
                }
                p => {
                    indegree[p as usize] -= 1;
                    if indegree[p as usize] == 0 {
                        ready.push(p);
                    }
                }
            }
        }
        Ok(Some((out, hybrid)))
    }

    /// Single-inflation graphless search: inflates each reachable commit once (in parallel
    /// across BFS frontiers when wide enough), matches immediately on the inflated bytes,
    /// and emits matches in exact `git log --topo-order` order.
    #[expect(
        clippy::indexing_slicing,
        reason = "dense node indices 0..nodes.len() come from index_of and stay in bounds"
    )]
    fn search_graphless(
        &self,
        query: &CommitQuery,
        scope: &LogScope,
        refs: LogRefs,
        dates: SearchDates,
        sink: &mut dyn FnMut(SearchBatch<'_>) -> ControlFlow<()>,
        interrupt: &Interrupt,
    ) -> Result<SearchEnd, GitError> {
        struct Node {
            commit_time: i64,
            parents: Vec<u32>,
            matched: Option<CommitSummary>,
        }
        type EvaluatedCommit = (u32, i64, Vec<gix::ObjectId>, Option<CommitSummary>);

        if interrupt.is_interrupted() {
            return Err(GitError::Cancelled {
                what: "history search".to_owned(),
            });
        }
        let tips: Vec<gix::ObjectId> = refs.tips(scope).into_iter().map(Into::into).collect();
        if tips.is_empty() {
            return Ok(SearchEnd::Done { scanned: 0 });
        }
        let repo = self.gix();
        let shallow: Option<Vec<gix::ObjectId>> = repo
            .shallow_commits()
            .map_err(|error| GitError::gix("cannot read the shallow boundary", error))?
            .map(|commits| {
                let mut commits: Vec<gix::ObjectId> = commits.iter().copied().collect();
                commits.sort_unstable();
                commits
            });
        let reader = CommitReader::new(self, refs);
        let needs = query.needs();
        let prefilter = query.ascii_prefilter();
        let readers = std::thread::available_parallelism()
            .map_or(1, |cores| cores.get().saturating_sub(1))
            .clamp(1, MAX_READERS);

        let mut index_of: HashMap<gix::ObjectId, u32> = HashMap::new();
        let mut tip_indices: Vec<u32> = Vec::with_capacity(tips.len());
        let mut frontier: Vec<(u32, gix::ObjectId)> = Vec::new();
        let mut nodes: Vec<Node> = Vec::new();

        for tip in tips {
            if let Some(&idx) = index_of.get(&tip) {
                if !tip_indices.contains(&idx) {
                    tip_indices.push(idx);
                }
            } else {
                let idx = u32::try_from(nodes.len()).unwrap_or(u32::MAX);
                index_of.insert(tip, idx);
                nodes.push(Node {
                    commit_time: 0,
                    parents: Vec::new(),
                    matched: None,
                });
                tip_indices.push(idx);
                frontier.push((idx, tip));
            }
        }

        let eval_batch = |reader: &CommitReader,
                          batch: &[(u32, gix::ObjectId)]|
         -> Result<Vec<EvaluatedCommit>, GitError> {
            let mut buffer = Vec::new();
            let mut scratch = Scratch::default();
            let mut out = Vec::with_capacity(batch.len());
            for &(idx, id) in batch {
                if interrupt.is_interrupted() {
                    return Err(GitError::Cancelled {
                        what: "history search".to_owned(),
                    });
                }
                let raw = reader.read_raw(&id, &mut buffer)?;
                let at_boundary = shallow
                    .as_ref()
                    .is_some_and(|s| s.binary_search(&id).is_ok());
                let (commit_time, parents) = parse_raw_header(raw, at_boundary);
                let matched = if query.can_match_metadata(&id, Some(commit_time), dates)
                    && passes_raw_ascii_prefilter(raw, &prefilter)
                {
                    let commit = reader.decode(&id, raw)?;
                    if query.matches(&id, &commit, reader, dates, needs, &mut scratch) {
                        Some(reader.summary(
                            Oid::from(id),
                            parents.iter().copied().map(Oid::from).collect(),
                            &commit,
                        )?)
                    } else {
                        None
                    }
                } else {
                    None
                };
                out.push((idx, commit_time, parents, matched));
            }
            Ok(out)
        };

        while !frontier.is_empty() {
            if interrupt.is_interrupted() {
                return Err(GitError::Cancelled {
                    what: "history search".to_owned(),
                });
            }
            let current = std::mem::take(&mut frontier);
            let evaluated = if current.len() >= 16 && readers > 1 {
                let chunk_len = current.len().div_ceil(readers);
                let parts: Vec<_> = std::thread::scope(|scope| {
                    let handles: Vec<_> = current
                        .chunks(chunk_len)
                        .map(|chunk| {
                            let r = reader.another();
                            scope.spawn(move || eval_batch(&r, chunk))
                        })
                        .collect();
                    handles
                        .into_iter()
                        .map(|h| {
                            h.join().unwrap_or_else(|_| {
                                Err(GitError::Parse {
                                    command: "history search".to_owned(),
                                    detail: "a reader thread stopped".to_owned(),
                                })
                            })
                        })
                        .collect()
                });
                let mut combined = Vec::with_capacity(current.len());
                for part in parts {
                    combined.extend(part?);
                }
                combined
            } else {
                eval_batch(&reader, &current)?
            };

            for (idx, commit_time, raw_parents, matched) in evaluated {
                let mut parent_indices = Vec::with_capacity(raw_parents.len());
                for pid in raw_parents {
                    let p_idx = if let Some(&existing) = index_of.get(&pid) {
                        existing
                    } else {
                        let new_idx = u32::try_from(nodes.len()).unwrap_or(u32::MAX);
                        index_of.insert(pid, new_idx);
                        nodes.push(Node {
                            commit_time: 0,
                            parents: Vec::new(),
                            matched: None,
                        });
                        frontier.push((new_idx, pid));
                        new_idx
                    };
                    parent_indices.push(p_idx);
                }
                nodes[idx as usize] = Node {
                    commit_time,
                    parents: parent_indices,
                    matched,
                };
            }
        }

        // Exact Kahn's LIFO `--topo-order` (matching git and GraphTopo).
        let total = nodes.len();
        let mut indegree = vec![0_u32; total];
        for node in &nodes {
            for &p in &node.parents {
                indegree[p as usize] += 1;
            }
        }
        tip_indices.sort_by_key(|&idx| Reverse(nodes[idx as usize].commit_time));
        let mut ready: Vec<u32> = tip_indices
            .into_iter()
            .rev()
            .filter(|&idx| indegree[idx as usize] == 0)
            .collect();
        let mut matches = Vec::new();
        let mut scanned = 0_usize;
        let mut batches_sent = 0_usize;
        while let Some(idx) = ready.pop() {
            if interrupt.is_interrupted() {
                return Err(GitError::Cancelled {
                    what: "history search".to_owned(),
                });
            }
            scanned += 1;
            if let Some(summary) = nodes[idx as usize].matched.take() {
                matches.push(summary);
            }
            for &p in &nodes[idx as usize].parents {
                indegree[p as usize] -= 1;
                if indegree[p as usize] == 0 {
                    ready.push(p);
                }
            }
            let threshold = if batches_sent < 4 { FIRST_BATCH } else { BATCH };
            if scanned.is_multiple_of(threshold) || scanned == total {
                batches_sent += 1;
                let batch = SearchBatch {
                    matches: &matches,
                    scanned,
                    total: Some(total),
                };
                if sink(batch).is_break() {
                    return Ok(SearchEnd::Stopped);
                }
                matches.clear();
            }
        }
        if interrupt.is_interrupted() {
            return Err(GitError::Cancelled {
                what: "history search".to_owned(),
            });
        }
        Ok(SearchEnd::Done { scanned })
    }
}

/// Fast raw-byte scan of a commit's message slice (`after "\n\n"`) for safe ASCII prefilter
/// needles (see [`CommitQuery::ascii_prefilter`]). Returns `true` for any non-ASCII message
/// so Unicode case folding always runs through the exact full matcher.
fn passes_raw_ascii_prefilter(raw_commit: &[u8], needles: &[&[u8]]) -> bool {
    if needles.is_empty() {
        return true;
    }
    let message = raw_commit
        .find(b"\n\n")
        .and_then(|pos| raw_commit.get(pos + 2..))
        .unwrap_or_default();
    if !message.is_ascii() {
        return true;
    }
    needles
        .iter()
        .all(|needle| contains_ascii_ci(message, needle))
}

/// SIMD-accelerated ASCII case-insensitive substring check (`needle_lower` is non-empty,
/// already lowercase ASCII).
fn contains_ascii_ci(haystack: &[u8], needle_lower: &[u8]) -> bool {
    let Some(&first) = needle_lower.first() else {
        return true;
    };
    let len = needle_lower.len();
    if haystack.len() < len {
        return false;
    }
    let first_pair = [first, first.to_ascii_uppercase()];
    let mut pos = 0;
    let limit = haystack.len() - len;
    while pos <= limit {
        let Some(slice) = haystack.get(pos..=limit) else {
            break;
        };
        let Some(offset) = slice.find_byteset(first_pair) else {
            return false;
        };
        let candidate = pos + offset;
        if haystack
            .get(candidate..candidate + len)
            .is_some_and(|window| window.eq_ignore_ascii_case(needle_lower))
        {
            return true;
        }
        pos = candidate + 1;
    }
    false
}

/// Parses `(committer_time, parents)` directly from raw commit bytes without decoding author
/// or message headers. Respects `at_shallow_boundary` by dropping parents.
fn parse_raw_header(raw: &[u8], at_shallow_boundary: bool) -> (i64, Vec<gix::ObjectId>) {
    let mut parents = Vec::new();
    let mut time = 0_i64;
    let mut pos = 0;
    while pos < raw.len() {
        let rest = raw.get(pos..).unwrap_or_default();
        let nl = rest.find_byte(b'\n').map_or(raw.len(), |off| pos + off);
        let line = raw.get(pos..nl).unwrap_or_default();
        if line.is_empty() {
            break;
        }
        if !at_shallow_boundary
            && let Some(hex) = line.strip_prefix(b"parent ")
            && let Ok(parent) = gix::ObjectId::from_hex(hex)
        {
            parents.push(parent);
        } else if line.starts_with(b"committer ")
            && let Some(gt) = line.rfind_byte(b'>')
            && let Some(after_gt) = line.get(gt + 1..)
        {
            let trimmed = after_gt.trim_ascii_start();
            if let Some(sp) = trimmed.find_byte(b' ')
                && let Some(ts) = trimmed.get(..sp).and_then(|b| b.to_str().ok())
                && let Ok(parsed) = ts.parse::<i64>()
            {
                time = parsed;
            }
        }
        pos = nl + 1;
    }
    (time, parents)
}

/// A commit id as `git log --format=%H` prints it.
fn parse_oid(hex: &[u8]) -> Result<Oid, GitError> {
    hex.to_str_lossy().parse().map_err(|_| GitError::Parse {
        command: "git log --format=%H".to_owned(),
        detail: "a line is not a commit id".to_owned(),
    })
}

/// One unit of work for a reader: the candidate commits of the walk it reads, in walk order,
/// alongside how many commits of the walk the unit covers (including any its id ruled out).
struct Work {
    index: usize,
    scanned: usize,
    commits: Vec<Walked>,
}

/// A unit of work done: its matches in walk order.
struct Done {
    index: usize,
    scanned: usize,
    matches: Result<Vec<CommitSummary>, GitError>,
}

/// The in-process search: this thread walks `ids` and hands candidate commits out in units;
/// reader threads read and match them; the results come back here, are put in walk order
/// again and go to `sink`.
fn search_walk(
    mut ids: IdWalk,
    reader: &CommitReader,
    query: &CommitQuery,
    dates: SearchDates,
    sink: &mut dyn FnMut(SearchBatch<'_>) -> ControlFlow<()>,
    interrupt: &Interrupt,
) -> Result<SearchEnd, GitError> {
    let readers = std::thread::available_parallelism()
        .map_or(1, |cores| cores.get().saturating_sub(1))
        .clamp(1, MAX_READERS);
    let (work, queue) = mpsc::sync_channel::<Work>(QUEUE);
    let queue = Mutex::new(queue);
    let (done, results) = mpsc::channel::<Done>();
    // Set when the search ends early, so the readers drop what is still queued.
    let abandoned = Interrupt::new();
    let needs = query.needs();
    let prefilter = query.ascii_prefilter();
    std::thread::scope(|scope| {
        for _ in 0..readers {
            let reader = reader.another();
            let (queue, done, abandoned, prefilter) =
                (&queue, done.clone(), &abandoned, &prefilter);
            scope.spawn(move || {
                let mut scratch = Scratch::default();
                let mut buffer = Vec::new();
                loop {
                    // The lock is held only while taking one unit.
                    let Ok(Work {
                        index,
                        scanned,
                        commits,
                    }) = queue.lock().recv()
                    else {
                        return;
                    };
                    let mut matches = Vec::new();
                    let mut failure = None;
                    for Walked { id, parents, .. } in commits {
                        if abandoned.is_interrupted() || interrupt.is_interrupted() {
                            return;
                        }
                        let read = reader.read_raw(&id, &mut buffer).and_then(|raw| {
                            if !passes_raw_ascii_prefilter(raw, prefilter) {
                                return Ok(None);
                            }
                            let commit = reader.decode(&id, raw)?;
                            if !query.matches(&id, &commit, &reader, dates, needs, &mut scratch) {
                                return Ok(None);
                            }
                            reader.summary(Oid::from(id), parents, &commit).map(Some)
                        });
                        match read {
                            Ok(Some(commit)) => matches.push(commit),
                            Ok(None) => {}
                            Err(error) => {
                                failure = Some(error);
                                break;
                            }
                        }
                    }
                    let matches = failure.map_or(Ok(matches), Err);
                    if done
                        .send(Done {
                            index,
                            scanned,
                            matches,
                        })
                        .is_err()
                    {
                        return;
                    }
                }
            });
        }
        drop(done);
        let mut order = InOrder::default();
        let end = feed_and_collect(
            &mut ids, query, dates, &work, &results, &mut order, sink, interrupt,
        );
        // Whatever the end, nothing more is handed out; the readers see the queue close (or
        // `abandoned`) and return, and the scope joins them.
        abandoned.interrupt();
        drop(work);
        end
    })
}

/// Walks, filters by the commit id (`sha:`) before any object is read, hands out
/// non-empty candidate units, and passes results on in order.
fn feed_and_collect(
    ids: &mut IdWalk,
    query: &CommitQuery,
    dates: SearchDates,
    work: &mpsc::SyncSender<Work>,
    results: &mpsc::Receiver<Done>,
    order: &mut InOrder,
    sink: &mut dyn FnMut(SearchBatch<'_>) -> ControlFlow<()>,
    interrupt: &Interrupt,
) -> Result<SearchEnd, GitError> {
    let cancelled = || GitError::Cancelled {
        what: "history search".to_owned(),
    };
    let mut handed_out = 0;
    let mut walked = 0;
    let mut pending: Option<Work> = None;
    let mut walking = true;
    loop {
        if interrupt.is_interrupted() {
            return Err(cancelled());
        }
        if walking && pending.is_none() {
            let size = if handed_out < 4 { FIRST_BATCH } else { BATCH };
            let mut commits = Vec::new();
            let mut unit_scanned = 0;
            while unit_scanned < size {
                let Some(commit) = ids.next()? else {
                    walking = false;
                    break;
                };
                unit_scanned += 1;
                if query.can_match_metadata(&commit.id, None, dates) {
                    commits.push(commit);
                }
            }
            walked += unit_scanned;
            if !walking {
                order.total = Some(walked);
            }
            if unit_scanned > 0 {
                if commits.is_empty() {
                    // Metadata rejected every commit in this unit: pass straight through
                    // without waking reader threads.
                    let index = handed_out;
                    handed_out += 1;
                    let empty_done = Done {
                        index,
                        scanned: unit_scanned,
                        matches: Ok(Vec::new()),
                    };
                    if order.accept(empty_done, sink)?.is_break() {
                        return Ok(SearchEnd::Stopped);
                    }
                } else {
                    pending = Some(Work {
                        index: handed_out,
                        scanned: unit_scanned,
                        commits,
                    });
                    handed_out += 1;
                }
            }
        }
        // Hand the unit out without waiting when the queue is full: results are collected
        // meanwhile, so the readers are never held up by this thread.
        if let Some(unit) = pending.take() {
            match work.try_send(unit) {
                Ok(()) => {}
                Err(mpsc::TrySendError::Full(unit)) => pending = Some(unit),
                Err(mpsc::TrySendError::Disconnected(_)) => return Err(cancelled()),
            }
        }
        let busy = walking || pending.is_some();
        // While there is walking or handing out to do, take only what is ready; once there is
        // not, or when the queue is full, wait for the readers.
        let waits = !walking || pending.is_some();
        let mut next = if waits {
            if order.passed == handed_out && !busy {
                return Ok(SearchEnd::Done {
                    scanned: order.scanned,
                });
            }
            match results.recv() {
                Ok(done) => Some(done),
                // Every reader is gone before every unit came back: they were interrupted.
                Err(mpsc::RecvError) => return Err(cancelled()),
            }
        } else {
            results.try_recv().ok()
        };
        while let Some(done) = next {
            if order.accept(done, sink)?.is_break() {
                return Ok(SearchEnd::Stopped);
            }
            next = results.try_recv().ok();
        }
    }
}

/// Puts the readers' results back in walk order and passes them to the sink.
#[derive(Default)]
struct InOrder {
    /// Units that came back before an earlier one.
    waiting: std::collections::BTreeMap<usize, Done>,
    /// How many units have gone to the sink.
    passed: usize,
    /// How many commits those units held.
    scanned: usize,
    /// The walk's length, once it has ended.
    total: Option<usize>,
}

impl InOrder {
    /// Takes one result and passes on every unit that is next in order.
    fn accept(
        &mut self,
        done: Done,
        sink: &mut dyn FnMut(SearchBatch<'_>) -> ControlFlow<()>,
    ) -> Result<ControlFlow<()>, GitError> {
        self.waiting.insert(done.index, done);
        while let Some(done) = self.waiting.remove(&self.passed) {
            self.passed += 1;
            self.scanned += done.scanned;
            let matches = done.matches?;
            let batch = SearchBatch {
                matches: &matches,
                scanned: self.scanned,
                total: self.total,
            };
            if sink(batch).is_break() {
                return Ok(ControlFlow::Break(()));
            }
        }
        Ok(ControlFlow::Continue(()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(negated: bool, qualifier: Option<Qualifier>, value: &str, quoted: bool) -> Word {
        Word {
            negated,
            qualifier,
            value: value.to_owned(),
            quoted,
        }
    }

    #[test]
    fn words_split_at_spaces_outside_quotes_and_know_their_qualifier() {
        assert_eq!(
            words(
                r#"  fix  -typo "two words" author:"Ann Lee" -path:src fix:typo "author:x" - or"#
            ),
            vec![
                word(false, None, "fix", false),
                word(true, None, "typo", false),
                word(false, None, "two words", true),
                word(false, Some(Qualifier::Author), "Ann Lee", true),
                word(true, Some(Qualifier::Path), "src", false),
                word(false, None, "fix:typo", false),
                word(false, None, "author:x", true),
                word(false, None, "", false),
                word(false, None, "or", false),
            ]
        );
        // An unclosed quote runs to the end; a quote after `-` is excluded text, and a `-`
        // inside quotes is text.
        assert_eq!(
            words(r#"-"merge branch"#),
            vec![word(true, None, "merge branch", true)]
        );
        assert_eq!(words(r#""-x""#), vec![word(false, None, "-x", true)]);
        assert_eq!(
            words("AUTHOR:ann"),
            vec![word(false, Some(Qualifier::Author), "ann", false)]
        );
        assert_eq!(words(""), Vec::new());
    }

    /// A parsed query written out: groups joined by ` | `, terms by ` & `, then the `path:`
    /// and `content:` terms.
    fn written(query: &CommitQuery) -> String {
        let term = |term: &Term| {
            let test = match &term.test {
                Test::Text(needle) => format!("text({})", needle.lower),
                Test::Author(needle) => format!("author({})", needle.lower),
                Test::Committer(needle) => format!("committer({})", needle.lower),
                Test::Sha(sha) => format!("sha({})", sha.hex),
                Test::Before(bound) => format!("before({})", bound_written(*bound)),
                Test::After(bound) => format!("after({})", bound_written(*bound)),
            };
            format!("{}{test}", if term.negated { "!" } else { "" })
        };
        let mut out = query
            .any
            .iter()
            .map(|group| group.iter().map(term).collect::<Vec<_>>().join(" & "))
            .collect::<Vec<_>>()
            .join(" | ");
        let path = query.path().map(|path| format!(" path({path})"));
        let content = query
            .content()
            .map(|content| format!(" content({content})"));
        out += &path.unwrap_or_default();
        out += &content.unwrap_or_default();
        out.trim().to_owned()
    }

    fn bound_written(bound: DateBound) -> String {
        match bound {
            DateBound::Day { year, month, day } => format!("{year}-{month}-{day}"),
            DateBound::Ago(seconds) => format!("{}d ago", seconds / DAY),
        }
    }

    #[test]
    fn queries_parse_into_groups_of_terms() {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let long_sha = format!("sha:{sha}");
        let long_sha_parsed = format!("sha({sha})");
        let table: Vec<(&str, &str)> = vec![
            // Words and phrases.
            ("", ""),
            ("   ", ""),
            ("fix", "text(fix)"),
            ("Fix TYPO", "text(fix) & text(typo)"),
            ("\"fix typo\"", "text(fix typo)"),
            ("\"Unclosed quote runs", "text(unclosed quote runs)"),
            ("fix:typo", "text(fix:typo)"),
            ("http://example.com", "text(http://example.com)"),
            ("naïve Ünïcode", "text(naïve) & text(ünïcode)"),
            // Exclusion.
            ("-typo", "!text(typo)"),
            (
                "fix -typo -\"merge branch\"",
                "text(fix) & !text(typo) & !text(merge branch)",
            ),
            ("-", ""),
            ("fix - typo", "text(fix) & text(typo)"),
            ("\"-typo\"", "text(-typo)"),
            ("--force", "!text(-force)"),
            ("well-known", "text(well-known)"),
            // People.
            ("author:ann", "author(ann)"),
            ("AUTHOR:Ann", "author(ann)"),
            ("author:\"Ann Lee\"", "author(ann lee)"),
            ("-author:ann@example.com", "!author(ann@example.com)"),
            ("committer:bot fix", "committer(bot) & text(fix)"),
            ("author:", ""),
            ("author: ann", "text(ann)"),
            ("\"author:ann\"", "text(author:ann)"),
            // Ids: a qualifier, in any case, up to a whole id.
            ("sha:ABC1234", "sha(abc1234)"),
            ("-sha:abc", "!sha(abc)"),
            (&long_sha, &long_sha_parsed),
            // Dates.
            ("after:2024-05-01", "after(2024-5-1)"),
            (
                "before:2024-02-29 after:2023-12-31",
                "before(2024-2-29) & after(2023-12-31)",
            ),
            ("after:3d", "after(3d ago)"),
            ("before:2w -after:1y", "before(14d ago) & !after(365d ago)"),
            ("after:6M", "after(180d ago)"),
            // Alternatives.
            ("fix or typo", "text(fix) | text(typo)"),
            (
                "fix author:ann OR -typo sha:abc",
                "text(fix) & author(ann) | !text(typo) & sha(abc)",
            ),
            ("or", ""),
            ("or fix or or typo or", "text(fix) | text(typo)"),
            ("\"or\" fix", "text(or) & text(fix)"),
            ("-or", "!text(or)"),
            ("order", "text(order)"),
            // Files and their contents.
            ("path:src/main.rs", "path(src/main.rs)"),
            (
                "path:\"my docs/read me.md\" fix",
                "text(fix) path(my docs/read me.md)",
            ),
            ("content:TODO", "content(TODO)"),
            (
                "content:\"fn main\" path:src -author:bot",
                "!author(bot) path(src) content(fn main)",
            ),
            ("path:", ""),
        ];
        assert!(table.len() >= 30);
        for (text, expected) in &table {
            let query =
                CommitQuery::parse(text).unwrap_or_else(|error| panic!("{text:?}: {error}"));
            assert_eq!(&written(&query), expected, "{text:?}");
            assert_eq!(query.is_empty(), expected.is_empty(), "{text:?}");
        }
        assert!(CommitQuery::parse("path:src").unwrap().needs_git());
        assert!(!CommitQuery::parse("author:ann fix").unwrap().needs_git());
    }

    #[test]
    fn a_query_that_cannot_be_searched_says_why() {
        let table = [
            (
                "sha:xyz",
                "sha: takes the first characters of a commit id (0–9, a–f)",
            ),
            (
                "sha:0123456789abcdef0123456789abcdef012345678",
                "sha: takes the first characters of a commit id (0–9, a–f)",
            ),
            (
                "after:yesterday",
                "after: takes a date like 2024-05-01, or an age like 3d or 2w",
            ),
            (
                "before:2024-02-30",
                "before: takes a date like 2024-05-01, or an age like 3d or 2w",
            ),
            (
                "before:2024-13-01",
                "before: takes a date like 2024-05-01, or an age like 3d or 2w",
            ),
            (
                "after:3h",
                "after: takes a date like 2024-05-01, or an age like 3d or 2w",
            ),
            ("-path:src", "path: can't be excluded with -"),
            ("-content:x", "content: can't be excluded with -"),
            ("path:a path:b", "Only one path: can be searched"),
            (
                "content:a fix content:b",
                "Only one content: can be searched",
            ),
            (
                "path:src or fix",
                "path: and content: can't be combined with or",
            ),
            (
                "fix or content:x",
                "path: and content: can't be combined with or",
            ),
        ];
        for (text, message) in table {
            let error = CommitQuery::parse(text).expect_err(text);
            assert_eq!(error.message(), message, "{text:?}");
        }
    }

    #[test]
    fn days_count_from_the_epoch() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(1969, 12, 31), -1);
        assert_eq!(days_from_civil(2000, 3, 1), 11_017);
        assert_eq!(days_from_civil(2024, 2, 29), 19_782);
        assert_eq!(days_from_civil(2024, 5, 1) * DAY, 1_714_521_600);
        assert_eq!(days_in_month(2024, 2), 29);
        assert_eq!(days_in_month(1900, 2), 28);
        assert_eq!(days_in_month(2000, 2), 29);
        assert_eq!(days_in_month(2023, 13), 0);
    }

    #[test]
    fn a_named_day_begins_at_midnight_where_the_searcher_is() {
        let day = DateBound::Day {
            year: 2024,
            month: 5,
            day: 1,
        };
        let utc = SearchDates {
            now: 0,
            utc_offset_seconds: 0,
        };
        assert_eq!(day.at(utc), 1_714_521_600);
        // Two hours east of UTC the day begins two hours earlier.
        let east = SearchDates {
            now: 0,
            utc_offset_seconds: 7_200,
        };
        assert_eq!(day.at(east), 1_714_521_600 - 7_200);
        let now = SearchDates {
            now: 1_000_000,
            utc_offset_seconds: 7_200,
        };
        assert_eq!(DateBound::Ago(3 * DAY).at(now), 1_000_000 - 3 * DAY);
    }

    #[test]
    fn verdicts_combine_as_three_valued_logic() {
        use Verdict::{No, Unknown, Yes};
        assert_eq!(Yes.and(Unknown), Unknown);
        assert_eq!(No.and(Unknown), No);
        assert_eq!(Yes.or(Unknown), Yes);
        assert_eq!(No.or(Unknown), Unknown);
        assert_eq!(Unknown.not(), Unknown);
        assert_eq!(Yes.not(), No);
    }
}
