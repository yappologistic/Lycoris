//! Review threads in the app, with their speed guards:
//!
//! - Threads draw with their marks; a hidden comment is one line, and Hide… → Spam
//!   collapses a comment and sends `minimizeComment` with that classifier.
//! - Resolve is drawn in the frame of the click, before any request leaves; the resolve and
//!   unresolve bodies are exact.
//! - Delete asks once (Cancel deletes nothing), shows the comment gone at once and brings
//!   it back, with GitHub's refusal under the thread, when GitHub answers 502.
//! - `n` and `Shift+N`, pressed, walk a timeline's threads; each jump shows in the frame of
//!   the key (the test platform delivers no later frame on its own).
//! - A thread's reply field keeps its draft under the thread; "Apply suggestion"
//!   commits a comment's suggestion on the head.
//! - A review with 45 inline comments shows all 45; "N more on GitHub" shows only when
//!   GitHub listed fewer than the review has.
//!
//! The reads are `lycoris-github`'s `review_threads` fixture (octocat/Hello-World#1347: a
//! thread with the viewer's reply, an outdated thread whose reply was hidden as spam, a
//! resolved thread); the writes follow docs.github.com/en/graphql/reference/mutations
//! (`resolveReviewThread`, `unresolveReviewThread`, `minimizeComment`,
//! `deletePullRequestReviewComment`, read 2026-12-05). People and ids are fictional.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use chrono::{TimeZone as _, Utc};
use gpui::{
    AppContext as _, Bounds, Context, Entity, FocusHandle, InteractiveElement as _, IntoElement,
    Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, ParentElement as _, Pixels,
    PlatformInput, Render, StatefulInteractiveElement as _, Styled as _, TestAppContext,
    VisualTestContext, Window, div, px, size,
};
use lycoris_app::conversation::{Timeline, TimelineItems};
use lycoris_app::review::{
    NextThread, PreviousThread, PullHead, ReplySend, ReviewThreadBlock, ReviewThreads,
    SuggestionState, reply_composers,
};
use lycoris_git::RemoteRepo;
use lycoris_github::{
    Actor, Comment, ReplayTransport, Review, ReviewComment, ReviewState, TimelineItem,
};
use lycoris_state::{Draft, DraftItem, DraftKey, DraftSlot, GitHubDraftKey};
use lycoris_store::AccountKey;
use lycoris_theme::metrics;
use serde_json::{Value, json};

use crate::pull_requests::get;
use crate::repositories::{open_app, quiet_inbox, sign_in, viewer};
use crate::support::{TestApp, app_state};

const REPOSITORIES: &str = "https://api.github.com/user/repos?per_page=100&sort=pushed";
const GRAPHQL: &str = "https://api.github.com/graphql";
/// Two comments: hubot's, then the viewer's own reply.
const FIRST: &str = "PRRT_kwDOAAABmc000001";
/// Outdated; its reply was hidden as spam.
const OUTDATED: &str = "PRRT_kwDOAAABmc000002";
/// Resolved, on the old side of README.md.
const RESOLVED: &str = "PRRT_kwDOAAABmc000003";
const HUBOT_COMMENT: &str = "PRRC_kwDOAAABmc000001";
const OWN_REPLY: &str = "PRRC_kwDOAAABmc000002";
const SPAM_REPLY: &str = "PRRC_kwDOAAABmc000004";

fn repo() -> RemoteRepo {
    RemoteRepo {
        host: "github.com".to_owned(),
        owner: "octocat".to_owned(),
        name: "Hello-World".to_owned(),
    }
}

/// The fixture's two `ReviewThreads` pages.
fn thread_pages() -> Vec<Value> {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../lycoris-github/tests/fixtures/review_threads.json"
    ))
    .unwrap();
    fixture["exchanges"].as_array().unwrap().clone()
}

