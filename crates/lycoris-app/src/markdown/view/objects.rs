//! Inline objects inside a line of text: inline math, superscript or subscript text, and
//! images about as tall as the line (badges, icons).
//!
//! A GPUI text run has one font size and nothing can sit inside a `StyledText`, so an object
//! holds its place with spacing: [`expand`] measures the object and replaces its
//! placeholder character with figure spaces and narrow no-break spaces about as wide (both
//! are non-breaking, so an object never wraps apart from the word it touches, as in
//! `$x$,`). After the text is laid out, [`paint`] finds where that spacing landed and draws
//! the object there: math on the line's baseline, scripts raised or lowered, images centred
//! on the line. An image that has not loaded, or is much taller than the line, keeps its alt
//! text instead (as a link), so nothing overlaps the lines around it.

use std::collections::HashMap;
use std::sync::Arc;

use gpui::{
    App, Bounds, Corners, Hsla, Pixels, RenderImage, ShapedLine, SharedString, Size, TextAlign,
    TextLayout, TextStyle, TransformationMatrix, Window, point, size,
};
use lycoris_markdown::math::MathImage;

use super::media::{fit_within, natural_size};
use crate::markdown::images::Picture;
use crate::markdown::model::{ObjectKind, RichText, ViewImage};

/// Inline and display math draw this much larger than the text, as `MathJax`'s matching of
/// the text's x-height does on GitHub.
const MATH_SCALE: f32 = 1.15;

/// The largest inline formula drawn, in em of the text: wider or taller math draws smaller
/// (a hostile `\rule{1em}{100em}` would otherwise paint over a hundred lines). The parser
/// already refuses math beyond `lycoris_markdown::math::MAX_WIDTH_EM` and `MAX_HEIGHT_EM`.
const INLINE_MATH_MAX: (f32, f32) = (128.0, 8.0);

/// The largest display formula drawn, in em of the text, as [`INLINE_MATH_MAX`]: about
/// 2,000 by 500 pixels of 16-pixel text, the most a single canvas is asked to rasterize.
pub(super) const DISPLAY_MATH_MAX: (f32, f32) = (128.0, 32.0);

/// The most spaces that hold one object's place (a few thousand pixels): spacing is text,
/// and an absurd width must not become megabytes of it.
const MAX_SPACES: usize = 512;

/// The widest image drawn inside a line, in line heights; a wider one keeps its alt text.
/// Its HTML `width` can ask for anything.
const INLINE_IMAGE_MAX_WIDTH_LINES: f32 = 48.0;

/// Superscript and subscript text size, relative to the text.
const SCRIPT_SCALE: f32 = 0.75;

/// The tallest image drawn inside a line, in line heights; a taller one keeps its alt text.
const INLINE_IMAGE_MAX_LINES: f32 = 1.5;

/// A figure space: non-breaking, as wide as a digit.
const FIGURE_SPACE: char = '\u{2007}';

/// A narrow no-break space, for the remainder.
const NARROW_SPACE: char = '\u{202F}';

/// A text with its objects' placeholders widened to the objects' widths.
pub(super) struct Expanded {
    pub(super) text: SharedString,
    /// Each object's byte offset in the original text and in the expanded one, and the
    /// change in length its spacing caused, in order.
    shifts: Vec<(usize, isize)>,
    pub(super) placed: Vec<Placed>,
}

impl Expanded {
    /// Where the original text's byte `offset` ended up.
    pub(super) fn map(&self, offset: usize) -> usize {
        let shift: isize = self
            .shifts
            .iter()
            .take_while(|(at, _)| *at < offset)
            .map(|(_, delta)| delta)
            .sum();
        offset.saturating_add_signed(shift)
    }
}

/// An object and the spacing that holds its place.
pub(super) struct Placed {
    /// The byte offset of the spacing in the expanded text.
    start: usize,
    /// The spacing's width; the object is centred in it.
    width: Pixels,
    drawing: Drawing,
}

