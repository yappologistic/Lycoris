//! Horizon Dark and Horizon Bright.
//!
//! Source: Horizon for VS Code, <https://github.com/jolaleye/horizon-theme-vscode>
//! (`themes/horizon.json`, `themes/horizon-bright.json`, built from `src/dark/globals.json`
//! and `src/bright/globals.json`; version 2.0.2, commit 5ae91b6 on `master`). Read
//! 2026-12-19. Licence: MIT (`LICENSE`), Copyright (c) 2018 Jonathan Olaleye.
//!
//! Horizon paints the side bar, activity bar, title bar and status bar the editor colour,
//! so the desk equals the sheet and is stepped off it; popups are `backgroundAlt`
//! (`editorWidget.background`). Its text tiers are one foreground at three opacities, laid
//! over the editor here: full for text, `B3` (section headers) for secondary text and `80`
//! (the active line number, side bar items) for quiet text; its plain line numbers, at
//! `1A`, are ornament. The accent and links are its pink: the cursor, progress bar, badges
//! and links. Many of its colours are translucent (syntax at `E6`, comments at `4D` or
//! `80`); each is laid over the editor.
//!
//! In Horizon Dark, yellow is the modified-file peach (its `warning` colour is a green);
//! orange is the apricot of its constants; purple the lavender of its keywords (its
//! terminal magenta is a pink).
//!
//! Horizon Bright keeps the dark theme's interface hues (errors, git decorations, the
//! terminal), pastels drawn for a dark background; only its syntax palette was drawn for
//! the light one. So its hues come from that syntax palette where it has the hue: red is
//! crimson, orange tango, purple amethyst. It has no blue: elm, the teal of its functions
//! (the same hue as its terminal blue), stands in, and the teal lane takes its terminal
//! magenta instead of repeating it. Green is its git green and yellow its modified-file
//! brown. The derivation darkens the pastels it keeps.
#![expect(
    clippy::unreadable_literal,
    reason = "colours are written as 0xrrggbb, like the upstream files"
)]

use super::palette::{Palette, Syntax, Translucent};
use crate::Appearance;

/// Horizon Dark.
pub(super) const DARK: Palette = Palette {
    appearance: Appearance::Dark,
    desk: 0x1c1e26, // sideBar.background (= activityBar, titleBar.active, statusBar, editor)
    sheet: 0x1c1e26, // editor.background
    raised: 0x232530, // editorWidget.background (= dropdown.background, backgroundAlt)
    text: 0xd5d8da, // foreground (editor.foreground unset)
    text_muted: 0x9ea1a4, // sideBarSectionHeader.foreground #D5D8DAB3 over the editor
    text_faint: 0x797b80, // editorLineNumber.activeForeground #D5D8DA80 (= sideBar.foreground)
    accent: 0xe95378, // editorCursor.foreground (= progressBar, activityBarBadge)
    link: 0xe95378, // textLink.foreground
    selection: Some(Translucent {
        color: 0x2e303e, // editor.selectionBackground #2E303EB3
        alpha: 0xb3,
    }),
    red: 0xf43e5c,    // gitDecoration.deletedResourceForeground (= errorForeground)
    green: 0x27d797,  // gitDecoration.untrackedResourceForeground (added is it at B3)
    yellow: 0xfab38e, // gitDecoration.modifiedResourceForeground (tertiaryAccent)
    orange: 0xf09483, // syntax apricot (constant)
    blue: 0x26bbd9,   // terminal.ansiBlue
    purple: 0xb877db, // syntax lavender (keyword; terminal.ansiMagenta is a pink)
    lanes: [
        0x26bbd9, // terminal.ansiBlue
        0xe95678, // terminal.ansiRed (cranberry)
        0x29d398, // terminal.ansiGreen
        0xfab795, // terminal.ansiYellow (rosebud)
        0xb877db, // syntax lavender
        0x59e1e3, // terminal.ansiCyan
    ],
    syntax: Syntax {
        text: 0xd5d8da,     // foreground
        keyword: 0xa96ec9,  // keyword, storage #B877DBE6 over the editor
        function: 0x24a2ad, // entity.name.function #25B0BCE6 over the editor
        ty: 0xe4b28f,       // entity.name.type #FAC29AE6 over the editor
        string: 0xe4a88a,   // string.quoted, string.template #FAB795E6 over the editor
        number: 0xdb887a,   // constant #F09483E6 over the editor
        constant: 0xdb887a, // constant #F09483E6 over the editor
        property: 0xd55170, // support.type.property-name, meta.object-literal.key #E95678E6
        punct: 0xbbbbbb,    // punctuation.separator, keyword.operator
        comment: 0x4c4d53,  // comment #BBBBBB4D over the editor
        tag: 0xd55170,      // entity.name.tag #E95678E6 over the editor
        heading: 0xd55170,  // markup.heading #E95678E6 over the editor
    },
};

/// Horizon Bright.
pub(super) const BRIGHT: Palette = Palette {
    appearance: Appearance::Light,
    desk: 0xfdf0ed, // sideBar.background (= activityBar, titleBar.active, statusBar, editor)
    sheet: 0xfdf0ed, // editor.background
    raised: 0xfadad1, // editorWidget.background (= dropdown.background, backgroundAlt)
    text: 0x06060c, // foreground (editor.foreground unset)
    text_muted: 0x504c4f, // sideBarSectionHeader.foreground #06060CB3 over the editor
    text_faint: 0x817b7c, // editorLineNumber.activeForeground #06060C80 over the editor
    accent: 0xe84a72, // editorCursor.foreground (= progressBar, activityBarBadge)
    link: 0xe84a72, // textLink.foreground
    selection: Some(Translucent {
        color: 0xf9cbbe, // editor.selectionBackground #F9CBBE80
        alpha: 0x80,
    }),
    red: 0xda103f,    // syntax crimson (errorForeground #F43E5C is the dark theme's)
    green: 0x1eb980,  // gitDecoration.untrackedResourceForeground (added is it at B3)
    yellow: 0xaf5427, // gitDecoration.modifiedResourceForeground (tertiaryAccent)
    orange: 0xf6661e, // syntax tango (strings)
    blue: 0x1d8991,   // syntax elm (functions; no blue in the theme)
    purple: 0x8a31b9, // syntax amethyst (keyword)
    lanes: [
        0x1d8991, // syntax elm
        0xda103f, // syntax crimson
        0x1eb980, // gitDecoration.untrackedResourceForeground
        0xf77d26, // syntax jaffa
        0x8a31b9, // syntax amethyst
        0xee64ac, // terminal.ansiMagenta (elm already stands in for the cool hues)
    ],
    syntax: Syntax {
        text: 0x06060c,     // foreground
        keyword: 0x8a31b9,  // keyword, storage
        function: 0x1d8991, // entity.name.function, support.function
        ty: 0xf77d26,       // entity.name.type
        string: 0xf6661e,   // string.quoted, string.template
        number: 0xdc3318,   // constant
        constant: 0xdc3318, // constant
        property: 0xda103f, // support.type.property-name, meta.object-literal.key
        punct: 0x333333,    // punctuation.separator, keyword.operator
        comment: 0x989190,  // comment #33333380 over the editor
        tag: 0xda103f,      // entity.name.tag
        heading: 0xda103f,  // markup.heading
    },
};
