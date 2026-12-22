//! The [`Transport`] seam: everything the client sends goes through one trait object.
//!
//! Production uses [`HttpTransport`](crate::HttpTransport) (reqwest on a private Tokio
//! runtime); tests use [`ReplayTransport`](crate::ReplayTransport) over recorded exchanges.
//! Requests and responses are plain data with a `Debug` that cannot leak a token: header values
//! carrying credentials are marked sensitive (`http` prints them as `Sensitive`), and bodies are
//! shown by length only, because an OAuth token response carries the token in its body.
//!
//! Each request also says what kind of traffic it is ([`RequestClass`]: a read or a write) and
//! who asked for it ([`Priority`]: the user, or a background refresh). Plain transports ignore
//! both; the [`Scheduler`](crate::Scheduler) uses them to pace requests per host.

use std::fmt;

use bytes::Bytes;
use chrono::{DateTime, Utc};
use futures::future::BoxFuture;
use http::header::{AUTHORIZATION, CONTENT_TYPE};
use http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use url::Url;

use crate::Secret;

/// Sends requests. Implementations must be cheap to share and must cancel the request when
/// the returned future is dropped.
pub trait Transport: Send + Sync + 'static {
    /// Sends one request and returns the response, whatever its status. Only failures to get
    /// a response at all are errors.
    fn send(&self, request: Request) -> BoxFuture<'static, Result<Response, TransportError>>;

    /// Sends one request whose answer may be too large to hold in memory (a workflow
    /// artifact reaches gigabytes). The body of a 2xx answer goes to `sink` chunk by chunk as
    /// it arrives and the returned [`Response`] has an empty body; an answer with any other
    /// status is returned whole, as [`send`](Transport::send) returns it, and `sink` is never
    /// written (a redirect or an error body is small). `progress` hears the running total
    /// after each chunk reached the sink. [`Request::max_bytes`] does not limit what the sink
    /// receives. A redirect is returned, never followed: the caller decides where its token
    /// may go.
    ///
    /// A sink that fails ends the download with [`SinkFailed`]
    /// ([`TransportError::sink_failure`]). Dropping the future stops the download; what the
    /// sink already took stays with it.
    ///
    /// The default sends the request as [`send`](Transport::send) does and writes the buffered
    /// body in one piece, which suits transports whose answers are already in memory. A
    /// transport that reads from the network overrides it to stream.
    fn download(
        &self,
        request: Request,
        mut sink: Box<dyn DownloadSink>,
        mut progress: DownloadProgressFn,
    ) -> BoxFuture<'static, Result<Response, TransportError>> {
        // The sink takes any size (the doc above), so the buffered answer must not be refused
        // by the request's cap.
        let sent = self.send(request.max_bytes(u64::MAX));
        Box::pin(async move {
            let mut response = sent.await?;
            if response.status.is_success() {
                let body = std::mem::take(&mut response.body);
                write_chunk(sink.as_mut(), &body)?;
                let received = body.len() as u64;
                progress(DownloadProgress {
                    received,
                    total: Some(received),
                });
            }
            Ok(response)
        })
    }

    /// Sends one request whose body is too large to hold in memory (a release file reaches
    /// 2 GiB). The body is what `source` gives, `length` bytes in all (sent as
    /// `Content-Length`); the request's own body is ignored. `progress` hears how many bytes
    /// were handed to the connection after each chunk. The answer is returned whole whatever
    /// its status, and a redirect is returned, never followed: neither the file nor the token
    /// goes to an address an answer names.
    ///
    /// A source that fails ends the upload with [`SourceFailed`]
    /// ([`TransportError::source_failure`]) before the body is complete, so the server never
    /// takes what it received for the whole file. Dropping the future stops the upload.
    ///
    /// The default reads the source into memory and sends it as [`send`](Transport::send)
    /// does, which suits transports that answer from memory. A transport that writes to the
    /// network overrides it to stream.
    fn upload(
        &self,
        request: Request,
        mut source: Box<dyn UploadSource>,
        length: u64,
        mut progress: UploadProgressFn,
    ) -> BoxFuture<'static, Result<Response, TransportError>> {
        let mut body = Vec::new();
        loop {
            match source.next_chunk() {
                Ok(Some(chunk)) => {
                    body.extend_from_slice(&chunk);
                    progress(body.len() as u64);
                }
                Ok(None) => break,
                Err(error) => {
                    let failed = TransportError::Other(Box::new(SourceFailed(error)));
                    return Box::pin(std::future::ready(Err(failed)));
                }
            }
        }
        debug_assert_eq!(
            body.len() as u64,
            length,
            "a source gives what it announced"
        );
        self.send(request.with_body(body))
    }
}

