//! [`ConflictText`]: a conflicted file's text split into git's conflict blocks, and the file
//! that results from choosing a side (or both, or hand-written text) for each block
//! (the conflict editor).
//!
//! git writes a conflicted file with one block per conflict:
//!
//! ```text
//! <<<<<<< ours label
//! ours lines
//! ||||||| base label        (only with merge.conflictStyle diff3 or zdiff3)
//! base lines
//! =======
//! theirs lines
//! >>>>>>> theirs label
//! ```
//!
//! [`ConflictText::parse`] finds those blocks with the marker length the path's
//! `conflict-marker-size` attribute gives; everything between blocks merged cleanly and is
//! kept as it is. [`ConflictText::render`] writes the file back with a [`BlockChoice`] per
//! block. The output is byte for byte what `git merge-file` writes for the same choice:
//! [`BlockChoice::Ours`] for every block gives `git merge-file --ours`,
//! [`BlockChoice::Theirs`] gives `--theirs`, [`BlockChoice::OursThenTheirs`] gives
//! `--union`, and [`BlockChoice::Unresolved`] gives the conflicted file back unchanged
//! (the corpus tests in `tests/it/conflict_text.rs` hold this against git).
//!
//! # Final newlines
//!
//! When a side's last line has no newline and that line is inside a conflict, git adds one
//! before the next marker (`xdl_recs_copy` with `add_nl` in `xdiff/xmerge.c`), so the
//! conflicted file no longer says whether the side ended with a newline. Taking that side
//! alone drops the added newline again; taking both keeps it on the first side (which is
//! followed by the second) and drops it on the second. The caller passes what the sides'
//! index stages say with [`ConflictText::with_missing_final_newline`]; without it every
//! side is taken to end with a newline.
//!
//! # Marker lines inside a side
//!
//! A side can hold a line that looks like a marker: a Markdown heading underlined with exactly
//! seven `=` is a separator line, and `|||||||` could be a base marker. git writes such lines
//! as they are, so the conflicted file alone no longer says where the block's sections end
//! (git's own `rerere` gives up on such a block). The usual reading takes the first
//! `=======` line as the separator, after the first base marker when the block has one (git's
//! diff3 order); a block where that reading has a choice is [`ConflictBlock::ambiguous`].
//! Every other split the marker lines allow is kept too, including the ones without a base (a
//! `|||||||` line inside a side of a block written in git's default style). With the index
//! stages, [`ConflictText::with_sides`] keeps the split whose sections are whole lines of the
//! versions they came from (ours of stage 2, base of stage 1, theirs of stage 3), which is
//! what `git merge-file` copied them from; a block that no split fits stays ambiguous. The
//! sections of an ambiguous block show the usual reading, and a caller must not resolve it by
//! side (the conflict editor asks for a hand edit).
//!
//! # Limits
//!
//! A start or end marker of the same length inside a side (a file that holds whole conflict
//! blocks as content) ends the section early, as it does for git's own `rerere`. A block that
//! never reaches its end marker is not a block: its lines are kept as text.

use std::ops::{Range, RangeInclusive};

use bstr::{BStr, BString, ByteSlice as _};

/// One of the three versions a conflict block holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BlockSide {
    /// git's "ours" side (index stage 2): between `<<<<<<<` and `|||||||` or `=======`.
    Ours,
    /// The common ancestor (index stage 1): between `|||||||` and `=======`; present only
    /// when git wrote the file in the diff3 or zdiff3 style.
    Base,
    /// git's "theirs" side (index stage 3): between `=======` and `>>>>>>>`.
    Theirs,
}

/// What a conflict block becomes in the resolved file.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum BlockChoice {
    /// The block stays as git wrote it, markers included.
    #[default]
    Unresolved,
    /// git's "ours" lines alone.
    Ours,
    /// git's "theirs" lines alone.
    Theirs,
    /// "ours" lines, then "theirs" lines (git's `--union`).
    OursThenTheirs,
    /// "theirs" lines, then "ours" lines.
    TheirsThenOurs,
    /// Text written by hand, used exactly as given (line endings included).
    Custom(BString),
}

