//! A cross-frame cache of shaped lines.
//!
//! GPUI keeps a line it shaped only until the end of the next frame that does not use it,
//! unless something outside its cache still holds the line (`LineLayoutCache::finish_frame`
//! keeps those). The timeline's list lays out a row coming into its overdraw once, to
//! measure it, and then not again until the row is in view, by which time its lines are
//! gone: every row's text was shaped twice, the second time in the frame that scrolls it in,
//! and again whenever it scrolled away and back. [`keep_shaped`] holds the lines of the text
//! most recently laid out, so text measured in the overdraw, or scrolled away and back, is
//! not shaped again: GPUI finds the held lines in its cache by text, fonts, size and wrap
//! width.
//!
//! What is held is a handle to the layout of each text element, by a key of the caller's
//! (a Markdown body and the text's place in it, a snippet and its line). A key holds one
//! layout: laying the element out again (a new width, an edit) replaces the old lines.
//!
//! # Memory
//!
//! Bounded in bytes: each held text is charged an estimate of what its lines cost,
//! [`COST_PER_BYTE`] per byte of its text (a glyph per byte with its position and cluster
//! index, and the cache key's copy of the text) plus [`COST_PER_TEXT`]. When the total
//! passes [`BUDGET`], the least recently laid out texts are let go until a quarter of the
//! budget is free, so eviction runs once per few megabytes laid out. 16 MB holds several
//! screens of the longest bot timelines around the viewport, which is all scrolling needs.
//! A change of fonts or sizes ([`note_fonts`]) lets everything go, since no held line could
//! be found again.
//!
//! Threading: the UI thread only (the layouts are `Rc` handles; the store is thread-local).

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher as _};

use gpui::TextLayout;
use lycoris_theme::Typography;

/// The most bytes of shaped lines held, by the estimate in the module docs.
pub(crate) const BUDGET: usize = 16 * 1024 * 1024;

/// The estimated cost of one byte of held text: about one glyph (id, position, cluster
/// index: 24 bytes in GPUI's `ShapedGlyph`) and the cache key's copy of the byte, rounded up.
pub(crate) const COST_PER_BYTE: usize = 32;

/// The estimated fixed cost of one held text: the line's layout, its cache key and runs,
/// the handle and this store's entry.
pub(crate) const COST_PER_TEXT: usize = 256;

/// One held layout.
struct Entry {
    /// Holding the handle holds the lines GPUI shapes into it.
    _layout: TextLayout,
    /// The estimated bytes it holds.
    cost: usize,
    /// When it was last laid out, on [`Held::clock`].
    at: u64,
}

/// The held layouts by key, and their total estimated cost.
#[derive(Default)]
struct Held {
    entries: HashMap<u64, Entry>,
    total: usize,
    /// Counts texts laid out: the recency of each entry.
    clock: u64,
    /// The fonts and sizes the held lines were shaped with ([`note_fonts`]).
    fonts: u64,
}

impl Held {
    /// Lets the least recently laid out texts go until the total is at most `target`.
    fn evict_to(&mut self, target: usize) {
        let mut ages: Vec<(u64, u64)> = self
            .entries
            .iter()
            .map(|(key, entry)| (entry.at, *key))
            .collect();
        ages.sort_unstable();
        for (_, key) in ages {
            if self.total <= target {
                break;
            }
            if let Some(entry) = self.entries.remove(&key) {
                self.total -= entry.cost;
            }
        }
    }
}

thread_local! {
    static HELD: RefCell<Held> = RefCell::default();
}

