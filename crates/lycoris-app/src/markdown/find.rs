//! Find in rendered Markdown: which texts of a document hold a needle, and the marks
//! a view paints behind them.
//!
//! Matching ([`matches`]) reads only the texts of a [`Rendered`], so it runs on the
//! background executor. The result goes to the views as a [`FindMarks`], which names each
//! text by the address of its characters: a view asked to draw a text looks its marks up in
//! one hash probe, whichever block the text sits in.
//!
//! A mark is a filled rectangle painted *behind* the text's glyphs ([`marked`]). The text's
//! runs, fonts and wrap width are untouched, so a new needle shapes no line again and moves
//! no line: the timeline's held lines (`conversation::keep_shaped`) and measured row heights
//! stay valid.
//!
//! # Limits
//!
//! - Paragraphs, headings, list items, table cells, quotes, alerts, footnotes and the
//!   summary and content of `<details>` are searched. Code blocks, math and image alt texts
//!   are not: they are not drawn as rich text.
//! - Letters match without regard to case, character by character (`ß` does not match
//!   `ss`).

use std::cell::Cell;
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    AnyElement, App, Bounds, Element, ElementId, GlobalElementId, Hsla, InspectorElementId,
    IntoElement, LayoutId, Pixels, SharedString, TextLayout, Window, fill, point, size,
};
use lycoris_theme::metrics;

use super::model::{Rendered, RichText, ViewBlock, ViewCell, ViewLine};

/// What is searched for: the query's characters, case folded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Needle(Vec<char>);

impl Needle {
    /// The needle of `query`; `None` for an empty one, which matches nothing.
    pub(crate) fn new(query: &str) -> Option<Self> {
        let folded: Vec<char> = query.chars().map(fold).collect();
        (!folded.is_empty()).then_some(Self(folded))
    }

    /// Where the needle is in `text`: byte ranges on character boundaries, in order, not
    /// overlapping.
    pub(crate) fn find_in(&self, text: &str) -> Vec<Range<usize>> {
        let Some(first) = self.0.first().copied() else {
            return Vec::new();
        };
        let mut found = Vec::new();
        let mut from = 0;
        while let Some(start) = text
            .get(from..)
            .and_then(|rest| rest.char_indices().find(|(_, c)| fold(*c) == first))
            .map(|(offset, _)| from + offset)
        {
            match self.ends_at(text, start) {
                Some(end) => {
                    found.push(start..end);
                    from = end;
                }
                None => {
                    from = start + text[start..].chars().next().map_or(1, char::len_utf8);
                }
            }
        }
        found
    }

    /// The end of the needle's match starting at byte `start` of `text`, if it matches there.
    fn ends_at(&self, text: &str, start: usize) -> Option<usize> {
        let mut rest = text.get(start..)?.char_indices();
        let mut end = start;
        for wanted in &self.0 {
            let (offset, found) = rest.next()?;
            if fold(found) != *wanted {
                return None;
            }
            end = start + offset + found.len_utf8();
        }
        Some(end)
    }
}

/// One character's case fold: its lowercase form when that is one character.
fn fold(c: char) -> char {
    let mut lower = c.to_lowercase();
    match (lower.next(), lower.next()) {
        (Some(one), None) => one,
        _ => c,
    }
}

/// The matches in one text of a document.
#[derive(Clone, Debug)]
pub(crate) struct TextMatches {
    /// The text, held so its address names it for as long as the marks live.
    text: SharedString,
    /// The matches, in order.
    ranges: Arc<[Range<usize>]>,
}

impl TextMatches {
    /// What names the text in a [`FindMarks`].
    pub(crate) fn key(&self) -> usize {
        key(&self.text)
    }

    /// How many matches the text holds.
    pub(crate) fn len(&self) -> usize {
        self.ranges.len()
    }
}

/// A text's name: the address of its characters, unique among the texts alive.
fn key(text: &SharedString) -> usize {
    text.as_ptr().addr()
}

/// The texts of `rendered` that hold `needle`, in reading order, each with its matches.
pub(crate) fn matches(rendered: &Rendered, needle: &Needle) -> Vec<TextMatches> {
    let mut out = Vec::new();
    in_blocks(rendered.blocks(), needle, &mut out);
    out
}

fn in_text(text: &RichText, needle: &Needle, out: &mut Vec<TextMatches>) {
    let ranges = needle.find_in(&text.text);
    if !ranges.is_empty() {
        out.push(TextMatches {
            text: text.text.clone(),
            ranges: ranges.into(),
        });
    }
}

