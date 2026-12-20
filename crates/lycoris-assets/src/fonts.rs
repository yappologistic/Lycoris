//! The bundled font files.
//!
//! `build.rs` stores each font DEFLATE-compressed (1.55 MB of fonts take 0.77 MB of
//! binary); a font is inflated the first time it is asked for and then kept for the life of
//! the process, so callers get plain `&'static` TrueType bytes. Every face is registered with
//! the text system before the first frame, so in practice [`fonts`] inflates them all at
//! start-up, in parallel.

use std::{io::Read as _, sync::OnceLock};

use flate2::read::DeflateDecoder;

/// Family name of the bundled interface font.
pub const UI_FONT_FAMILY: &str = "Inter";

/// Family name of the bundled code font.
pub const CODE_FONT_FAMILY: &str = "JetBrains Mono";

/// Embedded path and compressed bytes of each font. Keep in sync with `FONTS` in
/// `build.rs`.
const FILES: [(&str, &[u8]); 7] = [
    (
        "fonts/Inter-Regular.ttf",
        include_bytes!(concat!(env!("OUT_DIR"), "/Inter-Regular.ttf.deflate")),
    ),
    (
        "fonts/Inter-Medium.ttf",
        include_bytes!(concat!(env!("OUT_DIR"), "/Inter-Medium.ttf.deflate")),
    ),
    (
        "fonts/Inter-SemiBold.ttf",
        include_bytes!(concat!(env!("OUT_DIR"), "/Inter-SemiBold.ttf.deflate")),
    ),
    (
        "fonts/Inter-Italic.ttf",
        include_bytes!(concat!(env!("OUT_DIR"), "/Inter-Italic.ttf.deflate")),
    ),
    (
        "fonts/Inter-SemiBoldItalic.ttf",
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/Inter-SemiBoldItalic.ttf.deflate"
        )),
    ),
    (
        "fonts/JetBrainsMono-Regular.ttf",
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/JetBrainsMono-Regular.ttf.deflate"
        )),
    ),
    (
        "fonts/JetBrainsMono-Medium.ttf",
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/JetBrainsMono-Medium.ttf.deflate"
        )),
    ),
];

/// The embedded paths of the fonts, in a stable order.
pub(crate) fn paths() -> impl Iterator<Item = &'static str> {
    FILES.iter().map(|(path, _)| *path)
}

/// The inflated font at `path`, or `None` when no bundled font has that path.
pub(crate) fn load(path: &str) -> Option<&'static [u8]> {
    let index = FILES.iter().position(|(name, _)| *name == path)?;
    Some(inflated(index))
}

/// Every bundled font file, to register with the text system before the first frame.
///
/// The first call inflates the fonts on one scoped thread each, since start-up waits for
/// them: about 3 ms instead of 11 ms one after another (release build, 2026-12-04).
pub fn fonts() -> impl Iterator<Item = &'static [u8]> {
    std::thread::scope(|scope| {
        for index in 0..FILES.len() {
            scope.spawn(move || inflated(index));
        }
    });
    (0..FILES.len()).map(inflated)
}

/// The font at `index` in [`FILES`], inflated on first use. A font that fails to inflate
/// (impossible for data `build.rs` wrote, which the tests check) comes back empty, and the
/// text system then falls back to another font instead of the process failing.
fn inflated(index: usize) -> &'static [u8] {
    static INFLATED: [OnceLock<Vec<u8>>; FILES.len()] = [const { OnceLock::new() }; FILES.len()];
    let (Some(cell), Some((_, compressed))) = (INFLATED.get(index), FILES.get(index)) else {
        return &[];
    };
    cell.get_or_init(|| {
        let mut bytes = Vec::new();
        match DeflateDecoder::new(*compressed).read_to_end(&mut bytes) {
            Ok(_) => bytes,
            Err(error) => {
                debug_assert!(false, "a bundled font does not inflate: {error}");
                Vec::new()
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each embedded font inflates to exactly the file in `assets/fonts/`.
    #[test]
    fn fonts_inflate_to_the_source_files() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        for (index, (path, compressed)) in FILES.iter().enumerate() {
            let source = std::fs::read(dir.join(path)).unwrap();
            assert_eq!(inflated(index), source.as_slice(), "{path}");
            assert!(
                compressed.len() < source.len() * 2 / 3,
                "{path} barely compresses"
            );
        }
    }
}
