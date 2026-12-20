//! Catppuccin Mocha (dark) and Latte (light).
//!
//! Source: the Catppuccin palette, <https://github.com/catppuccin/palette> (`palette.json`
//! 1.8.0), with roles from its style guide
//! (<https://github.com/catppuccin/catppuccin/blob/main/docs/style-guide.md>) and the
//! VS Code port's default accent, mauve (<https://github.com/catppuccin/vscode>). Read
//! 2026-12-05. Licence: MIT, Copyright (c) 2021 Catppuccin.
//!
//! Roles from the style guide: background panes are base, secondary panes mantle; body text
//! is text, labels subtext0, line numbers overlay1; links and properties blue; the
//! selection overlay2 at 25 %; keywords mauve, strings green, comments and braces overlay2,
//! numbers peach, functions blue, types yellow, headings start at red.
#![expect(
    clippy::unreadable_literal,
    reason = "colours are written as 0xrrggbb, like the upstream files"
)]

use super::palette::{Palette, Syntax, Translucent};
use crate::Appearance;

/// Catppuccin Mocha.
pub(super) const MOCHA: Palette = Palette {
    appearance: Appearance::Dark,
    desk: 0x181825,       // mantle
    sheet: 0x1e1e2e,      // base
    raised: 0x313244,     // surface0
    text: 0xcdd6f4,       // text
    text_muted: 0xa6adc8, // subtext0
    text_faint: 0x7f849c, // overlay1
    accent: 0xcba6f7,     // mauve
    link: 0x89b4fa,       // blue
    selection: Some(Translucent {
        color: 0x9399b2, // overlay2
        alpha: 0x40,
    }),
    red: 0xf38ba8,
    green: 0xa6e3a1,
    yellow: 0xf9e2af,
    orange: 0xfab387, // peach
    blue: 0x89b4fa,
    purple: 0xcba6f7, // mauve
    lanes: [0x89b4fa, 0xf5c2e7, 0xa6e3a1, 0xfab387, 0xcba6f7, 0x94e2d5],
    syntax: Syntax {
        text: 0xcdd6f4,
        keyword: 0xcba6f7,
        function: 0x89b4fa,
        ty: 0xf9e2af,
        string: 0xa6e3a1,
        number: 0xfab387,
        constant: 0xfab387,
        property: 0x89b4fa,
        punct: 0x9399b2,
        comment: 0x9399b2,
        tag: 0x89b4fa,
        heading: 0xf38ba8,
    },
};

/// Catppuccin Latte.
pub(super) const LATTE: Palette = Palette {
    appearance: Appearance::Light,
    desk: 0xe6e9ef,       // mantle
    sheet: 0xeff1f5,      // base
    raised: 0xeff1f5,     // base
    text: 0x4c4f69,       // text
    text_muted: 0x6c6f85, // subtext0
    text_faint: 0x8c8fa1, // overlay1
    accent: 0x8839ef,     // mauve
    link: 0x1e66f5,       // blue
    selection: Some(Translucent {
        color: 0x7c7f93, // overlay2
        alpha: 0x40,
    }),
    red: 0xd20f39,
    green: 0x40a02b,
    yellow: 0xdf8e1d,
    orange: 0xfe640b,
    blue: 0x1e66f5,
    purple: 0x8839ef,
    lanes: [0x1e66f5, 0xea76cb, 0x40a02b, 0xfe640b, 0x8839ef, 0x179299],
    syntax: Syntax {
        text: 0x4c4f69,
        keyword: 0x8839ef,
        function: 0x1e66f5,
        ty: 0xdf8e1d,
        string: 0x40a02b,
        number: 0xfe640b,
        constant: 0xfe640b,
        property: 0x1e66f5,
        punct: 0x7c7f93,
        comment: 0x7c7f93,
        tag: 0x1e66f5,
        heading: 0xd20f39,
    },
};
