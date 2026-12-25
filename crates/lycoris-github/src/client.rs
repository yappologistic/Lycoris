//! [`Client`]: an authenticated handle on one GitHub host, and the plumbing every endpoint
//! shares (standard headers, status mapping, conditional requests, pagination, GraphQL).
//!
//! The endpoints themselves live next to their models (`users.rs`, `repos.rs`, `pulls.rs`,
//! `checks.rs`), each adding an `impl Client` block; the typed GraphQL runner is in
//! `graphql.rs`.
//!
//! Writes that the app queues and may send again after a restart are described as a
//! [`WriteRequest`]: plain data that serializes, built by the feature module and sent with
//! [`Client::write`].

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

use bytes::Bytes;
use http::header::{ACCEPT, ETAG, IF_NONE_MATCH, LINK, USER_AGENT};
use http::{HeaderValue, Method, StatusCode};
use parking_lot::Mutex;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use url::Url;

use crate::error::{self, ApiError};
use crate::pagination::{self, Cursor, PageCursor};
use crate::rate_limit::{self, RateLimit, RateResource};
use crate::transport::{
    DownloadProgressFn, DownloadSink, Priority, Request, RequestClass, Response, Transport,
    TransportError, UploadProgressFn, UploadSource,
};
use crate::{Host, Secret};

/// The only segment of the URL [`Client::rest_url`] gives for segments it refuses (`.`,
/// `..`): no GitHub route has it, and the client never sends it.
const REFUSED: &str = "lycoris-refused-dot-segment";

/// The `User-Agent` of every request; GitHub rejects requests without one.
pub(crate) const USER_AGENT_VALUE: &str = concat!("Lycoris/", env!("CARGO_PKG_VERSION"));

/// The REST media type.
const GITHUB_JSON: &str = "application/vnd.github+json";

/// The result of a conditional GET: a new value, or confirmation that the cached one is
/// current.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fetched<T> {
    /// The resource changed (or nothing was cached). Store `body` and `etag` for the next
    /// request; `value` was decoded from `body`, and [`FromBody`] decodes it again later.
    Fresh {
        /// The decoded model.
        value: T,
        /// The validator to send next time, verbatim. Opaque: it may be weak (`W/"…"`) or, for
        /// models built from several requests, a combination of several validators.
        etag: Option<String>,
        /// The raw body to cache.
        body: Bytes,
    },
    /// 304: the cached body is still current. Costs no rate limit.
    NotModified,
}

/// A model that can be rebuilt from a body that [`Fetched::Fresh`] returned earlier, so the
/// cache can store raw bodies and models can change without cache migrations.
pub trait FromBody: Sized {
    /// Decodes a cached body.
    fn from_body(body: &[u8]) -> Result<Self, ApiError>;
}

/// An authenticated GitHub client for one host and one token. Cheap to clone; clones share the
/// transport and the rate-limit record.
///
/// Every method is an async future that cancels its request when dropped. The client never
/// retries, waits or caches: the caller decides what to do with [`ApiError::RateLimited`] and
/// stores bodies and ETags itself. (One exception: a read a server's schema refuses is
/// asked again without the newer fields; see `older_servers.rs`.) Pacing is the transport's job: over a
/// [`Scheduler`](crate::Scheduler), requests carry this client's [`Priority`], and
/// [`Client::background`] makes the clone that polls use.
#[derive(Clone)]
pub struct Client {
    inner: Arc<Inner>,
    priority: Priority,
    /// Which hosts refused which full documents (`older_servers.rs`).
    pub(crate) schemas: crate::older_servers::ServerSchemas,
}

struct Inner {
    host: Host,
    token: Secret,
    transport: Arc<dyn Transport>,
    rate_limits: Mutex<HashMap<RateResource, RateLimit>>,
    /// Repositories (`owner/name`, lower case) whose commit statuses answered 403 to this
    /// token: not asked again while it lasts (a new token is a new client).
    statuses_refused: Mutex<std::collections::HashSet<String>>,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client")
            .field("host", &self.inner.host.name())
            .field("token", &self.inner.token)
            .field("priority", &self.priority)
            .finish_non_exhaustive()
    }
}

