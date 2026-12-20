//! Text selection in the read-only code views ([`DiffView`](crate::DiffView) and
//! [`CodeView`](crate::CodeView)): the state, what each row shows of it, words, and the text
//! a copy takes.
//!
//! A selection runs between two [`TextPoint`]s, a row and a byte offset in the line that row
//! shows, from the point where the drag started (the anchor) to where the pointer is (the
//! head). In the diff view's split layout a selection belongs to one [`TextSide`]: dragging
//! across the hairline does not reach into the other side, and copying takes only that
//! side's lines. Rows without a line on the selection's side (hunk headers, the filler of a
//! split row) are passed over.
//!
//! The views turn pointer positions into points on the monospace cell grid, as the word
//! highlights do (`code_text`), and draw the selected part of each line from
//! [`TextSelection::range_in`].

use std::ops::Range;

use bstr::ByteSlice as _;

/// A position in a view's text: a row, and a byte offset in the line the row shows (on the
/// selection's side). Points order by row, then offset.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TextPoint {
    /// The row.
    pub row: usize,
    /// A byte offset in the row's line, at a character boundary.
    pub offset: usize,
}

/// Which lines of a row a selection takes: the only line of a unified row (and of the code
/// view), or one side of a split row.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TextSide {
    /// The row's only line.
    #[default]
    Unified,
    /// The left (old) side of a split row.
    Old,
    /// The right (new) side of a split row.
    New,
}

/// How a drag grows: by characters, or by whole words after a double-click.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Granularity {
    Character,
    /// The word the double-click selected; the drag keeps it and grows by words.
    Word(Range<TextPoint>),
}

/// A text selection: see the module docs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextSelection {
    anchor: TextPoint,
    head: TextPoint,
    side: TextSide,
    granularity: Granularity,
}

impl TextSelection {
    /// An empty selection at `point`, as a press starts it.
    pub(crate) fn at(point: TextPoint, side: TextSide) -> Self {
        Self {
            anchor: point,
            head: point,
            side,
            granularity: Granularity::Character,
        }
    }

    /// The word around `point` in `line` (the row's text), as a double-click selects it.
    pub(crate) fn word(point: TextPoint, side: TextSide, line: &[u8]) -> Self {
        let word = word_at(line, point.offset);
        let start = TextPoint {
            row: point.row,
            offset: word.start,
        };
        let end = TextPoint {
            row: point.row,
            offset: word.end,
        };
        Self {
            anchor: start,
            head: end,
            side,
            granularity: Granularity::Word(start..end),
        }
    }

    /// The selection after a press at `point` on `side`, where the row's text is `line`:
    /// a Shift+press (`extend`) moves the head of `current`, a double-press selects the word
    /// at the point, a triple-press the whole line, and any other press starts an empty
    /// selection there for a drag to grow.
    pub(crate) fn press(
        current: Option<Self>,
        point: TextPoint,
        side: TextSide,
        line: &[u8],
        clicks: usize,
        extend: bool,
    ) -> Self {
        match (current, extend, clicks) {
            (Some(mut selection), true, _) => {
                selection.extend_to(point, line);
                selection
            }
            (_, _, 2) => Self::word(point, side, line),
            (_, _, 3) => {
                let end = line.strip_suffix(b"\r").unwrap_or(line).len();
                let row = point.row;
                let mut whole = Self::at(TextPoint { row, offset: 0 }, side);
                whole.extend_to(TextPoint { row, offset: end }, line);
                whole
            }
            _ => Self::at(point, side),
        }
    }

    /// The side this selection belongs to.
    pub fn side(&self) -> TextSide {
        self.side
    }

    /// The start and end, in reading order.
    pub fn ordered(&self) -> (TextPoint, TextPoint) {
        if self.anchor <= self.head {
            (self.anchor, self.head)
        } else {
            (self.head, self.anchor)
        }
    }

    /// Whether nothing is selected (a press without a drag).
    pub fn is_empty(&self) -> bool {
        self.anchor == self.head
    }

