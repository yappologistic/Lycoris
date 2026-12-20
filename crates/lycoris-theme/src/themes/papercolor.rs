//! `PaperColor` Light.
//!
//! Source: `PaperColor`, <https://github.com/NLKNguyen/papercolor-theme>
//! (`colors/PaperColor.vim` on `master`: the `default` theme's `light` palette and the
//! highlight groups it is applied to). Read 2026-12-13. Licence: MIT, Copyright (c)
//! 2015-2020 Nikyle Nguyen.
//!
//! Roles from the colour scheme: the editor is `color00`, the cursor line and the active
//! tab `cursorline`, the popup menu `popupmenu_bg`; text is `color07`, titles and comments
//! `color05`, line numbers `linenumber_fg`. The accent is the navy of its status line and
//! cursor (`color06`, `color15`); links and directories are `color14`. Its selection is
//! white text on a solid blue, which a selection that keeps the text's colours cannot
//! draw, so the selection is the accent's tint. Additions and removals are its diff
//! foregrounds; it has no yellow, so modified takes the amber of the cursor's line number.
//! Conditionals are purple, types and headings pink, strings olive, numbers orange,
//! booleans green, identifiers navy, delimiters and operators aqua, tags green; functions
//! are plain text.
#![expect(
    clippy::unreadable_literal,
    reason = "colours are written as 0xrrggbb, like the upstream files"
)]

use super::palette::{Palette, Syntax};
use crate::Appearance;

/// `PaperColor` Light.
pub(super) const LIGHT: Palette = Palette {
    appearance: Appearance::Light,
    desk: 0xe4e4e4,       // cursorline (= tabline_active_bg, statusline_active_fg)
    sheet: 0xeeeeee,      // color00 (background)
    raised: 0xd0d0d0,     // popupmenu_bg (Pmenu)
    text: 0x444444,       // color07 (foreground)
    text_muted: 0x878787, // color05 (comment; Title)
    text_faint: 0xb2b2b2, // linenumber_fg (LineNr)
    accent: 0x005f87,     // color06 / color15 (statusline_active_bg, cursor_bg)
    link: 0x005faf,       // color14 (blue: Directory)
    selection: None,
    red: 0xaf0000,    // color01 (negative: diffdelete_fg, error_fg)
    green: 0x008700,  // color02 (positive: diffadd_fg)
    yellow: 0xaf5f00, // cursorlinenr_fg
    orange: 0xd75f00, // color13 (orange)
    blue: 0x005faf,   // color14 (blue)
    purple: 0x8700af, // color11 (purple)
    // blue, pink (color10), positive, orange, purple, aqua (color16).
    lanes: [0x005faf, 0xd70087, 0x008700, 0xd75f00, 0x8700af, 0x0087af],
    syntax: Syntax {
        text: 0x444444,     // color07 (Normal)
        keyword: 0x8700af,  // color11 (purple: Conditional, Repeat)
        function: 0x444444, // color07 (Function)
        ty: 0xd70087,       // color10 (pink: Type)
        string: 0x5f8700,   // color03 (olive: String)
        number: 0xd75f00,   // color13 (orange: Number)
        constant: 0x008700, // color17 (green: Boolean)
        property: 0x005f87, // color06 (navy: Identifier)
        punct: 0x0087af,    // color16 (aqua: Delimiter, Operator)
        comment: 0x878787,  // color05 (Comment)
        tag: 0x008700,      // color17 (green: Tag)
        heading: 0xd70087,  // color10 (pink: markdownH1)
    },
};
