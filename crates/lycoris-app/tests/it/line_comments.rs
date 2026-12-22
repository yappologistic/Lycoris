//! New review comments on lines of a pull request's Files tab, over the
//! full app: the line cursor and `Shift+C`, a range from `Shift+↓`, a press on a line number,
//! the inline composer ("Add review comment", "Add single comment", Cancel, "Suggest change"),
//! drafts, pending comments in place and refused writes.
//!
//! GitHub answers are lycoris-github's replay fixtures (`pull_conversation.json`,
//! `pull_files.json`, `pull_files_viewed.json`, `review_threads.json`) and the mutations of
//! <https://docs.github.com/en/graphql/reference/mutations#addpullrequestreview> and
//! `#addpullrequestreviewthread`, shaped as `reviews_writes.json` has them. Every request
//! body sent is compared as parsed JSON with exactly what GitHub must get.
//!
//! The diffs: `README.md` is `@@ -1,3 +1,4 @@` (context 1/1, old line 2 deleted, new lines 2
//! and 3 added, context 3/4); `src/backoff.rs` is a new file of three lines.

use gpui::{Entity, Modifiers, MouseButton, TestAppContext, VisualTestContext};
use lycoris_app::Screen;
use lycoris_app::pull_request_list::detail::files::PullFilesView;
use lycoris_app::pull_request_list::{PullRequestDetail, PullRequestsScreen};
use lycoris_git::RemoteRepo;
use lycoris_github::ReplayTransport;
use lycoris_state::{Draft, DraftItem, DraftKey, DraftSlot, GitHubDraftKey};
use lycoris_store::AccountKey;
use lycoris_ui::LineRef;
use serde_json::{Value, json};

use crate::pull_files::{github_files_tab, open, signed_in};
use crate::pull_request_list::widgets;
use crate::pull_requests::{graphql, review_thread_pages};
use crate::support::TestApp;

const NUMBER: u64 = 1347;
/// The pull request's node id and head in `pull_conversation.json`.
const PULL_ID: &str = "PR_kwDOAAABmc5xyz01";
const HEAD: &str = "6dcb09b5b57875f334f61aebed695e2e4193db5e";
/// The pending review GitHub starts.
const REVIEW: &str = "PRR_kwDOAAABmc000009";

// ---------------------------------------------------------------------------------------
// GitHub's answers

/// The viewer's pending review as `PendingReview` reads it: `comments` (as GitHub lists
/// them), or no review at all.
pub(crate) fn pending_read(comments: Option<Value>) -> String {
    let reviews = match comments {
        Some(nodes) => {
            let count = nodes.as_array().map_or(0, Vec::len);
            json!([{ "id": REVIEW, "databaseId": 9009, "body": "",
                "createdAt": "2026-12-05T09:30:00Z", "commit": { "oid": HEAD },
                "comments": { "totalCount": count, "nodes": nodes } }])
        }
        None => json!([]),
    };
    graphql(
        "PendingReview",
        json!({ "owner": "octocat", "name": "Hello-World", "number": NUMBER }),
        json!({
            "repository": { "pullRequest": { "id": PULL_ID, "headRefOid": HEAD,
                "reviews": { "nodes": reviews } } },
            "rateLimit": { "cost": 1, "remaining": 4990, "resetAt": "2026-12-05T11:00:00Z" }
        }),
    )
}

/// One comment of the pending review as GitHub lists it after the write.
fn listed(path: &str, line: u64, start: Option<u64>, body: &str) -> Value {
    json!({ "id": "PRRC_kwDOAAABmc000093", "databaseId": 9093, "body": body, "path": path,
        "line": line, "startLine": start, "originalLine": line, "originalStartLine": start,
        "outdated": false, "createdAt": "2026-12-05T09:31:00Z", "replyTo": null })
}