enum Drawing {
    Math {
        image: Arc<MathImage>,
        key: SharedString,
        /// The math's font size: one em of the image.
        em: Pixels,
    },
    Script {
        /// Boxed: a shaped line is large next to the other drawings.
        line: Box<ShapedLine>,
        superscript: bool,
        /// The surrounding text's size.
        text_size: Pixels,
    },
    Image {
        data: Arc<RenderImage>,
        size: Size<Pixels>,
    },
}

/// `text` with every object's placeholder replaced by spacing as wide as the object drawn
/// in `base` (the text style it inherits). `images` are the document's loaded images by URL.
pub(super) fn expand(
    text: &RichText,
    base: &TextStyle,
    images: &HashMap<SharedString, Picture>,
    window: &mut Window,
    cx: &mut App,
) -> Expanded {
    if text.objects.is_empty() {
        return Expanded {
            text: text.text.clone(),
            shifts: Vec::new(),
            placed: Vec::new(),
        };
    }
    let font_size = base.font_size.to_pixels(window.rem_size());
    let line_height = base.line_height_in_pixels(window.rem_size());
    let measure = |text: &str, font_size: Pixels, window: &mut Window| {
        let text = SharedString::from(text.to_owned());
        let runs = [base.to_run(text.len())];
        crate::conversation::note_glyphs(&text, font_size, &runs);
        window
            .text_system()
            .shape_line(text, font_size, &runs, None)
    };
    let figure = measure(&FIGURE_SPACE.to_string(), font_size, window).width;
    let narrow = measure(&NARROW_SPACE.to_string(), font_size, window).width;
    let mut expanded = String::with_capacity(text.text.len() + text.objects.len() * 8);
    let mut shifts = Vec::with_capacity(text.objects.len());
    let mut placed = Vec::with_capacity(text.objects.len());
    let mut copied = 0;
    for object in text.objects.iter() {
        let end = object.at + object.len;
        let (Some(before), Some(held)) = (
            text.text.get(copied..object.at),
            text.text.get(object.at..end),
        ) else {
            debug_assert!(false, "objects are sorted and on character boundaries");
            continue;
        };
        expanded.push_str(before);
        copied = end;
        let (wanted, drawing) = match &object.kind {
            ObjectKind::Math(math) => {
                let Some(image) = math.image.clone() else {
                    debug_assert!(false, "math that failed to render is text, not an object");
                    continue;
                };
                let em = math_em(font_size, &image, INLINE_MATH_MAX);
                let drawing = Drawing::Math {
                    key: math.key.clone(),
                    em,
                    image: image.clone(),
                };
                (em * image.width, drawing)
            }
            ObjectKind::Script { text, superscript } => {
                let line = measure(text, font_size * SCRIPT_SCALE, window);
                let drawing = Drawing::Script {
                    superscript: *superscript,
                    text_size: font_size,
                    line: Box::new(line.clone()),
                };
                (line.width, drawing)
            }
            ObjectKind::Image(image) => {
                let max = size(
                    line_height * INLINE_IMAGE_MAX_WIDTH_LINES,
                    line_height * INLINE_IMAGE_MAX_LINES,
                );
                let Some((data, size)) = inline_image(image, images, max, window, cx) else {
                    // The alt text stays, with its link.
                    expanded.push_str(held);
                    continue;
                };
                (size.width, Drawing::Image { data, size })
            }
        };
        let (spacing, width) = spacing(wanted, figure, narrow);
        let start = expanded.len();
        expanded.push_str(&spacing);
        let delta = isize::try_from(spacing.len()).unwrap_or(isize::MAX)
            - isize::try_from(held.len()).unwrap_or(0);
        shifts.push((object.at, delta));
        placed.push(Placed {
            start,
            width,
            drawing,
        });
    }
    expanded.push_str(text.text.get(copied..).unwrap_or_default());
    Expanded {
        text: expanded.into(),
        shifts,
        placed,
    }
}

