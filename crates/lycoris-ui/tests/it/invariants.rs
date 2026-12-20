//! Property, model, layout, leak and per-frame performance tests for `lycoris-ui` components.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    AppContext as _, Context, Entity, Focusable as _, IntoElement, Modifiers, MouseButton,
    ParentElement as _, Render, ScrollDelta, ScrollEvent, ScrollSource, Styled as _,
    TestAppContext, TouchPhase, VisualTestContext, Window, div, img, point, px, size,
};
use lycoris_diff::{FileDiff, LineId, LineKind, LineSelection, PatchMode, parse, selection_patch};
use lycoris_theme::metrics;
use lycoris_ui::{
    BoundedImageCache, CodeView, DiffLayout, DiffView, DiffViewEvent, EmptyState,
    LineSelectionMode, LogBody, LogContent, LogView, Placeholder, TextArea, TextInput,
    TextInputEvent, TextPoint, TextSide, placeholder_content_selector,
};

use crate::support::{init, record_events};

struct AreaHost {
    area: Entity<TextArea>,
}

impl Render for AreaHost {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        div()
            .size_full()
            .p(px(16.))
            .child(div().w(px(500.)).child(self.area.clone()))
    }
}

fn draw(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
    if cx.update(Window::simulate_next_frame) > 0 {
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
    }
}

fn multi_hunk_diff(hunks: usize) -> Arc<FileDiff> {
    let mut raw = String::from(
        "diff --git a/src/large.rs b/src/large.rs\n--- a/src/large.rs\n+++ b/src/large.rs\n",
    );
    for h in 0..hunks {
        let start = h * 20 + 1;
        writeln!(raw, "@@ -{start},4 +{start},4 @@ fn block_{h}()").unwrap();
        writeln!(raw, " fn block_{h}() {{").unwrap();
        writeln!(raw, "-    let old_val_{h} = compute_old({h}, \"before\");").unwrap();
        writeln!(raw, "+    let new_val_{h} = compute_new({h}, \"after\");").unwrap();
        writeln!(raw, " }}").unwrap();
    }
    Arc::new(parse(raw.as_bytes()).files.remove(0))
}

#[gpui::test]
fn perf_text_area_select_all_redraws_on_large_buffer(cx: &mut TestAppContext) {
    init(cx);
    let doc = (0..5_000)
        .map(|i| {
            format!("Line {i:04}: editing a long pull request description with wrapping text.")
        })
        .collect::<Vec<_>>()
        .join("\n");
    let (host, cx) = cx.add_window_view(move |_, cx| AreaHost {
        area: cx.new(|cx| TextArea::new(cx).rows(3, 10).with_text(&doc)),
    });
    let area = host.read_with(cx, |host, _| host.area.clone());
    cx.update(|window, cx| window.focus(&area.focus_handle(cx), cx));
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));

    cx.simulate_keystrokes("ctrl-a");
    cx.update(|window, cx| window.draw(cx).clear(cx));

    let shaped_before = area.read_with(cx, |area, _| area.shaped_lines());
    let quads = area.read_with(cx, |area, _| area.drawn_selection_quads());
    assert!(
        quads > 0 && quads <= 15,
        "selection highlight quads must be viewport-culled, painted {quads} for 5,000 lines"
    );

    let frames = 20;
    let started = Instant::now();
    for _ in 0..frames {
        cx.update(|window, cx| window.draw(cx).clear(cx));
    }
    let elapsed = started.elapsed();
    let shaped_after = area.read_with(cx, |area, _| area.shaped_lines());
    let drawn_lines = area.read_with(cx, |area, _| area.drawn_lines());
    assert_eq!(
        shaped_after, shaped_before,
        "idle redraws with Ctrl+A must shape zero lines"
    );
    assert!(
        drawn_lines.len() <= 15,
        "only visible lines painted, got {}",
        drawn_lines.len()
    );
    eprintln!(
        "perf text_area (5,000 lines, Ctrl+A): {frames} frames in {:.2} ms ({:.2} ms/frame), quads={quads}",
        elapsed.as_secs_f64() * 1000.0,
        elapsed.as_secs_f64() * 1000.0 / f64::from(frames),
    );
}

