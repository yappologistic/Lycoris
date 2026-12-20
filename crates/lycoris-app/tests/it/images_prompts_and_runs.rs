//! Regression tests for hostile images, prompts, staging a hunk and workflow runs. Each was written
//! failing against the bug and now pins the fix.
//!
//! The image cases follow `hostile_images.rs`: each serves an image small enough to be
//! harmless here and expects the calm failed card, because the checks must refuse it before
//! GPUI or `usvg` sees it. The hostile shape is kept, scaled down, so a passing check would
//! draw it as loaded instead.
#![cfg(test)]

use std::fmt::Write as _;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _, Render, Styled as _,
    TestAppContext, VisualTestContext, Window, div, px,
};
use lycoris_app::Screen;
use lycoris_app::Shell;
use lycoris_app::accounts::PromptSheet;
use lycoris_app::markdown::{self, LinkContext, MarkdownView, Rendered};
use lycoris_app::shortcuts::ShortcutSheet;
use lycoris_git::credential::{Prompt, Reply};
use lycoris_github::ReplayTransport;
use serde_json::json;

use crate::actions::{API, failed_job_log, failed_run, run, runs_on_main, workflows};
use crate::operations::refresh;
use crate::pull_requests::{PULLS, check_run, checks, get, no_rules, pull, repository};
use crate::repositories::{open_app, sign_in, viewer};
use crate::support::{TestApp, app_state};

// ---------------------------------------------------------------------------------------
// Helpers

/// The `Range` every image download asks with: one byte past the 10 MB cap.
const RANGE: &str = "bytes=0-10485760";

/// Where the hostile image is served from (one of GitHub's own hosts, fetched directly).
const URL: &str = "https://raw.githubusercontent.com/acme/widgets/main/hostile";

const SVG: &str = r#"xmlns="http://www.w3.org/2000/svg""#;

struct Host(Rendered);

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        div()
            .id("column")
            .w(px(800.))
            .h(px(600.))
            .child(MarkdownView::new("document", self.0.clone()))
    }
}

/// Signs in, shows `![x](URL)` with `body` served at [`URL`], and returns the state the
/// image ends in (`loaded` or `failed`), from its debug selector (as `hostile_images` does).
fn state_of(body: &[u8], cx: &mut TestAppContext) -> &'static str {
    let exchange = json!({
        "request": { "method": "GET", "url": URL, "headers": { "range": RANGE } },
        "response": { "status": 200, "body_bytes": body }
    });
    // No repository: the first-run screen lists the account's repositories.
    let exchanges = [
        viewer(),
        exchange.to_string(),
        crate::inbox::no_repositories(),
    ];
    let (_app, _transport, cx): (_, Arc<ReplayTransport>, &mut VisualTestContext) =
        open_app(None, &exchanges, None, cx);
    sign_in(cx);
    let context = LinkContext::new("github.com", "acme", "widgets");
    let task = cx.update(|_, cx| markdown::render(format!("![x]({URL})"), context, cx));
    let rendered = cx.foreground_executor().block_test(task);
    let (_host, cx) = cx.add_window_view(move |_, _| Host(rendered));
    for _ in 0..3 {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }
    for (state, selector) in [
        ("loaded", "document-image-0 loaded"),
        ("failed", "document-image-0 failed"),
        ("loading", "document-image-0 loading"),
    ] {
        if cx.debug_bounds(selector).is_some() {
            return state;
        }
    }
    "not drawn"
}

/// Masks nested `levels` deep with `per` shapes each, every shape of a level masked by the
/// level below, and `per` shapes masked by the top level: what the nested-mask check counts
/// (`per`^`levels` conversions). `id` writes each mask's id attribute.
fn nested_masks(per: usize, levels: usize, id: &dyn Fn(usize) -> String) -> String {
    let mut body = String::from("<defs>");
    for level in 0..levels {
        write!(body, "<mask {}>", id(level)).unwrap();
        for _ in 0..per {
            if level == 0 {
                body.push_str(r#"<rect width="1" height="1" fill="white"/>"#);
            } else {
                write!(
                    body,
                    r#"<rect width="1" height="1" fill="white" mask="url(#m{})"/>"#,
                    level - 1
                )
                .unwrap();
            }
        }
        body.push_str("</mask>");
    }
    body.push_str("</defs>");
    for _ in 0..per {
        write!(
            body,
            r#"<rect width="10" height="10" mask="url(#m{})"/>"#,
            levels - 1
        )
        .unwrap();
    }
    body
}

fn dialog<V: 'static>(shell: &Entity<Shell>, cx: &mut VisualTestContext) -> Option<Entity<V>> {
    shell
        .read_with(cx, |shell, _| shell.dialog().cloned())
        .and_then(|view| view.downcast::<V>().ok())
}

