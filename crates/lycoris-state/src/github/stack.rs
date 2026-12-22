//! What the merge box says and offers for a stacked pull request: which pull requests land
//! together, which one below keeps the others from landing, and what a stack takes away.
//!
//! GitHub lands a stacked pull request with every one below it that has not landed
//! (docs.github.com, "Merging stacked pull requests"). So [`apply`] turns the
//! [`MergeStatus`] of the pull request alone into that of the group:
//!
//! - a **section** names the pull requests that land together, bottom first, and what each
//!   one that is not ready lacks ([`Blocker`]);
//! - the merge button stays only when the whole group is ready. What lands is never guessed:
//!   when a layer below could not be read, nothing is offered;
//! - the **merge queue** is the one of the branch the stack lands on: a layer above the bottom
//!   targets another layer's branch, which has no queue;
//! - **merging past the rules** is only for the bottom pull request, as on GitHub;
//! - **auto-merge** is only for one that lands alone: GitHub's API turns it on for the group
//!   only when asked to (`includeStack`), which this client does not do, and what it lands
//!   later is not what was confirmed;
//! - **"Update branch"** goes: a merge commit from the base, or a rebase of one layer alone,
//!   leaves the layers above on the old commits, and GitHub merges only a stack in which each
//!   branch contains the one below;
//! - the head **branch is kept** while an open pull request above targets it
//!   ([`MergeOffer::branch_in_use`]), or one that was not read might.
//!
//! A pull request in no stack, and the last open one of a stack, are left as they are.
//!
//! [`link_to_stack`] puts a pull request on top of the one it is based on.

use lycoris_github::{
    ApiError, Client, MergeStateStatus, Mergeable, PullDetail, PullStack, PullState, RepoRef,
    ReviewDecision, RollupState, StackLayer, StackLookup, StackRecord, WriteRequest,
};

use super::merge::{MergeLine, MergeOffer, MergeRoute, MergeStatus, MergeTone};

/// Why a layer keeps itself and every one above it from landing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Blocker {
    /// Closed without merging. The stack keeps it, so nothing above can land.
    Closed,
    /// A draft.
    Draft,
    /// Conflicts with the branch it targets.
    Conflicts,
    /// A reviewer asked for changes.
    ChangesRequested,
    /// Reviews are missing.
    ReviewRequired,
    /// Checks failed.
    ChecksFailed,
    /// Checks are still running.
    ChecksRunning,
    /// Its branch lacks commits of the one below.
    OutOfDate,
    /// Another rule of the stack's base.
    Rule,
    /// GitHub has not computed whether it can merge.
    Computing,
}

impl Blocker {
    /// What `layer` lacks to land; `None` when it is ready or has landed.
    pub fn of(layer: &StackLayer) -> Option<Blocker> {
        match layer.state {
            PullState::Merged => return None,
            PullState::Closed => return Some(Blocker::Closed),
            PullState::Open => {}
        }
        if layer.draft {
            return Some(Blocker::Draft);
        }
        if layer.mergeable == Mergeable::Conflicting {
            return Some(Blocker::Conflicts);
        }
        match layer.merge_state {
            MergeStateStatus::Clean | MergeStateStatus::HasHooks | MergeStateStatus::Unstable => {
                None
            }
            MergeStateStatus::Dirty => Some(Blocker::Conflicts),
            MergeStateStatus::Draft => Some(Blocker::Draft),
            MergeStateStatus::Behind => Some(Blocker::OutOfDate),
            MergeStateStatus::Unknown => Some(Blocker::Computing),
            MergeStateStatus::Blocked => Some(match (layer.review_decision, layer.checks) {
                (Some(ReviewDecision::ChangesRequested), _) => Blocker::ChangesRequested,
                (Some(ReviewDecision::ReviewRequired), _) => Blocker::ReviewRequired,
                (_, Some(RollupState::Failure)) => Blocker::ChecksFailed,
                (_, Some(RollupState::Pending)) => Blocker::ChecksRunning,
                _ => Blocker::Rule,
            }),
        }
    }

