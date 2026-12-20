//! Which installed font families can be drawn in their own face, and loading them without
//! stalling a frame (the font pickers draw every family's name in that family).
//!
//! Drawing text in a family the text system has not loaded makes it read and parse the
//! family's files right where the text is laid out, on the UI thread: a few milliseconds
//! for most families, tens for the large ones (CJK collections), longer from a cold disk.
//! A list that drew a screenful of new families at once would drop frames. So nothing is
//! drawn in a family until [`load`] has run for it on the background executor.
//! [`FontFaces`] remembers each answer for the session: a family loaded once is drawn in
//! its face at once wherever it is listed again.
//!
//! # What a load can cost a frame
//!
//! The text system loads a family under its own lock. A frame that only draws text it has
//! drawn before never takes that lock; a frame that has to shape new text (a row scrolling
//! into view) waits for the load in flight. The font picker therefore loads one family at a
//! time, and only once its list has rested, so a frame waits for one family at most and
//! scrolling starts no load at all.
//!
//! # Families that cannot show their own name
//!
//! A family whose files do not load resolves to the text system's fallback font, and a
//! symbol, emoji or non-Latin family has no glyphs for the letters of its name. Both are
//! [`Face::Unavailable`]: their rows stay in the interface font, instead of a stand-in face
//! or a row of missing-glyph boxes (which would also pull fallback fonts in on the UI
//! thread, glyph by glyph).

use std::collections::HashMap;

use gpui::{App, Font, FontStyle, FontWeight, Global, SharedString, TextSystem, px};
use lycoris_theme::Typography;

/// Whether a family's name can be drawn in the family's own face.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Face {
    /// The family is loaded and has every glyph of its name.
    Ready,
    /// The family did not load, or cannot spell its own name: its name stays in the
    /// interface font.
    Unavailable,
}

/// The families [`load`] has answered for, kept for the session. A GPUI global, shared by
/// the two font pickers.
#[derive(Debug, Default)]
pub(crate) struct FontFaces {
    faces: HashMap<SharedString, Face>,
}

impl Global for FontFaces {}

impl FontFaces {
    /// What is known about `family`: `None` until it has been loaded.
    pub(crate) fn get(&self, family: &SharedString) -> Option<Face> {
        self.faces.get(family).copied()
    }

    /// Remembers the outcome of loading `family`.
    pub(crate) fn insert(&mut self, family: SharedString, face: Face) {
        self.faces.insert(family, face);
    }

    /// Remembers the outcome of loading `family` in the app's [`FontFaces`].
    pub(crate) fn record(cx: &mut App, family: SharedString, face: Face) {
        cx.default_global::<FontFaces>().insert(family, face);
    }
}

/// The font a family's name is drawn with: interface text at the list's weight. [`load`]
/// resolves exactly this font, so the row that later draws with it finds it resolved.
pub(crate) fn face_font(family: SharedString) -> Font {
    Font {
        family,
        features: Typography::ui_features(),
        fallbacks: None,
        weight: FontWeight::NORMAL,
        style: FontStyle::Normal,
    }
}

/// Loads `family` and says whether its name can be drawn in it. Reads and parses the
/// family's files: run it on the background executor, never on the UI thread.
///
/// It also shapes one letter in the face, so the first row drawn in it finds the face's
/// shaping data ready.
pub(crate) fn load(text_system: &TextSystem, family: &SharedString) -> Face {
    let font = face_font(family.clone());
    let id = text_system.resolve_font(&font);
    // A family that failed to load resolves to a fallback font, whose id belongs to that
    // font and not to this family.
    let own = text_system
        .get_font_for_id(id)
        .is_some_and(|resolved| resolved.family == *family);
    if !own {
        return Face::Unavailable;
    }
    let size = px(Typography::default().ui_size);
    let spells_its_name = family
        .chars()
        .filter(|letter| !letter.is_whitespace())
        .all(|letter| text_system.advance(id, size, letter).is_ok());
    if !spells_its_name {
        return Face::Unavailable;
    }
    text_system.layout_width(id, size, 'm');
    Face::Ready
}
