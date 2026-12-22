//! The text, selection and undo history behind a text field.
//!
//! [`EditBuffer`] is pure: it knows nothing about GPUI, fonts or layout, so the editing rules
//! (grapheme-safe movement, word jumps, IME composition, the length limit, undo grouping) are
//! unit-tested here and shared by `TextInput` and `TextArea`, which add layout and painting.
//!
//! Offsets are UTF-8 byte offsets into the text and always sit on `char` boundaries; movement
//! and deletion step over whole grapheme clusters, so "é" written as `e` + U+0301 or a flag
//! emoji is one step. The platform's input method speaks UTF-16 offsets; the `*_utf16`
//! helpers convert at that boundary.

use std::ops::Range;

use unicode_segmentation::UnicodeSegmentation as _;

/// How many undo steps a buffer keeps. Older steps are dropped first.
const UNDO_LIMIT: usize = 200;

/// Whether the text may contain line breaks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LineMode {
    /// One line: line breaks in typed or pasted text become spaces.
    Single,
    /// Several lines: `\r\n` and `\r` are stored as `\n`.
    Multi,
}

/// What kind of change an edit is, which decides whether it joins the previous undo step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EditKind {
    /// One typed grapheme. Consecutive typing is one undo step, broken at word starts.
    Typing,
    /// One grapheme removed with Backspace. Consecutive backspaces are one step.
    DeleteBackward,
    /// One grapheme removed with Delete. Consecutive deletes are one step.
    DeleteForward,
    /// Input method composition: everything from the first marked text to the commit is
    /// one step.
    Composition,
    /// Anything else (paste, cut, word deletion, multi-character input): always its own step.
    Other,
}

/// A restorable state for undo and redo.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Snapshot {
    text: String,
    selection: Range<usize>,
    reversed: bool,
}

/// Text plus a selection, with grapheme-aware editing and undo.
///
/// Invariants: `selection` is ordered (`start <= end`) and both ends lie on `char` boundaries
/// of `text`; `reversed` says the caret is at `selection.start`; `marked`, when set, is the
/// range of uncommitted input-method text and lies inside `text`.
#[derive(Clone, Debug)]
pub(crate) struct EditBuffer {
    text: String,
    /// Incremented whenever the bytes of `text` change, so callers can detect text edits
    /// and cache hits without cloning or comparing the whole buffer.
    version: u64,
    selection: Range<usize>,
    reversed: bool,
    marked: Option<Range<usize>>,
    line_mode: LineMode,
    max_chars: Option<usize>,
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    /// The kind of the last edit, while it may still absorb the next one. Any caret movement
    /// or undo clears it, so typing after a click starts a new undo step.
    open_edit: Option<EditKind>,
}

impl EditBuffer {
    /// An empty buffer.
    pub(crate) fn new(line_mode: LineMode) -> Self {
        Self {
            text: String::new(),
            version: 0,
            selection: 0..0,
            reversed: false,
            marked: None,
            line_mode,
            max_chars: None,
            undo: Vec::new(),
            redo: Vec::new(),
            open_edit: None,
        }
    }

    /// The text.
    pub(crate) fn text(&self) -> &str {
        &self.text
    }

    /// Monotonic counter incremented whenever [`Self::text`] changes its bytes.
    pub(crate) fn version(&self) -> u64 {
        self.version
    }

    /// The selected range (empty when there is only a caret).
    pub(crate) fn selection(&self) -> Range<usize> {
        self.selection.clone()
    }

    /// Whether the caret sits at the start of the selection.
    pub(crate) fn is_reversed(&self) -> bool {
        self.reversed
    }

    /// The caret: the moving end of the selection.
    pub(crate) fn cursor(&self) -> usize {
        if self.reversed {
            self.selection.start
        } else {
            self.selection.end
        }
    }

    /// The uncommitted input-method text, if a composition is in progress.
    pub(crate) fn marked(&self) -> Option<Range<usize>> {
        self.marked.clone()
    }

    /// The selected text.
    pub(crate) fn selected_text(&self) -> &str {
        self.text.get(self.selection.clone()).unwrap_or_default()
    }

    /// Limits the text to `max` characters (Unicode scalar values); `None` lifts the limit.
    /// Existing text is kept even if it is longer; only new input is cut to fit.
    pub(crate) fn set_max_chars(&mut self, max: Option<usize>) {
        self.max_chars = max;
    }

    /// Replaces the whole text, puts the caret at the end and forgets the undo history: a
    /// programmatic reset is not an edit the user can undo into.
    pub(crate) fn set_text(&mut self, text: &str) {
        let normalized = self.normalize(text);
        if normalized != self.text {
            self.version = self.version.wrapping_add(1);
        }
        self.text = normalized;
        let end = self.text.len();
        self.selection = end..end;
        self.reversed = false;
        self.marked = None;
        self.undo.clear();
        self.redo.clear();
        self.open_edit = None;
    }

    // Movement and selection.

    /// Collapses the selection to a caret at `offset` (clamped to a `char` boundary).
    pub(crate) fn move_to(&mut self, offset: usize) {
        let offset = self.clamp(offset);
        self.selection = offset..offset;
        self.reversed = false;
        self.open_edit = None;
    }

