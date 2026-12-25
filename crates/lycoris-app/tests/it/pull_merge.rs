//! The merge box and the merge-status strip over the full app: merging
//! with each allowed method sends `merge-async` with the head seen and exactly the documented
//! body; a 409 reads "This changed on GitHub"; "Merging…" is drawn from the click, before
//! GitHub answers, and a merge GitHub runs in the background is followed only while the
//! conversation is shown, until it ends; auto-merge, the merge queue, updating, deleting and
//! restoring the branch round-trip; the strip sits above the other tabs; and a merge state
//! GitHub is still computing is read again at 2, 4 and 8 s, only while shown. Beside the
//! merge box: the sidebar's deployments and code owners, the reviewer picker's
//! suggestions and teams, and check-out disabled offline.
//!
//! GitHub answers are lycoris-github's replay fixtures (`merge_pull_detail.json`,
//! `merge_async.json`, `merge_writes.json`, `pull_commits.json`, each with its `source`):
//! docs.github.com/en/rest/pulls/pulls ("Merge a pull request asynchronously", "Get the status
//! of an asynchronous merge request"), /en/rest/git/refs and the GraphQL mutations
//! enablePullRequestAutoMerge and updatePullRequestBranch, read 2026-12-05; `reviewer_teams.json`
//! for the teams. Nothing goes to the network.

use std::sync::Arc;

use futures::FutureExt as _;
use futures::channel::oneshot;
use futures::future::BoxFuture;
use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext};
use lycoris_app::AppState;
use lycoris_app::Screen;
use lycoris_app::Shell;
use lycoris_app::pull_request_list::detail::files::OpenPullCommit;
use lycoris_app::pull_request_list::{DetailTab, PullRequestDetail, PullRequestsScreen};
use lycoris_app::pull_requests::OpenPullRequest;
use lycoris_git::RemoteRepo;
use lycoris_github::{ReplayTransport, Request, Response, Transport, TransportError};
use lycoris_state::{
    Draft, DraftItem, DraftKey, DraftSlot, GitHubDraftKey, MergeTone, RECHECK_DELAYS,
};
use lycoris_store::AccountKey;
use parking_lot::Mutex;
use serde_json::{Value, json};

use crate::pull_request_list::{PROBE, REVIEW_SEARCH, open_page, probe, search, widgets};
use crate::pull_requests::{get, graphql, repository, review_thread_pages};
use crate::repositories::{identity, quiet_inbox, sign_in, viewer};
use crate::support::{Dirs, TestApp, test_services};

const MERGE_DETAIL: &str =
    include_str!("../../../lycoris-github/tests/fixtures/merge_pull_detail.json");
const COMMITS: &str = include_str!("../../../lycoris-github/tests/fixtures/pull_commits.json");
const FILES: &str = include_str!("../../../lycoris-github/tests/fixtures/pull_files.json");
const VIEWED: &str = include_str!("../../../lycoris-github/tests/fixtures/pull_files_viewed.json");

const NUMBER: u64 = 1347;
pub(crate) const PULL: &str = "https://api.github.com/repos/octocat/Hello-World/pulls/1347";
pub(crate) const MERGE: &str =
    "https://api.github.com/repos/octocat/Hello-World/pulls/1347/merge-async";
pub(crate) const SHA: &str = "6dcb09b5b57875f334f61aebed695e2e4193db5e";
const PULL_ID: &str = "PR_kwDOAAABmc5xyz01";
const UUID: &str = "0d3f6c1e-6f43-4a5b-9a52-2f3c9d8e1a01";

// ---------------------------------------------------------------------------------------
// Fixtures

fn hello_world() -> RemoteRepo {
    RemoteRepo {
        host: "github.com".to_owned(),
        owner: "octocat".to_owned(),
        name: "Hello-World".to_owned(),
    }
}

/// The REST probe of the pull request, answered with ETag `etag`.
pub(crate) fn probe_pull(etag: &str) -> String {
    json!({
        "request": { "method": "GET", "url": PULL },
        "response": { "status": 200, "headers": { "etag": etag },
            "body": { "number": NUMBER, "state": "open", "updated_at": "2026-12-04T09:30:00Z" } }
    })
    .to_string()
}

/// The probe sent with `etag`, answered 304: nothing changed.
fn unchanged_probe(etag: &str) -> String {
    json!({
        "request": { "method": "GET", "url": PULL, "headers": { "if-none-match": etag } },
        "response": { "status": 304, "headers": { "etag": etag } }
    })
    .to_string()
}

/// The probe sent with `sent`, answered 200 with ETag `etag`: the pull request changed.
fn changed_probe(sent: &str, etag: &str) -> String {
    json!({
        "request": { "method": "GET", "url": PULL, "headers": { "if-none-match": sent } },
        "response": { "status": 200, "headers": { "etag": etag },
            "body": { "number": NUMBER, "state": "closed", "updated_at": "2026-12-05T10:00:00Z" } }
    })
    .to_string()
}

/// `merge_pull_detail.json`'s pull request and timeline, `edit` applied to the repository
/// object (the pull request is its `pullRequest`), then the review threads its inline
/// comments make the detail read.
pub(crate) fn read(edit: &dyn Fn(&mut Value)) -> Vec<String> {
    let scenario: Value = serde_json::from_str(MERGE_DETAIL).unwrap();
    let mut exchanges: Vec<String> = scenario["exchanges"]
        .as_array()
        .unwrap()
        .iter()
        .map(|exchange| {
            let mut exchange = exchange.clone();
            if exchange["request"]["body"]["operationName"] == "PullDetail" {
                edit(&mut exchange["response"]["body"]["data"]["repository"]);
            }
            exchange.to_string()
        })
        .collect();
    exchanges.extend(review_thread_pages());
    exchanges
}

/// What confirming a write asks: the probe without a validator (it cannot vouch for a value
/// just written) beside the pull request read with `edit`.
pub(crate) fn after_write(edit: &dyn Fn(&mut Value)) -> Vec<String> {
    let mut exchanges = vec![probe_pull("W/\"p1\"")];
    exchanges.extend(read(edit));
    exchanges
}

/// The probe (ETag `W/"p1"`), then the pull request read with `edit`.
pub(crate) fn opened(edit: &dyn Fn(&mut Value)) -> Vec<String> {
    let mut exchanges = vec![probe_pull("W/\"p1\"")];
    exchanges.extend(read(edit));
    exchanges
}

/// Ready to merge: clean, approved, no auto-merge, every method allowed, `method` the
/// viewer's last.
pub(crate) fn ready(method: &'static str) -> impl Fn(&mut Value) {
    move |repository: &mut Value| {
        repository["rebaseMergeAllowed"] = true.into();
        repository["viewerDefaultMergeMethod"] = method.into();
        let pull = &mut repository["pullRequest"];
        pull["mergeStateStatus"] = "CLEAN".into();
        pull["reviewDecision"] = "APPROVED".into();
        pull["autoMergeRequest"] = Value::Null;
        pull["mergeChecks"]["contexts"]["nodes"] = json!([{ "__typename": "CheckRun", "status": "COMPLETED", "conclusion": "SUCCESS", "isRequired": true }]);
    }
}

/// Merged by `ada`, its branch `deleted` or not.
pub(crate) fn merged(deleted: bool) -> impl Fn(&mut Value) {
    move |repository: &mut Value| {
        let pull = &mut repository["pullRequest"];
        pull["state"] = "MERGED".into();
        pull["mergedAt"] = "2026-12-05T10:00:00Z".into();
        pull["mergedBy"] = json!({ "login": "ada" });
        pull["autoMergeRequest"] = Value::Null;
        if deleted {
            pull["headRef"] = Value::Null;
        }
    }
}

pub(crate) fn merge_put(body: &Value, status: u16, answer: &Value) -> String {
    json!({
        "request": { "method": "PUT", "url": MERGE, "body": body },
        "response": { "status": status, "body": answer }
    })
    .to_string()
}

fn merge_status(answer: &Value) -> String {
    get(&format!("{MERGE}/{UUID}"), answer.clone())
}

pub(crate) fn merged_answer() -> Value {
    json!({ "status": "merged", "details": {
        "message": "Pull Request successfully merged",
        "sha": "e5bd3914e2e596debea16f433f57875b5b90bcd6"
    } })
}

fn pending_answer() -> Value {
    json!({ "status": "pending", "details": {
        "message": "The merge request was accepted and will run in the background.",
        "uuid": UUID, "merge_method": "squash", "merge_action": "direct_merge",
        "expected_head_sha": SHA, "bypass_rules": false
    } })
}

/// What opening the Pull requests screen over ada/widgets asks for its own list.
pub(crate) fn list() -> Vec<String> {
    vec![
        repository(),
        probe(),
        open_page(Vec::new(), 0, None, None),
        search(REVIEW_SEARCH, Vec::new()),
    ]
}

/// The collaborators of `owner/name`: none. Asked when a picker that suggests people opens
/// (the comment box asks only once focused, which an inactive test window never is).
fn collaborators(owner: &str, name: &str) -> String {
    graphql(
        "AssignableUsers",
        json!({ "owner": owner, "name": name, "search": "" }),
        json!({ "repository": { "assignableUsers": { "nodes": [] } } }),
    )
}

// ---------------------------------------------------------------------------------------
// The app, over a transport that can hold the merge's answer

/// Serves the replay, except that while `holding` is set every `PUT` (with `holding_deletes`,
/// every `DELETE`; with `holding_gets`, every `GET`; with `holding_all`, every request) waits
/// until [`Gate::release`]: what the app draws between a click and GitHub's answer, or before
/// GitHub answers anything.
pub(crate) struct Gate {
    replay: Arc<ReplayTransport>,
    holding: Mutex<bool>,
    holding_deletes: Mutex<bool>,
    holding_gets: Mutex<bool>,
    holding_all: Mutex<bool>,
    held: Mutex<Vec<Held>>,
}