impl BlockChoice {
    /// Whether the block is resolved (anything but [`BlockChoice::Unresolved`]).
    pub fn is_resolved(&self) -> bool {
        *self != BlockChoice::Unresolved
    }
}

/// One conflict block of a [`ConflictText`]. Ranges are byte ranges of
/// [`ConflictText::source`]; a section's range covers its lines with their line endings and
/// no marker line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConflictBlock {
    /// The whole block, from the start of the `<<<<<<<` line to the end of the `>>>>>>>`
    /// line (its line ending included).
    pub range: Range<usize>,
    /// The "ours" lines.
    pub ours: Range<usize>,
    /// The base lines, when git wrote them (diff3 and zdiff3 styles).
    pub base: Option<Range<usize>>,
    /// The "theirs" lines.
    pub theirs: Range<usize>,
    /// The text after `<<<<<<< ` (git's label for "ours": `HEAD`, a branch, a commit).
    pub ours_label: BString,
    /// The text after `||||||| `, when the block has a base.
    pub base_label: Option<BString>,
    /// The text after `>>>>>>> `.
    pub theirs_label: BString,
    /// Whether the block's sections are not known: it holds more than one line that could be
    /// its separator (or base marker) and the index stages did not tell which one git wrote,
    /// or they fit none of its splits (module docs, "Marker lines inside a side"). The
    /// sections then show the usual reading; resolving the block by side could write what
    /// git never wrote, so callers ask for a hand edit.
    pub ambiguous: bool,
    /// Whether the marker lines end in CR LF: git then wrote CR LF for any line ending it
    /// added inside the block.
    crlf: bool,
    /// Every split the marker lines allow when there is more than one, the usual reading
    /// first; empty otherwise.
    splits: Vec<Split>,
}

/// Where a block's sections lie under one choice of its separator and base marker.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Split {
    ours: Range<usize>,
    base: Option<(BString, Range<usize>)>,
    theirs: Range<usize>,
}

impl ConflictBlock {
    /// Whether the block's lines end in CR LF (as its marker lines do).
    pub fn is_crlf(&self) -> bool {
        self.crlf
    }

    /// The byte range of `side`'s lines, `None` for a base the block does not have.
    pub fn section(&self, side: BlockSide) -> Option<Range<usize>> {
        match side {
            BlockSide::Ours => Some(self.ours.clone()),
            BlockSide::Base => self.base.clone(),
            BlockSide::Theirs => Some(self.theirs.clone()),
        }
    }
}

/// A conflicted file's text and its conflict blocks (module docs). Immutable once parsed;
/// cheap to share between threads behind an `Arc`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConflictText {
    source: BString,
    blocks: Vec<ConflictBlock>,
    /// Whether git's "ours" and "theirs" files end without a newline (module docs).
    ours_missing_newline: bool,
    theirs_missing_newline: bool,
}

impl ConflictText {
    /// Splits `source` into its conflict blocks, whose markers are `marker_size` characters
    /// long (git's default is 7; the `conflict-marker-size` attribute changes it). A file
    /// without blocks parses to no blocks.
    pub fn parse(source: impl Into<BString>, marker_size: usize) -> Self {
        let source = source.into();
        let blocks = find_blocks(&source, marker_size.max(1));
        ConflictText {
            source,
            blocks,
            ours_missing_newline: false,
            theirs_missing_newline: false,
        }
    }

    /// Says which sides' files end without a newline, as their index stages show (module
    /// docs, "Final newlines").
    #[must_use]
    pub fn with_missing_final_newline(mut self, ours: bool, theirs: bool) -> Self {
        self.ours_missing_newline = ours;
        self.theirs_missing_newline = theirs;
        self
    }

