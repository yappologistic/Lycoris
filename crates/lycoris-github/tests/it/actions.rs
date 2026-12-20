//! GitHub Actions over recorded responses: the runs list and its filters, jobs and steps,
//! logs behind their one-minute redirect, artifacts, and the run controls.

use http::header::AUTHORIZATION;
use lycoris_github::{
    ApiError, DeploymentReview, DeploymentReviewer, Fetched, ReplayTransport, RepoRef,
    ReviewVerdict, RunFilter, RunState, RunValidators, RunWrite, StatusFilter,
};

use crate::support::{assert_finished, client, run};

fn hello() -> RepoRef {
    RepoRef::new("octocat", "Hello-World")
}

fn fresh<T>(fetched: Fetched<T>) -> (T, Option<String>) {
    match fetched {
        Fetched::Fresh { value, etag, .. } => (value, etag),
        Fetched::NotModified => panic!("expected a fresh response"),
    }
}

#[test]
fn runs_list_decodes_rows_and_revalidates() {
    let (api, replay) = client("actions_runs");
    let repo = hello();

    let (page, etag) =
        fresh(run(api.workflow_runs(&repo, &RunFilter::default(), 1, None)).unwrap());
    assert_eq!(page.total_count, 4);
    assert!(!page.has_more(1));
    let states: Vec<RunState> = page.runs.iter().map(|run| run.state).collect();
    assert_eq!(
        states,
        [
            RunState::Failure,
            RunState::InProgress,
            RunState::Success,
            RunState::ActionRequired
        ]
    );
    let failed = &page.runs[0];
    assert_eq!(failed.workflow_name, "CI");
    assert_eq!(failed.title, "Fix the flaky retry test");
    assert_eq!(failed.run_number, 1234);
    assert_eq!(failed.branch.as_deref(), Some("main"));
    assert_eq!(failed.event, "push");
    assert_eq!(failed.actor.as_deref(), Some("monalisa"));
    assert_eq!(failed.duration(), Some(chrono::TimeDelta::seconds(192)));
    let pull = &page.runs[1];
    assert_eq!(pull.pull_requests, [418]);
    let fork = &page.runs[3];
    assert_eq!(fork.started_at, None);
    assert_eq!(fork.duration(), None);
    assert_eq!(
        fork.head_repository.as_deref(),
        Some("first-timer/Hello-World")
    );

    // The same page again with the ETag is a free 304.
    let again = run(api.workflow_runs(&repo, &RunFilter::default(), 1, etag.as_deref()));
    assert!(matches!(again, Ok(Fetched::NotModified)));

    // Every filter becomes its documented query parameter (the fixture matches the URL).
    let filter = RunFilter {
        branch: Some("main".to_owned()),
        status: Some(StatusFilter::Failure),
        event: Some("push".to_owned()),
        actor: Some("monalisa".to_owned()),
        ..RunFilter::default()
    };
    let (filtered, _) = fresh(run(api.workflow_runs(&repo, &filter, 1, None)).unwrap());
    assert_eq!(filtered.runs.len(), 1);

    // A workflow filter switches to the workflow's own runs endpoint; later pages count up.
    let nightly = RunFilter {
        workflow: Some(161_336),
        ..RunFilter::default()
    };
    let (second, _) = fresh(run(api.workflow_runs(&repo, &nightly, 2, None)).unwrap());
    assert_eq!(second.runs[0].workflow_name, "Nightly");
    assert!(!second.has_more(2));
    assert!(second.has_more(1));
    assert_finished(&replay);
}

#[test]
fn a_single_run_and_the_workflows() {
    let (api, replay) = client("actions_run");
    let (run_value, etag) = fresh(run(api.workflow_run(&hello(), 30_433_642, None)).unwrap());
    assert_eq!(run_value.id, 30_433_642);
    assert_eq!(etag.as_deref(), Some("\"run-30433642\""));
    assert_finished(&replay);

    let (api, replay) = client("actions_workflows");
    let (workflows, _) = fresh(run(api.workflows(&hello(), None)).unwrap());
    let names: Vec<(&str, bool)> = workflows
        .iter()
        .map(|workflow| (workflow.name.as_str(), workflow.active))
        .collect();
    // A workflow without a name is called by its file, as on GitHub.
    assert_eq!(
        names,
        [
            ("CI", true),
            ("Nightly", true),
            (".github/workflows/old.yml", false)
        ]
    );
    assert_finished(&replay);
}

