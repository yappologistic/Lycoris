//! Tomorrow Night (dark) and Tomorrow (light).
//!
//! Source: Tomorrow Theme, <https://github.com/chriskempson/tomorrow-theme> (commit
//! ccf6666 on `master`): the palettes and interface groups of `vim/colors/Tomorrow-Night.vim`
//! and `vim/colors/Tomorrow.vim`, and the scope rules of `textmate/Tomorrow-Night.tmTheme`
//! and `textmate/Tomorrow.tmTheme`. Read 2026-12-19. Licence: MIT (`LICENSE.md`),
//! Copyright (C) 2011 Chris Kempson.
//!
//! Tomorrow is a palette of eight hues and four greys (`background`, `line`, `selection`,
//! `comment`) plus `window`, the grey of Vim's tab line, status line and splits. It defines
//! no side bar. Tomorrow Night's side panes are the editor colour, so the desk equals the
//! sheet and is stepped off it (its `window` grey is a status-line colour, far too light
//! for a desk); Tomorrow's desk is its `window`, the light grey of the same chrome. Popups
//! are `line`, the current-line shade: Vim's popup menu is the `selection` grey, which is
//! the selection here and heavy enough under a menu's labels to cost them their contrast.
//!
//! Tomorrow Night's secondary text is `comment`, the colour of folds and titles, and its
//! quiet text the line numbers (`selection`), too faint to be read and moved by the
//! derivation. Tomorrow's `comment` is lighter than text on white wants, so its secondary
//! text is the tmTheme's second foreground (its "Foreground" rule, a darker grey) and its
//! quiet text `comment` (Vim's line numbers there are the built-in `DarkGrey`).
//!
//! The theme has no interface accent (its cursor is grey), so the accent and links are
//! `blue`, the colour of directories, functions and the diff header. The light theme's
//! palette yellow (`#eab700`) is a search highlight; its text yellow is the tmTheme's
//! darker `#c99e00` (classes), used here for warnings and the amber lane.
//!
//! Syntax from the tmTheme: keywords and storage purple, functions blue, classes yellow,
//! strings, headings and inserted lines green, numbers and language constants orange,
//! variables, attributes and tags red, operators aqua. It sets no punctuation rule, so
//! punctuation is the foreground.
#![expect(
    clippy::unreadable_literal,
    reason = "colours are written as 0xrrggbb, like the upstream files"
)]

use super::palette::{Palette, Syntax, Translucent};
use crate::Appearance;

/// Tomorrow Night.
pub(super) const DARK: Palette = Palette {
    appearance: Appearance::Dark,
    desk: 0x1d1f21,       // background (side panes are the editor colour)
    sheet: 0x1d1f21,      // background (Normal)
    raised: 0x282a2e,     // line (CursorLine, ColorColumn)
    text: 0xc5c8c6,       // foreground (Normal)
    text_muted: 0x969896, // comment (Folded, Title)
    text_faint: 0x373b41, // selection (LineNr)
    accent: 0x81a2be,     // blue (Directory; no interface accent)
    link: 0x81a2be,       // blue (Directory)
    selection: Some(Translucent {
        color: 0x373b41, // selection (Visual; tmTheme selection)
        alpha: 0xff,
    }),
    red: 0xcc6666,    // red (markup.deleted.git_gutter, WarningMsg)
    green: 0xb5bd68,  // green (markup.inserted.git_gutter)
    yellow: 0xf0c674, // yellow (StatusLine text, Search)
    orange: 0xde935f, // orange
    blue: 0x81a2be,   // blue (markup.changed.git_gutter)
    purple: 0xb294bb, // purple
    // blue, red, green, yellow, purple, aqua.
    lanes: [0x81a2be, 0xcc6666, 0xb5bd68, 0xf0c674, 0xb294bb, 0x8abeb7],
    syntax: Syntax {
        text: 0xc5c8c6,     // foreground (tmTheme global settings)
        keyword: 0xb294bb,  // keyword, storage, storage.type
        function: 0x81a2be, // entity.name.function, meta.function-call, support.function
        ty: 0xf0c674,       // entity.name.class, support.type, support.class
        string: 0xb5bd68,   // string, constant.other.symbol
        number: 0xde935f,   // constant.numeric
        constant: 0xde935f, // constant.language, support.constant
        property: 0xcc6666, // variable, entity.other.attribute-name
        punct: 0xc5c8c6,    // no punctuation rule: the foreground
        comment: 0x969896,  // comment
        tag: 0xcc6666,      // entity.name.tag, meta.tag
        heading: 0xb5bd68,  // markup.heading
    },
};

/// Tomorrow.
pub(super) const LIGHT: Palette = Palette {
    appearance: Appearance::Light,
    desk: 0xefefef,       // window (TabLine, StatusLine and VertSplit background)
    sheet: 0xffffff,      // background (Normal)
    raised: 0xefefef,     // line (CursorLine, ColorColumn; = window)
    text: 0x4d4d4c,       // foreground (Normal)
    text_muted: 0x666969, // tmTheme "Foreground" rule (constant.other)
    text_faint: 0x8e908c, // comment (Folded; LineNr is the built-in DarkGrey)
    accent: 0x4271ae,     // blue (Directory; no interface accent)
    link: 0x4271ae,       // blue (Directory)
    selection: Some(Translucent {
        color: 0xd6d6d6, // selection (Visual; tmTheme selection)
        alpha: 0xff,
    }),
    red: 0xc82829,    // red (markup.deleted.git_gutter, WarningMsg)
    green: 0x718c00,  // green (markup.inserted.git_gutter, ModeMsg)
    yellow: 0xc99e00, // tmTheme entity.name.class (the palette's #eab700 is a highlight)
    orange: 0xf5871f, // orange
    blue: 0x4271ae,   // blue (markup.changed.git_gutter)
    purple: 0x8959a8, // purple
    // blue, red, green, the tmTheme's text yellow, purple, aqua.
    lanes: [0x4271ae, 0xc82829, 0x718c00, 0xc99e00, 0x8959a8, 0x3e999f],
    syntax: Syntax {
        text: 0x4d4d4c,     // foreground (tmTheme global settings)
        keyword: 0x8959a8,  // keyword, storage, storage.type
        function: 0x4271ae, // entity.name.function, meta.function-call, support.function
        ty: 0xc99e00,       // entity.name.class, support.type, support.class
        string: 0x718c00,   // string, constant.other.symbol
        number: 0xf5871f,   // constant.numeric
        constant: 0xf5871f, // constant.language, support.constant
        property: 0xc82829, // variable, entity.other.attribute-name
        punct: 0x4d4d4c,    // no punctuation rule: the foreground
        comment: 0x8e908c,  // comment
        tag: 0xc82829,      // entity.name.tag, meta.tag
        heading: 0x718c00,  // markup.heading
    },
};
