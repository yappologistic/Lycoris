//! The Actions screen over the full app: Ctrl+5 lists the newest run of each workflow on the
//! current branch and "Show all runs" every run; the filters ask GitHub with the documented
//! query parameters; a failed run shows its jobs, annotations, artifacts and the failed job's
//! log, fetched through GitHub's redirect without the token on the second host; "Re-run
//! failed jobs" asks about debug logging and sends one request; a running run polls every
//! 5 s until it ends, and "Cancel run" sends one request; a finished step's log is read once
//! and a running step's never; and `OpenRun` shows a run here unless nobody is signed in to
//! its host. The screen's other writes, its downloads and a run of another repository are in
//! `actions_writes.rs`.
//!
//! GitHub answers come from hand-written replay fixtures in the shapes of
//! `lycoris-github/tests/fixtures/actions_*.json` and `checks_*.json` (from
//! <https://docs.github.com/en/rest/actions/workflow-runs>,
//! <https://docs.github.com/en/rest/actions/workflow-jobs>,
//! <https://docs.github.com/en/rest/actions/artifacts>,
//! <https://docs.github.com/en/rest/actions/workflows> and
//! <https://docs.github.com/en/rest/checks/runs>). Nothing goes to the network.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext};
use lycoris_app::Screen;
use lycoris_app::actions_screen::{ActionsScreen, OpenRun, RerunDialog};
use lycoris_git::RemoteRepo;
use lycoris_github::{Host, ReplayTransport, RunFilter, RunState, Secret, StatusFilter};
use serde_json::{Value, json};

use crate::bound_account::{BOUND_TOKEN, bind_active_to_second_account, bound_viewer};
use crate::issues::widgets;
use crate::operations::dialog;
use crate::pull_requests::{exchange, get};
use crate::repositories::{open_app, sign_in, viewer};
use crate::support::TestApp;

pub(crate) const API: &str = "https://api.github.com/repos/ada/widgets";
/// The head commit every run reports (GitHub's, not the local one).
const SHA: &str = "6dcb09b5b57875f334f61aebed695e2e4193db5e";
/// Where the job log redirect points: another host, signed, valid for a minute.
const BLOB: &str = "https://results-receiver.actions.example.com/logs/40.txt?sig=c2lnbmF0dXJl";
/// How long the list waits for typing in a filter field to pause.
const TYPING_PAUSE: Duration = Duration::from_millis(400);

// ---------------------------------------------------------------------------------------
// Fixtures

/// A run of ada/widgets on `main`; `workflow` 5 is CI and 6 is Lint.
pub(crate) fn run(id: u64, workflow: u64, status: &str, conclusion: Option<&str>) -> Value {
    let name = if workflow == 5 { "CI" } else { "Lint" };
    json!({
        "id": id,
        "workflow_id": workflow,
        "name": name,
        "path": format!(".github/workflows/{}.yml", name.to_lowercase()),
        "display_title": "Add the widget",
        "run_number": id - 20,
        "run_attempt": 1,
        "event": "push",
        "status": status,
        "conclusion": conclusion,
        "head_branch": "main",
        "head_sha": SHA,
        "actor": { "login": "ada" },
        "created_at": "2026-12-03T14:20:00Z",
        "run_started_at": "2026-12-03T14:20:00Z",
        "updated_at": "2026-12-03T14:23:12Z",
        "html_url": format!("https://github.com/ada/widgets/actions/runs/{id}"),
        "pull_requests": [],
        "head_repository": { "full_name": "ada/widgets" }
    })
}

pub(crate) fn step(number: u32, name: &str, status: &str, conclusion: Option<&str>) -> Value {
    let started = format!("2026-12-03T14:20:{:02}Z", number * 10);
    let completed =
        (status == "completed").then(|| format!("2026-12-03T14:20:{:02}Z", number * 10 + 9));
    json!({
        "number": number, "name": name, "status": status, "conclusion": conclusion,
        "started_at": (status != "queued").then_some(started), "completed_at": completed
    })
}

pub(crate) fn job(
    id: u64,
    run_id: u64,
    name: &str,
    status: &str,
    conclusion: Option<&str>,
    steps: &[Value],
) -> Value {
    let done = status == "completed";
    json!({
        "id": id,
        "run_id": run_id,
        "run_attempt": 1,
        "name": name,
        "status": status,
        "conclusion": conclusion,
        "started_at": "2026-12-03T14:20:10Z",
        "completed_at": done.then_some("2026-12-03T14:21:00Z"),
        "html_url": format!("https://github.com/ada/widgets/actions/runs/{run_id}/job/{id}"),
        "runner_name": "GitHub Actions 2",
        "steps": steps
    })
}

/// The first page of runs on `main`.
pub(crate) fn runs_on_main(runs: &[Value]) -> String {
    get(
        &format!("{API}/actions/runs?branch=main&per_page=50&page=1"),
        json!({ "total_count": runs.len(), "workflow_runs": runs }),
    )
}

pub(crate) fn workflows() -> String {
    get(
        &format!("{API}/actions/workflows?per_page=100"),
        json!({ "total_count": 2, "workflows": [
            { "id": 5, "name": "CI", "path": ".github/workflows/ci.yml", "state": "active" },
            { "id": 6, "name": "Lint", "path": ".github/workflows/lint.yml", "state": "active" }
        ] }),
    )
}

/// Run 30 failed: `build` (41) passed, `test` (40) failed in "Run cargo test".
pub(crate) fn failed_run() -> Vec<String> {
    let jobs = json!({ "total_count": 2, "jobs": [
        job(41, 30, "build", "completed", Some("success"), &[
            step(1, "Set up job", "completed", Some("success")),
        ]),
        job(40, 30, "test", "completed", Some("failure"), &[
            step(1, "Set up job", "completed", Some("success")),
            step(2, "Run cargo test", "completed", Some("failure")),
        ]),
    ] });
    let check_runs = json!({ "total_count": 2, "check_runs": [
        { "id": 41, "name": "build", "status": "completed", "conclusion": "success",
          "started_at": "2026-12-03T14:20:10Z", "completed_at": "2026-12-03T14:21:00Z",
          "details_url": null, "html_url": null, "app": { "slug": "github-actions", "name": "GitHub Actions" },
          "output": { "title": null, "summary": null, "text": null, "annotations_count": 0 } },
        { "id": 40, "name": "test", "status": "completed", "conclusion": "failure",
          "started_at": "2026-12-03T14:20:10Z", "completed_at": "2026-12-03T14:21:00Z",
          "details_url": null, "html_url": null, "app": { "slug": "github-actions", "name": "GitHub Actions" },
          "output": { "title": null, "summary": null, "text": null, "annotations_count": 2 } }
    ] });
    let annotations = json!([
        { "path": "src/spin.rs", "start_line": 12, "end_line": 12, "annotation_level": "failure",
          "title": "test spins", "message": "assertion failed: spinning" },
        { "path": "src/lib.rs", "start_line": 3, "end_line": 3, "annotation_level": "warning",
          "title": null, "message": "unused variable: `x`" }
    ]);
    vec![
        get(
            &format!("{API}/actions/runs/30"),
            run(30, 5, "completed", Some("failure")),
        ),
        get(
            &format!("{API}/actions/runs/30/jobs?filter=latest&per_page=100"),
            jobs,
        ),
        get(
            &format!("{API}/actions/runs/30/artifacts?per_page=100"),
            json!({ "total_count": 1, "artifacts": [
                { "id": 7, "name": "test-report", "size_in_bytes": 556_032, "expired": false,
                  "expires_at": "2027-03-04T06:21:00Z" }
            ] }),
        ),
        get(
            &format!("{API}/commits/{SHA}/check-runs?filter=latest&per_page=100"),
            check_runs,
        ),
        get(
            &format!("{API}/check-runs/40/annotations?per_page=100"),
            annotations,
        ),
    ]
}

