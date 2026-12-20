//! Rosé Pine (dark) and Rosé Pine Dawn (light).
//!
//! Source: the Rosé Pine palette, <https://github.com/rose-pine/palette> (`palette.json`
//! and `source/index.ts`, which add the highlight roles), with roles from the official
//! VS Code port, <https://github.com/rose-pine/vscode> (`themes/_pinecone-color-theme.json`,
//! the template every variant is generated from, and `pinecone.config.js`, which names
//! rose the primary colour and iris the secondary). Read 2026-12-05. Licence: MIT,
//! Copyright (c) mvllow (palette); MIT, Copyright (c) 2021 Rosé Pine (VS Code port).
//!
//! Roles from the port: the editor, side bar and status bar are base, panels and every
//! popup surface; descriptions are subtle, line numbers subtle, comments muted; buttons,
//! badges and the progress bar are the primary, rose; links the secondary, iris; the
//! selection highlightMed, which the port writes as muted at the palette's alpha. Git
//! additions are foam, changes rose, deletions love. Keywords pine, strings gold, names
//! (functions included) rose, types, tags and headings foam, numbers and booleans rose,
//! punctuation subtle.
#![expect(
    clippy::unreadable_literal,
    reason = "colours are written as 0xrrggbb, like the upstream files"
)]

use super::palette::{Palette, Syntax, Translucent};
use crate::Appearance;

/// Rosé Pine (the main variant).
pub(super) const MAIN: Palette = Palette {
    appearance: Appearance::Dark,
    desk: 0x1f1d2e,       // surface (panel.background; sideBar.background is base)
    sheet: 0x191724,      // base (editor.background)
    raised: 0x1f1d2e,     // surface (editorWidget, menu, quickInput.background)
    text: 0xe0def4,       // text (editor.foreground)
    text_muted: 0x908caa, // subtle (descriptionForeground)
    text_faint: 0x6e6a86, // muted (low-contrast foreground; the port's line numbers are subtle)
    accent: 0xebbcba,     // rose ($primary: button, badge, progressBar.background)
    link: 0xc4a7e7,       // iris ($secondary: textLink.foreground)
    selection: Some(Translucent {
        color: 0x6e6a86, // highlightMed #6e6a8633 (editor.selectionBackground)
        alpha: 0x33,
    }),
    red: 0xeb6f92,    // love (editorGutter.deletedBackground, errors)
    green: 0x9ccfd8,  // foam (editorGutter.addedBackground, gitDecoration added)
    yellow: 0xebbcba, // rose (gitDecoration.modifiedResourceForeground, gutter modified)
    orange: 0xebbcba, // rose (charts.orange; the palette has no orange)
    blue: 0x31748f,   // pine: the palette's blue (the port's charts.blue is foam, its additions)
    purple: 0xc4a7e7, // iris (charts.purple; the palette's git merge)
    // The port's terminal colours: blue foam, red love, green pine, yellow gold,
    // magenta iris, cyan rose.
    lanes: [0x9ccfd8, 0xeb6f92, 0x31748f, 0xf6c177, 0xc4a7e7, 0xebbcba],
    syntax: Syntax {
        text: 0xe0def4,     // text (editor.foreground, variable.other)
        keyword: 0x31748f,  // pine (keyword, storage.type, storage.modifier)
        function: 0xebbcba, // rose (entity.name, which covers entity.name.function)
        ty: 0x9ccfd8,       // foam (entity.name.type)
        string: 0xf6c177,   // gold (string)
        number: 0xebbcba,   // rose (constant.numeric)
        constant: 0xebbcba, // rose (constant.language)
        property: 0x9ccfd8, // foam (support, e.g. JSON keys; meta.property-name.css)
        punct: 0x908caa,    // subtle (punctuation)
        comment: 0x6e6a86,  // muted (comment)
        tag: 0x9ccfd8,      // foam (entity.name.tag)
        heading: 0x9ccfd8,  // foam (entity.name.section; markup.heading is only bold)
    },
};

/// Rosé Pine Dawn.
pub(super) const DAWN: Palette = Palette {
    appearance: Appearance::Light,
    desk: 0xfffaf3,       // surface (panel.background; sideBar.background is base)
    sheet: 0xfaf4ed,      // base (editor.background)
    raised: 0xfffaf3,     // surface (editorWidget, menu, quickInput.background)
    text: 0x575279,       // text (editor.foreground)
    text_muted: 0x797593, // subtle (descriptionForeground)
    text_faint: 0x9893a5, // muted (low-contrast foreground; the port's line numbers are subtle)
    accent: 0xd7827e,     // rose ($primary: button, badge, progressBar.background)
    link: 0x907aa9,       // iris ($secondary: textLink.foreground)
    selection: Some(Translucent {
        color: 0x6e6a86, // highlightMed #6e6a8614 (editor.selectionBackground)
        alpha: 0x14,
    }),
    red: 0xb4637a,    // love (editorGutter.deletedBackground, errors)
    green: 0x56949f,  // foam (editorGutter.addedBackground, gitDecoration added)
    yellow: 0xd7827e, // rose (gitDecoration.modifiedResourceForeground, gutter modified)
    orange: 0xd7827e, // rose (charts.orange; the palette has no orange)
    blue: 0x286983,   // pine: the palette's blue (the port's charts.blue is foam, its additions)
    purple: 0x907aa9, // iris (charts.purple; the palette's git merge)
    // The port's terminal colours: blue foam, red love, green pine, yellow gold,
    // magenta iris, cyan rose.
    lanes: [0x56949f, 0xb4637a, 0x286983, 0xea9d34, 0x907aa9, 0xd7827e],
    syntax: Syntax {
        text: 0x575279,     // text (editor.foreground, variable.other)
        keyword: 0x286983,  // pine (keyword, storage.type, storage.modifier)
        function: 0xd7827e, // rose (entity.name, which covers entity.name.function)
        ty: 0x56949f,       // foam (entity.name.type)
        string: 0xea9d34,   // gold (string)
        number: 0xd7827e,   // rose (constant.numeric)
        constant: 0xd7827e, // rose (constant.language)
        property: 0x56949f, // foam (support, e.g. JSON keys; meta.property-name.css)
        punct: 0x797593,    // subtle (punctuation)
        comment: 0x9893a5,  // muted (comment)
        tag: 0x56949f,      // foam (entity.name.tag)
        heading: 0x56949f,  // foam (entity.name.section; markup.heading is only bold)
    },
};
