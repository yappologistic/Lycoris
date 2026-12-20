//! Merging a pull request: what GitHub says about whether and how it can merge
//! ([`MergeFacts`], read with the pull request's detail), and the writes of the merge box.
//!
//! The facts come from `pull_detail.graphql` (docs.github.com/en/graphql/reference/objects#pullrequest
//! and #repository, read 2026-12-05): `mergeStateStatus`, `mergeable`, `reviewDecision` (on
//! [`PullDetail`](crate::PullDetail)), the head commit's check contexts with `isRequired`, the
//! repository's allowed methods, `autoMergeRequest`, `mergeQueueEntry` and the viewer's
//! merge permissions. Every field is optional on the wire (`#[serde(default)]`), so a body
//! cached before these fields existed decodes with [`MergeStateStatus::Unknown`], which the
//! detail treats as "GitHub is still computing it" and reads again.
//!
//! Writes: the merge itself is REST `PUT …/pulls/{n}/merge-async`
//! ([`WriteRequest::merge_async`], always with `sha`), followed while pending by
//! [`Client::merge_async_status`]; a 409 means a merge is already pending. Auto-merge and
//! updating the branch are GraphQL mutations (`enablePullRequestAutoMerge`,
//! `disablePullRequestAutoMerge`, `updatePullRequestBranch`, each with the head the viewer
//! saw where GitHub takes one); deleting and restoring the head branch are the git refs API.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::Client;
use crate::client::{WriteRequest, decode};
use crate::error::ApiError;
use crate::node_id::PullNodeId;
use crate::repos::RepoRef;

/// How a pull request's commits land on its base.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum MergeMethod {
    /// A merge commit with every commit of the head.
    Merge,
    /// One commit with the combined change.
    Squash,
    /// Each commit replayed onto the base.
    Rebase,
}

impl MergeMethod {
    /// Every method, in the order GitHub's merge box offers them.
    pub const ALL: [MergeMethod; 3] =
        [MergeMethod::Merge, MergeMethod::Squash, MergeMethod::Rebase];

    /// The REST name (`merge_method` of the merge endpoints).
    pub fn rest_name(self) -> &'static str {
        match self {
            MergeMethod::Merge => "merge",
            MergeMethod::Squash => "squash",
            MergeMethod::Rebase => "rebase",
        }
    }

    /// The GraphQL name (`PullRequestMergeMethod`).
    pub fn graphql_name(self) -> &'static str {
        match self {
            MergeMethod::Merge => "MERGE",
            MergeMethod::Squash => "SQUASH",
            MergeMethod::Rebase => "REBASE",
        }
    }
}

/// GitHub's summary of whether the pull request can merge now (`MergeStateStatus`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum MergeStateStatus {
    /// The head is behind the base and the base requires it to be up to date.
    Behind,
    /// Something required is missing: reviews, checks, signatures, conversation resolution.
    Blocked,
    /// Mergeable, and every check passed.
    Clean,
    /// The merge commit cannot be made: conflicts.
    Dirty,
    /// A draft (deprecated by GitHub in favour of `isDraft`; still sent).
    Draft,
    /// Mergeable with passing checks and pre-receive hooks.
    HasHooks,
    /// Mergeable, but some checks did not pass.
    Unstable,
    /// GitHub has not computed it yet (it does so after a push, lazily), or a value this
    /// client does not know.
    #[default]
    #[serde(other)]
    Unknown,
}

/// Whether the head merges into the base without conflicts (`MergeableState`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Mergeable {
    /// No conflicts (`MERGEABLE`).
    #[serde(rename = "MERGEABLE")]
    NoConflicts,
    /// Conflicts with the base.
    Conflicting,
    /// Still being computed.
    #[default]
    #[serde(other)]
    Unknown,
}

/// The merge methods the repository allows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AllowedMethods {
    /// Merge commits.
    pub merge: bool,
    /// Squash merges.
    pub squash: bool,
    /// Rebase merges.
    pub rebase: bool,
}

impl AllowedMethods {
    /// Whether `method` is allowed.
    pub fn allows(self, method: MergeMethod) -> bool {
        match method {
            MergeMethod::Merge => self.merge,
            MergeMethod::Squash => self.squash,
            MergeMethod::Rebase => self.rebase,
        }
    }

