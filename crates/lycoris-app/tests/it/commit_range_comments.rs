//! Review comments and threads in the Files tab while a commit range is shown, over a real
//! clone: GitHub gets the line's place in the whole pull request at its head, a line it cannot
//! take says why, threads sit only where their line is certain, and drafts stay with the
//! commits they were written on.
//!
//! ada/widgets #7 has three commits over a.txt, twenty lines `line 1` … `line 20`:
//!
//! - `first` adds `added a` and `added b` after line 3 and changes line 10 to `ten`;
//! - `second` adds `top` as the first line and rewrites `added b` as `added B`;
//! - `third` changes `line 20` to `twenty`.
//!
//! So `added a` is line 4 in `first` and line 5 at the head.

use std::sync::Arc;

use gpui::{Entity, TestAppContext, VisualTestContext};
use lycoris_app::AppState;
use lycoris_app::pull_request_list::detail::files::{CommitRange, PullFilesView};
use lycoris_app::review::ReviewThreads;
use lycoris_git::RemoteRepo;
use lycoris_github::ReplayTransport;
use lycoris_state::PendingReview;
use lycoris_testkit::TestRepo;
use lycoris_ui::LineRef;
use serde_json::{Value, json};

use crate::line_comments::sent;
use crate::pull_files::{clone_github, signed_in_elsewhere};
use crate::pull_requests::{ORIGIN, exchange, graphql};
use crate::support::TestApp;

const REVIEW: &str = "PRR_7";

/// The clone, its commits tagged by name.
fn clone() -> TestRepo {
    let numbered = |edit: &dyn Fn(&mut Vec<String>)| {
        let mut lines: Vec<String> = (1..=20).map(|n| format!("line {n}")).collect();
        edit(&mut lines);
        lines.join("\n") + "\n"
    };
    let first = |lines: &mut Vec<String>| {
        lines[9] = "ten".to_owned();
        lines.splice(3..3, ["added a".to_owned(), "added b".to_owned()]);
    };
    let second = |lines: &mut Vec<String>| {
        first(lines);
        lines[4] = "added B".to_owned();
        lines.insert(0, "top".to_owned());
    };
    let third = |lines: &mut Vec<String>| {
        second(lines);
        *lines.last_mut().unwrap() = "twenty".to_owned();
    };
    let repo = TestRepo::new();
    let commit = |text: String, name: &str| {
        repo.write("a.txt", text);
        repo.git(&["add", "a.txt"]);
        repo.git(&["commit", "-q", "-m", name]);
        repo.git(&["tag", name]);
    };
    commit(numbered(&|_| {}), "base");
    repo.git(&["switch", "-q", "-c", "feature"]);
    commit(numbered(&first), "first");
    commit(numbered(&second), "second");
    commit(numbered(&third), "third");
    repo.git(&["remote", "add", "origin", ORIGIN]);
    repo.git(&["update-ref", "refs/remotes/origin/main", "base"]);
    repo
}

/// The viewer's pending review of #7, read while its head is `head`.
fn pending(head: &str, comments: Option<Value>) -> String {
    let reviews = match comments {
        Some(nodes) => json!([{ "id": REVIEW, "databaseId": 9, "body": "",
            "createdAt": "2026-12-05T09:30:00Z", "commit": { "oid": head },
            "comments": { "totalCount": nodes.as_array().map_or(0, Vec::len), "nodes": nodes } }]),
        None => json!([]),
    };
    graphql(
        "PendingReview",
        json!({ "owner": "ada", "name": "widgets", "number": 7 }),
        json!({
            "repository": { "pullRequest": { "id": "PR_7", "headRefOid": head,
                "reviews": { "nodes": reviews } } },
            "rateLimit": { "cost": 1, "remaining": 4990, "resetAt": "2026-12-05T11:00:00Z" }
        }),
    )
}

