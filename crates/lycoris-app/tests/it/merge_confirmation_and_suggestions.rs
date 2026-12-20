//! Regression tests for the merge box's confirmation, a suggestion applied locally, and a
//! thread reply that could not be sent: each test states the behaviour expected and failed
//! (or was missing) before its fix.
//!
//! GitHub answers come from lycoris-github's `merge_pull_detail.json` (with its docs
//! `source`), edited per scene as `pull_merge.rs` does.

use std::sync::Arc;

use futures::FutureExt as _;
use gpui::{Modifiers, TestAppContext, VisualTestContext};
use lycoris_app::pull_request_list::PullRequestsScreen;
use lycoris_app::pull_requests::OpenPullRequest;
use lycoris_app::review::suggestions::{self, Applied, ApplyRequest};
use lycoris_app::{Screen, Shell};
use lycoris_git::{CoAuthor, RemoteRepo, Suggestion, SuggestionCommit};
use lycoris_github::{ReplayTransport, Transport};
use lycoris_state::{Draft, DraftItem, DraftKey, DraftSlot, GitHubDraftKey};
use lycoris_store::AccountKey;
use serde_json::{Value, json};

use crate::pull_request_list::{REVIEW_SEARCH, open_page, probe, search, widgets};
use crate::pull_requests::{repository, review_thread_pages};
use crate::repositories::{identity, quiet_inbox, sign_in, viewer};
use crate::support::{Dirs, test_services};

const MERGE_DETAIL: &str =
    include_str!("../../../lycoris-github/tests/fixtures/merge_pull_detail.json");

const NUMBER: u64 = 1347;
const PULL: &str = "https://api.github.com/repos/octocat/Hello-World/pulls/1347";
const MERGE: &str = "https://api.github.com/repos/octocat/Hello-World/pulls/1347/merge-async";
/// The head the viewer saw when the confirmation opened.
const SEEN: &str = "6dcb09b5b57875f334f61aebed695e2e4193db5e";
/// A head pushed while the confirmation was open.
const PUSHED: &str = "2222222222222222222222222222222222222222";

/// The pull request read, ready to squash-merge (as `pull_merge::ready`), its head `head`;
/// merged by ada when `merged`; then the review threads its inline comments make the detail
/// read.
fn read(head: &'static str, merged: bool) -> Vec<String> {
    let scenario: Value = serde_json::from_str(MERGE_DETAIL).unwrap();
    let mut exchanges: Vec<String> = scenario["exchanges"]
        .as_array()
        .unwrap()
        .iter()
        .map(|exchange| {
            let mut exchange = exchange.clone();
            if exchange["request"]["body"]["operationName"] == "PullDetail" {
                let repository = &mut exchange["response"]["body"]["data"]["repository"];
                repository["rebaseMergeAllowed"] = true.into();
                repository["viewerDefaultMergeMethod"] = "SQUASH".into();
                let pull = &mut repository["pullRequest"];
                pull["mergeStateStatus"] = "CLEAN".into();
                pull["reviewDecision"] = "APPROVED".into();
                pull["autoMergeRequest"] = Value::Null;
                pull["headRefOid"] = head.into();
                if merged {
                    pull["state"] = "MERGED".into();
                    pull["mergedAt"] = "2026-12-05T10:01:00Z".into();
                    pull["mergedBy"] = json!({ "login": "ada" });
                }
                pull["mergeChecks"]["contexts"]["nodes"] = json!([{ "__typename": "CheckRun",
                    "status": "COMPLETED", "conclusion": "SUCCESS", "isRequired": true }]);
            }
            exchange.to_string()
        })
        .collect();
    exchanges.extend(review_thread_pages());
    exchanges
}

/// What opening the app signed in as ada over ada/widgets, then the Pull requests screen and
/// #1347, asks before the pull request's own reads.
fn opening() -> Vec<String> {
    vec![
        viewer(),
        quiet_inbox(),
        repository(),
        probe(),
        open_page(Vec::new(), 0, None, None),
        search(REVIEW_SEARCH, Vec::new()),
        json!({
            "request": { "method": "GET", "url": PULL },
            "response": { "status": 200, "headers": { "etag": "W/\"p1\"" },
                "body": { "number": NUMBER, "state": "open", "updated_at": "2026-12-04T09:30:00Z" } }
        })
        .to_string(),
    ]
}

