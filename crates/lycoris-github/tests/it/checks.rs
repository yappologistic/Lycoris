//! The CI rollup of a commit (two revalidated requests, pagination, statuses), re-running
//! failed jobs, and the checks view's check runs and annotations.

use lycoris_github::{
    AnnotationLevel, ApiError, CheckCounts, CheckOutcome, CheckRollup, Fetched, FromBody, RepoRef,
    RollupState,
};

use crate::support::{assert_finished, client, run};

const GO_GH_SHA: &str = "711d6c84479fdb74cf51ca6b59265bbd16763ef8";

fn go_gh() -> RepoRef {
    RepoRef::new("cli", "go-gh")
}

#[test]
fn rollup_combines_runs_and_revalidates_both_requests() {
    let (client, replay) = client("check_rollup");

    let Fetched::Fresh { value, etag, body } =
        run(client.check_rollup(&go_gh(), GO_GH_SHA, None)).unwrap()
    else {
        panic!("expected a fresh rollup");
    };
    assert_eq!(value.checks.len(), 11);
    assert_eq!(value.state(), Some(RollupState::Success));
    assert_eq!(
        value.counts(),
        CheckCounts {
            success: 11,
            ..CheckCounts::default()
        }
    );
    let lint = &value.checks[1];
    assert_eq!(lint.name, "lint");
    assert_eq!(lint.outcome, CheckOutcome::Success);
    assert_eq!(lint.workflow_run_id, Some(47_232_207_697));
    assert_eq!(
        lint.started_at
            .zip(lint.completed_at)
            .map(|(start, end)| (end - start).num_seconds()),
        Some(11)
    );
    // Code scanning is a check run of another app: it has no workflow run to re-run.
    assert_eq!(value.checks[0].name, "CodeQL");
    assert_eq!(value.checks[0].workflow_run_id, None);
    assert_eq!(value.failed_runs(), Vec::<u64>::new());
    assert_eq!(CheckRollup::from_body(&body).unwrap(), value);

    let etag = etag.expect("a single-page rollup can be revalidated");
    let again = run(client.check_rollup(&go_gh(), GO_GH_SHA, Some(&etag))).unwrap();
    assert_eq!(again, Fetched::NotModified);
    assert_finished(&replay);
}

#[test]
fn a_changed_status_refetches_the_unchanged_runs() {
    let (client, replay) = client("check_rollup_status_changed");
    let old = "W/\"012876fc7a1234f09d3a0bdbbaf857b8136c472e78109b66ed34712d7cb3baba\"\n\
               W/\"b13e31ee380c4f7cdc4571be496112c39defbb9717633299855e203eb4a0a63c\"";
    let Fetched::Fresh { value, etag, .. } =
        run(client.check_rollup(&go_gh(), GO_GH_SHA, Some(old))).unwrap()
    else {
        panic!("the status changed, so the rollup is fresh");
    };
    assert_eq!(value.checks.len(), 11);
    assert_eq!(
        etag.as_deref(),
        Some(
            "W/\"012876fc7a1234f09d3a0bdbbaf857b8136c472e78109b66ed34712d7cb3baba\"\n\
             W/\"0f1e2d3c4b5a69788796a5b4c3d2e1f00f1e2d3c4b5a69788796a5b4c3d2e1f0\""
        )
    );
    assert_finished(&replay);
}

#[test]
fn many_runs_are_read_page_by_page_without_an_etag() {
    let (client, replay) = client("check_rollup_paginated");
    let repo = RepoRef::new("zed-industries", "zed");
    let Fetched::Fresh { value, etag, body } =
        run(client.check_rollup(&repo, "e0c88ef2133859cfe0259df9db2b80570588cda4", None)).unwrap()
    else {
        panic!("expected a fresh rollup");
    };
    let names: Vec<&str> = value
        .checks
        .iter()
        .map(|check| check.name.as_str())
        .collect();
    assert_eq!(
        names,
        [
            "notify-slack",
            "Sync triage queue board",
            "notify-slack",
            "check_wasm",
            "congrats / post-message"
        ]
    );
    assert_eq!(value.counts().neutral, 2, "skipped runs count as neutral");
    assert_eq!(value.state(), Some(RollupState::Success));
    assert_eq!(etag, None);
    assert_eq!(CheckRollup::from_body(&body).unwrap(), value);
    assert_finished(&replay);
}