/// Draws one frame and returns how many selection quads and which logical lines it painted.
fn area_frame(
    area: &Entity<TextArea>,
    cx: &mut VisualTestContext,
) -> (usize, std::ops::Range<usize>) {
    cx.update(|window, cx| window.draw(cx).clear(cx));
    area.read_with(cx, |area, _| {
        (area.drawn_selection_quads(), area.drawn_lines())
    })
}

/// Culling the selection highlight to the viewport must not drop a visible row. The lines
/// here are one row each, so the lines painted are the rows in view (plus at most one that
/// only touches the top edge), and every one of them that is selected needs its quad:
/// - a selection that starts far above the view and ends in its last row;
/// - one that ends three rows above the bottom of the view;
/// - one that starts in the first row of the view and runs on far below it;
/// - the first of these again over lines that wrap into several rows.
#[gpui::test]
fn text_area_selection_culling_keeps_a_quad_for_every_visible_selected_row(
    cx: &mut TestAppContext,
) {
    init(cx);
    let short = (0..400)
        .map(|i| format!("line {i:03}"))
        .collect::<Vec<_>>()
        .join("\n");
    let (host, cx) = cx.add_window_view(move |_, cx| AreaHost {
        area: cx.new(|cx| TextArea::new(cx).rows(3, 10).with_text(&short)),
    });
    let area = host.read_with(cx, |host, _| host.area.clone());
    cx.update(|window, cx| window.focus(&area.focus_handle(cx), cx));
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));

    // Everything selected, the caret at the end: the view is at the bottom and every row
    // in it is selected.
    cx.simulate_keystrokes("ctrl-a");
    let (above, drawn) = area_frame(&area, cx);
    assert!(drawn.len() >= 10, "ten rows are in view, painted {drawn:?}");
    assert_eq!(drawn.end, 400);
    assert!(
        above + 1 >= drawn.len() && above <= drawn.len(),
        "{above} quads for the selected lines {drawn:?}"
    );

    // The caret three rows up: the view stays, and the three rows below the caret lose
    // their highlight; nothing else does.
    cx.simulate_keystrokes("shift-up shift-up shift-up");
    let (shorter, still) = area_frame(&area, cx);
    assert_eq!(still, drawn, "the caret is still in view");
    assert_eq!(shorter + 3, above);

    // From the end up past the view: the caret's row is the first in view, and the
    // selection runs from it through every row below, in view and beyond.
    cx.simulate_keystrokes("ctrl-end");
    for _ in 0..40 {
        cx.simulate_keystrokes("shift-up");
    }
    let (below, moved) = area_frame(&area, cx);
    assert!(
        moved.end < 400 && moved.len() >= 10,
        "scrolled up to {moved:?}"
    );
    assert!(
        below == above || below == above + 1,
        "{below} quads with the selection running on below the view, {above} with it above"
    );

    // Lines that wrap into several rows each: as many rows are in view, all selected.
    let wrapped = (0..400)
        .map(|i| format!("Line {i:03}: {}", "a long line that wraps ".repeat(8)))
        .collect::<Vec<_>>()
        .join("\n");
    area.update(cx, |area, cx| area.set_text(&wrapped, cx));
    cx.simulate_keystrokes("ctrl-a");
    let (rows, lines) = area_frame(&area, cx);
    assert!(lines.len() < drawn.len(), "the lines wrap: {lines:?}");
    assert!(
        rows + 1 >= above && rows <= above + 1,
        "{rows} quads over wrapped lines, {above} over single rows"
    );
}

