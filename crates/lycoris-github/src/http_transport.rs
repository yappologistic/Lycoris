//! [`HttpTransport`]: the production transport, reqwest over rustls on a private Tokio runtime.
//!
//! GPUI has its own executors and no Tokio, while reqwest needs a Tokio reactor. The transport
//! therefore owns a one-worker Tokio runtime and spawns every request onto it; the future it
//! hands back only awaits the spawned task, so callers can poll it from any executor. Dropping
//! that future aborts the task, which cancels the request.
//!
//! TLS is rustls with the aws-lc-rs provider, which reqwest's `rustls` feature uses when no
//! process-wide provider is installed (none is). Key exchange prefers the hybrid post-quantum
//! group X25519MLKEM768, which protects recorded traffic against later decryption.
//! Certificates are verified against the system trust store (reqwest's platform verifier); only
//! HTTPS is allowed. reqwest strips `Authorization` on redirects to another host, port or
//! scheme.
//!
//! An image request ([`Request::image`]) goes through a second client whose redirects stay on
//! GitHub's image hosts (`image_hosts` module docs, "Redirects") and which sends no `Referer`;
//! API requests follow redirects anywhere HTTPS (a job's log redirects to Azure blob storage).
//! The image client has its own pool: images come from other hosts than the API anyway.
//!
//! # Downloads
//!
//! [`Transport::download`] goes through a third client that follows no redirect at all: the
//! caller gets the 302 back and asks for its `Location` itself, without the token (an
//! artifact's signed URL is its own credential). A 2xx body is handed to the sink chunk by
//! chunk as reqwest yields it, so memory holds one chunk however large the file, and nothing
//! caps its size. The sink writes a file, so each write runs under
//! `tokio::task::block_in_place`: the runtime's one worker hands its other requests to a
//! fresh thread instead of making them wait for the disk.
//!
//! [`HttpTransport::clock`] gives the [`Scheduler`](crate::Scheduler) its production
//! [`Clock`]: wall time, with sleeps on the same runtime.
//!
//! # Keeping the connection warm
//!
//! Most clicks follow a pause of reading, and a fresh connection costs DNS, TCP and a TLS 1.3
//! handshake (one to two extra round trips, roughly 100–300 ms) before the request itself. So
//! the pool keeps an idle connection for [`TransportOptions::pool_idle_timeout`] (5 minutes),
//! and HTTP/2 pings every [`TransportOptions::keep_alive_interval`] keep it open through idle
//! stretches (pings are connection frames, not API requests, so they count against no rate
//! limit). A ping left unanswered for [`TransportOptions::keep_alive_timeout`] closes the
//! connection, so a dead network is noticed instead of waited on. HTTP/2 stays on: the
//! concurrent reads of one screen (at most [`MAX_READS_IN_FLIGHT`](crate::MAX_READS_IN_FLIGHT)
//! per host) share that one connection instead of opening one each.

use std::error::Error as _;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use chrono::{DateTime, Utc};
use futures::FutureExt as _;
use futures::future::BoxFuture;
use tokio::runtime::{Handle, Runtime};
use tokio::task::JoinHandle;

use crate::image_hosts;
use crate::schedule::Clock;
use crate::transport::{
    BoxError, DownloadProgress, DownloadProgressFn, DownloadSink, Request, Response, Transport,
    TransportError, write_chunk,
};

/// Timeouts and connection keep-alive for [`HttpTransport`] (module docs: "Keeping the
/// connection warm").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransportOptions {
    /// Longest wait for a connection, TLS handshake included.
    pub connect_timeout: Duration,
    /// Longest silence while waiting for response bytes. There is no limit on the total time,
    /// so a large download that keeps arriving is never cut off.
    pub read_timeout: Duration,
    /// How long an idle connection stays in the pool for the next request.
    pub pool_idle_timeout: Duration,
    /// How often an HTTP/2 ping goes out on an open connection, idle or not.
    pub keep_alive_interval: Duration,
    /// How long an unanswered ping waits before the connection is closed.
    pub keep_alive_timeout: Duration,
}

