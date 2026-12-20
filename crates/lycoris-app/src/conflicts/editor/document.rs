//! The conflict editor's model: the choice made for each block, its in-editor undo history,
//! and the lines each pane draws.
//!
//! Nothing here draws or touches the repository. [`Document`] holds the parsed file and the
//! choices; [`side_pane`] and [`result_pane`] turn them into [`Pane`]s, plain line lists
//! that say what each line is ([`LineKind`]) and where its syntax colours come from
//! ([`PaneLine::origin`]). The result pane's lines are for drawing only: what is saved is
//! [`Document::result`], the bytes `lycoris_git::ConflictText::render` writes.
//!
//! Building a pane walks the file once; the editor builds the result pane off the UI thread
//! after each choice (latest wins).

use std::ops::Range;
use std::sync::Arc;

use bstr::{BString, ByteSlice as _};
use lycoris_git::{BlockChoice, BlockSide, ConflictText};

/// What a line of a pane is, which decides its fill.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LineKind {
    /// Merged cleanly: the same on every side.
    Plain,
    /// A line of git's "ours" side of a block.
    Ours,
    /// A line of the common ancestor.
    Base,
    /// A line of git's "theirs" side.
    Theirs,
    /// A conflict marker line (`<<<<<<<`, `|||||||`, `=======`, `>>>>>>>`): never coloured
    /// as code.
    Marker,
    /// A line written by hand in the editor.
    Custom,
}

/// One drawn line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PaneLine {
    /// The line's bytes in [`Pane::text`], without its line ending.
    pub(crate) range: Range<usize>,
    /// What it is.
    pub(crate) kind: LineKind,
    /// The block it belongs to.
    pub(crate) block: Option<usize>,
    /// The side pane and line whose syntax spans colour it; `None` for markers and
    /// hand-written lines, which stay in the plain text colour.
    pub(crate) origin: Option<(BlockSide, usize)>,
}

/// The lines of one pane and where each block sits among them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Pane {
    /// The lines' bytes, back to back.
    pub(crate) text: BString,
    /// The lines, top to bottom.
    pub(crate) lines: Vec<PaneLine>,
    /// For each block, its lines (empty when the block has no lines here: a base the
    /// block lacks, or a choice that leaves nothing).
    pub(crate) blocks: Vec<Range<usize>>,
}

impl Pane {
    /// The bytes of line `index` (empty past the end).
    pub(crate) fn line_text(&self, index: usize) -> &[u8] {
        self.lines
            .get(index)
            .and_then(|line| self.text.get(line.range.clone()))
            .unwrap_or_default()
    }

    /// The first line of block `block` here, or where it would be when it has no lines.
    pub(crate) fn block_start(&self, block: usize) -> usize {
        self.blocks.get(block).map_or(0, |range| range.start)
    }

    /// Appends the lines of `bytes`, each `kind` in `block`; `origin` gives the side and
    /// line that colours the `i`-th of them.
    fn push(
        &mut self,
        bytes: &[u8],
        kind: LineKind,
        block: Option<usize>,
        origin: impl Fn(usize) -> Option<(BlockSide, usize)>,
    ) {
        for (index, line) in split_lines(bytes).enumerate() {
            let start = self.text.len();
            self.text.extend_from_slice(line);
            self.lines.push(PaneLine {
                range: start..self.text.len(),
                kind,
                block,
                origin: origin(index),
            });
        }
    }
}

/// The lines of `bytes` without their line endings (`\n`, or `\r\n`). A final line ending
/// starts no extra line; empty input has no lines.
fn split_lines(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    bytes.lines_with_terminator().map(|line| {
        let line = line.strip_suffix(b"\n").unwrap_or(line);
        line.strip_suffix(b"\r").unwrap_or(line)
    })
}

/// The bytes of `range` of `source`: every range a `ConflictText` hands out lies inside its
/// source.
fn slice(source: &[u8], range: Range<usize>) -> &[u8] {
    source.get(range).unwrap_or_default()
}

/// The kind of a side's lines.
fn side_kind(side: BlockSide) -> LineKind {
    match side {
        BlockSide::Ours => LineKind::Ours,
        BlockSide::Base => LineKind::Base,
        BlockSide::Theirs => LineKind::Theirs,
    }
}

