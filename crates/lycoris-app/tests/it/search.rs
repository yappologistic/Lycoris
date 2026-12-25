//! The Search screen: `Ctrl+Shift+K` shows it, a query in GitHub's
//! search syntax lists issues and pull requests of any repository, a result opens in the
//! app, the presets write "My issues" and "My pull requests", and the field completes
//! qualifiers.
//!
//! The request budget, each rule a test of its own: typing is debounced
//! (300 ms), requests start at least 2 s apart, a query seen before shows its results
//! without waiting, and a hidden screen asks nothing.
//!
//! GitHub answers are fixtures in the documented shape of
//! <https://docs.github.com/en/graphql/reference/queries#search>; nothing goes to the
//! network.

use std::sync::Arc;
use std::time::Duration;

use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext};
use lycoris_app::issues::IssuesScreen;
use lycoris_app::search::SearchScreen;
use lycoris_app::{SELECTION_REST, Screen};
use lycoris_github::ReplayTransport;
use lycoris_state::{ItemSearch, SEARCH_DEBOUNCE, SEARCH_MIN_INTERVAL, SEARCH_REFRESH};
use lycoris_testkit::TestRepo;
use serde_json::{Value, json};

use crate::issues::{person, rate_limit};
use crate::links::{issue_12_detail, signed_in_over, signed_in_over_widgets};
use crate::pull_requests::graphql;
use crate::support::TestApp;

fn pull(owner: &str, name: &str, number: u64, title: &str) -> Value {
    json!({
        "__typename": "PullRequest", "number": number, "title": title,
        "url": format!("https://github.com/{owner}/{name}/pull/{number}"),
        "updatedAt": "2026-12-05T10:15:00Z", "pullState": "OPEN", "isDraft": false,
        "author": person("grace"),
        "repository": { "name": name, "owner": { "login": owner } },
        "comments": { "totalCount": 3 },
    })
}

fn issue(owner: &str, name: &str, number: u64, title: &str) -> Value {
    json!({
        "__typename": "Issue", "number": number, "title": title,
        "url": format!("https://github.com/{owner}/{name}/issues/{number}"),
        "updatedAt": "2026-12-04T08:00:00Z", "issueState": "OPEN", "stateReason": null,
        "author": person("monalisa"),
        "repository": { "name": name, "owner": { "login": owner } },
        "comments": { "totalCount": 0 },
    })
}

/// GitHub's answer to the search `query`: `nodes`, all of them on one page.
fn found(query: &str, nodes: &[Value]) -> String {
    graphql(
        "SearchItems",
        json!({ "query": query, "after": null }),
        json!({
            "rateLimit": rate_limit(),
            "search": {
                "issueCount": nodes.len(),
                "pageInfo": { "endCursor": null, "hasNextPage": false },
                "nodes": nodes,
            },
        }),
    )
}

fn two_results(query: &str) -> String {
    found(
        query,
        &[
            pull(
                "octo-org",
                "hello-world",
                77,
                "Read the remote HEAD before fetching",
            ),
            issue("ada", "widgets", 12, "The widget stops spinning"),
        ],
    )
}

fn press(keys: &str, cx: &mut VisualTestContext) {
    cx.simulate_keystrokes(keys);
    cx.run_until_parked();
}

