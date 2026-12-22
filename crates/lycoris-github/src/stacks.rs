//! Stacked pull requests: a chain of pull requests in one repository, each based on the head
//! branch of the one below it, that land together on the branch at the bottom.
//!
//! Reads: a pull request's detail carries its whole stack ([`PullStack`], from `stack` and
//! `stackEntry` of `pull_detail.graphql`) and a list row its place in one ([`RowStack`]), so
//! neither costs a request of its own. Before linking pull requests, [`Client::stack_with`]
//! asks which open stack holds one.
//!
//! Writes are REST only (GraphQL's stacks are read-only): [`WriteRequest::create_stack`],
//! [`WriteRequest::add_to_stack`] and [`WriteRequest::unstack`]
//! (docs.github.com/en/rest/pulls/stacks, API version 2026-03-10). Merging a stacked pull
//! request is the ordinary [`WriteRequest::merge_async`]: GitHub lands every open pull request
//! below it as well ([`PullStack::landing`]).
//!
//! A server without stacks refuses the GraphQL fields, and the basic documents are read
//! instead (`older_servers.rs`): no pull request has a stack there. Its REST endpoints answer
//! 404, which [`Client::stack_with`] reports as [`StackLookup::Unavailable`].

use serde::Deserialize;

use crate::Client;
use crate::checks::RollupState;
use crate::client::{WriteRequest, decode};
use crate::error::ApiError;
use crate::merge::{MergeStateStatus, Mergeable};
use crate::pulls::{PullState, ReviewDecision};
use crate::repos::RepoRef;
use crate::timeline::{WirePullState, WireRollup};

/// The stack a pull request belongs to, bottom layer first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullStack {
    /// The stack's number in its repository (not a pull request's).
    pub number: u64,
    /// The branch the whole stack lands on. Branch protection of every layer is that
    /// branch's, whatever branch the layer itself targets.
    pub base: String,
    /// How many pull requests the stack has, merged ones included.
    pub size: u32,
    /// The position of the pull request this was read with, 1 being the bottom.
    pub position: u32,
    /// The layers GitHub let the viewer see, by position.
    pub layers: Vec<StackLayer>,
}

/// One pull request of a [`PullStack`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackLayer {
    /// Its position, 1 being the bottom.
    pub position: u32,
    /// The pull request's number.
    pub number: u64,
    /// Its title.
    pub title: String,
    /// Open, closed or merged.
    pub state: PullState,
    /// Whether it is a draft.
    pub draft: bool,
    /// The branch it comes from.
    pub head: String,
    /// That branch's commit on GitHub.
    pub head_sha: String,
    /// The branch it targets: the head of the layer below, or the stack's base.
    pub base: String,
    /// The review decision under the stack base's protection.
    pub review_decision: Option<ReviewDecision>,
    /// The head commit's CI rollup, `None` without checks.
    pub checks: Option<RollupState>,
    /// GitHub's summary of whether it can merge.
    pub merge_state: MergeStateStatus,
    /// Conflicts with the branch it targets, or not.
    pub mergeable: Mergeable,
    /// Whether it waits in the merge queue.
    pub queued: bool,
    /// Whether the branch it targets merges through a merge queue. Only the bottom open
    /// layer's says so for the stack ([`PullStack::queue_required`]).
    pub queue_required: bool,
}

impl PullStack {
    /// The layer of the pull request this was read with; `None` when GitHub left it out.
    pub fn current(&self) -> Option<&StackLayer> {
        self.layers
            .iter()
            .find(|layer| layer.position == self.position)
    }

    /// The layers under the current one, bottom first, landed ones included.
    pub fn below(&self) -> impl DoubleEndedIterator<Item = &StackLayer> {
        self.layers
            .iter()
            .filter(|layer| layer.position < self.position)
    }

    /// The layers on top of the current one, nearest first.
    pub fn above(&self) -> impl DoubleEndedIterator<Item = &StackLayer> {
        self.layers
            .iter()
            .filter(|layer| layer.position > self.position)
    }

    /// The layers under the current one that merging it lands with it, bottom first: every
    /// one that has not landed. A closed one is among them, and keeps GitHub from merging.
    pub fn landing(&self) -> impl DoubleEndedIterator<Item = &StackLayer> {
        self.below()
            .filter(|layer| layer.state != PullState::Merged)
    }

