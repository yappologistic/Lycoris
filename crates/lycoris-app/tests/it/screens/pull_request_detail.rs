//! Renders of the pull request detail: octocat/Hello-World #1347 from
//! lycoris-github's `pull_conversation.json` fixture, opened over ada/widgets. The
//! conversation tab with its metadata column in both themes (golden), and the timeline
//! scrolled to its end, where the reviews, the condensed events and the composer are
//! (a plain screenshot). Seen at the pinned clock. With `hubot` a bot account (`__typename`
//! `Bot`), its name carries the "bot" chip in the reviewers and on its comment (golden).

use gpui::{App, AppContext as _, Window};
use lycoris_app::conversation::Timeline;
use lycoris_app::pull_request_list::PullRequestsScreen;
use lycoris_app::pull_requests::OpenPullRequest;
use lycoris_app::{AppState, Screen, Shell};
use lycoris_git::RemoteRepo;
use lycoris_github::{Host, Secret};
use lycoris_store::ThemeSetting;
use serde_json::{Value, json};

use super::golden::{assert_golden, at_golden_now};
use super::{
    assert_inked, assert_sheet_corners, can_render, count_matching, render_app_with, save,
};
use crate::pull_request_list::{REVIEW_SEARCH, open_page, probe, search, widgets};
use crate::pull_requests::{get, graphql, repository};
use crate::repositories::{TOKEN, viewer};

const CONVERSATION: &str =
    include_str!("../../../../lycoris-github/tests/fixtures/pull_conversation.json");
const COMMITS: &str = include_str!("../../../../lycoris-github/tests/fixtures/pull_commits.json");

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

/// Empty review-threads page so scenes without inline review threads answer the detail's
/// `ReviewThreads` query cleanly under strict replay without changing their golden layout.
pub(super) fn no_review_threads() -> String {
    graphql(
        "ReviewThreads",
        json!({ "owner": "octocat", "name": "Hello-World", "number": 1347, "after": null }),
        json!({
            "rateLimit": { "cost": 1, "remaining": 4990, "resetAt": "2026-12-05T11:00:00Z" },
            "repository": {
                "pullRequest": {
                    "reviewThreads": {
                        "totalCount": 0,
                        "pageInfo": { "hasNextPage": false, "endCursor": null },
                        "nodes": []
                    }
                }
            }
        }),
    )
}

/// Everything the scene asks GitHub except `ReviewThreads`.
fn base_exchanges() -> Vec<String> {
    let mut exchanges = vec![
        viewer(),
        get(
            "https://api.github.com/notifications?all=true&is_done=false&per_page=50",
            json!([]),
        ),
        repository(),
        probe(),
        open_page(Vec::new(), 0, None, None),
        search(REVIEW_SEARCH, Vec::new()),
        get(
            "https://api.github.com/repos/octocat/Hello-World/pulls/1347",
            json!({ "number": 1347, "state": "open" }),
        ),
    ];
    // Only conversation exchanges by default; `exchanges_with_commits()` appends `COMMITS`
    // for tests that open the Commits tab.
    let scenario: Value = serde_json::from_str(CONVERSATION).unwrap();
    exchanges.extend(
        scenario["exchanges"]
            .as_array()
            .unwrap()
            .iter()
            .map(Value::to_string),
    );
    exchanges
}

/// Everything the scene asks GitHub: the sign-in, the Inbox's first poll, the list behind
/// the detail, and the pull request with its probe and empty review threads.
pub(super) fn exchanges() -> Vec<String> {
    let mut exchanges = base_exchanges();
    exchanges.push(no_review_threads());
    exchanges
}

/// [`exchanges`] plus the `pull_commits.json` exchange for scenes that open the Commits tab.
pub(super) fn exchanges_with_commits() -> Vec<String> {
    let mut exchanges = exchanges();
    let scenario: Value = serde_json::from_str(COMMITS).unwrap();
    exchanges.extend(
        scenario["exchanges"]
            .as_array()
            .unwrap()
            .iter()
            .map(Value::to_string),
    );
    exchanges
}

/// [`exchanges`] with `hubot` a bot account wherever it appears (its review, its review
/// request, its comments), as GitHub's GraphQL marks one.
fn exchanges_with_a_bot() -> Vec<String> {
    fn mark(value: &mut Value) {
        match value {
            Value::Object(fields) => {
                if fields.get("login").and_then(Value::as_str) == Some("hubot") {
                    fields.insert("__typename".to_owned(), json!("Bot"));
                }
                fields.values_mut().for_each(mark);
            }
            Value::Array(items) => items.iter_mut().for_each(mark),
            _ => {}
        }
    }
    exchanges()
        .into_iter()
        .map(|text| {
            let mut exchange: Value = serde_json::from_str(&text).unwrap();
            mark(&mut exchange["response"]);
            exchange.to_string()
        })
        .collect()
}

/// Opens #1347 after signing in; `then` runs on the screen once the detail is open.
pub(super) fn render(
    theme: ThemeSetting,
    then: impl FnOnce(&gpui::Entity<PullRequestsScreen>, &mut Window, &mut App) + 'static,
) -> image::RgbaImage {
    render_scene(theme, &exchanges(), then)
}

/// Opens #1347 with commit exchanges available; `then` runs on the screen once the detail is open.
pub(super) fn render_commits(
    theme: ThemeSetting,
    then: impl FnOnce(&gpui::Entity<PullRequestsScreen>, &mut Window, &mut App) + 'static,
) -> image::RgbaImage {
    render_scene(theme, &exchanges_with_commits(), then)
}

