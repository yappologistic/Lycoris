//! Running a workflow by hand: the `workflow_dispatch` trigger read from real
//! workflow files, the file fetched from the default branch, and the dispatch's exact body.

use std::path::PathBuf;

use http::header::ACCEPT;
use lycoris_github::{
    ApiError, DispatchTrigger, DispatchedRun, InputKind, RepoRef, WorkflowDispatch, WorkflowInput,
};

use crate::support::{assert_finished, client, run};

fn hello() -> RepoRef {
    RepoRef::new("octocat", "Hello-World")
}

/// A workflow fixture: a public repository's file, cut before its jobs, with its `source`.
fn workflow(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/workflows")
        .join(format!("{name}.yml"));
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(
        text.starts_with("# source: https://github.com/"),
        "{name} names where it was copied from"
    );
    text
}

/// The inputs of a trigger as `(name, kind, required, default)`, or what it is instead.
fn inputs(name: &str) -> Vec<(String, InputKind, bool, Option<String>)> {
    match DispatchTrigger::parse(&workflow(name)) {
        DispatchTrigger::Inputs(inputs) => inputs
            .into_iter()
            .map(|input| (input.name, input.kind, input.required, input.default))
            .collect(),
        other => panic!("{name}: expected a readable trigger, got {other:?}"),
    }
}

fn choice(options: &[&str]) -> InputKind {
    InputKind::Choice(options.iter().map(|option| (*option).to_owned()).collect())
}

#[expect(
    clippy::unnecessary_wraps,
    reason = "reads as the expected default column of the tables below"
)]
fn some(text: &str) -> Option<String> {
    Some(text.to_owned())
}

/// Triggers without inputs, in every way real files write them.
#[test]
fn a_trigger_without_inputs_is_found_in_every_form_real_files_use() {
    for name in [
        // `on: workflow_dispatch`
        "scalar",
        // `on: [push, workflow_dispatch]`
        "flow_sequence",
        // `on:` then `- workflow_dispatch`
        "block_sequence",
        // `workflow_dispatch:` with nothing under it, before the other events
        "empty_trigger_first",
        // … and between two other events
        "empty_trigger_between_events",
        // `workflow_dispatch: {}`
        "empty_flow_mapping",
        // `"on":` quoted, as a YAML 1.1 linter asks for
        "quoted_on",
    ] {
        assert_eq!(
            DispatchTrigger::parse(&workflow(name)),
            DispatchTrigger::Inputs(Vec::new()),
            "{name}"
        );
    }
}

#[test]
fn a_file_without_the_trigger_cannot_be_run_by_hand() {
    // Its `on:` has `push` and `pull_request` with flow sequences, which are never read.
    assert_eq!(
        DispatchTrigger::parse(&workflow("no_trigger")),
        DispatchTrigger::Absent
    );
    assert_eq!(DispatchTrigger::parse(""), DispatchTrigger::Absent);
    assert_eq!(
        DispatchTrigger::parse("name: CI\njobs:\n  on:\n    workflow_dispatch:\n"),
        DispatchTrigger::Absent,
        "only a top-level `on:` counts"
    );
}

#[test]
fn inputs_keep_their_order_type_default_and_required_mark() {
    assert_eq!(
        inputs("string_with_default"),
        [("name".to_owned(), InputKind::Text, true, some("World"))]
    );
    // The trigger follows another event; the input's key has a dash.
    assert_eq!(
        inputs("boolean_after_another_event"),
        [(
            "dry-run".to_owned(),
            InputKind::Boolean,
            true,
            some("false")
        )]
    );
    assert_eq!(
        inputs("environment_and_booleans"),
        [
            ("tag_name".to_owned(), InputKind::Text, true, None),
            (
                "environment".to_owned(),
                InputKind::Environment,
                false,
                some("production")
            ),
            (
                "platforms".to_owned(),
                InputKind::Text,
                false,
                some("linux,macos,windows")
            ),
            (
                "release".to_owned(),
                InputKind::Boolean,
                false,
                some("true")
            ),
            (
                "dry_run".to_owned(),
                InputKind::Boolean,
                false,
                some("true")
            ),
        ]
    );
    // Blank lines between inputs, and a schedule with its own sequence before the trigger.
    assert_eq!(
        inputs("choices_and_booleans"),
        [
            (
                "releaseType".to_owned(),
                choice(&["canary", "stable", "release-candidate", "beta", "preview"]),
                true,
                None
            ),
            (
                "semverType".to_owned(),
                choice(&["patch", "minor", "major"]),
                false,
                None
            ),
            ("force".to_owned(), InputKind::Boolean, false, some("false")),
            (
                "dryRun".to_owned(),
                InputKind::Boolean,
                false,
                some("false")
            ),
        ]
    );
}