    /// The allowed methods, in [`MergeMethod::ALL`]'s order.
    pub fn iter(self) -> impl Iterator<Item = MergeMethod> {
        MergeMethod::ALL
            .into_iter()
            .filter(move |method| self.allows(*method))
    }
}

/// Auto-merge, when someone turned it on: GitHub merges once every requirement is met.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoMerge {
    /// The method it will merge with.
    pub method: MergeMethod,
    /// Who turned it on; `None` for a deleted account.
    pub enabled_by: Option<String>,
    /// When.
    pub enabled_at: Option<DateTime<Utc>>,
}

/// Where a pull request stands in the base branch's merge queue (`MergeQueueEntryState`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum QueueState {
    /// Waiting for the merge group's checks.
    AwaitingChecks,
    /// Locked while the queue merges it.
    Locked,
    /// Ready to merge.
    Mergeable,
    /// Waiting its turn.
    Queued,
    /// It cannot merge; the queue will remove it.
    Unmergeable,
    /// A state this client does not know.
    #[serde(other)]
    Unknown,
}

/// The pull request's entry in the merge queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueueEntry {
    /// Its position, 1 being next.
    pub position: u32,
    /// Its state.
    pub state: QueueState,
    /// GitHub's estimate of the seconds until it merges.
    pub estimated_seconds: Option<u64>,
}

/// The head commit's checks counted by outcome, with the required ones apart: what the merge
/// box summarises ("1 failing, 4 successful checks").
///
/// Only the first 100 checks are read with the pull request. A commit with more has the rest
/// in [`CheckTally::unread`]: their outcomes are not known here, so the counts by outcome are
/// then a part of the whole and GitHub's own rollup
/// ([`PullDetail::checks`](crate::PullDetail)) says how the commit stands.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CheckTally {
    /// Passed (success, neutral).
    pub passing: u32,
    /// Failed, errored, timed out, cancelled or need action.
    pub failing: u32,
    /// Queued, running, waiting or expected.
    pub pending: u32,
    /// Skipped or stale.
    pub skipped: u32,
    /// Failing checks that branch protection requires.
    pub required_failing: u32,
    /// Pending checks that branch protection requires.
    pub required_pending: u32,
    /// Checks GitHub has for the commit beyond the ones read; their outcomes are unknown.
    pub unread: u32,
}

impl CheckTally {
    /// Every check GitHub has for the commit: those of each outcome and those not read.
    pub fn total(&self) -> u32 {
        self.passing + self.failing + self.pending + self.skipped + self.unread
    }
}

/// The commit title and message GitHub proposes for a method (`viewerMergeHeadlineText` and
/// `viewerMergeBodyText`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MergeMessage {
    /// The commit title.
    pub headline: String,
    /// The commit message.
    pub body: String,
}

/// What the viewer may do in the merge box.
#[expect(
    clippy::struct_excessive_bools,
    reason = "one flag per permission GitHub reports"
)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MergePermissions {
    /// Merge at all: write access to the repository (`viewerPermission` of `WRITE` or more).
    pub merge: bool,
    /// Merge past unmet requirements (`viewerCanMergeAsAdmin`).
    pub merge_as_admin: bool,
    /// Turn auto-merge on.
    pub enable_auto_merge: bool,
    /// Turn auto-merge off.
    pub disable_auto_merge: bool,
    /// Bring the head up to date with the base (`viewerCanUpdateBranch`).
    pub update_branch: bool,
    /// Delete or restore the head branch (`viewerCanDeleteHeadRef`).
    pub delete_head_ref: bool,
}

/// Everything the merge box and the merge-status strip need, read with the pull request.
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts GitHub reports about the merge"
)]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MergeFacts {
    /// Whether the answer carried the merge fields: a body cached by a build that did not
    /// read them has none, and is replaced by the read that opening the detail makes.
    pub read: bool,
    /// GitHub's summary.
    pub state: MergeStateStatus,
    /// Conflicts or not.
    pub mergeable: Mergeable,
    /// The repository's allowed methods.
    pub methods: AllowedMethods,
    /// The method the viewer used last here (`viewerDefaultMergeMethod`).
    pub default_method: Option<MergeMethod>,
    /// Whether the repository allows auto-merge.
    pub auto_merge_allowed: bool,
    /// Whether the repository deletes head branches after a merge by itself.
    pub delete_branch_on_merge: bool,
    /// Auto-merge, when on.
    pub auto_merge: Option<AutoMerge>,
    /// The merge-queue entry, when queued.
    pub queue: Option<QueueEntry>,
    /// Whether the base branch merges through a merge queue (`isMergeQueueEnabled`).
    pub queue_required: bool,
    /// Whether a rebase merge is possible (`canBeRebased`).
    pub can_be_rebased: bool,
    /// Whether the head branch still exists (`headRef` is not null).
    pub head_branch_exists: bool,
    /// The head commit's checks.
    pub checks: CheckTally,
    /// The proposed message of a merge commit.
    pub merge_message: MergeMessage,
    /// The proposed message of a squash merge.
    pub squash_message: MergeMessage,
    /// The viewer's permissions.
    pub viewer: MergePermissions,
}