impl Default for TransportOptions {
    fn default() -> Self {
        TransportOptions {
            connect_timeout: Duration::from_secs(10),
            read_timeout: Duration::from_secs(30),
            pool_idle_timeout: Duration::from_mins(5),
            keep_alive_interval: Duration::from_secs(30),
            keep_alive_timeout: Duration::from_secs(20),
        }
    }
}

/// The HTTP client could not be created (the runtime thread or the TLS setup failed).
#[derive(Debug, thiserror::Error)]
#[error("could not start the HTTP client")]
pub struct TransportInitError(#[source] BoxError);

/// Sends requests over HTTPS with reqwest. One per application: it keeps a connection pool
/// (HTTP/2, one connection per host) and a runtime thread.
#[derive(Debug)]
pub struct HttpTransport {
    client: reqwest::Client,
    /// For [`Request::image`]: redirects only to GitHub's image hosts, no `Referer`.
    image_client: reqwest::Client,
    /// For [`Transport::download`]: follows no redirect (module docs, "Downloads").
    download_client: reqwest::Client,
    handle: Handle,
    // Dropped last: shuts the runtime down once the client is gone.
    _runtime: RuntimeGuard,
}

impl HttpTransport {
    /// A transport with the default options (connect 10 s, read 30 s, idle connections kept
    /// 5 minutes with a ping every 30 s).
    pub fn new() -> Result<HttpTransport, TransportInitError> {
        HttpTransport::with_options(TransportOptions::default())
    }

    /// A transport with the given options.
    pub fn with_options(options: TransportOptions) -> Result<HttpTransport, TransportInitError> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .thread_name("lycoris-http")
            .enable_io()
            .enable_time()
            .build()
            .map_err(|error| TransportInitError(error.into()))?;
        let client = configure(reqwest::Client::builder(), &options)
            .build()
            .map_err(|error| TransportInitError(error.into()))?;
        let image_client = configure(reqwest::Client::builder(), &options)
            .redirect(image_redirects())
            .referer(false)
            .build()
            .map_err(|error| TransportInitError(error.into()))?;
        let download_client = configure(reqwest::Client::builder(), &options)
            .redirect(reqwest::redirect::Policy::none())
            .referer(false)
            .build()
            .map_err(|error| TransportInitError(error.into()))?;
        Ok(HttpTransport {
            client,
            image_client,
            download_client,
            handle: runtime.handle().clone(),
            _runtime: RuntimeGuard(Some(runtime)),
        })
    }

    /// The wall clock, sleeping on this transport's runtime: the clock the app's
    /// [`Scheduler`](crate::Scheduler) runs on. Sleeps end early (at once) if the transport
    /// has been dropped, which only happens when the app quits.
    pub fn clock(&self) -> RuntimeClock {
        RuntimeClock {
            handle: self.handle.clone(),
        }
    }
}

/// The settings [`HttpTransport`] gives its HTTP client builder. A trait so a test can record
/// them: reqwest's builder does not show its pool and keep-alive settings.
trait ClientSettings: Sized {
    fn https_only(self, enabled: bool) -> Self;
    fn connect_timeout(self, timeout: Duration) -> Self;
    fn read_timeout(self, timeout: Duration) -> Self;
    fn pool_idle_timeout(self, timeout: Duration) -> Self;
    fn http2_keep_alive_interval(self, interval: Duration) -> Self;
    fn http2_keep_alive_while_idle(self, enabled: bool) -> Self;
    fn http2_keep_alive_timeout(self, timeout: Duration) -> Self;
    fn tcp_keepalive(self, interval: Duration) -> Self;
}

