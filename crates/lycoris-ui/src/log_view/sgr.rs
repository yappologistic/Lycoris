//! The terminal escapes in log text: SGR colours become syntax classes, everything else is
//! dropped (a small hand-written parser, no terminal emulator).
//!
//! Colours map onto the syntax palette ("there is no raw 16-colour palette"), so a
//! log reads in the same hues as code in either theme:
//!
//! | SGR | Class | | SGR | Class |
//! |---|---|---|---|---|
//! | black, bright black, dim | `Comment` | | blue | `Function` |
//! | red | `Tag` | | magenta | `Keyword` |
//! | green | `String` | | cyan | `Property` |
//! | yellow | `Type` | | white, default | `Text` |
//! | bold without a colour | `Heading` | | orange, purple (256-colour, RGB) | `Number`, `Constant` |
//!
//! Bright variants map like their base colour. 256-colour (`38;5;n`) and RGB (`38;2;r;g;b`)
//! foregrounds go to the nearest hue above, greys to `Comment` or `Text` by lightness.
//! Backgrounds, underline, italics and blinking are ignored. The style resets at every line,
//! as each log line is written on its own by the runner.
//!
//! Besides SGR, CSI sequences (cursor moves, erase), OSC sequences (titles, hyperlinks: the
//! link text stays) and other control characters except tab are removed.

use lycoris_syntax::{Highlight, Span};

/// The style an SGR sequence leaves behind.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Style {
    foreground: Option<Highlight>,
    bold: bool,
    dim: bool,
}

impl Style {
    /// The class text in this style is drawn in; `Text` draws without a span.
    fn class(self) -> Highlight {
        match self.foreground {
            Some(class) => class,
            None if self.bold => Highlight::Heading,
            None if self.dim => Highlight::Comment,
            None => Highlight::Text,
        }
    }

    /// Applies the parameters of one `ESC [ … m` sequence.
    fn apply(&mut self, params: &str) {
        // `ESC [ m` is a reset; `:` separates sub-parameters of the extended colours.
        let mut values = params
            .split([';', ':'])
            .map(|value| value.parse::<u16>().unwrap_or(0));
        if params.is_empty() {
            *self = Style::default();
            return;
        }
        while let Some(code) = values.next() {
            match code {
                0 => *self = Style::default(),
                1 => self.bold = true,
                2 => self.dim = true,
                22 => {
                    self.bold = false;
                    self.dim = false;
                }
                30..=37 => self.foreground = Some(basic(code - 30)),
                90..=97 => self.foreground = Some(basic(code - 90)),
                39 => self.foreground = None,
                38 => match values.next() {
                    Some(5) => {
                        if let Some(index) = values.next() {
                            self.foreground = Some(indexed(index));
                        }
                    }
                    Some(2) => {
                        let mut channel = || values.next().map_or(0, |value| value.min(255));
                        let (red, green, blue) = (channel(), channel(), channel());
                        self.foreground = Some(nearest(red, green, blue));
                    }
                    _ => {}
                },
                // A background colour's own parameters must not be read as codes.
                48 => match values.next() {
                    Some(5) => {
                        values.next();
                    }
                    Some(2) => {
                        values.next();
                        values.next();
                        values.next();
                    }
                    _ => {}
                },
                _ => {}
            }
        }
    }
}

/// One of the eight basic colours (0 black … 7 white).
fn basic(index: u16) -> Highlight {
    match index {
        0 => Highlight::Comment,
        1 => Highlight::Tag,
        2 => Highlight::String,
        3 => Highlight::Type,
        4 => Highlight::Function,
        5 => Highlight::Keyword,
        6 => Highlight::Property,
        _ => Highlight::Text,
    }
}

