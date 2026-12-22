//! The Actions screen's writes and downloads over the full app:
//! "Run workflow…" refuses to send while a required input is empty, takes a choice and a
//! checkbox from the keyboard and posts typed inputs as strings; a workflow file is read once;
//! an artifact is saved under the path the save dialog gave; a waiting run's environments are
//! approved with a comment and a refusal brings them back; the attempt picker shows an earlier
//! attempt's jobs; "Force cancel…" appears thirty seconds after a cancel and asks first; a
//! row's menu re-runs its run; and a notification's run of a repository that was never added
//! opens here, naming its repository.
//!
//! Every write is a replay exchange and its request body is compared whole, as parsed JSON.
//! The workflow file and the deployments are `lycoris-github`'s `actions_dispatch` and
//! `actions_pending_deployments` fixtures; the rest is hand-written in the shapes `actions.rs`
//! names. Nothing goes to the network.

use std::time::Duration;

use gpui::{Entity, KeyDownEvent, KeyUpEvent, Keystroke, TestAppContext, VisualTestContext};
use lycoris_app::Screen;
use lycoris_app::actions_screen::{
    ActionsScreen, DISPATCH_REFRESH_AFTER, DispatchDialog, FORCE_CANCEL_AFTER, RerunDialog,
    RunDetailView,
};
use lycoris_git::RemoteRepo;
use lycoris_github::{ReplayTransport, RunState};
use serde_json::{Value, json};

use crate::actions::{
    API, cancelled_job_log, click, count, drawn, failed_job_log, failed_run, finished_extras, job,
    posted, press, redraw, repository_access, run, running_run, runs_on_main, screen, shown_run,
    signed_in, step, step_log, wait, workflows,
};
use crate::operations::{all_notices, dialog};
use crate::pull_requests::{exchange, get};
use crate::repositories::{open_app, sign_in, viewer};
use crate::support::TestApp;

/// Where the artifact's redirect points: another host, signed, valid for a minute.
const ZIP: &str = "https://results-receiver.actions.example.com/artifacts/7.zip?sig=c2lnbmF0dXJl";
/// An empty zip archive: its end-of-central-directory record.
const ZIP_BYTES: [u8; 22] = [
    80, 75, 5, 6, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
];

// ---------------------------------------------------------------------------------------
// Fixtures

/// The exchanges of one of `lycoris-github`'s fixtures.
fn fixture(text: &str) -> Vec<Value> {
    let fixture: Value = serde_json::from_str(text).unwrap();
    fixture["exchanges"].as_array().unwrap().clone()
}

