//! Committing a suggested change on GitHub: read the file at the pull request's head,
//! then `createCommitOnBranch` with the new contents and `expectedHeadOid`, so a branch that
//! moved in the meantime is refused instead of overwritten.
//!
//! The commit is made by GitHub as the viewer (signed by GitHub). The message carries the
//! reviewers as `Co-authored-by` trailers, as a local commit does.

use bytes::Bytes;
use http::Method;
use http::header::ACCEPT;
use serde::Serialize;

use crate::Client;
use crate::client::{WriteRequest, decode};
use crate::error::ApiError;
use crate::repos::RepoRef;

const FILE_ROUTE: &str = "GET /repos/{owner}/{repo}/contents/{path}?ref={sha}";
const COMMIT_ROUTE: &str = "POST /graphql CreateCommitOnBranch";
const DOCUMENT: &str = include_str!("graphql/create_commit_on_branch.graphql");

/// The raw media type of the contents endpoint: the file's bytes instead of base64 JSON.
const RAW: &str = "application/vnd.github.raw+json";

/// The start of GitHub's refusal when the branch no longer points at `expectedHeadOid`
/// ("Expected branch to point to \"…\" but it did not. Pull and try again.").
const STALE_HEAD: &str = "Expected branch to point to";

/// One file's new contents, committed on a branch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BranchCommit {
    /// The repository.
    pub repo: RepoRef,
    /// The branch (unqualified, as a pull request's head branch is named).
    pub branch: String,
    /// What the branch must still point at; GitHub refuses the commit otherwise.
    pub expected_head: String,
    /// The file, relative to the repository root.
    pub path: String,
    /// Its new contents.
    pub contents: Vec<u8>,
    /// The commit message's first line.
    pub headline: String,
    /// The rest of the message (trailers included), possibly empty.
    pub body: String,
}

impl Client {
    /// The bytes of `path` at commit `oid` in `repo`, through the contents API.
    ///
    /// A path no git tree can hold (an empty, `.` or `..` segment) is
    /// [`ApiError::NotFound`] without a request: the URL builder drops such segments, so
    /// `src/../a.rs` would silently read `src/a.rs` and `..` the directory listing.
    #[tracing::instrument(skip_all)]
    pub async fn file_at(&self, repo: &RepoRef, oid: &str, path: &str) -> Result<Bytes, ApiError> {
        if path
            .split('/')
            .any(|segment| matches!(segment, "" | "." | ".."))
        {
            return Err(ApiError::NotFound);
        }
        let mut segments = vec!["repos", repo.owner.as_str(), repo.name.as_str(), "contents"];
        segments.extend(path.split('/'));
        let mut url = self.rest_url(&segments);
        url.query_pairs_mut().append_pair("ref", oid);
        let request = self
            .request(Method::GET, url, FILE_ROUTE)?
            .header(ACCEPT, http::HeaderValue::from_static(RAW));
        Ok(self.send_ok(request).await?.body)
    }
}

impl WriteRequest {
    /// `createCommitOnBranch` for `commit`.
    pub fn commit_on_branch(commit: &BranchCommit) -> WriteRequest {
        let input = CommitInput {
            branch: Branch {
                repository_name_with_owner: format!("{}/{}", commit.repo.owner, commit.repo.name),
                branch_name: &commit.branch,
            },
            expected_head_oid: &commit.expected_head,
            message: Message {
                headline: &commit.headline,
                body: &commit.body,
            },
            file_changes: FileChanges {
                additions: vec![Addition {
                    path: &commit.path,
                    contents: base64(&commit.contents),
                }],
            },
        };
        WriteRequest::GraphQl {
            operation: "CreateCommitOnBranch".to_owned(),
            document: DOCUMENT.to_owned(),
            variables: serde_json::json!({ "input": input }),
        }
    }
}

/// The new commit's oid in the `data` a `createCommitOnBranch` answered.
pub fn committed_oid(body: &Bytes) -> Result<String, ApiError> {
    let data: serde_json::Value = decode(COMMIT_ROUTE, body)?;
    data.pointer("/createCommitOnBranch/commit/oid")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| ApiError::GraphQl {
            messages: vec!["createCommitOnBranch answered without a commit".to_owned()],
        })
}

/// Whether GitHub's refusal (`messages` of a GraphQL error) says the branch moved past the
/// expected head: the user is told "This changed on GitHub; refresh and try again".
pub fn is_stale_head(message: &str) -> bool {
    message.contains(STALE_HEAD)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CommitInput<'a> {
    branch: Branch<'a>,
    expected_head_oid: &'a str,
    message: Message<'a>,
    file_changes: FileChanges<'a>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Branch<'a> {
    repository_name_with_owner: String,
    branch_name: &'a str,
}

#[derive(Serialize)]
struct Message<'a> {
    headline: &'a str,
    body: &'a str,
}

#[derive(Serialize)]
struct FileChanges<'a> {
    additions: Vec<Addition<'a>>,
}

#[derive(Serialize)]
struct Addition<'a> {
    path: &'a str,
    contents: String,
}

/// Standard base64 with padding (RFC 4648 §4), as GitHub's `Base64String` expects.
fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let group = chunk.iter().enumerate().fold(0u32, |group, (index, byte)| {
            group | u32::from(*byte) << (16 - 8 * index)
        });
        for index in 0..4 {
            if index <= chunk.len() {
                let sextet = (group >> (18 - 6 * index)) & 0x3f;
                let symbol = usize::try_from(sextet)
                    .ok()
                    .and_then(|index| ALPHABET.get(index))
                    .copied()
                    .unwrap_or(b'=');
                out.push(char::from(symbol));
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_the_rfc_test_vectors() {
        // RFC 4648 §10.
        for (input, encoded) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64(input.as_bytes()), encoded, "{input:?}");
        }
        assert_eq!(base64(&[0xff, 0xfe, 0x00]), "//4A");
    }

    #[test]
    fn a_stale_head_is_recognised_by_github_s_words() {
        assert!(is_stale_head(
            "Expected branch to point to \"1111111111111111111111111111111111111111\" but it did \
             not. Pull and try again."
        ));
        assert!(!is_stale_head(
            "A path was requested for deletion which does not exist"
        ));
    }
}
