//! [`ReplayTransport`]: serves recorded exchanges instead of the network, for tests.
//!
//! A scenario is a JSON file under `crates/lycoris-github/tests/fixtures/`:
//!
//! ```json
//! {
//!   "description": "what the scenario shows",
//!   "source": "where the responses came from and how they were scrubbed",
//!   "exchanges": [
//!     {
//!       "request": {
//!         "method": "GET",
//!         "url": "https://api.github.com/repos/cli/cli",
//!         "headers": { "if-none-match": "W/\"c3bf…\"" },
//!         "body": { "operationName": "OpenPulls" },
//!         "form": { "grant_type": "refresh_token" }
//!       },
//!       "response": { "status": 200, "headers": { "etag": "W/\"c3bf…\"" }, "body": {} }
//!     }
//!   ]
//! }
//! ```
//!
//! Matching rules, chosen so a fixture states exactly what matters about a request:
//!
//! - method and URL match exactly; query parameters match as a set, in any order;
//! - each listed request header matches exactly, and `If-None-Match` must be listed exactly
//!   when the request sends it, so conditional and unconditional requests never stand in for
//!   each other;
//! - `body` matches a JSON request body as a subset (every key in the fixture, recursively),
//!   so GraphQL fixtures name the operation and variables without repeating the query text;
//!   `form` does the same for form-encoded bodies;
//! - each exchange is served once, the first unused match wins, so one scenario can return 200
//!   and then 304 for the same URL.
//!
//! A request without a match fails with [`TransportError::Other`] naming the request, and is
//! listed by [`ReplayTransport::unmatched`].
//!
//! A transport is strict: a request that matched nothing or an exchange never served fails the
//! test ([`ReplayTransport::assert_strict`]), unless the test opts out with a reason. The check
//! runs when the transport is dropped and, for transports that a test never drops (an app
//! under `#[gpui::test]` keeps its services alive to the end), when the test's fixture calls
//! [`ReplayTransport::assert_live_strict`], which checks every transport created on the
//! calling thread that is still alive. Response bodies are a JSON value (`body`), raw
//! text (`body_text`), raw bytes (`body_bytes`, an array of numbers, for images) or one byte
//! repeated (`body_fill`: `{ "byte": 7, "len": 67108864 }`, for a large download without a
//! large fixture file).
//!
//! [`Transport::download`] serves a 2xx body to the sink in slices of [`DOWNLOAD_CHUNK`]
//! bytes, as a network transport would deliver it, so a sink is exercised with several
//! chunks; any other status is returned whole.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};

use bytes::Bytes;
use futures::FutureExt as _;
use futures::future::BoxFuture;
use http::header::{CONTENT_TYPE, IF_NONE_MATCH};
use http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::Value;
use url::Url;

use crate::transport::{
    DownloadProgress, DownloadProgressFn, DownloadSink, Request, Response, Transport,
    TransportError, write_chunk,
};

/// The slice size [`ReplayTransport`] serves a download in (module docs).
pub const DOWNLOAD_CHUNK: usize = 64 * 1024;

/// A transport that answers from recorded exchanges and records every request it receives.
///
/// Strict by default: dropping the transport, or [`ReplayTransport::assert_live_strict`] on the
/// thread that created it, panics (unless the thread is already unwinding) if any request went
/// unmatched or any exchange went unused. Tests that intentionally leave requests unmatched or
/// exchanges unused must opt out explicitly with a reason via
/// [`ReplayTransport::allow_unmatched`] or [`ReplayTransport::allow_unused`].
///
/// Threading: the transport is `Send + Sync`; its state sits behind one lock. It registers
/// itself with the creating thread (a weak reference), so only that thread's
/// [`ReplayTransport::assert_live_strict`] checks it.
#[derive(Debug)]
pub struct ReplayTransport {
    state: Arc<Mutex<State>>,
}

#[derive(Debug, Default)]
struct State {
    exchanges: Vec<(Exchange, bool)>,
    requests: Vec<Request>,
    unmatched: Vec<String>,
    /// `unmatched` with the GraphQL operation name, for the strict check's message.
    unmatched_detail: Vec<String>,
    allow_unmatched: Option<&'static str>,
    allow_unused: Option<&'static str>,
}

thread_local! {
    /// The state of every transport created on this thread and not yet checked by
    /// [`ReplayTransport::assert_live_strict`]; dead entries are pruned on each creation.
    static LIVE: RefCell<Vec<Weak<Mutex<State>>>> = const { RefCell::new(Vec::new()) };
}

