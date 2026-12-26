//! The lists' filtering over the full app: a filter the loaded rows answer applies in the
//! same frame and asks nothing; typing asks GitHub once, when it pauses; a filter GitHub
//! already answered is drawn again without a request; the filter menus and the filter field
//! say the same thing in both directions; the repository's labels, milestones and people
//! are asked once for both lists, and never by merely showing one; and a filter is saved as
//! a view, switched to and removed.
//!
//! The replay exchanges are hand-written in the shapes of lycoris-github's
//! `tests/fixtures/filter_options.json` (`RepoFilterOptions`) and
//! `filtered_search_pulls.json` (`FilteredPullRequests`), which carry their docs sources.

use super::*;
use crate::issues;

/// The labels, open milestones and assignable people of ada/widgets: what the first filter
/// menu opened asks, once.
pub(crate) fn filter_options() -> String {
    graphql(
        "RepoFilterOptions",
        json!({ "owner": "ada", "name": "widgets" }),
        json!({
            "rateLimit": rate_limit(),
            "repository": {
                "labels": { "totalCount": 2, "nodes": [
                    { "name": "bug", "color": "d73a4a", "description": "Something isn't working" },
                    { "name": "docs", "color": "0075ca", "description": null }
                ] },
                "milestones": { "totalCount": 1, "nodes": [
                    { "number": 4, "title": "0.2", "dueOn": null, "description": null }
                ] },
                "assignableUsers": { "totalCount": 1, "nodes": [{
                    "login": "grace", "databaseId": 2, "name": "Grace Hopper",
                    "avatarUrl": "https://avatars.example.com/u/2"
                }] }
            }
        }),
    )
}

fn filter_text(app: &TestApp, cx: &mut VisualTestContext) -> String {
    list(app, cx).read_with(cx, PullRequestList::filter_text)
}

fn tab_counts(app: &TestApp, cx: &mut VisualTestContext) -> [Option<usize>; 2] {
    list(app, cx).read_with(cx, PullRequestList::tab_counts)
}

/// The saved views in the settings: list, name, filter.
fn saved_views(cx: &mut VisualTestContext) -> Vec<(String, String, String)> {
    app_state(cx, |state, cx| {
        state
            .settings
            .read(cx)
            .settings()
            .github
            .saved_views
            .iter()
            .map(|view| (view.list.clone(), view.name.clone(), view.query.clone()))
            .collect()
    })
}

#[gpui::test]
fn a_filter_the_loaded_rows_answer_applies_in_the_same_frame_and_asks_nothing(
    cx: &mut TestAppContext,
) {
    // #11 has the most comments.
    let mut busy = draft(11, "Spin the widget faster");
    busy["totalCommentsCount"] = json!(9);
    let rows = vec![labelled(12, "Add the widget"), busy];
    let (app, transport, cx) = signed_in(Some(widgets()), first_show(rows, Vec::new()), cx);
    show_screen(cx);
    assert_eq!(numbers(&app, cx), [12, 11]);
    assert_eq!(
        tab_counts(&app, cx),
        [Some(2), None],
        "the Open tab counts its list; Closed was not read"
    );
    let before = asked(&transport);

    press("/", cx);
    // No frame is drawn and no time passes between the keystrokes and the read.
    cx.simulate_input("draft:true");
    assert_eq!(numbers(&app, cx), [11], "narrowed by the keystroke itself");
    assert!(list(&app, cx).read_with(cx, |list, _| list.filters_locally()));
    assert_eq!(tab_counts(&app, cx), [Some(1), None]);

    // An order the rows carry is theirs to apply too.
    press("ctrl-a", cx);
    cx.simulate_input("sort:comments-desc");
    assert_eq!(numbers(&app, cx), [11, 12]);

    cx.executor().advance_clock(FILTER_PAUSE * 4);
    redraw(cx);
    assert_eq!(numbers(&app, cx), [11, 12]);
    assert_eq!(asked(&transport), before, "GitHub was not asked");
    assert_eq!(unmatched(&transport), Vec::<String>::new());
}

#[gpui::test]
fn typing_asks_github_once_when_it_pauses(cx: &mut TestAppContext) {
    let mut exchanges = first_show(two_rows(), Vec::new());
    exchanges.push(filtered(
        "widget",
        vec![labelled(12, "Add the widget")],
        1,
        3,
    ));
    let (app, transport, cx) = signed_in(Some(widgets()), exchanges, cx);
    show_screen(cx);

    press("/", cx);
    for key in ["w", "i", "d", "g", "e", "t"] {
        cx.simulate_input(key);
        cx.executor().advance_clock(FILTER_PAUSE / 3);
    }
    assert_eq!(
        graphql_requests(&transport, "FilteredPullRequests", None),
        0,
        "six keystrokes, none of them a request"
    );
    assert_eq!(
        numbers(&app, cx),
        [12, 11],
        "both titles hold the word; a body might too, so GitHub is asked"
    );
    assert_eq!(tab_counts(&app, cx), [None, None], "not known yet");

    cx.executor().advance_clock(FILTER_PAUSE);
    redraw(cx);
    assert_eq!(
        graphql_requests(&transport, "FilteredPullRequests", None),
        1,
        "one request for the text typing paused on"
    );
    assert_eq!(numbers(&app, cx), [12]);
    assert_eq!(tab_counts(&app, cx), [Some(1), Some(3)]);
    assert_eq!(unmatched(&transport), Vec::<String>::new());
    assert_eq!(transport.unused(), Vec::<String>::new());
}

