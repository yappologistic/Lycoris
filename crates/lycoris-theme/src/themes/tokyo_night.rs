//! Tokyo Night (the night style) and Tokyo Night Light.
//!
//! Source: Tokyo Night for VS Code,
//! <https://github.com/tokyo-night/tokyo-night-vscode-theme>
//! (`themes/tokyo-night-color-theme.json`, `themes/tokyo-night-light-color-theme.json`),
//! read 2026-12-05. Licence: MIT, Copyright (c) 2018-present Enkia. The light file declares
//! `"type": "dark"`; its colours are the light style's, and it is offered as a light theme.
#![expect(
    clippy::unreadable_literal,
    reason = "colours are written as 0xrrggbb, like the upstream files"
)]

use super::palette::{Palette, Syntax, Translucent};
use crate::Appearance;

/// Tokyo Night.
pub(super) const NIGHT: Palette = Palette {
    appearance: Appearance::Dark,
    desk: 0x16161e,       // sideBar.background
    sheet: 0x1a1b26,      // editor.background
    raised: 0x16161e,     // editorWidget.background, menu.background
    text: 0xa9b1d6,       // editor.foreground
    text_muted: 0x787c99, // foreground
    text_faint: 0x515670, // descriptionForeground
    accent: 0x7aa2f7,     // terminal.ansiBlue
    link: 0x6183bb,       // textLink.foreground
    selection: Some(Translucent {
        color: 0x515c7e, // editor.selectionBackground #515c7e4d
        alpha: 0x4d,
    }),
    red: 0xf7768e,
    green: 0x9ece6a, // string
    yellow: 0xe0af68,
    orange: 0xff9e64, // constant.numeric
    blue: 0x7aa2f7,
    purple: 0xbb9af7,
    lanes: [0x7aa2f7, 0xf7768e, 0x9ece6a, 0xe0af68, 0xbb9af7, 0x7dcfff],
    syntax: Syntax {
        text: 0xa9b1d6,
        keyword: 0xbb9af7,
        function: 0x7aa2f7,
        ty: 0x0db9d7, // support.class, support.type
        string: 0x9ece6a,
        number: 0xff9e64,
        constant: 0xff9e64,
        property: 0x7dcfff, // variable.other.property
        punct: 0x89ddff,
        comment: 0x51597d,
        tag: 0xf7768e,
        heading: 0x89ddff, // Markdown heading 1
    },
};

/// Tokyo Night Light.
pub(super) const LIGHT: Palette = Palette {
    // The file says "type": "dark", but its background is #e6e7ed: it is the light style.
    appearance: Appearance::Light,
    desk: 0xd6d8df,       // sideBar.background
    sheet: 0xe6e7ed,      // editor.background
    raised: 0xd6d8df,     // editorWidget.background, menu.background
    text: 0x343b59,       // editor.foreground
    text_muted: 0x363c4d, // foreground
    text_faint: 0x707280, // descriptionForeground
    accent: 0x2959aa,     // terminal.ansiBlue
    link: 0x2959aa,       // textLink.foreground
    selection: Some(Translucent {
        color: 0xacb0bf, // editor.selectionBackground #acb0bf40
        alpha: 0x40,
    }),
    red: 0x8c4351,    // terminal.ansiRed
    green: 0x385f0d,  // string
    yellow: 0x8f5e15, // terminal.ansiYellow
    orange: 0x965027, // constant.numeric
    blue: 0x2959aa,   // terminal.ansiBlue
    purple: 0x7b43ba, // terminal.ansiMagenta
    // terminal.ansiBlue, terminal.ansiRed, string, terminal.ansiYellow,
    // terminal.ansiMagenta, terminal.ansiCyan
    lanes: [0x2959aa, 0x8c4351, 0x385f0d, 0x8f5e15, 0x7b43ba, 0x006c86],
    syntax: Syntax {
        text: 0x343b59,     // editor.foreground
        keyword: 0x65359d,  // keyword ("Keyword")
        function: 0x2959aa, // entity.name.function ("Function Definition")
        ty: 0x006c86,       // support.class, support.type
        string: 0x385f0d,   // string ("String, Symbols")
        number: 0x965027,   // constant.numeric
        constant: 0x965027, // constant.language
        property: 0x0f4b6e, // variable.other.property
        punct: 0x006c86,    // keyword.operator, punctuation ("Operator, Misc", #006C86)
        comment: 0x888b94,  // comment
        tag: 0x8c4351,      // entity.name.tag
        heading: 0x363c4d,  // Markdown heading 1 (heading.1.markdown entity.name)
    },
};
