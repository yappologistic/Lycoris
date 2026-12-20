//! Dracula.
//!
//! Source: Dracula for VS Code, <https://github.com/dracula/visual-studio-code>
//! (`src/dracula.yml`), read 2026-12-05. Licence: MIT, Copyright (c) 2016 Dracula Theme.
//!
//! Dracula has no blue and a single grey (its comment colour, which serves as both quiet
//! text tiers); its cyan stands in for blue in hunk headers, "ours" conflict blocks and
//! the colour-blind palette, and its purple is the accent.
#![expect(
    clippy::unreadable_literal,
    reason = "colours are written as 0xrrggbb, like the upstream files"
)]

use super::palette::{Palette, Syntax, Translucent};
use crate::Appearance;

/// Dracula.
pub(super) const DARK: Palette = Palette {
    appearance: Appearance::Dark,
    desk: 0x21222c,       // sideBar.background (BGDark)
    sheet: 0x282a36,      // editor.background (BG)
    raised: 0x343746,     // dropdown.background (BGLight)
    text: 0xf8f8f2,       // FG
    text_muted: 0x6272a4, // COMMENT
    text_faint: 0x6272a4, // editorLineNumber.foreground (COMMENT)
    accent: 0xbd93f9,     // PURPLE
    link: 0x8be9fd,       // editorLink.activeForeground (CYAN)
    selection: Some(Translucent {
        color: 0x44475a, // editor.selectionBackground (SELECTION)
        alpha: 0xff,
    }),
    red: 0xff5555,
    green: 0x50fa7b,
    yellow: 0xf1fa8c,
    orange: 0xffb86c,
    blue: 0x8be9fd, // CYAN
    purple: 0xbd93f9,
    lanes: [0x8be9fd, 0xff79c6, 0x50fa7b, 0xffb86c, 0xbd93f9, 0xf1fa8c],
    syntax: Syntax {
        text: 0xf8f8f2,
        keyword: 0xff79c6,  // PINK
        function: 0x50fa7b, // GREEN
        ty: 0x8be9fd,       // CYAN
        string: 0xf1fa8c,   // YELLOW
        number: 0xbd93f9,   // PURPLE
        constant: 0xbd93f9,
        property: 0xf8f8f2, // support.variable.property
        punct: 0xf8f8f2,    // brackets
        comment: 0x6272a4,
        tag: 0xff79c6,
        heading: 0xbd93f9,
    },
};