    /// Moves the head to `point`, keeping the anchor: a drag, or a Shift+click. After a
    /// double-click the selection grows by words: `line` is the head row's text, so the head
    /// snaps to the edge of the word under it, and the double-clicked word stays selected.
    pub(crate) fn extend_to(&mut self, point: TextPoint, line: &[u8]) {
        match &self.granularity {
            Granularity::Character => self.head = point,
            Granularity::Word(word) => {
                let under = word_at(line, point.offset);
                if point < word.start {
                    self.anchor = word.end;
                    self.head = TextPoint {
                        row: point.row,
                        offset: under.start,
                    };
                } else {
                    self.anchor = word.start;
                    self.head = TextPoint {
                        row: point.row,
                        offset: under.end.max(if point.row == word.end.row {
                            word.end.offset
                        } else {
                            0
                        }),
                    };
                }
            }
        }
    }

    /// Moves both ends (and the double-clicked word) to the rows `shift` gives, after rows
    /// were inserted or removed above them.
    pub(crate) fn shift_rows(&mut self, shift: impl Fn(usize) -> usize) {
        let moved = |point: TextPoint| TextPoint {
            row: shift(point.row),
            offset: point.offset,
        };
        self.anchor = moved(self.anchor);
        self.head = moved(self.head);
        if let Granularity::Word(word) = &mut self.granularity {
            *word = moved(word.start)..moved(word.end);
        }
    }

    /// The selected bytes of row `row` on `side`, whose line is `len` bytes long, and whether
    /// the selection continues past the line's end (its newline is selected too). `None` when
    /// the row is outside the selection or on the other side.
    pub(crate) fn range_in(
        &self,
        row: usize,
        side: TextSide,
        len: usize,
    ) -> Option<(Range<usize>, bool)> {
        if side != self.side || self.is_empty() {
            return None;
        }
        let (start, end) = self.ordered();
        if row < start.row || row > end.row {
            return None;
        }
        let from = if row == start.row { start.offset } else { 0 };
        let to = if row == end.row { end.offset } else { len };
        Some((from.min(len)..to.min(len), row < end.row))
    }

    /// The selected text: the selected part of every line between the start and the end,
    /// one per line, joined with newlines. `line` gives each row's line on the selection's
    /// side, or `None` for a row without one, which is left out. Lines that are not UTF-8
    /// are copied with replacement characters, and a final carriage return is dropped.
    pub(crate) fn text<'a>(&self, line: impl Fn(usize) -> Option<&'a [u8]>) -> String {
        let (start, end) = self.ordered();
        let mut parts = Vec::new();
        for row in start.row..=end.row {
            let Some(text) = line(row) else { continue };
            let text = text.strip_suffix(b"\r").unwrap_or(text);
            if let Some((range, _)) = self.range_in(row, self.side, text.len()) {
                parts.push(
                    text.get(range)
                        .unwrap_or_default()
                        .to_str_lossy()
                        .into_owned(),
                );
            }
        }
        parts.join("\n")
    }
}

/// The class of a character for word selection: a word is a run of one class.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Class {
    /// Letters, digits and underscores.
    Word,
    Whitespace,
    /// Anything else; runs of it select together (`->`, `::`, `!=`).
    Punctuation,
}

fn class(ch: char) -> Class {
    if ch.is_alphanumeric() || ch == '_' {
        Class::Word
    } else if ch.is_whitespace() {
        Class::Whitespace
    } else {
        Class::Punctuation
    }
}