impl MergeFacts {
    /// The proposed message for `method`; a rebase merge has none.
    pub fn message(&self, method: MergeMethod) -> Option<&MergeMessage> {
        match method {
            MergeMethod::Merge => Some(&self.merge_message),
            MergeMethod::Squash => Some(&self.squash_message),
            MergeMethod::Rebase => None,
        }
    }

    /// The method the merge box selects first: the viewer's last one when still allowed,
    /// else the first allowed.
    pub fn preferred_method(&self) -> Option<MergeMethod> {
        self.default_method
            .filter(|method| self.methods.allows(*method))
            .or_else(|| self.methods.iter().next())
    }
}

// Wire shapes, decoded inside `pulls/detail.rs`'s `WireDetail`.

/// The repository fields read beside the pull request.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "one flag per repository setting GitHub reports"
)]
pub(crate) struct WireMergeRepository {
    merge_commit_allowed: bool,
    squash_merge_allowed: bool,
    rebase_merge_allowed: bool,
    auto_merge_allowed: bool,
    delete_branch_on_merge: bool,
    viewer_default_merge_method: Option<MergeMethod>,
    viewer_permission: Option<WirePermission>,
}

/// `RepositoryPermission`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum WirePermission {
    Admin,
    Maintain,
    Write,
    Triage,
    Read,
    #[serde(other)]
    Unknown,
}

/// The pull request's merge fields.
#[expect(
    clippy::struct_excessive_bools,
    reason = "the wire shape of GitHub's response"
)]
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct WireMergePull {
    merge_state_status: Option<MergeStateStatus>,
    mergeable: Mergeable,
    is_merge_queue_enabled: bool,
    can_be_rebased: bool,
    head_ref: Option<serde_json::Value>,
    auto_merge_request: Option<WireAutoMerge>,
    merge_queue_entry: Option<WireQueueEntry>,
    viewer_can_enable_auto_merge: bool,
    viewer_can_disable_auto_merge: bool,
    viewer_can_merge_as_admin: bool,
    viewer_can_update_branch: bool,
    viewer_can_delete_head_ref: bool,
    merge_headline: String,
    merge_body: String,
    squash_headline: String,
    squash_body: String,
    merge_checks: Option<WireMergeChecks>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireAutoMerge {
    merge_method: MergeMethod,
    enabled_at: Option<DateTime<Utc>>,
    enabled_by: Option<WireLogin>,
}

#[derive(Debug, Deserialize)]
struct WireLogin {
    login: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireQueueEntry {
    position: u32,
    state: QueueState,
    estimated_time_to_merge: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct WireMergeChecks {
    contexts: WireContexts,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireContexts {
    /// How many contexts the commit has; absent from bodies cached before it was read.
    #[serde(default)]
    total_count: Option<u32>,
    #[serde(default)]
    nodes: Vec<Option<WireContext>>,
}

/// A check run or a commit status, as `StatusCheckRollupContext`.
#[derive(Debug, Deserialize)]
#[serde(tag = "__typename")]
enum WireContext {
    CheckRun {
        status: WireCheckStatus,
        conclusion: Option<WireConclusion>,
        #[serde(rename = "isRequired", default)]
        required: bool,
    },
    StatusContext {
        state: WireStatusState,
        #[serde(rename = "isRequired", default)]
        required: bool,
    },
    #[serde(other)]
    Other,
}

/// `CheckStatusState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum WireCheckStatus {
    Completed,
    #[serde(other)]
    Incomplete,
}

/// `CheckConclusionState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum WireConclusion {
    Success,
    Neutral,
    Skipped,
    Stale,
    #[serde(other)]
    Failed,
}

/// `StatusState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum WireStatusState {
    Success,
    Pending,
    Expected,
    #[serde(other)]
    Failed,
}

/// One context's outcome.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Passing,
    Failing,
    Pending,
    Skipped,
}

