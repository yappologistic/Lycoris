//! Conversation comments and reactions as queueable writes ([`WriteRequest`]): posting,
//! editing and deleting issue comments (a pull request's conversation comments are issue
//! comments), and adding or removing the viewer's reactions. Hiding one is the review
//! threads' `minimizeComment` ([`WriteRequest::hide_comment`]), which takes any comment.
//!
//! - Comments: REST `POST /repos/{owner}/{repo}/issues/{number}/comments`,
//!   `PATCH /repos/{owner}/{repo}/issues/comments/{comment_id}` and
//!   `DELETE /repos/{owner}/{repo}/issues/comments/{comment_id}`
//!   (docs.github.com/en/rest/issues/comments, API version 2026-03-10).
//!   [`Comment::from_created`] reads the posted comment from the response.
//! - Reactions: GraphQL `addReaction` and `removeReaction` (docs.github.com/en/graphql/
//!   reference/mutations). The REST endpoints need the reaction's own id to remove it, which
//!   the timeline reads do not carry, and they cannot react to reviews; the mutations take
//!   the subject's node id and the content, so one queued write does either.
//! - Current bodies: [`Client::current_body`] reads the description of an issue or pull request
//!   (`GET /repos/{owner}/{repo}/issues/{number}`; a pull request is an issue there) or a
//!   comment (`GET /repos/{owner}/{repo}/issues/comments/{comment_id}`) as GitHub has it now,
//!   so a task-list toggle changes one character of the current text, not of what the user saw.
//! - Images in comments: [`Client::comment_image`] downloads one, at most
//!   [`MAX_IMAGE_BYTES`], sending the token only to the host's own `user-attachments` (the
//!   files people attach to private repositories' comments).

use bytes::Bytes;
use chrono::{DateTime, Utc};
use http::header::{CONTENT_RANGE, RANGE, USER_AGENT};
use http::{HeaderValue, Method, StatusCode};
use serde::Deserialize;
use url::Url;

use crate::Client;
use crate::client::{USER_AGENT_VALUE, WriteRequest, decode};
use crate::error::{self, ApiError};
use crate::repos::RepoRef;
use crate::timeline::{Actor, Comment, ReactionContent};
use crate::transport::Request;

/// The largest image a comment may show, in bytes. Larger images show as their link.
pub const MAX_IMAGE_BYTES: u64 = 10 * 1024 * 1024;

/// The route images are logged under (never the URL, which may carry a signed token).
const IMAGE_ROUTE: &str = "GET comment image";

/// The `Range` an image is asked for with: its first [`MAX_IMAGE_BYTES`] + 1 bytes, so a
/// larger image shows up as larger without being sent whole.
const IMAGE_RANGE: &str = "bytes=0-10485760";

/// The routes current bodies are read under, for logs and error messages.
const ISSUE_BODY_ROUTE: &str = "GET /repos/{owner}/{repo}/issues/{number}";
const COMMENT_BODY_ROUTE: &str = "GET /repos/{owner}/{repo}/issues/comments/{comment_id}";

/// The route a posted comment is decoded under, for error messages.
const ADD_COMMENT_ROUTE: &str = "POST /repos/{owner}/{repo}/issues/{number}/comments";

const ADD_REACTION: &str = include_str!("graphql/add_reaction.graphql");
const REMOVE_REACTION: &str = include_str!("graphql/remove_reaction.graphql");

/// An issue comment in a REST response.
#[derive(Deserialize)]
struct WireRestComment {
    id: u64,
    node_id: String,
    user: Option<WireUser>,
    body: Option<String>,
    created_at: DateTime<Utc>,
    html_url: String,
}

/// Any issue, pull request or comment, for its body alone (`null` when it has none).
#[derive(Deserialize)]
struct WireBody {
    body: Option<String>,
}

/// Whose Markdown body [`Client::current_body`] reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BodyOf {
    /// The description of the issue or pull request with this number.
    Issue(u64),
    /// The issue (or pull request conversation) comment with this REST id.
    Comment(u64),
}

#[derive(Deserialize)]
struct WireUser {
    login: String,
    avatar_url: String,
    /// `User`, `Bot` or `Organization`.
    #[serde(rename = "type", default)]
    kind: Option<String>,
}