fn in_lines(lines: &[ViewLine], needle: &Needle, out: &mut Vec<TextMatches>) {
    for line in lines {
        match line {
            ViewLine::Text(text) => in_text(text, needle, out),
            ViewLine::Images(_) => {}
        }
    }
}

fn in_blocks(blocks: &[ViewBlock], needle: &Needle, out: &mut Vec<TextMatches>) {
    for block in blocks {
        match block {
            ViewBlock::Text { text, .. } => in_text(text, needle, out),
            ViewBlock::Table(table) => {
                for cell in table.header.iter().chain(table.rows.iter().flatten()) {
                    match cell {
                        ViewCell::Text(text) => in_text(text, needle, out),
                        ViewCell::Lines(lines) => in_lines(lines, needle, out),
                        ViewCell::Images(_) => {}
                    }
                }
            }
            ViewBlock::Quote(blocks)
            | ViewBlock::Alert { blocks, .. }
            | ViewBlock::Aligned { blocks, .. }
            | ViewBlock::HeadingBlocks { blocks, .. } => in_blocks(blocks, needle, out),
            ViewBlock::Details {
                summary, blocks, ..
            } => {
                in_text(summary, needle, out);
                in_blocks(blocks, needle, out);
            }
            ViewBlock::List { items, .. } => {
                for item in items {
                    in_blocks(&item.blocks, needle, out);
                }
            }
            ViewBlock::Footnotes(footnotes) => {
                for footnote in footnotes {
                    in_blocks(&footnote.blocks, needle, out);
                }
            }
            ViewBlock::Lines(lines) => in_lines(lines, needle, out),
            ViewBlock::Code { .. }
            | ViewBlock::Math(_)
            | ViewBlock::Rule
            | ViewBlock::Images(_)
            | ViewBlock::Attachment(_) => {}
        }
    }
}

/// The matches of one search, as the views of the searched documents mark them.
///
/// Shared by reference between the owner of the search (which moves the current match) and
/// the views (which report where they painted it), on the UI thread.
#[derive(Debug, Default)]
pub(crate) struct FindMarks {
    texts: HashMap<usize, TextMatches>,
    /// The current match: its text's key and its number in that text.
    current: Cell<Option<(usize, usize)>>,
    /// Where the current match was painted in this frame, in window coordinates.
    current_bounds: Cell<Option<Bounds<Pixels>>>,
    /// How many marks were painted in this frame.
    painted: Cell<usize>,
}

impl FindMarks {
    /// The marks of `matches`, with no current match yet.
    pub(crate) fn new(matches: impl IntoIterator<Item = TextMatches>) -> Self {
        Self {
            texts: matches
                .into_iter()
                .map(|matches| (matches.key(), matches))
                .collect(),
            ..Self::default()
        }
    }

    /// Makes match `index` of the text named `text` the current one, or none.
    pub(crate) fn set_current(&self, current: Option<(usize, usize)>) {
        self.current.set(current);
        self.current_bounds.set(None);
    }

    /// Where the current match was painted since [`Self::begin_frame`]; `None` when its text
    /// was not drawn.
    pub(crate) fn current_bounds(&self) -> Option<Bounds<Pixels>> {
        self.current_bounds.get()
    }

    /// How many marks were painted since [`Self::begin_frame`].
    pub(crate) fn painted(&self) -> usize {
        self.painted.get()
    }

    /// Forgets what the last frame painted. Call it before the views are drawn.
    pub(crate) fn begin_frame(&self) {
        self.painted.set(0);
        self.current_bounds.set(None);
    }

    /// The marks of `text`, if it holds a match: what [`marked`] paints.
    pub(crate) fn of(self: &Rc<Self>, text: &SharedString, colors: (Hsla, Hsla)) -> Option<Found> {
        let matches = self.texts.get(&key(text))?;
        // The address names the text only while its length agrees: a match never reaches
        // past the text it is painted on.
        (matches.text.len() == text.len()).then(|| Found {
            marks: self.clone(),
            key: matches.key(),
            ranges: matches.ranges.clone(),
            colors,
        })
    }
}

/// The marks of one text about to be drawn.
pub(crate) struct Found {
    marks: Rc<FindMarks>,
    key: usize,
    ranges: Arc<[Range<usize>]>,
    /// The fill of a match and of the current match.
    colors: (Hsla, Hsla),
}

