//! Alabaster (light).
//!
//! Source: Alabaster for VS Code, <https://github.com/tonsky/vscode-theme-alabaster>
//! (`theme/alabaster-color-theme.json` on `master`, version 0.2.9). Read 2026-12-13.
//! Licence: MIT (`LICENSE.txt`), Copyright (c) 2017 Nikita Prokopov.
//!
//! Alabaster highlights four things only: strings, constants, comments and global
//! definitions. Keywords, types, fields and calls are plain text, and stay so here. Its
//! comments are red on purpose: a comment is worth reading.
//!
//! The theme sets no widget background, so popups take its panel colour. Secondary text is
//! its bright black, the grey of its punctuation; the accent is the blue of its cursor, the
//! one saturated colour of its interface; links take the blue of its definitions. It has no
//! orange; the colour-blind removals take its bright yellow, darkened to be read.
#![expect(
    clippy::unreadable_literal,
    reason = "colours are written as 0xrrggbb, like the upstream files"
)]

use super::palette::{Palette, Syntax, Translucent};
use crate::Appearance;

/// Alabaster.
pub(super) const LIGHT: Palette = Palette {
    appearance: Appearance::Light,
    desk: 0xf0f0f0,       // sideBar.background (= activityBar.background)
    sheet: 0xf7f7f7,      // editor.background
    raised: 0xf0f0f0,     // panel.background (editorWidget.background unset)
    text: 0x000000,       // editor.foreground
    text_muted: 0x777777, // terminal.ansiBrightBlack (the punctuation's grey)
    text_faint: 0x9da39a, // editorLineNumber.foreground
    accent: 0x007acc,     // editorCursor.foreground (= terminal.ansiBrightBlue)
    link: 0x325cc0,       // terminal.ansiBlue (global definitions)
    selection: Some(Translucent {
        color: 0xbfdbfe, // editor.selectionBackground
        alpha: 0xff,
    }),
    red: 0xaa3731,    // terminal.ansiRed
    green: 0x448c27,  // terminal.ansiGreen
    yellow: 0xcb9000, // terminal.ansiYellow
    orange: 0xffbc5d, // terminal.ansiBrightYellow (no orange in the theme)
    blue: 0x325cc0,   // terminal.ansiBlue
    purple: 0x7a3e9d, // terminal.ansiMagenta
    // ansiBlue, ansiRed, ansiGreen, ansiYellow, ansiMagenta, ansiCyan.
    lanes: [0x325cc0, 0xaa3731, 0x448c27, 0xcb9000, 0x7a3e9d, 0x0083b2],
    syntax: Syntax {
        text: 0x000000,     // editor.foreground
        keyword: 0x000000,  // no rule: plain text
        function: 0x325cc0, // entity.name ("Global definitions")
        ty: 0x000000,       // no rule: plain text
        string: 0x448c27,   // string
        number: 0x7a3e9d,   // constant.numeric
        constant: 0x7a3e9d, // constant
        property: 0x000000, // no rule: plain text
        punct: 0x777777,    // punctuation
        comment: 0xaa3731,  // comment
        tag: 0x325cc0,      // entity.name
        heading: 0x325cc0,  // entity.name
    },
};