    /// Extends the selection from its anchor to `offset`.
    pub(crate) fn select_to(&mut self, offset: usize) {
        let offset = self.clamp(offset);
        if self.reversed {
            self.selection.start = offset;
        } else {
            self.selection.end = offset;
        }
        if self.selection.end < self.selection.start {
            self.reversed = !self.reversed;
            self.selection = self.selection.end..self.selection.start;
        }
        self.open_edit = None;
    }

    /// Selects `range` with the caret at its end.
    pub(crate) fn select_range(&mut self, range: Range<usize>) {
        let start = self.clamp(range.start);
        let end = self.clamp(range.end);
        self.selection = start.min(end)..start.max(end);
        self.reversed = false;
        self.open_edit = None;
    }

    /// Selects everything.
    pub(crate) fn select_all(&mut self) {
        self.select_range(0..self.text.len());
    }

    /// Left arrow: collapses a selection to its start, otherwise moves one grapheme back.
    pub(crate) fn move_left(&mut self) {
        if self.selection.is_empty() {
            self.move_to(self.previous_grapheme(self.cursor()));
        } else {
            self.move_to(self.selection.start);
        }
    }

    /// Right arrow: collapses a selection to its end, otherwise moves one grapheme forward.
    pub(crate) fn move_right(&mut self) {
        if self.selection.is_empty() {
            self.move_to(self.next_grapheme(self.cursor()));
        } else {
            self.move_to(self.selection.end);
        }
    }

    /// The selection that a double click at `offset` makes: the word under it, or the run of
    /// spaces or the single symbol there.
    pub(crate) fn word_range_at(&self, offset: usize) -> Range<usize> {
        let offset = self.clamp(offset);
        self.text
            .split_word_bound_indices()
            .map(|(start, word)| start..start + word.len())
            .find(|range| range.contains(&offset))
            .or_else(|| {
                // At the very end, select the last segment.
                self.text
                    .split_word_bound_indices()
                    .next_back()
                    .map(|(start, word)| start..start + word.len())
            })
            .unwrap_or(offset..offset)
    }

    /// The start of the logical line (between line breaks) that contains `offset`.
    pub(crate) fn line_start(&self, offset: usize) -> usize {
        let offset = self.clamp(offset);
        self.text
            .get(..offset)
            .and_then(|before| before.rfind('\n'))
            .map_or(0, |newline| newline + 1)
    }

    /// The end of the logical line that contains `offset` (before its line break).
    pub(crate) fn line_end(&self, offset: usize) -> usize {
        let offset = self.clamp(offset);
        self.text
            .get(offset..)
            .and_then(|after| after.find('\n'))
            .map_or(self.text.len(), |newline| offset + newline)
    }

    /// The grapheme boundary before `offset`, or 0.
    pub(crate) fn previous_grapheme(&self, offset: usize) -> usize {
        self.text
            .grapheme_indices(true)
            .rev()
            .find_map(|(index, _)| (index < offset).then_some(index))
            .unwrap_or(0)
    }

    /// The grapheme boundary after `offset`, or the end of the text.
    pub(crate) fn next_grapheme(&self, offset: usize) -> usize {
        self.text
            .grapheme_indices(true)
            .find_map(|(index, _)| (index > offset).then_some(index))
            .unwrap_or(self.text.len())
    }

    /// Ctrl+Left: the start of the word before `offset`, skipping spaces and punctuation, or 0.
    pub(crate) fn previous_word(&self, offset: usize) -> usize {
        self.text
            .split_word_bound_indices()
            .rev()
            .find(|&(start, word)| start < offset && is_word(word))
            .map_or(0, |(start, _)| start)
    }

    /// Ctrl+Right: the end of the word after `offset`, skipping spaces and punctuation, or the
    /// end of the text.
    pub(crate) fn next_word(&self, offset: usize) -> usize {
        self.text
            .split_word_bound_indices()
            .find(|&(start, word)| start + word.len() > offset && is_word(word))
            .map_or(self.text.len(), |(start, word)| start + word.len())
    }

    // Editing.

    /// Typed or committed text from the keyboard or the input method, replacing `range` (in
    /// UTF-8 offsets), or else the marked text, or else the selection.
    pub(crate) fn replace(&mut self, range: Option<Range<usize>>, text: &str) {
        let range = range
            .or_else(|| self.marked.clone())
            .unwrap_or_else(|| self.selection.clone());
        let kind = if self.marked.is_some() {
            EditKind::Composition
        } else if text.graphemes(true).count() == 1 {
            EditKind::Typing
        } else {
            EditKind::Other
        };
        self.edit(range, text, kind);
    }

    /// An edit made by a command instead of typed (a Markdown aid, an inserted reply):
    /// replaces `range` with `text` and then selects `selection`, both in UTF-8 offsets, the
    /// second one of the new text. It is always one undo step of its own, and undoing it
    /// brings back the text and the selection from before.
    pub(crate) fn replace_range(
        &mut self,
        range: Range<usize>,
        text: &str,
        selection: Range<usize>,
    ) {
        self.edit(range, text, EditKind::Other);
        self.select_range(selection);
    }