/// The whole file as `side` has it: the merged lines with each block's `side` lines. Each
/// line is coloured by its own spans (`origin` is the line itself).
pub(crate) fn side_pane(text: &ConflictText, side: BlockSide) -> Pane {
    let source = text.source();
    let mut pane = Pane::default();
    let mut at = 0;
    for (index, block) in text.blocks().iter().enumerate() {
        let first = pane.lines.len();
        pane.push(
            slice(source, at..block.range.start),
            LineKind::Plain,
            None,
            |i| Some((side, first + i)),
        );
        let start = pane.lines.len();
        if let Some(range) = block.section(side) {
            pane.push(slice(source, range), side_kind(side), Some(index), |i| {
                Some((side, start + i))
            });
        }
        pane.blocks.push(start..pane.lines.len());
        at = block.range.end;
    }
    let first = pane.lines.len();
    pane.push(
        slice(source, at..source.len()),
        LineKind::Plain,
        None,
        |i| Some((side, first + i)),
    );
    pane
}

/// The panes a result is built from: the side panes of the same [`ConflictText`].
pub(crate) struct Sides<'a> {
    pub(crate) ours: &'a Pane,
    pub(crate) base: &'a Pane,
    pub(crate) theirs: &'a Pane,
}

impl Sides<'_> {
    fn pane(&self, side: BlockSide) -> &Pane {
        match side {
            BlockSide::Ours => self.ours,
            BlockSide::Base => self.base,
            BlockSide::Theirs => self.theirs,
        }
    }
}

/// The file as `choices` resolve it, line by line: merged lines (coloured from the ours
/// pane), each block's chosen lines (coloured from the side they come from), unresolved
/// blocks with their markers, and hand-written lines.
pub(crate) fn result_pane(text: &ConflictText, choices: &[BlockChoice], sides: &Sides<'_>) -> Pane {
    let source = text.source();
    let mut pane = Pane::default();
    let mut at = 0;
    // The ours pane line where the merged text being copied starts.
    let mut ours_line = 0;
    let section = |pane: &mut Pane, side: BlockSide, index: usize| {
        let lines = sides
            .pane(side)
            .blocks
            .get(index)
            .cloned()
            .unwrap_or_default();
        let range = text
            .blocks()
            .get(index)
            .and_then(|block| block.section(side))
            .unwrap_or_default();
        pane.push(slice(source, range), side_kind(side), Some(index), |i| {
            Some((side, lines.start + i))
        });
    };
    for (index, block) in text.blocks().iter().enumerate() {
        let merged = slice(source, at..block.range.start);
        let first = ours_line;
        pane.push(merged, LineKind::Plain, None, |i| {
            Some((BlockSide::Ours, first + i))
        });
        let start = pane.lines.len();
        let marker = |pane: &mut Pane, range: Range<usize>| {
            pane.push(slice(source, range), LineKind::Marker, Some(index), |_| {
                None
            });
        };
        match choices.get(index).unwrap_or(&BlockChoice::Unresolved) {
            BlockChoice::Unresolved => {
                marker(&mut pane, block.range.start..block.ours.start);
                section(&mut pane, BlockSide::Ours, index);
                let separator_start = match &block.base {
                    Some(base) => {
                        marker(&mut pane, block.ours.end..base.start);
                        section(&mut pane, BlockSide::Base, index);
                        base.end
                    }
                    None => block.ours.end,
                };
                marker(&mut pane, separator_start..block.theirs.start);
                section(&mut pane, BlockSide::Theirs, index);
                marker(&mut pane, block.theirs.end..block.range.end);
            }
            BlockChoice::Ours => section(&mut pane, BlockSide::Ours, index),
            BlockChoice::Theirs => section(&mut pane, BlockSide::Theirs, index),
            BlockChoice::OursThenTheirs => {
                section(&mut pane, BlockSide::Ours, index);
                section(&mut pane, BlockSide::Theirs, index);
            }
            BlockChoice::TheirsThenOurs => {
                section(&mut pane, BlockSide::Theirs, index);
                section(&mut pane, BlockSide::Ours, index);
            }
            BlockChoice::Custom(custom) => {
                pane.push(custom, LineKind::Custom, Some(index), |_| None);
            }
        }
        pane.blocks.push(start..pane.lines.len());
        ours_line = sides
            .ours
            .blocks
            .get(index)
            .map_or(ours_line, |lines| lines.end);
        at = block.range.end;
    }
    let first = ours_line;
    pane.push(
        slice(source, at..source.len()),
        LineKind::Plain,
        None,
        |i| Some((BlockSide::Ours, first + i)),
    );
    pane
}