    /// Settles the blocks that hold marker-like lines inside a side (module docs, "Marker
    /// lines inside a side") with the three versions git merged: `base` (index stage 1),
    /// `ours` (stage 2) and `theirs` (stage 3), each `None` when the index has no such stage
    /// (anything fits it). A block whose marker lines allow several splits takes the one whose
    /// sections are whole lines of their versions. When several fit, it keeps the usual
    /// reading; when none does, the file is not what git wrote from these versions and the
    /// block becomes [`ConflictBlock::ambiguous`].
    #[must_use]
    pub fn with_sides(
        mut self,
        base: Option<&[u8]>,
        ours: Option<&[u8]>,
        theirs: Option<&[u8]>,
    ) -> Self {
        let source = self.source.clone();
        let section = |range: &Range<usize>| source.get(range.clone()).unwrap_or_default();
        let fits = |split: &&Split| {
            holds_lines(ours, section(&split.ours))
                && holds_lines(theirs, section(&split.theirs))
                && split
                    .base
                    .as_ref()
                    .is_none_or(|(_, range)| holds_lines(base, section(range)))
        };
        for block in &mut self.blocks {
            let mut fitting = block.splits.iter().filter(fits);
            match (fitting.next(), fitting.next()) {
                (Some(only), None) => {
                    let only = only.clone();
                    block.apply(only);
                    block.ambiguous = false;
                }
                (None, _) if !block.splits.is_empty() => block.ambiguous = true,
                _ => {}
            }
        }
        self
    }

    /// The file as parsed.
    pub fn source(&self) -> &BStr {
        self.source.as_bstr()
    }

    /// The conflict blocks, in file order.
    pub fn blocks(&self) -> &[ConflictBlock] {
        &self.blocks
    }

    /// Whether any block has a base section (git wrote the diff3 or zdiff3 style).
    pub fn has_base(&self) -> bool {
        self.blocks.iter().any(|block| block.base.is_some())
    }

    /// The whole file as `side` had it, as far as the conflicted file shows: the merged text
    /// with each block replaced by that side's lines. For [`BlockSide::Base`] a block
    /// without a base contributes nothing.
    pub fn side_text(&self, side: BlockSide) -> BString {
        let mut text = BString::default();
        let mut at = 0;
        for block in &self.blocks {
            text.extend_from_slice(self.bytes(at..block.range.start));
            if let Some(range) = block.section(side) {
                text.extend_from_slice(self.trimmed(block, range, side, false));
            }
            at = block.range.end;
        }
        text.extend_from_slice(self.bytes(at..self.source.len()));
        text
    }

    /// The file with block `i` resolved as `choices[i]`; blocks without a choice (`choices`
    /// shorter than [`Self::blocks`]) stay unresolved.
    pub fn render(&self, choices: &[BlockChoice]) -> BString {
        let mut text = BString::from(Vec::with_capacity(self.source.len()));
        let mut at = 0;
        for (index, block) in self.blocks.iter().enumerate() {
            text.extend_from_slice(self.bytes(at..block.range.start));
            let choice = choices.get(index).unwrap_or(&BlockChoice::Unresolved);
            self.write_choice(block, choice, &mut text);
            at = block.range.end;
        }
        text.extend_from_slice(self.bytes(at..self.source.len()));
        text
    }

    /// What block `index` becomes under `choice`, exactly as [`Self::render`] writes it.
    /// Empty for an index past the last block.
    pub fn choice_text(&self, index: usize, choice: &BlockChoice) -> BString {
        let mut text = BString::default();
        if let Some(block) = self.blocks.get(index) {
            self.write_choice(block, choice, &mut text);
        }
        text
    }

    fn write_choice(&self, block: &ConflictBlock, choice: &BlockChoice, out: &mut BString) {
        let ours = || block.ours.clone();
        let theirs = || block.theirs.clone();
        match choice {
            BlockChoice::Unresolved => out.extend_from_slice(self.bytes(block.range.clone())),
            BlockChoice::Ours => {
                out.extend_from_slice(self.trimmed(block, ours(), BlockSide::Ours, false));
            }
            BlockChoice::Theirs => {
                out.extend_from_slice(self.trimmed(block, theirs(), BlockSide::Theirs, false));
            }
            BlockChoice::OursThenTheirs => {
                out.extend_from_slice(self.trimmed(block, ours(), BlockSide::Ours, true));
                out.extend_from_slice(self.trimmed(block, theirs(), BlockSide::Theirs, false));
            }
            BlockChoice::TheirsThenOurs => {
                out.extend_from_slice(self.trimmed(block, theirs(), BlockSide::Theirs, true));
                out.extend_from_slice(self.trimmed(block, ours(), BlockSide::Ours, false));
            }
            BlockChoice::Custom(text) => out.extend_from_slice(text),
        }
    }