impl Comment {
    /// The comment GitHub answered [`WriteRequest::add_comment`] with: the viewer's,
    /// editable, without reactions yet. The response carries no rendered HTML (the default
    /// media type), so `body_html` is empty until the next timeline read brings it.
    pub fn from_created(body: &[u8]) -> Result<Comment, ApiError> {
        let wire: WireRestComment = decode(ADD_COMMENT_ROUTE, body)?;
        Ok(Comment {
            id: wire.node_id,
            database_id: Some(wire.id),
            author: wire.user.map(|user| Actor {
                login: user.login,
                avatar_url: user.avatar_url,
                is_bot: user.kind.as_deref() == Some("Bot"),
            }),
            body: wire.body.unwrap_or_default(),
            body_html: String::new(),
            created_at: wire.created_at,
            edited: false,
            url: wire.html_url,
            minimized: None,
            viewer_can_update: true,
            viewer_can_react: true,
            viewer_did_author: true,
            reactions: Vec::new(),
        })
    }
}

impl Client {
    /// The Markdown body of `of` in `repo` as GitHub has it now (empty when it has none),
    /// read unconditionally so no cached copy stands in for it.
    #[tracing::instrument(skip_all)]
    pub async fn current_body(&self, repo: &RepoRef, of: BodyOf) -> Result<String, ApiError> {
        let (url, route) = match of {
            BodyOf::Issue(number) => (
                self.rest_url(&[
                    "repos",
                    &repo.owner,
                    &repo.name,
                    "issues",
                    &number.to_string(),
                ]),
                ISSUE_BODY_ROUTE,
            ),
            BodyOf::Comment(id) => (
                self.rest_url(&[
                    "repos",
                    &repo.owner,
                    &repo.name,
                    "issues",
                    "comments",
                    &id.to_string(),
                ]),
                COMMENT_BODY_ROUTE,
            ),
        };
        let (wire, _): (WireBody, _) = self.get_json(url, route).await?;
        Ok(wire.body.unwrap_or_default())
    }

    /// Downloads an image a Markdown body shows. `None` when it is not shown: the URL is not
    /// `https`, or the image is larger than [`MAX_IMAGE_BYTES`].
    ///
    /// One `GET` asks for the first [`MAX_IMAGE_BYTES`] + 1 bytes (`Range`, RFC 9110 §14.2),
    /// so a server never sends more than that: a `206` whose `Content-Range` gives a larger
    /// total, or any larger body, is refused. GitHub's image hosts (the Camo proxy,
    /// `raw.githubusercontent.com`, avatars, and the S3 bucket `user-attachments` redirect
    /// to) all honour ranges; a server that ignores the header answers `200` with the whole
    /// body, which is then checked. There is no `HEAD` first: `user-attachments` redirects to
    /// an S3 URL presigned for `GET` only, which refuses `HEAD` with 403 (verified December
    /// 2026), and one round trip shows the image sooner.
    ///
    /// The token goes only to `https://<this host>/user-attachments/…`, where GitHub keeps
    /// files attached to comments (private repositories need it); the transport drops it on a
    /// redirect to another host. Every other image is fetched anonymously. Either way a
    /// redirect is followed only to GitHub's image hosts ([`Request::image`]); the caller
    /// asks only for URLs on them ([`is_github_image_host`](crate::is_github_image_host)).
    #[tracing::instrument(skip_all)]
    pub async fn comment_image(&self, url: &Url) -> Result<Option<Bytes>, ApiError> {
        if url.scheme() != "https" {
            return Ok(None);
        }
        let request = self
            .image_request(Method::GET, url)?
            .header(RANGE, HeaderValue::from_static(IMAGE_RANGE))
            .max_bytes(MAX_IMAGE_BYTES + 1)
            .image();
        let response = match self.send(request).await {
            Err(ApiError::Transport(error)) if error.is_body_too_large() => return Ok(None),
            response => response?,
        };
        if !response.status.is_success() {
            return Err(error::from_response(&response));
        }
        if response.status == StatusCode::PARTIAL_CONTENT {
            let total = response
                .headers
                .get(CONTENT_RANGE)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.rsplit_once('/'))
                .and_then(|(_, total)| total.parse::<u64>().ok());
            let complete = total.is_some_and(|total| {
                total <= MAX_IMAGE_BYTES && u64::try_from(response.body.len()) == Ok(total)
            });
            return Ok(complete.then_some(response.body));
        }
        let within = u64::try_from(response.body.len()).is_ok_and(|len| len <= MAX_IMAGE_BYTES);
        Ok(within.then_some(response.body))
    }

    /// A request for an image: with the token for this host's attachments, else anonymous.
    fn image_request(&self, method: Method, url: &Url) -> Result<Request, ApiError> {
        if is_attachment(self.host().name(), url) {
            return self.request(method, url.clone(), IMAGE_ROUTE);
        }
        Ok(Request::new(method, url.clone(), IMAGE_ROUTE)
            .header(USER_AGENT, HeaderValue::from_static(USER_AGENT_VALUE)))
    }
}

