//! [`MergeStatus`]: what the merge box and the merge-status strip say about a pull request,
//! derived from its cached detail alone, so both draw in the detail's first
//! frame with no request of their own.
//!
//! The view-model is pure: [`MergeStatus::of`] maps [`PullDetail`] (state, draft, review
//! decision) and its [`MergeFacts`] (`mergeStateStatus`, `mergeable`, required checks,
//! auto-merge, the merge queue, allowed methods, permissions) to
//!
//! - a **headline** ([`MergeStatus::headline`]): the one line the strip shows above the
//!   Commits, Checks and Files tabs, and the merge box's title;
//! - the merge box's **sections** ([`MergeStatus::sections`]): reviews, checks and the
//!   branch, in github.com's order;
//! - what the box **offers** ([`MergeOffer`]): merge with which methods, through the queue,
//!   auto-merge, a bypass for admins, update, delete and restore the head branch.
//!
//! A stacked pull request lands with those below it: `stack.rs` turns its status into the
//! group's.
//!
//! [`MergeStatus::computing`] is set while GitHub has not computed `mergeStateStatus` yet
//! (`UNKNOWN`, right after a push); the detail then reads again at [`RECHECK_DELAYS`].
//!
//! A merge GitHub accepted but has not finished (`merge-async` answered `pending`) is
//! followed by a [`MergeJob`]: it asks for the merge's status every [`MERGE_POLL`] while the
//! merge box is shown and the window visible, and stops at a terminal state
//! ([`MergeJobEvent::Finished`]). Hidden, it sends nothing and draws nothing.

use std::time::Duration;

use gpui::{Context, EventEmitter, Subscription, Task};
use lycoris_git::RemoteRepo;
use lycoris_github::{
    MergeAsync, MergeFacts, MergeMethod, MergeProgress, MergeStateStatus, Mergeable, PullDetail,
    PullState, QueueState, RepoRef, ReviewDecision, RollupState,
};

use crate::github::scope::{ActivityEvent, GitHubContext};

/// How long after reading `mergeStateStatus: UNKNOWN` the detail reads the pull request
/// again, each delay after the previous read, while it is still unknown and shown; then it
/// waits for the usual cadence. GitHub computes the state in the background after a push.
pub const RECHECK_DELAYS: [Duration; 3] = [
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(8),
];

/// The colour family of a line: its icon and, for the headline, the strip's tint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeTone {
    /// Ready, approved, passing.
    Success,
    /// Needs something before it can merge, but nothing is wrong.
    Warning,
    /// Conflicts, failing required checks, changes requested.
    Danger,
    /// Merged.
    Merged,
    /// Closed, a draft, or not known yet.
    Neutral,
    /// Running: checks in progress, queued, GitHub still computing.
    Pending,
}

/// One line of the merge box or the strip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeLine {
    /// Its colour family.
    pub tone: MergeTone,
    /// The line itself.
    pub title: String,
    /// A quieter second line, when there is more to say.
    pub detail: Option<String>,
}

impl MergeLine {
    pub(super) fn new(tone: MergeTone, title: impl Into<String>) -> MergeLine {
        MergeLine {
            tone,
            title: title.into(),
            detail: None,
        }
    }

    pub(super) fn detail(mut self, detail: impl Into<String>) -> MergeLine {
        self.detail = Some(detail.into());
        self
    }
}

/// How the merge button sends the merge (`merge_action` of `merge-async`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeRoute {
    /// Merge now.
    Direct,
    /// Add to the base branch's merge queue.
    Queue,
}

/// What the merge box offers the viewer. Everything is `false` or empty for a pull request
/// that is merged, closed, or that the viewer may not merge.
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent offers of the merge box"
)]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MergeOffer {
    /// The methods the merge button offers, the preferred first; empty when it cannot merge
    /// now (the button is then absent or offers auto-merge).
    pub methods: Vec<MergeMethod>,
    /// How the merge button merges, when it can.
    pub route: Option<MergeRoute>,
    /// Merge past unmet requirements (an admin's bypass, `bypass_rules`).
    pub bypass: bool,
    /// Turn auto-merge on: blocked only by requirements still pending.
    pub enable_auto_merge: bool,
    /// Turn auto-merge off.
    pub disable_auto_merge: bool,
    /// Bring the head up to date with the base (merge, or rebase when possible).
    pub update_branch: bool,
    /// Whether the update can rebase (`canBeRebased`).
    pub update_by_rebase: bool,
    /// Delete the head branch (merged or closed, the branch still there).
    pub delete_branch: bool,
    /// Restore the deleted head branch (merged or closed, the branch gone).
    pub restore_branch: bool,
    /// Open a pull request that reverts a merged one: the viewer may write to the base
    /// repository, where GitHub makes the revert's branch.
    pub revert: bool,
    /// The repository deletes the head branch itself after a merge.
    pub deletes_branch_on_merge: bool,
    /// The pull requests below it in its stack that land with it, bottom first.
    pub lands_with: Vec<u64>,
    /// An open pull request above it in its stack targets the head branch, which must stay.
    pub branch_in_use: bool,
}