/// A colour of the 256-colour palette: the 16 basic ones, the 6×6×6 cube, the grey ramp.
fn indexed(index: u16) -> Highlight {
    match index {
        0..=7 => basic(index),
        8..=15 => basic(index - 8),
        16..=231 => {
            let cube = index - 16;
            let level = |step: u16| if step == 0 { 0 } else { 55 + step * 40 };
            nearest(level(cube / 36), level((cube / 6) % 6), level(cube % 6))
        }
        232..=243 => Highlight::Comment,
        _ => Highlight::Text,
    }
}

/// The syntax class nearest to an RGB colour, by hue; unsaturated colours are greys.
fn nearest(red: u16, green: u16, blue: u16) -> Highlight {
    let [r, g, b] = [red, green, blue].map(|channel| f32::from(channel) / 255.);
    let brightest = red.max(green).max(blue);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let chroma = max - min;
    let lightness = f32::midpoint(max, min);
    if chroma < 0.15 {
        return if lightness < 0.55 {
            Highlight::Comment
        } else {
            Highlight::Text
        };
    }
    let hue = if brightest == red {
        60. * ((g - b) / chroma).rem_euclid(6.)
    } else if brightest == green {
        60. * ((b - r) / chroma + 2.)
    } else {
        60. * ((r - g) / chroma + 4.)
    };
    match hue {
        h if !(15. ..345.).contains(&h) => Highlight::Tag,
        h if h < 45. => Highlight::Number,
        h if h < 75. => Highlight::Type,
        h if h < 165. => Highlight::String,
        h if h < 200. => Highlight::Property,
        h if h < 260. => Highlight::Function,
        h if h < 300. => Highlight::Constant,
        _ => Highlight::Keyword,
    }
}