fn redraw(cx: &mut VisualTestContext) {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

fn drawn(selector: &'static str, cx: &mut VisualTestContext) -> bool {
    redraw(cx);
    cx.debug_bounds(selector).is_some()
}

/// Advances the clock one second at a time (each step fires a deadline once).
fn seconds(count: u64, cx: &mut VisualTestContext) {
    for _ in 0..count {
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
    }
}

// ---------------------------------------------------------------------------------------
// 2.1: elements in no namespace are SVG to `usvg`, so every check must look at them too.
//
// The reported trigger, `<g xmlns="">`, is harmless: roxmltree records `xmlns=""` as a
// namespace whose URI is empty (`Some("")`), and `usvg` skips that subtree too (it builds
// nothing). An element has no namespace (`None`) when no default namespace is in scope: under
// a root written with a prefix, `<s:svg xmlns:s="http://www.w3.org/2000/svg">`, every
// unprefixed element is `None`, which `usvg` 0.49 builds as SVG (`parse_tag_name`:
// `None | Some(SVG_NS)`). `check` and `links::is_svg` take the same set (`is_svg_namespace`);
// before the fix they looked only at `Some(SVG_NAMESPACE)` and skipped these elements.
// The prolog gets the bytes past `looks_like_svg`.

/// A 20 × 20 SVG whose root has a prefix and no default namespace, holding `body` unprefixed.
fn prefixed_svg(body: &str) -> Vec<u8> {
    format!(
        r#"<?xml version="1.0"?><s:svg xmlns:s="http://www.w3.org/2000/svg" width="20" height="20">{body}</s:svg>"#
    )
    .into_bytes()
}

/// A `pattern` (refused: it multiplies its content) in no namespace is caught by the element
/// allow-list and the image fails, as it does in the SVG namespace.
#[gpui::test]
fn an_svg_with_a_refused_element_in_no_namespace_is_refused(cx: &mut TestAppContext) {
    let body = prefixed_svg(
        r#"<defs><pattern id="p" width="4" height="4" patternUnits="userSpaceOnUse"><rect width="2" height="2" fill="red"/></pattern></defs><rect width="20" height="20" fill="url(#p)"/>"#,
    );
    assert_eq!(state_of(&body, cx), "failed");
}

/// The billion-laughs guard (a `use` may not target anything holding a `use`) collects `use`
/// elements in no namespace too: copies of copies there are refused.
#[gpui::test]
fn an_svg_whose_uses_of_uses_are_in_no_namespace_is_refused(cx: &mut TestAppContext) {
    let body = prefixed_svg(
        r##"<defs><g id="a"><rect width="20" height="20" fill="red"/></g><g id="b"><use href="#a"/><use href="#a"/></g></defs><g id="c"><use href="#b"/><use href="#b"/></g>"##,
    );
    assert_eq!(state_of(&body, cx), "failed");
}

/// The nested-mask count (`links::Expansion`) recognises a mask in no namespace too: the
/// Shape that `an_svg_whose_masks_nest_is_refused` refuses is refused here as
/// well (12 per level, three levels: about 22,000 conversions, over `MAX_NODES`; the reported
/// 30 × 4 built 24 million and aborted at 3 GB).
#[gpui::test]
fn an_svg_whose_masks_nest_in_no_namespace_is_refused(cx: &mut TestAppContext) {
    let body = prefixed_svg(&nested_masks(12, 3, &|level| format!(r#"id="m{level}""#)));
    assert_eq!(state_of(&body, cx), "failed");
}

/// `MAX_TEXT_CHARS` is checked for a `text` element in no namespace too.
#[gpui::test]
fn an_svg_whose_long_text_is_in_no_namespace_is_refused(cx: &mut TestAppContext) {
    let body = prefixed_svg(&format!(
        r#"<text y="10" font-size="1">{}</text>"#,
        "W".repeat(4_097)
    ));
    assert_eq!(state_of(&body, cx), "failed");
}

// ---------------------------------------------------------------------------------------
// A decoy `id` in another namespace hides the id `usvg` links by.

/// roxmltree's `attribute("id")` matches by local name and returns the first: `o:id` (any
/// namespace) before `id`. `usvg` drops attributes of other namespaces before it collects ids
/// (`parse_svg_element`), and resolves `url(#…)` links (mask, clip path, filter, gradient)
/// through what is left: here `id="m…"`. The checks index every `id` attribute
/// (`svg::id_values`), so the decoys hide nothing and the shape is refused; before the fix
/// they indexed only the first and saw only the decoys. (`xml:id` is not a bypass: both read
/// it.)
#[gpui::test]
fn an_svg_whose_masks_hide_behind_decoy_ids_is_refused(cx: &mut TestAppContext) {
    let masks = nested_masks(12, 3, &|level| format!(r#"o:id="d{level}" id="m{level}""#));
    let body = format!(r#"<svg {SVG} xmlns:o="urn:o" width="20" height="20">{masks}</svg>"#);
    assert_eq!(state_of(body.as_bytes(), cx), "failed");
}

// ---------------------------------------------------------------------------------------
// 2.2: a second `VP8X` chunk must not replace the canvas the frames were checked against.

/// A RIFF chunk: its four-character code, length and data, padded to an even length.
fn chunk(fourcc: [u8; 4], data: &[u8]) -> Vec<u8> {
    let mut bytes = fourcc.to_vec();
    bytes.extend(u32::try_from(data.len()).unwrap().to_le_bytes());
    bytes.extend(data);
    if data.len() % 2 == 1 {
        bytes.push(0);
    }
    bytes
}

fn le24(value: u32) -> [u8; 3] {
    let [a, b, c, _] = value.to_le_bytes();
    [a, b, c]
}

/// A `VP8X` header: the animation flag and a `width` × `height` canvas.
fn vp8x(width: u32, height: u32) -> Vec<u8> {
    let mut data = vec![0x02, 0, 0, 0];
    data.extend(le24(width - 1));
    data.extend(le24(height - 1));
    chunk(*b"VP8X", &data)
}

/// `image-webp` 0.2.5 takes the canvas from the first chunk only (it must be `VP8X`) and
/// files later chunks with `entry().or_insert`, ignoring a second `VP8X`. `image_size::webp`
/// reads it the same way: a 4000 × 4000 canvas (64 MB decoded, over `MAX_DECODED_BYTES`) with
/// a frame filling it, then a trailing 1 × 1 `VP8X`, keeps its 4000 × 4000 size and is
/// refused. Before the fix the trailing `VP8X` overwrote the canvas, and the image was sized
/// 1 × 1 and handed to GPUI's decoder (the reported 16000 × 16000 asks for 1 GB per frame).
#[gpui::test]
fn a_webp_whose_second_vp8x_shrinks_the_canvas_is_refused(cx: &mut TestAppContext) {
    let side = 4_000;
    let mut frame = Vec::new();
    frame.extend(le24(0));
    frame.extend(le24(0));
    frame.extend(le24(side - 1));
    frame.extend(le24(side - 1));
    frame.extend(le24(100));
    frame.push(0);
    frame.extend(chunk(*b"VP8L", &[0x2f, 0, 0, 0, 0]));
    let mut chunks = vp8x(side, side);
    chunks.extend(chunk(*b"ANIM", &[0, 0, 0, 0, 0, 0]));
    chunks.extend(chunk(*b"ANMF", &frame));
    chunks.extend(vp8x(1, 1));
    let mut webp = b"RIFF".to_vec();
    webp.extend(u32::try_from(chunks.len() + 4).unwrap().to_le_bytes());
    webp.extend(b"WEBP");
    webp.extend(chunks);
    assert_eq!(state_of(&webp, cx), "failed");
}

// ---------------------------------------------------------------------------------------
// 1.1: the prompt sheet.

fn waiting_prompts(cx: &mut VisualTestContext) -> usize {
    app_state(cx, |state, cx| state.session.read(cx).prompts().len())
}

/// A sheet made after its questions were withdrawn (git exited between `show_prompts`'
/// check and the sheet reading the queue: the queue is shared with the listener threads)
/// is shown closed and empty, waiting for Escape. A new question arriving meanwhile is asked
/// by that sheet: it re-arms when a question waits (`PromptSheet::is_shown`). Before the fix
/// `show_prompts` saw a `PromptSheet` open and returned without checking `is_asking`, the
/// closed sheet ignored the queue, and git waited with nothing on screen.
#[gpui::test]
fn a_question_asked_while_an_empty_prompt_sheet_shows_is_shown(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::new(cx);
    let session = app_state(cx, |state, _| state.session.clone());
    cx.update(|window, cx| {
        Shell::open_dialog(window, cx, |window, cx| {
            PromptSheet::new(session, None, window, cx)
        });
    });
    cx.run_until_parked();
    assert!(
        dialog::<PromptSheet>(&app.shell, cx).is_some(),
        "the empty sheet shows"
    );

    let access = app_state(cx, |state, cx| state.session.read(cx).git_access());
    let reply = cx.executor().spawn(access.ask(Prompt::Passphrase {
        key: "/home/user/.ssh/id_ed25519".to_owned(),
    }));
    cx.run_until_parked();
    let asking = dialog::<PromptSheet>(&app.shell, cx)
        .is_some_and(|sheet| sheet.read_with(cx, |sheet, cx| sheet.prompt(cx).is_some()));
    assert!(
        asking,
        "{} question(s) wait and no sheet asks them",
        waiting_prompts(cx)
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(cx.foreground_executor().block_test(reply), Reply::Cancel);
}

/// The sheet's deferred close checks that it is still closed and still the open dialog: a
/// dialog opened after the last answer and before the deferred close runs (here in the same
/// update) stays open, keeping the module's promise that the sheet "never closes a dialog
/// other than itself". Before the fix that dialog was closed in the sheet's place.
#[gpui::test]
fn a_closing_prompt_sheet_leaves_a_dialog_opened_after_it(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::new(cx);
    let access = app_state(cx, |state, cx| state.session.read(cx).git_access());
    let reply = cx.executor().spawn(access.ask(Prompt::Passphrase {
        key: "/home/user/.ssh/id_ed25519".to_owned(),
    }));
    cx.run_until_parked();
    let sheet = dialog::<PromptSheet>(&app.shell, cx).expect("the prompt sheet asks");

    cx.update(|window, cx| {
        sheet.update(cx, |sheet, cx| sheet.cancel(window, cx));
        Shell::open_dialog(window, cx, ShortcutSheet::new);
    });
    cx.run_until_parked();
    assert_eq!(cx.foreground_executor().block_test(reply), Reply::Cancel);
    assert!(
        dialog::<ShortcutSheet>(&app.shell, cx).is_some(),
        "the dialog opened after the last answer stays open"
    );
}

// ---------------------------------------------------------------------------------------
// 1.3: "Automatically stage new changes" must not re-stage a hunk the user unstaged.

/// Ten lines, with line 1 and line 10 replaced when `first` and `last` are set: two hunks.
fn ten_lines(first: bool, last: bool) -> String {
    (1..=10)
        .map(|line| match line {
            1 if first => "ONE\n".to_owned(),
            10 if last => "TEN\n".to_owned(),
            n => format!("{n}\n"),
        })
        .collect()
}

/// A file with two staged hunks; the user unstages the first (the index then holds only the
/// second, as the diff pane's hunk unstage leaves it). The path keeps a staged change and
/// gains an unstaged one, but its staged blob (`StatusEntry::index_oid`) changed, so
/// `KnownPaths::started_changing_since` does not take it for new work and the hunk stays
/// unstaged. Before the fix "still staged at all" counted as new work and the whole file was
/// staged again.
#[gpui::test]
fn unstaging_one_hunk_of_a_fully_staged_file_stays_unstaged(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit first", cx);
    let repo = app.repo();
    repo.write("a.txt", ten_lines(false, false));
    repo.git(&["commit", "-qam", "ten lines"]);
    refresh(cx);
    let settings = app_state(cx, |state, _| state.settings.clone());
    cx.update(|_, cx| {
        settings.update(cx, |settings, cx| {
            settings.update(|settings| settings.behaviour.stage_new_changes = true, cx);
        });
    });
    cx.run_until_parked();
    repo.write("a.txt", ten_lines(true, true));
    repo.git(&["add", "a.txt"]);
    refresh(cx);
    assert_eq!(
        repo.git(&["status", "--porcelain", "--", "a.txt"]),
        "M  a.txt\n"
    );

    // Unstage the first hunk: the index keeps only the second.
    let blob = repo.git_with_stdin(
        &["hash-object", "-w", "--stdin"],
        ten_lines(false, true).as_bytes(),
    );
    let cacheinfo = format!("100644,{},a.txt", blob.trim());
    repo.git(&["update-index", "--cacheinfo", &cacheinfo]);
    refresh(cx);
    assert_eq!(
        repo.git(&["status", "--porcelain", "--", "a.txt"]),
        "MM a.txt\n",
        "the unstaged hunk stays unstaged"
    );
    assert_eq!(repo.git(&["show", ":a.txt"]), ten_lines(false, true));
}

// ---------------------------------------------------------------------------------------
// 1.4: the Actions badge follows the repository's HEAD, not only `Workspace` and `Session`.

/// After a branch switch the badge watches the new branch's runs: `RunsBadge` observes the
/// active repository model, so a HEAD change re-reads the branch and, within a refresh
/// interval of the switch, it asks for the new branch's runs. Before the fix it re-read the
/// branch only when `Workspace` or `Session` notified, which a HEAD change does neither of, and
/// went on flagging `main`'s failure.
#[gpui::test]
fn the_runs_badge_follows_a_branch_switch(cx: &mut TestAppContext) {
    let failed = [run(30, 5, "completed", Some("failure"))];
    // One read of `main`'s runs two minutes after the sign-in; after the switch, one read of
    // `topic`'s two minutes after it (the badge stops following `main`).
    let exchanges = vec![
        viewer(),
        runs_on_main(&failed),
        get(
            &format!("{API}/actions/runs?branch=topic&per_page=50&page=1"),
            json!({ "total_count": 0, "workflow_runs": [] }),
        ),
    ];
    let (app, transport, cx) = open_app(Some(crate::issues::widgets()), &exchanges, None, cx);
    sign_in(cx);
    cx.run_until_parked();
    seconds(121, cx);
    let alert = cx.update(|_, cx| Screen::Actions.sidebar_badge(cx));
    assert_eq!(
        alert.map(|badge| (badge.count, badge.alert)),
        Some((1, true)),
        "main's failed run is flagged"
    );

    app.repo().git(&["checkout", "-q", "-b", "topic"]);
    refresh(cx);
    seconds(121, cx);
    let topic = transport
        .requests()
        .iter()
        .filter(|request| {
            request
                .url()
                .query()
                .is_some_and(|q| q.contains("branch=topic"))
        })
        .count();
    let alert = cx.update(|_, cx| Screen::Actions.sidebar_badge(cx));
    assert!(
        topic > 0,
        "no request for topic's runs within 121 s of the switch; the badge still says {:?}",
        alert.map(|badge| (badge.count, badge.alert))
    );
}

// ---------------------------------------------------------------------------------------
// 3.1: a pull request's `html_url` must be a web page before it reaches the desktop.

/// GitHub (or an Enterprise Server) names a pull request's page; "Open on GitHub" hands it to
/// the desktop through `github_status::open_web`, which refuses anything but `http(s)`, so a
/// `file:` (or any registered scheme) URL is never launched. Before the fix it was passed to
/// `open_url` as is.
#[gpui::test]
fn open_on_github_refuses_a_pull_request_url_that_is_not_a_web_page(cx: &mut TestAppContext) {
    let (repo, _bare) = crate::pull_requests::fixture(true);
    let mut hostile = pull(12, false);
    hostile["html_url"] = json!("file:///etc/passwd");
    let mut exchanges = vec![viewer(), get(PULLS, json!([hostile])), no_rules("feature")];
    exchanges.extend(checks(vec![check_run("build", "success", 41)]));
    let (_app, _transport, cx) = open_app(Some(repo), &exchanges, None, cx);
    sign_in(cx);
    cx.run_until_parked();
    let followed = app_state(cx, |state, cx| {
        state
            .sync
            .read(cx)
            .branch()
            .pull
            .as_ref()
            .map(|pull| pull.number)
    });
    assert_eq!(followed, Some(12), "the branch's pull request is followed");

    // A palette command (the palette coverage test checks it is listed).
    let action = cx
        .update(|_, cx| cx.build_action("pull_requests::OpenOnGitHub", None))
        .unwrap();
    cx.update(|window, cx| window.dispatch_action(action, cx));
    cx.run_until_parked();
    assert_eq!(
        cx.opened_url(),
        None,
        "a file: URL was handed to the desktop"
    );
}

// ---------------------------------------------------------------------------------------
// 4.1: the run detail draws a partial value, not only a complete one.

/// Opens run 30 (finished, failed) with Ctrl+5, serving `failed_run`'s exchanges that
/// `keep` keeps, and returns its detail view.
fn open_run_30(
    keep: impl Fn(&str) -> bool,
    cx: &mut TestAppContext,
) -> (
    Entity<lycoris_app::actions_screen::RunDetailView>,
    Arc<ReplayTransport>,
    &mut VisualTestContext,
) {
    let runs = [run(30, 5, "completed", Some("failure"))];
    // The screen reads the repository (what the account may do there), and its list and the
    // sidebar badge share one read of `main`'s runs.
    let mut exchanges = vec![viewer(), repository(), runs_on_main(&runs), workflows()];
    exchanges.extend(failed_run().into_iter().filter(|exchange| keep(exchange)));
    exchanges.extend(failed_job_log());
    let (app, transport, cx) = open_app(Some(crate::issues::widgets()), &exchanges, None, cx);
    sign_in(cx);
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-5");
    redraw(cx);
    let detail = app
        .shell
        .read_with(cx, |shell, _| {
            shell.screen_view(Screen::Actions).and_then(|view| {
                view.downcast::<lycoris_app::actions_screen::ActionsScreen>()
                    .ok()
            })
        })
        .and_then(|screen| screen.read_with(cx, |screen, _| screen.detail().cloned()))
        .expect("run 30 is shown");
    (detail, transport, cx)
}

/// A finished run is fetched in two rounds: the run with its jobs (sent as a partial value),
/// then its artifacts and annotations. `RunDetailView::detail` and `render` both read the
/// latest value, so the run header and jobs draw as soon as the first round answers. Before
/// the fix `render` read `value()`, which stays `None` until the second round answers, so they
/// waited behind the loading state for the whole fetch. Here the second round never answers
/// (no exchange), so the partial value is all there is.
#[gpui::test]
fn a_finished_runs_jobs_show_before_its_artifacts_and_annotations(cx: &mut TestAppContext) {
    let (detail, transport, cx) = open_run_30(
        |exchange| {
            !exchange.contains("/artifacts")
                && !exchange.contains("/check-runs")
                && !exchange.contains("/annotations")
        },
        cx,
    );
    let jobs = detail.read_with(cx, |detail, cx| {
        detail.detail(cx).map(|detail| detail.jobs.len())
    });
    assert_eq!(
        jobs,
        Some(2),
        "the partial value holds the run and its jobs"
    );
    assert!(
        drawn("actions-detail-meta", cx),
        "the run header is drawn from the partial value"
    );
    assert!(drawn("actions-job-0", cx), "and its jobs");
    // The second round went out and found no answer; nothing else did.
    assert_eq!(
        transport.unmatched(),
        [format!("GET {API}/actions/runs/30/artifacts?per_page=100")]
    );
    transport.allow_unmatched(
        "the run's second round (its artifacts) is deliberately left unanswered; the test \
         asserts that it is the only unmatched request",
    );
}

/// The control for 4.1: with every round answered, the same header and jobs are drawn.
#[gpui::test]
fn control_a_complete_run_draws_its_header_and_jobs(cx: &mut TestAppContext) {
    let (_detail, _transport, cx) = open_run_30(|_| true, cx);
    assert!(drawn("actions-detail-meta", cx));
    assert!(drawn("actions-job-0", cx));
}
