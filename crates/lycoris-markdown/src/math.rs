//! TeX math laid out and drawn as vector outlines.
//!
//! [`render`] parses TeX with `RaTeX` (a Rust port of `KaTeX`'s parser and layout, which covers
//! nearly all of the syntax GitHub's `MathJax` accepts in practice), lays it out with `KaTeX`'s
//! font metrics, and writes the result as a small SVG document of filled outlines taken from
//! the `KaTeX` fonts. The SVG is monochrome: a view draws it as a mask in its own text colour,
//! so math follows the theme, and scales it to the text size from the em-based
//! [`MathImage`] metrics, so inline math can sit on the text's baseline.
//!
//! # Failure
//!
//! Anything `RaTeX` cannot parse, any glyph the `KaTeX` fonts lack (CJK text in `\text{}`, an
//! emoji), input over [`MAX_TEX_LEN`] bytes, and a formula wider than [`MAX_WIDTH_EM`] or
//! taller than [`MAX_HEIGHT_EM`] are a [`MathError`]: the view then shows the TeX source as
//! code, so math never disappears. `\color` and `\colorbox` lose their colours
//! (the mask has one colour) and `\colorbox` its background.
//!
//! # Threading
//!
//! Synchronous and CPU-bound (tens of microseconds for a typical formula); the app renders
//! math with the rest of a body on a background task.

use std::collections::HashMap;
use std::fmt::Write as _;

use ratex_font::FontId;
use ratex_types::{DisplayItem, MathStyle, PathCommand};

/// The longest TeX source rendered; longer sources show as code. GitHub bodies hold short
/// formulas, and the limit bounds the work a hostile comment can cause.
pub const MAX_TEX_LEN: usize = 4096;

/// The widest formula drawn, in em: about 3,200 pixels of 16-pixel text, wider than any
/// screen and than a long inline formula within [`MAX_TEX_LEN`] in practice. A short source
/// can ask for any width (`\hspace{100000000em}`), and a view sizes spacing and canvases
/// from it.
pub const MAX_WIDTH_EM: f64 = 200.0;

/// The tallest formula drawn (height plus depth), in em: a tall matrix or a stack of
/// fractions is a few dozen.
pub const MAX_HEIGHT_EM: f64 = 100.0;

/// SVG user units per em: coordinates are written with two decimals, so outlines keep a
/// precision of 1/10,000 em.
const UNITS_PER_EM: f64 = 100.0;

/// The stroke width of unfilled paths, in em (`KaTeX`'s 1.5 px at 40 px per em).
const STROKE_EM: f64 = 0.0375;

/// Rendered math: a monochrome SVG and its size in em of the font size it is drawn at.
#[derive(Clone, Debug, PartialEq)]
pub struct MathImage {
    /// An SVG document of black outlines whose view box is `width` by `height + depth` em.
    pub svg: String,
    /// The width, in em.
    pub width: f32,
    /// The height above the baseline, in em.
    pub height: f32,
    /// The depth below the baseline, in em.
    pub depth: f32,
}

/// Why some TeX was not rendered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MathError {
    /// The source is empty or only whitespace.
    Empty,
    /// The source is longer than [`MAX_TEX_LEN`].
    TooLong,
    /// `RaTeX` rejected the source (an unknown command, unbalanced braces); its message.
    Syntax(String),
    /// The layout would draw too much or too large ([`MAX_WIDTH_EM`], [`MAX_HEIGHT_EM`]), or
    /// uses a glyph the `KaTeX` fonts do not have.
    Unsupported,
}

impl std::fmt::Display for MathError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => f.write_str("empty math"),
            Self::TooLong => write!(f, "math longer than {MAX_TEX_LEN} bytes"),
            Self::Syntax(message) => write!(f, "TeX error: {message}"),
            Self::Unsupported => f.write_str("math the renderer cannot draw"),
        }
    }
}

impl std::error::Error for MathError {}