impl ClientSettings for reqwest::ClientBuilder {
    fn https_only(self, enabled: bool) -> Self {
        reqwest::ClientBuilder::https_only(self, enabled)
    }
    fn connect_timeout(self, timeout: Duration) -> Self {
        reqwest::ClientBuilder::connect_timeout(self, timeout)
    }
    fn read_timeout(self, timeout: Duration) -> Self {
        reqwest::ClientBuilder::read_timeout(self, timeout)
    }
    fn pool_idle_timeout(self, timeout: Duration) -> Self {
        reqwest::ClientBuilder::pool_idle_timeout(self, timeout)
    }
    fn http2_keep_alive_interval(self, interval: Duration) -> Self {
        reqwest::ClientBuilder::http2_keep_alive_interval(self, interval)
    }
    fn http2_keep_alive_while_idle(self, enabled: bool) -> Self {
        reqwest::ClientBuilder::http2_keep_alive_while_idle(self, enabled)
    }
    fn http2_keep_alive_timeout(self, timeout: Duration) -> Self {
        reqwest::ClientBuilder::http2_keep_alive_timeout(self, timeout)
    }
    fn tcp_keepalive(self, interval: Duration) -> Self {
        reqwest::ClientBuilder::tcp_keepalive(self, interval)
    }
}

/// `builder` with HTTPS only, `options`' timeouts and the connection kept warm (module docs).
fn configure<B: ClientSettings>(builder: B, options: &TransportOptions) -> B {
    builder
        .https_only(true)
        .connect_timeout(options.connect_timeout)
        .read_timeout(options.read_timeout)
        .pool_idle_timeout(options.pool_idle_timeout)
        .http2_keep_alive_interval(options.keep_alive_interval)
        .http2_keep_alive_while_idle(true)
        .http2_keep_alive_timeout(options.keep_alive_timeout)
        .tcp_keepalive(options.keep_alive_interval)
}

/// The most redirects one request follows (reqwest's default).
const MAX_REDIRECTS: usize = 10;

/// An image request was redirected off GitHub's image hosts.
#[derive(Debug, thiserror::Error)]
#[error("an image request was redirected off GitHub's image hosts")]
struct ImageRedirectRefused;

/// Which of the transport's two clients sends a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sender {
    /// Follows any HTTPS redirect.
    Api,
    /// Follows redirects only to GitHub's image hosts.
    Image,
}

fn client_of(request: &Request) -> Sender {
    if request.is_image() {
        Sender::Image
    } else {
        Sender::Api
    }
}

/// The redirect rule of the image client: at most [`MAX_REDIRECTS`], each to one of GitHub's
/// image hosts for where the chain started.
fn image_redirects() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        // `previous` starts with the first URL, which was not a redirect.
        if attempt.previous().len() > MAX_REDIRECTS {
            return attempt.error(ImageRedirectRefused);
        }
        if image_hosts::may_follow_image_redirect(attempt.url(), attempt.previous()) {
            attempt.follow()
        } else {
            attempt.error(ImageRedirectRefused)
        }
    })
}

/// Wall time with sleeps on the HTTP runtime; see [`HttpTransport::clock`].
#[derive(Debug, Clone)]
pub struct RuntimeClock {
    handle: Handle,
}

impl Clock for RuntimeClock {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }

    fn sleep(&self, duration: Duration) -> BoxFuture<'static, ()> {
        let task = self.handle.spawn(async move {
            tokio::time::sleep(duration).await;
            Ok::<(), TransportError>(())
        });
        AbortOnDrop(task).map(drop).boxed()
    }
}

impl Transport for HttpTransport {
    fn send(&self, request: Request) -> BoxFuture<'static, Result<Response, TransportError>> {
        let client = match client_of(&request) {
            Sender::Api => &self.client,
            Sender::Image => &self.image_client,
        };
        let task = self.handle.spawn(execute(client.clone(), request));
        AbortOnDrop(task).boxed()
    }

    fn download(
        &self,
        request: Request,
        sink: Box<dyn DownloadSink>,
        progress: DownloadProgressFn,
    ) -> BoxFuture<'static, Result<Response, TransportError>> {
        let client = self.download_client.clone();
        let task = self
            .handle
            .spawn(execute_download(client, request, sink, progress));
        AbortOnDrop(task).boxed()
    }
}

/// A response body that arrives in pieces. A trait so the streaming loop can be tested
/// without a server: reqwest's response is the production source.
trait Chunks {
    /// The next piece of the body, `None` at its end.
    async fn next_chunk(&mut self) -> Result<Option<bytes::Bytes>, TransportError>;
}

