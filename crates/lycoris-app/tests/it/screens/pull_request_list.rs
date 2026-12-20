//! Renders of the Pull requests screen and the dashboard: the list of a
//! repository's open pull requests in both themes (golden), and the dashboard on the user's
//! own pull requests, grouped by what blocks them.

use gpui::{App, AppContext as _, Window};
use lycoris_app::inbox::{InboxScreen, Segment};
use lycoris_app::{AppState, Screen, Shell};
use lycoris_github::{Host, Secret};
use lycoris_state::mark_pull_viewed;
use lycoris_store::ThemeSetting;
use serde_json::{Value, json};

use super::golden::{assert_golden, at_golden_now};
use super::{assert_band, assert_inked, can_render, render_app_with, save};
use crate::pull_request_list::{
    MINE, REVIEW_SEARCH, github_repo, labelled, node, open_page, probe, rollup, search, widgets,
};
use crate::pull_requests::repository;
use crate::repositories::{TOKEN, viewer};

/// A row as GitHub sends it, by `author`, updated at `updated`, without an avatar picture
/// (so the initials draw the same on every machine).
fn row(mut value: Value, author: &str, updated: &str) -> Value {
    value["author"] = json!({ "login": author, "avatarUrl": "" });
    value["updatedAt"] = json!(updated);
    value
}

fn with_checks(mut value: Value, state: Option<&str>) -> Value {
    value["commits"] = json!({
        "nodes": [{ "commit": { "statusCheckRollup": state.map(rollup) } }]
    });
    value
}

fn with_decision(mut value: Value, decision: Option<&str>) -> Value {
    value["reviewDecision"] = json!(decision);
    value
}

fn with_label(mut value: Value, name: &str, color: &str) -> Value {
    value["labels"] = json!({ "totalCount": 1, "nodes": [{ "name": name, "color": color }] });
    value
}

/// `added` and `removed` lines over `files` files, as `PullRowFields` sends them.
fn with_diff(mut value: Value, added: u64, removed: u64, files: u64) -> Value {
    value["additions"] = json!(added);
    value["deletions"] = json!(removed);
    value["changedFiles"] = json!(files);
    value
}

fn with_reviewer(mut value: Value, login: &str) -> Value {
    value["reviewRequests"] = json!({ "nodes": [{ "requestedReviewer": {
        "__typename": "User", "login": login, "avatarUrl": ""
    } }] });
    value
}

/// Six open pull requests in the states a busy repository has: failing checks with changes
/// requested (unread), approved, a draft without checks, waiting for a requested reviewer
/// with checks running, a dependency bump, and documentation.
fn list_rows() -> Vec<Value> {
    let mut drafted = node(125, "Keyboard navigation for the inbox");
    drafted["isDraft"] = json!(true);
    drafted["totalCommentsCount"] = json!(0);
    let rows = vec![
        with_decision(
            with_checks(
                row(
                    labelled(128, "Retry fetches when the remote drops the connection"),
                    "grace",
                    "2026-12-03T14:10:00Z",
                ),
                Some("FAILURE"),
            ),
            Some("CHANGES_REQUESTED"),
        ),
        with_decision(
            with_label(
                row(
                    node(127, "Draw the commit graph with fewer allocations"),
                    "alice",
                    "2026-12-03T12:55:00Z",
                ),
                "performance",
                "fbca04",
            ),
            Some("APPROVED"),
        ),
        with_decision(
            with_checks(row(drafted, "monalisa", "2026-12-02T18:00:00Z"), None),
            None,
        ),
        with_reviewer(
            with_checks(
                row(
                    node(124, "Show signed commits in the history"),
                    "octocat",
                    "2026-12-02T09:00:00Z",
                ),
                Some("PENDING"),
            ),
            "ada",
        ),
        with_label(
            row(
                node(121, "Bump `rust-toolchain` to 1.92"),
                "hubot",
                "2026-11-30T16:00:00Z",
            ),
            "dependencies",
            "0366d6",
        ),
        with_decision(
            with_label(
                row(
                    node(119, "Explain conflict markers in the merge editor"),
                    "alice",
                    "2026-11-28T11:00:00Z",
                ),
                "docs",
                "0075ca",
            ),
            Some("APPROVED"),
        ),
    ];
    // Line counts from a day in a real repository: a large fix, a tiny bump, a doc edit.
    let diffs = [
        (212, 48, 7),
        (46, 15, 2),
        (318, 0, 9),
        (64, 3, 3),
        (2, 2, 2),
        (27, 9, 1),
    ];
    rows.into_iter()
        .zip(diffs)
        .map(|(row, (added, removed, files))| with_diff(row, added, removed, files))
        .collect()
}

