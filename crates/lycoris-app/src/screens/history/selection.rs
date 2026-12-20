//! The commit list's selection: one contiguous run of rows (Shift+↑/↓ extends a
//! contiguous selection), described by the row it started from and the row the cursor is on.

use std::ops::RangeInclusive;

/// A contiguous run of selected rows. The *cursor* is the row the keyboard moves and the
/// detail shows; the *anchor* is where the run started. Both are row indices of the list as
/// shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Selection {
    anchor: usize,
    cursor: usize,
}

impl Selection {
    /// Only `row` is selected.
    pub(crate) fn single(row: usize) -> Self {
        Self {
            anchor: row,
            cursor: row,
        }
    }

    /// The row the cursor is on.
    pub(crate) fn cursor(self) -> usize {
        self.cursor
    }

    /// The selected rows, top first.
    pub(crate) fn rows(self) -> RangeInclusive<usize> {
        self.anchor.min(self.cursor)..=self.anchor.max(self.cursor)
    }

    /// How many rows are selected.
    pub(crate) fn len(self) -> usize {
        self.anchor.abs_diff(self.cursor) + 1
    }

    /// Whether `row` is selected.
    pub(crate) fn contains(self, row: usize) -> bool {
        self.rows().contains(&row)
    }

    /// Moves the cursor to `row`, keeping the anchor: the run now spans both.
    #[must_use]
    pub(crate) fn extend_to(self, row: usize) -> Self {
        Self {
            anchor: self.anchor,
            cursor: row,
        }
    }

    /// The same selection in a list of `count` rows, cut to fit; `None` when the list is
    /// empty.
    pub(crate) fn clamp(self, count: usize) -> Option<Self> {
        let last = count.checked_sub(1)?;
        Some(Self {
            anchor: self.anchor.min(last),
            cursor: self.cursor.min(last),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extending_keeps_the_anchor_on_either_side() {
        let selection = Selection::single(5).extend_to(7);
        assert_eq!(selection.rows(), 5..=7);
        assert_eq!(selection.len(), 3);
        assert_eq!(selection.cursor(), 7);
        // Extending back past the anchor flips the run to the other side of it.
        let flipped = selection.extend_to(3);
        assert_eq!(flipped.rows(), 3..=5);
        assert!(flipped.contains(4) && !flipped.contains(6));
        assert_eq!(Selection::single(2).len(), 1);
    }

    #[test]
    fn clamping_cuts_the_run_to_the_list() {
        let selection = Selection::single(2).extend_to(9);
        assert_eq!(selection.clamp(5).map(Selection::rows), Some(2..=4));
        assert_eq!(selection.clamp(0), None);
    }
}
