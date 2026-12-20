//! Perceived-speed measurements: what a reader of a GitHub conversation, a job log or a list
//! waits for, measured headlessly.
//!
//! Every test is `#[ignore]`d: they time real work and print a table, and they assert only
//! that the work happened. Run them one at a time (timings are wall-clock medians, noisy on a
//! busy machine):
//!
//! ```sh
//! LYCORIS_PERF_CORPUS=<prs.jsonl> cargo nextest run -p lycoris-app --build-jobs 3 \
//!     --run-ignored only -E 'test(/perceived_speed::/)' --test-threads 1 --no-capture
//! ```
//!
//! `LYCORIS_PERF_CORPUS` names a JSON-lines dump of a repository's pull requests (one object
//! per line with `body`, `bodyHTML`, `title` and `comments.nodes[].body/bodyHTML`, as the
//! Markdown oracle's corpus); without it the Markdown rows use a synthetic body mix.
//!
//! - `markdown_render_cost`: `markdown::render_with_html` per body (parse, highlight, math,
//!   image sources), and the sum over the heaviest pull request: how long the timeline would
//!   show no body text if it waited for every body.
//! - `timeline_frames`: a real text system (bundled fonts, no GPU) drawing the conversation
//!   [`Timeline`] at 1440×900: time from `set_content` to drawn bodies, one frame's cost
//!   (every notify in the window costs at least this, as no view is cached), and the cost of
//!   a poll that changed nothing (`set_content` with the same items, which the pull request
//!   detail calls twice per poll).
//! - `conversation_decode`: decoding a cached 1,000-item conversation (the cache read before
//!   the first paint of a warm open) and cloning it.
//! - `log_view_of_50_mb_timing`: parsing a 50 MB job log, its memory, and the view's work.
//! - `title_parse_timing`: the title parse each list row runs in `render`.
//! - `startup_pieces`: inflating the bundled fonts and opening the databases.
//! - `merge_status_timing`: `MergeStatus::of` (the merge box's and the strip's lines and
//!   offer), which the pull request detail computes with every value it is fed, so in the
//!   frame the detail first draws.

#![expect(
    clippy::cast_precision_loss,
    clippy::cast_possible_wrap,
    reason = "measurement arithmetic on counts far below 2^52"
)]

use std::fmt::Write as _;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{TimeZone as _, Utc};
use gpui::{
    AnyWindowHandle, AppContext as _, Context, Entity, HeadlessAppContext, IntoElement,
    ParentElement as _, Render, Styled as _, TestAppContext, Window, div, px, size,
};
use lycoris_app::conversation::{Timeline, TimelineItems};
use lycoris_app::markdown::{self, LinkContext};
use lycoris_git::RemoteRepo;
use lycoris_github::{Actor, Comment, Conversation, FromBody as _, TimelineItem};
use lycoris_store::Paths;
use lycoris_theme::Assets;
use lycoris_ui::{LogBody, LogContent, LogView};
use serde_json::{Value, json};

use futures::FutureExt as _;
use futures::channel::oneshot;
use futures::future::BoxFuture;
use gpui::VisualTestContext;
use lycoris_app::Shell;
use lycoris_app::pull_requests::OpenPullRequest;
use lycoris_github::{RepoRef, Request, Response, Transport, TransportError};
use lycoris_state::{
    GitHubScope, IssueDetailScope, PullDetailScope, RunDetailScope, ScopeEvent, ScopeSync,
};
use parking_lot::Mutex;

use crate::pull_request_list::widgets;
use crate::repositories::{identity, sign_in};
use crate::request_budget::{self, SteadyGitHub, dispatch};
use crate::support::{Dirs, app_state, test_services};

/// The variable naming the corpus dump.
const CORPUS_VAR: &str = "LYCORIS_PERF_CORPUS";

/// One body as GitHub sends it: Markdown and its HTML rendering.
#[derive(Clone)]
struct Body {
    markdown: String,
    html: String,
}

/// One pull request of the corpus: its title and every body (description first).
struct Pull {
    title: String,
    bodies: Vec<Body>,
}

/// The corpus named by [`CORPUS_VAR`], or a synthetic set of pull requests.
#[expect(
    clippy::disallowed_methods,
    reason = "the corpus location is the caller's choice"
)]
fn corpus() -> Vec<Pull> {
    let Some(path) = std::env::var_os(CORPUS_VAR) else {
        return synthetic_corpus();
    };
    let text = std::fs::read_to_string(path).unwrap();
    text.lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .map(|pull| {
            let body = |value: &Value| Body {
                markdown: value["body"].as_str().unwrap_or_default().to_owned(),
                html: value["bodyHTML"].as_str().unwrap_or_default().to_owned(),
            };
            let mut bodies = vec![body(&pull)];
            if let Some(comments) = pull["comments"]["nodes"].as_array() {
                bodies.extend(comments.iter().map(body));
            }
            if let Some(reviews) = pull["reviews"]["nodes"].as_array() {
                for review in reviews {
                    bodies.push(body(review));
                    if let Some(comments) = review["comments"]["nodes"].as_array() {
                        bodies.extend(comments.iter().map(body));
                    }
                }
            }
            Pull {
                title: pull["title"].as_str().unwrap_or_default().to_owned(),
                bodies,
            }
        })
        .collect()
}