    /// The bytes of `range` of the source; every range this type hands out lies inside it.
    fn bytes(&self, range: Range<usize>) -> &[u8] {
        debug_assert!(range.end <= self.source.len(), "a range of the source");
        self.source.get(range).unwrap_or_default()
    }

    /// The bytes of `range`, `side`'s section of `block`, without the line ending git added
    /// to a last line that had none, unless `followed` (another section comes after it).
    fn trimmed(
        &self,
        block: &ConflictBlock,
        range: Range<usize>,
        side: BlockSide,
        followed: bool,
    ) -> &[u8] {
        let bytes = self.bytes(range);
        let missing = match side {
            BlockSide::Ours => self.ours_missing_newline,
            BlockSide::Theirs => self.theirs_missing_newline,
            BlockSide::Base => false,
        };
        // Only a block that ends the file holds a side's last line.
        let ends_file = block.range.end == self.source.len();
        if followed || !missing || !ends_file {
            return bytes;
        }
        let ending: &[u8] = if block.crlf { b"\r\n" } else { b"\n" };
        bytes.strip_suffix(ending).unwrap_or(bytes)
    }
}

/// A marker line's kind: its character.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Marker {
    Start,
    Base,
    Separator,
    End,
}

/// The marker `line` is (with its line ending), its label, and whether it ends in CR LF.
/// A marker is exactly `size` marker characters, then the end of the line or a space and a
/// label; the separator may be followed by whitespace only (git's rule in `rerere.c`).
fn marker(line: &[u8], size: usize) -> Option<(Marker, &[u8], bool)> {
    let (content, crlf) = match line.strip_suffix(b"\r\n") {
        Some(content) => (content, true),
        None => (line.strip_suffix(b"\n").unwrap_or(line), false),
    };
    let (run, rest) = content.split_at_checked(size)?;
    let first = *run.first()?;
    let kind = match first {
        b'<' => Marker::Start,
        b'|' => Marker::Base,
        b'=' => Marker::Separator,
        b'>' => Marker::End,
        _ => return None,
    };
    if !run.iter().all(|&byte| byte == first) {
        return None;
    }
    match (kind, rest.split_first()) {
        (_, None) => Some((kind, b"", crlf)),
        (Marker::Separator, Some((byte, _))) if byte.is_ascii_whitespace() => {
            Some((kind, b"", crlf))
        }
        (Marker::Separator, Some(_)) => None,
        (_, Some((b' ', label))) => Some((kind, label, crlf)),
        (_, Some(_)) => None,
    }
}

/// A block being read.
struct Open {
    start: usize,
    crlf: bool,
    ours_label: BString,
    ours_start: usize,
    /// The base and separator marker lines seen so far, in order: kind, label, where the
    /// line starts and where the next line starts.
    inner: Vec<(Marker, BString, usize, usize)>,
}

/// The conflict blocks of `source` (module docs).
fn find_blocks(source: &[u8], size: usize) -> Vec<ConflictBlock> {
    let mut blocks = Vec::new();
    let mut open: Option<Open> = None;
    let mut at = 0;
    for line in source.lines_with_terminator() {
        let start = at;
        at += line.len();
        let Some((kind, label, crlf)) = marker(line, size) else {
            continue;
        };
        open = match (open.take(), kind) {
            (None, Marker::Start) => Some(Open {
                start,
                crlf,
                ours_label: label.into(),
                ours_start: at,
                inner: Vec::new(),
            }),
            (None, _) => None,
            (Some(mut block), Marker::Base | Marker::Separator) => {
                block.inner.push((kind, label.into(), start, at));
                Some(block)
            }
            (Some(block), Marker::End) => {
                match close(block, start, at, label) {
                    Ok(closed) => {
                        blocks.push(closed);
                        None
                    }
                    // No separator yet: the line belongs to the block's text.
                    Err(block) => Some(block),
                }
            }
            // Another start marker inside a block is a line of that section.
            (Some(block), Marker::Start) => Some(block),
        };
    }
    blocks
}