impl WireContext {
    fn outcome(&self) -> Option<(Outcome, bool)> {
        match self {
            WireContext::CheckRun {
                status,
                conclusion,
                required,
            } => {
                let outcome = match (status, conclusion) {
                    (WireCheckStatus::Incomplete, _) | (_, None) => Outcome::Pending,
                    (_, Some(WireConclusion::Success | WireConclusion::Neutral)) => {
                        Outcome::Passing
                    }
                    (_, Some(WireConclusion::Skipped | WireConclusion::Stale)) => Outcome::Skipped,
                    (_, Some(WireConclusion::Failed)) => Outcome::Failing,
                };
                Some((outcome, *required))
            }
            WireContext::StatusContext { state, required } => {
                let outcome = match state {
                    WireStatusState::Success => Outcome::Passing,
                    WireStatusState::Pending | WireStatusState::Expected => Outcome::Pending,
                    WireStatusState::Failed => Outcome::Failing,
                };
                Some((outcome, *required))
            }
            WireContext::Other => None,
        }
    }
}

fn tally(checks: Option<WireMergeChecks>) -> CheckTally {
    let mut tally = CheckTally::default();
    let (total, contexts) = checks.map_or_else(
        || (None, Vec::new()),
        |checks| (checks.contexts.total_count, checks.contexts.nodes),
    );
    // Every node read counts as read, also one of a kind not tallied.
    let read = u32::try_from(contexts.len()).unwrap_or(u32::MAX);
    tally.unread = total.map_or(0, |total| total.saturating_sub(read));
    for (outcome, required) in contexts.iter().flatten().filter_map(WireContext::outcome) {
        match outcome {
            Outcome::Passing => tally.passing += 1,
            Outcome::Failing => {
                tally.failing += 1;
                tally.required_failing += u32::from(required);
            }
            Outcome::Pending => {
                tally.pending += 1;
                tally.required_pending += u32::from(required);
            }
            Outcome::Skipped => tally.skipped += 1,
        }
    }
    tally
}

/// Builds the facts from the pull request's and the repository's merge fields.
pub(crate) fn merge_facts(pull: WireMergePull, repository: &WireMergeRepository) -> MergeFacts {
    let can_write = matches!(
        repository.viewer_permission,
        Some(WirePermission::Admin | WirePermission::Maintain | WirePermission::Write)
    );
    MergeFacts {
        read: pull.merge_state_status.is_some(),
        state: pull.merge_state_status.unwrap_or_default(),
        mergeable: pull.mergeable,
        methods: AllowedMethods {
            merge: repository.merge_commit_allowed,
            squash: repository.squash_merge_allowed,
            rebase: repository.rebase_merge_allowed,
        },
        default_method: repository.viewer_default_merge_method,
        auto_merge_allowed: repository.auto_merge_allowed,
        delete_branch_on_merge: repository.delete_branch_on_merge,
        auto_merge: pull.auto_merge_request.map(|request| AutoMerge {
            method: request.merge_method,
            enabled_by: request.enabled_by.map(|actor| actor.login),
            enabled_at: request.enabled_at,
        }),
        queue: pull.merge_queue_entry.map(|entry| QueueEntry {
            position: entry.position,
            state: entry.state,
            estimated_seconds: entry.estimated_time_to_merge,
        }),
        queue_required: pull.is_merge_queue_enabled,
        can_be_rebased: pull.can_be_rebased,
        head_branch_exists: pull.head_ref.is_some(),
        checks: tally(pull.merge_checks),
        merge_message: MergeMessage {
            headline: pull.merge_headline,
            body: pull.merge_body,
        },
        squash_message: MergeMessage {
            headline: pull.squash_headline,
            body: pull.squash_body,
        },
        viewer: MergePermissions {
            merge: can_write,
            merge_as_admin: pull.viewer_can_merge_as_admin,
            enable_auto_merge: pull.viewer_can_enable_auto_merge,
            disable_auto_merge: pull.viewer_can_disable_auto_merge,
            update_branch: pull.viewer_can_update_branch,
            delete_head_ref: pull.viewer_can_delete_head_ref,
        },
    }
}

