//! Nightfox (dark) and Dayfox (light).
//!
//! Source: nightfox.nvim, <https://github.com/EdenEast/nightfox.nvim> (commit 4dacd3f on
//! `main`): the palettes and specs of `lua/nightfox/palette/nightfox.lua` and
//! `lua/nightfox/palette/dayfox.lua`, and their use in `lua/nightfox/group/editor.lua`,
//! `group/syntax.lua` and `group/modules/treesitter.lua`. Read 2026-12-19. Licence: MIT
//! (`LICENSE`), Copyright (c) 2021 James Simpson.
//!
//! Each hue is a shade with `base`, `bright` and `dim` steps: `Shade.new(base, 0.15,
//! -0.15)` mixes the base 15 % towards white or black (`Color:shade` in
//! `lua/nightfox/lib/color.lua`). The steps below were computed that way and checked
//! against the generated terminal colours in `extra/<theme>/kitty.conf`.
//!
//! Roles from the editor groups: the desk is `bg0`, the status line and window separators;
//! the sheet `bg1` (`Normal`); popups `sel0`, the popup menu's background, which is also the
//! visual selection. Text is `fg1`, secondary text `fg2` (the status line), quiet text
//! `fg3` (line numbers). The accent is `blue`, the generated terminals' active border and
//! tab; links take `syntax.func`, the colour of directories and titles (the theme's
//! nearest interface link). Diagnostics and git signs give red, green and yellow (changes
//! are yellow, conflicts orange).
//!
//! Syntax from the spec: keywords and tags `magenta.base`, functions and headings
//! `syntax.func`, types `yellow.base`, strings `green.base`, numbers `orange.base`,
//! built-in constants `syntax.builtin2`, fields and properties `blue.base`, brackets and
//! punctuation `fg2`, comments `comment`.
#![expect(
    clippy::unreadable_literal,
    reason = "colours are written as 0xrrggbb, like the upstream files"
)]

use super::palette::{Palette, Syntax, Translucent};
use crate::Appearance;

/// Nightfox.
pub(super) const NIGHTFOX: Palette = Palette {
    appearance: Appearance::Dark,
    desk: 0x131a24,       // bg0 (StatusLine, WinSeparator, NormalFloat)
    sheet: 0x192330,      // bg1 (Normal)
    raised: 0x2b3b51,     // sel0 (Pmenu)
    text: 0xcdcecf,       // fg1 (Normal)
    text_muted: 0xaeafb0, // fg2 (StatusLine)
    text_faint: 0x71839b, // fg3 (LineNr)
    accent: 0x719cd6,     // blue.base (kitty active_border_color, active_tab_background)
    link: 0x86abdc,       // syntax.func = blue.bright (Directory, Title)
    selection: Some(Translucent {
        color: 0x2b3b51, // sel0 (Visual)
        alpha: 0xff,
    }),
    red: 0xc94f6d,    // red.base (diag.error, git.removed)
    green: 0x81b29a,  // green.base (diag.ok, git.add)
    yellow: 0xdbc074, // yellow.base (diag.warn, git.changed)
    orange: 0xf4a261, // orange.base (git.conflict)
    blue: 0x719cd6,   // blue.base (diag.info)
    purple: 0x9d79d6, // magenta.base
    // blue, red, green, yellow, magenta, cyan (base).
    lanes: [0x719cd6, 0xc94f6d, 0x81b29a, 0xdbc074, 0x9d79d6, 0x63cdcf],
    syntax: Syntax {
        text: 0xcdcecf,     // fg1 (Normal)
        keyword: 0x9d79d6,  // syntax.keyword = magenta.base
        function: 0x86abdc, // syntax.func = blue.bright
        ty: 0xdbc074,       // syntax.type = yellow.base
        string: 0x81b29a,   // syntax.string = green.base
        number: 0xf4a261,   // syntax.number = orange.base
        constant: 0xf6b079, // syntax.builtin2 = orange.bright (@constant.builtin)
        property: 0x719cd6, // syntax.field = blue.base (@property, @variable.member)
        punct: 0xaeafb0,    // syntax.bracket = fg2 (@punctuation)
        comment: 0x738091,  // syntax.comment = comment
        tag: 0x9d79d6,      // syntax.keyword (@tag)
        heading: 0x86abdc,  // syntax.func (@markup.heading -> Title)
    },
};

/// Dayfox.
pub(super) const DAYFOX: Palette = Palette {
    appearance: Appearance::Light,
    desk: 0xe4dcd4,       // bg0 (StatusLine, WinSeparator, NormalFloat)
    sheet: 0xf6f2ee,      // bg1 (Normal)
    raised: 0xe7d2be,     // sel0 (Pmenu)
    text: 0x3d2b5a,       // fg1 (Normal)
    text_muted: 0x643f61, // fg2 (StatusLine)
    text_faint: 0x824d5b, // fg3 (LineNr)
    accent: 0x2848a9,     // blue.base (kitty active_border_color, active_tab_background)
    link: 0x223d90,       // syntax.func = blue.dim (Directory, Title)
    selection: Some(Translucent {
        color: 0xe7d2be, // sel0 (Visual)
        alpha: 0xff,
    }),
    red: 0xa5222f,    // red.base (diag.error, git.removed)
    green: 0x396847,  // green.base (diag.ok, git.add)
    yellow: 0xac5402, // yellow.base (diag.warn, git.changed)
    orange: 0x955f61, // orange.base (git.conflict)
    blue: 0x2848a9,   // blue.base (diag.info)
    purple: 0x6e33ce, // magenta.base
    // blue, red, green, yellow, magenta, cyan (base).
    lanes: [0x2848a9, 0xa5222f, 0x396847, 0xac5402, 0x6e33ce, 0x287980],
    syntax: Syntax {
        text: 0x3d2b5a,     // fg1 (Normal)
        keyword: 0x6e33ce,  // syntax.keyword = magenta.base
        function: 0x223d90, // syntax.func = blue.dim
        ty: 0xac5402,       // syntax.type = yellow.base
        string: 0x396847,   // syntax.string = green.base
        number: 0x955f61,   // syntax.number = orange.base
        constant: 0x7f5152, // syntax.builtin2 = orange.dim (@constant.builtin)
        property: 0x2848a9, // syntax.field = blue.base (@property, @variable.member)
        punct: 0x643f61,    // syntax.bracket = fg2 (@punctuation)
        comment: 0x837a72,  // syntax.comment = comment
        tag: 0x6e33ce,      // syntax.keyword (@tag)
        heading: 0x223d90,  // syntax.func (@markup.heading -> Title)
    },
};