/// Pull requests whose bodies mix what real ones hold: paragraphs, lists, a fenced code
/// block, a table, images and a details block, from 0.3 to 20 KB.
fn synthetic_corpus() -> Vec<Pull> {
    let paragraph = "Fetches now wait for `retry-after` when the remote answers 429, and the \
        backoff doubles up to five minutes. See #12 and @octocat's note in https://example.com/x.\n\n";
    let list = "- [x] Honour `retry-after`\n- [ ] Show the wait in the status bar\n- Keep **one** timer\n\n";
    let code = "```rust\nfn backoff(first: Duration, failures: u32) -> Duration {\n    \
        first.saturating_mul(1 << failures.min(16))\n}\n```\n\n";
    let table = "| Case | Before | After |\n|---|---|---|\n| 429 | retry at once | wait |\n\
        | 503 | retry at once | back off |\n\n";
    let image = "![screenshot](https://github.com/user-attachments/assets/0000-1111)\n\n";
    let details =
        "<details><summary>Logs</summary>\n\n```\nerror: timed out\n```\n\n</details>\n\n";
    (0..300)
        .map(|index| {
            let bodies = (0..(5 + index % 30))
                .map(|comment| {
                    let repeat = 1 + (index * 7 + comment * 3) % 24;
                    let mut markdown = String::new();
                    for part in 0..repeat {
                        markdown.push_str(match part % 6 {
                            0 => paragraph,
                            1 => list,
                            2 => code,
                            3 => table,
                            4 => image,
                            _ => details,
                        });
                    }
                    Body {
                        markdown,
                        html: String::new(),
                    }
                })
                .collect();
            Pull {
                title: format!("Back off `fetch` when rate limited (#{index})"),
                bodies,
            }
        })
        .collect()
}

fn context() -> LinkContext {
    LinkContext::new("github.com", "acme", "paperkit")
}

fn repo() -> RemoteRepo {
    RemoteRepo {
        host: "github.com".to_owned(),
        owner: "acme".to_owned(),
        name: "paperkit".to_owned(),
    }
}

/// The value at quantile `q` of `samples` (sorted here).
fn quantile(samples: &mut [Duration], q: f64) -> Duration {
    samples.sort_unstable();
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss,
        reason = "an index into a short sample list"
    )]
    let index = ((samples.len() as f64 - 1.) * q).round() as usize;
    samples.get(index).copied().unwrap_or_default()
}

fn ms(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.
}

/// The resident set size, in MB (`/proc/self/status`).
fn rss_mb() -> f64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    status
        .lines()
        .find_map(|line| line.strip_prefix("VmRSS:"))
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|kb| kb.parse::<f64>().ok())
        .map_or(0., |kb| kb / 1024.)
}

// ---------------------------------------------------------------------------------------
// Markdown

#[gpui::test]
#[ignore = "perceived-speed measurement; prints a table"]
async fn markdown_render_cost(cx: &mut TestAppContext) {
    let pulls = corpus();
    let context = context();
    // Every 8th body: a few thousand bodies across the size range.
    let sample: Vec<&Body> = pulls
        .iter()
        .flat_map(|pull| &pull.bodies)
        .step_by(8)
        .filter(|body| !body.markdown.trim().is_empty())
        .collect();
    let mut times = Vec::with_capacity(sample.len());
    let mut by_size: [(Duration, usize); 4] = [(Duration::ZERO, 0); 4];
    let mut total_bytes = 0usize;
    for body in &sample {
        let started = Instant::now();
        let task = cx.update(|cx| {
            markdown::render_with_html(
                body.markdown.clone(),
                body.html.clone(),
                context.clone(),
                cx,
            )
        });
        let rendered = task.await;
        let took = started.elapsed();
        assert!(!rendered.is_empty() || body.markdown.trim().is_empty());
        times.push(took);
        total_bytes += body.markdown.len();
        let bucket = match body.markdown.len() {
            0..2_000 => 0,
            2_000..8_000 => 1,
            8_000..20_000 => 2,
            _ => 3,
        };
        by_size[bucket].0 += took;
        by_size[bucket].1 += 1;
    }
    let total: Duration = times.iter().sum();

    // The heaviest pull request, every body in turn: the timeline draws no body until the
    // last one is parsed.
    let heaviest = pulls
        .iter()
        .max_by_key(|pull| pull.bodies.iter().map(|b| b.markdown.len()).sum::<usize>())
        .unwrap();
    let started = Instant::now();
    for body in &heaviest.bodies {
        let task = cx.update(|cx| {
            markdown::render_with_html(
                body.markdown.clone(),
                body.html.clone(),
                context.clone(),
                cx,
            )
        });
        task.await;
    }
    let heaviest_all = started.elapsed();
    let heaviest_bytes: usize = heaviest.bodies.iter().map(|b| b.markdown.len()).sum();

    let mut report = String::new();
    writeln!(
        report,
        "markdown::render_with_html over {} bodies ({:.1} MB): total {:.0} ms, {:.1} µs/KB",
        times.len(),
        total_bytes as f64 / 1e6,
        ms(total),
        total.as_secs_f64() * 1e6 / (total_bytes as f64 / 1024.)
    )
    .unwrap();
    writeln!(
        report,
        "  per body: p50 {:.2} ms, p90 {:.2} ms, p99 {:.2} ms, max {:.2} ms",
        ms(quantile(&mut times, 0.5)),
        ms(quantile(&mut times, 0.9)),
        ms(quantile(&mut times, 0.99)),
        ms(quantile(&mut times, 1.0)),
    )
    .unwrap();
    for (label, (time, count)) in ["<2 KB", "2–8 KB", "8–20 KB", ">20 KB"].iter().zip(by_size) {
        if count > 0 {
            writeln!(
                report,
                "  {label:>8}: {count:>5} bodies, mean {:.2} ms",
                ms(time) / count as f64
            )
            .unwrap();
        }
    }
    writeln!(
        report,
        "heaviest pull request: {} bodies, {:.0} KB: all parsed after {:.0} ms (no body text before)",
        heaviest.bodies.len(),
        heaviest_bytes as f64 / 1024.,
        ms(heaviest_all)
    )
    .unwrap();
    println!("{report}");
}