    /// What the layer is, after its number: "#101 is a draft".
    pub fn words(self) -> &'static str {
        match self {
            Blocker::Closed => "is closed",
            Blocker::Draft => "is a draft",
            Blocker::Conflicts => "has conflicts",
            Blocker::ChangesRequested => "has changes requested",
            Blocker::ReviewRequired => "needs a review",
            Blocker::ChecksFailed => "has failing checks",
            Blocker::ChecksRunning => "is waiting for checks",
            Blocker::OutOfDate => "is out of date",
            Blocker::Rule => "doesn't meet a rule yet",
            Blocker::Computing => "is still being checked by GitHub",
        }
    }

    /// The layer's state in the stack's list: "Draft".
    pub fn label(self) -> &'static str {
        match self {
            Blocker::Closed => "Closed",
            Blocker::Draft => "Draft",
            Blocker::Conflicts => "Conflicts",
            Blocker::ChangesRequested => "Changes requested",
            Blocker::ReviewRequired => "Review required",
            Blocker::ChecksFailed => "Checks failing",
            Blocker::ChecksRunning => "Checks running",
            Blocker::OutOfDate => "Out of date",
            Blocker::Rule => "Blocked by a rule",
            Blocker::Computing => "Checking…",
        }
    }

    /// The colour family of the state.
    pub fn tone(self) -> MergeTone {
        match self {
            Blocker::Closed
            | Blocker::Conflicts
            | Blocker::ChangesRequested
            | Blocker::ChecksFailed => MergeTone::Danger,
            Blocker::ChecksRunning | Blocker::Computing => MergeTone::Pending,
            Blocker::Draft | Blocker::ReviewRequired | Blocker::OutOfDate | Blocker::Rule => {
                MergeTone::Warning
            }
        }
    }
}

/// `#101`, `#101 and #102`, `#101, #102 and #103`.
pub fn numbers(pulls: &[u64]) -> String {
    let named: Vec<String> = pulls.iter().map(|number| format!("#{number}")).collect();
    match named.split_last() {
        None => String::new(),
        Some((last, [])) => last.clone(),
        Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
    }
}

/// Whether an open layer above `stack`'s current one targets `branch`, or may: one that was
/// not read counts.
fn is_in_use(stack: &PullStack, branch: &str) -> bool {
    stack.has_unread_above()
        || stack
            .above()
            .any(|layer| layer.state == PullState::Open && layer.base == branch)
}

/// Makes `status`, derived from `pull` alone, that of the group of its stack it lands with
/// (module docs).
pub(super) fn apply(pull: &PullDetail, status: &mut MergeStatus) {
    let Some(stack) = &pull.stack else {
        return;
    };
    let offer = &mut status.offer;
    offer.branch_in_use = is_in_use(stack, &pull.head.branch);
    offer.delete_branch &= !offer.branch_in_use;
    if pull.state != PullState::Open {
        return;
    }
    let landing: Vec<&StackLayer> = stack.landing().collect();
    let open_above =
        stack.has_unread_above() || stack.above().any(|layer| layer.state == PullState::Open);
    if landing.is_empty() && stack.is_known_below() && !open_above {
        return;
    }
    offer.update_branch = false;
    offer.lands_with = landing.iter().map(|layer| layer.number).collect();
    if offer.route.is_some() && stack.queue_required() {
        offer.route = Some(MergeRoute::Queue);
    }
    if pull.merge.state == MergeStateStatus::Behind {
        status.headline =
            MergeLine::new(MergeTone::Warning, "The stack is out of date").detail(REBASE_STACK);
    }

    if !stack.is_known_below() {
        withdraw(offer);
        offer.enable_auto_merge = false;
        let line = MergeLine::new(MergeTone::Warning, "Part of this stack can't be shown here")
            .detail("What merging would land isn't known. Merge it on GitHub.");
        status.headline = line.clone();
        status.sections.insert(0, line);
        return;
    }

    let blocked: Vec<(&StackLayer, Blocker)> = landing
        .iter()
        .filter_map(|layer| Some((*layer, Blocker::of(layer)?)))
        .collect();
    let ready = offer.route.is_some();
    status
        .sections
        .insert(0, group_line(pull, stack, &blocked, ready));
    if !landing.is_empty() {
        offer.enable_auto_merge = false;
        offer.bypass = false;
        if offer.route.is_none() {
            offer.methods.clear();
        }
    }
    let Some((layer, blocker)) = most_pressing(&blocked) else {
        if is_unexplained(pull) {
            status.headline = MergeLine::new(MergeTone::Warning, "Merging is blocked").detail(format!(
                "A rule of {} isn't met yet, or a branch of the stack lacks commits of the one below it.",
                stack.base
            ));
        }
        return;
    };
    // Its own requirements come first; what keeps it from landing otherwise is below it.
    if ready || is_unexplained(pull) {
        status.headline = MergeLine::new(
            blocker.tone(),
            format!("Blocked by #{}, below it in the stack", layer.number),
        )
        .detail(format!("#{} {}.", layer.number, blocker.words()));
    }
    withdraw(offer);
    // The re-reads that follow "GitHub is still computing" also cover the layers below.
    status.computing |= blocked
        .iter()
        .any(|(_, blocker)| *blocker == Blocker::Computing);
}