/// A GraphQL document with its operation name.
pub(crate) struct Query {
    /// The operation name, which must match the document's `query <Name>`.
    pub(crate) name: &'static str,
    /// The route template logged for it.
    pub(crate) route: &'static str,
    /// The document.
    pub(crate) text: &'static str,
}

/// What a conditional GET produced, before decoding.
pub(crate) enum Conditional {
    Fresh(Response),
    NotModified,
}

impl Client {
    /// A client that sends `token` to `host` through `transport`.
    pub fn new(host: Host, token: Secret, transport: Arc<dyn Transport>) -> Client {
        Client {
            inner: Arc::new(Inner {
                host,
                token,
                transport,
                rate_limits: Mutex::new(HashMap::new()),
                statuses_refused: Mutex::default(),
            }),
            priority: Priority::User,
            schemas: crate::older_servers::ServerSchemas::new(),
        }
    }

    /// A clone whose requests are background refreshes: the scheduler holds them back while
    /// the host's budget is nearly spent. Polls and revalidations use it; anything the user
    /// asked for uses the client as it is.
    #[must_use]
    pub fn background(&self) -> Client {
        Client {
            inner: self.inner.clone(),
            priority: Priority::Background,
            schemas: self.schemas.clone(),
        }
    }

    /// Who this client's requests are for.
    pub fn priority(&self) -> Priority {
        self.priority
    }

    /// The host this client talks to.
    pub fn host(&self) -> &Host {
        &self.inner.host
    }

    /// Whether this token was refused `repo`'s commit statuses (a plain 403) before.
    pub(crate) fn statuses_refused(&self, repo: &crate::RepoRef) -> bool {
        self.inner
            .statuses_refused
            .lock()
            .contains(&refused_key(repo))
    }

    /// Remembers that this token may not read `repo`'s commit statuses.
    pub(crate) fn refuse_statuses(&self, repo: &crate::RepoRef) {
        self.inner.statuses_refused.lock().insert(refused_key(repo));
    }

    /// The latest rate limit GitHub reported for `resource`, if any response from this host's
    /// API carried it (other hosts' headers, such as an image server's, are ignored).
    pub fn rate_limit(&self, resource: RateResource) -> Option<RateLimit> {
        self.inner.rate_limits.lock().get(&resource).copied()
    }

    /// Whether `url` is under this host's REST API root (where the token may go).
    pub(crate) fn is_api_url(&self, url: &Url) -> bool {
        self.inner.host.is_api_url(url)
    }

    /// A REST endpoint URL on this client's host.
    ///
    /// The URL builder silently drops a `.` or `..` segment, which would shift the ones
    /// after it: `["repos", "..", "user", "actions"]` would ask for the repository
    /// `user/actions`. Such segments give [`REFUSED`]'s URL instead, which
    /// [`Client::send`] and [`Client::download`] answer with [`ApiError::NotFound`] without
    /// a request.
    pub(crate) fn rest_url(&self, segments: &[&str]) -> Url {
        if segments
            .iter()
            .any(|segment| matches!(*segment, "." | ".."))
        {
            return self.inner.host.rest(&[REFUSED]);
        }
        self.inner.host.rest(segments)
    }

    /// Whether `url` is the one [`Client::rest_url`] gives for segments it refuses.
    fn is_refused(&self, url: &Url) -> bool {
        *url == self.inner.host.rest(&[REFUSED])
    }

    /// A request with the standard headers and the token.
    pub(crate) fn request(
        &self,
        method: Method,
        url: Url,
        route: &'static str,
    ) -> Result<Request, ApiError> {
        Request::new(method, url, route)
            .priority(self.priority)
            .header(ACCEPT, HeaderValue::from_static(GITHUB_JSON))
            .header(USER_AGENT, HeaderValue::from_static(USER_AGENT_VALUE))
            .header(
                http::HeaderName::from_static("x-github-api-version"),
                HeaderValue::from_static(self.inner.host.api_version()),
            )
            .bearer(&self.inner.token)
            // A token that cannot even be sent will never authenticate.
            .map_err(|_| ApiError::Unauthorized)
    }