// ---------------------------------------------------------------------------------------
// Timeline frames

/// A window showing one timeline, as the pull request detail's conversation tab does.
struct Host {
    timeline: Entity<Timeline>,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        div().size_full().child(self.timeline.clone())
    }
}

/// The description and `count` comments, cycling through the corpus's bodies (each comment
/// a distinct node, so each is parsed).
fn conversation_items(pulls: &[Pull], count: usize) -> (Comment, Vec<TimelineItem>) {
    let bodies: Vec<&Body> = pulls
        .iter()
        .flat_map(|pull| &pull.bodies)
        .filter(|body| !body.markdown.trim().is_empty())
        .collect();
    let comment = |index: usize, body: &Body| Comment {
        id: format!("IC_{index:08}"),
        database_id: Some(index as u64 + 1),
        author: Some(Actor {
            login: format!("user{}", index % 17),
            avatar_url: String::new(),
            is_bot: false,
        }),
        body: body.markdown.clone(),
        body_html: body.html.clone(),
        created_at: Utc
            .timestamp_opt(1_780_000_000 + index as i64 * 60, 0)
            .unwrap(),
        edited: false,
        url: format!("https://github.com/acme/paperkit/pull/1#issuecomment-{index}"),
        minimized: None,
        viewer_can_update: false,
        viewer_can_react: true,
        viewer_did_author: false,
        reactions: Vec::new(),
    };
    let description = comment(9_999_999, bodies[0]);
    let items = (0..count)
        .map(|index| TimelineItem::Comment(comment(index, bodies[(index + 1) % bodies.len()])))
        .collect();
    (description, items)
}

/// The items of the heaviest corpus pull request as comments.
fn heaviest_items(pulls: &[Pull]) -> (Comment, Vec<TimelineItem>) {
    let heaviest = pulls
        .iter()
        .max_by_key(|pull| pull.bodies.iter().map(|b| b.markdown.len()).sum::<usize>())
        .unwrap();
    let one = Pull {
        title: heaviest.title.clone(),
        bodies: heaviest.bodies.clone(),
    };
    conversation_items(std::slice::from_ref(&one), heaviest.bodies.len() - 1)
}

/// A headless app with the bundled fonts shaping real text (no GPU: nothing is rasterized
/// to a screenshot) and the app initialized over a scratch directory.
fn headless() -> (HeadlessAppContext, tempfile::TempDir) {
    let text_system = Arc::new(gpui_wgpu::CosmicTextSystem::new_without_system_fonts(
        lycoris_assets::UI_FONT_FAMILY,
    ));
    let mut cx = HeadlessAppContext::with_asset_source(text_system, Arc::new(Assets));
    let root = tempfile::tempdir().unwrap();
    let paths = Paths::under(root.path());
    cx.update(|cx| {
        cx.set_reduce_motion(true);
        let services = test_services(Some(paths), None, cx);
        lycoris_app::init(services, cx);
    });
    (cx, root)
}

/// The time to draw one frame of `window` after a refresh (the test platform draws a dirty
/// window when the update's effects are flushed).
fn frame(cx: &mut HeadlessAppContext, window: AnyWindowHandle) -> Duration {
    let started = Instant::now();
    cx.update_window(window, |_, window, _| window.refresh())
        .unwrap();
    started.elapsed()
}

fn median_frame(cx: &mut HeadlessAppContext, window: AnyWindowHandle, runs: usize) -> Duration {
    let mut samples: Vec<Duration> = (0..runs).map(|_| frame(cx, window)).collect();
    quantile(&mut samples, 0.5)
}

struct TimelineRun {
    label: String,
    to_content: Duration,
    frame_top: Duration,
    frame_end: Duration,
    poll_inner: Duration,
    poll_with_frame: Duration,
    clone: Duration,
}