/// The decoded frames of a loaded inline image and the size it draws at
/// ([`inline_size`]), when that fits within `max`; `None` while it loads or when it does
/// not fit.
fn inline_image(
    image: &ViewImage,
    images: &HashMap<SharedString, Picture>,
    max: Size<Pixels>,
    window: &mut Window,
    cx: &mut App,
) -> Option<(Arc<RenderImage>, Size<Pixels>)> {
    let loaded = images.get(image.key())?;
    let size = inline_size(image.width, image.height, loaded.size)?;
    if size.width > max.width || size.height > max.height {
        return None;
    }
    let data = loaded.image.clone().use_render_image(window, cx)?;
    Some((data, size))
}

/// The size an inline image of `own` size draws at: what its HTML `width` and `height` ask
/// for, or its own size ([`natural_size`]), in its own proportions ([`fit_within`]). An
/// image in a line of text is no more stretched by attributes in other proportions than
/// one on a line of its own.
fn inline_size(width: Option<u32>, height: Option<u32>, own: Size<Pixels>) -> Option<Size<Pixels>> {
    natural_size(width, height, Some(own)).map(|asked| fit_within(asked, own))
}

/// The size of one em of `image` drawn in text of `font_size`: [`MATH_SCALE`] times the
/// text, made smaller when the formula would be wider or taller than `max` (in em of the
/// text) at that size.
pub(super) fn math_em(font_size: Pixels, image: &MathImage, max: (f32, f32)) -> Pixels {
    let (max_width, max_height) = max;
    let width = image.width * MATH_SCALE;
    let height = (image.height + image.depth) * MATH_SCALE;
    let mut shrink: f32 = 1.0;
    if width > max_width {
        shrink = shrink.min(max_width / width);
    }
    if height > max_height {
        shrink = shrink.min(max_height / height);
    }
    font_size * MATH_SCALE * shrink
}

/// Non-breaking spacing about `wanted` wide from spaces `figure` and `narrow` wide, and its
/// width. Never empty, so the object keeps a place, and never more than [`MAX_SPACES`] of
/// each kind of space, whatever `wanted` is.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    reason = "counts of spaces in one line: small, and clamped at zero before the cast"
)]
fn spacing(wanted: Pixels, figure: Pixels, narrow: Pixels) -> (String, Pixels) {
    let figures = if figure > Pixels::ZERO {
        ((wanted / figure).floor().max(0.) as usize).min(MAX_SPACES)
    } else {
        0
    };
    let rest = wanted - figure * figures as f32;
    let narrows = if narrow > Pixels::ZERO {
        ((rest / narrow).round().max(0.) as usize).min(MAX_SPACES)
    } else {
        0
    };
    let narrows = if figures + narrows == 0 { 1 } else { narrows };
    let mut text = String::with_capacity((figures + narrows) * 3);
    text.extend(std::iter::repeat_n(FIGURE_SPACE, figures));
    text.extend(std::iter::repeat_n(NARROW_SPACE, narrows));
    (text, figure * figures as f32 + narrow * narrows as f32)
}