#[gpui::test]
fn perf_diff_view_multi_hunk_load_and_selected_redraws(cx: &mut TestAppContext) {
    init(cx);
    let diff = multi_hunk_diff(2_500);
    let all = LineSelection::all(&diff);
    let (view, cx) = cx.add_window_view(|_, cx| DiffView::new(cx));
    cx.simulate_resize(size(px(1200.), px(800.)));

    let t_load = Instant::now();
    view.update_in(cx, |view, window, cx| {
        view.set_line_selection(
            Some(LineSelectionMode {
                hunk_action: "Stage hunk".into(),
                selected_word: "staged".into(),
                patch: PatchMode::Stage,
            }),
            cx,
        );
        view.set_file(diff.clone(), cx);
        view.load_collapsed(cx);
        view.set_selection(&all, cx);
        window.focus(&view.focus_handle(cx), cx);
    });
    draw(cx);
    let load_ms = t_load.elapsed().as_secs_f64() * 1000.0;

    let frames = 30;
    let t_frames = Instant::now();
    for _ in 0..frames {
        view.update(cx, |_, cx| cx.notify());
        cx.update(|window, cx| window.draw(cx).clear(cx));
    }
    let frames_ms = t_frames.elapsed().as_secs_f64() * 1000.0;
    let drawn = view.read_with(cx, |view, _| view.drawn_rows());
    assert!(
        !drawn.is_empty() && drawn.len() <= 75,
        "drawn rows must stay bounded: {drawn:?}"
    );
    assert_eq!(
        view.read_with(cx, |view, _| view.selection().len()),
        all.len()
    );
    eprintln!(
        "perf diff_view (2,500 hunks / 10,000 lines, all selected): load={load_ms:.2} ms, {frames} frames={frames_ms:.2} ms ({:.2} ms/frame)",
        frames_ms / f64::from(frames),
    );
}

struct PlaceholderHost {
    spinner: bool,
}

impl Render for PlaceholderHost {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        let placeholder = if self.spinner {
            Placeholder::spinner("region", "region-spinner")
        } else {
            Placeholder::new(
                "region",
                EmptyState::new("No changes")
                    .description("Edit a file in this repository to see its diff here."),
            )
        };
        div().size_full().flex().flex_col().child(placeholder)
    }
}

#[gpui::test]
fn placeholder_is_centered_for_any_bounds_and_never_spills_above_top(cx: &mut TestAppContext) {
    init(cx);
    let (host, cx) = cx.add_window_view(|_, _| PlaceholderHost { spinner: false });
    assert_eq!(placeholder_content_selector("region"), "region:content");

    let sizes: &[(f32, f32)] = &[
        (140., 70.),
        (240., 120.),
        (280., 600.),
        (400., 400.),
        (800., 80.),
        (800., 600.),
        (1280., 800.),
        (1920., 1080.),
        (2560., 1440.),
    ];

    for spinner in [false, true] {
        host.update(cx, |host, cx| {
            host.spinner = spinner;
            cx.notify();
        });
        for &(w, h) in sizes {
            cx.simulate_resize(size(px(w), px(h)));
            draw(cx);
            let region = cx
                .debug_bounds("region")
                .unwrap_or_else(|| panic!("missing region bounds at {w}x{h} (spinner={spinner})"));
            let content = cx
                .debug_bounds("region:content")
                .unwrap_or_else(|| panic!("missing content bounds at {w}x{h} (spinner={spinner})"));

            let inset = metrics::EMPTY_STATE_INSET;
            assert!(
                content.size.width <= metrics::HELP_TEXT_WIDTH + px(1.5),
                "content width {:?} exceeded HELP_TEXT_WIDTH at {w}x{h}",
                content.size.width
            );
            assert!(
                content.top() >= region.top() + inset - px(1.5),
                "content top {:?} spilled above region top {:?} + inset at {w}x{h} (spinner={spinner})",
                content.top(),
                region.top()
            );

            // When content fits inside region minus insets, it must be centred on both axes.
            let inner_w = region.size.width - inset * 2.;
            let inner_h = region.size.height - inset * 2.;
            if content.size.width <= inner_w {
                let dx = (content.center().x - region.center().x).abs();
                assert!(
                    dx <= px(1.5),
                    "horizontal center off by {dx:?} at {w}x{h} (spinner={spinner}): region={region:?} content={content:?}"
                );
            }
            if content.size.height <= inner_h {
                let dy = (content.center().y - region.center().y).abs();
                assert!(
                    dy <= px(1.5),
                    "vertical center off by {dy:?} at {w}x{h} (spinner={spinner}): region={region:?} content={content:?}"
                );
            }
        }
    }
}