/// `addPullRequestReview` answered with a review (`state` PENDING, or COMMENTED for a single
/// comment).
fn review_added(state: &str) -> String {
    graphql(
        "AddPullRequestReview",
        json!({ "pullRequestId": PULL_ID }),
        json!({ "addPullRequestReview": { "pullRequestReview":
            { "id": REVIEW, "databaseId": 9009, "state": state } } }),
    )
}

/// The Files tab, the review read once a composer opens, the start of the review with the
/// comment, and the review read again with `comment` in it.
fn review_flow(comment: &Value) -> Vec<String> {
    let mut rest = github_files_tab();
    rest.push(pending_read(None));
    rest.push(review_added("PENDING"));
    rest.push(pending_read(Some(json!([comment]))));
    rest
}

/// The `variables` of every GraphQL request named `operation`, in order.
pub(crate) fn sent(transport: &ReplayTransport, operation: &str) -> Vec<Value> {
    transport
        .requests()
        .iter()
        .filter_map(|request| serde_json::from_slice::<Value>(request.body_bytes()).ok())
        .filter(|body| body["operationName"] == operation)
        .map(|body| body["variables"].clone())
        .collect()
}

// ---------------------------------------------------------------------------------------
// Driving the app

fn redraw(cx: &mut VisualTestContext) {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

fn drawn(selector: &str, cx: &mut VisualTestContext) -> bool {
    redraw(cx);
    let selector: &'static str = Box::leak(selector.to_owned().into_boxed_str());
    cx.debug_bounds(selector).is_some()
}

fn click(selector: &str, cx: &mut VisualTestContext) {
    redraw(cx);
    let selector: &'static str = Box::leak(selector.to_owned().into_boxed_str());
    let bounds = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("`{selector}` is drawn"));
    cx.simulate_click(bounds.center(), Modifiers::none());
    cx.run_until_parked();
}

fn detail(app: &TestApp, cx: &mut VisualTestContext) -> Entity<PullRequestDetail> {
    let screen = app.shell.read_with(cx, |shell, _| {
        shell
            .screen_view(Screen::PullRequests)
            .and_then(|view| view.downcast::<PullRequestsScreen>().ok())
            .expect("the Pull requests screen was built")
    });
    screen
        .read_with(cx, |screen, _| screen.detail().cloned())
        .expect("the detail is shown")
}

fn files(app: &TestApp, cx: &mut VisualTestContext) -> Entity<PullFilesView> {
    detail(app, cx).read_with(cx, |detail, _| detail.files().clone())
}

/// Opens #1347's Files tab with `path` shown and the keyboard in its diff, with keys only:
/// Alt+4, F6 to the diff, Ctrl+Alt+↓ to the file.
fn diff_of(path: &str, app: &TestApp, cx: &mut VisualTestContext) -> Entity<PullFilesView> {
    open(cx);
    cx.simulate_keystrokes("alt-4");
    redraw(cx);
    let tab = files(app, cx);
    let in_diff = |cx: &mut VisualTestContext| {
        cx.update(|window, cx| {
            let view = tab.read(cx).diff_view(cx);
            let focus = gpui::Focusable::focus_handle(view.read(cx), cx);
            focus.is_focused(window)
        })
    };
    for _ in 0..4 {
        if in_diff(cx) {
            break;
        }
        cx.simulate_keystrokes("f6");
        redraw(cx);
    }
    assert!(in_diff(cx), "F6 reaches the diff");
    for _ in 0..4 {
        if tab.read_with(cx, |tab, _| tab.selected() == Some(path)) {
            break;
        }
        cx.simulate_keystrokes("ctrl-alt-down");
        redraw(cx);
    }
    assert_eq!(
        tab.read_with(cx, |tab, _| tab.selected().map(str::to_owned)),
        Some(path.to_owned())
    );
    tab
}

/// The text of the open line composer.
fn composer_text(tab: &Entity<PullFilesView>, cx: &mut VisualTestContext) -> Option<String> {
    tab.read_with(cx, |tab, cx| {
        tab.comment_composer(cx)
            .map(|composer| composer.read(cx).text(cx).to_owned())
    })
}

