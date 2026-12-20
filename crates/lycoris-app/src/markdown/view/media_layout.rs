//! Where images sit among text, laid out as GitHub's CSS lays them out: rows of images on
//! lines of their own, and tables that hold images.
//!
//! # Lines ([`ViewLine`])
//!
//! GitHub draws an image inline, on the text's baseline, so images on a line of their own
//! (`<a><img></a> <a><img></a><br>Caption`) stand side by side, bottoms aligned, and wrap
//! when the column is too narrow; a `<br>` starts a new line. The view draws such a line as
//! a row of images ([`Draw::image_row`]) and the other lines as text, one under the other.
//!
//! # Tables with images ([`Draw::media_table`])
//!
//! GitHub's table is `width: max-content; max-width: 100%`, laid out by the browser's
//! automatic table layout, and its images are `max-width: 100%`: an image counts at its
//! own width towards how wide its column wants to be, but nothing towards how narrow the
//! column may get, because it shrinks with its cell. So a column of screenshots takes most
//! of a narrow table and a column of labels keeps its words whole.
//!
//! The view measures each column the same way before layout ([`Measure`]): the widest line
//! of its text or row of images at full size (`max`), and its widest word (`min`). The table
//! is never wider than the sum of the `max`es, and each column gets its `min` plus a share
//! of the rest in proportion to `max - min`, which is what the browser's algorithm gives
//! when the table is narrower than its content (CSS 2.1 §17.5.2.2, as Chromium implements
//! it). Each row is a flex row with those bases and weights, so the columns line up without
//! a grid and every cell is as tall as its row, its content centred as `vertical-align:
//! middle` centres it.
//!
//! An image's `max` is the width it will be drawn at when that is known before it loads
//! (its `width` attribute, or a size it had before), so the columns do not move when it
//! lands; an image of unknown size counts as its loading box until then, as in a browser.
//!
//! Deliberate difference: a table whose words alone are wider than the column squeezes its
//! columns instead of scrolling sideways (text tables still scroll, `scroll_x`).

use gpui::{
    AnyElement, Div, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _, Pixels,
    Rems, SharedString, Stateful, Styled as _, TextStyle, Window, div, prelude::FluentBuilder as _,
    rems,
};
use lycoris_markdown::Alignment;
use lycoris_theme::{TypeStyle, metrics};
use lycoris_ui::StyledExt as _;

use super::media::{self, natural_size};
use super::{Draw, Shown};
use crate::markdown::images::ImageState;
use crate::markdown::model::{RichText, ViewCell, ViewImage, ViewLine, ViewTable};

/// A table cell's horizontal padding on each side (GitHub: 13 px).
const CELL_PADDING_X: Rems = rems(0.75);

/// The space between images side by side: about a space of the text, as between inline
/// images in a browser.
const IMAGE_GAP: Rems = rems(0.25);

/// Whether `table` holds images on a line of their own somewhere, which lays it out as
/// [`Draw::media_table`] does; a table of text (badges inside lines included) keeps the
/// text layout.
pub(super) fn has_media(table: &ViewTable) -> bool {
    table
        .header
        .iter()
        .chain(table.rows.iter().flatten())
        .any(|cell| matches!(cell, ViewCell::Images(_) | ViewCell::Lines(_)))
}

/// How wide a cell's content wants to be ([module docs](self)), padding excluded.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Measure {
    /// The widest word: the narrowest the content gets without breaking a word.
    min: Pixels,
    /// The widest line, unbroken.
    max: Pixels,
}

impl Measure {
    fn widest(self, other: Self) -> Self {
        Self {
            min: self.min.max(other.min),
            max: self.max.max(other.max),
        }
    }
}