#[gpui::test]
fn going_back_to_a_filter_github_answered_asks_nothing(cx: &mut TestAppContext) {
    let mut exchanges = first_show(two_rows(), Vec::new());
    exchanges.extend([
        filtered("widget", vec![labelled(12, "Add the widget")], 1, 3),
        // Without the filter: the tab's own list again, revalidated by its free probe.
        probe_unchanged(),
    ]);
    let (app, transport, cx) = signed_in(Some(widgets()), exchanges, cx);
    show_screen(cx);

    press("/", cx);
    cx.simulate_input("widget");
    cx.executor().advance_clock(FILTER_PAUSE);
    redraw(cx);
    assert_eq!(numbers(&app, cx), [12]);

    press("ctrl-a", cx);
    press("backspace", cx);
    cx.executor().advance_clock(FILTER_PAUSE);
    redraw(cx);
    assert_eq!(filter_text(&app, cx), "");
    assert_eq!(numbers(&app, cx), [12, 11]);

    cx.simulate_input("widget");
    cx.executor().advance_clock(FILTER_PAUSE);
    redraw(cx);
    assert_eq!(numbers(&app, cx), [12], "GitHub's answer from before");
    assert_eq!(tab_counts(&app, cx), [Some(1), Some(3)]);
    assert_eq!(
        graphql_requests(&transport, "FilteredPullRequests", None),
        1,
        "the filter was asked once"
    );
    assert_eq!(unmatched(&transport), Vec::<String>::new());
    assert_eq!(transport.unused(), Vec::<String>::new());
}

#[gpui::test]
fn the_menus_and_the_filter_field_say_the_same(cx: &mut TestAppContext) {
    let mut exchanges = first_show(two_rows(), Vec::new());
    exchanges.push(filter_options());
    let (app, transport, cx) = signed_in(Some(widgets()), exchanges, cx);
    show_screen(cx);
    assert!(drawn("pull-filter-bar", cx));
    assert_eq!(
        graphql_requests(&transport, "RepoFilterOptions", None),
        0,
        "showing the list asks for no choices"
    );

    // A menu writes the text. Its entries: Unlabeled, bug, docs.
    click("pull-filter-label", cx);
    assert!(drawn("pull-filter-label-field", cx));
    assert_eq!(graphql_requests(&transport, "RepoFilterOptions", None), 1);
    click("pull-filter-label-item-1", cx);
    assert_eq!(filter_text(&app, cx), "label:bug");
    assert_eq!(numbers(&app, cx), [12], "and the list applies it at once");
    assert!(
        drawn("pull-filter-label-item-1-checked", cx),
        "labels add up, so the menu stays open with the label checked"
    );
    press("escape", cx);
    assert!(!drawn("pull-filter-label-field", cx));

    // The text checks the menus.
    press("/", cx);
    cx.simulate_input("-label:bug author:grace");
    redraw(cx);
    assert_eq!(numbers(&app, cx), [11]);
    click("pull-filter-label", cx);
    assert!(drawn("pull-filter-label-item-1-excluded", cx));
    // Another menu's button closes this one and opens its own: @me, grace.
    click("pull-filter-author", cx);
    assert!(!drawn("pull-filter-label-field", cx));
    assert!(drawn("pull-filter-author-item-1-checked", cx));

    // Choosing the checked author takes only that term out.
    click("pull-filter-author-item-1", cx);
    assert_eq!(filter_text(&app, cx), "-label:bug");
    assert!(
        !drawn("pull-filter-author-field", cx),
        "one author: chosen, the menu closes"
    );

    // Clear empties the field.
    click("pull-filter-clear", cx);
    assert_eq!(filter_text(&app, cx), "");
    assert_eq!(numbers(&app, cx), [12, 11]);
    assert!(!drawn("pull-filter-clear", cx));

    assert_eq!(graphql_requests(&transport, "RepoFilterOptions", None), 1);
    assert_eq!(unmatched(&transport), Vec::<String>::new());
    assert_eq!(transport.unused(), Vec::<String>::new());
}

