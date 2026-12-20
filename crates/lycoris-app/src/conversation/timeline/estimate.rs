//! Estimated row heights, for the rows the list has not measured yet, so the scrollbar's
//! thumb is sized for the whole timeline from the first frame instead of growing (and
//! jumping) as rows are first drawn.
//!
//! GPUI's list takes one height hint for every row it has not measured, and a row without a
//! hint counts as 0 px. The hint the timeline gives is the mean of the estimates of the rows
//! being added: a card's frame plus its Markdown's lines (counted from the source at a
//! typical column width), the diff snippets of a review's inline comments, and a line for
//! each event. It only sizes the thumb: a row's real height replaces it when the row is
//! drawn, and a drag holds the list's height still (`ScrollbarOverlay`).
//!
//! The constants are derived from the row height so they follow the theme's metrics; they
//! are estimates, not layout.
//!
//! Threading: the UI thread.

use gpui::Pixels;
use lycoris_github::TimelineItem;
use lycoris_theme::metrics;

use super::Timeline;
use super::cards::SNIPPET_LINES;
use crate::conversation::rows::Row;

/// A card's frame without its body: header, padding and the gap to the next row.
fn card() -> Pixels {
    metrics::ROW_HEIGHT * 3.
}

/// One line of Markdown text, with paragraph spacing averaged in.
fn line() -> Pixels {
    metrics::ROW_HEIGHT * 0.75
}

/// Characters of Markdown source per drawn line at a typical column width.
const CHARS_PER_LINE: usize = 100;

/// The estimated height of `body`'s Markdown: each source line wraps at
/// [`CHARS_PER_LINE`], and a blank line (a paragraph break) counts as one.
#[expect(
    clippy::cast_precision_loss,
    reason = "a body's line count: far below f32's exact range"
)]
fn body(body: &str) -> Pixels {
    let lines: usize = body
        .lines()
        .map(|line| line.chars().count().div_ceil(CHARS_PER_LINE).max(1))
        .sum();
    line() * lines as f32
}

impl Timeline {
    /// The estimated height of `row` (module docs).
    #[expect(
        clippy::cast_precision_loss,
        reason = "snippet line and commit counts: small"
    )]
    fn estimated_height(&self, row: &Row) -> Pixels {
        let event = metrics::ROW_HEIGHT;
        match row {
            Row::Description => self
                .description
                .as_ref()
                .map_or(event, |description| card() + body(&description.body)),
            Row::Comment(item) => match self.items.get(*item) {
                Some(TimelineItem::Comment(comment)) => card() + body(&comment.body),
                _ => event,
            },
            Row::Review(item) => match self.items.get(*item) {
                Some(TimelineItem::Review(review)) => {
                    let comments = review.comments.iter().map(|comment| {
                        card() + body(&comment.body) + line() * SNIPPET_LINES as f32
                    });
                    comments.fold(card() + body(&review.body), |total, height| total + height)
                }
                _ => event,
            },
            Row::Commits(commits) => event * commits.len().max(1) as f32,
            Row::Event(_) | Row::Condensed(_) | Row::Collapsed { .. } => event,
        }
    }

    /// The height hint for the not yet measured `rows`: the mean of their estimates (the
    /// row height when there are none).
    #[expect(
        clippy::cast_precision_loss,
        reason = "a timeline's row count: far below f32's exact range"
    )]
    pub(super) fn height_hint(&self, rows: &[Row]) -> Pixels {
        if rows.is_empty() {
            return metrics::ROW_HEIGHT;
        }
        let total = rows.iter().fold(Pixels::ZERO, |total, row| {
            total + self.estimated_height(row)
        });
        total / rows.len() as f32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_lines_wrap_and_blank_lines_count_once() {
        assert_eq!(body(""), Pixels::ZERO);
        assert_eq!(body("one"), line());
        assert_eq!(body("one\n\ntwo"), line() * 3.);
        assert_eq!(body(&"x".repeat(CHARS_PER_LINE * 2 + 1)), line() * 3.);
    }
}