fn run_timeline(label: &str, description: &Comment, items: &[TimelineItem]) -> TimelineRun {
    let (mut cx, _root) = headless();
    let window = cx
        .open_window(size(px(1440.), px(900.)), |window, cx| {
            let timeline = cx.new(|cx| Timeline::new(repo(), window, cx));
            cx.new(|_| Host { timeline })
        })
        .unwrap();
    let window: AnyWindowHandle = window.into();
    cx.simulate_window_scale_factor_change(window, 1.0);
    cx.run_until_parked();
    let timeline = cx
        .update_window(window, |root, _, cx| {
            root.downcast::<Host>().unwrap().read(cx).timeline.clone()
        })
        .unwrap();

    // Time to content: hand over the items (as the detail does once the cache is read), let
    // every parse finish and the rows draw.
    let started = Instant::now();
    cx.update_window(window, |_, _, cx| {
        timeline.update(cx, |timeline, cx| {
            timeline.set_content(
                description.clone(),
                TimelineItems::owned(items.to_vec()),
                cx,
            );
        });
    })
    .unwrap();
    cx.run_until_parked();
    let to_content = started.elapsed();

    for _ in 0..3 {
        frame(&mut cx, window);
    }
    let frame_top = median_frame(&mut cx, window, 15);

    // A poll that changed nothing: the same items again, timed inside the update (UI-thread
    // work) and with the frame it causes.
    let mut inner = Vec::new();
    let mut outer = Vec::new();
    let mut clones = Vec::new();
    for _ in 0..10 {
        let started = Instant::now();
        let work = cx
            .update_window(window, |_, _, cx| {
                let cloning = Instant::now();
                let copy = TimelineItems::owned(items.to_vec());
                let cloned = cloning.elapsed();
                let started = Instant::now();
                timeline.update(cx, |timeline, cx| {
                    timeline.set_content(description.clone(), copy, cx);
                });
                (started.elapsed(), cloned)
            })
            .unwrap();
        cx.run_until_parked();
        outer.push(started.elapsed());
        inner.push(work.0);
        clones.push(work.1);
    }

    cx.update_window(window, |_, _, cx| {
        timeline.update(cx, Timeline::scroll_to_end);
    })
    .unwrap();
    cx.run_until_parked();
    for _ in 0..3 {
        frame(&mut cx, window);
    }
    let frame_end = median_frame(&mut cx, window, 15);

    TimelineRun {
        label: label.to_owned(),
        to_content,
        frame_top,
        frame_end,
        poll_inner: quantile(&mut inner, 0.5),
        poll_with_frame: quantile(&mut outer, 0.5),
        clone: quantile(&mut clones, 0.5),
    }
}

#[test]
#[ignore = "perceived-speed measurement; prints a table"]
fn timeline_frames() {
    let pulls = corpus();
    let mut runs = Vec::new();
    let (description, items) = heaviest_items(&pulls);
    runs.push(run_timeline(
        &format!("heaviest corpus PR ({} items)", items.len()),
        &description,
        &items,
    ));
    for count in [100, 1_000] {
        let (description, items) = conversation_items(&pulls, count);
        runs.push(run_timeline(
            &format!("{count} comments"),
            &description,
            &items,
        ));
    }
    let mut report = String::from(
        "Timeline at 1440x900, real text shaping (debug build unless --cargo-profile profiling)\n\
         | content | set_content → drawn | frame, top | frame, end | 304 poll: set_content | + its frame | items clone |\n",
    );
    for run in &runs {
        writeln!(
            report,
            "| {} | {:.0} ms | {:.1} ms | {:.1} ms | {:.2} ms | {:.1} ms | {:.2} ms |",
            run.label,
            ms(run.to_content),
            ms(run.frame_top),
            ms(run.frame_end),
            ms(run.poll_inner),
            ms(run.poll_with_frame),
            ms(run.clone),
        )
        .unwrap();
    }
    println!("{report}");
    assert!(runs.iter().all(|run| run.frame_top > Duration::ZERO));
}

// ---------------------------------------------------------------------------------------
// Conversation decode

/// A cached conversation body (`ConversationBody`: the `PullDetail` answer, the timeline
/// pages and the review-comment pages) with `count` timeline items, made from the long
/// fixture's nodes with fresh ids.
fn conversation_body(count: usize) -> Vec<u8> {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../lycoris-github/tests/fixtures/pull_conversation_long.json"
    ))
    .unwrap();
    let exchanges = fixture["exchanges"].as_array().unwrap();
    let answer = |operation: &str| -> Vec<Value> {
        exchanges
            .iter()
            .filter(|exchange| exchange["request"]["body"]["operationName"] == operation)
            .map(|exchange| exchange["response"]["body"]["data"].clone())
            .collect()
    };
    let pull = answer("PullDetail").remove(0);
    let pages = answer("PullTimeline");
    let nodes: Vec<Value> = pages
        .iter()
        .flat_map(|page| {
            page["repository"]["pullRequest"]["timelineItems"]["nodes"]
                .as_array()
                .unwrap()
                .clone()
        })
        .collect();
    let template = pages[0].clone();
    let mut timeline = Vec::new();
    for page in 0..count.div_ceil(100) {
        let mut answer = template.clone();
        let page_nodes: Vec<Value> = (page * 100..((page + 1) * 100).min(count))
            .map(|index| {
                let mut node = nodes[index % nodes.len()].clone();
                if node.get("id").is_some() {
                    node["id"] = json!(format!("N_{index:08}"));
                }
                node
            })
            .collect();
        let items = &mut answer["repository"]["pullRequest"]["timelineItems"];
        items["nodes"] = Value::Array(page_nodes);
        items["totalCount"] = json!(count);
        items["pageInfo"] = json!({ "endCursor": null, "hasNextPage": false });
        timeline.push(answer);
    }
    serde_json::to_vec(&json!({ "pull": pull, "timeline": timeline, "review_comments": [] }))
        .unwrap()
}

