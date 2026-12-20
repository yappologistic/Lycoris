//! Actions in the state layer beyond lists and logs: a waiting run's environments are read
//! with the run and never by a poll that found nothing new; a review leaves the
//! reviewed environments at once and a refusal brings them back; an earlier attempt is two
//! requests on demand; and a workflow's `workflow_dispatch` trigger is read once per
//! workflow and default-branch head and answered from memory afterwards.
//!
//! Deployments, attempts and dispatches are `lycoris-github`'s `actions_pending_deployments`,
//! `actions_attempts` and `actions_dispatch` fixtures; the waiting run around them is
//! hand-written in the shape of `actions_run` and `actions_run_jobs`. Repositories are
//! fictional.

use std::sync::Arc;

use gpui::{AppContext as _, Entity, TestAppContext};
use lycoris_git::RemoteRepo;
use lycoris_github::{
    DeploymentReview, DispatchTrigger, Host, ReplayTransport, ReviewVerdict, RunState, Secret,
    WorkflowDispatch,
};
use lycoris_state::{
    ActionsReadError, Capabilities, DispatchFormKey, GitHubContext, GitHubWrites, RunDetailScope,
    ScopeSync, WindowActivity, WriteError, cached_dispatch_trigger, clear_github_memory,
    load_dispatch_trigger, load_run_attempt, submit_deployment_review, submit_workflow_dispatch,
};
use lycoris_store::{AccountKey, CacheDb, DataDb, MemoryStore};
use serde_json::{Value, json};

use crate::support::{FakeGh, advance, replay, session, temp_paths, viewer_exchange};

const TOKEN: &str = "ghp_FAKEactionstoken";
const API: &str = "https://api.github.com/repos/octocat/Hello-World";
/// The waiting run of the `actions_pending_deployments` fixture.
const RUN: u64 = 30_433_660;
const STAGING: u64 = 161_088_068;
const PRODUCTION: u64 = 161_088_070;
const AUDIT: u64 = 161_088_075;

struct Fixture {
    context: GitHubContext,
    replay: Arc<ReplayTransport>,
    account: AccountKey,
    _root: tempfile::TempDir,
}

impl Fixture {
    fn new(exchanges: Vec<Value>, cx: &mut TestAppContext) -> Fixture {
        let mut all = vec![viewer_exchange(TOKEN, "octocat")];
        all.extend(exchanges);
        let replay = replay(Value::Array(all));
        let (_, session) = session(
            cx,
            Arc::new(MemoryStore::new()),
            replay.clone(),
            Arc::new(FakeGh::default()),
        );
        let task = session.update(cx, |session, cx| {
            session.sign_in_with_token(
                Host::new("github.com").unwrap(),
                Secret::new(TOKEN.to_owned()),
                cx,
            )
        });
        cx.run_until_parked();
        cx.foreground_executor().block_test(task).unwrap();
        let account = session.read_with(cx, |session, _| {
            session.account_for_host("github.com").unwrap().key.clone()
        });
        let (root, paths) = temp_paths();
        let data = Arc::new(DataDb::open(&paths).unwrap());
        let context = GitHubContext {
            session: session.clone(),
            cache: Arc::new(CacheDb::open(&paths).unwrap()),
            writes: cx.new(|_| GitHubWrites::new(session.clone(), data)),
            activity: cx.new(|_| WindowActivity::new()),
            capabilities: cx.new(|_| Capabilities::new()),
        };
        Fixture {
            context,
            replay,
            account,
            _root: root,
        }
    }

    /// The detail of the waiting run, shown.
    fn show_run(&self, cx: &mut TestAppContext) -> Entity<ScopeSync<RunDetailScope>> {
        let context = self.context.clone();
        let scope = RunDetailScope {
            repo: repo(),
            run_id: RUN,
        };
        let sync = cx.new(|cx| ScopeSync::new(scope, context, cx));
        cx.run_until_parked();
        sync.update(cx, |sync, cx| sync.set_shown(true, cx));
        cx.run_until_parked();
        sync
    }