/// A thread of #7 on new line `line` of a.txt (`None` once outdated), written on line
/// `original` of `commit`.
fn thread(id: &str, line: Option<u64>, original: u64, commit: &str) -> Value {
    json!({
        "id": id, "path": "a.txt", "line": line, "originalLine": original,
        "startLine": null, "originalStartLine": null, "diffSide": "RIGHT", "startDiffSide": null,
        "isResolved": false, "isOutdated": line.is_none(), "subjectType": "LINE",
        "resolvedBy": null, "viewerCanResolve": true, "viewerCanUnresolve": false,
        "viewerCanReply": true,
        "comments": { "totalCount": 1, "nodes": [{
            "id": format!("{id}-1"), "fullDatabaseId": "1", "author": null, "body": "Why?",
            "bodyHTML": "<p>Why?</p>", "createdAt": "2026-12-02T09:01:00Z", "lastEditedAt": null,
            "diffHunk": "", "url": "https://github.com/ada/widgets/pull/7#discussion_r1",
            "pullRequestReview": null, "replyTo": null, "originalCommit": { "oid": commit },
            "isMinimized": false, "minimizedReason": null, "viewerCanUpdate": false,
            "viewerCanDelete": false, "viewerCanMinimize": false, "viewerCanUnminimize": false,
            "viewerCanReact": true, "viewerDidAuthor": false, "reactionGroups": []
        }] }
    })
}

fn threads_read(threads: &Value) -> String {
    graphql(
        "ReviewThreads",
        json!({ "owner": "ada", "name": "widgets", "number": 7 }),
        json!({
            "rateLimit": { "cost": 1, "remaining": 4990, "resetAt": "2026-12-05T11:00:00Z" },
            "repository": { "pullRequest": { "reviewThreads": {
                "totalCount": threads.as_array().map_or(0, Vec::len),
                "pageInfo": { "endCursor": null, "hasNextPage": false },
                "nodes": threads } } }
        }),
    )
}

/// The Files tab of #7 in a window of its own with the pending review and, when `threads`,
/// the review threads its detail would hand it; `rest` is served after the tab's own reads.
fn tab(
    repo: TestRepo,
    rest: Vec<String>,
    threads: bool,
    cx: &mut TestAppContext,
) -> (
    TestApp,
    Arc<ReplayTransport>,
    Entity<PullFilesView>,
    &mut VisualTestContext,
) {
    let (head, base) = (repo.rev_parse("feature"), repo.rev_parse("base"));
    let mut all = clone_github();
    all.extend(rest);
    let (app, transport, cx) = signed_in_elsewhere(repo, all, cx);
    let widgets = RemoteRepo {
        host: "github.com".to_owned(),
        owner: "ada".to_owned(),
        name: "widgets".to_owned(),
    };
    let (tab, cx) = cx.add_window_view(|window, cx| {
        PullFilesView::for_pull(widgets.clone(), 7, CommitRange::All, window, cx)
    });
    tab.update_in(cx, |tab, window, cx| {
        let context = AppState::global(cx).github.clone();
        let review = gpui::AppContext::new(cx, |cx| {
            let mut review = PendingReview::new(widgets.clone(), 7, context, cx);
            review.set_shown(true, cx);
            review
        });
        tab.set_pending_review(review, window, cx);
        if threads {
            let threads = gpui::AppContext::new(cx, |cx| {
                let mut threads = ReviewThreads::new(widgets, 7, window, cx);
                threads.refresh(cx);
                threads
            });
            tab.set_threads(Some(threads), cx);
        }
        tab.set_head("PR_7", &head, "main", &base, 1, cx);
        tab.set_shown(true, cx);
    });
    cx.run_until_parked();
    assert!(tab.read_with(cx, |tab, _| tab.is_local()), "the clone's");
    (app, transport, tab, cx)
}

