//! The shape of a named theme's upstream colours: what each data file copies from its
//! source, and nothing Lycoris derives.
//!
//! Colours are `0xrrggbb`, as the upstream files write them.

use crate::Appearance;

/// A colour with the opacity its source gives it (`#677696` at `0x60`), laid over the
/// editor background when resolved.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Translucent {
    /// The colour, `0xrrggbb`.
    pub color: u32,
    /// Its opacity, 0 to 255.
    pub alpha: u8,
}

/// The syntax colours of a theme, one per Lycoris highlight class: each is the
/// colour the theme gives the scopes the class covers.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Syntax {
    /// Default text and variables.
    pub text: u32,
    /// Keywords and storage.
    pub keyword: u32,
    /// Functions and methods.
    pub function: u32,
    /// Types and classes.
    pub ty: u32,
    /// Strings.
    pub string: u32,
    /// Numbers.
    pub number: u32,
    /// Language constants.
    pub constant: u32,
    /// Fields, properties and keys.
    pub property: u32,
    /// Punctuation and operators.
    pub punct: u32,
    /// Comments.
    pub comment: u32,
    /// Markup tags.
    pub tag: u32,
    /// Markup headings.
    pub heading: u32,
}

/// A named theme's colours as its upstream project defines them.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Palette {
    /// Dark or light.
    pub appearance: Appearance,
    /// The side bar's background: Lycoris's desk (title bar, sidebar, status bar).
    pub desk: u32,
    /// The editor's background: Lycoris's sheet.
    pub sheet: u32,
    /// Popups, menus and widgets.
    pub raised: u32,
    /// The editor's text.
    pub text: u32,
    /// Secondary text (descriptions, labels).
    pub text_muted: u32,
    /// Quiet text (placeholders, line numbers).
    pub text_faint: u32,
    /// The accent fill (focus border, cursor, primary badge).
    pub accent: u32,
    /// Links.
    pub link: u32,
    /// The editor's text selection, or `None` where the source defines none and the
    /// selection is the accent's tint, as Lycoris's own is.
    pub selection: Option<Translucent>,
    /// The theme's red: removals, errors, failed checks.
    pub red: u32,
    /// Green: additions, success, open.
    pub green: u32,
    /// Yellow: modified, pending, warnings.
    pub yellow: u32,
    /// Orange: the colour-blind palette's removals.
    pub orange: u32,
    /// Blue: hunk headers, "ours" conflict blocks, the colour-blind palette's additions.
    pub blue: u32,
    /// Purple: merged.
    pub purple: u32,
    /// The six history lane colours, from the theme's hues in the design's order:
    /// blue for the default branch, a rose or red for the current one, then green, amber,
    /// violet and teal, or the theme's nearest colours.
    pub lanes: [u32; 6],
    /// Syntax colours.
    pub syntax: Syntax,
}
