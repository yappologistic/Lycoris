//! Solarized Dark and Solarized Light.
//!
//! Source: Ethan Schoonover's palette, <https://github.com/altercation/solarized>
//! (README, "The Values"), with the scope mapping of VS Code's built-in Solarized Dark and
//! Solarized Light,
//! <https://github.com/microsoft/vscode/blob/main/extensions/theme-solarized-dark/themes/solarized-dark-color-theme.json>,
//! <https://github.com/microsoft/vscode/blob/main/extensions/theme-solarized-light/themes/solarized-light-color-theme.json>.
//! Read 2026-12-05. Licences: MIT, Copyright (c) 2011 Ethan Schoonover; MIT, Copyright (c)
//! 2015 - present Microsoft Corporation.
//!
//! Solarized's body text (base00) is just under 4.5:1 on its background by design; the
//! adjustment test lists what that moved.
//!
//! VS Code's dark variant uses two colours that are not Solarized base values: the side bar
//! and widgets are `#00212b`, darker than base03, and the selection is `#274642`. They are
//! copied as VS Code gives them.
#![expect(
    clippy::unreadable_literal,
    reason = "colours are written as 0xrrggbb, like the upstream files"
)]

use super::palette::{Palette, Syntax, Translucent};
use crate::Appearance;

/// Solarized Dark.
pub(super) const DARK: Palette = Palette {
    appearance: Appearance::Dark,
    desk: 0x00212b,       // sideBar.background (not a base value; darker than base03)
    sheet: 0x002b36,      // base03 (editor.background)
    raised: 0x00212b,     // editorWidget.background
    text: 0x839496,       // base0 (editor.foreground)
    text_muted: 0x93a1a1, // base1: emphasized content (README: light's base01, inverted)
    text_faint: 0x586e75, // base01: comments, secondary content
    accent: 0x268bd2,     // blue
    link: 0x268bd2,       // blue (the file has no textLink.foreground)
    selection: Some(Translucent {
        color: 0x274642, // editor.selectionBackground #274642 (no alpha: opaque)
        alpha: 0xff,
    }),
    red: 0xdc322f,    // red
    green: 0x859900,  // green
    yellow: 0xb58900, // yellow
    orange: 0xcb4b16, // orange
    blue: 0x268bd2,   // blue
    purple: 0x6c71c4, // violet
    // blue, magenta, green, yellow, violet, cyan
    lanes: [0x268bd2, 0xd33682, 0x859900, 0xb58900, 0x6c71c4, 0x2aa198],
    syntax: Syntax {
        text: 0x839496,     // default tokenColors foreground (base0)
        keyword: 0x859900,  // keyword
        function: 0x268bd2, // entity.name.function
        ty: 0xcb4b16,       // entity.name.class, entity.name.type
        string: 0x2aa198,   // string
        number: 0xd33682,   // constant.numeric
        constant: 0xb58900, // constant.language
        property: 0x268bd2, // variable.other
        punct: 0x839496,    // no punctuation/operator scope: the default foreground
        comment: 0x586e75,  // comment
        tag: 0x268bd2,      // entity.name.tag
        heading: 0x268bd2,  // markup.heading
    },
};

/// Solarized Light.
pub(super) const LIGHT: Palette = Palette {
    appearance: Appearance::Light,
    desk: 0xeee8d5,       // base2 (sideBar.background)
    sheet: 0xfdf6e3,      // base3 (editor.background)
    raised: 0xeee8d5,     // editorWidget.background
    text: 0x657b83,       // base00 (editor.foreground)
    text_muted: 0x586e75, // base01: secondary content set apart
    text_faint: 0x93a1a1, // base1: comments, secondary content
    accent: 0x268bd2,     // blue
    link: 0x268bd2,
    selection: Some(Translucent {
        color: 0xeee8d5, // editor.selectionBackground (base2)
        alpha: 0xff,
    }),
    red: 0xdc322f,
    green: 0x859900,
    yellow: 0xb58900,
    orange: 0xcb4b16,
    blue: 0x268bd2,
    purple: 0x6c71c4, // violet
    lanes: [0x268bd2, 0xd33682, 0x859900, 0xb58900, 0x6c71c4, 0x2aa198],
    syntax: Syntax {
        text: 0x657b83,
        keyword: 0x859900,
        function: 0x268bd2,
        ty: 0xcb4b16,
        string: 0x2aa198,
        number: 0xd33682,
        constant: 0xb58900,
        property: 0x268bd2, // variable
        punct: 0x657b83,
        comment: 0x93a1a1,
        tag: 0x268bd2,
        heading: 0x268bd2,
    },
};
