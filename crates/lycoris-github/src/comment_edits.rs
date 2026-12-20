//! The edit history of a comment or a description: who changed it when, and the text
//! of each version, so a view can show each version's changes against the one before.
//!
//! API choice (docs.github.com/en/graphql/reference/interfaces#comment, checked 2026-12-12):
//! GraphQL `node(id).userContentEdits(first: 20)` on the `Comment` interface
//! (`graphql/comment_edits.graphql`), which issue comments, issues and pull requests share.
//! Each `UserContentEdit` carries the whole text as of that edit in `diff` (`None` once
//! someone deleted that version from the history). The read is lazy and one request: views
//! ask only when the user opens the "edited" marker, and keep the answer for the run.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::Client;
use crate::error::ApiError;
use crate::graphql::{GraphQlOperation, OperationKind};
use crate::timeline::Actor;

/// The most versions read for one comment.
pub const MAX_COMMENT_EDITS: usize = 20;

/// One version of a comment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommentEdit {
    /// Who made it; `None` for a deleted account.
    pub editor: Option<Actor>,
    /// When.
    pub at: DateTime<Utc>,
    /// The text as of this version; `None` when the version was deleted from the history.
    pub text: Option<String>,
}

/// A comment's edit history, newest version first.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CommentEdits {
    /// Up to [`MAX_COMMENT_EDITS`] versions, newest first.
    pub edits: Vec<CommentEdit>,
    /// How many versions GitHub keeps in all.
    pub total: u64,
    /// Whether the oldest version GitHub keeps is the text as first posted (then the last of
    /// `edits`, when all were read, is "created" rather than an edit).
    pub includes_created: bool,
}

impl CommentEdits {
    /// Whether the last of `edits` is the comment as first posted.
    pub fn ends_with_creation(&self) -> bool {
        self.includes_created
            && usize::try_from(self.total).is_ok_and(|total| total == self.edits.len())
    }
}

impl Client {
    /// The edit history of the comment, issue or pull request with GraphQL node `id`.
    /// [`ApiError::NotFound`] when the node is gone or is not a comment.
    #[tracing::instrument(skip_all)]
    pub async fn comment_edits(&self, id: &str) -> Result<CommentEdits, ApiError> {
        let data = self
            .graphql::<CommentEditsQuery>(&Variables { id: id.to_owned() })
            .await?;
        let node = data.node.ok_or(ApiError::NotFound)?;
        let connection = node.user_content_edits.ok_or(ApiError::NotFound)?;
        let mut edits: Vec<CommentEdit> = connection
            .nodes
            .into_iter()
            .flatten()
            .map(|edit| CommentEdit {
                editor: edit.editor,
                at: edit.edited_at,
                text: if edit.deleted_at.is_some() {
                    None
                } else {
                    edit.diff
                },
            })
            .collect();
        // Newest first, whatever order the server sends.
        edits.sort_by_key(|edit| std::cmp::Reverse(edit.at));
        Ok(CommentEdits {
            edits,
            total: connection.total_count,
            includes_created: node.includes_created_edit,
        })
    }
}

/// `graphql/comment_edits.graphql`.
struct CommentEditsQuery;

impl GraphQlOperation for CommentEditsQuery {
    const NAME: &'static str = "CommentEdits";
    const DOCUMENT: &'static str = include_str!("graphql/comment_edits.graphql");
    const KIND: OperationKind = OperationKind::Query;
    type Variables = Variables;
    type Data = Data;
}

#[derive(Serialize)]
struct Variables {
    id: String,
}

#[derive(Deserialize)]
struct Data {
    node: Option<WireNode>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireNode {
    #[serde(default)]
    includes_created_edit: bool,
    user_content_edits: Option<WireEdits>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireEdits {
    total_count: u64,
    nodes: Vec<Option<WireEdit>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireEdit {
    edited_at: DateTime<Utc>,
    editor: Option<Actor>,
    diff: Option<String>,
    deleted_at: Option<DateTime<Utc>>,
}