/// What to do about a stack whose branches no longer contain each other.
const REBASE_STACK: &str =
    "Each branch must contain the one below it. Rebase the stack, then push it.";

/// Takes the merge button and its methods away.
fn withdraw(offer: &mut MergeOffer) {
    offer.route = None;
    offer.bypass = false;
    offer.methods.clear();
}

/// The blocker to name first: one that is wrong before one that is only pending, and the
/// lowest of those.
fn most_pressing<'a>(blocked: &[(&'a StackLayer, Blocker)]) -> Option<(&'a StackLayer, Blocker)> {
    blocked
        .iter()
        .min_by_key(|(_, blocker)| match blocker.tone() {
            MergeTone::Danger => 0,
            MergeTone::Warning => 1,
            _ => 2,
        })
        .copied()
}

/// Whether GitHub blocks `pull` for no reason the pull request itself shows: in a stack, that
/// is what a layer below lacks.
fn is_unexplained(pull: &PullDetail) -> bool {
    pull.merge.state == MergeStateStatus::Blocked
        && !pull.draft
        && pull.merge.queue.is_none()
        && pull.merge.auto_merge.is_none()
        && pull.merge.mergeable != Mergeable::Conflicting
        && pull.merge.checks.required_failing == 0
        && pull.merge.checks.required_pending == 0
        && !matches!(
            pull.review_decision,
            Some(ReviewDecision::ChangesRequested | ReviewDecision::ReviewRequired)
        )
}

/// The section about the group: what lands together, and what each one that is not ready
/// lacks; `ready` when the pull request itself could land.
fn group_line(
    pull: &PullDetail,
    stack: &PullStack,
    blocked: &[(&StackLayer, Blocker)],
    ready: bool,
) -> MergeLine {
    let mut group: Vec<u64> = stack.landing().map(|layer| layer.number).collect();
    group.push(pull.number);
    let title = if group.len() == 1 {
        format!("Merging lands only #{} on {}", pull.number, stack.base)
    } else {
        format!(
            "Merging lands {} together on {}",
            numbers(&group),
            stack.base
        )
    };
    if !blocked.is_empty() {
        let reasons: Vec<String> = blocked
            .iter()
            .map(|(layer, blocker)| format!("#{} {}", layer.number, blocker.words()))
            .collect();
        let tone = most_pressing(blocked).map_or(MergeTone::Warning, |(_, blocker)| blocker.tone());
        return MergeLine::new(tone, title).detail(format!("Not yet: {}.", reasons.join("; ")));
    }
    let above: Vec<u64> = stack
        .above()
        .filter(|layer| layer.state == PullState::Open)
        .map(|layer| layer.number)
        .collect();
    let tone = if ready {
        MergeTone::Success
    } else {
        MergeTone::Neutral
    };
    let line = MergeLine::new(tone, title);
    match above.len() {
        0 => line,
        1 => line.detail(format!("{} above stays open.", numbers(&above))),
        _ => line.detail(format!("{} above stay open.", numbers(&above))),
    }
}

