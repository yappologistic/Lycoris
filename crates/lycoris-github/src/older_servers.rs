//! Reads that an older GitHub Enterprise Server refuses, and the basic documents they fall
//! back to.
//!
//! A server whose schema lacks any field, type, argument or enum value a GraphQL document
//! uses refuses the whole document ([`ApiError::Unsupported`]): one newer field, and a
//! screen loads nothing. GitHub publishes each release's schema
//! (`docs.github.com/public/ghes-<version>/schema.docs-enterprise.graphql`, and the
//! `github/docs` history for retired releases). Every document of this crate was validated
//! against 3.16 to 3.23 on 2026-12-13; these are the ones a release from 3.17 on refuses,
//! each with the field that release lacks:
//!
//! | Document | Refused before | Because of |
//! |---|---|---|
//! | issue detail | 3.22 | issue fields (3.21, 3.22), dependencies (3.19), issue type events (3.18) |
//! | issue timeline pages | 3.19 | the dependency and issue type events |
//! | pull request detail | 3.23 | `PullRequest.viewerCanAssign`, `stack` and `stackEntry` |
//! | pull request rows (list, search, filtered list) | 3.23 | `PullRequest.stackEntry` |
//! | review threads | 3.19 | `PullRequestReviewComment.viewerCanUnminimize` |
//!
//! Each of them has a second, basic document (`graphql/*_basic.graphql`): the same query
//! without those fields, which 3.17 and later accept (a test checks every basic document
//! against the 3.17 schema). The issue rows (list, search, filtered list) have one too,
//! although every published schema from 3.17 has their fields. [`Client::graphql_or_basic`]
//! runs such a read:
//!
//! - a host is asked with the full document until it refuses one with a schema error; that
//!   one call is then answered from the basic document (two requests);
//! - the refusal is remembered in the client's [`ServerSchemas`], per host and per
//!   [`DocumentKind`], because a server can take one kind and refuse another. Later calls
//!   of that kind send the basic document alone. The session gives all its clients one
//!   [`ServerSchemas`] ([`Client::with_schemas`]), so a host is refused once per run and
//!   kind, not once per request, account or renewed token. A host upgraded while the app
//!   runs gets the full documents at the next start;
//! - only a schema error falls back. A refused token, a rate limit, a missing repository or
//!   a failed connection is returned as it is, and nothing is remembered;
//! - a basic document the host refuses as well (a server older than 3.17) is that call's
//!   error: it is not asked again within the call.
//!
//! A basic answer decodes into the same models with the missing fields absent, exactly like
//! a body cached before those fields existed; the module of each read says what its models
//! hold then. This fallback is the one place the client sends a second request on its own.

use std::collections::BTreeSet;
use std::sync::Arc;

use parking_lot::Mutex;

use crate::error::ApiError;
use crate::graphql::GraphQlOperation;
use crate::{Client, Host};

/// Which of a read's two documents answered (module docs).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Documents {
    /// The document with every field.
    Full,
    /// The document without the newer fields, for a host whose schema refused the full one.
    Basic,
}

/// The kinds of document with a basic form. A host's refusals are remembered per kind: a
/// server can have every field of one and lack a field of another.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum DocumentKind {
    /// The issue documents built on the `IssueRow` fragment: list, search and filtered list.
    IssueRows,
    /// An issue's detail and its later timeline pages.
    IssueDetail,
    /// The pull request documents built on the `PullRowFields` fragment: list, search and
    /// filtered list.
    PullRows,
    /// A pull request's detail (header, sidebar and merge box).
    PullDetail,
    /// A pull request's review threads.
    ReviewThreads,
}

/// Which hosts refused a full document with a schema error: the memory behind the fallback
/// to the basic documents (module docs).
///
/// Cheap to clone; clones share one record, and it is safe to use from any thread. A
/// [`Client`] starts with a record of its own; [`Client::with_schemas`] makes clients share
/// one, as the session does for all of its clients: accounts on one host share its schema,
/// and a client is rebuilt whenever its token is renewed. Nothing is ever forgotten: a
/// record lives as long as the run.
///
/// ```
/// use lycoris_github::{DocumentKind, ServerSchemas};
///
/// let schemas = ServerSchemas::new();
/// // Until a host refuses a full document, it is asked for everything.
/// assert!(!schemas.reads_basic("ghe.example.com", DocumentKind::IssueDetail));
/// assert!(!schemas.reads_basic("ghe.example.com", DocumentKind::PullDetail));
/// ```
#[derive(Debug, Clone, Default)]
pub struct ServerSchemas {
    /// The hosts ([`Host::name`]) that refused, with the kind of document each refused.
    basic_only: Arc<Mutex<BTreeSet<(String, DocumentKind)>>>,
}

impl ServerSchemas {
    /// A record in which no host has refused anything.
    pub fn new() -> ServerSchemas {
        ServerSchemas::default()
    }

    /// Whether `host` (a [`Host::name`]) refused a full document of `kind`, so reads of that
    /// kind send it the basic document and come without the newer fields.
    pub fn reads_basic(&self, host: &str, kind: DocumentKind) -> bool {
        self.basic_only.lock().contains(&(host.to_owned(), kind))
    }

    /// Remembers that `host` refused a full document of `kind`, saying why (`message`, the
    /// server's own) in the log the first time.
    fn remember_refusal(&self, host: &Host, kind: DocumentKind, message: &str) {
        if self
            .basic_only
            .lock()
            .insert((host.name().to_owned(), kind))
        {
            tracing::info!(
                host = host.name(),
                ?kind,
                message,
                "this GitHub server's schema lacks a field; reading without the newer fields"
            );
        }
    }
}

impl Client {
    /// This client, remembering which hosts refuse which full documents in `schemas` instead
    /// of a record of its own, so every client given the same `schemas` learns from one
    /// refusal.
    #[must_use]
    pub fn with_schemas(mut self, schemas: ServerSchemas) -> Client {
        self.schemas = schemas;
        self
    }

    /// The record of which hosts refuse which full documents that this client reads and
    /// writes.
    pub fn schemas(&self) -> &ServerSchemas {
        &self.schemas
    }

    /// Runs a read of `kind`: `Full`, or `Basic` (the same query without the newer fields)
    /// for a host that refused a full document of that kind, now or earlier in this run.
    /// Returns the data with the documents that answered. See the module docs for the
    /// rules; only [`ApiError::Unsupported`] falls back, and it is remembered for the host.
    pub(crate) async fn graphql_or_basic<Full, Basic>(
        &self,
        kind: DocumentKind,
        variables: &Full::Variables,
    ) -> Result<(Full::Data, Documents), ApiError>
    where
        Full: GraphQlOperation,
        Basic: GraphQlOperation<Variables = Full::Variables, Data = Full::Data>,
    {
        if !self.schemas.reads_basic(self.host().name(), kind) {
            match self.graphql::<Full>(variables).await {
                Err(ApiError::Unsupported { message }) => {
                    self.schemas.remember_refusal(self.host(), kind, &message);
                }
                answer => return answer.map(|data| (data, Documents::Full)),
            }
        }
        let data = self.graphql::<Basic>(variables).await?;
        Ok((data, Documents::Basic))
    }
}
