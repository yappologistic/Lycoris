//! GitHub's default dark and light themes, and its dimmed dark theme.
//!
//! Source: the GitHub theme for VS Code, <https://github.com/primer/github-vscode-theme>
//! (`src/theme.js` and `src/colors.js`, version 6.5.0), resolved against the
//! `@primer/primitives` 7.10.0 colour files it builds from
//! (<https://unpkg.com/@primer/primitives@7.10.0/dist/json/colors/dark.json>, `light.json`,
//! `dark_dimmed.json`). Read 2026-12-05, the dimmed theme 2026-12-13. Licence: MIT,
//! Copyright (c) 2020 Primer.
//!
//! The theme defines no editor selection colour, so the selection is the accent's tint.
#![expect(
    clippy::unreadable_literal,
    reason = "colours are written as 0xrrggbb, like the upstream files"
)]

use super::palette::{Palette, Syntax};
use crate::Appearance;

/// GitHub Dark Default.
pub(super) const DARK: Palette = Palette {
    appearance: Appearance::Dark,
    desk: 0x010409,       // sideBar.background (canvas.inset)
    sheet: 0x0d1117,      // editor.background (canvas.default)
    raised: 0x161b22,     // editorWidget.background (canvas.overlay)
    text: 0xe6edf3,       // fg.default
    text_muted: 0x7d8590, // fg.muted (descriptionForeground)
    text_faint: 0x6e7681, // editorLineNumber.foreground (gray[4])
    accent: 0x1f6feb,     // focusBorder (accent.emphasis)
    link: 0x2f81f7,       // textLink.foreground (accent.fg)
    selection: None,
    red: 0xf85149,    // danger.fg
    green: 0x3fb950,  // success.fg
    yellow: 0xd29922, // attention.fg
    orange: 0xdb6d28, // severe.fg
    blue: 0x58a6ff,   // ansi blue
    purple: 0xbc8cff, // ansi magenta (done.fg)
    lanes: [0x58a6ff, 0xff7b72, 0x3fb950, 0xd29922, 0xbc8cff, 0x39c5cf],
    syntax: Syntax {
        text: 0xe6edf3,
        keyword: 0xff7b72,  // keyword, storage: red[3]
        function: 0xd2a8ff, // entity.name.function: purple[2]
        ty: 0xffa657,       // entity.name: orange[2]
        string: 0xa5d6ff,   // string: blue[1]
        number: 0x79c0ff,   // constant: blue[2]
        constant: 0x79c0ff,
        property: 0x79c0ff, // meta.property-name, support: blue[2]
        punct: 0xe6edf3,    // no rule: the editor foreground
        comment: 0x8b949e,  // comment: gray[3]
        tag: 0x7ee787,      // entity.name.tag: green[1]
        heading: 0x79c0ff,  // markup.heading: blue[2]
    },
};

/// GitHub Dark Dimmed.
pub(super) const DIMMED: Palette = Palette {
    appearance: Appearance::Dark,
    desk: 0x1c2128,       // sideBar.background (canvas.inset)
    sheet: 0x22272e,      // editor.background (canvas.default)
    raised: 0x2d333b,     // editorWidget.background (canvas.overlay)
    text: 0xadbac7,       // fg.default
    text_muted: 0x768390, // fg.muted (descriptionForeground)
    text_faint: 0x636e7b, // editorLineNumber.foreground (gray[4])
    accent: 0x316dca,     // focusBorder (accent.emphasis)
    link: 0x539bf5,       // textLink.foreground (accent.fg)
    selection: None,
    red: 0xe5534b,    // danger.fg
    green: 0x57ab5a,  // success.fg
    yellow: 0xc69026, // attention.fg
    orange: 0xcc6b2c, // severe.fg
    blue: 0x539bf5,   // ansi blue
    purple: 0xb083f0, // ansi magenta
    lanes: [0x539bf5, 0xf47067, 0x57ab5a, 0xc69026, 0xb083f0, 0x39c5cf],
    syntax: Syntax {
        text: 0xadbac7,
        keyword: 0xf47067,  // keyword, storage: red[3]
        function: 0xdcbdfb, // entity.name.function: purple[2]
        ty: 0xf69d50,       // entity.name: orange[2]
        string: 0x96d0ff,   // string: blue[1]
        number: 0x6cb6ff,   // constant: blue[2]
        constant: 0x6cb6ff,
        property: 0x6cb6ff, // meta.property-name, support: blue[2]
        punct: 0xadbac7,    // no rule: the editor foreground
        comment: 0x768390,  // comment: gray[3]
        tag: 0x8ddb8c,      // entity.name.tag: green[1]
        heading: 0x6cb6ff,  // markup.heading: blue[2]
    },
};

/// GitHub Light Default.
pub(super) const LIGHT: Palette = Palette {
    appearance: Appearance::Light,
    desk: 0xf6f8fa,       // sideBar.background (canvas.subtle)
    sheet: 0xffffff,      // editor.background
    raised: 0xffffff,     // editorWidget.background (canvas.overlay)
    text: 0x1f2328,       // fg.default
    text_muted: 0x656d76, // fg.muted
    text_faint: 0x8c959f, // editorLineNumber.foreground (gray[4])
    accent: 0x0969da,     // focusBorder (accent.fg)
    link: 0x0969da,       // textLink.foreground
    selection: None,
    red: 0xcf222e,    // danger.fg
    green: 0x1a7f37,  // success.fg
    yellow: 0x9a6700, // attention.fg
    orange: 0xbc4c00, // severe.fg
    blue: 0x0969da,   // accent.fg
    purple: 0x8250df, // done.fg
    lanes: [0x0969da, 0xcf222e, 0x1a7f37, 0x9a6700, 0x8250df, 0x1b7c83],
    syntax: Syntax {
        text: 0x1f2328,
        keyword: 0xcf222e,  // red[5]
        function: 0x8250df, // purple[5]
        ty: 0x953800,       // orange[6]
        string: 0x0a3069,   // blue[8]
        number: 0x0550ae,   // blue[6]
        constant: 0x0550ae,
        property: 0x0550ae,
        punct: 0x1f2328,
        comment: 0x6e7781, // gray[5]
        tag: 0x116329,     // green[6]
        heading: 0x0550ae,
    },
};
