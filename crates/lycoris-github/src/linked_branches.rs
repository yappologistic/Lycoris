//! Branches linked to an issue on GitHub: creating one with `createLinkedBranch`
//! (`graphql/create_linked_branch.graphql`). The issue detail reads the linked branches
//! (`Issue.linkedBranches`) with the rest of the issue.
//!
//! API choice (docs.github.com/en/graphql/reference/mutations#createlinkedbranch, checked
//! 2026-12-12): the mutation takes the issue's node id, the commit to start from and the
//! branch name, and creates the branch in the issue's repository. It needs write access;
//! GitHub refuses otherwise (a 403, or a GraphQL `FORBIDDEN` error), and callers keep the
//! branch local instead.

use bytes::Bytes;
use serde::Serialize;

use crate::WriteRequest;
use crate::client::decode;
use crate::error::ApiError;
use crate::graphql::{GraphQlOperation, OperationKind};
use crate::issues::LinkedBranch;

/// A branch to create on GitHub and link to an issue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewLinkedBranch {
    /// The issue's GraphQL node id ([`crate::IssueDetail::id`]).
    pub issue_id: String,
    /// The commit the branch starts at (the default branch's head).
    pub oid: String,
    /// The branch name.
    pub name: String,
}

impl NewLinkedBranch {
    /// The write that creates the branch, for the write queue ([`crate::Client::write`]).
    /// Decode its answer with [`LinkedBranch::from_created`].
    pub fn write(&self) -> WriteRequest {
        WriteRequest::mutation::<CreateLinkedBranch>(&Variables {
            issue_id: self.issue_id.clone(),
            oid: self.oid.clone(),
            name: self.name.clone(),
        })
        .unwrap_or_else(|_| {
            debug_assert!(false, "string variables always serialise");
            WriteRequest::GraphQl {
                operation: CreateLinkedBranch::NAME.to_owned(),
                document: CreateLinkedBranch::DOCUMENT.to_owned(),
                variables: serde_json::Value::Null,
            }
        })
    }
}

impl LinkedBranch {
    /// The branch in the `data` a `createLinkedBranch` answered.
    pub fn from_created(body: &Bytes) -> Result<LinkedBranch, ApiError> {
        let data: serde_json::Value = decode(CreateLinkedBranch::NAME, body)?;
        let reference = data
            .pointer("/createLinkedBranch/linkedBranch/ref")
            .ok_or_else(|| ApiError::GraphQl {
                messages: vec!["createLinkedBranch answered without a branch".to_owned()],
            })?;
        let text = |pointer: &str| {
            reference
                .pointer(pointer)
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        };
        match (text("/name"), text("/repository/nameWithOwner")) {
            (Some(name), Some(repository)) => Ok(LinkedBranch { name, repository }),
            _ => Err(ApiError::GraphQl {
                messages: vec!["createLinkedBranch answered without a branch name".to_owned()],
            }),
        }
    }
}

/// `graphql/create_linked_branch.graphql`.
struct CreateLinkedBranch;

impl GraphQlOperation for CreateLinkedBranch {
    const NAME: &'static str = "CreateLinkedBranch";
    const DOCUMENT: &'static str = include_str!("graphql/create_linked_branch.graphql");
    const KIND: OperationKind = OperationKind::Mutation;
    type Variables = Variables;
    type Data = serde_json::Value;
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Variables {
    issue_id: String,
    oid: String,
    name: String,
}
