//! The pull request detail over the full app: `OpenPullRequest` shows the conversation, the
//! commits and the checks (Alt+1…3) of any repository's pull request in the Pull requests
//! screen, and Esc goes back to the list; a comment shows at once and goes back into the
//! composer when GitHub refuses it; "Close with comment" comments, then closes; a task
//! checkbox sends the body with one character changed; the sidebar's pickers send the
//! documented requests and the draft switch goes through GraphQL; a locked draft from a
//! deleted fork disables the composer with its reason, names no head and still lays out
//! only the rows near the viewport of its 300 items; an image on another host in a comment
//! loads through GitHub's image proxy, never from its own host; and a pull request that is
//! not there says so.
//!
//! GitHub answers are lycoris-github's replay fixtures (`pull_conversation.json`,
//! `pull_conversation_long.json`, `pull_commits.json`, each with its `source`), plus the
//! writes of <https://docs.github.com/en/rest/issues/comments#create-an-issue-comment>,
//! <https://docs.github.com/en/rest/pulls/pulls#update-a-pull-request>,
//! <https://docs.github.com/en/rest/issues/labels#add-labels-to-an-issue>,
//! <https://docs.github.com/en/rest/issues/labels#list-labels-for-a-repository> and
//! <https://docs.github.com/en/graphql/reference/mutations#convertpullrequesttodraft>.
//! Nothing goes to the network.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext};
use lycoris_app::Screen;
use lycoris_app::conversation::Timeline;
use lycoris_app::pull_request_list::{DetailTab, PullRequestDetail, PullRequestsScreen};
use lycoris_app::pull_requests::OpenPullRequest;
use lycoris_git::RemoteRepo;
use lycoris_github::{ReplayTransport, ReviewState};
use serde_json::{Value, json};

use crate::pull_request_list::{REVIEW_SEARCH, open_page, probe, probe_unchanged, search, widgets};
use crate::pull_requests::{
    commit_statuses, exchange, get, graphql, repository, review_thread_pages,
};
use crate::repositories::{open_app, sign_in, viewer};
use crate::support::{TestApp, app_state};

const CONVERSATION: &str =
    include_str!("../../../lycoris-github/tests/fixtures/pull_conversation.json");
const LONG: &str =
    include_str!("../../../lycoris-github/tests/fixtures/pull_conversation_long.json");
const COMMITS: &str = include_str!("../../../lycoris-github/tests/fixtures/pull_commits.json");

/// The pull request of the fixtures: octocat/Hello-World #1347, not the open repository.
const NUMBER: u64 = 1347;
const PULL: &str = "https://api.github.com/repos/octocat/Hello-World/pulls/1347";
const COMMENTS: &str = "https://api.github.com/repos/octocat/Hello-World/issues/1347/comments";
const LABELS: &str = "https://api.github.com/repos/octocat/Hello-World/issues/1347/labels";
/// The description's node id, which scopes its Markdown's selectors.
const DESCRIPTION: &str = "PR_kwDOAAABmc5xyz01";

// ---------------------------------------------------------------------------------------
// Fixtures

fn hello_world() -> RemoteRepo {
    RemoteRepo {
        host: "github.com".to_owned(),
        owner: "octocat".to_owned(),
        name: "Hello-World".to_owned(),
    }
}

/// The exchanges of a lycoris-github fixture file, `edit` applied to each.
fn fixture(file: &str, edit: impl Fn(&mut Value)) -> Vec<String> {
    let scenario: Value = serde_json::from_str(file).unwrap();
    scenario["exchanges"]
        .as_array()
        .unwrap()
        .iter()
        .map(|exchange| {
            let mut exchange = exchange.clone();
            edit(&mut exchange);
            exchange.to_string()
        })
        .collect()
}

/// The REST probe the detail sends before reading the conversation
/// (<https://docs.github.com/en/rest/pulls/pulls#get-a-pull-request>), without a validator.
fn probe_pull() -> String {
    get(
        PULL,
        json!({ "number": NUMBER, "state": "open", "updated_at": "2026-12-04T09:30:00Z" }),
    )
}

/// The pull request's validator in [`probe_pull_tagged`] and [`probe_pull_unchanged`].
const PULL_ETAG: &str = "W/\"pull-1347\"";

/// The probe answered with [`PULL_ETAG`], so the next check is conditional.
fn probe_pull_tagged() -> String {
    let mut answer: Value = serde_json::from_str(&probe_pull()).unwrap();
    answer["response"]["headers"] = json!({ "etag": PULL_ETAG });
    answer.to_string()
}

/// The probe sent again with [`PULL_ETAG`]: nothing changed (304, free of rate limit).
fn probe_pull_unchanged() -> String {
    let mut answer = json!({ "response": { "status": 304, "headers": { "etag": PULL_ETAG } } });
    answer["request"] =
        json!({ "method": "GET", "url": PULL, "headers": { "if-none-match": PULL_ETAG } });
    answer.to_string()
}

/// The probe, then the pull request and its timeline as `pull_conversation.json` answers
/// them, and the review threads its inline comments make the detail read.
pub(crate) fn conversation() -> Vec<String> {
    let mut exchanges = vec![probe_pull()];
    exchanges.extend(fixture(CONVERSATION, |_| {}));
    exchanges.extend(review_thread_pages());
    exchanges
}

/// The probe and the conversation with `edit` applied to the pull request's GraphQL object,
/// and the review threads.
pub(crate) fn conversation_with(edit: impl Fn(&mut Value)) -> Vec<String> {
    let mut exchanges = vec![probe_pull()];
    exchanges.extend(fixture(CONVERSATION, |exchange| {
        if exchange["request"]["body"]["operationName"] == "PullDetail" {
            edit(&mut exchange["response"]["body"]["data"]["repository"]["pullRequest"]);
        }
    }));
    exchanges.extend(review_thread_pages());
    exchanges
}

/// What opening the Pull requests screen over ada/widgets asks for its own list, and the
/// Inbox's first poll after signing in
/// (<https://docs.github.com/en/rest/activity/notifications#list-notifications-for-the-authenticated-user>).
fn list() -> Vec<String> {
    vec![
        get(
            "https://api.github.com/notifications?all=true&is_done=false&per_page=50",
            json!([]),
        ),
        repository(),
        probe(),
        open_page(Vec::new(), 0, None, None),
        search(REVIEW_SEARCH, Vec::new()),
    ]
}

/// The app over ada/widgets, signed in, serving the list and `rest`.
pub(crate) fn signed_in(
    rest: Vec<String>,
    cx: &mut TestAppContext,
) -> (TestApp, Arc<ReplayTransport>, &mut VisualTestContext) {
    let mut all = vec![viewer()];
    all.extend(list());
    all.extend(rest);
    let (app, transport, cx) = open_app(Some(widgets()), &all, None, cx);
    sign_in(cx);
    cx.run_until_parked();
    (app, transport, cx)
}

/// The app over ada/widgets, signed in, serving the Inbox's first poll and `rest`: for a test
/// that never shows the Pull requests screen (it drives a detail's parts directly), so its
/// list is not asked for.
pub(crate) fn signed_in_elsewhere(
    rest: Vec<String>,
    cx: &mut TestAppContext,
) -> (TestApp, Arc<ReplayTransport>, &mut VisualTestContext) {
    let mut all = vec![viewer()];
    all.extend(list().into_iter().take(1));
    all.extend(rest);
    let (app, transport, cx) = open_app(Some(widgets()), &all, None, cx);
    sign_in(cx);
    cx.run_until_parked();
    (app, transport, cx)
}

// ---------------------------------------------------------------------------------------
// Helpers

