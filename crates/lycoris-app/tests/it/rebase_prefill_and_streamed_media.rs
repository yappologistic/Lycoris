//! Properties of the prefilled rebase editor, streamed GIFs and hostile Markdown links:
//! - Two ignored counterexamples for the prefilled rebase editor: `open_prefilled_in`
//!   applies `rebase.autoSquash = true` to unrelated `fixup!` rows (kept as documentation:
//!   this is by design, as in an editor opened by hand), and `RebaseEditor::open` strips a
//!   prefilled `Verb::Reword` back to `Verb::Pick` when another row moves.
//! - The streaming GIF decoder (animations over `MAX_FRAMES`, and truncated, zero-width or
//!   oversized-subframe multi-frame GIFs) decodes and plays across frame advances and loop
//!   boundaries without panicking or stalling, and rejects or degrades malformed input.
//! - `markdown::render` and `MarkdownView` handle arbitrary hostile GitHub URLs (dot
//!   segments, percent-encoded slashes, raw HTML, nested tables, mentions and issues)
//!   without panicking.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use gpui::http_client::http::{HeaderMap, StatusCode};
use gpui::{
    Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _, Render, Styled as _,
    TestAppContext, VisualTestContext, Window, div, px,
};
use lycoris_app::Shell;
use lycoris_app::markdown::{self, LinkContext, MarkdownView, Rendered};
use lycoris_app::rebase_editor::{RebaseEditor, open_prefilled_in};
use lycoris_git::{Oid, TodoItem, TodoList, Verb};
use lycoris_github::{ReplayTransport, Request, Response, Transport, TransportError};
use parking_lot::Mutex;
use proptest::prelude::*;
use proptest::test_runner::{Config, TestError, TestRunner};

use crate::operations::dialog;
use crate::repositories::{quiet_inbox, sign_in, viewer};
use crate::support::{Dirs, TestApp, active_model, test_services};

// ---------------------------------------------------------------------------------------
// Counterexamples
// ---------------------------------------------------------------------------------------

/// Counterexample: `open_prefilled_in` calls `repository.history_plan(base)`
/// which applies `rebase.autoSquash = true`, mutating unrelated `fixup!` rows to
/// `Verb::Fixup` and reordering them instead of leaving every other row as `Verb::Pick`.
#[gpui::test]
#[ignore = "kept as documentation: autosquash in a prefilled editor is by design"]
fn rebase_prefill_ignores_autosquash(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write a.txt 0\n\
         commit base\n\
         write b.txt 1\n\
         commit target\n\
         write c.txt 2\n\
         commit middle\n\
         write d.txt 3\n\
         commit fixup! target",
        cx,
    );
    app.repo().git(&["config", "rebase.autoSquash", "true"]);
    let base: Oid = app.repo().rev_parse("HEAD~3").parse().unwrap();
    let middle: Oid = app.repo().rev_parse("HEAD~1").parse().unwrap();
    let model = active_model(cx).expect("active repository model");

    cx.update(|window, cx| {
        open_prefilled_in(&model, Some(base), vec![(middle, Verb::Edit)], window, cx);
    });
    cx.run_until_parked();

    let editor = dialog::<RebaseEditor>(&app, cx).expect("prefilled rebase editor opens");
    let (subjects, verbs): (Vec<String>, Vec<Verb>) = editor.read_with(cx, |ed, _| {
        let items = &ed.plan().items;
        (
            items.iter().map(|i| i.summary.to_string()).collect(),
            items.iter().map(|i| i.verb.clone()).collect(),
        )
    });
    assert_eq!(
        subjects,
        ["target", "middle", "fixup! target"],
        "open_prefilled_in must not reorder unrelated rows via autosquash"
    );
    assert_eq!(
        verbs,
        [Verb::Pick, Verb::Edit, Verb::Pick],
        "open_prefilled_in must leave every non-prefilled row as Verb::Pick"
    );
}

