//! Stacked pull requests over the full app: the stack's map and the step to its neighbours,
//! the mark in the list, what merging one lands and what keeps it from landing, dissolving,
//! linking a pull request to the one it is based on (also after a failure), fetching before a
//! rebase, and the create dialog making the next layer.
//!
//! The stack fields are written from the vendored GraphQL schema and
//! docs.github.com/en/rest/pulls/stacks (read 2026-12-22), on top of the fixtures of
//! `pull_merge` and `pull_requests`. Nothing goes to the network.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    Entity, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, PlatformInput, TestAppContext,
    VisualTestContext, px, size,
};
use lycoris_app::Screen;
use lycoris_app::branches::RebaseDialog;
use lycoris_app::pull_requests::{CreatePullRequestDialog, OpenPullRequest};
use lycoris_github::ReplayTransport;
use lycoris_state::{MergeTone, SyncService};
use lycoris_testkit::TestRepo;
use serde_json::{Value, json};

use crate::operations::{dialog, last_toast, toasts};
use crate::pull_merge::{
    Gate, MERGE, SHA, after_write, assert_all_served, bodies, click, drawn, headline, merge_put,
    merged, merged_answer, open_merge_box, open_pull, opened, ready, redraw, scroll_to_box,
};
use crate::pull_request_list::{
    REVIEW_SEARCH, github_repo, node, open_page, probe, search, widgets,
};
use crate::pull_requests::{
    ORIGIN, PR_HEAD, PULLS, checks, exchange, fixture, get, graphql, no_collaborators, no_rules,
    no_templates, pull, repository, review_thread_pages,
};
use crate::repositories::{open_app, sign_in, viewer};
use crate::support::{TestApp, app_state};

/// A layer of the stack: open, reviewed, its checks passing, in `merge` state.
fn layer(number: u64, state: &str, merge: &str) -> Value {
    json!({
        "number": number, "title": format!("Layer {number}"), "state": state,
        "isDraft": false, "headRefName": format!("layer-{number}"),
        "headRefOid": format!("{number:040}"), "baseRefName": "main",
        "reviewDecision": "APPROVED", "mergeable": "MERGEABLE", "mergeStateStatus": merge,
        "isInMergeQueue": false, "isMergeQueueEnabled": false,
        "statusCheckRollup": { "state": "SUCCESS" }
    })
}

/// Puts the pull request read, ready to merge, second in a stack on `main`: on `below`, under
/// an open #1348.
fn stacked(below: Value) -> impl Fn(&mut Value) {
    move |repository: &mut Value| {
        ready("SQUASH")(repository);
        let pull = &mut repository["pullRequest"];
        let (mut current, mut above) = (layer(1347, "OPEN", "CLEAN"), layer(1348, "OPEN", "CLEAN"));
        current["headRefName"] = pull["headRefName"].clone();
        above["baseRefName"] = pull["headRefName"].clone();
        pull["stackEntry"] = json!({ "position": 2 });
        pull["stack"] = json!({
            "number": 4, "size": 3, "baseRefName": "main",
            "entries": { "nodes": [
                { "position": 1, "pullRequest": below },
                { "position": 2, "pullRequest": current },
                { "position": 3, "pullRequest": above },
            ] }
        });
    }
}

/// Records the pull requests that would open, in place of opening them.
fn record_opened(cx: &mut VisualTestContext) -> Rc<RefCell<Vec<u64>>> {
    let opened = Rc::new(RefCell::new(Vec::new()));
    let sink = opened.clone();
    cx.update(|_, cx| {
        cx.on_action(move |action: &OpenPullRequest, _| sink.borrow_mut().push(action.number));
    });
    opened
}

// ---------------------------------------------------------------------------------------
// Seeing a stack

/// The detail says where the pull request is in its stack, draws every layer, and one key or
/// click opens another one.
#[gpui::test]
fn a_stacked_pull_request_shows_its_layers_and_steps_between_them(cx: &mut TestAppContext) {
    let (app, gate, cx) = open_merge_box(opened(&stacked(layer(1346, "OPEN", "CLEAN"))), cx);
    assert!(drawn("pull-stack-step", cx), "its place, in the header");
    let opened = record_opened(cx);
    cx.simulate_keystrokes("alt-shift-up");
    cx.simulate_keystrokes("alt-shift-down");
    click("pull-stack-up", cx);
    click("pull-stack-down", cx);
    assert_eq!(*opened.borrow(), [1348, 1346, 1348, 1346]);

    scroll_to_box(&app, cx);
    let top_of = |selector, cx: &mut VisualTestContext| {
        cx.debug_bounds(selector)
            .unwrap_or_else(|| panic!("`{selector}` is drawn"))
            .top()
    };
    let order = [
        top_of("pull-stack-layer-1348", cx),
        top_of("pull-stack-layer-1347", cx),
        top_of("pull-stack-layer-1346", cx),
        top_of("pull-stack-base", cx),
        top_of("pull-merge-box", cx),
    ];
    assert!(
        order.is_sorted(),
        "top first, over the merge box: {order:?}"
    );
    click("pull-stack-layer-1346", cx);
    click("pull-stack-layer-1347", cx);
    assert_eq!(
        opened.borrow()[4..],
        [1346],
        "the layer shown is not a link to itself"
    );
    assert_all_served(&gate);
}