#[test]
fn commit_statuses_join_the_rollup() {
    let (client, replay) = client("check_rollup_statuses");
    let repo = RepoRef::new("kubernetes", "kubernetes");
    let Fetched::Fresh { value, .. } =
        run(client.check_rollup(&repo, "78ce3f3899029783c7dc060f7a6d81f9b9ce0931", None)).unwrap()
    else {
        panic!("expected a fresh rollup");
    };
    let outcomes: Vec<(&str, CheckOutcome)> = value
        .checks
        .iter()
        .map(|check| (check.name.as_str(), check.outcome))
        .collect();
    assert_eq!(
        outcomes,
        [
            ("EasyCLA", CheckOutcome::Success),
            ("check-dependency-stats", CheckOutcome::Success),
            ("tide", CheckOutcome::Pending),
            ("pull-kubernetes-unit", CheckOutcome::Failure),
            ("pull-kubernetes-e2e-kind", CheckOutcome::Success),
        ]
    );
    assert_eq!(
        value.state(),
        Some(RollupState::Failure),
        "a failure outweighs a pending check"
    );
    assert!(
        value.checks[2]
            .details_url
            .as_deref()
            .unwrap()
            .contains("author%3Aoctocat")
    );
    assert_finished(&replay);
}

#[test]
fn an_unpushed_commit_is_not_found() {
    let (client, replay) = client("check_rollup_unknown_commit");
    let error =
        run(client.check_rollup(&go_gh(), "0000000000000000000000000000000000000001", None))
            .unwrap_err();
    assert!(matches!(error, ApiError::NotFound), "{error:?}");
    assert_finished(&replay);
}

#[test]
fn failed_jobs_are_rerun() {
    let (client, replay) = client("rerun_failed");
    run(client.rerun_failed(&RepoRef::new("octocat", "Hello-World"), 30_433_642)).unwrap();
    assert_eq!(
        replay.requests()[0].route(),
        "POST /repos/{owner}/{repo}/actions/runs/{run_id}/rerun-failed-jobs"
    );
    assert_finished(&replay);
}

#[test]
fn commit_check_runs_carry_ids_apps_and_output() {
    let (api, replay) = client("checks_commit_runs");
    let repo = RepoRef::new("octocat", "Hello-World");
    let Fetched::Fresh { value, etag, .. } =
        run(api.commit_check_runs(&repo, "acb5820ced9479c074f688cc328bf03f341a511d", None))
            .unwrap()
    else {
        panic!("expected a fresh response");
    };
    assert_eq!(etag.as_deref(), Some("W/\"check-runs-acb5820\""));
    let [test, lint, coverage] = value.runs.as_slice() else {
        panic!("expected three check runs, got {:?}", value.runs);
    };
    // An Actions check run is its job: the id is the job id, the run comes from the URL.
    assert_eq!(test.id, 399_444_496);
    assert!(test.is_actions);
    assert_eq!(test.workflow_run_id, Some(30_433_642));
    assert_eq!(test.outcome, CheckOutcome::Failure);
    assert_eq!(test.annotations_count, 2);
    assert_eq!(test.summary, None, "an empty summary is no summary");
    assert_eq!(lint.outcome, CheckOutcome::Success);
    // Another app's check shows its own output and links to its own page.
    assert!(!coverage.is_actions);
    assert_eq!(coverage.workflow_run_id, None);
    assert_eq!(coverage.app_name.as_deref(), Some("Coverage Bot"));
    assert_eq!(coverage.outcome, CheckOutcome::Neutral);
    assert_eq!(coverage.title.as_deref(), Some("Coverage 87.4% (-0.3%)"));
    assert!(
        coverage
            .summary
            .as_deref()
            .is_some_and(|text| text.contains("87.4%"))
    );
    assert!(
        coverage
            .text
            .as_deref()
            .is_some_and(|text| text.contains("src/parser.rs"))
    );
    assert_eq!(
        coverage.details_url.as_deref(),
        Some("https://ci.example.com/octocat/Hello-World/commit/acb5820")
    );
    assert_finished(&replay);
}

