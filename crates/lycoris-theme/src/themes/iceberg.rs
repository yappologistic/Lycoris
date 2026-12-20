//! Iceberg Dark and Iceberg Light.
//!
//! Source: Iceberg for VS Code, <https://github.com/cocopon/vscode-iceberg-theme>
//! (`themes/iceberg.color-theme.json`, `themes/iceberg-light.color-theme.json`, version
//! 2.0.6, commit f36f0b2 on `main`), the official port of
//! <https://github.com/cocopon/iceberg.vim> by the same author, generated from its Vim
//! palettes. Read 2026-12-19. Licence: MIT (`LICENSE.txt`), Copyright (c) 2014 cocopon.
//!
//! Iceberg paints the side bar and activity bar the editor colour. Lycoris's desk sits on
//! the darker side of the sheet in a dark theme and on the duller side in a light one, so
//! it takes the upstream chrome that does: the dark theme's title and status bars, and the
//! light theme's widget shade (its current line, popups and, in Vim, the line-number
//! gutter; the light status bar is a heavier blue-grey band). Popups are
//! `editorWidget.background`. Text tiers are the foreground, `descriptionForeground` (the
//! comment grey) and the line numbers. Its buttons are the text colour, its focus border a
//! near-background shade; the accent is the blue of its progress bar and links.
//!
//! Iceberg has one warm hue: yellow is its terminal yellow (an orange, also its conflict
//! colour) and orange its bright yellow, a lighter step of the same hue.
//!
//! Syntax from the port's token rules: keywords, storage, tags and object keys blue,
//! strings cyan, constants and numbers purple, type annotations green, method definitions
//! and headings orange. Function and class names are plain text (`entity.name.function`,
//! `entity.name.class`), and stay so here; Iceberg colours methods only.
#![expect(
    clippy::unreadable_literal,
    reason = "colours are written as 0xrrggbb, like the upstream files"
)]

use super::palette::{Palette, Syntax, Translucent};
use crate::Appearance;

/// Iceberg Dark.
pub(super) const DARK: Palette = Palette {
    appearance: Appearance::Dark,
    desk: 0x0e1015,       // titleBar.activeBackground (= statusBar.background)
    sheet: 0x161821,      // editor.background (= sideBar.background)
    raised: 0x1e2132,     // editorWidget.background (= quickInput, menu)
    text: 0xc6c8d1,       // editor.foreground
    text_muted: 0x6b7089, // descriptionForeground
    text_faint: 0x444b71, // editorLineNumber.foreground
    accent: 0x84a0c6,     // progressBar.background (button.background is the text colour)
    link: 0x84a0c6,       // textLink.foreground
    selection: Some(Translucent {
        color: 0x272c42, // editor.selectionBackground
        alpha: 0xff,
    }),
    red: 0xe27878,    // gitDecoration.deletedResourceForeground
    green: 0xb4be82,  // gitDecoration.addedResourceForeground
    yellow: 0xe2a478, // terminal.ansiYellow (= conflictingResourceForeground)
    orange: 0xe9b189, // terminal.ansiBrightYellow
    blue: 0x84a0c6,   // terminal.ansiBlue
    purple: 0xa093c7, // terminal.ansiMagenta
    // ansiBlue, ansiRed, ansiGreen, ansiYellow, ansiMagenta, ansiCyan.
    lanes: [0x84a0c6, 0xe27878, 0xb4be82, 0xe2a478, 0xa093c7, 0x89b8c2],
    syntax: Syntax {
        text: 0xc6c8d1,     // text, variable
        keyword: 0x84a0c6,  // keyword, storage
        function: 0xc6c8d1, // entity.name.function (plain text)
        ty: 0xb4be82,       // meta.type.annotation, support.type.class.flowtype
        string: 0x89b8c2,   // string
        number: 0xa093c7,   // constant
        constant: 0xa093c7, // constant, support.constant
        property: 0x84a0c6, // meta.object-literal.key, support.type.property-name
        punct: 0xc6c8d1,    // punctuation.definition.block, meta.brace.square
        comment: 0x6b7089,  // comment
        tag: 0x84a0c6,      // entity.name.tag
        heading: 0xe2a478,  // markup.heading
    },
};

/// Iceberg Light.
pub(super) const LIGHT: Palette = Palette {
    appearance: Appearance::Light,
    desk: 0xdcdfe7, // editorWidget.background (= lineHighlightBackground, Vim's LineNr)
    sheet: 0xe8e9ec, // editor.background (= sideBar.background)
    raised: 0xdcdfe7, // editorWidget.background (= quickInput, menu)
    text: 0x33374c, // editor.foreground
    text_muted: 0x8389a3, // descriptionForeground
    text_faint: 0x9fa7bd, // editorLineNumber.foreground
    accent: 0x2d539e, // progressBar.background (button.background is the text colour)
    link: 0x2d539e, // textLink.foreground
    selection: Some(Translucent {
        color: 0xcacdd7, // editor.selectionBackground
        alpha: 0xff,
    }),
    red: 0xcc517a,    // gitDecoration.deletedResourceForeground
    green: 0x668e3d,  // gitDecoration.addedResourceForeground
    yellow: 0xc57339, // terminal.ansiYellow (= conflictingResourceForeground)
    orange: 0xb6662d, // terminal.ansiBrightYellow
    blue: 0x2d539e,   // terminal.ansiBlue
    purple: 0x7759b4, // terminal.ansiMagenta
    // ansiBlue, ansiRed, ansiGreen, ansiYellow, ansiMagenta, ansiCyan.
    lanes: [0x2d539e, 0xcc517a, 0x668e3d, 0xc57339, 0x7759b4, 0x3f83a6],
    syntax: Syntax {
        text: 0x33374c,     // text, variable
        keyword: 0x2d539e,  // keyword, storage
        function: 0x33374c, // entity.name.function (plain text)
        ty: 0x668e3d,       // meta.type.annotation, support.type.class.flowtype
        string: 0x3f83a6,   // string
        number: 0x7759b4,   // constant
        constant: 0x7759b4, // constant, support.constant
        property: 0x2d539e, // meta.object-literal.key, support.type.property-name
        punct: 0x33374c,    // punctuation.definition.block
        comment: 0x8389a3,  // comment
        tag: 0x2d539e,      // entity.name.tag
        heading: 0xc57339,  // markup.heading
    },
};