fn scroll_pixels(cx: &mut VisualTestContext, x: f32, y: f32, dy: f32) {
    cx.simulate_event(ScrollEvent {
        position: point(px(x), px(y)),
        delta: ScrollDelta::Pixels(point(px(0.), px(-dy))),
        modifiers: Modifiers::none(),
        touch_phase: TouchPhase::Moved,
        source: ScrollSource::default(),
    });
    draw(cx);
}

#[gpui::test]
fn virtualized_views_draw_only_visible_rows_for_any_viewport_and_scroll_offset(
    cx: &mut TestAppContext,
) {
    init(cx);
    // 1. DiffView across Unified & Split layouts, 4 viewport heights, multiple scroll offsets.
    let diff = multi_hunk_diff(2_500);
    let (diff_view, cx) = cx.add_window_view(|_, cx| DiffView::new(cx));
    diff_view.update_in(cx, |view, window, cx| {
        view.set_file(diff, cx);
        view.load_collapsed(cx);
        window.focus(&view.focus_handle(cx), cx);
    });
    for layout in [DiffLayout::Unified, DiffLayout::Split] {
        diff_view.update(cx, |view, cx| view.set_layout(layout, cx));
        for height in [200.0_f32, 400., 800., 1100.] {
            cx.simulate_resize(size(px(1000.), px(height)));
            cx.simulate_keystrokes("home");
            draw(cx);
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "viewport height divided by row height is a small positive row count"
            )]
            let max_expected = (height / 18.0).ceil() as usize + 35;

            let at_top = diff_view.read_with(cx, |v, _| v.drawn_rows());
            assert!(!at_top.is_empty() && at_top.len() <= max_expected);

            scroll_pixels(cx, 500., height / 2., 4_000.);
            let mid = diff_view.read_with(cx, |v, _| v.drawn_rows());
            assert!(mid.start > at_top.start, "scroll must advance drawn rows");
            assert!(
                mid.len() <= max_expected,
                "{layout:?} at h={height}: drew {} > {max_expected}",
                mid.len()
            );

            cx.simulate_keystrokes("end");
            draw(cx);
            let at_end = diff_view.read_with(cx, |v, _| v.drawn_rows());
            let total = diff_view.read_with(cx, |v, _| v.row_count());
            assert_eq!(at_end.end, total);
            assert!(at_end.len() <= max_expected);
        }
    }

    // 2. CodeView on 10,000 lines across viewport heights and jump offsets.
    let mut source = String::new();
    for line in 0..10_000 {
        writeln!(source, "let line_{line} = {line};").unwrap();
    }
    let (code_view, cx) = cx.add_window_view(|_, cx| CodeView::new(cx));
    code_view.update(cx, |view, cx| {
        view.set_source(Path::new("ten_k.rs"), Arc::from(source.into_bytes()), cx);
    });
    for height in [200.0_f32, 600., 1000.] {
        cx.simulate_resize(size(px(900.), px(height)));
        draw(cx);
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "viewport height divided by row height is a small positive row count"
        )]
        let max_expected = (height / 18.0).ceil() as usize + 35;
        for target in [1usize, 2_500, 7_500, 10_000] {
            code_view.update(cx, |view, cx| view.go_to_line(target, cx));
            draw(cx);
            let drawn = code_view.read_with(cx, |v, _| v.drawn_rows());
            assert!(
                drawn.contains(&(target - 1)),
                "CodeView target line {target} not in drawn {drawn:?}"
            );
            assert!(
                drawn.len() <= max_expected,
                "CodeView at h={height} drew {} > {max_expected}",
                drawn.len()
            );
        }
    }

    // 3. LogView on 10,000 lines across viewport heights and scroll positions.
    let mut log_raw = String::new();
    for line in 0..10_000 {
        writeln!(log_raw, "2026-12-19T12:00:00.0000000Z output line {line}").unwrap();
    }
    let (log_view, cx) = cx.add_window_view(LogView::new);
    log_view.update(cx, |view, cx| {
        view.show(
            LogContent {
                key: 1,
                sections: Vec::new(),
                body: LogBody::Whole(Arc::from(log_raw.into_bytes())),
                link_base: None,
            },
            cx,
        );
    });
    for height in [250.0_f32, 700.] {
        cx.simulate_resize(size(px(900.), px(height)));
        draw(cx);
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "viewport height divided by row height is a small positive row count"
        )]
        let max_expected = (height / 18.0).ceil() as usize + 35;
        let top = log_view.read_with(cx, |v, _| v.drawn_rows());
        assert!(!top.is_empty() && top.len() <= max_expected);
        scroll_pixels(cx, 400., height / 2., 3_000.);
        let mid = log_view.read_with(cx, |v, _| v.drawn_rows());
        assert!(mid.start > top.start);
        assert!(
            mid.len() <= max_expected,
            "LogView at h={height} drew {} > {max_expected}",
            mid.len()
        );
    }
}