/// What [`link_to_stack`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StackLink {
    /// The pull request is on this stack now, or already was.
    Linked(StackRecord),
    /// The pull request it is based on already has another one on top of it in its stack, and
    /// GitHub's stacks do not branch. Nothing was changed.
    Taken {
        /// The pull request at the top of that stack.
        top: u64,
    },
    /// The server or repository has no stacks. Nothing was changed.
    Unavailable,
}

/// Puts pull request `number` of `repo` on the stack of `below`, the open pull request whose
/// head branch it targets: extends that stack, or makes one of the two. Safe to call again
/// after a failure: what an earlier call did is found and kept.
pub async fn link_to_stack(
    client: &Client,
    repo: &RepoRef,
    below: u64,
    number: u64,
) -> Result<StackLink, ApiError> {
    let write = match client.stack_with(repo, below).await? {
        StackLookup::Unavailable => return Ok(StackLink::Unavailable),
        StackLookup::Stack(stack) if stack.pulls.contains(&number) => {
            return Ok(StackLink::Linked(stack));
        }
        StackLookup::Stack(stack) => match stack.pulls.last() {
            Some(top) if *top != below => return Ok(StackLink::Taken { top: *top }),
            _ => WriteRequest::add_to_stack(repo, stack.number, &[number]),
        },
        StackLookup::None => WriteRequest::create_stack(repo, &[below, number]),
    };
    let body = client.write(&write).await?;
    StackRecord::from_write_body(&body).map(StackLink::Linked)
}

#[cfg(test)]
pub(crate) mod tests {
    use lycoris_github::{CheckTally, MergeFacts, MergeMethod};

    use super::super::merge::tests::pull;
    use super::*;

    fn layer(position: u32) -> StackLayer {
        StackLayer {
            position,
            number: 100 + u64::from(position),
            title: format!("Layer {position}"),
            state: PullState::Open,
            draft: false,
            head: format!("layer-{position}"),
            head_sha: "aa".to_owned(),
            base: if position == 1 {
                "main".to_owned()
            } else {
                format!("layer-{}", position - 1)
            },
            review_decision: Some(ReviewDecision::Approved),
            checks: Some(RollupState::Success),
            merge_state: MergeStateStatus::Clean,
            mergeable: Mergeable::NoConflicts,
            queued: false,
            queue_required: false,
        }
    }

    /// The layer at `position` of a stack of three on `main`, everything ready, after
    /// `change`.
    pub(crate) fn stacked(
        position: u32,
        change: impl FnOnce(&mut PullDetail, &mut Vec<StackLayer>),
    ) -> PullDetail {
        let mut pull = pull();
        let mut layers: Vec<StackLayer> = (1..=3).map(layer).collect();
        let own = layer(position);
        (pull.number, pull.base, pull.head.branch) = (own.number, own.base, own.head);
        change(&mut pull, &mut layers);
        pull.stack = Some(PullStack {
            number: 4,
            base: "main".to_owned(),
            size: 3,
            position,
            layers,
        });
        pull
    }

    fn status(
        position: u32,
        change: impl FnOnce(&mut PullDetail, &mut Vec<StackLayer>),
    ) -> MergeStatus {
        MergeStatus::of(&stacked(position, change))
    }