/// The byte range of the word at `offset` in `line`: the run of characters of one class
/// (word characters, whitespace, punctuation) that holds the character at `offset`, or the
/// one before it at the end of the line. Empty for an empty line.
pub(crate) fn word_at(line: &[u8], offset: usize) -> Range<usize> {
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    let chars: Vec<(usize, usize, char)> = line.char_indices().collect();
    let Some(index) = chars
        .iter()
        .position(|&(_, end, _)| offset < end)
        .or_else(|| chars.len().checked_sub(1))
    else {
        return 0..0;
    };
    let Some(&(_, _, ch)) = chars.get(index) else {
        return 0..0;
    };
    let kind = class(ch);
    let same = |&&(_, _, ch): &&(usize, usize, char)| class(ch) == kind;
    let first = chars.get(..index).map_or(index, |before| {
        index - before.iter().rev().take_while(same).count()
    });
    let last = index
        + chars
            .get(index + 1..)
            .map_or(0, |after| after.iter().take_while(same).count());
    let start = chars.get(first).map_or(0, |&(start, _, _)| start);
    let end = chars.get(last).map_or(line.len(), |&(_, end, _)| end);
    start..end
}

#[cfg(test)]
mod tests {
    use super::*;

    fn point(row: usize, offset: usize) -> TextPoint {
        TextPoint { row, offset }
    }

    #[test]
    fn a_selection_covers_whole_middle_rows_and_partial_ends() {
        let mut selection = TextSelection::at(point(2, 3), TextSide::Unified);
        assert!(selection.is_empty());
        assert_eq!(selection.range_in(2, TextSide::Unified, 10), None);
        selection.extend_to(point(4, 5), b"");
        assert_eq!(selection.range_in(1, TextSide::Unified, 10), None);
        assert_eq!(
            selection.range_in(2, TextSide::Unified, 10),
            Some((3..10, true))
        );
        assert_eq!(
            selection.range_in(3, TextSide::Unified, 7),
            Some((0..7, true))
        );
        assert_eq!(
            selection.range_in(4, TextSide::Unified, 10),
            Some((0..5, false))
        );
        assert_eq!(selection.range_in(5, TextSide::Unified, 10), None);
    }

    #[test]
    fn a_backwards_drag_selects_the_same_text() {
        let mut selection = TextSelection::at(point(4, 2), TextSide::New);
        selection.extend_to(point(1, 6), b"");
        assert_eq!(selection.ordered(), (point(1, 6), point(4, 2)));
        assert_eq!(selection.range_in(1, TextSide::New, 9), Some((6..9, true)));
        assert_eq!(
            selection.range_in(1, TextSide::Old, 9),
            None,
            "the other side of a split row is never selected"
        );
    }

    #[test]
    fn copied_text_skips_rows_without_a_line_and_drops_carriage_returns() {
        let lines: [Option<&[u8]>; 4] = [
            Some(b"fn main() {\r"),
            None,
            Some(b"    run();"),
            Some(b"}"),
        ];
        let mut selection = TextSelection::at(point(0, 3), TextSide::Old);
        selection.extend_to(point(3, 1), b"");
        let text = selection.text(|row| lines.get(row).copied().flatten());
        assert_eq!(text, "main() {\n    run();\n}");
    }

    #[test]
    fn presses_start_extend_or_select_words_and_lines() {
        let line = b"let total = 42;\r";
        let start = TextSelection::press(None, point(3, 5), TextSide::Unified, line, 1, false);
        assert!(start.is_empty(), "a single press selects nothing yet");
        let extended =
            TextSelection::press(Some(start), point(5, 2), TextSide::Unified, line, 1, true);
        assert_eq!(extended.ordered(), (point(3, 5), point(5, 2)));
        let word = TextSelection::press(None, point(3, 5), TextSide::Unified, line, 2, false);
        assert_eq!(word.ordered(), (point(3, 4), point(3, 9)), "total");
        let whole = TextSelection::press(None, point(3, 5), TextSide::Unified, line, 3, false);
        assert_eq!(
            whole.ordered(),
            (point(3, 0), point(3, 15)),
            "the line, without its carriage return"
        );
        let fresh = TextSelection::press(None, point(1, 1), TextSide::Old, line, 1, true);
        assert!(
            fresh.is_empty(),
            "Shift with nothing selected starts a selection"
        );
    }