/// The merge box's view of one pull request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeStatus {
    /// The one-line summary (strip and box title).
    pub headline: MergeLine,
    /// Reviews, checks and the branch, for an open pull request; empty otherwise.
    pub sections: Vec<MergeLine>,
    /// What the box offers.
    pub offer: MergeOffer,
    /// GitHub has not computed whether it can merge yet: read again at [`RECHECK_DELAYS`].
    pub computing: bool,
}

impl MergeStatus {
    /// The view of `pull`, from its cached detail: for a stacked pull request, of everything
    /// that lands with it (`stack.rs`).
    pub fn of(pull: &PullDetail) -> MergeStatus {
        let mut status = MergeStatus::alone(pull);
        super::stack::apply(pull, &mut status);
        status
    }

    /// The view of `pull` as if it were in no stack.
    fn alone(pull: &PullDetail) -> MergeStatus {
        let facts = &pull.merge;
        match pull.state {
            PullState::Merged => {
                let by = pull
                    .merged_by
                    .as_deref()
                    .map_or_else(String::new, |login| format!(" by {login}"));
                let headline = MergeLine::new(
                    MergeTone::Merged,
                    format!("Merged into {}{by}", landed_on(pull)),
                );
                return MergeStatus {
                    headline,
                    sections: Vec::new(),
                    offer: branch_offer(pull),
                    computing: false,
                };
            }
            PullState::Closed => {
                return MergeStatus {
                    headline: MergeLine::new(MergeTone::Neutral, "Closed with unmerged commits"),
                    sections: Vec::new(),
                    offer: branch_offer(pull),
                    computing: false,
                };
            }
            PullState::Open => {}
        }
        let sections = vec![review_line(pull), checks_line(pull), branch_line(facts)];
        let computing = facts.read
            && !pull.draft
            && facts.state == MergeStateStatus::Unknown
            && facts.queue.is_none()
            && facts.auto_merge.is_none();
        MergeStatus {
            headline: headline(pull),
            sections,
            offer: open_offer(pull),
            computing,
        }
    }
}

/// The branch a merged pull request landed on: a layer of a stack lands on the stack's base,
/// whichever branch it targeted.
fn landed_on(pull: &PullDetail) -> &str {
    pull.stack.as_ref().map_or(&pull.base, |stack| &stack.base)
}

/// The headline of an open pull request, most pressing first.
fn headline(pull: &PullDetail) -> MergeLine {
    let facts = &pull.merge;
    if pull.draft {
        return MergeLine::new(MergeTone::Neutral, "Draft: not ready to merge")
            .detail("Mark it ready for review to merge it.");
    }
    if let Some(entry) = facts.queue {
        let title = match entry.state {
            QueueState::AwaitingChecks => "Queued to merge: waiting for checks".to_owned(),
            QueueState::Locked | QueueState::Mergeable => "Queued to merge: merging".to_owned(),
            QueueState::Unmergeable => {
                return MergeLine::new(MergeTone::Danger, "The merge queue can't merge this")
                    .detail("It will be removed from the queue.");
            }
            QueueState::Queued | QueueState::Unknown => {
                format!("Queued to merge: position {}", entry.position)
            }
        };
        let line = MergeLine::new(MergeTone::Pending, title);
        return match entry.estimated_seconds {
            Some(seconds) => line.detail(format!("About {} to merge.", minutes(seconds))),
            None => line,
        };
    }
    if let Some(auto) = &facts.auto_merge {
        let by = auto
            .enabled_by
            .as_deref()
            .map_or_else(String::new, |login| format!(" by {login}"));
        return MergeLine::new(MergeTone::Pending, format!("Auto-merge enabled{by}")).detail(
            format!(
                "It will {} when all requirements are met.",
                method_verb(auto.method)
            ),
        );
    }
    if facts.mergeable == Mergeable::Conflicting {
        return conflicts();
    }
    match facts.state {
        MergeStateStatus::Dirty => conflicts(),
        MergeStateStatus::Behind => {
            MergeLine::new(MergeTone::Warning, "This branch is out of date").detail(format!(
                "Update it with the latest changes from {}.",
                pull.base
            ))
        }
        MergeStateStatus::Blocked => blocked(pull),
        MergeStateStatus::Unstable => {
            MergeLine::new(MergeTone::Warning, "Ready to merge, but some checks failed")
        }
        MergeStateStatus::Clean | MergeStateStatus::HasHooks => {
            MergeLine::new(MergeTone::Success, "Ready to merge")
        }
        MergeStateStatus::Draft => MergeLine::new(MergeTone::Neutral, "Draft: not ready to merge"),
        MergeStateStatus::Unknown => {
            MergeLine::new(MergeTone::Pending, "Checking whether this can merge…")
        }
    }
}