/// [`render`] over `exchanges`.
pub(super) fn render_scene(
    theme: ThemeSetting,
    exchanges: &[String],
    then: impl FnOnce(&gpui::Entity<PullRequestsScreen>, &mut Window, &mut App) + 'static,
) -> image::RgbaImage {
    let repo = widgets();
    at_golden_now(|| {
        render_app_with(theme, Some(&repo), exchanges, |_, window, cx| {
            sign_in_then(cx, window, |window, cx| {
                window.dispatch_action(
                    Box::new(OpenPullRequest {
                        repo: RemoteRepo {
                            host: "github.com".to_owned(),
                            owner: "octocat".to_owned(),
                            name: "Hello-World".to_owned(),
                        },
                        number: 1347,
                    }),
                    cx,
                );
                // The dispatch and the navigation are deferred: `then` runs once the shell
                // shows the screen with the detail open.
                let Some(shell) = AppState::global(cx).shell() else {
                    return;
                };
                let handle = window.window_handle();
                let then = std::cell::RefCell::new(Some(then));
                cx.observe(&shell, move |shell, cx| {
                    let screen = shell
                        .read(cx)
                        .screen_view(Screen::PullRequests)
                        .and_then(|view| view.downcast::<PullRequestsScreen>().ok())
                        .filter(|screen| screen.read(cx).detail().is_some());
                    let (Some(screen), Some(then)) = (screen, then.borrow_mut().take()) else {
                        return;
                    };
                    handle
                        .update(cx, |_, window, cx| then(&screen, window, cx))
                        .ok();
                })
                .detach();
            });
        })
        .0
    })
}

fn the_conversation(theme: ThemeSetting, name: &str) {
    if !can_render() {
        return;
    }
    let image = render(theme, |_, _, _| {});
    save(name, &image);
    assert_golden(name, &image);
}

#[test]
fn the_conversation_dark() {
    the_conversation(ThemeSetting::Dark, "pr-detail-dark");
}

#[test]
fn the_conversation_light() {
    the_conversation(ThemeSetting::Light, "pr-detail-light");
}

/// A bot reads "bot" beside its name, in the reviewers and on its comment.
#[test]
fn a_bot_among_the_reviewers_dark() {
    if !can_render() {
        return;
    }
    let image = render_scene(ThemeSetting::Dark, &exchanges_with_a_bot(), |_, _, _| {});
    save("pr-detail-bot-dark", &image);
    assert_golden("pr-detail-bot-dark", &image);
}

#[test]
fn the_end_of_the_timeline_dark() {
    the_end_of_the_timeline(ThemeSetting::Dark, "pr-timeline-dark");
}

#[test]
fn the_end_of_the_timeline_light() {
    the_end_of_the_timeline(ThemeSetting::Light, "pr-timeline-light");
}

/// The timeline scrolled to its end (the composer), in `theme`, saved as `name`.
fn the_end_of_the_timeline(theme: ThemeSetting, name: &str) {
    if !can_render() {
        return;
    }
    let image = render(theme, |screen, _, cx| {
        let timeline = screen
            .read(cx)
            .detail()
            .map(|detail| detail.read(cx).timeline().clone());
        if let Some(timeline) = timeline {
            timeline.update(cx, Timeline::scroll_to_end);
        }
    });
    save(name, &image);
    let colors = match theme {
        ThemeSetting::Light => lycoris_theme::Colors::light(),
        ThemeSetting::Dark | ThemeSetting::System => lycoris_theme::Colors::dark(),
    };
    assert_sheet_corners(name, &image, &colors);
    assert_inked(
        name,
        "timeline tail and composer text",
        &image,
        240..940,
        120..750,
        colors.text_primary,
        colors.bg_panel,
        400,
    );
    assert_inked(
        name,
        "metadata column",
        &image,
        940..1250,
        120..750,
        colors.text_primary,
        colors.bg_panel,
        100,
    );
    // The composer's input field is scrolled into view at the bottom of the timeline.
    let composer_field = count_matching(&image, 230..960, 580..750, colors.bg_field);
    assert!(
        composer_field >= 10_000,
        "{name}: expected composer input field scrolled into view at bottom of timeline, found {composer_field} px"
    );
}

// The review threads drawn in the timeline, for `survey_review_threads`.
const THREADS: &str = include_str!("../../../../lycoris-github/tests/fixtures/review_threads.json");

/// #1347 with its review threads read and drawn in place of the review's comments: the
/// threads' REST probe and their pages from lycoris-github's `review_threads.json`.
pub(super) fn render_with_threads(theme: ThemeSetting) -> image::RgbaImage {
    let mut exchanges = base_exchanges();
    exchanges.push(
        json!({
            "request": { "method": "GET",
                "url": "https://api.github.com/repos/octocat/Hello-World/pulls/1347" },
            "response": { "status": 200, "headers": { "etag": "\"threads\"" },
                "body": { "number": 1347, "state": "open",
                    "updated_at": "2026-12-05T08:00:00Z" } }
        })
        .to_string(),
    );
    let pages: Value = serde_json::from_str(THREADS).unwrap();
    exchanges.extend(
        pages["exchanges"]
            .as_array()
            .unwrap()
            .iter()
            .map(Value::to_string),
    );
    render_scene(theme, &exchanges, |screen, window, cx| {
        let Some(detail) = screen.read(cx).detail().cloned() else {
            return;
        };
        let (repo, number, timeline) = {
            let detail = detail.read(cx);
            (
                detail.repo().clone(),
                detail.number(),
                detail.timeline().clone(),
            )
        };
        let threads =
            cx.new(|cx| lycoris_app::review::ReviewThreads::new(repo, number, window, cx));
        timeline.update(cx, |timeline, cx| {
            timeline.set_threads(Some(threads.clone()), cx);
        });
        threads.update(cx, |threads, cx| threads.set_shown(true, cx));
    })
}
