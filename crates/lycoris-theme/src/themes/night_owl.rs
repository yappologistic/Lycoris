//! Night Owl and Light Owl.
//!
//! Source: Night Owl for VS Code, <https://github.com/sdras/night-owl-vscode-theme>
//! (`themes/Night Owl-color-theme.json`, `themes/Night Owl-Light-color-theme.json`, commit
//! cc291eb on `main`). Read 2026-12-05. Licence: MIT (`LICENSE.md`), Copyright (c) 2018
//! Sarah Drasner.
//!
//! Night Owl paints the side bar, activity bar, title bar and status bar the editor's
//! colour, so the desk equals the sheet and is stepped off it. Its focus border is a
//! near-background navy; its accent is the purple of its buttons and progress bar. It sets
//! no link colour, so links take the notification link's teal. Its terminal yellow is a
//! lime and its modified-file colour a blue, so yellow is the gutter's modified marker.
//!
//! Light Owl uses one text colour for the editor, descriptions, the side bar and inactive
//! tabs, so the muted text equals the text. Its accent is the teal of its buttons, badges
//! and progress bar; links take the notification link's purple; it sets no git decoration
//! colours, so red, green and yellow are its terminal colours. It has no orange; the
//! colour-blind removals take its terracotta string colour.
#![expect(
    clippy::unreadable_literal,
    reason = "colours are written as 0xrrggbb, like the upstream files"
)]

use super::palette::{Palette, Syntax, Translucent};
use crate::Appearance;

/// Night Owl.
pub(super) const DARK: Palette = Palette {
    appearance: Appearance::Dark,
    desk: 0x011627, // sideBar.background (= activityBar, titleBar.active, statusBar, editor)
    sheet: 0x011627, // editor.background
    raised: 0x021320, // editorWidget.background (quickInput.background unset)
    text: 0xd6deeb, // editor.foreground
    text_muted: 0x89a4bb, // sideBar.foreground (descriptionForeground unset)
    text_faint: 0x4b6479, // editorLineNumber.foreground
    accent: 0x7e57c2, // progress.background, button.hoverBackground (button.background #7e57c2cc)
    link: 0x80cbc4, // notificationLink.foreground (textLink.foreground unset)
    selection: Some(Translucent {
        color: 0x1d3b53, // editor.selectionBackground #1d3b53
        alpha: 0xff,
    }),
    red: 0xef5350, // gitDecoration.deletedResourceForeground #EF535090, errorForeground
    green: 0xc5e478, // gitDecoration.untrackedResourceForeground #c5e478ff
    yellow: 0xe2b93d, // editorGutter.modifiedBackground
    orange: 0xf78c6c, // syntax constant.numeric
    blue: 0x82aaff, // terminal.ansiBlue
    purple: 0xc792ea, // terminal.ansiMagenta
    lanes: [
        0x82aaff, // terminal.ansiBlue
        0xff5874, // syntax constant.language.boolean / .null (the theme's rose)
        0xc5e478, // gitDecoration.untrackedResourceForeground
        0xe2b93d, // editorGutter.modifiedBackground
        0xc792ea, // terminal.ansiMagenta
        0x21c7a8, // terminal.ansiCyan
    ],
    syntax: Syntax {
        text: 0xd6deeb,     // editor.foreground (tokenColors global settings)
        keyword: 0xc792ea,  // keyword, storage
        function: 0x82aaff, // entity.name.function ("Entity Name Function", the later rule)
        ty: 0xffcb8b,       // entity.name.class, entity.name.type.ts
        string: 0xecc48d,   // string, string.quoted
        number: 0xf78c6c,   // constant.numeric
        constant: 0xff5874, // constant.language.boolean, constant.language.null
        property: 0xbaebe2, // variable.other.property
        punct: 0xd6deeb,    // meta.brace, punctuation.terminator.expression
        comment: 0x637777,  // comment
        tag: 0xcaece6,      // entity.name.tag
        heading: 0x82b1ff,  // markup.heading
    },
};

/// Light Owl.
pub(super) const LIGHT: Palette = Palette {
    appearance: Appearance::Light,
    desk: 0xf0f0f0,       // sideBar.background
    sheet: 0xfbfbfb,      // editor.background
    raised: 0xf0f0f0,     // editorWidget.background (quickInput.background unset)
    text: 0x403f53,       // editor.foreground
    text_muted: 0x403f53, // descriptionForeground (= sideBar.foreground, tab.inactiveForeground)
    text_faint: 0x90a7b2, // editorLineNumber.foreground
    accent: 0x2aa298,     // button.background (= badge.background, progressBar.background)
    link: 0x994cc3,       // notificationLink.foreground (textLink.foreground unset)
    selection: Some(Translucent {
        color: 0xe0e0e0, // editor.selectionBackground #E0E0E0
        alpha: 0xff,
    }),
    red: 0xde3d3b,    // terminal.ansiRed
    green: 0x08916a,  // terminal.ansiGreen
    yellow: 0xe0af02, // terminal.ansiYellow
    orange: 0xc96765, // syntax string.quoted (no orange in the theme)
    blue: 0x288ed7,   // terminal.ansiBlue
    purple: 0x994cc3, // syntax keyword (terminal.ansiMagenta is a pink)
    lanes: [
        0x288ed7, // terminal.ansiBlue
        0xd6438a, // terminal.ansiMagenta (the theme's rose)
        0x08916a, // terminal.ansiGreen
        0xe0af02, // terminal.ansiYellow
        0x994cc3, // syntax keyword
        0x2aa298, // terminal.ansiCyan
    ],
    syntax: Syntax {
        text: 0x403f53,     // editor.foreground (tokenColors global settings)
        keyword: 0x994cc3,  // keyword, storage
        function: 0x4876d6, // entity.name.function ("Entity Name Function", the later rule)
        ty: 0x111111,       // entity.name.class, entity.name.type.ts
        string: 0xc96765,   // string.quoted (bare `string` is #4876d6)
        number: 0xaa0982,   // constant.numeric
        constant: 0xbc5454, // constant.language.boolean, constant.language.null
        property: 0x0c969b, // variable.other.property (= support.type.property-name)
        punct: 0x403f53,    // meta.brace, punctuation.terminator.expression
        comment: 0x989fb1,  // comment
        tag: 0x994cc3,      // entity.name.tag
        heading: 0x4876d6,  // markup.heading
    },
};
