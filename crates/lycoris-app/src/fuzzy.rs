//! Fuzzy matching for the command palette and go to anything: does a query match a title or
//! a path, and how well.
//!
//! A query matches when its characters appear in the candidate in order, ignoring case and
//! spaces. Matches score higher when they start words, run consecutively, and start early,
//! so "zi" ranks "Zoom in" above "Resize window". Scores only compare candidates for the same
//! query.
//!
//! [`Pattern`] is the prepared form for long lists: it is built once per query and allocates
//! nothing per ASCII candidate. [`score`] is the one-off form. The longest list, the index
//! paths of go to anything (100k in a large repository), is prepared once as [`Prepared`]:
//! lowercased bytes in one buffer, which [`Pattern::score_prepared`] scores with plain loops
//! (a forward pass that rejects non-matches, a backward pass that finds the tightest match,
//! and at most two alignments scored), so a keystroke stays quick even in an unoptimized
//! build.

/// How well `query` matches `candidate`, or `None` when it does not match. An empty query
/// matches everything with score 0.
pub(crate) fn score(query: &str, candidate: &str) -> Option<u32> {
    Pattern::new(query).score(candidate)
}

/// Bonus for a character that starts a word.
const WORD_START: u32 = 8;
/// Bonus for a character right after the previous match.
const CONSECUTIVE: u32 = 5;
/// Every matched character.
const MATCHED: u32 = 1;
/// The largest bonus for an early first match; it shrinks by one per skipped character.
const EARLY: u32 = 6;
/// How many places of the first query character are tried as the start of a match. The
/// first occurrence is often mid-word while a later one starts a word; past a few tries the
/// gain is nil and long paths would cost quadratic time.
const MAX_STARTS: usize = 8;

/// Candidates prepared for [`Pattern::score_prepared`]: each one's bytes with ASCII letters
/// lowercased, in one buffer.
#[derive(Debug, Default)]
pub(crate) struct Prepared {
    bytes: Vec<u8>,
    /// Where each candidate starts in `bytes`; one more entry marks the end.
    starts: Vec<usize>,
}

impl Prepared {
    /// Prepares `candidates`, in order.
    pub(crate) fn new<'a>(candidates: impl IntoIterator<Item = &'a str>) -> Self {
        let mut prepared = Prepared {
            bytes: Vec::new(),
            starts: vec![0],
        };
        for candidate in candidates {
            prepared
                .bytes
                .extend(candidate.bytes().map(|byte| byte.to_ascii_lowercase()));
            prepared.starts.push(prepared.bytes.len());
        }
        prepared
    }

    /// Candidate `index`'s prepared bytes (empty past the end).
    pub(crate) fn get(&self, index: usize) -> &[u8] {
        match (self.starts.get(index), self.starts.get(index + 1)) {
            (Some(&start), Some(&end)) => self.bytes.get(start..end).unwrap_or_default(),
            _ => &[],
        }
    }
}

/// A query prepared for matching many candidates.
#[derive(Clone, Debug)]
pub(crate) struct Pattern {
    /// The query's characters, lowercased, spaces removed.
    chars: Vec<char>,
    /// The same as bytes when the query is ASCII, for the fast path.
    ascii: Option<Vec<u8>>,
}

impl Pattern {
    /// Prepares `query`.
    pub(crate) fn new(query: &str) -> Self {
        let chars: Vec<char> = query
            .chars()
            .filter(|c| !c.is_whitespace())
            .flat_map(char::to_lowercase)
            .collect();
        let ascii = chars
            .iter()
            .all(char::is_ascii)
            .then(|| chars.iter().filter_map(|&c| u8::try_from(c).ok()).collect());
        Self { chars, ascii }
    }

    /// Whether the query is empty (it matches everything).
    pub(crate) fn is_empty(&self) -> bool {
        self.chars.is_empty()
    }

    /// How well the query matches `candidate`, or `None`.
    pub(crate) fn score(&self, candidate: &str) -> Option<u32> {
        if self.chars.is_empty() {
            return Some(0);
        }
        match &self.ascii {
            Some(query) if candidate.is_ascii() => score_ascii(query, candidate.as_bytes()),
            _ => {
                let candidate: Vec<char> = candidate.chars().flat_map(char::to_lowercase).collect();
                score_chars(&self.chars, &candidate)
            }
        }
    }
}

impl Pattern {
    /// How well the query matches a candidate prepared in [`Prepared`] (`bytes`), whose
    /// original text is `original`. Ranks like [`Pattern::score`] but tries only the tightest
    /// match and the first word-starting one.
    pub(crate) fn score_prepared(&self, bytes: &[u8], original: &str) -> Option<u32> {
        match &self.ascii {
            _ if self.chars.is_empty() => Some(0),
            Some(query) => score_bytes(query, bytes),
            None => self.score(original),
        }
    }
}

