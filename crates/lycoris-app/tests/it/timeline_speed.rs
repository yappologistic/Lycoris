//! Speed guards of the conversation timeline (perceived speed):
//!
//! - Changing the footer (the composer, or the metadata column a narrow page puts under it)
//!   measures only the footer's row: with 500 rows, the frames after the change draw no
//!   timeline row that a change only redrawing would not draw (rows off screen keep their
//!   measured heights).
//! - A settled timeline with a footer draws no frame of its own: nothing it holds asks for
//!   another frame while nothing changes.
//!
//! Rows are counted with [`Timeline::rows_drawn`].

use std::time::Duration;

use chrono::{TimeZone as _, Utc};
use gpui::{
    AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render, Styled as _,
    TestAppContext, VisualTestContext, Window, div, px, size,
};
use lycoris_app::conversation::{Timeline, TimelineItems};
use lycoris_git::RemoteRepo;
use lycoris_github::{Actor, Comment, TimelineItem};

pub(crate) struct Host {
    pub(crate) timeline: Entity<Timeline>,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        div().size_full().child(self.timeline.clone())
    }
}

/// A footer of a fixed height.
struct Footer(f32);

impl Render for Footer {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        div().w_full().h(px(self.0))
    }
}

pub(crate) fn repo() -> RemoteRepo {
    RemoteRepo {
        host: "github.com".to_owned(),
        owner: "octocat".to_owned(),
        name: "Hello-World".to_owned(),
    }
}

pub(crate) fn comment(id: &str, body: &str) -> Comment {
    Comment {
        id: id.to_owned(),
        database_id: None,
        author: Some(Actor {
            login: "monalisa".to_owned(),
            avatar_url: String::new(),
            is_bot: false,
        }),
        body: body.to_owned(),
        body_html: String::new(),
        created_at: Utc.with_ymd_and_hms(2026, 12, 1, 9, 0, 0).unwrap(),
        edited: false,
        url: String::new(),
        minimized: None,
        viewer_can_update: false,
        viewer_can_react: false,
        viewer_did_author: false,
        reactions: Vec::new(),
    }
}

/// A timeline of `count` comments with a footer, settled and scrolled to its end (where the
/// footer is), in a 1280 × 800 window.
fn settled(count: usize, cx: &mut TestAppContext) -> (Entity<Timeline>, &mut VisualTestContext) {
    cx.update(|cx| crate::support::init_app(None, cx));
    let (host, cx) = cx.add_window_view(|window, cx| Host {
        timeline: cx.new(|cx| Timeline::new(repo(), window, cx)),
    });
    cx.simulate_resize(size(px(1280.), px(800.)));
    let timeline = host.read_with(cx, |host, _| host.timeline.clone());
    let footer = cx.new(|_| Footer(160.));
    let items: Vec<TimelineItem> = (0..count)
        .map(|index| {
            TimelineItem::Comment(comment(
                &format!("IC_{index}"),
                &format!("Comment number {index}, a line of text."),
            ))
        })
        .collect();
    timeline.update(cx, |timeline, cx| {
        timeline.set_footer(Some(footer.into()), cx);
        timeline.set_content(
            comment("PR_1", "The description."),
            TimelineItems::owned(items),
            cx,
        );
        timeline.scroll_to_end(cx);
    });
    cx.run_until_parked();
    for _ in 0..3 {
        frame(cx);
    }
    (timeline, cx)
}