#[test]
fn jobs_poll_until_every_job_is_terminal() {
    let (api, replay) = client("actions_run_jobs");
    let repo = hello();

    let (running, etag) = fresh(run(api.run_jobs(&repo, 30_433_650, None)).unwrap());
    assert!(!running.all_terminal());
    let test = &running.jobs[0];
    assert_eq!(test.name, "test");
    assert_eq!(test.state, RunState::InProgress);
    assert_eq!(test.attempt, 1);
    let step_states: Vec<(u32, RunState)> = test
        .steps
        .iter()
        .map(|step| (step.number, step.state))
        .collect();
    assert_eq!(
        step_states,
        [
            (1, RunState::Success),
            (2, RunState::Success),
            (3, RunState::InProgress),
            (4, RunState::Queued),
            (5, RunState::Queued)
        ]
    );
    assert_eq!(running.jobs[2].state, RunState::Queued);
    assert_eq!(running.jobs[2].runner_name, None);

    let unchanged = run(api.run_jobs(&repo, 30_433_650, etag.as_deref())).unwrap();
    assert_eq!(unchanged, Fetched::NotModified);

    let (finished, _) = fresh(run(api.run_jobs(&repo, 30_433_650, etag.as_deref())).unwrap());
    assert!(finished.all_terminal());
    assert_eq!(finished.jobs[0].state, RunState::Failure);
    assert_eq!(finished.jobs[0].steps[2].state, RunState::Failure);
    assert_eq!(finished.jobs[2].state, RunState::Skipped);
    assert_finished(&replay);
}

#[test]
fn job_log_follows_the_redirect_without_the_token() {
    let (api, replay) = client("actions_job_log");
    let log = run(api.job_log(&hello(), 399_444_496)).unwrap();
    let text = std::str::from_utf8(&log).unwrap();
    assert!(text.starts_with('\u{feff}'), "the byte-order mark is kept");
    assert!(text.contains("##[error]Process completed with exit code 101."));

    let requests = replay.requests();
    assert_eq!(requests.len(), 2);
    assert!(requests[0].headers().contains_key(AUTHORIZATION));
    assert_eq!(
        requests[1].url().host_str(),
        Some("productionresultssa3.blob.core.windows.net")
    );
    assert!(
        !requests[1].headers().contains_key(AUTHORIZATION),
        "the token never goes to the blob host"
    );
    assert!(!requests[1].headers().contains_key("x-github-api-version"));
    assert_finished(&replay);
}

#[test]
fn a_running_jobs_log_is_not_found() {
    let (api, replay) = client("actions_job_log_running");
    let result = run(api.job_log(&hello(), 399_444_496));
    assert!(matches!(result, Err(ApiError::NotFound)), "{result:?}");
    assert_finished(&replay);
}

#[test]
fn finished_steps_of_a_running_job_have_logs() {
    let (api, replay) = client("actions_step_log_running_job");
    let step = run(api.step_log(&hello(), 399_444_496, 2)).unwrap();
    assert!(std::str::from_utf8(&step).unwrap().contains("Checked out"));
    let running = run(api.step_log(&hello(), 399_444_496, 3));
    assert!(matches!(running, Err(ApiError::NotFound)), "{running:?}");
    assert!(!replay.requests()[1].headers().contains_key(AUTHORIZATION));
    assert_finished(&replay);
}

#[test]
fn artifacts_list_with_expiry_and_github_links() {
    let (api, replay) = client("actions_artifacts");
    let (artifacts, _) = fresh(run(api.run_artifacts(&hello(), 30_433_642, None)).unwrap());
    let rows: Vec<(&str, u64, bool)> = artifacts
        .artifacts
        .iter()
        .map(|artifact| {
            (
                artifact.name.as_str(),
                artifact.size_in_bytes,
                artifact.expired,
            )
        })
        .collect();
    assert_eq!(
        rows,
        [
            ("coverage-report", 556_032, false),
            ("binaries", 48_234_496, true)
        ]
    );
    assert_finished(&replay);

    let (api, replay) = client("actions_run");
    let (run_value, _) = fresh(run(api.workflow_run(&hello(), 30_433_642, None)).unwrap());
    assert_eq!(
        run_value.artifact_url(&artifacts.artifacts[0]),
        "https://github.com/octocat/Hello-World/actions/runs/30433642/artifacts/11"
    );
    assert_finished(&replay);
}

