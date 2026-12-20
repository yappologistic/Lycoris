//! [`DiffStat`]: how much a change adds and removes, drawn the same way everywhere it
//! appears: pull request rows ("+46 −15"), the pull request header and the
//! History commit detail ("12 files +46 −15" and the five-square bar), and the rows of a
//! pull request's Commits tab.
//!
//! The counts use tabular figures, `success` and `danger`, a real minus sign, and leave out
//! an empty side ("+12", not "+12 −0"), like the diff headers ([`added_text`]). The bar
//! follows GitHub's convention so the picture reads the same as on the web: five squares,
//! one coloured square per changed line up to five, split between added and removed by
//! their share of the lines; the rest are neutral.
//!
//! [`added_text`]: crate::added_text

use gpui::{
    App, Hsla, IntoElement, ParentElement as _, RenderOnce, SharedString, Styled as _, Window, div,
    prelude::FluentBuilder as _,
};
use lycoris_theme::{ActiveTheme as _, Typography, metrics};

use crate::StyledExt as _;
use crate::numbers;

/// How many squares a diffstat bar has.
pub const DIFFSTAT_SQUARES: usize = 5;

/// One square of the bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffSquare {
    /// Stands for added lines.
    Added,
    /// Stands for removed lines.
    Removed,
    /// Uncoloured: the change is smaller than five lines.
    Neutral,
}

/// The bar for `added` and `removed` lines: added squares first, then removed, then
/// neutral. A side with any lines gets at least one square, so a one-line removal in a
/// thousand-line change still shows.
pub fn diffstat_squares(added: u64, removed: u64) -> [DiffSquare; DIFFSTAT_SQUARES] {
    let mut squares = [DiffSquare::Neutral; DIFFSTAT_SQUARES];
    let total = added.saturating_add(removed);
    if total == 0 {
        return squares;
    }
    // At most five, so the conversions below are exact.
    let coloured = total.min(DIFFSTAT_SQUARES as u64);
    // The added share of the coloured squares, rounded half up, in integers.
    let share = u128::from(added) * u128::from(coloured) * 2 + u128::from(total);
    let mut green = u64::try_from(share / (u128::from(total) * 2)).unwrap_or(coloured);
    if added > 0 {
        green = green.max(1);
    }
    if removed > 0 {
        green = green.min(coloured - 1);
    }
    let green = usize::try_from(green).unwrap_or(0);
    let coloured = usize::try_from(coloured).unwrap_or(0);
    for (index, square) in squares.iter_mut().enumerate().take(coloured) {
        *square = if index < green {
            DiffSquare::Added
        } else {
            DiffSquare::Removed
        };
    }
    squares
}

/// "1 file", "12 files", and "1204 files" or "1,204 files" as the user's number format has
/// it ([`count`](crate::count)).
pub fn files_text(files: u64, cx: &App) -> SharedString {
    if files == 1 {
        "1 file".into()
    } else {
        format!("{} files", numbers::count(files, cx)).into()
    }
}

/// The type size of a [`DiffStat`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DiffStatSize {
    /// `type.sm`, for the quiet second line of rows.
    #[default]
    Small,
    /// `type.md`, for headers.
    Medium,
}

/// "+46 −15", optionally after a file count and followed by the bar. The file count takes
/// its colour from the parent, so it reads as part of the line it sits in; the counts are
/// always `success` and `danger`. Nothing is drawn for an empty change unless a file count
/// is set.
#[derive(Debug, Clone, IntoElement)]
pub struct DiffStat {
    added: u64,
    removed: u64,
    files: Option<u64>,
    bar: bool,
    size: DiffStatSize,
}

impl DiffStat {
    /// The stat of `added` and `removed` lines, small, without a file count or bar.
    pub fn new(added: u64, removed: u64) -> Self {
        Self {
            added,
            removed,
            files: None,
            bar: false,
            size: DiffStatSize::Small,
        }
    }