/// The pages again, with `edit` applied to the threads of the first page then the second.
fn thread_pages_with(edit: impl Fn(&mut Value)) -> Vec<Value> {
    let mut pages = thread_pages();
    for page in &mut pages {
        edit(
            &mut page["response"]["body"]["data"]["repository"]["pullRequest"]["reviewThreads"]["nodes"],
        );
    }
    pages
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "callers pass fresh `json!` literals; `json!` only reads them"
)]
fn mutation(operation: &str, variables: Value, status: u16, data: Value) -> Value {
    json!({
        "request": { "method": "POST", "url": GRAPHQL,
            "body": { "operationName": operation, "variables": variables } },
        "response": { "status": status, "body": { "data": data } }
    })
}

/// The bodies of the GraphQL requests sent so far named `operation`.
fn sent(transport: &ReplayTransport, operation: &str) -> Vec<Value> {
    transport
        .requests()
        .iter()
        .filter_map(|request| serde_json::from_slice::<Value>(request.body_bytes()).ok())
        .filter(|body| body["operationName"] == operation)
        .collect()
}

/// Draws the named threads of one pull request, one under the other.
struct ThreadsHost {
    threads: Entity<ReviewThreads>,
    shown: Vec<String>,
}

impl Render for ThreadsHost {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        div()
            .id("threads-host")
            .size_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_2()
            .p_2()
            .children(
                self.shown
                    .iter()
                    .map(|id| ReviewThreadBlock::new(&self.threads, id.clone())),
            )
    }
}

struct Opened {
    _app: TestApp,
    transport: Arc<ReplayTransport>,
    threads: Entity<ReviewThreads>,
}

/// The app signed in, serving #1347's threads (`pages`, once) and then `after`.
#[expect(
    clippy::needless_pass_by_value,
    reason = "callers hand over lists they built for this call"
)]
fn signed_in(
    pages: Vec<Value>,
    after: Vec<Value>,
    cx: &mut TestAppContext,
) -> (TestApp, Arc<ReplayTransport>, &mut VisualTestContext) {
    // The Inbox's first poll (GitHub asks for the next a day later, so a test that moves the
    // clock an hour sees no other), and the welcome screen (no repository is open) lists the
    // account's repositories.
    let mut exchanges = vec![viewer(), quiet_inbox(), get(REPOSITORIES, json!([]))];
    exchanges.extend(pages.iter().map(Value::to_string));
    exchanges.extend(after.iter().map(Value::to_string));
    let (app, transport, cx) = open_app(None, &exchanges, None, cx);
    sign_in(cx);
    cx.run_until_parked();
    (app, transport, cx)
}

/// [`signed_in`] with the fixture's pages, then a window drawing threads `shown` of #1347
/// once they are read.
fn open<'a>(
    shown: &[&str],
    after: Vec<Value>,
    cx: &'a mut TestAppContext,
) -> (Opened, &'a mut VisualTestContext) {
    open_with(thread_pages(), shown, after, cx)
}

/// [`open`], reading `pages` as the threads.
fn open_with<'a>(
    pages: Vec<Value>,
    shown: &[&str],
    after: Vec<Value>,
    cx: &'a mut TestAppContext,
) -> (Opened, &'a mut VisualTestContext) {
    let (app, transport, cx) = signed_in(pages, after, cx);
    let shown = shown.iter().map(|id| (*id).to_owned()).collect();
    let (host, cx) = cx.add_window_view(|window, cx| ThreadsHost {
        threads: cx.new(|cx| ReviewThreads::new(repo(), 1347, window, cx)),
        shown,
    });
    cx.simulate_resize(size(px(1280.), px(2000.)));
    let threads = host.read_with(cx, |host, _| host.threads.clone());
    threads.update(cx, |threads, cx| threads.set_shown(true, cx));
    cx.run_until_parked();
    redraw(cx);
    let opened = Opened {
        _app: app,
        transport,
        threads,
    };
    (opened, cx)
}

