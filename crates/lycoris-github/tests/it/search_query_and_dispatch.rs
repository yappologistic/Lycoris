//! Properties of search queries, open pull request pages and workflow dispatch:
//! - `SearchQuery` parse ∘ Display ∘ parse == parse.
//! - `SearchQuery::toggle_only` on several values for the same key.
//! - `OpenPulls::from_body` deduplicates pull requests repeated across cached pages.
//! - `DispatchTrigger::parse` on arbitrary YAML, and `WorkflowInput::problem` refusing
//!   `"NaN"` and `"inf"`.

use std::collections::BTreeSet;

use lycoris_github::{
    DispatchTrigger, FromBody as _, InputKind, OpenPulls, SearchQuery, WorkflowInput,
};
use proptest::prelude::*;
use serde_json::json;

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 256,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    /// `SearchQuery::parse` is idempotent across `Display` for every UTF-8 string.
    #[test]
    fn search_query_parse_display_round_trip(input in "\\PC{0,120}") {
        let parsed = SearchQuery::parse(&input);
        let printed = parsed.to_string();
        let reparsed = SearchQuery::parse(&printed);
        prop_assert_eq!(reparsed, parsed, "printed={:?}", printed);
    }

    /// `DispatchTrigger::parse` never panics on arbitrary or deeply-indented
    /// workflow YAML, and any parsed `Inputs` list keeps non-empty names and valid `initial()`.
    #[test]
    fn workflow_dispatch_parse_never_panics_on_arbitrary_yaml(
        prefix in "on:[^\x00]{0,60}",
        body in "[ \t\n\r:a-zA-Z0-9_\"'\\[\\]{}#,&*!-]{0,200}",
    ) {
        let yaml = format!("{prefix}\n  workflow_dispatch:\n{body}");
        let trigger = DispatchTrigger::parse(&yaml);
        if let DispatchTrigger::Inputs(inputs) = trigger {
            for input in &inputs {
                prop_assert!(!input.name.is_empty());
                let _ = input.initial();
                let _ = input.problem("");
                let _ = input.problem("42");
            }
        }
    }
}

/// Counterexample: `toggle_only(key, value)` is documented to make `key:value`
/// the sole term for `key` unless the query already holds *exactly* `key:value`. On
/// `"author:ada author:bob"`, calling `toggle_only("author", "ada")` clears both terms.
#[test]
fn toggle_only_reduces_multi_value_key_to_selected_value() {
    let mut query = SearchQuery::parse("author:ada author:bob");
    query.toggle_only("author", "ada");
    assert_eq!(
        query.to_string(),
        "author:ada",
        "toggle_only on a multi-value key must leave only the chosen value, not clear both"
    );
}

/// Counterexample: when two consecutive pages in
/// `OpenPulls::cache_body` overlap on the same PR number (due to cursor shift under
/// `UPDATED_AT DESC`), `OpenPulls::from_body` emits duplicate entries for that PR.
#[test]
fn open_pulls_from_body_deduplicates_across_pages() {
    let node = |number: u64, title: &str| {
        json!({
            "number": number,
            "title": title,
            "isDraft": false,
            "headRefName": format!("branch-{number}"),
            "headRefOid": format!("{number:040x}"),
            "baseRefName": "main",
            "author": { "login": "octocat", "avatarUrl": "" },
            "updatedAt": "2026-12-06T00:00:00Z",
            "url": format!("https://github.com/octocat/Hello-World/pull/{number}"),
            "maintainerCanModify": false,
            "commits": { "nodes": [] }
        })
    };
    let page1 = json!({
        "repository": {
            "pullRequests": {
                "nodes": [node(10, "First"), node(9, "Second")],
                "pageInfo": { "hasNextPage": true, "endCursor": "c1" }
            }
        }
    });
    let page2 = json!({
        "repository": {
            "pullRequests": {
                "nodes": [node(9, "Second"), node(8, "Third")],
                "pageInfo": { "hasNextPage": false, "endCursor": null }
            }
        }
    });
    let body = OpenPulls::cache_body(&[page1, page2]).unwrap();
    let decoded = OpenPulls::from_body(&body).unwrap();
    let unique: BTreeSet<u64> = decoded.pulls.iter().map(|pull| pull.number).collect();
    assert_eq!(
        decoded.pulls.len(),
        unique.len(),
        "cached OpenPulls pages must not yield duplicate PR numbers: {:?}",
        decoded.pulls.iter().map(|p| p.number).collect::<Vec<_>>()
    );
}

/// Counterexample: `WorkflowInput::problem` checks
/// `value.parse::<f64>().is_err()`, which accepts `"NaN"`, `"inf"`, and `"-infinity"` as valid
/// GitHub Actions `number` inputs.
#[test]
fn workflow_number_input_rejects_non_finite_floats() {
    let input = WorkflowInput {
        name: "replicas".to_owned(),
        description: None,
        required: true,
        default: None,
        kind: InputKind::Number,
    };
    for bad in ["NaN", "inf", "-infinity"] {
        assert!(
            input.problem(bad).is_some(),
            "`{bad}` is not a finite number and should be rejected"
        );
    }
}