    /// Sends a request and records its rate-limit headers when it went to this host's API with
    /// the token (a comment's image server or the log blob host cannot claim GitHub's budget,
    /// and an anonymous request to the API host draws on the address's budget, not the
    /// account's). The status is not checked. A request the scheduler held back is
    /// [`ApiError::RateLimited`].
    pub(crate) async fn send(&self, request: Request) -> Result<Response, ApiError> {
        let route = request.route();
        if self.is_refused(request.url()) {
            tracing::debug!(route, "github request with a dot segment refused");
            return Err(ApiError::NotFound);
        }
        let from_api = request.carries_token()
            && (self.inner.host.is_api_url(request.url())
                || *request.url() == self.inner.host.graphql());
        let response = match self.inner.transport.send(request).await {
            Ok(response) => response,
            Err(TransportError::Throttled { until }) => {
                tracing::debug!(route, %until, "github request held back");
                return Err(ApiError::RateLimited { reset_at: until });
            }
            Err(error) => return Err(error.into()),
        };
        let limit = RateLimit::from_headers(&response.headers).filter(|_| from_api);
        if let Some(limit) = limit {
            self.inner.rate_limits.lock().insert(limit.resource, limit);
        }
        tracing::debug!(
            route,
            status = response.status.as_u16(),
            remaining = limit.map(|limit| limit.remaining),
            "github request"
        );
        Ok(response)
    }

    /// Sends a download ([`Transport::download`]): a 2xx body goes to `sink`, anything else
    /// comes back whole. Rate-limit headers are recorded as [`Client::send`] records them, and
    /// the status is not checked.
    pub(crate) async fn download(
        &self,
        request: Request,
        sink: Box<dyn DownloadSink>,
        progress: DownloadProgressFn,
    ) -> Result<Response, ApiError> {
        let route = request.route();
        if self.is_refused(request.url()) {
            tracing::debug!(route, "github download with a dot segment refused");
            return Err(ApiError::NotFound);
        }
        let from_api = request.carries_token() && self.inner.host.is_api_url(request.url());
        let response = match self.inner.transport.download(request, sink, progress).await {
            Ok(response) => response,
            Err(TransportError::Throttled { until }) => {
                tracing::debug!(route, %until, "github download held back");
                return Err(ApiError::RateLimited { reset_at: until });
            }
            Err(error) => return Err(error.into()),
        };
        if let Some(limit) = RateLimit::from_headers(&response.headers).filter(|_| from_api) {
            self.inner.rate_limits.lock().insert(limit.resource, limit);
        }
        tracing::debug!(route, status = response.status.as_u16(), "github download");
        Ok(response)
    }

    /// Sends an upload ([`Transport::upload`]): `length` bytes from `source` as the body. The
    /// status is not checked. A path segment [`Client::rest_url`] would refuse is refused by
    /// the caller, which builds the address from the host.
    pub(crate) async fn upload(
        &self,
        request: Request,
        source: Box<dyn UploadSource>,
        length: u64,
        progress: UploadProgressFn,
    ) -> Result<Response, ApiError> {
        let route = request.route();
        let sent = self
            .inner
            .transport
            .upload(request, source, length, progress);
        let response = match sent.await {
            Ok(response) => response,
            Err(TransportError::Throttled { until }) => {
                tracing::debug!(route, %until, "github upload held back");
                return Err(ApiError::RateLimited { reset_at: until });
            }
            Err(error) => return Err(error.into()),
        };
        tracing::debug!(route, status = response.status.as_u16(), "github upload");
        Ok(response)
    }