/// The smallest marker size git writes (`conflict-marker-size` defaults to 7).
const MIN_MARKER_SIZE: usize = 7;

/// The conflict blocks among `lines`, as the indices of each block's start and end marker
/// line: for a view that has only some of a file's lines, such as the lines a diff against
/// one side adds (every marker line is one of them). Blocks are told apart as
/// [`ConflictText::parse`] does, each with its own marker size: the length of its start
/// marker, since git writes start markers exactly `conflict-marker-size` long. A line of
/// `<` of another length (a banner in the file, before a block or inside one) opens a
/// block of its size that only closes with markers of that size, so it hides no block.
pub fn marker_blocks<'a>(lines: impl IntoIterator<Item = &'a [u8]>) -> Vec<RangeInclusive<usize>> {
    let mut blocks = Vec::new();
    // The blocks that may be open, one per marker size: its size, its start index, and
    // whether its separator was seen. The first to close is the block; the others go.
    let mut open: Vec<(usize, usize, bool)> = Vec::new();
    for (index, line) in lines.into_iter().enumerate() {
        let mut closed = None;
        for (size, start, separated) in &mut open {
            match marker(line, *size) {
                Some((Marker::Separator, ..)) => *separated = true,
                Some((Marker::End, ..)) if *separated => {
                    closed = Some(*start);
                    break;
                }
                _ => {}
            }
        }
        if let Some(start) = closed {
            blocks.push(start..=index);
            open.clear();
            continue;
        }
        // A start marker of a size already open is a line of that block's text.
        if let Some(size) = start_marker_size(line)
            .filter(|size| open.iter().all(|&(open_size, ..)| open_size != *size))
        {
            open.push((size, index, false));
        }
    }
    blocks
}

/// The size of the start marker `line` would be, if it is one ([`MIN_MARKER_SIZE`] or
/// more `<`, then a space or the end of the line).
fn start_marker_size(line: &[u8]) -> Option<usize> {
    let run = line.iter().take_while(|&&byte| byte == b'<').count();
    (run >= MIN_MARKER_SIZE && marker(line, run).is_some()).then_some(run)
}

/// The finished block `open`, whose end marker spans `end_start..end` with `label`; `open`
/// back when it has no separator yet.
///
/// The usual reading (module docs) puts the separator after the base marker when the block
/// has one (git's diff3 order) and takes the first of each; the block is
/// [`ConflictBlock::ambiguous`] when that reading has more than one choice. Every split the
/// marker lines allow, the readings with no base among them (a base-like line inside a
/// side of a block git wrote without one), is kept for [`ConflictText::with_sides`] when
/// there is more than one.
fn close(open: Open, end_start: usize, end: usize, label: &[u8]) -> Result<ConflictBlock, Open> {
    let has_base = open.inner.iter().any(|(kind, ..)| *kind == Marker::Base);
    let mut usual = Vec::new();
    let mut others = Vec::new();
    for (index, (kind, _, separator_start, theirs_start)) in open.inner.iter().enumerate() {
        if *kind != Marker::Separator {
            continue;
        }
        let without_base = Split {
            ours: open.ours_start..*separator_start,
            base: None,
            theirs: *theirs_start..end_start,
        };
        let before = open.inner.get(..index).unwrap_or_default();
        let with_base = before
            .iter()
            .filter(|(kind, ..)| *kind == Marker::Base)
            .map(|(_, base_label, marker_start, base_start)| Split {
                ours: open.ours_start..*marker_start,
                base: Some((base_label.clone(), *base_start..*separator_start)),
                theirs: *theirs_start..end_start,
            });
        if has_base {
            usual.extend(with_base);
            others.push(without_base);
        } else {
            usual.push(without_base);
        }
    }
    let ambiguous = usual.len() > 1;
    usual.extend(others);
    let Some(first) = usual.first().cloned() else {
        return Err(open);
    };
    let mut block = ConflictBlock {
        range: open.start..end,
        ours: first.ours.clone(),
        base: None,
        theirs: first.theirs.clone(),
        ours_label: open.ours_label,
        base_label: None,
        theirs_label: label.into(),
        ambiguous,
        crlf: open.crlf,
        splits: if usual.len() > 1 { usual } else { Vec::new() },
    };
    block.apply(first);
    Ok(block)
}