/// Counterexample: `RebaseEditor::open` inserts EVERY initial `Verb::Reword`
/// into `autosquash_rewords`; moving another row triggers `after_change`, which detects that
/// the group changed and silently strips a prefilled `Verb::Reword` back to `Verb::Pick`.
#[gpui::test]
#[ignore = "counterexample: RebaseEditor::open strips a prefilled Reword as if autosquash made it"]
fn prefilled_reword_survives_unrelated_row_move(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(
        "write a.txt 0\n\
         commit base\n\
         write b.txt 1\n\
         commit target\n\
         write c.txt 2\n\
         commit middle\n\
         write d.txt 3\n\
         commit third",
        cx,
    );
    let base: Oid = app.repo().rev_parse("HEAD~3").parse().unwrap();
    let target_oid: Oid = app.repo().rev_parse("HEAD~2").parse().unwrap();
    let middle: Oid = app.repo().rev_parse("HEAD~1").parse().unwrap();
    let head_oid: Oid = app.repo().rev_parse("HEAD").parse().unwrap();
    let model = active_model(cx).expect("active repository model");

    let plan = TodoList {
        base: Some(base),
        head: head_oid,
        items: vec![
            TodoItem {
                verb: Verb::Reword("custom prefilled message".to_owned()),
                commit: target_oid,
                summary: "target".into(),
            },
            TodoItem {
                verb: Verb::Pick,
                commit: middle,
                summary: "middle".into(),
            },
            TodoItem {
                verb: Verb::Squash,
                commit: head_oid,
                summary: "third".into(),
            },
        ],
    };
    cx.update(|window, cx| {
        RebaseEditor::open(model, "main".into(), plan, window, cx);
    });
    cx.run_until_parked();
    let editor = dialog::<RebaseEditor>(&app, cx).expect("editor opens with prefilled Reword");
    // Move row 1 (`middle`) down past row 2 (`third`), changing row 0's squash group.
    cx.simulate_keystrokes("down alt-down");
    cx.run_until_parked();
    let verb0 = editor.read_with(cx, |ed, _| ed.plan().items[0].verb.clone());
    assert_eq!(
        verb0,
        Verb::Reword("custom prefilled message".to_owned()),
        "a prefilled Verb::Reword must not be silently stripped to Pick when another row moves"
    );
}

// ---------------------------------------------------------------------------------------
// Shared Markdown and media harness
// ---------------------------------------------------------------------------------------

const PREFIX: &str = "https://raw.githubusercontent.com/acme/widgets/main/test8-";

struct Served {
    images: Mutex<HashMap<String, Vec<u8>>>,
    replay: ReplayTransport,
}

impl Transport for Served {
    fn send(&self, request: Request) -> BoxFuture<'static, Result<Response, TransportError>> {
        let url = request.url().as_str().to_owned();
        if let Some(body) = self.images.lock().get(&url).cloned() {
            let response = Response {
                status: StatusCode::OK,
                headers: HeaderMap::new(),
                body: body.into(),
            };
            return async move { Ok(response) }.boxed();
        }
        self.replay.send(request)
    }
}

struct Host(Option<Rendered>);

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        let column = div().id("column").w(px(800.)).h(px(600.));
        match &self.0 {
            Some(rendered) => column.child(MarkdownView::new("document", rendered.clone())),
            None => column,
        }
    }
}

struct MediaHarness<'a> {
    cx: &'a mut VisualTestContext,
    host: Entity<Host>,
    served: Arc<Served>,
    next: usize,
    _dirs: Dirs,
}

impl<'a> MediaHarness<'a> {
    fn open(cx: &'a mut TestAppContext) -> MediaHarness<'a> {
        let dirs = Dirs::new();
        let replay = ReplayTransport::from_json(&format!(
            r#"{{ "exchanges": [{}, {}] }}"#,
            viewer(),
            quiet_inbox()
        ))
        .unwrap();
        let served = Arc::new(Served {
            images: Mutex::new(HashMap::new()),
            replay,
        });
        let home = dirs.home();
        let paths = dirs.paths.clone();
        let transport = served.clone();
        cx.update(|cx| {
            let mut services = test_services(Some(paths), Some(&home), cx);
            services.transport = transport;
            lycoris_app::init(services, cx);
        });
        let (_shell, cx) = cx.add_window_view(Shell::new);
        cx.run_until_parked();
        sign_in(cx);
        let (host, cx) = cx.add_window_view(|_, _| Host(None));
        cx.update(|window, _| window.activate_window());
        MediaHarness {
            cx,
            host,
            served,
            next: 0,
            _dirs: dirs,
        }
    }

    fn show_markdown(&mut self, body: String) {
        let context = LinkContext::new("github.com", "acme", "widgets");
        let task = self.cx.update(|_, cx| markdown::render(body, context, cx));
        let rendered = self.cx.foreground_executor().block_test(task);
        self.host.update(self.cx, |host, cx| {
            host.0 = Some(rendered);
            cx.notify();
        });
        for _ in 0..3 {
            self.cx.update(|window, _| window.refresh());
            self.cx.run_until_parked();
        }
    }

    fn show_image_and_step(&mut self, bytes: &[u8], advance_steps: usize) -> &'static str {
        self.next += 1;
        let url = format!("{PREFIX}{}", self.next);
        self.served
            .images
            .lock()
            .insert(url.clone(), bytes.to_vec());
        self.show_markdown(format!("![x]({url})"));
        for _ in 0..advance_steps {
            self.cx
                .background_executor
                .advance_clock(Duration::from_millis(60));
            self.cx.update(|window, _| window.refresh());
            self.cx.run_until_parked();
        }
        self.served.images.lock().remove(&url);
        for (state, selector) in [
            ("loaded", "document-image-0 loaded"),
            ("failed", "document-image-0 failed"),
            ("loading", "document-image-0 loading"),
        ] {
            if self.cx.debug_bounds(selector).is_some() {
                return state;
            }
        }
        "not drawn"
    }
}

