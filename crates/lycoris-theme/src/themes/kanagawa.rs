//! Kanagawa Wave (dark) and Kanagawa Lotus (light).
//!
//! Source: kanagawa.nvim, <https://github.com/rebelot/kanagawa.nvim>: the palette in
//! `lua/kanagawa/colors.lua` and the "wave" and "lotus" themes' roles in
//! `lua/kanagawa/themes.lua`, applied to highlight groups by `lua/kanagawa/highlights/`
//! (`editor.lua`, `syntax.lua`, `treesitter.lua`) and the bundled lualine theme. Lotus read
//! 2026-12-05, Wave 2026-12-13. Licence: MIT, Copyright (c) 2021 Tommaso Laurenzi.
//!
//! Roles from the theme: the editor is `ui.bg`, the status line and tab line `ui.bg_m3`,
//! floats `ui.float.bg`; text is `ui.fg`, labels `ui.special`, line numbers `ui.nontext`;
//! the accent is `syn.fun`, the normal-mode badge, directories and titles; links
//! `syn.special1`; the selection `ui.bg_visual`, an opaque colour. Git signs are
//! `vcs.added`, `vcs.removed` and `vcs.changed`. Keywords `syn.keyword`, functions and
//! headings `syn.fun`, types `syn.type`, strings `syn.string`, numbers `syn.number`,
//! constants `syn.constant`, fields `syn.identifier`, punctuation `syn.punct`, comments
//! `syn.comment`.
#![expect(
    clippy::unreadable_literal,
    reason = "colours are written as 0xrrggbb, like the upstream files"
)]

use super::palette::{Palette, Syntax, Translucent};
use crate::Appearance;

/// Kanagawa Wave.
pub(super) const WAVE: Palette = Palette {
    appearance: Appearance::Dark,
    desk: 0x16161d,       // sumiInk0 (ui.bg_m3: StatusLine, TabLine)
    sheet: 0x1f1f28,      // sumiInk3 (ui.bg: Normal)
    raised: 0x16161d,     // sumiInk0 (ui.float.bg: NormalFloat)
    text: 0xdcd7ba,       // fujiWhite (ui.fg: Normal)
    text_muted: 0x938aa9, // springViolet1 (ui.special: TabLine, PmenuExtra, FloatTitle)
    text_faint: 0x54546d, // sumiInk6 (ui.nontext: LineNr, NonText)
    accent: 0x7e9cd8,     // crystalBlue (syn.fun: lualine normal mode, Directory, Title)
    link: 0x7fb4ca,       // springBlue (syn.special1: Underlined, @string.special.url)
    selection: Some(Translucent {
        color: 0x223249, // waveBlue1 (ui.bg_visual: Visual), opaque upstream
        alpha: 0xff,
    }),
    red: 0xc34043,    // autumnRed (vcs.removed)
    green: 0x76946a,  // autumnGreen (vcs.added)
    yellow: 0xdca561, // autumnYellow (vcs.changed)
    orange: 0xffa066, // surimiOrange (syn.constant)
    blue: 0x7e9cd8,   // crystalBlue (term blue, syn.fun)
    purple: 0x957fb8, // oniViolet (term magenta, syn.keyword)
    // crystalBlue (term blue), autumnRed (term red), autumnGreen (term green), autumnYellow
    // (vcs.changed; term yellow, boatYellow2, is a khaki), oniViolet (term magenta),
    // waveAqua1 (term cyan).
    lanes: [0x7e9cd8, 0xc34043, 0x76946a, 0xdca561, 0x957fb8, 0x6a9589],
    syntax: Syntax {
        text: 0xdcd7ba,     // fujiWhite (ui.fg: @variable)
        keyword: 0x957fb8,  // oniViolet (syn.keyword)
        function: 0x7e9cd8, // crystalBlue (syn.fun)
        ty: 0x7aa89f,       // waveAqua2 (syn.type)
        string: 0x98bb6c,   // springGreen (syn.string)
        number: 0xd27e99,   // sakuraPink (syn.number)
        constant: 0xffa066, // surimiOrange (syn.constant: Constant, Boolean)
        property: 0xe6c384, // carpYellow (syn.identifier: @variable.member, @property)
        punct: 0x9cabca,    // springViolet2 (syn.punct: Delimiter, @punctuation.*)
        comment: 0x727169,  // fujiGray (syn.comment)
        tag: 0x7fb4ca,      // springBlue (syn.special1: @tag -> Tag -> Special)
        heading: 0x7e9cd8,  // crystalBlue (syn.fun: @markup.heading -> Function, Title)
    },
};

/// Kanagawa Lotus.
pub(super) const LOTUS: Palette = Palette {
    appearance: Appearance::Light,
    desk: 0xd5cea3,       // lotusWhite0 (ui.bg_m3: StatusLine, TabLine)
    sheet: 0xf2ecbc,      // lotusWhite3 (ui.bg: Normal)
    raised: 0xd5cea3,     // lotusWhite0 (ui.float.bg: NormalFloat)
    text: 0x545464,       // lotusInk1 (ui.fg: Normal)
    text_muted: 0x766b90, // lotusViolet2 (ui.special: TabLine, PmenuExtra, FloatTitle)
    text_faint: 0xa09cac, // lotusViolet1 (ui.nontext: LineNr, NonText)
    accent: 0x4d699b,     // lotusBlue4 (syn.fun: lualine normal mode, Directory, Title)
    link: 0x6693bf,       // lotusTeal2 (syn.special1: Underlined, @string.special.url)
    selection: Some(Translucent {
        color: 0xc9cbd1, // lotusViolet3 (ui.bg_visual: Visual), opaque upstream
        alpha: 0xff,
    }),
    red: 0xd7474b,    // lotusRed2 (vcs.removed)
    green: 0x6e915f,  // lotusGreen2 (vcs.added)
    yellow: 0xde9800, // lotusYellow3 (vcs.changed)
    orange: 0xcc6d00, // lotusOrange (syn.constant)
    blue: 0x4d699b,   // lotusBlue4 (term blue, syn.fun)
    purple: 0x624c83, // lotusViolet4 (term bright magenta, syn.keyword)
    // lotusBlue4 (term blue), lotusRed (term red), lotusGreen (term green), lotusYellow3
    // (vcs.changed; term yellow, lotusYellow, is olive), lotusViolet4 (term bright
    // magenta), lotusAqua (term cyan).
    lanes: [0x4d699b, 0xc84053, 0x6f894e, 0xde9800, 0x624c83, 0x597b75],
    syntax: Syntax {
        text: 0x545464,     // lotusInk1 (ui.fg: @variable)
        keyword: 0x624c83,  // lotusViolet4 (syn.keyword)
        function: 0x4d699b, // lotusBlue4 (syn.fun)
        ty: 0x597b75,       // lotusAqua (syn.type)
        string: 0x6f894e,   // lotusGreen (syn.string)
        number: 0xb35b79,   // lotusPink (syn.number)
        constant: 0xcc6d00, // lotusOrange (syn.constant: Constant, Boolean)
        property: 0x77713f, // lotusYellow (syn.identifier: @variable.member, @property)
        punct: 0x4e8ca2,    // lotusTeal1 (syn.punct: Delimiter, @punctuation.*)
        comment: 0x8a8980,  // lotusGray3 (syn.comment)
        tag: 0x6693bf,      // lotusTeal2 (syn.special1: @tag -> Tag -> Special)
        heading: 0x4d699b,  // lotusBlue4 (syn.fun: @markup.heading -> Function, Title)
    },
};