/// A request the [`Gate`] holds, with where its answer goes.
type Held = (Request, oneshot::Sender<Result<Response, TransportError>>);

impl Gate {
    /// Holds every `GET` from now on.
    pub(crate) fn hold_gets(&self) {
        *self.holding_gets.lock() = true;
    }

    pub(crate) fn release(&self) {
        *self.holding.lock() = false;
        *self.holding_deletes.lock() = false;
        *self.holding_gets.lock() = false;
        *self.holding_all.lock() = false;
        for (request, answer) in std::mem::take(&mut *self.held.lock()) {
            let response = self
                .replay
                .send(request)
                .now_or_never()
                .unwrap_or_else(|| Err(TransportError::Other("not ready".into())));
            let _ = answer.send(response);
        }
    }
}

impl Transport for Gate {
    fn send(&self, request: Request) -> BoxFuture<'static, Result<Response, TransportError>> {
        let method = request.method().as_str();
        let held = *self.holding_all.lock()
            || (*self.holding.lock() && method == "PUT")
            || (*self.holding_deletes.lock() && method == "DELETE")
            || (*self.holding_gets.lock() && method == "GET");
        if !held {
            return self.replay.send(request);
        }
        let (sender, receiver) = oneshot::channel();
        self.held.lock().push((request, sender));
        async move {
            receiver
                .await
                .unwrap_or_else(|_| Err(TransportError::Other("dropped".into())))
        }
        .boxed()
    }
}

/// The app over ada/widgets, signed in, serving the list and `rest`, with octocat/Hello-World
/// #1347 open.
pub(crate) fn open_merge_box(
    rest: Vec<String>,
    cx: &mut TestAppContext,
) -> (TestApp, Arc<Gate>, &mut VisualTestContext) {
    open_pull(&hello_world(), rest, cx)
}

/// The app over ada/widgets, signed in, serving the list and `rest`, with `repo`'s #1347
/// open.
pub(crate) fn open_pull<'a>(
    repo: &RemoteRepo,
    rest: Vec<String>,
    cx: &'a mut TestAppContext,
) -> (TestApp, Arc<Gate>, &'a mut VisualTestContext) {
    open_pull_after(repo, rest, |_| {}, cx)
}