/// Where a [`Transport::download`] puts the body: a file, a hasher, a counter in a test.
///
/// `write` is called with each chunk in order, on the transport's I/O thread or the caller's
/// executor, never on the UI thread. The chunk is only borrowed, so a sink that keeps nothing
/// keeps the download's memory at one chunk.
pub trait DownloadSink: Send + 'static {
    /// Takes the next `chunk` of the body. An error ends the download.
    fn write(&mut self, chunk: &[u8]) -> std::io::Result<()>;
}

impl<F> DownloadSink for F
where
    F: FnMut(&[u8]) -> std::io::Result<()> + Send + 'static,
{
    fn write(&mut self, chunk: &[u8]) -> std::io::Result<()> {
        self(chunk)
    }
}

/// How far a [`Transport::download`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DownloadProgress {
    /// Body bytes handed to the sink so far.
    pub received: u64,
    /// The body's length when the server declared one (`Content-Length`).
    pub total: Option<u64>,
}

/// Hears a download's progress after every chunk. Called on the thread that writes the sink,
/// so it must be cheap: record the numbers, and let the UI read them at its own pace.
pub type DownloadProgressFn = Box<dyn FnMut(DownloadProgress) + Send>;

/// Where a [`Transport::upload`] takes the body from: an open file, or pieces in a test.
///
/// `next_chunk` is called for each piece in order, on the transport's I/O thread or the
/// caller's executor, never on the UI thread. One piece is held at a time.
pub trait UploadSource: Send + 'static {
    /// The next piece of the body, `None` once it is complete. An error ends the upload.
    fn next_chunk(&mut self) -> std::io::Result<Option<Bytes>>;
}

/// Hears how many body bytes an upload has handed to the connection. Called on the thread
/// that sends, so it must be cheap, as [`DownloadProgressFn`].
pub type UploadProgressFn = Box<dyn FnMut(u64) + Send>;

/// An [`UploadSource`] failed (the file changed, the disk is gone). Transports report it as
/// [`TransportError::Other`] holding this error (find it with
/// [`TransportError::source_failure`]).
#[derive(Debug, thiserror::Error)]
#[error("the file could not be read")]
pub struct SourceFailed(#[source] pub std::io::Error);

/// A [`DownloadSink`] refused a chunk (the disk is full, the file is gone). Transports report
/// it as [`TransportError::Other`] holding this error (find it with
/// [`TransportError::sink_failure`]).
#[derive(Debug, thiserror::Error)]
#[error("the download could not be written")]
pub struct SinkFailed(#[source] pub std::io::Error);

/// Hands `chunk` to `sink`, turning its refusal into the transport failure.
pub(crate) fn write_chunk(sink: &mut dyn DownloadSink, chunk: &[u8]) -> Result<(), TransportError> {
    sink.write(chunk)
        .map_err(|error| TransportError::Other(Box::new(SinkFailed(error))))
}

/// Whether a request only reads or changes something on GitHub. The scheduler runs up to four
/// reads at once per host but writes one at a time, at least a second apart, as GitHub's
/// best-practices page asks of mutating requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RequestClass {
    /// Changes nothing: REST `GET`/`HEAD`/`OPTIONS` and GraphQL queries.
    Read,
    /// Creates, changes or deletes something: other REST methods and GraphQL mutations.
    Write,
}

impl RequestClass {
    /// The class GitHub's rate-limit docs give the method: `GET`, `HEAD` and `OPTIONS` read,
    /// everything else writes. A GraphQL query is a `POST` that reads, so the GraphQL runner
    /// sets [`RequestClass::Read`] explicitly.
    pub fn of_method(method: &Method) -> RequestClass {
        if matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS) {
            RequestClass::Read
        } else {
            RequestClass::Write
        }
    }
}

/// Who a request is for. Background refreshes pause while the host's rate budget is nearly
/// spent (below a tenth), so requests the user starts still have budget to spend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Priority {
    /// The user is waiting for it: opening a screen, pressing refresh, sending a comment.
    #[default]
    User,
    /// A poll or revalidation nobody explicitly asked for.
    Background,
}

/// The most response-body bytes a request takes unless it sets its own
/// ([`Request::max_bytes`]): far above any JSON page or job log GitHub serves, and low enough
/// that a broken or hostile server cannot fill memory.
pub const DEFAULT_MAX_BODY_BYTES: u64 = 256 * 1024 * 1024;