    /// How many requests asked for the run's pending deployments (`GET`).
    fn pending_reads(&self) -> usize {
        self.replay
            .requests()
            .iter()
            .filter(|request| {
                request.method() == "GET" && request.url().path().ends_with("/pending_deployments")
            })
            .count()
    }

    fn assert_finished(&self) {
        assert_eq!(self.replay.unmatched(), Vec::<String>::new());
        assert_eq!(self.replay.unused(), Vec::<String>::new());
    }
}

fn repo() -> RemoteRepo {
    RemoteRepo {
        host: "github.com".to_owned(),
        owner: "octocat".to_owned(),
        name: "Hello-World".to_owned(),
    }
}

/// The exchanges of one of `lycoris-github`'s fixtures.
fn fixture(text: &str) -> Vec<Value> {
    let fixture: Value = serde_json::from_str(text).unwrap();
    fixture["exchanges"].as_array().unwrap().clone()
}

fn deployments() -> Vec<Value> {
    fixture(include_str!(
        "../../../lycoris-github/tests/fixtures/actions_pending_deployments.json"
    ))
}

fn dispatches() -> Vec<Value> {
    fixture(include_str!(
        "../../../lycoris-github/tests/fixtures/actions_dispatch.json"
    ))
}

/// `GET url`, sent with `if_none_match` when given, answered `status` with `etag` and `body`.
fn get(url: &str, if_none_match: Option<&str>, status: u16, etag: &str, body: Value) -> Value {
    let mut request = json!({ "method": "GET", "url": url });
    if let Some(etag) = if_none_match {
        request["headers"] = json!({ "if-none-match": etag });
    }
    let mut response = json!({ "status": status, "headers": { "etag": etag } });
    if status == 200 {
        response["body"] = body;
    }
    json!({ "request": request, "response": response })
}

/// The Deploy run in `status`.
fn run(status: &str) -> Value {
    json!({
        "id": RUN,
        "workflow_id": 161_337,
        "name": "Deploy",
        "path": ".github/workflows/deploy.yml",
        "display_title": "Release 2.4",
        "run_number": 88,
        "run_attempt": 1,
        "event": "push",
        "status": status,
        "conclusion": null,
        "head_branch": "main",
        "head_sha": "acb5820ced9479c074f688cc328bf03f341a511d",
        "actor": { "login": "monalisa" },
        "created_at": "2026-12-04T06:20:00Z",
        "run_started_at": "2026-12-04T06:20:00Z",
        "updated_at": "2026-12-04T06:21:00Z",
        "html_url": format!("https://github.com/octocat/Hello-World/actions/runs/{RUN}"),
        "pull_requests": [],
        "head_repository": { "full_name": "octocat/Hello-World" }
    })
}

/// The run's one job, `deploy`, in `status`.
fn jobs(status: &str) -> Value {
    json!({ "total_count": 1, "jobs": [{
        "id": 399_444_600_u64,
        "run_id": RUN,
        "run_attempt": 1,
        "name": "deploy",
        "status": status,
        "conclusion": null,
        "started_at": "2026-12-04T06:20:10Z",
        "completed_at": null,
        "html_url": null,
        "runner_name": null,
        "steps": []
    }] })
}

fn run_url() -> String {
    format!("{API}/actions/runs/{RUN}")
}

fn jobs_url() -> String {
    format!("{API}/actions/runs/{RUN}/jobs?filter=latest&per_page=100")
}

/// The first read of the waiting run: the run and its jobs, then its environments.
fn waiting_run() -> Vec<Value> {
    vec![
        get(&run_url(), None, 200, "\"run-1\"", run("waiting")),
        get(&jobs_url(), None, 200, "\"jobs-1\"", jobs("waiting")),
        deployments()[0].clone(),
    ]
}

/// One poll that finds nothing new: two 304s.
fn unchanged_poll() -> Vec<Value> {
    vec![
        get(&run_url(), Some("\"run-1\""), 304, "\"run-1\"", Value::Null),
        get(
            &jobs_url(),
            Some("\"jobs-1\""),
            304,
            "\"jobs-1\"",
            Value::Null,
        ),
    ]
}