/// One change of a block's choice, for the editor's undo and redo.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Change {
    block: usize,
    before: BlockChoice,
    after: BlockChoice,
}

/// The parsed file, a choice per block and the editor's own undo history (Ctrl+Z inside the
/// editor takes back choices; nothing is written until the editor saves).
#[derive(Clone, Debug)]
pub(crate) struct Document {
    text: Arc<ConflictText>,
    choices: Vec<BlockChoice>,
    undo: Vec<Change>,
    redo: Vec<Change>,
}

impl Document {
    /// Every block unresolved.
    pub(crate) fn new(text: Arc<ConflictText>) -> Self {
        let choices = vec![BlockChoice::Unresolved; text.blocks().len()];
        Document {
            text,
            choices,
            undo: Vec::new(),
            redo: Vec::new(),
        }
    }

    /// The parsed file.
    pub(crate) fn text(&self) -> &Arc<ConflictText> {
        &self.text
    }

    /// The choice per block.
    pub(crate) fn choices(&self) -> &[BlockChoice] {
        &self.choices
    }

    /// The number of blocks.
    pub(crate) fn block_count(&self) -> usize {
        self.choices.len()
    }

    /// The number of blocks still unresolved.
    pub(crate) fn unresolved(&self) -> usize {
        self.choices
            .iter()
            .filter(|choice| !choice.is_resolved())
            .count()
    }

    /// Whether any choice was made since the file was read (something to lose on close).
    pub(crate) fn is_changed(&self) -> bool {
        self.choices.iter().any(BlockChoice::is_resolved)
    }

    /// Sets block `block`'s choice; `false` when it already was that (nothing recorded).
    /// Hand-written text that does not end a line gets the file's line ending unless the
    /// block ends the file, so it never runs into the line after it.
    pub(crate) fn choose(&mut self, block: usize, choice: BlockChoice) -> bool {
        let choice = self.normalized(block, choice);
        let Some(current) = self.choices.get_mut(block) else {
            return false;
        };
        if *current == choice {
            return false;
        }
        let before = std::mem::replace(current, choice.clone());
        self.undo.push(Change {
            block,
            before,
            after: choice,
        });
        self.redo.clear();
        true
    }

    /// Takes back the last choice; the block it changed, if any.
    pub(crate) fn undo(&mut self) -> Option<usize> {
        let change = self.undo.pop()?;
        if let Some(choice) = self.choices.get_mut(change.block) {
            *choice = change.before.clone();
        }
        let block = change.block;
        self.redo.push(change);
        Some(block)
    }

    /// Makes the last undone choice again; the block it changed, if any.
    pub(crate) fn redo(&mut self) -> Option<usize> {
        let change = self.redo.pop()?;
        if let Some(choice) = self.choices.get_mut(change.block) {
            *choice = change.after.clone();
        }
        let block = change.block;
        self.undo.push(change);
        Some(block)
    }

    /// The first unresolved block after `block`, else the first one before it.
    pub(crate) fn next_unresolved(&self, block: usize) -> Option<usize> {
        let unresolved = |index: &usize| {
            self.choices
                .get(*index)
                .is_some_and(|choice| !choice.is_resolved())
        };
        (block + 1..self.choices.len())
            .find(unresolved)
            .or_else(|| (0..block.min(self.choices.len())).find(unresolved))
    }

    /// What block `block` holds now, as text to start a hand edit from: the chosen lines,
    /// or for an unresolved block both sides (ours first) for the user to cut down. Shown as
    /// a text field shows text: line endings as `\n`, the last line's ending left off (only
    /// that one: blank lines at the end stay). [`Self::edited`] turns the field's text back.
    pub(crate) fn edit_text(&self, block: usize) -> String {
        let raw = self.block_text(block);
        let text = raw.to_str_lossy();
        let text = text
            .strip_suffix("\r\n")
            .or_else(|| text.strip_suffix('\n'))
            .unwrap_or(&text);
        text.replace("\r\n", "\n")
    }