// Writes.

/// Where `merge-async` sends the pull request (`merge_action`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeAction {
    /// Merge now (`direct_merge`), with a method and message.
    Direct,
    /// Add to the base branch's merge queue (`merge_queue`), which picks method and message.
    Queue,
}

/// One merge of the merge box, sent with [`WriteRequest::merge_async`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeRequest {
    /// Direct or through the queue.
    pub action: MergeAction,
    /// The method of a direct merge.
    pub method: MergeMethod,
    /// The head commit the viewer saw: GitHub refuses (or cancels) the merge when the head
    /// moved since. Always sent.
    pub sha: String,
    /// The commit title of a direct merge or squash; `None` keeps GitHub's.
    pub title: Option<String>,
    /// The commit message of a direct merge or squash; `None` keeps GitHub's.
    pub message: Option<String>,
    /// Merge past the rules the viewer may bypass (an admin's "merge without waiting").
    pub bypass_rules: bool,
}

/// Where an asynchronous merge stands (`status` of `merge-async`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MergeProgress {
    /// Accepted; GitHub is merging in the background.
    Pending,
    /// Merged into the base.
    Merged,
    /// Added to the merge queue: final for a queued merge, which is not merged yet.
    Enqueued,
    /// It failed; `message` says why.
    Failed,
    /// A status this client does not know: treated as still pending.
    #[serde(other)]
    Unknown,
}

impl MergeProgress {
    /// Whether the merge reached a state that will not change: merged, queued or failed.
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            MergeProgress::Merged | MergeProgress::Enqueued | MergeProgress::Failed
        )
    }
}

/// GitHub's answer about an asynchronous merge: to `PUT …/merge-async` (202, or 200 when it
/// was already merged or queued) and to `GET …/merge-async/{uuid}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeAsync {
    /// Where it stands.
    pub progress: MergeProgress,
    /// The request's id, to ask about it again; present while pending.
    pub uuid: Option<String>,
    /// GitHub's words about it (why it failed, for one).
    pub message: Option<String>,
    /// The merge commit, once merged.
    pub sha: Option<String>,
}

#[derive(Deserialize)]
struct WireMergeAsync {
    status: MergeProgress,
    #[serde(default)]
    details: WireMergeDetails,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct WireMergeDetails {
    message: Option<String>,
    uuid: Option<String>,
    sha: Option<String>,
}

/// The route logged for the status reads.
const MERGE_STATUS_ROUTE: &str = "GET /repos/{owner}/{repo}/pulls/{pull_number}/merge-async/{uuid}";
/// The route named when an answer to `PUT …/merge-async` does not decode.
const MERGE_ROUTE: &str = "PUT /repos/{owner}/{repo}/pulls/{pull_number}/merge-async";

impl MergeAsync {
    /// Decodes the body of `PUT …/merge-async` as the write queue returns it.
    pub fn from_merge_body(body: &[u8]) -> Result<MergeAsync, ApiError> {
        decode::<WireMergeAsync>(MERGE_ROUTE, body).map(MergeAsync::from)
    }
}

impl From<WireMergeAsync> for MergeAsync {
    fn from(wire: WireMergeAsync) -> MergeAsync {
        MergeAsync {
            progress: wire.status,
            uuid: wire.details.uuid,
            message: wire.details.message,
            sha: wire.details.sha,
        }
    }
}

const ENABLE_AUTO_MERGE: &str = include_str!("graphql/enable_auto_merge.graphql");
const DISABLE_AUTO_MERGE: &str = include_str!("graphql/disable_auto_merge.graphql");
const UPDATE_PULL_BRANCH: &str = include_str!("graphql/update_pull_branch.graphql");

impl WriteRequest {
    /// `PUT /repos/{owner}/{repo}/pulls/{number}/merge-async`: merges in the background or
    /// adds the pull request to the merge queue (docs.github.com/en/rest/pulls/pulls,
    /// "Merge a pull request asynchronously"). The body always carries `sha`; a queued merge
    /// sends only `sha` and `merge_action`, as the method and message are the queue's.
    pub fn merge_async(repo: &RepoRef, number: u64, merge: &MergeRequest) -> WriteRequest {
        let number = number.to_string();
        let mut body = serde_json::Map::new();
        body.insert("sha".to_owned(), merge.sha.clone().into());
        match merge.action {
            MergeAction::Queue => {
                body.insert("merge_action".to_owned(), "merge_queue".into());
            }
            MergeAction::Direct => {
                body.insert("merge_action".to_owned(), "direct_merge".into());
                body.insert("merge_method".to_owned(), merge.method.rest_name().into());
                if let Some(title) = &merge.title {
                    body.insert("commit_title".to_owned(), title.clone().into());
                }
                if let Some(message) = &merge.message {
                    body.insert("commit_message".to_owned(), message.clone().into());
                }
                if merge.bypass_rules {
                    body.insert("bypass_rules".to_owned(), true.into());
                }
            }
        }
        WriteRequest::put(
            &[
                "repos",
                &repo.owner,
                &repo.name,
                "pulls",
                &number,
                "merge-async",
            ],
            Some(serde_json::Value::Object(body)),
        )
    }