/// The JSON body of a recorded request.
fn sent_body(request: &lycoris_github::Request) -> serde_json::Value {
    serde_json::from_slice(request.body_bytes()).unwrap()
}

#[test]
fn reruns_send_the_debug_choice() {
    // Each fixture holds the path the docs specify; the body is compared whole, since replay
    // matches bodies as a subset and an extra key (`enable_debugger`, which only some
    // endpoints accept) would pass it.
    let repo = hello();
    for (fixture, debug_logging, write) in [
        (
            "actions_rerun",
            false,
            RunWrite::RerunAll {
                run_id: 30_433_642,
                debug_logging: false,
            },
        ),
        (
            "actions_rerun_failed",
            true,
            RunWrite::RerunFailed {
                run_id: 30_433_642,
                debug_logging: true,
            },
        ),
        (
            "actions_rerun_job",
            true,
            RunWrite::RerunJob {
                job_id: 399_444_496,
                debug_logging: true,
            },
        ),
    ] {
        let (api, replay) = client(fixture);
        run(api.write(&write.request(&repo))).unwrap();
        let requests = replay.requests();
        assert_eq!(requests.len(), 1, "{fixture}");
        assert_eq!(
            sent_body(&requests[0]),
            serde_json::json!({ "enable_debug_logging": debug_logging }),
            "{fixture}"
        );
        assert_finished(&replay);
    }
}

#[test]
fn cancelling_a_finished_run_is_refused_as_a_conflict() {
    let (api, replay) = client("actions_cancel");
    let cancel = RunWrite::Cancel { run_id: 30_433_650 }.request(&hello());
    run(api.write(&cancel)).unwrap();
    assert!(
        replay.requests()[0].body_bytes().is_empty(),
        "the docs give cancel no body"
    );
    match run(api.write(&cancel)) {
        Err(ApiError::Http { status, .. }) => assert_eq!(status, http::StatusCode::CONFLICT),
        other => panic!("expected a 409, got {other:?}"),
    }
    assert_finished(&replay);
}

#[test]
fn approve_sends_one_request() {
    let (api, replay) = client("actions_approve");
    run(api.write(&RunWrite::Approve { run_id: 30_433_670 }.request(&hello()))).unwrap();
    let requests = replay.requests();
    assert_eq!(requests.len(), 1);
    assert!(
        requests[0].body_bytes().is_empty(),
        "the docs give approve no body"
    );
    assert_finished(&replay);
}

/// A run whose jobs span two pages, polled three times: first read, nothing changed, then a
/// job on the second page finished. Bodies come from the recorded `actions_run` and
/// `actions_run_jobs` fixtures, one job per page; `total_count` sits on every page as GitHub
/// sends it.
fn two_page_run() -> ReplayTransport {
    let recorded = |text: &str| -> serde_json::Value { serde_json::from_str(text).unwrap() };
    let run_fixture = recorded(include_str!("../fixtures/actions_run.json"));
    let jobs_fixture = recorded(include_str!("../fixtures/actions_run_jobs.json"));
    let run_body = run_fixture["exchanges"][0]["response"]["body"].clone();
    let running = jobs_fixture["exchanges"][0]["response"]["body"]["jobs"].clone();
    let finished = jobs_fixture["exchanges"][2]["response"]["body"]["jobs"].clone();
    let page = |job: &serde_json::Value| serde_json::json!({ "total_count": 2, "jobs": [job] });

    let base = "https://api.github.com/repos/octocat/Hello-World/actions/runs/30433650";
    let run_url = base.to_owned();
    let first = format!("{base}/jobs?filter=latest&per_page=100");
    let second = format!("{base}/jobs?filter=latest&per_page=100&page=2");
    let link = format!("<{second}>; rel=\"next\"");
    let exchange = |url: &str,
                    validator: Option<&str>,
                    status: u16,
                    etag: &str,
                    body: Option<serde_json::Value>,
                    link: Option<&str>| {
        let mut request = serde_json::json!({ "method": "GET", "url": url });
        if let Some(validator) = validator {
            request["headers"] = serde_json::json!({ "if-none-match": validator });
        }
        let mut response = serde_json::json!({ "status": status, "headers": { "etag": etag } });
        if let Some(link) = link {
            response["headers"]["link"] = serde_json::Value::from(link);
        }
        if let Some(body) = body {
            response["body"] = body;
        }
        serde_json::json!({ "request": request, "response": response })
    };
    let scenario = serde_json::json!({ "exchanges": [
        // First read: the run and both pages.
        exchange(&run_url, None, 200, "\"run-1\"", Some(run_body.clone()), None),
        exchange(&first, None, 200, "\"p1-1\"", Some(page(&running[0])), Some(&link)),
        exchange(&second, None, 200, "\"p2-1\"", Some(page(&running[2])), None),
        // Nothing changed: three free 304s.
        exchange(&run_url, Some("\"run-1\""), 304, "\"run-1\"", None, None),
        exchange(&first, Some("\"p1-1\""), 304, "\"p1-1\"", None, None),
        exchange(&second, Some("\"p2-1\""), 304, "\"p2-1\"", None, None),
        // The job on page 2 finished: page 2 answers, page 1 is read again for its body, and
        // the run (a 304) is read again so the result is whole.
        exchange(&run_url, Some("\"run-1\""), 304, "\"run-1\"", None, None),
        exchange(&first, Some("\"p1-1\""), 304, "\"p1-1\"", None, None),
        exchange(&second, Some("\"p2-1\""), 200, "\"p2-2\"", Some(page(&finished[2])), None),
        exchange(&first, None, 200, "\"p1-1\"", Some(page(&running[0])), Some(&link)),
        exchange(&run_url, None, 200, "\"run-1\"", Some(run_body), None),
    ]});
    ReplayTransport::from_json(&scenario.to_string()).unwrap()
}

