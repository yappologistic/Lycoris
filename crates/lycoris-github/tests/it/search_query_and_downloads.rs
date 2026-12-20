//! Properties of search queries, open pull request pages and artifact downloads:
//! - `SearchQuery::toggle` on duplicate terms leaves no copy behind, and `toggle_excluded`
//!   leaves no contradictory positive and negative terms.
//! - `Qualifier::new("label", "area(ui)")` is not `is_advanced()`, so ordinary
//!   parenthesized labels keep local filtering.
//! - `OpenPulls::from_body` with `hasNextPage: true` and `endCursor: null` agrees with
//!   `open_pulls_page::next == None`.
//! - `Client::download_artifact` strips `Authorization` on redirect, refuses non-HTTPS
//!   redirects without contacting them, and retries expired signed URLs at most once.
//! - The default `Transport::download` lifts `max_bytes` before it passes `request` to
//!   `self.send`: the cap does not limit what the sink receives.
//! - `workflow_file`, `raw_file` and `repo` refuse arbitrary empty, `.` and `..` segments
//!   with `ApiError::NotFound` and no transport request.
//! - The algebra of `SearchQuery::toggle_only`.
//! - `OpenPulls::cache_body` and `from_body` deduplicate across pages and keep first-seen
//!   order over arbitrary pages.

use std::collections::BTreeSet;
use std::sync::Arc;

use bytes::Bytes;
use futures::FutureExt as _;
use futures::future::BoxFuture;
use http::{HeaderMap, Method, StatusCode};
use lycoris_github::{
    ApiError, Client, DownloadProgress, FromBody as _, Host, OpenPulls, ReplayTransport, RepoRef,
    Request, Response, SearchQuery, Secret, Transport, TransportError,
};
use parking_lot::Mutex;
use proptest::prelude::*;
use serde_json::json;
use url::Url;

fn test_client(transport: Arc<dyn Transport>) -> Client {
    Client::new(
        Host::new("github.com").unwrap(),
        Secret::new("ghp_FAKEtest8token".to_owned()),
        transport,
    )
}

fn pr_node(number: u64, title: &str) -> serde_json::Value {
    json!({
        "number": number,
        "title": title,
        "isDraft": false,
        "url": format!("https://github.com/octocat/Hello-World/pull/{number}"),
        "updatedAt": "2026-12-06T00:00:00Z",
        "maintainerCanModify": true,
        "author": { "login": "octocat" },
        "baseRefName": "main",
        "headRefName": format!("branch-{number}"),
        "headRefOid": format!("{number:040x}"),
        "headRepository": { "name": "Hello-World", "owner": { "login": "octocat" } },
        "commits": { "nodes": [{ "commit": { "statusCheckRollup": { "state": "SUCCESS" } } }] }
    })
}

// ---------------------------------------------------------------------------------------
// Counterexamples
// ---------------------------------------------------------------------------------------

/// Counterexample: `toggle(key, value)` removes only the first matching term
/// (`position`), so on `"label:bug label:bug"` calling `toggle("label", "bug")` still leaves
/// `has("label", "bug") == true`; likewise `toggle_excluded("label", "bug")` leaves both
/// `label:bug` and `-label:bug` in the same query.
#[test]
fn search_query_toggle_removes_all_duplicates_and_avoids_contradictions() {
    let mut query = SearchQuery::parse("label:bug label:bug");
    query.toggle("label", "bug");
    assert!(
        !query.has("label", "bug"),
        "toggling off a present qualifier must remove every duplicate, got: {query}"
    );

    let mut excluded = SearchQuery::parse("label:bug label:bug");
    excluded.toggle_excluded("label", "bug");
    assert!(
        !excluded.has("label", "bug") && excluded.excludes("label", "bug"),
        "excluding a qualifier must not leave a positive copy alongside `-key:value`, got: {excluded}"
    );
}

/// Counterexample: `Qualifier::new("label", "area(ui)")` does not quote the value
/// (no whitespace or comma), and `SearchQuery::is_advanced` flags any unquoted qualifier ending
/// with `)` as advanced boolean syntax — disabling local filtering and menu synchronization for
/// ordinary parenthesized labels like `area(ui)` or `deps(rust)`.
#[test]
fn parenthesized_label_from_menu_is_not_advanced_syntax() {
    let mut query = SearchQuery::default();
    query.toggle("label", "area(ui)");
    assert!(
        !query.is_advanced(),
        "a single label qualifier created via toggle must not flip is_advanced(): {query}"
    );
}

