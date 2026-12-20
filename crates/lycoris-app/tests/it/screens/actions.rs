//! Renders of the Actions screen: the runs list of a busy repository with the newest
//! failed run's detail (annotations, jobs, artifacts, the failed step's log) in both themes,
//! and a running run's detail (live step progress, its finished step's log, "Cancel run" and
//! "Open live log in browser"). All three are golden, seen at the pinned clock.
//!
//! Plain screenshots: the "Run workflow" form with one control of each kind, a run
//! waiting for a deployment review, a re-run run with its attempt picker and an expired
//! artifact, and a run of another repository, which names it.

use gpui::{App, AppContext as _, Window};
use lycoris_app::actions_screen::{ActionsScreen, OpenRun};
use lycoris_app::{AppState, Screen, Shell};
use lycoris_git::RemoteRepo;
use lycoris_github::{Host, Secret};
use lycoris_store::ThemeSetting;
use serde_json::{Value, json};

use super::golden::{assert_golden, at_golden_now};
use super::{
    HEIGHT, WIDTH, assert_band, assert_inked, assert_sheet_corners, can_render, count_matching,
    inked, matches, pixel, render_app_with, save,
};
use crate::actions::{
    API, failed_job_log, failed_run, repository_access, run, running_run, runs_on_main, step_log,
    workflows,
};
use crate::actions_writes::{
    SCHEDULER, deploy_yml, pending_environments, run_with_artifacts, schedulers_run, waiting_run,
    workflow_file,
};
use crate::issues::widgets;
use crate::pull_requests::get;
use crate::repositories::{TOKEN, viewer};