impl ConflictBlock {
    /// Shows `split`'s sections.
    fn apply(&mut self, split: Split) {
        self.ours = split.ours;
        self.theirs = split.theirs;
        (self.base_label, self.base) = split.base.unzip();
    }
}

/// Whether `section` is whole lines of `version` (`None`: not known, so anything fits). git
/// copies each side's lines as they are, ending a last line that had no newline with the
/// block's line ending (`\n`, or `\r\n` in a CR LF block).
fn holds_lines(version: Option<&[u8]>, section: &[u8]) -> bool {
    let Some(version) = version else {
        return true;
    };
    if section.is_empty() || whole_lines_of(version, section) {
        return true;
    }
    !version.is_empty()
        && !version.ends_with(b"\n")
        && [&b"\n"[..], b"\r\n"]
            .iter()
            .any(|ending| whole_lines_of(&[version, ending].concat(), section))
}

/// Whether `section` occurs in `haystack` starting at a line start and ending at a line end.
/// Every line start is tried (matches of blank lines overlap, so a plain search would miss
/// some).
fn whole_lines_of(haystack: &[u8], section: &[u8]) -> bool {
    let ends_line = |at: usize| section.ends_with(b"\n") || at + section.len() == haystack.len();
    std::iter::once(0)
        .chain(haystack.find_iter(b"\n").map(|newline| newline + 1))
        .any(|at| {
            haystack
                .get(at..)
                .is_some_and(|rest| rest.starts_with(section))
                && ends_line(at)
        })
}

#[cfg(test)]
mod tests {
    use bstr::ByteSlice as _;

    use super::{BlockChoice, BlockSide, ConflictText, marker_blocks};

    const MERGE: &str = "a\n<<<<<<< HEAD\nours\n=======\ntheirs\n>>>>>>> topic\nz\n";
    const DIFF3: &str =
        "a\n<<<<<<< HEAD\nours\n||||||| base\nold\n=======\ntheirs\n>>>>>>> topic\nz\n";

    /// The text of `block`'s `side`.
    fn side(text: &ConflictText, block: usize, side: BlockSide) -> String {
        let range = text.blocks()[block].section(side).unwrap_or_default();
        text.source()[range].to_str_lossy().into_owned()
    }

    #[test]
    fn a_plain_block_is_not_ambiguous_and_diff3_puts_the_base_before_the_separator() {
        for source in [MERGE, DIFF3] {
            let text = ConflictText::parse(source.as_bytes().to_vec(), 7);
            assert!(!text.blocks()[0].ambiguous, "{source}");
            assert_eq!(side(&text, 0, BlockSide::Ours), "ours\n");
            assert_eq!(side(&text, 0, BlockSide::Theirs), "theirs\n");
        }
        // The versions agree with the usual reading: nothing changes.
        let settled = ConflictText::parse(DIFF3.as_bytes().to_vec(), 7).with_sides(
            Some(b"a\nold\nz\n"),
            Some(b"a\nours\nz\n"),
            Some(b"a\ntheirs\nz\n"),
        );
        assert!(!settled.blocks()[0].ambiguous);
        assert_eq!(side(&settled, 0, BlockSide::Base), "old\n");
    }