#[test]
fn annotations_list_file_lines_and_levels() {
    let (api, replay) = client("checks_annotations");
    let repo = RepoRef::new("octocat", "Hello-World");
    let Fetched::Fresh { value, .. } =
        run(api.check_annotations(&repo, 399_444_496, None)).unwrap()
    else {
        panic!("expected a fresh response");
    };
    let [error, warning] = value.annotations.as_slice() else {
        panic!("expected two annotations, got {:?}", value.annotations);
    };
    assert_eq!(
        (error.path.as_str(), error.start_line, error.level),
        ("src/parser.rs", 42, AnnotationLevel::Failure)
    );
    assert_eq!(error.title.as_deref(), Some("test parser::cache_hits"));
    assert_eq!(error.message, "assertion failed: hits == 2");
    assert_eq!(
        (warning.start_line, warning.end_line, warning.level),
        (7, 9, AnnotationLevel::Warning)
    );
    assert_eq!(warning.title, None);
    assert_finished(&replay);
}

/// A commit whose CI reports through the statuses API alone: each context comes with its
/// outcome (`error` counts as failed), its one-line description with the padding folded, its
/// page and when it was reported, in GitHub's order; and the ETag revalidates it.
#[test]
fn commit_statuses_carry_their_context_description_and_page() {
    const SHA: &str = "78ce3f3899029783c7dc060f7a6d81f9b9ce0931";
    let (api, replay) = client("checks_commit_statuses");
    let repo = RepoRef::new("kubernetes", "kubernetes");
    let Fetched::Fresh { value, etag, .. } = run(api.commit_statuses(&repo, SHA, None)).unwrap()
    else {
        panic!("expected a fresh response");
    };
    let listed: Vec<(&str, CheckOutcome)> = value
        .statuses
        .iter()
        .map(|status| (status.context.as_str(), status.outcome))
        .collect();
    assert_eq!(
        listed,
        [
            ("EasyCLA", CheckOutcome::Success),
            ("check-dependency-stats", CheckOutcome::Success),
            ("tide", CheckOutcome::Pending),
            ("pull-kubernetes-unit", CheckOutcome::Failure),
            ("pull-kubernetes-e2e-kind", CheckOutcome::Success),
        ]
    );
    let unit = &value.statuses[3];
    assert_eq!(unit.id, 60_634_483_141);
    assert_eq!(
        unit.description.as_deref(),
        Some("Job failed. BaseSHA:95543ece9b16e17d866212c9079d7757fee5220e"),
        "the service's padding is folded to single spaces"
    );
    assert_eq!(
        unit.target_url.as_deref(),
        Some(
            "https://prow.k8s.io/view/gs/kubernetes-ci-logs/pr-logs/pull/144662/pull-kubernetes-unit/2128715466703638528"
        )
    );
    assert_eq!(
        unit.updated_at.map(|at| at.to_rfc3339()).as_deref(),
        Some("2026-12-04T05:26:14+00:00")
    );

    let again = run(api.commit_statuses(&repo, SHA, etag.as_deref())).unwrap();
    assert!(matches!(again, Fetched::NotModified), "{again:?}");
    assert_finished(&replay);
}

/// The fields a status can lack: no description, an empty page, no id.
#[test]
fn a_bare_commit_status_has_no_description_and_no_page() {
    let body = br#"{ "state": "pending", "statuses": [
        { "context": "deploy/preview", "state": "error", "description": "   ", "target_url": "" }
    ] }"#;
    let value = lycoris_github::CommitStatuses::from_body(body).unwrap();
    let [status] = value.statuses.as_slice() else {
        panic!("one status, got {:?}", value.statuses);
    };
    assert_eq!(status.context, "deploy/preview");
    assert_eq!(
        status.outcome,
        CheckOutcome::Failure,
        "`error` is a failure"
    );
    assert_eq!(status.description, None, "blank is no description");
    assert_eq!(status.target_url, None, "an empty URL is no page");
    assert_eq!(status.updated_at, None);
}