    /// Sends a request and fails unless the status is 2xx.
    pub(crate) async fn send_ok(&self, request: Request) -> Result<Response, ApiError> {
        let response = self.send(request).await?;
        if response.status.is_success() {
            Ok(response)
        } else {
            Err(error::from_response(&response))
        }
    }

    /// GETs `url` and decodes the 2xx body as `W`.
    pub(crate) async fn get_json<W: DeserializeOwned>(
        &self,
        url: Url,
        route: &'static str,
    ) -> Result<(W, Response), ApiError> {
        let response = self.send_ok(self.request(Method::GET, url, route)?).await?;
        Ok((decode(route, &response.body)?, response))
    }

    /// GETs `url` with `If-None-Match: <etag>` when an ETag is given.
    pub(crate) async fn get_conditional(
        &self,
        url: Url,
        route: &'static str,
        etag: Option<&str>,
    ) -> Result<Conditional, ApiError> {
        let mut request = self.request(Method::GET, url, route)?;
        // An ETag that is not a valid header value cannot have come from GitHub; asking
        // unconditionally is the safe reading of it.
        if let Some(value) = etag.and_then(|etag| HeaderValue::from_str(etag).ok()) {
            request = request.header(IF_NONE_MATCH, value);
        }
        let response = self.send(request).await?;
        if response.status == StatusCode::NOT_MODIFIED && etag.is_some() {
            Ok(Conditional::NotModified)
        } else if response.status.is_success() {
            Ok(Conditional::Fresh(response))
        } else {
            Err(error::from_response(&response))
        }
    }

    /// A conditional GET of a single-request model.
    pub(crate) async fn get_fetched<T: FromBody>(
        &self,
        url: Url,
        route: &'static str,
        etag: Option<&str>,
    ) -> Result<Fetched<T>, ApiError> {
        match self.get_conditional(url, route, etag).await? {
            Conditional::NotModified => Ok(Fetched::NotModified),
            Conditional::Fresh(response) => Ok(Fetched::Fresh {
                value: T::from_body(&response.body)?,
                etag: etag_of(&response),
                body: response.body,
            }),
        }
    }

    /// The URL a page cursor stands for: `first` for the first page, the recorded link for the
    /// others.
    pub(crate) fn page_url(&self, cursor: PageCursor, first: Url) -> Result<Url, ApiError> {
        match cursor.0 {
            Cursor::First => Ok(first),
            Cursor::Next(url) if self.inner.host.is_api_url(&url) => Ok(url),
            Cursor::Next(_) => {
                debug_assert!(false, "page cursors are only created for their own host");
                Err(ApiError::Validation {
                    messages: vec!["the page cursor belongs to another host".to_owned()],
                })
            }
        }
    }

    /// The `rel="next"` link of a response as a cursor. A link to anywhere but this host's
    /// API is never followed (the token would go with it); it ends the listing instead.
    pub(crate) fn next_cursor(&self, response: &Response) -> Option<PageCursor> {
        let link = response.headers.get(LINK)?.to_str().ok()?;
        let next = pagination::next_link(link)?;
        if self.inner.host.is_api_url(&next) {
            Some(PageCursor(Cursor::Next(next)))
        } else {
            tracing::warn!(
                host = next.host_str(),
                "ignoring a pagination link to another host"
            );
            None
        }
    }

    /// Runs one of the crate's untyped GraphQL queries ([`Query`]) and returns its `data`.
    /// Error mapping as for [`Client::graphql`].
    pub(crate) async fn graphql_query<D: DeserializeOwned>(
        &self,
        query: &Query,
        variables: serde_json::Value,
    ) -> Result<D, ApiError> {
        self.run_graphql(
            query.route,
            query.name,
            query.text,
            variables,
            RequestClass::Read,
        )
        .await
    }