fn redraw(cx: &mut VisualTestContext) {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

/// Where `selector` was drawn in the last frame, if it was.
fn drawn(selector: &str, cx: &mut VisualTestContext) -> Option<Bounds<Pixels>> {
    cx.debug_bounds(Box::leak(selector.to_owned().into_boxed_str()))
}

fn bounds(selector: &str, cx: &mut VisualTestContext) -> Bounds<Pixels> {
    drawn(selector, cx).unwrap_or_else(|| panic!("`{selector}` is drawn"))
}

/// Clicks `selector` and lets everything it started finish.
fn click(selector: &str, cx: &mut VisualTestContext) {
    let at = bounds(selector, cx).center();
    cx.simulate_click(at, Modifiers::none());
    redraw(cx);
}

/// Clicks `selector` without running anything the click started: the frame drawn after it
/// is the one the user sees before any request leaves.
fn click_now(selector: &str, cx: &mut VisualTestContext) {
    let position = bounds(selector, cx).center();
    cx.update(|window, cx| {
        window.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                position,
                modifiers: Modifiers::none(),
                button: MouseButton::Left,
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
        window.dispatch_event(
            PlatformInput::MouseUp(MouseUpEvent {
                position,
                modifiers: Modifiers::none(),
                button: MouseButton::Left,
                click_count: 1,
            }),
            cx,
        );
    });
}

/// Picks `label` in the open comment menu from the keyboard.
fn choose(label: &str, threads: &Entity<ReviewThreads>, cx: &mut VisualTestContext) {
    for _ in 0..8 {
        let highlighted = threads.read_with(cx, |threads, cx| {
            threads
                .open_menu_view()
                .and_then(|menu| menu.read(cx).highlighted_label())
        });
        if highlighted.as_deref() == Some(label) {
            cx.simulate_keystrokes("enter");
            redraw(cx);
            return;
        }
        cx.simulate_keystrokes("down");
    }
    panic!("the menu has no `{label}`");
}

fn comment_ids(
    threads: &Entity<ReviewThreads>,
    id: &str,
    cx: &mut VisualTestContext,
) -> Vec<String> {
    threads.read_with(cx, |threads, _| {
        threads.thread(id).map_or_else(Vec::new, |thread| {
            thread
                .comments
                .iter()
                .map(|comment| comment.id.clone())
                .collect()
        })
    })
}

#[gpui::test]
fn resolve_is_drawn_before_github_answers_and_both_bodies_are_exact(cx: &mut TestAppContext) {
    let resolved_at = |at: usize, resolved: bool| {
        move |nodes: &mut Value| {
            if let Some(node) = nodes.get_mut(at) {
                node["isResolved"] = resolved.into();
            }
        }
    };
    let mut after = vec![mutation(
        "ResolveReviewThread",
        json!({ "id": OUTDATED }),
        200,
        json!({ "resolveReviewThread": { "thread": { "id": OUTDATED, "isResolved": true } } }),
    )];
    // A confirmed write reads the threads again; GitHub now reports what was written.
    after.extend(thread_pages_with(resolved_at(1, true)));
    after.push(mutation(
        "UnresolveReviewThread",
        json!({ "id": RESOLVED }),
        200,
        json!({ "unresolveReviewThread": { "thread": { "id": RESOLVED, "isResolved": false } } }),
    ));
    after.extend(thread_pages_with(|nodes| {
        resolved_at(1, true)(nodes);
        // The second page's only thread.
        if nodes.as_array().is_some_and(|nodes| nodes.len() == 1) {
            nodes[0]["isResolved"] = false.into();
        }
    }));
    let (opened, cx) = open(&[OUTDATED, RESOLVED], after, cx);
    let outdated = format!("thread-{OUTDATED}");
    assert!(
        bounds(&outdated, cx).size.height > metrics::ROW_HEIGHT * 2.,
        "an open thread shows its comments"
    );
    assert_eq!(
        bounds(&format!("thread-{RESOLVED}"), cx).size.height,
        metrics::ROW_HEIGHT,
        "a resolved thread shows its header only"
    );

    click_now("thread-resolve", cx);
    assert_eq!(
        bounds(&outdated, cx).size.height,
        metrics::ROW_HEIGHT,
        "resolved and folded in the frame of the click"
    );
    assert!(
        sent(&opened.transport, "ResolveReviewThread").is_empty(),
        "before the request even left"
    );
    cx.run_until_parked();
    redraw(cx);
    let resolve = sent(&opened.transport, "ResolveReviewThread");
    assert_eq!(resolve.len(), 1, "one request");
    assert_eq!(
        resolve[0]["variables"],
        json!({ "id": OUTDATED }),
        "body exact"
    );
    assert!(
        resolve[0]["query"]
            .as_str()
            .is_some_and(|query| query.contains("resolveReviewThread(input: { threadId: $id })"))
    );
    assert_eq!(
        bounds(&outdated, cx).size.height,
        metrics::ROW_HEIGHT,
        "confirmed"
    );

    // Open the resolved thread (its header), then Unresolve it.
    click(&format!("thread-{RESOLVED}"), cx);
    click_now("thread-unresolve", cx);
    assert!(
        opened.threads.read_with(cx, |threads, _| threads
            .thread(RESOLVED)
            .is_some_and(|t| !t.resolved)),
        "unresolved at once"
    );
    cx.run_until_parked();
    let unresolve = sent(&opened.transport, "UnresolveReviewThread");
    assert_eq!(unresolve.len(), 1);
    assert_eq!(
        unresolve[0]["variables"],
        json!({ "id": RESOLVED }),
        "body exact"
    );
    assert!(
        unresolve[0]["query"]
            .as_str()
            .is_some_and(|query| query.contains("unresolveReviewThread(input: { threadId: $id })"))
    );
    assert_eq!(opened.transport.unmatched(), Vec::<String>::new());
}

#[gpui::test]
fn a_hidden_comment_is_one_line_and_hide_spam_collapses_one(cx: &mut TestAppContext) {
    let after = vec![mutation(
        "MinimizeComment",
        json!({ "id": HUBOT_COMMENT, "classifier": "SPAM" }),
        200,
        json!({ "minimizeComment": { "minimizedComment":
                { "isMinimized": true, "minimizedReason": "SPAM" } } }),
    )];
    let mut after = after;
    after.extend(thread_pages_with(|nodes| {
        if nodes[0]["id"] == FIRST {
            nodes[0]["comments"]["nodes"][0]["isMinimized"] = true.into();
            nodes[0]["comments"]["nodes"][0]["minimizedReason"] = "SPAM".into();
        }
    }));
    let (opened, cx) = open(&[FIRST, OUTDATED], after, cx);
    let spam = format!("thread-comment-{SPAM_REPLY}");
    let hubot = format!("thread-comment-{HUBOT_COMMENT}");
    assert_eq!(
        bounds(&spam, cx).size.height,
        metrics::ROW_HEIGHT,
        "the hidden reply is one line"
    );
    assert!(
        bounds(&hubot, cx).size.height > metrics::ROW_HEIGHT,
        "a shown comment has its body"
    );

    click(&format!("thread-more-{HUBOT_COMMENT}"), cx);
    choose("Hide…", &opened.threads, cx);
    choose("Spam", &opened.threads, cx);
    assert_eq!(
        bounds(&hubot, cx).size.height,
        metrics::ROW_HEIGHT,
        "hidden: one line with its reason"
    );
    let hide = sent(&opened.transport, "MinimizeComment");
    assert_eq!(hide.len(), 1);
    assert_eq!(
        hide[0]["variables"],
        json!({ "id": HUBOT_COMMENT, "classifier": "SPAM" }),
        "body exact"
    );
    assert_eq!(opened.transport.unmatched(), Vec::<String>::new());
}

#[gpui::test]
fn delete_asks_once_and_a_502_brings_the_comment_back(cx: &mut TestAppContext) {
    let after = vec![json!({
        "request": { "method": "POST", "url": GRAPHQL,
            "body": { "operationName": "DeleteReviewComment", "variables": { "id": OWN_REPLY } } },
        "response": { "status": 502, "body_text": "Bad Gateway" }
    })];
    let (opened, cx) = open(&[FIRST], after, cx);
    let reply = format!("thread-comment-{OWN_REPLY}");
    assert!(drawn(&reply, cx).is_some());

    click(&format!("thread-more-{OWN_REPLY}"), cx);
    choose("Delete", &opened.threads, cx);
    assert!(drawn("thread-delete-question", cx).is_some(), "asks first");
    assert!(drawn(&reply, cx).is_some(), "nothing gone while it asks");
    assert_eq!(
        sent(&opened.transport, "DeleteReviewComment"),
        [] as [Value; 0]
    );
    // Cancel closes the question and deletes nothing.
    click("thread-delete-cancel", cx);
    assert!(drawn("thread-delete-question", cx).is_none());
    assert!(drawn(&reply, cx).is_some(), "kept");
    assert_eq!(
        sent(&opened.transport, "DeleteReviewComment"),
        [] as [Value; 0]
    );
    click(&format!("thread-more-{OWN_REPLY}"), cx);
    choose("Delete", &opened.threads, cx);

    click_now("thread-delete-confirm", cx);
    assert!(
        drawn(&reply, cx).is_none(),
        "gone in the frame of the click"
    );
    assert!(drawn("thread-delete-question", cx).is_none(), "asked once");
    cx.run_until_parked();
    redraw(cx);
    assert_eq!(
        comment_ids(&opened.threads, FIRST, cx),
        [HUBOT_COMMENT, OWN_REPLY],
        "back where it was"
    );
    assert!(drawn(&reply, cx).is_some(), "drawn again");
    assert!(
        drawn("thread-error", cx).is_some(),
        "with GitHub's refusal under the thread"
    );
    assert_eq!(sent(&opened.transport, "DeleteReviewComment").len(), 1);
    assert_eq!(opened.transport.unmatched(), Vec::<String>::new());
}

fn actor(login: &str) -> Actor {
    Actor {
        login: login.to_owned(),
        avatar_url: String::new(),
        is_bot: false,
    }
}

fn comment(id: &str) -> TimelineItem {
    TimelineItem::Comment(issue_comment(id))
}

fn issue_comment(id: &str) -> Comment {
    Comment {
        id: id.to_owned(),
        database_id: None,
        author: Some(actor("monalisa")),
        body: format!("Comment {id}, a line of text."),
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

fn review_comment(id: &str) -> ReviewComment {
    ReviewComment {
        id: id.to_owned(),
        author: Some(actor("hubot")),
        body: "Nit.".to_owned(),
        body_html: String::new(),
        created_at: Utc.with_ymd_and_hms(2026, 12, 1, 9, 30, 0).unwrap(),
        path: "src/backoff.rs".to_owned(),
        line: Some(12),
        original_line: Some(12),
        start_line: None,
        original_start_line: None,
        diff_hunk: String::new(),
        outdated: false,
        url: String::new(),
        is_reply: false,
    }
}

fn review(id: &str, comments: &[String], count: u64) -> TimelineItem {
    TimelineItem::Review(Review {
        id: id.to_owned(),
        author: Some(actor("hubot")),
        state: ReviewState::Commented,
        body: String::new(),
        body_html: String::new(),
        at: Utc.with_ymd_and_hms(2026, 12, 1, 9, 30, 0).unwrap(),
        url: String::new(),
        reactions: Vec::new(),
        comments: comments.iter().map(|id| review_comment(id)).collect(),
        comment_count: count,
        commit: None,
    })
}

/// A timeline inside a `PullRequestDetail` key context that walks its threads on
/// `review::NextThread` and `review::PreviousThread`, as the pull request page does.
struct PullHost {
    timeline: Entity<Timeline>,
    focus: FocusHandle,
    walked: Vec<Option<String>>,
}

impl Render for PullHost {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        div()
            .key_context("PullRequestDetail")
            .track_focus(&self.focus)
            .size_full()
            .on_action(cx.listener(|this, _: &NextThread, _, cx| {
                let id = this
                    .timeline
                    .update(cx, |timeline, cx| timeline.walk_threads(true, cx));
                this.walked.push(id);
            }))
            .on_action(cx.listener(|this, _: &PreviousThread, _, cx| {
                let id = this
                    .timeline
                    .update(cx, |timeline, cx| timeline.walk_threads(false, cx));
                this.walked.push(id);
            }))
            .child(self.timeline.clone())
    }
}

#[gpui::test]
fn n_and_shift_n_pressed_walk_the_threads_each_in_one_frame(cx: &mut TestAppContext) {
    let (_app, _transport, cx) = signed_in(thread_pages(), Vec::new(), cx);
    let filler = |from: usize| (from..from + 40).map(|index| comment(&format!("IC_{index}")));
    let mut items: Vec<TimelineItem> = filler(0).collect();
    items.push(review(
        "PRR_1",
        &[HUBOT_COMMENT.into(), OWN_REPLY.into()],
        2,
    ));
    items.extend(filler(100));
    items.push(review(
        "PRR_2",
        &["PRRC_kwDOAAABmc000003".into(), SPAM_REPLY.into()],
        2,
    ));
    items.extend(filler(200));
    let (host, cx) = cx.add_window_view(|window, cx| {
        let threads = cx.new(|cx| ReviewThreads::new(repo(), 1347, window, cx));
        let timeline = cx.new(|cx| {
            let mut timeline = Timeline::new(repo(), window, cx);
            timeline.set_threads(Some(threads), cx);
            timeline
        });
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        PullHost {
            timeline,
            focus,
            walked: Vec::new(),
        }
    });
    cx.simulate_resize(size(px(1280.), px(800.)));
    let timeline = host.read_with(cx, |host, _| host.timeline.clone());
    let threads = timeline
        .read_with(cx, |timeline, _| timeline.threads().cloned())
        .expect("the timeline has the threads");
    threads.update(cx, |threads, cx| threads.set_shown(true, cx));
    timeline.update(cx, |timeline, cx| {
        timeline.set_content(issue_comment("PR_1"), TimelineItems::owned(items), cx);
    });
    cx.run_until_parked();
    redraw(cx);
    assert!(
        drawn(&format!("thread-{FIRST}"), cx).is_none(),
        "the first thread is far below"
    );

    let on_screen = |id: &str, cx: &mut VisualTestContext| {
        drawn(&format!("thread-{id}"), cx)
            .is_some_and(|thread| thread.top() >= px(0.) && thread.top() < px(800.))
    };
    // No redraw between the key and the check: what the key's own frame drew is what shows.
    cx.simulate_keystrokes("n");
    assert!(
        on_screen(FIRST, cx),
        "`n` shows the first thread in its frame"
    );
    cx.simulate_keystrokes("n");
    assert!(on_screen(OUTDATED, cx), "`n` again shows the next one");
    cx.simulate_keystrokes("shift-n");
    assert!(on_screen(FIRST, cx), "`Shift+N` goes back");
    assert_eq!(
        host.read_with(cx, |host, _| host.walked.clone()),
        [
            Some(FIRST.to_owned()),
            Some(OUTDATED.to_owned()),
            Some(FIRST.to_owned())
        ]
    );
}

/// The threads cost requests only through the conversation: a follow that arrives before
/// the cache was read is kept and then reads them once, and later follows read them again
/// only for a conversation newer than they are. Nothing polls.
#[gpui::test]
fn the_threads_follow_the_conversation_and_ask_only_when_it_is_newer(cx: &mut TestAppContext) {
    let (_app, transport, cx) = signed_in(thread_pages(), thread_pages(), cx);
    // Asked before the (empty) cache was read: kept, then the threads are read, both pages.
    let (host, cx) = cx.add_window_view(|window, cx| {
        let threads = cx.new(|cx| {
            let mut threads = ReviewThreads::new(repo(), 1347, window, cx);
            assert!(!threads.loaded(), "the cache is read in the background");
            threads.follow_conversation(None, cx);
            threads
        });
        ThreadsHost {
            threads,
            shown: Vec::new(),
        }
    });
    let threads = host.read_with(cx, |host, _| host.threads.clone());
    let read = |cx: &mut VisualTestContext| {
        cx.run_until_parked();
        sent(&transport, "ReviewThreads").len()
    };
    assert_eq!(read(cx), 2, "the kept follow read the threads");
    assert!(
        threads.read_with(cx, |threads, _| threads.thread(FIRST).is_some()),
        "and they are here"
    );
    // A conversation read before the threads, or at an unknown time, asks for nothing.
    threads.update(cx, |threads, cx| {
        threads.follow_conversation(Some(chrono::DateTime::UNIX_EPOCH), cx);
        threads.follow_conversation(None, cx);
    });
    assert_eq!(read(cx), 2, "the threads are newer than that conversation");
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(3_600));
    assert_eq!(read(cx), 2, "nothing polls");
    // A conversation read after them (its probe saw a change) reads them again.
    let later = Utc.with_ymd_and_hms(2100, 1, 1, 0, 0, 0).unwrap();
    threads.update(cx, |threads, cx| {
        threads.follow_conversation(Some(later), cx);
    });
    assert_eq!(read(cx), 4, "a newer conversation reads the threads again");
}

/// A bare timeline in a window `height` tall.
struct TimelineHost {
    timeline: Entity<Timeline>,
}

impl Render for TimelineHost {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        div().size_full().child(self.timeline.clone())
    }
}