/// The failed job's log: the API answers with a redirect to a signed URL on another host.
pub(crate) fn failed_job_log() -> Vec<String> {
    let mut redirect: Value = serde_json::from_str(&exchange(
        json!({ "method": "GET", "url": format!("{API}/actions/jobs/40/logs") }),
        302,
        Value::Null,
    ))
    .unwrap();
    redirect["response"].as_object_mut().unwrap().remove("body");
    redirect["response"]["headers"] = json!({ "location": BLOB });
    let mut blob: Value = serde_json::from_str(&exchange(
        json!({ "method": "GET", "url": BLOB }),
        200,
        Value::Null,
    ))
    .unwrap();
    blob["response"].as_object_mut().unwrap().remove("body");
    blob["response"]["body_text"] = json!(
        "2026-12-03T14:20:10.0000000Z Current runner version: '2.330.0'\n\
         2026-12-03T14:20:20.0000000Z ##[group]Run cargo test\n\
         2026-12-03T14:20:21.0000000Z test spins ... FAILED\n\
         2026-12-03T14:20:29.0000000Z ##[error]Process completed with exit code 101.\n"
    );
    vec![redirect.to_string(), blob.to_string()]
}

/// Run 32 of CI, `state`: its run and its one job (50) with two steps.
pub(crate) fn running_run(status: &str, conclusion: Option<&str>) -> Vec<String> {
    let done = status == "completed";
    let second = if done { "completed" } else { "in_progress" };
    let jobs = json!({ "total_count": 1, "jobs": [
        job(50, 32, "test", status, conclusion, &[
            step(1, "Set up job", "completed", Some("success")),
            step(2, "Run cargo test", second, conclusion),
        ]),
    ] });
    vec![
        get(
            &format!("{API}/actions/runs/32"),
            run(32, 5, status, conclusion),
        ),
        get(
            &format!("{API}/actions/runs/32/jobs?filter=latest&per_page=100"),
            jobs,
        ),
    ]
}

/// The log of finished step 1 of running job 50, served while the job runs.
pub(crate) fn step_log() -> String {
    let mut step_log: Value = serde_json::from_str(&exchange(
        json!({ "method": "GET", "url": format!("{API}/actions/jobs/50/steps/1/logs") }),
        200,
        Value::Null,
    ))
    .unwrap();
    step_log["response"].as_object_mut().unwrap().remove("body");
    step_log["response"]["body_text"] = json!(
        "2026-12-03T14:20:10.0000000Z Current runner version: '2.330.0'\n\
         2026-12-03T14:20:10.0000000Z ##[group]Operating System\n\
         2026-12-03T14:20:10.0000000Z Ubuntu 24.04.3 LTS\n\
         2026-12-03T14:20:10.0000000Z ##[endgroup]\n\
         2026-12-03T14:20:11.0000000Z Prepare workflow directory\n\
         2026-12-03T14:20:12.0000000Z Prepare all required actions\n\
         2026-12-03T14:20:19.0000000Z Complete job name: test\n"
    );
    step_log.to_string()
}

/// What a finished run 32 asks for besides itself: no artifacts, no check runs.
pub(crate) fn finished_extras() -> Vec<String> {
    vec![
        get(
            &format!("{API}/actions/runs/32/artifacts?per_page=100"),
            json!({ "total_count": 0, "artifacts": [] }),
        ),
        get(
            &format!("{API}/commits/{SHA}/check-runs?filter=latest&per_page=100"),
            json!({ "total_count": 0, "check_runs": [] }),
        ),
    ]
}

/// Everything the detail of finished run `id` asks for when GitHub lists no jobs for it: the
/// run, its (empty) jobs, its (empty) artifacts and its commit's (empty) check runs.
pub(crate) fn finished_run_without_jobs(id: u64, workflow: u64, conclusion: &str) -> Vec<String> {
    vec![
        get(
            &format!("{API}/actions/runs/{id}"),
            run(id, workflow, "completed", Some(conclusion)),
        ),
        get(
            &format!("{API}/actions/runs/{id}/jobs?filter=latest&per_page=100"),
            json!({ "total_count": 0, "jobs": [] }),
        ),
        get(
            &format!("{API}/actions/runs/{id}/artifacts?per_page=100"),
            json!({ "total_count": 0, "artifacts": [] }),
        ),
        get(
            &format!("{API}/commits/{SHA}/check-runs?filter=latest&per_page=100"),
            json!({ "total_count": 0, "check_runs": [] }),
        ),
    ]
}

/// The whole log of job 50 once it was cancelled, served directly (read once the run ends).
pub(crate) fn cancelled_job_log() -> String {
    let mut log: Value = serde_json::from_str(&exchange(
        json!({ "method": "GET", "url": format!("{API}/actions/jobs/50/logs") }),
        200,
        Value::Null,
    ))
    .unwrap();
    log["response"].as_object_mut().unwrap().remove("body");
    log["response"]["body_text"] = json!(
        "2026-12-03T14:20:10.0000000Z Current runner version: '2.330.0'\n\
         2026-12-03T14:20:20.0000000Z ##[group]Run cargo test\n\
         2026-12-03T14:20:31.0000000Z ##[error]The operation was canceled.\n"
    );
    log.to_string()
}

/// The repository as the signed-in account reads it: with `push` access, or only `pull`.
pub(crate) fn repository_access(push: bool) -> String {
    get(
        API,
        json!({
            "id": 7, "node_id": "R_7", "name": "widgets", "owner": { "login": "ada" },
            "full_name": "ada/widgets",
            "private": false, "fork": false, "archived": false, "default_branch": "main",
            "html_url": "https://github.com/ada/widgets",
            "clone_url": "https://github.com/ada/widgets.git",
            "ssh_url": "git@github.com:ada/widgets.git", "parent": null,
            "permissions": {
                "admin": false, "maintain": false, "push": push, "triage": false, "pull": true
            }
        }),
    )
}

pub(crate) fn posted(path: &str, status: u16) -> String {
    exchange(
        json!({ "method": "POST", "url": format!("{API}/{path}") }),
        status,
        json!({}),
    )
}

// ---------------------------------------------------------------------------------------
// Helpers

/// The app over ada/widgets on `main`, signed in, serving `exchanges` after the sign-in.
pub(crate) fn signed_in(
    exchanges: Vec<String>,
    cx: &mut TestAppContext,
) -> (TestApp, Arc<ReplayTransport>, &mut VisualTestContext) {
    let mut all = vec![viewer()];
    all.extend(exchanges);
    let (app, transport, cx) = open_app(Some(widgets()), &all, None, cx);
    sign_in(cx);
    cx.run_until_parked();
    (app, transport, cx)
}