/// One recorded request and its response.
#[derive(Debug, Clone)]
pub struct Exchange {
    method: Method,
    url: Url,
    headers: Vec<(HeaderName, String)>,
    body: Option<Value>,
    form: Option<BTreeMap<String, String>>,
    response: Response,
}

/// A fixture that cannot be loaded.
#[derive(Debug, thiserror::Error)]
pub enum FixtureError {
    /// The file could not be read.
    #[error("cannot read fixture {path}")]
    Read {
        /// The fixture path.
        path: PathBuf,
        /// The I/O error.
        #[source]
        source: std::io::Error,
    },
    /// The JSON does not have the fixture shape.
    #[error("malformed fixture JSON")]
    Json(#[from] serde_json::Error),
    /// A field has a value that cannot be used (method, URL, status, header).
    #[error("invalid fixture: {0}")]
    Invalid(String),
}

#[derive(Deserialize)]
struct FixtureFile {
    exchanges: Vec<FixtureExchange>,
}

#[derive(Deserialize)]
struct FixtureExchange {
    request: FixtureRequest,
    response: FixtureResponse,
}

#[derive(Deserialize)]
struct FixtureRequest {
    method: String,
    url: String,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    body: Option<Value>,
    form: Option<BTreeMap<String, String>>,
}

#[derive(Deserialize)]
struct FixtureResponse {
    status: u16,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    body: Option<Value>,
    body_text: Option<String>,
    body_bytes: Option<Vec<u8>>,
    body_fill: Option<FixtureFill>,
}

/// `body_fill`: `len` copies of `byte`.
#[derive(Deserialize)]
struct FixtureFill {
    byte: u8,
    len: usize,
}

impl ReplayTransport {
    /// A transport serving `exchanges`.
    pub fn new(exchanges: Vec<Exchange>) -> ReplayTransport {
        let state = Arc::new(Mutex::new(State {
            exchanges: exchanges
                .into_iter()
                .map(|exchange| (exchange, false))
                .collect(),
            ..State::default()
        }));
        LIVE.with(|live| {
            let mut live = live.borrow_mut();
            live.retain(|state| state.strong_count() > 0);
            live.push(Arc::downgrade(&state));
        });
        ReplayTransport { state }
    }

    /// Loads a scenario file from `crates/lycoris-github/tests/fixtures/<name>.json`, the
    /// fixtures shared by this crate and its dependants' tests.
    pub fn fixture(name: &str) -> Result<ReplayTransport, FixtureError> {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(format!("{name}.json"));
        ReplayTransport::from_file(&path)
    }

    /// Loads a scenario file from any path.
    pub fn from_file(path: &Path) -> Result<ReplayTransport, FixtureError> {
        let text = std::fs::read_to_string(path).map_err(|source| FixtureError::Read {
            path: path.to_owned(),
            source,
        })?;
        ReplayTransport::from_json(&text)
    }

    /// Parses a scenario from JSON text (handy for small scenarios written inside a test).
    pub fn from_json(json: &str) -> Result<ReplayTransport, FixtureError> {
        let file: FixtureFile = serde_json::from_str(json)?;
        let exchanges = file
            .exchanges
            .into_iter()
            .map(Exchange::from_fixture)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(ReplayTransport::new(exchanges))
    }

    /// Every request received so far, in order, matched or not.
    pub fn requests(&self) -> Vec<Request> {
        self.state.lock().requests.clone()
    }

    /// The requests that matched no exchange, as `METHOD url` lines.
    pub fn unmatched(&self) -> Vec<String> {
        self.state.lock().unmatched.clone()
    }

    /// The exchanges never served, as `METHOD url` lines. A finished scenario has none.
    pub fn unused(&self) -> Vec<String> {
        self.state
            .lock()
            .exchanges
            .iter()
            .filter(|(_, used)| !used)
            .map(|(exchange, _)| format!("{} {}", exchange.method, exchange.url))
            .collect()
    }

    /// Opts out of the drop-time check that no request went unmatched, with an explicit reason
    /// (for example, a test that uses an empty replay to simulate an unreachable API).
    pub fn allow_unmatched(&self, reason: &'static str) {
        self.state.lock().allow_unmatched = Some(reason);
    }

