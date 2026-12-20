//! Renders of the Inbox: the notifications segment in both themes, threads from
//! three repositories grouped by date with their reasons, subject states and unread dots,
//! and the Pull requests segment hosting the cross-repository dashboard. Each checks the
//! pixels of the state it is named for, at the pinned golden clock so the date groups and
//! ages do not move.
//!
//! The listing is hand-written from docs.github.com "REST API endpoints for notifications"
//! (API version 2026-03-10, read 2026-12-04); the dashboard's search answer is the
//! `lycoris-github` fixture `search_pulls_review_requested.json`. Repositories, people and
//! titles are fictional.

use gpui::{App, AppContext as _, Window};
use lycoris_app::AppState;
use lycoris_app::inbox::{InboxScreen, Segment};
use lycoris_app::{Screen, Shell};
use lycoris_github::{Host, Secret};
use lycoris_state::InboxView;
use lycoris_store::ThemeSetting;
use serde_json::{Value, json};

use super::golden::at_golden_now;
use super::{assert_band, assert_color, assert_inked, render_app_with, save};
use crate::repositories::{TOKEN, viewer};

const LISTING: &str = "https://api.github.com/notifications?all=true&is_done=false&per_page=50";

/// One listed thread: `id`, its `repo`, subject `kind`, number (or release id), title,
/// reason, unread or not, and when it was last updated.
struct Thread {
    id: &'static str,
    repo: &'static str,
    kind: &'static str,
    number: u64,
    title: &'static str,
    reason: &'static str,
    unread: bool,
    updated_at: &'static str,
}

/// Seven threads around the golden moment (Thursday 2026-12-03 14:32 UTC): three today, two
/// yesterday, one earlier this week and one older, newest first.
const THREADS: [Thread; 7] = [
    Thread {
        id: "61",
        repo: "octo-org/runner",
        kind: "PullRequest",
        number: 418,
        title: "Retry flaky artifact uploads",
        reason: "review_requested",
        unread: true,
        updated_at: "2026-12-03T14:10:00Z",
    },
    Thread {
        id: "62",
        repo: "octo-org/scheduler",
        kind: "Issue",
        number: 77,
        title: "Cron expressions skip the last day of February",
        reason: "mention",
        unread: true,
        updated_at: "2026-12-03T13:05:00Z",
    },
    Thread {
        id: "63",
        repo: "monalisa/dotfiles",
        kind: "PullRequest",
        number: 5,
        title: "Move shell aliases into their own file",
        reason: "author",
        unread: false,
        updated_at: "2026-12-03T09:40:00Z",
    },
    Thread {
        id: "64",
        repo: "octo-org/runner",
        kind: "Issue",
        number: 301,
        title: "Logs lose colour after a reconnect",
        reason: "comment",
        unread: false,
        updated_at: "2026-12-02T17:25:00Z",
    },
    Thread {
        id: "65",
        repo: "octo-org/scheduler",
        kind: "CheckSuite",
        number: 0,
        title: "CI workflow run failed for main branch",
        reason: "ci_activity",
        unread: true,
        updated_at: "2026-12-02T11:00:00Z",
    },
    Thread {
        id: "66",
        repo: "octo-org/runner",
        kind: "Release",
        number: 9_100_234,
        title: "v2.4.0",
        reason: "subscribed",
        unread: false,
        updated_at: "2026-11-30T08:15:00Z",
    },
    Thread {
        id: "67",
        repo: "octo-org/scheduler",
        kind: "PullRequest",
        number: 402,
        title: "Drop the legacy YAML loader",
        reason: "review_requested",
        unread: false,
        updated_at: "2026-11-20T10:00:00Z",
    },
];

fn thread_json(thread: &Thread) -> Value {
    let api = format!("https://api.github.com/repos/{}", thread.repo);
    let url = match thread.kind {
        "PullRequest" => json!(format!("{api}/pulls/{}", thread.number)),
        "Issue" => json!(format!("{api}/issues/{}", thread.number)),
        "Release" => json!(format!("{api}/releases/{}", thread.number)),
        _ => Value::Null,
    };
    let name = thread
        .repo
        .split_once('/')
        .map_or(thread.repo, |(_, name)| name);
    json!({
        "id": thread.id,
        "repository": { "name": name, "full_name": thread.repo },
        "subject": {
            "title": thread.title,
            "url": url,
            "latest_comment_url": null,
            "type": thread.kind
        },
        "reason": thread.reason,
        "unread": thread.unread,
        "updated_at": thread.updated_at,
        "last_read_at": null
    })
}

fn listing() -> String {
    json!({
        "request": { "method": "GET", "url": LISTING },
        "response": {
            "status": 200,
            "headers": { "etag": "W/\"inbox-1\"", "x-poll-interval": "60" },
            "body": THREADS.iter().map(thread_json).collect::<Vec<_>>()
        }
    })
    .to_string()
}