    /// Input-method composition: replaces `range` (or the marked text, or the selection) with
    /// `text`, marks it as uncommitted and selects `selected` relative to it (UTF-8 offsets
    /// inside `text`; the caret goes after it when `None`).
    pub(crate) fn replace_and_mark(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
    ) {
        let range = range
            .or_else(|| self.marked.clone())
            .unwrap_or_else(|| self.selection.clone());
        let range = self.clamp_range(range);
        let inserted = self.fit(&range, &self.normalize(text));
        self.record(EditKind::Composition, &inserted);
        if self.text.get(range.clone()) != Some(inserted.as_str()) {
            self.version = self.version.wrapping_add(1);
        }
        self.text.replace_range(range.clone(), &inserted);
        let start = range.start;
        let end = start + inserted.len();
        self.marked = (!inserted.is_empty()).then_some(start..end);
        self.selection = match selected {
            Some(selected) => {
                let clamp = |offset: usize| {
                    let mut offset = start + offset.min(inserted.len());
                    while !self.text.is_char_boundary(offset) {
                        offset -= 1;
                    }
                    offset
                };
                clamp(selected.start)..clamp(selected.end.max(selected.start))
            }
            None => end..end,
        };
        self.reversed = false;
        self.open_edit = Some(EditKind::Composition);
    }

    /// Commits the marked text as it is.
    pub(crate) fn unmark(&mut self) {
        self.marked = None;
        self.open_edit = None;
    }

    /// Pasted text replaces the selection; always its own undo step.
    pub(crate) fn paste(&mut self, text: &str) {
        self.edit(self.selection.clone(), text, EditKind::Other);
    }

    /// Removes the selection and returns it, if there is one.
    pub(crate) fn cut(&mut self) -> Option<String> {
        if self.selection.is_empty() {
            return None;
        }
        let text = self.selected_text().to_owned();
        self.edit(self.selection.clone(), "", EditKind::Other);
        Some(text)
    }

    /// Backspace: removes the selection or the grapheme before the caret. Returns whether
    /// anything changed.
    pub(crate) fn backspace(&mut self) -> bool {
        if !self.selection.is_empty() {
            return self.edit(self.selection.clone(), "", EditKind::Other);
        }
        let cursor = self.cursor();
        let start = self.previous_grapheme(cursor);
        self.edit(start..cursor, "", EditKind::DeleteBackward)
    }

    /// Delete: removes the selection or the grapheme after the caret.
    pub(crate) fn delete(&mut self) -> bool {
        if !self.selection.is_empty() {
            return self.edit(self.selection.clone(), "", EditKind::Other);
        }
        let cursor = self.cursor();
        let end = self.next_grapheme(cursor);
        self.edit(cursor..end, "", EditKind::DeleteForward)
    }

    /// Ctrl+Backspace: removes the selection or back to the start of the previous word.
    pub(crate) fn delete_word_left(&mut self) -> bool {
        if !self.selection.is_empty() {
            return self.edit(self.selection.clone(), "", EditKind::Other);
        }
        let cursor = self.cursor();
        let start = self.previous_word(cursor);
        self.edit(start..cursor, "", EditKind::Other)
    }

    /// Ctrl+Delete: removes the selection or up to the end of the next word.
    pub(crate) fn delete_word_right(&mut self) -> bool {
        if !self.selection.is_empty() {
            return self.edit(self.selection.clone(), "", EditKind::Other);
        }
        let cursor = self.cursor();
        let end = self.next_word(cursor);
        self.edit(cursor..end, "", EditKind::Other)
    }

    /// Restores the state before the last undo step. Returns whether there was one.
    pub(crate) fn undo(&mut self) -> bool {
        let Some(snapshot) = self.undo.pop() else {
            return false;
        };
        self.redo.push(self.snapshot());
        self.restore(snapshot);
        true
    }

    /// Re-applies the last undone step. Returns whether there was one.
    pub(crate) fn redo(&mut self) -> bool {
        let Some(snapshot) = self.redo.pop() else {
            return false;
        };
        self.undo.push(self.snapshot());
        self.restore(snapshot);
        true
    }

    // UTF-16 conversions for the platform input handler.

    /// The UTF-8 offset of the UTF-16 offset `offset` (clamped to the end).
    pub(crate) fn offset_from_utf16(&self, offset: usize) -> usize {
        let mut utf8 = 0;
        let mut utf16 = 0;
        for c in self.text.chars() {
            if utf16 >= offset {
                break;
            }
            utf16 += c.len_utf16();
            utf8 += c.len_utf8();
        }
        utf8
    }

    /// The UTF-16 offset of the UTF-8 offset `offset`.
    pub(crate) fn offset_to_utf16(&self, offset: usize) -> usize {
        let mut utf8 = 0;
        let mut utf16 = 0;
        for c in self.text.chars() {
            if utf8 >= offset {
                break;
            }
            utf8 += c.len_utf8();
            utf16 += c.len_utf16();
        }
        utf16
    }