    /// Whether block `block` can be edited by hand: its bytes are UTF-8, so the text field
    /// shows them as they are and gives them back unchanged. A block in another encoding
    /// would come back with every byte the field cannot show replaced.
    pub(crate) fn editable_by_hand(&self, block: usize) -> bool {
        self.block_text(block).to_str().is_ok()
    }

    /// The choice a hand edit of block `block` makes from the field's `typed` text (as
    /// [`Self::edit_text`] showed it): the block's own line endings (CR LF when its marker
    /// lines have them) and, unless the text is empty, the last line's ending when the
    /// block's text had one (a block that ends a file without a final newline gets none).
    /// Applying an edit nobody typed in gives the block's bytes back.
    pub(crate) fn edited(&self, block: usize, typed: &str) -> BlockChoice {
        let crlf = self
            .text
            .blocks()
            .get(block)
            .is_some_and(lycoris_git::ConflictBlock::is_crlf);
        let ending = if crlf { "\r\n" } else { "\n" };
        let mut text = typed.replace("\r\n", "\n");
        if crlf {
            text = text.replace('\n', ending);
        }
        if !text.is_empty() && self.block_text(block).ends_with(b"\n") {
            text.push_str(ending);
        }
        BlockChoice::Custom(text.into())
    }

    /// The bytes block `block` holds now: its choice's text, both sides for an unresolved one.
    fn block_text(&self, block: usize) -> BString {
        let choice = match self.choices.get(block) {
            Some(BlockChoice::Unresolved) | None => BlockChoice::OursThenTheirs,
            Some(choice) => choice.clone(),
        };
        self.text.choice_text(block, &choice)
    }

    /// The file as the choices resolve it: the bytes the editor saves.
    pub(crate) fn result(&self) -> BString {
        self.text.render(&self.choices)
    }