fn redraw(cx: &mut VisualTestContext) {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

fn show(tab: &Entity<PullFilesView>, range: CommitRange, cx: &mut VisualTestContext) {
    tab.update(cx, |tab, cx| tab.set_range(range, cx));
    redraw(cx);
}

fn one(app: &TestApp, commit: &str) -> CommitRange {
    CommitRange::One(app.repo().rev_parse(commit))
}

/// Picks line `at` for a comment; whether the composer opened.
fn pick(tab: &Entity<PullFilesView>, at: LineRef, cx: &mut VisualTestContext) -> bool {
    let opened = tab.update_in(cx, |tab, window, cx| tab.open_comment(at, at, window, cx));
    redraw(cx);
    opened
}

fn text(tab: &Entity<PullFilesView>, cx: &mut VisualTestContext) -> Option<String> {
    tab.read_with(cx, |tab, cx| {
        tab.comment_composer(cx)
            .map(|composer| composer.read(cx).text(cx).to_owned())
    })
}

/// The lines something is drawn under.
fn annotated(tab: &Entity<PullFilesView>, cx: &mut VisualTestContext) -> Vec<LineRef> {
    tab.read_with(cx, |tab, cx| {
        let view = tab.diff_view(cx);
        let view = view.read(cx);
        view.annotations()
            .iter()
            .map(lycoris_ui::Annotation::at)
            .collect()
    })
}

/// `added a` is line 4 in the first commit: commented on there, GitHub gets line 5 of the
/// head. The pending comment is then under line 4 there and under line 5 of all commits. The
/// line the first commit deletes goes to its place on the merge base.
#[gpui::test]
fn a_comment_on_one_commit_is_sent_for_the_same_line_at_the_head(cx: &mut TestAppContext) {
    const BODY: &str = "Name it better?";
    let repo = clone();
    let head = repo.rev_parse("feature");
    let listed = json!([{ "id": "PRRC_1", "databaseId": 1, "body": BODY, "path": "a.txt",
        "line": 5, "startLine": null, "originalLine": 5, "originalStartLine": null,
        "outdated": false, "createdAt": "2026-12-05T09:31:00Z", "replyTo": null }]);
    let rest = vec![
        pending(&head, None),
        graphql(
            "AddPullRequestReview",
            json!({ "pullRequestId": "PR_7" }),
            json!({ "addPullRequestReview": { "pullRequestReview":
                { "id": REVIEW, "databaseId": 9, "state": "PENDING" } } }),
        ),
        pending(&head, Some(listed)),
    ];
    let (app, transport, tab, cx) = tab(repo, rest, false, cx);
    let first = one(&app, "first");
    show(&tab, first, cx);
    assert!(pick(&tab, LineRef::old(10), cx), "a deleted line");
    assert!(pick(&tab, LineRef::new(4), cx), "`added a`");
    assert_eq!(annotated(&tab, cx), [LineRef::new(4)], "the composer");
    cx.simulate_input(BODY);
    cx.simulate_keystrokes("ctrl-enter");
    redraw(cx);
    assert_eq!(
        sent(&transport, "AddPullRequestReview"),
        vec![json!({
            "pullRequestId": "PR_7",
            "commitOid": head,
            "threads": [{ "path": "a.txt", "line": 5, "side": "RIGHT", "body": BODY }],
        })]
    );
    assert_eq!(text(&tab, cx), None, "sent, so closed");
    assert_eq!(annotated(&tab, cx), [LineRef::new(4)], "pending, here");
    show(&tab, CommitRange::All, cx);
    assert_eq!(annotated(&tab, cx), [LineRef::new(5)], "and at the head");
    show(&tab, one(&app, "third"), cx);
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

/// "Since your last review": its new side is the head, so its lines go as they are; a line
/// that was only ever inside the pull request is deleted here but not by the pull request.
#[gpui::test]
fn since_the_last_review_takes_comments_at_the_head_and_says_why_not(cx: &mut TestAppContext) {
    const BODY: &str = "Why twenty?";
    let repo = clone();
    let head = repo.rev_parse("feature");
    let rest = vec![
        pending(&head, None),
        graphql(
            "AddPullRequestReview",
            json!({ "pullRequestId": "PR_7" }),
            json!({ "addPullRequestReview": { "pullRequestReview":
                { "id": REVIEW, "databaseId": 9, "state": "PENDING" } } }),
        ),
        pending(&head, Some(json!([]))),
    ];
    let (app, transport, tab, cx) = tab(repo, rest, false, cx);
    let since = CommitRange::Since(app.repo().rev_parse("first"));
    show(&tab, since, cx);
    assert!(!pick(&tab, LineRef::old(5), cx), "`added b`, gone since");
    assert_eq!(text(&tab, cx), None);
    assert!(
        cx.debug_bounds("line-comment-refused").is_some(),
        "the reason is under the line"
    );
    assert_eq!(annotated(&tab, cx), [LineRef::old(5)]);

    assert!(pick(&tab, LineRef::new(23), cx), "`twenty`");
    assert!(
        cx.debug_bounds("line-comment-refused").is_none(),
        "another line was picked"
    );
    cx.simulate_input(BODY);
    cx.simulate_keystrokes("ctrl-enter");
    redraw(cx);
    assert_eq!(
        sent(&transport, "AddPullRequestReview"),
        vec![json!({
            "pullRequestId": "PR_7",
            "commitOid": head,
            "threads": [{ "path": "a.txt", "line": 23, "side": "RIGHT", "body": BODY }],
        })]
    );
}

/// A line a later commit rewrote has no place on GitHub: said under it, nothing is sent, and
/// "Dismiss" takes the reason away.
#[gpui::test]
fn a_line_changed_later_says_so_under_it(cx: &mut TestAppContext) {
    let repo = clone();
    let head = repo.rev_parse("feature");
    let (app, transport, tab, cx) = tab(repo, vec![pending(&head, None)], false, cx);
    let first = one(&app, "first");
    show(&tab, first, cx);
    assert!(!pick(&tab, LineRef::new(5), cx), "`added b` is `added B`");
    assert_eq!(text(&tab, cx), None);
    assert_eq!(annotated(&tab, cx), [LineRef::new(5)]);
    // In the smallest window the reason wraps and its button stays in reach.
    cx.simulate_resize(gpui::size(gpui::px(800.), gpui::px(500.)));
    redraw(cx);
    let reason = cx.debug_bounds("line-comment-refused").unwrap();
    let dismiss = cx
        .debug_bounds("line-comment-refused-dismiss")
        .expect("the reason can be dismissed");
    assert!(reason.right() <= gpui::px(800.), "{reason:?}");
    assert!(
        dismiss.left() >= reason.left() && dismiss.right() <= reason.right(),
        "{dismiss:?} in {reason:?}"
    );
    cx.simulate_click(dismiss.center(), gpui::Modifiers::none());
    redraw(cx);
    assert_eq!(annotated(&tab, cx), []);
    assert_eq!(
        sent(&transport, "AddPullRequestReview"),
        Vec::<Value>::new()
    );
}

/// What is typed under line 5 of one view stays there: line 5 of another view starts empty,
/// and going back finds the text again.
#[gpui::test]
fn drafts_stay_with_the_commits_they_were_written_on(cx: &mut TestAppContext) {
    let repo = clone();
    let head = repo.rev_parse("feature");
    let (app, _transport, tab, cx) = tab(repo, vec![pending(&head, None)], false, cx);
    let second = one(&app, "second");
    show(&tab, second.clone(), cx);
    assert!(pick(&tab, LineRef::new(6), cx));
    cx.simulate_input("about the second commit");
    show(&tab, CommitRange::All, cx);
    assert_eq!(annotated(&tab, cx), [], "not under another view's line 6");
    assert!(pick(&tab, LineRef::new(6), cx));
    assert_eq!(text(&tab, cx).as_deref(), Some(""), "its own, empty draft");
    cx.simulate_input("about it all");
    show(&tab, second, cx);
    assert!(pick(&tab, LineRef::new(6), cx));
    assert_eq!(text(&tab, cx).as_deref(), Some("about the second commit"));
    show(&tab, CommitRange::All, cx);
    assert!(pick(&tab, LineRef::new(6), cx));
    assert_eq!(text(&tab, cx).as_deref(), Some("about it all"));
}

/// The pull request has a newer head than the lines were read at: GitHub would number the
/// comment on that one, so it is not sent and its text stays.
#[gpui::test]
fn a_comment_is_not_sent_for_another_head(cx: &mut TestAppContext) {
    const BODY: &str = "Still so?";
    let repo = clone();
    let newer = "9".repeat(40);
    let rest = vec![pending(&newer, None), pending(&newer, None)];
    let (_app, transport, tab, cx) = tab(repo, rest, false, cx);
    assert!(pick(&tab, LineRef::new(5), cx));
    cx.simulate_input(BODY);
    cx.simulate_keystrokes("ctrl-enter");
    redraw(cx);
    assert_eq!(
        sent(&transport, "AddPullRequestReview"),
        Vec::<Value>::new()
    );
    assert_eq!(text(&tab, cx).as_deref(), Some(BODY));
    assert!(cx.debug_bounds("line-comment-error").is_some());
}

/// GitHub refuses a comment written under one commit: it comes back under that commit's line,
/// not under the head's line it was sent for.
#[gpui::test]
fn a_refused_comment_comes_back_to_the_commit_it_was_written_on(cx: &mut TestAppContext) {
    const BODY: &str = "Hm";
    let repo = clone();
    let head = repo.rev_parse("feature");
    let rest = vec![
        pending(&head, None),
        exchange(
            json!({ "method": "POST", "url": "https://api.github.com/graphql",
                "body": { "operationName": "AddPullRequestReview" } }),
            422,
            json!({ "message": "Validation Failed" }),
        ),
    ];
    let (app, transport, tab, cx) = tab(repo, rest, false, cx);
    let first = one(&app, "first");
    show(&tab, first, cx);
    assert!(pick(&tab, LineRef::new(4), cx));
    cx.simulate_input(BODY);
    cx.simulate_keystrokes("ctrl-enter");
    redraw(cx);
    assert_eq!(sent(&transport, "AddPullRequestReview").len(), 1);
    assert_eq!(text(&tab, cx).as_deref(), Some(BODY));
    assert_eq!(annotated(&tab, cx), [LineRef::new(4)]);
}

/// Threads follow their line into every view where it is certain: on `added a` (line 5 of the
/// head) under line 4 of the first commit; on `added B` nowhere in the first commit; an
/// outdated one only on the commit it was written on.
#[gpui::test]
fn threads_sit_where_their_line_is_certain(cx: &mut TestAppContext) {
    let repo = clone();
    let head = repo.rev_parse("feature");
    let threads = json!([
        thread("T_a", Some(5), 5, &head),
        thread("T_b", Some(6), 6, &head),
        thread("T_old", None, 5, &repo.rev_parse("first")),
    ]);
    let rest = vec![pending(&head, None), threads_read(&threads)];
    let (app, _transport, tab, cx) = tab(repo, rest, true, cx);
    redraw(cx);
    assert_eq!(annotated(&tab, cx), [LineRef::new(5), LineRef::new(6)]);
    let (first, second) = (one(&app, "first"), one(&app, "second"));
    show(&tab, first, cx);
    assert_eq!(
        annotated(&tab, cx),
        [LineRef::new(4), LineRef::new(5)],
        "`added a`, and the outdated one where it was written"
    );
    show(&tab, second, cx);
    assert_eq!(annotated(&tab, cx), [LineRef::new(5), LineRef::new(6)]);
}

/// A commit is pushed while a comment on `added a` (line 5) is being written, and the diff
/// moves on to it: line 5 is `line 3` now. The first send says so instead of putting the
/// comment there; a second one is the user's word that the line is right.
#[gpui::test]
fn a_push_under_an_open_comment_is_said_before_it_lands_on_another_line(cx: &mut TestAppContext) {
    const BODY: &str = "Name it better?";
    let repo = clone();
    repo.git(&["switch", "-q", "-c", "next"]);
    let text_now = String::from_utf8(repo.read("a.txt")).unwrap();
    repo.write("a.txt", format!("above\n{text_now}"));
    repo.git(&["commit", "-q", "-am", "fourth"]);
    let newer = repo.rev_parse("next");
    let base = repo.rev_parse("base");
    let rest = vec![
        pending(&newer, None),
        graphql(
            "AddPullRequestReview",
            json!({ "pullRequestId": "PR_7" }),
            json!({ "addPullRequestReview": { "pullRequestReview":
                { "id": REVIEW, "databaseId": 9, "state": "PENDING" } } }),
        ),
        pending(&newer, Some(json!([]))),
    ];
    let (_app, transport, tab, cx) = tab(repo, rest, false, cx);
    assert!(pick(&tab, LineRef::new(5), cx), "`added a`");
    cx.simulate_input(BODY);
    tab.update(cx, |tab, cx| {
        tab.set_head("PR_7", &newer, "main", &base, 1, cx);
    });
    redraw(cx);

    cx.simulate_keystrokes("ctrl-enter");
    redraw(cx);
    assert_eq!(
        sent(&transport, "AddPullRequestReview"),
        Vec::<Value>::new(),
        "line 5 is another line by now"
    );
    assert_eq!(text(&tab, cx).as_deref(), Some(BODY), "nothing is lost");
    assert!(cx.debug_bounds("line-comment-error").is_some());

    cx.simulate_keystrokes("ctrl-enter");
    redraw(cx);
    let sent = sent(&transport, "AddPullRequestReview");
    assert_eq!(sent.len(), 1, "checked, so sent");
    assert_eq!(sent[0]["commitOid"], json!(newer));
}