/// One poll that finds the run going on: no longer waiting.
fn started_poll() -> Vec<Value> {
    vec![
        get(
            &run_url(),
            Some("\"run-1\""),
            200,
            "\"run-2\"",
            run("in_progress"),
        ),
        get(
            &jobs_url(),
            Some("\"jobs-1\""),
            200,
            "\"jobs-2\"",
            jobs("in_progress"),
        ),
    ]
}

fn waiting_ids(sync: &Entity<ScopeSync<RunDetailScope>>, cx: &mut TestAppContext) -> Vec<u64> {
    sync.read_with(cx, |sync, _| {
        sync.value()
            .unwrap()
            .pending_deployments
            .iter()
            .map(|pending| pending.environment_id)
            .collect()
    })
}

#[gpui::test]
fn a_waiting_runs_environments_are_read_with_the_run_and_not_by_every_poll(
    cx: &mut TestAppContext,
) {
    let mut exchanges = waiting_run();
    exchanges.extend(unchanged_poll());
    exchanges.extend(unchanged_poll());
    exchanges.extend(unchanged_poll());
    exchanges.extend(started_poll());
    let fixture = Fixture::new(exchanges, cx);
    let sync = fixture.show_run(cx);

    sync.read_with(cx, |sync, _| {
        let detail = sync.value().unwrap();
        assert_eq!(detail.run.state, RunState::Waiting);
        let names: Vec<&str> = detail
            .pending_deployments
            .iter()
            .map(|pending| pending.environment.as_str())
            .collect();
        assert_eq!(names, ["staging", "production", "audit"]);
    });
    assert_eq!(fixture.pending_reads(), 1);

    // Fifteen seconds of waiting: three polls, six free 304s, and the environments stay.
    advance(cx, 15_000);
    assert_eq!(fixture.replay.requests().len() - 1, 3 + 6);
    assert_eq!(
        fixture.pending_reads(),
        1,
        "a poll that found nothing new reads no environments"
    );
    assert_eq!(waiting_ids(&sync, cx), [STAGING, PRODUCTION, AUDIT]);

    // The run goes on: it waits on nothing, and nothing is asked about environments.
    advance(cx, 5_000);
    sync.read_with(cx, |sync, _| {
        let detail = sync.value().unwrap();
        assert_eq!(detail.run.state, RunState::InProgress);
        assert_eq!(detail.pending_deployments, []);
        assert!(sync.problem().is_none());
    });
    assert_eq!(fixture.pending_reads(), 1);
    sync.update(cx, |sync, cx| sync.set_shown(false, cx));
    fixture.assert_finished();
}

#[gpui::test]
fn an_approval_removes_the_environments_at_once_and_sends_the_exact_body(cx: &mut TestAppContext) {
    let mut exchanges = waiting_run();
    exchanges.push(deployments()[1].clone());
    exchanges.extend(started_poll());
    let fixture = Fixture::new(exchanges, cx);
    let sync = fixture.show_run(cx);

    let review = DeploymentReview {
        run_id: RUN,
        environment_ids: vec![STAGING, PRODUCTION],
        verdict: ReviewVerdict::Approved,
        comment: "Ship it!".to_owned(),
    };
    let account = fixture.account.clone();
    let sent = sync.update(cx, |sync, cx| {
        submit_deployment_review(sync, account, review, &[], cx)
    });
    assert_eq!(
        waiting_ids(&sync, cx),
        [AUDIT],
        "shown before anything is sent"
    );
    cx.run_until_parked();
    cx.foreground_executor().block_test(sent).unwrap();

    let request = fixture
        .replay
        .requests()
        .into_iter()
        .find(|request| request.method() == "POST")
        .unwrap();
    assert_eq!(
        request.url().path(),
        format!("/repos/octocat/Hello-World/actions/runs/{RUN}/pending_deployments")
    );
    assert_eq!(
        serde_json::from_slice::<Value>(request.body_bytes()).unwrap(),
        json!({
            "environment_ids": [STAGING, PRODUCTION],
            "state": "approved",
            "comment": "Ship it!"
        })
    );
    // GitHub confirmed: the run is read again and goes on.
    sync.read_with(cx, |sync, _| {
        assert_eq!(sync.value().unwrap().run.state, RunState::InProgress);
    });
    sync.update(cx, |sync, cx| sync.set_shown(false, cx));
    fixture.assert_finished();
}