/// The share of the table's width each column gets: a flex basis (its `min`) and a grow
/// weight (`max - min`), with the table's widest width, the sum of the `max`es. Columns
/// with nothing to grow share any width left equally (only reachable when every column is
/// at its widest, where there is none).
fn column_shares(columns: &[Measure]) -> (Vec<(Pixels, f32)>, Pixels) {
    let widest = columns
        .iter()
        .fold(Pixels::ZERO, |sum, column| sum + column.max);
    let shares = columns
        .iter()
        .map(|column| {
            let grow = (column.max - column.min).max(Pixels::ZERO).as_f32();
            (column.min, grow)
        })
        .collect();
    (shares, widest)
}

impl Draw {
    /// Lines of a paragraph or cell split at their `<br>`s: rows of images and text, one
    /// under the other.
    pub(super) fn lines(&self, lines: &[ViewLine], alignment: Alignment) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .gap_1()
            .min_w_0()
            .children(lines.iter().map(|line| {
                match line {
                    ViewLine::Images(images) => {
                        self.image_row(images, alignment).into_any_element()
                    }
                    ViewLine::Text(text) => div()
                        .min_w_0()
                        .child(self.rich_text("line", text))
                        .into_any_element(),
                }
            }))
            .into_any_element()
    }

    /// A row of images as one line of a browser lays them out: side by side a space apart,
    /// bottoms aligned on the line, wrapping onto the next row when the column is too
    /// narrow. Each draws as `media` draws it.
    pub(super) fn image_row(&self, images: &[ViewImage], alignment: Alignment) -> Div {
        let style = self.media_style();
        div()
            .flex()
            .flex_wrap()
            .items_end()
            .gap(IMAGE_GAP)
            .min_w_0()
            .map(|row| match alignment {
                Alignment::Center => row.justify_center(),
                Alignment::Right => row.justify_end(),
                Alignment::None | Alignment::Left => row,
            })
            .children(images.iter().map(|image| {
                let shown = self.shown(image);
                media::block_image(image, shown, self.state_key("image"), &style)
            }))
    }

    /// What can be drawn for `image` now.
    fn shown(&self, image: &ViewImage) -> Shown {
        self.states
            .get(image.key())
            .cloned()
            .unwrap_or_else(Shown::failed)
    }

    /// A table holding images, its columns shared out as GitHub's browser shares them
    /// ([module docs](self)); text in `type.sm`, hairlines under every row.
    pub(super) fn media_table(&self, table: &ViewTable, window: &mut Window) -> AnyElement {
        let count = table.alignments.len().max(1);
        let padding = CELL_PADDING_X.to_pixels(window.rem_size()) * 2.;
        let rows = std::iter::once((&table.header, true))
            .filter(|(header, _)| !header.is_empty())
            .chain(table.rows.iter().map(|row| (row, false)));
        let mut columns = vec![Measure::default(); count];
        for (row, header) in rows.clone() {
            let type_style = self.cell_style(header);
            for (column, cell) in columns.iter_mut().zip(row.iter()) {
                let content = self.measure_cell(cell, type_style, window);
                *column = column.widest(Measure {
                    min: content.min + padding,
                    max: content.max + padding,
                });
            }
        }
        let (shares, widest) = column_shares(&columns);
        let empty = ViewCell::Text(RichText::default());
        let mut index = 0;
        let rows: Vec<AnyElement> = rows
            .map(|(row, header)| {
                // A row short of cells (an HTML table) gets empty ones, so its columns
                // line up with the others'.
                let cells = shares.iter().enumerate().map(|(column, &(basis, grow))| {
                    index += 1;
                    let cell = row.get(column).unwrap_or(&empty);
                    self.media_cell(index, cell, table, column, header)
                        .flex_basis(basis)
                        .flex_grow(grow)
                });
                div().flex().w_full().children(cells).into_any_element()
            })
            .collect();
        div()
            .flex()
            .flex_col()
            .w_full()
            .max_w(widest)
            .children(rows)
            .into_any_element()
    }

    /// The type style of a header cell (`header`) or a body cell.
    fn cell_style(&self, header: bool) -> TypeStyle {
        if header {
            self.typography.sm_medium()
        } else {
            self.typography.sm()
        }
    }

    /// One cell of a media table: padded, a hairline under it, its content centred
    /// vertically in its row and aligned as its column asks.
    fn media_cell(
        &self,
        index: usize,
        cell: &ViewCell,
        table: &ViewTable,
        column: usize,
        header: bool,
    ) -> Stateful<Div> {
        let alignment = table
            .alignments
            .get(column)
            .copied()
            .unwrap_or(Alignment::None);
        let content = match cell {
            ViewCell::Text(text) => self.rich_text("text", text),
            ViewCell::Images(images) => self.image_row(images, alignment).into_any_element(),
            ViewCell::Lines(lines) => self.lines(lines, alignment),
        };
        div()
            .id(index)
            .flex()
            .flex_col()
            .justify_center()
            .min_w_0()
            .flex_shrink_1()
            .px(CELL_PADDING_X)
            .py_1p5()
            .border_b_1()
            .border_color(self.colors.border_subtle)
            .map(|cell| match alignment {
                Alignment::None | Alignment::Left => cell,
                Alignment::Center => cell.text_center(),
                Alignment::Right => cell.text_right(),
            })
            .type_style(self.cell_style(header))
            .when(header, |cell| cell.text_color(self.colors.text_secondary))
            .child(content)
    }

    /// How wide `cell`'s content wants to be in `type_style` ([`Measure`]).
    fn measure_cell(&self, cell: &ViewCell, type_style: TypeStyle, window: &mut Window) -> Measure {
        match cell {
            ViewCell::Text(text) => self.measure_text(text, type_style, window),
            ViewCell::Images(images) => self.measure_row(images, window),
            ViewCell::Lines(lines) => lines.iter().fold(Measure::default(), |widest, line| {
                widest.widest(match line {
                    ViewLine::Images(images) => self.measure_row(images, window),
                    ViewLine::Text(text) => self.measure_text(text, type_style, window),
                })
            }),
        }
    }

    /// A text's widest line and widest word, shaped in the interface font at `type_style`
    /// (inline code and images inside lines are measured as the text they hold: close
    /// enough to share out columns).
    fn measure_text(&self, text: &RichText, type_style: TypeStyle, window: &mut Window) -> Measure {
        measure_words(
            &text.text,
            &self.typography.ui_family,
            type_style.size,
            type_style.weight,
            window,
        )
    }

    /// A row of images at full size: their widths and the spaces between them (`max`).
    /// Images shrink with their cell, so they need no width of their own (`min` zero).
    fn measure_row(&self, images: &[ViewImage], window: &mut Window) -> Measure {
        let gap = IMAGE_GAP.to_pixels(window.rem_size());
        let widths = images
            .iter()
            .map(|image| self.drawn_width(image, window))
            .fold((Pixels::ZERO, 0_usize), |(sum, n), width| {
                (sum + width, n + 1)
            });
        #[expect(
            clippy::cast_precision_loss,
            reason = "a row holds far fewer images than f32 counts exactly"
        )]
        let gaps = gap * widths.1.saturating_sub(1) as f32;
        Measure {
            min: Pixels::ZERO,
            max: widths.0 + gaps,
        }
    }

    /// The width `image` is drawn at when nothing narrows it: its size when known (its
    /// attributes, its pixels, or a size it had before), else its loading box or failed
    /// card, which hold its alt text.
    fn drawn_width(&self, image: &ViewImage, window: &mut Window) -> Pixels {
        let shown = self.shown(image);
        let known = match &shown.state {
            ImageState::Ready(picture) => {
                natural_size(image.width, image.height, Some(picture.size)).map(|size| size.width)
            }
            ImageState::Loading => media::loading_width(image, shown.reserved),
            ImageState::Failed => None,
        };
        if let Some(width) = known {
            return width;
        }
        let style = self.typography.sm();
        let width_of = |text: &str, window: &mut Window| {
            measure_words(
                text,
                &self.typography.ui_family,
                style.size,
                style.weight,
                window,
            )
            .max
        };
        let padding = media::BOX_PADDING_X.to_pixels(window.rem_size()) * 2.;
        let alt = width_of(&image.alt, window) + padding;
        match (&shown.state, &image.link) {
            // The failed card's icon and "Open on GitHub" come with the alt text.
            (ImageState::Failed, Some(link)) => {
                let gaps = media::CARD_GAP.to_pixels(window.rem_size()) * 2.;
                alt + metrics::ICON_MD
                    + gaps
                    + width_of(media::open_label(link, self.rendered.host()), window)
            }
            (ImageState::Failed, None) => {
                alt + metrics::ICON_MD + media::CARD_GAP.to_pixels(window.rem_size())
            }
            (ImageState::Ready(_) | ImageState::Loading, _) => alt,
        }
    }
}