fn conflicts() -> MergeLine {
    MergeLine::new(MergeTone::Danger, "This branch has conflicts")
        .detail("Resolve them before merging.")
}

/// Why a `BLOCKED` pull request cannot merge, in GitHub's order of requirements.
fn blocked(pull: &PullDetail) -> MergeLine {
    let checks = pull.merge.checks;
    match pull.review_decision {
        Some(ReviewDecision::ChangesRequested) => {
            return MergeLine::new(MergeTone::Danger, "Changes requested")
                .detail("A reviewer asked for changes before this can merge.");
        }
        Some(ReviewDecision::ReviewRequired) => {
            return MergeLine::new(MergeTone::Warning, "Review required")
                .detail("An approving review is required to merge.");
        }
        _ => {}
    }
    if checks.required_failing > 0 {
        return MergeLine::new(MergeTone::Danger, "Required checks failed").detail(count(
            checks.required_failing,
            "required check",
            "failing",
        ));
    }
    if checks.required_pending > 0 {
        return MergeLine::new(MergeTone::Pending, "Waiting for required checks").detail(count(
            checks.required_pending,
            "required check",
            "still running",
        ));
    }
    MergeLine::new(MergeTone::Warning, "Merging is blocked")
        .detail("A rule of the base branch isn't met yet.")
}

fn review_line(pull: &PullDetail) -> MergeLine {
    match pull.review_decision {
        Some(ReviewDecision::Approved) => MergeLine::new(MergeTone::Success, "Changes approved"),
        Some(ReviewDecision::ChangesRequested) => {
            MergeLine::new(MergeTone::Danger, "Changes requested")
        }
        Some(ReviewDecision::ReviewRequired) => {
            MergeLine::new(MergeTone::Warning, "Review required")
                .detail("At least one approving review is required.")
        }
        // `Unknown`, and decisions this client does not know yet.
        _ => MergeLine::new(MergeTone::Neutral, "No review required"),
    }
}

/// The checks section. The counts cover the checks read with the pull request; when the
/// commit has more (`CheckTally::unread`), the detail says so and GitHub's rollup of the whole
/// commit decides between failed, unfinished and passed, so a part that passed is never
/// shown as "All checks have passed".
fn checks_line(pull: &PullDetail) -> MergeLine {
    let checks = pull.merge.checks;
    if checks.total() == 0 {
        return MergeLine::new(MergeTone::Neutral, "No checks");
    }
    let mut parts = Vec::new();
    for (n, word) in [
        (checks.failing, "failing"),
        (checks.pending, "in progress"),
        (checks.passing, "successful"),
        (checks.skipped, "skipped"),
    ] {
        if n > 0 {
            parts.push(format!("{n} {word}"));
        }
    }
    let partial = checks.unread > 0;
    if partial {
        parts.push(format!("{} more not counted", checks.unread));
    }
    let detail = parts.join(", ");
    let failing = checks.failing > 0 || (partial && pull.checks == Some(RollupState::Failure));
    let pending = checks.pending > 0 || (partial && pull.checks != Some(RollupState::Success));
    if failing {
        MergeLine::new(MergeTone::Danger, "Some checks were not successful").detail(detail)
    } else if pending {
        MergeLine::new(MergeTone::Pending, "Some checks haven't finished").detail(detail)
    } else {
        MergeLine::new(MergeTone::Success, "All checks have passed").detail(detail)
    }
}