/// Signs in to github.com, then runs `then` in the main window.
fn sign_in_then(
    shell_cx: &mut gpui::Context<'_, Shell>,
    window: &mut Window,
    then: impl FnOnce(&mut Window, &mut App) + 'static,
) {
    let session = AppState::global(shell_cx).session.clone();
    let task = session.update(shell_cx, |session, cx| {
        session.sign_in_with_token(
            Host::new("github.com").unwrap(),
            Secret::new(TOKEN.to_owned()),
            cx,
        )
    });
    let handle = window.window_handle();
    shell_cx
        .spawn(async move |_, cx| {
            task.await.unwrap();
            cx.update_window(handle, |_, window, cx| then(window, cx))
                .unwrap();
        })
        .detach();
}

fn navigate(screen: Screen, window: &mut Window, cx: &mut App) {
    let shell = AppState::global(cx).shell().unwrap();
    shell.update(cx, |shell, cx| shell.navigate(screen, window, cx));
}

fn the_list(theme: ThemeSetting, name: &str) {
    if !can_render() {
        return;
    }
    let image = render_list(theme);
    save(name, &image);
    assert_golden(name, &image);
}

/// The Open tab of six pull requests in `theme`, #128 with its unread dot.
pub(super) fn render_list(theme: ThemeSetting) -> image::RgbaImage {
    let repo = widgets();
    let rows = list_rows();
    let exchanges = vec![
        viewer(),
        no_notifications(),
        repository(),
        probe(),
        open_page(rows.clone(), rows.len(), None, None),
        search(REVIEW_SEARCH, vec![rows[3].clone()]),
    ];
    at_golden_now(|| {
        render_app_with(theme, Some(&repo), &exchanges, |_, window, cx| {
            sign_in_then(cx, window, |window, cx| {
                // #128 was opened this morning, before its last update: its unread dot shows.
                let db = AppState::global(cx)
                    .workspace
                    .read(cx)
                    .services()
                    .db
                    .clone();
                let opened = chrono::DateTime::parse_from_rfc3339("2026-12-03T09:00:00Z")
                    .unwrap()
                    .to_utc();
                mark_pull_viewed(&db, &github_repo(), 128, opened).unwrap();
                navigate(Screen::PullRequests, window, cx);
            });
        })
        .0
    })
}

#[test]
fn the_pull_requests_screen_dark() {
    the_list(ThemeSetting::Dark, "pull-requests-dark");
}

#[test]
fn the_pull_requests_screen_light() {
    the_list(ThemeSetting::Light, "pull-requests-light");
}

/// The notifications listing, empty: the Inbox's other segment.
fn no_notifications() -> String {
    json!({
        "request": {
            "method": "GET",
            "url": "https://api.github.com/notifications?all=true&is_done=false&per_page=50"
        },
        "response": {
            "status": 200,
            "headers": { "etag": "W/\"inbox-0\"", "x-poll-interval": "60" },
            "body": []
        }
    })
    .to_string()
}