#[gpui::test]
fn a_review_with_45_comments_shows_45_and_more_only_when_github_listed_fewer(
    cx: &mut TestAppContext,
) {
    cx.update(|cx| crate::support::init_app(None, cx));
    let (host, cx) = cx.add_window_view(|window, cx| TimelineHost {
        timeline: cx.new(|cx| Timeline::new(repo(), window, cx)),
    });
    cx.simulate_resize(size(px(1280.), px(8000.)));
    let ids = |review: &str| -> Vec<String> {
        (0..45).map(|index| format!("{review}_C{index}")).collect()
    };
    let all = ids("PRR_ALL");
    let capped = ids("PRR_CAP");
    let timeline = host.read_with(cx, |host, _| host.timeline.clone());
    timeline.update(cx, |timeline, cx| {
        timeline.set_content(
            issue_comment("PR_1"),
            TimelineItems::owned(vec![
                review("PRR_ALL", &all, 45),
                review("PRR_CAP", &capped, 50),
            ]),
            cx,
        );
    });
    cx.run_until_parked();
    redraw(cx);
    for id in all.iter().chain(&capped) {
        assert!(
            drawn(&format!("review-comment-{id}"), cx).is_some(),
            "`{id}` is drawn"
        );
    }
    assert!(
        drawn("review-more-PRR_ALL", cx).is_none(),
        "every comment is here: no hint"
    );
    assert!(
        drawn("review-more-PRR_CAP", cx).is_some(),
        "GitHub listed 45 of 50: the hint names the 5 on its page"
    );
}