fn branch_line(facts: &MergeFacts) -> MergeLine {
    if facts.mergeable == Mergeable::Conflicting || facts.state == MergeStateStatus::Dirty {
        return conflicts();
    }
    match facts.state {
        MergeStateStatus::Behind => {
            MergeLine::new(MergeTone::Warning, "This branch is out of date")
        }
        _ if facts.mergeable == Mergeable::NoConflicts => {
            MergeLine::new(MergeTone::Success, "No conflicts with the base branch")
        }
        _ => MergeLine::new(MergeTone::Pending, "Checking for conflicts…"),
    }
}

/// What an open pull request's box offers.
fn open_offer(pull: &PullDetail) -> MergeOffer {
    let facts = &pull.merge;
    let viewer = facts.viewer;
    let mut offer = MergeOffer {
        disable_auto_merge: facts.auto_merge.is_some() && viewer.disable_auto_merge,
        update_branch: viewer.update_branch
            && facts.state == MergeStateStatus::Behind
            && facts.head_branch_exists,
        update_by_rebase: facts.can_be_rebased,
        deletes_branch_on_merge: facts.delete_branch_on_merge,
        ..MergeOffer::default()
    };
    if pull.draft || !viewer.merge || facts.queue.is_some() || facts.auto_merge.is_some() {
        return offer;
    }
    let methods: Vec<MergeMethod> = facts
        .preferred_method()
        .into_iter()
        .chain(facts.methods.iter())
        .fold(Vec::new(), |mut methods, method| {
            if !methods.contains(&method) {
                methods.push(method);
            }
            methods
        });
    let ready = matches!(
        facts.state,
        MergeStateStatus::Clean | MergeStateStatus::HasHooks | MergeStateStatus::Unstable
    ) && facts.mergeable != Mergeable::Conflicting;
    let waiting = matches!(
        facts.state,
        MergeStateStatus::Blocked | MergeStateStatus::Behind
    ) && facts.mergeable != Mergeable::Conflicting;
    if ready {
        offer.route = Some(if facts.queue_required {
            MergeRoute::Queue
        } else {
            MergeRoute::Direct
        });
        offer.methods = methods;
    } else if waiting {
        offer.enable_auto_merge = facts.auto_merge_allowed && viewer.enable_auto_merge;
        if viewer.merge_as_admin && !facts.queue_required {
            offer.bypass = true;
            offer.methods = methods;
        }
    }
    offer
}

/// What a merged or closed pull request's box offers: the head branch, and a revert of a
/// merged one.
fn branch_offer(pull: &PullDetail) -> MergeOffer {
    let facts = &pull.merge;
    // A fork's branch is the fork owner's to delete or restore, and a deleted fork has none.
    let own_branch = !pull.cross_repository && pull.head.repo.is_some();
    let may = facts.viewer.delete_head_ref && own_branch;
    MergeOffer {
        delete_branch: may && facts.head_branch_exists,
        restore_branch: may && !facts.head_branch_exists && !pull.head.sha.is_empty(),
        revert: pull.state == PullState::Merged && facts.viewer.merge && !pull.id.is_empty(),
        ..MergeOffer::default()
    }
}

/// How often a pending merge's status is asked for while shown.
pub const MERGE_POLL: Duration = Duration::from_secs(2);

/// The longest wait between status reads after failures in a row (it doubles from
/// [`MERGE_POLL`]).
pub const MAX_MERGE_POLL: Duration = Duration::from_secs(60);

/// Why a merge cannot be followed any more once GitHub refuses its status (401, 403).
const MERGE_NOT_FOLLOWED: &str = "Lycoris can't follow this merge any more: GitHub refused to show its status. Refresh to see whether it merged.";

/// What a [`MergeJob`] reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeJobEvent {
    /// The merge reached a terminal state (merged, queued or failed): read the pull request
    /// again. A status that cannot be read any more (GitHub forgets it after 24 hours, or the
    /// read failed for good) finishes as failed with no message.
    Finished(MergeAsync),
}

/// Follows one asynchronous merge until it ends: [`MergeJob::status`] says where it stands.
/// Polls every [`MERGE_POLL`] only while shown ([`MergeJob::set_shown`]) and while the window
/// is visible. A failure (offline, a timeout, a server error) is asked again, waiting twice as
/// long after each one in a row, up to [`MAX_MERGE_POLL`]; a refusal (401 or 403) ends the
/// poll as failed, saying why.
pub struct MergeJob {
    repo: RemoteRepo,
    number: u64,
    status: MergeAsync,
    context: GitHubContext,
    shown: bool,
    /// The next status read, waiting or in flight; `None` when stopped.
    poll: Option<Task<()>>,
    /// Status reads that failed in a row; the next waits longer.
    failures: u32,
    _activity: Subscription,
}

