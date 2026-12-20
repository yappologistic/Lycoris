//! Vitesse Dark and Vitesse Light.
//!
//! Source: Vitesse for VS Code, <https://github.com/antfu/vscode-theme-vitesse>
//! (`themes/vitesse-dark.json`, `themes/vitesse-light.json`, generated from
//! `scripts/colors.ts`; commit 2862595 on `main`). Read 2026-12-19. Licence: MIT
//! (`LICENSE.md`), Copyright (c) 2020 Primer, Copyright (c) 2021 Anthony Fu.
//!
//! Vitesse paints every surface (side bar, activity bar, title bar, status bar, panels and
//! widgets) the editor colour, so the desk equals the sheet and is stepped off it. Its one
//! lifted shade is `activeBackground` (the current line, the selected list row and quick
//! input item): the dark theme's popups take it, so a menu reads off the sheet as
//! Lycoris's own dark popups do; the light theme keeps its white widgets, as Lycoris's own
//! light popups are white. Text tiers are its foreground, `descriptionForeground` and the
//! line numbers, each a translucent foreground laid over the editor here. The accent and
//! links are `primary`, the green of its buttons, progress bar and links; the selection is
//! translucent, as upstream.
//!
//! Vitesse marks modified files blue, so yellow is its terminal yellow; its conflict colour
//! is the orange. It has no violet: merged and the violet lane take its magenta.
//!
//! Syntax from its token rules: keywords, language constants, tags and headings green,
//! functions a lighter green, types teal, strings a terracotta, numbers a blue-green,
//! properties olive, punctuation and comments grey.
#![expect(
    clippy::unreadable_literal,
    reason = "colours are written as 0xrrggbb, like the upstream files"
)]

use super::palette::{Palette, Syntax, Translucent};
use crate::Appearance;

/// Vitesse Dark.
pub(super) const DARK: Palette = Palette {
    appearance: Appearance::Dark,
    desk: 0x121212, // sideBar.background (= activityBar, titleBar.active, statusBar, editor)
    sheet: 0x121212, // editor.background
    raised: 0x181818, // activeBackground (list.activeSelectionBackground; widgets are #121212)
    text: 0xcecabe, // editor.foreground #dbd7caee over the editor
    text_muted: 0x858480, // descriptionForeground #dedcd590 over the editor
    text_faint: 0x52514f, // editorLineNumber.foreground #dedcd550 over the editor
    accent: 0x4d9375, // button.background (= progressBar.background, activityBar.activeBorder)
    link: 0x4d9375, // textLink.foreground
    selection: Some(Translucent {
        color: 0xeeeeee, // editor.selectionBackground #eeeeee18
        alpha: 0x18,
    }),
    red: 0xcb7676,    // gitDecoration.deletedResourceForeground (= errorForeground)
    green: 0x4d9375,  // gitDecoration.addedResourceForeground
    yellow: 0xe6cc77, // terminal.ansiYellow (modified files are blue)
    orange: 0xd4976c, // gitDecoration.conflictingResourceForeground
    blue: 0x6394bf,   // gitDecoration.modifiedResourceForeground (= terminal.ansiBlue)
    purple: 0xd9739f, // terminal.ansiMagenta (no violet in the theme)
    // ansiBlue, ansiRed, ansiGreen, ansiYellow, ansiMagenta, ansiCyan.
    lanes: [0x6394bf, 0xcb7676, 0x4d9375, 0xe6cc77, 0xd9739f, 0x5eaab5],
    syntax: Syntax {
        text: 0xcecabe,     // editor.foreground #dbd7caee over the editor
        keyword: 0x4d9375,  // keyword
        function: 0x80a665, // entity.name.function
        ty: 0x5da994,       // entity.name.type, support.type.primitive
        string: 0xc98a7d,   // string
        number: 0x4c9a91,   // constant.numeric
        constant: 0x4d9375, // constant.language, constant.language.boolean
        property: 0xb8a965, // property, meta.property-name, meta.object-literal.key
        punct: 0x666666,    // punctuation, meta.brace, delimiter
        comment: 0x687668,  // comment #758575dd over the editor
        tag: 0x4d9375,      // entity.name.tag
        heading: 0x4d9375,  // markup.heading
    },
};

/// Vitesse Light.
pub(super) const LIGHT: Palette = Palette {
    appearance: Appearance::Light,
    desk: 0xffffff, // sideBar.background (= activityBar, titleBar.active, statusBar, editor)
    sheet: 0xffffff, // editor.background
    raised: 0xffffff, // editorWidget.background (= quickInput.background)
    text: 0x393a34, // editor.foreground
    text_muted: 0x8f908c, // descriptionForeground #393a3490 over the editor
    text_faint: 0xc1c1bf, // editorLineNumber.foreground #393a3450 over the editor
    accent: 0x1c6b48, // button.background (primary)
    link: 0x1c6b48, // textLink.foreground
    selection: Some(Translucent {
        color: 0x222222, // editor.selectionBackground #22222218
        alpha: 0x18,
    }),
    red: 0xab5959,    // gitDecoration.deletedResourceForeground (= errorForeground)
    green: 0x1e754f,  // gitDecoration.addedResourceForeground
    yellow: 0xbda437, // terminal.ansiYellow (modified files are blue)
    orange: 0xa65e2b, // gitDecoration.conflictingResourceForeground
    blue: 0x296aa3,   // gitDecoration.modifiedResourceForeground (= terminal.ansiBlue)
    purple: 0xa13865, // terminal.ansiMagenta (no violet in the theme)
    // ansiBlue, ansiRed, ansiGreen, ansiYellow, ansiMagenta, ansiCyan.
    lanes: [0x296aa3, 0xab5959, 0x1e754f, 0xbda437, 0xa13865, 0x2993a3],
    syntax: Syntax {
        text: 0x393a34,     // editor.foreground
        keyword: 0x1e754f,  // keyword
        function: 0x59873a, // entity.name.function
        ty: 0x2e8f82,       // entity.name.type, support.type.primitive
        string: 0xb56959,   // string
        number: 0x2f798a,   // constant.numeric
        constant: 0x1e754f, // constant.language, constant.language.boolean
        property: 0x998418, // property, meta.property-name, meta.object-literal.key
        punct: 0x999999,    // punctuation, meta.brace, delimiter
        comment: 0xa0ada0,  // comment
        tag: 0x1e754f,      // entity.name.tag
        heading: 0x1c6b48,  // markup.heading
    },
};