/// For thread replies: the reply field built by `reply_composers` keeps its unsent text
/// under the thread, and a sent reply goes to the page's handler with its thread.
#[gpui::test]
fn a_reply_keeps_its_draft_under_the_thread_and_sends_to_the_page(cx: &mut TestAppContext) {
    let (opened, cx) = open(&[FIRST], Vec::new(), cx);
    let replies: Rc<RefCell<Vec<(String, String)>>> = Rc::default();
    let sent_replies = replies.clone();
    let send: ReplySend = Rc::new(move |thread, body, _, _| {
        sent_replies.borrow_mut().push((thread.to_owned(), body));
    });
    opened.threads.update(cx, |threads, cx| {
        threads.set_reply_field(Some(reply_composers(repo(), 1347, send)), cx);
    });
    redraw(cx);
    click("thread-reply", cx);
    cx.simulate_input("Capped at a second now.");
    cx.run_until_parked();
    let key = DraftKey::GitHub(GitHubDraftKey {
        account: AccountKey {
            host: "github.com".into(),
            login: "ada".into(),
        },
        repo: repo(),
        item: DraftItem::Pull(1347),
        slot: DraftSlot::Reply(FIRST.to_owned()),
    });
    assert_eq!(
        app_state(cx, |state, cx| state.drafts.read(cx).get(&key).cloned()),
        Some(Draft::Text {
            body: "Capped at a second now.".into()
        }),
        "kept under the thread"
    );
    redraw(cx);
    click("composer-comment", cx);
    assert_eq!(
        replies.borrow().as_slice(),
        [(FIRST.to_owned(), "Capped at a second now.".to_owned())]
    );
}