#[test]
#[ignore = "perceived-speed measurement; prints a table"]
fn conversation_decode() {
    let mut report = String::from(
        "| items | cached body | Conversation::from_body | clone | timeline clone |\n",
    );
    for count in [100, 300, 1_000] {
        let body = conversation_body(count);
        let mut decode = Vec::new();
        let mut clone = Vec::new();
        let mut timeline_clone = Vec::new();
        let mut items = 0;
        for _ in 0..7 {
            let started = Instant::now();
            let conversation = Conversation::from_body(&body).unwrap();
            decode.push(started.elapsed());
            let started = Instant::now();
            let copy = conversation.clone();
            clone.push(started.elapsed());
            let started = Instant::now();
            let timeline = std::hint::black_box(conversation.timeline.clone());
            timeline_clone.push(started.elapsed());
            items = conversation
                .timeline
                .len()
                .max(copy.timeline.len())
                .max(timeline.len());
        }
        assert!(items > 0);
        writeln!(
            report,
            "| {items} | {:.0} KB | {:.1} ms | {:.2} ms | {:.2} ms |",
            body.len() as f64 / 1024.,
            ms(quantile(&mut decode, 0.5)),
            ms(quantile(&mut clone, 0.5)),
            ms(quantile(&mut timeline_clone, 0.5)),
        )
        .unwrap();
    }
    println!("{report}");
}

// ---------------------------------------------------------------------------------------
// Job log

/// About `bytes` of a GitHub Actions job log: timestamps, groups every 40 lines, SGR colours,
/// and an error every 5,000 lines.
fn job_log(bytes: usize) -> Vec<u8> {
    let mut log = String::with_capacity(bytes + 200);
    let mut line = 0usize;
    while log.len() < bytes {
        let seconds = line / 50;
        let stamp = format!(
            "2026-12-04T10:{:02}:{:02}.{:07}Z ",
            (seconds / 60) % 60,
            seconds % 60,
            line % 10_000_000
        );
        log.push_str(&stamp);
        match line % 40 {
            0 => log.push_str("##[group]Run cargo nextest run --workspace\n"),
            39 => log.push_str("##[endgroup]\n"),
            _ if line % 5_000 == 17 => {
                log.push_str("##[error]process completed with exit code 101\n");
            }
            _ => {
                let _ = writeln!(
                    log,
                    "\u{1b}[32m    Compiling\u{1b}[0m lycoris-crate-{} v0.1.0 (/home/runner/work/lycoris/crates/x{})",
                    line % 97,
                    line
                );
            }
        }
        line += 1;
    }
    log.into_bytes()
}

#[gpui::test]
#[ignore = "perceived-speed measurement; prints a table"]
fn log_view_of_50_mb_timing(cx: &mut TestAppContext) {
    let log = job_log(50 * 1024 * 1024);
    let rss_before = rss_mb();
    let started = Instant::now();
    let document = lycoris_ui::log_view::LogDocument::parse(&log);
    let parse = started.elapsed();
    let lines = document.len();
    let rss_document = rss_mb() - rss_before;
    drop(document);

    cx.update(|cx| crate::support::init_app(None, cx));
    let (view, cx) = cx.add_window_view(LogView::new);
    let body: Arc<[u8]> = Arc::from(log);
    let rss_view_before = rss_mb();
    let started = Instant::now();
    view.update(cx, |view, cx| {
        view.show(
            LogContent {
                key: 1,
                sections: Vec::new(),
                body: LogBody::Whole(body.clone()),
                link_base: None,
            },
            cx,
        );
    });
    cx.run_until_parked();
    let show = started.elapsed();
    let rss_view = rss_mb() - rss_view_before;
    let rows = view.read_with(cx, |view, _| view.row_count());

    let mut finds = Vec::new();
    for query in ["e", "exit code", "x4"] {
        let started = Instant::now();
        view.update(cx, |view, cx| view.set_query(query, cx));
        cx.run_until_parked();
        let matches = view.read_with(cx, |view, _| view.find_status().map_or(0, |(_, n)| n));
        finds.push((query, started.elapsed(), matches));
    }

    let mut report = String::new();
    writeln!(
        report,
        "50 MB job log: {lines} lines; LogDocument::parse {:.0} ms, document RSS +{:.0} MB",
        ms(parse),
        rss_document
    )
    .unwrap();
    writeln!(
        report,
        "LogView::show (prefix parse + full parse + rows), all work: {:.0} ms, {rows} rows, view RSS +{:.0} MB (log bytes {:.0} MB held by the caller too)",
        ms(show),
        rss_view,
        body.len() as f64 / 1e6
    )
    .unwrap();
    for (query, took, matches) in finds {
        writeln!(
            report,
            "find {query:?}: {:.0} ms, {matches} matches",
            ms(took)
        )
        .unwrap();
    }
    println!("{report}");
    assert!(rows > 0);
}

// ---------------------------------------------------------------------------------------
// Titles

#[test]
#[ignore = "perceived-speed measurement; prints a table"]
fn title_parse_timing() {
    let pulls = corpus();
    let titles: Vec<&str> = pulls.iter().map(|pull| pull.title.as_str()).collect();
    let started = Instant::now();
    let mut pieces = 0;
    for _ in 0..5 {
        for title in &titles {
            pieces += lycoris_markdown::parse_title(title).len();
        }
    }
    let took = started.elapsed();
    let per = took / u32::try_from(titles.len() * 5).unwrap();
    println!(
        "parse_title: {} titles × 5: {:.1} µs per title ({pieces} inlines); 40 visible rows ≈ {:.2} ms per frame",
        titles.len(),
        per.as_secs_f64() * 1e6,
        ms(per * 40)
    );
    assert!(pieces > 0);
}

// ---------------------------------------------------------------------------------------
// Start-up pieces

