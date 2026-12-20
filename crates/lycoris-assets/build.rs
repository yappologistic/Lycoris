//! Compresses the bundled fonts with DEFLATE into `OUT_DIR`, where `src/fonts.rs` embeds
//! them. The fonts are about half of their size compressed, and the release binary is over
//! its size budget, so they are stored compressed and inflated
//! once at start-up (a few milliseconds).

use std::{
    io::Write as _,
    path::{Path, PathBuf},
};

use flate2::{Compression, write::DeflateEncoder};

/// The font files under `assets/fonts/`, compressed to `OUT_DIR/<name>.deflate`. Keep in
/// sync with `FILES` in `src/fonts.rs`.
const FONTS: &[&str] = &[
    "Inter-Regular.ttf",
    "Inter-Medium.ttf",
    "Inter-SemiBold.ttf",
    "Inter-Italic.ttf",
    "Inter-SemiBoldItalic.ttf",
    "JetBrainsMono-Regular.ttf",
    "JetBrainsMono-Medium.ttf",
];

fn main() -> std::io::Result<()> {
    let fonts = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/fonts");
    let out = out_dir()?;
    for name in FONTS {
        let source = fonts.join(name);
        println!("cargo::rerun-if-changed={}", source.display());
        let bytes = std::fs::read(&source)?;
        let mut encoder = DeflateEncoder::new(Vec::new(), Compression::best());
        encoder.write_all(&bytes)?;
        std::fs::write(out.join(format!("{name}.deflate")), encoder.finish()?)?;
    }
    Ok(())
}

/// The directory cargo gives build scripts for their output.
#[expect(
    clippy::disallowed_methods,
    reason = "cargo passes OUT_DIR to build scripts only through the environment"
)]
fn out_dir() -> std::io::Result<PathBuf> {
    std::env::var_os("OUT_DIR")
        .map(PathBuf::from)
        .ok_or_else(|| std::io::Error::other("cargo did not set OUT_DIR"))
}
