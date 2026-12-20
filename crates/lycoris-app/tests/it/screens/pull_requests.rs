//! Renders of pull requests and CI: the title-bar
//! indicator, the checks popover, the create dialog on its Write and Changes tabs, and the
//! branch switcher's Pull requests tab. The create dialog is golden in both themes; the rest
//! check the pixels of the state they show.

use gpui::{Action, App, AppContext as _, Window};
use lycoris_app::AppState;
use lycoris_app::branches::Switch;
use lycoris_app::pull_requests::{Create, Preview, ShowChecks};
use lycoris_github::{Host, Secret};
use lycoris_store::ThemeSetting;
use serde_json::json;

use super::golden::assert_golden;
use super::{assert_color, assert_inked, assert_tab_selected, can_render, render_app_with, save};
use crate::pull_requests::{
    PR_HEAD, PULLS, check_run, checks, fixture, get, graphql, no_collaborators, no_templates, pull,
    repository,
};
use crate::repositories::{TOKEN, viewer};

/// Signs in to github.com, then runs `then` in the main window (once the account exists,
/// so the pull request actions are available).
pub(super) fn sign_in_then(
    shell_cx: &mut gpui::Context<'_, lycoris_app::Shell>,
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

/// Dispatches `actions` in order.
pub(super) fn dispatch(
    actions: Vec<Box<dyn Action>>,
) -> impl FnOnce(&mut Window, &mut App) + 'static {
    move |window, cx| {
        for action in actions {
            window.dispatch_action(action, cx);
        }
    }
}

fn no_notifications() -> String {
    get(
        "https://api.github.com/notifications?all=true&is_done=false&per_page=50",
        json!([]),
    )
}

fn no_branch_rules(branch: &str) -> String {
    get(
        &format!("https://api.github.com/repos/ada/widgets/rules/branches/{branch}?per_page=100"),
        json!([]),
    )
}