/// Scores a lowercased ASCII `query` against lowercased `candidate` bytes: rejects a
/// non-match in one forward pass, finds the tightest match ending where the earliest one
/// ends with a backward pass, and scores that alignment and the one starting at the first
/// word-starting occurrence of the query's first byte.
#[expect(
    clippy::indexing_slicing,
    reason = "every index is below the slice length by the loop conditions; this runs for \
              every index path on each keystroke and must stay quick unoptimized"
)]
fn score_bytes(query: &[u8], candidate: &[u8]) -> Option<u32> {
    let (wanted, length) = (query.len(), candidate.len());
    if wanted == 0 {
        return Some(0);
    }
    // Forward: where the earliest match ends.
    let mut matched = 0;
    let mut end = 0;
    while end < length {
        if candidate[end] == query[matched] {
            matched += 1;
            if matched == wanted {
                break;
            }
        }
        end += 1;
    }
    if matched < wanted {
        return None;
    }
    // Backward: the latest start of a match that ends there.
    let mut left = wanted;
    let mut tight = end + 1;
    while tight > 0 {
        tight -= 1;
        if candidate[tight] == query[left - 1] {
            left -= 1;
            if left == 0 {
                break;
            }
        }
    }
    let mut best = align(query, candidate, tight);
    let mut word = 0;
    while word < length && !(candidate[word] == query[0] && starts_word(candidate, word)) {
        word += 1;
    }
    if word < length && word != tight {
        best = best.max(align(query, candidate, word));
    }
    best
}

/// Scores the alignment of `query` in `candidate` that starts at `start` and takes each
/// byte at its first occurrence after the previous one (the bytes form of `score_from`).
#[expect(
    clippy::indexing_slicing,
    reason = "every index is below the slice length by the loop conditions"
)]
fn align(query: &[u8], candidate: &[u8], start: usize) -> Option<u32> {
    let mut total = EARLY.saturating_sub(u32::try_from(start).unwrap_or(u32::MAX));
    let mut position = start;
    let mut previous: Option<usize> = None;
    for &byte in query {
        while position < candidate.len() && candidate[position] != byte {
            position += 1;
        }
        if position == candidate.len() {
            return None;
        }
        total += MATCHED;
        if starts_word(candidate, position) {
            total += WORD_START;
        }
        if previous.is_some_and(|previous| previous + 1 == position) {
            total += CONSECUTIVE;
        }
        previous = Some(position);
        position += 1;
    }
    Some(total)
}

/// Whether byte `index` starts a word: the first one, or one after an ASCII byte that is not
/// alphanumeric. A byte of a multi-byte character counts as part of a word.
fn starts_word(candidate: &[u8], index: usize) -> bool {
    index == 0
        || candidate
            .get(index - 1)
            .is_some_and(|&previous| previous.is_ascii() && !previous.is_ascii_alphanumeric())
}

/// The fast path: an ASCII query against an ASCII candidate, compared without case.
fn score_ascii(query: &[u8], candidate: &[u8]) -> Option<u32> {
    if !is_subsequence(query, candidate) {
        return None;
    }
    let first = *query.first()?;
    let find = |position: usize, wanted: usize| {
        let wanted = query.get(wanted)?;
        candidate
            .get(position..)?
            .iter()
            .position(|c| c.eq_ignore_ascii_case(wanted))
    };
    let word_start =
        |index: usize| is_word_start(index, |i| candidate.get(i).copied().map(char::from));
    candidate
        .iter()
        .enumerate()
        .filter(|&(_, c)| c.eq_ignore_ascii_case(&first))
        .take(MAX_STARTS)
        .filter_map(|(start, _)| score_from(query.len(), start, find, word_start))
        .max()
}

/// Whether `query`'s bytes appear in `candidate` in order, ignoring ASCII case: one pass,
/// which rejects most of a long list before any scoring.
fn is_subsequence(query: &[u8], candidate: &[u8]) -> bool {
    let mut wanted = query.iter();
    let Some(mut next) = wanted.next() else {
        return true;
    };
    for c in candidate {
        if c.eq_ignore_ascii_case(next) {
            match wanted.next() {
                Some(following) => next = following,
                None => return true,
            }
        }
    }
    false
}

/// The general path over lowercased characters.
fn score_chars(query: &[char], candidate: &[char]) -> Option<u32> {
    let first = *query.first()?;
    let find = |position: usize, wanted: usize| {
        let wanted = query.get(wanted)?;
        candidate.get(position..)?.iter().position(|c| c == wanted)
    };
    let word_start = |index: usize| is_word_start(index, |i| candidate.get(i).copied());
    candidate
        .iter()
        .enumerate()
        .filter(|&(_, &c)| c == first)
        .take(MAX_STARTS)
        .filter_map(|(start, _)| score_from(query.len(), start, find, word_start))
        .max()
}