#[gpui::test]
fn a_refused_review_brings_the_environments_back(cx: &mut TestAppContext) {
    let mut exchanges = waiting_run();
    exchanges.push(deployments()[3].clone());
    let fixture = Fixture::new(exchanges, cx);
    let sync = fixture.show_run(cx);

    let review = DeploymentReview {
        run_id: RUN,
        environment_ids: vec![AUDIT],
        verdict: ReviewVerdict::Approved,
        comment: String::new(),
    };
    let account = fixture.account.clone();
    let sent = sync.update(cx, |sync, cx| {
        submit_deployment_review(sync, account, review, &[], cx)
    });
    assert_eq!(waiting_ids(&sync, cx), [STAGING, PRODUCTION]);
    cx.run_until_parked();
    let refused = cx.foreground_executor().block_test(sent);

    assert!(
        matches!(refused, Err(WriteError::Refused(_))),
        "{refused:?}"
    );
    assert_eq!(
        waiting_ids(&sync, cx),
        [STAGING, PRODUCTION, AUDIT],
        "rolled back"
    );
    sync.update(cx, |sync, cx| sync.set_shown(false, cx));
    fixture.assert_finished();
}

#[gpui::test]
fn a_rejection_sends_an_empty_comment(cx: &mut TestAppContext) {
    let mut exchanges = waiting_run();
    exchanges.push(deployments()[2].clone());
    exchanges.extend(unchanged_poll());
    let fixture = Fixture::new(exchanges, cx);
    let sync = fixture.show_run(cx);

    let review = DeploymentReview {
        run_id: RUN,
        environment_ids: vec![STAGING],
        verdict: ReviewVerdict::Rejected,
        comment: String::new(),
    };
    let account = fixture.account.clone();
    let sent = sync.update(cx, |sync, cx| {
        submit_deployment_review(sync, account, review, &[], cx)
    });
    cx.run_until_parked();
    cx.foreground_executor().block_test(sent).unwrap();

    let request = fixture
        .replay
        .requests()
        .into_iter()
        .find(|request| request.method() == "POST")
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(request.body_bytes()).unwrap(),
        json!({ "environment_ids": [STAGING], "state": "rejected", "comment": "" })
    );
    sync.update(cx, |sync, cx| sync.set_shown(false, cx));
    fixture.assert_finished();
}

#[gpui::test]
fn an_earlier_attempt_is_two_requests_on_demand(cx: &mut TestAppContext) {
    let fixture = Fixture::new(
        fixture(include_str!(
            "../../../lycoris-github/tests/fixtures/actions_attempts.json"
        )),
        cx,
    );
    assert_eq!(fixture.replay.requests().len(), 1, "nothing until asked");

    let task = cx.update(|cx| load_run_attempt(&fixture.context, &repo(), 30_433_650, 1, cx));
    cx.run_until_parked();
    let attempt = cx.foreground_executor().block_test(task).unwrap();

    assert_eq!(attempt.run.attempt, 1);
    let jobs: Vec<(&str, RunState)> = attempt
        .jobs
        .iter()
        .map(|job| (job.name.as_str(), job.state))
        .collect();
    assert_eq!(
        jobs,
        [
            ("test", RunState::Failure),
            ("lint", RunState::Success),
            ("deploy", RunState::Skipped)
        ]
    );
    assert_eq!(fixture.replay.requests().len() - 1, 2);
    fixture.assert_finished();
}

fn deploy_form(head: Option<&str>) -> DispatchFormKey {
    DispatchFormKey {
        repo: repo(),
        path: ".github/workflows/deploy.yml".to_owned(),
        head: head.map(str::to_owned),
    }
}

fn load_trigger(
    fixture: &Fixture,
    key: DispatchFormKey,
    cx: &mut TestAppContext,
) -> Result<Arc<DispatchTrigger>, ActionsReadError> {
    let task = cx.update(|cx| load_dispatch_trigger(&fixture.context, key, cx));
    cx.run_until_parked();
    cx.foreground_executor().block_test(task)
}