/// Holds the lines `layout` is given when it is laid out, under `key` (replacing what the
/// key held), so they are not shaped again while they are among the most recently laid out.
/// `text_len` is the byte length of the text, which the cost estimate is made from (the
/// layout is empty until GPUI lays it out). Call it each time the text element is built.
pub(crate) fn keep_shaped(key: impl Hash, layout: &TextLayout, text_len: usize) {
    let key = hash_of(key);
    let cost = text_len
        .saturating_mul(COST_PER_BYTE)
        .saturating_add(COST_PER_TEXT);
    HELD.with_borrow_mut(|held| {
        held.clock += 1;
        let entry = Entry {
            _layout: layout.clone(),
            cost,
            at: held.clock,
        };
        if let Some(old) = held.entries.insert(key, entry) {
            held.total -= old.cost;
        }
        held.total += cost;
        if held.total > BUDGET {
            held.evict_to(BUDGET - BUDGET / 4);
        }
    });
}

/// Records the fonts and sizes text is drawn with; when they differ from the ones the held
/// lines were shaped with, every held line is let go (GPUI would never find them again).
/// Cheap enough to call on every render of a view that keeps lines.
pub(crate) fn note_fonts(typography: &Typography) {
    let fonts = hash_of((
        &typography.ui_family,
        &typography.code_family,
        typography.ui_size.to_bits(),
        typography.code_size.to_bits(),
        typography.density,
    ));
    HELD.with_borrow_mut(|held| {
        if held.fonts != fonts {
            held.entries.clear();
            held.total = 0;
            held.fonts = fonts;
        }
    });
}

fn hash_of(key: impl Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    key.hash(&mut hasher);
    hasher.finish()
}

/// How many texts are held, their estimated bytes, and whether `key` is one of them.
#[cfg(test)]
fn held(key: impl Hash) -> (usize, usize, bool) {
    let key = hash_of(key);
    HELD.with_borrow(|held| {
        (
            held.entries.len(),
            held.total,
            held.entries.contains_key(&key),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a text of `len` bytes costs.
    fn cost(len: usize) -> usize {
        len * COST_PER_BYTE + COST_PER_TEXT
    }

    #[test]
    fn a_key_holds_one_layout_and_the_least_recent_go_past_the_budget() {
        note_fonts(&Typography::default());
        keep_shaped(("body", 0), &TextLayout::default(), 100);
        keep_shaped(("body", 0), &TextLayout::default(), 10);
        assert_eq!(
            held(("body", 0)),
            (1, cost(10), true),
            "the same key replaces"
        );

        // Texts of 64 KiB, about 2 MB each by the estimate.
        let len = 64 * 1024;
        let fit = (BUDGET - cost(10)) / cost(len);
        for block in 0..fit {
            keep_shaped(("other", block), &TextLayout::default(), len);
        }
        assert!(held(("body", 0)).2, "nothing went while the total fit");
        keep_shaped(("other", fit), &TextLayout::default(), len);
        let (count, total, first) = held(("body", 0));
        assert!(!first, "the least recent went first");
        assert!(
            total <= BUDGET - BUDGET / 4,
            "a quarter of the budget is free after an eviction: {total}"
        );
        assert!(
            count > fit / 2,
            "only the least recent went: {count} of {fit} held"
        );
        assert!(held(("other", fit)).2, "the most recent stays");
        assert!(held(("other", fit - 1)).2, "and the one before it");
    }

    #[test]
    fn other_fonts_let_every_held_line_go() {
        let typography = Typography::default();
        note_fonts(&typography);
        keep_shaped(("body", 1), &TextLayout::default(), 10);
        note_fonts(&typography);
        assert!(held(("body", 1)).2, "the same fonts keep the lines");
        note_fonts(&Typography {
            ui_size: typography.ui_size + 1.,
            ..typography
        });
        assert_eq!(held(("body", 1)), (0, 0, false), "a new size lets them go");
    }

    /// Density changes the code line height, which a shaped code line carries: lines shaped
    /// at another density are let go like lines shaped in another font.
    #[test]
    fn another_density_lets_every_held_line_go() {
        let typography = Typography::default();
        note_fonts(&typography);
        keep_shaped(("code", 1), &TextLayout::default(), 10);
        note_fonts(&Typography {
            density: lycoris_theme::Density::Compact,
            ..typography
        });
        assert_eq!(held(("code", 1)), (0, 0, false));
    }
}
