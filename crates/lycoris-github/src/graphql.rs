//! The typed GraphQL runner: [`GraphQlOperation`] and [`Client::graphql`].
//!
//! Each operation is a `.graphql` file under `src/graphql/` beside hand-written serde types for
//! its variables and data. The file holds one operation (and the fragments it uses), whose name
//! is [`GraphQlOperation::NAME`]. A test validates every file against the vendored public
//! schema (`src/graphql/schema.docs.graphql`, from
//! <https://docs.github.com/public/fpt/schema.docs.graphql>), so a field GitHub renamed or
//! removed fails the build's tests rather than the user's screen.
//!
//! Queries ask for `rateLimit { cost remaining resetAt }` so their cost shows in the response;
//! the `x-ratelimit-*` headers stay the authoritative budget (GitHub's docs say so), and the
//! [`Scheduler`](crate::Scheduler) reads them.
//!
//! ```no_run
//! use lycoris_github::{ApiError, Client, GraphQlOperation, OperationKind};
//! use serde::{Deserialize, Serialize};
//!
//! /// `query ViewerLogin { viewer { login } }` in `src/graphql/viewer_login.graphql`.
//! struct ViewerLogin;
//!
//! #[derive(Serialize)]
//! struct NoVariables {}
//!
//! #[derive(Deserialize)]
//! struct Data {
//!     viewer: Viewer,
//! }
//!
//! #[derive(Deserialize)]
//! struct Viewer {
//!     login: String,
//! }
//!
//! impl GraphQlOperation for ViewerLogin {
//!     const NAME: &'static str = "ViewerLogin";
//!     const DOCUMENT: &'static str = "query ViewerLogin { viewer { login } }";
//!     const KIND: OperationKind = OperationKind::Query;
//!     type Variables = NoVariables;
//!     type Data = Data;
//! }
//!
//! async fn login(client: &Client) -> Result<String, ApiError> {
//!     let data = client.graphql::<ViewerLogin>(&NoVariables {}).await?;
//!     Ok(data.viewer.login)
//! }
//! ```
//!
//! Errors: an entry in the response's `errors` fails the call, with one exception. An answer
//! whose every error is `FORBIDDEN` or `NOT_FOUND` deeper than the object asked for (a path
//! longer than `repository.pullRequest`: a cross-reference into an organisation that restricts
//! OAuth apps, a deleted commit) is partial: those fields come back null, the errors are logged,
//! and the `data` is returned. The decoders skip null nodes. Otherwise `NOT_FOUND` maps to
//! [`ApiError::NotFound`], `RATE_LIMITED` to [`ApiError::RateLimited`], `FORBIDDEN` and
//! `INSUFFICIENT_SCOPES` to a 403 [`ApiError::Http`] (the control is unavailable with this token),
//! a schema validation error (any error whose `extensions.code` is `undefinedField`,
//! `undefinedType`, `argumentNotAccepted` or `argumentLiteralsIncompatible`: an older Enterprise
//! server) to [`ApiError::Unsupported`], and anything else to [`ApiError::GraphQl`].

use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::transport::RequestClass;
use crate::{ApiError, Client};

/// Whether an operation reads or changes data. Mutations are writes for the
/// [`Scheduler`](crate::Scheduler): one at a time per host, at least a second apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OperationKind {
    /// `query …`
    Query,
    /// `mutation …`
    Mutation,
}

impl OperationKind {
    pub(crate) fn class(self) -> RequestClass {
        match self {
            OperationKind::Query => RequestClass::Read,
            OperationKind::Mutation => RequestClass::Write,
        }
    }
}

/// One GraphQL operation with its document and types. Implemented by a unit struct per
/// `.graphql` file in the feature's module.
pub trait GraphQlOperation {
    /// The operation name; must equal the `query <Name>` or `mutation <Name>` in the document.
    const NAME: &'static str;
    /// The document text, normally `include_str!("graphql/<file>.graphql")`.
    const DOCUMENT: &'static str;
    /// Query or mutation.
    const KIND: OperationKind;
    /// The variables, serialized as the request's `variables` object.
    type Variables: Serialize;
    /// The response's `data`.
    type Data: DeserializeOwned;
}

impl Client {
    /// Runs `Q` with `variables` and returns its `data`. Requests carry this client's
    /// [`Priority`](crate::Priority); queries are reads and mutations writes for the scheduler.
    /// Errors and partial answers: see the module docs.
    #[tracing::instrument(skip_all, fields(operation = Q::NAME))]
    pub async fn graphql<Q: GraphQlOperation>(
        &self,
        variables: &Q::Variables,
    ) -> Result<Q::Data, ApiError> {
        let variables = serde_json::to_value(variables).map_err(|source| ApiError::Decode {
            route: Q::NAME,
            source,
        })?;
        self.run_graphql(Q::NAME, Q::NAME, Q::DOCUMENT, variables, Q::KIND.class())
            .await
    }

    /// Runs a query whose document is built at run time (one alias per visible item, for
    /// instance) and returns its `data`. Always a read. Keep a one-item form of the document in a
    /// `.graphql` file so the schema test checks its fields.
    #[tracing::instrument(skip_all, fields(operation = operation))]
    pub async fn graphql_document<D: DeserializeOwned>(
        &self,
        operation: &'static str,
        document: String,
        variables: serde_json::Value,
    ) -> Result<D, ApiError> {
        self.run_graphql(
            operation,
            operation,
            &document,
            variables,
            RequestClass::Read,
        )
        .await
    }
}