#[test]
#[ignore = "perceived-speed measurement; prints a table"]
fn startup_pieces() {
    // The first call in the process inflates every bundled font (nextest runs each test in its
    // own process).
    let started = Instant::now();
    let bytes: usize = lycoris_assets::fonts().map(<[u8]>::len).sum();
    let inflate = started.elapsed();

    let started = Instant::now();
    let text_system =
        gpui_wgpu::CosmicTextSystem::new_without_system_fonts(lycoris_assets::UI_FONT_FAMILY);
    let text_system_new = started.elapsed();
    let started = Instant::now();
    gpui::PlatformTextSystem::add_fonts(
        &text_system,
        lycoris_assets::fonts()
            .map(std::borrow::Cow::Borrowed)
            .collect(),
    )
    .unwrap();
    let add_fonts = started.elapsed();

    let root = tempfile::tempdir().unwrap();
    let paths = Paths::under(root.path());
    let started = Instant::now();
    let data = lycoris_store::DataDb::open(&paths).unwrap();
    let cache = lycoris_store::CacheDb::open(&paths).unwrap();
    let first_open = started.elapsed();
    drop((data, cache));
    let mut reopen = Vec::new();
    for _ in 0..5 {
        let started = Instant::now();
        let data = lycoris_store::DataDb::open(&paths).unwrap();
        let cache = lycoris_store::CacheDb::open(&paths).unwrap();
        reopen.push(started.elapsed());
        drop((data, cache));
    }
    println!(
        "fonts: inflate {:.1} MB in {:.1} ms (parallel); CosmicTextSystem::new {:.1} ms; add_fonts {:.1} ms\n\
         databases: first open + migrations {:.1} ms; reopen median {:.1} ms",
        bytes as f64 / 1e6,
        ms(inflate),
        ms(text_system_new),
        ms(add_fonts),
        ms(first_open),
        ms(quantile(&mut reopen, 0.5)),
    );
    assert!(bytes > 0);
}

// ---------------------------------------------------------------------------------------
// Round trips and polls (engine): how many sequential GitHub round trips a cold open waits
// for before anything can paint, and what a poll that changed nothing costs.

/// Holds every request while `holding` is set, until [`Held::release`] answers the whole
/// batch at once: each release is one round trip, and the batch size is how many requests
/// were in flight together.
struct Held {
    inner: Arc<SteadyGitHub>,
    holding: Mutex<bool>,
    pending: Mutex<Vec<(Request, Answer)>>,
}

/// Where a held request's response goes when [`Held::release`] answers it.
type Answer = oneshot::Sender<Result<Response, TransportError>>;

impl Held {
    /// Answers every held request; returns how many there were.
    fn release(&self) -> usize {
        let batch = std::mem::take(&mut *self.pending.lock());
        let count = batch.len();
        for (request, answer) in batch {
            let response = self
                .inner
                .send(request)
                .now_or_never()
                .unwrap_or_else(|| Err(TransportError::Other("not ready".into())));
            let _ = answer.send(response);
        }
        count
    }
}

impl Transport for Held {
    fn send(&self, request: Request) -> BoxFuture<'static, Result<Response, TransportError>> {
        if !*self.holding.lock() {
            return self.inner.send(request);
        }
        let (sender, receiver) = oneshot::channel();
        self.pending.lock().push((request, sender));
        async move {
            receiver
                .await
                .unwrap_or_else(|_| Err(TransportError::Other("dropped".into())))
        }
        .boxed()
    }
}

/// The app signed in over ada/widgets with an empty cache, answering from the request
/// budget's steady GitHub (with `preferred` templates first) through a [`Held`] transport.
fn github_app<'a>(
    preferred: &[String],
    cx: &'a mut TestAppContext,
) -> (
    Arc<Held>,
    Dirs,
    lycoris_testkit::TestRepo,
    &'a mut VisualTestContext,
) {
    let steady = SteadyGitHub::new(&request_budget::templates());
    steady.prefer(preferred);
    let held = Arc::new(Held {
        inner: steady,
        holding: Mutex::new(false),
        pending: Mutex::new(Vec::new()),
    });
    let dirs = Dirs::new();
    let repo = widgets();
    identity(repo.home());
    let paths = dirs.paths.clone();
    let home = repo.home().to_owned();
    let served: Arc<dyn Transport> = held.clone();
    cx.update(|cx| {
        let mut services = test_services(Some(paths), Some(&home), cx);
        services.transport = served;
        let id = services.data.add_repo(repo.path(), Utc::now()).unwrap();
        services.data.mark_opened(id, Utc::now()).unwrap();
        lycoris_app::init(services, cx);
    });
    let (_shell, cx) = cx.add_window_view(Shell::new);
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    sign_in(cx);
    cx.run_until_parked();
    (held, dirs, repo, cx)
}

/// Advances the clock one second at a time, as the request budget does (each call fires a
/// deadline once).
fn seconds(count: u64, cx: &mut VisualTestContext) {
    for _ in 0..count {
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
    }
}

/// What one cold open of a scope waited for.
#[derive(Debug, Default)]
struct Trips {
    /// Round trips until something could be drawn: a partial or the complete value.
    to_paint: Option<usize>,
    /// Round trips until the complete value showed.
    to_value: Option<usize>,
    /// Round trips in all.
    total: usize,
    /// The most requests in flight together.
    widest: usize,
    /// Requests in all.
    requests: usize,
}