impl Chunks for reqwest::Response {
    async fn next_chunk(&mut self) -> Result<Option<bytes::Bytes>, TransportError> {
        self.chunk().await.map_err(classify)
    }
}

/// Hands each chunk of `body` to `sink` as it arrives and tells `progress` the running total.
/// Nothing is kept between chunks, so memory holds one chunk however long the body is.
async fn stream_into<C: Chunks>(
    body: &mut C,
    total: Option<u64>,
    sink: &mut dyn DownloadSink,
    progress: &mut DownloadProgressFn,
) -> Result<(), TransportError> {
    let mut received = 0_u64;
    while let Some(chunk) = body.next_chunk().await? {
        write_chunk(sink, &chunk)?;
        received = received.saturating_add(u64::try_from(chunk.len()).unwrap_or(u64::MAX));
        progress(DownloadProgress { received, total });
    }
    Ok(())
}

/// A sink whose writes leave the runtime's worker free for other requests (module docs,
/// "Downloads").
struct OffWorker(Box<dyn DownloadSink>);

impl DownloadSink for OffWorker {
    fn write(&mut self, chunk: &[u8]) -> std::io::Result<()> {
        tokio::task::block_in_place(|| self.0.write(chunk))
    }
}

async fn execute_download(
    client: reqwest::Client,
    request: Request,
    sink: Box<dyn DownloadSink>,
    mut progress: DownloadProgressFn,
) -> Result<Response, TransportError> {
    let mut response = client
        .request(request.method().clone(), request.url().as_str())
        .headers(request.headers().clone())
        .body(request.body_bytes().clone())
        .send()
        .await
        .map_err(classify)?;
    let status = response.status();
    let headers = response.headers().clone();
    if !status.is_success() {
        // A redirect or an error: small, and the caller reads it.
        let mut body = Vec::new();
        while let Some(chunk) = response.next_chunk().await? {
            append_within(&request, &mut body, &chunk)?;
        }
        return Ok(Response {
            status,
            headers,
            body: body.into(),
        });
    }
    let total = response.content_length();
    let mut sink = OffWorker(sink);
    stream_into(&mut response, total, &mut sink, &mut progress).await?;
    Ok(Response {
        status,
        headers,
        body: bytes::Bytes::new(),
    })
}

async fn execute(client: reqwest::Client, request: Request) -> Result<Response, TransportError> {
    let mut response = client
        .request(request.method().clone(), request.url().as_str())
        .headers(request.headers().clone())
        .body(request.body_bytes().clone())
        .send()
        .await
        .map_err(classify)?;
    let status = response.status();
    let headers = response.headers().clone();
    // Chunk by chunk, so a body past the request's limit stops the read instead of filling
    // memory first.
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(classify)? {
        append_within(&request, &mut body, &chunk)?;
    }
    Ok(Response {
        status,
        headers,
        body: body.into(),
    })
}

/// Appends `chunk` to `body`, or fails with [`BodyTooLarge`](crate::BodyTooLarge) when that
/// would pass `request`'s limit (nothing is appended then).
fn append_within(
    request: &Request,
    body: &mut Vec<u8>,
    chunk: &[u8],
) -> Result<(), TransportError> {
    request.check_body_len(body.len().saturating_add(chunk.len()))?;
    body.extend_from_slice(chunk);
    Ok(())
}

/// Sorts a reqwest failure into the three cases the UI distinguishes. A timeout wins over a
/// connection error (a connect timeout is both). A TLS failure also surfaces as a connection
/// error in reqwest, but a server that answers with a bad certificate is reachable, so it is
/// `Other`, not "Offline".
fn classify(error: reqwest::Error) -> TransportError {
    if error.is_timeout() {
        TransportError::Timeout(error.into())
    } else if error.is_connect() && !is_tls_failure(&error) {
        TransportError::Connect(error.into())
    } else {
        TransportError::Other(error.into())
    }
}

