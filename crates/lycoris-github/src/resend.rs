//! Sending a write again when it is unknown whether it reached GitHub.
//!
//! The app records every write before sending it. When the app quits while a write is on its
//! way, nobody knows whether GitHub received it, and sending it again blindly can make the
//! change twice: two identical comments, two re-runs. [`WriteRequest::resend`] sorts each
//! write by what a second copy would do:
//!
//! - [`Resend::Safe`]: the write sets a state (`PUT`, `PATCH`, `DELETE`, adding labels or
//!   reviewers, reactions, draft or ready, pinning an issue). A second copy changes nothing
//!   more; GitHub may refuse it.
//! - [`Resend::Check`]: a new comment. [`Client::find_delivered`] looks for an identical
//!   comment by the viewer made since the write was recorded; when there are too many
//!   comments to read them all and none read matches, it cannot tell ([`Delivery::Unknown`]),
//!   and the user is asked as for [`Resend::Ask`].
//! - [`Resend::Ask`]: anything else (a new issue, re-running or cancelling a workflow run). The
//!   user confirms before it goes again.

use bytes::Bytes;
use chrono::{DateTime, SecondsFormat, TimeDelta, Utc};
use http::Method;
use serde::Deserialize;

use crate::client::{WriteRequest, decode};
use crate::error::ApiError;
use crate::repos::PER_PAGE;
use crate::{Client, RepoRef};

/// How far back before the write was recorded a matching comment may have been made, for
/// clocks that disagree a little.
const CLOCK_SLACK: TimeDelta = TimeDelta::minutes(5);

/// The most pages of comments [`Client::find_delivered`] reads (100 each).
const MAX_COMMENT_PAGES: usize = 3;

/// The route the comment lookup is logged under.
const COMMENTS_ROUTE: &str = "GET /repos/{owner}/{repo}/issues/{number}/comments";

/// The GraphQL mutations whose second copy changes nothing more than the first: reactions
/// (adding one the viewer has or removing one it lacks is a no-op), draft and ready, pinning and
/// unpinning an issue, and the subscription state.
const IDEMPOTENT_MUTATIONS: [&str; 7] = [
    "AddReaction",
    "RemoveReaction",
    "ConvertPullToDraft",
    "MarkPullReady",
    "PinIssue",
    "UnpinIssue",
    "UpdateSubscription",
];

/// The REST `POST`s that add to a set (labels, assignees, requested reviewers): adding what is
/// already there changes nothing. Matched on the last path segment.
const IDEMPOTENT_POSTS: [&str; 3] = ["labels", "assignees", "requested_reviewers"];

/// What sending a write a second time would do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resend {
    /// Nothing more than the first copy did: send it again.
    Safe,
    /// It could duplicate the change, but [`Client::find_delivered`] can tell whether the first
    /// copy arrived.
    Check,
    /// It could duplicate the change and GitHub cannot be asked: the user must confirm.
    Ask,
}

impl WriteRequest {
    /// What a second copy of this write would do, for a write that may already have reached
    /// GitHub (see the module docs).
    pub fn resend(&self) -> Resend {
        match self {
            WriteRequest::Rest { method, path, .. } => match method.as_str() {
                "PUT" | "PATCH" | "DELETE" => Resend::Safe,
                "POST" if self.comment_target().is_some() => Resend::Check,
                "POST"
                    if path
                        .last()
                        .is_some_and(|last| IDEMPOTENT_POSTS.contains(&last.as_str())) =>
                {
                    Resend::Safe
                }
                _ => Resend::Ask,
            },
            WriteRequest::GraphQl { operation, .. } => {
                if IDEMPOTENT_MUTATIONS.contains(&operation.as_str()) {
                    Resend::Safe
                } else {
                    Resend::Ask
                }
            }
        }
    }

    /// The repository, issue number and text of a new comment
    /// ([`WriteRequest::add_comment`]), or `None` for any other write.
    fn comment_target(&self) -> Option<(RepoRef, u64, &str)> {
        let WriteRequest::Rest { method, path, body } = self else {
            return None;
        };
        let [repos, owner, name, issues, number, comments] = path.as_slice() else {
            return None;
        };
        if method != "POST" || repos != "repos" || issues != "issues" || comments != "comments" {
            return None;
        }
        let number = number.parse().ok()?;
        let text = body.as_ref()?.get("body")?.as_str()?;
        Some((RepoRef::new(owner.clone(), name.clone()), number, text))
    }
}

/// What [`Client::find_delivered`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Delivery {
    /// An identical comment by the viewer, made since the write was recorded, is there: the
    /// write reached GitHub. The JSON GitHub has for that comment.
    Delivered(Bytes),
    /// No such comment among all that could be it (or the write is not a comment): sending it
    /// again makes no second copy.
    NotDelivered,
    /// No such comment among those read, but more were made than the lookup reads: it may be
    /// among the rest. Ask before sending it again.
    Unknown,
}