    /// `choice` with hand-written text completed to a whole line (see [`Self::choose`]).
    fn normalized(&self, block: usize, choice: BlockChoice) -> BlockChoice {
        let BlockChoice::Custom(mut custom) = choice else {
            return choice;
        };
        let source = self.text.source();
        let found = self.text.blocks().get(block);
        let ends_file = found.is_none_or(|found| found.range.end == source.len());
        if !custom.is_empty() && !custom.ends_with(b"\n") && !ends_file {
            let crlf = found.is_some_and(lycoris_git::ConflictBlock::is_crlf);
            custom.extend_from_slice(if crlf { b"\r\n" } else { b"\n" });
        }
        BlockChoice::Custom(custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = "a\n<<<<<<< HEAD\nmine\n||||||| base\nold\n=======\ntheirs\n>>>>>>> topic\nb\n<<<<<<< HEAD\nm2\n=======\nt2\n>>>>>>> topic\nz\n";

    fn document() -> Document {
        Document::new(Arc::new(ConflictText::parse(FILE, 7)))
    }

    fn texts(pane: &Pane) -> Vec<String> {
        (0..pane.lines.len())
            .map(|index| pane.line_text(index).to_str_lossy().into_owned())
            .collect()
    }

    #[test]
    fn side_panes_hold_each_side_with_its_blocks() {
        let document = document();
        let ours = side_pane(document.text(), BlockSide::Ours);
        assert_eq!(texts(&ours), ["a", "mine", "b", "m2", "z"]);
        assert_eq!(ours.blocks, [1..2, 3..4]);
        let base = side_pane(document.text(), BlockSide::Base);
        assert_eq!(texts(&base), ["a", "old", "b", "z"]);
        assert_eq!(base.blocks, [1..2, 3..3], "the second block has no base");
    }

    #[test]
    fn the_result_shows_markers_until_a_block_is_chosen() {
        let mut document = document();
        let text = Arc::clone(document.text());
        let (ours, base, theirs) = (
            side_pane(&text, BlockSide::Ours),
            side_pane(&text, BlockSide::Base),
            side_pane(&text, BlockSide::Theirs),
        );
        let sides = Sides {
            ours: &ours,
            base: &base,
            theirs: &theirs,
        };
        let result = result_pane(&text, document.choices(), &sides);
        assert_eq!(
            texts(&result)[..9],
            [
                "a",
                "<<<<<<< HEAD",
                "mine",
                "||||||| base",
                "old",
                "=======",
                "theirs",
                ">>>>>>> topic",
                "b"
            ]
        );
        assert_eq!(result.lines[1].kind, LineKind::Marker);
        assert_eq!(
            result.lines[1].origin, None,
            "markers are never coloured as code"
        );
        assert_eq!(result.lines[6].origin, Some((BlockSide::Theirs, 1)));
        assert_eq!(
            result.lines[8].origin,
            Some((BlockSide::Ours, 2)),
            "merged lines"
        );

        document.choose(0, BlockChoice::TheirsThenOurs);
        document.choose(1, BlockChoice::Custom("hand".into()));
        let result = result_pane(&text, document.choices(), &sides);
        assert_eq!(texts(&result), ["a", "theirs", "mine", "b", "hand", "z"]);
        assert_eq!(result.blocks, [1..3, 4..5]);
        assert_eq!(result.lines[2].origin, Some((BlockSide::Ours, 1)));
        assert_eq!(result.lines[5].origin, Some((BlockSide::Ours, 4)));
        assert_eq!(
            document.result(),
            "a\ntheirs\nmine\nb\nhand\nz\n",
            "a line ending was added"
        );
    }

    #[test]
    fn choices_undo_and_redo_in_order() {
        let mut document = document();
        assert!(document.choose(0, BlockChoice::Ours));
        assert!(
            !document.choose(0, BlockChoice::Ours),
            "the same choice is not recorded"
        );
        assert!(document.choose(1, BlockChoice::Theirs));
        assert_eq!(document.unresolved(), 0);
        assert_eq!(document.undo(), Some(1));
        assert_eq!(document.unresolved(), 1);
        assert_eq!(document.redo(), Some(1));
        assert_eq!(document.choices(), [BlockChoice::Ours, BlockChoice::Theirs]);
        document.undo();
        document.undo();
        assert!(!document.is_changed());
        assert_eq!(document.undo(), None);
    }

    #[test]
    fn an_untouched_hand_edit_gives_the_blocks_bytes_back() {
        let parse = |file: &str| Document::new(Arc::new(ConflictText::parse(file, 7)));
        let crlf = parse("<<<<<<< HEAD\r\nM2\r\n=======\r\nF2\r\n>>>>>>> feature\r\nz\r\n");
        assert_eq!(
            crlf.edit_text(0),
            "M2\nF2",
            "shown as a text field shows it"
        );
        assert_eq!(
            crlf.edited(0, &crlf.edit_text(0)),
            BlockChoice::Custom("M2\r\nF2\r\n".into()),
            "CR LF kept, no blank line added"
        );
        assert_eq!(
            crlf.edited(0, "one\ntwo"),
            BlockChoice::Custom("one\r\ntwo\r\n".into()),
            "typed lines take the block's endings"
        );

        let mut blank = parse("<<<<<<< HEAD\nx\n\n=======\ny\n>>>>>>> feature\n");
        blank.choose(0, BlockChoice::Ours);
        assert_eq!(
            blank.edit_text(0),
            "x\n",
            "only the last line's ending is left off"
        );
        assert_eq!(
            blank.edited(0, &blank.edit_text(0)),
            BlockChoice::Custom("x\n\n".into()),
            "a blank line at the end stays"
        );
        assert_eq!(
            blank.edited(0, ""),
            BlockChoice::Custom("".into()),
            "an emptied block is empty"
        );

        // Ours ends the file without a newline: git wrote one inside the block, the result
        // gets none.
        let mut last = Document::new(Arc::new(
            ConflictText::parse("<<<<<<< HEAD\nx\n=======\ny\n>>>>>>> feature\n", 7)
                .with_missing_final_newline(true, false),
        ));
        last.choose(0, BlockChoice::Ours);
        assert_eq!(last.edit_text(0), "x");
        assert_eq!(
            last.edited(0, &last.edit_text(0)),
            BlockChoice::Custom("x".into())
        );
    }

    #[test]
    fn the_next_unresolved_block_wraps_around() {
        let mut document = document();
        assert_eq!(document.next_unresolved(0), Some(1));
        document.choose(1, BlockChoice::Ours);
        assert_eq!(document.next_unresolved(1), Some(0));
        document.choose(0, BlockChoice::Ours);
        assert_eq!(document.next_unresolved(0), None);
        assert_eq!(
            document.edit_text(0),
            "mine",
            "shown without the last line's ending"
        );
        document.undo();
        assert_eq!(
            document.edit_text(0),
            "mine\ntheirs",
            "both sides to cut down"
        );
    }
}