#[test]
fn more_than_a_hundred_commit_statuses_are_read_page_by_page() {
    const SHA: &str = "78ce3f3899029783c7dc060f7a6d81f9b9ce0931";
    let (api, replay) = client("checks_commit_statuses_paged");
    let repo = RepoRef::new("kubernetes", "kubernetes");
    let Fetched::Fresh { value, etag, body } = run(api.commit_statuses(&repo, SHA, None)).unwrap()
    else {
        panic!("expected a fresh response");
    };
    assert_finished(&replay);
    let contexts: Vec<&str> = value
        .statuses
        .iter()
        .map(|status| status.context.as_str())
        .collect();
    assert_eq!(contexts.len(), 103);
    assert_eq!(contexts[..2], ["ci/001", "ci/002"]);
    assert_eq!(contexts[100..], ["ci/101", "ci/102", "ci/103"]);
    assert_eq!(value.statuses[101].outcome, CheckOutcome::Failure);
    // Several pages cannot be revalidated with one ETag.
    assert_eq!(etag, None);
    // The cached body rebuilds every page's statuses.
    let cached = lycoris_github::CommitStatuses::from_body(&body).unwrap();
    assert_eq!(cached, value);
}

#[test]
fn a_403_on_commit_statuses_is_remembered_for_the_token_and_not_asked_again() {
    const SHA: &str = "78ce3f3899029783c7dc060f7a6d81f9b9ce0931";
    let is_refused = |result: Result<Fetched<lycoris_github::CommitStatuses>, ApiError>| matches!(result, Err(ApiError::Http { status, .. }) if status.as_u16() == 403);
    let repo = RepoRef::new("kubernetes", "kubernetes");
    let (api, replay) = client("checks_commit_statuses_refused");
    assert!(is_refused(run(api.commit_statuses(&repo, SHA, None))));
    // The fixture serves one answer: the later calls, on another commit and through a clone
    // of the client, are answered from memory or fail as unmatched requests.
    assert!(is_refused(run(api.commit_statuses(&repo, "f00d", None))));
    let other_case = RepoRef::new("Kubernetes", "Kubernetes");
    assert!(is_refused(run(api.background().commit_statuses(
        &other_case,
        SHA,
        Some("W/\"x\"")
    ))));
    assert_finished(&replay);

    // A new token is a new client, which asks again.
    let (renewed, replay) = client("checks_commit_statuses_refused");
    assert!(is_refused(run(renewed.commit_statuses(&repo, SHA, None))));
    assert_finished(&replay);
}

#[test]
fn a_403_on_the_statuses_leaves_the_rollup_its_check_runs() {
    let (client, replay) = client("check_rollup_statuses_refused");
    let Fetched::Fresh { value, etag, body } =
        run(client.check_rollup(&go_gh(), GO_GH_SHA, None)).unwrap()
    else {
        panic!("the check runs were readable, so the rollup is fresh");
    };
    assert_eq!(value.checks.len(), 11);
    assert_eq!(value.state(), Some(RollupState::Success));
    assert_eq!(CheckRollup::from_body(&body).unwrap(), value);

    // The refusal is remembered: the next poll revalidates the check runs alone (the fixture
    // has no second status exchange), and the statuses listing answers from the same memory.
    let etag = etag.expect("the check runs fit one page, so the rollup can be revalidated");
    let again = run(client.check_rollup(&go_gh(), GO_GH_SHA, Some(&etag))).unwrap();
    assert_eq!(again, Fetched::NotModified);
    let statuses = run(client.commit_statuses(&go_gh(), GO_GH_SHA, None));
    assert!(
        matches!(&statuses, Err(ApiError::Http { status, .. }) if status.as_u16() == 403),
        "{statuses:?}"
    );
    assert_finished(&replay);
}

#[test]
fn a_rollup_cached_without_statuses_asks_for_them_again_with_a_new_token() {
    // What a rollup read while the statuses were refused returns as its validator: the check
    // runs' ETag and an empty status half.
    let cached = "W/\"012876fc7a1234f09d3a0bdbbaf857b8136c472e78109b66ed34712d7cb3baba\"\n";
    let (client, replay) = client("check_rollup_statuses_allowed_again");
    let Fetched::Fresh { value, etag, .. } =
        run(client.check_rollup(&go_gh(), GO_GH_SHA, Some(cached))).unwrap()
    else {
        panic!("the statuses are readable now, so the rollup is rebuilt");
    };
    assert_eq!(value.checks.len(), 11);
    assert_eq!(
        etag.as_deref(),
        Some(
            "W/\"012876fc7a1234f09d3a0bdbbaf857b8136c472e78109b66ed34712d7cb3baba\"\n\
             W/\"b13e31ee380c4f7cdc4571be496112c39defbb9717633299855e203eb4a0a63c\""
        )
    );
    assert_finished(&replay);
}
