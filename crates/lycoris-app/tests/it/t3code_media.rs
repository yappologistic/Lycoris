//! Media in real T3 Code bodies, loaded over the network through the app's own client: the
//! check that what GitHub shows of a pull request's or issue's images is what the app shows.
//! Both tests are opt-in (`#[ignore]`) and only read public files over `https`.
//!
//! - [`a_public_attachment_loads_through_the_client`]: one screenshot attached to a public
//!   T3 Code issue, downloaded by `Client::comment_image` over the production transport, the
//!   path every image in a body takes (one ranged `GET`, the redirect to S3 followed).
//! - [`survey_t3code_media`]: bodies of nine public T3 Code pull requests and issues
//!   (`tests/fixtures/t3code/media-items.json.gz`: screenshots with `<img width>`, `<picture>`
//!   theme sources, GIFs, attached videos, images in review comments), each drawn as the
//!   conversation draws it (`markdown::render_with_html`, or `render_review_comment` for a
//!   review comment) in the dark theme, 1280 wide, with every image fetched live. The PNGs
//!   (`t3code-media-<item>.png` in `LYCORIS_SCREENS_DIR`) are compared by eye against
//!   GitHub's rendering of the same bodies (`bodyHTML`).
//!
//! Run them with `LYCORIS_LIVE_MEDIA=1`, one at a time:
//! `LYCORIS_LIVE_MEDIA=1 cargo nextest run -p lycoris-app --test it --run-ignored only
//! --test-threads 1 -E 'test(/t3code_media::/)'`.
//!
//! API requests (the sign-in's `GET /user`) are answered by a replay; only image downloads
//! reach the network, at most [`LIVE_CAP`] of them, and only `GET`s. The token the app holds
//! is the tests' fake one: public files need none.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use gpui::http_client::http::Method;
use gpui::{
    AppContext as _, Context, HeadlessAppContext, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _, Task, Window, div,
    px, size,
};
use lycoris_app::AppState;
use lycoris_app::markdown::{self, LinkContext, MarkdownView, Rendered};
use lycoris_github::{
    Client, Host, HttpTransport, ReplayTransport, Request, Response, Secret, Transport,
    TransportError,
};
use lycoris_store::{Paths, Settings, ThemeSetting};
use lycoris_theme::{ActiveTheme as _, Assets};
use parking_lot::Mutex;
use serde_json::Value;

use crate::repositories::{TOKEN, viewer};
use crate::screens::{can_render, save};
use crate::support::test_services;

/// The most image downloads one run sends.
const LIVE_CAP: usize = 160;

/// A screenshot attached to T3 Code issue #14871 (a 1405 × 560 PNG of 54,357 bytes).
const ATTACHMENT: &str =
    "https://github.com/user-attachments/assets/2916b0ee-3be3-4c5f-a51c-499a2ac09d1d";

/// The width of the conversation's reading column.
const COLUMN: f32 = 760.;

/// The height of the survey's window: every body whole, so every image is fetched.
const TALL: u16 = 7000;

/// One round of the wait for downloads: draw, then sleep this long.
const ROUND: Duration = Duration::from_millis(250);
/// The fewest rounds before the wait may end (the bodies are parsed and laid out first, and
/// only then ask for their images).
const MIN_ROUNDS: usize = 8;
/// The wait ends after this many rounds in a row with no download in flight and none
/// started, or after [`MAX_ROUNDS`]. A fixed 10 s per body made ten bodies outlast
/// nextest's 120 s limit (2026-12-06).
const QUIET_ROUNDS: usize = 4;
/// The longest wait for one body: the old fixed wait.
const MAX_ROUNDS: usize = 40;

/// Whether the person running the tests asked for the network.
#[expect(
    clippy::disallowed_methods,
    reason = "an opt-in for tests that use the network"
)]
fn live() -> bool {
    let asked = std::env::var_os("LYCORIS_LIVE_MEDIA").is_some_and(|value| value == "1");
    if !asked {
        println!("SKIPPED: set LYCORIS_LIVE_MEDIA=1 to fetch public images from GitHub");
    }
    asked
}

/// How many times each URL was downloaded by one app.
type Fetched = Arc<Mutex<HashMap<String, usize>>>;

/// API requests to the replay, image downloads (`GET` only, up to [`LIVE_CAP`] over the
/// run, counted in `sent`, and per URL in `fetched`) to the production transport.
struct LiveImages {
    api: ReplayTransport,
    live: Arc<HttpTransport>,
    sent: Arc<AtomicUsize>,
    fetched: Fetched,
    /// Downloads sent and not answered yet.
    in_flight: Arc<AtomicUsize>,
}

