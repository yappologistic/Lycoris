//! The rules that apply to one branch: `GET
//! /repos/{owner}/{repo}/rules/branches/{branch}`.
//!
//! GitHub answers with every active rule that applies to a branch of that name, whichever
//! ruleset (repository or organisation) it comes from; the branch need not exist. The app
//! reads it to say "You can't push to main directly" before a commit is made there, and to
//! refuse a new branch name a `branch_name_pattern` rule forbids.
//!
//! What the answer does not say is whether the signed-in account may bypass a rule, so
//! [`BranchRules::blocks_direct_push`] is about the rule, not about the account.
//!
//! Source: "Get rules for a branch" in GitHub's REST reference for API version 2026-03-10
//! (docs page <https://docs.github.com/rest/repos/rules#get-rules-for-a-branch>, read
//! 2026-12-06): an array of objects with `type` and, for some types, `parameters`. The
//! `branch_name_pattern` parameters are `name`, `negate`, `operator` (`starts_with`,
//! `ends_with`, `contains` or `regex`) and `pattern`.

use serde::Deserialize;

use crate::Client;
use crate::client::{Fetched, FromBody, decode};
use crate::error::ApiError;
use crate::repos::RepoRef;

const RULES_ROUTE: &str = "GET /repos/{owner}/{repo}/rules/branches/{branch}";

/// The rules GitHub applies to one branch.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BranchRules {
    /// The rules, in GitHub's order.
    pub rules: Vec<BranchRule>,
}

/// One rule. Types this client has no use for keep their name ([`BranchRule::Other`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BranchRule {
    /// Changes reach the branch through a pull request only.
    PullRequest,
    /// Only accounts that may bypass the rule can update the branch.
    Update,
    /// Force pushes are refused.
    NonFastForward,
    /// Names of new branches must (or must not) match a pattern.
    BranchNamePattern(NamePattern),
    /// Any other rule type, by its wire name (`deletion`, `required_signatures`, …).
    Other(String),
}

/// How a [`NamePattern`] compares a name with its pattern.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PatternOperator {
    /// The name starts with the pattern.
    StartsWith,
    /// The name ends with the pattern.
    EndsWith,
    /// The name contains the pattern.
    Contains,
    /// The name matches the pattern as a regular expression (evaluated by GitHub only).
    Regex,
}

/// The parameters of a `branch_name_pattern` rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamePattern {
    /// How the rule's author named it, when they did.
    pub name: Option<String>,
    /// With `negate`, names that match are the refused ones.
    pub negate: bool,
    /// How names are compared with [`pattern`](Self::pattern).
    pub operator: PatternOperator,
    /// The text names are compared with.
    pub pattern: String,
}

impl NamePattern {
    /// Whether the rule allows a branch named `branch`: `None` for a regular expression,
    /// which only GitHub evaluates (its dialect is not this client's to imitate).
    pub fn allows(&self, branch: &str) -> Option<bool> {
        let matches = match self.operator {
            PatternOperator::StartsWith => branch.starts_with(&self.pattern),
            PatternOperator::EndsWith => branch.ends_with(&self.pattern),
            PatternOperator::Contains => branch.contains(&self.pattern),
            PatternOperator::Regex => return None,
        };
        Some(matches != self.negate)
    }

    /// The rule in plain words, for the refusal: "must start with `feature/`".
    pub fn describe(&self) -> String {
        let verb = match (self.operator, self.negate) {
            (PatternOperator::StartsWith, false) => "must start with",
            (PatternOperator::StartsWith, true) => "must not start with",
            (PatternOperator::EndsWith, false) => "must end with",
            (PatternOperator::EndsWith, true) => "must not end with",
            (PatternOperator::Contains, false) => "must contain",
            (PatternOperator::Contains, true) => "must not contain",
            (PatternOperator::Regex, false) => "must match",
            (PatternOperator::Regex, true) => "must not match",
        };
        format!("{verb} {}", self.pattern)
    }
}

impl BranchRules {
    /// Whether a rule refuses an ordinary push to the branch: it takes changes through pull
    /// requests only, or restricts who may update it. (A rule against force pushes refuses
    /// only those; see [`blocks_force_push`](Self::blocks_force_push).)
    pub fn blocks_direct_push(&self) -> bool {
        self.rules
            .iter()
            .any(|rule| matches!(rule, BranchRule::PullRequest | BranchRule::Update))
    }

    /// Whether a rule refuses force pushes to the branch.
    pub fn blocks_force_push(&self) -> bool {
        self.rules.contains(&BranchRule::NonFastForward)
    }