    #[test]
    fn two_separator_lines_are_ambiguous_until_the_versions_tell_them_apart() {
        let source = "<<<<<<< HEAD\nTitle\n=======\nours\n=======\ntheirs\n>>>>>>> topic\n";
        let text = ConflictText::parse(source.as_bytes().to_vec(), 7);
        assert!(text.blocks()[0].ambiguous, "either line may be git's");
        assert_eq!(
            side(&text, 0, BlockSide::Ours),
            "Title\n",
            "the usual reading"
        );

        let ours_holds_it =
            text.clone()
                .with_sides(None, Some(b"Title\n=======\nours\n"), Some(b"theirs\n"));
        assert!(!ours_holds_it.blocks()[0].ambiguous);
        assert_eq!(
            side(&ours_holds_it, 0, BlockSide::Ours),
            "Title\n=======\nours\n"
        );
        assert_eq!(side(&ours_holds_it, 0, BlockSide::Theirs), "theirs\n");

        let theirs_holds_it =
            text.clone()
                .with_sides(None, Some(b"Title\n"), Some(b"ours\n=======\ntheirs\n"));
        assert_eq!(side(&theirs_holds_it, 0, BlockSide::Ours), "Title\n");
        assert_eq!(
            side(&theirs_holds_it, 0, BlockSide::Theirs),
            "ours\n=======\ntheirs\n"
        );

        let fits_none = text.with_sides(None, Some(b"other\n"), Some(b"other\n"));
        assert!(
            fits_none.blocks()[0].ambiguous,
            "not what git wrote from these"
        );
    }

    #[test]
    fn a_base_like_line_inside_a_side_of_a_default_style_block_is_settled_by_the_versions() {
        let source = "<<<<<<< HEAD\n|||||||\nours\n=======\ntheirs\n>>>>>>> topic\n";
        let text = ConflictText::parse(source.as_bytes().to_vec(), 7);
        assert!(!text.blocks()[0].ambiguous, "the usual reading is diff3's");
        assert_eq!(side(&text, 0, BlockSide::Base), "ours\n");
        let settled = text.with_sides(Some(b"a\n"), Some(b"|||||||\nours\n"), Some(b"theirs\n"));
        assert!(!settled.blocks()[0].ambiguous);
        assert_eq!(side(&settled, 0, BlockSide::Ours), "|||||||\nours\n");
        assert!(!settled.has_base(), "git wrote no base");
    }

    #[test]
    fn a_side_line_that_lost_its_newline_or_shares_blank_lines_still_fits() {
        assert!(
            super::holds_lines(Some(b"b\n\n\n"), b"\n\n"),
            "overlapping blank lines"
        );
        assert!(
            super::holds_lines(Some(b"x\nend"), b"end\n"),
            "git ended the last line"
        );
        assert!(
            super::holds_lines(Some(b"x\r\nend"), b"end\r\n"),
            "with CR LF in such a block"
        );
        assert!(
            !super::holds_lines(Some(b"xend\n"), b"end\n"),
            "not from a line start"
        );
        assert!(
            !super::holds_lines(Some(b"end more\n"), b"end"),
            "not to a line end"
        );
        assert!(
            super::holds_lines(None, b"anything\n"),
            "an unknown version fits"
        );
    }

    #[test]
    fn a_block_has_its_sections_and_labels() {
        let text = ConflictText::parse(DIFF3, 7);
        let [block] = text.blocks() else {
            panic!("one block expected: {:?}", text.blocks());
        };
        let source = text.source();
        assert_eq!(&source[block.ours.clone()], b"ours\n");
        assert_eq!(&source[block.base.clone().unwrap()], b"old\n");
        assert_eq!(&source[block.theirs.clone()], b"theirs\n");
        assert_eq!(block.ours_label, "HEAD");
        assert_eq!(block.base_label.as_ref().unwrap(), "base");
        assert_eq!(block.theirs_label, "topic");
        assert!(text.has_base());
        assert_eq!(text.side_text(BlockSide::Base), "a\nold\nz\n");
    }

    #[test]
    fn each_choice_renders_its_lines() {
        let text = ConflictText::parse(MERGE, 7);
        let render = |choice| text.render(&[choice]);
        assert_eq!(render(BlockChoice::Unresolved), MERGE);
        assert_eq!(render(BlockChoice::Ours), "a\nours\nz\n");
        assert_eq!(render(BlockChoice::Theirs), "a\ntheirs\nz\n");
        assert_eq!(render(BlockChoice::OursThenTheirs), "a\nours\ntheirs\nz\n");
        assert_eq!(render(BlockChoice::TheirsThenOurs), "a\ntheirs\nours\nz\n");
        assert_eq!(render(BlockChoice::Custom("x\n".into())), "a\nx\nz\n");
        assert!(!text.has_base());
    }

