//! [`MergeBox`]: the merge box at the end of the conversation, as on
//! github.com: what stands between the pull request and its base (the headline, then
//! reviews, checks and the branch), and what the viewer may do about it.
//!
//! - **Merge** with an allowed method (the viewer's last one first): the button opens a
//!   confirmation with GitHub's proposed commit title and message, editable, and "Delete the
//!   branch after merging" unless the repository does that itself. Confirming sends
//!   `merge-async` with the head the confirmation opened on (`sha`) and draws "Merging…" in
//!   the same frame. A push that lands while the confirmation is open closes it with
//!   [`HEAD_MOVED`]: the viewer looks at the new commits and confirms again, never merging
//!   them under the old confirmation. A merge GitHub runs in the background is followed by a
//!   [`MergeJob`] while the box is shown. A base branch with a merge queue gets "Merge when
//!   ready" instead, which queues it.
//! - A **stacked** pull request lands with the open ones below it, so its confirmation names
//!   them instead of asking for a message (GitHub writes each one's own), and reads the stack
//!   again first: Confirm waits for that answer, and a layer that changed meanwhile closes the
//!   confirmation as a push does ([`STACK_MOVED`]).
//! - **Auto-merge** on (with a method and message) while requirements are pending, and off.
//! - **Merge without waiting** past the requirements, for admins (`bypass_rules`).
//! - **Update branch** (merge commit, or rebase when GitHub can) when the base requires an
//!   up-to-date head.
//! - **Delete** or **restore** the head branch of a merged or closed pull request.
//! - **Revert** a merged pull request, for a viewer who may write to the base repository:
//!   after a confirmation GitHub opens a pull request that undoes it, on a new branch
//!   (`revertPullRequest`), and that pull request opens here.
//! - **Resolve conflicts** when the branch conflicts with its base: checked out and merged
//!   here, into the conflict editor ([`crate::pull_requests::resolve`]), then **Push to pull
//!   request** once the merge is concluded. Not in a stack with other open layers: GitHub lands
//!   only branches that contain each other in a line, so those are rebased (`stack.rs`).
//!
//! Opening a confirmation asks the timeline to bring the box into view
//! ([`RevealMergeBox`]) once it has been laid out with the confirmation, so on a short window
//! the confirmation is never left under the page's header or below the window.
//!
//! Everything draws from the detail's cached value ([`MergeBox::set_pull`]); a write's
//! failure shows under the buttons in the queue's words (a 409, a merge already pending, reads
//! "This changed on GitHub; refresh and try again.").

use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    AnyElement, App, AppContext as _, Bounds, Context, Entity, EventEmitter, Focusable as _,
    InteractiveElement as _, IntoElement, ParentElement as _, Pixels, Render, SharedString,
    Styled as _, Subscription, Task, Window, canvas, div, prelude::FluentBuilder as _,
};
use lycoris_git::RemoteRepo;
use lycoris_github::{
    MergeAction, MergeAsync, MergeFacts, MergeMessage, MergeMethod, MergeProgress, MergeRequest,
    PullDetail, PullStack,
};
use lycoris_state::{
    MergeJob, MergeJobEvent, MergeLine, MergeRoute, MergeStatus, PullChange, PullDetailScope,
    ScopeSync, WriteError, method_label, stack_numbers, submit_pull_change,
};
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::{Button, CheckState, Checkbox, Icon, Select, StyledExt as _, TextArea, TextInput};

use super::{tone_color, tone_icon};
use crate::operations::dialog::ConfirmDialog;
use crate::pull_requests::OpenPullRequest;
use crate::pull_requests::resolve::track::{PUSH_ACTION, Resolutions};
use crate::pull_requests::resolve::{self, ConflictedPull};
use crate::screens::pull_requests::detail::{changes, viewer_account};

/// Under the buttons when new commits were pushed while the confirmation was open: it closed,
/// and merging needs a new confirmation of the new head.
const HEAD_MOVED: &str =
    "This changed on GitHub: new commits were pushed. Review them, then confirm again.";

/// Under the buttons when what a stacked pull request lands with changed while the
/// confirmation was open.
const STACK_MOVED: &str =
    "The stack changed on GitHub. Look at what lands now, then confirm again.";

/// Under a stacked confirmation when the stack could not be read again.
const STACK_UNREAD: &str =
    "The stack couldn't be read again, so what would land isn't certain. Try again later.";

/// The revert confirmation's body: what GitHub makes, and that nothing changes until the new
/// pull request is merged.
pub(crate) const REVERT_BODY: &str = "GitHub opens a pull request that undoes these changes, \
     on a new branch. Nothing changes until that pull request is merged.";

/// Under the buttons when GitHub's answer to a revert names no pull request.
const REVERT_UNNAMED: &str =
    "GitHub didn't say which pull request reverts this one. Look for it in the list.";