/// [`open_pull`], running `prepare` once signed in, before the pull request opens.
fn open_pull_after<'a>(
    repo: &RemoteRepo,
    rest: Vec<String>,
    prepare: impl FnOnce(&mut VisualTestContext),
    cx: &'a mut TestAppContext,
) -> (TestApp, Arc<Gate>, &'a mut VisualTestContext) {
    let mut all = vec![viewer(), quiet_inbox()];
    all.extend(list());
    all.extend(rest);
    let replay = Arc::new(
        ReplayTransport::from_json(&format!(r#"{{ "exchanges": [{}] }}"#, all.join(","))).unwrap(),
    );
    let gate = Arc::new(Gate {
        replay,
        holding: Mutex::new(false),
        holding_deletes: Mutex::new(false),
        holding_gets: Mutex::new(false),
        holding_all: Mutex::new(false),
        held: Mutex::new(Vec::new()),
    });
    let dirs = Dirs::new();
    let clone = widgets();
    identity(clone.home());
    let paths = dirs.paths.clone();
    let home = clone.home().to_owned();
    let served: Arc<dyn Transport> = gate.clone();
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
    prepare(cx);
    cx.simulate_keystrokes("ctrl-3");
    cx.update(|window, cx| {
        window.dispatch_action(
            Box::new(OpenPullRequest {
                repo: repo.clone(),
                number: NUMBER,
            }),
            cx,
        );
    });
    redraw(cx);
    let app = TestApp {
        dirs,
        repo: Some(clone),
        shell,
    };
    (app, gate, cx)
}

// ---------------------------------------------------------------------------------------
// Helpers

pub(crate) fn redraw(cx: &mut VisualTestContext) {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

pub(crate) fn drawn(selector: &'static str, cx: &mut VisualTestContext) -> bool {
    redraw(cx);
    cx.debug_bounds(selector).is_some()
}

pub(crate) fn click(selector: &'static str, cx: &mut VisualTestContext) {
    redraw(cx);
    let bounds = cx.debug_bounds(selector);
    assert!(bounds.is_some(), "`{selector}` is drawn");
    if let Some(bounds) = bounds {
        cx.simulate_click(bounds.center(), Modifiers::none());
        cx.run_until_parked();
    }
}

pub(crate) fn detail(app: &TestApp, cx: &mut VisualTestContext) -> Entity<PullRequestDetail> {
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

/// The merge box's headline, as the strip and the box draw it.
pub(crate) fn headline(app: &TestApp, cx: &mut VisualTestContext) -> Option<(MergeTone, String)> {
    detail(app, cx).read_with(cx, |detail, _| {
        detail
            .merge_status()
            .map(|status| (status.headline.tone, status.headline.title.clone()))
    })
}

/// Scrolls the conversation to its end, where the merge box is.
pub(crate) fn scroll_to_box(app: &TestApp, cx: &mut VisualTestContext) {
    let timeline = detail(app, cx).read_with(cx, |detail, _| detail.timeline().clone());
    timeline.update(cx, lycoris_app::conversation::Timeline::scroll_to_end);
    redraw(cx);
}

/// The JSON body of every request to `url` with `method`, in order.
pub(crate) fn bodies(gate: &Gate, method: &str, url: &str) -> Vec<Value> {
    gate.replay
        .requests()
        .iter()
        .filter(|request| request.method().as_str() == method && request.url().as_str() == url)
        .map(|request| serde_json::from_slice(request.body_bytes()).unwrap_or(Value::Null))
        .collect()
}

/// The variables of every GraphQL `operation` sent, in order.
fn variables(gate: &Gate, operation: &str) -> Vec<Value> {
    gate.replay
        .requests()
        .iter()
        .filter(|request| request.url().path() == "/graphql")
        .filter_map(|request| serde_json::from_slice::<Value>(request.body_bytes()).ok())
        .filter(|body| body["operationName"] == operation)
        .map(|body| body["variables"].clone())
        .collect()
}

fn reads_of(gate: &Gate, url: &str) -> usize {
    gate.replay
        .requests()
        .iter()
        .filter(|request| request.method().as_str() == "GET" && request.url().as_str() == url)
        .count()
}

pub(crate) fn assert_all_served(gate: &Gate) {
    assert_eq!(gate.replay.unmatched(), Vec::<String>::new(), "unmatched");
    assert_eq!(gate.replay.unused(), Vec::<String>::new(), "unused");
}

/// Lets the reads that follow a checkout go unanswered (`reason` says why the test cannot
/// name them): every request without an answer must start with one of `reads` (`GET url`),
/// and everything the test did serve must have been used.
pub(crate) fn allow_only_reads(gate: &Gate, reads: &[&str], reason: &'static str) {
    for request in gate.replay.unmatched() {
        assert!(
            reads.iter().any(|read| request.starts_with(read)),
            "unexpected request: {request}"
        );
    }
    assert_eq!(gate.replay.unused(), Vec::<String>::new(), "unused");
    gate.replay.allow_unmatched(reason);
}

/// Confirms a merge whose head branch is ticked for deletion, holding the delete until the
/// merge's own confirming read is done, then lets it go. A write confirmed while an earlier
/// write's confirming read runs drops that read (the scope's `on_write_event`), and the two
/// reads ask the same requests, so without the hold the order tasks run in would decide
/// which read is served which answer. The order between the merge's answer and its
/// confirming read stays free.
fn confirm_then_delete(gate: &Gate, cx: &mut VisualTestContext) {
    *gate.holding_deletes.lock() = true;
    click("pull-merge-confirm", cx);
    gate.release();
    cx.run_until_parked();
}

/// [`assert_all_served`] where #1347's confirming read (the probe, the pull request, its
/// timeline and the pages of its review threads) may be dropped by what follows the write,
/// so how much of it went out depends on the order tasks run in: all of it, part of it or
/// none of it. So every exchange is served except at most one probe of #1347 and at most one
/// read's GraphQL requests.
///
/// The end-of-test strict check cannot know this, so the transport is told (`reason`): this
/// assertion is the exact one.
fn assert_served_but_one_dropped_read(gate: &Gate, reason: &'static str) {
    assert_eq!(gate.replay.unmatched(), Vec::<String>::new(), "unmatched");
    let unused = gate.replay.unused();
    let probes = unused
        .iter()
        .filter(|line| **line == format!("GET {PULL}"))
        .count();
    let posts = unused
        .iter()
        .filter(|line| *line == "POST https://api.github.com/graphql")
        .count();
    // `read` is the GraphQL part of one confirming read: the pull request, its timeline and
    // the pages of its threads.
    let graphql_of_one_read = read(&|_| {}).len();
    assert!(
        probes <= 1 && posts <= graphql_of_one_read && probes + posts == unused.len(),
        "at most one confirming read goes unused; unused: {unused:?}"
    );
    gate.replay.allow_unused(reason);
}

// ---------------------------------------------------------------------------------------
// Merging

/// Opens a pull request ready to merge with `method` preferred, merges it through the box and
/// returns the merge's body; GitHub answers 200 merged and the pull request reads merged.
fn merge_with(method: &'static str, cx: &mut TestAppContext) -> Value {
    let mut rest = opened(&ready(method));
    let body = match method {
        "MERGE" => json!({
            "sha": SHA, "merge_action": "direct_merge", "merge_method": "merge",
            "commit_title": "Merge pull request #1347 from octocat/fetch-scheduler",
            "commit_message": "Back off fetches when the remote is rate limited",
        }),
        "SQUASH" => json!({
            "sha": SHA, "merge_action": "direct_merge", "merge_method": "squash",
            "commit_title": "Back off fetches when the remote is rate limited (#1347)",
            "commit_message": "* Honour retry-after\n\n* Show the wait",
        }),
        _ => json!({ "sha": SHA, "merge_action": "direct_merge", "merge_method": "rebase" }),
    };
    rest.push(merge_put(&body, 200, &merged_answer()));
    // The write's confirmation reads the pull request again.
    rest.extend(after_write(&merged(false)));
    let (app, gate, cx) = open_merge_box(rest, cx);
    assert_eq!(
        headline(&app, cx),
        Some((MergeTone::Success, "Ready to merge".to_owned()))
    );
    scroll_to_box(&app, cx);
    click("pull-merge-button", cx);
    assert!(drawn("pull-merge-confirm", cx));
    assert_eq!(
        drawn("pull-merge-title", cx),
        method != "REBASE",
        "a rebase has no commit message to edit"
    );
    assert!(
        !drawn("pull-merge-delete-after", cx),
        "the repository deletes merged branches itself"
    );
    click("pull-merge-confirm", cx);
    assert_eq!(
        headline(&app, cx),
        Some((MergeTone::Merged, "Merged into main by ada".to_owned()))
    );
    assert!(
        drawn("pull-merge-delete-branch", cx),
        "a merged pull request offers its branch"
    );
    assert_all_served(&gate);
    let sent = bodies(&gate, "PUT", MERGE);
    assert_eq!(sent.len(), 1);
    assert_eq!(
        sent[0], body,
        "exactly the documented body, with the head seen"
    );
    assert!(
        gate.replay
            .requests()
            .iter()
            .all(|request| request.method().as_str() != "DELETE"),
        "GitHub deletes the branch, not the app"
    );
    sent[0].clone()
}

#[gpui::test]
fn a_merge_commit_sends_the_head_seen_and_the_proposed_message(cx: &mut TestAppContext) {
    merge_with("MERGE", cx);
}

#[gpui::test]
fn a_squash_merge_sends_the_head_seen_and_the_squash_message(cx: &mut TestAppContext) {
    merge_with("SQUASH", cx);
}

#[gpui::test]
fn a_rebase_merge_sends_the_head_seen_and_no_message(cx: &mut TestAppContext) {
    merge_with("REBASE", cx);
}

/// "Delete the branch after merging", offered where the repository keeps merged branches:
/// ticked, the merge is followed by exactly one delete of the head branch.
///
/// The read that confirms the merge answers with the fixture's own `deleteBranchOnMerge`
/// (true), and whether it lands before or after the merge's answer is handled depends on the
/// order tasks run in: the tick as confirmed decides, under every order (several seeds).
#[gpui::test(iterations = 12)]
fn the_branch_ticked_for_deletion_is_deleted_once_merged(cx: &mut TestAppContext) {
    let refs = "https://api.github.com/repos/octocat/Hello-World/git/refs";
    let keeps_branches = |repository: &mut Value| {
        ready("SQUASH")(repository);
        repository["deleteBranchOnMerge"] = false.into();
    };
    let mut rest = opened(&keeps_branches);
    rest.push(merge_put(
        &json!({ "sha": SHA, "merge_action": "direct_merge", "merge_method": "squash" }),
        200,
        &merged_answer(),
    ));
    // Each write is confirmed by a read: merged, then the branch gone.
    rest.extend(after_write(&merged(false)));
    rest.push(
        json!({
            "request": { "method": "DELETE", "url": format!("{refs}/heads/fetch-scheduler") },
            "response": { "status": 204 }
        })
        .to_string(),
    );
    rest.extend(after_write(&merged(true)));
    let (app, gate, cx) = open_merge_box(rest, cx);
    scroll_to_box(&app, cx);
    click("pull-merge-button", cx);
    click("pull-merge-delete-after", cx);
    confirm_then_delete(&gate, cx);
    assert_eq!(
        bodies(&gate, "DELETE", &format!("{refs}/heads/fetch-scheduler")).len(),
        1,
        "the head branch is deleted once"
    );
    assert_all_served(&gate);
    assert!(
        drawn("pull-merge-restore-branch", cx),
        "deleted: restore offered"
    );
}

#[gpui::test]
fn a_merge_already_pending_on_github_reads_this_changed_on_github(cx: &mut TestAppContext) {
    let mut rest = opened(&ready("SQUASH"));
    rest.push(merge_put(
        &json!({ "sha": SHA, "merge_action": "direct_merge", "merge_method": "squash" }),
        409,
        &json!({ "message": "A merge request is already enqueued for this pull request.", "status": "409" }),
    ));
    // The refusal reads the pull request again (the probe still has its ETag).
    rest.push(unchanged_probe("W/\"p1\""));
    let (app, gate, cx) = open_merge_box(rest, cx);
    scroll_to_box(&app, cx);
    click("pull-merge-button", cx);
    click("pull-merge-confirm", cx);
    assert_eq!(
        detail(&app, cx)
            .read_with(cx, PullRequestDetail::merge_error)
            .as_deref(),
        Some("This changed on GitHub; refresh and try again.")
    );
    assert!(drawn("pull-merge-error", cx));
    assert!(
        drawn("pull-merge-button", cx),
        "the box is back to its buttons, nothing marked merged"
    );
    assert_all_served(&gate);
}

#[gpui::test]
fn merging_shows_at_once_and_a_background_merge_is_followed_only_while_shown(
    cx: &mut TestAppContext,
) {
    let mut rest = opened(&ready("SQUASH"));
    rest.push(merge_put(
        &json!({ "sha": SHA, "merge_action": "direct_merge", "merge_method": "squash" }),
        202,
        &pending_answer(),
    ));
    // Accepted: the write's confirmation reads the pull request (still open), then the merge
    // is asked about every two seconds while shown.
    rest.extend(after_write(&ready("SQUASH")));
    rest.push(merge_status(&pending_answer()));
    rest.push(merge_status(&merged_answer()));
    // Merged in the background: the pull request is read again.
    rest.push(changed_probe("W/\"p1\"", "W/\"p2\""));
    rest.extend(read(&merged(false)));
    let commits: Value = serde_json::from_str(COMMITS).unwrap();
    rest.extend(
        commits["exchanges"]
            .as_array()
            .unwrap()
            .iter()
            .map(Value::to_string),
    );
    let (app, gate, cx) = open_merge_box(rest, cx);
    scroll_to_box(&app, cx);
    click("pull-merge-button", cx);
    *gate.holding.lock() = true;
    click("pull-merge-confirm", cx);
    assert!(
        drawn("pull-merge-merging", cx),
        "\"Merging…\" is drawn before GitHub answers"
    );
    assert_eq!(gate.held.lock().len(), 1, "the merge is still unanswered");
    gate.release();
    redraw(cx);
    assert!(
        drawn("pull-merge-merging", cx),
        "still merging in the background"
    );
    let status = format!("{MERGE}/{UUID}");
    assert_eq!(reads_of(&gate, &status), 0);

    // Another tab: the merge box is hidden and nothing is asked.
    cx.simulate_keystrokes("alt-2");
    redraw(cx);
    cx.executor().advance_clock(lycoris_state::MERGE_POLL * 10);
    redraw(cx);
    assert_eq!(
        reads_of(&gate, &status),
        0,
        "a hidden merge box asks nothing"
    );

    cx.simulate_keystrokes("alt-1");
    redraw(cx);
    cx.executor().advance_clock(lycoris_state::MERGE_POLL);
    redraw(cx);
    assert_eq!(reads_of(&gate, &status), 1);
    cx.executor().advance_clock(lycoris_state::MERGE_POLL);
    redraw(cx);
    assert_eq!(reads_of(&gate, &status), 2);
    assert_eq!(
        headline(&app, cx),
        Some((MergeTone::Merged, "Merged into main by ada".to_owned()))
    );
    cx.executor().advance_clock(lycoris_state::MERGE_POLL * 10);
    redraw(cx);
    assert_eq!(reads_of(&gate, &status), 2, "the poll stopped once merged");
    assert_all_served(&gate);
}

/// A merge GitHub fails in the background ends the poll: "Merging…" gives way to the
/// buttons with GitHub's reason, and the status is never asked again.
#[gpui::test]
fn a_background_merge_that_fails_stops_the_poll_and_says_why(cx: &mut TestAppContext) {
    let reason = "Head branch was modified. Review and try the merge again.";
    let mut rest = opened(&ready("SQUASH"));
    rest.push(merge_put(
        &json!({ "sha": SHA, "merge_action": "direct_merge", "merge_method": "squash" }),
        202,
        &pending_answer(),
    ));
    rest.extend(after_write(&ready("SQUASH")));
    rest.push(merge_status(
        &json!({ "status": "failed", "details": { "message": reason } }),
    ));
    // The failure reads the pull request again: unchanged.
    rest.push(unchanged_probe("W/\"p1\""));
    let (app, gate, cx) = open_merge_box(rest, cx);
    scroll_to_box(&app, cx);
    click("pull-merge-button", cx);
    click("pull-merge-confirm", cx);
    assert!(drawn("pull-merge-merging", cx), "merging in the background");

    let status = format!("{MERGE}/{UUID}");
    cx.executor().advance_clock(lycoris_state::MERGE_POLL);
    redraw(cx);
    assert_eq!(reads_of(&gate, &status), 1);
    assert!(!drawn("pull-merge-merging", cx), "no longer merging");
    assert!(drawn("pull-merge-button", cx), "back to the buttons");
    assert!(drawn("pull-merge-error", cx));
    assert_eq!(
        detail(&app, cx)
            .read_with(cx, PullRequestDetail::merge_error)
            .as_deref(),
        Some(reason)
    );
    cx.executor().advance_clock(lycoris_state::MERGE_POLL * 10);
    redraw(cx);
    assert_eq!(reads_of(&gate, &status), 1, "the poll stopped once failed");
    assert_all_served(&gate);
}

#[gpui::test]
fn a_merge_queue_merges_when_ready_with_only_the_head_seen(cx: &mut TestAppContext) {
    let queue = |repository: &mut Value| {
        ready("SQUASH")(repository);
        repository["pullRequest"]["isMergeQueueEnabled"] = true.into();
    };
    let mut rest = opened(&queue);
    rest.push(merge_put(
        &json!({ "sha": SHA, "merge_action": "merge_queue" }),
        200,
        &json!({ "status": "enqueued", "details": { "message": "The pull request was added to the merge queue." } }),
    ));
    let queued = |repository: &mut Value| {
        queue(repository);
        repository["pullRequest"]["mergeQueueEntry"] =
            json!({ "position": 2, "state": "QUEUED", "estimatedTimeToMerge": 600 });
    };
    rest.extend(after_write(&queued));
    let (app, gate, cx) = open_merge_box(rest, cx);
    scroll_to_box(&app, cx);
    assert!(
        !drawn("pull-merge-method", cx),
        "the queue picks the method"
    );
    click("pull-merge-button", cx);
    assert!(
        !drawn("pull-merge-title", cx),
        "the queue writes the message"
    );
    click("pull-merge-confirm", cx);
    assert_eq!(
        headline(&app, cx),
        Some((MergeTone::Pending, "Queued to merge: position 2".to_owned()))
    );
    assert_eq!(
        bodies(&gate, "PUT", MERGE),
        [json!({ "sha": SHA, "merge_action": "merge_queue" })]
    );
    assert_all_served(&gate);
}

// ---------------------------------------------------------------------------------------
// Auto-merge, update, delete and restore

#[gpui::test]
fn auto_merge_turns_on_for_the_head_seen_and_shows_at_once(cx: &mut TestAppContext) {
    let blocked = |repository: &mut Value| {
        let pull = &mut repository["pullRequest"];
        pull["autoMergeRequest"] = Value::Null;
        pull["reviewDecision"] = "APPROVED".into();
        pull["viewerCanEnableAutoMerge"] = true.into();
    };
    let mut rest = opened(&blocked);
    rest.push(graphql(
        "EnableAutoMerge",
        json!({ "id": PULL_ID, "method": "SQUASH", "head": SHA }),
        json!({ "enablePullRequestAutoMerge": { "pullRequest": { "autoMergeRequest": { "mergeMethod": "SQUASH" } } } }),
    ));
    // GitHub now says the viewer turned it on.
    rest.extend(after_write(&|repository| {
        repository["pullRequest"]["autoMergeRequest"]["enabledBy"]["login"] = "ada".into();
    }));
    let (app, gate, cx) = open_merge_box(rest, cx);
    assert_eq!(
        headline(&app, cx),
        Some((MergeTone::Danger, "Required checks failed".to_owned())),
        "blocked by the failing required check"
    );
    scroll_to_box(&app, cx);
    click("pull-merge-auto", cx);
    click("pull-merge-confirm", cx);
    assert_eq!(
        headline(&app, cx).map(|(_, title)| title),
        Some("Auto-merge enabled by ada".to_owned()),
        "by the viewer, at once and once GitHub confirms"
    );
    assert!(drawn("pull-merge-auto-off", cx));
    assert_eq!(
        variables(&gate, "EnableAutoMerge"),
        [json!({
            "id": PULL_ID,
            "method": "SQUASH",
            "head": SHA,
            "headline": "Back off fetches when the remote is rate limited (#1347)",
            "body": "* Honour retry-after\n\n* Show the wait",
        })]
    );
    assert_all_served(&gate);
}

#[gpui::test]
fn an_out_of_date_branch_updates_by_merge_or_rebase_for_the_head_seen(cx: &mut TestAppContext) {
    let behind = |repository: &mut Value| {
        let pull = &mut repository["pullRequest"];
        pull["mergeStateStatus"] = "BEHIND".into();
        pull["autoMergeRequest"] = Value::Null;
    };
    let mut rest = opened(&behind);
    for method in ["MERGE", "REBASE"] {
        rest.push(graphql(
            "UpdatePullBranch",
            json!({ "id": PULL_ID, "head": SHA, "method": method }),
            json!({ "updatePullRequestBranch": { "pullRequest": { "headRefOid": SHA } } }),
        ));
        rest.extend(after_write(&behind));
    }
    let (app, gate, cx) = open_merge_box(rest, cx);
    assert_eq!(
        headline(&app, cx).map(|(_, title)| title),
        Some("This branch is out of date".to_owned())
    );
    scroll_to_box(&app, cx);
    click("pull-merge-update", cx);
    click("pull-merge-update-rebase", cx);
    assert_eq!(
        variables(&gate, "UpdatePullBranch"),
        [
            json!({ "id": PULL_ID, "head": SHA, "method": "MERGE" }),
            json!({ "id": PULL_ID, "head": SHA, "method": "REBASE" }),
        ]
    );
    assert_all_served(&gate);
}

#[gpui::test]
fn a_merged_branch_deletes_and_restores_at_the_head_commit(cx: &mut TestAppContext) {
    let refs = "https://api.github.com/repos/octocat/Hello-World/git/refs";
    let mut rest = opened(&merged(false));
    rest.push(
        json!({
            "request": { "method": "DELETE", "url": format!("{refs}/heads/fetch-scheduler") },
            "response": { "status": 204 }
        })
        .to_string(),
    );
    rest.extend(after_write(&merged(true)));
    rest.push(
        json!({
            "request": { "method": "POST", "url": refs,
                "body": { "ref": "refs/heads/fetch-scheduler", "sha": SHA } },
            "response": { "status": 201, "body": { "ref": "refs/heads/fetch-scheduler",
                "object": { "type": "commit", "sha": SHA } } }
        })
        .to_string(),
    );
    rest.extend(after_write(&merged(false)));
    let (app, gate, cx) = open_merge_box(rest, cx);
    scroll_to_box(&app, cx);
    click("pull-merge-delete-branch", cx);
    assert!(
        drawn("pull-merge-restore-branch", cx),
        "deleted: restore offered"
    );
    click("pull-merge-restore-branch", cx);
    assert!(
        drawn("pull-merge-delete-branch", cx),
        "restored: delete offered"
    );
    assert_eq!(
        bodies(&gate, "POST", refs),
        [json!({ "ref": "refs/heads/fetch-scheduler", "sha": SHA })]
    );
    assert_eq!(
        bodies(&gate, "DELETE", &format!("{refs}/heads/fetch-scheduler")),
        [Value::Null],
        "a delete has no body"
    );
    assert_all_served(&gate);
}

/// "Revert" asks first, then sends one `revertPullRequest` for the merged pull request and
/// opens the pull request GitHub's answer names.
#[gpui::test]
fn reverting_a_merged_pull_request_opens_the_revert(cx: &mut TestAppContext) {
    let mut rest = opened(&merged(false));
    rest.push(graphql(
        "RevertPull",
        json!({ "id": PULL_ID }),
        json!({ "revertPullRequest": { "revertPullRequest": {
            "number": 1348,
            "url": "https://github.com/octocat/Hello-World/pull/1348"
        } } }),
    ));
    rest.extend(after_write(&merged(false)));
    // The revert's own pull request, opened: its probe and conversation.
    rest.extend(about_1348(opened(&|_| {})));
    let (app, gate, cx) = open_merge_box(rest, cx);
    scroll_to_box(&app, cx);
    click("pull-merge-revert", cx);
    assert!(
        variables(&gate, "RevertPull").is_empty(),
        "nothing is sent before the confirmation"
    );
    click("confirm-accept", cx);
    assert_eq!(variables(&gate, "RevertPull"), [json!({ "id": PULL_ID })]);
    assert_eq!(
        detail(&app, cx).read_with(cx, |detail, _| detail.number()),
        1348
    );
    // The reverted pull request's confirming read is dropped, wholly or in part, when the
    // revert is shown in its place (task order); nothing else goes unused or unmatched.
    assert_served_but_one_dropped_read(
        &gate,
        "the reverted pull request's confirming read may be dropped, wholly or in part, once \
         the revert is shown in its place (task order); assert_served_but_one_dropped_read \
         checks that nothing else went unused",
    );
}

// ---------------------------------------------------------------------------------------
// The strip and the recheck

#[gpui::test]
fn the_strip_sits_above_the_other_tabs_and_opens_the_merge_box(cx: &mut TestAppContext) {
    let mut rest = opened(&|_| {});
    let commits: Value = serde_json::from_str(COMMITS).unwrap();
    rest.extend(
        commits["exchanges"]
            .as_array()
            .unwrap()
            .iter()
            .map(Value::to_string),
    );
    let (app, gate, cx) = open_merge_box(rest, cx);
    assert!(
        !drawn("pull-merge-strip", cx),
        "the conversation ends in the merge box instead"
    );
    cx.simulate_keystrokes("alt-2");
    redraw(cx);
    assert!(drawn("pull-merge-strip", cx), "above the commits");
    click("pull-merge-strip", cx);
    assert_eq!(
        detail(&app, cx).read_with(cx, |detail, _| detail.tab()),
        DetailTab::Conversation
    );
    assert_all_served(&gate);
}

#[gpui::test]
fn a_merge_state_github_is_still_computing_is_read_again_at_2_4_and_8_seconds(
    cx: &mut TestAppContext,
) {
    let unknown = |repository: &mut Value| {
        let pull = &mut repository["pullRequest"];
        pull["mergeStateStatus"] = "UNKNOWN".into();
        pull["mergeable"] = "UNKNOWN".into();
        pull["autoMergeRequest"] = Value::Null;
    };
    let mut rest = opened(&unknown);
    for _ in RECHECK_DELAYS {
        rest.push(unchanged_probe("W/\"p1\""));
    }
    let (app, gate, cx) = open_merge_box(rest, cx);
    assert_eq!(
        headline(&app, cx).map(|(_, title)| title),
        Some("Checking whether this can merge…".to_owned())
    );
    let mut expected = 1;
    for delay in RECHECK_DELAYS {
        cx.executor()
            .advance_clock(delay.saturating_sub(std::time::Duration::from_millis(1)));
        redraw(cx);
        assert_eq!(reads_of(&gate, PULL), expected, "not before {delay:?}");
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(1));
        redraw(cx);
        expected += 1;
        assert_eq!(reads_of(&gate, PULL), expected, "after {delay:?}");
    }
    // Then the usual cadence: nothing more before the minute's poll.
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(40));
    redraw(cx);
    assert_eq!(
        reads_of(&gate, PULL),
        expected,
        "three rechecks, then it stops"
    );
    assert_all_served(&gate);
}

#[gpui::test]
fn a_hidden_detail_never_rechecks_the_merge_state(cx: &mut TestAppContext) {
    let unknown = |repository: &mut Value| {
        repository["pullRequest"]["mergeStateStatus"] = "UNKNOWN".into();
        repository["pullRequest"]["autoMergeRequest"] = Value::Null;
    };
    let mut rest = opened(&unknown);
    // Shown again: read at once, then the two rechecks left.
    for _ in 0..RECHECK_DELAYS.len() {
        rest.push(unchanged_probe("W/\"p1\""));
    }
    // Back on the screen, its list asks too: unchanged.
    rest.push(
        json!({
            "request": { "method": "GET", "url": PROBE,
                "headers": { "if-none-match": "W/\"5e1f0c\"" } },
            "response": { "status": 304, "headers": { "etag": "W/\"5e1f0c\"" } }
        })
        .to_string(),
    );
    let (app, gate, cx) = open_merge_box(rest, cx);
    assert!(headline(&app, cx).is_some());
    cx.simulate_keystrokes("ctrl-1");
    redraw(cx);
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(30));
    redraw(cx);
    assert_eq!(reads_of(&gate, PULL), 1, "another screen: no recheck");

    // The rechecks waited while hidden instead of running out: back on the detail, the
    // count goes on from the second delay.
    cx.simulate_keystrokes("ctrl-3");
    redraw(cx);
    let back = reads_of(&gate, PULL);
    assert_eq!(back, 2, "shown again: read at once");
    for (made, delay) in RECHECK_DELAYS.into_iter().skip(1).enumerate() {
        cx.executor().advance_clock(delay);
        redraw(cx);
        assert_eq!(reads_of(&gate, PULL), back + made + 1, "after {delay:?}");
    }
    assert_all_served(&gate);
}

// ---------------------------------------------------------------------------------------
// Checkout offline

#[gpui::test]
fn offline_check_out_is_disabled_with_the_reason(cx: &mut TestAppContext) {
    // A pull request of the open repository (ada/widgets), so "Check out" applies.
    let widgets_pull = "https://api.github.com/repos/ada/widgets/pulls/1347";
    let mut rest = vec![
        json!({
            "request": { "method": "GET", "url": widgets_pull },
            "response": { "status": 200, "headers": { "etag": "W/\"w1\"" },
                "body": { "number": NUMBER, "state": "open", "updated_at": "2026-12-04T09:30:00Z" } }
        })
        .to_string(),
    ];
    let scenario: Value = serde_json::from_str(MERGE_DETAIL).unwrap();
    let threads: Vec<Value> = review_thread_pages()
        .iter()
        .map(|page| serde_json::from_str(page).unwrap())
        .collect();
    rest.extend(
        scenario["exchanges"]
            .as_array()
            .unwrap()
            .iter()
            .chain(&threads)
            .map(|exchange| {
                let mut exchange = exchange.clone();
                exchange["request"]["body"]["variables"]["owner"] = "ada".into();
                exchange["request"]["body"]["variables"]["name"] = "widgets".into();
                exchange.to_string()
            }),
    );
    let widgets_repo = RemoteRepo {
        host: "github.com".to_owned(),
        owner: "ada".to_owned(),
        name: "widgets".to_owned(),
    };
    let (_app, gate, cx) = open_pull(&widgets_repo, rest, cx);
    assert!(drawn("pull-check-out", cx));
    // The status's selector carries its words, as a tooltip's does.
    let status = "pull-check-out-offline Offline";
    let reason = "tooltip Checking out fetches the pull request from GitHub, which can't be \
                  reached right now.";
    assert!(!drawn(status, cx), "online: no reason shown");

    let session = crate::support::app_state(cx, |state, _| state.session.clone());
    session.update(cx, |session, cx| {
        session.report_error(
            &AccountKey::new("github.com", "ada"),
            &lycoris_github::ApiError::Transport(TransportError::Connect("no route".into())),
            cx,
        );
    });
    assert!(
        drawn(status, cx),
        "offline: the status beside the button says so"
    );
    assert!(!drawn(reason, cx));
    let button = cx
        .debug_bounds("pull-check-out")
        .expect("the button is drawn");
    cx.simulate_mouse_move(button.center(), None, Modifiers::none());
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    assert!(
        drawn(reason, cx),
        "hovering the disabled button says why, after the hover delay"
    );
    let tasks_before =
        crate::support::app_state(cx, |state, cx| state.tasks.read(cx).tasks().count());
    click("pull-check-out", cx);
    let tasks_after =
        crate::support::app_state(cx, |state, cx| state.tasks.read(cx).tasks().count());
    assert_eq!(
        tasks_after, tasks_before,
        "a disabled checkout fetches nothing"
    );
    assert_all_served(&gate);
}

// ---------------------------------------------------------------------------------------
// Sidebar: deployments, code owners, suggested and team reviewers

#[gpui::test]
fn deployments_show_the_latest_per_environment_and_open_where_deployed(cx: &mut TestAppContext) {
    let (_app, gate, cx) = open_merge_box(opened(&|_| {}), cx);
    // Preview (deployed twice, the newer kept) and production.
    assert!(drawn("deployment-0", cx) && drawn("deployment-1", cx));
    assert!(!drawn("deployment-2", cx), "one row per environment");
    assert!(
        !drawn("deployment-view-1", cx),
        "production's failed deployment says nowhere it is deployed"
    );
    click("deployment-view-0", cx);
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://pr-1347.preview.example.com")
    );
    // hubot and Core were asked as code owners; mkovac, who approved, was not.
    assert!(drawn("reviewer-code-owner-1", cx) && drawn("reviewer-code-owner-2", cx));
    assert!(!drawn("reviewer-code-owner-0", cx));
    assert_all_served(&gate);
}

