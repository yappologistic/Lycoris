//! Row density: how tall list rows, commit rows, panel headers and diff lines are.
//!
//! Three steps, as in the design's table. Only the sizes listed here change; the title bar,
//! the status bar, controls and the type scale are the same at every density. The values at
//! [`Density::Default`] are the `metrics` constants of the same name
//! ([`metrics::ROW_HEIGHT`], [`metrics::HISTORY_ROW_HEIGHT`], [`metrics::ROW_HEIGHT_TWO_LINE`],
//! [`metrics::PANEL_HEADER_HEIGHT`], [`metrics::ROW_TEXT_INSET`], [`metrics::ROW_PADDING`]); a test
//! holds them equal.
//!
//! The density in force lives in [`Typography::density`](crate::Typography), because the
//! diff line height ([`Typography::code_md`](crate::Typography::code_md)) is part of the
//! type scale; views read the row sizes through [`Theme`](crate::Theme)'s accessors
//! (`cx.theme().list_row_height()`), never from the constants, so a change of the setting
//! redraws them at the new size in one frame.

use gpui::{Pixels, px};

use crate::metrics;

/// How much room rows take: Settings → Appearance → Density.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Density {
    /// More rows on screen: 24 px list rows, diff lines at 1.45 × the code size.
    Compact,
    /// The designed density: 28 px list rows, diff lines at 1.6 ×.
    #[default]
    Default,
    /// More air: 32 px list rows, diff lines at 1.75 ×.
    Comfortable,
}

impl Density {
    /// Every density, tightest first (the order of the Settings control).
    pub const ALL: [Self; 3] = [Self::Compact, Self::Default, Self::Comfortable];

    /// Height of a one-line list row: files, navigation, branches, menus.
    pub const fn list_row_height(self) -> Pixels {
        match self {
            Self::Compact => px(24.),
            Self::Default => metrics::ROW_HEIGHT,
            Self::Comfortable => px(32.),
        }
    }

    /// Height of a commit row in History.
    pub const fn commit_row_height(self) -> Pixels {
        match self {
            Self::Compact => px(28.),
            Self::Default => metrics::HISTORY_ROW_HEIGHT,
            Self::Comfortable => px(36.),
        }
    }

    /// Height of a two-line list row: stashes, pull requests, issues, notifications.
    pub const fn two_line_row_height(self) -> Pixels {
        match self {
            Self::Compact => px(48.),
            Self::Default => metrics::ROW_HEIGHT_TWO_LINE,
            Self::Comfortable => px(64.),
        }
    }

    /// Height of a panel header.
    pub const fn panel_header_height(self) -> Pixels {
        match self {
            Self::Compact => px(40.),
            Self::Default => metrics::PANEL_HEADER_HEIGHT,
            Self::Comfortable => px(48.),
        }
    }

    /// Distance from a list's edge to its rows' text. Only Compact tightens it.
    pub const fn row_text_inset(self) -> Pixels {
        match self {
            Self::Compact => px(12.),
            Self::Default | Self::Comfortable => metrics::ROW_TEXT_INSET,
        }
    }

    /// Horizontal padding inside a list row's fill: the text inset less the 8 px a list keeps
    /// between its edge and its rows' fills (4 when compact, else 8).
    pub const fn row_padding(self) -> Pixels {
        match self {
            Self::Compact => px(4.),
            Self::Default | Self::Comfortable => metrics::ROW_PADDING,
        }
    }

    /// A diff or file viewer line's height as a multiple of the code size, before rounding
    /// to whole pixels ([`Typography::code_md`](crate::Typography::code_md)).
    pub const fn diff_line_factor(self) -> f32 {
        match self {
            Self::Compact => 1.45,
            Self::Default => 1.6,
            Self::Comfortable => 1.75,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Theme, Typography};

    /// The design's table, row by row.
    #[test]
    fn each_density_has_the_designed_sizes() {
        let table = Density::ALL.map(|density| {
            [
                density.list_row_height(),
                density.commit_row_height(),
                density.two_line_row_height(),
                density.panel_header_height(),
                density.row_text_inset(),
            ]
            .map(f32::from)
        });
        assert_eq!(
            table,
            [
                [24., 28., 48., 40., 12.],
                [28., 32., 56., 44., 16.],
                [32., 36., 64., 48., 16.],
            ]
        );
    }

    #[test]
    fn the_metrics_constants_are_the_default_density() {
        let default = Density::default();
        assert_eq!(default, Density::Default);
        assert_eq!(default.list_row_height(), metrics::ROW_HEIGHT);
        assert_eq!(default.commit_row_height(), metrics::HISTORY_ROW_HEIGHT);
        assert_eq!(default.two_line_row_height(), metrics::ROW_HEIGHT_TWO_LINE);
        assert_eq!(default.panel_header_height(), metrics::PANEL_HEADER_HEIGHT);
        assert_eq!(default.row_text_inset(), metrics::ROW_TEXT_INSET);
        assert_eq!(default.row_padding(), metrics::ROW_PADDING);
    }

    /// A list keeps 8 px between its edge and its rows' fills at every density; the row's
    /// own padding makes up the rest of the text inset.
    #[test]
    fn the_row_padding_is_the_text_inset_less_the_lists_own() {
        for density in Density::ALL {
            assert_eq!(density.row_text_inset() - density.row_padding(), px(8.));
        }
    }

    /// 18, 20 and 22 px at the default code size of 12.5, as the design lists them.
    #[test]
    fn diff_lines_follow_the_density() {
        let line_height = |density| {
            let typography = Typography {
                density,
                ..Typography::default()
            };
            (
                f32::from(typography.code_md().line_height),
                f32::from(typography.code_line_number().line_height),
            )
        };
        assert_eq!(line_height(Density::Compact), (18., 18.));
        assert_eq!(line_height(Density::Default), (20., 20.));
        assert_eq!(line_height(Density::Comfortable), (22., 22.));
    }

    /// Type and code size never move with density: only the line height does.
    #[test]
    fn density_changes_no_type_size() {
        let default = Typography::default();
        for density in Density::ALL {
            let typography = Typography {
                density,
                ..Typography::default()
            };
            assert_eq!(typography.md(), default.md());
            assert_eq!(typography.sm(), default.sm());
            assert_eq!(typography.code_sm(), default.code_sm());
            assert_eq!(typography.code_md().size, default.code_md().size);
        }
    }

    #[test]
    fn the_theme_reads_its_typographys_density() {
        let mut theme = Theme::new(crate::Appearance::Dark);
        assert_eq!(theme.density(), Density::Default);
        assert_eq!(theme.list_row_height(), metrics::ROW_HEIGHT);
        theme.typography.density = Density::Compact;
        assert_eq!(theme.density(), Density::Compact);
        assert_eq!(
            [
                theme.list_row_height(),
                theme.commit_row_height(),
                theme.two_line_row_height(),
                theme.panel_header_height(),
                theme.row_text_inset(),
            ]
            .map(f32::from),
            [24., 28., 48., 40., 12.]
        );
    }
}
