//! Core invariants and strict replay transport property tests for `lycoris-github`.

use std::sync::Arc;

use lycoris_github::{
    Client, Host, ReplayTransport, RepoRef, Request, SearchQuery, Secret, Sort, StateFilter,
    Transport as _,
};
use proptest::prelude::*;
use serde_json::{Value, json};

use crate::support::{TOKEN, assert_finished, run};

fn config(default: u32) -> ProptestConfig {
    ProptestConfig::with_cases(default)
}

fn label_json(name: &str) -> Value {
    json!({
        "name": name,
        "color": "0e8a16",
        "description": null
    })
}

proptest! {
    #![proptest_config(config(32))]

    /// Invariant: REST pagination never drops or duplicates items across arbitrary page
    /// partitions (1..=6 pages, including empty pages), preserves exact server order, and
    /// refuses to follow cross-host or scheme-downgraded `Link: rel="next"` headers.
    #[test]
    fn pagination_never_drops_or_duplicates_and_refuses_foreign_links(
        pages in prop::collection::vec(prop::collection::vec("[a-z][a-z0-9-]{0,8}", 0..=8), 1..=6),
        hostile_tail in prop::option::of(prop_oneof![
            Just("https://evil.example.com/repos/o/r/labels?page=99"),
            Just("http://api.github.com/repos/o/r/labels?page=99"),
            Just("https://api.github.com.evil.example/repos/o/r/labels?page=99"),
        ]),
    ) {
        let mut expected_names = Vec::new();
        let mut exchanges = Vec::new();
        let total_pages = pages.len();
        for (idx, page) in pages.iter().enumerate() {
            let page_num = idx + 1;
            let url = if page_num == 1 {
                "https://api.github.com/repos/octo/demo/labels?per_page=100".to_owned()
            } else {
                format!("https://api.github.com/repos/octo/demo/labels?per_page=100&page={page_num}")
            };
            let body: Vec<Value> = page
                .iter()
                .enumerate()
                .map(|(item_idx, name)| {
                    let unique = format!("p{page_num}-{item_idx}-{name}");
                    expected_names.push(unique.clone());
                    label_json(&unique)
                })
                .collect();
            let mut headers = serde_json::Map::new();
            if page_num < total_pages {
                headers.insert(
                    "link".to_owned(),
                    Value::String(format!(
                        "<https://api.github.com/repos/octo/demo/labels?per_page=100&page={}>; rel=\"next\"",
                        page_num + 1
                    )),
                );
            } else if let Some(evil) = hostile_tail {
                headers.insert("link".to_owned(), Value::String(format!("<{evil}>; rel=\"next\"")));
            }
            exchanges.push(json!({
                "request": { "method": "GET", "url": url },
                "response": { "status": 200, "headers": headers, "body": body }
            }));
        }

        let fixture = serde_json::to_string(&json!({ "exchanges": exchanges })).unwrap();
        let replay = Arc::new(ReplayTransport::from_json(&fixture).unwrap());
        let client = Client::new(
            Host::new("github.com").unwrap(),
            Secret::new(TOKEN.to_owned()),
            replay.clone(),
        );
        let got = run(client.labels(&RepoRef::new("octo", "demo"))).unwrap();
        let got_names: Vec<String> = got.into_iter().map(|l| l.name).collect();
        prop_assert_eq!(got_names, expected_names);
        assert_finished(&replay);
    }

    /// Invariant: formatting any structured `SearchQuery` and re-parsing it is idempotent and
    /// preserves state filter, sort choice, negated/positive qualifiers (including values with
    /// spaces that require quoting), and free-text terms.
    #[test]
    fn search_query_format_parse_round_trip_preserves_all_qualifiers(
        state in prop::option::of(prop_oneof![
            Just(StateFilter::Open),
            Just(StateFilter::Closed),
            Just(StateFilter::Merged),
        ]),
        sort in prop::option::of(prop_oneof![
            Just(Sort::Newest),
            Just(Sort::Oldest),
            Just(Sort::MostCommented),
            Just(Sort::RecentlyUpdated),
        ]),
        labels in prop::collection::vec(("[a-z]{2,8}( [a-z]{2,6})?", any::<bool>()), 0..=4),
        author in prop::option::of("[a-z][a-z0-9-]{1,10}"),
        words in prop::collection::vec("[a-z]{2,8}", 0..=3),
    ) {
        let mut query = SearchQuery::parse(&words.join(" "));
        if let Some(state) = state {
            query.set_state(Some(state));
        }
        if let Some(sort) = sort {
            query.set_sort(Some(sort));
        }
        if let Some(ref author) = author {
            query.set("author", Some(author));
        }
        for (label, excluded) in &labels {
            if *excluded {
                query.toggle_excluded("label", label);
            } else {
                query.toggle("label", label);
            }
        }

        let formatted = query.to_string();
        let reparsed = SearchQuery::parse(&formatted);
        prop_assert_eq!(reparsed.to_string(), formatted);
        prop_assert_eq!(reparsed.state(), query.state());
        prop_assert_eq!(reparsed.sort(), query.sort());
        prop_assert_eq!(reparsed.first("author"), query.first("author"));
        prop_assert_eq!(reparsed.terms(), query.terms());
    }

    /// Property: `ReplayTransport::assert_live_strict()` fails iff a live transport on
    /// this thread has disallowed unmatched requests or disallowed unused exchanges, reports
    /// GraphQL operation names, and drains the thread-local registry so subsequent checks start
    /// clean.
    #[test]
    fn replay_live_strict_enforces_exact_match_or_explicit_allow(
        served_count in 0usize..=3,
        extra_unused in 0usize..=2,
        extra_unmatched in 0usize..=2,
        allow_unused in any::<bool>(),
        allow_unmatched in any::<bool>(),
    ) {
        let mut exchanges = Vec::new();
        for i in 0..(served_count + extra_unused) {
            exchanges.push(json!({
                "request": { "method": "GET", "url": format!("https://api.github.com/repos/o/r/labels?page={i}") },
                "response": { "status": 200, "body": [] }
            }));
        }
        let fixture = serde_json::to_string(&json!({ "exchanges": exchanges })).unwrap();
        let replay = Arc::new(ReplayTransport::from_json(&fixture).unwrap());
        if allow_unused {
            replay.allow_unused("proptest allow_unused case");
        }
        if allow_unmatched {
            replay.allow_unmatched("proptest allow_unmatched case");
        }
        let client = Client::new(
            Host::new("github.com").unwrap(),
            Secret::new(TOKEN.to_owned()),
            replay.clone(),
        );

        // Drive `served_count` matching requests via raw transport.
        for i in 0..served_count {
            let url = format!("https://api.github.com/repos/o/r/labels?page={i}")
                .parse()
                .unwrap();
            let req = Request::new(http::Method::GET, url, "GET /repos/{owner}/{repo}/labels");
            let resp = run(replay.send(req)).unwrap();
            prop_assert_eq!(resp.status.as_u16(), 200);
        }
        // Drive `extra_unmatched` GraphQL requests with a named operation.
        for i in 0..extra_unmatched {
            let url = "https://api.github.com/graphql".parse().unwrap();
            let body = serde_json::to_vec(&json!({
                "operationName": format!("ProbeOp{i}"),
                "query": "query { viewer { login } }"
            }))
            .unwrap();
            let req = Request::new(http::Method::POST, url, "POST /graphql")
                .body("application/json", body);
            let _ = run(replay.send(req));
        }

        let should_fail =
            (extra_unused > 0 && !allow_unused) || (extra_unmatched > 0 && !allow_unmatched);
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            ReplayTransport::assert_live_strict();
        }));
        prop_assert_eq!(outcome.is_err(), should_fail);
        if let Err(payload) = outcome {
            let msg = payload
                .downcast_ref::<String>()
                .map(String::as_str)
                .or_else(|| payload.downcast_ref::<&str>().copied())
                .unwrap_or("");
            if extra_unmatched > 0 && !allow_unmatched {
                prop_assert!(
                    msg.contains("[ProbeOp0]"),
                    "diagnostic must name GraphQL operation: {msg}"
                );
            }
        }
        // Disarm drop check so proptest shrinking/cleanup doesn't double-panic.
        replay.allow_unused("checked explicitly above");
        replay.allow_unmatched("checked explicitly above");
        drop(client);
        // Registry was drained, so a second call is a clean no-op.
        ReplayTransport::assert_live_strict();
    }
}