/// A response body went past its request's [`Request::max_bytes`]. Transports stop reading
/// there and report it as [`TransportError::Other`] holding this error (find it with
/// [`TransportError::is_body_too_large`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the response is larger than {limit} bytes")]
pub struct BodyTooLarge {
    /// The limit that was passed.
    pub limit: u64,
}

/// An HTTP request on its way to GitHub.
///
/// Built by the client; transports read it through the getters. The only way to attach a
/// token is [`Request::bearer`], which marks the header sensitive.
#[derive(Clone)]
pub struct Request {
    method: Method,
    url: Url,
    route: &'static str,
    headers: HeaderMap,
    body: Bytes,
    class: RequestClass,
    priority: Priority,
    max_bytes: u64,
    image: bool,
}

impl Request {
    /// A request with no headers and an empty body. `route` is the endpoint's template
    /// (`GET /repos/{owner}/{repo}`): logs and spans record it instead of the URL. Its class
    /// follows the method ([`RequestClass::of_method`]) and its priority is
    /// [`Priority::User`].
    pub fn new(method: Method, url: Url, route: &'static str) -> Request {
        Request {
            class: RequestClass::of_method(&method),
            method,
            url,
            route,
            headers: HeaderMap::new(),
            body: Bytes::new(),
            priority: Priority::User,
            max_bytes: DEFAULT_MAX_BODY_BYTES,
            image: false,
        }
    }

    /// Caps the response body at `limit` bytes (default [`DEFAULT_MAX_BODY_BYTES`]): a longer
    /// body fails with [`BodyTooLarge`] once the transport has read past the limit, before any
    /// more of it is buffered.
    #[must_use]
    pub fn max_bytes(mut self, limit: u64) -> Request {
        self.max_bytes = limit;
        self
    }

    /// Marks the request as an image fetch: it follows a redirect only to GitHub's image hosts
    /// (`image_hosts` module docs, "Redirects"), and any other redirect fails it.
    #[must_use]
    pub fn image(mut self) -> Request {
        self.image = true;
        self
    }

    /// Overrides the class the method implies (a GraphQL query is a `POST` that reads).
    #[must_use]
    pub fn class(mut self, class: RequestClass) -> Request {
        self.class = class;
        self
    }

    /// Sets who the request is for.
    #[must_use]
    pub fn priority(mut self, priority: Priority) -> Request {
        self.priority = priority;
        self
    }

    /// Adds a header (replacing an earlier value of the same name).
    #[must_use]
    pub fn header(mut self, name: HeaderName, value: HeaderValue) -> Request {
        self.headers.insert(name, value);
        self
    }

    /// Adds `Authorization: Bearer <token>`, marked sensitive. Fails only when the token holds
    /// characters that cannot appear in a header, which no real token does.
    pub fn bearer(mut self, token: &Secret) -> Result<Request, InvalidToken> {
        let mut value = HeaderValue::try_from(format!("Bearer {}", token.expose()))
            .map_err(|_| InvalidToken)?;
        value.set_sensitive(true);
        self.headers.insert(AUTHORIZATION, value);
        Ok(self)
    }

    /// Sets the body and its `Content-Type`.
    #[must_use]
    pub fn body(mut self, content_type: &'static str, body: impl Into<Bytes>) -> Request {
        self.headers
            .insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
        self.body = body.into();
        self
    }

    /// The same request with `body`, keeping its headers.
    #[must_use]
    fn with_body(mut self, body: impl Into<Bytes>) -> Request {
        self.body = body.into();
        self
    }

    /// The HTTP method.
    pub fn method(&self) -> &Method {
        &self.method
    }

    /// The full URL, query included.
    pub fn url(&self) -> &Url {
        &self.url
    }

