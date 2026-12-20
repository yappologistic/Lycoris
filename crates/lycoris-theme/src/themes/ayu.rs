//! Ayu Mirage and Ayu Light.
//!
//! Source: Zed's built-in Ayu theme family,
//! <https://github.com/zed-industries/zed/blob/main/assets/themes/ayu/ayu.json> ("Ayu
//! Mirage", "Ayu Light"), the resolved form of <https://github.com/ayu-theme/ayu-colors>. Read
//! 2026-12-05. Licence: MIT (`assets/themes/ayu/LICENSE`), Copyright (c) 2016 Ike Ku.
//!
//! Ayu Light's hues are pastel; on its near-white background most of them are under the
//! 4.5:1 text floor, and the adjustment test lists each one darkened.
#![expect(
    clippy::unreadable_literal,
    reason = "colours are written as 0xrrggbb, like the upstream files"
)]

use super::palette::{Palette, Syntax, Translucent};
use crate::Appearance;

/// Ayu Mirage.
pub(super) const MIRAGE: Palette = Palette {
    appearance: Appearance::Dark, // "appearance": "dark"
    desk: 0x353944,               // surface.background
    sheet: 0x242835,              // editor.background
    raised: 0x353944,             // elevated_surface.background
    text: 0xcccac2,               // text
    text_muted: 0x9a9a98,         // text.muted
    text_faint: 0x7b7d7f,         // text.placeholder
    accent: 0x72cffe,             // players[0].cursor
    link: 0xfead66,               // syntax link_text
    selection: Some(Translucent {
        color: 0x72cffe, // players[0].selection #72cffe3d
        alpha: 0x3d,
    }),
    red: 0xf18779,    // deleted, error
    green: 0xd5fe80,  // created, success
    yellow: 0xfecf72, // modified, warning
    orange: 0xffad65, // syntax keyword
    blue: 0x72cffe,   // players[0].cursor
    purple: 0xdfbfff, // syntax constant
    // players[0].cursor, deleted, created, modified, syntax constant, terminal.ansi.cyan
    lanes: [0x72cffe, 0xf18779, 0xd5fe80, 0xfecf72, 0xdfbfff, 0x95e5cb],
    syntax: Syntax {
        text: 0xcccac2,     // text
        keyword: 0xffad65,  // syntax keyword
        function: 0xffd173, // syntax function
        ty: 0x73cfff,       // syntax type
        string: 0xd4fe7f,   // syntax string
        number: 0xdfbfff,   // syntax number
        constant: 0xdfbfff, // syntax constant
        property: 0x72cffe, // syntax property
        punct: 0xb4b3ae,    // syntax punctuation
        comment: 0x5c6773,  // syntax comment
        tag: 0x72cffe,      // syntax tag
        heading: 0xcccac2,  // syntax title
    },
};

/// Ayu Light.
pub(super) const LIGHT: Palette = Palette {
    appearance: Appearance::Light,
    desk: 0xececed,       // surface.background
    sheet: 0xfcfcfc,      // editor.background
    raised: 0xececed,     // elevated_surface.background
    text: 0x5c6166,       // text
    text_muted: 0x8b8e92, // text.muted
    text_faint: 0xa9acae, // text.placeholder
    accent: 0x3b9ee5,     // players[0].cursor
    link: 0xf98d3f,       // syntax link_text
    selection: Some(Translucent {
        color: 0x3b9ee5, // players[0].selection #3b9ee53d
        alpha: 0x3d,
    }),
    red: 0xef7271,    // deleted, error
    green: 0x85b304,  // created, success
    yellow: 0xf1ad49, // modified, warning
    orange: 0xfa8d3e, // syntax keyword
    blue: 0x3b9ee5,
    purple: 0xa37acc, // syntax constant
    lanes: [0x3b9ee5, 0xef7271, 0x85b304, 0xf1ad49, 0xa37acc, 0x4dbf99],
    syntax: Syntax {
        text: 0x5c6166,
        keyword: 0xfa8d3e,
        function: 0xf2ad48,
        ty: 0x389ee6,
        string: 0x86b300,
        number: 0xa37acc,
        constant: 0xa37acc,
        property: 0x3b9ee5,
        punct: 0x73777b,
        comment: 0xabb0b6,
        tag: 0x3b9ee5,
        heading: 0x5c6166, // title
    },
};
