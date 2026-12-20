//! The diff view's annotations, rendered like the gallery: a review-thread block below its
//! line with an accent marker over the thread's three lines, a pending marker, a conflict
//! marker on an old line, and a picked line, in unified layout above and split layout below.
//! The page checks, in theme colours, where each one is drawn.

use std::sync::Arc;

use gpui::{
    AppContext as _, Bounds, Context, Entity, HeadlessAppContext, IntoElement, ParentElement as _,
    Pixels, Render, Styled as _, Window, div, px, size,
};
use lycoris_diff::parse;
use lycoris_theme::{ActiveTheme as _, Appearance, Assets, Theme, metrics};
use lycoris_ui::{Annotation, DiffLayout, DiffView, LineRef, MarkerTone, StyledExt as _};

use super::{HEIGHT, WIDTH, can_render, check_inked, count_matching, out_dir};

/// One hunk of a fetch loop: new lines 38 to 50, old lines 38 to 45.
const DIFF: &str = "diff --git a/crates/sync/src/fetch.rs b/crates/sync/src/fetch.rs
--- a/crates/sync/src/fetch.rs
+++ b/crates/sync/src/fetch.rs
@@ -38,8 +38,13 @@ impl Fetcher
     pub async fn fetch(&mut self, remote: &Remote) -> Result<FetchOutcome> {
         let started = Instant::now();
-        let result = self.transport.fetch(remote).await?;
+        let result = self.transport.fetch(remote).await;
+        if let Err(FetchError::RateLimited { retry_after }) = &result {
+            self.backoff.defer(*retry_after);
+            return Ok(FetchOutcome::Deferred);
+        }
+        let result = result?;
         self.metrics.record(remote.name(), started.elapsed());
         self.backoff.reset();
         Ok(FetchOutcome::Updated(result.refs))
     }
";

/// The thread's block: a card standing in for a review thread, in a fill the checks can
/// tell from the panel (`bg_card` is within their tolerance of `bg_panel` in the dark theme).
struct Thread;

impl Render for Thread {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        div()
            .w_full()
            .h(px(72.))
            .p_3()
            .rounded(metrics::RADIUS_MD)
            .bg(theme.colors.bg_field_raised)
            .font_family(theme.typography.ui_family.clone())
            .type_style(theme.typography.md())
            .text_color(theme.colors.text_primary)
            .child("Should the deferral be logged? A rate limit here hides a slow remote.")
    }
}

struct Screen {
    unified: Entity<DiffView>,
    split: Entity<DiffView>,
}

impl Screen {
    fn new(cx: &mut Context<'_, Self>) -> Self {
        let file = Arc::new(parse(DIFF.as_bytes()).files.remove(0));
        let view = |layout: DiffLayout, cx: &mut Context<'_, Self>| {
            let thread = cx.new(|_| Thread);
            let file = file.clone();
            cx.new(|cx| {
                let mut view = DiffView::new(cx);
                view.set_file(file, cx);
                view.set_layout(layout, cx);
                view.set_range_selection(true, cx);
                view.set_annotations(
                    vec![
                        Annotation::block(1, LineRef::new(42), thread)
                            .starting_at(LineRef::new(40))
                            .with_marker(MarkerTone::Accent),
                        Annotation::marker(2, LineRef::new(44), MarkerTone::Attention),
                        Annotation::marker(3, LineRef::old(40), MarkerTone::Danger),
                    ],
                    cx,
                );
                view
            })
        };
        Self {
            unified: view(DiffLayout::Unified, cx),
            split: view(DiffLayout::Split, cx),
        }
    }

    /// After the first frame: the cursor on new line 46 and that line picked, as the comment
    /// key does.
    fn after_first_frame(&mut self, cx: &mut Context<'_, Self>) {
        for view in [&self.unified, &self.split] {
            view.update(cx, |view, cx| {
                view.go_to_line(46, cx);
                view.select_cursor_lines(cx);
            });
        }
    }
}

impl Render for Screen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let colors = cx.theme().colors;
        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(colors.bg_app)
            .child(div().h(px(450.)).w_full().child(self.unified.clone()))
            .child(div().h(metrics::HAIRLINE).w_full().bg(colors.border_subtle))
            .child(div().flex_1().w_full().child(self.split.clone()))
    }
}

/// Where things were drawn in the final frame, for the checks.
struct Facts {
    /// Rows of new lines 40, 41, 42 and 44, old line 40, new line 46, and the thread block,
    /// in the unified view.
    unified: [Option<Bounds<Pixels>>; 7],
    /// The thread block in the split view.
    split_block: Option<Bounds<Pixels>>,
}