#[gpui::test]
fn the_reviewer_picker_suggests_first_and_asks_a_team(cx: &mut TestAppContext) {
    let teams: Value = serde_json::from_str(include_str!(
        "../../../lycoris-github/tests/fixtures/reviewer_teams.json"
    ))
    .unwrap();
    let exchange = |index: usize| teams["exchanges"][index].clone();
    let mut ask_docs = exchange(2);
    ask_docs["request"]["body"] = json!({ "team_reviewers": ["docs-writers"] });
    let mut rest = opened(&|_| {});
    rest.push(exchange(0).to_string());
    rest.push(ask_docs.to_string());
    rest.extend(after_write(&|_| {}));
    // The picker suggests people: it asks who the collaborators are.
    rest.push(collaborators("octocat", "Hello-World"));
    let (_app, gate, cx) = open_merge_box(rest, cx);
    click("meta-reviewers-edit", cx);
    assert!(
        drawn("team-core", cx),
        "Core, already asked, is checked at the top"
    );
    let top = |selector: &'static str, cx: &mut VisualTestContext| {
        redraw(cx);
        cx.debug_bounds(selector).map(|bounds| bounds.origin.y)
    };
    let grace = top("person-grace", cx);
    let docs = top("team-docs-writers", cx);
    assert!(
        grace.is_some() && docs.is_some(),
        "the suggestion and the other team are offered"
    );
    assert!(grace < docs, "GitHub's suggestion comes before the teams");
    click("team-docs-writers", cx);
    assert_eq!(
        bodies(
            &gate,
            "POST",
            "https://api.github.com/repos/octocat/Hello-World/pulls/1347/requested_reviewers"
        ),
        [json!({ "team_reviewers": ["docs-writers"] })]
    );
    assert_all_served(&gate);
}