impl EventEmitter<MergeJobEvent> for MergeJob {}

impl std::fmt::Debug for MergeJob {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MergeJob")
            .field("number", &self.number)
            .field("status", &self.status)
            .field("shown", &self.shown)
            .finish_non_exhaustive()
    }
}

impl MergeJob {
    /// Follows `accepted`, GitHub's answer to the merge of pull request `number` of `repo`.
    /// It starts hidden: the merge box shows it.
    pub fn new(
        repo: RemoteRepo,
        number: u64,
        accepted: MergeAsync,
        context: GitHubContext,
        cx: &mut Context<'_, Self>,
    ) -> MergeJob {
        let activity = cx.subscribe(&context.activity, |this, _, event, cx| {
            if let ActivityEvent::VisibilityChanged(_) = event {
                this.reschedule(cx);
            }
        });
        MergeJob {
            repo,
            number,
            status: accepted,
            context,
            shown: false,
            poll: None,
            failures: 0,
            _activity: activity,
        }
    }

    /// Where the merge stands.
    pub fn status(&self) -> &MergeAsync {
        &self.status
    }

    /// Whether the merge box shows it: only then (and with the window visible) is GitHub
    /// asked.
    pub fn set_shown(&mut self, shown: bool, cx: &mut Context<'_, Self>) {
        if self.shown != shown {
            self.shown = shown;
            self.reschedule(cx);
        }
    }

    /// Whether a status read is waiting or in flight (for tests and the budget).
    pub fn is_polling(&self) -> bool {
        self.poll.is_some()
    }

    fn active(&self, cx: &Context<'_, Self>) -> bool {
        self.shown
            && self.context.activity.read(cx).visible()
            && !self.status.progress.is_terminal()
            && self.status.uuid.is_some()
    }

    /// Starts the next tick when active, stops it when not.
    fn reschedule(&mut self, cx: &mut Context<'_, Self>) {
        if !self.active(cx) {
            self.poll = None;
            return;
        }
        if self.poll.is_some() {
            return;
        }
        let Some(uuid) = self.status.uuid.clone() else {
            return;
        };
        let repo = RepoRef::new(&self.repo.owner, &self.repo.name);
        let number = self.number;
        let remote = self.repo.clone();
        let session = self.context.session.clone();
        let wait = MERGE_POLL
            .saturating_mul(1 << self.failures.min(5))
            .min(MAX_MERGE_POLL);
        let timer = cx.background_executor().timer(wait);
        self.poll = Some(cx.spawn(async move |this, cx| {
            timer.await;
            // The repository's own account, as for the merge that started this.
            let Ok(Some(client)) =
                this.update(cx, |_, cx| session.read(cx).client_for_repo(&remote))
            else {
                // Signed out meanwhile: the merge box shows the account problem.
                this.update(cx, |this, _| this.poll = None).ok();
                return;
            };
            let answer = client.merge_async_status(&repo, number, &uuid).await;
            this.update(cx, |this, cx| {
                this.poll = None;
                let ended = |message: Option<&str>| MergeAsync {
                    progress: MergeProgress::Failed,
                    uuid: None,
                    message: message.map(str::to_owned),
                    sha: None,
                };
                match answer {
                    Ok(status) => {
                        this.failures = 0;
                        this.status = status;
                    }
                    Err(lycoris_github::ApiError::NotFound) => this.status = ended(None),
                    // Asking again gets the same refusal.
                    Err(
                        lycoris_github::ApiError::Unauthorized
                        | lycoris_github::ApiError::SsoRequired { .. },
                    ) => this.status = ended(Some(MERGE_NOT_FOLLOWED)),
                    Err(lycoris_github::ApiError::Http { status, .. })
                        if status.as_u16() == 403 =>
                    {
                        this.status = ended(Some(MERGE_NOT_FOLLOWED));
                    }
                    // Asked again, after a longer wait.
                    Err(_) => this.failures = this.failures.saturating_add(1),
                }
                if this.status.progress.is_terminal() {
                    cx.emit(MergeJobEvent::Finished(this.status.clone()));
                    cx.notify();
                } else {
                    this.reschedule(cx);
                }
            })
            .ok();
        }));
    }
}

/// "merge", "squash and merge", "rebase and merge".
pub fn method_verb(method: MergeMethod) -> &'static str {
    match method {
        MergeMethod::Merge => "merge",
        MergeMethod::Squash => "squash and merge",
        MergeMethod::Rebase => "rebase and merge",
    }
}