    /// The endpoint template, for logs.
    pub fn route(&self) -> &'static str {
        self.route
    }

    /// The headers. Credential headers are marked sensitive.
    pub fn headers(&self) -> &HeaderMap {
        &self.headers
    }

    /// Whether the request carries the account's token ([`Request::bearer`]). Only the answer
    /// to such a request speaks for the account's rate-limit budget: an anonymous one draws on
    /// the budget of the address it came from.
    pub fn carries_token(&self) -> bool {
        self.headers.contains_key(AUTHORIZATION)
    }

    /// The body bytes (empty for most requests).
    pub fn body_bytes(&self) -> &Bytes {
        &self.body
    }

    /// Whether the request reads or writes.
    pub fn request_class(&self) -> RequestClass {
        self.class
    }

    /// Who the request is for.
    pub fn request_priority(&self) -> Priority {
        self.priority
    }

    /// Whether this is an image fetch ([`Request::image`]).
    pub fn is_image(&self) -> bool {
        self.image
    }

    /// The most response-body bytes this request takes ([`Request::max_bytes`]).
    pub fn body_limit(&self) -> u64 {
        self.max_bytes
    }

    /// [`BodyTooLarge`] as a transport failure, when `body` is longer than
    /// [`body_limit`](Request::body_limit).
    pub fn check_body_len(&self, body: usize) -> Result<(), TransportError> {
        if u64::try_from(body).map_or(true, |body| body > self.max_bytes) {
            return Err(TransportError::Other(Box::new(BodyTooLarge {
                limit: self.max_bytes,
            })));
        }
        Ok(())
    }
}

impl fmt::Debug for Request {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Request")
            .field("method", &self.method)
            .field("route", &self.route)
            .field("url", &self.url.as_str())
            .field("headers", &self.headers)
            .field("body", &BodyLen(self.body.len()))
            .field("class", &self.class)
            .field("priority", &self.priority)
            .field("max_bytes", &self.max_bytes)
            .field("image", &self.image)
            .finish()
    }
}

/// A token that cannot be sent as a header value (it contains control characters).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the token contains characters that cannot be sent")]
pub struct InvalidToken;

/// An HTTP response: status, headers and the whole body.
#[derive(Clone)]
pub struct Response {
    /// The status code.
    pub status: StatusCode,
    /// The response headers.
    pub headers: HeaderMap,
    /// The body, already decompressed.
    pub body: Bytes,
}

impl fmt::Debug for Response {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Response")
            .field("status", &self.status)
            .field("headers", &self.headers)
            .field("body", &BodyLen(self.body.len()))
            .finish()
    }
}

/// Prints a body as its length: bodies can hold tokens (OAuth responses) and are large.
struct BodyLen(usize);

impl fmt::Debug for BodyLen {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "<{} bytes>", self.0)
    }
}