/// A team picked with Enter moves up among the picked ones. The highlight goes with it, so a
/// second Enter takes the team back instead of asking whoever stands there now.
#[gpui::test]
fn a_second_enter_in_the_reviewer_picker_never_asks_somebody_else(cx: &mut TestAppContext) {
    let teams: Value = serde_json::from_str(include_str!(
        "../../../lycoris-github/tests/fixtures/reviewer_teams.json"
    ))
    .unwrap();
    let exchange = |index: usize| teams["exchanges"][index].clone();
    let body = json!({ "team_reviewers": ["docs-writers"] });
    let mut ask_docs = exchange(2);
    ask_docs["request"]["body"] = body.clone();
    let mut take_back = ask_docs.clone();
    let taken_back = json!({ "reviewers": [], "team_reviewers": ["docs-writers"] });
    take_back["request"]["method"] = json!("DELETE");
    take_back["request"]["body"] = taken_back.clone();
    take_back["response"]["status"] = json!(200);
    let mut rest = opened(&|_| {});
    rest.push(exchange(0).to_string());
    rest.push(ask_docs.to_string());
    rest.extend(after_write(&|_| {}));
    rest.push(take_back.to_string());
    rest.extend(after_write(&|_| {}));
    rest.push(collaborators("octocat", "Hello-World"));
    let (_app, gate, cx) = open_merge_box(rest, cx);
    click("meta-reviewers-edit", cx);
    assert!(drawn("team-docs-writers", cx));

    // Up from the first row goes to the last one: Docs Writers, after the people suggested.
    cx.simulate_keystrokes("up");
    for _ in 0..2 {
        cx.dispatch_action(lycoris_ui::text_actions::Confirm);
        redraw(cx);
    }
    let reviewers =
        "https://api.github.com/repos/octocat/Hello-World/pulls/1347/requested_reviewers";
    assert_eq!(
        (
            bodies(&gate, "POST", reviewers),
            bodies(&gate, "DELETE", reviewers)
        ),
        (vec![body], vec![taken_back]),
        "one team was asked and taken back, and nobody else was asked"
    );
    assert_all_served(&gate);
}