struct SeedRng(u64);

impl SeedRng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn range(&mut self, bound: usize) -> usize {
        usize::try_from(self.next() % (bound as u64)).unwrap()
    }
}

/// Independent staging oracle: applies only the selected changed lines of `file` onto the
/// reconstructed old file's lines (with trailing newline tracking), returning the expected
/// staged lines and whether the staged file lacks a trailing newline.
fn model_stage(file: &FileDiff, selected: &LineSelection) -> (Vec<Vec<u8>>, bool) {
    let mut out: Vec<Vec<u8>> = Vec::new();
    let mut no_eof_nl = false;
    for (h_idx, hunk) in file.hunks().iter().enumerate() {
        for (l_idx, line) in hunk.lines.iter().enumerate() {
            let id = LineId {
                hunk: h_idx,
                line: l_idx,
            };
            let picked = selected.contains(id);
            match line.kind {
                LineKind::Context => {
                    out.push(line.text.to_vec());
                    no_eof_nl = line.no_newline_at_eof;
                }
                LineKind::Removed if !picked => {
                    out.push(line.text.to_vec());
                    no_eof_nl = line.no_newline_at_eof;
                }
                LineKind::Added if picked => {
                    out.push(line.text.to_vec());
                    no_eof_nl = line.no_newline_at_eof;
                }
                LineKind::Removed | LineKind::Added => {}
            }
        }
    }
    (out, no_eof_nl)
}

/// Applies a parsed unified patch's hunks directly to `old_lines` to verify the patch's
/// hunks contain the exact expected old/new lines and transform `old_lines` identically.
fn apply_patch_lines(old_lines: &[Vec<u8>], patch: &FileDiff) -> (Vec<Vec<u8>>, bool) {
    let mut out = Vec::new();
    let mut cursor = 0usize; // 0-based index into old_lines
    let mut no_eof_nl = false;
    for hunk in patch.hunks() {
        let start = if hunk.old.count == 0 {
            usize::try_from(hunk.old.start).unwrap()
        } else {
            usize::try_from(hunk.old.start - 1).unwrap()
        };
        while cursor < start {
            out.push(old_lines[cursor].clone());
            cursor += 1;
        }
        for line in &hunk.lines {
            match line.kind {
                LineKind::Context => {
                    assert_eq!(old_lines[cursor].as_slice(), line.text.as_slice());
                    out.push(line.text.to_vec());
                    no_eof_nl = line.no_newline_at_eof;
                    cursor += 1;
                }
                LineKind::Removed => {
                    assert_eq!(old_lines[cursor].as_slice(), line.text.as_slice());
                    cursor += 1;
                }
                LineKind::Added => {
                    out.push(line.text.to_vec());
                    no_eof_nl = line.no_newline_at_eof;
                }
            }
        }
    }
    while cursor < old_lines.len() {
        out.push(old_lines[cursor].clone());
        cursor += 1;
    }
    (out, no_eof_nl)
}

