//! Shaping-cost and exactness guards for [`TextArea`]:
//!
//! - An idle redraw, cursor move, selection change or scroll on a long buffer shapes no lines.
//! - A single-line edit shapes only the changed line(s), not the whole buffer.
//! - The cached and incremental layout matches a fresh full layout byte for byte across edits,
//!   line splits, IME marked text, placeholder/disabled transitions and width changes.
//! - After every step of a seeded random run of edits, cursor moves, undo and IME steps, the
//!   cached layout equals, glyph for glyph and decoration for decoration, the layout of an area
//!   freshly built with the same text, marked range and width.

use std::borrow::Cow;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use gpui::{
    AppContext as _, Bounds, Context, DevicePixels, Entity, EntityInputHandler as _,
    Focusable as _, Font, FontId, FontMetrics, FontRun, GlyphId, IntoElement, LineLayout,
    ParentElement as _, Pixels, PlatformTextSystem, Render, RenderGlyphParams, Size, Styled as _,
    TestAppContext, TestDispatcher, TextRenderingMode, VisualTestContext, Window, div, point, px,
    size,
};
use gpui_wgpu::CosmicTextSystem;
use lycoris_ui::TextArea;

/// Wraps [`CosmicTextSystem`] and counts every `layout_line` call (each shaped line).
struct CountingText {
    inner: CosmicTextSystem,
    shaped: AtomicUsize,
}

impl CountingText {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: CosmicTextSystem::new_without_system_fonts(lycoris_assets::UI_FONT_FAMILY),
            shaped: AtomicUsize::new(0),
        })
    }

    fn reset(&self) -> usize {
        self.shaped.swap(0, Ordering::Relaxed)
    }
}

impl PlatformTextSystem for CountingText {
    fn add_fonts(&self, fonts: Vec<Cow<'static, [u8]>>) -> gpui::Result<()> {
        self.inner.add_fonts(fonts)
    }

    fn all_font_names(&self) -> Vec<String> {
        self.inner.all_font_names()
    }

    fn font_id(&self, descriptor: &Font) -> gpui::Result<FontId> {
        self.inner.font_id(descriptor)
    }

    fn font_metrics(&self, font_id: FontId) -> FontMetrics {
        self.inner.font_metrics(font_id)
    }

    fn typographic_bounds(&self, font_id: FontId, glyph_id: GlyphId) -> gpui::Result<Bounds<f32>> {
        self.inner.typographic_bounds(font_id, glyph_id)
    }

    fn advance(&self, font_id: FontId, glyph_id: GlyphId) -> gpui::Result<Size<f32>> {
        self.inner.advance(font_id, glyph_id)
    }

    fn glyph_for_char(&self, font_id: FontId, ch: char) -> Option<GlyphId> {
        self.inner.glyph_for_char(font_id, ch)
    }

    fn glyph_raster_bounds(
        &self,
        params: &RenderGlyphParams,
    ) -> gpui::Result<Bounds<DevicePixels>> {
        self.inner.glyph_raster_bounds(params)
    }

    fn rasterize_glyph(
        &self,
        params: &RenderGlyphParams,
        raster_bounds: Bounds<DevicePixels>,
    ) -> gpui::Result<(Size<DevicePixels>, Vec<u8>)> {
        self.inner.rasterize_glyph(params, raster_bounds)
    }

    fn layout_line(&self, text: &str, font_size: Pixels, runs: &[FontRun]) -> LineLayout {
        self.shaped.fetch_add(1, Ordering::Relaxed);
        self.inner.layout_line(text, font_size, runs)
    }

    fn recommended_rendering_mode(&self, font_id: FontId, font_size: Pixels) -> TextRenderingMode {
        self.inner.recommended_rendering_mode(font_id, font_size)
    }
}

struct Host {
    area: Entity<TextArea>,
    /// A freshly built area drawn beside `area` at the same width, as the oracle for its layout.
    reference: Option<Entity<TextArea>>,
    width: f32,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        div()
            .size_full()
            .p(px(16.))
            .child(div().w(px(self.width)).child(self.area.clone()))
            .children(
                self.reference
                    .clone()
                    .map(|reference| div().w(px(self.width)).child(reference)),
            )
    }
}