/// The file at the head, 14 lines.
const FILE: &str = "// line 1\n// line 2\n// line 3\n// line 4\n// line 5\n// line 6\n// line 7\n// line 8\n// line 9\n// line 10\n// line 11\n// line 12\n// line 13\n// line 14\n";
/// [`FILE`] with line 12 replaced by `    capped(jitter)`, base64 (as `createCommitOnBranch`
/// takes file contents).
const APPLIED: &str = "Ly8gbGluZSAxCi8vIGxpbmUgMgovLyBsaW5lIDMKLy8gbGluZSA0Ci8vIGxpbmUgNQovLyBsaW5lIDYKLy8gbGluZSA3Ci8vIGxpbmUgOAovLyBsaW5lIDkKLy8gbGluZSAxMAovLyBsaW5lIDExCiAgICBjYXBwZWQoaml0dGVyKQovLyBsaW5lIDEzCi8vIGxpbmUgMTQK";
const HEAD: &str = "6dcb09b5b57875f334f61aebed695e2e4193db5e";

/// In a thread: hubot's comment holds one suggestion for line 12; with the head set,
/// "Apply suggestion" reads "Applying…" in the frame of the click, commits on GitHub (no
/// local checkout of the branch) with the exact `createCommitOnBranch` input, then reads
/// "Applied".
#[gpui::test]
fn apply_suggestion_commits_the_lines_on_the_head_with_the_reviewer_as_co_author(
    cx: &mut TestAppContext,
) {
    let pages = thread_pages_with(|nodes| {
        if nodes[0]["id"] == FIRST {
            nodes[0]["comments"]["nodes"][0]["body"] =
                "Cap it:\n```suggestion\n    capped(jitter)\n```".into();
        }
    });
    let after = vec![
        json!({
            "request": { "method": "GET",
                "url": format!("https://api.github.com/repos/octocat/Hello-World/contents/src/backoff.rs?ref={HEAD}"),
                "headers": { "accept": "application/vnd.github.raw+json" } },
            "response": { "status": 200, "body_text": FILE }
        }),
        mutation(
            "CreateCommitOnBranch",
            json!({ "input": {
                "branch": { "repositoryNameWithOwner": "octocat/Hello-World",
                    "branchName": "feature/backoff" },
                "expectedHeadOid": HEAD,
                "message": { "headline": "Apply suggestions from code review",
                    "body": "Co-authored-by: hubot <1+hubot@users.noreply.github.com>" },
                "fileChanges": { "additions": [{ "path": "src/backoff.rs", "contents": APPLIED }] }
            } }),
            200,
            json!({ "createCommitOnBranch":
                { "commit": { "oid": "7638417db6d59f3c431d3e1f261cc637155684cd" } } }),
        ),
    ];
    let (opened, cx) = open_with(pages, &[FIRST], after, cx);
    let apply = format!("thread-apply-{HUBOT_COMMENT}");
    assert!(drawn(&apply, cx).is_none(), "no head yet, no button");
    opened.threads.update(cx, |threads, cx| {
        let head = PullHead {
            repo: repo(),
            branch: "feature/backoff".to_owned(),
            oid: HEAD.parse().unwrap(),
        };
        threads.set_head(Some(head), None, cx);
    });
    redraw(cx);
    assert!(
        drawn(&format!("thread-apply-{OWN_REPLY}"), cx).is_none(),
        "only on a suggestion"
    );
    let state = |cx: &mut VisualTestContext| {
        opened
            .threads
            .read_with(cx, |threads, _| threads.suggestion_state(HUBOT_COMMENT))
    };
    assert_eq!(state(cx), Some(SuggestionState::Ready));
    click_now(&apply, cx);
    assert_eq!(
        state(cx),
        Some(SuggestionState::Applying),
        "in the frame of the click"
    );
    cx.run_until_parked();
    redraw(cx);
    assert_eq!(state(cx), Some(SuggestionState::Applied));
    assert!(drawn("thread-error", cx).is_none());
    let commit = sent(&opened.transport, "CreateCommitOnBranch");
    assert_eq!(commit.len(), 1, "one commit");
    assert_eq!(
        commit[0]["variables"]["input"]["fileChanges"],
        json!({ "additions": [{ "path": "src/backoff.rs", "contents": APPLIED }] }),
        "the file with line 12 replaced, exact"
    );
    assert_eq!(opened.transport.unmatched(), Vec::<String>::new());
}