impl LiveImages {
    /// A transport for one app: a replay answering its sign-in, and the run's shared
    /// production transport and download count.
    fn new(live: &Arc<HttpTransport>, sent: &Arc<AtomicUsize>) -> Self {
        let exchanges = format!(r#"{{ "exchanges": [{}] }}"#, viewer());
        Self {
            api: ReplayTransport::from_json(&exchanges).unwrap(),
            live: live.clone(),
            sent: sent.clone(),
            fetched: Fetched::default(),
            in_flight: Arc::default(),
        }
    }

    /// How many downloads this app asked for (refused ones included), and how many of them
    /// are still waiting for an answer.
    fn progress(&self) -> (usize, usize) {
        (
            self.fetched.lock().values().sum(),
            self.in_flight.load(Ordering::SeqCst),
        )
    }
}

/// Whether the wait for downloads is over after `rounds` rounds, `quiet` of them the last
/// ones in a row with nothing in flight and nothing new started.
fn downloads_settled(rounds: usize, quiet: usize) -> bool {
    rounds >= MAX_ROUNDS || (rounds >= MIN_ROUNDS && quiet >= QUIET_ROUNDS)
}

impl Transport for LiveImages {
    fn send(&self, request: Request) -> BoxFuture<'static, Result<Response, TransportError>> {
        if request.url().host_str() == Some("api.github.com") {
            return self.api.send(request);
        }
        *self
            .fetched
            .lock()
            .entry(request.url().to_string())
            .or_default() += 1;
        let refused = if *request.method() != Method::GET {
            Some("only GETs reach the network")
        } else if self.sent.fetch_add(1, Ordering::SeqCst) >= LIVE_CAP {
            Some("the run's download budget is spent")
        } else {
            None
        };
        if let Some(why) = refused {
            return futures::future::ready(Err(TransportError::Other(why.into()))).boxed();
        }
        let in_flight = self.in_flight.clone();
        in_flight.fetch_add(1, Ordering::SeqCst);
        self.live
            .send(request)
            .inspect(move |_| {
                in_flight.fetch_sub(1, Ordering::SeqCst);
            })
            .boxed()
    }
}

#[test]
#[ignore = "fetches a public image from GitHub; LYCORIS_LIVE_MEDIA=1"]
fn a_public_attachment_loads_through_the_client() {
    if !live() {
        return;
    }
    let transport = Arc::new(HttpTransport::new().unwrap());
    let client = Client::new(
        Host::new("github.com").unwrap(),
        Secret::new(TOKEN.to_owned()),
        transport,
    );
    let url = gpui::http_client::Url::parse(ATTACHMENT).unwrap();
    let bytes = futures::executor::block_on(client.comment_image(&url))
        .unwrap()
        .expect("an image under the size limit");
    let image = image::load_from_memory(&bytes).unwrap();
    assert_eq!((image.width(), image.height()), (1405, 560));
}

/// One item of the fixture: its name and its bodies.
struct Item {
    name: String,
    bodies: Vec<(String, String, Option<String>)>,
}

fn items() -> Vec<Item> {
    let text = crate::bench_t3code_github::fixture_text("media-items").unwrap();
    let items: Vec<Value> = serde_json::from_str(&text).unwrap();
    items
        .iter()
        .map(|item| Item {
            name: item["name"].as_str().unwrap().to_owned(),
            bodies: item["bodies"]
                .as_array()
                .unwrap()
                .iter()
                .map(|body| {
                    (
                        body["body"].as_str().unwrap().to_owned(),
                        body["bodyHTML"].as_str().unwrap().to_owned(),
                        body["path"].as_str().map(str::to_owned),
                    )
                })
                .collect(),
        })
        .collect()
}

/// The bodies of an item, one under the other in the reading column.
struct Page {
    rendered: Vec<Rendered>,
    _render: Task<()>,
}

impl Render for Page {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let colors = cx.theme().colors;
        div()
            .id("page")
            .size_full()
            .overflow_y_scroll()
            .bg(colors.bg_panel)
            .flex()
            .justify_center()
            .child(
                div()
                    .w(px(COLUMN))
                    .py(px(32.))
                    .flex()
                    .flex_col()
                    .gap(px(48.))
                    .children(self.rendered.iter().enumerate().map(|(index, rendered)| {
                        MarkdownView::new(("body", index), rendered.clone())
                    })),
            )
    }
}