    /// Posts a GraphQL document and returns its `data`. `route` names it in logs and errors;
    /// `operation` is the operation in the document to run.
    ///
    /// Partial answers: GitHub nulls what this token may not read (an organisation that
    /// restricts OAuth apps, a deleted or private cross-reference) and lists one error per hole.
    /// When every error is [`partial`](GraphQlError::is_partial) (`FORBIDDEN` or `NOT_FOUND`
    /// below the top-level object), the holes are logged and `data` is returned; the decoders
    /// already skip null nodes. Any other error fails the call, as does `data` that cannot
    /// decode, mapped from the errors when there are any.
    pub(crate) async fn run_graphql<D: DeserializeOwned>(
        &self,
        route: &'static str,
        operation: &str,
        document: &str,
        variables: serde_json::Value,
        class: RequestClass,
    ) -> Result<D, ApiError> {
        let payload = serde_json::json!({
            "query": document,
            "operationName": operation,
            "variables": variables,
        });
        let request = self
            .request(Method::POST, self.inner.host.graphql(), route)?
            .class(class)
            .body("application/json", payload.to_string());
        let response = self.send_ok(request).await?;
        let envelope: Envelope<D> = match serde_json::from_slice(&response.body) {
            Ok(envelope) => envelope,
            // A null an error left where the decoder needs a value: the errors explain it.
            Err(source) => {
                let errors = serde_json::from_slice::<ErrorsOnly>(&response.body)
                    .map_or_else(|_| Vec::new(), |only| only.errors);
                return Err(match errors.first() {
                    Some(first) => graphql_error(first, &errors, &response),
                    None => ApiError::Decode { route, source },
                });
            }
        };
        match (envelope.data, envelope.errors.first()) {
            (Some(data), None) => Ok(data),
            (Some(data), Some(_)) if envelope.errors.iter().all(GraphQlError::is_partial) => {
                for error in &envelope.errors {
                    tracing::warn!(
                        route,
                        kind = error.kind.as_deref(),
                        path = %error.path_text(),
                        "GraphQL answered without a field this token cannot read"
                    );
                }
                Ok(data)
            }
            (_, Some(first)) => Err(graphql_error(first, &envelope.errors, &response)),
            (None, None) => Err(ApiError::Decode {
                route,
                source: serde::de::Error::custom("the response has neither data nor errors"),
            }),
        }
    }

    /// A conditional `GET` of `path` (segments under the API root) with `query`, kept only for
    /// its validator: whether the resource changed since `etag`. A 304 costs no rate limit.
    /// Lists use it to decide whether a GraphQL refresh (which has no ETags) is needed, with
    /// a one-item page sorted by update time.
    #[tracing::instrument(skip_all)]
    pub async fn probe(
        &self,
        path: &[&str],
        query: &[(&str, &str)],
        etag: Option<&str>,
    ) -> Result<Probe, ApiError> {
        let mut url = self.rest_url(path);
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        match self.get_conditional(url, PROBE_ROUTE, etag).await? {
            Conditional::NotModified => Ok(Probe::Unchanged),
            Conditional::Fresh(response) => Ok(Probe::Changed {
                etag: etag_of(&response),
            }),
        }
    }

    /// Sends a queued write and returns the response: the body of a 2xx REST answer (empty for
    /// a 204), or the `data` object of a GraphQL mutation. A REST 304 is success with an empty
    /// body: GitHub answers it when the change was already made (a thread already read, a
    /// subscription already in that state). Never retried. Path segments are percent-encoded
    /// like every endpoint's.
    #[tracing::instrument(skip_all, fields(api = write.api_name()))]
    pub async fn write(&self, write: &WriteRequest) -> Result<Bytes, ApiError> {
        match write {
            WriteRequest::Rest { method, path, body } => {
                let method =
                    Method::from_bytes(method.as_bytes()).map_err(|_| ApiError::Validation {
                        messages: vec![format!("`{method}` is not an HTTP method")],
                    })?;
                let segments: Vec<&str> = path.iter().map(String::as_str).collect();
                let mut request = self
                    .request(method.clone(), self.rest_url(&segments), REST_WRITE_ROUTE)?
                    .class(RequestClass::of_method(&method));
                if let Some(body) = body {
                    request = request.body("application/json", body.to_string());
                }
                let response = self.send(request).await?;
                if response.status == StatusCode::NOT_MODIFIED {
                    Ok(Bytes::new())
                } else if response.status.is_success() {
                    Ok(response.body)
                } else {
                    Err(error::from_response(&response))
                }
            }
            WriteRequest::GraphQl {
                operation,
                document,
                variables,
            } => {
                let data: serde_json::Value = self
                    .run_graphql(
                        GRAPHQL_WRITE_ROUTE,
                        operation,
                        document,
                        variables.clone(),
                        RequestClass::Write,
                    )
                    .await?;
                Ok(Bytes::from(data.to_string()))
            }
        }
    }
}