#[test]
fn a_run_with_several_pages_of_jobs_revalidates_every_page() {
    let replay = std::sync::Arc::new(two_page_run());
    let api = lycoris_github::Client::new(
        lycoris_github::Host::new("github.com").unwrap(),
        lycoris_github::Secret::new("gho_TESTtoken".to_owned()),
        replay.clone(),
    );
    let repo = hello();

    let (_, jobs, validators) =
        run(api.run_with_jobs(&repo, 30_433_650, &RunValidators::default()))
            .unwrap()
            .expect("a first read is fresh");
    assert_eq!(jobs.jobs.len(), 2, "both pages");
    assert!(validators.jobs.is_some(), "a validator covers both pages");

    // Unchanged: one conditional request per page and the run, all 304 (free), no body read.
    let unchanged = run(api.run_with_jobs(&repo, 30_433_650, &validators)).unwrap();
    assert!(unchanged.is_none());
    let polled = &replay.requests()[3..6];
    assert!(
        polled
            .iter()
            .all(|request| request.headers().contains_key("if-none-match")),
        "every page is revalidated, none fetched in full"
    );

    let (_, jobs, _) = run(api.run_with_jobs(&repo, 30_433_650, &validators))
        .unwrap()
        .expect("a job changed");
    assert_eq!(jobs.jobs[1].state, RunState::Skipped, "page 2's new state");
    assert_eq!(jobs.jobs[0].state, RunState::InProgress, "page 1 as it was");
    assert_finished(&replay);
}

/// The run and its jobs are independent URLs, so they are in flight
/// together; only the jobs' second page waits for the first page's `Link`.
#[test]
fn the_run_and_its_jobs_are_asked_together() {
    let replay = std::sync::Arc::new(two_page_run());
    replay
        .allow_unused("reuses two_page_run's 3-poll fixture to assert wave concurrency on poll 1");
    let (api, held) = crate::support::Held::over(replay);
    let repo = hello();
    let validators = RunValidators::default();
    let (answer, waves) = held.waves(api.run_with_jobs(&repo, 30_433_650, &validators), |_| {});
    let (_, jobs, _) = answer.unwrap().expect("a first read is fresh");
    assert_eq!(jobs.jobs.len(), 2);
    assert_eq!(
        waves,
        [
            vec![
                "/repos/octocat/Hello-World/actions/runs/30433650",
                "/repos/octocat/Hello-World/actions/runs/30433650/jobs"
            ],
            vec!["/repos/octocat/Hello-World/actions/runs/30433650/jobs"]
        ]
    );
}