/// The draft kept for a new comment on `path` ending at `line`.
fn draft(
    path: &str,
    line: u32,
    start_line: Option<u32>,
    right: bool,
    cx: &mut VisualTestContext,
) -> Option<Draft> {
    let key = DraftKey::GitHub(GitHubDraftKey {
        account: AccountKey::new("github.com", "ada"),
        repo: RemoteRepo {
            host: "github.com".to_owned(),
            owner: "octocat".to_owned(),
            name: "Hello-World".to_owned(),
        },
        item: DraftItem::Pull(NUMBER),
        slot: DraftSlot::NewThread {
            path: path.to_owned(),
            line,
            start_line,
            right,
            commits: None,
        },
    });
    cx.update(|_, cx| {
        lycoris_app::AppState::global(cx)
            .drafts
            .read(cx)
            .get(&key)
            .cloned()
    })
}

// ---------------------------------------------------------------------------------------
// Tests

/// Keys only: F6 into the diff, ↓ to the first line, Shift+C opens the composer under it
/// (focused, "Add review comment" first), typing and Ctrl+Enter start the pending review
/// with exactly that one line on the right side. The comment shows at once under its line
/// marked "Pending", the review counts it, and the composer is gone.
#[gpui::test]
fn keys_alone_add_a_review_comment_on_one_line(cx: &mut TestAppContext) {
    const BODY: &str = "Cap the shift at six?";
    let (app, transport, cx) = signed_in(
        widgets(),
        review_flow(&listed("src/backoff.rs", 1, None, BODY)),
        cx,
    );
    let tab = diff_of("src/backoff.rs", &app, cx);
    cx.simulate_keystrokes("down shift-c");
    redraw(cx);
    assert_eq!(
        tab.read_with(cx, |tab, _| tab
            .comment_lines()
            .map(|(path, start, end)| (path.to_owned(), start, end))),
        Some((
            "src/backoff.rs".to_owned(),
            LineRef::new(1),
            LineRef::new(1)
        )),
        "the composer is under new line 1"
    );
    assert!(drawn("line-comment", cx), "drawn in the diff");
    assert!(drawn("composer-comment", cx));
    assert!(drawn("composer-cancel", cx));
    cx.simulate_input(BODY);
    cx.simulate_keystrokes("ctrl-enter");
    redraw(cx);

    assert_eq!(
        sent(&transport, "AddPullRequestReview"),
        vec![json!({
            "pullRequestId": PULL_ID,
            "commitOid": HEAD,
            "threads": [{ "path": "src/backoff.rs", "line": 1, "side": "RIGHT", "body": BODY }],
        })],
        "a pending review (no event) started with the comment"
    );
    assert_eq!(composer_text(&tab, cx), None, "the composer closed");
    let pending = detail(&app, cx).read_with(cx, |detail, _| detail.pending_review().clone());
    assert_eq!(
        pending.read_with(cx, lycoris_state::PendingReview::comment_count),
        1,
        "the review counts it"
    );
    assert!(
        drawn("pending-comment PRRC_kwDOAAABmc000093", cx),
        "the comment is under its line, pending"
    );
    assert_eq!(
        draft("src/backoff.rs", 1, None, true, cx),
        None,
        "sent, so no draft"
    );
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

/// GitHub's file list is one commit older than the head the review knows: a line of it is not
/// sent as a line of the newer commit, where the same number may be another line.
#[gpui::test]
fn a_file_list_older_than_the_head_is_not_commented_on_at_the_head(cx: &mut TestAppContext) {
    const BODY: &str = "Cap the shift at six?";
    let older = "0".repeat(40);
    let mut flow: Vec<String> = github_files_tab()
        .into_iter()
        .map(|exchange| exchange.replace(&format!("ref={HEAD}"), &format!("ref={older}")))
        .collect();
    flow.push(pending_read(None));
    // The refused send reads the review again.
    flow.push(pending_read(None));
    let (app, transport, cx) = signed_in(widgets(), flow, cx);
    let tab = diff_of("src/backoff.rs", &app, cx);
    cx.simulate_keystrokes("down shift-c");
    redraw(cx);
    cx.simulate_input(BODY);
    cx.simulate_keystrokes("ctrl-enter");
    redraw(cx);
    assert_eq!(
        sent(&transport, "AddPullRequestReview"),
        Vec::<Value>::new(),
        "not sent to a commit the lines were not read at"
    );
    assert_eq!(composer_text(&tab, cx).as_deref(), Some(BODY));
    assert!(drawn("line-comment-error", cx), "and says so");
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

/// Shift+↓ from new line 2 of README.md to new line 3 picks a range, and the comment names
/// both ends: `startLine` 2 and `line` 3, both on the right.
#[gpui::test]
fn a_range_from_shift_down_is_sent_with_its_start_line(cx: &mut TestAppContext) {
    const BODY: &str = "These two read as one sentence.";
    let (app, transport, cx) = signed_in(
        widgets(),
        review_flow(&listed("README.md", 3, Some(2), BODY)),
        cx,
    );
    let tab = diff_of("README.md", &app, cx);
    // Context 1, deleted old 2, added new 2; then Shift+↓ to added new 3.
    cx.simulate_keystrokes("down down down shift-down shift-c");
    redraw(cx);
    assert_eq!(
        tab.read_with(cx, |tab, _| tab.comment_lines().map(|(_, s, e)| (s, e))),
        Some((LineRef::new(2), LineRef::new(3)))
    );
    cx.simulate_input(BODY);
    cx.simulate_keystrokes("ctrl-enter");
    redraw(cx);
    assert_eq!(
        sent(&transport, "AddPullRequestReview"),
        vec![json!({
            "pullRequestId": PULL_ID,
            "commitOid": HEAD,
            "threads": [{ "path": "README.md", "line": 3, "side": "RIGHT",
                "startLine": 2, "startSide": "RIGHT", "body": BODY }],
        })]
    );
    assert!(drawn("pending-comment PRRC_kwDOAAABmc000093", cx));
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

/// A press on the old line number of README.md's deleted line (the gutter, where the "+"
/// shows) opens the composer for it, on the left side; a deleted line offers no suggestion.
#[gpui::test]
fn a_deleted_line_is_commented_on_the_left(cx: &mut TestAppContext) {
    const BODY: &str = "Keep the exclamation mark?";
    let mut flow = github_files_tab();
    flow.push(pending_read(None));
    flow.push(review_added("PENDING"));
    flow.push(pending_read(Some(json!([listed(
        "README.md",
        2,
        None,
        BODY
    )]))));
    let (app, transport, cx) = signed_in(widgets(), flow, cx);
    let tab = diff_of("README.md", &app, cx);
    let view = tab.read_with(cx, PullFilesView::diff_view);
    redraw(cx);
    let row = view
        .read_with(cx, |view, _| view.line_bounds(LineRef::old(2)))
        .expect("the deleted line is drawn");
    // The old number is the first column of a read-only unified diff.
    let at = gpui::point(row.left() + gpui::px(2.), row.center().y);
    cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
    redraw(cx);
    assert_eq!(
        tab.read_with(cx, |tab, _| tab.comment_lines().map(|(_, s, e)| (s, e))),
        Some((LineRef::old(2), LineRef::old(2)))
    );
    assert!(
        !drawn("composer-suggest", cx),
        "nothing to suggest for a deleted line"
    );
    cx.simulate_input(BODY);
    cx.simulate_keystrokes("ctrl-enter");
    redraw(cx);
    assert_eq!(
        sent(&transport, "AddPullRequestReview"),
        vec![json!({
            "pullRequestId": PULL_ID,
            "commitOid": HEAD,
            "threads": [{ "path": "README.md", "line": 2, "side": "LEFT", "body": BODY }],
        })]
    );
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

/// "Suggest change" on src/backoff.rs's three new lines inserts a suggestion block holding
/// exactly their text, which is sent as written.
#[gpui::test]
fn suggest_change_inserts_the_lines_as_they_read(cx: &mut TestAppContext) {
    const LINES: &str = "pub fn delay(attempt: u32) -> u32 {\n    1 << attempt.min(6)\n}";
    let block = format!("```suggestion\n{LINES}\n```");
    let (app, transport, cx) = signed_in(
        widgets(),
        review_flow(&listed("src/backoff.rs", 3, Some(1), &block)),
        cx,
    );
    let tab = diff_of("src/backoff.rs", &app, cx);
    cx.simulate_keystrokes("down shift-down shift-down shift-c");
    redraw(cx);
    click("composer-suggest", cx);
    assert_eq!(composer_text(&tab, cx), Some(block.clone()));
    cx.simulate_keystrokes("ctrl-enter");
    redraw(cx);
    assert_eq!(
        sent(&transport, "AddPullRequestReview"),
        vec![json!({
            "pullRequestId": PULL_ID,
            "commitOid": HEAD,
            "threads": [{ "path": "src/backoff.rs", "line": 3, "side": "RIGHT",
                "startLine": 1, "startSide": "RIGHT", "body": block }],
        })]
    );
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

/// With no review pending, "Add single comment" posts the comment at once: a review of that
/// one comment with the event COMMENT, never a pending one, and nothing shows as pending.
#[gpui::test]
fn add_single_comment_posts_at_once_outside_a_review(cx: &mut TestAppContext) {
    const BODY: &str = "Typo: world.";
    let mut flow = github_files_tab();
    flow.push(pending_read(None));
    flow.push(review_added("COMMENTED"));
    // Then the review (still none pending) and the threads, which now hold the comment, are
    // read again.
    flow.push(pending_read(None));
    flow.extend(review_thread_pages());
    let (app, transport, cx) = signed_in(widgets(), flow, cx);
    let tab = diff_of("README.md", &app, cx);
    cx.simulate_keystrokes("down down down shift-c");
    redraw(cx);
    cx.simulate_input(BODY);
    redraw(cx);
    click("composer-action-0", cx);
    assert_eq!(
        sent(&transport, "AddPullRequestReview"),
        vec![json!({
            "pullRequestId": PULL_ID,
            "commitOid": HEAD,
            "event": "COMMENT",
            "threads": [{ "path": "README.md", "line": 2, "side": "RIGHT", "body": BODY }],
        })]
    );
    assert_eq!(composer_text(&tab, cx), None);
    let pending = detail(&app, cx).read_with(cx, |detail, _| detail.pending_review().clone());
    assert_eq!(
        pending.read_with(cx, lycoris_state::PendingReview::comment_count),
        0,
        "not part of a pending review"
    );
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

/// GitHub takes comments only on lines of a hunk: a line the diff does not show, and a key
/// press while the cursor is on no line, open nothing and send nothing.
#[gpui::test]
fn lines_outside_the_hunks_are_refused(cx: &mut TestAppContext) {
    let (app, transport, cx) = signed_in(widgets(), github_files_tab(), cx);
    let tab = diff_of("README.md", &app, cx);
    cx.simulate_keystrokes("shift-c");
    redraw(cx);
    assert_eq!(
        composer_text(&tab, cx),
        None,
        "the cursor is on no line yet"
    );
    let opened = tab.update_in(cx, |tab, window, cx| {
        tab.open_comment(LineRef::new(40), LineRef::new(40), window, cx)
    });
    assert!(!opened, "line 40 is in no hunk");
    let across = tab.update_in(cx, |tab, window, cx| {
        tab.open_comment(LineRef::new(1), LineRef::new(40), window, cx)
    });
    assert!(!across, "a range must stay in one hunk");
    assert_eq!(composer_text(&tab, cx), None);
    assert_eq!(sent(&transport, "PendingReview"), Vec::<Value>::new());
    assert_eq!(
        sent(&transport, "AddPullRequestReview"),
        Vec::<Value>::new()
    );
}

/// Keys typed in the composer are its text, even those the diff around it binds (space, `[`,
/// `]`). Esc closes the composer (and only it: the pull request stays) with what was typed
/// kept as the draft of those lines; Shift+C on the same line opens it again with the text,
/// and Cancel keeps it too.
#[gpui::test]
fn a_closed_composer_keeps_its_draft(cx: &mut TestAppContext) {
    const BODY: &str = "half [x]";
    let mut flow = github_files_tab();
    flow.push(pending_read(None));
    let (app, _transport, cx) = signed_in(widgets(), flow, cx);
    let tab = diff_of("src/backoff.rs", &app, cx);
    cx.simulate_keystrokes("down shift-c");
    redraw(cx);
    cx.simulate_keystrokes("h a l f space [ x ]");
    assert_eq!(
        composer_text(&tab, cx),
        Some(BODY.to_owned()),
        "typed as is"
    );
    cx.simulate_keystrokes("escape");
    redraw(cx);
    assert_eq!(composer_text(&tab, cx), None, "Esc closed it");
    assert!(
        drawn("pull-files", cx),
        "Esc closed only the composer, not the pull request"
    );
    assert_eq!(
        draft("src/backoff.rs", 1, None, true, cx),
        Some(Draft::text(BODY))
    );
    cx.simulate_keystrokes("shift-c");
    redraw(cx);
    assert_eq!(
        composer_text(&tab, cx),
        Some(BODY.to_owned()),
        "the draft is back"
    );
    click("composer-cancel", cx);
    assert_eq!(composer_text(&tab, cx), None);
    assert_eq!(
        draft("src/backoff.rs", 1, None, true, cx),
        Some(Draft::text(BODY))
    );
}

/// A comment GitHub refuses (here the head moved) comes back: the composer opens again under
/// its line with the text and the reason under it, the draft holds the text, and nothing is
/// left pending.
#[gpui::test]
fn a_refused_comment_comes_back_under_its_line(cx: &mut TestAppContext) {
    const BODY: &str = "Is six enough?";
    let mut flow = github_files_tab();
    flow.push(pending_read(None));
    flow.push(
        json!({
            "request": { "method": "POST", "url": "https://api.github.com/graphql",
                "body": { "operationName": "AddPullRequestReview" } },
            "response": { "status": 422,
                "body": { "message": "Validation Failed",
                    "errors": [{ "message": "commit_oid is not part of the pull request" }] } }
        })
        .to_string(),
    );
    let (app, transport, cx) = signed_in(widgets(), flow, cx);
    let tab = diff_of("src/backoff.rs", &app, cx);
    cx.simulate_keystrokes("down down shift-c");
    redraw(cx);
    cx.simulate_input(BODY);
    cx.simulate_keystrokes("ctrl-enter");
    redraw(cx);
    assert_eq!(sent(&transport, "AddPullRequestReview").len(), 1);
    assert_eq!(
        tab.read_with(cx, |tab, _| tab.comment_lines().map(|(_, s, e)| (s, e))),
        Some((LineRef::new(2), LineRef::new(2))),
        "the composer is back under new line 2"
    );
    assert_eq!(composer_text(&tab, cx), Some(BODY.to_owned()));
    assert!(drawn("line-comment-error", cx), "the reason is under it");
    assert_eq!(
        draft("src/backoff.rs", 2, None, true, cx),
        Some(Draft::text(BODY))
    );
    let pending = detail(&app, cx).read_with(cx, |detail, _| detail.pending_review().clone());
    assert_eq!(
        pending.read_with(cx, lycoris_state::PendingReview::comment_count),
        0,
        "rolled back"
    );
}

// ---------------------------------------------------------------------------------------
// A comment GitHub gave no clear answer to is looked up before it comes back

/// GitHub failing with a server error, which says nothing of whether it made the change.
fn server_error(operation: &str) -> String {
    json!({
        "request": { "method": "POST", "url": "https://api.github.com/graphql",
            "body": { "operationName": operation } },
        "response": { "status": 502, "body": { "message": "Server Error" } }
    })
    .to_string()
}

/// The pull request's review threads read again, with one more thread on `path` new line
/// `line` whose first comment is `body` when `body` is given.
fn threads_read_again(path: &str, line: u64, body: Option<&str>) -> Vec<String> {
    let mut pages = review_thread_pages();
    if let Some(body) = body
        && let Some(last) = pages.last_mut()
    {
        let mut page: Value = serde_json::from_str(last).unwrap();
        let threads =
            &mut page["response"]["body"]["data"]["repository"]["pullRequest"]["reviewThreads"];
        let mut thread = threads["nodes"][0].clone();
        thread["id"] = json!("PRRT_kwDOAAABmc000093");
        thread["path"] = json!(path);
        thread["line"] = json!(line);
        thread["originalLine"] = json!(line);
        thread["diffSide"] = json!("RIGHT");
        thread["isResolved"] = json!(false);
        thread["comments"]["totalCount"] = json!(1);
        let mut comment = thread["comments"]["nodes"][0].clone();
        comment["id"] = json!("PRRC_kwDOAAABmc000093");
        comment["body"] = json!(body);
        comment["bodyHTML"] = json!(format!("<p>{body}</p>"));
        thread["comments"]["nodes"] = json!([comment]);
        threads["nodes"].as_array_mut().unwrap().push(thread);
        let total = threads["totalCount"].as_u64().unwrap();
        threads["totalCount"] = json!(total + 1);
        *last = page.to_string();
    }
    pages
}

/// A review comment answered with a server error that GitHub did make: the threads and the
/// review are read again, find it, and it shows as pending. It does not come back as a draft
/// to send twice, and it was sent once.
#[gpui::test]
fn an_unanswered_comment_that_landed_shows_as_pending(cx: &mut TestAppContext) {
    const BODY: &str = "Is six enough?";
    let mut flow = github_files_tab();
    flow.push(pending_read(None));
    flow.push(server_error("AddPullRequestReview"));
    flow.push(pending_read(Some(json!([listed(
        "src/backoff.rs",
        2,
        None,
        BODY
    )]))));
    flow.extend(threads_read_again("src/backoff.rs", 2, Some(BODY)));
    let (app, transport, cx) = signed_in(widgets(), flow, cx);
    let tab = diff_of("src/backoff.rs", &app, cx);
    cx.simulate_keystrokes("down down shift-c");
    redraw(cx);
    cx.simulate_input(BODY);
    cx.simulate_keystrokes("ctrl-enter");
    redraw(cx);
    assert_eq!(sent(&transport, "AddPullRequestReview").len(), 1);
    assert_eq!(
        composer_text(&tab, cx),
        None,
        "nothing comes back to send again"
    );
    assert!(!drawn("line-comment-unsure", cx));
    assert!(!drawn("line-comment-error", cx));
    assert!(
        drawn("pending-comment PRRC_kwDOAAABmc000093", cx),
        "the comment GitHub made shows as pending"
    );
    assert_eq!(draft("src/backoff.rs", 2, None, true, cx), None);
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

/// A review comment whose connection failed before GitHub answered, and that the threads
/// read again do not show: it comes back under its line with its text and the quiet "may not
/// have been sent" note (not the refusal's), and the draft holds it.
#[gpui::test]
fn an_unanswered_comment_not_on_github_comes_back_as_maybe_unsent(cx: &mut TestAppContext) {
    const BODY: &str = "Is six enough?";
    let mut flow = github_files_tab();
    flow.push(pending_read(None));
    // No answer for the start: the transport fails as a dropped connection does.
    flow.push(pending_read(None));
    flow.extend(threads_read_again("src/backoff.rs", 2, None));
    let (app, transport, cx) = signed_in(widgets(), flow, cx);
    transport.allow_unmatched("the start of the review gets no answer");
    let tab = diff_of("src/backoff.rs", &app, cx);
    cx.simulate_keystrokes("down down shift-c");
    redraw(cx);
    cx.simulate_input(BODY);
    cx.simulate_keystrokes("ctrl-enter");
    redraw(cx);
    assert_eq!(sent(&transport, "AddPullRequestReview").len(), 1);
    assert_eq!(
        tab.read_with(cx, |tab, _| tab.comment_lines().map(|(_, s, e)| (s, e))),
        Some((LineRef::new(2), LineRef::new(2))),
        "the composer is back under new line 2"
    );
    assert_eq!(composer_text(&tab, cx), Some(BODY.to_owned()));
    assert!(drawn("line-comment-unsure", cx), "marked as maybe not sent");
    assert!(!drawn("line-comment-error", cx), "not as a refusal");
    assert_eq!(
        draft("src/backoff.rs", 2, None, true, cx),
        Some(Draft::text(BODY))
    );
    assert_eq!(
        transport.unmatched().len(),
        1,
        "only the start went unanswered"
    );
}

/// "Add single comment" answered with a server error that GitHub did post: the threads read
/// again show it, so nothing comes back to post twice.
#[gpui::test]
fn an_unanswered_single_comment_that_landed_is_not_handed_back(cx: &mut TestAppContext) {
    const BODY: &str = "Typo: world.";
    let mut flow = github_files_tab();
    flow.push(pending_read(None));
    flow.push(server_error("AddPullRequestReview"));
    flow.push(pending_read(None));
    flow.extend(threads_read_again("README.md", 2, Some(BODY)));
    let (app, transport, cx) = signed_in(widgets(), flow, cx);
    let tab = diff_of("README.md", &app, cx);
    cx.simulate_keystrokes("down down down shift-c");
    redraw(cx);
    cx.simulate_input(BODY);
    redraw(cx);
    click("composer-action-0", cx);
    redraw(cx);
    assert_eq!(sent(&transport, "AddPullRequestReview").len(), 1);
    assert_eq!(
        composer_text(&tab, cx),
        None,
        "nothing comes back to post again"
    );
    assert!(!drawn("line-comment-unsure", cx));
    assert!(!drawn("line-comment-error", cx));
    assert_eq!(draft("README.md", 2, None, true, cx), None);
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

/// The diff's context menu leads with the comment entry on a line GitHub takes comments on,
/// naming the line clicked, and choosing it opens the composer under that line. A hunk
/// header is no line: its menu has no comment entry.
#[gpui::test]
fn a_right_click_on_a_line_offers_to_comment_on_it(cx: &mut TestAppContext) {
    use crate::diff_menu::{choose, labels, right_click_first_header, right_click_line};

    let mut flow = github_files_tab();
    flow.push(pending_read(None));
    let (app, transport, cx) = signed_in(widgets(), flow, cx);
    let tab = diff_of("README.md", &app, cx);
    let pane = tab.read_with(cx, |tab, _| tab.diff_pane().clone());

    right_click_first_header(&pane, cx);
    assert_eq!(labels(&pane, cx), ["Copy"], "nothing to comment on");
    cx.simulate_keystrokes("escape");
    redraw(cx);
    assert_eq!(composer_text(&tab, cx), None);

    // Rows: header, context 1, old line 2 deleted, new lines 2 and 3 added, context.
    right_click_line(&pane, 4, cx);
    assert_eq!(
        labels(&pane, cx),
        ["Comment on line 3", "Copy", "Copy line"],
        "the line clicked, not the one the cursor was on"
    );
    choose(&pane, "Comment on line 3", cx);
    redraw(cx);
    assert_eq!(
        tab.read_with(cx, |tab, _| tab
            .comment_lines()
            .map(|(path, start, end)| (path.to_owned(), start, end))),
        Some(("README.md".to_owned(), LineRef::new(3), LineRef::new(3))),
        "the composer is under new line 3"
    );
    assert!(drawn("composer-comment", cx));
    assert_eq!(
        sent(&transport, "AddPullRequestReview"),
        Vec::<Value>::new(),
        "opening the composer sends nothing"
    );
}
