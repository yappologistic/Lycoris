//! The type scale.

use std::sync::Arc;

use gpui::{FontFeatures, FontWeight, Pixels, SharedString, px};

use crate::Density;

/// One entry of the type scale: size, line height and weight.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TypeStyle {
    /// Font size.
    pub size: Pixels,
    /// Line height.
    pub line_height: Pixels,
    /// Font weight: 400, 500 or 600 only.
    pub weight: FontWeight,
}

/// The user's fonts and interface size, and the type scale derived from them.
///
/// The scale moves as a set when the interface size changes: `xs` is the base size − 2,
/// `sm` − 1, `md` the base, `lg` + 1, `xl` + 3 and `xxl` + 7. Line heights keep the ratios
/// they have at the default size of 13 and are rounded to an even number of pixels.
#[derive(Clone, Debug, PartialEq)]
pub struct Typography {
    /// Interface font family.
    pub ui_family: SharedString,
    /// Code font family.
    pub code_family: SharedString,
    /// Interface base size (`type.md`), 12–16, default 13.
    pub ui_size: f32,
    /// Code size (`code.md`), default 12.5.
    pub code_size: f32,
    /// The row density in force. Of the type scale it changes only the diff line height
    /// ([`Self::code_md`]); the row sizes that follow it are read through `Theme`'s
    /// accessors (`Theme::list_row_height` and the rest).
    pub density: Density,
}

impl Default for Typography {
    fn default() -> Self {
        Self {
            ui_family: lycoris_assets::UI_FONT_FAMILY.into(),
            code_family: lycoris_assets::CODE_FONT_FAMILY.into(),
            ui_size: 13.0,
            code_size: 12.5,
            density: Density::Default,
        }
    }
}

impl Typography {
    /// Keycaps, ref chips: 11/14, weight 500 at the default size.
    pub fn xs(&self) -> TypeStyle {
        self.scaled(-2.0, 14.0, FontWeight::MEDIUM)
    }

    /// Metadata, counts, status bar, hints: 12/16.
    pub fn sm(&self) -> TypeStyle {
        self.scaled(-1.0, 16.0, FontWeight::NORMAL)
    }

    /// Small buttons, sidebar group labels, state chips: 12/16, weight 500.
    pub fn sm_medium(&self) -> TypeStyle {
        self.scaled(-1.0, 16.0, FontWeight::MEDIUM)
    }

    /// The default: rows, menus, fields, dialogs: 13/18.
    pub fn md(&self) -> TypeStyle {
        self.scaled(0.0, 18.0, FontWeight::NORMAL)
    }

    /// Buttons, tabs, step titles: 13/18, weight 500.
    pub fn md_medium(&self) -> TypeStyle {
        self.scaled(0.0, 18.0, FontWeight::MEDIUM)
    }

    /// Panel, popover and dialog titles: 14/18, weight 600.
    pub fn lg(&self) -> TypeStyle {
        self.scaled(1.0, 18.0, FontWeight::SEMIBOLD)
    }

    /// Headings inside Markdown bodies (levels 1 and 2): 15/20, weight 600. Comments read like
    /// documents, so their largest heading stays this small; lower levels use
    /// [`Self::lg`] and [`Self::md_medium`].
    pub fn md_heading(&self) -> TypeStyle {
        self.scaled(2.0, 20.0, FontWeight::SEMIBOLD)
    }

    /// Commit summary in commit detail: 16/22, weight 600.
    pub fn xl(&self) -> TypeStyle {
        self.scaled(3.0, 22.0, FontWeight::SEMIBOLD)
    }

    /// Page titles: 20/26, weight 600.
    pub fn xxl(&self) -> TypeStyle {
        self.scaled(7.0, 26.0, FontWeight::SEMIBOLD)
    }

    /// Diff and file viewer lines: the code size, line height = round(size × the density's
    /// factor): × 1.6 at the default density (20 at the default size), × 1.45 compact (18),
    /// × 1.75 comfortable (22).
    pub fn code_md(&self) -> TypeStyle {
        TypeStyle {
            size: px(self.code_size),
            line_height: px((self.code_size * self.density.diff_line_factor()).round()),
            weight: FontWeight::NORMAL,
        }
    }