    #[test]
    fn the_box_names_every_pull_request_that_lands_and_no_other() {
        let middle = status(2, |_, _| {});
        assert_eq!(middle.headline.title, "Ready to merge");
        assert_eq!(middle.offer.lands_with, [101]);
        assert_eq!(middle.offer.route, Some(MergeRoute::Direct));
        let line = &middle.sections[0];
        assert_eq!(line.title, "Merging lands #101 and #102 together on main");
        assert_eq!(line.detail.as_deref(), Some("#103 above stays open."));

        let bottom = status(1, |_, _| {});
        assert_eq!(bottom.offer.lands_with, Vec::<u64>::new());
        assert_eq!(bottom.sections[0].title, "Merging lands only #101 on main");
        assert_eq!(
            bottom.sections[0].detail.as_deref(),
            Some("#102 and #103 above stay open.")
        );

        // A landed layer does not land again.
        let top = status(3, |_, layers| layers[0].state = PullState::Merged);
        assert_eq!(top.offer.lands_with, [102]);
    }

    /// Each thing a layer below can lack takes the merge button of the one above away and is
    /// named with its number.
    #[test]
    fn a_layer_that_is_not_ready_blocks_those_above_it() {
        type Change = fn(&mut StackLayer);
        let cases: [(Change, &str); 9] = [
            (|layer| layer.state = PullState::Closed, "#101 is closed."),
            (|layer| layer.draft = true, "#101 is a draft."),
            (
                |layer| layer.mergeable = Mergeable::Conflicting,
                "#101 has conflicts.",
            ),
            (
                |layer| {
                    layer.merge_state = MergeStateStatus::Blocked;
                    layer.review_decision = Some(ReviewDecision::ChangesRequested);
                },
                "#101 has changes requested.",
            ),
            (
                |layer| {
                    layer.merge_state = MergeStateStatus::Blocked;
                    layer.review_decision = Some(ReviewDecision::ReviewRequired);
                },
                "#101 needs a review.",
            ),
            (
                |layer| {
                    layer.merge_state = MergeStateStatus::Blocked;
                    layer.checks = Some(RollupState::Failure);
                },
                "#101 has failing checks.",
            ),
            (
                |layer| {
                    layer.merge_state = MergeStateStatus::Blocked;
                    layer.checks = Some(RollupState::Pending);
                },
                "#101 is waiting for checks.",
            ),
            (
                |layer| layer.merge_state = MergeStateStatus::Behind,
                "#101 is out of date.",
            ),
            (
                |layer| layer.merge_state = MergeStateStatus::Unknown,
                "#101 is still being checked by GitHub.",
            ),
        ];
        for (change, reason) in cases {
            let status = status(3, |_, layers| change(&mut layers[0]));
            assert_eq!(
                status.headline.title,
                "Blocked by #101, below it in the stack"
            );
            assert_eq!(status.headline.detail.as_deref(), Some(reason));
            assert_eq!(status.offer.route, None, "{reason}");
            assert!(status.offer.methods.is_empty(), "{reason}");
            assert_eq!(
                status.computing,
                reason.contains("being checked"),
                "read again while GitHub computes: {reason}"
            );
        }
        // The same fault above does not matter to the one below.
        let bottom = status(1, |_, layers| layers[1].state = PullState::Closed);
        assert_eq!(bottom.offer.route, Some(MergeRoute::Direct));
    }

    /// With several, what is wrong is named before what is only pending, and all are listed.
    #[test]
    fn the_worst_blocker_leads_and_every_one_is_listed() {
        let status = status(3, |_, layers| {
            layers[0].merge_state = MergeStateStatus::Blocked;
            layers[0].checks = Some(RollupState::Pending);
            layers[1].mergeable = Mergeable::Conflicting;
        });
        assert_eq!(
            status.headline.title,
            "Blocked by #102, below it in the stack"
        );
        assert_eq!(status.headline.tone, MergeTone::Danger);
        assert_eq!(
            status.sections[0].detail.as_deref(),
            Some("Not yet: #101 is waiting for checks; #102 has conflicts.")
        );
    }

    /// Its own missing review stays the headline: that is what its own page asks for.
    #[test]
    fn what_the_pull_request_itself_lacks_leads() {
        let status = status(2, |pull, layers| {
            pull.merge.state = MergeStateStatus::Blocked;
            pull.review_decision = Some(ReviewDecision::ReviewRequired);
            layers[0].draft = true;
        });
        assert_eq!(status.headline.title, "Review required");
        assert_eq!(
            status.sections[0].detail.as_deref(),
            Some("Not yet: #101 is a draft.")
        );
    }