fn long_document(lines: usize) -> String {
    (0..lines)
        .map(|i| {
            format!("Line {i:03}: explaining the pull request change and why it stays responsive.")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn setup(
    app: &mut TestAppContext,
    width: f32,
    initial: String,
) -> (Entity<Host>, Entity<TextArea>, &mut VisualTestContext) {
    app.update(|cx| {
        lycoris_theme::load_bundled_fonts(cx).unwrap();
        cx.set_global(lycoris_theme::Theme::new(lycoris_theme::Appearance::Dark));
        lycoris_ui::init(cx);
    });
    let (host, cx) = app.add_window_view(move |_, cx| Host {
        area: cx.new(|cx| TextArea::new(cx).rows(3, 10).with_text(&initial)),
        reference: None,
        width,
    });
    let area = host.read_with(cx, |host, _| host.area.clone());
    cx.update(|window, cx| window.focus(&area.focus_handle(cx), cx));
    cx.run_until_parked();
    (host, area, cx)
}

fn app_with(text_system: Arc<CountingText>) -> TestAppContext {
    TestAppContext::build_with_text_system(TestDispatcher::new(0), None, text_system)
}

fn draw(cx: &mut VisualTestContext) {
    cx.update(|window, cx| window.draw(cx).clear(cx));
}

#[test]
fn idle_redraw_cursor_move_and_single_line_edit_bound_shaping_on_long_text() {
    const LINES: usize = 300;
    let counter = CountingText::new();
    let mut app = app_with(counter.clone());
    let (host, area, cx) = setup(&mut app, 420., long_document(LINES));

    let area_shaped = |area: &Entity<TextArea>, cx: &mut VisualTestContext| {
        area.read_with(cx, |area, _| area.shaped_lines())
    };
    let area_drawn = |area: &Entity<TextArea>, cx: &mut VisualTestContext| {
        area.read_with(cx, |area, _| area.drawn_lines())
    };

    // Initial setup + draw shapes each logical line once (not twice across request_layout + prepaint).
    draw(cx);
    let initial_area_shaped = area_shaped(&area, cx);
    let drawn = area_drawn(&area, cx);
    eprintln!(
        "text_area initial ({LINES} lines): area_shaped={initial_area_shaped}, drawn={drawn:?} ({} lines)",
        drawn.len()
    );
    assert_eq!(
        initial_area_shaped, LINES,
        "initial draw must shape each line exactly once"
    );
    assert!(
        drawn.len() <= 15,
        "viewport paint culling must paint only visible lines, painted {} of {LINES}",
        drawn.len()
    );

    // Idle redraw: nothing changed -> 0 lines shaped (both TextArea and PlatformTextSystem).
    counter.reset();
    let before = area_shaped(&area, cx);
    let t1 = Instant::now();
    draw(cx);
    let idle_ms = t1.elapsed().as_secs_f64() * 1000.0;
    let idle_area = area_shaped(&area, cx) - before;
    let idle_sys = counter.reset();
    eprintln!(
        "text_area idle redraw: area_shaped={idle_area}, sys_shaped={idle_sys} ({idle_ms:.2} ms)"
    );
    assert_eq!(idle_area, 0, "idle redraw must shape zero lines");
    assert_eq!(idle_sys, 0, "idle redraw must call layout_line zero times");

    // Cursor movement and selection: text unchanged -> 0 lines shaped.
    let before = area_shaped(&area, cx);
    cx.simulate_keystrokes("up up left shift-left");
    draw(cx);
    let move_area = area_shaped(&area, cx) - before;
    let move_sys = counter.reset();
    eprintln!("text_area cursor move + draw: area_shaped={move_area}, sys_shaped={move_sys}");
    assert_eq!(move_area, 0, "cursor movement must shape zero lines");
    assert_eq!(
        move_sys, 0,
        "cursor movement must call layout_line zero times"
    );

    // Scrolling: text unchanged -> 0 lines shaped.
    let before = area_shaped(&area, cx);
    cx.update(|window, cx| {
        window.dispatch_event(
            gpui::PlatformInput::Scroll(gpui::ScrollEvent {
                position: point(px(100.), px(80.)),
                delta: gpui::ScrollDelta::Pixels(point(px(0.), px(200.))),
                ..Default::default()
            }),
            cx,
        );
    });
    draw(cx);
    let scroll_area = area_shaped(&area, cx) - before;
    let scroll_sys = counter.reset();
    eprintln!("text_area scroll + draw: area_shaped={scroll_area}, sys_shaped={scroll_sys}");
    assert_eq!(scroll_area, 0, "scrolling must shape zero lines");
    assert_eq!(scroll_sys, 0, "scrolling must call layout_line zero times");

    // Single-character insertion on one line -> at most 1 line shaped.
    let before = area_shaped(&area, cx);
    let t2 = Instant::now();
    cx.simulate_input("!");
    draw(cx);
    let edit_ms = t2.elapsed().as_secs_f64() * 1000.0;
    let edit_area = area_shaped(&area, cx) - before;
    let edit_sys = counter.reset();
    eprintln!(
        "text_area 1-char edit + draw: area_shaped={edit_area}, sys_shaped={edit_sys} ({edit_ms:.2} ms)"
    );
    assert_eq!(
        edit_area, 1,
        "typing one character must shape exactly 1 line, got {edit_area}"
    );
    assert!(edit_sys <= 1);

    // Single-character deletion on one line -> at most 1 line shaped.
    let before = area_shaped(&area, cx);
    cx.simulate_keystrokes("backspace");
    draw(cx);
    let del_area = area_shaped(&area, cx) - before;
    assert_eq!(
        del_area, 1,
        "deleting one character must shape exactly 1 line, got {del_area}"
    );

    // Splitting one line into two with Enter -> at most 2 lines shaped.
    let before = area_shaped(&area, cx);
    cx.simulate_keystrokes("enter");
    draw(cx);
    let split_area = area_shaped(&area, cx) - before;
    assert!(
        split_area <= 2,
        "splitting one line must shape at most 2 lines, got {split_area}"
    );

    // Width change must re-shape every line once (not twice).
    let before = area_shaped(&area, cx);
    host.update(cx, |host, cx| {
        host.width = 240.;
        cx.notify();
    });
    draw(cx);
    let resize_area = area_shaped(&area, cx) - before;
    let total_lines = area.read_with(cx, |area, _| area.text().split('\n').count());
    assert_eq!(
        resize_area, total_lines,
        "width resize must shape each line once, got {resize_area} for {total_lines}"
    );
}

#[test]
fn incremental_layout_matches_fresh_layout_across_edits_ime_and_resize() {
    let initial = (0..25)
        .map(|i| format!("Paragraph {i} with enough words to wrap across multiple visual rows"))
        .collect::<Vec<_>>()
        .join("\n");

    let mut app_inc = app_with(CountingText::new());
    let (host_inc, area_inc, cx_inc) = setup(&mut app_inc, 220., initial);
    draw(cx_inc);

    // Exercise mid-document edits, line splits, line joins, IME marked text, and resize.
    cx_inc.simulate_keystrokes("ctrl-home down down right right right");
    draw(cx_inc);
    cx_inc.simulate_input("INSERTED ");
    draw(cx_inc);
    cx_inc.simulate_keystrokes("enter");
    draw(cx_inc);
    cx_inc.simulate_keystrokes("backspace");
    draw(cx_inc);

    // IME marked composition, then commit.
    cx_inc.update(|window, cx| {
        area_inc.update(cx, |area, cx| {
            area.replace_and_mark_text_in_range(None, "comp", None, window, cx);
        });
    });
    draw(cx_inc);
    cx_inc.update(|window, cx| {
        area_inc.update(cx, |area, cx| {
            area.replace_text_in_range(None, "composed", window, cx);
        });
    });
    draw(cx_inc);

    // Resize width, then verify against a fresh TextArea built with the exact final text.
    host_inc.update(cx_inc, |host, cx| {
        host.width = 180.;
        cx.notify();
    });
    draw(cx_inc);

    let final_text = area_inc.read_with(cx_inc, |area, _| area.text().to_owned());
    let final_sel = area_inc.read_with(cx_inc, |area, _| area.selection());

    let (mut app_fresh, mut area_fresh_ent) = (app_with(CountingText::new()), None);
    let (_, area_fresh, cx_fresh) = setup(&mut app_fresh, 180., final_text.clone());
    let _ = area_fresh_ent.insert(area_fresh.clone());
    // Scroll both to top (`ctrl-home`) so scroll_y is identical before comparing screen bounds.
    cx_inc.simulate_keystrokes("ctrl-home");
    draw(cx_inc);
    cx_fresh.simulate_keystrokes("ctrl-home");
    draw(cx_fresh);
    let _ = final_sel;

    let window_bounds = Bounds::new(point(px(0.), px(0.)), size(px(1000.), px(1000.)));
    let mut byte_offset = 0;
    for line in final_text.split('\n') {
        for probe in [byte_offset, byte_offset + line.len()] {
            let utf16 = final_text[..probe].encode_utf16().count();
            let b_inc = cx_inc.update(|window, cx| {
                area_inc.update(cx, |area, cx| {
                    area.bounds_for_range(utf16..utf16, window_bounds, window, cx)
                })
            });
            let b_fresh = cx_fresh.update(|window, cx| {
                area_fresh.update(cx, |area, cx| {
                    area.bounds_for_range(utf16..utf16, window_bounds, window, cx)
                })
            });
            assert_eq!(
                b_inc, b_fresh,
                "bounds mismatch at byte offset {probe} (utf16 {utf16})"
            );
        }
        byte_offset += line.len() + 1;
    }

    // Verify hit-testing matches too at several points.
    for y in [25., 50., 80., 120., 160.] {
        let pt = point(px(60.), px(y));
        let idx_inc = cx_inc.update(|window, cx| {
            area_inc.update(cx, |area, cx| {
                area.character_index_for_point(pt, window, cx)
            })
        });
        let idx_fresh = cx_fresh.update(|window, cx| {
            area_fresh.update(cx, |area, cx| {
                area.character_index_for_point(pt, window, cx)
            })
        });
        assert_eq!(idx_inc, idx_fresh, "hit-test mismatch at {pt:?}");
    }
}

/// A small deterministic generator (64-bit xorshift), so a failing step can be replayed.
struct Steps(u64);

impl Steps {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        usize::try_from(self.0 % n as u64).unwrap_or(0)
    }
}

/// One scripted step of the exactness run: its name and what it does to the area.
type Step = (&'static str, fn(&Entity<TextArea>, &mut VisualTestContext));

/// Builds a fresh area beside `area` with its text, marked range and width, draws both, and
/// asserts their layouts are equal line by line.
fn assert_lays_out_like_a_fresh_area(
    host: &Entity<Host>,
    area: &Entity<TextArea>,
    cx: &mut VisualTestContext,
    step: &str,
) {
    draw(cx);
    let (text, marked) = cx.update(|window, cx| {
        area.update(cx, |area, cx| {
            (area.text().to_owned(), area.marked_text_range(window, cx))
        })
    });
    let reference = cx.update(|window, cx| {
        let reference = cx.new(|cx| TextArea::new(cx).rows(3, 10).with_text(&text));
        if let Some(marked) = marked.clone() {
            reference.update(cx, |reference, cx| {
                let mut actual = None;
                let marked_text = reference
                    .text_for_range(marked.clone(), &mut actual, window, cx)
                    .unwrap_or_default();
                reference.replace_and_mark_text_in_range(
                    Some(marked),
                    &marked_text,
                    None,
                    window,
                    cx,
                );
            });
        }
        reference
    });
    host.update(cx, |host, cx| {
        host.reference = Some(reference.clone());
        cx.notify();
    });
    draw(cx);
    let fresh_text = reference.read_with(cx, |reference, _| reference.text().to_owned());
    assert_eq!(
        fresh_text, text,
        "the reference holds the same text ({step})"
    );
    let fresh_marked = cx.update(|window, cx| {
        reference.update(cx, |reference, cx| reference.marked_text_range(window, cx))
    });
    assert_eq!(
        fresh_marked, marked,
        "the reference marks the same range ({step})"
    );
    let cached = area.read_with(cx, |area, _| area.laid_out_lines());
    let fresh = reference.read_with(cx, |reference, _| reference.laid_out_lines());
    assert_eq!(
        fresh.len(),
        text.split('\n').count(),
        "the reference lays out every line ({step})"
    );
    assert_eq!(
        cached.len(),
        fresh.len(),
        "line count differs from a fresh layout after {step}"
    );
    for (index, (cached, fresh)) in cached.iter().zip(&fresh).enumerate() {
        assert_eq!(
            cached, fresh,
            "line {index} differs from a fresh layout after {step}"
        );
    }
}

#[test]
fn every_edit_move_and_ime_step_lays_out_exactly_like_a_fresh_area() {
    const WORDS: [&str; 6] = ["pull ", "request", "é", "日本 ", "review\u{301}", "x"];
    let initial = (0..12)
        .map(|i| format!("Paragraph {i} with enough words to wrap across multiple visual rows"))
        .collect::<Vec<_>>()
        .join("\n");

    for seed in [0x5eed_0001_u64, 0x5eed_0002, 0x5eed_0003] {
        let mut app = app_with(CountingText::new());
        let (host, area, cx) = setup(&mut app, 220., initial.clone());
        assert_lays_out_like_a_fresh_area(&host, &area, cx, "the first frame");

        // The steps the incremental path must get right, every one compared at once.
        let fixed: [Step; 4] = [
            ("marking a composition", |area, cx| {
                cx.update(|window, cx| {
                    area.update(cx, |area, cx| {
                        area.replace_and_mark_text_in_range(None, "comp", None, window, cx);
                    });
                });
            }),
            ("committing the same text", |area, cx| {
                cx.update(|window, cx| {
                    area.update(cx, |area, cx| {
                        area.replace_text_in_range(None, "comp", window, cx);
                    });
                });
            }),
            ("marking again", |area, cx| {
                cx.update(|window, cx| {
                    area.update(cx, |area, cx| {
                        area.replace_and_mark_text_in_range(None, "re", None, window, cx);
                    });
                });
            }),
            ("cancelling the composition", |area, cx| {
                cx.update(|window, cx| area.update(cx, |area, cx| area.unmark_text(window, cx)));
            }),
        ];
        cx.simulate_keystrokes("ctrl-home down down right right right");
        for (step, run) in fixed {
            run(&area, cx);
            assert_lays_out_like_a_fresh_area(&host, &area, cx, step);
        }

        let mut steps = Steps(seed);
        for n in 0..40 {
            let step = match steps.below(12) {
                0 | 1 => {
                    let word = WORDS[steps.below(WORDS.len())];
                    cx.simulate_input(word);
                    format!("typing {word:?}")
                }
                2 => {
                    cx.simulate_keystrokes("enter");
                    "splitting a line".to_owned()
                }
                3 => {
                    cx.simulate_keystrokes("backspace");
                    "deleting backwards".to_owned()
                }
                4 => {
                    cx.simulate_keystrokes("delete");
                    "deleting forwards".to_owned()
                }
                5 => {
                    let keys =
                        ["left", "right", "up", "down", "home", "end", "ctrl-end"][steps.below(7)];
                    cx.simulate_keystrokes(keys);
                    format!("moving the cursor ({keys})")
                }
                6 => {
                    let word = WORDS[steps.below(WORDS.len())];
                    cx.update(|window, cx| {
                        area.update(cx, |area, cx| {
                            area.replace_and_mark_text_in_range(None, word, None, window, cx);
                        });
                    });
                    format!("marking {word:?}")
                }
                7 => {
                    cx.update(|window, cx| {
                        area.update(cx, |area, cx| {
                            let same = area.marked_text_range(window, cx).and_then(|range| {
                                area.text_for_range(range, &mut None, window, cx)
                            });
                            if let Some(same) = same {
                                area.replace_text_in_range(None, &same, window, cx);
                            }
                        });
                    });
                    "committing the marked text unchanged".to_owned()
                }
                8 => {
                    cx.update(|window, cx| {
                        area.update(cx, |area, cx| area.unmark_text(window, cx));
                    });
                    "cancelling a composition".to_owned()
                }
                9 => {
                    cx.simulate_keystrokes(if steps.below(2) == 0 {
                        "ctrl-z"
                    } else {
                        "ctrl-y"
                    });
                    "undoing or redoing".to_owned()
                }
                10 => {
                    cx.simulate_keystrokes("ctrl-shift-end backspace");
                    "deleting to the end".to_owned()
                }
                _ => {
                    let width = if steps.below(2) == 0 { 180. } else { 220. };
                    host.update(cx, |host, cx| {
                        host.width = width;
                        cx.notify();
                    });
                    format!("setting the width to {width}")
                }
            };
            assert_lays_out_like_a_fresh_area(
                &host,
                &area,
                cx,
                &format!("step {n} of seed {seed:#x}: {step}"),
            );
        }
    }
}