// ---------------------------------------------------------------------------------------
// The review (its panel and drafts, wired here)

pub(crate) const PENDING: &str =
    include_str!("../../../lycoris-github/tests/fixtures/reviews_pending.json");

/// A comment left unsent on the pull request is back in its composer in the frame the
/// detail first draws.
#[gpui::test]
fn a_kept_comment_draft_is_in_the_composer_from_the_first_frame(cx: &mut TestAppContext) {
    let keep = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            let key = DraftKey::GitHub(GitHubDraftKey {
                account: AccountKey {
                    host: "github.com".into(),
                    login: "ada".into(),
                },
                repo: hello_world(),
                item: DraftItem::Pull(NUMBER),
                slot: DraftSlot::Comment,
            });
            let store = AppState::global(cx).drafts.clone();
            store.update(cx, |store, cx| {
                store.set(
                    key,
                    Draft::text("Should this back off longer?".to_owned()),
                    cx,
                );
            });
        });
    };
    let rest = opened(&|_| {});
    let (app, gate, cx) = open_pull_after(&hello_world(), rest, keep, cx);
    let detail = detail(&app, cx);
    let text = cx.update(|_, cx| detail.read(cx).composer().read(cx).text(cx).to_owned());
    assert_eq!(text, "Should this back off longer?");
    assert_all_served(&gate);
}

/// Opening a pull request asks nothing about the viewer's pending review; Review changes
/// opens the panel, which asks GitHub, and the button then says how many comments wait.
/// Esc closes the panel and leaves the pull request open.
#[gpui::test]
fn review_changes_opens_the_panel_and_counts_the_pending_comments(cx: &mut TestAppContext) {
    let pending: Value = serde_json::from_str(PENDING).unwrap();
    let mut rest = opened(&|_| {});
    rest.push(pending["exchanges"][0].to_string());
    let (app, gate, cx) = open_merge_box(rest, cx);
    assert_eq!(
        variables(&gate, "PendingReview").len(),
        0,
        "nothing on open"
    );
    assert!(drawn("pull-review", cx));
    assert!(!drawn("pull-review-count", cx), "no comments known yet");

    click("pull-review", cx);
    assert!(
        drawn("review-submit-button", cx),
        "the panel opens under the button"
    );
    assert_eq!(
        variables(&gate, "PendingReview").len(),
        1,
        "asked once open"
    );
    assert!(drawn("pull-review-count", cx), "Finish your review, 2");
    let detail = detail(&app, cx);
    let count = cx.update(|_, cx| {
        let pending = detail.read(cx).pending_review().clone();
        pending.read(cx).comment_count(cx)
    });
    assert_eq!(count, 2);

    cx.simulate_keystrokes("escape");
    redraw(cx);
    assert!(!drawn("review-submit-button", cx), "Esc closes the panel");
    assert!(drawn("pull-review", cx), "and the pull request stays");
    assert_all_served(&gate);
}

/// The node id of the thread the review in
/// `a_submitted_review_shows_its_comments_and_the_new_merge_state_at_once` posts.
const POSTED: &str = "PRRT_kwDOAAABmc000077";

/// Submitting the review reads the pull request and its threads again at once.
/// The review's comments are listed as threads on their lines and the merge box shows the
/// new decision (approved: ready to merge) without waiting for the next poll.
#[gpui::test]
fn a_submitted_review_shows_its_comments_and_the_new_merge_state_at_once(cx: &mut TestAppContext) {
    let pending: Value = serde_json::from_str(PENDING).unwrap();
    let mut rest = opened(&|_| {});
    // The panel reads the pending review (two comments), then the review goes in.
    rest.push(pending["exchanges"][0].to_string());
    rest.push(graphql(
        "SubmitPullRequestReview",
        json!({ "reviewId": "PRR_kwDOAAABmc000009", "event": "APPROVE" }),
        json!({ "submitPullRequestReview": { "pullRequestReview": {
            "id": "PRR_kwDOAAABmc000009", "state": "APPROVED",
            "submittedAt": "2026-12-05T10:00:00Z" } } }),
    ));
    // Afterwards: no pending review left, the pull request changed (approved), and its
    // threads now hold the review's comments. The probe goes without a validator: a "304"
    // could not vouch for a value read before the review.
    rest.push(pending["exchanges"][1].to_string());
    rest.push(probe_pull("W/\"p2\""));
    // The approved pull request, then its threads once, now with the review's comment (the
    // fixture's first thread stands for the one the review posted).
    let mut after = read(&ready("MERGE"));
    after.truncate(after.len() - review_thread_pages().len());
    after.extend(
        review_thread_pages()
            .into_iter()
            .map(|page| page.replace("PRRT_kwDOAAABmc000001", POSTED)),
    );
    rest.extend(after);
    let (app, gate, cx) = open_merge_box(rest, cx);
    let before = headline(&app, cx).expect("the merge status is known once open");
    let threads = detail(&app, cx).read_with(cx, |detail, _| detail.threads().clone());
    let posted = |cx: &mut VisualTestContext| {
        threads.read_with(cx, |threads, _| threads.thread(POSTED).is_some())
    };
    assert!(
        !posted(cx),
        "the review's comment is not a thread before it is submitted"
    );

    click("pull-review", cx);
    let panel = detail(&app, cx)
        .read_with(cx, |detail, _| detail.review_panel().cloned())
        .expect("the panel is open");
    panel.update(cx, |panel, cx| {
        panel.set_verdict(lycoris_github::ReviewEvent::Approve, cx);
    });
    click("review-submit-button", cx);
    redraw(cx);

    assert!(
        posted(cx),
        "the review's comment is listed on its line at once"
    );
    let after = headline(&app, cx).expect("the merge status is known");
    assert_ne!(after, before, "the merge box follows the review at once");
    assert_eq!(after, (MergeTone::Success, "Ready to merge".to_owned()));
    assert_eq!(
        probe_validators(&gate).last(),
        Some(&None),
        "the read after the review cannot be answered \"unchanged\""
    );
    assert_all_served(&gate);
}

/// The `If-None-Match` of each probe of the pull request GitHub was asked, in order.
fn probe_validators(gate: &Gate) -> Vec<Option<String>> {
    gate.replay
        .requests()
        .iter()
        .filter(|request| request.method().as_str() == "GET" && request.url().as_str() == PULL)
        .map(|request| {
            request
                .headers()
                .get("if-none-match")
                .and_then(|value| value.to_str().ok())
                .map(str::to_string)
        })
        .collect()
}

/// A poll already on its way when the review goes in (here the read of an open
/// by the user, held) predates the review; it is dropped and the pull request read again,
/// unconditionally, so the merge box and the review's line comments still follow at once.
/// Before, the refresh was dropped while that read ran, and its "unchanged" kept the old
/// merge state until the next poll.
#[gpui::test]
fn a_review_submitted_while_a_read_runs_still_shows_its_outcome(cx: &mut TestAppContext) {
    let pending: Value = serde_json::from_str(PENDING).unwrap();
    let mut rest = opened(&|_| {});
    // Opened again by the user: one conditional probe, held, answered "unchanged" late.
    rest.push(unchanged_probe("W/\"p1\""));
    rest.push(pending["exchanges"][0].to_string());
    rest.push(graphql(
        "SubmitPullRequestReview",
        json!({ "reviewId": "PRR_kwDOAAABmc000009", "event": "APPROVE" }),
        json!({ "submitPullRequestReview": { "pullRequestReview": {
            "id": "PRR_kwDOAAABmc000009", "state": "APPROVED",
            "submittedAt": "2026-12-05T10:00:00Z" } } }),
    ));
    rest.push(pending["exchanges"][1].to_string());
    // The read after the review: the probe without a validator, then the approved pull
    // request and its threads, now with the review's comment.
    rest.push(probe_pull("W/\"p2\""));
    let mut after = read(&ready("MERGE"));
    after.truncate(after.len() - review_thread_pages().len());
    after.extend(
        review_thread_pages()
            .into_iter()
            .map(|page| page.replace("PRRT_kwDOAAABmc000001", POSTED)),
    );
    rest.extend(after);
    let (app, gate, cx) = open_merge_box(rest, cx);
    let before = headline(&app, cx).expect("the merge status is known once open");
    cx.simulate_keystrokes("escape");
    redraw(cx);
    *gate.holding_gets.lock() = true;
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
    assert_eq!(gate.held.lock().len(), 1, "the user's read is on its way");

    click("pull-review", cx);
    let panel = detail(&app, cx)
        .read_with(cx, |detail, _| detail.review_panel().cloned())
        .expect("the panel is open");
    panel.update(cx, |panel, cx| {
        panel.set_verdict(lycoris_github::ReviewEvent::Approve, cx);
    });
    click("review-submit-button", cx);
    redraw(cx);
    gate.release();
    redraw(cx);

    let threads = detail(&app, cx).read_with(cx, |detail, _| detail.threads().clone());
    assert!(
        threads.read_with(cx, |threads, _| threads.thread(POSTED).is_some()),
        "the review's comment is listed on its line"
    );
    let after = headline(&app, cx).expect("the merge status is known");
    assert_ne!(after, before, "the merge box follows the review");
    assert_eq!(after, (MergeTone::Success, "Ready to merge".to_owned()));
    assert_eq!(
        probe_validators(&gate),
        vec![None, Some("W/\"p1\"".to_owned()), None],
        "opened, opened again (dropped), read after the review"
    );
    assert_all_served(&gate);
}

