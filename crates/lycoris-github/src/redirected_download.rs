//! Downloads the API answers with a redirect: a workflow artifact, a release file.
//!
//! `api.github.com` answers such a request with a 302 to a storage host and a signed URL that
//! works for about a minute. [`Client::download_redirected`] follows it **without the token**:
//! the signed URL is its own credential, and an address an answer names never gets the
//! account's. The one exception is a redirect to this host's own API (a renamed repository's
//! address), which is asked with the token like any API request. An `http://` target is
//! refused without contacting it.
//!
//! A link that expired before it was used (403 or 404 from the storage host) is asked for
//! again, once. The body goes to the caller's sink chunk by chunk ([`Transport::download`]).
//!
//! [`Transport::download`]: crate::Transport::download

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use http::header::{ACCEPT, LOCATION, USER_AGENT};
use http::{HeaderValue, Method, StatusCode};
use parking_lot::Mutex;
use url::Url;

use crate::client::{Client, USER_AGENT_VALUE};
use crate::error::{self, ApiError};
use crate::transport::{DownloadProgress, DownloadProgressFn, DownloadSink, Request, Response};

/// The most redirects from the API to itself one download follows (a repository renamed more
/// than once is still one redirect).
const MAX_API_REDIRECTS: usize = 3;

/// The routes a download's two requests are logged under, and what the API is asked for.
pub(crate) struct Routes {
    /// The API request's route.
    pub api: &'static str,
    /// The storage request's route.
    pub storage: &'static str,
    /// The media type to ask the API for, when it is not the usual one.
    pub accept: Option<&'static str>,
}

/// The `Location` of a redirect, when it is an `https` URL.
pub(crate) fn https_location(response: &Response) -> Option<Url> {
    response
        .headers
        .get(LOCATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| Url::parse(value).ok())
        .filter(|location| location.scheme() == "https")
}

/// One caller's sink and progress callback, lent to each request of a download that may ask
/// twice (the API's redirect, then the blob; and both again after an expired link). Only a
/// 2xx body is ever written, so at most one request writes.
struct SharedTarget {
    sink: Arc<Mutex<Box<dyn DownloadSink>>>,
    progress: Arc<Mutex<DownloadProgressFn>>,
    received: Arc<AtomicU64>,
}

impl SharedTarget {
    fn new(sink: Box<dyn DownloadSink>, progress: DownloadProgressFn) -> SharedTarget {
        SharedTarget {
            sink: Arc::new(Mutex::new(sink)),
            progress: Arc::new(Mutex::new(progress)),
            received: Arc::default(),
        }
    }

    /// A sink and a progress callback for one request, both forwarding to the caller's.
    fn handles(&self) -> (Box<dyn DownloadSink>, DownloadProgressFn) {
        let sink = self.sink.clone();
        let progress = self.progress.clone();
        let received = self.received.clone();
        (
            Box::new(move |chunk: &[u8]| sink.lock().write(chunk)),
            Box::new(move |report: DownloadProgress| {
                received.store(report.received, Ordering::Relaxed);
                (progress.lock())(report);
            }),
        )
    }

    /// Body bytes written so far.
    fn received(&self) -> u64 {
        self.received.load(Ordering::Relaxed)
    }
}

impl Client {
    /// Streams what the API address `url` leads to into `sink` (module docs) and returns its
    /// length. A failure after the first byte leaves what the sink already took: the caller
    /// discards it.
    pub(crate) async fn download_redirected(
        &self,
        url: Url,
        routes: Routes,
        sink: Box<dyn DownloadSink>,
        progress: DownloadProgressFn,
    ) -> Result<u64, ApiError> {
        let target = SharedTarget::new(sink, progress);
        let mut url = url;
        let mut api_redirects = 0;
        let mut asked_again = false;
        loop {
            let mut request = self.request(Method::GET, url.clone(), routes.api)?;
            if let Some(accept) = routes.accept {
                request = request.header(ACCEPT, HeaderValue::from_static(accept));
            }
            let (sink, progress) = target.handles();
            let response = self.download(request, sink, progress).await?;
            if response.status.is_success() {
                // The server sent the file itself (no redirect in between).
                return Ok(target.received());
            }
            if !response.status.is_redirection() {
                return Err(error::from_response(&response));
            }
            let location = https_location(&response).ok_or_else(|| ApiError::Http {
                status: response.status,
                message: Some("the download's redirect has no usable https location".to_owned()),
            })?;
            if self.is_api_url(&location) && api_redirects < MAX_API_REDIRECTS {
                api_redirects += 1;
                url = location;
                continue;
            }
            // A plain request: no Authorization, no GitHub media type or version.
            let download = Request::new(Method::GET, location, routes.storage)
                .header(USER_AGENT, HeaderValue::from_static(USER_AGENT_VALUE));
            let (sink, progress) = target.handles();
            let blob = self.download(download, sink, progress).await?;
            if blob.status.is_success() {
                return Ok(target.received());
            }
            // Storage refuses a signed link past its minute with 403 (or 404): nothing
            // reached the sink, so the link is asked for again, once.
            let expired = matches!(blob.status, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND);
            if expired && !asked_again {
                asked_again = true;
                continue;
            }
            return Err(if blob.status == StatusCode::NOT_FOUND {
                ApiError::NotFound
            } else {
                ApiError::Http {
                    status: blob.status,
                    message: None,
                }
            });
        }
    }
}