    /// Opts out of the drop-time check that every recorded exchange was used, with an explicit
    /// reason (for example, a test that stops early on an error or shares a multi-tab fixture).
    pub fn allow_unused(&self, reason: &'static str) {
        self.state.lock().allow_unused = Some(reason);
    }

    /// Asserts that no request went unmatched and no exchange went unused, unless opted out
    /// via [`Self::allow_unmatched`] or [`Self::allow_unused`]. Called automatically on drop.
    #[expect(
        clippy::panic,
        reason = "ReplayTransport is a test transport whose drop enforces strict replay"
    )]
    pub fn assert_strict(&self) {
        let failure = strict_failure(&self.state.lock());
        if let Some(failure) = failure {
            panic!("ReplayTransport strict check failed:\n{failure}");
        }
    }

    /// Runs [`Self::assert_strict`] on every transport created on this thread that is still
    /// alive, then stops tracking them, so a later call checks only newer transports.
    ///
    /// For test fixtures that cannot rely on `Drop`: a `#[gpui::test]` app keeps the services
    /// it was given alive past the end of the test, so their transports are never dropped.
    /// One panic lists every failing transport.
    pub fn assert_live_strict() {
        let live: Vec<Arc<Mutex<State>>> = LIVE.with(|live| {
            live.borrow_mut()
                .drain(..)
                .filter_map(|state| state.upgrade())
                .collect()
        });
        let failures: Vec<String> = live
            .iter()
            .filter_map(|state| strict_failure(&state.lock()))
            .collect();
        assert!(
            failures.is_empty(),
            "ReplayTransport strict check failed ({} of {} live transports):\n{}",
            failures.len(),
            live.len(),
            failures.join("\n")
        );
    }

    fn answer(&self, request: Request) -> Result<Response, TransportError> {
        let mut state = self.state.lock();
        let found = state
            .exchanges
            .iter_mut()
            .find(|(exchange, used)| !*used && exchange.matches(&request));
        let result = if let Some((exchange, used)) = found {
            *used = true;
            // As the HTTP transport does: a body past the request's limit is a failure.
            request
                .check_body_len(exchange.response.body.len())
                .map(|()| exchange.response.clone())
        } else {
            let line = format!("{} {}", request.method(), request.url());
            let body = serde_json::from_slice::<Value>(request.body_bytes()).ok();
            state
                .unmatched_detail
                .push(format!("{line}{}", operation_suffix(body.as_ref())));
            state.unmatched.push(line.clone());
            Err(TransportError::Other(
                format!("no recorded exchange matches {line}").into(),
            ))
        };
        state.requests.push(request);
        result
    }
}

impl Drop for ReplayTransport {
    fn drop(&mut self) {
        if std::thread::panicking() {
            return;
        }
        self.assert_strict();
    }
}

impl Transport for ReplayTransport {
    fn send(&self, request: Request) -> BoxFuture<'static, Result<Response, TransportError>> {
        futures::future::ready(self.answer(request)).boxed()
    }

    fn download(
        &self,
        request: Request,
        mut sink: Box<dyn DownloadSink>,
        mut progress: DownloadProgressFn,
    ) -> BoxFuture<'static, Result<Response, TransportError>> {
        // A download has no size cap, so the exchange is looked up under no limit.
        let answered = self.answer(request.max_bytes(u64::MAX));
        async move {
            let mut response = answered?;
            if !response.status.is_success() {
                return Ok(response);
            }
            let body = std::mem::take(&mut response.body);
            let total = Some(body.len() as u64);
            let mut received = 0_u64;
            for chunk in body.chunks(DOWNLOAD_CHUNK) {
                write_chunk(sink.as_mut(), chunk)?;
                received += chunk.len() as u64;
                progress(DownloadProgress { received, total });
            }
            Ok(response)
        }
        .boxed()
    }
}