/// The route logged for probes.
const PROBE_ROUTE: &str = "GET probe";

/// What [`Client::probe`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Probe {
    /// 304: nothing changed since the ETag sent.
    Unchanged,
    /// The resource changed (or no ETag was sent). Store `etag` once the refresh it triggers
    /// has succeeded.
    Changed {
        /// The new validator, verbatim.
        etag: Option<String>,
    },
}

/// The route logged for queued REST writes (the template is not kept with the write).
const REST_WRITE_ROUTE: &str = "REST write";
/// The route logged for queued GraphQL mutations.
const GRAPHQL_WRITE_ROUTE: &str = "POST /graphql mutation";

/// A write to GitHub as plain data, so the app can queue it, keep it across a restart and send
/// it again on request. Built by the feature module that owns the endpoint (for example
/// `WriteRequest::rest(Method::POST, &["repos", owner, name, "issues", n, "comments"], body)`)
/// and sent with [`Client::write`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "api", rename_all = "snake_case")]
pub enum WriteRequest {
    /// A REST call: method, path segments under the API root, optional JSON body.
    Rest {
        /// `POST`, `PATCH`, `PUT` or `DELETE`.
        method: String,
        /// Path segments under the API root, unencoded (`["repos", "o", "r", "pulls", "7"]`).
        path: Vec<String>,
        /// The JSON body, if any.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        body: Option<serde_json::Value>,
    },
    /// A GraphQL mutation with its document and variables.
    GraphQl {
        /// The mutation's name in the document.
        operation: String,
        /// The document.
        document: String,
        /// The `variables` object.
        variables: serde_json::Value,
    },
}

impl WriteRequest {
    /// A REST write to `path` (segments under the API root).
    #[expect(
        clippy::needless_pass_by_value,
        reason = "takes the method by value like http's request builders, so constants pass as is"
    )]
    pub fn rest(method: Method, path: &[&str], body: Option<serde_json::Value>) -> WriteRequest {
        WriteRequest::Rest {
            method: method.as_str().to_owned(),
            path: path.iter().map(|segment| (*segment).to_owned()).collect(),
            body,
        }
    }

    /// `POST` to `path` with an optional JSON body.
    pub fn post(path: &[&str], body: Option<serde_json::Value>) -> WriteRequest {
        WriteRequest::rest(Method::POST, path, body)
    }

    /// `PATCH` of `path` with a JSON body.
    pub fn patch(path: &[&str], body: serde_json::Value) -> WriteRequest {
        WriteRequest::rest(Method::PATCH, path, Some(body))
    }

    /// `PUT` to `path` with an optional JSON body.
    pub fn put(path: &[&str], body: Option<serde_json::Value>) -> WriteRequest {
        WriteRequest::rest(Method::PUT, path, body)
    }

    /// `DELETE` of `path` with an optional JSON body.
    pub fn delete(path: &[&str], body: Option<serde_json::Value>) -> WriteRequest {
        WriteRequest::rest(Method::DELETE, path, body)
    }

    /// A GraphQL mutation `Q` with `variables`.
    pub fn mutation<Q: crate::GraphQlOperation>(
        variables: &Q::Variables,
    ) -> Result<WriteRequest, serde_json::Error> {
        debug_assert_eq!(
            Q::KIND,
            crate::OperationKind::Mutation,
            "{} is a query",
            Q::NAME
        );
        Ok(WriteRequest::GraphQl {
            operation: Q::NAME.to_owned(),
            document: Q::DOCUMENT.to_owned(),
            variables: serde_json::to_value(variables)?,
        })
    }

    fn api_name(&self) -> &'static str {
        match self {
            WriteRequest::Rest { .. } => "rest",
            WriteRequest::GraphQl { .. } => "graphql",
        }
    }
}