/// Counterexample: when GitHub returns `hasNextPage: true` with `endCursor: null`,
/// `Client::open_pulls_page` produces `next: None` (so live `SyncService` sets `truncated = false`),
/// while `OpenPulls::from_body` checks only `has_next_page` and sets `truncated = true`.
#[test]
fn open_pulls_cached_truncated_matches_live_next_cursor() {
    let scenario = json!({
        "exchanges": [{
            "request": {
                "method": "POST",
                "url": "https://api.github.com/graphql",
                "body": { "operationName": "OpenPulls" }
            },
            "response": {
                "status": 200,
                "body": {
                    "data": {
                        "repository": {
                            "pullRequests": {
                                "pageInfo": { "endCursor": null, "hasNextPage": true },
                                "nodes": [pr_node(1, "First")]
                            }
                        }
                    }
                }
            }
        }]
    });
    let transport = Arc::new(ReplayTransport::from_json(&scenario.to_string()).unwrap());
    let client = test_client(transport);
    let repo = RepoRef::new("octocat", "Hello-World");
    let page = futures::executor::block_on(client.open_pulls_page(&repo, None)).unwrap();
    let live_truncated = page.next.is_some();

    let body = OpenPulls::cache_body(&[page.raw]).unwrap();
    let cached = OpenPulls::from_body(&body).unwrap();
    assert_eq!(
        cached.truncated, live_truncated,
        "cached OpenPulls::truncated must match live open_pulls_page::next.is_some()"
    );
}

/// Counterexample: `Transport::download`'s doc contract (`transport.rs:36`) states
/// "`Request::max_bytes` does not limit what the sink receives", yet the default implementation
/// calls `self.send(request)` without lifting `max_bytes`. Any `Transport` relying on the
/// default `download` fails when `request.max_bytes` is smaller than the streamed body.
#[test]
fn default_transport_download_ignores_request_max_bytes() {
    struct CheckingSend {
        payload: Bytes,
    }

    impl Transport for CheckingSend {
        fn send(&self, request: Request) -> BoxFuture<'static, Result<Response, TransportError>> {
            let body = self.payload.clone();
            let result = request.check_body_len(body.len()).map(|()| Response {
                status: StatusCode::OK,
                headers: HeaderMap::new(),
                body,
            });
            futures::future::ready(result).boxed()
        }
    }

    let transport = CheckingSend {
        payload: Bytes::from_static(b"12345678"),
    };
    let req = Request::new(
        Method::GET,
        Url::parse("https://example.com/artifact.zip").unwrap(),
        "GET artifact",
    )
    .max_bytes(4);
    let written = Arc::new(Mutex::new(Vec::<u8>::new()));
    let sink_buf = Arc::clone(&written);
    let response = futures::executor::block_on(transport.download(
        req,
        Box::new(move |chunk: &[u8]| {
            sink_buf.lock().extend_from_slice(chunk);
            Ok(())
        }),
        Box::new(|_: DownloadProgress| {}),
    ))
    .expect("default Transport::download must not reject a 2xx body over Request::max_bytes");
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(*written.lock(), b"12345678");
}

// ---------------------------------------------------------------------------------------
// Properties that hold
// ---------------------------------------------------------------------------------------