/// The app's folders and its open clone, kept for as long as the test runs.
type Kept = (Dirs, lycoris_testkit::TestRepo);

/// The app over ada/widgets serving `all`, signed in, with #1347 of octocat/Hello-World open.
fn open_detail<'a>(
    all: &[String],
    cx: &'a mut TestAppContext,
) -> (
    gpui::Entity<Shell>,
    Arc<ReplayTransport>,
    Kept,
    &'a mut VisualTestContext,
) {
    open_detail_over(widgets(), all, cx)
}

/// [`open_detail`] over `clone` (a clone of ada/widgets, as `widgets` makes it).
fn open_detail_over<'a>(
    clone: lycoris_testkit::TestRepo,
    all: &[String],
    cx: &'a mut TestAppContext,
) -> (
    gpui::Entity<Shell>,
    Arc<ReplayTransport>,
    Kept,
    &'a mut VisualTestContext,
) {
    let replay = Arc::new(
        ReplayTransport::from_json(&format!(r#"{{ "exchanges": [{}] }}"#, all.join(","))).unwrap(),
    );

    let dirs = Dirs::new();
    identity(clone.home());
    let paths = dirs.paths.clone();
    let home = clone.home().to_owned();
    let served: Arc<dyn Transport> = replay.clone();
    cx.update(|cx| {
        let mut services = test_services(Some(paths), Some(&home), cx);
        services.transport = served;
        let id = services
            .data
            .add_repo(clone.path(), chrono::Utc::now())
            .unwrap();
        services.data.mark_opened(id, chrono::Utc::now()).unwrap();
        lycoris_app::init(services, cx);
    });
    let (shell, cx) = cx.add_window_view(Shell::new);
    cx.run_until_parked();
    sign_in(cx);
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-3");
    cx.update(|window, cx| {
        window.dispatch_action(
            Box::new(OpenPullRequest {
                repo: RemoteRepo {
                    host: "github.com".to_owned(),
                    owner: "octocat".to_owned(),
                    name: "Hello-World".to_owned(),
                },
                number: NUMBER,
            }),
            cx,
        );
    });
    redraw(cx);
    (shell, replay, (dirs, clone), cx)
}

fn redraw(cx: &mut VisualTestContext) {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

fn click(selector: &'static str, cx: &mut VisualTestContext) {
    redraw(cx);
    let bounds = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("`{selector}` is drawn"));
    cx.simulate_click(bounds.center(), Modifiers::none());
    cx.run_until_parked();
}

/// A push that lands while the merge confirmation is open never merges under that
/// confirmation (the race `sha` exists to refuse): the confirmation closes with "This changed
/// on GitHub", nothing is sent, and merging again confirms, and sends, the new head.
#[gpui::test]
fn a_push_while_confirming_is_not_merged_under_the_old_confirmation(cx: &mut TestAppContext) {
    let mut all = opening();
    all.extend(read(SEEN, false));
    // A minute later the poll finds the pull request changed: a new head was pushed.
    all.push(
        json!({
            "request": { "method": "GET", "url": PULL, "headers": { "if-none-match": "W/\"p1\"" } },
            "response": { "status": 200, "headers": { "etag": "W/\"p2\"" },
                "body": { "number": NUMBER, "state": "open", "updated_at": "2026-12-05T10:00:00Z" } }
        })
        .to_string(),
    );
    all.extend(read(PUSHED, false));
    // Confirmed again on the new head: merged, and the write's confirmation reads the pull
    // request again.
    all.push(
        json!({
            "request": { "method": "PUT", "url": MERGE, "body": squash(PUSHED) },
            "response": { "status": 200, "body": { "status": "merged",
                "details": { "message": "Pull Request successfully merged", "sha": PUSHED } } }
        })
        .to_string(),
    );
    all.push(
        json!({
            "request": { "method": "GET", "url": PULL },
            "response": { "status": 200, "headers": { "etag": "W/\"p3\"" },
                "body": { "number": NUMBER, "state": "closed", "updated_at": "2026-12-05T10:01:00Z" } }
        })
        .to_string(),
    );
    all.extend(read(PUSHED, true));
    let (shell, replay, _kept, cx) = open_detail(&all, cx);
    // Scroll the conversation to the merge box.
    let screen = shell.read_with(cx, |shell, _| {
        shell
            .screen_view(Screen::PullRequests)
            .and_then(|view| view.downcast::<PullRequestsScreen>().ok())
            .expect("the Pull requests screen was built")
    });
    let detail = screen
        .read_with(cx, |screen, _| screen.detail().cloned())
        .expect("the detail is shown");
    let timeline = detail.read_with(cx, |detail, _| detail.timeline().clone());
    timeline.update(cx, lycoris_app::conversation::Timeline::scroll_to_end);
    redraw(cx);

    click("pull-merge-button", cx);
    assert!(
        cx.debug_bounds("pull-merge-confirm").is_some(),
        "the confirmation is open on head {SEEN}"
    );

    cx.executor().advance_clock(lycoris_state::DETAIL_POLL);
    cx.run_until_parked();
    redraw(cx);
    assert!(
        cx.debug_bounds("pull-merge-confirm").is_none(),
        "the confirmation of {SEEN} closed when {PUSHED} was pushed"
    );
    assert_eq!(
        detail
            .read_with(
                cx,
                lycoris_app::pull_request_list::PullRequestDetail::merge_error
            )
            .as_deref(),
        Some("This changed on GitHub: new commits were pushed. Review them, then confirm again."),
    );
    assert!(cx.debug_bounds("pull-merge-error").is_some(), "and says so");
    assert!(merges(&replay).is_empty(), "nothing was merged");

    // Merging again confirms the head now shown.
    click("pull-merge-button", cx);
    assert!(
        cx.debug_bounds("pull-merge-error").is_none(),
        "a new confirmation clears the notice"
    );
    click("pull-merge-confirm", cx);
    assert_eq!(
        merges(&replay),
        [squash(PUSHED)],
        "exactly the head confirmed"
    );
    assert_eq!(replay.unmatched(), Vec::<String>::new(), "unmatched");
    assert_eq!(replay.unused(), Vec::<String>::new(), "unused");
}

/// The documented squash-merge body for `head`, with GitHub's proposed message.
fn squash(head: &str) -> Value {
    json!({
        "sha": head, "merge_action": "direct_merge", "merge_method": "squash",
        "commit_title": "Back off fetches when the remote is rate limited (#1347)",
        "commit_message": "* Honour retry-after\n\n* Show the wait",
    })
}

/// The body of every merge sent, in order.
fn merges(replay: &ReplayTransport) -> Vec<Value> {
    replay
        .requests()
        .iter()
        .filter(|request| request.method().as_str() == "PUT" && request.url().as_str() == MERGE)
        .map(|request| serde_json::from_slice(request.body_bytes()).unwrap_or(Value::Null))
        .collect()
}

// ---------------------------------------------------------------------------------------
// A suggestion applied locally, checked with git

/// With the head branch checked out at the suggestion's head, applying it commits that one
/// file here (not on GitHub): the new commit is HEAD, carries GitHub's message and the
/// reviewer as `Co-authored-by`, leaves the tree clean, and is recorded so Ctrl+Z takes it
/// back.
#[gpui::test]
fn a_suggestion_applied_locally_is_one_commit_that_ctrl_z_takes_back(cx: &mut TestAppContext) {
    let (app, cx) = crate::support::TestApp::with_repo(
        "write src/lib.rs one\\ntwo\\nthree\nwrite README.md hi\ncommit initial",
        cx,
    );
    cx.run_until_parked();
    let repo = app.repo();
    let before = repo.rev_parse("HEAD");
    let branch = repo.git(&["branch", "--show-current"]).trim().to_owned();
    let model = crate::support::active_model(cx).expect("the repository is open");
    let request = ApplyRequest {
        repo: RemoteRepo {
            host: "github.com".to_owned(),
            owner: "octocat".to_owned(),
            name: "Hello-World".to_owned(),
        },
        branch,
        head: before.parse().unwrap(),
        suggestion: Suggestion {
            path: "src/lib.rs".to_owned(),
            start_line: 2,
            end_line: 2,
            replacement: vec!["TWO".to_owned()],
        },
        commit: SuggestionCommit {
            message: suggestions::DEFAULT_MESSAGE.to_owned(),
            co_authors: vec![CoAuthor {
                name: "Mona".to_owned(),
                email: "mona@example.com".to_owned(),
            }],
        },
    };
    let local = cx.update(|_, cx| suggestions::local_target(Some(&model), &request, cx));
    assert!(
        local.is_some(),
        "the head branch is checked out at the head"
    );

    let task = cx.update(|_, cx| suggestions::apply(request, local, cx));
    cx.run_until_parked();
    let applied = task.now_or_never().expect("the commit finished");
    let after = repo.rev_parse("HEAD");
    assert_eq!(applied, Ok(Applied::Locally(after.parse().unwrap())));
    assert_eq!(repo.rev_parse("HEAD^"), before, "one commit on the head");
    assert_eq!(
        repo.git(&["log", "-1", "--format=%B"]),
        "Apply suggestions from code review\n\nCo-authored-by: Mona <mona@example.com>\n\n"
    );
    assert_eq!(
        repo.git(&["show", "--name-only", "--format=", "HEAD"]),
        "src/lib.rs\n",
        "only the suggested file"
    );
    assert_eq!(repo.read("src/lib.rs"), b"one\nTWO\nthree\n");
    assert_eq!(
        repo.git(&["status", "--porcelain"]),
        "",
        "nothing left uncommitted"
    );

    cx.simulate_keystrokes("ctrl-z");
    cx.run_until_parked();
    assert_eq!(
        repo.rev_parse("HEAD"),
        before,
        "Ctrl+Z takes the commit back"
    );
}

// ---------------------------------------------------------------------------------------
// A thread reply is never lost

/// The pull request's detail, as the screen shows it.
fn detail_of(
    shell: &gpui::Entity<Shell>,
    cx: &mut VisualTestContext,
) -> gpui::Entity<lycoris_app::pull_request_list::PullRequestDetail> {
    shell.read_with(cx, |shell, cx| {
        let screen = shell
            .screen_view(Screen::PullRequests)
            .and_then(|view| view.downcast::<PullRequestsScreen>().ok())
            .expect("the Pull requests screen was built");
        screen
            .read(cx)
            .detail()
            .cloned()
            .expect("the detail is shown")
    })
}

/// A reply typed under a thread before the Review panel was ever opened, which cannot go
/// (here the pending review cannot be read: no access), comes back where it was written: the
/// thread's draft holds the text again (its field opens again and reads it, as
/// `drafts::a_thread_reply_draft_survives_a_restart_and_sending_clears_it` shows), a notice
/// says why, and no review was started blind.
#[gpui::test]
fn a_reply_that_could_not_be_sent_is_back_under_its_thread(cx: &mut TestAppContext) {
    const THREAD: &str = "PRRT_kwDOAAABmc000001";
    const REPLY: &str = "Capped at a second now.";
    let mut all = opening();
    all.extend(read(SEEN, false));
    all.push(
        json!({
            "request": { "method": "POST", "url": "https://api.github.com/graphql",
                "body": { "operationName": "PendingReview" } },
            "response": { "status": 403, "body": { "message": "Resource not accessible" } }
        })
        .to_string(),
    );
    let (shell, replay, _kept, cx) = open_detail(&all, cx);
    let threads = detail_of(&shell, cx).read_with(cx, |detail, _| detail.threads().clone());
    assert!(threads.read_with(cx, |threads, _| threads.thread(THREAD).is_some()));
    threads.update_in(cx, |threads, window, cx| {
        threads.open_reply(THREAD, window, cx);
    });
    cx.run_until_parked();
    cx.simulate_input(REPLY);
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-enter");
    cx.run_until_parked();

    let key = DraftKey::GitHub(GitHubDraftKey {
        account: AccountKey::new("github.com", "ada"),
        repo: RemoteRepo {
            host: "github.com".to_owned(),
            owner: "octocat".to_owned(),
            name: "Hello-World".to_owned(),
        },
        item: DraftItem::Pull(NUMBER),
        slot: DraftSlot::Reply(THREAD.to_owned()),
    });
    let draft = cx.update(|_, cx| {
        lycoris_app::AppState::global(cx)
            .drafts
            .read(cx)
            .get(&key)
            .cloned()
    });
    assert_eq!(
        draft,
        Some(Draft::text(REPLY)),
        "the text is the draft again"
    );
    let toast = crate::support::notices(cx)
        .read_with(cx, |notices, _| notices.current_toast().cloned())
        .expect("a notice says why");
    assert_eq!(
        toast.title.as_ref(),
        "Your reply wasn't sent. You don't have permission to do this on GitHub."
    );
    assert!(
        !replay.requests().iter().any(|request| {
            String::from_utf8_lossy(request.body_bytes()).contains("AddPullRequestReview")
        }),
        "no review was started without knowing whether one exists"
    );
}

/// A reply GitHub answered with a server error, whose words the viewer
/// already wrote on that thread days before ("Capped at the base, see below."). The threads
/// read again show only that earlier copy, which is not this reply: its text comes back as
/// the thread's draft. Before, any reply of the viewer's with the same words counted, and
/// the text was lost.
#[gpui::test]
fn a_reply_without_a_clear_answer_is_not_taken_for_an_earlier_copy(cx: &mut TestAppContext) {
    /// Lets the wall clock run again however the test ends.
    struct Release;
    impl Drop for Release {
        fn drop(&mut self) {
            lycoris_state::wall_clock::pin(None);
        }
    }
    const THREAD: &str = "PRRT_kwDOAAABmc000001";
    const REPLY: &str = "Capped at the base, see below.";
    let pending: Value = serde_json::from_str(include_str!(
        "../../../lycoris-github/tests/fixtures/reviews_pending.json"
    ))
    .unwrap();
    let with_review = pending["exchanges"][0].to_string();
    let mut all = opening();
    all.extend(read(SEEN, false));
    all.push(with_review.clone());
    all.push(
        json!({
            "request": { "method": "POST", "url": "https://api.github.com/graphql",
                "body": { "operationName": "AddPullRequestReviewThreadReply" } },
            "response": { "status": 502, "body": { "message": "Server Error" } }
        })
        .to_string(),
    );
    // Read again after the reply: the review as it was, the threads as they were.
    all.push(with_review);
    all.extend(review_thread_pages());
    let (shell, replay, _kept, cx) = open_detail(&all, cx);
    let threads = detail_of(&shell, cx).read_with(cx, |detail, _| detail.threads().clone());
    threads.update_in(cx, |threads, window, cx| {
        threads.open_reply(THREAD, window, cx);
    });
    cx.run_until_parked();
    cx.simulate_input(REPLY);
    cx.run_until_parked();
    lycoris_state::wall_clock::pin(Some(
        chrono::DateTime::parse_from_rfc3339("2026-12-05T10:00:00Z")
            .unwrap()
            .to_utc(),
    ));
    let _release = Release;
    cx.simulate_keystrokes("ctrl-enter");
    cx.run_until_parked();
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(5));
    cx.run_until_parked();

    let sent = replay
        .requests()
        .iter()
        .filter(|request| {
            String::from_utf8_lossy(request.body_bytes())
                .contains("AddPullRequestReviewThreadReply")
        })
        .count();
    assert_eq!(sent, 1, "sent once");
    let key = DraftKey::GitHub(GitHubDraftKey {
        account: AccountKey::new("github.com", "ada"),
        repo: RemoteRepo {
            host: "github.com".to_owned(),
            owner: "octocat".to_owned(),
            name: "Hello-World".to_owned(),
        },
        item: DraftItem::Pull(NUMBER),
        slot: DraftSlot::Reply(THREAD.to_owned()),
    });
    let draft = cx.update(|_, cx| {
        lycoris_app::AppState::global(cx)
            .drafts
            .read(cx)
            .get(&key)
            .cloned()
    });
    assert_eq!(
        draft,
        Some(Draft::text(REPLY)),
        "the earlier copy is not this reply: the text is the draft again"
    );
    assert_eq!(replay.unused(), Vec::<String>::new(), "read again as given");
}

// ---------------------------------------------------------------------------------------
// A suggestion commits in the open clone when it has the head checked out

/// The pull request's head branch is checked out at its head in the open repository, whose
/// `upstream` is the head repository: "Apply suggestion" commits there (with undo), and
/// sends nothing to GitHub.
#[gpui::test]
fn a_suggestion_commits_in_the_open_clone_that_has_the_head(cx: &mut TestAppContext) {
    let lines: Vec<String> = (1..=14).map(|n| format!("// line {n}")).collect();
    let clone = widgets();
    std::fs::create_dir_all(clone.path().join("src")).unwrap();
    std::fs::write(clone.path().join("src/backoff.rs"), lines.join("\n") + "\n").unwrap();
    clone.git(&["add", "src/backoff.rs"]);
    clone.git(&["commit", "-q", "-m", "Back off"]);
    clone.git(&["checkout", "-q", "-b", "fetch-scheduler"]);
    clone.git(&[
        "remote",
        "add",
        "upstream",
        "https://github.com/octocat/Hello-World.git",
    ]);
    let head: &'static str = Box::leak(clone.rev_parse("HEAD").into_boxed_str());

    let mut all = opening();
    let scenario: Value = serde_json::from_str(MERGE_DETAIL).unwrap();
    all.extend(
        read(head, false)
            .into_iter()
            .take(scenario["exchanges"].as_array().unwrap().len()),
    );
    for page in review_thread_pages() {
        let mut page: Value = serde_json::from_str(&page).unwrap();
        if let Some(nodes) = page
            .pointer_mut("/response/body/data/repository/pullRequest/reviewThreads/nodes")
            .and_then(Value::as_array_mut)
        {
            for node in nodes {
                if node["id"] == "PRRT_kwDOAAABmc000001" {
                    node["comments"]["nodes"][0]["body"] =
                        "Cap it:\n```suggestion\n    capped(jitter)\n```".into();
                }
            }
        }
        all.push(page.to_string());
    }
    let (shell, replay, kept, cx) = open_detail_over(clone, &all, cx);
    let threads = detail_of(&shell, cx).read_with(cx, |detail, _| detail.threads().clone());
    let comment = threads.read_with(cx, |threads, _| {
        threads.thread("PRRT_kwDOAAABmc000001").unwrap().comments[0]
            .id
            .clone()
    });
    assert_eq!(
        threads.read_with(cx, |threads, _| threads.suggestion_state(&comment)),
        Some(lycoris_app::review::SuggestionState::Ready)
    );

    threads.update(cx, |threads, cx| threads.apply_suggestion(&comment, cx));
    cx.run_until_parked();

    let repo = &kept.1;
    assert_eq!(
        repo.rev_parse("HEAD^"),
        head,
        "one commit on the head, here"
    );
    let file = String::from_utf8(repo.read("src/backoff.rs")).unwrap();
    assert_eq!(file.lines().nth(11), Some("    capped(jitter)"));
    assert!(
        repo.git(&["log", "-1", "--format=%B"])
            .contains("Co-authored-by: hubot"),
        "the reviewer is a co-author"
    );
    assert!(
        !replay.requests().iter().any(|request| {
            String::from_utf8_lossy(request.body_bytes()).contains("CreateCommitOnBranch")
        }),
        "nothing was committed on GitHub"
    );
}
