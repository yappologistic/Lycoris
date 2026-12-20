//! Syntax spans and changed words for the lines of a diff, computed off the UI thread.
//!
//! Each side of a hunk is highlighted as one block, so constructs spanning lines are
//! recognised; a context line takes its spans from the new side. Changed words come from
//! [`lycoris_diff::intraline`] for every removed line paired with an added one.

use std::ops::Range;

use bstr::ByteSlice as _;
use lycoris_diff::{FileDiff, Hunk, LineKind, intraline};
use lycoris_syntax::{Language, Span, highlight_lines};

/// The decorations of one line.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct LineDecoration {
    /// Syntax spans, relative to the line.
    pub(crate) syntax: Vec<Span>,
    /// Changed byte ranges, relative to the line.
    pub(crate) words: Vec<Range<usize>>,
}

/// What to compute.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DecorationOptions {
    /// The language to highlight in, if any.
    pub(crate) language: Option<Language>,
    /// Whether to compute changed words.
    pub(crate) intraline: bool,
    /// Whether added lines that are conflict markers (`<<<<<<<`, `|||||||`, `=======`,
    /// `>>>>>>>`) go without syntax colours, so a conflicted file's markers read as markers
    /// and not as the language's operators (the conflict view's own decoration shows them).
    pub(crate) conflict_markers: bool,
}

/// The decorations of hunk `hunk`, one entry per line.
pub(crate) fn decorate_hunk(hunk: &Hunk, options: DecorationOptions) -> Vec<LineDecoration> {
    let mut lines = vec![LineDecoration::default(); hunk.lines.len()];
    if let Some(language) = options.language {
        for side in [LineKind::Removed, LineKind::Added] {
            let indices: Vec<usize> = hunk
                .lines
                .iter()
                .enumerate()
                .filter(|(_, line)| line.kind == side || line.kind == LineKind::Context)
                .map(|(index, _)| index)
                .collect();
            let texts: Vec<&[u8]> = indices
                .iter()
                .filter_map(|&index| hunk.lines.get(index))
                .map(|line| line.text.as_bytes())
                .collect();
            let spans = highlight_lines(language, &texts);
            for (index, spans) in indices.into_iter().zip(spans) {
                let Some(line) = hunk.lines.get(index) else {
                    continue;
                };
                // Context lines appear on both sides; the new side decides.
                if (line.kind == side || side == LineKind::Added)
                    && let Some(decoration) = lines.get_mut(index)
                {
                    decoration.syntax = spans;
                }
            }
        }
    }
    if options.conflict_markers {
        for (line, decoration) in hunk.lines.iter().zip(&mut lines) {
            if line.kind == LineKind::Added && is_conflict_marker(line.text.as_bytes()) {
                decoration.syntax.clear();
            }
        }
    }
    if options.intraline {
        for row in hunk.split_rows() {
            let (Some(old), Some(new)) = (row.old, row.new) else {
                continue;
            };
            if old == new {
                continue;
            }
            let (Some(old_line), Some(new_line)) = (hunk.lines.get(old), hunk.lines.get(new))
            else {
                continue;
            };
            let (old_words, new_words) = intraline(&old_line.text, &new_line.text);
            if let Some(decoration) = lines.get_mut(old) {
                decoration.words = old_words;
            }
            if let Some(decoration) = lines.get_mut(new) {
                decoration.words = new_words;
            }
        }
    }
    lines
}

/// Whether `text` is a conflict marker line as git writes them: seven or more of one of
/// `<`, `|`, `=`, `>`, then the end of the line or a space (any whitespace after `=`).
fn is_conflict_marker(text: &[u8]) -> bool {
    let Some(&mark) = text.first().filter(|mark| b"<|=>".contains(mark)) else {
        return false;
    };
    let run = text.iter().take_while(|&&byte| byte == mark).count();
    if run < 7 {
        return false;
    }
    match text.get(run) {
        None | Some(b'\n' | b'\r' | b' ') => true,
        Some(byte) => mark == b'=' && byte.is_ascii_whitespace(),
    }
}

/// The decorations of a range of hunks of `file`, as `(hunk index, lines)` pairs.
pub(crate) fn decorate_hunks(
    file: &FileDiff,
    hunks: &[usize],
    options: DecorationOptions,
) -> Vec<(usize, Vec<LineDecoration>)> {
    hunks
        .iter()
        .filter_map(|&index| {
            file.hunks()
                .get(index)
                .map(|hunk| (index, decorate_hunk(hunk, options)))
        })
        .collect()
}