/// Renders `item`'s bodies with their images fetched live and returns the capture, cut
/// below the last body.
#[expect(clippy::disallowed_methods, reason = "waits for real downloads")]
fn render(item: &Item, transport: Arc<LiveImages>) -> image::RgbaImage {
    let text_system = Arc::new(gpui_wgpu::CosmicTextSystem::new_without_system_fonts(
        lycoris_assets::UI_FONT_FAMILY,
    ));
    let mut cx = HeadlessAppContext::with_platform(text_system, Arc::new(Assets), || {
        gpui_platform::current_headless_renderer()
    });
    let root = tempfile::tempdir().unwrap();
    let paths = Paths::under(root.path());
    let mut settings = Settings::default();
    settings.appearance.theme = ThemeSetting::Dark;
    lycoris_store::save_settings(&paths, &settings).unwrap();
    let bodies = item.bodies.clone();
    let watched = transport.clone();
    let (tasks, signing_in) = cx.update(|cx| {
        cx.set_reduce_motion(true);
        let mut services = test_services(Some(paths), None, cx);
        services.transport = transport;
        lycoris_app::init(services, cx);
        let session = AppState::global(cx).session.clone();
        let signing_in = session.update(cx, |session, cx| {
            session.sign_in_with_token(
                Host::new("github.com").unwrap(),
                Secret::new(TOKEN.to_owned()),
                cx,
            )
        });
        let context = LinkContext::new("github.com", "pingdotgg", "t3code");
        let tasks: Vec<Task<Rendered>> = bodies
            .into_iter()
            .map(|(body, html, path)| match path {
                Some(path) => {
                    markdown::render_review_comment(body, html, context.clone(), &path, cx)
                }
                None => markdown::render_with_html(body, html, context.clone(), cx),
            })
            .collect();
        (tasks, signing_in)
    });
    cx.allow_parking();
    cx.run_until_parked();
    drop(signing_in);
    let window = cx
        .open_window(size(px(1280.), px(f32::from(TALL))), |_, cx| {
            cx.new(|cx| Page {
                rendered: Vec::new(),
                _render: cx.spawn(async move |page, cx| {
                    let mut rendered = Vec::new();
                    for task in tasks {
                        rendered.push(task.await);
                    }
                    page.update(cx, |page: &mut Page, cx| {
                        page.rendered = rendered;
                        cx.notify();
                    })
                    .ok();
                }),
            })
        })
        .unwrap();
    cx.simulate_window_scale_factor_change(window.into(), 1.0);
    // Downloads finish on the transport's own runtime; draw again until they have landed
    // and no new one started for a while (`downloads_settled`).
    let (mut started, mut quiet, mut rounds) = (0, 0, 0);
    while !downloads_settled(rounds, quiet) {
        cx.run_until_parked();
        cx.update_window(window.into(), |_, window, _| window.refresh())
            .unwrap();
        std::thread::sleep(ROUND);
        rounds += 1;
        let (now_started, in_flight) = watched.progress();
        quiet = if in_flight == 0 && now_started == started {
            quiet + 1
        } else {
            0
        };
        started = now_started;
    }
    cx.run_until_parked();
    let image = cx
        .capture_screenshot(window.into())
        .expect("headless render");
    let background = image.get_pixel(0, image.height() - 1).0;
    let last = (0..image.height())
        .rev()
        .find(|&y| (0..image.width()).any(|x| image.get_pixel(x, y).0 != background))
        .unwrap_or(0);
    let height = (last + 32).min(image.height());
    image::imageops::crop_imm(&image, 0, 0, image.width(), height).to_image()
}

/// The wait ends on a quiet transport only after the bodies had time to ask, never while a
/// download was just started or is in flight, and always by the old fixed limit.
#[test]
fn the_wait_for_downloads_ends_on_quiet_after_the_minimum_and_by_the_limit() {
    assert!(
        !downloads_settled(MIN_ROUNDS - 1, MIN_ROUNDS - 1),
        "the minimum holds"
    );
    assert!(
        !downloads_settled(MIN_ROUNDS + 5, QUIET_ROUNDS - 1),
        "not quiet long enough"
    );
    assert!(downloads_settled(MIN_ROUNDS, QUIET_ROUNDS));
    assert!(
        downloads_settled(MAX_ROUNDS, 0),
        "the limit ends a busy wait"
    );
    // Ten bodies that settle at once fit nextest's 120 s limit with room to spare.
    let quickest = ROUND * u32::try_from(MIN_ROUNDS.max(QUIET_ROUNDS)).unwrap() * 10;
    assert!(quickest < Duration::from_secs(60), "{quickest:?}");
}

#[test]
#[ignore = "fetches public images from GitHub; LYCORIS_LIVE_MEDIA=1"]
fn survey_t3code_media() {
    if !live() || !can_render() {
        return;
    }
    let live = Arc::new(HttpTransport::new().unwrap());
    let sent = Arc::new(AtomicUsize::new(0));
    let mut repeated = Vec::new();
    for item in items() {
        // Each app signs in once, so each gets its own replay of the sign-in.
        let transport = Arc::new(LiveImages::new(&live, &sent));
        let image = render(&item, transport.clone());
        save(&format!("t3code-media-{}", item.name), &image);
        let fetched = transport.fetched.lock();
        repeated.extend(
            fetched
                .iter()
                .filter(|(_, count)| **count > 1)
                .map(|(url, count)| format!("{}: {url} ×{count}", item.name)),
        );
    }
    println!("{} image downloads", sent.load(Ordering::SeqCst));
    // Every image of a body fits on the tall window at once, so none is evicted and
    // fetched again (on-screen images once were, until the budget ran out).
    assert!(
        repeated.is_empty(),
        "downloaded more than once: {repeated:#?}"
    );
}