/// The subject state each pull request and issue is drawn with.
fn state(thread: &Thread) -> Value {
    match thread.id {
        "61" => json!({
            "__typename": "PullRequest", "pullState": "OPEN", "isDraft": false,
            "reviewDecision": "REVIEW_REQUIRED"
        }),
        "62" => json!({ "__typename": "Issue", "issueState": "OPEN", "stateReason": null }),
        "63" => json!({
            "__typename": "PullRequest", "pullState": "MERGED", "isDraft": false,
            "reviewDecision": "APPROVED"
        }),
        "64" => json!({
            "__typename": "Issue", "issueState": "CLOSED", "stateReason": "COMPLETED"
        }),
        _ => json!({
            "__typename": "PullRequest", "pullState": "CLOSED", "isDraft": false,
            "reviewDecision": null
        }),
    }
}

/// The subject-state query for the pull requests and issues among `ids`, in that order.
fn subjects(ids: &[&str]) -> String {
    let mut variables = json!({});
    let mut data = json!({
        "rateLimit": { "cost": 1, "remaining": 4990, "resetAt": "2026-12-03T15:00:00Z" }
    });
    let asked = THREADS.iter().filter(|thread| ids.contains(&thread.id));
    for (index, thread) in asked.enumerate() {
        let (owner, name) = thread.repo.split_once('/').unwrap();
        variables[format!("owner{index}")] = json!(owner);
        variables[format!("name{index}")] = json!(name);
        variables[format!("number{index}")] = json!(thread.number);
        data[format!("subject{index}")] = json!({ "issueOrPullRequest": state(thread) });
    }
    json!({
        "request": {
            "method": "POST",
            "url": "https://api.github.com/graphql",
            "body": { "operationName": "NotificationSubjects", "variables": variables }
        },
        "response": { "status": 200, "body": { "data": data } }
    })
    .to_string()
}

/// Everything the notifications segment asks: the account, the listing and the subject
/// states for all five pull-request/issue rows.
pub(super) fn inbox_exchanges() -> Vec<String> {
    vec![
        viewer(),
        listing(),
        subjects(&["61", "62", "63", "64", "67"]),
    ]
}

/// The dashboard's four searches: "Needs your review" answered by the `lycoris-github`
/// fixture (two pull requests in two repositories), the other sections empty.
fn dashboard_exchanges() -> Vec<String> {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../lycoris-github/tests/fixtures/search_pulls_review_requested.json"
    );
    let fixture: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let review = fixture["exchanges"][0].clone();
    let query = review["request"]["body"]["variables"]["search"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut exchanges = vec![review.to_string()];
    for qualifier in ["author", "assignee", "mentions"] {
        let search = query.replace("review-requested", qualifier);
        assert_ne!(search, query, "the fixture searches review-requested:@me");
        exchanges.push(
            json!({
                "request": {
                    "method": "POST",
                    "url": "https://api.github.com/graphql",
                    "body": {
                        "operationName": "SearchPullRequests",
                        "variables": { "search": search, "after": null }
                    }
                },
                "response": {
                    "status": 200,
                    "body": { "data": {
                        "rateLimit": { "cost": 1, "remaining": 4990, "resetAt": "2026-12-03T15:00:00Z" },
                        "search": {
                            "issueCount": 0,
                            "pageInfo": { "endCursor": null, "hasNextPage": false },
                            "nodes": []
                        }
                    } }
                }
            })
            .to_string(),
        );
    }
    exchanges
}

/// Signs in to github.com, then opens the Inbox in the All view and runs `then` on its
/// screen.
pub(super) fn sign_in_to_inbox(
    shell_cx: &mut gpui::Context<'_, Shell>,
    window: &mut Window,
    then: impl FnOnce(&gpui::Entity<InboxScreen>, &mut Window, &mut App) + 'static,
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
            cx.update_window(handle, |_, window, cx| {
                let shell = AppState::global(cx).shell().unwrap();
                shell.update(cx, |shell, cx| shell.navigate(Screen::Inbox, window, cx));
                let screen = shell
                    .read(cx)
                    .screen_view(Screen::Inbox)
                    .unwrap()
                    .downcast::<InboxScreen>()
                    .unwrap();
                screen.update(cx, |screen, cx| screen.set_view(InboxView::All, cx));
                then(&screen, window, cx);
            })
            .unwrap();
        })
        .detach();
}

/// The rows' vertical centres, top to bottom, at 1440 × 900: three today, two yesterday,
/// one this week and one older, each 56 px under its section heading.
const ROWS: [u16; 7] = [146, 203, 260, 346, 403, 489, 575];

/// The x span of a row's unread dot and of its state icon.
const DOT_XS: std::ops::Range<u16> = 438..449;
const ICON_XS: std::ops::Range<u16> = 453..473;