fn redraw(cx: &mut VisualTestContext) {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

fn drawn(selector: &'static str, cx: &mut VisualTestContext) -> bool {
    redraw(cx);
    cx.debug_bounds(selector).is_some()
}

fn click(selector: &str, cx: &mut VisualTestContext) {
    redraw(cx);
    let selector: &'static str = Box::leak(selector.to_owned().into_boxed_str());
    let bounds = cx.debug_bounds(selector);
    assert!(bounds.is_some(), "`{selector}` is drawn");
    if let Some(bounds) = bounds {
        cx.simulate_click(bounds.center(), Modifiers::none());
        cx.run_until_parked();
    }
}

fn press(keys: &str, cx: &mut VisualTestContext) {
    cx.simulate_keystrokes(keys);
    redraw(cx);
}

/// Opens #1347 the way the list, the Inbox and the indicator do.
pub(crate) fn open(cx: &mut VisualTestContext) {
    cx.update(|window, cx| {
        window.dispatch_action(
            Box::new(OpenPullRequest {
                repo: hello_world(),
                number: NUMBER,
            }),
            cx,
        );
    });
    redraw(cx);
}

fn screen(app: &TestApp, cx: &mut VisualTestContext) -> Entity<PullRequestsScreen> {
    app.shell.read_with(cx, |shell, _| {
        shell
            .screen_view(Screen::PullRequests)
            .and_then(|view| view.downcast::<PullRequestsScreen>().ok())
            .expect("the Pull requests screen was built")
    })
}

fn detail(app: &TestApp, cx: &mut VisualTestContext) -> Option<Entity<PullRequestDetail>> {
    let screen = screen(app, cx);
    screen.read_with(cx, |screen, _| screen.detail().cloned())
}

fn shown(app: &TestApp, cx: &mut VisualTestContext) -> Entity<PullRequestDetail> {
    detail(app, cx).expect("the detail is shown")
}

/// Scrolls to the composer at the end of the timeline, types `text` into it and focuses it.
fn write_comment(app: &TestApp, text: &str, cx: &mut VisualTestContext) {
    let timeline = shown(app, cx).read_with(cx, |detail, _| detail.timeline().clone());
    timeline.update(cx, Timeline::scroll_to_end);
    redraw(cx);
    let composer = shown(app, cx).read_with(cx, |detail, _| detail.composer().clone());
    composer.update(cx, |composer, cx| composer.restore(text, cx));
    cx.update(|window, cx| {
        let focus = gpui::Focusable::focus_handle(composer.read(cx), cx);
        focus.focus(window, cx);
    });
    redraw(cx);
}

fn composer_text(app: &TestApp, cx: &mut VisualTestContext) -> String {
    let composer = shown(app, cx).read_with(cx, |detail, _| detail.composer().clone());
    composer.read_with(cx, |composer, cx| composer.text(cx).to_owned())
}

/// The bodies of the comments the timeline shows.
fn comment_bodies(app: &TestApp, cx: &mut VisualTestContext) -> Vec<String> {
    shown(app, cx).read_with(cx, |detail, cx| {
        detail
            .conversation(cx)
            .map_or_else(Vec::new, |conversation| {
                conversation
                    .timeline
                    .iter()
                    .filter_map(|item| match item {
                        lycoris_github::TimelineItem::Comment(comment) => {
                            Some(comment.body.clone())
                        }
                        _ => None,
                    })
                    .collect()
            })
    })
}

/// Records the comment bodies the timeline shows each time the detail changes.
fn record_comments(app: &TestApp, cx: &mut VisualTestContext) -> Rc<RefCell<Vec<Vec<String>>>> {
    let seen = Rc::new(RefCell::new(Vec::new()));
    let sink = seen.clone();
    let detail = shown(app, cx);
    cx.update(|_, cx| {
        cx.observe(&detail, move |detail, cx| {
            let bodies = detail
                .read(cx)
                .conversation(cx)
                .map_or_else(Vec::new, |conversation| {
                    conversation
                        .timeline
                        .iter()
                        .filter_map(|item| match item {
                            lycoris_github::TimelineItem::Comment(comment) => {
                                Some(comment.body.clone())
                            }
                            _ => None,
                        })
                        .collect()
                });
            sink.borrow_mut().push(bodies);
        })
        .detach();
    });
    seen
}

/// The `(method, url, JSON body)` of every write sent, in order.
fn writes(transport: &ReplayTransport) -> Vec<(String, String, Value)> {
    transport
        .requests()
        .iter()
        .filter(|request| request.method().as_str() != "GET")
        .map(|request| {
            let body = serde_json::from_slice(request.body_bytes()).unwrap_or(Value::Null);
            (
                request.method().as_str().to_owned(),
                request.url().as_str().to_owned(),
                body,
            )
        })
        .filter(|(_, url, body)| {
            !url.ends_with("/graphql")
                || body["query"]
                    .as_str()
                    .is_some_and(|query| query.trim_start().starts_with("mutation"))
        })
        .collect()
}

fn graphql_operations(transport: &ReplayTransport) -> Vec<String> {
    transport
        .requests()
        .iter()
        .filter(|request| request.url().path() == "/graphql")
        .filter_map(|request| serde_json::from_slice::<Value>(request.body_bytes()).ok())
        .filter_map(|body| body["operationName"].as_str().map(str::to_owned))
        .collect()
}

// ---------------------------------------------------------------------------------------
// Opening, tabs and going back

#[gpui::test]
fn a_pull_request_opens_with_its_conversation_commits_and_checks(cx: &mut TestAppContext) {
    let head = "6dcb09b5b57875f334f61aebed695e2e4193db5e";
    let checks = format!("https://api.github.com/repos/octocat/Hello-World/commits/{head}");
    let mut rest = conversation();
    rest.extend(fixture(COMMITS, |_| {}));
    rest.push(get(
        &format!("{checks}/check-runs?filter=latest&per_page=100"),
        json!({ "total_count": 0, "check_runs": [] }),
    ));
    rest.push(commit_statuses(&checks, json!([])));
    let (app, transport, cx) = signed_in(rest, cx);
    open(cx);

    assert!(drawn("pull-detail-title", cx));
    assert!(drawn("pull-detail-state", cx));
    assert!(
        drawn("pull-detail-diffstat", cx),
        "5 files +14 −6 by the branch line"
    );
    assert!(
        drawn("timeline-row-0", cx),
        "the first timeline row is laid out"
    );
    assert!(drawn("pull-sidebar", cx));
    assert_eq!(
        shown(&app, cx).read_with(cx, |detail, _| detail.tab()),
        DetailTab::Conversation
    );
    // The status bar has the detail's hints, not the list's count.
    assert!(drawn("status-hint-Back", cx));
    assert!(drawn("status-hint-Comment", cx));
    assert!(!drawn("pull-requests-summary", cx));
    assert!(!drawn("status-hint-Check out", cx));

    press("alt-2", cx);
    assert_eq!(
        shown(&app, cx).read_with(cx, |detail, _| detail.tab()),
        DetailTab::Commits
    );
    assert!(drawn("pull-commit-0", cx), "the commits are listed");
    assert!(
        drawn("pull-commit-diffstat-0", cx),
        "each with its line counts"
    );

    press("alt-3", cx);
    assert_eq!(
        shown(&app, cx).read_with(cx, |detail, _| detail.tab()),
        DetailTab::Checks
    );
    assert!(drawn("pull-checks", cx));

    press("alt-1", cx);
    assert!(drawn("timeline-row-0", cx));

    press("escape", cx);
    assert!(detail(&app, cx).is_none(), "Esc goes back to the list");
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

#[gpui::test]
fn a_pull_request_that_is_not_there_says_so(cx: &mut TestAppContext) {
    let missing = exchange(
        json!({ "method": "GET", "url": PULL }),
        404,
        json!({ "message": "Not Found",
                "documentation_url": "https://docs.github.com/rest/pulls/pulls#get-a-pull-request" }),
    );
    let (_app, transport, cx) = signed_in(vec![missing], cx);
    open(cx);
    assert!(drawn("pull-detail-problem", cx));
    assert!(!drawn("composer-comment", cx));
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

// ---------------------------------------------------------------------------------------
// The composer

#[gpui::test]
fn a_comment_shows_at_once_and_returns_to_the_composer_when_github_refuses_it(
    cx: &mut TestAppContext,
) {
    let mut rest = conversation();
    rest.push(exchange(
        json!({ "method": "POST", "url": COMMENTS, "body": { "body": "Capped at a minute." } }),
        422,
        json!({ "message": "Validation Failed", "errors": [] }),
    ));
    let (app, transport, cx) = signed_in(rest, cx);
    open(cx);
    let seen = record_comments(&app, cx);
    write_comment(&app, "Capped at a minute.", cx);
    press("ctrl-enter", cx);

    assert!(
        seen.borrow()
            .iter()
            .any(|bodies| bodies.contains(&"Capped at a minute.".to_owned())),
        "the comment was drawn before GitHub answered"
    );

    assert_eq!(
        writes(&transport),
        [(
            "POST".to_owned(),
            COMMENTS.to_owned(),
            json!({ "body": "Capped at a minute." })
        )]
    );
    assert!(
        !comment_bodies(&app, cx).contains(&"Capped at a minute.".to_owned()),
        "the refused comment was rolled back"
    );
    assert_eq!(
        composer_text(&app, cx),
        "Capped at a minute.",
        "the text is back in the composer"
    );
    assert!(drawn("pull-detail-error", cx));
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

#[gpui::test]
fn a_comment_goes_out_and_the_composer_clears(cx: &mut TestAppContext) {
    let mut rest = conversation();
    rest.push(exchange(
        json!({ "method": "POST", "url": COMMENTS, "body": { "body": "On it." } }),
        201,
        json!({ "id": 1_000_009, "node_id": "IC_kwDOAAABmc000009", "body": "On it." }),
    ));
    // The write refreshes the conversation.
    rest.extend(conversation());
    let (app, transport, cx) = signed_in(rest, cx);
    open(cx);
    write_comment(&app, "On it.", cx);
    click("composer-comment", cx);

    assert_eq!(composer_text(&app, cx), "", "the composer cleared itself");
    assert_eq!(
        writes(&transport),
        [(
            "POST".to_owned(),
            COMMENTS.to_owned(),
            json!({ "body": "On it." })
        )]
    );
    assert!(!drawn("pull-detail-error", cx));
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

/// GitHub answers a comment with a server error (it may have been posted), and fails the
/// timeline of the read that looks for it too. That read is tried again two seconds later
/// without a word on screen; until it answers nothing is known, and the text stays held.
/// Before, the failed read handed the text back at once with no warning, to be sent twice.
#[gpui::test]
fn a_comment_without_a_clear_answer_waits_for_a_read_tried_again(cx: &mut TestAppContext) {
    let mut rest = conversation();
    rest.push(exchange(
        json!({ "method": "POST", "url": COMMENTS, "body": { "body": "On it." } }),
        502,
        json!({ "message": "Server Error" }),
    ));
    // The read that looks for the comment: the header answers, the timeline does not.
    rest.push(probe_pull());
    rest.extend(fixture(CONVERSATION, |exchange| {
        if exchange["request"]["body"]["operationName"] == "PullTimeline" {
            exchange["response"] =
                json!({ "status": 502, "body_text": "<html>Bad Gateway</html>" });
        }
    }));
    // Tried again: the conversation as it was, without the comment.
    let again = conversation();
    let still_to_come = again.len();
    rest.extend(again);
    let (app, transport, cx) = signed_in(rest, cx);
    open(cx);
    write_comment(&app, "On it.", cx);
    click("composer-comment", cx);
    assert_eq!(
        transport.unused().len(),
        still_to_come,
        "the read failed once; the next try is still to come"
    );
    assert_eq!(
        composer_text(&app, cx),
        "",
        "nothing is known yet: the text stays held"
    );

    cx.executor()
        .advance_clock(lycoris_state::UNAVAILABLE_RETRIES[0]);
    cx.run_until_parked();
    assert_eq!(transport.unused(), Vec::<String>::new(), "read again");
    assert_eq!(
        composer_text(&app, cx),
        "On it.",
        "a read that answered does not show it: the text comes back"
    );
    assert_eq!(writes(&transport).len(), 1, "sent once");
}

#[gpui::test]
fn close_with_comment_comments_first_then_closes(cx: &mut TestAppContext) {
    let mut rest = conversation();
    rest.push(exchange(
        json!({ "method": "POST", "url": COMMENTS, "body": { "body": "Superseded by #1350." } }),
        201,
        json!({ "id": 1_000_010, "node_id": "IC_kwDOAAABmc000010" }),
    ));
    rest.extend(conversation());
    rest.push(exchange(
        json!({ "method": "PATCH", "url": PULL, "body": { "state": "closed" } }),
        200,
        json!({ "number": NUMBER, "state": "closed" }),
    ));
    rest.extend(conversation());
    let (app, transport, cx) = signed_in(rest, cx);
    open(cx);
    write_comment(&app, "Superseded by #1350.", cx);
    click("composer-action-0", cx);

    assert_eq!(
        writes(&transport),
        [
            (
                "POST".to_owned(),
                COMMENTS.to_owned(),
                json!({ "body": "Superseded by #1350." })
            ),
            (
                "PATCH".to_owned(),
                PULL.to_owned(),
                json!({ "state": "closed" })
            ),
        ]
    );
    assert_eq!(transport.unmatched(), Vec::<String>::new());
    // When the close is sent before the conversation read after the comment ends, that read is
    // dropped, and the one after the close brings the threads for both.
    let unused = transport.unused();
    let threads = "POST https://api.github.com/graphql";
    assert!(
        unused.is_empty() || unused == [threads; 2],
        "at most one read of the threads (two pages) is saved: {unused:?}"
    );
    transport.allow_unused("the threads are read once or twice, as asserted above");
    let read_after_closing = transport
        .requests()
        .into_iter()
        .skip_while(|request| request.method().as_str() != "PATCH")
        .filter(|request| request.url().path() == "/graphql")
        .filter_map(|request| serde_json::from_slice::<Value>(request.body_bytes()).ok())
        .any(|body| body["operationName"] == "ReviewThreads");
    assert!(read_after_closing, "the threads are read after the close");
}

/// The author of an open pull request from a fork has "Allow edits from maintainers" in the
/// sidebar; switching it on sends exactly that field.
#[gpui::test]
fn the_author_of_a_forks_pull_request_lets_maintainers_edit(cx: &mut TestAppContext) {
    let fork = |pull: &mut Value| {
        pull["isCrossRepository"] = true.into();
        pull["viewerDidAuthor"] = true.into();
        pull["maintainerCanModify"] = false.into();
    };
    let mut rest = conversation_with(fork);
    rest.push(exchange(
        json!({ "method": "PATCH", "url": PULL, "body": { "maintainer_can_modify": true } }),
        200,
        json!({ "number": NUMBER, "maintainer_can_modify": true }),
    ));
    rest.extend(conversation_with(|pull: &mut Value| {
        fork(pull);
        pull["maintainerCanModify"] = true.into();
    }));
    let (_app, transport, cx) = signed_in(rest, cx);
    open(cx);
    click("meta-maintainer-edits", cx);
    assert_eq!(
        writes(&transport),
        [(
            "PATCH".to_owned(),
            PULL.to_owned(),
            json!({ "maintainer_can_modify": true })
        )]
    );
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

#[gpui::test]
fn close_with_comment_leaves_it_open_when_github_refuses_the_comment(cx: &mut TestAppContext) {
    let mut rest = conversation();
    rest.push(exchange(
        json!({ "method": "POST", "url": COMMENTS, "body": { "body": "Superseded by #1350." } }),
        422,
        json!({ "message": "Validation Failed", "errors": [] }),
    ));
    let (app, transport, cx) = signed_in(rest, cx);
    open(cx);
    write_comment(&app, "Superseded by #1350.", cx);
    click("composer-action-0", cx);

    assert_eq!(
        writes(&transport),
        [(
            "POST".to_owned(),
            COMMENTS.to_owned(),
            json!({ "body": "Superseded by #1350." })
        )],
        "no close without the comment that explains it"
    );
    assert_eq!(composer_text(&app, cx), "Superseded by #1350.");
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

// ---------------------------------------------------------------------------------------
// Task lists and the sidebar

/// The description of `pull_conversation.json`.
const BODY: &str = "Fetches now wait for `retry-after`.\n\n- [x] Honour `retry-after`\n- [ ] Show the wait in the status bar\n\nCloses #1340";

/// `GET /repos/octocat/Hello-World/issues/1347`
/// (<https://docs.github.com/en/rest/issues/issues#get-an-issue>): the description GitHub has
/// now, which a task toggle reads right before it sends the body.
fn current_body(body: &str) -> String {
    get(
        "https://api.github.com/repos/octocat/Hello-World/issues/1347",
        json!({ "number": NUMBER, "body": body }),
    )
}

/// Clicks the description's "Show the wait in the status bar" checkbox.
fn tick_show_the_wait(cx: &mut VisualTestContext) {
    let offset = BODY.find("- [ ] Show").unwrap() + 3;
    click(&format!("md-{DESCRIPTION}-task-{offset}"), cx);
}

#[gpui::test]
fn a_task_checkbox_sends_the_body_with_one_character_changed(cx: &mut TestAppContext) {
    let toggled = BODY.replacen("- [ ] Show", "- [x] Show", 1);
    let mut rest = conversation();
    rest.push(current_body(BODY));
    rest.push(exchange(
        json!({ "method": "PATCH", "url": PULL, "body": { "body": toggled } }),
        200,
        json!({ "number": NUMBER, "body": toggled }),
    ));
    rest.extend(conversation());
    let (_app, transport, cx) = signed_in(rest, cx);
    open(cx);
    tick_show_the_wait(cx);

    let sent = writes(&transport);
    assert_eq!(sent.len(), 1, "{sent:?}");
    let (method, url, sent_body) = &sent[0];
    assert_eq!((method.as_str(), url.as_str()), ("PATCH", PULL));
    let sent_body = sent_body["body"].as_str().unwrap();
    let offset = BODY.find("- [ ] Show").unwrap() + 3;
    let changed: Vec<usize> = BODY
        .bytes()
        .zip(sent_body.bytes())
        .enumerate()
        .filter(|(_, (before, after))| before != after)
        .map(|(index, _)| index)
        .collect();
    assert_eq!(sent_body.len(), BODY.len());
    assert_eq!(
        changed,
        [offset],
        "exactly the checkbox's character changed"
    );
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

#[gpui::test]
fn a_task_checkbox_keeps_an_edit_made_on_github_meanwhile(cx: &mut TestAppContext) {
    // Someone added a task and a note on GitHub after the conversation was read.
    let current = BODY.replacen("- [ ] Show", "- [ ] Log the wait\n- [ ] Show", 1)
        + "\n\nAlso fixes the CLI.";
    let sent = current.replacen("- [ ] Show", "- [x] Show", 1);
    let mut rest = conversation();
    rest.push(current_body(&current));
    rest.push(exchange(
        json!({ "method": "PATCH", "url": PULL, "body": { "body": sent } }),
        200,
        json!({ "number": NUMBER, "body": sent }),
    ));
    rest.extend(conversation());
    let (_app, transport, cx) = signed_in(rest, cx);
    open(cx);
    tick_show_the_wait(cx);

    let written = writes(&transport);
    assert_eq!(written.len(), 1, "{written:?}");
    assert_eq!(
        written[0].2["body"].as_str(),
        Some(sent.as_str()),
        "the toggle lands on the current body; the edit made on GitHub stays"
    );
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

#[gpui::test]
fn a_task_whose_line_changed_on_github_is_not_sent_and_says_so(cx: &mut TestAppContext) {
    // The task was reworded on GitHub: ticking what the user saw would tick something else.
    let current = BODY.replacen("Show the wait in the status bar", "Show the wait", 1);
    let mut rest = conversation();
    rest.push(current_body(&current));
    // The conversation is read again so the current text shows.
    rest.extend(conversation_with(|pull| pull["body"] = json!(current)));
    let (app, transport, cx) = signed_in(rest, cx);
    open(cx);
    tick_show_the_wait(cx);

    assert_eq!(writes(&transport), Vec::new(), "nothing is sent");
    assert!(drawn("pull-detail-error", cx), "the header says why");
    assert_eq!(
        shown(&app, cx).read_with(cx, |detail, _| detail.error().cloned()),
        Some("This changed on GitHub; refresh and try again.".into())
    );
    let description = shown(&app, cx).read_with(cx, |detail, cx| {
        detail
            .conversation(cx)
            .map(|conversation| conversation.pull.body.clone())
    });
    assert_eq!(description.as_deref(), Some(current.as_str()));
    assert_eq!(transport.unmatched(), Vec::<String>::new());
    assert_eq!(transport.unused(), Vec::<String>::new());
}

// ---------------------------------------------------------------------------------------
// Images

/// An image on another host, as GitHub's rendering of a comment proxies it: the address of
/// the image's own host, and Camo's address for it (a digest, then the URL in hex).
const EXTERNAL_IMAGE: &str = "https://images.example/chart.png";
const CAMO_IMAGE: &str = "https://camo.githubusercontent.com/5d1e0c7b9a2f/68747470733a2f2f696d616765732e6578616d706c652f63686172742e706e67";

/// A 4×3 PNG.
fn png() -> Vec<u8> {
    let mut bytes = Vec::new();
    image::RgbaImage::new(4, 3)
        .write_to(
            &mut std::io::Cursor::new(&mut bytes),
            image::ImageFormat::Png,
        )
        .unwrap();
    bytes
}

#[gpui::test]
fn an_image_on_another_host_loads_through_githubs_proxy_and_never_from_its_host(
    cx: &mut TestAppContext,
) {
    let mut rest = vec![probe_pull()];
    rest.extend(fixture(CONVERSATION, |exchange| {
        if exchange["request"]["body"]["operationName"] == "PullTimeline" {
            let comment = &mut exchange["response"]["body"]["data"]["repository"]["pullRequest"]
                ["timelineItems"]["nodes"][0];
            comment["body"] = json!(format!("![The chart]({EXTERNAL_IMAGE})"));
            comment["bodyHTML"] = json!(format!(
                "<p dir=\"auto\"><a target=\"_blank\" rel=\"noopener noreferrer nofollow\" \
                 href=\"{CAMO_IMAGE}\"><img src=\"{CAMO_IMAGE}\" alt=\"The chart\" \
                 data-canonical-src=\"{EXTERNAL_IMAGE}\" style=\"max-width: 100%;\"></a></p>"
            ));
        }
    }));
    rest.extend(review_thread_pages());
    // Camo answers the one ranged GET with the whole image.
    let png = png();
    rest.push(
        json!({
            "request": { "method": "GET", "url": CAMO_IMAGE },
            "response": { "status": 200, "body_bytes": png }
        })
        .to_string(),
    );
    let (_app, transport, cx) = signed_in(rest, cx);
    open(cx);
    // Drawing the comment starts the download, which lands on the background executor.
    redraw(cx);

    assert!(
        transport.unused().iter().all(|line| !line.contains("camo")),
        "the comment's image was downloaded from GitHub's proxy: {:?}",
        transport.unused()
    );
    let fetched: Vec<String> = transport
        .requests()
        .iter()
        .map(|request| format!("{} {}", request.method(), request.url()))
        .filter(|line| !line.contains("api.github.com"))
        .collect();
    assert_eq!(
        fetched,
        [format!("GET {CAMO_IMAGE}")],
        "the image comes only from GitHub's proxy"
    );
    assert!(
        transport
            .requests()
            .iter()
            .all(|request| request.url().host_str() != Some("images.example")),
        "the image's own host never learns the reader's address"
    );
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

#[gpui::test]
fn the_label_picker_adds_a_label_with_the_documented_request(cx: &mut TestAppContext) {
    let mut rest = conversation();
    rest.push(get(
        "https://api.github.com/repos/octocat/Hello-World/labels?per_page=100",
        json!([
            { "name": "bug", "color": "d73a4a", "description": "Something isn't working" },
            { "name": "network", "color": "0e8a16", "description": null },
            { "name": "ui", "color": "1d76db", "description": "The interface" }
        ]),
    ));
    rest.push(exchange(
        json!({ "method": "POST", "url": LABELS, "body": { "labels": ["ui"] } }),
        200,
        json!([{ "name": "bug" }, { "name": "network" }, { "name": "ui" }]),
    ));
    // GitHub reports the label from then on.
    rest.extend(conversation_with(|pull| {
        pull["labels"]["nodes"]
            .as_array_mut()
            .unwrap()
            .push(json!({ "name": "ui", "color": "1d76db", "description": "The interface" }));
    }));
    let (app, transport, cx) = signed_in(rest, cx);
    open(cx);
    click("meta-labels-edit", cx);
    click("label-ui", cx);

    assert_eq!(
        writes(&transport),
        [(
            "POST".to_owned(),
            LABELS.to_owned(),
            json!({ "labels": ["ui"] })
        )]
    );
    let labels = shown(&app, cx).read_with(cx, |detail, cx| {
        detail
            .conversation(cx)
            .map_or_else(Vec::new, |conversation| {
                conversation
                    .pull
                    .labels
                    .iter()
                    .map(|label| label.name.clone())
                    .collect::<Vec<_>>()
            })
    });
    assert!(labels.contains(&"ui".to_owned()), "{labels:?}");
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

/// The list of a picker follows the highlight: ↑ from the first of forty labels goes to the
/// last, which is then in view.
#[gpui::test]
fn the_label_picker_scrolls_to_the_highlighted_label(cx: &mut TestAppContext) {
    let labels: Vec<Value> = (1..=40)
        .map(|label| json!({ "name": format!("area-{label:02}"), "color": "0e8a16", "description": null }))
        .collect();
    let mut rest = conversation();
    rest.push(get(
        "https://api.github.com/repos/octocat/Hello-World/labels?per_page=100",
        json!(labels),
    ));
    let (_app, transport, cx) = signed_in(rest, cx);
    open(cx);
    click("meta-labels-edit", cx);
    let in_view = |label: &'static str, cx: &mut VisualTestContext| {
        redraw(cx);
        let list = cx.debug_bounds("picker-rows").expect("the list is drawn");
        let row = cx.debug_bounds(label).expect("the row is laid out");
        row.top() >= list.top() && row.bottom() <= list.bottom()
    };
    assert!(
        !in_view("label-area-40", cx),
        "the last label needs a scroll"
    );
    assert!(cx.debug_bounds("label-area-01-row").is_some());
    let drawn = cx.debug_bounds("label-area-40-row");
    assert!(drawn.is_none(), "a label out of view is not drawn");
    cx.simulate_keystrokes("up");
    assert!(
        in_view("label-area-40", cx),
        "the highlighted label is seen"
    );
    cx.simulate_keystrokes("down");
    assert!(!in_view("label-area-40", cx) && in_view("label-area-02", cx));
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

/// Typing in the milestone picker and pressing Enter picks the milestone typed: "No
/// milestone" is a row like the others, not one that stays first whatever was typed.
#[gpui::test]
fn enter_in_the_milestone_picker_picks_what_was_typed(cx: &mut TestAppContext) {
    let next = json!({
        "number": 5, "title": "v1.3", "due_on": null, "state": "open", "description": null
    });
    let mut rest = conversation();
    rest.push(get(
        "https://api.github.com/repos/octocat/Hello-World/milestones?state=open&sort=due_on&direction=asc&per_page=100",
        json!([
            { "number": 4, "title": "v1.2", "due_on": "2026-12-20T08:00:00Z",
              "state": "open", "description": null },
            next
        ]),
    ));
    rest.push(exchange(
        json!({
            "method": "PATCH",
            "url": "https://api.github.com/repos/octocat/Hello-World/issues/1347",
            "body": { "milestone": 5 }
        }),
        200,
        json!({ "number": 1347, "milestone": next }),
    ));
    rest.extend(conversation_with(|pull| {
        pull["milestone"] = json!({ "number": 5, "title": "v1.3", "dueOn": null });
    }));
    let (_app, transport, cx) = signed_in(rest, cx);
    open(cx);
    click("meta-milestone-edit", cx);
    assert!(drawn("milestone-none", cx) && drawn("milestone-5", cx));
    cx.simulate_input("1.3");
    redraw(cx);
    assert!(!drawn("milestone-none", cx) && !drawn("milestone-4", cx));
    cx.dispatch_action(lycoris_ui::text_actions::Confirm);
    redraw(cx);
    assert_eq!(
        writes(&transport)
            .into_iter()
            .map(|(_, _, body)| body)
            .collect::<Vec<_>>(),
        [json!({ "milestone": 5 })]
    );
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

#[gpui::test]
fn converting_to_a_draft_goes_through_graphql(cx: &mut TestAppContext) {
    let mut rest = conversation();
    rest.push(graphql(
        "ConvertPullToDraft",
        json!({ "id": DESCRIPTION }),
        json!({ "convertPullRequestToDraft": { "pullRequest": { "isDraft": true } } }),
    ));
    rest.extend(conversation());
    let (_app, transport, cx) = signed_in(rest, cx);
    open(cx);
    assert!(
        !drawn("pull-ready", cx),
        "a ready pull request is not marked ready again"
    );
    click("meta-draft", cx);

    assert!(
        graphql_operations(&transport).contains(&"ConvertPullToDraft".to_owned()),
        "{:?}",
        graphql_operations(&transport)
    );
    assert!(
        writes(&transport)
            .iter()
            .all(|(_, url, _)| url.ends_with("/graphql")),
        "no REST request: draft and ready exist only in GraphQL"
    );
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

/// The palette converts the pull request shown to a draft and marks a draft ready, as the
/// buttons do, and offers only the one that applies.
#[gpui::test]
fn the_palette_converts_to_a_draft_and_back(cx: &mut TestAppContext) {
    let write = |operation: &str, field: &str, draft: bool| {
        graphql(
            operation,
            json!({ "id": DESCRIPTION }),
            json!({ field: { "pullRequest": { "isDraft": draft } } }),
        )
    };
    let mut rest = conversation();
    rest.push(write(
        "ConvertPullToDraft",
        "convertPullRequestToDraft",
        true,
    ));
    rest.extend(conversation_with(|pull| pull["isDraft"] = json!(true)));
    rest.push(write(
        "MarkPullReady",
        "markPullRequestReadyForReview",
        false,
    ));
    rest.extend(conversation());
    let (_app, transport, cx) = signed_in(rest, cx);
    open(cx);

    press("ctrl-k", cx);
    cx.simulate_input("Convert pull request to draft");
    press("enter", cx);
    assert!(drawn("pull-ready", cx), "it is a draft now");
    press("ctrl-k", cx);
    cx.simulate_input("Mark pull request ready for review");
    press("enter", cx);
    assert!(!drawn("pull-ready", cx), "it is ready again");

    let sent = graphql_operations(&transport);
    for operation in ["ConvertPullToDraft", "MarkPullReady"] {
        assert_eq!(
            sent.iter().filter(|sent| *sent == operation).count(),
            1,
            "{sent:?}"
        );
    }
}

/// A draft offers "Ready for review" in the header and no "Convert to draft" in the metadata
/// column, never both (an open, ready one offers only the latter: see
/// `converting_to_a_draft_goes_through_graphql`).
#[gpui::test]
fn a_draft_offers_ready_for_review_but_not_convert_to_draft(cx: &mut TestAppContext) {
    let (_app, _transport, cx) =
        signed_in(conversation_with(|pull| pull["isDraft"] = json!(true)), cx);
    open(cx);
    assert!(drawn("pull-ready", cx), "the header marks it ready");
    assert!(!drawn("meta-draft", cx), "a draft is not converted again");
}

/// A review whose inline comments GitHub could not list in full (two of seven here) says how
/// many more there are, and the hint opens the review on GitHub; a review listed in full
/// has no hint.
#[gpui::test]
fn a_review_with_comments_github_did_not_list_links_the_rest(cx: &mut TestAppContext) {
    let review = "PRR_kwDOAAABmc000001";
    let mut rest = vec![probe_pull()];
    rest.extend(fixture(CONVERSATION, |exchange| {
        if exchange["request"]["body"]["operationName"] == "PullTimeline" {
            let nodes = &mut exchange["response"]["body"]["data"]["repository"]["pullRequest"]
                ["timelineItems"]["nodes"];
            assert_eq!(nodes[1]["id"], review, "the fixture's review");
            assert_eq!(nodes[1]["comments"]["nodes"].as_array().map(Vec::len), Some(2));
            nodes[1]["comments"]["totalCount"] = json!(7);
        }
    }));
    rest.extend(review_thread_pages());
    let (_app, transport, cx) = signed_in(rest, cx);
    open(cx);

    click(&format!("review-more-{review}"), cx);
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://github.com/octocat/Hello-World/pull/1347#pullrequestreview-1"),
        "the review's own page"
    );
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

#[gpui::test]
fn a_review_listed_in_full_has_no_more_hint(cx: &mut TestAppContext) {
    let (_app, _transport, cx) = signed_in(conversation(), cx);
    open(cx);
    assert!(drawn("timeline-row-1", cx), "the review is laid out");
    assert!(!drawn("review-more-PRR_kwDOAAABmc000001", cx));
}

// ---------------------------------------------------------------------------------------
// The base branch and links

/// The pull request's base, as the detail shows it.
fn base(app: &TestApp, cx: &mut VisualTestContext) -> Option<String> {
    shown(app, cx).read_with(cx, |detail, cx| {
        detail
            .conversation(cx)
            .map(|conversation| conversation.pull.base.clone())
    })
}

/// "Change base branch…" in the palette opens the picker under the base; a typed branch the
/// clone does not know (the active repository is not this pull request's) goes out on
/// Enter as `PATCH /pulls/{number}` with only the base, shown at once.
#[gpui::test]
fn the_palette_changes_the_base_to_a_typed_branch(cx: &mut TestAppContext) {
    let mut rest = conversation();
    rest.push(exchange(
        json!({ "method": "PATCH", "url": PULL, "body": { "base": "release/2.0" } }),
        200,
        json!({ "number": NUMBER, "base": { "ref": "release/2.0" } }),
    ));
    rest.extend(conversation());
    let (_app, transport, cx) = signed_in(rest, cx);
    open(cx);
    assert!(
        drawn("pull-base", cx),
        "an open pull request's base is a button"
    );
    assert!(!drawn("base-picker", cx));

    press("ctrl-k", cx);
    cx.simulate_input("change base branch");
    press("enter", cx);
    assert!(drawn("base-picker", cx), "the palette opens the picker");
    assert!(
        drawn("base-branch-0", cx),
        "the current base is listed, checked"
    );

    cx.simulate_input("release/2.0");
    redraw(cx);
    assert!(drawn("base-typed", cx), "the typed name is offered first");
    press("enter", cx);

    assert!(!drawn("base-picker", cx), "choosing closes the picker");
    assert_eq!(
        writes(&transport),
        [(
            "PATCH".to_owned(),
            PULL.to_owned(),
            json!({ "base": "release/2.0" })
        )]
    );
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

/// The Checks tab counts the head commit's checks once they have been read: nothing
/// is fetched for it on open, and after the tab is first shown it says how many there are.
#[gpui::test]
fn the_checks_tab_counts_the_checks_once_read(cx: &mut TestAppContext) {
    let head = "6dcb09b5b57875f334f61aebed695e2e4193db5e";
    let checks = format!("https://api.github.com/repos/octocat/Hello-World/commits/{head}");
    let run = |id: u64, name: &str| {
        json!({ "id": id, "name": name, "status": "completed", "conclusion": "success",
          "started_at": "2026-12-03T14:20:10Z", "completed_at": "2026-12-03T14:21:00Z",
          "details_url": null, "html_url": null, "app": { "slug": "ci-bot", "name": "CI bot" },
          "output": { "title": null, "summary": null, "text": null, "annotations_count": 0 } })
    };
    let mut rest = conversation();
    rest.push(get(
        &format!("{checks}/check-runs?filter=latest&per_page=100"),
        json!({ "total_count": 2, "check_runs": [run(7, "lint"), run(8, "coverage")] }),
    ));
    rest.push(commit_statuses(&checks, json!([])));
    let (_app, transport, cx) = signed_in(rest, cx);
    open(cx);
    assert!(
        (0..10).all(|count| {
            let id: &'static str = Box::leak(format!("tab-count Checks {count}").into_boxed_str());
            !drawn(id, cx)
        }),
        "no count before the checks are read"
    );

    press("alt-3", cx);
    assert!(drawn("tab-count Checks 2", cx), "two check runs");
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

/// The reviewers whose review GitHub would let the viewer request again have a ↻ button:
/// here only mkovac, who approved; hubot's request is still open and the team is
/// not a person. Clicking it sends one re-request and shows them as requested at once.
#[gpui::test]
fn a_reviewer_who_approved_can_be_asked_to_review_again(cx: &mut TestAppContext) {
    let mut rest = conversation();
    rest.push(exchange(
        json!({
            "method": "POST",
            "url": format!("{PULL}/requested_reviewers/rerequest"),
            "body": { "reviewers": ["mkovac"] },
        }),
        201,
        json!({ "number": NUMBER }),
    ));
    rest.extend(conversation());
    let (_app, transport, cx) = signed_in(rest, cx);
    open(cx);
    let buttons = |cx: &mut VisualTestContext| {
        (0..6)
            .filter(|index| {
                let id: &'static str =
                    Box::leak(format!("reviewer-re-request-{index}").into_boxed_str());
                drawn(id, cx)
            })
            .collect::<Vec<_>>()
    };
    let shown = buttons(cx);
    assert_eq!(
        shown.len(),
        1,
        "one reviewer can be re-requested: {shown:?}"
    );

    click(&format!("reviewer-re-request-{}", shown[0]), cx);
    assert_eq!(
        writes(&transport),
        [(
            "POST".to_owned(),
            format!("{PULL}/requested_reviewers/rerequest"),
            json!({ "reviewers": ["mkovac"] })
        )]
    );
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

/// A base GitHub refuses (no such branch there) goes back to the old one, and the header
/// says why in words instead of GitHub's `PullRequest.base invalid`.
#[gpui::test]
fn a_refused_base_goes_back_and_says_the_branch_is_not_on_github(cx: &mut TestAppContext) {
    let mut rest = conversation();
    rest.push(exchange(
        json!({ "method": "PATCH", "url": PULL, "body": { "base": "develop" } }),
        422,
        json!({
            "message": "Validation Failed",
            "errors": [{ "resource": "PullRequest", "field": "base", "code": "invalid" }],
            "documentation_url": "https://docs.github.com/rest/pulls/pulls#update-a-pull-request",
            "status": "422"
        }),
    ));
    let (app, transport, cx) = signed_in(rest, cx);
    open(cx);
    click("pull-base", cx);
    assert!(drawn("base-picker", cx), "a click opens the picker");
    cx.simulate_input("develop");
    click("base-typed", cx);

    assert_eq!(base(&app, cx).as_deref(), Some("main"), "rolled back");
    assert_eq!(
        shown(&app, cx)
            .read_with(cx, |detail, _| detail.error().cloned())
            .as_deref(),
        Some("There's no branch named “develop” on GitHub to merge into.")
    );
    assert!(drawn("pull-detail-error", cx));
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

/// Esc closes the picker, and only the picker: the pull request stays and nothing is sent.
#[gpui::test]
fn esc_closes_the_base_picker_without_sending(cx: &mut TestAppContext) {
    let (app, transport, cx) = signed_in(conversation(), cx);
    open(cx);
    click("pull-base", cx);
    assert!(drawn("base-picker", cx));
    press("escape", cx);
    assert!(!drawn("base-picker", cx));
    assert!(
        detail(&app, cx).is_some(),
        "the first Esc does not leave the detail"
    );
    assert_eq!(writes(&transport), Vec::<(String, String, Value)>::new());
    press("escape", cx);
    assert!(detail(&app, cx).is_none(), "focus came back to the detail");
}

/// A merged pull request's base is plain text: it cannot move any more.
#[gpui::test]
fn a_merged_pull_requests_base_is_not_a_button(cx: &mut TestAppContext) {
    let (_app, _transport, cx) = signed_in(
        conversation_with(|pull| pull["state"] = json!("MERGED")),
        cx,
    );
    open(cx);
    assert!(drawn("pull-detail-state", cx));
    assert!(
        !drawn("pull-base", cx),
        "the base of a merged pull request stays put"
    );
}

/// The header's Copy link and the palette's "Copy pull request link" both copy the pull
/// request's page.
#[gpui::test]
fn copy_link_copies_the_pull_requests_page(cx: &mut TestAppContext) {
    let page = "https://github.com/octocat/Hello-World/pull/1347";
    let (_app, _transport, cx) = signed_in(conversation(), cx);
    open(cx);
    click("pull-copy-link", cx);
    assert_eq!(
        cx.read_from_clipboard()
            .and_then(|item| item.text())
            .as_deref(),
        Some(page)
    );

    cx.write_to_clipboard(gpui::ClipboardItem::new_string(String::new()));
    press("ctrl-k", cx);
    cx.simulate_input("copy pull request link");
    press("enter", cx);
    assert_eq!(
        cx.read_from_clipboard()
            .and_then(|item| item.text())
            .as_deref(),
        Some(page)
    );
}

#[gpui::test]
fn a_commit_copies_its_sha_from_its_button_and_its_menu(cx: &mut TestAppContext) {
    let first = "7638417db6d59f3c431d3e1f261cc637155684cd";
    let page = format!("https://github.com/octocat/Hello-World/commit/{first}");
    let mut rest = conversation();
    rest.extend(fixture(COMMITS, |_| {}));
    let (_app, transport, cx) = signed_in(rest, cx);
    open(cx);
    press("alt-2", cx);

    click("pull-commit-copy-0", cx);
    assert_eq!(
        cx.read_from_clipboard()
            .and_then(|item| item.text())
            .as_deref(),
        Some(first),
        "the button copies the full id"
    );
    assert_eq!(cx.opened_url(), None, "and does not open the commit");

    let row = cx
        .debug_bounds("pull-commit-0")
        .expect("the first commit is drawn");
    cx.simulate_mouse_down(row.center(), gpui::MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(row.center(), gpui::MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
    // Repeating a letter cycles: "c" is Copy SHA, "c" again is Copy link.
    press("c c enter", cx);
    assert_eq!(
        cx.read_from_clipboard()
            .and_then(|item| item.text())
            .as_deref(),
        Some(page.as_str())
    );

    cx.simulate_mouse_down(row.center(), gpui::MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(row.center(), gpui::MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
    press("o enter", cx);
    assert_eq!(
        cx.opened_url().as_deref(),
        Some(page.as_str()),
        "Open on GitHub"
    );
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

// ---------------------------------------------------------------------------------------
// States and size

#[gpui::test]
fn a_locked_draft_from_a_deleted_fork_says_so_and_virtualizes_300_items(cx: &mut TestAppContext) {
    let mut rest = vec![probe_pull()];
    rest.extend(fixture(LONG, |_| {}));
    let (app, transport, cx) = signed_in(rest, cx);
    open(cx);

    assert!(drawn("pull-head-deleted", cx), "no head repository to name");
    let items = shown(&app, cx).read_with(cx, |detail, cx| {
        detail
            .conversation(cx)
            .map_or(0, |conversation| conversation.timeline.len())
    });
    assert_eq!(items, 300);
    assert!(drawn("timeline-row-0", cx));
    assert!(
        !drawn("timeline-row-200", cx),
        "rows far below the viewport are not laid out"
    );
    let timeline = shown(&app, cx).read_with(cx, |detail, _| detail.timeline().clone());
    timeline.update(cx, Timeline::scroll_to_end);
    redraw(cx);
    assert!(
        !drawn("timeline-row-0", cx),
        "rows scrolled away are dropped"
    );
    assert!(
        drawn("composer-locked", cx),
        "the composer gives its reason"
    );
    write_comment(&app, "Anyone?", cx);
    press("ctrl-enter", cx);
    assert_eq!(
        writes(&transport),
        [],
        "a locked conversation takes no comment"
    );
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

/// `C` on a long conversation brings the composer at its end into view and the keyboard
/// stays there. The composer was below the fold and never drawn, so the shell took the focus
/// back after two frames and the typed letters went nowhere.
#[gpui::test]
fn c_on_a_long_conversation_brings_the_composer_into_view_and_keeps_the_keyboard(
    cx: &mut TestAppContext,
) {
    let mut rest = vec![probe_pull()];
    // The 300-item conversation, unlocked so the composer takes text.
    rest.extend(fixture(LONG, |exchange| {
        if exchange["request"]["body"]["operationName"] == "PullDetail" {
            let pull = &mut exchange["response"]["body"]["data"]["repository"]["pullRequest"];
            pull["locked"] = json!(false);
            pull["activeLockReason"] = Value::Null;
        }
    }));
    let (app, _transport, cx) = signed_in(rest, cx);
    open(cx);
    assert!(drawn("timeline-row-0", cx));
    assert!(!drawn("composer", cx), "the composer starts below the fold");

    press("c", cx);
    // The shell takes the focus back from an element still undrawn after two frames.
    for _ in 0..3 {
        cx.update(gpui::Window::simulate_next_frame);
        redraw(cx);
    }
    assert!(drawn("composer", cx), "scrolled into view");
    let composer = shown(&app, cx).read_with(cx, |detail, _| detail.composer().clone());
    let focus = cx.update(|_, cx| gpui::Focusable::focus_handle(composer.read(cx), cx));
    assert!(
        cx.update(|window, cx| focus.contains_focused(window, cx)),
        "the keyboard is in the composer"
    );
    press("o k", cx);
    assert_eq!(
        composer.read_with(cx, |composer, cx| composer.text(cx).to_owned()),
        "ok"
    );
}

/// F6 into the "Comment" pane on a long conversation brings the composer into view as `C`
/// does, and the keyboard stays there: the pane keys reveal a pane before focusing it.
#[gpui::test]
fn f6_into_the_comment_pane_of_a_long_conversation_brings_the_composer_into_view(
    cx: &mut TestAppContext,
) {
    let mut rest = vec![probe_pull()];
    // The 300-item conversation, unlocked so the composer is a pane and takes text.
    rest.extend(fixture(LONG, |exchange| {
        if exchange["request"]["body"]["operationName"] == "PullDetail" {
            let pull = &mut exchange["response"]["body"]["data"]["repository"]["pullRequest"];
            pull["locked"] = json!(false);
            pull["activeLockReason"] = Value::Null;
        }
    }));
    let (app, _transport, cx) = signed_in(rest, cx);
    open(cx);
    assert!(!drawn("composer", cx), "the composer starts below the fold");
    let composer = shown(&app, cx).read_with(cx, |detail, _| detail.composer().clone());
    let focus = cx.update(|_, cx| gpui::Focusable::focus_handle(composer.read(cx), cx));
    let in_composer =
        |cx: &mut VisualTestContext| cx.update(|window, cx| focus.contains_focused(window, cx));

    // Pull request, then Comment (from the sidebar it is one stop more).
    for _ in 0..3 {
        if in_composer(cx) {
            break;
        }
        press("f6", cx);
    }
    assert!(
        in_composer(cx),
        "F6 reached the Comment pane and kept it (an undrawn composer loses the focus)"
    );
    // The shell takes the focus back from an element still undrawn after two frames.
    for _ in 0..3 {
        cx.update(gpui::Window::simulate_next_frame);
        redraw(cx);
    }
    assert!(drawn("composer", cx), "scrolled into view");
    assert!(in_composer(cx), "the keyboard is in the composer");
    press("o k", cx);
    assert_eq!(
        composer.read_with(cx, |composer, cx| composer.text(cx).to_owned()),
        "ok"
    );
}

#[gpui::test]
fn opening_marks_the_pull_request_viewed(cx: &mut TestAppContext) {
    let (_app, transport, cx) = signed_in(conversation(), cx);
    open(cx);
    let db = app_state(cx, |state, cx| {
        state.workspace.read(cx).services().db.clone()
    });
    let views = lycoris_state::pull_views(&db, &hello_world()).unwrap();
    assert!(views.contains_key(&NUMBER), "{views:?}");
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

/// The bounds `selector` was drawn at, after a redraw and the frame after it (a page that
/// measured a new width there lays the sidebar out again on the next frame).
fn bounds_of(selector: &'static str, cx: &mut VisualTestContext) -> gpui::Bounds<gpui::Pixels> {
    redraw(cx);
    cx.update(gpui::Window::simulate_next_frame);
    redraw(cx);
    cx.debug_bounds(selector)
        .unwrap_or_else(|| panic!("`{selector}` is drawn"))
}

/// The metadata column sits a fixed gap beside the timeline at any window width: on a wide
/// window the page stops growing at `CONVERSATION_PAGE_MAX_WIDTH` instead of pinning the
/// column to the right edge (it once sat about 500 px from the timeline at 2000 px), and on a
/// narrower one the timeline gives up the width, not the column. The header lines up with
/// the timeline.
#[gpui::test]
fn the_metadata_column_sits_beside_the_timeline_at_any_width(cx: &mut TestAppContext) {
    use lycoris_theme::metrics;

    let (app, _transport, cx) = signed_in(conversation(), cx);
    open(cx);
    let mut timeline_widths = Vec::new();
    for width in [2000., 1200.] {
        cx.simulate_resize(gpui::size(gpui::px(width), gpui::px(900.)));
        let timeline = bounds_of("pull-timeline", cx);
        // The description card: the timeline's rows fill it (they were once capped at a
        // reading width, which left the gap inside the timeline).
        let card = bounds_of("timeline-content-0", cx);
        let sidebar = bounds_of("pull-sidebar", cx);
        let title = bounds_of("pull-detail-title", cx);
        let gap = sidebar.left() - card.right();
        assert!(
            (gap - metrics::CONVERSATION_SIDEBAR_GAP).abs() < gpui::px(1.),
            "at {width} px the column is {gap:?} from the timeline"
        );
        assert!(
            (sidebar.size.width - metrics::CONVERSATION_SIDEBAR_WIDTH).abs() < gpui::px(1.),
            "at {width} px the column keeps its width"
        );
        assert!(
            (title.left() - card.left()).abs() < gpui::px(1.),
            "at {width} px the header lines up with the timeline"
        );
        assert!(
            sidebar.right() - title.left() <= metrics::CONVERSATION_PAGE_MAX_WIDTH,
            "at {width} px the page stops at its widest"
        );
        timeline_widths.push(timeline.size.width);
    }
    assert!(
        timeline_widths[1] < timeline_widths[0],
        "the timeline narrows with the window: {timeline_widths:?}"
    );

    // Past the page's widest the page sits centred in the sheet, not against its left edge.
    cx.simulate_resize(gpui::size(gpui::px(2600.), gpui::px(900.)));
    let sheet = bounds_of("sheet", cx);
    let title = bounds_of("pull-detail-title", cx);
    let sidebar = bounds_of("pull-sidebar", cx);
    let (left, right) = (title.left() - sheet.left(), sheet.right() - sidebar.right());
    assert!(
        (left - right).abs() < gpui::px(2.),
        "centred: {left:?} on the left, {right:?} on the right"
    );

    // At the smallest window the column goes under the timeline, inside its scroll,
    // and the timeline takes the page's width.
    cx.simulate_resize(metrics::WINDOW_MIN_SIZE);
    let sheet = bounds_of("sheet", cx);
    let card = bounds_of("timeline-content-0", cx);
    assert!(
        cx.debug_bounds("pull-sidebar").is_none(),
        "no column beside the timeline"
    );
    assert!(card.right() <= sheet.right(), "{card:?} in {sheet:?}");
    assert!(
        card.size.width >= metrics::CONVERSATION_TIMELINE_MIN_WIDTH - metrics::TIMELINE_AXIS_WIDTH,
        "the timeline keeps a readable width: {card:?}"
    );
    // …and the column is drawn there: in the footer row after the composer, as wide as the
    // timeline (dropping this check would pass every check above).
    let timeline = shown(&app, cx).read_with(cx, |detail, _| detail.timeline().clone());
    timeline.update(cx, Timeline::scroll_to_end);
    let list = bounds_of("pull-timeline", cx);
    let footer = bounds_of("timeline-footer", cx);
    let meta = bounds_of("meta-sidebar", cx);
    let slack = gpui::px(1.);
    assert!(
        meta.left() >= list.left() - slack && meta.right() <= list.right() + slack,
        "the column is inside the timeline: {meta:?} in {list:?}"
    );
    assert!(
        meta.top() > footer.top() + gpui::px(8.) && meta.bottom() <= footer.bottom() + slack,
        "the column is in the footer row, after the composer: {meta:?} in {footer:?}"
    );
}

// ---------------------------------------------------------------------------------------
// Opening at once

/// A request held by a [`Gate`], with where its answer goes.
type Held = (
    lycoris_github::Request,
    futures::channel::oneshot::Sender<
        Result<lycoris_github::Response, lycoris_github::TransportError>,
    >,
);

/// A replay transport that can hold requests: while held, nothing is answered, so a test can
/// look at what a page draws before GitHub answers; [`Gate::release`] answers what waits.
pub(crate) struct Gate {
    pub(crate) replay: Arc<ReplayTransport>,
    held: parking_lot::Mutex<bool>,
    waiting: parking_lot::Mutex<Vec<Held>>,
}

impl Gate {
    /// Holds every request from now on.
    pub(crate) fn hold(&self) {
        *self.held.lock() = true;
    }

    /// Stops holding and answers every waiting request.
    pub(crate) fn release(&self) {
        *self.held.lock() = false;
        for held in std::mem::take(&mut *self.waiting.lock()) {
            self.answer(held);
        }
    }

    /// Answers the request that waits longest and keeps holding the others.
    pub(crate) fn release_one(&self) {
        let first = {
            let mut waiting = self.waiting.lock();
            assert!(!waiting.is_empty(), "no request waits");
            waiting.remove(0)
        };
        self.answer(first);
    }

    fn answer(&self, (request, answer): Held) {
        let response = futures::FutureExt::now_or_never(lycoris_github::Transport::send(
            &*self.replay,
            request,
        ))
        .unwrap_or_else(|| Err(lycoris_github::TransportError::Other("not ready".into())));
        let _ = answer.send(response);
    }

    /// How many requests wait.
    pub(crate) fn waiting(&self) -> usize {
        self.waiting.lock().len()
    }

    /// Whether a `method` request to an address that ends in `path` waits.
    pub(crate) fn holds(&self, method: &str, path: &str) -> bool {
        self.waiting.lock().iter().any(|(request, _)| {
            request.method().as_str() == method && request.url().as_str().ends_with(path)
        })
    }
}

impl lycoris_github::Transport for Gate {
    fn send(
        &self,
        request: lycoris_github::Request,
    ) -> futures::future::BoxFuture<
        'static,
        Result<lycoris_github::Response, lycoris_github::TransportError>,
    > {
        if !*self.held.lock() {
            return self.replay.send(request);
        }
        let (sender, receiver) = futures::channel::oneshot::channel();
        self.waiting.lock().push((request, sender));
        Box::pin(async move {
            receiver
                .await
                .unwrap_or_else(|_| Err(lycoris_github::TransportError::Other("dropped".into())))
        })
    }
}

/// The app over ada/widgets, signed in, serving the list and `rest` through a [`Gate`] that
/// is open.
pub(crate) fn gated(
    rest: Vec<String>,
    cx: &mut TestAppContext,
) -> (TestApp, Arc<Gate>, &mut VisualTestContext) {
    let mut all = list().into_iter().skip(1).collect::<Vec<_>>();
    all.extend(rest);
    gated_over(all, cx)
}

/// The app over ada/widgets, signed in (with a quiet inbox), serving `all` through a
/// [`Gate`] that is open.
pub(crate) fn gated_over(
    exchanges: Vec<String>,
    cx: &mut TestAppContext,
) -> (TestApp, Arc<Gate>, &mut VisualTestContext) {
    gated_in(widgets(), exchanges, cx)
}

/// [`gated_over`] with `repo` open.
pub(crate) fn gated_in(
    repo: lycoris_testkit::TestRepo,
    exchanges: Vec<String>,
    cx: &mut TestAppContext,
) -> (TestApp, Arc<Gate>, &mut VisualTestContext) {
    let mut all = vec![viewer(), crate::repositories::quiet_inbox()];
    all.extend(exchanges);
    let replay = Arc::new(
        ReplayTransport::from_json(&format!(r#"{{ "exchanges": [{}] }}"#, all.join(","))).unwrap(),
    );
    let gate = Arc::new(Gate {
        replay,
        held: parking_lot::Mutex::new(false),
        waiting: parking_lot::Mutex::new(Vec::new()),
    });
    let dirs = crate::support::Dirs::new();
    crate::repositories::identity(repo.home());
    let paths = dirs.paths.clone();
    let home = repo.home().to_owned();
    let served: Arc<dyn lycoris_github::Transport> = gate.clone();
    cx.update(|cx| {
        let mut services = crate::support::test_services(Some(paths), Some(&home), cx);
        services.transport = served;
        let id = services
            .data
            .add_repo(repo.path(), chrono::Utc::now())
            .unwrap();
        services.data.mark_opened(id, chrono::Utc::now()).unwrap();
        lycoris_app::init(services, cx);
    });
    let (shell, cx) = cx.add_window_view(lycoris_app::Shell::new);
    cx.run_until_parked();
    sign_in(cx);
    cx.run_until_parked();
    (
        TestApp {
            dirs,
            repo: Some(repo),
            shell,
        },
        gate,
        cx,
    )
}

/// `(rows shown, rows)` of a timeline at each redraw.
type Frames = Rc<RefCell<Vec<(usize, usize)>>>;

/// What the timeline of the detail shown holds the moment the screen shows it: `(rows shown,
/// rows)` at every redraw of the screen, recorded from now on.
fn record_first_frames(app: &TestApp, cx: &mut VisualTestContext) -> (Frames, gpui::Subscription) {
    let screen = screen(app, cx);
    let seen = Rc::new(RefCell::new(Vec::new()));
    let record = seen.clone();
    let subscription = cx.update(|_, cx| {
        cx.observe(&screen, move |screen, cx| {
            if let Some(detail) = screen.read(cx).detail() {
                let timeline = detail.read(cx).timeline().read(cx);
                record
                    .borrow_mut()
                    .push((timeline.shown_row_count(), timeline.row_count()));
            }
        })
    });
    (seen, subscription)
}

/// Esc keeps the pull request aside, hidden; opening it again shows that very detail, with
/// every row of its conversation already drawn the moment it is back (no cache read, no
/// skeleton, no Markdown to parse), while GitHub is asked again in the background: once,
/// conditionally, so an unchanged pull request costs one 304.
#[gpui::test]
fn a_pull_request_opened_again_is_complete_the_moment_it_shows(cx: &mut TestAppContext) {
    let mut rest = vec![probe_pull_tagged()];
    rest.extend(fixture(CONVERSATION, |_| {}));
    rest.extend(review_thread_pages());
    // Back on the list after Esc, the list revalidates its probe: unchanged.
    rest.push(probe_unchanged());
    // Opened again within a minute: the detail's own probe, conditional, and nothing more.
    rest.push(probe_pull_unchanged());
    let (app, gate, cx) = gated(rest, cx);
    open(cx);
    let first = shown(&app, cx);
    let rows = first.read_with(cx, |detail, cx| detail.timeline().read(cx).row_count());
    assert!(rows > 2, "the conversation has rows: {rows}");
    press("escape", cx);
    assert!(detail(&app, cx).is_none());
    assert_eq!(
        screen(&app, cx).read_with(cx, |screen, _| screen.kept_details()),
        1
    );

    gate.hold();
    let (seen, _recording) = record_first_frames(&app, cx);
    open(cx);
    let again = shown(&app, cx);
    assert_eq!(again.entity_id(), first.entity_id(), "the same detail");
    assert_eq!(
        seen.borrow().first().copied(),
        Some((rows, rows)),
        "every row shows in the first frame"
    );
    assert!(drawn("timeline-row-0", cx));
    assert!(!drawn("pull-detail-loading", cx));
    let asked: Vec<(String, Option<String>)> = gate
        .waiting
        .lock()
        .iter()
        .map(|(request, _)| {
            let validator = request
                .headers()
                .get("if-none-match")
                .and_then(|value| value.to_str().ok())
                .map(str::to_string);
            (request.url().to_string(), validator)
        })
        .filter(|(url, _)| url.contains("/pulls/1347") || url.ends_with("/graphql"))
        .collect();
    assert_eq!(
        asked,
        vec![(PULL.to_string(), Some(PULL_ETAG.to_string()))],
        "opened again: GitHub is asked once, conditionally"
    );
    gate.release();
    cx.run_until_parked();
    assert!(drawn("timeline-row-0", cx));
}

/// A kept pull request is hidden: it sends nothing while another one is shown.
#[gpui::test]
fn a_kept_pull_request_does_not_poll(cx: &mut TestAppContext) {
    let (app, gate, cx) = gated(conversation(), cx);
    open(cx);
    press("escape", cx);
    gate.hold();
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(600));
    cx.run_until_parked();
    let asked: Vec<String> = gate
        .waiting
        .lock()
        .iter()
        .map(|(request, _)| request.url().to_string())
        .filter(|url| url.contains("/pulls/1347"))
        .collect();
    assert_eq!(asked, Vec::<String>::new());
    drop(app);
}

/// A first open from the list draws the row's title and state in the header at once, and a
/// skeleton only once GitHub has kept it waiting for the loading delay; the
/// title never repeats the number.
#[gpui::test]
fn a_first_open_draws_the_rows_header_and_waits_before_a_skeleton(cx: &mut TestAppContext) {
    let title = "Speed up the widget loader";
    let rows = vec![
        repository(),
        probe(),
        open_page(
            vec![crate::pull_request_list::node(12, title)],
            1,
            None,
            None,
        ),
        search(REVIEW_SEARCH, Vec::new()),
    ];
    let (app, gate, cx) = gated_over(rows, cx);
    press("ctrl-3", cx);
    gate.hold();
    press("down", cx);
    press("enter", cx);
    let opened = shown(&app, cx);
    assert_eq!(
        opened.read_with(cx, |detail, _| detail.seed().map(|row| row.title.clone())),
        Some(title.to_owned())
    );
    assert!(
        drawn("pull-detail-seed", cx),
        "state and branches from the row"
    );
    assert!(drawn("pull-detail-state", cx));
    assert!(!drawn("pull-detail-loading", cx), "no skeleton yet");
    cx.executor().advance_clock(
        lycoris_theme::motion::LOADING_DELAY.saturating_sub(std::time::Duration::from_millis(10)),
    );
    assert!(!drawn("pull-detail-loading", cx), "still waiting");
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(10));
    assert!(
        drawn("pull-detail-loading", cx),
        "the skeleton after the delay"
    );
}

/// Without a row or a cached value the header names the pull request once: "Pull request #7",
/// never "Pull request #7 #7".
#[gpui::test]
fn a_header_without_data_names_the_number_once(cx: &mut TestAppContext) {
    // Held before the Pull requests screen first shows: nothing past the sign-in's own
    // requests reaches GitHub, the list's included.
    let (app, gate, cx) = gated_over(Vec::new(), cx);
    gate.hold();
    open(cx);
    let detail = shown(&app, cx);
    assert!(detail.read_with(cx, |detail, cx| detail.conversation(cx).is_none()));
    let title = detail.read_with(cx, PullRequestDetail::title);
    assert_eq!(
        title, "Pull request",
        "the header adds #1347 after it, once"
    );
    assert!(drawn("pull-detail-title", cx));
}

/// A new comment's row shows only once its Markdown is parsed, after the rows above it, so
/// the page never draws a card without its body and then grows it (rows only ever appear at
/// the end); the composer after the last row waits too.
#[gpui::test]
fn a_new_comment_shows_once_its_body_is_ready(cx: &mut TestAppContext) {
    let mut rest = conversation();
    rest.push(exchange(
        json!({ "method": "POST", "url": COMMENTS, "body": { "body": "On **it**." } }),
        201,
        json!({ "id": 1_000_009, "node_id": "IC_kwDOAAABmc000009", "body": "On **it**." }),
    ));
    rest.extend(conversation());
    let (app, _transport, cx) = signed_in(rest, cx);
    open(cx);
    let timeline = shown(&app, cx).read_with(cx, |detail, _| detail.timeline().clone());
    let before = timeline.read_with(cx, |timeline, _| timeline.row_count());
    let seen = Rc::new(RefCell::new(Vec::new()));
    let record = seen.clone();
    let _recording = cx.update(|_, cx| {
        cx.observe(&timeline, move |timeline, cx| {
            let timeline = timeline.read(cx);
            record
                .borrow_mut()
                .push((timeline.shown_row_count(), timeline.row_count()));
        })
    });
    write_comment(&app, "On **it**.", cx);
    click("composer-comment", cx);
    let seen = seen.borrow().clone();
    let first_with_the_row = seen.iter().position(|(_, rows)| *rows == before + 1);
    assert_eq!(
        first_with_the_row
            .and_then(|index| seen.get(index))
            .copied(),
        Some((before, before + 1)),
        "the new row waits for its body: {seen:?}"
    );
    assert!(
        seen.iter()
            .skip(first_with_the_row.unwrap_or_default())
            .any(|state| *state == (before + 1, before + 1)),
        "then it shows: {seen:?}"
    );
}

// ---------------------------------------------------------------------------------------
// Links from third parties

/// A check's "Details" link is set by whoever runs the check: a web page opens, anything
/// else (here a `file:` address) is refused instead of handed to the desktop.
#[gpui::test]
fn a_checks_details_link_opens_only_a_web_page(cx: &mut TestAppContext) {
    let head = "6dcb09b5b57875f334f61aebed695e2e4193db5e";
    let checks = format!("https://api.github.com/repos/octocat/Hello-World/commits/{head}");
    let run = |id: u64, name: &str, details: &str| {
        json!({ "id": id, "name": name, "status": "completed", "conclusion": "success",
          "started_at": "2026-12-03T14:20:10Z", "completed_at": "2026-12-03T14:21:00Z",
          "details_url": details, "html_url": null, "app": { "slug": "ci-bot", "name": "CI bot" },
          "output": { "title": null, "summary": null, "text": null, "annotations_count": 0 } })
    };
    let mut rest = conversation();
    rest.push(get(
        &format!("{checks}/check-runs?filter=latest&per_page=100"),
        json!({ "total_count": 2, "check_runs": [
            run(7, "lint", "https://ci.example.com/runs/7"),
            run(8, "coverage", "file:///etc/passwd"),
        ] }),
    ));
    rest.push(commit_statuses(&checks, json!([])));
    let (_app, transport, cx) = signed_in(rest, cx);
    open(cx);
    press("alt-3", cx);

    click("checks-details-8", cx);
    assert_eq!(cx.opened_url(), None, "a file: link is refused");
    click("checks-details-7", cx);
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://ci.example.com/runs/7")
    );
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

// ---------------------------------------------------------------------------------------
// Long lists

/// GitHub's 250 commits at most: the Commits tab builds only the rows in view (the first,
/// not the last), and scrolling to the end brings the last one in.
#[gpui::test]
fn the_commits_tab_draws_only_the_commits_in_view(cx: &mut TestAppContext) {
    let mut rest = conversation();
    rest.extend(fixture(COMMITS, |exchange| {
        let commits =
            &mut exchange["response"]["body"]["data"]["repository"]["pullRequest"]["commits"];
        let first = commits["nodes"][0].clone();
        let nodes: Vec<Value> = (0..250)
            .map(|index| {
                let mut node = first.clone();
                node["commit"]["oid"] = json!(format!("{index:040x}"));
                node["commit"]["messageHeadline"] = json!(format!("Commit {index}"));
                node
            })
            .collect();
        commits["totalCount"] = json!(250);
        commits["nodes"] = Value::Array(nodes);
    }));
    let (_app, transport, cx) = signed_in(rest, cx);
    open(cx);
    press("alt-2", cx);
    assert!(drawn("pull-commit-0", cx));
    assert!(
        !drawn("pull-commit-249", cx),
        "rows far below the view are not built"
    );

    let list = cx.debug_bounds("pull-commits").expect("the list is drawn");
    for _ in 0..200 {
        cx.simulate_event(gpui::ScrollEvent {
            position: list.center(),
            delta: gpui::ScrollDelta::Lines(gpui::point(0., -20.)),
            ..Default::default()
        });
    }
    assert!(
        drawn("pull-commit-249", cx),
        "the last commit after scrolling to the end"
    );
    assert!(!drawn("pull-commit-0", cx));
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

/// A new answer about the commits (a check finished, a commit was pushed) leaves the list where
/// it was scrolled to.
#[gpui::test]
fn the_commits_tab_keeps_its_place_when_a_check_finishes(cx: &mut TestAppContext) {
    let answer = |count: usize, state: &'static str| {
        fixture(COMMITS, move |exchange| {
            let commits =
                &mut exchange["response"]["body"]["data"]["repository"]["pullRequest"]["commits"];
            let first = commits["nodes"][0].clone();
            let nodes: Vec<Value> = (0..count)
                .map(|index| {
                    let mut node = first.clone();
                    node["commit"]["oid"] = json!(format!("{index:040x}"));
                    node["commit"]["messageHeadline"] = json!(format!("Commit {index}"));
                    node["commit"]["statusCheckRollup"] = json!({ "state": state });
                    node
                })
                .collect();
            commits["totalCount"] = json!(count);
            commits["nodes"] = Value::Array(nodes);
        })
    };
    let mut rest = vec![probe_pull_tagged()];
    rest.extend(fixture(CONVERSATION, |_| {}));
    rest.extend(review_thread_pages());
    rest.extend(answer(100, "PENDING"));
    rest.extend(answer(101, "SUCCESS"));
    // F5 also asks for the pull request and its threads again.
    rest.push(probe_pull_unchanged());
    rest.extend(review_thread_pages());
    let (_app, transport, cx) = signed_in(rest, cx);
    open(cx);
    press("alt-2", cx);
    let list = cx.debug_bounds("pull-commits").expect("the list is drawn");
    cx.simulate_event(gpui::ScrollEvent {
        position: list.center(),
        delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.), gpui::px(-1500.))),
        ..Default::default()
    });
    cx.run_until_parked();
    let shown = |cx: &mut VisualTestContext| -> Vec<(usize, gpui::Pixels)> {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        (0..101)
            .filter_map(|index| {
                let name = Box::leak(format!("pull-commit-{index}").into_boxed_str());
                Some((index, cx.debug_bounds(name)?.top()))
            })
            .collect()
    };
    let before = shown(cx);
    assert!(before[0].0 > 0, "scrolled down: {before:?}");

    press("f5", cx);
    cx.run_until_parked();
    assert_eq!(graphql_count(&transport, "PullCommits"), 2);
    assert_eq!(shown(cx), before, "the list jumped");
}

// ---------------------------------------------------------------------------------------
// Review snippets (owner: "no syntax highlighting in pull requests")

/// A review comment's diff snippet gets the file's syntax colours (here Rust, from
/// `crates/sync/src/fetch.rs`) on the removed and the added lines alike, before its review
/// row shows; the spans skip each line's `+`/`-`.
#[gpui::test]
fn a_review_comments_snippet_is_highlighted_in_its_files_language(cx: &mut TestAppContext) {
    use lycoris_app::conversation::SnippetKind;
    use lycoris_syntax::Highlight;

    let (app, transport, cx) = signed_in(conversation(), cx);
    open(cx);
    let detail = shown(&app, cx);
    let timeline = detail.read_with(cx, |detail, _| detail.timeline().clone());
    let lines = timeline.read_with(cx, |timeline, _| {
        timeline
            .snippet("PRRC_kwDOAAABmc000001")
            .expect("the snippet is ready once the review shows")
            .to_vec()
    });
    let words = |kind: SnippetKind, class: Highlight| -> Vec<String> {
        lines
            .iter()
            .filter(|line| line.kind == kind)
            .flat_map(|line| {
                line.syntax
                    .iter()
                    .filter(|span| span.class == class)
                    .filter_map(|span| line.text.get(span.range.clone()).map(str::to_owned))
                    .collect::<Vec<_>>()
            })
            .collect()
    };
    assert!(words(SnippetKind::Removed, Highlight::Keyword).contains(&"let".to_owned()));
    // Adjacent spans of one class merge: `if let` is one keyword span.
    assert!(words(SnippetKind::Added, Highlight::Keyword).contains(&"if let".to_owned()));
    assert!(words(SnippetKind::Added, Highlight::Function).contains(&"defer".to_owned()));
    assert!(
        lines
            .iter()
            .filter(|line| line.kind == SnippetKind::Header)
            .all(|line| line.syntax.is_empty()),
        "the @@ line is not code"
    );
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

// ---------------------------------------------------------------------------------------
// The Checks tab

/// A run of octocat/Hello-World's head commit: `workflow` names it, `minute` orders it.
fn commit_run(
    id: u64,
    workflow: u64,
    name: &str,
    event: &str,
    conclusion: &str,
    minute: u32,
) -> Value {
    let at = format!("2026-12-03T14:{minute:02}:00Z");
    json!({
        "id": id, "workflow_id": workflow, "name": name,
        "path": format!(".github/workflows/w{workflow}.yml"),
        "display_title": "Back off fetches", "run_number": id, "run_attempt": 1,
        "event": event, "status": "completed", "conclusion": conclusion,
        "head_branch": "fetch-scheduler", "head_sha": "6dcb09b5b57875f334f61aebed695e2e4193db5e",
        "actor": { "login": "monalisa" }, "created_at": at, "run_started_at": at,
        "updated_at": at,
        "html_url": format!("https://github.com/octocat/Hello-World/actions/runs/{id}"),
        "pull_requests": [], "head_repository": { "full_name": "octocat/Hello-World" }
    })
}

/// The Checks tab lists the newest run of each workflow per trigger (a second run of
/// "Agent Context Budget" is not listed again), failed first, then passed, and folds the
/// skipped ones under one row; the tab counts what it lists.
#[gpui::test]
fn the_checks_tab_lists_the_latest_run_of_each_workflow_failing_first(cx: &mut TestAppContext) {
    let head = "6dcb09b5b57875f334f61aebed695e2e4193db5e";
    let api = "https://api.github.com/repos/octocat/Hello-World";
    let runs = [
        commit_run(
            101,
            1,
            "Agent Context Budget",
            "pull_request",
            "success",
            50,
        ),
        commit_run(
            102,
            1,
            "Agent Context Budget",
            "pull_request",
            "success",
            49,
        ),
        commit_run(103, 2, "Web Preview", "pull_request", "skipped", 48),
        commit_run(104, 3, "CI", "pull_request", "failure", 47),
        commit_run(105, 4, "PR Size", "pull_request_target", "success", 46),
    ];
    let mut rest = conversation();
    rest.push(get(
        &format!("{api}/commits/{head}/check-runs?filter=latest&per_page=100"),
        json!({ "total_count": 1, "check_runs": [
            { "id": 9, "name": "build", "status": "completed", "conclusion": "failure",
              "started_at": "2026-12-03T14:20:10Z", "completed_at": "2026-12-03T14:21:00Z",
              "details_url": null, "html_url": null,
              "app": { "slug": "github-actions", "name": "GitHub Actions" },
              "output": { "title": null, "summary": null, "text": null, "annotations_count": 0 } }
        ] }),
    ));
    rest.push(commit_statuses(&format!("{api}/commits/{head}"), json!([])));
    rest.push(get(
        &format!("{api}/actions/runs?head_sha={head}&per_page=50&page=1"),
        json!({ "total_count": runs.len(), "workflow_runs": runs }),
    ));
    // Jobs are read only for each workflow's latest run that was not skipped (102 is
    // superseded by 101, 103 skipped).
    for (id, conclusion) in [(101, "success"), (104, "failure"), (105, "success")] {
        rest.push(get(
            &format!("{api}/actions/runs/{id}/jobs?filter=latest&per_page=100"),
            json!({ "total_count": 1, "jobs": [{
                "id": id * 10, "run_id": id, "run_attempt": 1, "name": "job",
                "status": "completed", "conclusion": conclusion,
                "started_at": "2026-12-03T14:20:10Z", "completed_at": "2026-12-03T14:21:00Z",
                "html_url": null, "runner_name": null, "steps": []
            }] }),
        ));
    }
    let (_app, transport, cx) = signed_in(rest, cx);
    open(cx);
    press("alt-3", cx);
    assert!(drawn("pull-checks", cx));

    let top = |selector: &'static str, cx: &mut VisualTestContext| {
        redraw(cx);
        cx.debug_bounds(selector).map(|bounds| bounds.top())
    };
    let failed = top("checks-run-104", cx).expect("the failed run is listed");
    let newest = top("checks-run-101", cx).expect("the newest Agent Context Budget");
    let size = top("checks-run-105", cx).expect("PR Size");
    let skipped = top("checks-skipped-0", cx).expect("the skipped runs' row");
    assert!(
        failed < newest && newest < size && size < skipped,
        "failed, passed, skipped"
    );
    assert!(
        !drawn("checks-run-102", cx),
        "the older run of the same workflow"
    );
    assert!(!drawn("checks-run-103", cx), "skipped runs are folded");
    assert!(
        drawn("tab-count Checks 4", cx),
        "four listed runs, one job each"
    );

    click("checks-skipped-0", cx);
    assert!(drawn("checks-run-103", cx), "the fold opens");
    assert!(!drawn("checks-run-102", cx));
    assert_eq!(transport.unmatched(), Vec::<String>::new());
    assert_eq!(transport.unused(), Vec::<String>::new());
}

/// Line 2 of the header wraps between whole phrases: "from" stays with
/// its branch, and a phrase that starts a line starts where the line does: on the page column,
/// under the state pill that leads the first line, not beside it and not a few pixels
/// in. Checked across widths, from the minimum up.
#[gpui::test]
fn the_header_byline_wraps_between_whole_phrases(cx: &mut TestAppContext) {
    let (_app, _transport, cx) = signed_in(conversation(), cx);
    open(cx);
    let bounds = |selector: &'static str, cx: &mut VisualTestContext| {
        cx.debug_bounds(selector)
            .unwrap_or_else(|| panic!("`{selector}` is drawn"))
    };
    let mut diffstat_started_a_line = false;
    for step in 0u16..=24 {
        let width = 800. + 25. * f32::from(step);
        cx.simulate_resize(gpui::size(gpui::px(width), gpui::px(900.)));
        redraw(cx);
        let author = bounds("pull-detail-author", cx);
        let edge = bounds("pull-detail-state", cx).left();
        let head = bounds("pull-detail-head", cx);
        let diffstat = bounds("pull-detail-diffstat", cx);
        let line = author.size.height;
        let from = bounds("pull-detail-from", cx);
        let branch = bounds("pull-detail-head-branch", cx);
        assert!(
            (from.center().y - branch.center().y).abs() < line / 2.,
            "at {width}: \"from\" and its branch share a line"
        );
        // A phrase lower than the one before it starts a line, at the line's left edge.
        let mut previous = author;
        for (name, phrase) in [("head", head), ("diffstat", diffstat)] {
            if phrase.top() > previous.top() + line / 2. {
                assert_eq!(
                    phrase.left(),
                    edge,
                    "at {width}: the {name} phrase starts its line at the line's edge"
                );
                diffstat_started_a_line |= name == "diffstat";
            }
            previous = phrase;
        }
    }
    assert!(
        diffstat_started_a_line,
        "some width puts the diffstat first on a line"
    );
}

/// A bot account (GraphQL `__typename: "Bot"`) reads "bot" beside its name
/// in the conversation and among the reviewers, as on github.com; people get no chip.
#[gpui::test]
fn a_bot_reads_bot_beside_its_name(cx: &mut TestAppContext) {
    let mut exchanges = vec![probe_pull()];
    exchanges.extend(fixture(CONVERSATION, |exchange| {
        let operation = exchange["request"]["body"]["operationName"].clone();
        let body = &mut exchange["response"]["body"]["data"]["repository"]["pullRequest"];
        match operation.as_str() {
            Some("PullDetail") => {
                for review in body["latestReviews"]["nodes"].as_array_mut().unwrap() {
                    if review["author"]["login"] == "hubot" {
                        review["author"]["__typename"] = json!("Bot");
                    }
                }
                for request in body["reviewRequests"]["nodes"].as_array_mut().unwrap() {
                    if request["requestedReviewer"]["login"] == "hubot" {
                        request["requestedReviewer"]["__typename"] = json!("Bot");
                    }
                }
            }
            Some("PullTimeline") => {
                for item in body["timelineItems"]["nodes"].as_array_mut().unwrap() {
                    if item["__typename"] == "IssueComment" && item["author"]["login"] == "hubot" {
                        item["author"]["__typename"] = json!("Bot");
                    }
                }
            }
            _ => {}
        }
    }));
    exchanges.extend(review_thread_pages());
    let (_app, transport, cx) = signed_in(exchanges, cx);
    open(cx);
    assert!(drawn("pull-detail-author", cx), "the conversation is read");

    assert!(drawn("bot-comment-hubot", cx), "the bot's comment");
    assert!(
        drawn("bot-sidebar-hubot", cx),
        "the bot among the reviewers"
    );
    assert!(
        !drawn("bot-pull-author-monalisa", cx),
        "the author is a person"
    );
    assert!(!drawn("bot-sidebar-mkovac", cx), "so is the other reviewer");
    assert!(!drawn("bot-review-mkovac", cx));
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

/// GitHub answers the timeline with 502 while the header reads fine. The
/// header and description show at once and stay; the timeline is asked again after 2 s and
/// 8 s with no word on screen, then a calm banner says GitHub is having trouble while the
/// detail keeps trying, and the timeline arrives on the next try (30 s later). No skeleton
/// ever covers the header.
#[gpui::test]
fn a_timeline_github_fails_to_answer_keeps_the_header_and_retries(cx: &mut TestAppContext) {
    let bad_gateway = |exchange: &mut Value| {
        if exchange["request"]["body"]["operationName"] == "PullTimeline" {
            exchange["response"] =
                json!({ "status": 502, "body_text": "<html>Bad Gateway</html>" });
        }
    };
    let mut rest = Vec::new();
    for _ in 0..3 {
        rest.push(probe_pull());
        rest.extend(fixture(CONVERSATION, bad_gateway));
    }
    rest.extend(conversation());
    let (app, transport, cx) = signed_in(rest, cx);
    open(cx);

    let detail = shown(&app, cx);
    let complete = |cx: &mut VisualTestContext| {
        detail.read_with(cx, |detail, cx| {
            detail
                .conversation(cx)
                .map(|conversation| conversation.timeline_complete)
        })
    };
    assert_eq!(
        complete(cx),
        Some(false),
        "the header, without its timeline"
    );
    assert!(drawn("pull-detail-author", cx));
    assert!(
        !drawn("pull-detail-loading", cx),
        "no skeleton over the header"
    );
    assert!(
        !drawn("pull-detail-banner", cx),
        "one bad gateway is not news"
    );

    cx.executor()
        .advance_clock(std::time::Duration::from_secs(2));
    cx.run_until_parked();
    assert!(
        !drawn("pull-detail-banner", cx),
        "the second try is quiet too"
    );
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(8));
    cx.run_until_parked();
    assert!(
        drawn("pull-detail-banner", cx),
        "the third failure is named"
    );
    assert!(
        drawn("pull-detail-author", cx),
        "over the header, which stays"
    );
    assert!(!drawn("pull-detail-problem", cx), "never a bare error page");

    cx.executor()
        .advance_clock(std::time::Duration::from_secs(30));
    cx.run_until_parked();
    assert_eq!(complete(cx), Some(true), "the timeline arrived");
    assert!(!drawn("pull-detail-banner", cx));
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

// ---------------------------------------------------------------------------------------
// Review threads in the conversation, wired into the detail

/// The first thread of `review_threads.json`: hubot's comment and the viewer's reply, the
/// comments of the conversation's review.
const FIRST_THREAD: &str = "PRRT_kwDOAAABmc000001";
/// Its outdated thread, whose first comment a later review in [`two_reviews`] holds.
const OUTDATED_THREAD: &str = "PRRT_kwDOAAABmc000002";

/// `pull_conversation.json`'s timeline with forty more comments after its review, then a
/// second review holding the outdated thread's first comment, so the two threads are far
/// apart.
fn two_reviews(exchange: &mut Value) {
    if exchange["request"]["body"]["operationName"] != "PullTimeline" {
        return;
    }
    let items =
        &mut exchange["response"]["body"]["data"]["repository"]["pullRequest"]["timelineItems"];
    let nodes = items["nodes"].as_array_mut().unwrap();
    let comment = nodes[0].clone();
    let mut review = nodes[1].clone();
    for index in 0..40 {
        let mut filler = comment.clone();
        filler["id"] = json!(format!("IC_filler_{index}"));
        nodes.push(filler);
    }
    review["id"] = json!("PRR_kwDOAAABmc000002");
    let mut first = review["comments"]["nodes"][0].clone();
    first["id"] = json!("PRRC_kwDOAAABmc000003");
    review["comments"]["totalCount"] = json!(1);
    review["comments"]["nodes"] = json!([first]);
    nodes.push(review);
    let count = nodes.len();
    items["totalCount"] = json!(count);
}

/// How many `operation` GraphQL requests were sent.
fn graphql_count(transport: &ReplayTransport, operation: &str) -> usize {
    transport
        .requests()
        .iter()
        .filter_map(|request| serde_json::from_slice::<Value>(request.body_bytes()).ok())
        .filter(|body| body["operationName"] == operation)
        .count()
}

/// The conversation's inline comments are drawn as their review threads, read (both pages)
/// once after the conversation, and `N` and `Shift+N` walk them in timeline order.
#[gpui::test]
fn review_threads_show_in_the_conversation_and_n_walks_them(cx: &mut TestAppContext) {
    let mut rest = vec![probe_pull()];
    rest.extend(fixture(CONVERSATION, two_reviews));
    rest.extend(review_thread_pages());
    let (app, transport, cx) = signed_in(rest, cx);
    cx.simulate_resize(gpui::size(gpui::px(1280.), gpui::px(800.)));
    open(cx);
    let detail = shown(&app, cx);
    let threads = detail.read_with(cx, |detail, _| detail.threads().clone());
    assert!(
        threads.read_with(cx, |threads, _| threads.thread(FIRST_THREAD).is_some()),
        "the threads were read"
    );
    assert_eq!(
        graphql_count(&transport, "ReviewThreads"),
        2,
        "both pages, once"
    );
    let on_screen = |id: &str, cx: &mut VisualTestContext| {
        redraw(cx);
        let selector: &'static str = Box::leak(format!("thread-{id}").into_boxed_str());
        cx.debug_bounds(selector)
            .is_some_and(|thread| thread.top() >= gpui::px(0.) && thread.top() < gpui::px(800.))
    };
    assert!(
        !on_screen(OUTDATED_THREAD, cx),
        "the second thread is far below"
    );

    press("n", cx);
    assert!(on_screen(FIRST_THREAD, cx), "`N`: the first thread");
    press("n", cx);
    assert!(on_screen(OUTDATED_THREAD, cx), "`N` again: the next one");
    assert!(!on_screen(FIRST_THREAD, cx), "scrolled past the first");
    press("shift-n", cx);
    assert!(on_screen(FIRST_THREAD, cx), "`Shift+N`: back");
    assert_eq!(transport.unmatched(), Vec::<String>::new());
    assert_eq!(transport.unused(), Vec::<String>::new());
}

/// Threads read from GitHub reach their hosts in one update, when they can draw: not one for
/// their arrival (nothing to draw yet), one for their parsed bodies and one for their
/// highlighted hunks, each redrawing every host (a bot-heavy pull request's budget). A
/// head that moves then tells no host when no thread holds a suggestion.
#[gpui::test]
fn review_threads_are_told_once_when_they_can_draw(cx: &mut TestAppContext) {
    use lycoris_app::review::{PullHead, ReviewThreads, ReviewThreadsEvent};

    let (_app, transport, cx) = signed_in_elsewhere(review_thread_pages(), cx);
    let threads = cx.update(|window, cx| {
        gpui::AppContext::new(cx, |cx| ReviewThreads::new(hello_world(), 1347, window, cx))
    });
    cx.run_until_parked();
    // Each update: how many threads it names, and whether the first thread could draw.
    let told: Rc<RefCell<Vec<(usize, bool)>>> = Rc::default();
    let _events = cx.update(|_, cx| {
        let told = told.clone();
        cx.subscribe(&threads, move |threads, event, cx| {
            let ReviewThreadsEvent::Changed(ids) = event;
            let ready = threads.read(cx).is_ready(FIRST_THREAD);
            told.borrow_mut().push((ids.len(), ready));
        })
    });
    threads.update(cx, ReviewThreads::refresh);
    cx.run_until_parked();
    assert_eq!(graphql_count(&transport, "ReviewThreads"), 2);
    assert_eq!(
        *told.borrow(),
        [(0, true)],
        "one update for the new set of threads, with everything they draw with"
    );

    told.borrow_mut().clear();
    let head = PullHead {
        repo: hello_world(),
        branch: "fetch-scheduler".to_owned(),
        oid: "6dcb09b5b57875f334f61aebed695e2e4193db5e".parse().unwrap(),
    };
    threads.update(cx, |threads, cx| threads.set_head(Some(head), None, cx));
    cx.run_until_parked();
    assert_eq!(
        *told.borrow(),
        Vec::<(usize, bool)>::new(),
        "no thread holds a suggestion: the head redraws none"
    );
}

/// A conversation read that lands while the threads are being read is not dropped: that read
/// began before it and may miss a comment the conversation now shows, so the threads are read
/// once more when it lands (the delete after a merge left its confirming read unfollowed).
/// The same conversation asking twice costs one read, and none once the threads are newer.
#[gpui::test]
fn a_conversation_read_while_the_threads_are_read_is_followed_once(cx: &mut TestAppContext) {
    use lycoris_app::review::ReviewThreads;

    let mut pages = review_thread_pages();
    pages.extend(review_thread_pages());
    let (_app, transport, cx) = signed_in_elsewhere(pages, cx);
    let threads = cx.update(|window, cx| {
        gpui::AppContext::new(cx, |cx| ReviewThreads::new(hello_world(), 1347, window, cx))
    });
    cx.run_until_parked();
    assert_eq!(graphql_count(&transport, "ReviewThreads"), 0);

    // Both conversation reads are older than any read of the threads made below.
    let earlier = chrono::Utc::now() - chrono::Duration::seconds(10);
    let later = earlier + chrono::Duration::seconds(5);
    threads.update(cx, |threads, cx| {
        threads.follow_conversation(Some(earlier), cx);
        // The read is under way; a newer conversation lands, and says so twice.
        threads.follow_conversation(Some(later), cx);
        threads.follow_conversation(Some(later), cx);
    });
    cx.run_until_parked();
    assert_eq!(
        graphql_count(&transport, "ReviewThreads"),
        4,
        "the read under way, then one more for the newer conversation"
    );

    threads.update(cx, |threads, cx| {
        threads.follow_conversation(Some(later), cx);
    });
    cx.run_until_parked();
    assert_eq!(
        graphql_count(&transport, "ReviewThreads"),
        4,
        "already followed"
    );
}

/// `N` on another tab does not walk the hidden conversation: back on it, the
/// timeline is where it was.
#[gpui::test]
fn n_on_another_tab_leaves_the_conversation_where_it_was(cx: &mut TestAppContext) {
    let mut rest = vec![probe_pull()];
    rest.extend(fixture(CONVERSATION, two_reviews));
    rest.extend(review_thread_pages());
    // The Commits tab, once shown, reads the commits.
    rest.extend(fixture(COMMITS, |_| {}));
    let (app, _transport, cx) = signed_in(rest, cx);
    cx.simulate_resize(gpui::size(gpui::px(1280.), gpui::px(800.)));
    open(cx);
    shown(&app, cx);
    let on_screen = |id: &str, cx: &mut VisualTestContext| {
        redraw(cx);
        let selector: &'static str = Box::leak(format!("thread-{id}").into_boxed_str());
        cx.debug_bounds(selector)
            .is_some_and(|thread| thread.top() >= gpui::px(0.) && thread.top() < gpui::px(800.))
    };
    assert!(!on_screen(OUTDATED_THREAD, cx));

    // The Commits tab.
    press("alt-2", cx);
    press("n", cx);
    press("n", cx);
    press("alt-1", cx);

    assert!(
        !on_screen(OUTDATED_THREAD, cx),
        "`N` on the Commits tab walked the hidden conversation"
    );
}

/// A pull request whose reviews carry no inline comments never asks for review threads.
#[gpui::test]
fn a_pull_request_without_inline_comments_asks_for_no_threads(cx: &mut TestAppContext) {
    let mut rest = vec![probe_pull()];
    rest.extend(fixture(CONVERSATION, |exchange| {
        if exchange["request"]["body"]["operationName"] == "PullTimeline" {
            let review = &mut exchange["response"]["body"]["data"]["repository"]["pullRequest"]
                ["timelineItems"]["nodes"][1];
            review["comments"]["totalCount"] = json!(0);
            review["comments"]["nodes"] = json!([]);
        }
    }));
    let (app, transport, cx) = signed_in(rest, cx);
    open(cx);
    shown(&app, cx);
    cx.executor().advance_clock(lycoris_state::DETAIL_POLL / 2);
    cx.run_until_parked();
    assert_eq!(graphql_count(&transport, "ReviewThreads"), 0);
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

/// F5 asks for the threads again even when GitHub says the conversation has not
/// changed (a reply or a resolve changes the threads, not the conversation).
#[gpui::test]
fn f5_reads_the_threads_again_when_the_conversation_is_unchanged(cx: &mut TestAppContext) {
    // The probe answers with an ETag; F5's probe sends it and GitHub answers 304: the
    // conversation is unchanged, so neither the pull request nor its timeline is read again.
    let probe_with_etag = json!({
        "request": { "method": "GET", "url": PULL },
        "response": { "status": 200, "headers": { "etag": "W/\"f5\"" },
            "body": { "number": NUMBER, "state": "open", "updated_at": "2026-12-04T09:30:00Z" } }
    });
    let probe_unchanged = json!({
        "request": { "method": "GET", "url": PULL, "headers": { "if-none-match": "W/\"f5\"" } },
        "response": { "status": 304, "headers": { "etag": "W/\"f5\"" } }
    });
    let mut rest = vec![probe_with_etag.to_string()];
    rest.extend(fixture(CONVERSATION, two_reviews));
    rest.extend(review_thread_pages());
    rest.push(probe_unchanged.to_string());
    rest.extend(review_thread_pages());
    let (app, transport, cx) = signed_in(rest, cx);
    open(cx);
    shown(&app, cx);
    assert_eq!(graphql_count(&transport, "ReviewThreads"), 2);
    let timelines = graphql_count(&transport, "PullTimeline");

    press("f5", cx);
    cx.run_until_parked();

    assert_eq!(
        graphql_count(&transport, "PullTimeline"),
        timelines,
        "the conversation was unchanged"
    );
    assert_eq!(
        graphql_count(&transport, "PullDetail"),
        1,
        "nor the pull request"
    );
    assert_eq!(
        graphql_count(&transport, "ReviewThreads"),
        4,
        "both pages of the threads again"
    );
    assert_eq!(transport.unused(), Vec::<String>::new());
    // The Commits and Files tabs were never opened: F5 asks nothing for them.
    let tabs: Vec<String> = transport
        .requests()
        .iter()
        .map(|request| request.url().to_string())
        .filter(|url| url.contains("/files") || url.contains("/commits"))
        .collect();
    assert_eq!(tabs, Vec::<String>::new());
    assert_eq!(graphql_count(&transport, "PullCommits"), 0);
}

// ---------------------------------------------------------------------------------------
// On conversation comments, and the thread filters above the timeline

/// The viewer's own conversation comment (monalisa's "Thanks! Rebased on main.").
const OWN_COMMENT: &str = "IC_kwDOAAABmc000002";
const OWN_COMMENT_URL: &str =
    "https://api.github.com/repos/octocat/Hello-World/issues/comments/1000002";
/// hubot's conversation comment.
const HUBOT_COMMENT: &str = "IC_kwDOAAABmc000001";
/// The review thread the conversation's review draws (`review_threads.json`).
const DRAWN_THREAD: &str = "thread-PRRT_kwDOAAABmc000001";

fn timeline(app: &TestApp, cx: &mut VisualTestContext) -> Entity<Timeline> {
    shown(app, cx).read_with(cx, |detail, _| detail.timeline().clone())
}

/// Picks `label` in the timeline's open comment menu from the keyboard.
fn choose(label: &str, app: &TestApp, cx: &mut VisualTestContext) {
    let timeline = timeline(app, cx);
    for _ in 0..10 {
        let highlighted = timeline.read_with(cx, |timeline, cx| {
            timeline
                .open_menu_view()
                .and_then(|menu| menu.read(cx).highlighted_label())
        });
        if highlighted.as_deref() == Some(label) {
            press("enter", cx);
            return;
        }
        press("down", cx);
    }
    panic!("the menu has no `{label}`");
}

/// The node ids of the conversation comments the detail shows.
fn comment_ids(app: &TestApp, cx: &mut VisualTestContext) -> Vec<String> {
    shown(app, cx).read_with(cx, |detail, cx| {
        detail
            .conversation(cx)
            .map_or_else(Vec::new, |conversation| {
                conversation
                    .timeline
                    .iter()
                    .filter_map(|item| match item {
                        lycoris_github::TimelineItem::Comment(comment) => Some(comment.id.clone()),
                        _ => None,
                    })
                    .collect()
            })
    })
}

/// The conversation with hubot's comment as `edit` leaves it, and the threads.
fn conversation_with_hubot(edit: impl Fn(&mut Value)) -> Vec<String> {
    fn walk(value: &mut Value, edit: &dyn Fn(&mut Value)) {
        match value {
            Value::Object(object) => {
                if object.get("id").and_then(Value::as_str) == Some(HUBOT_COMMENT) {
                    edit(value);
                    return;
                }
                for child in object.values_mut() {
                    walk(child, edit);
                }
            }
            Value::Array(items) => {
                for child in items {
                    walk(child, edit);
                }
            }
            _ => {}
        }
    }
    let mut exchanges = vec![probe_pull()];
    exchanges.extend(fixture(CONVERSATION, |exchange| walk(exchange, &edit)));
    exchanges.extend(review_thread_pages());
    exchanges
}

/// Delete on the viewer's own comment asks once in its card: Cancel keeps it and sends
/// nothing; Delete takes it away before GitHub answers, and GitHub's 502 brings it back with
/// the refusal shown.
#[gpui::test]
fn deleting_an_own_comment_asks_once_cancel_keeps_it_and_a_502_brings_it_back(
    cx: &mut TestAppContext,
) {
    let mut rest = conversation();
    rest.push(exchange(
        json!({ "method": "DELETE", "url": OWN_COMMENT_URL }),
        502,
        json!({ "message": "Bad Gateway" }),
    ));
    let (app, transport, cx) = signed_in(rest, cx);
    open(cx);
    assert!(comment_ids(&app, cx).contains(&OWN_COMMENT.to_owned()));
    // The viewer's reply is the last comment, at the end of the timeline.
    timeline(&app, cx).update(cx, Timeline::scroll_to_end);
    redraw(cx);

    click(&format!("more-{OWN_COMMENT}"), cx);
    choose("Delete", &app, cx);
    assert!(drawn("comment-delete-question", cx), "asks first");
    click("comment-delete-cancel", cx);
    assert!(!drawn("comment-delete-question", cx), "Cancel closes it");
    assert!(writes(&transport).is_empty(), "Cancel sends nothing");
    assert!(comment_ids(&app, cx).contains(&OWN_COMMENT.to_owned()));

    click(&format!("more-{OWN_COMMENT}"), cx);
    choose("Delete", &app, cx);
    let seen = record_comments(&app, cx);
    click("comment-delete-confirm", cx);
    assert!(
        seen.borrow()
            .iter()
            .any(|bodies| !bodies.contains(&"Thanks! Rebased on main.".to_owned())),
        "gone before GitHub answered"
    );
    assert_eq!(
        writes(&transport),
        [("DELETE".to_owned(), OWN_COMMENT_URL.to_owned(), Value::Null)]
    );
    assert!(!drawn("comment-delete-question", cx), "asked once");
    assert!(
        comment_ids(&app, cx).contains(&OWN_COMMENT.to_owned()),
        "back after the refusal"
    );
    assert!(drawn("pull-detail-error", cx), "with GitHub's refusal");
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

/// Someone else's comment offers no Delete, and Hide… → a reason collapses it at once and
/// sends `minimizeComment` with that classifier
/// (<https://docs.github.com/en/graphql/reference/mutations#minimizecomment>).
#[gpui::test]
fn hide_on_another_persons_comment_collapses_it_with_the_reason(cx: &mut TestAppContext) {
    // The viewer may edit hubot's comment: a maintainer, who may hide it.
    let mut rest = conversation_with_hubot(|comment| comment["viewerCanUpdate"] = json!(true));
    rest.push(graphql(
        "MinimizeComment",
        json!({ "id": HUBOT_COMMENT, "classifier": "OFF_TOPIC" }),
        json!({ "minimizeComment": { "minimizedComment": { "isMinimized": true } } }),
    ));
    rest.extend(conversation_with_hubot(|comment| {
        comment["isMinimized"] = json!(true);
        comment["minimizedReason"] = json!("off-topic");
    }));
    let (app, transport, cx) = signed_in(rest, cx);
    open(cx);

    click(&format!("more-{HUBOT_COMMENT}"), cx);
    let mut labels = Vec::new();
    for _ in 0..10 {
        press("down", cx);
        let highlighted = timeline(&app, cx).read_with(cx, |timeline, cx| {
            timeline
                .open_menu_view()
                .and_then(|menu| menu.read(cx).highlighted_label())
        });
        labels.extend(highlighted.map(|label| label.to_string()));
    }
    assert!(
        labels.iter().any(|label| label == "Hide…")
            && !labels.iter().any(|label| label == "Delete"),
        "Hide, and no Delete on another person's comment: {labels:?}"
    );
    choose("Hide…", &app, cx);
    choose("Off topic", &app, cx);
    let hidden = shown(&app, cx).read_with(cx, |detail, cx| {
        detail.conversation(cx).and_then(|conversation| {
            conversation.timeline.iter().find_map(|item| match item {
                lycoris_github::TimelineItem::Comment(comment) if comment.id == HUBOT_COMMENT => {
                    Some(comment.minimized.clone())
                }
                _ => None,
            })
        })
    });
    assert_eq!(hidden, Some(Some("off-topic".to_owned())));
    assert!(
        !drawn(
            Box::leak(format!("more-{HUBOT_COMMENT}").into_boxed_str()),
            cx
        ),
        "collapsed to one line"
    );
    assert_eq!(
        graphql_operations(&transport)
            .iter()
            .filter(|operation| *operation == "MinimizeComment")
            .count(),
        1
    );
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

/// hubot's conversation comment and its review comment (the drawn thread's first), each with
/// its own page on GitHub.
const HUBOT_COMMENT_PAGE: &str =
    "https://github.com/octocat/Hello-World/pull/1347#issuecomment-1000001";
const HUBOT_REVIEW_COMMENT: &str = "PRRC_kwDOAAABmc000001";
const HUBOT_REVIEW_COMMENT_PAGE: &str =
    "https://github.com/octocat/Hello-World/pull/1347#discussion_r2000001";

/// Picks `label` in the open more menu of a review comment from the keyboard.
fn choose_in_thread(label: &str, app: &TestApp, cx: &mut VisualTestContext) {
    let threads = shown(app, cx).read_with(cx, |detail, _| detail.threads().clone());
    for _ in 0..10 {
        let highlighted = threads.read_with(cx, |threads, cx| {
            threads
                .open_menu_view()
                .and_then(|menu| menu.read(cx).highlighted_label())
        });
        if highlighted.as_deref() == Some(label) {
            press("enter", cx);
            return;
        }
        press("down", cx);
    }
    panic!("the thread menu has no `{label}`");
}

/// On comments: the more menu of a conversation comment and of a review comment in
/// its thread each hold "Copy link", which copies that comment's own page on GitHub and
/// opens nothing, and "Open on GitHub", which opens that page.
#[gpui::test]
fn a_comments_menu_copies_its_link_and_opens_it_on_github(cx: &mut TestAppContext) {
    let (app, transport, cx) = signed_in(conversation(), cx);
    cx.simulate_resize(gpui::size(gpui::px(1280.), gpui::px(800.)));
    open(cx);
    let copied = |cx: &mut VisualTestContext| cx.read_from_clipboard().and_then(|item| item.text());

    // The conversation comment, the first card of the timeline.
    click(&format!("more-{HUBOT_COMMENT}"), cx);
    choose("Copy link", &app, cx);
    assert_eq!(copied(cx).as_deref(), Some(HUBOT_COMMENT_PAGE));
    assert_eq!(cx.opened_url(), None, "copying opens nothing");
    click(&format!("more-{HUBOT_COMMENT}"), cx);
    choose("Open on GitHub", &app, cx);
    assert_eq!(cx.opened_url().as_deref(), Some(HUBOT_COMMENT_PAGE));
    assert_eq!(
        copied(cx).as_deref(),
        Some(HUBOT_COMMENT_PAGE),
        "opening copies nothing"
    );

    // The review comment: its thread is brought into view the way `N` does.
    timeline(&app, cx).update(cx, |timeline, cx| {
        timeline.walk_threads(true, cx);
    });
    redraw(cx);
    click(&format!("thread-more-{HUBOT_REVIEW_COMMENT}"), cx);
    choose_in_thread("Copy link", &app, cx);
    assert_eq!(copied(cx).as_deref(), Some(HUBOT_REVIEW_COMMENT_PAGE));
    assert_eq!(
        cx.opened_url().as_deref(),
        Some(HUBOT_COMMENT_PAGE),
        "copying opens nothing"
    );
    click(&format!("thread-more-{HUBOT_REVIEW_COMMENT}"), cx);
    choose_in_thread("Open on GitHub", &app, cx);
    assert_eq!(cx.opened_url().as_deref(), Some(HUBOT_REVIEW_COMMENT_PAGE));
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

/// A check another app reported unfolds on a click to its output, the summary and
/// the text each drawn as Markdown (their task boxes are the proof) and its annotations
/// listed under them, and folds again on the next click. The annotations are read on the
/// first unfold only, once; a check without output has nothing to unfold and reads nothing.
#[gpui::test]
fn a_third_party_check_shows_its_summary_text_and_annotations(cx: &mut TestAppContext) {
    let head = "6dcb09b5b57875f334f61aebed695e2e4193db5e";
    let checks = format!("https://api.github.com/repos/octocat/Hello-World/commits/{head}");
    let run = |id: u64, name: &str, conclusion: &str, output: Value| {
        json!({ "id": id, "name": name, "status": "completed", "conclusion": conclusion,
          "started_at": "2026-12-03T14:20:10Z", "completed_at": "2026-12-03T14:21:00Z",
          "details_url": null, "html_url": null, "app": { "slug": "ci-bot", "name": "CI bot" },
          "output": output })
    };
    let mut rest = conversation();
    rest.push(get(
        &format!("{checks}/check-runs?filter=latest&per_page=100"),
        json!({ "total_count": 2, "check_runs": [
            run(7, "lint", "failure", json!({ "title": "2 files need formatting",
              "summary": "- [x] Linted 40 files", "text": "- [ ] Format `src/parser.rs`",
              "annotations_count": 2 })),
            run(8, "coverage", "success", json!({ "title": null, "summary": null,
              "text": null, "annotations_count": 0 })),
        ] }),
    ));
    rest.push(commit_statuses(&checks, json!([])));
    let annotations_url =
        "https://api.github.com/repos/octocat/Hello-World/check-runs/7/annotations?per_page=100";
    rest.push(get(
        annotations_url,
        json!([
            { "path": "src/parser.rs", "start_line": 12, "end_line": 12,
              "annotation_level": "failure", "title": null, "message": "not formatted" },
            { "path": "src/lib.rs", "start_line": 3, "end_line": 4, "annotation_level": "warning",
              "title": "rustfmt", "message": "line too long\nsplit it at the comma" },
        ]),
    ));
    let (_app, transport, cx) = signed_in(rest, cx);
    let annotation_reads = |transport: &ReplayTransport| {
        transport
            .requests()
            .iter()
            .filter(|request| request.url().path().ends_with("/annotations"))
            .count()
    };
    open(cx);
    press("alt-3", cx);
    // A task box's selector ends in the offset of its mark, three bytes into `- [ ] …`.
    let (summary, text) = ("checks-summary-7-task-3", "checks-text-7-task-3");
    assert!(drawn("checks-other-7", cx), "the check is listed");
    assert!(!drawn(summary, cx) && !drawn(text, cx), "folded at first");

    assert_eq!(
        annotation_reads(&transport),
        0,
        "nothing is read while folded"
    );

    click("checks-other-7", cx);
    assert!(drawn(summary, cx), "the summary is drawn");
    assert!(drawn(text, cx), "the text is drawn under it");
    assert!(
        drawn("checks-annotation-7-0", cx),
        "the annotations are listed"
    );
    assert!(drawn("checks-annotation-7-1", cx));
    assert!(
        bounds_of("checks-annotations-7", cx).top() >= bounds_of(text, cx).bottom(),
        "under the text"
    );
    assert!(!drawn("checks-annotation-7-message-1", cx), "one line each");
    click("checks-annotation-7-more-1", cx);
    assert!(
        drawn("checks-annotation-7-message-1", cx),
        "a message of two lines opens under its row"
    );
    let below = |cx: &mut VisualTestContext| bounds_of("checks-other-8", cx).top();
    let unfolded = below(cx);

    click("checks-other-8", cx);
    assert_eq!(
        below(cx),
        unfolded,
        "a check without output unfolds nothing"
    );
    assert!(drawn(summary, cx), "and leaves the other open");

    click("checks-other-7", cx);
    assert!(!drawn(summary, cx) && !drawn(text, cx), "folded again");
    assert!(!drawn("checks-annotations-7", cx));
    assert!(below(cx) < unfolded, "the rows below move back up");

    click("checks-other-7", cx);
    assert!(
        drawn("checks-annotation-7-1", cx),
        "unfolded again from the cache"
    );
    assert_eq!(
        annotation_reads(&transport),
        1,
        "read once, for the check that reported annotations"
    );
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

/// The thread filters sit above the conversation; "Outdated" hides the (current) thread the
/// review draws, and pressing it again brings it back.
#[gpui::test]
fn the_thread_filters_above_the_conversation_hide_the_threads_they_exclude(
    cx: &mut TestAppContext,
) {
    let (_app, _transport, cx) = signed_in(conversation(), cx);
    open(cx);
    assert!(drawn(DRAWN_THREAD, cx), "the review draws its thread");
    assert!(drawn("timeline-threads-outdated", cx), "the bar is mounted");

    click("timeline-threads-outdated", cx);
    assert!(!drawn(DRAWN_THREAD, cx), "not outdated, so hidden");
    click("timeline-threads-outdated", cx);
    assert!(drawn(DRAWN_THREAD, cx), "shown again");

    click("timeline-threads-unresolved", cx);
    assert!(drawn(DRAWN_THREAD, cx), "unresolved, so still shown");
}

// ---------------------------------------------------------------------------------------
// Commit statuses in the Checks tab

/// A pull request whose CI reports through commit statuses has checks: each status is a row
/// among the other apps' checks, failed first, and the tab counts them. "Details" opens the
/// service's page (a web page only); a status without a page has no button. A long
/// description is cut before the button and leaves the context its width.
#[gpui::test]
fn commit_statuses_are_rows_of_the_checks_tab(cx: &mut TestAppContext) {
    let head = "6dcb09b5b57875f334f61aebed695e2e4193db5e";
    let checks = format!("https://api.github.com/repos/octocat/Hello-World/commits/{head}");
    let status = |id: u64, context: &str, state: &str, description: &str, target: Value| {
        json!({ "id": id, "context": context, "state": state, "description": description,
          "target_url": target, "created_at": "2026-12-03T14:20:10Z",
          "updated_at": "2026-12-03T14:21:00Z" })
    };
    let long = "The build failed in the packaging step. ".repeat(8);
    let mut rest = conversation();
    rest.push(get(
        &format!("{checks}/check-runs?filter=latest&per_page=100"),
        json!({ "total_count": 1, "check_runs": [
            { "id": 8, "name": "coverage", "status": "completed", "conclusion": "success",
              "started_at": "2026-12-03T14:20:10Z", "completed_at": "2026-12-03T14:21:00Z",
              "details_url": null, "html_url": null,
              "app": { "slug": "ci-bot", "name": "CI bot" },
              "output": { "title": null, "summary": null, "text": null, "annotations_count": 0 } }
        ] }),
    ));
    rest.push(commit_statuses(
        &checks,
        json!([
            status(
                21,
                "deploy/preview",
                "success",
                "Deployed",
                json!("file:///etc/passwd")
            ),
            status(
                22,
                "ci/build",
                "failure",
                &long,
                json!("https://ci.example.com/build/22")
            ),
            status(
                23,
                "ci/queue",
                "pending",
                "Waiting for a runner",
                Value::Null
            ),
        ]),
    ));
    let (_app, transport, cx) = signed_in(rest, cx);
    open(cx);
    press("alt-3", cx);

    assert!(!drawn("checks-empty", cx), "statuses are checks");
    assert!(
        drawn("tab-count Checks 4", cx),
        "one check run and three statuses"
    );
    // Failed, then pending, then passed; among the passed the check run comes first.
    let tops = [
        "checks-status-22",
        "checks-status-23",
        "checks-other-8",
        "checks-status-21",
    ]
    .map(|selector| bounds_of(selector, cx).top());
    assert!(
        tops.windows(2).all(|pair| pair[0] < pair[1]),
        "ordered by outcome: {tops:?}"
    );

    // The long description gives way: it ends before "Details", the row stays one row high
    // and the context starts its description where a short one starts.
    let row = bounds_of("checks-status-22", cx);
    let sentence = bounds_of("checks-status-sentence-22", cx);
    let details = bounds_of("checks-status-details-22", cx);
    assert!(
        sentence.right() <= details.left() && details.right() <= row.right(),
        "the description ends before the button: {sentence:?}, {details:?} in {row:?}"
    );
    assert_eq!(
        row.size.height,
        bounds_of("checks-other-8", cx).size.height,
        "one row high"
    );
    let short = bounds_of("checks-status-sentence-23", cx);
    assert!(
        (sentence.left() - short.left()).abs() < gpui::px(12.),
        "`ci/build` keeps its width beside the long description: {sentence:?}, {short:?}"
    );

    assert!(!drawn("checks-status-details-23", cx), "no page, no button");
    click("checks-status-details-21", cx);
    assert_eq!(cx.opened_url(), None, "a file: link is refused");
    click("checks-status-details-22", cx);
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://ci.example.com/build/22")
    );
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

/// Statuses are the whole of some repositories' CI: with no check run at all the tab lists
/// them instead of saying nothing ran.
#[gpui::test]
fn a_commit_with_statuses_alone_is_not_empty(cx: &mut TestAppContext) {
    let head = "6dcb09b5b57875f334f61aebed695e2e4193db5e";
    let checks = format!("https://api.github.com/repos/octocat/Hello-World/commits/{head}");
    let mut rest = conversation();
    rest.push(get(
        &format!("{checks}/check-runs?filter=latest&per_page=100"),
        json!({ "total_count": 0, "check_runs": [] }),
    ));
    rest.push(commit_statuses(
        &checks,
        json!([{ "id": 31, "context": "ci/build", "state": "success",
                 "description": "Build passed", "target_url": "https://ci.example.com/build/31",
                 "created_at": "2026-12-03T14:20:10Z", "updated_at": "2026-12-03T14:21:00Z" }]),
    ));
    let (_app, transport, cx) = signed_in(rest, cx);
    open(cx);
    press("alt-3", cx);
    assert!(drawn("checks-status-31", cx), "the status is listed");
    assert!(!drawn("checks-empty", cx));
    assert!(drawn("tab-count Checks 1", cx));
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

/// mkovac's approval in the fixture's timeline.
const APPROVAL: &str = "PRR_kwDOAAABmc000001";

/// Sets the state of the review `id` wherever it appears in `value`, an exchange.
fn set_review_state(value: &mut Value, id: &str, state: &str) {
    match value {
        Value::Object(fields) => {
            if fields.get("id").and_then(Value::as_str) == Some(id) && fields.contains_key("state")
            {
                fields.insert("state".to_owned(), json!(state));
            }
            fields
                .values_mut()
                .for_each(|field| set_review_state(field, id, state));
        }
        Value::Array(items) => items
            .iter_mut()
            .for_each(|item| set_review_state(item, id, state)),
        _ => {}
    }
}

/// The conversation as a viewer with write access reads it (`viewerPermission`), `edit`
/// applied to every exchange.
fn conversation_as_maintainer(edit: impl Fn(&mut Value)) -> Vec<String> {
    let mut exchanges = vec![probe_pull()];
    exchanges.extend(fixture(CONVERSATION, |exchange| {
        if exchange["request"]["body"]["operationName"] == "PullDetail" {
            exchange["response"]["body"]["data"]["repository"]["viewerPermission"] = json!("WRITE");
        }
        edit(exchange);
    }));
    exchanges.extend(review_thread_pages());
    exchanges
}

/// The review state the detail holds for `id`.
fn review_state(app: &TestApp, id: &str, cx: &mut VisualTestContext) -> Option<ReviewState> {
    shown(app, cx).read_with(cx, |detail, cx| {
        detail.conversation(cx).and_then(|conversation| {
            conversation.timeline.iter().find_map(|item| match item {
                lycoris_github::TimelineItem::Review(review) if review.id == id => {
                    Some(review.state)
                }
                _ => None,
            })
        })
    })
}

/// A maintainer dismisses mkovac's approval from the review's More menu: the dialog
/// sends nothing without a message, then `dismissPullRequestReview` with the review and the
/// message (<https://docs.github.com/en/graphql/reference/mutations#dismisspullrequestreview>),
/// and the review reads as dismissed, with nothing left to dismiss.
#[gpui::test]
fn a_maintainer_dismisses_an_approval_with_the_reason_github_requires(cx: &mut TestAppContext) {
    let mut rest = conversation_as_maintainer(|_| {});
    rest.push(graphql(
        "DismissPullRequestReview",
        json!({ "reviewId": APPROVAL, "message": "Approved before the API change" }),
        json!({ "dismissPullRequestReview": {
            "pullRequestReview": { "id": APPROVAL, "state": "DISMISSED" }
        } }),
    ));
    rest.extend(conversation_as_maintainer(|exchange| {
        set_review_state(exchange, APPROVAL, "DISMISSED");
    }));
    let (app, transport, cx) = signed_in(rest, cx);
    open(cx);
    assert_eq!(
        review_state(&app, APPROVAL, cx),
        Some(ReviewState::Approved)
    );

    click(&format!("more-{APPROVAL}"), cx);
    choose("Dismiss review…", &app, cx);
    assert!(drawn("review-dismiss-confirm", cx), "the dialog asks why");
    press("enter", cx);
    assert!(
        drawn("review-dismiss-confirm", cx),
        "no message, nothing sent: the dialog stays"
    );
    assert!(
        !graphql_operations(&transport)
            .iter()
            .any(|operation| operation == "DismissPullRequestReview")
    );

    cx.simulate_input("Approved before the API change");
    press("enter", cx);
    assert!(!drawn("review-dismiss-confirm", cx), "sent and closed");
    assert_eq!(
        graphql_operations(&transport)
            .iter()
            .filter(|operation| *operation == "DismissPullRequestReview")
            .count(),
        1
    );
    assert_eq!(
        review_state(&app, APPROVAL, cx),
        Some(ReviewState::Dismissed)
    );
    redraw(cx);
    assert!(
        !drawn(Box::leak(format!("more-{APPROVAL}").into_boxed_str()), cx),
        "a dismissed review offers no dismissal"
    );
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

/// Without write access to the repository a review has no More button: GitHub would refuse
/// the dismissal.
#[gpui::test]
fn a_viewer_without_write_access_is_not_offered_a_dismissal(cx: &mut TestAppContext) {
    let (app, _transport, cx) = signed_in(conversation(), cx);
    open(cx);
    assert_eq!(
        review_state(&app, APPROVAL, cx),
        Some(ReviewState::Approved)
    );
    assert!(!drawn(
        Box::leak(format!("more-{APPROVAL}").into_boxed_str()),
        cx
    ));
}

/// Esc in the title's field gives the title back and stays on the pull request: the field
/// passes Esc on, and the way back to the list used to take it too.
#[gpui::test]
fn escape_in_the_title_field_keeps_the_pull_request_open(cx: &mut TestAppContext) {
    let (app, transport, cx) = signed_in(conversation(), cx);
    open(cx);
    click("pull-detail-title", cx);
    assert!(!drawn("pull-detail-title", cx), "the field replaces it");
    press("escape", cx);
    assert!(drawn("pull-detail-title", cx), "Esc gives the title back");
    assert!(detail(&app, cx).is_some(), "still on the pull request");
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}