/// A comment as the lookup reads it.
#[derive(Deserialize)]
struct WireComment {
    user: Option<WireLogin>,
    body: Option<String>,
    created_at: Option<DateTime<Utc>>,
}

#[derive(Deserialize)]
struct WireLogin {
    login: String,
}

impl Client {
    /// Whether a write recorded at `recorded_at` by `viewer` (a login) already reached GitHub.
    /// Only a [`Resend::Check`] write (a new comment) can be looked up; every other write is
    /// [`Delivery::NotDelivered`].
    ///
    /// Comments are matched by author and exact text (line endings aside) among those created
    /// from five minutes before `recorded_at` on (for clocks that disagree a little).
    /// GitHub's `since` filters by update time, so an older comment edited since is read too
    /// and skipped by its creation time. At most 300 comments are read; past that, no match
    /// is [`Delivery::Unknown`].
    #[tracing::instrument(skip_all)]
    pub async fn find_delivered(
        &self,
        write: &WriteRequest,
        viewer: &str,
        recorded_at: DateTime<Utc>,
    ) -> Result<Delivery, ApiError> {
        let Some((repo, number, text)) = write.comment_target() else {
            return Ok(Delivery::NotDelivered);
        };
        let number = number.to_string();
        let mut url = self.rest_url(&[
            "repos",
            &repo.owner,
            &repo.name,
            "issues",
            &number,
            "comments",
        ]);
        let earliest = recorded_at - CLOCK_SLACK;
        let since = earliest.to_rfc3339_opts(SecondsFormat::Secs, true);
        url.query_pairs_mut()
            .append_pair("since", &since)
            .append_pair("per_page", PER_PAGE);
        let first = self
            .send_ok(self.request(Method::GET, url.clone(), COMMENTS_ROUTE)?)
            .await?;
        let mut pages = vec![(url.clone(), first)];
        let truncated = self
            .follow_pages(&mut pages, &url, COMMENTS_ROUTE, MAX_COMMENT_PAGES)
            .await?;
        let wanted = normalized(text);
        for (_, page) in &pages {
            let comments: Vec<serde_json::Value> = decode(COMMENTS_ROUTE, &page.body)?;
            for comment in comments {
                let Ok(wire) = serde_json::from_value::<WireComment>(comment.clone()) else {
                    continue;
                };
                let by_viewer = wire
                    .user
                    .is_some_and(|user| user.login.eq_ignore_ascii_case(viewer));
                let made_since = wire.created_at.is_some_and(|at| at >= earliest);
                if by_viewer
                    && made_since
                    && wire.body.is_some_and(|body| normalized(&body) == wanted)
                {
                    return Ok(Delivery::Delivered(Bytes::from(comment.to_string())));
                }
            }
        }
        Ok(if truncated {
            Delivery::Unknown
        } else {
            Delivery::NotDelivered
        })
    }
}

/// Comment text with Windows line endings folded, as GitHub may store either.
fn normalized(text: &str) -> String {
    text.replace("\r\n", "\n")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn each_write_is_sorted_by_what_a_second_copy_does() {
        let repo = RepoRef::new("octo", "hello");
        assert_eq!(
            WriteRequest::add_comment(&repo, 7, "Thanks").resend(),
            Resend::Check
        );
        assert_eq!(
            WriteRequest::edit_comment(&repo, 1, "Thanks").resend(),
            Resend::Safe
        );
        assert_eq!(
            WriteRequest::delete(&["notifications", "threads", "1"], None).resend(),
            Resend::Safe
        );
        assert_eq!(
            WriteRequest::post(
                &["repos", "octo", "hello", "issues", "7", "labels"],
                Some(json!({ "labels": ["bug"] })),
            )
            .resend(),
            Resend::Safe
        );
        // A new issue and a re-run would happen twice.
        assert_eq!(
            WriteRequest::post(
                &["repos", "octo", "hello", "issues"],
                Some(json!({ "title": "Crash" })),
            )
            .resend(),
            Resend::Ask
        );
        assert_eq!(
            WriteRequest::post(
                &["repos", "octo", "hello", "actions", "runs", "9", "rerun"],
                None
            )
            .resend(),
            Resend::Ask
        );
        let reaction = WriteRequest::add_reaction("IC_1", crate::ReactionContent::Heart);
        assert_eq!(reaction.resend(), Resend::Safe);
        let unknown = WriteRequest::GraphQl {
            operation: "MergePullRequest".to_owned(),
            document: String::new(),
            variables: json!({}),
        };
        assert_eq!(unknown.resend(), Resend::Ask);
    }

    #[test]
    fn a_comment_post_without_text_is_not_checkable() {
        let write =
            WriteRequest::post(&["repos", "octo", "hello", "issues", "7", "comments"], None);
        assert_eq!(write.resend(), Resend::Ask);
    }
}