impl Exchange {
    fn from_fixture(fixture: FixtureExchange) -> Result<Exchange, FixtureError> {
        let invalid = |what: String| FixtureError::Invalid(what);
        let request = fixture.request;
        let method = Method::from_bytes(request.method.as_bytes())
            .map_err(|_| invalid(format!("method {}", request.method)))?;
        let url = Url::parse(&request.url).map_err(|_| invalid(format!("url {}", request.url)))?;
        let headers = request
            .headers
            .into_iter()
            .map(|(name, value)| {
                HeaderName::from_bytes(name.as_bytes())
                    .map(|name| (name, value))
                    .map_err(|_| invalid(format!("request header {name}")))
            })
            .collect::<Result<Vec<_>, _>>()?;

        let response = fixture.response;
        let status = StatusCode::from_u16(response.status)
            .map_err(|_| invalid(format!("status {}", response.status)))?;
        let mut response_headers = HeaderMap::new();
        for (name, value) in response.headers {
            let name = HeaderName::from_bytes(name.as_bytes())
                .map_err(|_| invalid(format!("response header {name}")))?;
            let value = HeaderValue::from_str(&value)
                .map_err(|_| invalid(format!("value of response header {name}")))?;
            response_headers.append(name, value);
        }
        let body = match (
            response.body,
            response.body_text,
            response.body_bytes,
            response.body_fill,
        ) {
            (Some(json), None, None, None) => Bytes::from(json.to_string()),
            (None, Some(text), None, None) => Bytes::from(text),
            (None, None, Some(bytes), None) => Bytes::from(bytes),
            (None, None, None, Some(fill)) => Bytes::from(vec![fill.byte; fill.len]),
            (None, None, None, None) => Bytes::new(),
            _ => {
                return Err(invalid(
                    "a response has more than one of body, body_text, body_bytes and body_fill"
                        .to_owned(),
                ));
            }
        };
        Ok(Exchange {
            method,
            url,
            headers,
            body: request.body,
            form: request.form,
            response: Response {
                status,
                headers: response_headers,
                body,
            },
        })
    }

    fn matches(&self, request: &Request) -> bool {
        self.method == *request.method()
            && same_url(&self.url, request.url())
            && self.headers_match(request)
            && self.body_matches(request)
    }

    fn headers_match(&self, request: &Request) -> bool {
        let listed = self.headers.iter().all(|(name, expected)| {
            request
                .headers()
                .get(name)
                .and_then(|value| value.to_str().ok())
                == Some(expected.as_str())
        });
        let conditional_listed = self.headers.iter().any(|(name, _)| name == IF_NONE_MATCH);
        listed && conditional_listed == request.headers().contains_key(IF_NONE_MATCH)
    }

    fn body_matches(&self, request: &Request) -> bool {
        let body = request.body_bytes();
        let json_ok = self.body.as_ref().is_none_or(|expected| {
            serde_json::from_slice::<Value>(body).is_ok_and(|actual| is_subset(expected, &actual))
        });
        let form_ok = self.form.as_ref().is_none_or(|expected| {
            let is_form = request
                .headers()
                .get(CONTENT_TYPE)
                .is_some_and(|value| value.as_bytes() == b"application/x-www-form-urlencoded");
            let actual: BTreeMap<String, String> =
                url::form_urlencoded::parse(body).into_owned().collect();
            is_form
                && expected
                    .iter()
                    .all(|(key, value)| actual.get(key) == Some(value))
        });
        json_ok && form_ok
    }
}

/// Why `state` fails the strict check, or `None` when it passes: the unmatched requests and
/// the unused exchanges that were not opted out, one per line.
fn strict_failure(state: &State) -> Option<String> {
    let unmatched: &[String] = if state.allow_unmatched.is_none() {
        &state.unmatched_detail
    } else {
        &[]
    };
    let unused: Vec<String> = if state.allow_unused.is_none() {
        state
            .exchanges
            .iter()
            .filter(|(_, used)| !used)
            .map(|(exchange, _)| {
                format!(
                    "{} {}{}",
                    exchange.method,
                    exchange.url,
                    operation_suffix(exchange.body.as_ref())
                )
            })
            .collect()
    } else {
        Vec::new()
    };
    if unmatched.is_empty() && unused.is_empty() {
        return None;
    }
    Some(format!(
        "  unmatched ({}): {unmatched:#?}\n  unused ({}): {unused:#?}",
        unmatched.len(),
        unused.len()
    ))
}

/// ` [Operation]` for a GraphQL body naming its operation, otherwise nothing: every GraphQL
/// request shares one URL, so the name is what tells them apart in a failure.
fn operation_suffix(body: Option<&Value>) -> String {
    body.and_then(|body| body.get("operationName"))
        .and_then(Value::as_str)
        .map_or_default(|name| format!(" [{name}]"))
}

/// Same URL with the query compared as a set of pairs.
fn same_url(expected: &Url, actual: &Url) -> bool {
    let without_query = |url: &Url| {
        let mut url = url.clone();
        url.set_query(None);
        url
    };
    let pairs = |url: &Url| {
        let mut pairs: Vec<(String, String)> = url.query_pairs().into_owned().collect();
        pairs.sort();
        pairs
    };
    without_query(expected) == without_query(actual) && pairs(expected) == pairs(actual)
}