    /// Whether every layer up to the current one was read. When not (a layer the viewer may
    /// not see, a stack longer than one read), what a merge would land is not known.
    pub fn is_known_below(&self) -> bool {
        u32::try_from(self.below().count()).is_ok_and(|read| read + 1 == self.position)
    }

    /// Whether a layer on top of the current one was not read, so what is up there (an open
    /// pull request on this one's branch, say) is not known.
    pub fn has_unread_above(&self) -> bool {
        let read = u32::try_from(self.above().count()).unwrap_or(u32::MAX);
        self.position.saturating_add(read) < self.size
    }

    /// Whether landing goes through a merge queue. A layer above the bottom targets another
    /// layer's branch, which has no queue, so the lowest layer that has not landed answers.
    pub fn queue_required(&self) -> bool {
        self.layers
            .iter()
            .find(|layer| layer.state != PullState::Merged)
            .is_some_and(|layer| layer.queue_required)
    }

    /// Whether every other layer has landed: the current one then merges like a pull request
    /// in no stack. A layer that was not read counts as one that has not.
    pub fn is_last_open(&self) -> bool {
        u32::try_from(self.layers.len()).is_ok_and(|read| read == self.size)
            && self
                .below()
                .chain(self.above())
                .all(|layer| layer.state == PullState::Merged)
    }

    /// The top layer: the one a new pull request is stacked on.
    pub fn top(&self) -> Option<&StackLayer> {
        self.layers
            .last()
            .filter(|layer| layer.position == self.size)
    }
}

/// A list row's place in its stack.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RowStack {
    /// Its position, 1 being the bottom.
    pub position: u32,
    /// How many pull requests the stack has.
    pub size: u32,
}

/// `stack` and `stackEntry` of a pull request's detail.
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct WirePullStack {
    stack: Option<WireStack>,
    stack_entry: Option<WirePosition>,
}