/// The exchanges of a fixture file, as served.
fn exchanges_of(file: &str) -> Vec<String> {
    let scenario: Value = serde_json::from_str(file).unwrap();
    scenario["exchanges"]
        .as_array()
        .unwrap()
        .iter()
        .map(Value::to_string)
        .collect()
}

/// `exchanges` about #1347, made about #1348: their URLs and `number`s.
fn about_1348(exchanges: Vec<String>) -> Vec<String> {
    exchanges
        .into_iter()
        .map(|exchange| {
            exchange
                .replace("pulls/1347", "pulls/1348")
                .replace("pull/1347", "pull/1348")
                .replace("\"number\":1347", "\"number\":1348")
        })
        .collect()
}

/// A commit link to another pull request opens that pull request on its Files tab.
#[gpui::test]
fn a_commit_of_another_pull_request_opens_it_on_its_files(cx: &mut TestAppContext) {
    let mut rest = opened(&|_| {});
    // #1348 opened on its Files tab: its conversation (the header), then its files and marks,
    // each behind its probe.
    let mut other = opened(&|_| {});
    other.push(probe_pull("W/\"p1\""));
    other.extend(exchanges_of(FILES));
    other.push(probe_pull("W/\"p1\""));
    other.extend(exchanges_of(VIEWED));
    rest.extend(about_1348(other));
    let (app, _gate, cx) = open_merge_box(rest, cx);
    cx.update(|window, cx| {
        window.dispatch_action(
            Box::new(OpenPullCommit {
                repo: hello_world(),
                number: 1348,
                oid: SHA.to_owned(),
            }),
            cx,
        );
    });
    redraw(cx);
    let detail = detail(&app, cx);
    let (number, tab) = cx.update(|_, cx| {
        let detail = detail.read(cx);
        (detail.number(), detail.tab())
    });
    assert_eq!((number, tab), (1348, DetailTab::Files));
}

// ---------------------------------------------------------------------------------------
// Speed: the first frame, and no idle frames

/// Counts the frames the window draws: a view in the status bar renders with every frame.
struct FrameProbe(std::rc::Rc<std::cell::Cell<usize>>);

impl gpui::Render for FrameProbe {
    fn render(
        &mut self,
        _: &mut gpui::Window,
        _: &mut gpui::Context<'_, Self>,
    ) -> impl gpui::IntoElement {
        self.0.set(self.0.get() + 1);
        gpui::div()
    }
}

/// Opening the pull request again draws its merge status in the very first frame, from the
/// detail it keeps, before GitHub answers anything.
#[gpui::test]
fn the_merge_status_draws_in_the_first_frame_before_github_answers(cx: &mut TestAppContext) {
    let mut rest = opened(&|_| {});
    // Opened again by the user: one conditional probe, unchanged.
    rest.push(unchanged_probe("W/\"p1\""));
    let (app, gate, cx) = open_merge_box(rest, cx);
    let expected = headline(&app, cx);
    assert!(expected.is_some(), "the merge status is known once open");
    cx.simulate_keystrokes("escape");
    redraw(cx);

    *gate.holding_all.lock() = true;
    let screen = app.shell.read_with(cx, |shell, _| {
        shell
            .screen_view(Screen::PullRequests)
            .and_then(|view| view.downcast::<PullRequestsScreen>().ok())
            .expect("the Pull requests screen was built")
    });
    let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let record = seen.clone();
    let _recording = cx.update(|_, cx| {
        cx.observe(&screen, move |screen, cx| {
            if let Some(detail) = screen.read(cx).detail() {
                let status = detail
                    .read(cx)
                    .merge_status()
                    .map(|status| (status.headline.tone, status.headline.title.clone()));
                record.borrow_mut().push(status);
            }
        })
    });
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
    assert_eq!(
        seen.borrow().first().cloned(),
        Some(expected),
        "the first frame of the detail has its merge status"
    );
    // The frame cannot come from an answer: what GitHub was asked is still held, and it is
    // the one conditional probe of an open by the user.
    let held: Vec<(String, Option<String>)> = gate
        .held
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
        .collect();
    assert_eq!(
        held,
        vec![(PULL.to_string(), Some("W/\"p1\"".to_string()))],
        "GitHub is asked again meanwhile, once and conditionally"
    );
    gate.release();
    cx.run_until_parked();
    assert_all_served(&gate);
}

/// A poll of the shown pull request that finds nothing changed (a 304) draws no frame: the
/// merge box and the strip draw what they keep and never read the scope while drawing.
#[gpui::test]
fn an_unchanged_poll_under_the_merge_box_draws_no_frame(cx: &mut TestAppContext) {
    let mut rest = opened(&|_| {});
    rest.push(unchanged_probe("W/\"p1\""));
    let (app, gate, cx) = open_merge_box(rest, cx);
    scroll_to_box(&app, cx);
    assert!(drawn("pull-merge-box", cx));
    let frames = std::rc::Rc::new(std::cell::Cell::new(0));
    let probe =
        cx.update(|_, cx| gpui::AppContext::new(cx, |_| FrameProbe(std::rc::Rc::clone(&frames))));
    app.shell.update(cx, |shell, cx| {
        shell.set_status_slot(
            lycoris_app::StatusSlot::BackgroundWork,
            Some(probe.into()),
            cx,
        );
    });
    // The scrollbar shown by the scroll starts to fade in a frame of its own.
    cx.executor()
        .advance_clock(lycoris_theme::motion::SCROLLBAR_FADE);
    cx.run_until_parked();
    frames.set(0);
    cx.executor().advance_clock(lycoris_state::DETAIL_POLL);
    cx.run_until_parked();
    assert_eq!(
        reads_of(&gate, PULL),
        2,
        "the pull request was polled again"
    );
    assert_eq!(frames.get(), 0, "nothing changed: no frame is drawn");
    assert_all_served(&gate);
}

// ---------------------------------------------------------------------------------------
// "Resolve conflicts" opens the conflict editor or github.com.

/// GitHub's word that #1347 conflicts with its base.
pub(crate) fn conflicting(repository: &mut Value) {
    let pull = &mut repository["pullRequest"];
    pull["mergeStateStatus"] = "DIRTY".into();
    pull["mergeable"] = "CONFLICTING".into();
}

#[gpui::test]
fn resolve_conflicts_opens_the_pull_request_on_github_when_not_checked_out(
    cx: &mut TestAppContext,
) {
    let (app, _gate, cx) = open_merge_box(opened(&conflicting), cx);
    scroll_to_box(&app, cx);
    click("pull-merge-resolve-conflicts", cx);
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://github.com/octocat/Hello-World/pull/1347/conflicts"),
        "the clone has no remote for octocat/Hello-World"
    );
    let clone =
        lycoris_state::NoticeAction::Custom(lycoris_app::pull_requests::CLONE_ACTION.into());
    assert!(
        crate::operations::all_notices(cx)
            .iter()
            .any(|notice| notice.actions.contains(&clone)),
        "and it can be cloned"
    );
    assert!(app.shell.read_with(cx, |shell, _| shell.dialog().is_none()));
}

/// What following the checked-out `fetch-scheduler` asks of `owner`/Hello-World, its upstream
/// (the branch's pull request, its tip's checks and the branch's rules): no pull
/// request from that head, no checks, no rules. The tip is the "Head work" commit
/// [`check_out_the_head_from`] makes (the test repository pins dates and identities).
fn followed_head(owner: &str) -> Vec<String> {
    let repo = format!("https://api.github.com/repos/{owner}/Hello-World");
    let tip = "ff978077f58fe8bfcc91d06da24b4f020c684390";
    vec![
        get(
            &format!(
                "{repo}/pulls?head={owner}%3Afetch-scheduler&state=all&sort=updated&direction=desc&per_page=10"
            ),
            json!([]),
        ),
        get(
            &format!("{repo}/commits/{tip}/check-runs?per_page=100"),
            json!({ "total_count": 0, "check_runs": [] }),
        ),
        get(
            &format!("{repo}/commits/{tip}/status?per_page=100"),
            json!({ "state": "pending", "statuses": [] }),
        ),
        get(
            &format!("{repo}/rules/branches/fetch-scheduler?per_page=100"),
            json!([]),
        ),
    ]
}

/// Checks out `fetch-scheduler` tracking it on the remote at `url`, merges a base into it
/// and stops on a conflict in a.txt.
fn check_out_the_head_from(app: &TestApp, url: &str, cx: &mut VisualTestContext) {
    let repo = app.repo();
    repo.git(&["remote", "add", "upstream", url]);
    repo.git(&["switch", "-q", "-c", "base"]);
    repo.write("a.txt", "base\n");
    repo.git(&["commit", "-qam", "Base work"]);
    repo.git(&["switch", "-q", "-c", "fetch-scheduler", "HEAD~1"]);
    repo.write("a.txt", "head\n");
    repo.git(&["commit", "-qam", "Head work"]);
    repo.git(&[
        "update-ref",
        "refs/remotes/upstream/fetch-scheduler",
        "HEAD",
    ]);
    repo.git(&["branch", "-q", "--set-upstream-to=upstream/fetch-scheduler"]);
    assert!(!repo.git_output(&["merge", "-q", "base"]).status.success());
    let model = crate::support::active_model(cx).expect("the clone is the active repository");
    model.update(cx, |model, cx| {
        model.refresh(lycoris_state::RefreshScope::ALL, cx);
    });
    cx.run_until_parked();
}

