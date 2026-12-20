//! Strict replay reaches every app test. A `#[gpui::test]` app keeps its services alive past
//! the end of the test, so a `ReplayTransport` it was given is never dropped and its own drop
//! check never runs; `support::test_services` checks every live transport when the test ends
//! instead. These tests prove that check fails a test whose GitHub traffic differs from its
//! fixture even though the test itself asserts nothing, and passes one whose traffic matches.
//!
//! Each test opens a window over the app, as real tests do, so the app and its transport stay
//! alive to the end and the transport's own drop check cannot be what fails it: the expected
//! panic is the end-of-test check's own wording (`… live transports):`), which the drop check
//! does not print. A plain `#[test]` with its own dispatcher is checked by its
//! [`ReplayCheckOnDrop`] guard instead, proved the same way.

use std::sync::Arc;

use futures::FutureExt as _;
use gpui::TestAppContext;
use gpui::http_client::Url;
use gpui::http_client::http::Method;
use lycoris_app::Shell;
use lycoris_github::{ReplayTransport, Request, Transport};

use crate::support::{ReplayCheckOnDrop, test_services};

const REPO: &str = "https://api.github.com/repos/ada/widgets";

/// One exchange: `GET url` answered with an empty object.
fn get(url: &str) -> String {
    format!(
        r#"{{ "request": {{ "method": "GET", "url": "{url}" }}, "response": {{ "status": 200, "body": {{}} }} }}"#
    )
}

/// Starts the app with `transport` as its GitHub transport and opens its window (which keeps
/// the app, and so the transport, alive past the end of the test).
fn app_over(transport: &Arc<ReplayTransport>, cx: &mut TestAppContext) {
    let for_app = transport.clone();
    cx.update(|cx| {
        let mut services = test_services(None, None, cx);
        services.transport = for_app;
        lycoris_app::init(services, cx);
    });
    let (_shell, cx) = cx.add_window_view(Shell::new);
    cx.run_until_parked();
}

/// The app over a replay of `exchanges`, which then sends `GET REPO` through that transport,
/// as a feature would. The test keeps no handle to the transport: only the app holds it.
fn app_asking_for_the_repository(exchanges: &[String], cx: &mut TestAppContext) {
    let transport = Arc::new(
        ReplayTransport::from_json(&format!(r#"{{ "exchanges": [{}] }}"#, exchanges.join(",")))
            .unwrap(),
    );
    app_over(&transport, cx);
    let request = Request::new(Method::GET, Url::parse(REPO).unwrap(), "test");
    let _answer = transport.send(request).now_or_never();
    drop(transport);
    cx.run_until_parked();
}

#[gpui::test]
fn traffic_that_matches_the_fixture_passes(cx: &mut TestAppContext) {
    app_asking_for_the_repository(&[get(REPO)], cx);
}

#[gpui::test]
#[should_panic(
    expected = "live transports):\n  unmatched (1): [\n    \"GET https://api.github.com/repos/ada/widgets\","
)]
fn a_request_the_fixture_lacks_fails_the_test_when_it_ends(cx: &mut TestAppContext) {
    app_asking_for_the_repository(&[], cx);
}

#[gpui::test]
#[should_panic(
    expected = "live transports):\n  unmatched (0): []\n  unused (1): [\n    \"GET https://api.github.com/repos/ada/widgets/pulls\","
)]
fn an_exchange_never_asked_for_fails_the_test_when_it_ends(cx: &mut TestAppContext) {
    app_asking_for_the_repository(&[get(REPO), get(&format!("{REPO}/pulls"))], cx);
}

#[gpui::test]
fn a_reason_given_lets_a_transport_end_loose(cx: &mut TestAppContext) {
    let transport = Arc::new(ReplayTransport::new(Vec::new()));
    transport.allow_unmatched("this test sends a request no fixture serves, on purpose");
    app_over(&transport, cx);
    let request = Request::new(Method::GET, Url::parse(REPO).unwrap(), "test");
    let _answer = transport.send(request).now_or_never();
    assert_eq!(transport.unmatched(), [format!("GET {REPO}")]);
}

/// A plain `#[test]` building its own dispatcher (as `ui_layout.rs` does) has no
/// `#[gpui::test]` teardown to fire the hook; its guard checks instead.
#[test]
#[should_panic(
    expected = "live transports):\n  unmatched (1): [\n    \"GET https://api.github.com/repos/ada/widgets\","
)]
fn a_plain_test_with_its_own_dispatcher_is_checked_by_its_guard() {
    let mut cx = TestAppContext::build(gpui::TestDispatcher::new(0), None);
    // Declared after the app, so it is dropped (and checks) first.
    let _check = ReplayCheckOnDrop;
    app_asking_for_the_repository(&[], &mut cx);
}