/// The workflow file of the `actions_dispatch` fixture: a choice, a boolean, a string and an
/// environment, all required.
pub(crate) fn deploy_yml() -> String {
    let exchanges = fixture(include_str!(
        "../../../lycoris-github/tests/fixtures/actions_dispatch.json"
    ));
    exchanges[0]["response"]["body_text"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// The environments of the `actions_pending_deployments` fixture: staging and production,
/// which the account may approve, and audit, which it may not.
pub(crate) fn pending_environments() -> Value {
    let exchanges = fixture(include_str!(
        "../../../lycoris-github/tests/fixtures/actions_pending_deployments.json"
    ));
    exchanges[0]["response"]["body"].clone()
}

const STAGING: u64 = 161_088_068;
const PRODUCTION: u64 = 161_088_070;

/// An exchange answering with `text` instead of JSON.
fn text_exchange(url: &str, text: &str) -> String {
    let mut exchange: Value = serde_json::from_str(&get(url, Value::Null)).unwrap();
    exchange["response"].as_object_mut().unwrap().remove("body");
    exchange["response"]["body_text"] = json!(text);
    exchange.to_string()
}

/// The contents read of workflow `file` of ada/widgets, answering `text`.
pub(crate) fn workflow_file(file: &str, text: &str) -> String {
    text_exchange(&format!("{API}/contents/.github/workflows/{file}"), text)
}

/// The failed run 30 with the list, the workflows and write access around it.
fn failed_run_shown() -> Vec<String> {
    let runs = [run(30, 5, "completed", Some("failure"))];
    let mut exchanges = vec![runs_on_main(&runs), workflows(), repository_access(true)];
    exchanges.extend(failed_run());
    exchanges.extend(failed_job_log());
    exchanges
}

/// The request bodies of every `method` request to `url`, in order, as parsed JSON (`Null`
/// for an empty body).
fn bodies(transport: &ReplayTransport, method: &str, url: &str) -> Vec<Value> {
    transport
        .requests()
        .iter()
        .filter(|request| request.method().as_str() == method && request.url().as_str() == url)
        .map(|request| serde_json::from_slice(request.body_bytes()).unwrap_or(Value::Null))
        .collect()
}

/// Presses and releases `key`, as a keyboard does: a focused control acts on a key's release.
fn tap(key: &'static str, cx: &mut VisualTestContext) {
    let keystroke = Keystroke {
        modifiers: gpui::Modifiers::none(),
        key: key.into(),
        key_char: None,
    };
    cx.simulate_event(KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(KeyUpEvent { keystroke });
    redraw(cx);
}

fn detail(app: &TestApp, cx: &mut VisualTestContext) -> Entity<RunDetailView> {
    screen(app, cx)
        .read_with(cx, |screen, _| screen.detail().cloned())
        .expect("a run is shown")
}

fn form(app: &TestApp, cx: &mut VisualTestContext) -> Entity<DispatchDialog> {
    dialog::<DispatchDialog>(app, cx).expect("the Run workflow form is open")
}

fn values(form: &Entity<DispatchDialog>, cx: &mut VisualTestContext) -> Vec<(String, String)> {
    form.read_with(cx, DispatchDialog::values)
        .expect("the workflow file is read")
}

// ---------------------------------------------------------------------------------------
// Run workflow

#[gpui::test]
fn run_workflow_blocks_an_empty_required_input_and_sends_what_the_keys_chose(
    cx: &mut TestAppContext,
) {
    let dispatches = format!("{API}/actions/workflows/5/dispatches");
    let mut exchanges = failed_run_shown();
    exchanges.push(workflow_file("ci.yml", &deploy_yml()));
    exchanges.push(exchange(
        json!({ "method": "POST", "url": dispatches }),
        200,
        json!({
            "workflow_run_id": 33,
            "run_url": format!("{API}/actions/runs/33"),
            "html_url": "https://github.com/ada/widgets/actions/runs/33"
        }),
    ));
    exchanges.push(get(
        &format!("{API}/actions/runs/33"),
        run(33, 5, "queued", None),
    ));
    exchanges.push(get(
        &format!("{API}/actions/runs/33/jobs?filter=latest&per_page=100"),
        json!({ "total_count": 0, "jobs": [] }),
    ));
    let (app, transport, cx) = signed_in(exchanges, cx);
    press("ctrl-5", cx);
    assert_eq!(shown_run(&app, cx), Some((30, Some(RunState::Failure))));

    // The run's header offers the form, which starts on that run's workflow and on the
    // repository's default branch.
    click("actions-run-workflow", cx);
    let form = form(&app, cx);
    assert_eq!(
        form.read_with(cx, |form, _| form.workflow().map(|workflow| workflow.id)),
        Some(5)
    );
    let git_ref = form.read_with(cx, |form, _| form.ref_field().clone());
    assert_eq!(
        git_ref.read_with(cx, |field, _| field.text().to_owned()),
        "main"
    );
    let pairs = |pairs: &[(&str, &str)]| -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect()
    };
    assert_eq!(
        values(&form, cx),
        pairs(&[
            ("logLevel", "warning"),
            ("print_tags", "false"),
            ("tags", ""),
            ("environment", ""),
        ]),
        "each input starts on its default"
    );

    // Two required inputs are empty: nothing is sent and each says so.
    click("actions-dispatch-send", cx);
    assert_eq!(
        form.read_with(cx, |form, _| form.problems().to_vec()),
        [None, None, Some("Required"), Some("Required")]
    );
    assert!(drawn("actions-dispatch-problem-2", cx));
    assert_eq!(count(&transport, "POST", &dispatches), 0);

    // From the branch field, Tab reaches each control: ↓ and Enter choose in the select,
    // Space ticks the checkbox, and Enter in the last field sends.
    click("actions-dispatch-ref", cx);
    press("tab", cx);
    press("enter", cx);
    press("down", cx);
    press("enter", cx);
    press("tab", cx);
    tap("space", cx);
    press("tab", cx);
    cx.simulate_input("smoke");
    press("tab", cx);
    cx.simulate_input("staging");
    assert_eq!(
        values(&form, cx),
        pairs(&[
            ("logLevel", "debug"),
            ("print_tags", "true"),
            ("tags", "smoke"),
            ("environment", "staging"),
        ])
    );
    press("enter", cx);
    cx.run_until_parked();

    // Every input is a string on the wire, as GitHub documents.
    assert_eq!(
        bodies(&transport, "POST", &dispatches),
        [json!({
            "ref": "main",
            "inputs": {
                "logLevel": "debug",
                "print_tags": "true",
                "tags": "smoke",
                "environment": "staging"
            }
        })]
    );
    // GitHub named the run: the form closed and the run shows.
    assert!(dialog::<DispatchDialog>(&app, cx).is_none());
    redraw(cx);
    assert_eq!(shown_run(&app, cx), Some((33, Some(RunState::Queued))));
}

#[gpui::test]
fn a_workflow_file_is_read_once_and_an_unnamed_run_refreshes_the_list_once(
    cx: &mut TestAppContext,
) {
    let dispatches = format!("{API}/actions/workflows/5/dispatches");
    let runs = [run(30, 5, "completed", Some("failure"))];
    let mut exchanges = failed_run_shown();
    exchanges.push(workflow_file(
        "ci.yml",
        "name: CI\non:\n  push:\n  workflow_dispatch:\njobs: {}\n",
    ));
    exchanges.push(workflow_file(
        "lint.yml",
        "name: Lint\non: push\njobs: {}\n",
    ));
    // An older server only accepts the event.
    exchanges.push(posted("actions/workflows/5/dispatches", 204));
    exchanges.push(runs_on_main(&runs));
    let (app, transport, cx) = signed_in(exchanges, cx);
    press("ctrl-5", cx);
    let ci_file = format!("{API}/contents/.github/workflows/ci.yml");
    let lint_file = format!("{API}/contents/.github/workflows/lint.yml");

    click("actions-run-workflow", cx);
    assert_eq!(count(&transport, "GET", &ci_file), 1);
    assert_eq!(
        values(&form(&app, cx), cx),
        Vec::<(String, String)>::new(),
        "a trigger without inputs"
    );
    // Lint has no manual trigger: the form says so, offers GitHub's page and cannot send.
    form(&app, cx).update_in(cx, |form, window, cx| form.choose_workflow(1, window, cx));
    cx.run_until_parked();
    assert_eq!(count(&transport, "GET", &lint_file), 1);
    assert!(
        form(&app, cx)
            .read_with(cx, |form, _| form.notice())
            .is_some_and(|notice| notice.contains("no workflow_dispatch trigger"))
    );
    click("actions-dispatch-open", cx);
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://github.com/ada/widgets/actions/workflows/lint.yml")
    );
    click("actions-dispatch-send", cx);
    assert_eq!(count(&transport, "POST", &dispatches), 0);
    click("actions-dispatch-cancel", cx);

    // The second open asks GitHub nothing: both files are remembered.
    let sent = transport.requests().len();
    click("actions-run-workflow", cx);
    let reopened = form(&app, cx);
    assert!(reopened.read_with(cx, |form, _| form.notice().is_none()));
    reopened.update_in(cx, |form, window, cx| form.choose_workflow(1, window, cx));
    cx.run_until_parked();
    assert_eq!(transport.requests().len(), sent, "nothing was asked again");
    reopened.update_in(cx, |form, window, cx| form.choose_workflow(0, window, cx));
    cx.run_until_parked();

    // GitHub accepted without naming the run: the list asks once, two seconds later.
    let list = format!("{API}/actions/runs?branch=main&per_page=50&page=1");
    let listed = count(&transport, "GET", &list);
    click("actions-dispatch-send", cx);
    assert_eq!(
        bodies(&transport, "POST", &dispatches),
        [json!({ "ref": "main" })]
    );
    assert!(dialog::<DispatchDialog>(&app, cx).is_none());
    wait(
        DISPATCH_REFRESH_AFTER.saturating_sub(Duration::from_millis(100)),
        cx,
    );
    assert_eq!(count(&transport, "GET", &list), listed, "not before 2 s");
    wait(Duration::from_millis(100), cx);
    assert_eq!(count(&transport, "GET", &list), listed + 1);
    wait(DISPATCH_REFRESH_AFTER, cx);
    assert_eq!(count(&transport, "GET", &list), listed + 1, "and only once");
}

// ---------------------------------------------------------------------------------------
// Artifacts

/// The failed run 30 with a second, expired artifact, and the first one's download.
pub(crate) fn run_with_artifacts() -> Vec<String> {
    let mut exchanges = failed_run_shown();
    let artifacts = format!("{API}/actions/runs/30/artifacts?per_page=100");
    for exchange in &mut exchanges {
        if exchange.contains(&artifacts) {
            *exchange = get(
                &artifacts,
                json!({ "total_count": 2, "artifacts": [
                    { "id": 7, "name": "test-report", "size_in_bytes": ZIP_BYTES.len(),
                      "expired": false, "expires_at": "2027-03-04T06:21:00Z" },
                    { "id": 6, "name": "old-report", "size_in_bytes": 1024,
                      "expired": true, "expires_at": "2026-09-04T06:21:00Z" }
                ] }),
            );
        }
    }
    let mut redirect: Value = serde_json::from_str(&exchange(
        json!({ "method": "GET", "url": format!("{API}/actions/artifacts/7/zip") }),
        302,
        Value::Null,
    ))
    .unwrap();
    redirect["response"].as_object_mut().unwrap().remove("body");
    redirect["response"]["headers"] = json!({ "location": ZIP });
    let mut blob: Value = serde_json::from_str(&exchange(
        json!({ "method": "GET", "url": ZIP }),
        200,
        Value::Null,
    ))
    .unwrap();
    blob["response"].as_object_mut().unwrap().remove("body");
    blob["response"]["body_bytes"] = json!(ZIP_BYTES);
    exchanges.push(redirect.to_string());
    exchanges.push(blob.to_string());
    exchanges
}

#[gpui::test]
fn an_artifact_is_saved_where_the_save_dialog_says_and_an_expired_one_has_no_button(
    cx: &mut TestAppContext,
) {
    let folder = tempfile::tempdir().unwrap();
    let target = folder.path().join("report.zip");
    let (_app, transport, cx) = signed_in(run_with_artifacts(), cx);
    press("ctrl-5", cx);
    let zip = format!("{API}/actions/artifacts/7/zip");

    assert!(
        drawn("actions-artifact-1", cx),
        "the expired artifact lists"
    );
    assert!(
        !drawn("actions-artifact-download-1", cx),
        "nothing downloads an expired artifact"
    );

    // Dismissing the save dialog asks GitHub for nothing.
    click("actions-artifact-download-0", cx);
    assert!(cx.did_prompt_for_new_path());
    cx.simulate_new_path_selection(|_| None);
    cx.run_until_parked();
    assert_eq!(count(&transport, "GET", &zip), 0);

    click("actions-artifact-download-0", cx);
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
    assert_eq!(std::fs::read(&target).unwrap(), ZIP_BYTES);
    assert!(
        !folder.path().join("report.zip.part").exists(),
        "the part file was renamed"
    );
    assert_eq!(count(&transport, "GET", &zip), 1);
    assert_eq!(count(&transport, "GET", ZIP), 1);
    // The signed link is followed without the account's token.
    let blob = transport
        .requests()
        .into_iter()
        .find(|request| request.url().as_str() == ZIP)
        .unwrap();
    assert!(blob.headers().get("authorization").is_none());
    assert!(drawn("actions-artifact-note-0", cx), "the row says where");
}

// ---------------------------------------------------------------------------------------
// Deployment review

/// Run 34 waits for its environments' reviews; its `deploy` job (60) waits with it.
pub(crate) fn waiting_run(status: &str) -> Vec<String> {
    vec![
        get(&format!("{API}/actions/runs/34"), run(34, 5, status, None)),
        get(
            &format!("{API}/actions/runs/34/jobs?filter=latest&per_page=100"),
            json!({ "total_count": 1, "jobs": [job(60, 34, "deploy", status, None, &[])] }),
        ),
    ]
}

fn review(body: &Value, status: u16, answer: Value) -> String {
    exchange(
        json!({
            "method": "POST",
            "url": format!("{API}/actions/runs/34/pending_deployments"),
            "body": body
        }),
        status,
        answer,
    )
}

#[gpui::test]
fn a_waiting_run_is_approved_with_a_comment_and_a_refusal_brings_the_environment_back(
    cx: &mut TestAppContext,
) {
    let pending = format!("{API}/actions/runs/34/pending_deployments");
    let rejection = json!({ "environment_ids": [STAGING], "state": "rejected", "comment": "" });
    let approval = json!({
        "environment_ids": [STAGING, PRODUCTION], "state": "approved", "comment": "Ship it!"
    });
    let runs = [run(34, 5, "waiting", None)];
    // The list: its first read, its refresh once the approval is confirmed and its 30 s poll.
    let mut exchanges = vec![
        runs_on_main(&runs),
        runs_on_main(&runs),
        runs_on_main(&runs),
        workflows(),
        repository_access(true),
    ];
    exchanges.extend(waiting_run("waiting"));
    exchanges.push(get(&pending, pending_environments()));
    // GitHub refuses the rejection, then takes the approval; the run starts.
    exchanges.push(review(
        &rejection,
        422,
        json!({ "message": "There was a problem approving one of the gates" }),
    ));
    exchanges.push(review(&approval, 200, json!([])));
    // The refresh once the approval is confirmed, then a poll every 5 s for the last 30 s.
    for _ in 0..7 {
        exchanges.extend(waiting_run("in_progress"));
    }
    let (app, transport, cx) = signed_in(exchanges, cx);
    press("ctrl-5", cx);
    assert_eq!(shown_run(&app, cx), Some((34, Some(RunState::Waiting))));
    assert!(drawn("actions-deployments-heading", cx));
    assert!(drawn("actions-deploy-rule-2", cx), "audit's rule shows too");
    assert!(
        drawn("actions-deploy-env-0", cx) && drawn("actions-deploy-env-1", cx),
        "staging and production can be ticked"
    );
    assert!(
        !drawn("actions-deploy-env-2", cx),
        "audit is someone else's to approve"
    );
    assert_eq!(count(&transport, "GET", &pending), 1);

    // Reject staging alone: GitHub refuses, and staging is back with GitHub's words.
    click("actions-deploy-env-1", cx);
    click("actions-deploy-reject", cx);
    assert_eq!(
        bodies(&transport, "POST", &pending),
        std::slice::from_ref(&rejection)
    );
    assert!(drawn("actions-deploy-error", cx));
    assert!(drawn("actions-deploy-env-0", cx), "staging waits again");

    // Approve both with a comment.
    click("actions-deploy-env-1", cx);
    click("actions-deploy-comment", cx);
    cx.simulate_input("Ship it!");
    click("actions-deploy-approve", cx);
    assert_eq!(bodies(&transport, "POST", &pending), [rejection, approval]);
    assert_eq!(shown_run(&app, cx), Some((34, Some(RunState::InProgress))));
    assert!(
        !drawn("actions-deployments", cx),
        "nothing waits for review any more"
    );
    // The environments are read with a waiting run only: never again once it runs.
    wait(Duration::from_secs(30), cx);
    assert_eq!(count(&transport, "GET", &pending), 1);
}

// ---------------------------------------------------------------------------------------
// Attempts

#[gpui::test]
fn the_attempt_picker_shows_an_earlier_attempts_jobs(cx: &mut TestAppContext) {
    let mut second = run(30, 5, "completed", Some("failure"));
    second["run_attempt"] = json!(2);
    let mut exchanges = failed_run_shown();
    let run_url = format!("{API}/actions/runs/30");
    for exchange in &mut exchanges {
        let value: Value = serde_json::from_str(exchange).unwrap();
        if value["request"]["url"] == json!(run_url) {
            *exchange = get(&run_url, second.clone());
        }
    }
    let attempt = format!("{run_url}/attempts/1");
    let attempt_jobs = format!("{attempt}/jobs?per_page=100");
    exchanges.push(get(&attempt, run(30, 5, "completed", Some("cancelled"))));
    exchanges.push(get(
        &attempt_jobs,
        json!({ "total_count": 1, "jobs": [
            job(39, 30, "test", "completed", Some("cancelled"), &[
                step(1, "Set up job", "completed", Some("cancelled")),
            ]),
        ] }),
    ));
    // Attempt 1's job is shown, so its log is read.
    exchanges.push(text_exchange(
        &format!("{API}/actions/jobs/39/logs"),
        "2026-12-03T14:20:10.0000000Z Current runner version: '2.330.0'\n\
         2026-12-03T14:20:11.0000000Z ##[error]The operation was canceled.\n",
    ));
    let (app, transport, cx) = signed_in(exchanges, cx);
    press("ctrl-5", cx);
    let detail = detail(&app, cx);
    let jobs = |cx: &mut VisualTestContext| -> Vec<u64> {
        detail.read_with(cx, |detail, cx| {
            detail
                .detail(cx)
                .map_or_else(Vec::new, |run| run.jobs.iter().map(|job| job.id).collect())
        })
    };
    assert_eq!(jobs(cx), [41, 40], "the latest attempt's jobs");
    assert!(drawn("actions-attempt", cx), "a re-run run has the picker");
    assert_eq!(
        count(&transport, "GET", &attempt),
        0,
        "nothing asks for an attempt until the picker is used"
    );

    // The picker lists the newest attempt first: ↓ and Enter choose attempt 1.
    click("actions-attempt", cx);
    press("down", cx);
    press("enter", cx);
    cx.run_until_parked();
    assert_eq!(
        detail.read_with(cx, |detail, _| detail.earlier_attempt()),
        Some(1)
    );
    assert_eq!(jobs(cx), [39], "attempt 1's jobs");
    assert_eq!(shown_run(&app, cx), Some((30, Some(RunState::Cancelled))));
    assert_eq!(count(&transport, "GET", &attempt), 1);
    assert_eq!(count(&transport, "GET", &attempt_jobs), 1);
    assert!(
        !drawn("actions-rerun-all", cx),
        "run controls act on the latest attempt only"
    );

    // Back on the latest attempt nothing more is asked.
    detail.update(cx, |detail, cx| detail.show_attempt(2, cx));
    cx.run_until_parked();
    assert_eq!(jobs(cx), [41, 40]);
    assert_eq!(count(&transport, "GET", &attempt), 1);
    assert!(drawn("actions-rerun-all", cx));
}

// ---------------------------------------------------------------------------------------
// Force cancel and the rows' menu

#[gpui::test]
fn force_cancel_is_offered_thirty_seconds_after_a_cancel_and_asks_first(cx: &mut TestAppContext) {
    let runs = [run(32, 5, "in_progress", None)];
    // The list: its first read, its refresh after each confirmed cancel and its 30 s poll.
    let mut exchanges = vec![
        runs_on_main(&runs),
        runs_on_main(&runs),
        runs_on_main(&runs),
        runs_on_main(&runs),
        workflows(),
        repository_access(true),
    ];
    exchanges.extend(running_run("in_progress", None));
    exchanges.push(step_log());
    exchanges.push(posted("actions/runs/32/cancel", 202));
    // The run does not stop: the refresh after the cancel and six polls find it running.
    for _ in 0..7 {
        exchanges.extend(running_run("in_progress", None));
    }
    exchanges.push(posted("actions/runs/32/force-cancel", 202));
    exchanges.extend(running_run("completed", Some("cancelled")));
    exchanges.extend(finished_extras());
    // The job ended: its whole log is read once.
    exchanges.push(cancelled_job_log());
    let (app, transport, cx) = signed_in(exchanges, cx);
    press("ctrl-5", cx);
    let force = format!("{API}/actions/runs/32/force-cancel");
    assert!(!drawn("actions-force-cancel", cx), "not before a cancel");

    click("actions-cancel", cx);
    wait(
        FORCE_CANCEL_AFTER.saturating_sub(Duration::from_secs(1)),
        cx,
    );
    assert!(!drawn("actions-force-cancel", cx), "not before 30 s");
    wait(Duration::from_secs(1), cx);
    assert!(drawn("actions-force-cancel", cx));

    // It asks first, and Cancel sends nothing.
    click("actions-force-cancel", cx);
    assert!(drawn("confirm-dialog", cx));
    click("confirm-cancel", cx);
    assert_eq!(count(&transport, "POST", &force), 0);

    click("actions-force-cancel", cx);
    click("confirm-accept", cx);
    assert_eq!(bodies(&transport, "POST", &force), [Value::Null]);
    assert_eq!(shown_run(&app, cx), Some((32, Some(RunState::Cancelled))));
    assert!(!drawn("actions-force-cancel", cx), "the run ended");
}

#[gpui::test]
fn a_rows_menu_reruns_every_job_of_its_run(cx: &mut TestAppContext) {
    let rerun = format!("{API}/actions/runs/30/rerun");
    let mut exchanges = failed_run_shown();
    exchanges.push(exchange(
        json!({ "method": "POST", "url": rerun }),
        201,
        json!({}),
    ));
    // The confirmed re-run refreshes the list and the run: queued again, every job waiting.
    exchanges.push(runs_on_main(&[run(30, 5, "completed", Some("failure"))]));
    exchanges.push(get(
        &format!("{API}/actions/runs/30"),
        run(30, 5, "queued", None),
    ));
    exchanges.push(get(
        &format!("{API}/actions/runs/30/jobs?filter=latest&per_page=100"),
        json!({ "total_count": 2, "jobs": [
            job(41, 30, "build", "queued", None, &[]),
            job(40, 30, "test", "queued", None, &[]),
        ] }),
    ));
    let (app, transport, cx) = signed_in(exchanges, cx);
    press("ctrl-5", cx);

    // Shift+F10 opens the selected run's menu; its first entry re-runs every job.
    click("actions-row-0", cx);
    press("shift-f10", cx);
    press("enter", cx);
    assert!(
        dialog::<RerunDialog>(&app, cx).is_some(),
        "the menu asks about debug logging like the header's button"
    );
    click("actions-rerun-confirm", cx);
    assert_eq!(
        bodies(&transport, "POST", &rerun),
        [json!({ "enable_debug_logging": false })]
    );
}

#[gpui::test]
fn a_form_asked_for_before_the_workflows_arrive_opens_when_they_do(cx: &mut TestAppContext) {
    let mut exchanges = failed_run_shown();
    exchanges.push(workflow_file("ci.yml", &deploy_yml()));
    let (app, transport, cx) = signed_in(exchanges, cx);
    let workflows = format!("{API}/actions/workflows?per_page=100");
    assert_eq!(count(&transport, "GET", &workflows), 0, "nothing shown yet");

    // The screen is shown and the form asked for in one step: nothing is read yet.
    app.shell.clone().update_in(cx, |shell, window, cx| {
        shell.navigate(Screen::Actions, window, cx);
        let list = shell
            .screen_view(Screen::Actions)
            .and_then(|view| view.downcast::<ActionsScreen>().ok())
            .and_then(|screen| screen.read(cx).list().cloned())
            .expect("the runs list");
        list.update(cx, |list, cx| list.run_workflow(None, window, cx));
    });
    assert!(dialog::<DispatchDialog>(&app, cx).is_none());
    cx.run_until_parked();

    let form = form(&app, cx);
    assert_eq!(
        form.read_with(cx, |form, _| form.workflow().map(|workflow| workflow.id)),
        Some(5),
        "the first workflow that can run"
    );
    assert_eq!(count(&transport, "GET", &workflows), 1);
    assert!(drawn("actions-dispatch-send", cx));
}

// ---------------------------------------------------------------------------------------
// A run of another repository

pub(crate) const SCHEDULER: &str = "https://api.github.com/repos/octo-org/scheduler";

/// Run 90 of octo-org/scheduler failed in its one job (91), which left one annotation.
pub(crate) fn schedulers_run() -> Vec<String> {
    let mut failed = run(90, 5, "completed", Some("failure"));
    failed["html_url"] = json!("https://github.com/octo-org/scheduler/actions/runs/90");
    failed["head_repository"] = json!({ "full_name": "octo-org/scheduler" });
    let check_runs = json!({ "total_count": 1, "check_runs": [
        { "id": 91, "name": "test", "status": "completed", "conclusion": "failure",
          "started_at": "2026-12-03T14:20:10Z", "completed_at": "2026-12-03T14:21:00Z",
          "details_url": null, "html_url": null,
          "app": { "slug": "github-actions", "name": "GitHub Actions" },
          "output": { "title": null, "summary": null, "text": null, "annotations_count": 1 } }
    ] });
    let sha = failed["head_sha"].as_str().unwrap().to_owned();
    // The job's log: the first run's (`failed_job_log`), asked for at this job's address.
    let blob = "https://results-receiver.actions.example.com/logs/91.txt?sig=c2NoZWR1bGVy";
    let log = failed_job_log().into_iter().map(|exchange| {
        let mut exchange: Value = serde_json::from_str(&exchange).unwrap();
        if exchange["response"]["status"] == json!(302) {
            exchange["request"]["url"] = json!(format!("{SCHEDULER}/actions/jobs/91/logs"));
            exchange["response"]["headers"]["location"] = json!(blob);
        } else {
            exchange["request"]["url"] = json!(blob);
        }
        exchange.to_string()
    });
    let mut exchanges = vec![
        get(
            &format!("{SCHEDULER}/actions/runs?branch=main&per_page=50&page=1"),
            json!({ "total_count": 1, "workflow_runs": [failed.clone()] }),
        ),
        get(&format!("{SCHEDULER}/actions/runs/90"), failed),
        get(
            &format!("{SCHEDULER}/actions/runs/90/jobs?filter=latest&per_page=100"),
            json!({ "total_count": 1, "jobs": [
                job(91, 90, "test", "completed", Some("failure"), &[
                    step(1, "Run cargo test", "completed", Some("failure")),
                ]),
            ] }),
        ),
        get(
            &format!("{SCHEDULER}/actions/runs/90/artifacts?per_page=100"),
            json!({ "total_count": 0, "artifacts": [] }),
        ),
        get(
            &format!("{SCHEDULER}/commits/{sha}/check-runs?filter=latest&per_page=100"),
            check_runs,
        ),
        get(
            &format!("{SCHEDULER}/check-runs/91/annotations?per_page=100"),
            json!([
                { "path": "src/tick.rs", "start_line": 7, "end_line": 7,
                  "annotation_level": "failure", "title": null, "message": "tick overflowed" }
            ]),
        ),
    ];
    exchanges.extend(log);
    exchanges
}

#[gpui::test]
fn an_inbox_run_of_a_repository_never_added_opens_here_and_names_it(cx: &mut TestAppContext) {
    let mut failed = crate::inbox::thread("51", "CheckSuite", 0, "ci_activity", true, 20);
    failed["subject"]["title"] = json!("CI workflow run failed for main branch");
    failed["subject"]["url"] = Value::Null;
    // The thread once opened: GitHub lists it read, under a new ETag.
    let mut read = failed.clone();
    read["unread"] = json!(false);
    read["last_read_at"] = json!("2026-12-04T15:20:00Z");
    let runs = [run(30, 5, "completed", Some("failure"))];
    // The list shows ada/widgets' runs while the detail shows run 90: run 30 is never opened.
    let mut exchanges = vec![
        viewer(),
        crate::inbox::listing(None, "W/\"e1\"", &[failed]),
        runs_on_main(&runs),
        runs_on_main(&runs),
        workflows(),
        // Opening the notification marks its thread read.
        json!({
            "request": {
                "method": "PATCH",
                "url": "https://api.github.com/notifications/threads/51"
            },
            "response": { "status": 205 }
        })
        .to_string(),
        // A confirmed write reads the listing it changed again at once (`ScopeSync::write`,
        // `Asked::AfterWrite`), conditionally on the ETag it holds; the listing changed.
        crate::inbox::listing(Some("W/\"e1\""), "W/\"e2\"", &[read]),
        // The account may read octo-org/scheduler, not write to it.
        get(
            SCHEDULER,
            json!({
                "id": 9, "node_id": "R_9", "name": "scheduler", "owner": { "login": "octo-org" },
                "full_name": "octo-org/scheduler",
                "private": false, "fork": false, "archived": false, "default_branch": "main",
                "html_url": "https://github.com/octo-org/scheduler",
                "clone_url": "https://github.com/octo-org/scheduler.git",
                "ssh_url": "git@github.com:octo-org/scheduler.git", "parent": null,
                "permissions": {
                    "admin": false, "maintain": false, "push": false, "triage": false,
                    "pull": true
                }
            }),
        ),
    ];
    exchanges.extend(schedulers_run());
    // The last ten minutes, with the Inbox shown: the runs list of the Actions badge polls every
    // 2 minutes (screens/actions/badge.rs; read at 0 and 2 minutes, then at 4, 6, 8 and 10),
    // and the inbox listing every minute, as its `X-Poll-Interval` says, finding nothing new
    // since the read after the write.
    for _ in 0..4 {
        exchanges.push(runs_on_main(&runs));
    }
    for _ in 0..10 {
        exchanges.push(
            json!({
                "request": {
                    "method": "GET",
                    "url": "https://api.github.com/notifications?all=true&is_done=false&per_page=50",
                    "headers": { "if-none-match": "W/\"e2\"" }
                },
                "response": { "status": 304, "headers": { "x-poll-interval": "60" } }
            })
            .to_string(),
        );
    }
    let (app, transport, cx) = open_app(Some(crate::issues::widgets()), &exchanges, None, cx);
    sign_in(cx);
    cx.run_until_parked();
    let shell = app.shell.clone();
    // A launched app's window is active (the test platform opens windows inactive).
    cx.update(|window, _| window.activate_window());
    press("ctrl-6", cx);
    assert_eq!(
        shell.read_with(cx, |shell, _| shell.screen()),
        Screen::Inbox
    );

    press("enter", cx);
    cx.run_until_parked();
    redraw(cx);
    assert_eq!(cx.opened_url(), None, "nothing left the app");
    assert_eq!(
        shell.read_with(cx, |shell, _| shell.screen()),
        Screen::Actions
    );
    assert_eq!(shown_run(&app, cx), Some((90, Some(RunState::Failure))));
    let detail = detail(&app, cx);
    let scheduler = RemoteRepo {
        host: "github.com".to_owned(),
        owner: "octo-org".to_owned(),
        name: "scheduler".to_owned(),
    };
    assert_eq!(
        detail.read_with(cx, |detail, _| detail.repo().clone()),
        scheduler
    );
    assert!(
        drawn("actions-detail-repository", cx),
        "the header names the repository"
    );
    // The list stays the active repository's, and offers nothing for this run.
    assert_eq!(crate::actions::rows(&app, cx), [30]);
    assert!(!drawn("actions-run-workflow", cx));

    // Its files are not here: an annotation says how to get them instead of opening one.
    let said = |cx: &mut VisualTestContext| -> usize {
        all_notices(cx)
            .iter()
            .filter(|notice| notice.title == "Clone this repository to open files")
            .count()
    };
    assert_eq!(said(cx), 0);
    click("actions-annotation-0", cx);
    // (Other parts of the app may have notices of their own about the test repository.)
    assert_eq!(said(cx), 1);
    assert_eq!(cx.opened_url(), None);

    // It polls like any run while it shows, and stops when the screen is left.
    let run_url = format!("{SCHEDULER}/actions/runs/90");
    let asked = count(&transport, "GET", &run_url);
    shell.update_in(cx, |shell, window, cx| {
        shell.navigate(Screen::Inbox, window, cx);
    });
    wait(Duration::from_secs(600), cx);
    assert_eq!(
        count(&transport, "GET", &run_url),
        asked,
        "a hidden run is not asked for"
    );
}

/// Run controls act on the run as it stands now, whichever attempt is shown: while an
/// earlier attempt is on screen and the latest one runs, "Cancel run" cancels it, and nothing
/// offers to re-run what is running.
#[gpui::test]
fn run_controls_judge_the_latest_attempt_while_an_earlier_one_is_shown(cx: &mut TestAppContext) {
    let mut second = run(32, 5, "in_progress", None);
    second["run_attempt"] = json!(2);
    let run_url = format!("{API}/actions/runs/32");
    let running = || {
        let mut exchanges = running_run("in_progress", None);
        exchanges[0] = get(&run_url, second.clone());
        exchanges
    };
    let mut exchanges = vec![
        runs_on_main(std::slice::from_ref(&second)),
        workflows(),
        repository_access(true),
    ];
    exchanges.extend(running());
    exchanges.push(step_log());
    let attempt = format!("{run_url}/attempts/1");
    exchanges.push(get(&attempt, run(32, 5, "completed", Some("failure"))));
    exchanges.push(get(
        &format!("{attempt}/jobs?per_page=100"),
        json!({ "total_count": 1, "jobs": [
            job(39, 32, "test", "completed", Some("failure"), &[
                step(1, "Set up job", "completed", Some("failure")),
            ]),
        ] }),
    ));
    exchanges.push(text_exchange(
        &format!("{API}/actions/jobs/39/logs"),
        "2026-12-03T14:20:10.0000000Z Current runner version: '2.330.0'\n",
    ));
    exchanges.push(posted("actions/runs/32/cancel", 202));
    // The confirmed cancel refreshes the list and the run.
    exchanges.push(runs_on_main(std::slice::from_ref(&second)));
    exchanges.extend(running());
    let (app, transport, cx) = signed_in(exchanges, cx);
    press("ctrl-5", cx);
    let detail = detail(&app, cx);
    detail.update(cx, |detail, cx| detail.show_attempt(1, cx));
    cx.run_until_parked();
    assert_eq!(shown_run(&app, cx), Some((32, Some(RunState::Failure))));

    cx.dispatch_action(lycoris_app::actions_screen::RerunFailed);
    redraw(cx);
    assert!(
        dialog::<RerunDialog>(&app, cx).is_none(),
        "the run is running"
    );
    cx.dispatch_action(lycoris_app::actions_screen::CancelRun);
    redraw(cx);
    assert_eq!(
        count(&transport, "POST", &format!("{run_url}/cancel")),
        1,
        "the running attempt is cancelled"
    );
}

/// A log that could not be read (GitHub down for a moment, no connection) is asked for again
/// when the user refreshes, and its error goes once it arrives.
#[gpui::test]
fn refreshing_reads_a_log_that_failed_again(cx: &mut TestAppContext) {
    let runs = [run(30, 5, "completed", Some("failure"))];
    let mut exchanges = vec![
        runs_on_main(&runs),
        workflows(),
        repository_access(true),
        exchange(
            json!({ "method": "GET", "url": format!("{API}/actions/jobs/40/logs") }),
            502,
            json!({ "message": "Server Error" }),
        ),
    ];
    exchanges.extend(failed_run());
    // What F5 asks again.
    exchanges.push(runs_on_main(&runs));
    exchanges.push(workflows());
    exchanges.extend(failed_run());
    exchanges.extend(failed_job_log());
    let (app, transport, cx) = signed_in(exchanges, cx);
    transport.allow_unused("which parts of the run a refresh reads again is not checked here");
    press("ctrl-5", cx);
    let detail = detail(&app, cx);
    assert!(drawn("actions-log-error", cx), "the log failed");

    press("f5", cx);
    wait(Duration::from_secs(1), cx);
    let log = detail.read_with(cx, |detail, _| detail.log().clone());
    assert_eq!(log.read_with(cx, |log, _| log.errors().to_vec()), [3]);
    assert!(!drawn("actions-log-error", cx));
}
