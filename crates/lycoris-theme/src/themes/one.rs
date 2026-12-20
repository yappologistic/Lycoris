//! One Dark and One Light, the themes Atom introduced.
//!
//! One Dark source: One Dark Pro for VS Code,
//! <https://github.com/Binaryify/OneDark-Pro> (`themes/OneDark-Pro.json`), read 2026-12-05.
//! Licence: MIT, Copyright (c) 2013-2022 Binaryify.
//!
//! One Light source: Zed's built-in One theme family,
//! <https://github.com/zed-industries/zed/blob/main/assets/themes/one/one.json> ("One
//! Light"), read 2026-12-05. Licence: MIT (`assets/themes/one/LICENSE`), Copyright (c) 2014
//! GitHub Inc.
//!
//! One Dark Pro defines no muted text tier (its description colour is the editor
//! foreground); its comment grey and its ignored-file grey stand in as secondary and
//! tertiary text.
#![expect(
    clippy::unreadable_literal,
    reason = "colours are written as 0xrrggbb, like the upstream files"
)]

use super::palette::{Palette, Syntax, Translucent};
use crate::Appearance;

/// One Dark.
pub(super) const DARK: Palette = Palette {
    appearance: Appearance::Dark,
    desk: 0x21252b,       // sideBar.background
    sheet: 0x282c34,      // editor.background
    raised: 0x21252b,     // editorWidget.background
    text: 0xabb2bf,       // editor.foreground
    text_muted: 0x7f848e, // comment
    text_faint: 0x636b78, // gitDecoration.ignoredResourceForeground
    accent: 0x528bff,     // editorCursor.foreground
    link: 0x61afef,       // textLink.foreground
    selection: Some(Translucent {
        color: 0x677696, // editor.selectionBackground #67769660
        alpha: 0x60,
    }),
    red: 0xe06c75,
    green: 0x98c379,
    yellow: 0xe5c07b,
    orange: 0xd19a66,
    blue: 0x61afef,
    purple: 0xc678dd,
    lanes: [0x61afef, 0xe06c75, 0x98c379, 0xe5c07b, 0xc678dd, 0x56b6c2],
    syntax: Syntax {
        text: 0xabb2bf,
        keyword: 0xc678dd,
        function: 0x61afef,
        ty: 0xe5c07b,
        string: 0x98c379,
        number: 0xd19a66,
        constant: 0xd19a66,
        property: 0xe06c75, // variable
        punct: 0xabb2bf,
        comment: 0x7f848e,
        tag: 0xe06c75,
        heading: 0xe06c75,
    },
};

/// One Light.
pub(super) const LIGHT: Palette = Palette {
    appearance: Appearance::Light,
    desk: 0xebebec,       // surface.background
    sheet: 0xfafafa,      // editor.background
    raised: 0xebebec,     // elevated_surface.background
    text: 0x242529,       // text
    text_muted: 0x58585a, // text.muted
    text_faint: 0x7e8086, // text.placeholder
    accent: 0x5c78e2,     // players[0].cursor
    link: 0x5b79e3,       // syntax link_text
    selection: Some(Translucent {
        color: 0x5c78e2, // players[0].selection #5c78e23d
        alpha: 0x3d,
    }),
    red: 0xd36151,    // deleted, error
    green: 0x669f59,  // created, success
    yellow: 0xa48819, // modified, warning
    orange: 0xad6e25, // syntax number
    blue: 0x5c78e2,   // players[0].cursor
    purple: 0xa449ab, // syntax keyword
    lanes: [0x5c78e2, 0xd36151, 0x669f59, 0xa48819, 0xa449ab, 0x0997b3],
    syntax: Syntax {
        text: 0x242529,
        keyword: 0xa449ab,
        function: 0x5b79e3,
        ty: 0x3882b7,
        string: 0x649f57,
        number: 0xad6e25,
        constant: 0xc18401,
        property: 0xd3604f,
        punct: 0x242529,
        comment: 0xa2a3a7,
        tag: 0x5c78e2,
        heading: 0xd3604f, // title
    },
};