#[derive(Deserialize)]
struct WirePosition {
    position: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireStack {
    number: u64,
    size: u32,
    base_ref_name: String,
    entries: WireEntries,
}

#[derive(Deserialize)]
struct WireEntries {
    nodes: Option<Vec<Option<WireEntry>>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireEntry {
    position: u32,
    pull_request: Option<WireLayer>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireLayer {
    number: u64,
    title: String,
    state: WirePullState,
    is_draft: bool,
    head_ref_name: String,
    head_ref_oid: String,
    base_ref_name: String,
    review_decision: Option<ReviewDecision>,
    #[serde(default)]
    merge_state_status: MergeStateStatus,
    #[serde(default)]
    mergeable: Mergeable,
    #[serde(default)]
    is_in_merge_queue: bool,
    #[serde(default)]
    is_merge_queue_enabled: bool,
    status_check_rollup: Option<WireRollup>,
}

impl WirePullStack {
    /// The stack of a pull request on `base`, `None` for one that is in none.
    ///
    /// GitHub nulls what the viewer may not read, and that can be one of the two fields. The
    /// other then still says that merging lands more than the pull request, so what is left is
    /// a stack whose layers are not known ([`PullStack::is_known_below`]), never none.
    pub(crate) fn stack(self, base: &str) -> Option<PullStack> {
        let (stack, position) = match (self.stack, self.stack_entry) {
            (None, None) => return None,
            (Some(stack), entry) => (stack, entry.map_or(0, |entry| entry.position)),
            (None, Some(entry)) => {
                return Some(PullStack {
                    number: 0,
                    base: base.to_owned(),
                    size: entry.position.saturating_add(1),
                    position: entry.position,
                    layers: Vec::new(),
                });
            }
        };
        let mut layers: Vec<StackLayer> = stack
            .entries
            .nodes
            .unwrap_or_default()
            .into_iter()
            .flatten()
            .filter_map(|entry| Some(entry.pull_request?.layer(entry.position)))
            .collect();
        layers.sort_by_key(|layer| layer.position);
        Some(PullStack {
            number: stack.number,
            base: stack.base_ref_name,
            size: stack.size,
            position,
            layers,
        })
    }
}

impl WireLayer {
    fn layer(self, position: u32) -> StackLayer {
        StackLayer {
            position,
            number: self.number,
            title: self.title,
            state: self.state.pull_state(),
            draft: self.is_draft,
            head: self.head_ref_name,
            head_sha: self.head_ref_oid,
            base: self.base_ref_name,
            review_decision: self.review_decision,
            checks: self.status_check_rollup.and_then(WireRollup::rollup),
            merge_state: self.merge_state_status,
            mergeable: self.mergeable,
            queued: self.is_in_merge_queue,
            queue_required: self.is_merge_queue_enabled,
        }
    }
}

/// `stackEntry` of a list row.
#[derive(Deserialize)]
pub(crate) struct WireRowStack {
    position: u32,
    stack: Option<WireSize>,
}

#[derive(Deserialize)]
struct WireSize {
    size: u32,
}

impl WireRowStack {
    pub(crate) fn place(self) -> Option<RowStack> {
        Some(RowStack {
            position: self.position,
            size: self.stack?.size,
        })
    }
}

/// A stack as the REST endpoints answer it: its number and its pull requests, bottom first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackRecord {
    /// The stack's number in its repository.
    pub number: u64,
    /// The numbers of its pull requests, from the bottom up, merged ones included.
    pub pulls: Vec<u64>,
    /// Whether it can still grow: a stack whose pull requests have all landed cannot.
    pub open: bool,
}

/// What [`Client::stack_with`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StackLookup {
    /// The pull request is in this stack.
    Stack(StackRecord),
    /// It is in none.
    None,
    /// This server or repository has no stacks (404).
    Unavailable,
}

#[derive(Deserialize)]
struct WireStackRecord {
    number: u64,
    open: bool,
    pull_requests: Vec<WireStackPull>,
}

#[derive(Deserialize)]
struct WireStackPull {
    number: u64,
}

impl From<WireStackRecord> for StackRecord {
    fn from(wire: WireStackRecord) -> StackRecord {
        StackRecord {
            number: wire.number,
            pulls: wire.pull_requests.iter().map(|pull| pull.number).collect(),
            open: wire.open,
        }
    }
}

/// The route the lookup is logged under.
const LIST_ROUTE: &str = "GET /repos/{owner}/{repo}/stacks";
/// The route named when the answer to a write does not decode.
const WRITE_ROUTE: &str = "POST /repos/{owner}/{repo}/stacks";

impl StackRecord {
    /// Decodes the answer to [`WriteRequest::create_stack`] and
    /// [`WriteRequest::add_to_stack`].
    pub fn from_write_body(body: &[u8]) -> Result<StackRecord, ApiError> {
        decode::<WireStackRecord>(WRITE_ROUTE, body).map(StackRecord::from)
    }
}

impl WriteRequest {
    /// `POST /repos/{owner}/{repo}/stacks`: makes a stack of `pulls`, ordered from the bottom
    /// up. GitHub refuses (422) a list in which a pull request does not target the head branch
    /// of the one before it.
    pub fn create_stack(repo: &RepoRef, pulls: &[u64]) -> WriteRequest {
        WriteRequest::post(
            &["repos", &repo.owner, &repo.name, "stacks"],
            Some(serde_json::json!({ "pull_requests": pulls })),
        )
    }

    /// `POST /repos/{owner}/{repo}/stacks/{stack_number}/add`: puts `pulls`, ordered upwards,
    /// on top of stack `stack`. 409 while another request changes the stack.
    pub fn add_to_stack(repo: &RepoRef, stack: u64, pulls: &[u64]) -> WriteRequest {
        let stack = stack.to_string();
        WriteRequest::post(
            &["repos", &repo.owner, &repo.name, "stacks", &stack, "add"],
            Some(serde_json::json!({ "pull_requests": pulls })),
        )
    }