/// Opens `scope` cold over `held` and counts its round trips.
fn round_trips<S: GitHubScope>(scope: S, held: &Held, cx: &mut VisualTestContext) -> Trips {
    let context = app_state(cx, |state, _| state.github.clone());
    *held.holding.lock() = true;
    let sync = cx.update(|_, cx| cx.new(|cx| ScopeSync::new(scope, context, cx)));
    sync.update(cx, |sync, cx| sync.set_shown(true, cx));
    cx.run_until_parked();
    let mut trips = Trips::default();
    loop {
        assert!(trips.total < 40, "runaway");
        let released = held.release();
        if released == 0 {
            break;
        }
        trips.total += 1;
        trips.requests += released;
        trips.widest = trips.widest.max(released);
        cx.run_until_parked();
        let (paint, value) = sync.read_with(cx, |sync, _| {
            (sync.latest().is_some(), sync.value().is_some())
        });
        if trips.to_paint.is_none() && paint {
            trips.to_paint = Some(trips.total);
        }
        if trips.to_value.is_none() && value {
            trips.to_value = Some(trips.total);
        }
    }
    *held.holding.lock() = false;
    trips
}

#[gpui::test]
#[ignore = "perceived-speed measurement; prints a table"]
fn engine_round_trips_and_polls(cx: &mut TestAppContext) {
    let long: Value = serde_json::from_str(include_str!(
        "../../../lycoris-github/tests/fixtures/pull_conversation_long.json"
    ))
    .unwrap();
    let long: Vec<String> = long["exchanges"]
        .as_array()
        .unwrap()
        .iter()
        .map(Value::to_string)
        .collect();
    let (held, _dirs, _repo, cx) = github_app(&long, cx);
    let mut table = String::new();

    // Cold opens: a 300-item pull request (three timeline pages), a finished run with
    // artifacts and annotations, an issue.
    let pull = round_trips(
        PullDetailScope::new(request_budget::hello_world(), 1347),
        &held,
        cx,
    );
    let run = round_trips(
        RunDetailScope {
            repo: request_budget::widgets_ref(),
            run_id: 30,
        },
        &held,
        cx,
    );
    let issue = round_trips(
        IssueDetailScope {
            host: "github.com".to_owned(),
            repo: RepoRef::new("ada", "widgets"),
            number: 7,
        },
        &held,
        cx,
    );
    for (label, trips) in [
        ("PR #1347 (300 items), cold", &pull),
        ("run 30 (finished, annotated), cold", &run),
        ("issue #7, cold", &issue),
    ] {
        writeln!(
            table,
            "{label}: first paint after {:?} round trips, complete after {:?}; {} requests, at most {} in flight",
            trips.to_paint, trips.to_value, trips.requests, trips.widest
        )
        .unwrap();
    }

    // A poll that changed nothing, on the pull request detail screen (the review-comments
    // conversation): wall time of the 60 s step that sends the 304 probe, and the `Changed`
    // events a scope of the same pull request emits per such poll.
    held.inner.prefer(&[]);
    dispatch(
        Box::new(OpenPullRequest {
            repo: request_budget::hello_world(),
            number: 1347,
        }),
        cx,
    );
    // Each poll lands in one 1 s step: per minute, the slowest step is the poll's.
    let mut polls = Vec::new();
    let mut idle = Vec::new();
    for _ in 0..7 {
        let mut minute = Vec::new();
        for _ in 0..60 {
            let started = Instant::now();
            seconds(1, cx);
            minute.push(started.elapsed());
        }
        minute.sort();
        polls.push(minute[59]);
        idle.push(minute[30]);
    }
    let context = app_state(cx, |state, _| state.github.clone());
    let sync = cx.update(|_, cx| {
        cx.new(|cx| {
            ScopeSync::new(
                PullDetailScope::new(request_budget::hello_world(), 1347),
                context,
                cx,
            )
        })
    });
    sync.update(cx, |sync, cx| sync.set_shown(true, cx));
    cx.run_until_parked();
    let changed = Arc::new(Mutex::new(0_usize));
    let _subscription = cx.update(|_, cx| {
        let changed = changed.clone();
        cx.subscribe(&sync, move |_, event: &ScopeEvent, _| {
            if *event == ScopeEvent::Changed {
                *changed.lock() += 1;
            }
        })
    });
    let before = held.inner.count();
    let scope_polls = 3;
    seconds(scope_polls * 60, cx);
    let probes = held
        .inner
        .since(before)
        .iter()
        .filter(|(line, _)| line.contains("/pulls/1347 (conditional)"))
        .map(|(_, n)| *n)
        .sum::<usize>();
    let changed = *changed.lock();
    writeln!(
        table,
        "PR detail screen, the 1 s step holding a 304 poll: median {:.2} ms, max {:.2} ms; an idle step {:.2} ms (debug; the Inbox's own 304 shares the minute)\n\
         Changed events per 304 poll of a PullDetailScope: {:.1} ({changed} over {scope_polls} polls; {probes} conditional probes in all)",
        ms(quantile(&mut polls, 0.5)),
        ms(polls.iter().copied().max().unwrap_or_default()),
        ms(quantile(&mut idle, 0.5)),
        changed as f64 / scope_polls as f64,
    )
    .unwrap();
    println!("{table}");
    assert!(pull.to_value.is_some() && run.to_value.is_some() && issue.to_value.is_some());
}

// ---------------------------------------------------------------------------------------
// Merge status