    /// Turning auto-merge on covers one pull request, so it is not offered where others would
    /// have to land with it, whichever of them waits.
    #[test]
    fn auto_merge_is_only_for_one_that_lands_alone() {
        let waits = |pull: &mut PullDetail| pull.merge.state = MergeStateStatus::Blocked;
        assert!(status(1, |pull, _| waits(pull)).offer.enable_auto_merge);
        assert!(!status(2, |pull, _| waits(pull)).offer.enable_auto_merge);
        let below = status(2, |_, layers| {
            layers[0].merge_state = MergeStateStatus::Blocked;
            layers[0].checks = Some(RollupState::Pending);
        });
        assert!(!below.offer.enable_auto_merge);
        let landed = status(2, |pull, layers| {
            waits(pull);
            layers[0].state = PullState::Merged;
        });
        assert!(landed.offer.enable_auto_merge, "nothing left below it");
    }

    /// A layer above that was not read may be on this branch: the branch is neither deleted
    /// nor updated under it.
    #[test]
    fn a_layer_above_that_was_not_read_keeps_the_branch() {
        let hidden = |state: PullState, merge: MergeStateStatus| {
            status(1, |pull, layers| {
                (pull.state, pull.merge.state) = (state, merge);
                layers.truncate(1);
            })
        };
        let merged = hidden(PullState::Merged, MergeStateStatus::Clean);
        assert!(merged.offer.branch_in_use && !merged.offer.delete_branch);
        let behind = hidden(PullState::Open, MergeStateStatus::Behind);
        assert!(!behind.offer.update_branch);
    }

    /// A layer above the bottom targets a branch without a queue; the stack's base has one.
    #[test]
    fn the_group_goes_through_the_queue_of_the_stacks_base() {
        let top = status(3, |_, layers| layers[0].queue_required = true);
        assert_eq!(top.offer.route, Some(MergeRoute::Queue));
    }

    /// GitHub lets only the bottom pull request past the rules, and updating or deleting one
    /// branch breaks the layers above it.
    #[test]
    fn a_stack_offers_nothing_that_would_break_it() {
        let blocked = |pull: &mut PullDetail| {
            pull.merge.state = MergeStateStatus::Blocked;
            pull.merge.viewer.merge_as_admin = true;
        };
        assert!(status(1, |pull, _| blocked(pull)).offer.bypass);
        assert!(!status(2, |pull, _| blocked(pull)).offer.bypass);

        let behind = status(1, |pull, _| pull.merge.state = MergeStateStatus::Behind);
        assert!(!behind.offer.update_branch);
        assert_eq!(behind.headline.title, "The stack is out of date");

        let merged = |pull: &mut PullDetail| pull.state = PullState::Merged;
        assert!(!status(1, |pull, _| merged(pull)).offer.delete_branch);
        assert!(
            status(3, |pull, _| merged(pull)).offer.delete_branch,
            "nothing is on it"
        );
        let retargeted = status(1, |pull, layers| {
            merged(pull);
            layers[1].base = "main".to_owned();
        });
        assert!(
            retargeted.offer.delete_branch,
            "GitHub moved the layer above to main"
        );
    }

    /// What would land is never guessed.
    #[test]
    fn a_layer_that_was_not_read_leaves_merging_to_github() {
        let status = status(3, |_, layers| {
            layers.remove(1);
        });
        assert_eq!(
            status.headline.title,
            "Part of this stack can't be shown here"
        );
        assert_eq!(status.offer.route, None);
        assert!(!status.offer.bypass && !status.offer.enable_auto_merge);
    }