    /// [`Self::offset_from_utf16`] for a range.
    pub(crate) fn range_from_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.offset_from_utf16(range.start)..self.offset_from_utf16(range.end)
    }

    /// [`Self::offset_to_utf16`] for a range.
    pub(crate) fn range_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.offset_to_utf16(range.start)..self.offset_to_utf16(range.end)
    }

    /// The length of the text in UTF-16 code units.
    pub(crate) fn len_utf16(&self) -> usize {
        self.text.encode_utf16().count()
    }

    // Internals.

    /// Replaces `range` with `text` as one edit of `kind`. Returns whether anything changed.
    fn edit(&mut self, range: Range<usize>, text: &str, kind: EditKind) -> bool {
        let range = self.clamp_range(range);
        let inserted = self.fit(&range, &self.normalize(text));
        if range.is_empty() && inserted.is_empty() {
            // Nothing to do, but a pending composition still ends here.
            self.marked = None;
            return false;
        }
        self.record(kind, &inserted);
        if self.text.get(range.clone()) != Some(inserted.as_str()) {
            self.version = self.version.wrapping_add(1);
        }
        self.text.replace_range(range.clone(), &inserted);
        let caret = range.start + inserted.len();
        self.selection = caret..caret;
        self.reversed = false;
        self.marked = None;
        self.open_edit = Some(kind);
        true
    }

    /// Pushes an undo step unless this edit continues the open one.
    fn record(&mut self, kind: EditKind, inserted: &str) {
        let continues = match (self.open_edit, kind) {
            (Some(EditKind::Composition), _) if self.marked.is_some() => true,
            (Some(EditKind::Typing), EditKind::Typing) => {
                // A word starts after whitespace: typing "a b" undoes as "a " then "b".
                let starts_word = !inserted.starts_with(char::is_whitespace)
                    && self
                        .text
                        .get(..self.cursor())
                        .is_some_and(|before| before.ends_with(char::is_whitespace));
                !starts_word
            }
            (Some(EditKind::DeleteBackward), EditKind::DeleteBackward)
            | (Some(EditKind::DeleteForward), EditKind::DeleteForward) => true,
            _ => false,
        };
        if continues {
            return;
        }
        self.undo.push(self.snapshot());
        if self.undo.len() > UNDO_LIMIT {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            text: self.text.clone(),
            selection: self.selection.clone(),
            reversed: self.reversed,
        }
    }

    fn restore(&mut self, snapshot: Snapshot) {
        if self.text != snapshot.text {
            self.version = self.version.wrapping_add(1);
        }
        self.text = snapshot.text;
        self.selection = snapshot.selection;
        self.reversed = snapshot.reversed;
        self.marked = None;
        self.open_edit = None;
    }

    /// Applies the line mode to incoming text.
    fn normalize(&self, text: &str) -> String {
        let unified = text.replace("\r\n", "\n").replace('\r', "\n");
        match self.line_mode {
            LineMode::Single => unified.replace('\n', " "),
            LineMode::Multi => unified,
        }
    }

    /// Cuts `text` to the graphemes that fit the length limit when it replaces `range`.
    fn fit(&self, range: &Range<usize>, text: &str) -> String {
        let Some(max) = self.max_chars else {
            return text.to_owned();
        };
        let removed = self.text.get(range.clone()).unwrap_or_default();
        let kept = self.text.chars().count() - removed.chars().count();
        let mut room = max.saturating_sub(kept);
        let mut fitted = String::new();
        for grapheme in text.graphemes(true) {
            let len = grapheme.chars().count();
            if len > room {
                break;
            }
            room -= len;
            fitted.push_str(grapheme);
        }
        fitted
    }

    /// Clamps `offset` into the text and down to a `char` boundary.
    fn clamp(&self, offset: usize) -> usize {
        let mut offset = offset.min(self.text.len());
        while !self.text.is_char_boundary(offset) {
            offset -= 1;
        }
        offset
    }

    /// Clamps and orders `range` onto valid `char` boundaries so inverted ranges never panic.
    fn clamp_range(&self, range: Range<usize>) -> Range<usize> {
        let start = self.clamp(range.start);
        let end = self.clamp(range.end);
        start.min(end)..start.max(end)
    }
}