/// Draws one frame.
fn frame(cx: &mut VisualTestContext) {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

/// Delivers the next frame twice, as a window not being touched would see it, and returns
/// how many callbacks were waiting for the second one.
pub(crate) fn deliver_frames(cx: &mut VisualTestContext) -> usize {
    cx.update(Window::simulate_next_frame);
    cx.run_until_parked();
    let waiting = cx.update(Window::simulate_next_frame);
    cx.run_until_parked();
    waiting
}

/// How many timeline rows `change` and the one frame after it draw.
fn rows_drawn_by(
    timeline: &Entity<Timeline>,
    cx: &mut VisualTestContext,
    change: impl FnOnce(&mut Timeline, &mut Context<'_, Timeline>),
) -> usize {
    let before = timeline.read_with(cx, |timeline, _| timeline.rows_drawn());
    timeline.update(cx, change);
    frame(cx);
    timeline.read_with(cx, |timeline, _| timeline.rows_drawn()) - before
}

#[gpui::test]
fn changing_the_footer_draws_no_row_a_still_frame_would_not(cx: &mut TestAppContext) {
    let (timeline, cx) = settled(500, cx);
    // The baseline: a change that only redraws (the frames it causes draw the rows on
    // screen, from their measured heights).
    let still = rows_drawn_by(&timeline, cx, |_, cx| cx.notify());
    assert!(still > 0, "the rows on screen draw every frame");

    let composer = cx.new(|_| Footer(240.));
    let with_new_footer = rows_drawn_by(&timeline, cx, |timeline, cx| {
        timeline.set_footer(Some(composer.into()), cx);
    });
    assert_eq!(
        with_new_footer, still,
        "a new footer measures only its own row"
    );

    let column = cx.new(|_| Footer(400.));
    let with_column = rows_drawn_by(&timeline, cx, |timeline, cx| {
        timeline.set_footer_below(Some(column.into()), cx);
    });
    assert_eq!(
        with_column, still,
        "the metadata column under the footer measures only the footer's row"
    );
}

#[gpui::test]
fn a_settled_timeline_with_a_footer_draws_no_frame_of_its_own(cx: &mut TestAppContext) {
    let (timeline, cx) = settled(500, cx);
    let column = cx.new(|_| Footer(400.));
    timeline.update(cx, |timeline, cx| {
        timeline.set_footer_below(Some(column.into()), cx);
    });
    frame(cx);
    cx.executor().advance_clock(Duration::from_secs(5));
    cx.run_until_parked();
    // The test platform has no frame loop: deliver frames by hand. What was waiting for a
    // frame runs (and may draw once); after that nothing may ask for another one, and the
    // frames delivered draw no row (an animation frame asked for on every draw would).
    deliver_frames(cx);
    let before = timeline.read_with(cx, |timeline, _| timeline.rows_drawn());
    assert_eq!(deliver_frames(cx), 0, "nothing asked for another frame");
    assert_eq!(
        timeline.read_with(cx, |timeline, _| timeline.rows_drawn()),
        before,
        "nothing drew while nothing changed"
    );
}

/// #7152 of T3 Code as recorded (141 bot review comments over 100 reviews): its description
/// and timeline items, decoded by the client from the recording.
pub(crate) fn t3code_7152() -> (Comment, Vec<TimelineItem>) {
    let text = crate::bench_t3code_github::fixture_text("pull-7152").expect("the #7152 recording");
    let replay = std::sync::Arc::new(lycoris_github::ReplayTransport::from_json(&text).unwrap());
    replay.allow_unused("only the conversation of the recorded screens is read");
    let client = lycoris_github::Client::new(
        lycoris_github::Host::new("github.com").unwrap(),
        lycoris_github::Secret::new("t".to_owned()),
        replay,
    );
    let repo = lycoris_github::RepoRef {
        owner: "pingdotgg".to_owned(),
        name: "t3code".to_owned(),
    };
    let lycoris_github::Fetched::Fresh {
        value: conversation,
        ..
    } = futures::executor::block_on(client.pull_conversation(&repo, 7152)).unwrap()
    else {
        panic!("a recording answers fresh");
    };
    let mut description = comment("PR_7152", &conversation.pull.body);
    description.author = conversation.pull.author.clone();
    (description, conversation.timeline)
}

/// A timeline of #7152 in a window drawing with the real text system, `width` wide (the
/// timeline's column at a 1440 px window), its bodies parsed.
fn t3code_timeline(
    width: f32,
    app: &mut TestAppContext,
) -> (Entity<Timeline>, &mut VisualTestContext) {
    app.update(|cx| crate::support::init_app(None, cx));
    let (host, cx) = app.add_window_view(|window, cx| Host {
        timeline: cx.new(|cx| Timeline::new(repo(), window, cx)),
    });
    cx.simulate_resize(size(px(width), px(900.)));
    let timeline = host.read_with(cx, |host, _| host.timeline.clone());
    let (description, items) = t3code_7152();
    timeline.update(cx, |timeline, cx| {
        timeline.set_content(description, TimelineItems::owned(items), cx);
    });
    (timeline, cx)
}

fn real_text_app() -> (TestAppContext, gpui::TestDispatcher) {
    let dispatcher = gpui::TestDispatcher::new(0);
    let text_system = std::sync::Arc::new(gpui_wgpu::CosmicTextSystem::new_without_system_fonts(
        lycoris_assets::UI_FONT_FAMILY,
    ));
    let app = TestAppContext::build_with_text_system(dispatcher.clone(), None, text_system);
    (app, dispatcher)
}

/// Runs the foreground until parked, background tasks untimed, and returns how long each
/// foreground task took (an update and the frame it draws), in ms.
fn foreground_tasks(dispatcher: &gpui::TestDispatcher) -> Vec<f64> {
    let scheduler = dispatcher.scheduler().clone();
    let mut took = Vec::new();
    loop {
        let (foreground, background) = scheduler.pending_task_counts();
        if background > 0 {
            scheduler.tick_background_only();
            continue;
        }
        let at = std::time::Instant::now();
        if !scheduler.tick() {
            break;
        }
        if foreground > 0 {
            took.push(at.elapsed().as_secs_f64() * 1000.);
        }
    }
    took
}

/// The time of every update-and-frame while #7152 opens and is scrolled down 700 px at a
/// time, with the real text system. Prints them; run at opt-level 2 for the budget (16 ms).
#[test]
#[ignore = "measurement: frame times of #7152's timeline; prints them"]
fn frame_times_of_7152() {
    let (mut app, dispatcher) = real_text_app();
    let (timeline, cx) = t3code_timeline(1000., &mut app);
    let show = |took: &[f64]| {
        took.iter()
            .filter(|ms| **ms > 1.)
            .map(|ms| format!("{ms:.1}"))
            .collect::<Vec<_>>()
            .join(" ")
    };
    let counts =
        |cx: &mut VisualTestContext| timeline.read_with(cx, |timeline, _| timeline.rows_drawn());
    println!(
        "opening, tasks over 1 ms: {}",
        show(&foreground_tasks(&dispatcher))
    );
    for step in 0..12 {
        let before = counts(cx);
        // The event is dispatched and the frame it dirtied drawn in one update, as a
        // window's input then vsync would.
        let at = std::time::Instant::now();
        cx.update(|window, cx| {
            window.dispatch_event(
                gpui::PlatformInput::Scroll(gpui::ScrollEvent {
                    position: gpui::point(px(500.), px(450.)),
                    delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-700.))),
                    ..Default::default()
                }),
                cx,
            );
        });
        let took = at.elapsed().as_secs_f64() * 1000.;
        let after = counts(cx);
        let at = std::time::Instant::now();
        cx.update(|window, _| window.refresh());
        let again = at.elapsed().as_secs_f64() * 1000.;
        println!(
            "scroll {step}: {took:.1} ms ({} rows drawn; the same frame again {again:.1}), \
             then {}",
            after - before,
            show(&foreground_tasks(&dispatcher))
        );
    }
}
