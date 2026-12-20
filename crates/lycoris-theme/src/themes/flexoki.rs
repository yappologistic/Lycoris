//! Flexoki Dark and Flexoki Light.
//!
//! Source: Flexoki, <https://github.com/kepano/flexoki>: the palette and its mappings table
//! (`README.md`, <https://stephango.com/flexoki>) and the VS Code port in the same
//! repository (`vscode/Flexoki-Dark-color-theme.json`, `Flexoki-Light-color-theme.json`).
//! Read 2026-12-13. Licence: MIT, Copyright (c) 2023 Steph Ango.
//!
//! Roles from the mappings table: `bg` is the main background and `bg-2` the secondary one,
//! which the port gives its widgets and dropdowns and Lycoris also its desk; `tx`, `tx-2`
//! and `tx-3` are primary, muted and faint text; cyan is "links, active states", so it is
//! the accent, as on the port's buttons and badges. The dark theme uses the 400 accents,
//! the light theme the 600 ones. The selection is the text colour at the port's opacity.
//! Syntax follows the table: keywords green, functions orange, constants yellow, strings
//! cyan, variables' properties blue, numbers purple, punctuation `tx-2`, language features
//! (the heading marker) magenta. Types are yellow and comments `tx-2`, as in the port.
#![expect(
    clippy::unreadable_literal,
    reason = "colours are written as 0xrrggbb, like the upstream files"
)]

use super::palette::{Palette, Syntax, Translucent};
use crate::Appearance;

/// Flexoki Dark.
pub(super) const DARK: Palette = Palette {
    appearance: Appearance::Dark,
    desk: 0x1c1b1a,       // bg-2: base-950
    sheet: 0x100f0f,      // bg: black (editor.background)
    raised: 0x1c1b1a,     // bg-2 (editorWidget.background, dropdown.background)
    text: 0xcecdc3,       // tx: base-200
    text_muted: 0x878580, // tx-2: base-500
    text_faint: 0x575653, // tx-3: base-700
    accent: 0x3aa99f,     // cy: cyan-400 (button.background, badge.background)
    link: 0x3aa99f,       // cy: links
    selection: Some(Translucent {
        color: 0xcecdc3, // editor.selectionBackground #CECDC333
        alpha: 0x33,
    }),
    red: 0xd14d41,    // re: red-400 (editorGutter.deletedBackground)
    green: 0x879a39,  // gr: green-400 (editorGutter.addedBackground)
    yellow: 0xd0a215, // ye: yellow-400
    orange: 0xda702c, // or: orange-400 (editorWarning.foreground)
    blue: 0x4385be,   // bl: blue-400
    purple: 0x8b7ec8, // pu: purple-400
    lanes: [0x4385be, 0xd14d41, 0x879a39, 0xd0a215, 0x8b7ec8, 0x3aa99f],
    syntax: Syntax {
        text: 0xcecdc3,     // tx (variable)
        keyword: 0x879a39,  // gr (keyword)
        function: 0xda702c, // or (entity.name.function)
        ty: 0xd0a215,       // ye (entity.name.type, support.type)
        string: 0x3aa99f,   // cy (string)
        number: 0x8b7ec8,   // pu (constant.numeric)
        constant: 0xd0a215, // ye (constant.language)
        property: 0x4385be, // bl (variable.other.property)
        punct: 0x878580,    // tx-2 (punctuation)
        comment: 0x878580,  // tx-2 (comment)
        tag: 0x4385be,      // bl (entity.name.tag)
        heading: 0xce5d97,  // ma: magenta-400 (punctuation.definition.heading)
    },
};

/// Flexoki Light.
pub(super) const LIGHT: Palette = Palette {
    appearance: Appearance::Light,
    desk: 0xf2f0e5,       // bg-2: base-50
    sheet: 0xfffcf0,      // bg: paper (editor.background)
    raised: 0xf2f0e5,     // bg-2 (editorWidget.background, dropdown.background)
    text: 0x100f0f,       // tx: black
    text_muted: 0x6f6e69, // tx-2: base-600
    text_faint: 0xb7b5ac, // tx-3: base-300
    accent: 0x24837b,     // cy: cyan-600 (button.background, badge.background)
    link: 0x24837b,       // cy: links
    selection: Some(Translucent {
        color: 0x100f0f, // editor.selectionBackground #100F0F44
        alpha: 0x44,
    }),
    red: 0xaf3029,    // re: red-600
    green: 0x66800b,  // gr: green-600
    yellow: 0xad8301, // ye: yellow-600
    orange: 0xbc5215, // or: orange-600
    blue: 0x205ea6,   // bl: blue-600
    purple: 0x5e409d, // pu: purple-600
    lanes: [0x205ea6, 0xaf3029, 0x66800b, 0xad8301, 0x5e409d, 0x24837b],
    syntax: Syntax {
        text: 0x100f0f,     // tx
        keyword: 0x66800b,  // gr
        function: 0xbc5215, // or
        ty: 0xad8301,       // ye
        string: 0x24837b,   // cy
        number: 0x5e409d,   // pu
        constant: 0xad8301, // ye
        property: 0x205ea6, // bl
        punct: 0x6f6e69,    // tx-2
        comment: 0x6f6e69,  // tx-2
        tag: 0x205ea6,      // bl
        heading: 0xa02f6f,  // ma: magenta-600
    },
};
