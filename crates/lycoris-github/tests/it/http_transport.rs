//! [`HttpTransport`] failures, sorted into the cases the UI tells apart, against local sockets:
//! nothing listening (offline), a listener that never answers (timeout), and a listener that
//! answers in plain text where TLS is expected (reachable but broken). Also the TLS setup
//! itself: aws-lc-rs with post-quantum key exchange first.

use std::io::{Read as _, Write as _};
use std::net::{SocketAddr, TcpListener};
use std::time::Duration;

use http::Method;
use lycoris_github::{
    HttpTransport, Request, Secret, Transport as _, TransportError, TransportOptions,
};
use url::Url;

use crate::support::{TOKEN, run};

#[expect(
    clippy::unwrap_used,
    reason = "a broken test helper should fail the test loudly"
)]
fn transport() -> HttpTransport {
    HttpTransport::with_options(TransportOptions {
        connect_timeout: Duration::from_millis(300),
        read_timeout: Duration::from_millis(300),
        ..TransportOptions::default()
    })
    .unwrap()
}

#[expect(
    clippy::unwrap_used,
    reason = "a broken test helper should fail the test loudly"
)]
fn request(address: SocketAddr) -> Request {
    let url = Url::parse(&format!("https://{address}/user")).unwrap();
    Request::new(Method::GET, url, "GET /user")
        .bearer(&Secret::new(TOKEN.to_owned()))
        .unwrap()
}

#[expect(
    clippy::unwrap_used,
    reason = "a broken test helper should fail the test loudly"
)]
fn local_listener() -> TcpListener {
    TcpListener::bind("127.0.0.1:0").unwrap()
}

/// A reader pauses between clicks; the connection must outlast the pause so the next click
/// skips the TCP and TLS handshakes (the pool used to drop it after 30 s).
/// That the options reach the client is the unit test `the_options_reach_the_client_builder`.
#[test]
fn default_keep_alive_options_outlast_a_pause() {
    let options = TransportOptions::default();
    assert!(
        options.pool_idle_timeout >= Duration::from_mins(5),
        "{options:?}"
    );
    assert!(
        options.keep_alive_interval < options.pool_idle_timeout
            && options.keep_alive_timeout < options.keep_alive_interval,
        "pings keep the idle connection open and close a dead one: {options:?}"
    );
}

#[test]
fn nothing_listening_is_a_connect_error() {
    let address = local_listener().local_addr().unwrap();
    // The listener is dropped, so the port refuses connections.
    let error = run(transport().send(request(address))).unwrap_err();
    assert!(matches!(error, TransportError::Connect(_)), "{error:?}");
    let printed = format!("{error:?} {error}");
    assert!(!printed.contains(TOKEN), "{printed}");
}

#[test]
fn a_listener_that_never_answers_times_out() {
    // The kernel completes the TCP handshake from the backlog; nobody ever answers the TLS
    // ClientHello.
    let listener = local_listener();
    let error = run(transport().send(request(listener.local_addr().unwrap()))).unwrap_err();
    assert!(matches!(error, TransportError::Timeout(_)), "{error:?}");
    drop(listener);
}

#[test]
fn a_server_that_is_not_tls_is_another_failure() {
    let listener = local_listener();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut hello = [0_u8; 512];
        let _ = stream.read(&mut hello);
        let _ = stream.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n");
        // Keep the socket open until the client gives up, so the failure is the reply itself.
        let _ = stream.read(&mut hello);
    });
    let error = run(transport().send(request(address))).unwrap_err();
    assert!(matches!(error, TransportError::Other(_)), "{error:?}");
    server.join().unwrap();
}

#[test]
fn tls_uses_aws_lc_rs_with_post_quantum_key_exchange_first() {
    let _transport = transport();
    // No process-wide provider: reqwest then builds every client on aws-lc-rs's default
    // provider, whose first key exchange group is the hybrid post-quantum one.
    assert!(rustls::crypto::CryptoProvider::get_default().is_none());
    let provider = rustls::crypto::aws_lc_rs::default_provider();
    assert_eq!(
        provider.kx_groups.first().map(|group| group.name()),
        Some(rustls::NamedGroup::X25519MLKEM768)
    );
}