/// `Client::download_artifact` strips `Authorization` on the redirect target,
/// refuses a non-HTTPS redirect without contacting it, and retries an expired 403/404 signed
/// blob URL at most once (two expired links return an error without looping).
#[test]
fn download_artifact_redirect_isolation_and_single_retry() {
    let repo = RepoRef::new("octocat", "Hello-World");
    let api_url = "https://api.github.com/repos/octocat/Hello-World/actions/artifacts/99/zip";

    // 1. Non-HTTPS redirect is rejected without contacting the http:// URL.
    let insecure = json!({
        "exchanges": [{
            "request": { "method": "GET", "url": api_url },
            "response": { "status": 302, "headers": { "location": "http://blob.example.com/a.zip" } }
        }]
    });
    let transport = Arc::new(ReplayTransport::from_json(&insecure.to_string()).unwrap());
    let client = test_client(transport.clone());
    let err = futures::executor::block_on(client.download_artifact(
        &repo,
        99,
        Box::new(|_: &[u8]| Ok(())),
        Box::new(|_: DownloadProgress| {}),
    ))
    .unwrap_err();
    assert!(matches!(err, ApiError::Http { .. }), "got {err:?}");
    assert_eq!(
        transport.requests().len(),
        1,
        "http:// target never contacted"
    );

    // 2. Two consecutive expired signed links (403 then 403) retry at most once (4 requests total).
    let blob1 = "https://blob.example.com/sig1";
    let blob2 = "https://blob.example.com/sig2";
    let expired_twice = json!({
        "exchanges": [
            {
                "request": { "method": "GET", "url": api_url },
                "response": { "status": 302, "headers": { "location": blob1 } }
            },
            {
                "request": { "method": "GET", "url": blob1 },
                "response": { "status": 403, "body_text": "expired" }
            },
            {
                "request": { "method": "GET", "url": api_url },
                "response": { "status": 302, "headers": { "location": blob2 } }
            },
            {
                "request": { "method": "GET", "url": blob2 },
                "response": { "status": 403, "body_text": "still expired" }
            }
        ]
    });
    let transport = Arc::new(ReplayTransport::from_json(&expired_twice.to_string()).unwrap());
    let client = test_client(transport.clone());
    let written = Arc::new(Mutex::new(Vec::<u8>::new()));
    let sink_buf = Arc::clone(&written);
    let err = futures::executor::block_on(client.download_artifact(
        &repo,
        99,
        Box::new(move |chunk: &[u8]| {
            sink_buf.lock().extend_from_slice(chunk);
            Ok(())
        }),
        Box::new(|_: DownloadProgress| {}),
    ))
    .unwrap_err();
    assert!(matches!(err, ApiError::Http { status, .. } if status == StatusCode::FORBIDDEN));
    assert_eq!(
        written.lock().as_slice(),
        b"",
        "non-2xx writes nothing to sink"
    );
    let requests = transport.requests();
    assert_eq!(requests.len(), 4);
    // Neither blob request may carry Authorization.
    for blob_req in requests
        .iter()
        .filter(|r| r.url().host_str() == Some("blob.example.com"))
    {
        assert!(
            !blob_req.headers().contains_key("authorization"),
            "Authorization leaked to blob redirect target"
        );
    }
    assert_eq!(transport.unused(), Vec::<String>::new());
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

// ---------------------------------------------------------------------------------------
// Fixed bugs, as property tests
// ---------------------------------------------------------------------------------------

/// Any path containing an empty, `.`, or `..` segment causes
/// `workflow_file` and `raw_file` to return `ApiError::NotFound` with zero transport requests,
/// and any `RepoRef` with `.` or `..` in `owner` or `name` causes `Client::repo` to return
/// `ApiError::NotFound` with zero transport requests.
#[test]
fn dot_and_empty_segments_refused_without_requests() {
    let seg = prop_oneof![
        Just(String::new()),
        Just(".".to_owned()),
        Just("..".to_owned())
    ];
    let normal = "[a-zA-Z0-9_-]{1,10}";
    let bad_path = (
        prop::collection::vec(normal, 0..3),
        seg,
        prop::collection::vec(normal, 0..3),
    )
        .prop_map(|(mut pre, bad, post)| {
            pre.push(bad);
            pre.extend(post);
            pre.join("/")
        });

    let mut runner = proptest::test_runner::TestRunner::new(ProptestConfig {
        cases: 96,
        failure_persistence: None,
        ..ProptestConfig::default()
    });
    runner
        .run(&bad_path, |path| {
            let transport = Arc::new(ReplayTransport::from_json(r#"{"exchanges":[]}"#).unwrap());
            let client = test_client(transport.clone());
            let repo = RepoRef::new("octocat", "Hello-World");

            let wf = futures::executor::block_on(client.workflow_file(&repo, &path));
            let raw = futures::executor::block_on(client.raw_file(&repo, "main", &path, 1024));
            prop_assert!(matches!(wf, Err(ApiError::NotFound)));
            prop_assert!(matches!(raw, Err(ApiError::NotFound)));
            prop_assert!(
                transport.requests().is_empty(),
                "no request may be sent for bad path {path:?}"
            );
            Ok(())
        })
        .unwrap();

    let dot = prop_oneof![Just("."), Just("..")];
    runner
        .run(
            &(dot.clone(), normal, any::<bool>()),
            |(bad, good, flip)| {
                let (owner, name) = if flip {
                    (bad, good.as_str())
                } else {
                    (good.as_str(), bad)
                };
                let transport =
                    Arc::new(ReplayTransport::from_json(r#"{"exchanges":[]}"#).unwrap());
                let client = test_client(transport.clone());
                let res = futures::executor::block_on(client.repo(owner, name, None));
                prop_assert!(matches!(res, Err(ApiError::NotFound)));
                prop_assert!(transport.requests().is_empty());
                Ok(())
            },
        )
        .unwrap();
}

/// `SearchQuery::toggle_only(key, value)` preserves every
/// unrelated term verbatim in order; clears `key` iff the query held *only* `key:value` for
/// `key`; otherwise narrows `key` to the single term `key:value`, and a second identical call
/// clears it.
#[test]
fn search_query_toggle_only_algebraic_contract() {
    let other_term = prop_oneof![
        Just("is:open".to_owned()),
        Just("label:bug".to_owned()),
        Just("-label:wontfix".to_owned()),
        Just("crash".to_owned()),
        Just("\"exact phrase\"".to_owned()),
    ];
    let author_term = prop_oneof![
        Just("author:ada".to_owned()),
        Just("author:bob".to_owned()),
        Just("-author:ada".to_owned()),
        Just("author:ada,bob".to_owned()),
    ];
    let query_strat = (
        prop::collection::vec(other_term, 0..4),
        prop::collection::vec(author_term, 0..4),
    )
        .prop_map(|(mut others, authors)| {
            others.extend(authors);
            others.join(" ")
        });

    let mut runner = proptest::test_runner::TestRunner::new(ProptestConfig {
        cases: 128,
        failure_persistence: None,
        ..ProptestConfig::default()
    });
    runner
        .run(&query_strat, |input| {
            let before = SearchQuery::parse(&input);
            let unrelated_before: Vec<String> = before
                .terms()
                .iter()
                .filter(|t| !matches!(t, lycoris_github::Term::Qualifier(q) if q.is("author")))
                .map(ToString::to_string)
                .collect();
            let was_exact_only = before.has("author", "ada")
                && before.qualifiers().filter(|q| q.is("author")).count() == 1;

            let mut after = before;
            after.toggle_only("author", "ada");

            let unrelated_after: Vec<String> = after
                .terms()
                .iter()
                .filter(|t| !matches!(t, lycoris_github::Term::Qualifier(q) if q.is("author")))
                .map(ToString::to_string)
                .collect();
            prop_assert_eq!(unrelated_after, unrelated_before);

            let author_count = after.qualifiers().filter(|q| q.is("author")).count();
            if was_exact_only {
                prop_assert_eq!(author_count, 0);
            } else {
                prop_assert_eq!(author_count, 1);
                prop_assert!(after.has("author", "ada"));
                // Second identical toggle_only clears it.
                after.toggle_only("author", "ada");
                prop_assert_eq!(after.qualifiers().filter(|q| q.is("author")).count(), 0);
            }
            Ok(())
        })
        .unwrap();
}

/// `OpenPulls::cache_body` + `from_body` across
/// arbitrary overlapping pages with `null` nodes emits each PR number at most once, preserves
/// first-seen order, and keeps the first occurrence's title.
#[test]
fn open_pulls_cache_deduplicates_and_keeps_first_seen_order() {
    let page_strat = (
        prop::collection::vec(prop::option::of((1u64..12, "[a-z]{2,8}")), 0..6),
        any::<bool>(),
    );
    let mut runner = proptest::test_runner::TestRunner::new(ProptestConfig {
        cases: 96,
        failure_persistence: None,
        ..ProptestConfig::default()
    });
    runner
        .run(&prop::collection::vec(page_strat, 1..5), |pages| {
            let mut raw_pages = Vec::new();
            let mut expected_order = Vec::new();
            let mut seen = BTreeSet::new();

            for (idx, (nodes, has_next)) in pages.iter().enumerate() {
                let wire_nodes: Vec<serde_json::Value> = nodes
                    .iter()
                    .map(|opt| match opt {
                        Some((num, title)) => {
                            let full_title = format!("p{idx}-{title}");
                            if seen.insert(*num) {
                                expected_order.push((*num, full_title.clone()));
                            }
                            pr_node(*num, &full_title)
                        }
                        None => serde_json::Value::Null,
                    })
                    .collect();
                raw_pages.push(json!({
                    "repository": {
                        "pullRequests": {
                            "pageInfo": {
                                "endCursor": has_next.then(|| format!("c{idx}")),
                                "hasNextPage": *has_next,
                            },
                            "nodes": wire_nodes,
                        }
                    }
                }));
            }

            let body = OpenPulls::cache_body(&raw_pages).unwrap();
            let decoded = OpenPulls::from_body(&body).unwrap();
            let got: Vec<(u64, String)> = decoded
                .pulls
                .iter()
                .map(|p| (p.number, p.title.clone()))
                .collect();
            prop_assert_eq!(got, expected_order);
            let unique: BTreeSet<u64> = decoded.pulls.iter().map(|p| p.number).collect();
            prop_assert_eq!(unique.len(), decoded.pulls.len());
            Ok(())
        })
        .unwrap();
}
