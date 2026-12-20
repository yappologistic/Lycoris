//! Saved replies: the canned answers a user keeps in their GitHub settings, read for the
//! composer's picker with [`Client::saved_replies`].
//!
//! One GraphQL read of cost 1 returns up to [`MAX_SAVED_REPLIES`] of them, most recently
//! changed first (GitHub's default order). Callers read once per account per run and keep
//! the answer. The API cannot create or change a saved reply, so neither can Lycoris; they
//! are edited on GitHub's settings page.
//!
//! ```no_run
//! # async fn example(client: &lycoris_github::Client) -> Result<(), lycoris_github::ApiError> {
//! for reply in client.saved_replies().await? {
//!     tracing::debug!(title = %reply.title, "saved reply");
//! }
//! # Ok(())
//! # }
//! ```
//!
//! Errors: a server whose schema has no saved replies (an older Enterprise release) answers
//! [`ApiError::Unsupported`]; callers show an empty list then.

use serde::{Deserialize, Serialize};

use crate::graphql::{GraphQlOperation, OperationKind};
use crate::{ApiError, Client};

/// How many saved replies one read returns: GitHub's page limit. More are not fetched; a
/// picker is filtered by typing, and nobody scrolls past a hundred.
pub const MAX_SAVED_REPLIES: usize = 100;

/// One saved reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedReply {
    /// GitHub's node id; stable when the title changes.
    pub id: String,
    /// The name the user gave it.
    pub title: String,
    /// The Markdown that is inserted.
    pub body: String,
}

/// `SavedReplies` (`graphql/saved_replies.graphql`).
struct SavedReplies;

#[derive(Serialize)]
struct NoVariables {}

#[derive(Deserialize)]
struct Data {
    viewer: Viewer,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Viewer {
    saved_replies: Option<Connection>,
}

#[derive(Deserialize)]
struct Connection {
    #[serde(default)]
    nodes: Vec<Option<WireReply>>,
}

#[derive(Deserialize)]
struct WireReply {
    id: String,
    title: String,
    body: String,
}

impl GraphQlOperation for SavedReplies {
    const NAME: &'static str = "SavedReplies";
    const DOCUMENT: &'static str = include_str!("graphql/saved_replies.graphql");
    const KIND: OperationKind = OperationKind::Query;
    type Variables = NoVariables;
    type Data = Data;
}

impl Client {
    /// The signed-in user's saved replies, most recently changed first, at most
    /// [`MAX_SAVED_REPLIES`]. Replies without a body are left out: there is nothing to insert.
    #[tracing::instrument(skip_all)]
    pub async fn saved_replies(&self) -> Result<Vec<SavedReply>, ApiError> {
        let data = self.graphql::<SavedReplies>(&NoVariables {}).await?;
        let nodes = data
            .viewer
            .saved_replies
            .map_or_else(Vec::new, |connection| connection.nodes);
        Ok(nodes
            .into_iter()
            .flatten()
            .filter(|reply| !reply.body.trim().is_empty())
            .take(MAX_SAVED_REPLIES)
            .map(|reply| SavedReply {
                id: reply.id,
                title: reply.title,
                body: reply.body,
            })
            .collect())
    }
}