/// The widest line and the widest word of `text` (lines split at `\n`, words at
/// whitespace), shaped in `family` at `size` and `weight`.
fn measure_words(
    text: &str,
    family: &SharedString,
    size: Pixels,
    weight: FontWeight,
    window: &mut Window,
) -> Measure {
    let style = TextStyle {
        font_family: family.clone(),
        font_weight: weight,
        ..TextStyle::default()
    };
    let mut measure = Measure::default();
    for line in text.split('\n') {
        if line.trim().is_empty() {
            continue;
        }
        let line = SharedString::from(line.to_owned());
        let runs = [style.to_run(line.len())];
        let shaped = window
            .text_system()
            .shape_line(line.clone(), size, &runs, None);
        measure.max = measure.max.max(shaped.width());
        let mut start = None;
        for (at, c) in line.char_indices().chain([(line.len(), ' ')]) {
            match (start, c.is_whitespace()) {
                (None, false) => start = Some(at),
                (Some(from), true) => {
                    let word = shaped.x_for_index(at) - shaped.x_for_index(from);
                    measure.min = measure.min.max(word);
                    start = None;
                }
                _ => {}
            }
        }
    }
    // Whole pixels: a line measured a hair short of its glyphs would wrap its last word.
    Measure {
        min: measure.min.min(measure.max).ceil(),
        max: measure.max.ceil(),
    }
}