fn redraw(cx: &mut VisualTestContext) {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

fn wait(time: Duration, cx: &mut VisualTestContext) {
    cx.executor().advance_clock(time);
    cx.run_until_parked();
}

fn screen_shown(app: &TestApp, cx: &mut VisualTestContext) -> Screen {
    app.shell.read_with(cx, |shell, _| shell.screen())
}

fn search(app: &TestApp, cx: &mut VisualTestContext) -> Entity<SearchScreen> {
    app.shell
        .read_with(cx, |shell, _| shell.screen_view(Screen::Search))
        .and_then(|view| view.downcast::<SearchScreen>().ok())
        .expect("the Search screen was built")
}

fn model(cx: &mut VisualTestContext) -> Entity<ItemSearch> {
    cx.update(|_, cx| lycoris_app::search::model(cx))
        .expect("the search model")
}

fn field_text(app: &TestApp, cx: &mut VisualTestContext) -> String {
    let screen = search(app, cx);
    screen.read_with(cx, |screen, cx| screen.field().read(cx).text().to_owned())
}

fn completions(app: &TestApp, cx: &mut VisualTestContext) -> Vec<String> {
    let screen = search(app, cx);
    screen.read_with(cx, |screen, _| screen.completions())
}

/// The numbers of the results the model holds for its query.
fn results(cx: &mut VisualTestContext) -> Option<Vec<u64>> {
    let model = model(cx);
    model.read_with(cx, |model, _| {
        model
            .results()
            .map(|results| results.items.iter().map(|item| item.number).collect())
    })
}

/// The queries GitHub was asked, in order.
fn asked(transport: &Arc<ReplayTransport>) -> Vec<String> {
    transport
        .requests()
        .iter()
        .filter(|request| request.url().path() == "/graphql")
        .filter_map(|request| serde_json::from_slice::<Value>(request.body_bytes()).ok())
        .filter(|body| body["operationName"] == "SearchItems")
        .filter_map(|body| body["variables"]["query"].as_str().map(str::to_owned))
        .collect()
}

fn drawn(selector: &'static str, cx: &mut VisualTestContext) -> bool {
    redraw(cx);
    cx.debug_bounds(selector).is_some()
}

fn click(selector: &'static str, cx: &mut VisualTestContext) {
    redraw(cx);
    let bounds = cx.debug_bounds(selector).expect("the element is drawn");
    cx.simulate_click(bounds.center(), Modifiers::none());
    cx.run_until_parked();
}

#[gpui::test]
fn ctrl_shift_k_searches_and_enter_opens_a_result_in_the_app(cx: &mut TestAppContext) {
    // The search, then issue 12 opened in the Issues screen.
    let mut rest = vec![two_results("spin")];
    rest.extend(issue_12_detail());
    let (app, transport, cx) = signed_in_over_widgets(rest, cx);
    assert_eq!(
        Screen::Search.sidebar_entry().map(|entry| entry.rank),
        Some(7),
        "under the Inbox (rank 5)"
    );

    press("ctrl-shift-k", cx);
    assert_eq!(screen_shown(&app, cx), Screen::Search);
    assert!(drawn("search-preset-0", cx));
    // The field has the focus: typing is the query.
    cx.simulate_input("spin");
    cx.run_until_parked();
    assert_eq!(field_text(&app, cx), "spin");
    wait(SEARCH_DEBOUNCE, cx);
    assert_eq!(asked(&transport), ["spin"]);
    assert_eq!(
        results(cx),
        Some(vec![77, 12]),
        "pull requests and issues, mixed"
    );
    assert!(drawn("search-row-0", cx));
    assert!(drawn("search-row-1", cx));

    // Down moves from the field into the results; Enter opens the selected one in the app.
    let screen = search(&app, cx);
    press("down", cx);
    assert_eq!(screen.read_with(cx, |screen, _| screen.selected()), Some(0));
    press("down", cx);
    assert_eq!(screen.read_with(cx, |screen, _| screen.selected()), Some(1));
    press("enter", cx);
    assert_eq!(screen_shown(&app, cx), Screen::Issues);
    let issues = app
        .shell
        .read_with(cx, |shell, _| shell.screen_view(Screen::Issues))
        .and_then(|view| view.downcast::<IssuesScreen>().ok())
        .expect("the Issues screen");
    let shown = issues.read_with(cx, |screen, cx| {
        screen.detail().map(|detail| detail.read(cx).number())
    });
    assert_eq!(shown, Some(12));
    assert_eq!(cx.opened_url(), None, "the browser stays out of it");

    // Back is the search, as it was left, without asking again.
    wait(SELECTION_REST, cx);
    press("alt-left", cx);
    assert_eq!(screen_shown(&app, cx), Screen::Search);
    assert_eq!(field_text(&app, cx), "spin");
    assert!(drawn("search-row-1", cx));
}

#[gpui::test]
fn typing_is_debounced_into_one_request(cx: &mut TestAppContext) {
    let (app, transport, cx) = signed_in_over_widgets(vec![two_results("spin")], cx);
    press("ctrl-shift-k", cx);
    cx.simulate_input("sp");
    wait(SEARCH_DEBOUNCE / 2, cx);
    cx.simulate_input("in");
    wait(SEARCH_DEBOUNCE / 2, cx);
    assert_eq!(asked(&transport), Vec::<String>::new(), "still typing");
    wait(SEARCH_DEBOUNCE / 2, cx);
    assert_eq!(
        asked(&transport),
        ["spin"],
        "one request, for what was typed"
    );
    assert_eq!(field_text(&app, cx), "spin");
}

#[gpui::test]
fn requests_start_two_seconds_apart_and_a_seen_query_shows_at_once(cx: &mut TestAppContext) {
    let (_app, transport, cx) = signed_in_over_widgets(
        vec![
            two_results("spin"),
            found("spinx", &[]),
            two_results("spin"),
        ],
        cx,
    );
    press("ctrl-shift-k", cx);
    cx.simulate_input("spin");
    wait(SEARCH_DEBOUNCE, cx);
    assert_eq!(asked(&transport), ["spin"]);

    // A second query right away waits for the pace, not only for the debounce.
    cx.simulate_input("x");
    wait(SEARCH_DEBOUNCE, cx);
    assert_eq!(asked(&transport), ["spin"], "less than two seconds later");
    assert_eq!(
        results(cx),
        None,
        "nothing is known about the new query yet"
    );
    wait(SEARCH_MIN_INTERVAL.saturating_sub(SEARCH_DEBOUNCE), cx);
    assert_eq!(asked(&transport), ["spin", "spinx"]);
    assert_eq!(results(cx), Some(Vec::new()));

    // Back to the first query: its results are there in the same update.
    press("backspace", cx);
    assert_eq!(
        results(cx),
        Some(vec![77, 12]),
        "from memory, before any request"
    );
    // They are no longer fresh, so GitHub is asked again, paced like any request.
    wait(SEARCH_MIN_INTERVAL, cx);
    assert_eq!(asked(&transport), ["spin", "spinx", "spin"]);
}

/// The results are read again every few minutes and can come back in another order. The
/// selection stays on its issue, so Enter opens the one that was chosen.
#[gpui::test]
fn the_selected_result_is_found_again_when_the_results_are_read_anew(cx: &mut TestAppContext) {
    let moved = found(
        "spin",
        &[
            issue("ada", "widgets", 12, "The widget stops spinning"),
            pull(
                "octo-org",
                "hello-world",
                77,
                "Read the remote HEAD before fetching",
            ),
        ],
    );
    let gone = found(
        "spin",
        &[issue("ada", "widgets", 12, "The widget stops spinning")],
    );
    let (app, _transport, cx) = signed_in_over(
        TestRepo::script("write a.txt one\ncommit First"),
        vec![two_results("spin"), moved, gone],
        cx,
    );
    press("ctrl-shift-k", cx);
    cx.simulate_input("spin");
    wait(SEARCH_DEBOUNCE, cx);
    press("down", cx);
    let screen = search(&app, cx);
    let selected = |cx: &mut VisualTestContext| screen.read_with(cx, |screen, _| screen.selected());
    assert_eq!((selected(cx), results(cx)), (Some(0), Some(vec![77, 12])));

    wait(SEARCH_REFRESH, cx);
    assert_eq!(
        (selected(cx), results(cx)),
        (Some(1), Some(vec![12, 77])),
        "still number 77"
    );
    wait(SEARCH_REFRESH, cx);
    assert_eq!(
        (selected(cx), results(cx)),
        (None, Some(vec![12])),
        "nothing is selected in its place"
    );
}

#[gpui::test]
fn a_hidden_search_asks_nothing_and_a_shown_one_refreshes(cx: &mut TestAppContext) {
    // A repository with no GitHub remote: the quarter of an hour this test waits would
    // otherwise also hold the Actions badge's polls of a GitHub repository's runs (every
    // 2 minutes, screens/actions/badge.rs), which are not what this test counts.
    let (app, transport, cx) = signed_in_over(
        TestRepo::script("write a.txt one\ncommit First"),
        vec![
            two_results("spin"),
            two_results("spin"),
            two_results("spin"),
        ],
        cx,
    );
    press("ctrl-shift-k", cx);
    cx.simulate_input("spin");
    wait(SEARCH_DEBOUNCE, cx);
    assert_eq!(asked(&transport).len(), 1);

    // Another screen shows: the refresh timer stops with the screen.
    press("ctrl-1", cx);
    assert_eq!(screen_shown(&app, cx), Screen::Changes);
    wait(SEARCH_REFRESH * 3, cx);
    assert_eq!(asked(&transport).len(), 1, "hidden: no request");

    // Shown again: the results draw at once and are asked again, since they are old.
    press("ctrl-shift-k", cx);
    assert_eq!(results(cx), Some(vec![77, 12]));
    assert_eq!(asked(&transport).len(), 2, "refreshed on showing");
    // And while it stays shown, every five minutes.
    wait(SEARCH_REFRESH, cx);
    assert_eq!(asked(&transport).len(), 3);
}

#[gpui::test]
fn presets_write_their_query_and_the_field_completes_qualifiers(cx: &mut TestAppContext) {
    let assigned = "is:issue is:open assignee:@me archived:false sort:updated-desc";
    let (app, transport, cx) = signed_in_over_widgets(
        vec![found(
            assigned,
            &[issue("ada", "widgets", 12, "The widget stops spinning")],
        )],
        cx,
    );
    press("ctrl-shift-k", cx);

    // "Assigned to me": the query is written out and asked without the debounce.
    click("search-preset-0", cx);
    assert_eq!(field_text(&app, cx), assigned);
    assert_eq!(asked(&transport), [assigned]);
    assert_eq!(results(cx), Some(vec![12]));

    // A qualifier name, then its values; Tab takes the first, Down and Enter another.
    press("ctrl-a", cx);
    cx.simulate_input("is:p");
    cx.run_until_parked();
    assert_eq!(completions(&app, cx), ["is:pr ", "is:open "]);
    assert!(drawn("search-completions", cx));
    press("tab", cx);
    assert_eq!(field_text(&app, cx), "is:pr ");
    cx.simulate_input("re");
    cx.run_until_parked();
    assert_eq!(completions(&app, cx), ["repo:"]);
    press("down", cx);
    press("enter", cx);
    assert_eq!(field_text(&app, cx), "is:pr repo:");
    assert_eq!(
        completions(&app, cx),
        ["repo:ada/widgets "],
        "the added repositories on GitHub"
    );
    press("tab", cx);
    assert_eq!(field_text(&app, cx), "is:pr repo:ada/widgets ");
    assert_eq!(completions(&app, cx), Vec::<String>::new());
}

/// Results are one account's view of GitHub (private repositories included): once that
/// account is gone, nothing it found is remembered for whoever answers for the host next.
#[gpui::test]
fn results_are_forgotten_when_their_account_signs_out(cx: &mut TestAppContext) {
    let (_app, transport, cx) = signed_in_over_widgets(vec![two_results("spin")], cx);
    press("ctrl-shift-k", cx);
    cx.simulate_input("spin");
    cx.run_until_parked();
    wait(SEARCH_DEBOUNCE, cx);
    assert_eq!(results(cx), Some(vec![77, 12]));

    let (session, key) = crate::support::app_state(cx, |state, cx| {
        let key = state.session.read(cx).accounts()[0].key.clone();
        (state.session.clone(), key)
    });
    let task = session.update(cx, |session, cx| session.sign_out(&key, None, cx));
    cx.run_until_parked();
    cx.foreground_executor().block_test(task);
    cx.run_until_parked();

    // The host searched again, as when its next account signs in: the query is kept, what
    // the account that left found is not.
    let model = model(cx);
    model.update(cx, |model, cx| {
        model.set_host(Some("github.com".to_owned()), cx);
    });
    assert_eq!(
        model.read_with(cx, |model, _| model.query().to_owned()),
        "spin"
    );
    assert_eq!(
        results(cx),
        None,
        "found with the token of the account that left"
    );
    assert_eq!(asked(&transport), ["spin"], "and nobody is there to ask");
}