#[gpui::test]
fn diff_view_line_selection_maps_to_exact_patch_lines_for_arbitrary_diffs(cx: &mut TestAppContext) {
    init(cx);
    let (view, cx) = cx.add_window_view(|_, cx| DiffView::new(cx));
    cx.simulate_resize(size(px(1200.), px(800.)));

    for seed in 1u64..=32 {
        let mut rng = SeedRng(seed.wrapping_mul(0x517c_c1b7_2722_0a95));
        let mut raw = String::from("diff --git a/f.rs b/f.rs\n--- a/f.rs\n+++ b/f.rs\n");
        let hunk_count = 1 + rng.range(3);
        let mut old_cur = 1usize;
        let mut new_cur = 1usize;
        let mut old_all_lines: Vec<Vec<u8>> = Vec::new();
        for h in 0..hunk_count {
            let mut body = String::new();
            let mut old_c = 0usize;
            let mut new_c = 0usize;
            let lines_n = 3 + rng.range(8);
            for i in 0..lines_n {
                let kind = if i == 0 || i + 1 == lines_n {
                    0
                } else {
                    rng.range(3)
                };
                match kind {
                    0 => {
                        let text = format!("ctx_{seed}_{h}_{i}");
                        old_all_lines.push(text.as_bytes().to_vec());
                        writeln!(body, " {text}").unwrap();
                        old_c += 1;
                        new_c += 1;
                    }
                    1 => {
                        let text = format!("old_{seed}_{h}_{i}");
                        old_all_lines.push(text.as_bytes().to_vec());
                        writeln!(body, "-{text}").unwrap();
                        old_c += 1;
                    }
                    _ => {
                        let text = format!("new_{seed}_{h}_{i}");
                        writeln!(body, "+{text}").unwrap();
                        new_c += 1;
                    }
                }
            }
            // Exercise missing final newline on the last hunk for half of seeds.
            if h + 1 == hunk_count && seed % 2 == 0 {
                let old_last = format!("eof_old_{seed}");
                let new_last = format!("eof_new_{seed}");
                old_all_lines.push(old_last.as_bytes().to_vec());
                writeln!(body, "-{old_last}\n\\ No newline at end of file").unwrap();
                writeln!(body, "+{new_last}").unwrap();
                old_c += 1;
                new_c += 1;
            }
            writeln!(raw, "@@ -{old_cur},{old_c} +{new_cur},{new_c} @@").unwrap();
            raw.push_str(&body);
            old_cur += old_c;
            new_cur += new_c;
        }
        let diff = Arc::new(parse(raw.as_bytes()).files.remove(0));

        // Build an arbitrary subset of changed lines and pass through DiffView::set_selection
        // (which applies EOF partner closure just as interactive selection does).
        let mut wanted = LineSelection::new();
        for (h_idx, hunk) in diff.hunks().iter().enumerate() {
            for (l_idx, line) in hunk.lines.iter().enumerate() {
                if line.kind.is_change() && rng.range(2) == 0 {
                    wanted.insert(LineId {
                        hunk: h_idx,
                        line: l_idx,
                    });
                }
            }
        }
        let layout = if seed % 2 == 0 {
            DiffLayout::Split
        } else {
            DiffLayout::Unified
        };
        view.update(cx, |view, cx| {
            view.set_layout(layout, cx);
            view.set_line_selection(
                Some(LineSelectionMode {
                    hunk_action: "Stage hunk".into(),
                    selected_word: "staged".into(),
                    patch: PatchMode::Stage,
                }),
                cx,
            );
            view.set_file(diff.clone(), cx);
            view.set_selection(&wanted, cx);
        });
        draw(cx);

        let actual_sel = view.read_with(cx, |view, _| view.selection().clone());
        // Every line asked for is a changed line, so the view keeps it: without this the
        // checks below would pass for a view that dropped the whole selection.
        for id in wanted.iter() {
            assert!(
                actual_sel.contains(id),
                "seed {seed}: the view dropped selected line {id:?}"
            );
        }
        let patch_bytes = selection_patch(&diff, &actual_sel, PatchMode::Stage);
        if actual_sel.is_empty() {
            assert!(patch_bytes.is_none(), "empty selection must emit no patch");
            continue;
        }
        let patch_bytes = patch_bytes.expect("non-empty selection must emit a patch");
        let parsed_patch = parse(&patch_bytes).files.remove(0);

        // Verify exact change-line count matches selection cardinality.
        let patch_changed: usize = parsed_patch
            .hunks()
            .iter()
            .flat_map(|h| &h.lines)
            .filter(|l| l.kind.is_change())
            .count();
        assert_eq!(
            patch_changed,
            actual_sel.len(),
            "seed {seed}: patch changed line count must equal DiffView::selection().len()"
        );

        // Verify applying the emitted patch to the old file matches the independent oracle.
        let (expected_lines, expected_no_nl) = model_stage(&diff, &actual_sel);
        let (applied_lines, applied_no_nl) = apply_patch_lines(&old_all_lines, &parsed_patch);
        assert_eq!(
            applied_lines, expected_lines,
            "seed {seed}: applied patch diverged from independent staging model"
        );
        if seed % 2 == 0 {
            assert_eq!(
                applied_no_nl, expected_no_nl,
                "seed {seed}: EOF newline state mismatch"
            );
        }
    }
}