    /// `POST /repos/{owner}/{repo}/stacks/{stack_number}/unstack`: takes the pull requests
    /// that have not landed out of stack `stack`. They stay open on their branches; merged and
    /// queued ones stay in the stack.
    pub fn unstack(repo: &RepoRef, stack: u64) -> WriteRequest {
        let stack = stack.to_string();
        WriteRequest::post(
            &[
                "repos",
                &repo.owner,
                &repo.name,
                "stacks",
                &stack,
                "unstack",
            ],
            None,
        )
    }
}

impl Client {
    /// The stack holding pull request `number` of `repo`
    /// (`GET /repos/{owner}/{repo}/stacks?pull_request={number}`). A 404 is
    /// [`StackLookup::Unavailable`], never an error.
    #[tracing::instrument(skip_all)]
    pub async fn stack_with(&self, repo: &RepoRef, number: u64) -> Result<StackLookup, ApiError> {
        let mut url = self.rest_url(&["repos", &repo.owner, &repo.name, "stacks"]);
        url.query_pairs_mut()
            .append_pair("pull_request", &number.to_string());
        let stacks: Vec<WireStackRecord> = match self.get_json(url, LIST_ROUTE).await {
            Ok((stacks, _)) => stacks,
            Err(ApiError::NotFound) => return Ok(StackLookup::Unavailable),
            Err(error) => return Err(error),
        };
        // The filter is the server's; a server that ignores it must not link the wrong stack.
        Ok(stacks
            .into_iter()
            .map(StackRecord::from)
            .find(|stack| stack.pulls.contains(&number))
            .map_or(StackLookup::None, StackLookup::Stack))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wire(position: u32, entries: &serde_json::Value) -> WirePullStack {
        serde_json::from_value(serde_json::json!({
            "stackEntry": { "position": position },
            "stack": { "number": 4, "size": 3, "baseRefName": "main",
                       "entries": { "nodes": entries } },
        }))
        .unwrap()
    }

    fn entry(position: u32, state: &str, queue: bool) -> serde_json::Value {
        serde_json::json!({ "position": position, "pullRequest": {
            "number": 100 + position, "title": "A layer", "state": state, "isDraft": false,
            "headRefName": format!("layer-{position}"), "headRefOid": "aa", "baseRefName": "main",
            "reviewDecision": null, "mergeable": "MERGEABLE", "mergeStateStatus": "CLEAN",
            "isInMergeQueue": false, "isMergeQueueEnabled": queue, "statusCheckRollup": null,
        }})
    }

    fn numbers<'a>(layers: impl Iterator<Item = &'a StackLayer>) -> Vec<u64> {
        layers.map(|layer| layer.number).collect()
    }

    /// Merging lands every open layer below, never the landed ones and never one above; the
    /// queue is the one of the branch the lowest open layer targets.
    #[test]
    fn a_merge_lands_the_open_layers_below_and_no_other() {
        let entries = serde_json::json!([
            entry(3, "OPEN", false),
            entry(1, "MERGED", false),
            entry(2, "OPEN", true),
        ]);
        let stack = wire(3, &entries).stack("main").unwrap();
        assert_eq!(numbers(stack.landing()), [102]);
        assert!(stack.is_known_below());
        assert!(stack.queue_required());
        assert_eq!(stack.current().map(|layer| layer.number), Some(103));
        assert_eq!(stack.top().map(|layer| layer.number), Some(103));

        let middle = wire(2, &entries).stack("main").unwrap();
        assert_eq!(numbers(middle.landing()), Vec::<u64>::new());
        assert_eq!(numbers(middle.above()), [103]);
    }

    /// A layer GitHub leaves out (one the viewer may not see) is known to be missing.
    #[test]
    fn a_layer_that_was_not_read_is_not_taken_for_none() {
        let entries = serde_json::json!([
            entry(1, "OPEN", false),
            { "position": 2, "pullRequest": null },
            entry(3, "OPEN", false),
        ]);
        let stack = wire(3, &entries).stack("main").unwrap();
        assert!(!stack.is_known_below());
        assert_eq!(numbers(stack.landing()), [101]);
    }

    /// A field the viewer may not read is null like one that has nothing: the other one still
    /// tells that there is a stack, and what lands is then not known.
    #[test]
    fn a_stack_that_is_half_hidden_is_not_taken_for_none() {
        let entries = serde_json::json!([entry(1, "OPEN", false), entry(2, "OPEN", false)]);
        let hidden = WirePullStack {
            stack: None,
            ..wire(2, &entries)
        };
        let stack = hidden.stack("layer-1").expect("it is in a stack");
        assert!(!stack.is_known_below() && !stack.is_last_open());
        let placeless = WirePullStack {
            stack_entry: None,
            ..wire(2, &entries)
        };
        let stack = placeless.stack("layer-1").expect("it is in a stack");
        assert!(!stack.is_known_below() && !stack.is_last_open());
    }

    #[test]
    fn a_pull_request_in_no_stack_has_none() {
        for body in [
            serde_json::json!({ "stack": null, "stackEntry": null }),
            serde_json::json!({}),
        ] {
            let wire: WirePullStack = serde_json::from_value(body).unwrap();
            assert_eq!(wire.stack("main"), None);
        }
    }
}
