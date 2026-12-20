//! The colour and weight of each syntax highlight class.

use gpui::{FontWeight, Hsla};
use lycoris_syntax::Highlight;
use lycoris_theme::Colors;

/// The `syn.*` colour token of a highlight class.
pub fn syntax_color(class: Highlight, colors: &Colors) -> Hsla {
    match class {
        Highlight::Text => colors.syn_text,
        Highlight::Keyword => colors.syn_keyword,
        Highlight::Function => colors.syn_function,
        Highlight::Type => colors.syn_type,
        Highlight::String => colors.syn_string,
        Highlight::Number => colors.syn_number,
        Highlight::Constant => colors.syn_constant,
        Highlight::Property => colors.syn_property,
        Highlight::Punctuation => colors.syn_punct,
        Highlight::Comment => colors.syn_comment,
        Highlight::Tag => colors.syn_tag,
        Highlight::Heading => colors.syn_heading,
    }
}

/// The font weight of a highlight class: headings are semibold, everything else regular
/// (the design uses no italics and no other weights in code).
pub fn syntax_weight(class: Highlight) -> FontWeight {
    match class {
        Highlight::Heading => FontWeight::SEMIBOLD,
        _ => FontWeight::NORMAL,
    }
}