/// A pull request in no stack is drawn, and read, as before.
#[gpui::test]
fn a_pull_request_in_no_stack_has_no_sign_of_one(cx: &mut TestAppContext) {
    let on_the_default_branch = |repository: &mut Value| {
        ready("SQUASH")(repository);
        repository["defaultBranchRef"] = json!({ "name": "main" });
    };
    let (app, gate, cx) = open_merge_box(opened(&on_the_default_branch), cx);
    assert!(!drawn("pull-stack-step", cx));
    scroll_to_box(&app, cx);
    assert!(drawn("pull-merge-button", cx));
    for sign in ["pull-stack-map", "pull-stack-offer", "pull-stack-message"] {
        assert!(!drawn(sign, cx), "{sign}");
    }
    let opened = record_opened(cx);
    cx.simulate_keystrokes("alt-shift-up");
    assert_eq!(*opened.borrow(), Vec::<u64>::new());
    assert_all_served(&gate);
}

/// The list marks the stacked ones, and only those.
#[gpui::test]
fn the_list_marks_a_stacked_pull_request(cx: &mut TestAppContext) {
    let mut second = node(12, "Second layer");
    second["stackEntry"] = json!({ "position": 2, "stack": { "size": 3 } });
    let rows = vec![second, node(11, "On its own")];
    let exchanges = [
        vec![viewer(), repository(), probe()],
        vec![
            open_page(rows, 2, None, None),
            search(REVIEW_SEARCH, Vec::new()),
        ],
    ]
    .concat();
    let repo = widgets();
    let (_app, transport, cx) = open_app(Some(repo), &exchanges, None, cx);
    sign_in(cx);
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-3");
    assert!(drawn("pull-stack-12", cx));
    assert!(!drawn("pull-stack-11", cx));
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

// ---------------------------------------------------------------------------------------
// What merging lands

/// A layer below that is not ready keeps this one from merging, and the box says which.
#[gpui::test]
fn a_layer_below_that_is_not_ready_blocks_the_merge_and_is_named(cx: &mut TestAppContext) {
    let mut below = layer(1346, "OPEN", "BLOCKED");
    below["reviewDecision"] = json!("CHANGES_REQUESTED");
    let (app, gate, cx) = open_merge_box(opened(&stacked(below)), cx);
    assert_eq!(
        headline(&app, cx),
        Some((
            MergeTone::Danger,
            "Blocked by #1346, below it in the stack".to_owned()
        ))
    );
    scroll_to_box(&app, cx);
    for button in ["pull-merge-button", "pull-merge-bypass"] {
        assert!(!drawn(button, cx), "{button}");
    }
    assert_all_served(&gate);
}

// ---------------------------------------------------------------------------------------
// Making and dissolving a stack

/// Dissolving asks first, sends one request, and the map goes at once.
#[gpui::test]
fn dissolving_asks_first_and_takes_the_map_away(cx: &mut TestAppContext) {
    let url = "https://api.github.com/repos/octocat/Hello-World/stacks/4/unstack";
    let mut rest = opened(&stacked(layer(1346, "OPEN", "CLEAN")));
    rest.push(
        json!({
            "request": { "method": "POST", "url": url }, "response": { "status": 204 }
        })
        .to_string(),
    );
    rest.extend(after_write(&ready("SQUASH")));
    let (app, gate, cx) = open_merge_box(rest, cx);
    scroll_to_box(&app, cx);
    click("pull-stack-dissolve", cx);
    assert_eq!(
        bodies(&gate, "POST", url).len(),
        0,
        "nothing before the answer"
    );
    click("confirm-accept", cx);
    assert_eq!(bodies(&gate, "POST", url).len(), 1);
    assert!(!drawn("pull-stack-map", cx));
    assert!(!drawn("pull-stack-step", cx));
    assert_all_served(&gate);
}

/// `exchanges` about octocat/Hello-World, made about the repository that is open.
fn of_widgets(exchanges: Vec<String>) -> Vec<String> {
    exchanges
        .into_iter()
        .map(|exchange| {
            exchange
                .replace("octocat/Hello-World", "ada/widgets")
                .replace(r#""owner":"octocat""#, r#""owner":"ada""#)
                .replace(r#""name":"Hello-World""#, r#""name":"widgets""#)
        })
        .collect()
}

/// The open pull requests of ada/widgets as the branch switcher lists them: #12 from
/// `branch` at `sha`.
fn listed(branch: &str, sha: &str) -> String {
    graphql(
        "OpenPulls",
        json!({ "owner": "ada", "name": "widgets", "first": 25, "after": null }),
        json!({ "repository": { "pullRequests": {
            "pageInfo": { "endCursor": null, "hasNextPage": false },
            "nodes": [{
                "number": 12, "title": "Add the widget", "isDraft": false,
                "url": "https://github.com/ada/widgets/pull/12",
                "updatedAt": "2026-12-03T10:00:00Z",
                "maintainerCanModify": true, "author": { "login": "ada" },
                "baseRefName": "main", "headRefName": branch, "headRefOid": sha,
                "headRepository": { "name": "widgets", "owner": { "login": "ada" } },
                "commits": { "nodes": [] }
            }]
        } } }),
    )
}

fn list_open_pulls(cx: &mut VisualTestContext) {
    let sync = app_state(cx, |state, _| state.sync.clone());
    sync.update(cx, SyncService::refresh_open_pulls);
    redraw(cx);
}

const STACKS: &str = "https://api.github.com/repos/ada/widgets/stacks";

/// GitHub's answer to "which stack holds #12": none.
fn no_stack_of_12() -> String {
    get(&format!("{STACKS}?pull_request=12"), json!([]))
}

/// The request that stacks `number` on #12, answered with `status`.
fn stack_on_12(number: u64, status: u16) -> String {
    let answer = if status == 201 {
        json!({ "id": 9, "number": 4, "open": true, "base": { "ref": "main" },
                "pull_requests": [{ "number": 12 }, { "number": number }] })
    } else {
        json!({ "message": "Server Error" })
    };
    exchange(
        json!({ "method": "POST", "url": STACKS, "body": { "pull_requests": [12, number] } }),
        status,
        answer,
    )
}

/// A pull request based on another one's branch is offered to be stacked on it. A failure
/// says so and leaves the button, which then finishes the work. A merge confirmed meanwhile
/// waits, and closes once the stack is read: it would land the one below too.
#[gpui::test]
fn a_pull_request_on_anothers_branch_can_be_stacked_on_it(cx: &mut TestAppContext) {
    let based = |repository: &mut Value| {
        ready("SQUASH")(repository);
        repository["pullRequest"]["baseRefName"] = json!("topic-12");
    };
    let mut rest = of_widgets(opened(&based));
    rest.push(listed("topic-12", PR_HEAD));
    rest.extend([no_stack_of_12(), stack_on_12(1347, 500)]);
    // It may have been carried out all the same.
    rest.extend(of_widgets(after_write(&based)));
    rest.extend([no_stack_of_12(), stack_on_12(1347, 201)]);
    rest.extend(of_widgets(after_write(&stacked(layer(
        12, "OPEN", "CLEAN",
    )))));
    let (app, gate, cx) = open_pull(&github_repo(), rest, cx);
    scroll_to_box(&app, cx);
    assert!(
        !drawn("pull-stack-offer", cx),
        "nothing is known below it yet"
    );
    list_open_pulls(cx);
    scroll_to_box(&app, cx);
    click("pull-stack-link", cx);
    assert!(drawn("pull-stack-message", cx), "why it was not linked");
    scroll_to_box(&app, cx);
    gate.hold_gets();
    click("pull-stack-link", cx);
    click("pull-merge-button", cx);
    scroll_to_box(&app, cx);
    click("pull-merge-confirm", cx);
    let merge = MERGE.replace("octocat/Hello-World", "ada/widgets");
    assert_eq!(bodies(&gate, "PUT", &merge), Vec::<Value>::new());
    gate.release();
    redraw(cx);
    scroll_to_box(&app, cx);
    assert!(drawn("pull-stack-layer-12", cx), "the stack, read again");
    assert!(!drawn("pull-merge-confirm", cx));
    assert!(drawn("pull-merge-error", cx), "why it closed");
    assert!(!drawn("pull-stack-message", cx));
    assert_all_served(&gate);
}

/// [`based_on_topic_12`]'s question to GitHub, and its answer: #12, still open.
fn pull_of_topic_12() -> String {
    let mut below = pull(12, false);
    below["head"]["ref"] = json!("topic-12");
    get(&PULLS.replace("feature", "topic-12"), json!([below]))
}

/// Ready to merge, on the branch of #12 in a repository whose default branch is `main`.
fn based_on_topic_12(repository: &mut Value) {
    ready("SQUASH")(repository);
    repository["defaultBranchRef"] = json!({ "name": "main" });
    repository["pullRequest"]["baseRefName"] = json!("topic-12");
}

/// While the list of open pull requests does not know the base, GitHub is asked about it,
/// once however often the page is fed.
#[gpui::test]
fn github_is_asked_once_which_pull_request_the_base_belongs_to(cx: &mut TestAppContext) {
    let mut rest = of_widgets(opened(&based_on_topic_12));
    rest.extend([pull_of_topic_12(), listed("another", PR_HEAD)]);
    let (app, gate, cx) = open_pull(&github_repo(), rest, cx);
    scroll_to_box(&app, cx);
    assert!(drawn("pull-stack-link", cx));
    list_open_pulls(cx);
    scroll_to_box(&app, cx);
    assert!(drawn("pull-stack-link", cx), "the list does not know #12");
    assert_all_served(&gate);
}

/// F5 asks about the base again: after a question that failed, and when #12 may have been
/// closed since. The pull request itself is unchanged each time.
#[gpui::test]
fn f5_asks_again_which_pull_request_the_base_belongs_to(cx: &mut TestAppContext) {
    let lookup = PULLS.replace("feature", "topic-12");
    let unchanged = json!({
        "request": { "method": "GET",
            "url": "https://api.github.com/repos/ada/widgets/pulls/1347",
            "headers": { "if-none-match": "W/\"p1\"" } },
        "response": { "status": 304, "headers": { "etag": "W/\"p1\"" } }
    })
    .to_string();
    // F5 reads the review threads anew as well.
    let threads = of_widgets(review_thread_pages());
    let mut rest = of_widgets(opened(&based_on_topic_12));
    rest.push(exchange(
        json!({ "method": "GET", "url": lookup }),
        404,
        json!({ "message": "Not Found" }),
    ));
    rest.extend([unchanged.clone(), pull_of_topic_12()]);
    rest.extend(threads.clone());
    rest.extend([unchanged, get(&lookup, json!([]))]);
    rest.extend(threads);
    let (app, gate, cx) = open_pull(&github_repo(), rest, cx);
    let mut offered = Vec::new();
    for keys in [None, Some("f5"), Some("f5")] {
        if let Some(keys) = keys {
            cx.simulate_keystrokes(keys);
            redraw(cx);
        }
        scroll_to_box(&app, cx);
        offered.push(drawn("pull-stack-link", cx));
    }
    assert_eq!(offered, [false, true, false], "failed, found, closed");
    assert_all_served(&gate);
}

/// Opens the pull request on topic-12's branch, changed by `edit`: no question about its base
/// goes out, and nothing is offered.
fn asks_nothing(edit: impl Fn(&mut Value), cx: &mut TestAppContext) {
    let cannot_join = |repository: &mut Value| {
        based_on_topic_12(repository);
        edit(repository);
    };
    let (app, gate, cx) = open_pull(&github_repo(), of_widgets(opened(&cannot_join)), cx);
    scroll_to_box(&app, cx);
    assert!(!drawn("pull-stack-offer", cx));
    assert_all_served(&gate);
}

#[gpui::test]
fn a_pull_request_from_a_fork_asks_nothing_about_its_base(cx: &mut TestAppContext) {
    asks_nothing(
        |repository| repository["pullRequest"]["isCrossRepository"] = json!(true),
        cx,
    );
}

#[gpui::test]
fn a_viewer_who_may_not_write_asks_nothing_about_the_base(cx: &mut TestAppContext) {
    asks_nothing(
        |repository| repository["viewerPermission"] = json!("READ"),
        cx,
    );
}

/// The app on `second`, a branch started from `feature`, which #12 comes from. GitHub serves
/// what creating its pull request (#13, on `feature`) asks, and `more` for the tip of
/// `feature`.
fn on_second(
    more: impl FnOnce(&str) -> Vec<String>,
    cx: &mut TestAppContext,
) -> (OnSecond, &mut VisualTestContext) {
    let (repo, bare) = fixture(true);
    let tip = repo.rev_parse("feature");
    repo.git(&["switch", "-q", "-c", "second"]);
    std::fs::write(repo.path().join("c.txt"), "three\n").unwrap();
    repo.git(&["add", "c.txt"]);
    repo.git(&["commit", "-q", "-m", "Spin it faster"]);
    let mut second = pull(13, false);
    second["head"]["ref"] = json!("second");
    second["base"]["ref"] = json!("feature");
    let mut exchanges = vec![
        viewer(),
        repository(),
        no_templates(),
        no_collaborators(),
        exchange(
            json!({
                "method": "POST",
                "url": "https://api.github.com/repos/ada/widgets/pulls",
                "body": {
                    "title": "Spin it faster", "head": "second", "base": "feature", "body": "",
                    "draft": false, "maintainer_can_modify": true
                }
            }),
            201,
            second.clone(),
        ),
        get(&PULLS.replace("feature", "second"), json!([second])),
        no_rules("second"),
    ];
    exchanges.extend(checks(Vec::new()));
    exchanges.extend(more(&tip));
    let (app, transport, cx) = open_app(Some(repo), &exchanges, None, cx);
    sign_in(cx);
    cx.run_until_parked();
    let second = OnSecond {
        app,
        transport,
        _bare: bare,
    };
    (second, cx)
}

struct OnSecond {
    app: TestApp,
    transport: Arc<ReplayTransport>,
    /// Where the branch is pushed.
    _bare: TestRepo,
}

fn create_dialog(app: &TestApp, cx: &mut VisualTestContext) -> Entity<CreatePullRequestDialog> {
    cx.simulate_keystrokes("ctrl-r");
    cx.run_until_parked();
    dialog::<CreatePullRequestDialog>(app, cx).expect("the create dialog opens")
}

/// Every request was served, and every stack request served was asked for.
fn assert_stack_requests_served(transport: &ReplayTransport) {
    assert_eq!(transport.unmatched(), Vec::<String>::new());
    let left = transport.unused();
    assert!(
        !left.iter().any(|line| line.contains("stacks")),
        "linked once, after creating: {left:?}"
    );
}

/// Creates the pull request of a branch started from #12's, GitHub answering `linked` to the
/// stack. Returns the toast's title.
fn create_on_12(linked: u16, cx: &mut TestAppContext) -> String {
    let more = |tip: &str| {
        vec![
            listed("feature", tip),
            no_stack_of_12(),
            stack_on_12(13, linked),
        ]
    };
    let (on_second, cx) = on_second(more, cx);
    list_open_pulls(cx);
    let form = create_dialog(&on_second.app, cx);
    assert!(!drawn("pr-stacked", cx), "main has no pull request");
    click("pr-stack-on", cx);
    let below = form.read_with(cx, |form, cx| {
        (form.base().1, form.stacks_on(cx).map(|below| below.number))
    });
    assert_eq!(below, (Some("feature".to_owned()), Some(12)));
    assert!(drawn("pr-stacked", cx));
    form.update_in(cx, CreatePullRequestDialog::submit);
    cx.run_until_parked();
    assert_stack_requests_served(&on_second.transport);
    last_toast(cx).expect("a toast says so").title.to_string()
}

/// Picks #12's branch as the base and creates the pull request before GitHub has said whose
/// branch that is; `lookup` answers that, `then` what follows. With `alone` the pull request
/// is to be on its own. Returns the toast's title.
fn create_before_the_answer(
    lookup: String,
    then: Vec<String>,
    alone: bool,
    cx: &mut TestAppContext,
) -> String {
    let more = |_: &str| [vec![lookup], then].concat();
    let (on_second, cx) = on_second(more, cx);
    let form = create_dialog(&on_second.app, cx);
    form.update_in(cx, |form, window, cx| {
        form.title_field()
            .update(cx, |title, cx| title.set_text("Spin it faster", cx));
        form.body_field()
            .update(cx, |body, cx| body.set_text("", cx));
        form.set_stacked(!alone, cx);
        form.select_base_branch("feature".to_owned(), window, cx);
        assert_eq!(form.stacks_on(cx), None, "not answered yet");
        form.submit(window, cx);
    });
    cx.run_until_parked();
    assert_stack_requests_served(&on_second.transport);
    last_toast(cx).expect("a toast says so").title.to_string()
}

/// Creating waits for GitHub's answer about the base just picked, so the stack is made.
#[gpui::test]
fn creating_waits_for_what_the_base_belongs_to(cx: &mut TestAppContext) {
    let lookup = get(PULLS, json!([pull(12, false)]));
    let then = vec![no_stack_of_12(), stack_on_12(13, 201)];
    assert_eq!(
        create_before_the_answer(lookup, then, false, cx),
        "Created #13"
    );
}

/// An answer that never came keeps no pull request from being created, and no stack is
/// claimed or asked for.
#[gpui::test]
fn a_failed_question_about_the_base_still_creates(cx: &mut TestAppContext) {
    let lookup = exchange(
        json!({ "method": "GET", "url": PULLS }),
        404,
        json!({ "message": "Not Found" }),
    );
    assert_eq!(
        create_before_the_answer(lookup, Vec::new(), false, cx),
        "Created #13"
    );
}

/// One that is to be on its own stays so, whatever GitHub answers.
#[gpui::test]
fn one_on_its_own_is_not_stacked_by_a_late_answer(cx: &mut TestAppContext) {
    let lookup = get(PULLS, json!([pull(12, false)]));
    assert_eq!(
        create_before_the_answer(lookup, Vec::new(), true, cx),
        "Created #13"
    );
}

/// The toggle counts until the pull request is created, also for a base known at once.
#[gpui::test]
fn turning_the_stack_off_while_creating_counts(cx: &mut TestAppContext) {
    let (on_second, cx) = on_second(|tip| vec![listed("feature", tip)], cx);
    list_open_pulls(cx);
    let form = create_dialog(&on_second.app, cx);
    click("pr-stack-on", cx);
    form.update_in(cx, |form, window, cx| {
        assert!(form.stacks_on(cx).is_some());
        form.submit(window, cx);
        form.set_stacked(false, cx);
    });
    cx.run_until_parked();
    assert_stack_requests_served(&on_second.transport);
    let toast = last_toast(cx).expect("a toast says so");
    assert_eq!(toast.title.to_string(), "Created #13");
}

#[gpui::test]
fn a_branch_started_from_another_pull_request_becomes_the_next_layer(cx: &mut TestAppContext) {
    assert_eq!(create_on_12(201, cx), "Created #13");
}

/// The pull request exists even when the stack could not be made, and the toast says both;
/// its page then offers the rest ([`a_pull_request_on_anothers_branch_can_be_stacked_on_it`]).
#[gpui::test]
fn a_stack_that_fails_after_creating_is_said(cx: &mut TestAppContext) {
    assert_eq!(create_on_12(500, cx), "Created #13 without its stack");
}

/// The app on a stack whose bottom branch lacks commits of `main`, the branch checked out
/// being its top, scrolled to "Rebase onto origin/main…". GitHub's `main` is one commit ahead
/// of the clone's `origin/main`.
fn behind_main(cx: &mut TestAppContext) -> (Behind, &mut VisualTestContext) {
    let stale = |repository: &mut Value| {
        stacked(layer(1346, "OPEN", "BEHIND"))(repository);
        repository["pullRequest"]["stack"]["entries"]["nodes"][2]["pullRequest"]["headRefName"] =
            json!("main");
    };
    let (app, gate, cx) = open_pull(&github_repo(), of_widgets(opened(&stale)), cx);
    let bare = TestRepo::new_bare();
    let repo = app.repo();
    repo.git(&["branch", "-M", "main"]);
    let address = bare.path().display().to_string();
    repo.git(&["push", "-q", &address, "main"]);
    repo.git(&["config", &format!("url.{address}.insteadOf"), ORIGIN]);
    repo.git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
    TestRepo::clone_of(&bare).run("write b.txt two\ncommit Newer\ngit push -q origin HEAD:main");
    scroll_to_box(&app, cx);
    assert!(drawn("pull-stack-rebase", cx));
    (Behind { app, gate, bare }, cx)
}

struct Behind {
    app: TestApp,
    gate: Arc<Gate>,
    bare: TestRepo,
}

/// The rebase starts from what GitHub has now, not from the last fetch.
#[gpui::test]
fn rebasing_a_stack_fetches_first(cx: &mut TestAppContext) {
    let (Behind { app, gate, bare }, cx) = behind_main(cx);
    click("pull-stack-rebase", cx);
    assert_eq!(
        app.repo().rev_parse("origin/main"),
        bare.rev_parse("main"),
        "fetched"
    );
    let rebase = dialog::<RebaseDialog>(&app, cx).expect("the rebase dialog opens");
    let ahead = rebase.read_with(cx, |rebase, _| {
        rebase.preview().map(|preview| preview.onto_ahead)
    });
    assert_eq!(ahead, Some(1), "it counts the new commit");
    assert_all_served(&gate);
}

/// A fetch that fails is said, and no dialog offers the old commit.
#[gpui::test]
fn a_failed_fetch_opens_no_rebase(cx: &mut TestAppContext) {
    let (Behind { app, gate, bare }, cx) = behind_main(cx);
    std::fs::remove_file(bare.path().join("HEAD")).unwrap();
    click("pull-stack-rebase", cx);
    assert!(dialog::<RebaseDialog>(&app, cx).is_none());
    let said: Vec<String> = toasts(cx)
        .iter()
        .map(|toast| toast.title.to_string())
        .collect();
    assert!(
        said.iter().any(|title| title.contains("Fetching origin")),
        "{said:?}"
    );
    assert_all_served(&gate);
}

/// Git may keep the branch where it was (fetch settings that allow fast-forwards only) and
/// still end well: that is said, and no dialog offers the old commit.
#[gpui::test]
fn a_refused_update_opens_no_rebase(cx: &mut TestAppContext) {
    let (Behind { app, gate, bare }, cx) = behind_main(cx);
    let repo = app.repo();
    let refspec = "refs/heads/*:refs/remotes/origin/*";
    repo.git(&["config", "--replace-all", "remote.origin.fetch", refspec]);
    let elsewhere = repo.git(&["commit-tree", "HEAD^{tree}", "-m", "Rewritten since"]);
    let elsewhere = elsewhere.trim();
    repo.git(&["update-ref", "refs/remotes/origin/main", elsewhere]);
    click("pull-stack-rebase", cx);
    assert_eq!(app.repo().rev_parse("origin/main"), elsewhere, "not moved");
    assert!(dialog::<RebaseDialog>(&app, cx).is_none());
    let said = last_toast(cx).expect("a toast says why nothing opened");
    assert_eq!(said.title.to_string(), "origin/main was not updated");
    assert_ne!(bare.rev_parse("main"), elsewhere, "GitHub has another one");
    assert_all_served(&gate);
}

/// Someone who went to another screen during the fetch gets no dialog over it.
#[gpui::test]
fn no_rebase_opens_over_another_screen(cx: &mut TestAppContext) {
    let (Behind { app, bare, .. }, cx) = behind_main(cx);
    let button = cx
        .debug_bounds("pull-stack-rebase")
        .expect("drawn")
        .center();
    let shell = app.shell.clone();
    // Dispatched in the window, not simulated: that would run the fetch to its end first.
    cx.update(|window, cx| {
        let down = MouseDownEvent {
            button: MouseButton::Left,
            position: button,
            modifiers: Modifiers::none(),
            click_count: 1,
            first_mouse: false,
        };
        let up = MouseUpEvent {
            button: MouseButton::Left,
            position: button,
            modifiers: Modifiers::none(),
            click_count: 1,
        };
        window.dispatch_event(PlatformInput::MouseDown(down), cx);
        window.dispatch_event(PlatformInput::MouseUp(up), cx);
        shell.update(cx, |shell, cx| shell.navigate(Screen::Changes, window, cx));
    });
    cx.run_until_parked();
    assert_eq!(
        app.repo().rev_parse("origin/main"),
        bare.rev_parse("main"),
        "fetched"
    );
    assert!(dialog::<RebaseDialog>(&app, cx).is_none());
}

/// A branch of the stack that lacks commits of the one below is said, with where to rebase it:
/// from the top of the stack, once the branch there is checked out.
#[gpui::test]
fn a_stack_out_of_date_is_rebased_from_its_top(cx: &mut TestAppContext) {
    let stale = |top: &str| {
        let top = top.to_owned();
        move |repository: &mut Value| {
            stacked(layer(1346, "OPEN", "BEHIND"))(repository);
            repository["pullRequest"]["stack"]["entries"]["nodes"][2]["pullRequest"]["headRefName"] =
                json!(top);
        }
    };
    let current = widgets()
        .git(&["branch", "--show-current"])
        .trim()
        .to_owned();
    let mut rest = of_widgets(opened(&stale("elsewhere")));
    rest.extend(of_widgets(after_write(&stale(&current))));
    let (app, gate, cx) = open_pull(&github_repo(), rest, cx);
    app.repo()
        .git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
    scroll_to_box(&app, cx);
    assert!(drawn("pull-stack-stale", cx));
    assert!(
        !drawn("pull-stack-rebase", cx),
        "a rebase from here would leave the layers above behind"
    );
    // The next poll reads the pull request again whatever its own probe says: that says
    // nothing about the other layers.
    cx.executor().advance_clock(Duration::from_mins(1));
    redraw(cx);
    scroll_to_box(&app, cx);
    assert!(drawn("pull-stack-rebase", cx));
    assert_all_served(&gate);
}

/// [`stacked`] in a repository that keeps merged branches.
fn kept(below: Value) -> impl Fn(&mut Value) {
    let stacked = stacked(below);
    move |repository: &mut Value| {
        stacked(repository);
        repository["deleteBranchOnMerge"] = json!(false);
    }
}

/// A pull request whose merge lands #1346 too, at its merge box: `reads` answer what follows.
fn confirming(reads: Vec<String>, cx: &mut TestAppContext) -> Confirming<'_> {
    let mut rest = opened(&kept(layer(1346, "OPEN", "CLEAN")));
    rest.extend(reads);
    let (app, gate, cx) = open_merge_box(rest, cx);
    assert_eq!(
        headline(&app, cx),
        Some((MergeTone::Success, "Ready to merge".to_owned()))
    );
    scroll_to_box(&app, cx);
    (app, gate, cx)
}

type Confirming<'a> = (TestApp, Arc<Gate>, &'a mut VisualTestContext);

/// Merging a stacked pull request names the ones that land with it, asks for no message and
/// offers no deletion of a branch the layer above targets; Confirm waits until the stack is
/// read again, then sends exactly the documented body.
#[gpui::test]
fn merging_a_stacked_pull_request_names_what_lands_and_reads_it_again(cx: &mut TestAppContext) {
    let mut reads = after_write(&kept(layer(1346, "OPEN", "CLEAN")));
    let body = json!({ "sha": SHA, "merge_action": "direct_merge", "merge_method": "squash" });
    reads.push(merge_put(&body, 200, &merged_answer()));
    reads.extend(after_write(&merged(false)));
    let (app, gate, cx) = confirming(reads, cx);
    gate.hold_gets();
    click("pull-merge-button", cx);
    scroll_to_box(&app, cx);
    assert!(drawn("pull-merge-group", cx));
    for absent in [
        "pull-merge-title",
        "pull-merge-message",
        "pull-merge-delete-after",
    ] {
        assert!(!drawn(absent, cx), "{absent}");
    }
    click("pull-merge-confirm", cx);
    assert!(
        bodies(&gate, "PUT", MERGE).is_empty(),
        "not before the stack is read again"
    );
    gate.release();
    redraw(cx);
    scroll_to_box(&app, cx);
    click("pull-merge-confirm", cx);
    assert_eq!(bodies(&gate, "PUT", MERGE), [body]);
    assert_eq!(
        headline(&app, cx),
        Some((MergeTone::Merged, "Merged into main by ada".to_owned()))
    );
    assert_all_served(&gate);
}

/// New commits on a layer below, found by that read, close the confirmation: nothing the
/// viewer did not confirm is merged.
#[gpui::test]
fn new_commits_below_close_the_confirmation(cx: &mut TestAppContext) {
    let mut pushed = layer(1346, "OPEN", "CLEAN");
    pushed["headRefOid"] = json!("b".repeat(40));
    let (app, gate, cx) = confirming(after_write(&kept(pushed)), cx);
    click("pull-merge-button", cx);
    scroll_to_box(&app, cx);
    assert!(!drawn("pull-merge-confirm", cx));
    assert!(drawn("pull-merge-error", cx), "why it closed");
    assert_eq!(bodies(&gate, "PUT", MERGE), Vec::<Value>::new());
    assert_all_served(&gate);
}

/// Conflicts in a stack are rebased away: merging the base into one layer would leave a
/// history GitHub does not land.
#[gpui::test]
fn a_stacked_pull_request_offers_no_merge_of_its_base(cx: &mut TestAppContext) {
    let conflicting = |stack: bool| {
        move |repository: &mut Value| {
            stacked(layer(1346, "OPEN", "CLEAN"))(repository);
            let pull = &mut repository["pullRequest"];
            pull["mergeable"] = json!("CONFLICTING");
            pull["mergeStateStatus"] = json!("DIRTY");
            if !stack {
                pull["stack"] = Value::Null;
                pull["stackEntry"] = Value::Null;
            }
        }
    };
    let mut rest = opened(&conflicting(true));
    rest.extend(opened(&conflicting(false)));
    let (app, gate, cx) = open_merge_box(rest, cx);
    scroll_to_box(&app, cx);
    assert!(!drawn("pull-merge-resolve-conflicts", cx));
    cx.executor().advance_clock(Duration::from_mins(1));
    redraw(cx);
    scroll_to_box(&app, cx);
    assert!(drawn("pull-merge-resolve-conflicts", cx), "on its own");
    assert_all_served(&gate);
}

/// Long titles and branch names give way in the smallest window: every layer's state, the
/// step in the header and the actions stay inside it.
#[gpui::test]
fn the_stack_fits_the_smallest_and_a_very_wide_window(cx: &mut TestAppContext) {
    let mut below = layer(1346, "OPEN", "BEHIND");
    below["title"] = json!("A title that goes on ".repeat(12));
    below["baseRefName"] = json!("a-branch-name-that-goes-on-".repeat(6));
    let (app, gate, cx) = open_merge_box(opened(&stacked(below)), cx);
    cx.simulate_resize(size(px(800.), px(500.)));
    let inside = |selector, cx: &mut VisualTestContext| {
        assert!(drawn(selector, cx), "`{selector}` is drawn");
        let bounds = cx.debug_bounds(selector).expect("drawn");
        assert!(
            bounds.left() >= px(0.) && bounds.right() <= px(800.),
            "`{selector}` at {bounds:?}"
        );
    };
    inside("pull-stack-step", cx);
    scroll_to_box(&app, cx);
    for selector in [
        "pull-stack-map",
        "pull-stack-state-1346",
        "pull-stack-state-1348",
        "pull-stack-dissolve",
        "pull-merge-box",
    ] {
        inside(selector, cx);
    }
    // On a very wide one it keeps to the merge box's column.
    cx.simulate_resize(size(px(2560.), px(1440.)));
    scroll_to_box(&app, cx);
    let map = cx.debug_bounds("pull-stack-map").expect("drawn");
    let merge_box = cx.debug_bounds("pull-merge-box").expect("drawn");
    assert_eq!(
        (map.left(), map.right()),
        (merge_box.left(), merge_box.right())
    );
    assert_all_served(&gate);
}
