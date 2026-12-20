//! Nord (dark) and Nord Light.
//!
//! Source: Nord for VS Code, <https://github.com/nordtheme/visual-studio-code>
//! (`themes/nord-color-theme.json` on `develop`), and the palette's usage notes,
//! <https://www.nordtheme.com/docs/colors-and-palettes>. Read 2026-12-13. Licence: MIT,
//! Copyright (c) 2016-present Sven Greb.
//!
//! Nord paints the side bar, activity bar and title bar the editor's colour, so the desk
//! equals the sheet and is stepped off it. Popups are `nord1`, the colour of its dropdowns
//! and notifications. Its focus border is that same near-background shade; the accent is
//! `nord8`, the colour of its badges, buttons and progress bar. Descriptions are the text
//! at 90 %, laid over the editor here.
//!
//! Nord publishes no light theme of its own. Nord Light is the palette used as its notes
//! describe a bright ambiance: `nord6` is the background, `nord4` the elevated surfaces
//! (status bars, panels and floating popups), `nord5` the selection, `nord0` plain text and
//! brackets, `nord2` and `nord3` the quieter text. Frost and Aurora keep the roles they have
//! in the dark theme ("used the same for both dark & bright ambiance designs"), and are
//! darkened where the bright background costs them their contrast.
#![expect(
    clippy::unreadable_literal,
    reason = "colours are written as 0xrrggbb, like the upstream files"
)]

use super::palette::{Palette, Syntax, Translucent};
use crate::Appearance;

/// Nord.
pub(super) const DARK: Palette = Palette {
    appearance: Appearance::Dark,
    desk: 0x2e3440, // nord0: sideBar.background (= activityBar, titleBar.active, editor)
    sheet: 0x2e3440, // nord0: editor.background
    raised: 0x3b4252, // nord1: dropdown.background, notifications.background
    text: 0xd8dee9, // nord4: editor.foreground
    text_muted: 0xc7cdd8, // descriptionForeground #d8dee9e6 over the editor
    text_faint: 0x4c566a, // nord3: editorLineNumber.foreground
    accent: 0x88c0d0, // nord8: badge.background, progressBar.background, button.background
    link: 0x88c0d0, // nord8: textLink.foreground
    selection: Some(Translucent {
        color: 0x434c5e, // nord2: editor.selectionBackground #434c5ecc
        alpha: 0xcc,
    }),
    red: 0xbf616a,   // nord11: gitDecoration.deletedResourceForeground, errorForeground
    green: 0xa3be8c, // nord14: gitDecoration.untrackedResourceForeground
    yellow: 0xebcb8b, // nord13: gitDecoration.modifiedResourceForeground
    orange: 0xd08770, // nord12: decorators and annotations
    blue: 0x81a1c1,  // nord9: terminal.ansiBlue
    purple: 0xb48ead, // nord15: terminal.ansiMagenta
    // nord9 (ansiBlue), nord11 (ansiRed), nord14 (ansiGreen), nord13 (ansiYellow), nord15
    // (ansiMagenta), nord8 (ansiCyan).
    lanes: [0x81a1c1, 0xbf616a, 0xa3be8c, 0xebcb8b, 0xb48ead, 0x88c0d0],
    syntax: Syntax {
        text: 0xd8dee9,     // nord4: editor.foreground, variable.other
        keyword: 0x81a1c1,  // nord9: keyword, storage
        function: 0x88c0d0, // nord8: entity.name.function, support.function
        ty: 0x8fbcbb,       // nord7: entity.name.class, support.type
        string: 0xa3be8c,   // nord14: string
        number: 0xb48ead,   // nord15: constant.numeric
        constant: 0x81a1c1, // nord9: constant.language
        property: 0xd8dee9, // nord4: variables, attributes and fields
        punct: 0xeceff4,    // nord6: punctuation
        comment: 0x616e88,  // comment (the port's brightened nord3)
        tag: 0x81a1c1,      // nord9: entity.name.tag
        heading: 0x88c0d0,  // nord8: markup.heading
    },
};

/// Nord Light.
pub(super) const LIGHT: Palette = Palette {
    appearance: Appearance::Light,
    desk: 0xd8dee9,       // nord4: status bars and panels
    sheet: 0xeceff4,      // nord6: background and area colouring
    raised: 0xd8dee9,     // nord4: modals and floating popups
    text: 0x2e3440,       // nord0: plain text
    text_muted: 0x434c5e, // nord2: subtle text
    text_faint: 0x4c566a, // nord3: the most subtle text
    accent: 0x88c0d0,     // nord8: the primary accent
    link: 0x88c0d0,       // nord8
    selection: Some(Translucent {
        color: 0xe5e9f0, // nord5: the active line and the selection
        alpha: 0xff,
    }),
    red: 0xbf616a,    // nord11: errors, deletions
    green: 0xa3be8c,  // nord14: additions
    yellow: 0xebcb8b, // nord13: warnings, modifications
    orange: 0xd08770, // nord12
    blue: 0x81a1c1,   // nord9
    purple: 0xb48ead, // nord15
    lanes: [0x81a1c1, 0xbf616a, 0xa3be8c, 0xebcb8b, 0xb48ead, 0x88c0d0],
    syntax: Syntax {
        text: 0x2e3440,     // nord0: plain text
        keyword: 0x81a1c1,  // nord9: keywords and operators
        function: 0x88c0d0, // nord8: declarations and calls of functions
        ty: 0x8fbcbb,       // nord7: classes and types
        string: 0xa3be8c,   // nord14: strings
        number: 0xb48ead,   // nord15: numbers
        constant: 0x81a1c1, // nord9: language constants, as in the dark theme
        property: 0x2e3440, // nord0: variables, attributes and fields are plain text
        punct: 0x2e3440,    // nord0: curly and square brackets
        comment: 0x4c566a,  // nord3: comments
        tag: 0x81a1c1,      // nord9: tags, as in the dark theme
        heading: 0x88c0d0,  // nord8: headings, as in the dark theme
    },
};