impl Found {
    /// The marks with every byte offset of the searched text turned into one of the text
    /// that is drawn by `map` (they differ where inline objects were given room).
    pub(crate) fn shifted(mut self, map: impl Fn(usize) -> usize) -> Self {
        self.ranges = self
            .ranges
            .iter()
            .map(|range| map(range.start)..map(range.end))
            .collect();
        self
    }
}

/// `element`, which draws `drawn` laid out as `layout`, with the marks of `found` painted
/// behind its glyphs.
pub(crate) fn marked(
    found: Option<Found>,
    element: AnyElement,
    layout: &TextLayout,
    drawn: &SharedString,
) -> AnyElement {
    let Some(found) = found else {
        return element;
    };
    Marked {
        element,
        layout: layout.clone(),
        drawn: drawn.clone(),
        found,
    }
    .into_any_element()
}

/// A text element with find marks behind it.
struct Marked {
    element: AnyElement,
    layout: TextLayout,
    drawn: SharedString,
    /// The matches, as byte ranges of `drawn`.
    found: Found,
}

impl Marked {
    /// The rectangles covering `range`, one per line it is on.
    fn rects(&self, range: &Range<usize>) -> Vec<Bounds<Pixels>> {
        let line_height = self.layout.line_height();
        let Some(text) = self.drawn.get(range.clone()) else {
            return Vec::new();
        };
        let mut rects: Vec<Bounds<Pixels>> = Vec::new();
        let ends = text
            .char_indices()
            .map(|(offset, c)| (range.start + offset, range.start + offset + c.len_utf8()));
        for (start, end) in ends {
            let (Some(from), Some(to)) = (
                self.layout.position_for_index(start),
                self.layout.position_for_index(end),
            ) else {
                continue;
            };
            // A character whose end is on the next line is the space a line wrapped at.
            if to.y != from.y || to.x <= from.x {
                continue;
            }
            match rects.last_mut() {
                Some(last) if last.origin.y == from.y => {
                    last.size.width = to.x - last.origin.x;
                }
                _ => rects.push(Bounds {
                    origin: point(from.x, from.y),
                    size: size(to.x - from.x, line_height),
                }),
            }
        }
        rects
    }
}

impl Element for Marked {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.element.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        (): &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.element.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        (): &mut (),
        (): &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let marks = &self.found.marks;
        let current = marks
            .current
            .get()
            .filter(|(key, _)| *key == self.found.key)
            .map(|(_, index)| index);
        let (fill_match, fill_current) = self.found.colors;
        for (index, range) in self.found.ranges.iter().enumerate() {
            let rects = self.rects(range);
            let is_current = current == Some(index);
            if is_current && let Some(first) = rects.first() {
                marks.current_bounds.set(Some(*first));
            }
            let color = if is_current { fill_current } else { fill_match };
            for rect in rects {
                window.paint_quad(fill(rect, color).corner_radii(metrics::RADIUS_XS));
                marks.painted.set(marks.painted.get() + 1);
            }
        }
        self.element.paint(window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(needle: &str, text: &str) -> Vec<Range<usize>> {
        Needle::new(needle).map_or_else(Vec::new, |needle| needle.find_in(text))
    }

    #[test]
    fn matches_ignore_case_and_do_not_overlap() {
        assert_eq!(found("ab", "ab AB aB xab"), [0..2, 3..5, 6..8, 10..12]);
        assert_eq!(found("aa", "aaaaa"), [0..2, 2..4], "left to right");
        assert_eq!(
            found("Retry-After", "the retry-after header"),
            vec![Range { start: 4, end: 15 }]
        );
        assert_eq!(found("x", "abc"), Vec::<Range<usize>>::new());
    }

    #[test]
    fn an_empty_query_is_no_needle() {
        assert_eq!(Needle::new(""), None);
        assert!(Needle::new(" ").is_some(), "a space can be searched for");
    }

    #[test]
    fn ranges_are_on_character_boundaries_of_the_text() {
        // `É` is two bytes and folds to the two-byte `é`; `İ` lowercases to two characters
        // and so only matches itself.
        let text = "café CAFÉ İstanbul";
        let ranges = found("É", text);
        assert_eq!(ranges, [3..5, 9..11]);
        for range in &ranges {
            assert!(text.get(range.clone()).is_some());
        }
        assert_eq!(found("İ", text), vec![Range { start: 12, end: 14 }]);
        // A partial match at the end of the text is none.
        assert_eq!(found("fé!", "café"), Vec::<Range<usize>>::new());
    }
}
