//! Gruvbox, dark and light, medium contrast.
//!
//! Source: the original palette, <https://github.com/morhetz/gruvbox>
//! (`colors/gruvbox.vim`), with the scope mapping of the Gruvbox theme for VS Code,
//! <https://github.com/jdinhify/vscode-theme-gruvbox> (`src/colors/base.ts`,
//! `src/token-colors/base.ts`). Read 2026-12-05. Licences: MIT (the palette's README and
//! `package.json`, by Pavel Pertsev); MIT, Copyright (c) 2017 JD (the VS Code port).
//!
//! The VS Code port draws side bar and editor in the same colour; the desk is Gruvbox's own
//! hard background (dark) or soft background (light), so the sheet reads without an outline.
#![expect(
    clippy::unreadable_literal,
    reason = "colours are written as 0xrrggbb, like the upstream files"
)]

use super::palette::{Palette, Syntax, Translucent};
use crate::Appearance;

/// Gruvbox Dark.
pub(super) const DARK: Palette = Palette {
    appearance: Appearance::Dark,
    desk: 0x1d2021,       // dark0_hard
    sheet: 0x282828,      // dark0
    raised: 0x3c3836,     // dark1
    text: 0xebdbb2,       // light1
    text_muted: 0xa89984, // light4
    text_faint: 0x928374, // gray
    accent: 0x83a598,     // bright_blue (textLink.foreground)
    link: 0x83a598,
    selection: Some(Translucent {
        color: 0x689d6a, // editor.selectionBackground: neutral_aqua at 0x40
        alpha: 0x40,
    }),
    red: 0xfb4934,
    green: 0xb8bb26,
    yellow: 0xfabd2f,
    orange: 0xfe8019,
    blue: 0x83a598,
    purple: 0xd3869b,
    lanes: [0x83a598, 0xfb4934, 0xb8bb26, 0xfabd2f, 0xd3869b, 0x8ec07c],
    syntax: Syntax {
        text: 0xebdbb2,
        keyword: 0xfb4934,
        function: 0xfabd2f,
        ty: 0xfabd2f,
        string: 0xb8bb26,
        number: 0xd3869b,
        constant: 0xd3869b,
        property: 0x689d6a, // support.type.property-name
        punct: 0xa89984,
        comment: 0x928374,
        tag: 0x8ec07c,
        heading: 0x458588, // the port's "header" scope
    },
};

/// Gruvbox Light.
pub(super) const LIGHT: Palette = Palette {
    appearance: Appearance::Light,
    desk: 0xf2e5bc,       // light0_soft
    sheet: 0xfbf1c7,      // light0
    raised: 0xf9f5d7,     // light0_hard
    text: 0x3c3836,       // dark1
    text_muted: 0x7c6f64, // dark4
    text_faint: 0x928374, // gray
    accent: 0x076678,     // faded_blue (textLink.foreground)
    link: 0x076678,
    selection: Some(Translucent {
        color: 0x689d6a,
        alpha: 0x40,
    }),
    red: 0x9d0006,    // faded_red
    green: 0x79740e,  // faded_green
    yellow: 0xb57614, // faded_yellow
    orange: 0xaf3a03, // faded_orange
    blue: 0x076678,   // faded_blue
    purple: 0x8f3f71, // faded_purple
    lanes: [0x076678, 0x9d0006, 0x79740e, 0xb57614, 0x8f3f71, 0x427b58],
    syntax: Syntax {
        text: 0x3c3836,
        keyword: 0x9d0006,
        function: 0xb57614,
        ty: 0xb57614,
        string: 0x79740e,
        number: 0x8f3f71,
        constant: 0x8f3f71,
        property: 0x689d6a,
        punct: 0x7c6f64,
        comment: 0x928374,
        tag: 0x427b58,
        heading: 0x458588,
    },
};