    #[test]
    fn an_unfinished_block_and_stray_markers_are_text() {
        let unfinished = "<<<<<<< HEAD\nours\n=======\ntheirs\n";
        assert_eq!(ConflictText::parse(unfinished, 7).blocks(), []);
        let stray = "Title\n=======\n>>>>>>> quote\n";
        assert_eq!(ConflictText::parse(stray, 7).blocks(), []);
        let long = "<<<<<<<<< HEAD\nours\n=========\ntheirs\n>>>>>>>>> topic\n";
        assert_eq!(ConflictText::parse(long, 7).blocks(), []);
        assert_eq!(ConflictText::parse(long, 9).blocks().len(), 1);
    }

    #[test]
    fn a_missing_final_newline_is_dropped_only_when_a_side_ends_the_file() {
        let source = "a\n<<<<<<< HEAD\nours\n=======\ntheirs\n>>>>>>> topic\n";
        let text = ConflictText::parse(source, 7).with_missing_final_newline(true, false);
        assert_eq!(text.render(&[BlockChoice::Ours]), "a\nours");
        assert_eq!(text.render(&[BlockChoice::Theirs]), "a\ntheirs\n");
        assert_eq!(
            text.render(&[BlockChoice::OursThenTheirs]),
            "a\nours\ntheirs\n"
        );
        assert_eq!(
            text.render(&[BlockChoice::TheirsThenOurs]),
            "a\ntheirs\nours"
        );
        let inner = ConflictText::parse(MERGE, 7).with_missing_final_newline(true, true);
        assert_eq!(inner.render(&[BlockChoice::Ours]), "a\nours\nz\n");
    }

    #[test]
    fn marker_blocks_find_what_parsing_finds_in_any_subset_holding_the_markers() {
        let source = "=======\n<<<<<<<<<< HEAD\nours\n<<<<<<<<<< nested\n==========\ntheirs\n\
                      >>>>>>>>>> topic\nkept\n<<<<<<<<<< HEAD\nno separator\n>>>>>>>>>> x\n\
                      ==========\nb\n>>>>>>>>>> y\n";
        let lines: Vec<&[u8]> = source.as_bytes().lines_with_terminator().collect();
        let text = ConflictText::parse(source, 10);
        let parsed: Vec<_> = text
            .blocks()
            .iter()
            .map(|block| {
                let line_of = |at: usize| source.as_bytes()[..at].find_iter("\n").count();
                line_of(block.range.start)..=line_of(block.range.end) - 1
            })
            .collect();
        assert_eq!(
            parsed,
            [1..=6, 8..=13],
            "the size is the first start marker's"
        );
        assert_eq!(marker_blocks(lines.iter().copied()), parsed);
        // Only the lines a diff against ours would add, renumbered within that subset.
        let subset: Vec<&[u8]> = lines
            .iter()
            .copied()
            .filter(|line| *line != b"kept\n")
            .collect();
        assert_eq!(marker_blocks(subset), [1..=6, 7..=12]);
        assert_eq!(marker_blocks([&b"a\n"[..], b"=======\n"]), []);
    }

    #[test]
    fn each_block_is_read_with_its_own_marker_size_so_a_banner_of_brackets_hides_nothing() {
        let lines: [&[u8]; 10] = [
            b"<<<<<<<<<< a banner before the blocks\n",
            b"<<<<<<< HEAD\n",
            b"ours\n",
            b"<<<<<<<<<<<< a banner inside a side\n",
            b"=======\n",
            b"theirs\n",
            b">>>>>>> topic\n",
            b"<<<<<<< HEAD\n",
            b"=======\n",
            b">>>>>>> topic\n",
        ];
        assert_eq!(marker_blocks(lines), [1..=6, 7..=9]);
    }
}