/// Whether every key of `expected` is in `actual` with a matching value (objects recurse;
/// everything else must be equal).
fn is_subset(expected: &Value, actual: &Value) -> bool {
    match (expected, actual) {
        (Value::Object(expected), Value::Object(actual)) => expected.iter().all(|(key, value)| {
            actual
                .get(key)
                .is_some_and(|actual| is_subset(value, actual))
        }),
        _ => expected == actual,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn get(url: &str) -> Request {
        Request::new(Method::GET, Url::parse(url).unwrap(), "test")
    }

    const SCENARIO: &str = r#"{"exchanges": [
        {"request": {"method": "GET", "url": "https://api.github.com/x?b=2&a=1"},
         "response": {"status": 200, "headers": {"etag": "\"1\""}, "body": {"n": 1}}},
        {"request": {"method": "GET", "url": "https://api.github.com/x?a=1&b=2", "headers": {"if-none-match": "\"1\""}},
         "response": {"status": 304}},
        {"request": {"method": "POST", "url": "https://api.github.com/graphql", "body": {"operationName": "Q", "variables": {"a": 1}}},
         "response": {"status": 200, "body_text": "ok"}}
    ]}"#;

    #[test]
    fn serves_each_exchange_once_in_order() {
        let replay = ReplayTransport::from_json(SCENARIO).unwrap();
        let first = replay
            .answer(get("https://api.github.com/x?a=1&b=2"))
            .unwrap();
        assert_eq!(first.status, StatusCode::OK);
        assert_eq!(first.body, Bytes::from_static(br#"{"n":1}"#));
        // The unconditional exchange is used up; a second unconditional request has no match.
        assert!(
            replay
                .answer(get("https://api.github.com/x?a=1&b=2"))
                .is_err()
        );
        let conditional = get("https://api.github.com/x?a=1&b=2")
            .header(IF_NONE_MATCH, HeaderValue::from_static("\"1\""));
        assert_eq!(
            replay.answer(conditional).unwrap().status,
            StatusCode::NOT_MODIFIED
        );
        assert_eq!(replay.unmatched(), ["GET https://api.github.com/x?a=1&b=2"]);
        assert_eq!(replay.unused(), ["POST https://api.github.com/graphql"]);
        assert_eq!(replay.requests().len(), 3);
        replay.allow_unmatched("tests that a reused unconditional request is recorded unmatched");
        replay.allow_unused("tests that the uncalled GraphQL exchange is reported unused");
    }

    #[test]
    fn json_bodies_match_as_subsets() {
        let replay = ReplayTransport::from_json(SCENARIO).unwrap();
        replay.allow_unmatched("tests that mismatched variables fail to match");
        replay.allow_unused("only exercises the GraphQL exchange of SCENARIO");
        let post = |body: &str| {
            Request::new(
                Method::POST,
                Url::parse("https://api.github.com/graphql").unwrap(),
                "q",
            )
            .body("application/json", body.to_owned())
        };
        assert!(
            replay
                .answer(post(r#"{"operationName":"Q","variables":{"a":2}}"#))
                .is_err()
        );
        let answered = replay
            .answer(post(
                r#"{"query":"query Q { x }","operationName":"Q","variables":{"a":1,"b":3}}"#,
            ))
            .unwrap();
        assert_eq!(answered.body, Bytes::from_static(b"ok"));
    }

    #[test]
    fn byte_bodies_are_served_as_written() {
        let replay = ReplayTransport::from_json(
            r#"{"exchanges": [{"request": {"method": "GET", "url": "https://camo.githubusercontent.com/a/b"},
                "response": {"status": 200, "body_bytes": [137, 80, 78, 71, 0, 255]}}]}"#,
        )
        .unwrap();
        let answered = replay
            .answer(get("https://camo.githubusercontent.com/a/b"))
            .unwrap();
        assert_eq!(
            answered.body,
            Bytes::from_static(&[137, 80, 78, 71, 0, 255])
        );
        let both = r#"{"exchanges": [{"request": {"method": "GET", "url": "https://x.example/"},
            "response": {"status": 200, "body_text": "a", "body_bytes": [1]}}]}"#;
        assert!(matches!(
            ReplayTransport::from_json(both),
            Err(FixtureError::Invalid(_))
        ));
    }

    #[test]
    fn a_download_serves_a_filled_body_in_slices_and_other_statuses_whole() {
        let replay = ReplayTransport::from_json(
            r#"{"exchanges": [
                {"request": {"method": "GET", "url": "https://blob.example/a.zip"},
                 "response": {"status": 200, "body_fill": {"byte": 7, "len": 150000}}},
                {"request": {"method": "GET", "url": "https://api.github.com/zip"},
                 "response": {"status": 302, "headers": {"location": "https://blob.example/a.zip"}, "body_text": "moved"}}
            ]}"#,
        )
        .unwrap();
        let sizes = Arc::new(Mutex::new(Vec::new()));
        let for_sink = sizes.clone();
        let sink = Box::new(move |chunk: &[u8]| {
            assert!(chunk.iter().all(|byte| *byte == 7));
            for_sink.lock().push(chunk.len());
            Ok(())
        });
        let last = Arc::new(Mutex::new(None));
        let for_progress = last.clone();
        let response = futures::executor::block_on(replay.download(
            get("https://blob.example/a.zip"),
            sink,
            Box::new(move |progress| *for_progress.lock() = Some(progress)),
        ))
        .unwrap();
        assert!(response.body.is_empty());
        assert_eq!(
            *sizes.lock(),
            [DOWNLOAD_CHUNK, DOWNLOAD_CHUNK, 150_000 - 2 * DOWNLOAD_CHUNK]
        );
        assert_eq!(
            *last.lock(),
            Some(DownloadProgress {
                received: 150_000,
                total: Some(150_000)
            })
        );

        let untouched = Box::new(|_: &[u8]| -> std::io::Result<()> {
            Err(std::io::Error::other("a redirect has no body for the sink"))
        });
        let redirect = futures::executor::block_on(replay.download(
            get("https://api.github.com/zip"),
            untouched,
            Box::new(|_| {}),
        ))
        .unwrap();
        assert_eq!(redirect.status, StatusCode::FOUND);
        assert_eq!(redirect.body, Bytes::from_static(b"moved"));
        assert_eq!(replay.unused(), Vec::<String>::new());
    }

    #[test]
    fn rejects_malformed_fixtures() {
        let bad = r#"{"exchanges": [{"request": {"method": "GET", "url": "not a url"}, "response": {"status": 200}}]}"#;
        assert!(matches!(
            ReplayTransport::from_json(bad),
            Err(FixtureError::Invalid(_))
        ));
    }

    #[test]
    #[should_panic(expected = "ReplayTransport strict check failed")]
    fn drop_panics_by_default_on_unmatched_request() {
        let replay = ReplayTransport::new(Vec::new());
        let _ = replay.answer(get("https://api.github.com/unexpected"));
    }

    #[test]
    #[should_panic(expected = "ReplayTransport strict check failed")]
    fn drop_panics_by_default_on_unused_exchange() {
        let _replay = ReplayTransport::from_json(SCENARIO).unwrap();
    }

    #[test]
    #[should_panic(
        expected = "unmatched (1): [\n    \"POST https://api.github.com/graphql [Stray]\","
    )]
    fn the_live_check_fails_a_transport_that_is_never_dropped() {
        let replay = Box::leak(Box::new(ReplayTransport::new(Vec::new())));
        let request = Request::new(
            Method::POST,
            Url::parse("https://api.github.com/graphql").unwrap(),
            "test",
        )
        .body("application/json", r#"{"operationName": "Stray"}"#);
        let _ = replay.answer(request);
        ReplayTransport::assert_live_strict();
    }

    #[test]
    fn the_live_check_passes_allowed_and_finished_transports_and_forgets_them() {
        let finished = ReplayTransport::new(Vec::new());
        let allowed = ReplayTransport::from_json(SCENARIO).unwrap();
        allowed.allow_unused("this test serves none of the scenario");
        let _ = allowed.answer(get("https://api.github.com/unexpected"));
        allowed.allow_unmatched("this test sends a request the scenario lacks");
        ReplayTransport::assert_live_strict();
        // Forgotten after one check: a failure added now is left to the drop check alone.
        let late = ReplayTransport::new(Vec::new());
        let _ = finished.answer(get("https://api.github.com/late"));
        ReplayTransport::assert_live_strict();
        drop(late);
        assert_eq!(finished.unmatched(), ["GET https://api.github.com/late"]);
        finished.allow_unmatched("the live check above already passed it over; spare the drop");
    }
}