/// `ys` around the centre of row `index`, `half` px either way.
fn around(index: usize, half: u16) -> std::ops::Range<u16> {
    ROWS[index] - half..ROWS[index] + half
}

fn notifications(theme: ThemeSetting, name: &str) {
    if !super::can_render() {
        return;
    }
    let (image, colors) = at_golden_now(|| {
        render_app_with(theme, None, &inbox_exchanges(), |_, window, cx| {
            sign_in_to_inbox(cx, window, |_, _, _| {});
        })
    });
    save(name, &image);

    // The Notifications segment is the selected one (a brighter fill on the track); the All view is picked in the filter
    // column.
    assert_color(
        name,
        "the Notifications segment",
        &image,
        (316, 61),
        colors.control_selected,
    );
    assert_color(
        name,
        "the Pull requests segment",
        &image,
        (460, 61),
        colors.bg_field,
    );
    assert_band(
        name,
        "picked All view",
        &image,
        350,
        95..205,
        colors.sel_panel,
        24..=30,
    );

    // The cursor starts on the newest thread: one row-high band across the list.
    assert_band(
        name,
        "cursor row",
        &image,
        900,
        90..620,
        colors.sel_panel,
        50..=58,
    );

    // Unread threads (the review request, the mention, the failed run) carry the accent
    // dot; read ones none.
    for (index, unread) in [true, true, false, false, true, false, false]
        .into_iter()
        .enumerate()
    {
        let dots = super::count_matching(&image, DOT_XS, around(index, 6), colors.accent_solid);
        if unread {
            assert!(
                dots >= 8,
                "{name}: row {index} has its unread dot ({dots} px)"
            );
        } else {
            assert_eq!(dots, 0, "{name}: row {index} is read and has no dot");
        }
    }

    // Each subject leads with its state's colour: open pull request and issue green, the
    // merged pull request and the completed issue purple, the failed run and the closed
    // pull request red.
    let row_fill = |index: usize| {
        if index == 0 {
            colors.sel_panel
        } else {
            colors.bg_panel
        }
    };
    for (index, what, color) in [
        (0, "open pull request", colors.success),
        (1, "open issue", colors.success),
        (2, "merged pull request", colors.state_merged),
        (3, "completed issue", colors.state_merged),
        (4, "failed workflow run", colors.danger),
        (6, "closed pull request", colors.danger),
    ] {
        assert_inked(
            name,
            what,
            &image,
            ICON_XS,
            around(index, 9),
            color,
            row_fill(index),
            12,
        );
    }
}

#[test]
fn the_inbox_dark() {
    notifications(ThemeSetting::Dark, "inbox-dark");
}

#[test]
fn the_inbox_light() {
    notifications(ThemeSetting::Light, "inbox-light");
}

#[test]
fn the_pull_requests_segment_dark() {
    the_pull_requests_segment(ThemeSetting::Dark, "inbox-pull-requests-dark");
}

#[test]
fn the_pull_requests_segment_light() {
    the_pull_requests_segment(ThemeSetting::Light, "inbox-pull-requests-light");
}

/// The Inbox's Pull requests segment, in `theme`, saved as `name`.
fn the_pull_requests_segment(theme: ThemeSetting, name: &str) {
    if !super::can_render() {
        return;
    }
    let mut exchanges = inbox_exchanges();
    exchanges.extend(dashboard_exchanges());
    let (image, colors) = at_golden_now(|| {
        render_app_with(theme, None, &exchanges, |_, window, cx| {
            sign_in_to_inbox(cx, window, |screen, window, cx| {
                screen.update(cx, |screen, cx| {
                    screen.set_segment(Segment::PullRequests, window, cx);
                });
            });
        })
    });
    save(name, &image);

    // The Pull requests segment is the selected one (a brighter fill on the track), showing the dashboard with its first
    // section picked and the fixture's two open pull requests, each led by the open icon.
    assert_color(
        name,
        "the Notifications segment",
        &image,
        (316, 61),
        colors.bg_field,
    );
    assert_color(
        name,
        "the Pull requests segment",
        &image,
        (460, 61),
        colors.control_selected,
    );
    assert_band(
        name,
        "picked Needs your review section",
        &image,
        392,
        90..215,
        colors.sel_app,
        24..=32,
    );
    for (what, ys) in [
        ("first pull request", 98..117),
        ("second pull request", 154..173),
    ] {
        assert_inked(
            name,
            what,
            &image,
            ICON_XS,
            ys,
            colors.success,
            colors.bg_panel,
            12,
        );
    }
    assert!(
        super::count_matching(&image, DOT_XS, 90..600, colors.accent_solid) == 0,
        "{name}: no notification rows (and their unread dots) under the dashboard"
    );
}
