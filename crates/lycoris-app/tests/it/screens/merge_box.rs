//! Renders of the merge box and the sidebar's deployments: octocat/Hello-World
//! #1347 from lycoris-github's `merge_pull_detail.json`, opened over ada/widgets at the pinned
//! clock, the conversation scrolled to its end where the merge box sits above the composer.
//! The scenes are the box ready to merge (every method allowed, squash the viewer's last) and
//! blocked with auto-merge on (the fixture as recorded); the merge form is the app tests'. The
//! `survey_merge_box` row of `widths.rs` draws them at every survey size in both themes.

use gpui::{App, AppContext as _, Window};
use lycoris_app::conversation::Timeline;
use lycoris_app::pull_request_list::PullRequestsScreen;
use lycoris_app::pull_requests::OpenPullRequest;
use lycoris_app::{AppState, Screen, Shell};
use lycoris_git::RemoteRepo;
use lycoris_github::{Host, Secret};
use lycoris_store::ThemeSetting;
use serde_json::{Value, json};

use super::golden::at_golden_now;
use super::render_app_with;
use crate::pull_request_list::{REVIEW_SEARCH, open_page, probe, search, widgets};
use crate::pull_requests::{get, repository};
use crate::repositories::{TOKEN, viewer};

const MERGE_DETAIL: &str =
    include_str!("../../../../lycoris-github/tests/fixtures/merge_pull_detail.json");

/// The merge box's state in a scene.
#[derive(Clone, Copy, Debug)]
pub(super) enum MergeScene {
    /// Clean and approved: the method picker and the merge button.
    Ready,
    /// The fixture as recorded: a failing required check, auto-merge on.
    AutoMerge,
}

/// Everything the scene asks GitHub: the sign-in, the Inbox's first poll, the list behind the
/// detail, and the pull request with its probe.
fn exchanges(scene: MergeScene) -> Vec<String> {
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
    let scenario: Value = serde_json::from_str(MERGE_DETAIL).unwrap();
    exchanges.extend(scenario["exchanges"].as_array().unwrap().iter().map(|exchange| {
        let mut exchange = exchange.clone();
        let ready = matches!(scene, MergeScene::Ready);
        if ready && exchange["request"]["body"]["operationName"] == "PullDetail" {
            let repository = &mut exchange["response"]["body"]["data"]["repository"];
            repository["rebaseMergeAllowed"] = true.into();
            let pull = &mut repository["pullRequest"];
            pull["mergeStateStatus"] = "CLEAN".into();
            pull["reviewDecision"] = "APPROVED".into();
            pull["statusCheckRollup"]["state"] = "SUCCESS".into();
            pull["autoMergeRequest"] = Value::Null;
            pull["mergeChecks"]["contexts"]["nodes"] = json!([
                { "__typename": "CheckRun", "status": "COMPLETED", "conclusion": "SUCCESS", "isRequired": true }
            ]);
        }
        exchange.to_string()
    }));
    exchanges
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

/// Opens #1347 in `scene` and scrolls its conversation to the merge box.
pub(super) fn render(theme: ThemeSetting, scene: MergeScene) -> image::RgbaImage {
    let repo = widgets();
    let exchanges = exchanges(scene);
    at_golden_now(|| {
        render_app_with(theme, Some(&repo), &exchanges, |_, window, cx| {
            sign_in_then(cx, window, move |window, cx| {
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
                let Some(shell) = AppState::global(cx).shell() else {
                    return;
                };
                let handle = window.window_handle();
                let done = std::cell::Cell::new(false);
                cx.observe(&shell, move |shell, cx| {
                    let detail = shell
                        .read(cx)
                        .screen_view(Screen::PullRequests)
                        .and_then(|view| view.downcast::<PullRequestsScreen>().ok())
                        .and_then(|screen| screen.read(cx).detail().cloned());
                    let Some(detail) = detail.filter(|_| !done.get()) else {
                        return;
                    };
                    done.set(true);
                    handle
                        .update(cx, |_, _, cx| {
                            let timeline = detail.read(cx).timeline().clone();
                            timeline.update(cx, Timeline::scroll_to_end);
                        })
                        .ok();
                })
                .detach();
            });
        })
        .0
    })
}