#[cfg(test)]
mod tests {
    use gpui::px;

    use super::*;

    /// T3 Code #49564's body table at GitHub's 782 px: its label column, the "Before"
    /// column (a 1280 px screenshot) and the "After" column (a long caption) come out as
    /// GitHub's browser draws them (about 107, 430 and 243 px), not in equal thirds.
    #[test]
    fn columns_share_the_width_as_a_browser_shares_a_table() {
        let columns = [
            Measure {
                min: px(86.),
                max: px(161.),
            },
            Measure {
                min: px(156.),
                max: px(1306.),
            },
            Measure {
                min: px(106.),
                max: px(726.),
            },
        ];
        let (shares, widest) = column_shares(&columns);
        assert_eq!(widest, px(2193.));
        let available = 782.;
        let free = available - shares.iter().map(|(basis, _)| basis.as_f32()).sum::<f32>();
        let weights: f32 = shares.iter().map(|(_, grow)| grow).sum();
        let widths: Vec<f32> = shares
            .iter()
            .map(|(basis, grow)| basis.as_f32() + free * grow / weights)
            .collect();
        for (got, github) in widths.iter().zip([107., 430., 243.]) {
            assert!(
                (got - github).abs() < 12.,
                "{widths:?} against GitHub's 107, 430, 243"
            );
        }
    }

    #[test]
    fn a_column_at_its_widest_takes_no_more() {
        let (shares, widest) = column_shares(&[
            Measure {
                min: px(40.),
                max: px(40.),
            },
            Measure {
                min: Pixels::ZERO,
                max: px(300.),
            },
        ]);
        assert_eq!(widest, px(340.));
        assert_eq!(shares, vec![(px(40.), 0.), (Pixels::ZERO, 300.)]);
    }
}