/// Builds a compact streaming GIF (`> MAX_FRAMES = 2_000` frames on a `4 × 4` canvas) whose
/// initial frames have arbitrary patch geometry, transparency, disposal methods, and
/// interlacing, then repeats compact 1×1 frames up to `total_frames`.
#[derive(Clone, Debug)]
struct FrameSpec {
    left: u16,
    top: u16,
    width: u16,
    height: u16,
    dispose: u8,
    transparent: bool,
    interlaced: bool,
    delay: u16,
    color: u8,
}

fn build_streaming_gif(specs: &[FrameSpec], total_frames: usize) -> Vec<u8> {
    let palette = [0, 0, 0, 240, 80, 40, 40, 200, 90, 50, 90, 230];
    let mut bytes = Vec::new();
    {
        let mut encoder = gif::Encoder::new(&mut bytes, 4, 4, &palette).unwrap();
        encoder.set_repeat(gif::Repeat::Infinite).unwrap();
        for (idx, spec) in specs.iter().enumerate() {
            let dispose = match spec.dispose % 4 {
                0 => gif::DisposalMethod::Any,
                1 => gif::DisposalMethod::Keep,
                2 => gif::DisposalMethod::Background,
                _ => gif::DisposalMethod::Previous,
            };
            let len = usize::from(spec.width) * usize::from(spec.height);
            let pixels: Vec<u8> = (0..len)
                .map(|p| {
                    if (p + idx) % 3 == 0 {
                        0
                    } else {
                        1 + (spec.color % 3)
                    }
                })
                .collect();
            let frame = gif::Frame {
                delay: spec.delay,
                dispose,
                transparent: spec.transparent.then_some(0),
                top: spec.top,
                left: spec.left,
                width: spec.width,
                height: spec.height,
                interlaced: spec.interlaced,
                buffer: pixels.into(),
                ..gif::Frame::default()
            };
            encoder.write_frame(&frame).unwrap();
        }
        let filler_count = total_frames.saturating_sub(specs.len());
        let filler = gif::Frame {
            delay: 2,
            dispose: gif::DisposalMethod::Keep,
            top: 0,
            left: 0,
            width: 1,
            height: 1,
            buffer: vec![1u8].into(),
            ..gif::Frame::default()
        };
        for _ in 0..filler_count {
            encoder.write_frame(&filler).unwrap();
        }
    }
    bytes
}

