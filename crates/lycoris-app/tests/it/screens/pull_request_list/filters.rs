//! Renders of the pull request list's filtering: the filter field holding `label:bug`, the
//! Open and Closed tabs counting what matches, the filter bar's Label button showing the
//! label, and the Label menu open with the repository's labels and the label checked.

use lycoris_app::pull_request_list::{FilterMenu, PullRequestsScreen};

use super::*;
use crate::pull_request_list::filtered;
use crate::pull_requests::graphql;

/// The labels, milestones and people of ada/widgets, as the first filter menu reads them
/// (the shape of lycoris-github's `tests/fixtures/filter_options.json`).
fn filter_options() -> String {
    let label = |name: &str, color: &str, description: Option<&str>| json!({ "name": name, "color": color, "description": description });
    graphql(
        "RepoFilterOptions",
        json!({ "owner": "ada", "name": "widgets" }),
        json!({
            "rateLimit": { "cost": 1, "remaining": 4990, "resetAt": "2026-12-04T20:00:00Z" },
            "repository": {
                "labels": { "totalCount": 6, "nodes": [
                    label("bug", "d73a4a", Some("Something isn't working")),
                    label("dependencies", "0366d6", Some("Updates a dependency")),
                    label("documentation", "0075ca", None),
                    label("enhancement", "a2eeef", Some("New feature or request")),
                    label("good first issue", "7057ff", Some("Good for newcomers")),
                    label("performance", "fbca04", None),
                ] },
                "milestones": { "totalCount": 1, "nodes": [
                    { "number": 4, "title": "0.2", "dueOn": null, "description": null }
                ] },
                "assignableUsers": { "totalCount": 2, "nodes": [
                    { "login": "grace", "databaseId": 2, "name": "Grace Hopper", "avatarUrl": "" },
                    { "login": "linus", "databaseId": 3, "name": null, "avatarUrl": "" }
                ] }
            }
        }),
    )
}

/// The pull request list filtered by `label:bug` (two open, seven closed), its Label menu
/// open, in `theme`.
pub(in crate::screens) fn render(theme: ThemeSetting) -> image::RgbaImage {
    let repo = widgets();
    let rows = list_rows();
    let bugs = vec![rows[0].clone(), rows[3].clone()];
    let exchanges = vec![
        viewer(),
        no_notifications(),
        repository(),
        search(REVIEW_SEARCH, vec![rows[3].clone()]),
        filtered("label:bug", bugs, 2, 7),
        filter_options(),
    ];
    at_golden_now(|| {
        render_app_with(theme, Some(&repo), &exchanges, |_, window, cx| {
            sign_in_then(cx, window, |window, cx| {
                navigate(Screen::PullRequests, window, cx);
                let shell = AppState::global(cx).shell().unwrap();
                let list = shell
                    .read(cx)
                    .screen_view(Screen::PullRequests)
                    .and_then(|view| view.downcast::<PullRequestsScreen>().ok())
                    .expect("the Pull requests screen was built")
                    .read(cx)
                    .list()
                    .clone();
                list.update(cx, |list, cx| {
                    list.set_filter("label:bug", cx);
                    list.open_filter_menu(FilterMenu::Label, window, cx);
                });
            });
        })
        .0
    })
}

#[test]
fn the_filter_menus_dark() {
    if can_render() {
        save("filters-pulls-dark", &render(ThemeSetting::Dark));
    }
}

#[test]
fn the_filter_menus_light() {
    if can_render() {
        save("filters-pulls-light", &render(ThemeSetting::Light));
    }
}
