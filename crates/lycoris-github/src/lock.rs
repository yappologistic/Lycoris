//! Locking and unlocking a conversation, issues and pull requests alike: a locked
//! conversation takes comments only from collaborators with write access.
//!
//! API choice (docs.github.com/en/rest/issues/issues#lock-an-issue for API
//! version 2026-03-10, checked 2026-12-12): REST
//! `PUT /repos/{owner}/{repo}/issues/{issue_number}/lock` with an optional `lock_reason`
//! (`off-topic`, `too heated`, `resolved`, `spam`), and
//! `DELETE /repos/{owner}/{repo}/issues/{issue_number}/lock`. Both answer 204 No Content; a
//! pull request is addressed by its number on the issues path. Built as [`WriteRequest`]s
//! for the per-account write queue, so the screens apply the change at once and roll it back
//! when GitHub refuses.

use crate::WriteRequest;
use crate::repos::RepoRef;
use crate::timeline::LockReason;

impl LockReason {
    /// The reasons a user can pick when locking, in GitHub's order.
    pub const CHOICES: [LockReason; 4] = [
        LockReason::OffTopic,
        LockReason::TooHeated,
        LockReason::Resolved,
        LockReason::Spam,
    ];

    /// The reason as a menu or dialog names it ("Too heated"); `None` for an unknown one.
    pub fn label(self) -> Option<&'static str> {
        match self {
            LockReason::OffTopic => Some("Off-topic"),
            LockReason::TooHeated => Some("Too heated"),
            LockReason::Resolved => Some("Resolved"),
            LockReason::Spam => Some("Spam"),
            LockReason::Unknown => None,
        }
    }

    /// The `lock_reason` the REST API takes; `None` for an unknown reason (sent as no
    /// reason).
    fn rest_value(self) -> Option<&'static str> {
        match self {
            LockReason::OffTopic => Some("off-topic"),
            LockReason::TooHeated => Some("too heated"),
            LockReason::Resolved => Some("resolved"),
            LockReason::Spam => Some("spam"),
            LockReason::Unknown => None,
        }
    }
}

impl WriteRequest {
    /// Locks the conversation of issue or pull request `number`, with `reason` when one was
    /// picked. Needs push access; GitHub answers 204.
    pub fn lock_conversation(
        repo: &RepoRef,
        number: u64,
        reason: Option<LockReason>,
    ) -> WriteRequest {
        let number = number.to_string();
        let body = reason
            .and_then(LockReason::rest_value)
            .map(|reason| serde_json::json!({ "lock_reason": reason }));
        WriteRequest::put(&lock_path(repo, &number), body)
    }

    /// Unlocks the conversation of issue or pull request `number`. GitHub answers 204.
    pub fn unlock_conversation(repo: &RepoRef, number: u64) -> WriteRequest {
        let number = number.to_string();
        WriteRequest::delete(&lock_path(repo, &number), None)
    }
}

fn lock_path<'a>(repo: &'a RepoRef, number: &'a str) -> [&'a str; 6] {
    ["repos", &repo.owner, &repo.name, "issues", number, "lock"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lock_sends_the_documented_reason_or_none() {
        let repo = RepoRef::new("octo", "app");
        let WriteRequest::Rest { method, path, body } =
            WriteRequest::lock_conversation(&repo, 7, Some(LockReason::TooHeated))
        else {
            panic!("a REST write");
        };
        assert_eq!(method, "PUT");
        assert_eq!(path, ["repos", "octo", "app", "issues", "7", "lock"]);
        assert_eq!(
            body,
            Some(serde_json::json!({ "lock_reason": "too heated" }))
        );
        let WriteRequest::Rest { body, .. } = WriteRequest::lock_conversation(&repo, 7, None)
        else {
            panic!("a REST write");
        };
        assert_eq!(body, None);
        let WriteRequest::Rest { method, body, .. } = WriteRequest::unlock_conversation(&repo, 7)
        else {
            panic!("a REST write");
        };
        assert_eq!((method.as_str(), body), ("DELETE", None));
    }
}