#[gpui::test]
fn resolve_conflicts_opens_the_editor_when_checked_out_with_the_conflicts_here(
    cx: &mut TestAppContext,
) {
    let mut rest = opened(&conflicting);
    rest.extend(followed_head("octocat"));
    let (app, _gate, cx) = open_merge_box(rest, cx);
    // The head branch checked out from the head repository.
    check_out_the_head_from(&app, "https://github.com/octocat/Hello-World.git", cx);
    scroll_to_box(&app, cx);
    click("pull-merge-resolve-conflicts", cx);
    let editor = app
        .shell
        .read_with(cx, |shell, _| shell.dialog().cloned())
        .and_then(|view| {
            view.downcast::<lycoris_app::conflicts::ConflictEditor>()
                .ok()
        })
        .expect("the conflict editor is open");
    assert_eq!(
        editor.read_with(cx, |editor, _| editor.path().to_owned()),
        "a.txt"
    );
    assert_eq!(cx.opened_url(), None, "not the browser");
}

/// A fork with the same name and branch is not the head repository: its checkout is
/// not where the pull request's conflicts are, so GitHub's page opens.
#[gpui::test]
fn resolve_conflicts_opens_github_when_the_checkout_is_a_fork_with_the_same_name(
    cx: &mut TestAppContext,
) {
    let mut rest = opened(&conflicting);
    rest.extend(followed_head("someone-else"));
    let (app, _gate, cx) = open_merge_box(rest, cx);
    check_out_the_head_from(&app, "https://github.com/someone-else/Hello-World.git", cx);
    scroll_to_box(&app, cx);
    click("pull-merge-resolve-conflicts", cx);
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://github.com/octocat/Hello-World/pull/1347/conflicts")
    );
    assert!(app.shell.read_with(cx, |shell, _| shell.dialog().is_none()));
}

// ---------------------------------------------------------------------------------------
// The delete-branch tick is remembered per GitHub repository (`lycoris_app::ui_state`)

/// The key the tick of octocat/Hello-World is remembered under.
const DELETE_TICK: &str = "merge-delete/github.com/octocat/Hello-World";

/// A repository that keeps merged branches, a squash merge, and the head branch deleted
/// after it (the exchanges of `the_branch_ticked_for_deletion_is_deleted_once_merged`).
fn merge_then_delete() -> Vec<String> {
    let refs = "https://api.github.com/repos/octocat/Hello-World/git/refs";
    let keeps_branches = |repository: &mut Value| {
        ready("SQUASH")(repository);
        repository["deleteBranchOnMerge"] = false.into();
    };
    let mut rest = opened(&keeps_branches);
    rest.push(merge_put(
        &json!({ "sha": SHA, "merge_action": "direct_merge", "merge_method": "squash" }),
        200,
        &merged_answer(),
    ));
    rest.extend(after_write(&merged(false)));
    rest.push(
        json!({
            "request": { "method": "DELETE", "url": format!("{refs}/heads/fetch-scheduler") },
            "response": { "status": 204 }
        })
        .to_string(),
    );
    rest.extend(after_write(&merged(true)));
    rest
}

/// The remembered tick, as the app holds it.
fn delete_tick(cx: &mut VisualTestContext) -> Option<String> {
    cx.update(|_, cx| {
        let state = lycoris_app::ui_state::UiState::global(cx).expect("installed by init");
        state
            .read(cx)
            .get(lycoris_store::UiScope::App, DELETE_TICK)
            .map(str::to_owned)
    })
}

/// A merge sent with "Delete the branch after merging" ticked remembers the tick for that
/// GitHub repository.
#[gpui::test(iterations = 12)]
fn a_merge_remembers_that_its_branch_was_ticked_for_deletion(cx: &mut TestAppContext) {
    let (app, gate, cx) = open_merge_box(merge_then_delete(), cx);
    scroll_to_box(&app, cx);
    assert_eq!(delete_tick(cx), None, "unticked until the user ticks it");
    click("pull-merge-button", cx);
    click("pull-merge-delete-after", cx);
    assert_eq!(delete_tick(cx), None, "not sent yet: not a habit yet");
    confirm_then_delete(&gate, cx);
    assert_eq!(delete_tick(cx).as_deref(), Some("on"));
    assert_all_served(&gate);
}

/// The next merge box of that repository starts ticked: confirming without touching the
/// tick deletes the head branch after the merge, under every order the tasks run in.
#[gpui::test(iterations = 12)]
fn the_remembered_tick_deletes_the_branch_without_ticking_again(cx: &mut TestAppContext) {
    let refs = "https://api.github.com/repos/octocat/Hello-World/git/refs";
    let remember = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            let state = lycoris_app::ui_state::UiState::global(cx).expect("installed by init");
            state.update(cx, |state, cx| {
                state.set(
                    lycoris_store::UiScope::App,
                    DELETE_TICK,
                    Some("on".to_owned()),
                    cx,
                );
            });
        });
    };
    let all = merge_then_delete();
    let (app, gate, cx) = open_pull_after(&hello_world(), all, remember, cx);
    scroll_to_box(&app, cx);
    click("pull-merge-button", cx);
    confirm_then_delete(&gate, cx);
    assert_eq!(
        bodies(&gate, "DELETE", &format!("{refs}/heads/fetch-scheduler")).len(),
        1,
        "the head branch is deleted once"
    );
    assert_eq!(delete_tick(cx).as_deref(), Some("on"), "still the habit");
    assert_all_served(&gate);
}

/// The remembered tick belongs to pull requests whose head branch the viewer may delete. A
/// pull request from a fork that is gone offers no "Delete the branch after merging", so its
/// merge deletes nothing: the fork's branch name may well be a branch of this repository.
#[gpui::test]
fn the_remembered_tick_deletes_nothing_where_it_is_not_offered(cx: &mut TestAppContext) {
    let remember = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            let state = lycoris_app::ui_state::UiState::global(cx).expect("installed by init");
            state.update(cx, |state, cx| {
                state.set(
                    lycoris_store::UiScope::App,
                    DELETE_TICK,
                    Some("on".to_owned()),
                    cx,
                );
            });
        });
    };
    let from_a_fork_that_is_gone = |repository: &mut Value| {
        ready("SQUASH")(repository);
        repository["deleteBranchOnMerge"] = false.into();
        let pull = &mut repository["pullRequest"];
        pull["isCrossRepository"] = true.into();
        pull["headRepository"] = Value::Null;
        pull["headRepositoryOwner"] = Value::Null;
        pull["viewerCanDeleteHeadRef"] = false.into();
    };
    let merged_from_the_fork = |repository: &mut Value| {
        from_a_fork_that_is_gone(repository);
        merged(false)(repository);
    };
    let mut rest = opened(&from_a_fork_that_is_gone);
    rest.push(merge_put(
        &json!({ "sha": SHA, "merge_action": "direct_merge", "merge_method": "squash" }),
        200,
        &merged_answer(),
    ));
    rest.extend(after_write(&merged_from_the_fork));
    let (app, gate, cx) = open_pull_after(&hello_world(), rest, remember, cx);
    scroll_to_box(&app, cx);
    click("pull-merge-button", cx);
    assert!(
        !drawn("pull-merge-delete-after", cx),
        "the viewer may not delete a fork's branch: no tick to untick"
    );
    click("pull-merge-confirm", cx);
    assert_eq!(
        headline(&app, cx),
        Some((MergeTone::Merged, "Merged into main by ada".to_owned()))
    );
    let deletes: Vec<String> = gate
        .replay
        .requests()
        .iter()
        .filter(|request| request.method().as_str() == "DELETE")
        .map(|request| request.url().to_string())
        .collect();
    assert_eq!(
        deletes,
        Vec::<String>::new(),
        "no branch is deleted behind a tick that was never shown"
    );
    assert_eq!(
        detail(&app, cx).read_with(cx, PullRequestDetail::merge_error),
        None
    );
    assert_all_served(&gate);
    assert_eq!(
        delete_tick(cx).as_deref(),
        Some("on"),
        "the habit of this repository's own branches is kept"
    );
}

// ---------------------------------------------------------------------------------------
// The palette's commands for the pull request shown

/// The first title the palette lists for `typed`.
fn palette_offers(app: &TestApp, typed: &str, cx: &mut VisualTestContext) -> Option<String> {
    cx.simulate_keystrokes("ctrl-k");
    cx.simulate_input(typed);
    cx.run_until_parked();
    app.shell.read_with(cx, |shell, cx| {
        let titles = shell.palette()?.read(cx).titles(cx);
        titles.first().map(ToString::to_string)
    })
}

/// "Merge pull request…" in the palette opens the merge box's confirmation, from any tab, and
/// sends nothing before it is confirmed.
#[gpui::test]
fn the_palette_merges_after_the_same_confirmation(cx: &mut TestAppContext) {
    let mut rest = opened(&ready("SQUASH"));
    let commits: Value = serde_json::from_str(COMMITS).unwrap();
    rest.extend(
        commits["exchanges"]
            .as_array()
            .unwrap()
            .iter()
            .map(Value::to_string),
    );
    let (app, gate, cx) = open_merge_box(rest, cx);
    cx.simulate_keystrokes("alt-2");
    cx.run_until_parked();
    assert_eq!(
        palette_offers(&app, "Merge pull request", cx).as_deref(),
        Some("Merge pull request…")
    );
    cx.simulate_keystrokes("enter");
    assert!(drawn("pull-merge-confirm", cx), "the confirmation shows");
    assert_eq!(bodies(&gate, "PUT", MERGE), Vec::<Value>::new());
}

/// While GitHub does not let the pull request merge, the palette does not offer it.
#[gpui::test]
fn the_palette_does_not_offer_a_merge_github_refuses(cx: &mut TestAppContext) {
    let blocked = |repository: &mut Value| {
        ready("SQUASH")(repository);
        repository["pullRequest"]["isDraft"] = true.into();
        repository["pullRequest"]["mergeStateStatus"] = "DRAFT".into();
    };
    let (app, _gate, cx) = open_merge_box(opened(&blocked), cx);
    let offered = palette_offers(&app, "Merge pull request", cx);
    assert_ne!(offered.as_deref(), Some("Merge pull request…"));
}