/// Whether `url` is a file attached to a comment on `host` (`https://<host>/user-attachments/…`),
/// written without credentials: a URL carrying a user name or password is not sent the token.
fn is_attachment(host: &str, url: &Url) -> bool {
    let authority = match (url.host_str(), url.port()) {
        (Some(name), Some(port)) => format!("{name}:{port}"),
        (Some(name), None) => name.to_owned(),
        (None, _) => return false,
    };
    url.scheme() == "https"
        && authority == host
        && url.username().is_empty()
        && url.password().is_none()
        && url.path().starts_with("/user-attachments/")
}

impl WriteRequest {
    /// Posts `body` as a comment on issue or pull request `number`. Never retried by the
    /// queue: a retry could post it twice. A locked conversation refuses non-collaborators
    /// with 403.
    pub fn add_comment(repo: &RepoRef, number: u64, body: &str) -> WriteRequest {
        let number = number.to_string();
        WriteRequest::post(
            &[
                "repos",
                &repo.owner,
                &repo.name,
                "issues",
                &number,
                "comments",
            ],
            Some(serde_json::json!({ "body": body })),
        )
    }

    /// Replaces the body of the issue comment with REST id `comment_id`.
    pub fn edit_comment(repo: &RepoRef, comment_id: u64, body: &str) -> WriteRequest {
        let id = comment_id.to_string();
        WriteRequest::patch(
            &["repos", &repo.owner, &repo.name, "issues", "comments", &id],
            serde_json::json!({ "body": body }),
        )
    }

    /// Deletes the issue comment with REST id `comment_id` (204). GitHub lets its author
    /// delete it, and maintainers any comment.
    pub fn delete_comment(repo: &RepoRef, comment_id: u64) -> WriteRequest {
        let id = comment_id.to_string();
        WriteRequest::delete(
            &["repos", &repo.owner, &repo.name, "issues", "comments", &id],
            None,
        )
    }

    /// Adds the viewer's `content` reaction to the comment, review or body with node id
    /// `subject_id`. Adding one the viewer already has changes nothing.
    pub fn add_reaction(subject_id: &str, content: ReactionContent) -> WriteRequest {
        reaction_mutation("AddReaction", ADD_REACTION, subject_id, content)
    }

    /// Removes the viewer's `content` reaction from `subject_id`. Removing one the viewer
    /// does not have changes nothing.
    pub fn remove_reaction(subject_id: &str, content: ReactionContent) -> WriteRequest {
        reaction_mutation("RemoveReaction", REMOVE_REACTION, subject_id, content)
    }
}

fn reaction_mutation(
    operation: &str,
    document: &str,
    subject_id: &str,
    content: ReactionContent,
) -> WriteRequest {
    WriteRequest::GraphQl {
        operation: operation.to_owned(),
        document: document.to_owned(),
        variables: serde_json::json!({ "id": subject_id, "content": content.graphql_name() }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deleting_a_comment_is_a_delete_of_its_rest_path() {
        let repo = RepoRef::new("octocat", "Hello-World");
        assert_eq!(
            WriteRequest::delete_comment(&repo, 1_000_099),
            WriteRequest::Rest {
                method: "DELETE".to_owned(),
                path: [
                    "repos",
                    "octocat",
                    "Hello-World",
                    "issues",
                    "comments",
                    "1000099"
                ]
                .map(str::to_owned)
                .to_vec(),
                body: None,
            }
        );
    }

    #[test]
    fn images_are_asked_for_one_byte_past_the_cap() {
        assert_eq!(IMAGE_RANGE, format!("bytes=0-{MAX_IMAGE_BYTES}"));
    }

    #[test]
    fn only_the_hosts_own_attachments_count_as_attachments() {
        let url = |text: &str| Url::parse(text).unwrap();
        let host = "github.com";
        assert!(is_attachment(
            host,
            &url("https://github.com/user-attachments/assets/1-2")
        ));
        assert!(!is_attachment(
            host,
            &url("https://github.com/octocat/x/raw/a.png")
        ));
        assert!(!is_attachment(
            host,
            &url("http://github.com/user-attachments/assets/1")
        ));
        assert!(!is_attachment(
            host,
            &url("https://github.com.evil.example/user-attachments/a")
        ));
        assert!(!is_attachment(
            host,
            &url("https://evil.example/user-attachments/a")
        ));
        assert!(!is_attachment(
            host,
            &url("https://me@github.com/user-attachments/a")
        ));
        assert!(!is_attachment(
            host,
            &url("https://:secret@github.com/user-attachments/a")
        ));
        assert!(!is_attachment(
            host,
            &url("https://github.com:8443/user-attachments/a")
        ));
        assert!(is_attachment(
            "git.example.com:8443",
            &url("https://git.example.com:8443/user-attachments/assets/9")
        ));
    }
}