    /// The name rules, in GitHub's order.
    pub fn name_patterns(&self) -> impl Iterator<Item = &NamePattern> {
        self.rules.iter().filter_map(|rule| match rule {
            BranchRule::BranchNamePattern(pattern) => Some(pattern),
            _ => None,
        })
    }

    /// The first name rule that refuses a branch named `branch`, if any does.
    pub fn refuses_name(&self, branch: &str) -> Option<&NamePattern> {
        self.name_patterns()
            .find(|pattern| pattern.allows(branch) == Some(false))
    }
}

#[derive(Deserialize)]
struct WireRule {
    #[serde(rename = "type")]
    kind: String,
    parameters: Option<WireParameters>,
}

#[derive(Deserialize)]
struct WireParameters {
    name: Option<String>,
    #[serde(default)]
    negate: bool,
    operator: Option<String>,
    pattern: Option<String>,
}

impl From<WireRule> for BranchRule {
    fn from(wire: WireRule) -> BranchRule {
        match wire.kind.as_str() {
            "pull_request" => BranchRule::PullRequest,
            "update" => BranchRule::Update,
            "non_fast_forward" => BranchRule::NonFastForward,
            "branch_name_pattern" => {
                let pattern = wire.parameters.and_then(|parameters| {
                    let operator = match parameters.operator.as_deref()? {
                        "starts_with" => PatternOperator::StartsWith,
                        "ends_with" => PatternOperator::EndsWith,
                        "contains" => PatternOperator::Contains,
                        "regex" => PatternOperator::Regex,
                        _ => return None,
                    };
                    Some(NamePattern {
                        name: parameters.name,
                        negate: parameters.negate,
                        operator,
                        pattern: parameters.pattern?,
                    })
                });
                // A pattern rule this client cannot read is kept by name: it then refuses
                // nothing here, and GitHub still enforces it.
                pattern.map_or(BranchRule::Other(wire.kind), BranchRule::BranchNamePattern)
            }
            _ => BranchRule::Other(wire.kind),
        }
    }
}

impl FromBody for BranchRules {
    fn from_body(body: &[u8]) -> Result<BranchRules, ApiError> {
        let wire: Vec<WireRule> = decode(RULES_ROUTE, body)?;
        Ok(BranchRules {
            rules: wire.into_iter().map(BranchRule::from).collect(),
        })
    }
}

impl Client {
    /// The rules that apply to `branch` of `repo` (up to 100; GitHub's page size limit),
    /// revalidated with `etag` when one is cached. A repository whose rules the token may
    /// not read answers [`ApiError::NotFound`] or a 403: the caller then shows nothing.
    #[tracing::instrument(skip_all)]
    pub async fn branch_rules(
        &self,
        repo: &RepoRef,
        branch: &str,
        etag: Option<&str>,
    ) -> Result<Fetched<BranchRules>, ApiError> {
        let mut url = self.rest_url(&[
            "repos",
            &repo.owner,
            &repo.name,
            "rules",
            "branches",
            branch,
        ]);
        url.query_pairs_mut().append_pair("per_page", "100");
        self.get_fetched(url, RULES_ROUTE, etag).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pattern(operator: PatternOperator, negate: bool, pattern: &str) -> NamePattern {
        NamePattern {
            name: None,
            negate,
            operator,
            pattern: pattern.to_owned(),
        }
    }

    #[test]
    fn a_name_pattern_allows_what_its_operator_says() {
        let starts = pattern(PatternOperator::StartsWith, false, "feature/");
        assert_eq!(starts.allows("feature/login"), Some(true));
        assert_eq!(starts.allows("login"), Some(false));
        assert_eq!(starts.describe(), "must start with feature/");

        let not_wip = pattern(PatternOperator::Contains, true, "wip");
        assert_eq!(not_wip.allows("feature/wip-login"), Some(false));
        assert_eq!(not_wip.allows("feature/login"), Some(true));
        assert_eq!(not_wip.describe(), "must not contain wip");

        let ends = pattern(PatternOperator::EndsWith, false, "-rc");
        assert_eq!(ends.allows("1.2-rc"), Some(true));
        assert_eq!(ends.allows("1.2"), Some(false));
    }

    #[test]
    fn a_regular_expression_is_left_to_github() {
        let regex = pattern(PatternOperator::Regex, false, "^[a-z]+$");
        assert_eq!(regex.allows("Anything"), None);
        let rules = BranchRules {
            rules: vec![BranchRule::BranchNamePattern(regex)],
        };
        assert_eq!(rules.refuses_name("Anything"), None);
    }
}