/// What the confirmation (and then the send) is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Intent {
    /// Merge now, or queue it.
    Merge,
    /// Merge past the requirements (an admin's bypass).
    Bypass,
    /// Turn auto-merge on.
    AutoMerge,
}

/// Where the box stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// The buttons.
    Idle,
    /// The commit title and message, waiting for Confirm.
    Confirm(Intent),
    /// Sent, waiting for GitHub (a background merge: until its [`MergeJob`] ends).
    Sending(Intent),
}

/// Putting the pull request on a stack: until it was read again, merging may land more than
/// the value shown says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Join {
    /// Not since the value shown was read.
    None,
    /// On its way to GitHub.
    Sent,
    /// Answered; the value shown may be from before.
    Unread,
}

/// The pull requests below in the stack that land with this one, bottom first, each with its
/// head commit, and the branch they land on; empty outside a stack.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Group {
    below: Vec<(u64, String)>,
    base: String,
}

impl Group {
    fn of(pull: &PullDetail) -> Group {
        pull.stack
            .as_ref()
            .map_or_else(Group::default, |stack| Group {
                below: stack
                    .landing()
                    .map(|layer| (layer.number, layer.head_sha.clone()))
                    .collect(),
                base: stack.base.clone(),
            })
    }

    /// What merging `number` does to it and the group below.
    fn words(&self, number: u64, queued: bool) -> String {
        let mut pulls: Vec<u64> = self.below.iter().map(|(number, _)| *number).collect();
        pulls.push(number);
        let (pulls, base) = (stack_numbers(&pulls), &self.base);
        if queued {
            format!("{pulls} go into the merge queue of {base} together.")
        } else {
            format!("{pulls} land together on {base}, the lowest first.")
        }
    }
}

/// Asks the timeline to bring the box into view: its bounds in the frame that first drew a
/// confirmation, in window coordinates.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RevealMergeBox(pub(crate) Bounds<Pixels>);

impl EventEmitter<RevealMergeBox> for MergeBox {}

/// The merge box of one pull request.
pub(crate) struct MergeBox {
    repo: RemoteRepo,
    number: u64,
    sync: Entity<ScopeSync<PullDetailScope>>,
    /// The view of the last value handed in.
    status: Option<MergeStatus>,
    /// That value's merge facts, head commit and head branch.
    facts: MergeFacts,
    /// The head of that value. While the confirmation is open it is the head the viewer
    /// confirms: a value with another head closes the confirmation ([`HEAD_MOVED`]).
    head_sha: String,
    /// What lands with that value. Confirmed like the head: a value with another group closes
    /// the confirmation ([`STACK_MOVED`]).
    group: Group,
    /// Whether the pull request was just put on a stack from here.
    join: Join,
    /// The method the merge button uses.
    method: Option<MergeMethod>,
    phase: Phase,
    title: Entity<TextInput>,
    message: Entity<TextArea>,
    delete_after: bool,
    /// Whether the merge that was sent deletes the head branch once it lands: "Delete the
    /// branch after merging" as confirmed, in a repository that keeps merged branches. Taken
    /// when the merge is sent, never read from `facts` afterwards: the read that confirms the
    /// merge can replace them before GitHub's answer is handled.
    delete_when_merged: bool,
    error: Option<SharedString>,
    /// A merge GitHub runs in the background, followed while shown.
    job: Option<(Entity<MergeJob>, Subscription)>,
    shown: bool,
    sending: Option<Task<()>>,
    /// The revert that was sent, until GitHub answers.
    reverting: Option<Task<()>>,
    /// What "Resolve conflicts" needs, while the open pull request conflicts with its base.
    conflicts: Option<ConflictedPull>,
    /// Redraws the button as a resolution goes on.
    _resolutions: Option<Subscription>,
    /// Redraws a stacked confirmation once the stack is read again.
    _reads: Subscription,
    /// A confirmation was opened and the box waits to be laid out with it before
    /// [`RevealMergeBox`] goes out. Shared with the element that measures the box.
    reveal: Rc<Cell<bool>>,
}

impl std::fmt::Debug for MergeBox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MergeBox")
            .field("number", &self.number)
            .field("phase", &self.phase)
            .finish_non_exhaustive()
    }
}

