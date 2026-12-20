//! Bypassing push protection for one detected secret.
//!
//! When a push is refused because it holds a secret, GitHub's answer names a placeholder id
//! per secret (the last part of its "unblock" link). `POST
//! /repos/{owner}/{repo}/secret-scanning/push-protection-bypasses` with that id and a reason
//! lets the same secret through for a while ([`BypassReceipt::expire_at`]; three hours at the
//! time of writing), after which the push can be made again.
//!
//! [`PushProtectionBypass::request`] builds the write for the queue that sends writes exactly
//! once; nothing here sends anything.
//!
//! Source: "Create a push protection bypass" in GitHub's REST reference for API version
//! 2026-03-10 (docs page
//! <https://docs.github.com/rest/secret-scanning/push-protection#create-a-push-protection-bypass>,
//! read 2026-12-06): the body is `reason` (`false_positive`, `used_in_tests` or
//! `will_fix_later`) and `placeholder_id`, both required; a 200 answers `reason`, `expire_at`
//! and `token_type`.

use chrono::{DateTime, Utc};
use serde::Deserialize;

use crate::client::{FromBody, WriteRequest, decode};
use crate::error::ApiError;
use crate::repos::RepoRef;

const BYPASS_ROUTE: &str = "POST /repos/{owner}/{repo}/secret-scanning/push-protection-bypasses";

/// Why a detected secret may be pushed anyway.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BypassReason {
    /// The secret is only used in tests.
    UsedInTests,
    /// What was found is not a secret.
    FalsePositive,
    /// It is a real secret, to be removed later.
    WillFixLater,
}

impl BypassReason {
    /// Every reason, in the order a picker lists them.
    pub const ALL: [BypassReason; 3] = [
        BypassReason::UsedInTests,
        BypassReason::FalsePositive,
        BypassReason::WillFixLater,
    ];

    /// The wire value of `reason`.
    pub fn as_wire(self) -> &'static str {
        match self {
            BypassReason::UsedInTests => "used_in_tests",
            BypassReason::FalsePositive => "false_positive",
            BypassReason::WillFixLater => "will_fix_later",
        }
    }

    /// The reason as a picker says it.
    pub fn label(self) -> &'static str {
        match self {
            BypassReason::UsedInTests => "It's used in tests",
            BypassReason::FalsePositive => "It's a false positive",
            BypassReason::WillFixLater => "I'll fix it later",
        }
    }
}

/// A bypass of push protection for one detected secret, as a [`WriteRequest`] for the write
/// queue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushProtectionBypass {
    /// Why the secret may be pushed.
    pub reason: BypassReason,
    /// The id GitHub gave the detected secret in its refusal.
    pub placeholder_id: String,
}

impl PushProtectionBypass {
    /// The request for `repo`.
    pub fn request(&self, repo: &RepoRef) -> WriteRequest {
        WriteRequest::post(
            &[
                "repos",
                &repo.owner,
                &repo.name,
                "secret-scanning",
                "push-protection-bypasses",
            ],
            Some(serde_json::json!({
                "reason": self.reason.as_wire(),
                "placeholder_id": self.placeholder_id,
            })),
        )
    }
}

/// GitHub's answer to a bypass.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct BypassReceipt {
    /// The reason GitHub recorded.
    pub reason: Option<String>,
    /// Until when the secret is let through.
    pub expire_at: Option<DateTime<Utc>>,
    /// The kind of secret the bypass is for (`mailchimp_api_key`).
    pub token_type: Option<String>,
}

impl FromBody for BypassReceipt {
    fn from_body(body: &[u8]) -> Result<BypassReceipt, ApiError> {
        decode(BYPASS_ROUTE, body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_reason_has_its_documented_wire_value() {
        let wire: Vec<&str> = BypassReason::ALL
            .iter()
            .map(|reason| reason.as_wire())
            .collect();
        assert_eq!(wire, ["used_in_tests", "false_positive", "will_fix_later"]);
    }
}
