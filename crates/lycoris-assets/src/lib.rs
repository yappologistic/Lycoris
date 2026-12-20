//! Fonts, icons and reaction emoji compiled into the binary, served by path.
//!
//! The files live in the repository's top-level `assets/` directory; this crate embeds them
//! with `include_bytes!` so the binary is self-contained. It is separate from
//! `lycoris-theme` so that editing a colour token never re-embeds megabytes of fonts.
//!
//! - Fonts: Inter 4.1 (400, 500, 600, plus 400 and 600 italic for Markdown emphasis) for the
//!   interface and JetBrains Mono 2.304 (400, 500) for code, subset ahead of time (see
//!   `assets/fonts/README.md`), stored DEFLATE-compressed by `build.rs` and inflated on first
//!   use (a few milliseconds at start-up; it saves about 0.78 MB of binary).
//! - Icons: Lucide 1.87.0 SVGs with the stroke baked to 1.5, named by [`IconName`].
//! - The default keymap (`assets/keymap/default.toml`), returned as text by
//!   [`default_keymap`]; `lycoris-app` parses it.
//! - Emoji: the eight reactions as 64 px colour PNGs from Noto Emoji, named by [`Emoji`]
//!   (38.9 KB together).
//!
//! # Boundary
//!
//! No GPUI and no I/O: lookups read static tables. `lycoris-theme` adapts them to GPUI's
//! `AssetSource`.
//!
//! # Invariants
//!
//! Every [`IconName`] resolves to an embedded file, and every embedded path is unique.
//!
//! # Threading
//!
//! Every function may be called from any thread. A font is inflated once, by whichever
//! thread asks first; the others wait for it.

mod emoji;
mod fonts;
mod icons;
mod keymap;

pub use emoji::Emoji;
pub use fonts::{CODE_FONT_FAMILY, UI_FONT_FAMILY, fonts};
pub use icons::IconName;
pub use keymap::default_keymap;

/// Returns the embedded file at `path` (for example `icons/ui/x.svg`), if there is one. A
/// font is inflated on its first load.
pub fn load(path: &str) -> Option<&'static [u8]> {
    fonts::load(path).or_else(|| {
        icons::FILES
            .iter()
            .chain(emoji::FILES)
            .find(|(name, _)| *name == path)
            .map(|(_, bytes)| *bytes)
    })
}

/// Lists the embedded paths that start with `prefix`, in a stable order.
pub fn list(prefix: &str) -> impl Iterator<Item = &'static str> {
    paths().filter(move |name| name.starts_with(prefix))
}

fn paths() -> impl Iterator<Item = &'static str> {
    fonts::paths().chain(
        icons::FILES
            .iter()
            .chain(emoji::FILES)
            .map(|(name, _)| *name),
    )
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn every_icon_name_resolves_to_an_svg_with_its_stroke() {
        for icon in IconName::ALL {
            let bytes = load(icon.path()).unwrap_or_else(|| panic!("{icon:?} is not embedded"));
            let svg = std::str::from_utf8(bytes).unwrap();
            assert!(
                svg.trim_start().starts_with("<svg"),
                "{icon:?} is not an SVG"
            );
            let stroke = format!(r#"stroke-width="{}""#, icon.stroke_width());
            assert!(svg.contains(&stroke), "{icon:?} must have {stroke}");
        }
    }

    #[test]
    fn embedded_paths_are_unique_and_load() {
        let mut seen = HashSet::new();
        for path in paths() {
            assert!(seen.insert(path), "{path} is embedded twice");
            assert!(
                load(path).is_some_and(|bytes| !bytes.is_empty()),
                "{path} does not load"
            );
        }
        assert_eq!(load("fonts/Missing.ttf"), None);
    }

    #[test]
    fn fonts_are_truetype_files() {
        let fonts: Vec<_> = fonts().collect();
        assert_eq!(fonts.len(), 7);
        for bytes in fonts {
            assert_eq!(
                bytes.get(..4),
                Some(&[0, 1, 0, 0][..]),
                "not a TrueType font"
            );
        }
    }

    #[test]
    fn list_filters_by_prefix() {
        assert_eq!(list("fonts/").count(), 7);
        assert_eq!(list("icons/ui/").count(), IconName::ALL.len());
        assert_eq!(list("emoji/").count(), Emoji::ALL.len());
        assert_eq!(list("nothing/").count(), 0);
    }
}
