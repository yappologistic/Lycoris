//! Zoom: Ctrl+= / Ctrl+- / Ctrl+0 change the interface size live and save it.

use gpui::{TestAppContext, VisualTestContext, px};
use lycoris_store::load_settings;
use lycoris_theme::ActiveTheme as _;

use crate::support::{Dirs, open_shell};

fn md_size(cx: &mut VisualTestContext) -> gpui::Pixels {
    cx.update(|_, cx| cx.theme().typography.md().size)
}

#[gpui::test]
fn ctrl_equals_grows_the_type_scale_and_saves_it(cx: &mut TestAppContext) {
    let dirs = Dirs::new();
    let (_shell, cx) = open_shell(Some(dirs.paths.clone()), cx);
    assert_eq!(md_size(cx), px(13.));

    cx.simulate_keystrokes("ctrl-=");
    assert_eq!(md_size(cx), px(14.));
    cx.run_until_parked();
    let saved = std::fs::read_to_string(dirs.paths.settings_file()).unwrap();
    assert!(saved.contains("ui_size = 14"), "settings.toml:\n{saved}");
    assert_eq!(load_settings(&dirs.paths).0.appearance.ui_size, 14.0);
}

#[gpui::test]
fn zoom_is_clamped_and_resets(cx: &mut TestAppContext) {
    let dirs = Dirs::new();
    let (_shell, cx) = open_shell(Some(dirs.paths.clone()), cx);
    for _ in 0..6 {
        cx.simulate_keystrokes("ctrl-=");
    }
    assert_eq!(md_size(cx), px(16.), "16 is the largest interface size");
    for _ in 0..8 {
        cx.simulate_keystrokes("ctrl--");
    }
    assert_eq!(md_size(cx), px(12.), "12 is the smallest");
    cx.simulate_keystrokes("ctrl-0");
    assert_eq!(md_size(cx), px(13.));
    cx.run_until_parked();
    assert_eq!(load_settings(&dirs.paths).0.appearance.ui_size, 13.0);
}

#[gpui::test]
fn settings_apply_at_startup(cx: &mut TestAppContext) {
    let dirs = Dirs::new();
    dirs.write_settings("version = 1\n[appearance]\ntheme = \"dark\"\nui_size = 15\n");
    let (_shell, cx) = open_shell(Some(dirs.paths), cx);
    assert_eq!(md_size(cx), px(15.));
    let appearance = cx.update(|_, cx| cx.theme().appearance);
    assert_eq!(
        appearance,
        lycoris_theme::Appearance::Dark,
        "the test window reports light"
    );
}