/// An earlier attempt of a re-run run, with the jobs it had then.
#[test]
fn an_earlier_attempt_and_its_jobs() {
    let (api, replay) = client("actions_attempts");
    let attempt = run(api.run_attempt(&hello(), 30_433_650, 1)).unwrap();
    assert_eq!(attempt.attempt, 1);
    assert_eq!(attempt.state, RunState::Failure);
    assert_eq!(attempt.workflow_path, ".github/workflows/ci.yml");
    assert_eq!(
        attempt.workflow_file_url().as_deref(),
        Some(
            "https://github.com/octocat/Hello-World/blob/acb5820ced9479c074f688cc328bf03f341a511d/.github/workflows/ci.yml"
        )
    );
    let jobs = run(api.attempt_jobs(&hello(), 30_433_650, 1)).unwrap();
    let states: Vec<(&str, RunState)> = jobs
        .jobs
        .iter()
        .map(|job| (job.name.as_str(), job.state))
        .collect();
    assert_eq!(
        states,
        [
            ("test", RunState::Failure),
            ("lint", RunState::Success),
            ("deploy", RunState::Skipped)
        ]
    );
    assert_finished(&replay);
}

#[test]
fn force_cancel_sends_one_empty_post_and_a_finished_run_is_a_conflict() {
    let (api, replay) = client("actions_force_cancel");
    let write = RunWrite::ForceCancel { run_id: 30_433_650 };
    assert_eq!(write.label(), "Force cancel workflow run");
    run(api.write(&write.request(&hello()))).unwrap();
    let again = run(api.write(&write.request(&hello())));
    assert!(
        matches!(&again, Err(ApiError::Http { status, .. }) if *status == http::StatusCode::CONFLICT),
        "{again:?}"
    );
    let requests = replay.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].method(), http::Method::POST);
    assert!(requests[0].body_bytes().is_empty(), "no body");
    assert_finished(&replay);
}

/// The environments a run waits on, and reviews with their exact bodies.
#[test]
fn pending_deployments_and_their_reviews() {
    let (api, replay) = client("actions_pending_deployments");
    let pending = run(api.pending_deployments(&hello(), 30_433_660)).unwrap();
    let rows: Vec<(&str, u64, bool, u32)> = pending
        .iter()
        .map(|pending| {
            (
                pending.environment.as_str(),
                pending.environment_id,
                pending.current_user_can_approve,
                pending.wait_timer_minutes,
            )
        })
        .collect();
    assert_eq!(
        rows,
        [
            ("staging", 161_088_068, true, 30),
            ("production", 161_088_070, true, 0),
            ("audit", 161_088_075, false, 0)
        ]
    );
    assert_eq!(
        pending[0].reviewers,
        [
            DeploymentReviewer::User("octocat".to_owned()),
            DeploymentReviewer::Team("Justice League".to_owned())
        ]
    );
    assert_eq!(
        pending[0].timer_ends_at().map(|at| at.to_rfc3339()),
        Some("2026-12-04T06:51:00+00:00".to_owned())
    );
    assert_eq!(pending[1].timer_ends_at(), None);

    let approve = DeploymentReview {
        run_id: 30_433_660,
        environment_ids: vec![161_088_068, 161_088_070],
        verdict: ReviewVerdict::Approved,
        comment: "Ship it!".to_owned(),
    };
    assert_eq!(approve.label(), "Approve deployment");
    run(api.write(&approve.request(&hello()))).unwrap();
    let reject = DeploymentReview {
        run_id: 30_433_660,
        environment_ids: vec![161_088_068],
        verdict: ReviewVerdict::Rejected,
        comment: String::new(),
    };
    assert_eq!(reject.label(), "Reject deployment");
    run(api.write(&reject.request(&hello()))).unwrap();
    let not_mine = DeploymentReview {
        run_id: 30_433_660,
        environment_ids: vec![161_088_075],
        verdict: ReviewVerdict::Approved,
        comment: String::new(),
    };
    let refused = run(api.write(&not_mine.request(&hello())));
    assert!(
        matches!(refused, Err(ApiError::Validation { .. })),
        "{refused:?}"
    );

    let requests = replay.requests();
    // Exact bodies: the three documented keys, the comment sent even when empty.
    assert_eq!(
        sent_body(&requests[1]),
        serde_json::json!({
            "environment_ids": [161_088_068, 161_088_070],
            "state": "approved",
            "comment": "Ship it!"
        })
    );
    assert_eq!(
        sent_body(&requests[2]),
        serde_json::json!({
            "environment_ids": [161_088_068],
            "state": "rejected",
            "comment": ""
        })
    );
    assert_finished(&replay);
}