/// The GraphQL response envelope.
#[derive(Deserialize)]
struct Envelope<D> {
    data: Option<D>,
    #[serde(default)]
    errors: Vec<GraphQlError>,
}

/// The errors of a GraphQL response whose `data` did not decode.
#[derive(Deserialize)]
struct ErrorsOnly {
    #[serde(default)]
    errors: Vec<GraphQlError>,
}

#[derive(Deserialize)]
struct GraphQlError {
    #[serde(rename = "type")]
    kind: Option<String>,
    message: String,
    #[serde(default)]
    extensions: Option<GraphQlExtensions>,
    /// Where in `data` the error left a null: field names and list indices, from the
    /// top-level field down (`["repository", "pullRequest", "timelineItems", "nodes", 3]`).
    #[serde(default)]
    path: Vec<serde_json::Value>,
}

impl GraphQlError {
    /// Whether the error only left a hole inside the answer: something this token may not
    /// read (`FORBIDDEN`) or that is gone (`NOT_FOUND`), deeper than the object asked for
    /// (`repository.pullRequest`). The object itself missing is not partial.
    fn is_partial(&self) -> bool {
        self.path.len() > 2 && matches!(self.kind.as_deref(), Some("FORBIDDEN" | "NOT_FOUND"))
    }

    /// The path for logs, dotted (`repository.pullRequest.timelineItems.nodes.3`).
    fn path_text(&self) -> String {
        let segments: Vec<String> = self
            .path
            .iter()
            .map(|segment| match segment {
                serde_json::Value::String(name) => name.clone(),
                other => other.to_string(),
            })
            .collect();
        segments.join(".")
    }
}

/// The `extensions` of a GraphQL error: schema validation errors carry a `code` there and no
/// `type`.
#[derive(Deserialize)]
struct GraphQlExtensions {
    code: Option<String>,
}

/// The validation codes that mean the server's schema lacks a field, type, argument or enum
/// value the document uses (`argumentLiteralsIncompatible`: a literal such as an `itemTypes`
/// entry the server's enum does not have; the documents are checked against github.com's
/// schema, so a literal one server refuses is one its schema lacks).
const SCHEMA_ERROR_CODES: [&str; 4] = [
    "undefinedField",
    "undefinedType",
    "argumentNotAccepted",
    "argumentLiteralsIncompatible",
];

fn graphql_error(first: &GraphQlError, all: &[GraphQlError], response: &Response) -> ApiError {
    // A document that fails validation is not run, so its errors are all validation errors,
    // in the order the server met them: any one with a schema code says what the schema
    // lacks, whichever comes first.
    let schema_error = all.iter().find(|error| {
        error
            .extensions
            .as_ref()
            .and_then(|extensions| extensions.code.as_deref())
            .is_some_and(|code| SCHEMA_ERROR_CODES.contains(&code))
    });
    if let Some(error) = schema_error {
        return ApiError::Unsupported {
            message: error.message.clone(),
        };
    }
    match first.kind.as_deref() {
        Some("NOT_FOUND") => ApiError::NotFound,
        // An organization's SAML enforcement, when the answer carries REST's header (GitHub's
        // GraphQL docs do not describe its SSO answer; the header is read when present).
        Some("FORBIDDEN") if error::sso_url(response).is_some() => ApiError::SsoRequired {
            url: error::sso_url(response).unwrap_or_default(),
        },
        // Both mean this token cannot use the feature: the control is hidden, not broken.
        Some("FORBIDDEN" | "INSUFFICIENT_SCOPES") => ApiError::Http {
            status: StatusCode::FORBIDDEN,
            message: Some(first.message.clone()),
        },
        // The GraphQL limits answer 200 with an error: the primary one with either type, a
        // secondary one with only its message. `retry_at` reads the wait from the headers or
        // falls back to one minute.
        kind if matches!(kind, Some("RATE_LIMITED" | "RATE_LIMIT"))
            || rate_limit::names_rate_limit(&first.message) =>
        {
            ApiError::RateLimited {
                reset_at: rate_limit::retry_at(&response.headers, &response.body)
                    .unwrap_or_else(|| chrono::Utc::now() + chrono::TimeDelta::minutes(1)),
            }
        }
        _ => ApiError::GraphQl {
            messages: all.iter().map(|error| error.message.clone()).collect(),
        },
    }
}