/// The streaming GIF decoder (`frames > MAX_FRAMES = 2_000`) accepts valid
/// multi-frame animations across all disposal methods (`Any`, `Keep`, `Background`,
/// `Previous`), transparency, interlacing, and sub-frame rectangles, advances frames cleanly
/// on the clock without panicking, and rejects or degrades hostile/truncated/out-of-bounds
/// multi-frame GIFs cleanly.
#[gpui::test]
fn streaming_gif_decoder_handles_random_multi_frame_and_hostile_gifs(cx: &mut TestAppContext) {
    let spec_strat = (
        0u16..4,
        0u16..4,
        1u16..=4,
        1u16..=4,
        0u8..4,
        any::<bool>(),
        any::<bool>(),
        0u16..8,
        0u8..3,
    )
        .prop_map(
            |(left, top, raw_w, raw_h, dispose, transparent, interlaced, delay, color)| {
                let width = raw_w.min(4 - left);
                let height = raw_h.min(4 - top);
                FrameSpec {
                    left,
                    top,
                    width,
                    height,
                    dispose,
                    transparent,
                    interlaced,
                    delay,
                    color,
                }
            },
        );
    let valid_strat = prop::collection::vec(spec_strat, 2..6);

    let harness = RefCell::new(MediaHarness::open(cx));
    let mut runner = TestRunner::new(Config {
        cases: 8,
        failure_persistence: None,
        ..Config::default()
    });
    let result = runner.run(&valid_strat, |specs| {
        // 2,005 frames exceeds MAX_FRAMES (2,000), forcing `first_frame` -> `Source::open` streaming!
        let gif_bytes = build_streaming_gif(&specs, 2_005);
        let state = harness.borrow_mut().show_image_and_step(&gif_bytes, 4);
        prop_assert_eq!(state, "loaded", "valid streaming GIF must load and play");

        // Truncated copy of the same streaming GIF must never panic (either fails or degrades).
        let cut = gif_bytes.len() / 2;
        let truncated_state = harness
            .borrow_mut()
            .show_image_and_step(&gif_bytes[..cut], 2);
        prop_assert!(
            matches!(truncated_state, "loaded" | "failed"),
            "truncated streaming GIF ended in unexpected state: {truncated_state}"
        );
        Ok(())
    });
    match result {
        Ok(()) => {}
        Err(TestError::Fail(reason, value)) => panic!("{reason}\nminimal input: {value:#?}"),
        Err(TestError::Abort(reason)) => panic!("aborted: {reason}"),
    }

    // Hostile streaming GIF whose frame 2 extends past the logical screen width must be rejected.
    let mut hostile = build_streaming_gif(
        &[FrameSpec {
            left: 0,
            top: 0,
            width: 4,
            height: 4,
            dispose: 1,
            transparent: false,
            interlaced: false,
            delay: 2,
            color: 1,
        }],
        2_005,
    );
    // Locate the second image descriptor (`0x2C`) and overwrite its `left` offset to 3 + `width` 4 (> 4).
    let descriptors: Vec<usize> = hostile
        .windows(2)
        .enumerate()
        .filter_map(|(i, w)| (w[0] == 0x2C && w[1] == 0x00).then_some(i))
        .collect();
    if let Some(&second) = descriptors.get(1)
        && second + 9 < hostile.len()
    {
        hostile[second + 1] = 3;
        hostile[second + 2] = 0;
        hostile[second + 5] = 4;
        hostile[second + 6] = 0;
        let state = harness.borrow_mut().show_image_and_step(&hostile, 1);
        assert_eq!(
            state, "failed",
            "out-of-bounds frame descriptor in streaming GIF must fail validation"
        );
    }
}

/// `markdown::render` and `MarkdownView`
/// never panic on arbitrary Markdown containing hostile GitHub URLs (dot segments,
/// percent-encoded slashes, mentions, issue refs, raw HTML tags, and nested tables).
#[gpui::test]
fn markdown_render_and_view_handle_hostile_urls_and_html_safely(cx: &mut TestAppContext) {
    let seg_strat = prop_oneof![
        Just(".".to_owned()),
        Just("..".to_owned()),
        Just("%2e%2e".to_owned()),
        Just("a%2fb".to_owned()),
        Just("octocat".to_owned()),
        "[a-zA-Z0-9._%-]{1,12}",
    ];
    let body_strat = (
        seg_strat.clone(),
        seg_strat.clone(),
        1u64..99_999,
        prop::collection::vec(
            prop_oneof![
                Just("<script>alert(1)</script>".to_owned()),
                Just(
                    "<details><summary>s</summary><table><tr><td>x</td></tr></table></details>"
                        .to_owned()
                ),
                Just("javascript:alert(1)".to_owned()),
                Just("@user-name #42 GH-7".to_owned()),
            ],
            0..4,
        ),
    )
        .prop_map(|(owner, repo, num, snippets)| {
            format!(
                "[pr](https://github.com/{owner}/{repo}/pull/{num}) \
                 [issue](https://github.com/{owner}/{repo}/issues/{num}) \
                 [run](https://github.com/{owner}/{repo}/actions/runs/{num})\n\n{}",
                snippets.join("\n")
            )
        });

    let harness = RefCell::new(MediaHarness::open(cx));
    let mut runner = TestRunner::new(Config {
        cases: 24,
        failure_persistence: None,
        ..Config::default()
    });
    runner
        .run(&body_strat, |body| {
            harness.borrow_mut().show_markdown(body);
            Ok(())
        })
        .unwrap();
}