/// Renders `tex` in TeX's display style (`display`, for `$$…$$` and ```` ```math ````) or text
/// style (inline `$…$`).
#[expect(
    clippy::cast_possible_truncation,
    reason = "sizes in em, checked finite and within MAX_WIDTH_EM and MAX_HEIGHT_EM above; \
              f32 is what drawing takes"
)]
pub fn render(tex: &str, display: bool) -> Result<MathImage, MathError> {
    if tex.trim().is_empty() {
        return Err(MathError::Empty);
    }
    if tex.len() > MAX_TEX_LEN {
        return Err(MathError::TooLong);
    }
    let nodes = ratex_parser::parse(tex).map_err(|error| MathError::Syntax(error.to_string()))?;
    let options = ratex_layout::LayoutOptions {
        style: if display {
            MathStyle::Display
        } else {
            MathStyle::Text
        },
        ..ratex_layout::LayoutOptions::default()
    };
    let root = ratex_layout::layout(&nodes, &options);
    ratex_layout::validate_layout(&root).map_err(|_| MathError::Unsupported)?;
    let list = ratex_layout::to_display_list(&root);
    let (width, height, depth) = (list.width, list.height, list.depth);
    if ![width, height, depth]
        .iter()
        .all(|v| v.is_finite() && *v >= 0.0)
        || width == 0.0
        || width > MAX_WIDTH_EM
        || height + depth > MAX_HEIGHT_EM
    {
        return Err(MathError::Unsupported);
    }
    let mut writer = SvgWriter::default();
    for item in &list.items {
        writer.item(item)?;
    }
    Ok(MathImage {
        svg: writer.finish(width, height + depth),
        width: width as f32,
        height: height as f32,
        depth: depth as f32,
    })
}

/// Writes display items as SVG shapes, in units of [`UNITS_PER_EM`] with y down and the top
/// of the formula at 0 (`RaTeX`'s own coordinates, scaled).
#[derive(Default)]
struct SvgWriter {
    /// Path data of every filled shape, one `d` attribute.
    fill: String,
    /// Stroked shapes, written whole.
    strokes: String,
    /// Fonts parsed so far in this formula.
    faces: HashMap<FontId, Option<ttf_parser::Face<'static>>>,
}

impl SvgWriter {
    fn item(&mut self, item: &DisplayItem) -> Result<(), MathError> {
        match item {
            DisplayItem::GlyphPath {
                x,
                y,
                scale,
                font,
                char_code,
                ..
            } => self.glyph(*x, *y, *scale, font, *char_code),
            DisplayItem::Line {
                x,
                y,
                width,
                thickness,
                dashed,
                ..
            } => {
                let half = thickness / 2.0;
                if *dashed {
                    let _ = write!(
                        self.strokes,
                        r#"<path d="M{} {}H{}" stroke="black" stroke-width="{}" stroke-dasharray="{} {}"/>"#,
                        num(*x),
                        num(*y),
                        num(x + width),
                        num(*thickness),
                        num(thickness * 3.0),
                        num(thickness * 3.0),
                    );
                } else {
                    self.rectangle(*x, y - half, *width, *thickness);
                }
                Ok(())
            }
            // `\colorbox` backgrounds: in one colour they would hide the text on them.
            DisplayItem::Rect { .. } => Ok(()),
            DisplayItem::Path {
                x,
                y,
                commands,
                fill,
                ..
            } => {
                let mut data = String::new();
                for command in commands {
                    path_command(&mut data, *x, *y, command);
                }
                if *fill {
                    self.fill.push_str(&data);
                } else {
                    let _ = write!(
                        self.strokes,
                        r#"<path d="{data}" fill="none" stroke="black" stroke-width="{}"/>"#,
                        num(STROKE_EM),
                    );
                }
                Ok(())
            }
        }
    }

    fn rectangle(&mut self, x: f64, y: f64, width: f64, height: f64) {
        let _ = write!(
            self.fill,
            "M{} {}h{}v{}h{}Z",
            num(x),
            num(y),
            num(width),
            num(height),
            num(-width)
        );
    }