fn render(appearance: Appearance) -> (image::RgbaImage, Facts) {
    let text_system = Arc::new(gpui_wgpu::CosmicTextSystem::new_without_system_fonts(
        lycoris_assets::UI_FONT_FAMILY,
    ));
    let mut cx = HeadlessAppContext::with_platform(text_system, Arc::new(Assets), || {
        gpui_platform::current_headless_renderer()
    });
    cx.update(|cx| {
        lycoris_theme::load_bundled_fonts(cx).unwrap();
        cx.set_global(Theme::new(appearance));
        cx.set_reduce_motion(true);
        lycoris_ui::init(cx);
    });
    let window = cx
        .open_window(
            size(px(f32::from(WIDTH)), px(f32::from(HEIGHT))),
            |_, cx| -> Entity<Screen> { cx.new(Screen::new) },
        )
        .unwrap();
    cx.simulate_window_scale_factor_change(window.into(), 1.0);
    cx.allow_parking();
    cx.run_until_parked();
    cx.update_window(window.into(), |root, window, cx| {
        let screen = root.downcast::<Screen>().unwrap();
        screen.update(cx, Screen::after_first_frame);
        window.refresh();
    })
    .unwrap();
    for _ in 0..2 {
        cx.run_until_parked();
        cx.update_window(window.into(), |_, window, _| window.refresh())
            .unwrap();
    }
    cx.run_until_parked();
    let image = cx
        .capture_screenshot(window.into())
        .expect("headless render");
    let facts = cx
        .update_window(window.into(), |root, _, cx| {
            let screen = root.downcast::<Screen>().unwrap();
            let screen = screen.read(cx);
            let unified = screen.unified.read(cx);
            let lines = [
                LineRef::new(40),
                LineRef::new(41),
                LineRef::new(42),
                LineRef::new(44),
                LineRef::old(40),
                LineRef::new(46),
            ];
            let mut found = lines.map(|line| unified.line_bounds(line)).to_vec();
            found.push(unified.annotation_bounds(1));
            Facts {
                unified: found.try_into().unwrap(),
                split_block: screen.split.read(cx).annotation_bounds(1),
            }
        })
        .unwrap();
    (image, facts)
}

/// The pixel rows and columns `bounds` covers, clipped to the image, `x` limited to `xs`.
fn area(
    bounds: Bounds<Pixels>,
    xs: std::ops::Range<u16>,
) -> (std::ops::Range<u16>, std::ops::Range<u16>) {
    let clip = |value: Pixels| {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "pixels on a 1440×900 page, clamped to 0 or more"
        )]
        let value = f32::from(value).round().clamp(0., f32::from(HEIGHT)) as u16;
        value
    };
    (xs, clip(bounds.top())..clip(bounds.bottom()))
}

#[test]
fn diff_annotations_in_both_themes() {
    if !can_render() {
        return;
    }
    let out_dir = out_dir();
    std::fs::create_dir_all(&out_dir).unwrap();
    for (theme, appearance) in [("dark", Appearance::Dark), ("light", Appearance::Light)] {
        let (image, facts) = render(appearance);
        let name = format!("diff-annotations-{theme}");
        let path = out_dir.join(format!("{name}.png"));
        image.save(&path).unwrap();
        println!("wrote {}", path.display());
        check_inked(&name, &image);

        let colors = Theme::new(appearance).colors;
        let [new40, new41, new42, new44, old40, new46, block] = facts
            .unified
            .map(|bounds| bounds.unwrap_or_else(|| panic!("{name}: not drawn")));
        // The number columns are the first ~100 px; markers are 2 px bars, one line tall.
        let numbers = 0..120;
        for (what, row) in [("line 40", new40), ("line 41", new41), ("line 42", new42)] {
            let (xs, ys) = area(row, numbers.clone());
            let accent = count_matching(&image, xs, ys, colors.accent_solid);
            assert!(
                accent >= 30,
                "{name}: no thread marker on {what} ({accent} px)"
            );
        }
        let (xs, ys) = area(new44, numbers.clone());
        let attention = count_matching(&image, xs, ys, colors.warning);
        assert!(
            attention >= 30,
            "{name}: no pending marker ({attention} px)"
        );
        let (xs, ys) = area(old40, numbers.clone());
        let danger = count_matching(&image, xs, ys, colors.danger);
        assert!(danger >= 30, "{name}: no conflict marker ({danger} px)");
        // The picked line's numbers take the accent tint; the line below does not.
        let (xs, ys) = area(new46, numbers.clone());
        let picked = count_matching(&image, xs, ys, colors.accent_subtle);
        assert!(
            picked >= 400,
            "{name}: the picked line is not tinted ({picked} px)"
        );
        let (xs, ys) = area(new41, numbers);
        assert_eq!(
            count_matching(&image, xs, ys, colors.accent_subtle),
            0,
            "{name}"
        );
        // The block sits under line 42 and draws its card.
        assert_eq!(
            block.top(),
            new42.bottom(),
            "{name}: the block is not under its line"
        );
        let (xs, ys) = area(block, 0..1440);
        let card = count_matching(&image, xs, ys, colors.bg_field_raised);
        assert!(
            card > 20_000,
            "{name}: the thread card is not drawn ({card} px)"
        );
        // In split layout the new-side block takes the right half only.
        let split = facts
            .split_block
            .unwrap_or_else(|| panic!("{name}: split block not drawn"));
        let (left, ys) = area(split, 0..700);
        assert_eq!(
            count_matching(&image, left, ys.clone(), colors.bg_field_raised),
            0,
            "{name}: the new-side block reaches into the old side"
        );
        let card = count_matching(&image, 740..1440, ys, colors.bg_field_raised);
        assert!(
            card > 10_000,
            "{name}: the split card is not drawn ({card} px)"
        );
    }
}
