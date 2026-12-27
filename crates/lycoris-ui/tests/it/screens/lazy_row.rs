//! A scrolled column of lazy rows is, pixel for pixel, the same column of ordinary rows.

use std::sync::Arc;

use gpui::{AppContext as _, HeadlessAppContext, point, px, size};
use lycoris_theme::{Appearance, Assets, Theme};

use super::can_render;
use crate::lazy_row::Column;

fn render(lazy: bool, tall: usize, offset: f32) -> image::RgbaImage {
    let text_system = Arc::new(gpui_wgpu::CosmicTextSystem::new_without_system_fonts(
        lycoris_assets::UI_FONT_FAMILY,
    ));
    let mut cx = HeadlessAppContext::with_platform(text_system, Arc::new(Assets), || {
        gpui_platform::current_headless_renderer()
    });
    cx.update(|cx| {
        lycoris_theme::load_bundled_fonts(cx).unwrap();
        cx.set_global(Theme::new(Appearance::Dark));
        lycoris_ui::init(cx);
    });
    let window = cx
        .open_window(size(px(320.), px(220.)), |_, cx| {
            cx.new(|_| Column::new(lazy, 80, tall))
        })
        .unwrap();
    cx.simulate_window_scale_factor_change(window.into(), 1.25);
    cx.run_until_parked();
    cx.update_window(window.into(), |root, window, cx| {
        let column = root.downcast::<Column>().unwrap();
        column.read(cx).scroll.set_offset(point(px(0.), px(offset)));
        window.refresh();
    })
    .unwrap();
    cx.run_until_parked();
    cx.capture_screenshot(window.into())
        .expect("headless render")
}

#[test]
fn lazy_rows_draw_the_pixels_of_ordinary_rows() {
    if !can_render() {
        return;
    }
    for (tall, offset) in [(2, 0.), (2, -37.), (30, -806.4), (79, -100_000.)] {
        let (plain, lazy) = (render(false, tall, offset), render(true, tall, offset));
        let background = *plain.get_pixel(1, 1);
        let inked = plain.pixels().filter(|&&it| it != background).count();
        assert!(inked > 1_000, "the rows are drawn: {inked} pixels");
        assert!(plain == lazy, "row {tall} taller, scrolled to {offset}");
    }
}