/// Why no response arrived. The variants are what the UI tells apart: no connection at all
/// (shown as "Offline"), a server that stopped answering, and everything else.
#[derive(Debug, thiserror::Error)]
pub enum TransportError {
    /// The server could not be reached: DNS failure, connection refused, no route to host.
    #[error("could not connect to the server")]
    Connect(#[source] BoxError),
    /// The connection or a read took longer than the transport allows.
    #[error("the server did not answer in time")]
    Timeout(#[source] BoxError),
    /// Anything else: a TLS failure, a connection dropped mid-response, a malformed response,
    /// a transport that was shut down, or (in tests) a request with no recorded exchange.
    #[error("the request failed")]
    Other(#[source] BoxError),
    /// Never sent: the [`Scheduler`](crate::Scheduler) holds requests to this host back
    /// until `until`, because GitHub rate-limited it or (for background requests) its budget
    /// is nearly spent. The client reports it as [`ApiError::RateLimited`](crate::ApiError).
    #[error("held back until {until} to respect GitHub's rate limits")]
    Throttled {
        /// When requests may go again.
        until: DateTime<Utc>,
    },
}

impl TransportError {
    /// Whether the response was refused for being longer than the request allowed
    /// ([`BodyTooLarge`]).
    pub fn is_body_too_large(&self) -> bool {
        matches!(self, TransportError::Other(error) if error.is::<BodyTooLarge>())
    }

    /// The source's own error, when an upload ended because its [`UploadSource`] failed
    /// ([`SourceFailed`]).
    pub fn source_failure(&self) -> Option<&std::io::Error> {
        match self {
            TransportError::Other(error) => {
                error.downcast_ref::<SourceFailed>().map(|failed| &failed.0)
            }
            _ => None,
        }
    }

    /// The sink's own error, when a download ended because its [`DownloadSink`] refused a
    /// chunk ([`SinkFailed`]).
    pub fn sink_failure(&self) -> Option<&std::io::Error> {
        match self {
            TransportError::Other(error) => {
                error.downcast_ref::<SinkFailed>().map(|failed| &failed.0)
            }
            _ => None,
        }
    }
}

/// The boxed source error inside a [`TransportError`].
pub type BoxError = Box<dyn std::error::Error + Send + Sync>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_hides_the_token_and_the_body() {
        let url = Url::parse("https://api.github.com/user").unwrap();
        let request = Request::new(Method::POST, url, "POST /user")
            .bearer(&Secret::new("gho_topsecret".to_owned()))
            .unwrap()
            .body("application/json", r#"{"device_code":"gho_topsecret"}"#);
        let debug = format!("{request:?} {request:#?}");
        assert!(!debug.contains("topsecret"), "{debug}");
        assert!(debug.contains("Sensitive"), "{debug}");
        assert!(debug.contains("POST /user"), "{debug}");
        assert_eq!(
            request.headers()[AUTHORIZATION].to_str().unwrap(),
            "Bearer gho_topsecret"
        );

        let response = Response {
            status: StatusCode::OK,
            headers: HeaderMap::new(),
            body: Bytes::from_static(br#"{"access_token":"gho_topsecret"}"#),
        };
        let debug = format!("{response:?}");
        assert!(!debug.contains("topsecret"), "{debug}");
        assert!(debug.contains("<32 bytes>"), "{debug}");
    }

    /// A transport whose answers are already in memory.
    struct Canned(Response);

    impl Transport for Canned {
        fn send(&self, _: Request) -> BoxFuture<'static, Result<Response, TransportError>> {
            let response = self.0.clone();
            Box::pin(async move { Ok(response) })
        }
    }

    fn canned(status: StatusCode, body: &'static [u8]) -> Canned {
        Canned(Response {
            status,
            headers: HeaderMap::new(),
            body: Bytes::from_static(body),
        })
    }

    fn download_request() -> Request {
        let url = Url::parse("https://blob.example/artifact.zip").unwrap();
        Request::new(Method::GET, url, "GET <download>")
    }

    /// What a sink and its progress callback saw.
    #[derive(Default)]
    struct Seen {
        chunks: Vec<Vec<u8>>,
        progress: Vec<DownloadProgress>,
    }

    fn recording() -> (
        std::sync::Arc<parking_lot::Mutex<Seen>>,
        Box<dyn DownloadSink>,
        DownloadProgressFn,
    ) {
        let seen = std::sync::Arc::new(parking_lot::Mutex::new(Seen::default()));
        let (for_sink, for_progress) = (seen.clone(), seen.clone());
        let sink = Box::new(move |chunk: &[u8]| {
            for_sink.lock().chunks.push(chunk.to_vec());
            Ok(())
        });
        let progress = Box::new(move |progress| for_progress.lock().progress.push(progress));
        (seen, sink, progress)
    }

    #[test]
    fn the_default_download_writes_a_success_body_once_and_empties_the_response() {
        let (seen, sink, progress) = recording();
        let transport = canned(StatusCode::OK, b"zip bytes");
        let response =
            futures::executor::block_on(transport.download(download_request(), sink, progress))
                .unwrap();
        assert!(response.body.is_empty(), "the body went to the sink");
        let seen = seen.lock();
        assert_eq!(seen.chunks, [b"zip bytes".to_vec()]);
        assert_eq!(
            seen.progress,
            [DownloadProgress {
                received: 9,
                total: Some(9)
            }]
        );
    }

    #[test]
    fn the_default_download_returns_other_statuses_whole_and_leaves_the_sink_alone() {
        for status in [StatusCode::FOUND, StatusCode::GONE, StatusCode::FORBIDDEN] {
            let (seen, sink, progress) = recording();
            let transport = canned(status, b"{\"message\":\"no\"}");
            let response =
                futures::executor::block_on(transport.download(download_request(), sink, progress))
                    .unwrap();
            assert_eq!(response.body.as_ref(), b"{\"message\":\"no\"}", "{status}");
            let seen = seen.lock();
            assert!(
                seen.chunks.is_empty() && seen.progress.is_empty(),
                "{status}"
            );
        }
    }

    #[test]
    fn a_sink_that_refuses_a_chunk_fails_the_download_with_its_error() {
        let transport = canned(StatusCode::OK, b"zip bytes");
        let sink = Box::new(|_: &[u8]| Err(std::io::Error::other("disk full")));
        let error = futures::executor::block_on(transport.download(
            download_request(),
            sink,
            Box::new(|_| {}),
        ))
        .unwrap_err();
        assert_eq!(
            error.sink_failure().map(ToString::to_string).as_deref(),
            Some("disk full")
        );
        assert!(!error.is_body_too_large());
    }

    #[test]
    fn a_token_with_a_newline_is_refused() {
        let url = Url::parse("https://api.github.com/user").unwrap();
        let request = Request::new(Method::GET, url, "GET /user");
        assert!(matches!(
            request.bearer(&Secret::new("a\nb".to_owned())),
            Err(InvalidToken)
        ));
    }
}