/// Signs in to github.com, then runs `then` in the main window.
pub(super) fn sign_in_then(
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

/// `value` as a run of workflow `name` titled `title`, triggered by `event` by `actor`.
fn shaped(mut value: Value, name: &str, event: &str, actor: &str, title: &str) -> Value {
    value["name"] = json!(name);
    value["event"] = json!(event);
    value["actor"] = json!({ "login": actor });
    value["display_title"] = json!(title);
    value
}

/// The newest run of six workflows, in the states a busy repository has.
fn busy_runs() -> Vec<Value> {
    let mut docs = shaped(
        run(28, 7, "in_progress", None),
        "Docs",
        "push",
        "grace",
        "Document the spin options",
    );
    docs["updated_at"] = json!("2026-12-03T14:30:00Z");
    let mut nightly = shaped(
        run(26, 9, "completed", Some("cancelled")),
        "Nightly",
        "schedule",
        "ada",
        "Nightly",
    );
    nightly["created_at"] = json!("2026-12-03T03:00:00Z");
    nightly["run_started_at"] = json!("2026-12-03T03:00:00Z");
    nightly["updated_at"] = json!("2026-12-03T03:41:00Z");
    vec![
        run(30, 5, "completed", Some("failure")),
        shaped(
            run(29, 6, "completed", Some("success")),
            "Lint",
            "push",
            "ada",
            "Add the widget",
        ),
        docs,
        shaped(
            run(27, 8, "queued", None),
            "Release",
            "workflow_dispatch",
            "ada",
            "Release 0.4.0",
        ),
        nightly,
        shaped(
            run(25, 10, "completed", Some("action_required")),
            "Security",
            "pull_request",
            "first-timer",
            "Fix a typo in the README",
        ),
    ]
}

fn the_list(theme: ThemeSetting, name: &str) {
    if !can_render() {
        return;
    }
    let image = render_list(theme);
    save(name, &image);
    assert_golden(name, &image);
}

fn no_notifications() -> String {
    get(
        "https://api.github.com/notifications?all=true&is_done=false&per_page=50",
        json!([]),
    )
}

/// The Actions screen with a failed run open: its header, annotations, jobs and log.
pub(super) fn render_list(theme: ThemeSetting) -> image::RgbaImage {
    let repo = widgets();
    let runs = busy_runs();
    let mut exchanges = vec![
        viewer(),
        no_notifications(),
        runs_on_main(&runs),
        workflows(),
        repository_access(true),
    ];
    exchanges.extend(failed_run());
    exchanges.extend(failed_job_log());
    at_golden_now(|| {
        render_app_with(theme, Some(&repo), &exchanges, |_, window, cx| {
            sign_in_then(cx, window, |window, cx| {
                let shell = AppState::global(cx).shell().unwrap();
                shell.update(cx, |shell, cx| shell.navigate(Screen::Actions, window, cx));
            });
        })
        .0
    })
}

#[test]
fn the_actions_screen_dark() {
    the_list(ThemeSetting::Dark, "actions-dark");
}

#[test]
fn the_actions_screen_light() {
    the_list(ThemeSetting::Light, "actions-light");
}

#[test]
fn a_running_run_dark() {
    a_running_run(ThemeSetting::Dark, "run-detail-dark");
}

#[test]
fn a_running_run_light() {
    a_running_run(ThemeSetting::Light, "run-detail-light");
}

/// A run in progress, its job's steps and the step's log, in `theme`, saved as `name`.
fn a_running_run(theme: ThemeSetting, name: &str) {
    if !can_render() {
        return;
    }
    let repo = widgets();
    let runs = vec![
        run(32, 5, "in_progress", None),
        shaped(
            run(29, 6, "completed", Some("success")),
            "Lint",
            "push",
            "ada",
            "Add the widget",
        ),
    ];
    let mut exchanges = vec![
        viewer(),
        no_notifications(),
        runs_on_main(&runs),
        workflows(),
        repository_access(true),
    ];
    exchanges.extend(running_run("in_progress", None));
    exchanges.push(step_log());
    let image = at_golden_now(|| {
        render_app_with(theme, Some(&repo), &exchanges, |_, window, cx| {
            sign_in_then(cx, window, |window, cx| {
                let repo = RemoteRepo {
                    host: "github.com".to_owned(),
                    owner: "ada".to_owned(),
                    name: "widgets".to_owned(),
                };
                window.dispatch_action(
                    Box::new(OpenRun {
                        repo,
                        run_id: 32,
                        job_id: Some(50),
                    }),
                    cx,
                );
            });
        })
        .0
    });
    save(name, &image);
    assert_golden(name, &image);
}

// ---------------------------------------------------------------------------------------
// The form, the review, attempts and a run of another repository

/// The theme colours for pixel assertions.
fn colors_for(theme: ThemeSetting) -> lycoris_theme::Colors {
    match theme {
        ThemeSetting::Light => lycoris_theme::Colors::light(),
        ThemeSetting::Dark | ThemeSetting::System => lycoris_theme::Colors::dark(),
    }
}

/// Renders `scene` in `theme`, saves it as `name`, and runs `check` on the captured pixels.
fn screenshot(
    theme: ThemeSetting,
    name: &str,
    scene: fn(ThemeSetting) -> image::RgbaImage,
    check: impl FnOnce(&str, &image::RgbaImage, &lycoris_theme::Colors),
) {
    if !can_render() {
        return;
    }
    let image = scene(theme);
    save(name, &image);
    check(name, &image, &colors_for(theme));
}

/// The "Run workflow" form over the Actions screen, on a workflow whose trigger declares a
/// choice, a boolean, a string and an environment (the `actions_dispatch` fixture's file).
pub(super) fn render_dispatch_form(theme: ThemeSetting) -> image::RgbaImage {
    let repo = widgets();
    let runs = busy_runs();
    let mut exchanges = vec![
        viewer(),
        no_notifications(),
        runs_on_main(&runs),
        workflows(),
        repository_access(true),
        workflow_file("ci.yml", &deploy_yml()),
    ];
    exchanges.extend(failed_run());
    exchanges.extend(failed_job_log());
    at_golden_now(|| {
        render_app_with(theme, Some(&repo), &exchanges, |_, window, cx| {
            sign_in_then(cx, window, |window, cx| {
                let shell = AppState::global(cx).shell().unwrap();
                shell.update(cx, |shell, cx| shell.navigate(Screen::Actions, window, cx));
                let list = shell
                    .read(cx)
                    .screen_view(Screen::Actions)
                    .and_then(|view| view.downcast::<ActionsScreen>().ok())
                    .and_then(|screen| screen.read(cx).list().cloned())
                    .expect("the runs list");
                // Asked for before the workflows arrived: the form opens when they do.
                list.update(cx, |list, cx| list.run_workflow(None, window, cx));
            });
        })
        .0
    })
}

/// Run 34 waiting for its environments' reviews: two the account may approve, one it may
/// not (the `actions_pending_deployments` fixture's environments).
pub(super) fn render_deployments(theme: ThemeSetting) -> image::RgbaImage {
    let repo = widgets();
    let runs = [run(34, 5, "waiting", None)];
    let mut exchanges = vec![
        viewer(),
        no_notifications(),
        runs_on_main(&runs),
        workflows(),
        repository_access(true),
    ];
    exchanges.extend(waiting_run("waiting"));
    exchanges.push(get(
        &format!("{API}/actions/runs/34/pending_deployments"),
        pending_environments(),
    ));
    at_golden_now(|| {
        render_app_with(theme, Some(&repo), &exchanges, |_, window, cx| {
            sign_in_then(cx, window, |window, cx| {
                let shell = AppState::global(cx).shell().unwrap();
                shell.update(cx, |shell, cx| shell.navigate(Screen::Actions, window, cx));
            });
        })
        .0
    })
}

/// The failed run 30 on its second attempt, with a downloadable and an expired artifact.
fn render_attempts(theme: ThemeSetting) -> image::RgbaImage {
    let repo = widgets();
    let mut second = run(30, 5, "completed", Some("failure"));
    second["run_attempt"] = json!(2);
    let run_url = format!("{API}/actions/runs/30");
    let runs_url = format!("{API}/actions/runs?branch=main&per_page=50&page=1");
    let mut seen_runs = false;
    let mut exchanges = vec![viewer(), no_notifications()];
    exchanges.extend(run_with_artifacts().into_iter().filter_map(|exchange| {
        let value: Value = serde_json::from_str(&exchange).unwrap();
        let url = value["request"]["url"].as_str().unwrap_or_default();
        if url.contains("/artifacts/7/zip") || url.contains("artifacts/7.zip") {
            return None;
        }
        if url == runs_url {
            if seen_runs {
                return None;
            }
            seen_runs = true;
        }
        if url == run_url {
            Some(get(&run_url, second.clone()))
        } else {
            Some(exchange)
        }
    }));
    at_golden_now(|| {
        render_app_with(theme, Some(&repo), &exchanges, |_, window, cx| {
            sign_in_then(cx, window, |window, cx| {
                let shell = AppState::global(cx).shell().unwrap();
                shell.update(cx, |shell, cx| shell.navigate(Screen::Actions, window, cx));
            });
        })
        .0
    })
}

/// Run 90 of octo-org/scheduler shown beside ada/widgets' runs: its header names it.
fn render_run_elsewhere(theme: ThemeSetting) -> image::RgbaImage {
    let repo = widgets();
    let runs = busy_runs();
    let mut exchanges = vec![
        viewer(),
        no_notifications(),
        runs_on_main(&runs),
        workflows(),
        get(
            SCHEDULER,
            json!({
                "full_name": "octo-org/scheduler",
                "default_branch": "main",
                "permissions": { "push": false, "admin": false }
            }),
        ),
    ];
    exchanges.extend(schedulers_run().into_iter().filter(|exchange| {
        let value: Value = serde_json::from_str(exchange).unwrap();
        value["request"]["url"]
            .as_str()
            .is_none_or(|url| !url.contains("/actions/runs?"))
    }));
    assert!(
        exchanges
            .iter()
            .any(|exchange| exchange.contains(SCHEDULER))
    );
    at_golden_now(|| {
        render_app_with(theme, Some(&repo), &exchanges, |_, window, cx| {
            sign_in_then(cx, window, |window, cx| {
                let repo = RemoteRepo {
                    host: "github.com".to_owned(),
                    owner: "octo-org".to_owned(),
                    name: "scheduler".to_owned(),
                };
                window.dispatch_action(
                    Box::new(OpenRun {
                        repo,
                        run_id: 90,
                        job_id: None,
                    }),
                    cx,
                );
            });
        })
        .0
    })
}

fn check_dispatch_form(name: &str, image: &image::RgbaImage, colors: &lycoris_theme::Colors) {
    // Modal scrim dims the underlying sheet while the raised dialog sits centred.
    let corner = pixel(image, WIDTH - 60, HEIGHT - 60);
    assert!(
        !matches(corner, colors.bg_panel),
        "{name}: expected modal scrim to dim sheet corner ({corner:?})"
    );
    let dialog_px = count_matching(image, 360..920, 140..660, colors.bg_raised);
    assert!(
        dialog_px >= 10_000,
        "{name}: expected raised workflow-dispatch dialog surface, found {dialog_px} px"
    );
    let primary_px = count_matching(image, 360..920, 140..680, colors.primary_bg);
    assert!(
        primary_px >= 500,
        "{name}: expected primary Run workflow button in dialog, found {primary_px} px"
    );
    assert_inked(
        name,
        "workflow dispatch form labels",
        image,
        360..920,
        140..660,
        colors.text_primary,
        colors.bg_raised,
        350,
    );
}

/// The "Waiting for review" block under the run's header, element by element where it puts
/// them, each in a colour nothing else draws there: the two environments the account may
/// approve are ticked, and the comment field and the filled Approve button share a row. The
/// "Waiting" badge and the header alone pass none of these.
fn check_deployments(name: &str, image: &image::RgbaImage, colors: &lycoris_theme::Colors) {
    /// Rows from below the run's header (which ends near y 145) to above the block's lower
    /// rule (y 327), a hairline in nearly the field's colour.
    const BLOCK: std::ops::Range<u16> = 150..322;
    assert_sheet_corners(name, image, colors);
    assert_inked(
        name,
        "deployment review detail",
        image,
        520..1240,
        60..740,
        colors.text_primary,
        colors.bg_panel,
        250,
    );
    for (environment, xs) in [("staging", 655..680), ("production", 740..765)] {
        let ticked = count_matching(image, xs, 250..285, colors.accent_solid);
        assert!(
            ticked >= 100,
            "{name}: the {environment} environment is not shown ticked ({ticked} px)"
        );
    }
    assert_band(
        name,
        "comment field",
        image,
        1000,
        BLOCK,
        colors.bg_field,
        24..=32,
    );
    assert_band(
        name,
        "Approve button",
        image,
        1294,
        BLOCK,
        colors.primary_bg,
        20..=30,
    );
}

#[test]
fn the_run_workflow_form_dark() {
    screenshot(
        ThemeSetting::Dark,
        "dispatch-form-dark",
        render_dispatch_form,
        check_dispatch_form,
    );
}

#[test]
fn the_run_workflow_form_light() {
    screenshot(
        ThemeSetting::Light,
        "dispatch-form-light",
        render_dispatch_form,
        check_dispatch_form,
    );
}

#[test]
fn a_run_waiting_for_review_dark() {
    screenshot(
        ThemeSetting::Dark,
        "run-deployments-dark",
        render_deployments,
        check_deployments,
    );
}

#[test]
fn a_run_waiting_for_review_light() {
    screenshot(
        ThemeSetting::Light,
        "run-deployments-light",
        render_deployments,
        check_deployments,
    );
}

#[test]
fn a_rerun_run_with_an_expired_artifact_dark() {
    screenshot(
        ThemeSetting::Dark,
        "run-attempts-dark",
        render_attempts,
        |name, image, colors| {
            assert_sheet_corners(name, image, colors);
            assert_inked(
                name,
                "rerun attempts and artifacts detail",
                image,
                520..1240,
                60..740,
                colors.text_primary,
                colors.bg_panel,
                250,
            );
            let danger_ink = inked(image, 520..1240, 60..740, colors.danger, colors.bg_panel);
            assert!(
                danger_ink >= 20,
                "{name}: expected failed-run danger ink in detail pane, found {danger_ink} px"
            );
        },
    );
}

#[test]
fn a_run_of_another_repository_light() {
    screenshot(
        ThemeSetting::Light,
        "run-elsewhere-light",
        render_run_elsewhere,
        |name, image, colors| {
            assert_sheet_corners(name, image, colors);
            assert_inked(
                name,
                "runs list alongside other-repo run",
                image,
                230..520,
                50..500,
                colors.text_primary,
                colors.bg_panel,
                100,
            );
            assert_inked(
                name,
                "other-repository run header and detail",
                image,
                520..1240,
                50..740,
                colors.text_primary,
                colors.bg_panel,
                200,
            );
        },
    );
}
