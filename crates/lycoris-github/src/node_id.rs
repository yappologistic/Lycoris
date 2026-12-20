//! GraphQL node ids as types of their own.
//!
//! GitHub's GraphQL API names every object by an opaque node id, and its mutations take
//! several of them at once: a reply names a review and a thread, a branch update names a pull
//! request beside a commit. As plain strings two ids swap without a compile error, and the
//! write that results is public the moment it is sent. So each kind of node a review or merge
//! write names has its own type here, and those write constructors
//! ([`crate::WriteRequest`]) take these types, never `&str`.
//!
//! The types are transparent over the id's text: they serialize and deserialize as the
//! string GitHub sent, so a model can hold one straight from the wire and a cache written
//! with plain strings still reads.
//!
//! A reply names its review, then its thread:
//!
//! ```
//! use lycoris_github::{ReviewNodeId, ThreadNodeId, WriteRequest};
//!
//! let review = ReviewNodeId::new("PRR_kwDOAAABmc000001");
//! let thread = ThreadNodeId::new("PRRT_kwDOAAABmc000001");
//! let _reply = WriteRequest::add_review_reply(&review, &thread, "Done.");
//! ```
//!
//! With the two swapped it does not build:
//!
//! ```compile_fail
//! use lycoris_github::{ReviewNodeId, ThreadNodeId, WriteRequest};
//!
//! let review = ReviewNodeId::new("PRR_kwDOAAABmc000001");
//! let thread = ThreadNodeId::new("PRRT_kwDOAAABmc000001");
//! let _reply = WriteRequest::add_review_reply(&thread, &review, "Done.");
//! ```

use serde::{Deserialize, Serialize};

macro_rules! node_id {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(String);

        impl $name {
            /// The id GitHub gave for a node of this kind.
            pub fn new(id: impl Into<String>) -> Self {
                Self(id.into())
            }

            /// The id as GitHub wrote it.
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(&self.0)
            }
        }
    };
}

node_id! {
    /// The node id of a pull request (`PR_…`).
    PullNodeId
}

node_id! {
    /// The node id of a pull request review (`PRR_…`), pending or submitted.
    ReviewNodeId
}

node_id! {
    /// The node id of a review thread (`PRRT_…`).
    ThreadNodeId
}

node_id! {
    /// The node id of a comment: a review comment (`PRRC_…`), or for hiding any comment kind
    /// GitHub can minimize (an issue comment, a review).
    CommentNodeId
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The wire and the cache see the bare string, both ways.
    #[test]
    fn a_node_id_is_its_text_on_the_wire() {
        let thread = ThreadNodeId::new("PRRT_kwDOAAABmc000001");
        assert_eq!(
            serde_json::to_string(&thread).unwrap(),
            "\"PRRT_kwDOAAABmc000001\""
        );
        let read: ThreadNodeId = serde_json::from_str("\"PRRT_kwDOAAABmc000001\"").unwrap();
        assert_eq!(read, thread);
        assert_eq!(read.as_str(), "PRRT_kwDOAAABmc000001");
        assert_eq!(read.to_string(), "PRRT_kwDOAAABmc000001");
    }
}