/// Decodes a JSON body, naming the endpoint in the error.
pub(crate) fn decode<T: DeserializeOwned>(route: &'static str, body: &[u8]) -> Result<T, ApiError> {
    serde_json::from_slice(body).map_err(|source| ApiError::Decode { route, source })
}

/// The key of `repo` in [`Client::statuses_refused`]: owner and name as GitHub compares them.
fn refused_key(repo: &crate::RepoRef) -> String {
    format!("{}/{}", repo.owner, repo.name).to_ascii_lowercase()
}

/// The response's `ETag`, verbatim.
pub(crate) fn etag_of(response: &Response) -> Option<String> {
    response
        .headers
        .get(ETAG)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::ReplayTransport;

    fn client(host: &str, exchanges: &serde_json::Value) -> (Client, Arc<ReplayTransport>) {
        let scenario = serde_json::json!({ "exchanges": exchanges });
        let replay = Arc::new(ReplayTransport::from_json(&scenario.to_string()).unwrap());
        let client = Client::new(
            Host::new(host).unwrap(),
            Secret::new("gho_TESTtoken".to_owned()),
            replay.clone(),
        );
        (client, replay)
    }

    fn viewer_query(client: &Client) -> Result<serde_json::Value, ApiError> {
        let query = Query {
            name: "Viewer",
            route: "POST /graphql Viewer",
            text: "query Viewer { viewer { login } }",
        };
        futures::executor::block_on(client.graphql_query(&query, serde_json::json!({})))
    }

    #[test]
    fn a_graphql_sso_refusal_keeps_its_authorization_url() {
        let url = "https://github.com/orgs/acme/sso?authorization_request=FAKE789";
        let (client, _) = client(
            "github.com",
            &serde_json::json!([{
                "request": { "method": "POST", "url": "https://api.github.com/graphql" },
                "response": {
                    "status": 200,
                    "headers": { "x-github-sso": format!("required; url={url}") },
                    "body": {
                        "data": null,
                        "errors": [{ "type": "FORBIDDEN", "message": "Resource protected by organization SAML enforcement." }]
                    }
                }
            }]),
        );
        let error = viewer_query(&client).unwrap_err();
        assert!(
            matches!(&error, ApiError::SsoRequired { url: found } if found == url),
            "{error:?}"
        );
    }

    #[test]
    fn an_enterprise_servers_graphql_answer_sets_its_budget() {
        // The GraphQL endpoint (`/api/graphql`) lies outside the REST root (`/api/v3/`) but is
        // the same API.
        let (client, _) = client(
            "ghe.example.com",
            &serde_json::json!([{
                "request": { "method": "POST", "url": "https://ghe.example.com/api/graphql" },
                "response": {
                    "status": 200,
                    "headers": {
                        "x-ratelimit-limit": "5000",
                        "x-ratelimit-remaining": "4321",
                        "x-ratelimit-reset": "1796369248",
                        "x-ratelimit-resource": "graphql"
                    },
                    "body": { "data": { "viewer": { "login": "octocat" } } }
                }
            }]),
        );
        viewer_query(&client).unwrap();
        assert_eq!(
            client
                .rate_limit(RateResource::Graphql)
                .map(|limit| limit.remaining),
            Some(4321)
        );
    }
}