/// Appends `line` to `text` without its escapes and pushes the coloured parts to `spans`,
/// their ranges relative to where the line starts in `text`. Adjacent runs of one class are
/// merged; `Text` gets no span.
pub(crate) fn strip_into(line: &str, text: &mut String, spans: &mut Vec<Span>) {
    let base = text.len();
    let mut style = Style::default();
    let mut run_start = 0;
    let mut chars = line.char_indices().peekable();
    let push_run = |text: &String, class: Highlight, start: usize, spans: &mut Vec<Span>| {
        let end = text.len() - base;
        if class == Highlight::Text || end <= start {
            return;
        }
        match spans.last_mut() {
            Some(last) if last.class == class && last.range.end == start => last.range.end = end,
            _ => spans.push(Span {
                range: start..end,
                class,
            }),
        }
    };
    while let Some((at, ch)) = chars.next() {
        match ch {
            '\u{1b}' => {
                let next = chars.peek().map(|&(_, next)| next);
                match next {
                    Some('[') => {
                        chars.next();
                        let params_start = at + 2;
                        let mut end = None;
                        for (index, byte) in chars.by_ref() {
                            if ('\u{40}'..='\u{7e}').contains(&byte) {
                                end = Some((index, byte));
                                break;
                            }
                        }
                        if let Some((final_at, 'm')) = end {
                            let before = style.class();
                            style.apply(line.get(params_start..final_at).unwrap_or_default());
                            if style.class() != before {
                                push_run(text, before, run_start, spans);
                                run_start = text.len() - base;
                            }
                        }
                    }
                    Some(']') => {
                        chars.next();
                        // Until BEL or ST (`ESC \`).
                        while let Some((_, byte)) = chars.next() {
                            if byte == '\u{7}' {
                                break;
                            }
                            if byte == '\u{1b}' && chars.peek().map(|&(_, c)| c) == Some('\\') {
                                chars.next();
                                break;
                            }
                        }
                    }
                    Some(_) => {
                        chars.next();
                    }
                    None => {}
                }
            }
            '\t' => text.push('\t'),
            control if control.is_control() => {}
            other => text.push(other),
        }
    }
    push_run(text, style.class(), run_start, spans);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strip(line: &str) -> (String, Vec<(String, Highlight)>) {
        let mut text = String::from("prefix:");
        let mut spans = Vec::new();
        strip_into(line, &mut text, &mut spans);
        let line_text = text["prefix:".len()..].to_owned();
        let parts = spans
            .iter()
            .map(|span| (line_text[span.range.clone()].to_owned(), span.class))
            .collect();
        (line_text, parts)
    }

    #[test]
    fn plain_text_has_no_spans() {
        assert_eq!(strip("hello world"), ("hello world".to_owned(), vec![]));
    }

    #[test]
    fn cargo_status_lines_colour_their_verb() {
        // As cargo prints them with CARGO_TERM_COLOR=always (seen in real Actions logs).
        let (text, parts) = strip("\u{1b}[1m\u{1b}[92m    Updating\u{1b}[0m crates.io index");
        assert_eq!(text, "    Updating crates.io index");
        assert_eq!(parts, [("    Updating".to_owned(), Highlight::String)]);
    }

    #[test]
    fn bold_alone_is_a_heading_and_reset_ends_it() {
        let (_, parts) = strip("a\u{1b}[1mb\u{1b}[22mc\u{1b}[2md\u{1b}[mE");
        assert_eq!(
            parts,
            [
                ("b".to_owned(), Highlight::Heading),
                ("d".to_owned(), Highlight::Comment)
            ]
        );
    }

    #[test]
    fn basic_and_bright_colours_map_to_the_syntax_palette() {
        for (code, class) in [
            (30, Highlight::Comment),
            (31, Highlight::Tag),
            (32, Highlight::String),
            (33, Highlight::Type),
            (34, Highlight::Function),
            (35, Highlight::Keyword),
            (36, Highlight::Property),
            (91, Highlight::Tag),
            (96, Highlight::Property),
        ] {
            let (_, parts) = strip(&format!("\u{1b}[{code}mx\u{1b}[39my"));
            assert_eq!(parts, [("x".to_owned(), class)], "SGR {code}");
        }
    }

    #[test]
    fn extended_colours_find_the_nearest_hue() {
        let class = |sequence: &str| strip(&format!("\u{1b}[{sequence}mx")).1[0].1;
        assert_eq!(class("38;5;196"), Highlight::Tag);
        assert_eq!(class("38;5;46"), Highlight::String);
        assert_eq!(class("38;5;208"), Highlight::Number);
        assert_eq!(class("38;5;21"), Highlight::Function);
        assert_eq!(class("38;5;240"), Highlight::Comment);
        assert_eq!(class("38;2;255;215;0"), Highlight::Type);
        assert_eq!(class("38;2;128;0;255"), Highlight::Constant);
        assert_eq!(class("38:2:0:200:200"), Highlight::Property);
        // A background colour's parameters are skipped, not read as foregrounds.
        assert_eq!(strip("\u{1b}[48;5;31mx").1, []);
        assert_eq!(class("48;2;1;2;3;31"), Highlight::Tag);
    }

    #[test]
    fn other_escapes_and_controls_disappear() {
        let (text, parts) = strip(
            "\u{1b}[2K\u{1b}[1Gdone\u{7}\u{8} \u{1b}]8;;https://example.com\u{1b}\\link\u{1b}]8;;\u{7}\tend\u{1b}",
        );
        assert_eq!(text, "done link\tend");
        assert_eq!(parts, []);
    }

    #[test]
    fn adjacent_runs_of_one_class_merge() {
        let (_, parts) = strip("\u{1b}[31ma\u{1b}[31mb\u{1b}[0mc");
        assert_eq!(parts, [("ab".to_owned(), Highlight::Tag)]);
    }

    #[test]
    fn multibyte_text_keeps_byte_ranges() {
        let (text, parts) = strip("é\u{1b}[32m✓ ok\u{1b}[0m");
        assert_eq!(text, "é✓ ok");
        assert_eq!(parts, [("✓ ok".to_owned(), Highlight::String)]);
    }
}
