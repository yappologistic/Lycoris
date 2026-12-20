//! Renders of the issue list's filtering: the filter field holding
//! `label:bug sort:comments-desc`, the Open and Closed tabs counting what matches, the
//! filter bar's Label and Sort buttons showing their values, and the Sort menu open with
//! the order checked.

use lycoris_app::issues::IssuesScreen;
use lycoris_app::pull_request_list::FilterMenu;

use super::*;
use crate::pull_requests::graphql;

/// The filter of the scene.
const FILTER: &str = "label:bug sort:comments-desc";

/// GitHub's one answer for [`FILTER`] on the Open tab: `nodes`, with three more closed.
fn filtered(nodes: Vec<Value>) -> String {
    let query = |state: &str| format!("repo:ada/widgets is:issue is:{state} {FILTER}");
    let count = nodes.len();
    let nodes: Vec<Value> = nodes
        .into_iter()
        .map(|mut node| {
            node["__typename"] = json!("Issue");
            node
        })
        .collect();
    graphql(
        "FilteredIssues",
        json!({ "query": query("open"), "open": query("open"), "closed": query("closed") }),
        json!({
            "rateLimit": { "cost": 1, "remaining": 4990, "resetAt": "2026-12-04T20:00:00Z" },
            "search": {
                "issueCount": count,
                "pageInfo": { "endCursor": null, "hasNextPage": false },
                "nodes": nodes
            },
            "open": { "issueCount": count },
            "closed": { "issueCount": 3 }
        }),
    )
}

/// The issue list filtered by [`FILTER`], its Sort menu open, in `theme`.
pub(in crate::screens) fn render(theme: ThemeSetting) -> image::RgbaImage {
    let repo = widgets();
    let rows = list_rows();
    // The two labelled `bug`, the one with more comments first.
    let bugs = vec![rows[1].clone(), rows[0].clone()];
    let exchanges = vec![viewer(), no_notifications(), filtered(bugs)];
    at_golden_now(|| {
        render_app_with(theme, Some(&repo), &exchanges, |_, window, cx| {
            sign_in_then(cx, window, |window, cx| {
                navigate(Screen::Issues, window, cx);
                let shell = AppState::global(cx).shell().unwrap();
                let list = shell
                    .read(cx)
                    .screen_view(Screen::Issues)
                    .and_then(|view| view.downcast::<IssuesScreen>().ok())
                    .expect("the Issues screen was built")
                    .read(cx)
                    .list()
                    .expect("the list is built")
                    .clone();
                list.update(cx, |list, cx| {
                    list.set_filter(FILTER, cx);
                    list.open_filter_menu(FilterMenu::Sort, window, cx);
                });
            });
        })
        .0
    })
}

#[test]
fn the_filter_menus_dark() {
    if can_render() {
        save("filters-issues-dark", &render(ThemeSetting::Dark));
    }
}

#[test]
fn the_filter_menus_light() {
    if can_render() {
        save("filters-issues-light", &render(ThemeSetting::Light));
    }
}