    /// The outline of one glyph whose origin (on its baseline) is at `x`, `y` em, scaled by
    /// `scale` em per font em.
    fn glyph(
        &mut self,
        x: f64,
        y: f64,
        scale: f64,
        font: &str,
        char_code: u32,
    ) -> Result<(), MathError> {
        let font_id = FontId::parse(font).ok_or(MathError::Unsupported)?;
        let face = self
            .faces
            .entry(font_id)
            .or_insert_with(|| face(font_id))
            .as_ref()
            .ok_or(MathError::Unsupported)?;
        let character = ratex_font::katex_ttf_glyph_char(font_id, char_code);
        let glyph = face.glyph_index(character).ok_or(MathError::Unsupported)?;
        let units_per_em = f64::from(face.units_per_em());
        if units_per_em <= 0.0 {
            return Err(MathError::Unsupported);
        }
        let mut outline = Outline {
            data: &mut self.fill,
            x,
            y,
            scale: scale / units_per_em,
        };
        // A glyph without an outline (a space) draws nothing, which is right.
        let _ = face.outline_glyph(glyph, &mut outline);
        Ok(())
    }

    fn finish(self, width: f64, height: f64) -> String {
        let (w, h) = (num(width), num(height));
        let mut svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}">"#
        );
        if !self.fill.is_empty() {
            let _ = write!(svg, r#"<path d="{}" fill="black"/>"#, self.fill);
        }
        svg.push_str(&self.strokes);
        svg.push_str("</svg>");
        svg
    }
}

/// The `KaTeX` font for `font_id`, parsed, or `None` for a font that is not embedded (the
/// CJK and emoji fallbacks).
fn face(font_id: FontId) -> Option<ttf_parser::Face<'static>> {
    let bytes = ratex_katex_fonts::ttf_bytes(&format!("KaTeX_{}.ttf", font_id.as_str()))?;
    match bytes {
        std::borrow::Cow::Borrowed(bytes) => ttf_parser::Face::parse(bytes, 0).ok(),
        // The fonts are compiled in, so they are always borrowed.
        std::borrow::Cow::Owned(_) => None,
    }
}

/// A number in SVG user units for a length in em.
fn num(em: f64) -> String {
    let value = (em * UNITS_PER_EM * 100.0).round() / 100.0;
    if value == 0.0 {
        // Never `-0`.
        return "0".to_owned();
    }
    format!("{value}")
}

fn path_command(data: &mut String, x: f64, y: f64, command: &PathCommand) {
    let _ = match *command {
        PathCommand::MoveTo { x: px, y: py } => write!(data, "M{} {}", num(x + px), num(y + py)),
        PathCommand::LineTo { x: px, y: py } => write!(data, "L{} {}", num(x + px), num(y + py)),
        PathCommand::QuadTo {
            x1,
            y1,
            x: px,
            y: py,
        } => write!(
            data,
            "Q{} {} {} {}",
            num(x + x1),
            num(y + y1),
            num(x + px),
            num(y + py)
        ),
        PathCommand::CubicTo {
            x1,
            y1,
            x2,
            y2,
            x: px,
            y: py,
        } => write!(
            data,
            "C{} {} {} {} {} {}",
            num(x + x1),
            num(y + y1),
            num(x + x2),
            num(y + y2),
            num(x + px),
            num(y + py)
        ),
        PathCommand::Close => {
            data.push('Z');
            Ok(())
        }
    };
}

/// Turns a glyph outline (font units, y up) into path data in em (y down) at an origin.
struct Outline<'a> {
    data: &'a mut String,
    x: f64,
    y: f64,
    /// Em per font unit.
    scale: f64,
}

impl Outline<'_> {
    fn point(&self, x: f32, y: f32) -> (String, String) {
        (
            num(self.x + f64::from(x) * self.scale),
            num(self.y - f64::from(y) * self.scale),
        )
    }
}

impl ttf_parser::OutlineBuilder for Outline<'_> {
    fn move_to(&mut self, x: f32, y: f32) {
        let (x, y) = self.point(x, y);
        let _ = write!(self.data, "M{x} {y}");
    }

    fn line_to(&mut self, x: f32, y: f32) {
        let (x, y) = self.point(x, y);
        let _ = write!(self.data, "L{x} {y}");
    }

    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        let (x1, y1) = self.point(x1, y1);
        let (x, y) = self.point(x, y);
        let _ = write!(self.data, "Q{x1} {y1} {x} {y}");
    }

    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        let (x1, y1) = self.point(x1, y1);
        let (x2, y2) = self.point(x2, y2);
        let (x, y) = self.point(x, y);
        let _ = write!(self.data, "C{x1} {y1} {x2} {y2} {x} {y}");
    }

    fn close(&mut self) {
        self.data.push('Z');
    }
}
