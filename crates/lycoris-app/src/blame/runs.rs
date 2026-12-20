//! What is known so far about who changed each line: the table a streaming blame fills in.
//!
//! Chunks arrive in git's order (newest commits first, lines in no order). [`Attribution`]
//! keeps them and an index from line to chunk, so drawing a row is one lookup and adding a
//! chunk touches only its own lines. A line no chunk has named yet is simply unknown: its
//! gutter stays empty.
//!
//! A *run* is what the gutter labels once: consecutive lines blamed on the same commit,
//! whether git reported them as one chunk or several.

use lycoris_git::{BlameChunk, Oid};

/// The lines of a file and the chunk blaming each, as far as the blame has come.
#[derive(Debug, Default)]
pub(crate) struct Attribution {
    chunks: Vec<BlameChunk>,
    /// Per line (0-based): the index of its chunk in `chunks` plus one, or 0 while unknown.
    by_line: Vec<u32>,
    known: usize,
}

impl Attribution {
    /// A table for a file of `lines` lines, nothing known yet.
    pub(crate) fn new(lines: usize) -> Attribution {
        Attribution {
            chunks: Vec::new(),
            by_line: vec![0; lines],
            known: 0,
        }
    }

    /// Records `chunk`. Lines outside the file (the text and the blame disagree) are left
    /// out rather than trusted.
    pub(crate) fn add(&mut self, chunk: BlameChunk) {
        let Ok(marker) = u32::try_from(self.chunks.len() + 1) else {
            return;
        };
        let start = (chunk.final_line as usize).saturating_sub(1);
        let end = start
            .saturating_add(chunk.lines as usize)
            .min(self.by_line.len());
        for slot in self.by_line.get_mut(start..end).unwrap_or_default() {
            if *slot == 0 {
                self.known += 1;
            }
            *slot = marker;
        }
        self.chunks.push(chunk);
    }

    /// The chunk blaming 0-based line `line`, once known.
    pub(crate) fn chunk_at(&self, line: usize) -> Option<&BlameChunk> {
        let marker = *self.by_line.get(line)?;
        self.chunks.get((marker as usize).checked_sub(1)?)
    }

    /// The commit blamed for `line`, once known.
    pub(crate) fn commit_at(&self, line: usize) -> Option<Oid> {
        self.chunk_at(line).map(|chunk| chunk.commit.oid)
    }

    /// Whether `line` is the first line of its run: the line above is blamed on another
    /// commit, or not known yet. `false` for a line that is itself unknown.
    pub(crate) fn starts_run(&self, line: usize) -> bool {
        let Some(commit) = self.commit_at(line) else {
            return false;
        };
        line.checked_sub(1)
            .and_then(|above| self.commit_at(above))
            .is_none_or(|above| above != commit)
    }

    /// How many chunks have arrived.
    pub(crate) fn chunk_count(&self) -> usize {
        self.chunks.len()
    }

    /// How many lines have a commit.
    pub(crate) fn known_lines(&self) -> usize {
        self.known
    }

    /// How many lines the file has.
    pub(crate) fn line_count(&self) -> usize {
        self.by_line.len()
    }
}

/// How strongly the age bar of a commit authored at `time` is drawn, seen at `now` (both in
/// seconds since the Unix epoch): 1.0 for a change of the last week, fading in steps to
/// [`OLDEST_STRENGTH`] past three years. Steps by absolute age, so a bar never changes while
/// later chunks arrive.
pub(crate) fn age_strength(time: i64, now: i64) -> f32 {
    const DAY: i64 = 24 * 60 * 60;
    const STEPS: [(i64, f32); 5] = [
        (7 * DAY, 1.0),
        (30 * DAY, 0.8),
        (90 * DAY, 0.62),
        (365 * DAY, 0.46),
        (3 * 365 * DAY, 0.32),
    ];
    let age = now.saturating_sub(time);
    STEPS
        .iter()
        .find(|(limit, _)| age <= *limit)
        .map_or(OLDEST_STRENGTH, |(_, strength)| *strength)
}

/// The age bar's strength for the oldest changes.
pub(crate) const OLDEST_STRENGTH: f32 = 0.2;

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use lycoris_git::BlameCommit;

    use super::*;

    fn commit(byte: &str) -> Arc<BlameCommit> {
        Arc::new(BlameCommit {
            oid: byte.repeat(40).parse().unwrap(),
            author: "Ada".into(),
            author_mail: "ada@example.invalid".into(),
            author_time: 0,
            summary: "subject".into(),
            previous: None,
            boundary: false,
        })
    }

    fn chunk(commit: &Arc<BlameCommit>, final_line: u32, lines: u32) -> BlameChunk {
        BlameChunk {
            commit: Arc::clone(commit),
            final_line,
            original_line: final_line,
            lines,
            path: "a.rs".into(),
        }
    }

    #[test]
    fn lines_are_unknown_until_their_chunk_arrives() {
        let (a, b) = (commit("a"), commit("b"));
        let mut table = Attribution::new(6);
        assert_eq!(table.known_lines(), 0);
        assert_eq!(table.commit_at(0), None);
        table.add(chunk(&b, 5, 2));
        assert_eq!(table.known_lines(), 2);
        assert_eq!(table.commit_at(4), Some(b.oid));
        assert_eq!(table.commit_at(3), None, "not reported yet");
        table.add(chunk(&a, 1, 4));
        assert_eq!(table.known_lines(), 6);
        assert_eq!(table.chunk_count(), 2);
        assert_eq!(table.commit_at(0), Some(a.oid));
        assert_eq!(table.commit_at(6), None, "past the end");
    }

    #[test]
    fn a_run_starts_where_the_commit_changes_even_across_chunks() {
        let (a, b) = (commit("a"), commit("b"));
        let mut table = Attribution::new(7);
        // Two adjacent chunks of the same commit read as one run.
        table.add(chunk(&a, 1, 2));
        table.add(chunk(&a, 3, 1));
        table.add(chunk(&b, 4, 2));
        table.add(chunk(&a, 7, 1));
        let starts: Vec<bool> = (0..7).map(|line| table.starts_run(line)).collect();
        assert_eq!(starts, [true, false, false, true, false, false, true]);
        // Line 6 is unknown: it starts nothing, and the known line after it starts a run.
        assert_eq!(table.commit_at(5), None);
    }

    #[test]
    fn a_chunk_reaching_past_the_file_is_clipped() {
        let a = commit("a");
        let mut table = Attribution::new(3);
        table.add(chunk(&a, 3, 10));
        table.add(chunk(&a, 40, 2));
        assert_eq!(table.known_lines(), 1);
        assert_eq!(table.commit_at(2), Some(a.oid));
    }

    #[test]
    fn age_bars_fade_in_steps_and_never_vanish() {
        let now = 2_000_000_000;
        let day = 24 * 60 * 60;
        assert!((age_strength(now, now) - 1.0).abs() < f32::EPSILON);
        assert!(
            (age_strength(now + 50, now) - 1.0).abs() < f32::EPSILON,
            "a clock ahead"
        );
        let strengths: Vec<f32> = [1, 20, 60, 200, 800, 5000]
            .iter()
            .map(|days| age_strength(now - days * day, now))
            .collect();
        assert!(
            strengths.windows(2).all(|pair| pair[0] > pair[1]),
            "{strengths:?}"
        );
        assert!((strengths[5] - OLDEST_STRENGTH).abs() < f32::EPSILON);
    }
}