    /// The last open pull request of a stack is an ordinary one again, and one in no stack
    /// never changed.
    #[test]
    fn a_pull_request_alone_is_left_as_it_is() {
        let last = stacked(3, |pull, layers| {
            layers[0].state = PullState::Merged;
            layers[1].state = PullState::Merged;
            pull.merge.state = MergeStateStatus::Behind;
        });
        let alone = PullDetail {
            stack: None,
            ..last.clone()
        };
        assert_eq!(MergeStatus::of(&last), MergeStatus::of(&alone));
        assert!(MergeStatus::of(&last).offer.update_branch);
    }

    /// Blocked with nothing missing anywhere: the layers no longer contain each other, or a
    /// rule this client does not read.
    #[test]
    fn an_unexplained_block_points_at_the_stacks_history() {
        let status = status(2, |pull, _| {
            pull.merge = MergeFacts {
                state: MergeStateStatus::Blocked,
                checks: CheckTally::default(),
                default_method: Some(MergeMethod::Merge),
                ..pull.merge.clone()
            };
        });
        let detail = status.headline.detail.unwrap();
        assert!(
            detail.contains("lacks commits of the one below it"),
            "{detail}"
        );
    }

    /// Linking extends the stack of the pull request below, or makes one of the two; called
    /// again it finds what it did, and it never sends a write GitHub must refuse.
    #[test]
    fn a_pull_request_joins_the_stack_of_the_one_below() {
        use std::sync::Arc;

        use lycoris_github::{Host, ReplayTransport, Secret};
        use serde_json::{Value, json};

        const STACKS: &str = "https://api.github.com/repos/octocat/Hello-World/stacks";
        let record = |pulls: &[u64]| {
            let pulls: Vec<Value> = pulls.iter().map(|n| json!({ "number": n })).collect();
            json!({ "number": 4, "open": true, "pull_requests": pulls })
        };
        let look = |status: u16, body: Value| {
            json!({ "request": { "method": "GET", "url": format!("{STACKS}?pull_request=101") },
                    "response": { "status": status, "body": body } })
        };
        let write = |path: &str, sent: &[u64], pulls: &[u64]| {
            json!({ "request": { "method": "POST", "url": format!("{STACKS}{path}"),
                                 "body": { "pull_requests": sent } },
                    "response": { "status": 200, "body": record(pulls) } })
        };
        let link = |exchanges: Value| {
            let scenario = json!({ "exchanges": exchanges }).to_string();
            let replay = Arc::new(ReplayTransport::from_json(&scenario).unwrap());
            let host = Host::new("github.com").unwrap();
            let client = Client::new(host, Secret::new("t".to_owned()), replay.clone());
            let repo = RepoRef::new("octocat", "Hello-World");
            let link = futures::executor::block_on(link_to_stack(&client, &repo, 101, 102));
            replay.assert_strict();
            link.unwrap()
        };
        let linked = |pulls: &[u64]| {
            StackLink::Linked(StackRecord {
                number: 4,
                pulls: pulls.to_vec(),
                open: true,
            })
        };
        assert_eq!(
            link(json!([
                look(200, json!([])),
                write("", &[101, 102], &[101, 102])
            ])),
            linked(&[101, 102])
        );
        assert_eq!(
            link(json!([
                look(200, json!([record(&[100, 101])])),
                write("/4/add", &[102], &[100, 101, 102]),
            ])),
            linked(&[100, 101, 102])
        );
        assert_eq!(
            link(json!([look(200, json!([record(&[101, 102])]))])),
            linked(&[101, 102]),
            "already linked: nothing is written"
        );
        assert_eq!(
            link(json!([look(200, json!([record(&[101, 103])]))])),
            StackLink::Taken { top: 103 }
        );
        assert_eq!(
            link(json!([look(404, json!({ "message": "Not Found" }))])),
            StackLink::Unavailable
        );
    }

    #[test]
    fn numbers_read_as_a_sentence() {
        assert_eq!(numbers(&[]), "");
        assert_eq!(numbers(&[1]), "#1");
        assert_eq!(numbers(&[1, 2]), "#1 and #2");
        assert_eq!(numbers(&[1, 2, 3]), "#1, #2 and #3");
    }
}