#[gpui::test]
fn diff_view_context_menu_reports_exact_row_side_and_preserves_selection(cx: &mut TestAppContext) {
    init(cx);
    let raw = concat!(
        "diff --git a/old.rs b/new.rs\n",
        "similarity index 90%\n",
        "rename from old.rs\n",
        "rename to new.rs\n",
        "--- a/old.rs\n",
        "+++ b/new.rs\n",
        "@@ -1,3 +1,3 @@ fn demo\n",
        " keep();\n",
        "-old_call();\n",
        "+new_call();\n",
        " end();\n",
    );
    let diff = Arc::new(parse(raw.as_bytes()).files.remove(0));
    let (view, cx) = cx.add_window_view(|_, cx| DiffView::new(cx));
    cx.simulate_resize(size(px(1200.), px(800.)));
    view.update_in(cx, |view, window, cx| {
        view.set_file(diff, cx);
        window.focus(&view.focus_handle(cx), cx);
    });
    draw(cx);
    let events = record_events::<_, DiffViewEvent>(&view, cx);

    // Row 0 is the rename notice: right-clicking it must emit no ContextMenu event.
    cx.simulate_mouse_down(
        point(px(200.), px(10.)),
        MouseButton::Right,
        Modifiers::none(),
    );
    cx.simulate_mouse_up(
        point(px(200.), px(10.)),
        MouseButton::Right,
        Modifiers::none(),
    );
    draw(cx);
    assert!(
        events.borrow().is_empty(),
        "right-clicking a notice row must not open a context menu"
    );

    // Select text on row 2 (`keep();`), then right-click row 3 (`-old_call();`).
    view.update(cx, |view, cx| {
        view.select_text(
            TextPoint { row: 2, offset: 0 },
            TextPoint { row: 2, offset: 4 },
            TextSide::Unified,
            cx,
        );
    });
    draw(cx);
    let pos = view
        .read_with(cx, |v, _| {
            v.text_position(TextPoint { row: 3, offset: 2 }, TextSide::Unified)
        })
        .expect("row 3 laid out");
    cx.simulate_mouse_down(pos, MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(pos, MouseButton::Right, Modifiers::none());
    draw(cx);

    assert_eq!(
        events.borrow().last(),
        Some(&DiffViewEvent::ContextMenu {
            line: Some(LineId { hunk: 0, line: 1 }),
            hunk: Some(0),
        })
    );
    view.read_with(cx, |view, _| {
        assert_eq!(view.context_line_text().as_deref(), Some("old_call();"));
        assert_eq!(
            view.selected_text().as_deref(),
            Some("keep"),
            "right-click must preserve existing text selection"
        );
    });
}

struct ImageHost {
    cache: Entity<BoundedImageCache>,
    shown: PathBuf,
}

impl Render for ImageHost {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        div().size(px(64.)).child(
            img(Arc::<Path>::from(self.shown.as_path()))
                .size(px(16.))
                .image_cache(&self.cache),
        )
    }
}