/// Whether a word-boundary segment is a word (letters or digits), not spaces or punctuation.
fn is_word(segment: &str) -> bool {
    segment.chars().any(char::is_alphanumeric)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn buffer(text: &str) -> EditBuffer {
        let mut buffer = EditBuffer::new(LineMode::Single);
        buffer.set_text(text);
        buffer
    }

    /// Types `text` one grapheme at a time, the way the platform delivers keystrokes.
    fn type_text(buffer: &mut EditBuffer, text: &str) {
        for grapheme in text.graphemes(true) {
            buffer.replace(None, grapheme);
        }
    }

    #[test]
    fn a_command_edit_is_one_undo_step_and_selects_what_it_was_told_to() {
        let mut b = buffer("");
        type_text(&mut b, "see docs");
        b.select_range(4..8);
        b.replace_range(4..8, "[docs](url)", 11..14);
        assert_eq!(b.text(), "see [docs](url)");
        assert_eq!(b.selection(), 11..14);

        // Typing over the selection is a step of its own, not a continuation of the command.
        type_text(&mut b, "x");
        assert!(b.undo());
        assert_eq!((b.text(), b.selection()), ("see [docs](url)", 11..14));
        assert!(b.undo());
        assert_eq!((b.text(), b.selection()), ("see docs", 4..8));

        // A selection past the end or inside a character is clamped, never a panic.
        b.replace_range(0..3, "é", 1..99);
        assert_eq!((b.text(), b.selection()), ("é docs", 0..7));
    }

    #[test]
    fn typing_replaces_the_selection_and_moves_the_caret() {
        let mut b = buffer("hello world");
        b.select_range(0..5);
        type_text(&mut b, "bye");
        assert_eq!(b.text(), "bye world");
        assert_eq!(b.selection(), 3..3);
    }

    #[test]
    fn movement_steps_over_whole_graphemes() {
        // "e" + combining acute, then a flag (two regional indicators).
        let mut b = buffer("ae\u{301}🇯🇵z");
        b.move_to(1);
        b.move_right();
        assert_eq!(b.cursor(), 4, "the combining mark moves with its base");
        b.move_right();
        assert_eq!(b.cursor(), 12, "a flag is one step");
        assert!(b.backspace());
        assert_eq!(b.text(), "ae\u{301}z");
        b.move_left();
        assert_eq!(b.cursor(), 1);
    }

    #[test]
    fn arrows_collapse_a_selection_to_its_edge() {
        let mut b = buffer("abcdef");
        b.select_range(2..4);
        b.move_left();
        assert_eq!(b.selection(), 2..2);
        b.select_range(2..4);
        b.move_right();
        assert_eq!(b.selection(), 4..4);
    }

    #[test]
    fn shift_selection_flips_across_the_anchor() {
        let mut b = buffer("abcdef");
        b.move_to(3);
        b.select_to(5);
        assert_eq!((b.selection(), b.is_reversed()), (3..5, false));
        b.select_to(1);
        assert_eq!((b.selection(), b.is_reversed()), (1..3, true));
        assert_eq!(b.cursor(), 1);
    }

    #[test]
    fn word_jumps_skip_spaces_and_punctuation() {
        let b = buffer("let x = fetch_now(remote);");
        assert_eq!(b.next_word(0), 3);
        assert_eq!(b.next_word(3), 5);
        assert_eq!(b.next_word(5), 17, "underscores join a word");
        assert_eq!(b.next_word(17), 24);
        assert_eq!(b.next_word(24), 26, "no word left: the end");
        assert_eq!(b.previous_word(26), 18);
        assert_eq!(b.previous_word(18), 8);
        assert_eq!(b.previous_word(4), 0);
        assert_eq!(b.word_range_at(10), 8..17);
    }

    #[test]
    fn word_deletion() {
        let mut b = buffer("git push origin main");
        assert!(b.delete_word_left());
        assert_eq!(b.text(), "git push origin ");
        b.move_to(0);
        assert!(b.delete_word_right());
        assert_eq!(b.text(), " push origin ");
    }

    #[test]
    fn backspace_and_delete_at_the_edges_do_nothing() {
        let mut b = buffer("ab");
        b.move_to(0);
        assert!(!b.backspace());
        b.move_to(2);
        assert!(!b.delete());
        assert_eq!(b.text(), "ab");
    }

    #[test]
    fn single_line_mode_turns_line_breaks_into_spaces() {
        let mut b = buffer("");
        b.paste("one\r\ntwo\nthree\rfour");
        assert_eq!(b.text(), "one two three four");

        let mut multi = EditBuffer::new(LineMode::Multi);
        multi.paste("one\r\ntwo\rthree");
        assert_eq!(multi.text(), "one\ntwo\nthree");
    }

    #[test]
    fn the_length_limit_cuts_input_at_a_grapheme() {
        let mut b = buffer("abc");
        b.set_max_chars(Some(5));
        b.paste("de\u{301}fg");
        // "e" + U+0301 is two chars: it would make six, so it is dropped whole.
        assert_eq!(b.text(), "abcd");
        type_text(&mut b, "xyz");
        assert_eq!(b.text(), "abcdx");
        // Replacing a selection frees its room.
        b.select_range(0..3);
        b.paste("1234");
        assert_eq!(b.text(), "123dx");
    }

    #[test]
    fn typing_undoes_word_by_word() {
        let mut b = buffer("");
        type_text(&mut b, "fix the bug");
        assert!(b.undo());
        assert_eq!(b.text(), "fix the ");
        assert!(b.undo());
        assert_eq!(b.text(), "fix ");
        assert!(b.undo());
        assert_eq!(b.text(), "");
        assert!(!b.undo());
        assert!(b.redo());
        assert_eq!(b.text(), "fix ");
        assert!(b.redo());
        assert!(b.redo());
        assert_eq!(b.text(), "fix the bug");
        assert_eq!(b.cursor(), 11);
        assert!(!b.redo());
    }

    #[test]
    fn moving_the_caret_starts_a_new_undo_step() {
        let mut b = buffer("");
        type_text(&mut b, "ab");
        b.move_to(0);
        type_text(&mut b, "x");
        assert_eq!(b.text(), "xab");
        assert!(b.undo());
        assert_eq!(b.text(), "ab");
        assert!(b.undo());
        assert_eq!(b.text(), "");
    }

    #[test]
    fn repeated_backspace_is_one_undo_step_and_restores_the_caret() {
        let mut b = buffer("commit message");
        for _ in 0..7 {
            b.backspace();
        }
        assert_eq!(b.text(), "commit ");
        assert!(b.undo());
        assert_eq!((b.text(), b.selection()), ("commit message", 14..14));
    }

    #[test]
    fn paste_cut_and_selection_replacement_restore_the_selection() {
        let mut b = buffer("one two");
        b.select_range(4..7);
        assert_eq!(b.cut().as_deref(), Some("two"));
        assert_eq!(b.text(), "one ");
        assert!(b.undo());
        assert_eq!((b.text(), b.selection()), ("one two", 4..7));
        assert_eq!(b.cut(), Some("two".to_owned()));
        assert_eq!(b.cut(), None, "nothing selected");
    }

    #[test]
    fn a_new_edit_clears_redo() {
        let mut b = buffer("");
        type_text(&mut b, "a");
        b.undo();
        type_text(&mut b, "b");
        assert!(!b.redo());
        assert_eq!(b.text(), "b");
    }

    #[test]
    fn composition_is_marked_then_committed_as_one_undo_step() {
        let mut b = buffer("A");
        // Pinyin: "n", "ni", then the candidate "你" is committed.
        b.replace_and_mark(None, "n", None);
        assert_eq!((b.text(), b.marked()), ("An", Some(1..2)));
        b.replace_and_mark(None, "ni", Some(2..2));
        assert_eq!(
            (b.text(), b.marked(), b.selection()),
            ("Ani", Some(1..3), 3..3)
        );
        b.replace(None, "你");
        assert_eq!((b.text(), b.marked(), b.selection()), ("A你", None, 4..4));
        assert!(b.undo());
        assert_eq!(b.text(), "A");
    }

    #[test]
    fn marked_selection_is_relative_to_the_inserted_text() {
        let mut b = buffer("A🙂Z");
        b.replace_and_mark(Some(1..5), "é🙂", Some(2..6));
        assert_eq!(b.text(), "Aé🙂Z");
        assert_eq!(b.marked(), Some(1..7));
        assert_eq!(b.selection(), 3..7);
        // An empty composition removes the marked text and the mark.
        b.replace_and_mark(None, "", None);
        assert_eq!((b.text(), b.marked()), ("AZ", None));
    }

    #[test]
    fn utf16_offsets_round_trip() {
        let b = buffer("e🙂漢");
        assert_eq!(b.len_utf16(), 4);
        assert_eq!(b.range_from_utf16(&(1..3)), 1..5);
        assert_eq!(b.range_to_utf16(&(1..5)), 1..3);
        assert_eq!(b.offset_from_utf16(99), b.text().len());
    }

    #[test]
    fn offsets_are_clamped_to_char_boundaries() {
        let mut b = buffer("é");
        b.move_to(1);
        assert_eq!(b.cursor(), 0);
        b.move_to(99);
        assert_eq!(b.cursor(), 2);
    }

    #[test]
    fn logical_lines() {
        let mut b = EditBuffer::new(LineMode::Multi);
        b.set_text("one\ntwo\n");
        assert_eq!((b.line_start(5), b.line_end(5)), (4, 7));
        assert_eq!((b.line_start(8), b.line_end(8)), (8, 8));
        assert_eq!((b.line_start(0), b.line_end(0)), (0, 3));
    }

    #[test]
    #[expect(
        clippy::reversed_empty_ranges,
        reason = "explicitly tests that inverted byte ranges normalize without panicking"
    )]
    fn inverted_ranges_do_not_panic_and_clamp_cleanly() {
        let mut b = buffer("hé🙂world");
        b.replace(Some(9..2), "X");
        assert!(b.text().is_char_boundary(b.cursor()));
        b.replace_range(8..1, "Y", 6..2);
        assert!(b.text().is_char_boundary(b.selection().start));
        assert!(b.text().is_char_boundary(b.selection().end));
        b.replace_and_mark(Some(10..0), "é🇯🇵", Some(7..1));
        assert!(b.text().is_char_boundary(b.selection().start));
        assert!(b.text().is_char_boundary(b.selection().end));
    }

    mod proptests {
        use proptest::prelude::*;

        use super::*;

        #[derive(Clone, Debug)]
        enum Op {
            TypeText(String),
            Paste(String),
            Replace {
                range: Option<(usize, usize)>,
                text: String,
            },
            ReplaceRange {
                start: usize,
                end: usize,
                text: String,
                sel_start: usize,
                sel_end: usize,
            },
            ReplaceAndMark {
                range: Option<(usize, usize)>,
                text: String,
                selected: Option<(usize, usize)>,
            },
            Unmark,
            MoveTo(usize),
            SelectTo(usize),
            SelectRange(usize, usize),
            MoveLeft,
            MoveRight,
            WordLeft,
            WordRight,
            Backspace,
            Delete,
            DeleteWordLeft,
            DeleteWordRight,
            Cut,
            Undo,
            Redo,
        }

        fn sample_text() -> impl Strategy<Value = String> {
            const PIECES: &[&str] = &[
                "",
                "a",
                " ",
                "word",
                "é",
                "e\u{301}",
                "日本語",
                "αβγ",
                "🙂",
                "🇯🇵",
                "👨\u{200d}👩\u{200d}👧\u{200d}👦",
                "\n",
                "\r\n",
                "\r",
                "\t",
                "foo_bar",
            ];
            prop::collection::vec(prop::sample::select(PIECES), 0..=5)
                .prop_map(|parts| parts.concat())
        }

        fn op_strategy() -> impl Strategy<Value = Op> {
            prop_oneof![
                3 => sample_text().prop_map(Op::TypeText),
                2 => sample_text().prop_map(Op::Paste),
                2 => (prop::option::of((0usize..48, 0usize..48)), sample_text())
                    .prop_map(|(range, text)| Op::Replace { range, text }),
                1 => (0usize..48, 0usize..48, sample_text(), 0usize..48, 0usize..48).prop_map(
                    |(start, end, text, sel_start, sel_end)| Op::ReplaceRange {
                        start,
                        end,
                        text,
                        sel_start,
                        sel_end,
                    }
                ),
                2 => (
                    prop::option::of((0usize..48, 0usize..48)),
                    sample_text(),
                    prop::option::of((0usize..32, 0usize..32)),
                )
                    .prop_map(|(range, text, selected)| Op::ReplaceAndMark {
                        range,
                        text,
                        selected,
                    }),
                1 => Just(Op::Unmark),
                2 => (0usize..64).prop_map(Op::MoveTo),
                2 => (0usize..64).prop_map(Op::SelectTo),
                1 => (0usize..64, 0usize..64).prop_map(|(a, b)| Op::SelectRange(a, b)),
                2 => Just(Op::MoveLeft),
                2 => Just(Op::MoveRight),
                1 => Just(Op::WordLeft),
                1 => Just(Op::WordRight),
                2 => Just(Op::Backspace),
                2 => Just(Op::Delete),
                1 => Just(Op::DeleteWordLeft),
                1 => Just(Op::DeleteWordRight),
                1 => Just(Op::Cut),
                2 => Just(Op::Undo),
                2 => Just(Op::Redo),
            ]
        }

        fn apply_op(buf: &mut EditBuffer, op: &Op) {
            match op {
                Op::TypeText(s) => {
                    for g in s.graphemes(true) {
                        buf.replace(None, g);
                    }
                }
                Op::Paste(s) => buf.paste(s),
                Op::Replace { range, text } => {
                    buf.replace(range.map(|(a, b)| a..b), text);
                }
                Op::ReplaceRange {
                    start,
                    end,
                    text,
                    sel_start,
                    sel_end,
                } => buf.replace_range(*start..*end, text, *sel_start..*sel_end),
                Op::ReplaceAndMark {
                    range,
                    text,
                    selected,
                } => buf.replace_and_mark(
                    range.map(|(a, b)| a..b),
                    text,
                    selected.map(|(a, b)| a..b),
                ),
                Op::Unmark => buf.unmark(),
                Op::MoveTo(o) => buf.move_to(*o),
                Op::SelectTo(o) => buf.select_to(*o),
                Op::SelectRange(a, b) => buf.select_range(*a..*b),
                Op::MoveLeft => buf.move_left(),
                Op::MoveRight => buf.move_right(),
                Op::WordLeft => {
                    let c = buf.previous_word(buf.cursor());
                    buf.move_to(c);
                }
                Op::WordRight => {
                    let c = buf.next_word(buf.cursor());
                    buf.move_to(c);
                }
                Op::Backspace => {
                    buf.backspace();
                }
                Op::Delete => {
                    buf.delete();
                }
                Op::DeleteWordLeft => {
                    buf.delete_word_left();
                }
                Op::DeleteWordRight => {
                    buf.delete_word_right();
                }
                Op::Cut => {
                    let _ = buf.cut();
                }
                Op::Undo => {
                    buf.undo();
                }
                Op::Redo => {
                    buf.redo();
                }
            }
        }

        fn assert_invariants(buf: &EditBuffer, mode: LineMode, max_chars: Option<usize>) {
            let text = buf.text();
            let sel = buf.selection();
            let cursor = buf.cursor();
            assert!(sel.start <= sel.end && sel.end <= text.len());
            assert!(text.is_char_boundary(sel.start));
            assert!(text.is_char_boundary(sel.end));
            assert!(text.is_char_boundary(cursor));
            assert!(cursor == sel.start || cursor == sel.end);
            if let Some(marked) = buf.marked() {
                assert!(marked.start <= marked.end && marked.end <= text.len());
                assert!(text.is_char_boundary(marked.start));
                assert!(text.is_char_boundary(marked.end));
            }
            match mode {
                LineMode::Single => {
                    assert!(!text.contains('\n') && !text.contains('\r'));
                }
                LineMode::Multi => {
                    assert!(!text.contains('\r'));
                }
            }
            if let Some(max) = max_chars {
                assert!(text.chars().count() <= max);
            }
            // UTF-16 conversions round-trip on every char boundary and clamp safely.
            assert_eq!(
                buf.offset_from_utf16(buf.offset_to_utf16(sel.start)),
                sel.start
            );
            assert_eq!(buf.offset_from_utf16(buf.offset_to_utf16(sel.end)), sel.end);
            for u16_probe in 0..=(buf.len_utf16() + 2) {
                let u8_pos = buf.offset_from_utf16(u16_probe);
                assert!(u8_pos <= text.len() && text.is_char_boundary(u8_pos));
            }
        }

        proptest! {
            #![proptest_config(ProptestConfig {
                cases: 128,
                failure_persistence: None,
                ..ProptestConfig::default()
            })]

            #[test]
            fn edit_buffer_cursor_selection_and_marked_stay_on_char_boundaries(
                multi in any::<bool>(),
                max_chars in prop::option::of(1usize..=24),
                initial in sample_text(),
                ops in prop::collection::vec(op_strategy(), 1..=35),
            ) {
                let mode = if multi { LineMode::Multi } else { LineMode::Single };
                let mut buf = EditBuffer::new(mode);
                if let Some(max) = max_chars {
                    let trimmed: String = initial.chars().take(max).collect();
                    buf.set_text(&trimmed);
                    buf.set_max_chars(Some(max));
                } else {
                    buf.set_text(&initial);
                }
                assert_invariants(&buf, mode, max_chars);

                // Typing is one edit per grapheme, and several edits can end at the text they
                // started from, so each one is checked on its own.
                let edits = ops.iter().flat_map(|op| match op {
                    Op::TypeText(typed) => typed
                        .graphemes(true)
                        .map(|grapheme| Op::TypeText(grapheme.to_owned()))
                        .collect(),
                    op => vec![op.clone()],
                });
                for op in edits {
                    let before_text = buf.text().to_owned();
                    let before_version = buf.version();
                    apply_op(&mut buf, &op);
                    assert_invariants(&buf, mode, max_chars);
                    // Version counter changes iff text bytes changed.
                    assert_eq!(
                        buf.text() != before_text,
                        buf.version() != before_version,
                        "version must track exact text changes on {op:?}"
                    );
                }
            }

            #[test]
            fn edit_buffer_undo_redo_round_trips_exact_state(
                multi in any::<bool>(),
                initial in sample_text(),
                ops in prop::collection::vec(
                    prop_oneof![
                        2 => sample_text().prop_map(Op::Paste),
                        2 => sample_text().prop_map(Op::TypeText),
                        1 => Just(Op::Backspace),
                        1 => Just(Op::Delete),
                        1 => Just(Op::DeleteWordLeft),
                        1 => Just(Op::DeleteWordRight),
                        1 => (0usize..32).prop_map(Op::MoveTo),
                        1 => (0usize..32).prop_map(Op::SelectTo),
                        1 => Just(Op::Cut),
                    ],
                    1..=25
                ),
            ) {
                let mode = if multi { LineMode::Multi } else { LineMode::Single };
                let mut buf = EditBuffer::new(mode);
                buf.set_text(&initial);
                let start_text = buf.text().to_owned();

                for op in &ops {
                    apply_op(&mut buf, op);
                }
                let final_state = (buf.text().to_owned(), buf.selection(), buf.is_reversed());

                // Step-by-step undo, verifying each single undo/redo round-trips cleanly.
                let mut undo_steps = 0usize;
                loop {
                    let before_undo = (buf.text().to_owned(), buf.selection(), buf.is_reversed());
                    if !buf.undo() {
                        break;
                    }
                    undo_steps += 1;
                    let after_undo = (buf.text().to_owned(), buf.selection(), buf.is_reversed());
                    prop_assert!(buf.redo());
                    prop_assert_eq!(
                        (buf.text().to_owned(), buf.selection(), buf.is_reversed()),
                        before_undo
                    );
                    prop_assert!(buf.undo());
                    prop_assert_eq!(
                        (buf.text().to_owned(), buf.selection(), buf.is_reversed()),
                        after_undo
                    );
                }
                prop_assert_eq!(buf.text(), start_text.as_str());

                // Full redo restores the exact final state.
                let mut redo_steps = 0usize;
                while buf.redo() {
                    redo_steps += 1;
                }
                prop_assert_eq!(redo_steps, undo_steps);
                prop_assert_eq!(
                    (buf.text().to_owned(), buf.selection(), buf.is_reversed()),
                    final_state
                );

                // A new edit after an undo clears the redo stack.
                if buf.undo() {
                    buf.paste("!");
                    prop_assert!(!buf.redo());
                }
            }
        }
    }
}