/// Whether a rustls error is anywhere in the source chain. TLS errors arrive wrapped in
/// `io::Error`s (hyper's connector wraps rustls's own `io::Error` once more), and an
/// `io::Error`'s `source()` skips what it wraps, so those layers are unwrapped by hand.
fn is_tls_failure(error: &reqwest::Error) -> bool {
    let mut source = error.source();
    while let Some(current) = source {
        if current.is::<rustls::Error>() {
            return true;
        }
        source = match current.downcast_ref::<std::io::Error>() {
            Some(io) => io
                .get_ref()
                .map(|inner| inner as &(dyn std::error::Error + 'static)),
            None => current.source(),
        };
    }
    false
}

/// A spawned task that is aborted when its future is dropped.
struct AbortOnDrop<T>(JoinHandle<Result<T, TransportError>>);

impl<T> Future for AbortOnDrop<T> {
    type Output = Result<T, TransportError>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        self.0.poll_unpin(cx).map(|joined| match joined {
            Ok(result) => result,
            Err(error) => Err(TransportError::Other(error.into())),
        })
    }
}

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Shuts the runtime down without waiting for in-flight requests, so dropping the transport
/// never blocks the thread that drops it.
#[derive(Debug)]
struct RuntimeGuard(Option<Runtime>);

impl Drop for RuntimeGuard {
    fn drop(&mut self) {
        if let Some(runtime) = self.0.take() {
            runtime.shutdown_background();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_requests_go_through_the_client_that_keeps_redirects_on_github() {
        let url = url::Url::parse("https://camo.githubusercontent.com/ab/cd").unwrap();
        let api = Request::new(http::Method::GET, url, "GET image");
        assert_eq!(client_of(&api.clone().image()), Sender::Image);
        assert_eq!(client_of(&api), Sender::Api);
    }

    #[test]
    fn a_body_stops_at_the_first_chunk_past_the_limit() {
        let url = url::Url::parse("https://example.com/a.png").unwrap();
        let request = Request::new(http::Method::GET, url, "GET image").max_bytes(5);
        let mut body = Vec::new();
        append_within(&request, &mut body, b"abc").unwrap();
        append_within(&request, &mut body, b"de").unwrap();
        let error = append_within(&request, &mut body, b"f").unwrap_err();
        assert!(error.is_body_too_large(), "{error:?}");
        assert_eq!(body, b"abcde", "the chunk past the limit is never kept");
        assert_eq!(error.to_string(), "the request failed");
    }

    /// A body of `count` chunks of `len` bytes each, made as they are asked for.
    struct Synthetic {
        left: usize,
        len: usize,
    }

    impl Chunks for Synthetic {
        fn next_chunk(
            &mut self,
        ) -> impl Future<Output = Result<Option<bytes::Bytes>, TransportError>> {
            let chunk = (self.left > 0).then(|| {
                self.left -= 1;
                bytes::Bytes::from(vec![7_u8; self.len])
            });
            std::future::ready(Ok(chunk))
        }
    }

    /// Speed: a 64 MB body reaches the sink chunk by chunk, with a progress report per
    /// chunk, and no piece larger than one chunk ever exists: the body is never whole in
    /// memory.
    #[test]
    fn a_large_download_reaches_the_sink_one_chunk_at_a_time() {
        const CHUNK: usize = 64 * 1024;
        const CHUNKS: usize = 1024;
        let seen = std::sync::Arc::new(parking_lot::Mutex::new((0_usize, 0_usize, 0_u64)));
        let for_sink = seen.clone();
        let mut sink = move |chunk: &[u8]| {
            let mut seen = for_sink.lock();
            seen.0 += 1;
            seen.1 = seen.1.max(chunk.len());
            seen.2 += chunk.len() as u64;
            Ok(())
        };
        let reports = std::sync::Arc::new(parking_lot::Mutex::new(Vec::new()));
        let for_progress = reports.clone();
        let mut progress: DownloadProgressFn =
            Box::new(move |progress| for_progress.lock().push(progress));
        let mut body = Synthetic {
            left: CHUNKS,
            len: CHUNK,
        };
        let total = (CHUNK * CHUNKS) as u64;
        futures::executor::block_on(stream_into(
            &mut body,
            Some(total),
            &mut sink,
            &mut progress,
        ))
        .unwrap();
        let (writes, largest, bytes) = *seen.lock();
        assert_eq!(
            writes, CHUNKS,
            "one write per chunk, never one for the body"
        );
        assert_eq!(largest, CHUNK, "no write is larger than a chunk");
        assert_eq!(bytes, total);
        let reports = reports.lock();
        assert_eq!(reports.len(), CHUNKS);
        assert_eq!(
            reports.first().copied(),
            Some(DownloadProgress {
                received: CHUNK as u64,
                total: Some(total)
            }),
            "progress starts with the first chunk, before the body ended"
        );
        assert_eq!(reports.last().map(|last| last.received), Some(total));
    }

    #[test]
    fn a_failing_sink_stops_the_stream_at_that_chunk() {
        let mut taken = 0;
        let mut sink = move |_: &[u8]| {
            taken += 1;
            if taken == 3 {
                Err(std::io::Error::other("disk full"))
            } else {
                Ok(())
            }
        };
        let mut body = Synthetic { left: 10, len: 8 };
        let mut progress: DownloadProgressFn = Box::new(|_| {});
        let error =
            futures::executor::block_on(stream_into(&mut body, None, &mut sink, &mut progress))
                .unwrap_err();
        assert!(error.sink_failure().is_some(), "{error:?}");
        assert_eq!(body.left, 7, "nothing is read past the refused chunk");
    }

    /// Records each setting by name.
    #[derive(Default)]
    struct Recorded(Vec<(&'static str, String)>);

    impl Recorded {
        fn with(mut self, name: &'static str, value: impl std::fmt::Debug) -> Self {
            self.0.push((name, format!("{value:?}")));
            self
        }
    }

    impl ClientSettings for Recorded {
        fn https_only(self, enabled: bool) -> Self {
            self.with("https_only", enabled)
        }
        fn connect_timeout(self, timeout: Duration) -> Self {
            self.with("connect_timeout", timeout)
        }
        fn read_timeout(self, timeout: Duration) -> Self {
            self.with("read_timeout", timeout)
        }
        fn pool_idle_timeout(self, timeout: Duration) -> Self {
            self.with("pool_idle_timeout", timeout)
        }
        fn http2_keep_alive_interval(self, interval: Duration) -> Self {
            self.with("http2_keep_alive_interval", interval)
        }
        fn http2_keep_alive_while_idle(self, enabled: bool) -> Self {
            self.with("http2_keep_alive_while_idle", enabled)
        }
        fn http2_keep_alive_timeout(self, timeout: Duration) -> Self {
            self.with("http2_keep_alive_timeout", timeout)
        }
        fn tcp_keepalive(self, interval: Duration) -> Self {
            self.with("tcp_keepalive", interval)
        }
    }

    /// The options reach the client builder: HTTPS only, the
    /// timeouts, the pool keeping idle connections, and HTTP/2 and TCP keep-alive.
    #[test]
    fn the_options_reach_the_client_builder() {
        let options = TransportOptions {
            connect_timeout: Duration::from_secs(1),
            read_timeout: Duration::from_secs(2),
            pool_idle_timeout: Duration::from_secs(3),
            keep_alive_interval: Duration::from_secs(4),
            keep_alive_timeout: Duration::from_secs(5),
        };
        let mut recorded = configure(Recorded::default(), &options).0;
        recorded.sort_unstable();
        let expected: Vec<(&str, String)> = vec![
            ("connect_timeout", "1s".to_owned()),
            ("http2_keep_alive_interval", "4s".to_owned()),
            ("http2_keep_alive_timeout", "5s".to_owned()),
            ("http2_keep_alive_while_idle", "true".to_owned()),
            ("https_only", "true".to_owned()),
            ("pool_idle_timeout", "3s".to_owned()),
            ("read_timeout", "2s".to_owned()),
            ("tcp_keepalive", "4s".to_owned()),
        ];
        assert_eq!(recorded, expected);
    }
}