/// An open pull request with a failing, a passing and a running check.
fn followed_pull_exchanges(draft: bool) -> Vec<String> {
    let mut exchanges = vec![
        viewer(),
        no_notifications(),
        no_branch_rules("feature"),
        get(PULLS, json!([pull(12, draft)])),
    ];
    let mut running = check_run("docs", "success", 43);
    running["status"] = json!("in_progress");
    running["conclusion"] = json!(null);
    running["completed_at"] = json!(null);
    // Started a few minutes before the render, so the running time reads like a real one.
    let started = chrono::Utc::now() - chrono::Duration::minutes(3);
    running["started_at"] = json!(started.to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
    exchanges.extend(checks(vec![
        check_run("build", "success", 41),
        check_run("test (ubuntu-latest)", "failure", 42),
        check_run("lint", "success", 41),
        running,
    ]));
    exchanges
}

pub(super) fn create_exchanges() -> Vec<String> {
    // The dialog's description box takes the focus, so it asks who can be mentioned.
    vec![
        viewer(),
        no_notifications(),
        repository(),
        no_templates(),
        no_collaborators(),
    ]
}

#[test]
fn the_indicator_with_a_failing_check() {
    if !can_render() {
        return;
    }
    let (repo, _bare) = fixture(true);
    let (image, colors) = render_app_with(
        ThemeSetting::Dark,
        Some(&repo),
        &followed_pull_exchanges(false),
        |_, window, cx| sign_in_then(cx, window, |_, _| {}),
    );
    let name = "pr-indicator-dark";
    save(name, &image);
    // Right of the sync button the title bar shows the open pull request, its icon and
    // number in the open state's green, then the checks' summary led by a failed icon.
    assert_inked(
        name,
        "the pull request",
        &image,
        420..475,
        8..32,
        colors.success,
        colors.bg_app,
        60,
    );
    assert_inked(
        name,
        "the failed check",
        &image,
        478..500,
        8..32,
        colors.danger,
        colors.bg_app,
        15,
    );
}

#[test]
fn the_checks_popover() {
    if !can_render() {
        return;
    }
    let (repo, _bare) = fixture(true);
    let (image, colors) = render_app_with(
        ThemeSetting::Light,
        Some(&repo),
        &followed_pull_exchanges(false),
        |_, window, cx| sign_in_then(cx, window, dispatch(vec![Box::new(ShowChecks)])),
    );
    let name = "checks-popover-light";
    save(name, &image);
    // The popover hangs under the indicator (from x 417), one row per check with its state
    // icon on the left: two passed, one failed, one running.
    let (icons, rows) = (425..455, 90..200);
    for (what, color, least) in [
        ("passed checks", colors.success, 40),
        ("the failed check", colors.danger, 15),
        ("the running check", colors.warning, 10),
    ] {
        assert_inked(
            name,
            what,
            &image,
            icons.clone(),
            rows.clone(),
            color,
            colors.bg_raised,
            least,
        );
    }
}

#[test]
fn the_create_dialog_in_both_themes() {
    if !can_render() {
        return;
    }
    let (repo, _bare) = fixture(false);
    for (theme, name) in [
        (ThemeSetting::Dark, "create-pr-dark"),
        (ThemeSetting::Light, "create-pr-light"),
    ] {
        let (image, _) =
            render_app_with(theme, Some(&repo), &create_exchanges(), |_, window, cx| {
                sign_in_then(cx, window, dispatch(vec![Box::new(Create)]));
            });
        save(name, &image);
        assert_golden(name, &image);
    }
}

#[test]
fn the_create_dialog_on_its_changes_tab() {
    if !can_render() {
        return;
    }
    let (repo, _bare) = fixture(false);
    repo.run(
        "write src/widget.rs pub struct Widget;\\npub fn spin(_: &Widget) {}
         commit Spin the widget",
    );
    let (image, colors) = render_app_with(
        ThemeSetting::Dark,
        Some(&repo),
        &create_exchanges(),
        |_, window, cx| sign_in_then(cx, window, dispatch(vec![Box::new(Preview)])),
    );
    let name = "create-pr-changes-dark";
    save(name, &image);
    // Changes is the selected tab (not Write or Preview), and its first file's diff is open
    // beside the list: an added line.
    assert_tab_selected(name, &image, 212..223, 530, &[397, 458], &colors);
    assert_color(name, "added line", &image, (900, 317), colors.diff_add_bg);
}

#[test]
fn the_switcher_on_its_pull_requests_tab() {
    if !can_render() {
        return;
    }
    let (repo, _bare) = fixture(true);
    let mut exchanges = followed_pull_exchanges(false);
    let nodes: Vec<_> = [
        (12, "Add the widget", false, "SUCCESS", "ada"),
        (
            11,
            "Back off fetches when the remote is rate limited",
            false,
            "FAILURE",
            "mkovac",
        ),
        (9, "Draft: split the diff pane", true, "PENDING", "octocat"),
    ]
    .into_iter()
    .map(|(number, title, draft, rollup, author)| {
        json!({
            "number": number, "title": title, "state": "OPEN", "isDraft": draft,
            "url": format!("https://github.com/ada/widgets/pull/{number}"),
            "updatedAt": "2026-12-03T10:00:00Z", "maintainerCanModify": true,
            "author": { "login": author }, "baseRefName": "main",
            "headRefName": format!("topic-{number}"), "headRefOid": PR_HEAD,
            "headRepository": { "name": "widgets", "owner": { "login": "ada" } },
            "reviewDecision": null,
            "commits": { "nodes": [ { "commit": { "statusCheckRollup": { "state": rollup } } } ] }
        })
    })
    .collect();
    exchanges.push(graphql(
        "OpenPulls",
        json!({ "owner": "ada", "name": "widgets" }),
        json!({ "repository": { "pullRequests": {
            "pageInfo": { "endCursor": null, "hasNextPage": false },
            "nodes": nodes
        } } }),
    ));
    let (image, colors) = render_app_with(
        ThemeSetting::Dark,
        Some(&repo),
        &exchanges,
        |_, window, cx| {
            sign_in_then(cx, window, |window, cx| {
                window.dispatch_action(Box::new(Switch), cx);
                // The popover opens once the switch action has run; the tab key goes to
                // it after.
                window
                    .spawn(cx, async move |cx| {
                        cx.update(|window, cx| {
                            if let Ok(next) = cx.build_action("branch_switcher::NextTab", None) {
                                window.dispatch_action(next, cx);
                            }
                        })
                        .ok();
                    })
                    .detach();
            });
        },
    );
    let name = "switcher-pulls-dark";
    save(name, &image);
    // The switcher is on Pull requests (between Branches and Tags), and each pull request
    // ends with its checks' state: passed, failed, pending.
    assert_tab_selected(name, &image, 76..86, 356, &[266, 433], &colors);
    for (what, color) in [
        ("passed checks", colors.success),
        ("failed checks", colors.danger),
        ("pending checks", colors.warning),
    ] {
        assert_inked(
            name,
            what,
            &image,
            600..630,
            120..200,
            color,
            colors.bg_raised,
            15,
        );
    }
}

/// Opens the branch switcher on its Pull requests tab once signed in. With `until_failed`
/// the test clock is then moved on, a second at a time, until the listing gave up: its quiet
/// retries wait 2, 8 and 30 s, and nothing else moves the clock of a render.
fn open_the_pull_requests_tab(
    until_failed: bool,
) -> impl FnOnce(&mut lycoris_app::Shell, &mut Window, &mut gpui::Context<'_, lycoris_app::Shell>) {
    move |_, window, cx| {
        sign_in_then(cx, window, move |window, cx| {
            window.dispatch_action(Box::new(Switch), cx);
            // The popover opens once the switch action has run; the tab key goes to it after.
            window
                .spawn(cx, async move |cx| {
                    cx.update(|window, cx| {
                        if let Ok(next) = cx.build_action("branch_switcher::NextTab", None) {
                            window.dispatch_action(next, cx);
                        }
                    })
                    .ok();
                    if !until_failed {
                        return;
                    }
                    for _ in 0..2_000 {
                        let failed = cx.update(|_, cx| {
                            let sync = AppState::global(cx).sync.read(cx);
                            matches!(
                                sync.open_pulls().state,
                                lycoris_state::OpenPullsState::Failed(_)
                            )
                        });
                        if !matches!(failed, Ok(false)) {
                            return;
                        }
                        cx.background_executor()
                            .advance_clock(std::time::Duration::from_secs(1));
                        cx.background_executor().simulate_random_delay().await;
                    }
                })
                .detach();
        });
    }
}

/// GitHub answered the listing with a 502 and is asked again shortly: the tab says so, and
/// shows neither an error nor a button.
#[test]
fn the_switchers_pull_requests_tab_while_github_is_asked_again() {
    if !can_render() {
        return;
    }
    // An unpublished branch: nothing but the listing is asked for.
    let (repo, _bare) = fixture(false);
    let exchanges = vec![
        viewer(),
        no_notifications(),
        crate::pull_requests::open_pulls_bad_gateway(),
    ];
    let (image, colors) = render_app_with(
        ThemeSetting::Dark,
        Some(&repo),
        &exchanges,
        open_the_pull_requests_tab(false),
    );
    let name = "switcher-pulls-retrying-dark";
    save(name, &image);
    assert_tab_selected(name, &image, 76..86, 356, &[266, 433], &colors);
    assert_golden(name, &image);
}

/// GitHub answered 502 four times: the tab says so calmly and offers "Try again" and "Open
/// on GitHub".
#[test]
fn the_switchers_pull_requests_tab_after_github_kept_failing() {
    if !can_render() {
        return;
    }
    let (repo, _bare) = fixture(false);
    let mut exchanges = vec![viewer(), no_notifications()];
    exchanges.extend(vec![crate::pull_requests::open_pulls_bad_gateway(); 4]);
    let (image, colors) = render_app_with(
        ThemeSetting::Dark,
        Some(&repo),
        &exchanges,
        open_the_pull_requests_tab(true),
    );
    let name = "switcher-pulls-failed-dark";
    save(name, &image);
    assert_tab_selected(name, &image, 76..86, 356, &[266, 433], &colors);
    assert_golden(name, &image);
}