/// The dashboard's searches: a review request in another repository, five pull requests of
/// mine (one per group, two ready), nothing assigned or mentioning me.
fn dashboard_exchanges() -> Vec<String> {
    let mut runner = row(
        node(77, "Parse SGR colours in logs"),
        "hubot",
        "2026-12-03T13:00:00Z",
    );
    runner["repository"] = json!({ "name": "runner", "owner": { "login": "octo-org" } });
    let mine = vec![
        with_checks(
            row(
                node(131, "Waiting for a first review"),
                "ada",
                "2026-12-03T14:00:00Z",
            ),
            Some("PENDING"),
        ),
        with_decision(
            row(
                node(129, "Cache avatars on disk"),
                "ada",
                "2026-12-03T11:00:00Z",
            ),
            Some("APPROVED"),
        ),
        with_decision(
            row(
                node(126, "Group notifications by repository"),
                "ada",
                "2026-12-02T15:00:00Z",
            ),
            Some("CHANGES_REQUESTED"),
        ),
        with_checks(
            row(
                node(122, "Parse rename detection output"),
                "ada",
                "2026-12-01T10:00:00Z",
            ),
            Some("FAILURE"),
        ),
        with_decision(
            row(
                node(118, "Remember the sidebar width"),
                "ada",
                "2026-11-29T09:00:00Z",
            ),
            Some("APPROVED"),
        ),
    ];
    vec![
        viewer(),
        no_notifications(),
        search(
            "is:pr is:open review-requested:@me archived:false sort:updated-desc",
            vec![runner],
        ),
        search(MINE, mine),
        search(
            "is:pr is:open assignee:@me archived:false sort:updated-desc",
            Vec::new(),
        ),
        search(
            "is:pr is:open mentions:@me archived:false sort:updated-desc",
            Vec::new(),
        ),
    ]
}

#[test]
fn the_dashboard_groups_my_pull_requests() {
    the_dashboard(ThemeSetting::Dark, "pr-dashboard-dark");
}

#[test]
fn the_dashboard_groups_my_pull_requests_light() {
    the_dashboard(ThemeSetting::Light, "pr-dashboard-light");
}

/// The Pull requests dashboard on "Yours", in `theme`, saved as `name`.
fn the_dashboard(theme: ThemeSetting, name: &str) {
    if !can_render() {
        return;
    }
    let (image, colors) = at_golden_now(|| {
        render_app_with(theme, None, &dashboard_exchanges(), |_, window, cx| {
            sign_in_then(cx, window, |window, cx| {
                navigate(Screen::Inbox, window, cx);
                let screen = AppState::global(cx)
                    .shell()
                    .unwrap()
                    .read(cx)
                    .screen_view(Screen::Inbox)
                    .unwrap()
                    .downcast::<InboxScreen>()
                    .unwrap();
                screen.update(cx, |screen, cx| {
                    screen.set_segment(Segment::PullRequests, window, cx);
                    // "Yours", the user's own pull requests under their groupings.
                    if let Some(dashboard) = screen.dashboard().cloned() {
                        dashboard.update(cx, |dashboard, cx| dashboard.select_section(1, cx));
                    }
                });
            });
        })
    });
    save(name, &image);
    // In the sections column (x 233–415) "Yours", the second row, carries the selection
    // fill; between the labels and the counts, clear of text (at x 360 the light theme's
    // anti-aliased "review" matched the fill).
    let (top, _) = assert_band(
        name,
        "selected section",
        &image,
        392,
        90..215,
        colors.sel_app,
        20..=36,
    );
    assert!(
        (120..135).contains(&top),
        "{name}: the second section is selected (y {top})"
    );
    // The groups in order: two approved under "Ready to merge" (y 150–250), changes requested
    // (y 320–365), checks failing (y 430–475).
    for (what, xs, ys, color, least) in [
        ("the approval", 790..870, 174..194, colors.success, 40),
        ("changes requested", 800..930, 342..362, colors.danger, 40),
        ("the failing checks", 740..760, 454..474, colors.danger, 8),
    ] {
        assert_inked(name, what, &image, xs, ys, color, colors.bg_panel, least);
    }
}

/// The list filtered through its field and filter menus (uses this module's fixtures).
pub(super) mod filters;