/// Scores the alignment that starts at `start` and takes each query character at its first
/// occurrence after the previous one. `find(position, k)` is the offset of query character
/// `k` from `position`; `word_start(i)` says whether candidate index `i` starts a word.
fn score_from(
    query_len: usize,
    start: usize,
    find: impl Fn(usize, usize) -> Option<usize>,
    word_start: impl Fn(usize) -> bool,
) -> Option<u32> {
    let mut total = EARLY.saturating_sub(u32::try_from(start).unwrap_or(u32::MAX));
    let mut position = start;
    let mut previous: Option<usize> = None;
    for wanted in 0..query_len {
        let found = find(position, wanted)? + position;
        total += MATCHED;
        if word_start(found) {
            total += WORD_START;
        }
        if previous.is_some_and(|previous| previous + 1 == found) {
            total += CONSECUTIVE;
        }
        previous = Some(found);
        position = found + 1;
    }
    Some(total)
}

/// Whether the character at `index` starts a word: the first one, or one after a character
/// that is not alphanumeric (a space, `/`, `-`, `_`, `.`).
fn is_word_start(index: usize, at: impl Fn(usize) -> Option<char>) -> bool {
    index == 0
        || index
            .checked_sub(1)
            .and_then(at)
            .is_some_and(|c| !c.is_alphanumeric())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_are_ordered_subsequences_ignoring_case_and_spaces() {
        assert!(score("zoomin", "Zoom in").is_some());
        assert!(score("ZOOM IN", "zoom in").is_some());
        assert!(score("tgs", "Toggle sidebar").is_some());
        assert!(score("nz", "Zoom in").is_none());
        assert!(score("zoomx", "Zoom in").is_none());
        assert_eq!(score("", "anything"), Some(0));
    }

    #[test]
    fn prepared_scores_agree_with_the_general_form_on_paths() {
        let paths = [
            "src/main.rs",
            "src/domain/maintain.rs",
            "src/shell.rs",
            "src/screens/history.rs",
            "docs/Ünïcode/Guide.md",
            "README.md",
        ];
        let prepared = Prepared::new(paths);
        for query in ["main", "shrs", "guide", "md", "zz", "", "ü"] {
            let pattern = Pattern::new(query);
            for (index, path) in paths.iter().enumerate() {
                let fast = pattern.score_prepared(prepared.get(index), path);
                assert_eq!(
                    fast.is_some(),
                    pattern.score(path).is_some(),
                    "{query:?} in {path:?}"
                );
            }
        }
        let pattern = Pattern::new("main");
        assert!(
            pattern.score_prepared(prepared.get(0), paths[0])
                > pattern.score_prepared(prepared.get(1), paths[1])
        );
        // Where the best match is the tightest one (a run of two) or the one at a word start,
        // the prepared form finds what the general one, trying every start, finds.
        for (query, candidate) in [
            ("ab", "xaxab"),
            ("ab", "xab_ab"),
            ("cfg", "src/conf/config"),
        ] {
            let pattern = Pattern::new(query);
            let prepared = Prepared::new([candidate]);
            assert_eq!(
                pattern.score_prepared(prepared.get(0), candidate),
                pattern.score(candidate),
                "{query:?} in {candidate:?}"
            );
        }
        assert_eq!(prepared.get(paths.len()), b"");
    }

    #[test]
    fn word_starts_and_runs_rank_higher() {
        let rank = |query: &str, better: &str, worse: &str| {
            let (b, w) = (score(query, better), score(query, worse));
            assert!(
                b > w,
                "{query:?}: {better:?} ({b:?}) should beat {worse:?} ({w:?})"
            );
        };
        rank("zi", "Zoom in", "Resize window");
        rank("quit", "Quit Lycoris", "Quick edit item text");
        rank("side", "Toggle sidebar", "Inside a dream");
        rank("zo", "Zoom out", "Reset zoom");
        rank("main", "src/main.rs", "src/domain/maintain.rs");
        rank("shrs", "src/shell.rs", "src/screens/history.rs");
    }

    #[test]
    fn the_ascii_and_unicode_paths_agree() {
        for (query, candidate) in [("zi", "Zoom in"), ("shrs", "src/shell.rs"), ("ab", "xaxb")] {
            let ascii = score(query, candidate);
            let general = score_chars(
                &query.chars().collect::<Vec<_>>(),
                &candidate.to_lowercase().chars().collect::<Vec<_>>(),
            );
            assert_eq!(ascii, general, "{query:?} in {candidate:?}");
        }
        assert!(score("été", "Résumé d'été").is_some());
        assert!(score("ÉTÉ", "été").is_some());
        assert!(
            score("ete", "été").is_none(),
            "accents are characters of their own"
        );
    }

    #[test]
    fn subsequence_check_is_exact() {
        assert!(is_subsequence(b"abc", b"xAxBxC"));
        assert!(!is_subsequence(b"abc", b"acb"));
        assert!(is_subsequence(b"", b"anything"));
        assert!(!is_subsequence(b"a", b""));
    }
}