    /// Turns auto-merge on for the pull request with node id `pull_id`, merging with
    /// `method` unless the head moved past `head` (GraphQL only).
    pub fn enable_auto_merge(
        pull_id: &PullNodeId,
        method: MergeMethod,
        head: &str,
        message: Option<&MergeMessage>,
    ) -> WriteRequest {
        WriteRequest::GraphQl {
            operation: "EnableAutoMerge".to_owned(),
            document: ENABLE_AUTO_MERGE.to_owned(),
            variables: serde_json::json!({
                "id": pull_id,
                "method": method.graphql_name(),
                "head": head,
                "headline": message.map(|message| message.headline.as_str()),
                "body": message.map(|message| message.body.as_str()),
            }),
        }
    }

    /// Turns auto-merge off (GraphQL only).
    pub fn disable_auto_merge(pull_id: &PullNodeId) -> WriteRequest {
        WriteRequest::GraphQl {
            operation: "DisableAutoMerge".to_owned(),
            document: DISABLE_AUTO_MERGE.to_owned(),
            variables: serde_json::json!({ "id": pull_id }),
        }
    }

    /// Brings the head up to date with the base by a merge commit, or by a rebase when
    /// `rebase`, unless the head moved past `head` (GraphQL `updatePullRequestBranch`).
    pub fn update_pull_branch(pull_id: &PullNodeId, head: &str, rebase: bool) -> WriteRequest {
        WriteRequest::GraphQl {
            operation: "UpdatePullBranch".to_owned(),
            document: UPDATE_PULL_BRANCH.to_owned(),
            variables: serde_json::json!({
                "id": pull_id,
                "head": head,
                "method": if rebase { "REBASE" } else { "MERGE" },
            }),
        }
    }

    /// `DELETE /repos/{owner}/{repo}/git/refs/heads/{branch}`: deletes a pull request's head
    /// branch. The branch's own slashes stay path separators, as the refs API expects.
    pub fn delete_branch(repo: &RepoRef, branch: &str) -> WriteRequest {
        let mut path = vec!["repos", &repo.owner, &repo.name, "git", "refs", "heads"];
        path.extend(branch.split('/'));
        WriteRequest::delete(&path, None)
    }

    /// `POST /repos/{owner}/{repo}/git/refs` with `refs/heads/{branch}` at `sha`: restores a
    /// deleted head branch at the pull request's head commit.
    pub fn restore_branch(repo: &RepoRef, branch: &str, sha: &str) -> WriteRequest {
        WriteRequest::post(
            &["repos", &repo.owner, &repo.name, "git", "refs"],
            Some(serde_json::json!({ "ref": format!("refs/heads/{branch}"), "sha": sha })),
        )
    }
}

impl Client {
    /// Where the asynchronous merge `uuid` of pull request `number` stands
    /// (`GET …/merge-async/{uuid}`). GitHub keeps the answer for 24 hours, then answers 404
    /// ([`ApiError::NotFound`]).
    #[tracing::instrument(skip_all)]
    pub async fn merge_async_status(
        &self,
        repo: &RepoRef,
        number: u64,
        uuid: &str,
    ) -> Result<MergeAsync, ApiError> {
        let number = number.to_string();
        let url = self.rest_url(&[
            "repos",
            &repo.owner,
            &repo.name,
            "pulls",
            &number,
            "merge-async",
            uuid,
        ]);
        let (wire, _): (WireMergeAsync, _) = self.get_json(url, MERGE_STATUS_ROUTE).await?;
        Ok(wire.into())
    }
}