    /// Puts "`files` files" before the counts.
    #[must_use]
    pub fn files(mut self, files: Option<u64>) -> Self {
        self.files = files;
        self
    }

    /// Draws the five-square bar after the counts.
    #[must_use]
    pub fn bar(mut self) -> Self {
        self.bar = true;
        self
    }

    /// Sets the type size.
    #[must_use]
    pub fn size(mut self, size: DiffStatSize) -> Self {
        self.size = size;
        self
    }
}

impl RenderOnce for DiffStat {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let style = match self.size {
            DiffStatSize::Small => theme.typography.sm(),
            DiffStatSize::Medium => theme.typography.md(),
        };
        let added = (self.added > 0).then(|| format!("+{}", numbers::count(self.added, cx)));
        let removed =
            (self.removed > 0).then(|| format!("\u{2212}{}", numbers::count(self.removed, cx)));
        let files = self.files.map(|files| files_text(files, cx));
        let count = |text: String, color: Hsla| div().text_color(color).child(text);
        let square = |color: Hsla| {
            div()
                .flex_none()
                .size(metrics::DIFFSTAT_SQUARE)
                .rounded(metrics::RADIUS_XS)
                .bg(color)
        };
        let bar = self.bar.then(|| {
            div().flex().flex_none().items_center().gap_0p5().children(
                diffstat_squares(self.added, self.removed).map(|kind| {
                    square(match kind {
                        DiffSquare::Added => colors.success,
                        DiffSquare::Removed => colors.danger,
                        DiffSquare::Neutral => colors.border_strong,
                    })
                }),
            )
        });
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .whitespace_nowrap()
            .type_style(style)
            .font_features(Typography::tabular_features())
            .when_some(files, |stat, files| stat.child(div().child(files)))
            .when_some(added, |stat, text| stat.child(count(text, colors.success)))
            .when_some(removed, |stat, text| stat.child(count(text, colors.danger)))
            .when_some(bar, gpui::ParentElement::child)
    }
}

#[cfg(test)]
mod tests {
    use super::DiffSquare::{Added as A, Neutral as N, Removed as R};
    use super::*;

    #[test]
    fn the_bar_splits_five_squares_by_the_share_of_added_lines() {
        assert_eq!(diffstat_squares(46, 15), [A, A, A, A, R]);
        assert_eq!(diffstat_squares(15, 46), [A, R, R, R, R]);
        assert_eq!(diffstat_squares(50, 50), [A, A, A, R, R], "a tie rounds up");
        assert_eq!(diffstat_squares(1200, 0), [A, A, A, A, A]);
        assert_eq!(diffstat_squares(0, 7), [R, R, R, R, R]);
    }

    #[test]
    fn small_changes_colour_one_square_per_line() {
        assert_eq!(diffstat_squares(0, 0), [N, N, N, N, N]);
        assert_eq!(diffstat_squares(1, 0), [A, N, N, N, N]);
        assert_eq!(diffstat_squares(2, 1), [A, A, R, N, N]);
        assert_eq!(diffstat_squares(0, 4), [R, R, R, R, N]);
    }

    #[test]
    fn a_side_with_lines_always_shows() {
        assert_eq!(diffstat_squares(1000, 1), [A, A, A, A, R]);
        assert_eq!(diffstat_squares(1, 1000), [A, R, R, R, R]);
        assert_eq!(diffstat_squares(u64::MAX, 1), [A, A, A, A, R]);
    }

    #[gpui::test]
    fn file_counts_read_as_words_in_the_users_number_format(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            assert_eq!(files_text(1, cx), "1 file");
            assert_eq!(files_text(0, cx), "0 files");
            assert_eq!(files_text(1204, cx), "1204 files");
            cx.set_global(crate::DigitGrouping(true));
            assert_eq!(files_text(1204, cx), "1,204 files");
            assert_eq!(files_text(1, cx), "1 file");
        });
    }
}