impl MergeBox {
    /// The box of pull request `number`, writing through `sync`.
    pub(crate) fn new(
        repo: RemoteRepo,
        number: u64,
        sync: Entity<ScopeSync<PullDetailScope>>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> MergeBox {
        // The tick of the last merge sent in this GitHub repository (`crate::ui_state`).
        let delete_after = crate::ui_state::merge_deletes_branch(&repo, cx);
        let reads = cx.observe(&sync, |this, _, cx| {
            if matches!(this.phase, Phase::Confirm(_))
                && (this.is_group() || this.join != Join::None)
            {
                cx.notify();
            }
        });
        MergeBox {
            repo,
            number,
            sync,
            _reads: reads,
            status: None,
            facts: MergeFacts::default(),
            head_sha: String::new(),
            group: Group::default(),
            join: Join::None,
            method: None,
            phase: Phase::Idle,
            title: cx.new(|cx| TextInput::new(window, cx)),
            message: cx.new(|cx| TextArea::new(cx).rows(3, 10)),
            delete_after,
            delete_when_merged: false,
            error: None,
            job: None,
            shown: false,
            sending: None,
            reverting: None,
            conflicts: None,
            _resolutions: Resolutions::global(cx)
                .map(|resolutions| cx.observe(&resolutions, |_, _, cx| cx.notify())),
            reveal: Rc::default(),
        }
    }

    /// Takes the detail's value: the view, the facts and the head. A method the repository no
    /// longer allows gives way to the preferred one; a confirmation whose action went away
    /// (merged meanwhile, say) closes, and one whose head moved (a push) closes with
    /// [`HEAD_MOVED`].
    pub(crate) fn set_pull(
        &mut self,
        pull: &PullDetail,
        status: MergeStatus,
        cx: &mut Context<'_, Self>,
    ) {
        let group = Group::of(pull);
        let offer = &status.offer;
        if self
            .method
            .is_none_or(|method| !offer.methods.contains(&method))
        {
            self.method = offer
                .methods
                .first()
                .copied()
                .or(pull.merge.preferred_method());
        }
        if let Phase::Confirm(intent) = self.phase {
            if pull.head.sha != self.head_sha {
                self.phase = Phase::Idle;
                self.error = Some(HEAD_MOVED.into());
            } else if group != self.group {
                self.phase = Phase::Idle;
                self.error = Some(STACK_MOVED.into());
            } else if !available(intent, &status) {
                self.phase = Phase::Idle;
            }
        }
        self.facts = pull.merge.clone();
        self.head_sha.clone_from(&pull.head.sha);
        self.group = group;
        if self.is_read(cx) {
            self.join = Join::None;
        }
        self.conflicts = pull
            .stack
            .as_ref()
            .is_none_or(PullStack::is_last_open)
            .then(|| ConflictedPull::of(&self.repo, pull, changes::summary(pull)))
            .flatten();
        self.status = Some(status);
        cx.notify();
    }

    /// The conflicts with the base, while the open pull request has some.
    pub(crate) fn conflicts(&self) -> Option<&ConflictedPull> {
        self.conflicts.as_ref()
    }

    /// Whether the merge button is there to press.
    pub(crate) fn can_merge(&self) -> bool {
        self.phase == Phase::Idle
            && self
                .status
                .as_ref()
                .is_some_and(|status| available(Intent::Merge, status))
    }

    /// The merge button: opens the confirmation.
    pub(crate) fn ask_to_merge(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.confirm(Intent::Merge, window, cx);
    }

    /// The box started or stopped being shown: a background merge is followed only while it
    /// is.
    pub(crate) fn set_shown(&mut self, shown: bool, cx: &mut Context<'_, Self>) {
        self.shown = shown;
        if let Some((job, _)) = &self.job {
            job.update(cx, |job, cx| job.set_shown(shown, cx));
        }
    }

    /// The message under the buttons after a failed write.
    pub(crate) fn error(&self) -> Option<&SharedString> {
        self.error.as_ref()
    }

    /// Whether others in the stack land with the pull request.
    fn is_group(&self) -> bool {
        !self.group.below.is_empty()
    }

    /// Whether what a stacked confirmation names was read since it opened: the head sent with
    /// the merge covers this pull request only, not the ones below it. The same goes for one
    /// that was just put on a stack.
    fn is_group_read(&self, cx: &App) -> bool {
        !(self.is_group() || self.join != Join::None) || self.is_read(cx)
    }

    /// Whether the value shown is GitHub's answer to the last read.
    fn is_read(&self, cx: &App) -> bool {
        let sync = self.sync.read(cx);
        !(self.join == Join::Sent
            || sync.is_fetching()
            || sync.is_retrying_quietly()
            || sync.problem().is_some())
    }

    /// The pull request is being put on a stack: nothing merges until that has ended and the
    /// pull request was read again.
    pub(crate) fn joining_stack(&mut self, cx: &mut Context<'_, Self>) {
        self.join = Join::Sent;
        cx.notify();
    }

    /// GitHub answered; `changed` when the pull request may be on a stack now, and the caller
    /// has asked for it again.
    pub(crate) fn joined_stack(&mut self, changed: bool, cx: &mut Context<'_, Self>) {
        self.join = if changed { Join::Unread } else { Join::None };
        cx.notify();
    }

    /// Picks the merge button's method.
    fn choose_method(&mut self, method: MergeMethod, cx: &mut Context<'_, Self>) {
        self.method = Some(method);
        if let Phase::Confirm(_) = self.phase {
            self.fill_message(cx);
        }
        cx.notify();
    }

    /// Opens the confirmation for `intent`, with GitHub's proposed message for the method.
    fn confirm(&mut self, intent: Intent, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(status) = &self.status else {
            return;
        };
        if !available(intent, status) || matches!(self.phase, Phase::Sending(_)) {
            return;
        }
        self.error = None;
        self.phase = Phase::Confirm(intent);
        self.reveal.set(true);
        self.fill_message(cx);
        if self.is_group() {
            self.sync.update(cx, ScopeSync::refresh_after_write);
        }
        if self.edits_message(intent) {
            self.title.focus_handle(cx).focus(window, cx);
        }
        cx.notify();
    }

    /// Back to the buttons.
    fn cancel(&mut self, cx: &mut Context<'_, Self>) {
        if let Phase::Confirm(_) = self.phase {
            self.phase = Phase::Idle;
            self.reveal.set(false);
            cx.notify();
        }
    }

    /// Whether the confirmation for `intent` shows a title and message: a direct merge or an
    /// auto-merge whose method has one (a rebase has none; the queue writes its own, and so
    /// does GitHub for each pull request of a stack).
    fn edits_message(&self, intent: Intent) -> bool {
        let queued = intent == Intent::Merge
            && self.status.as_ref().and_then(|status| status.offer.route)
                == Some(MergeRoute::Queue);
        !queued
            && !self.is_group()
            && self
                .method
                .is_some_and(|method| method != MergeMethod::Rebase)
    }

    /// Whether the confirmation for `intent` offers "Delete the branch after merging": a
    /// merge that lands now (not auto-merge, not the queue), in a repository that keeps
    /// merged branches, of a head branch the viewer may delete and no open pull request of the
    /// stack targets. Sending honours the tick only
    /// where this holds.
    fn offers_delete_after(&self, intent: Intent) -> bool {
        let Some(status) = &self.status else {
            return false;
        };
        intent != Intent::AutoMerge
            && status.offer.route != Some(MergeRoute::Queue)
            && !status.offer.deletes_branch_on_merge
            && !status.offer.branch_in_use
            && self.facts.viewer.delete_head_ref
    }

    fn fill_message(&mut self, cx: &mut Context<'_, Self>) {
        let message = self
            .method
            .and_then(|method| self.facts.message(method))
            .cloned()
            .unwrap_or_default();
        self.title
            .update(cx, |title, cx| title.set_text(&message.headline, cx));
        self.message
            .update(cx, |field, cx| field.set_text(&message.body, cx));
    }

    /// The message as edited, `None` when the method takes none.
    fn edited_message(&self, intent: Intent, cx: &App) -> Option<MergeMessage> {
        self.edits_message(intent).then(|| MergeMessage {
            headline: self.title.read(cx).text().trim().to_owned(),
            body: self.message.read(cx).text().to_owned(),
        })
    }

    /// Sends the confirmed `intent`, drawn as sent ("Merging…") in this same frame.
    fn send(&mut self, cx: &mut Context<'_, Self>) {
        let Phase::Confirm(intent) = self.phase else {
            return;
        };
        let Some(method) = self.method.filter(|_| self.is_group_read(cx)) else {
            return;
        };
        let Some((account, actor)) = viewer_account(&self.repo, cx) else {
            self.error =
                Some(format!("Sign in to {} to merge this pull request.", self.repo.host).into());
            cx.notify();
            return;
        };
        let message = self.edited_message(intent, cx);
        let route = self.status.as_ref().and_then(|status| status.offer.route);
        let change = match intent {
            Intent::AutoMerge => PullChange::EnableAutoMerge {
                method,
                message,
                by: actor.login,
            },
            Intent::Merge | Intent::Bypass => PullChange::Merge(MergeRequest {
                action: if intent == Intent::Merge && route == Some(MergeRoute::Queue) {
                    MergeAction::Queue
                } else {
                    MergeAction::Direct
                },
                method,
                sha: self.head_sha.clone(),
                title: message.as_ref().map(|message| message.headline.clone()),
                message: message.map(|message| message.body),
                bypass_rules: intent == Intent::Bypass,
            }),
        };
        let Some(task) = self
            .sync
            .update(cx, |sync, cx| submit_pull_change(sync, account, change, cx))
        else {
            return;
        };
        self.error = None;
        // The tick counts only where the confirmation showed it. Remembered from another pull
        // request of this repository, it must not delete a branch the viewer was never asked
        // about: a fork's branch, or (the fork gone) a branch of this repository that only
        // shares its name.
        let offered = self.offers_delete_after(intent);
        self.delete_when_merged = offered && self.delete_after;
        // Where the tick is offered, the next merge box of this repository starts with it
        // as it was sent.
        if offered {
            crate::ui_state::remember_merge_deletes_branch(&self.repo, self.delete_after, cx);
        }
        self.phase = Phase::Sending(intent);
        cx.notify();
        self.sending = Some(cx.spawn(async move |this, cx| {
            let answer = task.await.map(|body| body.to_vec());
            this.update(cx, |this, cx| this.sent(intent, answer, cx))
                .ok();
        }));
    }

    /// GitHub answered the write of `intent`.
    fn sent(
        &mut self,
        intent: Intent,
        answer: Result<Vec<u8>, WriteError>,
        cx: &mut Context<'_, Self>,
    ) {
        self.sending = None;
        let body = match answer {
            Ok(body) => body,
            Err(error) => {
                self.failed(error.to_string(), matches!(error, WriteError::Changed), cx);
                return;
            }
        };
        if intent == Intent::AutoMerge {
            self.phase = Phase::Idle;
            cx.notify();
            return;
        }
        match MergeAsync::from_merge_body(&body) {
            Ok(merge) if merge.progress == MergeProgress::Pending && merge.uuid.is_some() => {
                self.follow(merge, cx);
            }
            Ok(merge) => self.finished(&merge, false, cx),
            // Accepted, in a shape this build cannot read: the refetch after the write shows
            // where it stands.
            Err(_) => {
                self.phase = Phase::Idle;
                cx.notify();
            }
        }
    }

    /// Follows a background merge until it ends.
    fn follow(&mut self, merge: MergeAsync, cx: &mut Context<'_, Self>) {
        let context = crate::AppState::global(cx).github.clone();
        let repo = self.repo.clone();
        let number = self.number;
        let shown = self.shown;
        let job = cx.new(|cx| {
            let mut job = MergeJob::new(repo, number, merge, context, cx);
            job.set_shown(shown, cx);
            job
        });
        let subscription = cx.subscribe(&job, |this, _, event: &MergeJobEvent, cx| {
            let MergeJobEvent::Finished(merge) = event;
            this.job = None;
            this.finished(&merge.clone(), true, cx);
        });
        self.job = Some((job, subscription));
    }

    /// The merge ended: merged (and the branch deleted when asked), queued, or failed.
    /// `in_background` when GitHub finished it after answering: the pull request is read
    /// again (the write's own answer already led to a read otherwise).
    fn finished(&mut self, merge: &MergeAsync, in_background: bool, cx: &mut Context<'_, Self>) {
        let delete_branch = std::mem::take(&mut self.delete_when_merged);
        match merge.progress {
            MergeProgress::Failed => {
                let message = merge
                    .message
                    .clone()
                    .unwrap_or_else(|| "GitHub couldn't merge this pull request.".to_owned());
                self.failed(message, in_background, cx);
                return;
            }
            MergeProgress::Merged if delete_branch => {
                self.delete_branch_after_merge(cx);
            }
            _ => {}
        }
        self.phase = Phase::Idle;
        if in_background {
            // The merge changed the pull request: read it now rather than at the next poll.
            self.sync.update(cx, ScopeSync::refresh);
        }
        cx.notify();
    }

    fn failed(&mut self, message: String, refresh: bool, cx: &mut Context<'_, Self>) {
        self.error = Some(message.into());
        self.phase = Phase::Idle;
        if refresh {
            self.sync.update(cx, ScopeSync::refresh);
        }
        cx.notify();
    }

    fn delete_branch_after_merge(&mut self, cx: &mut Context<'_, Self>) {
        self.write(PullChange::DeleteBranch, cx);
    }

    /// Asks before reverting the merged pull request; confirming sends the revert.
    fn confirm_revert(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let entity = cx.entity().downgrade();
        ConfirmDialog::open(
            format!("Revert #{}?", self.number),
            REVERT_BODY,
            "Revert",
            move |_, cx| {
                // Gone with the detail: nothing to do.
                entity.update(cx, Self::revert).ok();
            },
            window,
            cx,
        );
    }

    /// Sends [`PullChange::Revert`] and opens the pull request GitHub's answer names; a
    /// failure shows under the buttons.
    fn revert(&mut self, cx: &mut Context<'_, Self>) {
        let Some(task) = self.submit(PullChange::Revert, cx) else {
            return;
        };
        let repo = self.repo.clone();
        self.reverting = Some(cx.spawn(async move |this, cx| {
            let answer = task.await;
            this.update(cx, |this, cx| {
                this.reverting = None;
                match answer.map(|body| lycoris_github::reverted_pull_number(&body)) {
                    Ok(Some(number)) => cx.dispatch_action(&OpenPullRequest { repo, number }),
                    Ok(None) => this.error = Some(REVERT_UNNAMED.into()),
                    Err(error) => this.error = Some(error.to_string().into()),
                }
                cx.notify();
            })
            .ok();
        }));
    }

    /// Submits `change` as the viewer's account for the repository's host, clearing the
    /// last error; without an account the error says to sign in and nothing is sent.
    fn submit(
        &mut self,
        change: PullChange,
        cx: &mut Context<'_, Self>,
    ) -> Option<Task<Result<bytes::Bytes, WriteError>>> {
        let Some((account, _)) = viewer_account(&self.repo, cx) else {
            self.error =
                Some(format!("Sign in to {} to change this pull request.", self.repo.host).into());
            cx.notify();
            return None;
        };
        let task = self
            .sync
            .update(cx, |sync, cx| submit_pull_change(sync, account, change, cx))?;
        self.error = None;
        cx.notify();
        Some(task)
    }

    /// Sends a write of the box that needs no confirmation (auto-merge off, update, delete
    /// and restore the branch); its failure shows under the buttons.
    fn write(&mut self, change: PullChange, cx: &mut Context<'_, Self>) {
        let Some(task) = self.submit(change, cx) else {
            return;
        };
        self.sending = Some(cx.spawn(async move |this, cx| {
            if let Err(error) = task.await {
                this.update(cx, |this, cx| {
                    this.error = Some(error.to_string().into());
                    cx.notify();
                })
                .ok();
            }
        }));
    }
}

/// Whether `status` offers what `intent` does.
fn available(intent: Intent, status: &MergeStatus) -> bool {
    let offer = &status.offer;
    match intent {
        Intent::Merge => offer.route.is_some() && !offer.methods.is_empty(),
        Intent::Bypass => offer.bypass && !offer.methods.is_empty(),
        Intent::AutoMerge => offer.enable_auto_merge,
    }
}

/// The merge button's label for `method` and the route.
fn merge_label(method: MergeMethod, route: Option<MergeRoute>) -> &'static str {
    if route == Some(MergeRoute::Queue) {
        "Merge when ready"
    } else {
        method_label(method)
    }
}