#[gpui::test]
fn the_repositorys_choices_are_asked_once_for_both_lists(cx: &mut TestAppContext) {
    let mut exchanges = first_show(two_rows(), Vec::new());
    exchanges.extend([
        filter_options(),
        issues::probe(),
        issues::open_page(
            &[
                issues::row(12, "The widget stops spinning"),
                issues::row(11, "Document the spin rate"),
            ],
            true,
        ),
    ]);
    let (_app, transport, cx) = signed_in(Some(widgets()), exchanges, cx);
    show_screen(cx);

    click("pull-filter-label", cx);
    assert_eq!(graphql_requests(&transport, "RepoFilterOptions", None), 1);
    press("escape", cx);
    // No milestone, then the repository's "0.2", which no row carries.
    click("pull-filter-milestone", cx);
    assert!(drawn("pull-filter-milestone-item-1", cx));
    press("escape", cx);

    // The issue list of the same repository: Unlabeled, bug, and "docs" from the
    // repository's labels (every issue row here is labelled `bug`).
    press("ctrl-4", cx);
    redraw(cx);
    click("issue-filter-label", cx);
    assert!(drawn("issue-filter-label-item-2", cx));
    click("issue-filter-label-item-2", cx);
    assert!(drawn("issue-filter-label-item-2-checked", cx));
    assert!(
        drawn("issue-filter-clear", cx),
        "the issue list's filter holds the label"
    );

    assert_eq!(
        graphql_requests(&transport, "RepoFilterOptions", None),
        1,
        "one request per repository, shared by both lists"
    );
    assert_eq!(unmatched(&transport), Vec::<String>::new());
}

#[gpui::test]
fn a_filter_is_saved_as_a_view_switched_to_and_removed(cx: &mut TestAppContext) {
    let (app, transport, cx) = signed_in(Some(widgets()), first_show(two_rows(), Vec::new()), cx);
    show_screen(cx);
    assert_eq!(saved_views(cx), Vec::new());

    press("/", cx);
    cx.simulate_input("label:bug");
    click("pull-filter-views", cx);
    cx.simulate_input("Bugs");
    redraw(cx);
    // The one entry: Save this filter as "Bugs".
    press("enter", cx);
    assert_eq!(
        saved_views(cx),
        [(
            "pulls".to_owned(),
            "Bugs".to_owned(),
            "label:bug".to_owned()
        )]
    );
    assert!(!drawn("pull-filter-views-field", cx));

    click("pull-filter-clear", cx);
    assert_eq!(numbers(&app, cx), [12, 11]);
    click("pull-filter-views", cx);
    click("pull-filter-views-item-0", cx);
    assert_eq!(filter_text(&app, cx), "label:bug");
    assert_eq!(numbers(&app, cx), [12]);

    click("pull-filter-views", cx);
    assert!(drawn("pull-filter-views-item-0-checked", cx));
    click("pull-filter-views-remove-0", cx);
    assert_eq!(saved_views(cx), Vec::new());
    assert_eq!(
        filter_text(&app, cx),
        "label:bug",
        "the filter itself stays"
    );
    assert_eq!(unmatched(&transport), Vec::<String>::new());
}

/// A menu's list follows the highlight from the keyboard.
#[gpui::test]
fn a_menu_scrolls_to_the_highlighted_label(cx: &mut TestAppContext) {
    let mut options: Value = serde_json::from_str(&filter_options()).unwrap();
    let labels: Vec<Value> = (1..=40)
        .map(|label| json!({ "name": format!("area-{label:02}"), "color": "0e8a16", "description": null }))
        .collect();
    options["response"]["body"]["data"]["repository"]["labels"] =
        json!({ "totalCount": 40, "nodes": labels });
    let mut exchanges = first_show(two_rows(), Vec::new());
    exchanges.push(options.to_string());
    let (_app, transport, cx) = signed_in(Some(widgets()), exchanges, cx);
    show_screen(cx);
    click("pull-filter-label", cx);
    // The entries: Unlabeled, then the labels.
    let in_view = |entry: &'static str, cx: &mut VisualTestContext| {
        redraw(cx);
        let list = cx
            .debug_bounds("filter-bar-choices")
            .expect("the list is drawn");
        let entry = cx.debug_bounds(entry).expect("the entry is laid out");
        entry.top() >= list.top() && entry.bottom() <= list.bottom()
    };
    assert!(!in_view("pull-filter-label-item-40", cx));
    assert!(cx.debug_bounds("pull-filter-label-row-1").is_some());
    let drawn = cx.debug_bounds("pull-filter-label-row-40");
    assert!(drawn.is_none(), "an entry out of view is not drawn");
    for _ in 0..40 {
        press("down", cx);
    }
    assert!(in_view("pull-filter-label-item-40", cx));
    assert!(cx.debug_bounds("pull-filter-label-row-40").is_some());
    assert_eq!(unmatched(&transport), Vec::<String>::new());
}