/// The merge button's label for `method`.
pub fn method_label(method: MergeMethod) -> &'static str {
    match method {
        MergeMethod::Merge => "Create a merge commit",
        MergeMethod::Squash => "Squash and merge",
        MergeMethod::Rebase => "Rebase and merge",
    }
}

fn count(n: u32, noun: &str, state: &str) -> String {
    if n == 1 {
        format!("1 {noun} {state}.")
    } else {
        format!("{n} {noun}s {state}.")
    }
}

fn minutes(seconds: u64) -> String {
    let minutes = seconds.div_ceil(60).max(1);
    if minutes == 1 {
        "1 minute".to_owned()
    } else {
        format!("{minutes} minutes")
    }
}

#[cfg(test)]
pub(super) mod tests {
    use lycoris_github::{
        AllowedMethods, AutoMerge, CheckTally, Conversation, FromBody as _, MergePermissions,
        QueueEntry,
    };

    use super::*;

    /// The fixture's open pull request, made ready to merge by a writer: every method allowed,
    /// squash preferred, no conflicts, approved.
    pub(crate) fn pull() -> PullDetail {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../../lycoris-github/tests/fixtures/pull_conversation.json"
        ))
        .unwrap();
        let data = |index: usize| fixture["exchanges"][index]["response"]["body"]["data"].clone();
        let body = serde_json::json!({ "pull": data(0), "timeline": [data(1)] });
        let mut pull = Conversation::from_body(body.to_string().as_bytes())
            .unwrap()
            .pull;
        pull.state = PullState::Open;
        pull.draft = false;
        pull.review_decision = Some(ReviewDecision::Approved);
        pull.merge = MergeFacts {
            read: true,
            state: MergeStateStatus::Clean,
            mergeable: Mergeable::NoConflicts,
            methods: AllowedMethods {
                merge: true,
                squash: true,
                rebase: true,
            },
            default_method: Some(MergeMethod::Squash),
            auto_merge_allowed: true,
            head_branch_exists: true,
            viewer: MergePermissions {
                merge: true,
                enable_auto_merge: true,
                disable_auto_merge: true,
                update_branch: true,
                delete_head_ref: true,
                merge_as_admin: false,
            },
            ..MergeFacts::default()
        };
        pull
    }

    fn with_state(state: MergeStateStatus) -> MergeStatus {
        let mut pull = pull();
        pull.merge.state = state;
        MergeStatus::of(&pull)
    }

    #[test]
    fn each_merge_state_maps_to_its_headline() {
        let cases = [
            (
                MergeStateStatus::Clean,
                MergeTone::Success,
                "Ready to merge",
            ),
            (
                MergeStateStatus::HasHooks,
                MergeTone::Success,
                "Ready to merge",
            ),
            (
                MergeStateStatus::Unstable,
                MergeTone::Warning,
                "Ready to merge, but some checks failed",
            ),
            (
                MergeStateStatus::Behind,
                MergeTone::Warning,
                "This branch is out of date",
            ),
            (
                MergeStateStatus::Dirty,
                MergeTone::Danger,
                "This branch has conflicts",
            ),
            (
                MergeStateStatus::Blocked,
                MergeTone::Warning,
                "Merging is blocked",
            ),
            (
                MergeStateStatus::Draft,
                MergeTone::Neutral,
                "Draft: not ready to merge",
            ),
            (
                MergeStateStatus::Unknown,
                MergeTone::Pending,
                "Checking whether this can merge…",
            ),
        ];
        for (state, tone, title) in cases {
            let status = with_state(state);
            assert_eq!(
                (status.headline.tone, status.headline.title.as_str()),
                (tone, title),
                "{state:?}"
            );
            assert_eq!(
                status.computing,
                state == MergeStateStatus::Unknown,
                "{state:?}"
            );
        }
    }

    #[test]
    fn a_blocked_pull_request_names_the_requirement_it_waits_for() {
        let mut pull = pull();
        pull.merge.state = MergeStateStatus::Blocked;
        pull.review_decision = Some(ReviewDecision::ChangesRequested);
        assert_eq!(MergeStatus::of(&pull).headline.title, "Changes requested");
        pull.review_decision = Some(ReviewDecision::ReviewRequired);
        assert_eq!(MergeStatus::of(&pull).headline.title, "Review required");
        pull.review_decision = Some(ReviewDecision::Approved);
        pull.merge.checks = CheckTally {
            failing: 2,
            required_failing: 1,
            passing: 3,
            ..CheckTally::default()
        };
        let status = MergeStatus::of(&pull);
        assert_eq!(status.headline.title, "Required checks failed");
        assert_eq!(
            status.headline.detail.as_deref(),
            Some("1 required check failing.")
        );
        pull.merge.checks = CheckTally {
            pending: 2,
            required_pending: 2,
            ..CheckTally::default()
        };
        assert_eq!(
            MergeStatus::of(&pull).headline.title,
            "Waiting for required checks"
        );
    }

    #[test]
    fn conflicts_win_over_a_stale_state_and_offer_no_merge() {
        let mut pull = pull();
        pull.merge.mergeable = Mergeable::Conflicting;
        let status = MergeStatus::of(&pull);
        assert_eq!(status.headline.title, "This branch has conflicts");
        assert_eq!(status.sections[2].title, "This branch has conflicts");
        assert_eq!(status.offer.methods, []);
        assert_eq!(status.offer.route, None);
    }

    #[test]
    fn a_ready_pull_request_offers_the_allowed_methods_preferred_first() {
        let mut pull = pull();
        pull.merge.methods.merge = false;
        let offer = MergeStatus::of(&pull).offer;
        assert_eq!(offer.methods, [MergeMethod::Squash, MergeMethod::Rebase]);
        assert_eq!(offer.route, Some(MergeRoute::Direct));
        assert!(!offer.enable_auto_merge && !offer.bypass);
        // A preferred method the repository no longer allows falls back to the first allowed.
        pull.merge.default_method = Some(MergeMethod::Merge);
        assert_eq!(
            MergeStatus::of(&pull).offer.methods,
            [MergeMethod::Squash, MergeMethod::Rebase]
        );
        pull.merge.queue_required = true;
        assert_eq!(MergeStatus::of(&pull).offer.route, Some(MergeRoute::Queue));
    }

    #[test]
    fn a_waiting_pull_request_offers_auto_merge_and_the_admin_bypass() {
        let mut pull = pull();
        pull.merge.state = MergeStateStatus::Blocked;
        let offer = MergeStatus::of(&pull).offer;
        assert!(offer.enable_auto_merge);
        assert!(!offer.bypass && offer.methods.is_empty() && offer.route.is_none());
        pull.merge.viewer.merge_as_admin = true;
        let offer = MergeStatus::of(&pull).offer;
        assert!(offer.bypass);
        assert_eq!(offer.methods.first(), Some(&MergeMethod::Squash));
        pull.merge.auto_merge_allowed = false;
        assert!(!MergeStatus::of(&pull).offer.enable_auto_merge);
        // A reader may do none of it.
        pull.merge.viewer = MergePermissions::default();
        assert_eq!(
            MergeStatus::of(&pull).offer,
            MergeOffer {
                update_by_rebase: false,
                ..MergeOffer::default()
            }
        );
    }

    #[test]
    fn auto_merge_and_the_queue_render_their_state() {
        let mut pull = pull();
        pull.merge.state = MergeStateStatus::Blocked;
        pull.merge.auto_merge = Some(AutoMerge {
            method: MergeMethod::Squash,
            enabled_by: Some("monalisa".to_owned()),
            enabled_at: None,
        });
        let status = MergeStatus::of(&pull);
        assert_eq!(status.headline.title, "Auto-merge enabled by monalisa");
        assert_eq!(
            status.headline.detail.as_deref(),
            Some("It will squash and merge when all requirements are met.")
        );
        assert!(status.offer.disable_auto_merge && status.offer.methods.is_empty());
        pull.merge.auto_merge = None;
        pull.merge.queue = Some(QueueEntry {
            position: 3,
            state: QueueState::Queued,
            estimated_seconds: Some(250),
        });
        let status = MergeStatus::of(&pull);
        assert_eq!(status.headline.title, "Queued to merge: position 3");
        assert_eq!(
            status.headline.detail.as_deref(),
            Some("About 5 minutes to merge.")
        );
        assert!(!status.computing && status.offer.route.is_none());
        pull.merge.queue = Some(QueueEntry {
            position: 1,
            state: QueueState::AwaitingChecks,
            estimated_seconds: None,
        });
        assert_eq!(
            MergeStatus::of(&pull).headline.title,
            "Queued to merge: waiting for checks"
        );
    }

    #[test]
    fn merged_and_closed_pull_requests_offer_the_head_branch() {
        let mut pull = pull();
        pull.state = PullState::Merged;
        pull.merged_by = Some("hubot".to_owned());
        let status = MergeStatus::of(&pull);
        assert_eq!(status.headline.tone, MergeTone::Merged);
        assert_eq!(status.headline.title, "Merged into main by hubot");
        assert!(status.offer.delete_branch && !status.offer.restore_branch);
        pull.merge.head_branch_exists = false;
        let offer = MergeStatus::of(&pull).offer;
        assert!(offer.restore_branch && !offer.delete_branch);
        // A fork's branch is not the viewer's to restore.
        pull.cross_repository = true;
        assert!(!MergeStatus::of(&pull).offer.restore_branch);
        pull.cross_repository = false;
        pull.state = PullState::Closed;
        let status = MergeStatus::of(&pull);
        assert_eq!(status.headline.title, "Closed with unmerged commits");
        assert!(status.offer.restore_branch && status.sections.is_empty());
    }

    #[test]
    fn only_a_merged_pull_request_offers_a_revert_to_a_writer() {
        let mut pull = pull();
        assert!(!MergeStatus::of(&pull).offer.revert, "open");
        pull.state = PullState::Merged;
        assert!(
            MergeStatus::of(&pull).offer.revert,
            "merged, the viewer may write"
        );
        // A fork's merged pull request is reverted in the base repository all the same.
        pull.cross_repository = true;
        assert!(MergeStatus::of(&pull).offer.revert, "merged from a fork");
        pull.merge.viewer.merge = false;
        assert!(!MergeStatus::of(&pull).offer.revert, "a reader");
        pull.merge.viewer.merge = true;
        pull.state = PullState::Closed;
        assert!(!MergeStatus::of(&pull).offer.revert, "closed unmerged");
    }

    #[test]
    fn facts_an_old_cached_body_never_read_are_not_rechecked() {
        let mut pull = pull();
        pull.merge.read = false;
        pull.merge.state = MergeStateStatus::Unknown;
        assert!(!MergeStatus::of(&pull).computing);
    }

    #[test]
    fn a_draft_offers_nothing_and_never_rechecks() {
        let mut pull = pull();
        pull.draft = true;
        pull.merge.state = MergeStateStatus::Unknown;
        let status = MergeStatus::of(&pull);
        assert_eq!(status.headline.title, "Draft: not ready to merge");
        assert!(!status.computing);
        assert!(status.offer.methods.is_empty() && !status.offer.enable_auto_merge);
    }

    #[test]
    fn the_checks_section_counts_each_outcome() {
        let mut pull = pull();
        pull.merge.checks = CheckTally {
            failing: 1,
            pending: 2,
            passing: 4,
            skipped: 1,
            ..CheckTally::default()
        };
        let line = &MergeStatus::of(&pull).sections[1];
        assert_eq!(line.title, "Some checks were not successful");
        assert_eq!(
            line.detail.as_deref(),
            Some("1 failing, 2 in progress, 4 successful, 1 skipped")
        );
        pull.merge.checks = CheckTally::default();
        assert_eq!(MergeStatus::of(&pull).sections[1].title, "No checks");
    }

    /// With more checks than were read, the counts are a part: GitHub's rollup of the whole
    /// commit decides what the section says, and a hundred passing checks never read as all.
    #[test]
    fn checks_that_were_not_read_leave_the_verdict_to_githubs_rollup() {
        let mut pull = pull();
        pull.merge.checks = CheckTally {
            passing: 100,
            unread: 30,
            ..CheckTally::default()
        };
        pull.checks = Some(RollupState::Failure);
        let line = &MergeStatus::of(&pull).sections[1];
        assert_eq!(
            (line.tone, line.title.as_str()),
            (MergeTone::Danger, "Some checks were not successful")
        );
        assert_eq!(
            line.detail.as_deref(),
            Some("100 successful, 30 more not counted")
        );
        pull.checks = Some(RollupState::Pending);
        let line = &MergeStatus::of(&pull).sections[1];
        assert_eq!(
            (line.tone, line.title.as_str()),
            (MergeTone::Pending, "Some checks haven't finished")
        );
        // GitHub says the whole commit passed: so do we, still naming what was not counted.
        pull.checks = Some(RollupState::Success);
        let line = &MergeStatus::of(&pull).sections[1];
        assert_eq!(
            (line.tone, line.title.as_str()),
            (MergeTone::Success, "All checks have passed")
        );
        assert_eq!(
            line.detail.as_deref(),
            Some("100 successful, 30 more not counted")
        );
        // No rollup to go by: never "all passed" on a part.
        pull.checks = None;
        assert_eq!(
            MergeStatus::of(&pull).sections[1].title,
            "Some checks haven't finished"
        );
    }
}