#[gpui::test]
fn bounded_image_cache_evicts_expired_failures_on_success_and_caps_total_failures(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let valid = dir.path().join("ok.png");
    image::RgbImage::from_pixel(16, 16, image::Rgb([120, 120, 120]))
        .save(&valid)
        .unwrap();
    let retry_after = Duration::from_secs(60);
    let cache = cx.update(|cx| BoundedImageCache::new(64 * 1024, retry_after, cx));
    let first_missing = dir.path().join("missing-0.png");
    let held = cache.clone();
    let (host, cx) = cx.add_window_view(move |_, _| ImageHost {
        cache: held,
        shown: first_missing,
    });
    cx.run_until_parked();

    // 1. Fail 5 distinct images, advance past retry_after, then load a WORKING image:
    //    expired failures must be dropped even though no new failure occurred.
    for i in 1..5 {
        let p = dir.path().join(format!("missing-{i}.png"));
        host.update(cx, |h, cx| {
            h.shown = p;
            cx.notify();
        });
        cx.run_until_parked();
    }
    assert_eq!(cache.read_with(cx, |c, _| c.len()), 5);

    cx.executor().advance_clock(retry_after);
    host.update(cx, |h, cx| {
        h.shown = valid.clone();
        cx.notify();
    });
    cx.run_until_parked();
    assert_eq!(
        cache.read_with(cx, |c, _| c.len()),
        1,
        "expired failures must be evicted when a valid image loads after retry_after"
    );
    assert_eq!(cache.read_with(cx, |c, _| c.bytes()), 16 * 16 * 4);

    // 2. Load more than MAX_FAILED_ENTRIES missing images within retry_after:
    //    the failure table must stay bounded instead of growing without limit.
    let overflow = BoundedImageCache::MAX_FAILED_ENTRIES + 40;
    for i in 0..overflow {
        let p = dir.path().join(format!("burst-missing-{i}.png"));
        host.update(cx, |h, cx| {
            h.shown = p;
            cx.notify();
        });
        cx.run_until_parked();
    }
    let len = cache.read_with(cx, |c, _| c.len());
    assert!(
        len <= BoundedImageCache::MAX_FAILED_ENTRIES + 1,
        "failed entries grew unbounded: {len} > {}",
        BoundedImageCache::MAX_FAILED_ENTRIES + 1
    );
}

struct InputLeakHost {
    live: Entity<TextInput>,
    transient: Option<Entity<TextInput>>,
}

impl Render for InputLeakHost {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(self.live.clone())
            .children(self.transient.clone())
    }
}

#[gpui::test]
fn text_input_drop_releases_focus_and_blur_subscriptions(cx: &mut TestAppContext) {
    init(cx);
    let (host, cx) = cx.add_window_view(|window, cx| InputLeakHost {
        live: cx.new(|cx| TextInput::new(window, cx)),
        transient: None,
    });
    let live = host.read_with(cx, |h, _| h.live.clone());
    let live_events = record_events::<_, TextInputEvent>(&live, cx);

    // Focus events fire only for the active window, on draw.
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();

    // Create, focus, draw, blur and drop 30 transient inputs repeatedly.
    for _ in 0..30 {
        let transient = cx.update(|window, cx| cx.new(|cx| TextInput::new(window, cx)));
        host.update(cx, |h, cx| {
            h.transient = Some(transient.clone());
            cx.notify();
        });
        cx.update(|window, cx| {
            window.focus(&transient.focus_handle(cx), cx);
            window.draw(cx).clear(cx);
        });
        host.update(cx, |h, cx| {
            h.transient = None;
            cx.notify();
        });
        drop(transient);
        cx.update(|window, cx| window.draw(cx).clear(cx));
    }

    // Focus and blur the surviving input: subscriptions on it still work cleanly.
    live_events.borrow_mut().clear();
    cx.update(|window, cx| {
        window.focus(&live.focus_handle(cx), cx);
        window.draw(cx).clear(cx);
        window.blur(cx);
        window.draw(cx).clear(cx);
    });
    assert_eq!(
        live_events.borrow().as_slice(),
        [TextInputEvent::Focused, TextInputEvent::Blurred]
    );
}