pub(crate) fn redraw(cx: &mut VisualTestContext) {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

pub(crate) fn drawn(selector: &'static str, cx: &mut VisualTestContext) -> bool {
    redraw(cx);
    cx.debug_bounds(selector).is_some()
}

pub(crate) fn click(selector: &'static str, cx: &mut VisualTestContext) {
    redraw(cx);
    let bounds = cx.debug_bounds(selector);
    assert!(bounds.is_some(), "`{selector}` is drawn");
    if let Some(bounds) = bounds {
        cx.simulate_click(bounds.center(), Modifiers::none());
        cx.run_until_parked();
    }
}

pub(crate) fn press(keys: &str, cx: &mut VisualTestContext) {
    cx.simulate_keystrokes(keys);
    redraw(cx);
}

pub(crate) fn wait(duration: Duration, cx: &mut VisualTestContext) {
    cx.executor().advance_clock(duration);
    cx.run_until_parked();
}

pub(crate) fn screen(app: &TestApp, cx: &mut VisualTestContext) -> Entity<ActionsScreen> {
    app.shell.read_with(cx, |shell, _| {
        shell
            .screen_view(Screen::Actions)
            .and_then(|view| view.downcast::<ActionsScreen>().ok())
            .expect("the Actions screen was built")
    })
}

/// The ids of the list's rows, in order.
pub(crate) fn rows(app: &TestApp, cx: &mut VisualTestContext) -> Vec<u64> {
    let screen = screen(app, cx);
    screen.read_with(cx, |screen, cx| {
        screen.list().map_or_else(Vec::new, |list| {
            list.read(cx).visible(cx).iter().map(|run| run.id).collect()
        })
    })
}

/// The shown run's id and state, once loaded.
pub(crate) fn shown_run(
    app: &TestApp,
    cx: &mut VisualTestContext,
) -> Option<(u64, Option<RunState>)> {
    let screen = screen(app, cx);
    screen.read_with(cx, |screen, cx| {
        screen.detail().map(|detail| {
            let detail = detail.read(cx);
            (
                detail.run_id(),
                detail.detail(cx).map(|detail| detail.run.state),
            )
        })
    })
}

fn path_of(url: &str) -> String {
    url.split('?').next().unwrap_or(url).to_owned()
}

/// The query parameters of every `GET` to `path` (no query), in order.
fn queries(transport: &ReplayTransport, path: &str) -> Vec<BTreeMap<String, String>> {
    transport
        .requests()
        .iter()
        .filter(|request| request.method().as_str() == "GET")
        .filter(|request| path_of(request.url().as_str()) == path)
        .map(|request| request.url().query_pairs().into_owned().collect())
        .collect()
}

pub(crate) fn count(transport: &ReplayTransport, method: &str, url: &str) -> usize {
    transport
        .requests()
        .iter()
        .filter(|request| request.method().as_str() == method && request.url().as_str() == url)
        .count()
}

fn params(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect()
}

// ---------------------------------------------------------------------------------------
// Tests

#[gpui::test]
fn ctrl_5_lists_the_newest_run_of_each_workflow_and_enter_opens_one(cx: &mut TestAppContext) {
    // CI's newest run (31) failed, its older one (30) passed; Lint (29) passed. The list
    // and the sidebar count read the same page.
    let runs = [
        run(31, 5, "completed", Some("failure")),
        run(30, 5, "completed", Some("success")),
        run(29, 6, "completed", Some("success")),
    ];
    // The detail shows run 31, then 29 once opened; GitHub lists no jobs for either.
    let mut exchanges = vec![runs_on_main(&runs), workflows(), repository_access(true)];
    exchanges.extend(finished_run_without_jobs(31, 5, "failure"));
    exchanges.extend(finished_run_without_jobs(29, 6, "success"));
    let (app, transport, cx) = signed_in(exchanges, cx);
    press("ctrl-5", cx);
    assert_eq!(
        app.shell.read_with(cx, |shell, _| shell.screen()),
        Screen::Actions
    );
    assert_eq!(rows(&app, cx), [31, 29]);
    assert_eq!(
        queries(&transport, &format!("{API}/actions/runs"))[0],
        params(&[("branch", "main"), ("per_page", "50"), ("page", "1")])
    );
    // The detail shows the first row until another is opened.
    assert_eq!(shown_run(&app, cx).map(|(id, _)| id), Some(31));
    let badge = cx.update(|_, cx| Screen::Actions.sidebar_badge(cx));
    assert_eq!(
        badge.map(|badge| (badge.count, badge.alert)),
        Some((1, true))
    );

    // ↓ then Enter opens the next run.
    press("down enter", cx);
    assert_eq!(shown_run(&app, cx).map(|(id, _)| id), Some(29));

    // "Show all runs" lists every run.
    click("actions-show-all", cx);
    assert_eq!(rows(&app, cx), [31, 30, 29]);
}

#[gpui::test]
fn the_filters_ask_github_with_the_documented_parameters(cx: &mut TestAppContext) {
    let empty = json!({ "total_count": 0, "workflow_runs": [] });
    let (app, transport, cx) = signed_in(
        vec![
            runs_on_main(&[]),
            workflows(),
            repository_access(true),
            get(
                &format!("{API}/actions/runs?branch=feature&per_page=50&page=1"),
                empty.clone(),
            ),
            get(
                &format!(
                    "{API}/actions/runs?branch=feature&status=failure&event=pull_request\
                     &actor=grace&per_page=50&page=1"
                ),
                empty.clone(),
            ),
            get(
                &format!("{API}/actions/workflows/6/runs?per_page=50&page=1"),
                empty,
            ),
        ],
        cx,
    );
    press("ctrl-5", cx);
    assert!(drawn("actions-empty", cx), "the empty state shows");

    // `/` goes to the Branch field; typing asks once the typing pauses.
    press("/", cx);
    cx.simulate_input("feature");
    wait(TYPING_PAUSE, cx);
    let runs = format!("{API}/actions/runs");
    assert_eq!(
        queries(&transport, &runs).last(),
        Some(&params(&[
            ("branch", "feature"),
            ("per_page", "50"),
            ("page", "1")
        ]))
    );

    // The selects (covered by their own tests) set the other parameters.
    let list = screen(&app, cx)
        .read_with(cx, |screen, _| screen.list().cloned())
        .unwrap();
    list.update(cx, |list, cx| {
        list.set_filter(
            RunFilter {
                branch: Some("feature".to_owned()),
                status: Some(StatusFilter::Failure),
                event: Some("pull_request".to_owned()),
                actor: Some("grace".to_owned()),
                ..RunFilter::default()
            },
            cx,
        );
    });
    cx.run_until_parked();
    assert_eq!(
        queries(&transport, &runs).last(),
        Some(&params(&[
            ("branch", "feature"),
            ("status", "failure"),
            ("event", "pull_request"),
            ("actor", "grace"),
            ("per_page", "50"),
            ("page", "1"),
        ]))
    );

    // A workflow lists that workflow's runs.
    list.update(cx, |list, cx| {
        list.set_filter(
            RunFilter {
                workflow: Some(6),
                ..RunFilter::default()
            },
            cx,
        );
    });
    cx.run_until_parked();
    assert_eq!(
        queries(&transport, &format!("{API}/actions/workflows/6/runs")).last(),
        Some(&params(&[("per_page", "50"), ("page", "1")]))
    );
}

#[gpui::test]
fn a_failed_run_shows_its_jobs_annotations_artifacts_and_log(cx: &mut TestAppContext) {
    let runs = [run(30, 5, "completed", Some("failure"))];
    let mut exchanges = vec![runs_on_main(&runs), workflows(), repository_access(true)];
    exchanges.extend(failed_run());
    exchanges.extend(failed_job_log());
    let (app, transport, cx) = signed_in(exchanges, cx);
    press("ctrl-5", cx);

    assert_eq!(shown_run(&app, cx), Some((30, Some(RunState::Failure))));
    let detail = screen(&app, cx)
        .read_with(cx, |screen, _| screen.detail().cloned())
        .unwrap();
    let (job, annotations, artifacts) = detail.read_with(cx, |detail, cx| {
        let loaded = detail.detail(cx).unwrap();
        (
            detail.job(cx).map(|job| job.id),
            loaded.annotations.len(),
            loaded.artifacts.len(),
        )
    });
    // The failed job is shown; its annotations and the run's artifact are listed.
    assert_eq!(job, Some(40));
    assert_eq!((annotations, artifacts), (2, 1));
    assert!(drawn("actions-annotations", cx));
    assert!(
        drawn("actions-rerun-failed", cx),
        "something failed: offer to re-run it"
    );
    assert!(
        !drawn("actions-cancel", cx),
        "a finished run cannot be cancelled"
    );

    // The log came through the redirect: the token went to the API, not to the blob host.
    let log = detail.read_with(cx, |detail, _| detail.log().clone());
    assert_eq!(log.read_with(cx, |log, _| log.document().len()), 4);
    assert_eq!(log.read_with(cx, |log, _| log.errors().to_vec()), [3]);
    let requests = transport.requests();
    let authorized = |url: &str| {
        requests
            .iter()
            .find(|request| request.url().as_str() == url)
            .map(|request| request.headers().contains_key("authorization"))
    };
    assert_eq!(
        authorized(&format!("{API}/actions/jobs/40/logs")),
        Some(true)
    );
    assert_eq!(authorized(BLOB), Some(false));
    assert_eq!(count(&transport, "GET", BLOB), 1, "the log is read once");
}

/// A finished job's whole log copies as text and saves, byte for byte, where the save
/// dialog says; dismissing the dialog saves nothing and says nothing.
#[gpui::test]
fn a_finished_jobs_whole_log_copies_and_saves(cx: &mut TestAppContext) {
    let runs = [run(30, 5, "completed", Some("failure"))];
    let mut exchanges = vec![runs_on_main(&runs), workflows(), repository_access(true)];
    exchanges.extend(failed_run());
    exchanges.extend(failed_job_log());
    let (app, transport, cx) = signed_in(exchanges, cx);
    press("ctrl-5", cx);
    let detail = screen(&app, cx)
        .read_with(cx, |screen, _| screen.detail().cloned())
        .unwrap();
    assert!(
        detail.read_with(cx, |detail, cx| detail.job(cx).is_some()),
        "the failed job is shown"
    );
    let served = "2026-12-03T14:20:10.0000000Z Current runner version: '2.330.0'\n\
         2026-12-03T14:20:20.0000000Z ##[group]Run cargo test\n\
         2026-12-03T14:20:21.0000000Z test spins ... FAILED\n\
         2026-12-03T14:20:29.0000000Z ##[error]Process completed with exit code 101.\n";

    click("actions-copy-log", cx);
    assert_eq!(
        cx.read_from_clipboard()
            .and_then(|item| item.text())
            .as_deref(),
        Some(served)
    );

    click("actions-save-log", cx);
    assert!(cx.did_prompt_for_new_path());
    cx.simulate_new_path_selection(|_| None);
    cx.run_until_parked();
    assert!(
        crate::operations::last_toast(cx).is_none(),
        "dismissed: nothing said"
    );
    let folder = tempfile::tempdir().unwrap();

    click("actions-save-log", cx);
    let target = folder.path().join("test.log");
    let chosen = target.clone();
    let mut suggested = None;
    cx.simulate_new_path_selection(|folder| {
        suggested = Some(folder.to_path_buf());
        Some(chosen)
    });
    cx.run_until_parked();
    assert!(
        suggested.is_some_and(|folder| folder.ends_with("Downloads")),
        "the dialog starts in the Downloads folder"
    );
    assert_eq!(std::fs::read(&target).unwrap(), served.as_bytes());
    assert_eq!(
        crate::operations::last_toast(cx).map(|toast| toast.title.to_string()),
        Some("Saved test.log".to_owned())
    );
    assert_eq!(count(&transport, "GET", BLOB), 1, "the log is read once");
    assert_eq!(transport.unmatched(), Vec::<String>::new());

    // A finished run's menu has nothing to cancel.
    press("shift-f10", cx);
    let menu = screen(&app, cx)
        .read_with(cx, |screen, cx| {
            screen
                .list()
                .and_then(|list| list.read(cx).row_menu().cloned())
        })
        .expect("the run's menu is open");
    let entries = menu.read_with(cx, |menu, _| format!("{menu:?}"));
    assert!(entries.contains("\"Copy link\""), "{entries}");
    assert!(!entries.contains("\"Cancel run\""), "{entries}");
}

#[gpui::test]
fn a_runs_link_copies_from_its_header_and_the_palette(cx: &mut TestAppContext) {
    let page = "https://github.com/ada/widgets/actions/runs/30";
    let runs = [run(30, 5, "completed", Some("failure"))];
    let mut exchanges = vec![runs_on_main(&runs), workflows(), repository_access(true)];
    exchanges.extend(failed_run());
    exchanges.extend(failed_job_log());
    let (_app, transport, cx) = signed_in(exchanges, cx);
    press("ctrl-5", cx);

    click("actions-copy-link", cx);
    assert_eq!(
        cx.read_from_clipboard()
            .and_then(|item| item.text())
            .as_deref(),
        Some(page)
    );

    cx.write_to_clipboard(gpui::ClipboardItem::new_string(String::new()));
    press("ctrl-k", cx);
    cx.simulate_input("copy run link");
    press("enter", cx);
    assert_eq!(
        cx.read_from_clipboard()
            .and_then(|item| item.text())
            .as_deref(),
        Some(page)
    );
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

/// Runs the entry `label` of the selected run's menu, opened from the keyboard.
fn choose_in_run_menu(app: &TestApp, label: &str, cx: &mut VisualTestContext) {
    press("shift-f10", cx);
    let highlighted = |cx: &mut VisualTestContext| {
        screen(app, cx).read_with(cx, |screen, cx| {
            screen
                .list()
                .and_then(|list| list.read(cx).row_menu().cloned())
                .and_then(|menu| menu.read(cx).highlighted_label())
        })
    };
    let mut seen = Vec::new();
    while let Some(now) = highlighted(cx) {
        if now == label {
            press("enter", cx);
            return;
        }
        assert!(
            !seen.contains(&now),
            "no `{label}` in the run's menu: {seen:?}"
        );
        seen.push(now);
        press("down", cx);
    }
    panic!("the run's menu is not open");
}

/// A running run's menu cancels it (one request, as the detail's button sends), and every
/// run's menu copies its link.
#[gpui::test]
fn a_runs_menu_cancels_a_running_run_and_copies_its_link(cx: &mut TestAppContext) {
    let runs = [run(32, 5, "in_progress", None)];
    let mut exchanges = vec![runs_on_main(&runs), runs_on_main(&runs), workflows()];
    exchanges.extend(running_run("in_progress", None));
    exchanges.push(step_log());
    exchanges.push(posted("actions/runs/32/cancel", 202));
    exchanges.extend(running_run("completed", Some("cancelled")));
    exchanges.extend(finished_extras());
    exchanges.push(repository_access(true));
    let (app, transport, cx) = signed_in(exchanges, cx);
    transport.allow_unmatched("the cancelled job's whole log is read once the run ends");
    press("ctrl-5", cx);
    assert_eq!(shown_run(&app, cx), Some((32, Some(RunState::InProgress))));
    let cancel = format!("{API}/actions/runs/32/cancel");

    choose_in_run_menu(&app, "Cancel run", cx);
    assert_eq!(count(&transport, "POST", &cancel), 1);
    assert_eq!(shown_run(&app, cx), Some((32, Some(RunState::Cancelled))));

    choose_in_run_menu(&app, "Copy link", cx);
    assert_eq!(
        cx.read_from_clipboard()
            .and_then(|item| item.text())
            .as_deref(),
        Some("https://github.com/ada/widgets/actions/runs/32")
    );
    assert_eq!(count(&transport, "POST", &cancel), 1);
    let unmatched = transport.unmatched();
    assert!(
        unmatched.iter().all(|request| request.starts_with("GET ")),
        "only reads went unanswered: {unmatched:?}"
    );
}

#[gpui::test]
fn rerun_failed_asks_about_debug_logging_and_sends_one_request(cx: &mut TestAppContext) {
    let runs = [run(30, 5, "completed", Some("failure"))];
    // The second page is the list's refresh once GitHub confirmed the re-run.
    let mut exchanges = vec![
        runs_on_main(&runs),
        runs_on_main(&runs),
        workflows(),
        repository_access(true),
    ];
    exchanges.extend(failed_run());
    exchanges.extend(failed_job_log());
    exchanges.push(exchange(
        json!({
            "method": "POST",
            "url": format!("{API}/actions/runs/30/rerun-failed-jobs"),
            "body": { "enable_debug_logging": true }
        }),
        201,
        json!({}),
    ));
    // The confirmed re-run refreshes the run: queued again, the failed job waiting for a runner.
    exchanges.push(get(
        &format!("{API}/actions/runs/30"),
        run(30, 5, "queued", None),
    ));
    exchanges.push(get(
        &format!("{API}/actions/runs/30/jobs?filter=latest&per_page=100"),
        json!({ "total_count": 2, "jobs": [
            job(41, 30, "build", "completed", Some("success"), &[
                step(1, "Set up job", "completed", Some("success")),
            ]),
            job(40, 30, "test", "queued", None, &[]),
        ] }),
    ));
    let (app, transport, cx) = signed_in(exchanges, cx);
    press("ctrl-5", cx);
    let run_url = format!("{API}/actions/runs/30");
    let fetched = count(&transport, "GET", &run_url);

    click("actions-rerun-failed", cx);
    let asked = dialog::<RerunDialog>(&app, cx).expect("the re-run dialog is open");
    click("actions-rerun-debug", cx);
    assert!(asked.read_with(cx, |dialog, _| dialog.debug_logging()));
    click("actions-rerun-confirm", cx);
    assert!(
        dialog::<RerunDialog>(&app, cx).is_none(),
        "the dialog closed"
    );

    let rerun = format!("{API}/actions/runs/30/rerun-failed-jobs");
    assert_eq!(count(&transport, "POST", &rerun), 1);
    // The run shows queued at once, and is asked for again once GitHub confirmed.
    assert!(
        count(&transport, "GET", &run_url) > fetched,
        "the run refreshed"
    );
}

#[gpui::test]
fn a_running_run_polls_until_it_ends_and_cancel_sends_one_request(cx: &mut TestAppContext) {
    let runs = [run(32, 5, "in_progress", None)];
    // The list polls every 30 s while run 32 is in progress: the first read, the refresh once
    // the cancel is confirmed and the poll 30 s later.
    let mut exchanges = vec![
        runs_on_main(&runs),
        runs_on_main(&runs),
        runs_on_main(&runs),
        workflows(),
        repository_access(true),
    ];
    exchanges.extend(running_run("in_progress", None));
    exchanges.push(step_log());
    exchanges.extend(running_run("in_progress", None));
    exchanges.push(posted("actions/runs/32/cancel", 202));
    exchanges.extend(running_run("completed", Some("cancelled")));
    exchanges.extend(finished_extras());
    exchanges.push(cancelled_job_log());
    let (app, transport, cx) = signed_in(exchanges, cx);
    press("ctrl-5", cx);
    let run_url = format!("{API}/actions/runs/32");
    assert_eq!(shown_run(&app, cx), Some((32, Some(RunState::InProgress))));
    assert!(
        drawn("actions-live-log", cx),
        "a running job offers its live log"
    );
    assert!(
        !drawn("actions-rerun-all", cx),
        "a running run cannot be re-run"
    );
    // The finished step's log is in while the job runs, read once.
    let detail = screen(&app, cx)
        .read_with(cx, |screen, _| screen.detail().cloned())
        .unwrap();
    let log = detail.read_with(cx, |detail, _| detail.log().clone());
    assert_eq!(log.read_with(cx, |log, _| log.document().len()), 7);
    let step_url = format!("{API}/actions/jobs/50/steps/1/logs");
    assert_eq!(count(&transport, "GET", &step_url), 1);

    // Every 5 s while it runs.
    assert_eq!(count(&transport, "GET", &run_url), 1);
    wait(Duration::from_secs(5), cx);
    assert_eq!(count(&transport, "GET", &run_url), 2);
    assert_eq!(
        count(&transport, "GET", &step_url),
        1,
        "a step's log is read once"
    );
    // GitHub has no log for a step that still runs: it is never asked for.
    let running_step = format!("{API}/actions/jobs/50/steps/2/logs");
    assert_eq!(count(&transport, "GET", &running_step), 0);

    click("actions-cancel", cx);
    assert_eq!(count(&transport, "POST", &format!("{run_url}/cancel")), 1);
    // The confirmed write refreshes the run, which has ended: polling stops.
    assert_eq!(shown_run(&app, cx), Some((32, Some(RunState::Cancelled))));
    let after = count(&transport, "GET", &run_url);
    wait(Duration::from_secs(30), cx);
    assert_eq!(
        count(&transport, "GET", &run_url),
        after,
        "no polling after the run ended"
    );
    assert!(!drawn("actions-cancel", cx));
}

#[gpui::test]
fn open_run_shows_a_run_here_unless_nobody_is_signed_in_to_its_host(cx: &mut TestAppContext) {
    let runs = [run(30, 5, "completed", Some("failure"))];
    let mut exchanges = vec![runs_on_main(&runs), workflows(), repository_access(true)];
    exchanges.extend(failed_run());
    // `OpenRun` names job 41 (build), so its log is the one read, not the failed job's.
    exchanges.push(build_job_log());
    let (app, _transport, cx) = signed_in(exchanges, cx);

    // No account on this host: nothing here could read the run, so GitHub shows it.
    let other = RemoteRepo {
        host: "github.example.com".to_owned(),
        owner: "grace".to_owned(),
        name: "gadgets".to_owned(),
    };
    cx.update(|window, cx| {
        window.dispatch_action(
            Box::new(OpenRun {
                repo: other,
                run_id: 9,
                job_id: Some(8),
            }),
            cx,
        );
    });
    cx.run_until_parked();
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://github.example.com/grace/gadgets/actions/runs/9/job/8")
    );

    let widgets = RemoteRepo {
        host: "github.com".to_owned(),
        owner: "ada".to_owned(),
        name: "widgets".to_owned(),
    };
    cx.update(|window, cx| {
        window.dispatch_action(
            Box::new(OpenRun {
                repo: widgets,
                run_id: 30,
                job_id: Some(41),
            }),
            cx,
        );
    });
    redraw(cx);
    assert_eq!(
        app.shell.read_with(cx, |shell, _| shell.screen()),
        Screen::Actions
    );
    assert_eq!(shown_run(&app, cx).map(|(id, _)| id), Some(30));
    let detail = screen(&app, cx)
        .read_with(cx, |screen, _| screen.detail().cloned())
        .unwrap();
    assert_eq!(
        detail.read_with(cx, |detail, cx| detail.job(cx).map(|job| job.id)),
        Some(41)
    );
}

// ---------------------------------------------------------------------------------------
// Recorded logs

/// The recorded T3 Code run 47460762792, job "Build and Typecheck": the failed "Typecheck"
/// step and the six steps after it all start and finish in the same second (01:23:06). Each
/// step gets its own lines: the type errors and the exit code stay under "Typecheck", the post
/// steps get their "Post job cleanup." and "Complete job" its orphan clean-up, as on GitHub.
#[test]
fn a_recorded_failed_step_keeps_its_own_log() {
    use lycoris_ui::log_view::{LogDocument, SectionClock, split_by_clock};

    let text = crate::bench_t3code_github::fixture_text("actions").unwrap();
    let fixture: Value = serde_json::from_str(&text).unwrap();
    let exchanges = fixture["exchanges"].as_array().unwrap();
    let url_of = |exchange: &Value| {
        exchange["request"]["url"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    };
    let jobs = exchanges
        .iter()
        .find(|exchange| url_of(exchange).contains("/runs/47460762792/jobs"))
        .unwrap();
    let log = exchanges
        .iter()
        .find(|exchange| url_of(exchange).ends_with("/jobs/145485508024/logs"))
        .unwrap();
    let job = jobs["response"]["body"]["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|job| job["id"] == 145_485_508_024_u64)
        .unwrap();
    let seconds = |value: &Value| {
        value.as_str().map(|text| {
            chrono::DateTime::parse_from_rfc3339(text)
                .unwrap()
                .timestamp()
        })
    };
    let steps = job["steps"].as_array().unwrap();
    let clocks: Vec<SectionClock> = steps
        .iter()
        .map(|step| SectionClock {
            started: seconds(&step["started_at"]),
            completed: seconds(&step["completed_at"]),
            skipped: step["conclusion"] == "skipped",
        })
        .collect();
    let document = LogDocument::parse(log["response"]["body_text"].as_str().unwrap().as_bytes());
    let ranges = split_by_clock(&document, &clocks);
    let section = |name: &str| {
        let index = steps.iter().position(|step| step["name"] == name).unwrap();
        ranges[index]
            .clone()
            .map(|line| document.text(line).to_owned())
            .collect::<Vec<_>>()
    };

    let typecheck = section("Typecheck");
    assert!(typecheck.len() > 5_000, "{} lines", typecheck.len());
    assert!(
        typecheck[0].starts_with("Run until test -s"),
        "{:?}",
        typecheck[0]
    );
    assert!(typecheck.iter().any(|line| line.contains("error TS")));
    assert_eq!(
        typecheck.last().map(String::as_str),
        Some("Process completed with exit code 2.")
    );
    assert_eq!(section("Post Setup Vite+"), ["Post job cleanup."]);
    assert_eq!(section("Post Checkout")[0], "Post job cleanup.");
    assert!(section("Complete runner")[0].starts_with("Run '/job_completed.sh'"));
    assert_eq!(section("Complete job")[0], "Cleaning up orphan processes");
    // Step 19 started in the second step 17 finished, and keeps its own group.
    let chromium_deps = section("Install missing Chromium system dependencies");
    assert!(
        chromium_deps[0].starts_with("Run browser="),
        "{chromium_deps:?}"
    );
}

// ---------------------------------------------------------------------------------------
// Log memory

/// The passing job's (41) log, served directly.
const BUILD_LOG: &str = "2026-12-03T14:20:10.0000000Z Current runner version: '2.330.0'\n\
                         2026-12-03T14:20:11.0000000Z Compiling widgets v0.1.0\n";

fn build_job_log() -> String {
    let mut log: Value = serde_json::from_str(&exchange(
        json!({ "method": "GET", "url": format!("{API}/actions/jobs/41/logs") }),
        200,
        Value::Null,
    ))
    .unwrap();
    log["response"].as_object_mut().unwrap().remove("body");
    log["response"]["body_text"] = json!(BUILD_LOG);
    log.to_string()
}

/// The run detail holds only the shown job's log: choosing another job drops the first one's
/// bytes from the view (the engine's bounded memory keeps them), and choosing it again shows
/// it at once, from that memory, without reading it again.
#[gpui::test]
fn the_run_holds_only_the_shown_jobs_log(cx: &mut TestAppContext) {
    let runs = [run(30, 5, "completed", Some("failure"))];
    let mut exchanges = vec![runs_on_main(&runs), workflows(), repository_access(true)];
    exchanges.extend(failed_run());
    exchanges.extend(failed_job_log());
    exchanges.push(build_job_log());
    let (app, transport, cx) = signed_in(exchanges, cx);
    press("ctrl-5", cx);
    let detail = screen(&app, cx)
        .read_with(cx, |screen, _| screen.detail().cloned())
        .unwrap();
    let held = |cx: &mut VisualTestContext| detail.read_with(cx, |d, _| d.held_log_bytes());
    let failed = held(cx);
    assert!(failed > 0, "the failed job's log is shown");

    detail.update(cx, |detail, cx| detail.select_job(41, cx));
    cx.run_until_parked();
    assert_eq!(
        held(cx),
        BUILD_LOG.len(),
        "only the build job's log is held"
    );

    detail.update(cx, |detail, cx| detail.select_job(40, cx));
    assert_eq!(held(cx), failed, "back at once, from memory");
    cx.run_until_parked();
    assert_eq!(count(&transport, "GET", BLOB), 1, "the log is read once");
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

/// A repository opened while Actions is hidden has no remotes for a moment; the screen
/// follows them when they arrive, so showing it has a runs list for the new repository.
#[gpui::test]
fn actions_follow_a_repository_opened_while_hidden(cx: &mut TestAppContext) {
    let runs = [run(30, 5, "completed", Some("failure"))];
    let mut exchanges = vec![runs_on_main(&runs), workflows(), repository_access(true)];
    exchanges.extend(failed_run());
    exchanges.extend(failed_job_log());
    // ada/gadgets has no workflows and no runs yet. With no workflow to run, nothing there
    // offers "Run workflow…" or run controls, so its permissions (`GET /repos/ada/gadgets`)
    // are not read.
    let gadgets = "https://api.github.com/repos/ada/gadgets";
    exchanges.push(get(
        &format!("{gadgets}/actions/workflows?per_page=100"),
        json!({ "total_count": 0, "workflows": [] }),
    ));
    exchanges.push(get(
        &format!("{gadgets}/actions/runs?branch=main&per_page=50&page=1"),
        json!({ "total_count": 0, "workflow_runs": [] }),
    ));
    let (app, _transport, cx) = signed_in(exchanges, cx);
    press("ctrl-5", cx);
    press("ctrl-1", cx);
    let other = lycoris_testkit::TestRepo::script("write a.txt one\ncommit First");
    other.git(&[
        "remote",
        "add",
        "origin",
        "https://github.com/ada/gadgets.git",
    ]);
    cx.update(|_, cx| lycoris_app::repositories::add_folder(other.path().to_owned(), cx));
    cx.run_until_parked();
    press("ctrl-5", cx);
    assert!(
        screen(&app, cx).read_with(cx, |screen, _| screen.list().is_some()),
        "the runs list follows the new repository"
    );
}

/// The log of a private repository goes when its account signs out, and signing in again reads
/// it again: neither the refusal in between nor an unfinished read stands in the way.
#[gpui::test]
fn a_shown_log_goes_with_its_account_and_comes_back_with_the_next(cx: &mut TestAppContext) {
    let runs = [run(30, 5, "completed", Some("failure"))];
    let mut exchanges = vec![runs_on_main(&runs), workflows(), repository_access(true)];
    exchanges.extend(failed_run());
    exchanges.extend(failed_job_log());
    // The second sign-in, and the log read again after it.
    exchanges.push(viewer());
    exchanges.extend(failed_job_log());
    let (app, transport, cx) = signed_in(exchanges, cx);
    transport.allow_unmatched("the rest of the page is asked for again after the sign-in");
    press("ctrl-5", cx);
    let detail = screen(&app, cx)
        .read_with(cx, |screen, _| screen.detail().cloned())
        .unwrap();
    let held = |cx: &mut VisualTestContext| detail.read_with(cx, |d, _| d.held_log_bytes());
    assert!(held(cx) > 0, "the failed job's log is shown");

    sign_out_first(cx);

    assert_eq!(held(cx), 0, "the log went with its account");
    let lines = |cx: &mut VisualTestContext| {
        detail.read_with(cx, |detail, cx| detail.log().read(cx).document().len())
    };
    assert_eq!(lines(cx), 0, "nor is it still drawn");
    assert_eq!(count(&transport, "GET", BLOB), 1);

    sign_in(cx);
    cx.run_until_parked();
    assert_eq!(count(&transport, "GET", BLOB), 2, "asked for again");
    assert!(held(cx) > 0 && lines(cx) > 0, "and shown again");
}

/// The same when the repository was given to another account first: the log stays while its
/// account is signed in, and goes when that signs out, not only when the current one does.
#[gpui::test]
fn a_shown_log_goes_with_the_account_that_read_it(cx: &mut TestAppContext) {
    let runs = [run(30, 5, "completed", Some("failure"))];
    let mut exchanges = vec![runs_on_main(&runs), workflows(), repository_access(true)];
    exchanges.extend(failed_run());
    exchanges.extend(failed_job_log());
    exchanges.push(bound_viewer());
    let (app, transport, cx) = signed_in(exchanges, cx);
    transport.allow_unmatched("the page is asked for again as the second account");
    press("ctrl-5", cx);
    let detail = screen(&app, cx)
        .read_with(cx, |screen, _| screen.detail().cloned())
        .unwrap();
    let held = |cx: &mut VisualTestContext| detail.read_with(cx, |d, _| d.held_log_bytes());
    bind_active_to_second_account(cx);
    assert!(held(cx) > 0, "the first account is still signed in");
    // Another run and back: the log comes from memory, which does not know who read it.
    let screen = screen(&app, cx);
    for run in [31, 30] {
        screen.update_in(cx, |screen, window, cx| {
            screen.open_run(run, None, window, cx);
        });
        cx.run_until_parked();
    }
    let detail = screen
        .read_with(cx, |screen, _| screen.detail().cloned())
        .unwrap();
    let held = |cx: &mut VisualTestContext| detail.read_with(cx, |d, _| d.held_log_bytes());
    assert!(held(cx) > 0, "shown from memory");

    sign_out_first(cx);

    assert_eq!(held(cx), 0, "the log went with the account that read it");
}

/// Signs out the account signed in first, as Settings does.
fn sign_out_first(cx: &mut VisualTestContext) {
    let (session, cache) = cx.update(|_, cx| {
        let state = lycoris_app::AppState::global(cx);
        (state.session.clone(), state.github.cache.clone())
    });
    session
        .update(cx, |session, cx| {
            let key = session.accounts()[0].key.clone();
            session.sign_out(&key, Some(cache), cx)
        })
        .detach();
    cx.run_until_parked();
}

/// Shows run 30 with its log as the first of two accounts on the host, signs that one out,
/// and serves `next` to the second. Gives the bytes of log held after that and how often
/// GitHub was asked for the log.
fn log_after_the_next_account_takes_over(
    next: Vec<String>,
    cx: &mut TestAppContext,
) -> (usize, usize) {
    let runs = [run(30, 5, "completed", Some("failure"))];
    let mut exchanges = vec![runs_on_main(&runs), workflows(), repository_access(true)];
    exchanges.extend(failed_run());
    exchanges.extend(failed_job_log());
    exchanges.push(bound_viewer());
    exchanges.extend(next);
    let (app, transport, cx) = signed_in(exchanges, cx);
    transport.allow_unmatched("the rest of the page is asked for again as the second account");
    let session = cx.update(|_, cx| lycoris_app::AppState::global(cx).session.clone());
    let second = session.update(cx, |session, cx| {
        session.sign_in_with_token(
            Host::new("github.com").unwrap(),
            Secret::new(BOUND_TOKEN.to_owned()),
            cx,
        )
    });
    cx.run_until_parked();
    cx.foreground_executor().block_test(second).unwrap();
    press("ctrl-5", cx);
    let detail = screen(&app, cx)
        .read_with(cx, |screen, _| screen.detail().cloned())
        .unwrap();
    let held = |cx: &mut VisualTestContext| detail.read_with(cx, |d, _| d.held_log_bytes());
    assert!(held(cx) > 0, "the failed job's log is shown");

    sign_out_first(cx);

    let asked = count(&transport, "GET", &format!("{API}/actions/jobs/40/logs"));
    (held(cx), asked)
}

/// The stored log is deleted a moment after the sign-out. The host's other account, which may
/// not read the repository, is not shown it in between. Several orders of the two.
#[gpui::test(iterations = 8)]
fn a_log_does_not_come_back_for_an_account_without_access(cx: &mut TestAppContext) {
    let refused = |path: &str| {
        exchange(
            json!({ "method": "GET", "url": format!("{API}/{path}") }),
            404,
            json!({ "message": "Not Found" }),
        )
    };
    let next = vec![refused("actions/runs/30"), refused("actions/jobs/40/logs")];
    let (held, _) = log_after_the_next_account_takes_over(next, cx);
    assert_eq!(held, 0, "the first account's log");
}

/// An account that may read it is shown the log GitHub answers it with.
#[gpui::test(iterations = 8)]
fn the_next_account_is_shown_the_log_it_is_answered_with(cx: &mut TestAppContext) {
    let mut next = failed_run();
    next.extend(failed_job_log());
    let (held, asked) = log_after_the_next_account_takes_over(next, cx);
    assert!(held > 0, "shown");
    assert_eq!(asked, 2, "asked for as the second account");
}

/// "Clear cache" in Settings also forgets what is kept in memory beside the database: a job
/// log read a moment ago is no longer served from memory.
#[gpui::test]
fn clearing_the_cache_forgets_job_logs_held_in_memory(cx: &mut TestAppContext) {
    let runs = [run(30, 5, "completed", Some("failure"))];
    let mut exchanges = vec![runs_on_main(&runs), workflows(), repository_access(true)];
    exchanges.extend(failed_run());
    exchanges.extend(failed_job_log());
    let (app, _transport, cx) = signed_in(exchanges, cx);
    press("ctrl-5", cx);
    let detail = screen(&app, cx)
        .read_with(cx, |screen, _| screen.detail().cloned())
        .unwrap();
    let request = detail.read_with(cx, |detail, cx| {
        let job = detail.job(cx).expect("the failed job is shown");
        lycoris_state::JobLogRequest {
            repo: crate::pull_request_list::github_repo(),
            job_id: job.id,
            attempt: job.attempt,
        }
    });
    let in_memory = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| lycoris_state::recent_job_log(&request, cx).is_some())
    };
    assert!(in_memory(cx), "the log just read is in memory");

    press("ctrl-,", cx);
    let settings = app.shell.read_with(cx, |shell, _| {
        shell
            .screen_view(Screen::Settings)
            .and_then(|view| {
                view.downcast::<lycoris_app::settings_screen::SettingsScreen>()
                    .ok()
            })
            .expect("the settings screen is shown")
    });
    settings.update(
        cx,
        lycoris_app::settings_screen::SettingsScreen::clear_cache,
    );
    cx.run_until_parked();
    assert!(!in_memory(cx), "cleared with the cache");
}

/// The failed run 30 shown to an account with `push` access or without: which run controls
/// are drawn, and how often the repository was read.
fn run_controls_for(push: bool, cx: &mut TestAppContext) -> (Vec<&'static str>, usize) {
    let runs = [run(30, 5, "completed", Some("failure"))];
    let mut exchanges = vec![runs_on_main(&runs), workflows(), repository_access(push)];
    exchanges.extend(failed_run());
    exchanges.extend(failed_job_log());
    let (app, transport, cx) = signed_in(exchanges, cx);
    press("ctrl-5", cx);
    assert_eq!(shown_run(&app, cx), Some((30, Some(RunState::Failure))));
    assert!(drawn("actions-annotations", cx), "the run is shown");
    let drawn_controls = [
        "actions-rerun-failed",
        "actions-rerun-all",
        "actions-rerun-job",
    ]
    .into_iter()
    .filter(|control| drawn(control, cx))
    .collect();
    // The palette's command is refused as well: no dialog asks about re-running.
    press("ctrl-k", cx);
    cx.simulate_input("re-run failed jobs");
    press("enter", cx);
    let asked = dialog::<RerunDialog>(&app, cx).is_some();
    assert_eq!(asked, push, "the palette re-runs only for a writer");
    (drawn_controls, count(&transport, "GET", API))
}

#[gpui::test]
fn run_controls_are_hidden_from_an_account_that_can_only_read(cx: &mut TestAppContext) {
    let (controls, reads) = run_controls_for(false, cx);
    assert_eq!(controls, Vec::<&str>::new(), "GitHub would refuse them");
    assert_eq!(reads, 1, "the repository's permissions are read once");
}

#[gpui::test]
fn run_controls_are_offered_to_an_account_that_may_push(cx: &mut TestAppContext) {
    let (controls, reads) = run_controls_for(true, cx);
    assert_eq!(
        controls,
        [
            "actions-rerun-failed",
            "actions-rerun-all",
            "actions-rerun-job"
        ]
    );
    assert_eq!(reads, 1, "the repository's permissions are read once");
}

/// Run 30 failed with `passing` passing jobs and then the failed "Build and Typecheck" (40),
/// whose runner has a long name, carrying `annotations` annotations; the third one's message
/// has three lines.
fn crowded_run(passing: u64, annotations: usize) -> Vec<String> {
    let mut jobs: Vec<Value> = (0..passing)
        .map(|n| {
            job(
                100 + n,
                30,
                &format!("build {n}"),
                "completed",
                Some("success"),
                &[step(1, "Set up job", "completed", Some("success"))],
            )
        })
        .collect();
    let mut failed = job(
        40,
        30,
        "Build and Typecheck",
        "completed",
        Some("failure"),
        &[
            step(1, "Set up job", "completed", Some("success")),
            step(2, "Run cargo test", "completed", Some("failure")),
        ],
    );
    failed["runner_name"] = json!("ubuntu-24.04-arm64-large-runner-pool-two-with-a-long-name");
    jobs.push(failed);
    let notes: Vec<Value> = (0..annotations)
        .map(|n| {
            let message = if n == 2 {
                "assertion failed\nExpected: \"compact\"\nReceived: \"full\"".to_owned()
            } else {
                format!("finding {n}")
            };
            json!({ "path": format!("src/f{n}.rs"), "start_line": 3, "end_line": 3,
                    "annotation_level": "failure", "title": null, "message": message })
        })
        .collect();
    let check_runs = json!({ "total_count": 1, "check_runs": [
        { "id": 40, "name": "Build and Typecheck", "status": "completed", "conclusion": "failure",
          "started_at": "2026-12-03T14:20:10Z", "completed_at": "2026-12-03T14:21:00Z",
          "details_url": null, "html_url": null,
          "app": { "slug": "github-actions", "name": "GitHub Actions" },
          "output": { "title": null, "summary": null, "text": null,
                      "annotations_count": annotations } }
    ] });
    vec![
        get(
            &format!("{API}/actions/runs/30"),
            run(30, 5, "completed", Some("failure")),
        ),
        get(
            &format!("{API}/actions/runs/30/jobs?filter=latest&per_page=100"),
            json!({ "total_count": jobs.len(), "jobs": jobs }),
        ),
        get(
            &format!("{API}/actions/runs/30/artifacts?per_page=100"),
            json!({ "total_count": 0, "artifacts": [] }),
        ),
        get(
            &format!("{API}/commits/{SHA}/check-runs?filter=latest&per_page=100"),
            check_runs,
        ),
        get(
            &format!("{API}/check-runs/40/annotations?per_page=100"),
            Value::Array(notes),
        ),
    ]
}

fn bounds(selector: &'static str, cx: &mut VisualTestContext) -> gpui::Bounds<gpui::Pixels> {
    redraw(cx);
    cx.debug_bounds(selector)
        .unwrap_or_else(|| panic!("`{selector}` is drawn"))
}

/// A run with many jobs and annotations keeps its jobs and log in view: the annotations are a
/// short block that scrolls and folds away, a message of several lines opens under its row
/// (pushing the rows below down, never drawing over them), the failed job far down the jobs
/// list is scrolled into view, and its header keeps its name whole beside a long runner name.
#[gpui::test]
fn a_crowded_run_keeps_its_jobs_and_log_in_view(cx: &mut TestAppContext) {
    let runs = [run(30, 5, "completed", Some("failure"))];
    let mut exchanges = vec![runs_on_main(&runs), workflows(), repository_access(true)];
    exchanges.extend(crowded_run(40, 11));
    exchanges.extend(failed_job_log());
    let (app, _transport, cx) = signed_in(exchanges, cx);
    cx.simulate_resize(gpui::size(gpui::px(1280.), gpui::px(800.)));
    press("ctrl-5", cx);
    assert_eq!(shown_run(&app, cx), Some((30, Some(RunState::Failure))));
    let row = lycoris_theme::metrics::ROW_HEIGHT;

    // A short block: the summary and four and a half rows, not eleven.
    let block = bounds("actions-annotations", cx);
    assert!(
        block.size.height < row * 7.,
        "the annotations take {:?}",
        block.size.height
    );
    // The failed job, the 41st, is scrolled into the jobs list's view.
    let jobs = bounds("actions-jobs", cx);
    let failed = bounds("actions-job-40", cx);
    assert!(
        jobs.top() <= failed.top() && failed.bottom() <= jobs.bottom(),
        "the failed job {failed:?} is in view in {jobs:?}"
    );

    // The job's name is whole; the runner's name gives way.
    let title = bounds("actions-job-title", cx).size.width;
    let runner = bounds("actions-job-runner", cx).size.width;
    cx.simulate_resize(gpui::size(gpui::px(2560.), gpui::px(800.)));
    assert_eq!(bounds("actions-job-title", cx).size.width, title);
    assert!(bounds("actions-job-runner", cx).size.width > runner);
    cx.simulate_resize(gpui::size(gpui::px(1280.), gpui::px(800.)));

    // The third message has three lines: its row shows the first, the chevron the rest.
    assert!(!drawn("actions-annotation-message-2", cx));
    assert!(
        !drawn("actions-annotation-more-0", cx),
        "one line: nothing to open"
    );
    click("actions-annotation-more-2", cx);
    let message = bounds("actions-annotation-message-2", cx);
    assert!(message.size.height > row, "all three lines show, not one");
    assert!(bounds("actions-annotation-2", cx).bottom() <= message.top());
    assert!(
        message.bottom() <= bounds("actions-annotation-3", cx).top(),
        "the next row moves down instead of being drawn over"
    );
    click("actions-annotation-more-2", cx);
    assert!(!drawn("actions-annotation-message-2", cx));

    // The summary folds the block away, and opens it again.
    click("actions-annotations-toggle", cx);
    assert!(!drawn("actions-annotation-rows", cx));
    assert!(bounds("actions-annotations", cx).size.height < row * 2.);
    click("actions-annotations-toggle", cx);
    assert!(drawn("actions-annotation-rows", cx));
}

/// In a narrow window a run's details end in an ellipsis inside their row and header instead
/// of being cut at the edge, and a run titled with its workflow's name shows the name once.
#[gpui::test]
fn narrow_run_details_end_in_an_ellipsis_and_a_workflow_is_named_once(cx: &mut TestAppContext) {
    let mut long = run(30, 5, "completed", Some("failure"));
    long["head_branch"] =
        json!("dependabot/npm_and_yarn/apps/web/some-dependency-with-a-long-name");
    let mut lint = run(31, 6, "completed", Some("success"));
    lint["display_title"] = json!("Lint");
    let runs = [long, lint];
    let mut exchanges = vec![runs_on_main(&runs), workflows(), repository_access(true)];
    exchanges.extend(failed_run());
    exchanges.extend(failed_job_log());
    let (app, _transport, cx) = signed_in(exchanges, cx);
    cx.simulate_resize(lycoris_theme::metrics::WINDOW_MIN_SIZE);
    press("ctrl-5", cx);
    assert_eq!(rows(&app, cx), [30, 31]);
    assert_eq!(shown_run(&app, cx), Some((30, Some(RunState::Failure))));

    let row = bounds("actions-row-0", cx);
    let meta = bounds("actions-row-meta-0", cx);
    assert!(
        meta.right() <= row.right(),
        "the row's details {meta:?} stay inside it {row:?}"
    );
    let window = cx.update(|window, _| window.viewport_size());
    let header = bounds("actions-detail-meta", cx);
    assert!(
        header.right() <= gpui::point(window.width, gpui::px(0.)).x,
        "the header's details {header:?} stay inside the window"
    );

    assert!(drawn("actions-row-title-0", cx), "a title of its own shows");
    assert!(
        !drawn("actions-row-title-1", cx),
        "\"Lint  Lint\" reads \"Lint\""
    );
}

/// Ctrl+click opens the run's page on GitHub and leaves the run shown as it was.
#[gpui::test]
fn ctrl_click_opens_the_run_on_github_and_stays_on_the_list(cx: &mut TestAppContext) {
    let runs = [
        run(31, 5, "completed", Some("failure")),
        run(29, 6, "completed", Some("success")),
    ];
    let mut exchanges = vec![runs_on_main(&runs), workflows(), repository_access(true)];
    exchanges.extend(finished_run_without_jobs(31, 5, "failure"));
    let (app, _transport, cx) = signed_in(exchanges, cx);
    press("ctrl-5", cx);
    assert_eq!(rows(&app, cx), [31, 29]);
    assert_eq!(shown_run(&app, cx).map(|(id, _)| id), Some(31));
    let row = bounds("actions-row-1", cx);
    let ctrl = cx.update(|_, cx| Modifiers::secondary_key(cx));
    cx.simulate_click(row.center(), ctrl);
    cx.run_until_parked();
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://github.com/ada/widgets/actions/runs/29")
    );
    assert_eq!(
        shown_run(&app, cx).map(|(id, _)| id),
        Some(31),
        "the run shown stays"
    );
}

/// Turning "Show all runs" off again moves the selection onto a listed run: an older run
/// selected among all runs is hidden then, and the run list's keys (`Ctrl+Shift+G`, the row
/// menu) would act on a row nobody sees, or on nothing.
#[gpui::test]
fn hiding_older_runs_again_moves_the_selection_onto_a_listed_run(cx: &mut TestAppContext) {
    let runs = [
        run(31, 5, "completed", Some("failure")),
        run(30, 5, "completed", Some("success")),
        run(29, 6, "completed", Some("success")),
    ];
    let mut exchanges = vec![runs_on_main(&runs), workflows(), repository_access(true)];
    exchanges.extend(finished_run_without_jobs(31, 5, "failure"));
    let (app, _transport, cx) = signed_in(exchanges, cx);
    press("ctrl-5", cx);
    let selected = |cx: &mut VisualTestContext| {
        let screen = screen(&app, cx);
        screen.read_with(cx, |screen, cx| {
            screen.list().and_then(|list| list.read(cx).selected())
        })
    };

    click("actions-show-all", cx);
    assert_eq!(rows(&app, cx), [31, 30, 29]);
    press("down", cx);
    assert_eq!(selected(cx), Some(30), "CI's older run is selected");

    click("actions-show-all", cx);
    assert_eq!(rows(&app, cx), [31, 29]);
    assert_eq!(selected(cx), Some(31), "the selection is on a listed run");
    press("ctrl-shift-g", cx);
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://github.com/ada/widgets/actions/runs/31"),
        "Ctrl+Shift+G opens the selected, listed run"
    );
}