#[gpui::test]
fn a_workflow_file_is_read_once_per_default_branch_head(cx: &mut TestAppContext) {
    let file = dispatches()[0].clone();
    let fixture = Fixture::new(vec![file.clone(), file.clone(), file], cx);
    let at_first = deploy_form(Some("acb5820"));
    assert!(cx.update(|cx| cached_dispatch_trigger(&at_first, cx).is_none()));

    // Two forms asking at once share one read.
    let (first, second) = cx.update(|cx| {
        (
            load_dispatch_trigger(&fixture.context, at_first.clone(), cx),
            load_dispatch_trigger(&fixture.context, at_first.clone(), cx),
        )
    });
    cx.run_until_parked();
    let first = cx.foreground_executor().block_test(first).unwrap();
    let second = cx.foreground_executor().block_test(second).unwrap();
    assert!(Arc::ptr_eq(&first, &second));
    let DispatchTrigger::Inputs(inputs) = &*first else {
        panic!("{first:?}");
    };
    let names: Vec<&str> = inputs.iter().map(|input| input.name.as_str()).collect();
    assert_eq!(names, ["logLevel", "print_tags", "tags", "environment"]);
    assert_eq!(fixture.replay.requests().len() - 1, 1);

    // Opened again: answered on the spot, nothing sent.
    assert!(cx.update(|cx| cached_dispatch_trigger(&at_first, cx).is_some()));
    load_trigger(&fixture, at_first, cx).unwrap();
    assert_eq!(
        fixture.replay.requests().len() - 1,
        1,
        "the second open is free"
    );

    // The default branch moved: the file may have changed, so it is read again, once.
    let moved = deploy_form(Some("0b1c2d3"));
    assert!(cx.update(|cx| cached_dispatch_trigger(&moved, cx).is_none()));
    load_trigger(&fixture, moved.clone(), cx).unwrap();
    load_trigger(&fixture, moved.clone(), cx).unwrap();
    assert_eq!(fixture.replay.requests().len() - 1, 2);

    // "Clear cache" forgets it.
    cx.update(|cx| clear_github_memory(None, cx));
    assert!(cx.update(|cx| cached_dispatch_trigger(&moved, cx).is_none()));
    load_trigger(&fixture, moved, cx).unwrap();
    assert_eq!(fixture.replay.requests().len() - 1, 3);
    fixture.assert_finished();
}

#[gpui::test]
fn a_dispatch_names_the_new_run_when_github_does(cx: &mut TestAppContext) {
    let all = dispatches();
    let fixture = Fixture::new(all.clone(), cx);
    let trigger = load_trigger(&fixture, deploy_form(None), cx).unwrap();
    let DispatchTrigger::Inputs(inputs) = &*trigger else {
        panic!("{trigger:?}");
    };
    let values = ["debug", "true", "smoke", "staging"].map(str::to_owned);
    let submit = |dispatch: WorkflowDispatch, cx: &mut TestAppContext| {
        let account = fixture.account.clone();
        let task = cx.update(|cx| {
            submit_workflow_dispatch(&fixture.context, account, &repo(), &dispatch, cx)
        });
        cx.run_until_parked();
        cx.foreground_executor().block_test(task)
    };

    // API version 2026-03-10 answers 200 with the run.
    let started = submit(WorkflowDispatch::new(161_337, "main", inputs, &values), cx).unwrap();
    assert_eq!(started.map(|run| run.run_id), Some(30_433_700));
    let request = fixture.replay.requests().pop().unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(request.body_bytes()).unwrap(),
        all[1]["request"]["body"],
        "every input is sent as a string"
    );

    // An older server answers 204: accepted, and the run is not named.
    let accepted = submit(WorkflowDispatch::new(161_337, "main", &[], &[]), cx).unwrap();
    assert_eq!(accepted, None);

    // A refusal comes back in GitHub's words.
    let refused = submit(
        WorkflowDispatch::new(161_337, "no-such-branch", &[], &[]),
        cx,
    );
    let Err(WriteError::Refused(message)) = &refused else {
        panic!("{refused:?}");
    };
    assert!(
        message.contains("No ref found for: no-such-branch"),
        "{message}"
    );
    fixture.assert_finished();
}