#[test]
#[ignore = "perceived-speed measurement; prints a table"]
fn merge_status_timing() {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../lycoris-github/tests/fixtures/merge_pull_detail.json"
    ))
    .unwrap();
    let data = |index: usize| fixture["exchanges"][index]["response"]["body"]["data"].clone();
    let body = json!({ "pull": data(0), "timeline": [data(1)] });
    let conversation = Conversation::from_body(body.to_string().as_bytes()).unwrap();
    let mut samples = Vec::with_capacity(1000);
    let mut lines = 0;
    for _ in 0..1000 {
        let started = Instant::now();
        let status = lycoris_state::MergeStatus::of(&conversation.pull);
        samples.push(started.elapsed());
        lines += 1 + status.sections.len();
    }
    let median = quantile(&mut samples, 0.5);
    let p99 = quantile(&mut samples, 0.99);
    println!(
        "MergeStatus::of: median {:.1} µs, p99 {:.1} µs per feed ({} lines)",
        median.as_secs_f64() * 1e6,
        p99.as_secs_f64() * 1e6,
        lines / 1000
    );
    assert!(lines > 0);
}

// ---------------------------------------------------------------------------------------
// A run of another repository

/// A notification's run of a repository that is not open here, from the `OpenRun` the Inbox
/// dispatches to the first frame of its detail: the round trips it waits for and the time
/// this machine takes around them.
#[gpui::test]
#[ignore = "perceived-speed measurement; prints a table"]
fn run_of_another_repository(cx: &mut TestAppContext) {
    use lycoris_app::actions_screen::{ActionsScreen, OpenRun};

    const HELLO: &str = "https://api.github.com/repos/octocat/Hello-World";
    let mut run = crate::actions::run(77, 5, "completed", Some("success"));
    run["html_url"] = json!("https://github.com/octocat/Hello-World/actions/runs/77");
    let jobs: Vec<Value> = (0..20)
        .map(|n| crate::actions::job(100 + n, 77, "test", "completed", Some("success"), &[]))
        .collect();
    let preferred = [
        crate::pull_requests::get(&format!("{HELLO}/actions/runs/77"), run),
        crate::pull_requests::get(
            &format!("{HELLO}/actions/runs/77/jobs?filter=latest&per_page=100"),
            json!({ "total_count": jobs.len(), "jobs": jobs }),
        ),
    ];
    let (held, _dirs, _repo, cx) = github_app(&preferred, cx);
    dispatch(Box::new(lycoris_app::actions_screen::Actions), cx);
    seconds(2, cx);

    *held.holding.lock() = true;
    let started = Instant::now();
    dispatch(
        Box::new(OpenRun {
            repo: request_budget::hello_world(),
            run_id: 77,
            job_id: None,
        }),
        cx,
    );
    let to_shell = started.elapsed();
    let screen = app_state(cx, |state, cx| {
        state
            .shell()
            .and_then(|shell| shell.read(cx).screen_view(lycoris_app::Screen::Actions))
            .and_then(|view| view.downcast::<ActionsScreen>().ok())
    })
    .expect("the Actions screen is built");
    let shown = |cx: &mut VisualTestContext| {
        screen.read_with(cx, |screen, cx| {
            screen.detail().is_some_and(|detail| {
                let detail = detail.read(cx);
                detail.repo() == &request_budget::hello_world() && detail.detail(cx).is_some()
            })
        })
    };
    let mut trips = 0;
    let mut in_flight = Vec::new();
    while !shown(cx) {
        assert!(trips < 10, "runaway");
        in_flight.push(held.release());
        trips += 1;
        cx.run_until_parked();
    }
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let to_frame = started.elapsed();
    *held.holding.lock() = false;
    println!(
        "run of another repository (20 jobs), from OpenRun: the detail's shell after {:.2} ms; \
         its first frame with the run and jobs after {trips} round trip(s) ({in_flight:?} \
         requests in flight) and {:.2} ms of this machine's time (debug build)",
        ms(to_shell),
        ms(to_frame),
    );
    assert_eq!(trips, 1, "the run and its jobs are asked for together");
}

/// How many round trips the Code screen's About column and the Releases screen wait
/// for on a cold open (nothing cached). The README and the tree wait for none: they are
/// read from the clone.
#[gpui::test]
#[ignore = "perceived-speed measurement; prints a table"]
fn about_and_releases_round_trips(cx: &mut TestAppContext) {
    use lycoris_state::{AboutScope, ContributorsScope, ReleasesScope};

    let preferred = [
        crate::code::about(),
        crate::code::contributors(),
        crate::code::releases_probe(),
        crate::code::releases_page(
            None,
            vec![crate::code::release(
                "v1.0.0",
                "One",
                Some("Notes."),
                json!({ "totalCount": 0, "nodes": [] }),
            )],
            None,
        ),
    ];
    let (held, _dirs, _repo, cx) = github_app(&preferred, cx);
    let repo = || RepoRef::new("ada", "widgets");
    let about = round_trips(AboutScope::new("github.com", repo()), &held, cx);
    let people = round_trips(ContributorsScope::new("github.com", repo()), &held, cx);
    let releases = round_trips(ReleasesScope::new("github.com", repo()), &held, cx);
    for (label, trips) in [
        ("About, cold", &about),
        ("contributors, cold", &people),
        ("releases, cold", &releases),
    ] {
        println!(
            "{label}: first paint after {:?} round trips, complete after {:?}; {} requests, at most {} in flight",
            trips.to_paint, trips.to_value, trips.requests, trips.widest
        );
    }
    assert_eq!(about.to_value, Some(1), "{about:?}");
    assert_eq!(people.to_value, Some(1), "{people:?}");
    // The releases ask whether anything changed and for the list: two requests at most.
    assert!(releases.requests <= 2, "{releases:?}");
}