impl Render for MergeBox {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let Some(status) = self.status.clone() else {
            return div().into_any_element();
        };
        let colors = cx.theme().colors;
        div()
            .id("pull-merge-box")
            .debug_selector(|| "pull-merge-box".into())
            .relative()
            .child(self.reveal_watcher(cx))
            .flex()
            .flex_col()
            .mt_4()
            .rounded(metrics::RADIUS_LG)
            .bg(colors.bg_card)
            .child(Self::render_line(
                "pull-merge-headline",
                &status.headline,
                true,
                cx,
            ))
            .children(status.sections.iter().enumerate().map(|(index, line)| {
                div()
                    .border_t(metrics::HAIRLINE)
                    .border_color(colors.border_subtle)
                    .child(Self::render_line(
                        ("pull-merge-section", index),
                        line,
                        false,
                        cx,
                    ))
            }))
            .child(self.render_actions(&status, cx))
            .into_any_element()
    }
}

impl MergeBox {
    /// An empty element over the whole box. In the first frame after a confirmation opened
    /// it reads the box's bounds and, on the next frame, sends [`RevealMergeBox`] with them.
    fn reveal_watcher(&self, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let (reveal, merge_box) = (self.reveal.clone(), cx.weak_entity());
        canvas(
            move |bounds: Bounds<Pixels>, window: &mut Window, _: &mut App| {
                if !reveal.replace(false) {
                    return;
                }
                window.on_next_frame(move |_, cx| {
                    merge_box
                        .update(cx, |_, cx| cx.emit(RevealMergeBox(bounds)))
                        .ok();
                });
            },
            |_, (), _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    }

    fn render_line(
        id: impl Into<gpui::ElementId>,
        line: &MergeLine,
        headline: bool,
        cx: &App,
    ) -> AnyElement {
        let colors = cx.theme().colors;
        let typography = cx.theme().typography.clone();
        let id = id.into();
        let selector: SharedString = format!("{id}").into();
        div()
            .id(id)
            .debug_selector(move || selector.to_string())
            .flex()
            .items_start()
            .gap_3()
            .px_4()
            .py_3()
            .child(
                div().pt_0p5().flex_none().child(
                    Icon::new(tone_icon(line.tone))
                        .size(if headline {
                            metrics::ICON_MD
                        } else {
                            metrics::ICON_SM
                        })
                        .color(tone_color(line.tone, &colors)),
                ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .gap_0p5()
                    .child(
                        div()
                            .type_style(if headline {
                                typography.md_medium()
                            } else {
                                typography.sm()
                            })
                            .text_color(colors.text_primary)
                            .child(line.title.clone()),
                    )
                    .children(line.detail.clone().map(|detail| {
                        div()
                            .type_style(typography.sm())
                            .text_color(colors.text_tertiary)
                            .child(detail)
                    })),
            )
            .into_any_element()
    }

    fn render_actions(&self, status: &MergeStatus, cx: &mut Context<'_, Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let typography = cx.theme().typography.clone();
        let body = match self.phase {
            Phase::Confirm(intent) => self.render_confirm(intent, status, cx),
            Phase::Idle | Phase::Sending(_) => self.render_buttons(status, cx),
        };
        div()
            .flex()
            .flex_col()
            .gap_2()
            .px_4()
            .py_3()
            .border_t(metrics::HAIRLINE)
            .border_color(colors.border_subtle)
            .child(body)
            .children(self.error.clone().map(|error| {
                div()
                    .debug_selector(|| "pull-merge-error".into())
                    .type_style(typography.sm())
                    .text_color(colors.danger)
                    .child(error)
            }))
            .into_any_element()
    }

    fn render_buttons(&self, status: &MergeStatus, cx: &mut Context<'_, Self>) -> AnyElement {
        let offer = &status.offer;
        let entity = cx.entity().downgrade();
        let on = move |run: fn(&mut MergeBox, &mut Window, &mut Context<'_, MergeBox>)| {
            let entity = entity.clone();
            move |_: &gpui::ClickEvent, window: &mut Window, cx: &mut App| {
                // Gone with the detail: nothing to do.
                entity.update(cx, |this, cx| run(this, window, cx)).ok();
            }
        };
        let sending = match self.phase {
            Phase::Sending(intent) => Some(intent),
            _ => None,
        };
        let mut row = div().flex().flex_wrap().items_center().gap_2();
        if let Some(conflicts) = &self.conflicts {
            row = row.child(resolve_button(conflicts, cx));
        }
        let method_select = |row: gpui::Div| {
            if offer.methods.len() < 2 || offer.route == Some(MergeRoute::Queue) {
                return row;
            }
            let methods = offer.methods.clone();
            let selected = self
                .method
                .and_then(|method| methods.iter().position(|known| *known == method));
            let entity = cx.entity().downgrade();
            let select = methods
                .iter()
                .fold(Select::new("pull-merge-method"), |select, method| {
                    select.option(method_label(*method))
                })
                .selected(selected)
                .disabled(sending.is_some())
                .on_select(move |index, _, cx| {
                    if let Some(method) = methods.get(index).copied() {
                        entity
                            .update(cx, |this, cx| this.choose_method(method, cx))
                            .ok();
                    }
                });
            row.child(select)
        };
        if let Some(method) = self.method.filter(|_| offer.route.is_some()) {
            row = method_select(row);
            // A merge in flight is its own element ("Merging…"), drawn from the click on.
            let (id, label) = match sending {
                Some(Intent::Merge) => ("pull-merge-merging", "Merging…"),
                _ => ("pull-merge-button", merge_label(method, offer.route)),
            };
            row = row.child(
                Button::new(id, label)
                    .primary()
                    .loading(sending == Some(Intent::Merge))
                    .disabled(sending.is_some())
                    .on_click(on(|this, window, cx| {
                        this.confirm(Intent::Merge, window, cx);
                    })),
            );
        }
        if offer.enable_auto_merge {
            let label = if sending == Some(Intent::AutoMerge) {
                "Enabling auto-merge…"
            } else {
                "Enable auto-merge"
            };
            row = row.child(
                Button::new("pull-merge-auto", label)
                    .primary()
                    .loading(sending == Some(Intent::AutoMerge))
                    .disabled(sending.is_some())
                    .on_click(on(|this, window, cx| {
                        this.confirm(Intent::AutoMerge, window, cx);
                    })),
            );
        }
        if offer.bypass && offer.route.is_none() {
            if !offer.enable_auto_merge {
                row = method_select(row);
            }
            let (id, label) = if sending == Some(Intent::Bypass) {
                ("pull-merge-merging", "Merging…")
            } else {
                (
                    "pull-merge-bypass",
                    "Merge without waiting for requirements",
                )
            };
            row = row.child(
                Button::new(id, label)
                    .danger()
                    .loading(sending == Some(Intent::Bypass))
                    .disabled(sending.is_some())
                    .on_click(on(|this, window, cx| {
                        this.confirm(Intent::Bypass, window, cx);
                    })),
            );
        }
        if offer.disable_auto_merge {
            row = row.child(
                Button::new("pull-merge-auto-off", "Disable auto-merge").on_click(on(
                    |this, _, cx| this.write(PullChange::DisableAutoMerge, cx),
                )),
            );
        }
        if offer.update_branch {
            row = row.child(
                Button::new("pull-merge-update", "Update branch").on_click(on(|this, _, cx| {
                    this.write(PullChange::UpdateBranch { rebase: false }, cx);
                })),
            );
            if offer.update_by_rebase {
                row = row.child(
                    Button::new("pull-merge-update-rebase", "Update with rebase")
                        .ghost()
                        .on_click(on(|this, _, cx| {
                            this.write(PullChange::UpdateBranch { rebase: true }, cx);
                        })),
                );
            }
        }
        if offer.delete_branch {
            row = row.child(
                Button::new("pull-merge-delete-branch", "Delete branch")
                    .on_click(on(|this, _, cx| this.write(PullChange::DeleteBranch, cx))),
            );
        }
        if offer.restore_branch {
            row = row.child(
                Button::new("pull-merge-restore-branch", "Restore branch")
                    .on_click(on(|this, _, cx| this.write(PullChange::RestoreBranch, cx))),
            );
        }
        if offer.revert {
            row = row.child(
                Button::new("pull-merge-revert", "Revert")
                    .ghost()
                    .loading(self.reverting.is_some())
                    .disabled(self.reverting.is_some())
                    .on_click(on(Self::confirm_revert)),
            );
        }
        row.into_any_element()
    }

    fn render_confirm(
        &self,
        intent: Intent,
        status: &MergeStatus,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors;
        let typography = cx.theme().typography.clone();
        let entity = cx.entity().downgrade();
        let method = self.method.unwrap_or(MergeMethod::Merge);
        let confirm_label = match intent {
            Intent::Merge => format!("Confirm: {}", merge_label(method, status.offer.route)),
            Intent::Bypass => format!("Confirm: {} without waiting", method_label(method)),
            Intent::AutoMerge => format!("Confirm auto-merge: {}", method_label(method)),
        };
        let label = |text: &'static str| {
            div()
                .type_style(typography.sm())
                .text_color(colors.text_secondary)
                .child(text)
        };
        let send = entity.clone();
        let cancel = entity.clone();
        let toggle = entity;
        let deletes = self.offers_delete_after(intent);
        let read = self.is_group_read(cx);
        let unread = !read && self.sync.read(cx).problem().is_some();
        let queued = intent == Intent::Merge && status.offer.route == Some(MergeRoute::Queue);
        div()
            .flex()
            .flex_col()
            .gap_2()
            .when(self.is_group(), |form| {
                form.child(
                    div()
                        .debug_selector(|| "pull-merge-group".into())
                        .type_style(typography.sm())
                        .text_color(colors.text_primary)
                        .child(self.group.words(self.number, queued)),
                )
                .when(!queued && method != MergeMethod::Rebase, |form| {
                    form.child(label("GitHub writes the commit message of each one."))
                })
            })
            .when(unread, |form| {
                form.child(
                    div()
                        .debug_selector(|| "pull-merge-group-unread".into())
                        .type_style(typography.sm())
                        .text_color(colors.danger)
                        .child(STACK_UNREAD),
                )
            })
            .when(self.edits_message(intent), |form| {
                form.child(label("Commit title"))
                    .child(
                        div()
                            .debug_selector(|| "pull-merge-title".into())
                            .child(self.title.clone()),
                    )
                    .child(label("Commit message"))
                    .child(
                        div()
                            .debug_selector(|| "pull-merge-message".into())
                            .child(self.message.clone()),
                    )
            })
            .when(deletes, |form| {
                form.child(
                    div()
                        .debug_selector(|| "pull-merge-delete-after".into())
                        .child(
                            Checkbox::new(
                                "pull-merge-delete-after",
                                if self.delete_after {
                                    CheckState::Checked
                                } else {
                                    CheckState::Unchecked
                                },
                            )
                            .label("Delete the branch after merging")
                            .on_change(move |state, _, cx| {
                                toggle
                                    .update(cx, |this, cx| {
                                        this.delete_after = state == CheckState::Checked;
                                        cx.notify();
                                    })
                                    .ok();
                            }),
                        ),
                )
            })
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        Button::new("pull-merge-confirm", confirm_label)
                            .primary()
                            .when(intent == Intent::Bypass, Button::danger)
                            .loading(!read && !unread)
                            .disabled(!read)
                            .on_click(move |_, _, cx| {
                                send.update(cx, MergeBox::send).ok();
                            }),
                    )
                    .child(Button::new("pull-merge-cancel", "Cancel").ghost().on_click(
                        move |_, _, cx| {
                            cancel.update(cx, MergeBox::cancel).ok();
                        },
                    )),
            )
            .into_any_element()
    }
}

/// "Resolve conflicts" while the pull request conflicts with its base: busy while the merge
/// is prepared, and the push once the resolution is concluded here.
fn resolve_button(conflicts: &ConflictedPull, cx: &App) -> Button {
    if Resolutions::is_ready_to_push(conflicts.url(), cx) {
        let url = conflicts.url().to_owned();
        return Button::new("pull-merge-push-resolution", PUSH_ACTION)
            .on_click(move |_, _, cx| Resolutions::push(&url, cx));
    }
    let preparing = Resolutions::is_preparing(conflicts.url(), cx);
    let conflicts = conflicts.clone();
    Button::new("pull-merge-resolve-conflicts", "Resolve conflicts")
        .loading(preparing)
        .disabled(preparing)
        .on_click(move |_, _, cx| resolve::resolve(&conflicts, cx))
}