/// Splits hunk indices into batches of about `lines_per_batch` lines, starting with the hunk
/// at `first` and moving outwards, so what the user is looking at is decorated first.
pub(crate) fn batches(file: &FileDiff, first: usize, lines_per_batch: usize) -> Vec<Vec<usize>> {
    let count = file.hunks().len();
    let first = first.min(count.saturating_sub(1));
    let mut order = Vec::with_capacity(count);
    order.push(first);
    for distance in 1..count {
        if let Some(after) = first.checked_add(distance).filter(|&index| index < count) {
            order.push(after);
        }
        if let Some(before) = first.checked_sub(distance) {
            order.push(before);
        }
    }
    order.truncate(count);

    let mut batches = Vec::new();
    let mut current = Vec::new();
    let mut lines = 0;
    for index in order {
        lines += file.hunks().get(index).map_or(0, |hunk| hunk.lines.len());
        current.push(index);
        if lines >= lines_per_batch {
            batches.push(std::mem::take(&mut current));
            lines = 0;
        }
    }
    if !current.is_empty() {
        batches.push(current);
    }
    batches
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use lycoris_diff::parse;
    use lycoris_syntax::Highlight;

    use super::*;

    fn file(diff: &str) -> FileDiff {
        parse(diff.as_bytes()).files.remove(0)
    }

    #[test]
    fn sides_are_highlighted_separately_and_words_paired() {
        let file = file(
            "--- a/f.rs\n+++ b/f.rs\n@@ -1,3 +1,3 @@\n /* open\n-x */ let a = 1;\n+x */ let a = 2;\n",
        );
        let options = DecorationOptions {
            language: Some(Language::Rust),
            intraline: true,
            conflict_markers: false,
        };
        let lines = decorate_hunk(&file.hunks()[0], options);
        assert_eq!(lines.len(), 3);
        // The comment opened on the context line continues on both sides.
        assert_eq!(lines[1].syntax[0].class, Highlight::Comment);
        assert_eq!(lines[2].syntax[0].class, Highlight::Comment);
        assert_eq!(lines[1].words, vec![13..14]);
        assert_eq!(lines[2].words, vec![13..14]);
        assert_eq!(lines[0].words, Vec::<Range<usize>>::new());
    }

    #[test]
    fn nothing_is_computed_when_switched_off() {
        let file = file("--- a/f\n+++ b/f\n@@ -1 +1 @@\n-a = 1\n+a = 2\n");
        let options = DecorationOptions {
            language: None,
            intraline: false,
            conflict_markers: false,
        };
        let lines = decorate_hunk(&file.hunks()[0], options);
        assert!(lines.iter().all(|line| *line == LineDecoration::default()));
    }

    #[test]
    fn conflict_markers_lose_their_syntax_colours_when_asked() {
        let file = file(
            "--- a/f.rs\n+++ b/f.rs\n@@ -1 +1,8 @@\n-let a = 0;\n+<<<<<<< HEAD\n+let a = 1;\n\
             +||||||| base\n+let a = 0;\n+=======\t\n+let a = 2;\n+>>>>>>> topic\n+<<<<<<<<x\n",
        );
        let decorate = |conflict_markers| {
            decorate_hunk(
                &file.hunks()[0],
                DecorationOptions {
                    language: Some(Language::Rust),
                    intraline: false,
                    conflict_markers,
                },
            )
        };
        let coloured = |lines: &[LineDecoration]| -> Vec<bool> {
            lines.iter().map(|line| !line.syntax.is_empty()).collect()
        };

        let plain = decorate(false);
        let marked = decorate(true);

        // Rows: the removed line, then <<<, code, |||, code, ===, code, >>>, and a line that
        // only starts like a marker.
        let markers = [1, 3, 5, 7];
        assert!(
            markers.iter().any(|&row| coloured(&plain)[row]),
            "the language colours some marker by itself: {plain:?}"
        );
        let mut expected = coloured(&plain);
        for row in markers {
            expected[row] = false;
        }
        assert_eq!(
            coloured(&marked),
            expected,
            "only the markers lose their colours"
        );
        assert!(
            coloured(&marked)[2] && coloured(&marked)[8],
            "code keeps its colours"
        );
    }

    #[test]
    fn conflict_markers_are_seven_or_more_marks_then_a_space_or_the_end() {
        for marker in [
            &b"<<<<<<<"[..],
            b"<<<<<<< HEAD",
            b"|||||||| base",
            b"=======",
            b"=======\t",
            b">>>>>>> topic\n",
        ] {
            assert!(is_conflict_marker(marker), "{:?}", marker.as_bstr());
        }
        for other in [
            &b"<<<<<< six"[..],
            b"<<<<<<<x",
            b"<<<<<<<\tHEAD",
            b"=======x",
            b"-------",
            b" <<<<<<<",
            b"",
        ] {
            assert!(!is_conflict_marker(other), "{:?}", other.as_bstr());
        }
    }

    #[test]
    fn batches_start_at_the_viewport_and_cover_every_hunk() {
        let mut diff = String::from("--- a/f\n+++ b/f\n");
        for hunk in 0..6 {
            let start = hunk * 10 + 1;
            write!(diff, "@@ -{start},1 +{start},1 @@\n-a\n+b\n").unwrap();
        }
        let file = file(&diff);
        let batches = batches(&file, 3, 4);
        assert_eq!(batches, [vec![3, 4], vec![2, 5], vec![1, 0]]);
        assert_eq!(super::batches(&file, 99, 100), [vec![5, 4, 3, 2, 1, 0]]);
    }
}
