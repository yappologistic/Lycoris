//! The GPUI asset source over the embedded files.

use std::borrow::Cow;

use gpui::{App, AssetSource, SharedString};

/// Serves `lycoris-assets` files to GPUI (`svg().path(...)`, fonts). Install it with
/// `Application::with_assets(Assets)` or pass it to a headless test context.
#[derive(Clone, Copy, Debug, Default)]
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        Ok(lycoris_assets::load(path).map(Cow::Borrowed))
    }

    fn list(&self, path: &str) -> gpui::Result<Vec<SharedString>> {
        Ok(lycoris_assets::list(path).map(SharedString::from).collect())
    }
}

/// Registers the bundled fonts with the text system. Run it before the first frame that
/// names a bundled family, or text falls back to a system font.
pub fn load_bundled_fonts(cx: &App) -> gpui::Result<()> {
    cx.text_system()
        .add_fonts(lycoris_assets::fonts().map(Cow::Borrowed).collect())
}