    /// Line numbers beside diff and file viewer lines: one pixel smaller than the code, on
    /// the code's line height so both sit on the same baseline grid.
    pub fn code_line_number(&self) -> TypeStyle {
        TypeStyle {
            size: px(self.code_size - 1.0),
            ..self.code_md()
        }
    }

    /// SHAs, branch names, inline code: 12/16 at the default size, scaling with the
    /// interface size because it sits inline with interface text.
    pub fn code_sm(&self) -> TypeStyle {
        self.scaled(-1.0, 16.0, FontWeight::NORMAL)
    }

    /// The first-level heading of a Markdown document: twice the base size with a line
    /// height of 1.25, weight 600 (26/32 at the default size), as GitHub draws an `h1` at
    /// 2em. Unlike the steps above it scales in proportion to the base size, like GitHub's
    /// `em`.
    pub fn md_title(&self) -> TypeStyle {
        let size = self.ui_size * 2.0;
        TypeStyle {
            size: px(size),
            line_height: px((size * 1.25 / 2.0).round() * 2.0),
            weight: FontWeight::SEMIBOLD,
        }
    }

    /// OpenType features for interface text: kerning, contextual alternates and `cv05`
    /// (lowercase l with a tail, to tell it apart from I and 1).
    pub fn ui_features() -> FontFeatures {
        FontFeatures(Arc::new(vec![
            ("kern".into(), 1),
            ("calt".into(), 1),
            ("cv05".into(), 1),
        ]))
    }

    /// OpenType features for the code font wherever it shows code (diffs, the file viewer,
    /// code blocks and inline code in Markdown): contextual alternates, which carry the
    /// font's ligatures, only when the user turned ligatures on. Off by default, so code
    /// reads character for character.
    pub fn code_features(ligatures: bool) -> FontFeatures {
        FontFeatures(Arc::new(vec![("calt".into(), u32::from(ligatures))]))
    }

    /// Adds tabular figures, for counts, times and line numbers.
    pub fn tabular_features() -> FontFeatures {
        FontFeatures(Arc::new(vec![
            ("kern".into(), 1),
            ("calt".into(), 1),
            ("cv05".into(), 1),
            ("tnum".into(), 1),
        ]))
    }

    fn scaled(&self, offset: f32, line_height_at_default: f32, weight: FontWeight) -> TypeStyle {
        const DEFAULT_SIZE: f32 = 13.0;
        let size = self.ui_size + offset;
        let ratio = line_height_at_default / (DEFAULT_SIZE + offset);
        let line_height = (size * ratio / 2.0).round() * 2.0;
        TypeStyle {
            size: px(size),
            line_height: px(line_height),
            weight,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[track_caller]
    fn check(style: TypeStyle, size: f32, line_height: f32) {
        assert_eq!((style.size, style.line_height), (px(size), px(line_height)));
    }

    #[test]
    fn default_size_reproduces_the_design_table() {
        let t = Typography::default();
        check(t.xs(), 11.0, 14.0);
        check(t.sm(), 12.0, 16.0);
        check(t.md(), 13.0, 18.0);
        check(t.lg(), 14.0, 18.0);
        check(t.md_heading(), 15.0, 20.0);
        check(t.xl(), 16.0, 22.0);
        check(t.xxl(), 20.0, 26.0);
        check(t.code_md(), 12.5, 20.0);
        check(t.code_line_number(), 11.5, 20.0);
    }

    #[test]
    fn scale_moves_as_a_set_with_even_line_heights() {
        let t = Typography {
            ui_size: 15.0,
            ..Typography::default()
        };
        check(t.xs(), 13.0, 16.0);
        check(t.md(), 15.0, 20.0);
        check(t.md_heading(), 17.0, 22.0);
        check(t.xxl(), 22.0, 28.0);
        for style in [
            t.xs(),
            t.sm(),
            t.md(),
            t.lg(),
            t.md_heading(),
            t.xl(),
            t.xxl(),
        ] {
            assert_eq!(f32::from(style.line_height) % 2.0, 0.0, "{style:?}");
        }
    }

    #[test]
    fn the_markdown_title_is_twice_the_base_size() {
        check(Typography::default().md_title(), 26.0, 32.0);
        let large = Typography {
            ui_size: 15.0,
            ..Typography::default()
        };
        check(large.md_title(), 30.0, 38.0);
        assert_eq!(large.md_title().weight, FontWeight::SEMIBOLD);
    }
}