/// Draws the objects of a text laid out as `layout`, in `color`.
pub(super) fn paint(
    placed: &[Placed],
    layout: &TextLayout,
    color: Hsla,
    window: &mut Window,
    cx: &mut App,
) {
    let line_height = layout.line_height();
    for object in placed {
        let (Some(origin), Some(line)) = (
            layout.position_for_index(object.start),
            layout.line_layout_for_index(object.start),
        ) else {
            continue;
        };
        let metrics = &line.unwrapped_layout;
        let baseline =
            origin.y + (line_height - metrics.ascent - metrics.descent) / 2. + metrics.ascent;
        match &object.drawing {
            Drawing::Math { image, key, em } => {
                let width = *em * image.width;
                let bounds = Bounds {
                    origin: point(
                        origin.x + (object.width - width) / 2.,
                        baseline - *em * image.height,
                    ),
                    size: size(width, *em * (image.height + image.depth)),
                };
                let _ = window.paint_svg(
                    bounds,
                    key.clone(),
                    Some(image.svg.as_bytes()),
                    TransformationMatrix::unit(),
                    color,
                    cx,
                );
            }
            Drawing::Script {
                line,
                superscript,
                text_size,
            } => {
                let shift = if *superscript {
                    *text_size * -0.38
                } else {
                    *text_size * 0.22
                };
                let script_height = line.ascent + line.descent;
                let top = baseline + shift - line.ascent;
                let _ = line.paint(
                    point(origin.x + (object.width - line.width) / 2., top),
                    script_height,
                    TextAlign::Left,
                    None,
                    window,
                    cx,
                );
            }
            Drawing::Image { data, size } => {
                let bounds = Bounds {
                    origin: point(
                        origin.x + (object.width - size.width) / 2.,
                        origin.y + (line_height - size.height) / 2.,
                    ),
                    size: *size,
                };
                let _ =
                    window.paint_image(bounds, bounds, Corners::default(), data.clone(), 0, false);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use gpui::px;

    use super::*;

    /// An icon in a line of text written with a `width` and `height` in other proportions
    /// than its own (`<img width="40" height="16">` of a square icon) used to be drawn
    /// squashed to them, though an image on a line of its own no longer was.
    #[test]
    fn an_inline_image_keeps_its_proportions() {
        let square = size(px(64.), px(64.));
        assert_eq!(
            inline_size(Some(40), Some(16), square),
            Some(size(px(16.), px(16.))),
            "fitted inside the box asked for, not stretched to it"
        );
        assert_eq!(
            inline_size(Some(16), Some(16), square),
            Some(size(px(16.), px(16.)))
        );
        assert_eq!(
            inline_size(None, Some(16), size(px(90.), px(20.))),
            Some(size(px(72.), px(16.))),
            "one attribute keeps the proportions as before"
        );
        assert_eq!(inline_size(None, None, square), Some(square));
    }

    #[test]
    fn spacing_comes_close_to_the_wanted_width_and_is_never_empty() {
        let (text, width) = spacing(px(23.), px(7.), px(3.));
        assert_eq!(text.chars().filter(|&c| c == FIGURE_SPACE).count(), 3);
        assert_eq!(text.chars().filter(|&c| c == NARROW_SPACE).count(), 1);
        assert_eq!(width, px(24.));
        let (tiny, width) = spacing(px(0.5), px(7.), px(3.));
        assert_eq!(tiny, NARROW_SPACE.to_string());
        assert_eq!(width, px(3.));
    }

    #[test]
    fn spacing_is_bounded_whatever_is_wanted() {
        for wanted in [px(4e9), px(f32::INFINITY), px(f32::NAN), px(-5.)] {
            let (text, width) = spacing(wanted, px(7.), px(3.));
            assert!(
                text.chars().count() <= 2 * MAX_SPACES,
                "{wanted:?}: {} spaces",
                text.chars().count()
            );
            let most = f32::from(u16::try_from(MAX_SPACES).unwrap());
            assert!(width <= px(7.) * most + px(3.) * most);
        }
        let (text, _) = spacing(px(4e9), px(0.), px(3.));
        assert!(text.chars().count() <= MAX_SPACES, "without a figure space");
    }

    #[test]
    fn huge_math_draws_within_the_limits() {
        let image = |width: f32, height: f32| MathImage {
            svg: String::new(),
            width,
            height,
            depth: 0.,
        };
        let text = px(16.);
        let ordinary = image(10., 1.);
        assert_eq!(math_em(text, &ordinary, INLINE_MATH_MAX), text * MATH_SCALE);
        for (what, formula, max) in [
            ("wide inline", image(200., 1.), INLINE_MATH_MAX),
            ("tall inline", image(1., 100.), INLINE_MATH_MAX),
            ("wide display", image(200., 1.), DISPLAY_MATH_MAX),
            ("tall display", image(1., 100.), DISPLAY_MATH_MAX),
        ] {
            let em = math_em(text, &formula, max);
            assert!(em * formula.width <= text * max.0 * 1.001, "{what} width");
            assert!(
                em * (formula.height + formula.depth) <= text * max.1 * 1.001,
                "{what} height"
            );
        }
    }
}
