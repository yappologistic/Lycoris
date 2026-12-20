//! The OAuth device flow over recorded exchanges: success after pending and `slow_down`, each
//! way it ends without a token, and refreshing an expiring token.

use std::sync::Arc;
use std::time::Duration;

use lycoris_github::auth::{DEFAULT_SCOPES, DeviceFlow, DeviceFlowError, DevicePoll};
use lycoris_github::{Host, ReplayTransport, Secret};

use crate::support::{assert_finished, run};

const CLIENT_ID: &str = "Iv1.0123456789abcdef";

#[expect(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a missing fixture should fail the test loudly"
)]
fn flow(fixture: &str) -> (DeviceFlow, Arc<ReplayTransport>) {
    let replay = Arc::new(ReplayTransport::fixture(fixture).expect("fixture loads"));
    let flow = DeviceFlow::new(Host::new("github.com").unwrap(), CLIENT_ID, replay.clone());
    (flow, replay)
}

#[test]
fn polling_waits_out_pending_and_slow_down_then_yields_the_token() {
    let (flow, replay) = flow("device_flow");
    let mut authorization = run(flow.start(DEFAULT_SCOPES)).unwrap();
    assert_eq!(authorization.user_code, "WDJB-MJHT");
    assert_eq!(
        authorization.verification_uri,
        "https://github.com/login/device"
    );
    assert_eq!(authorization.expires_in, Duration::from_mins(15));
    assert_eq!(authorization.interval(), Duration::from_secs(5));

    let first = run(flow.poll(&mut authorization)).unwrap();
    assert!(matches!(first, DevicePoll::Pending), "{first:?}");
    assert_eq!(authorization.interval(), Duration::from_secs(5));

    let second = run(flow.poll(&mut authorization)).unwrap();
    assert!(matches!(second, DevicePoll::Pending), "{second:?}");
    assert_eq!(
        authorization.interval(),
        Duration::from_secs(10),
        "slow_down raises the interval"
    );

    let DevicePoll::Authorized(token) = run(flow.poll(&mut authorization)).unwrap() else {
        panic!("the third poll is approved");
    };
    assert_eq!(
        token.access_token.expose(),
        "gho_FAKEdeviceflowaccesstoken000000000000"
    );
    assert_eq!(
        token.scopes.as_slice(),
        ["read:org", "repo", "user:email", "workflow"]
    );
    assert_eq!(token.expires_in, Some(Duration::from_secs(28_800)));
    assert!(token.refresh_token.is_some());
    assert_eq!(
        token.refresh_token_expires_in,
        Some(Duration::from_hours(4_416))
    );

    // Neither the device code nor the tokens show in Debug output.
    let printed = format!("{authorization:?} {token:?}");
    assert!(!printed.contains("3584d835"), "{printed}");
    assert!(!printed.contains("FAKE"), "{printed}");
    for request in replay.requests() {
        assert_eq!(request.headers()["accept"], "application/json");
        assert!(!format!("{request:?}").contains("3584d835"));
    }
    assert_finished(&replay);
}

#[test]
fn expired_codes_end_the_flow() {
    let (flow, replay) = flow("device_flow_expired");
    let mut authorization = run(flow.start(DEFAULT_SCOPES)).unwrap();
    let error = run(flow.poll(&mut authorization)).unwrap_err();
    assert!(matches!(error, DeviceFlowError::Expired), "{error:?}");
    assert_finished(&replay);
}

#[test]
fn cancelling_on_github_ends_the_flow() {
    let (flow, replay) = flow("device_flow_denied");
    let mut authorization = run(flow.start(DEFAULT_SCOPES)).unwrap();
    let error = run(flow.poll(&mut authorization)).unwrap_err();
    assert!(matches!(error, DeviceFlowError::Denied), "{error:?}");
    assert_finished(&replay);
}

#[test]
fn an_app_without_device_flow_fails_at_start() {
    let (flow, replay) = flow("device_flow_disabled");
    let error = run(flow.start(DEFAULT_SCOPES)).unwrap_err();
    assert!(matches!(error, DeviceFlowError::Disabled), "{error:?}");
    assert_finished(&replay);
}

#[test]
fn other_oauth_errors_keep_githubs_code() {
    let (flow, replay) = flow("device_flow_wrong_client");
    let mut authorization = run(flow.start(DEFAULT_SCOPES)).unwrap();
    let error = run(flow.poll(&mut authorization)).unwrap_err();
    assert!(
        matches!(&error, DeviceFlowError::Rejected { code, .. } if code == "incorrect_client_credentials"),
        "{error:?}"
    );
    assert_finished(&replay);
}

#[test]
fn a_refresh_token_works_once() {
    let (flow, replay) = flow("token_refresh");
    let old = Secret::new("ghr_FAKEoldrefreshtoken".to_owned());

    let token = run(flow.refresh(&old)).unwrap();
    assert_eq!(
        token.access_token.expose(),
        "gho_FAKErefreshedaccesstoken000000000000"
    );
    assert_eq!(
        token.refresh_token.as_ref().map(Secret::expose),
        Some("ghr_FAKEnewrefreshtoken")
    );
    assert_eq!(token.scopes.as_slice(), ["repo"]);

    let error = run(flow.refresh(&old)).unwrap_err();
    assert!(
        matches!(error, DeviceFlowError::BadRefreshToken),
        "{error:?}"
    );
    assert!(!format!("{:?}", replay.requests()).contains("oldrefresh"));
    assert_finished(&replay);
}

#[test]
fn a_host_asking_for_endless_waits_gets_bounded_ones() {
    // An Enterprise host the user typed controls these numbers; the largest
    // ones once overflowed the slow_down step (a panic) and any deadline built from them.
    let code = serde_json::json!({
        "device_code": "d", "user_code": "WDJB-MJHT",
        "verification_uri": "https://ghe.example.com/login/device",
        "expires_in": u64::MAX, "interval": u64::MAX
    });
    let slow_down = serde_json::json!({ "error": "slow_down" });
    let zero = serde_json::json!({ "error": "slow_down", "interval": 0 });
    let exchange = |url: &str, body: &serde_json::Value| {
        serde_json::json!({
            "request": { "method": "POST", "url": url },
            "response": { "status": 200, "headers": {}, "body": body }
        })
    };
    let token_url = "https://github.com/login/oauth/access_token";
    let fixture = serde_json::json!({
        "description": "Device codes with absurd numbers, then slow_down without and with a zero interval.",
        "exchanges": [
            exchange("https://github.com/login/device/code", &code),
            exchange(token_url, &slow_down),
            exchange(token_url, &zero),
        ]
    });
    let replay = Arc::new(ReplayTransport::from_json(&fixture.to_string()).unwrap());
    let flow = DeviceFlow::new(Host::new("github.com").unwrap(), CLIENT_ID, replay.clone());
    let mut authorization = run(flow.start(DEFAULT_SCOPES)).unwrap();
    assert_eq!(authorization.expires_in, Duration::from_hours(1));
    assert_eq!(authorization.interval(), Duration::from_mins(5));
    let polled = run(flow.poll(&mut authorization)).unwrap();
    assert!(matches!(polled, DevicePoll::Pending), "{polled:?}");
    assert_eq!(
        authorization.interval(),
        Duration::from_mins(5),
        "no overflow"
    );
    run(flow.poll(&mut authorization)).unwrap();
    assert_eq!(
        authorization.interval(),
        Duration::from_secs(1),
        "never a tight loop"
    );
    assert_finished(&replay);
}
