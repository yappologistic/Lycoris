//! Everforest Dark and Everforest Light (medium contrast, the default).
//!
//! Source: Everforest, <https://github.com/sainnhe/everforest>: the palette in
//! `autoload/everforest.vim` (`everforest#get_palette`, background `medium`) and its use in
//! `colors/everforest.vim`. Read 2026-12-13. Licence: MIT, Copyright (c) 2019 sainnhe.
//!
//! Roles from the colour scheme: the editor is `bg0`, dimmed side windows `bg_dim`; floats
//! are `bg_dim` too, its `dim` float style (the default style's `bg2` is light enough in
//! the dark theme to cost labels on a menu their contrast; in the light theme the two are
//! one colour). Text is `fg`, the tab line's labels `grey2`, the inactive status line
//! `grey0`;
//! the accent is `statusline1`, the green of the selected menu item and the mode badge;
//! links are `blue` (`TSURI`); the selection is `bg_visual`, an opaque colour. Git signs
//! are green, red and, for changes, blue; yellow is the theme's warning colour. Keywords
//! are red, functions green, types yellow, strings aqua, numbers and built-in constants
//! purple, fields blue, delimiters and comments `grey1`, tags orange, the first heading
//! red.
#![expect(
    clippy::unreadable_literal,
    reason = "colours are written as 0xrrggbb, like the upstream files"
)]

use super::palette::{Palette, Syntax, Translucent};
use crate::Appearance;

/// Everforest Dark.
pub(super) const DARK: Palette = Palette {
    appearance: Appearance::Dark,
    desk: 0x232a2e,       // bg_dim (NormalNC of dimmed windows, side panes)
    sheet: 0x2d353b,      // bg0 (Normal)
    raised: 0x232a2e,     // bg_dim (NormalFloat, float style dim)
    text: 0xd3c6aa,       // fg (Normal)
    text_muted: 0x9da9a0, // grey2 (TabLine)
    text_faint: 0x7a8478, // grey0 (StatusLineNC)
    accent: 0xa7c080,     // statusline1 (PmenuSel, the mode badge)
    link: 0x7fbbb3,       // blue (TSURI)
    selection: Some(Translucent {
        color: 0x543a48, // bg_visual (Visual), opaque upstream
        alpha: 0xff,
    }),
    red: 0xe67e80,    // red (GitSignsDelete, errors)
    green: 0xa7c080,  // green (GitSignsAdd)
    yellow: 0xdbbc7f, // yellow (warnings)
    orange: 0xe69875, // orange
    blue: 0x7fbbb3,   // blue (GitSignsChange)
    purple: 0xd699b6, // purple
    // blue, red, green, yellow, purple and aqua: the terminal colours.
    lanes: [0x7fbbb3, 0xe67e80, 0xa7c080, 0xdbbc7f, 0xd699b6, 0x83c092],
    syntax: Syntax {
        text: 0xd3c6aa,     // fg (TSVariable)
        keyword: 0xe67e80,  // red (Keyword, TSKeyword)
        function: 0xa7c080, // green (TSFunction)
        ty: 0xdbbc7f,       // yellow (TSType)
        string: 0x83c092,   // aqua (TSString)
        number: 0xd699b6,   // purple (Number, TSNumber)
        constant: 0xd699b6, // purple (Boolean, TSConstBuiltin)
        property: 0x7fbbb3, // blue (TSProperty, TSField)
        punct: 0x859289,    // grey1 (TSPunctDelimiter)
        comment: 0x859289,  // grey1 (Comment)
        tag: 0xe69875,      // orange (TSTag)
        heading: 0xe67e80,  // red (markdownH1)
    },
};

/// Everforest Light.
pub(super) const LIGHT: Palette = Palette {
    appearance: Appearance::Light,
    desk: 0xefebd4,       // bg_dim
    sheet: 0xfdf6e3,      // bg0
    raised: 0xefebd4,     // bg_dim (= bg2)
    text: 0x5c6a72,       // fg
    text_muted: 0x829181, // grey2
    text_faint: 0xa6b0a0, // grey0
    accent: 0x93b259,     // statusline1
    link: 0x3a94c5,       // blue
    selection: Some(Translucent {
        color: 0xeaedc8, // bg_visual, opaque upstream
        alpha: 0xff,
    }),
    red: 0xf85552,
    green: 0x8da101,
    yellow: 0xdfa000,
    orange: 0xf57d26,
    blue: 0x3a94c5,
    purple: 0xdf69ba,
    lanes: [0x3a94c5, 0xf85552, 0x8da101, 0xdfa000, 0xdf69ba, 0x35a77c],
    syntax: Syntax {
        text: 0x5c6a72,     // fg
        keyword: 0xf85552,  // red
        function: 0x8da101, // green
        ty: 0xdfa000,       // yellow
        string: 0x35a77c,   // aqua
        number: 0xdf69ba,   // purple
        constant: 0xdf69ba, // purple
        property: 0x3a94c5, // blue
        punct: 0x939f91,    // grey1
        comment: 0x939f91,  // grey1
        tag: 0xf57d26,      // orange
        heading: 0xf85552,  // red
    },
};