#[test]
fn a_choice_lists_every_option_and_starts_on_its_default() {
    let DispatchTrigger::Inputs(inputs) = DispatchTrigger::parse(&workflow("choice_with_default"))
    else {
        panic!("readable");
    };
    let [id] = inputs.as_slice() else {
        panic!("one input: {inputs:?}");
    };
    let InputKind::Choice(options) = &id.kind else {
        panic!("a choice: {id:?}");
    };
    assert_eq!(options.len(), 33);
    assert_eq!(options.first().map(String::as_str), Some("all"));
    assert_eq!(options.last().map(String::as_str), Some("zstd"));
    assert_eq!(id.description.as_deref(), Some("The ID of the job to run"));
    assert_eq!(id.initial(), "all");
    assert!(id.required);
}

#[test]
fn numbers_and_escaped_descriptions_are_read() {
    let DispatchTrigger::Inputs(inputs) = DispatchTrigger::parse(&workflow("numbers")) else {
        panic!("readable");
    };
    let named =
        |name: &str| -> &WorkflowInput { inputs.iter().find(|input| input.name == name).unwrap() };
    assert_eq!(named("runs").kind, InputKind::Number);
    assert_eq!(named("runs").default.as_deref(), Some("7"));
    assert_eq!(named("threshold").default.as_deref(), Some("0.2"));
    assert_eq!(named("skip_leak_check").kind, InputKind::Boolean);
    assert_eq!(
        named("scenarios").default,
        None,
        "`default: \"\"` says nothing"
    );
    assert!(
        named("baseline_build")
            .description
            .as_deref()
            .is_some_and(|text| text.contains("\"1.116.0\"")),
        "double-quoted escapes are unescaped"
    );
    assert!(inputs.iter().all(|input| !input.required));
    assert!(inputs.len() >= 8, "{}", inputs.len());
}

/// The unreadable case: the trigger and its inputs as flow mappings on one line. The form
/// then offers GitHub's own page instead of guessing.
#[test]
fn a_trigger_in_flow_mappings_is_unreadable_not_misread() {
    let trigger = DispatchTrigger::parse(&workflow("flow_mappings"));
    let DispatchTrigger::Unreadable { reason } = trigger else {
        panic!("expected unreadable, got {trigger:?}");
    };
    assert!(reason.starts_with("line 1:"), "{reason}");
}

#[test]
fn the_workflow_file_comes_raw_from_the_default_branch_and_dispatch_sends_strings() {
    let (api, replay) = client("actions_dispatch");
    let text = run(api.workflow_file(&hello(), ".github/workflows/deploy.yml")).unwrap();
    let DispatchTrigger::Inputs(inputs) = DispatchTrigger::parse(&text) else {
        panic!("the docs' example is readable");
    };
    let kinds: Vec<(&str, &InputKind)> = inputs
        .iter()
        .map(|input| (input.name.as_str(), &input.kind))
        .collect();
    assert_eq!(
        kinds,
        [
            ("logLevel", &choice(&["info", "warning", "debug"])),
            ("print_tags", &InputKind::Boolean),
            ("tags", &InputKind::Text),
            ("environment", &InputKind::Environment),
        ]
    );
    let starts: Vec<String> = inputs.iter().map(WorkflowInput::initial).collect();
    assert_eq!(starts, ["warning", "false", "", ""]);

    let values = ["debug", "true", "smoke", "staging"].map(str::to_owned);
    let dispatch = WorkflowDispatch::new(161_337, "main", &inputs, &values);
    let answer = run(api.write(&dispatch.request(&hello()))).unwrap();
    assert_eq!(
        DispatchedRun::from_answer(&answer),
        Some(DispatchedRun {
            run_id: 30_433_700,
            html_url: "https://github.com/octocat/Hello-World/actions/runs/30433700".to_owned(),
        })
    );

    // Without inputs the body is the ref alone; an older API answers 204 and names no run.
    let bare = WorkflowDispatch::new(161_337, "main", &[], &[]);
    let answer = run(api.write(&bare.request(&hello()))).unwrap();
    assert_eq!(DispatchedRun::from_answer(&answer), None);

    let missing = WorkflowDispatch::new(161_337, "no-such-branch", &[], &[]);
    let refused = run(api.write(&missing.request(&hello())));
    assert!(
        matches!(&refused, Err(ApiError::Validation { messages }) if messages == &["No ref found for: no-such-branch"]),
        "{refused:?}"
    );

    let requests = replay.requests();
    assert_eq!(
        requests[0].headers()[ACCEPT],
        "application/vnd.github.raw+json"
    );
    assert_eq!(
        requests[0].url().query(),
        None,
        "no ref: the default branch"
    );
    let body = |index: usize| -> serde_json::Value {
        serde_json::from_slice(requests[index].body_bytes()).unwrap()
    };
    // Exact bodies: every value a string, nothing besides `ref` and `inputs`.
    assert_eq!(
        body(1),
        serde_json::json!({
            "ref": "main",
            "inputs": {
                "logLevel": "debug",
                "print_tags": "true",
                "tags": "smoke",
                "environment": "staging"
            }
        })
    );
    assert_eq!(body(2), serde_json::json!({ "ref": "main" }));
    assert_eq!(body(3), serde_json::json!({ "ref": "no-such-branch" }));
    assert_finished(&replay);
}