    #[test]
    fn words_are_runs_of_one_character_class() {
        let line = b"    let sum = a->b_c + 42;";
        assert_eq!(word_at(line, 6), 4..7, "let");
        assert_eq!(word_at(line, 1), 0..4, "the indentation");
        assert_eq!(word_at(line, 15), 15..17, "->");
        assert_eq!(word_at(line, 17), 17..20, "b_c, underscore included");
        assert_eq!(word_at(line, 99), 25..26, "past the end: the last run");
        assert_eq!(word_at(b"", 0), 0..0);
        assert_eq!(
            word_at("größe = 1".as_bytes(), 2),
            0..7,
            "letters beyond ASCII"
        );
    }

    #[test]
    fn a_double_click_drag_grows_by_whole_words_both_ways() {
        let line = b"alpha beta gamma";
        let mut selection = TextSelection::word(point(0, 7), TextSide::Unified, line);
        assert_eq!(selection.ordered(), (point(0, 6), point(0, 10)));
        selection.extend_to(point(0, 13), line);
        assert_eq!(selection.ordered(), (point(0, 6), point(0, 16)));
        selection.extend_to(point(0, 2), line);
        assert_eq!(
            selection.ordered(),
            (point(0, 0), point(0, 10)),
            "going back keeps the double-clicked word"
        );
    }

    mod proptests {
        use proptest::prelude::*;

        use super::*;

        fn utf8_sample() -> impl Strategy<Value = String> {
            const PARTS: &[&str] = &[
                "", "let", " ", "foo_bar", "->", "::", "é", "日本", "🚀", "\r",
            ];
            prop::collection::vec(prop::sample::select(PARTS), 0..=10).prop_map(|v| v.concat())
        }

        proptest! {
            #![proptest_config(ProptestConfig {
                cases: 128,
                failure_persistence: None,
                ..ProptestConfig::default()
            })]

            #[test]
            fn text_selection_drag_symmetry_side_isolation_and_word_bounds(
                a_row in 0usize..8,
                a_off in 0usize..24,
                b_row in 0usize..8,
                b_off in 0usize..24,
                side_idx in 0usize..3,
                lines in prop::collection::vec(utf8_sample(), 8..=8),
                word_probe in 0usize..40,
            ) {
                let sides = [TextSide::Unified, TextSide::Old, TextSide::New];
                let side = sides[side_idx];
                let pa = point(a_row, a_off);
                let pb = point(b_row, b_off);

                let mut fwd = TextSelection::at(pa, side);
                fwd.extend_to(pb, lines[b_row].as_bytes());
                let mut rev = TextSelection::at(pb, side);
                rev.extend_to(pa, lines[a_row].as_bytes());

                prop_assert_eq!(fwd.ordered(), rev.ordered());
                prop_assert_eq!(fwd.is_empty(), rev.is_empty());
                let get_line = |r: usize| lines.get(r).map(String::as_bytes);
                prop_assert_eq!(fwd.text(get_line), rev.text(get_line));

                for (r, text) in lines.iter().enumerate() {
                    let len = text.strip_suffix('\r').unwrap_or(text).len();
                    prop_assert_eq!(fwd.range_in(r, side, len), rev.range_in(r, side, len));
                    for other in sides {
                        if other != side {
                            prop_assert_eq!(fwd.range_in(r, other, len), None);
                        }
                    }
                    let word = word_at(text.as_bytes(), word_probe);
                    let stripped = text.strip_suffix('\r').unwrap_or(text);
                    prop_assert!(word.start <= word.end && word.end <= stripped.len());
                    prop_assert!(stripped.is_char_boundary(word.start));
                    prop_assert!(stripped.is_char_boundary(word.end));
                }

                // Double-click drag in either direction keeps the initial word selected.
                let line_a = lines[a_row].as_bytes();
                let initial = word_at(line_a, a_off);
                let mut word_sel = TextSelection::word(pa, side, line_a);
                word_sel.extend_to(pb, lines[b_row].as_bytes());
                let (s, e) = word_sel.ordered();
                prop_assert!(s <= point(a_row, initial.start));
                prop_assert!(e >= point(a_row, initial.end));
            }
        }
    }
}
