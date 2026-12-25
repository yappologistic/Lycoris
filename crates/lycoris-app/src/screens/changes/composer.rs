//! The commit composer at the bottom of the file column.
//!
//! - **Fields**: a summary line with a length hint (muted past 50 characters, `warning` past
//!   72) and a description that grows from three to eight lines. Enter in the summary moves
//!   to the description. Each repository keeps its own draft while another one is active.
//! - **Template**: `commit.template` fills an empty description (comment lines left out:
//!   the commit keeps `#` lines, so they would end up in the message).
//! - **Co-authors**: a popover searches the authors of the current branch's history and
//!   accepts `Name <email>`; the chosen ones show as avatars beside the button and become
//!   `Co-authored-by` trailers. A line break in a name or email is refused inline, typed or
//!   pasted (see [`super::co_authors`]), and every co-author is checked again right before
//!   committing.
//! - **Amend**: the checkbox loads the last commit's message (the draft comes back when it
//!   is unchecked), the button turns into "Amend last commit", and a `warning` line says when
//!   the commit is already on the upstream. The amend replaces only the commit whose message
//!   was loaded: when another commit was made since, it is refused in a sentence.
//! - **Messages set aside**: Amend, "Undo last commit", a squash merge and recall put another
//!   message into the fields. What was typed there is kept, not replaced: it comes back when
//!   Amend is unchecked, after the next commit, or at once with "Switch to it" on the line
//!   that says a message is kept.
//! - **Options** (the more menu): Bypass hooks, Add Signed-off-by, Allow empty commit.
//! - **Notes** above the summary ([`super::notes`]): what GitHub will make of the commit
//!   (a protected branch, an unlinked email, an unknown co-author, an unverified signature, a
//!   file too large), worst first. Only a blocking note disables the button.
//! - **Large files**: every status refresh, the staged files are measured off the UI
//!   thread (latest wins). A file over GitHub's 100 MB limit that is not in LFS is a note
//!   with "Track with LFS" and "Unstage", blocking when the repository has a
//!   GitHub remote (the push would be refused) and only warning otherwise; one over 50 MB a
//!   warning. A commit
//!   asked for while the measuring runs waits for it, so it never slips past the guard.
//! - **Commit button**: `Commit N files to <branch>`, disabled with the reason as its tooltip
//!   ("Nothing staged", "Write a summary", a blocking note); a lock icon when commits are
//!   signed. On a
//!   detached `HEAD` it says so, with a warning line that offers to create a branch.
//! - **Filtered files**: when the list's filter hides staged files, the label counts them
//!   ("(2 hidden by filter)") and the first commit asks once, inline, whether to commit them
//!   too; Ctrl+Enter again or "Commit all" goes ahead. The setting
//!   `behaviour.ask_before_committing_hidden` turns the question off.
//! - **Committing** is a job on the repository's queue, recorded for undo. A rejecting hook,
//!   failing signing or an empty index shows inline under the button with Details (git's
//!   output); nothing is committed and the draft stays. The fields stay editable meanwhile:
//!   success clears what was committed, keeps what was typed since, and emits
//!   [`ComposerEvent::Committed`]; there is no toast.
//! - **Bound to its repository**: a commit belongs to the repository it started in. When the
//!   user switches repositories before it ends, its result updates that repository's saved
//!   state (its draft cleared and its Undo row kept, or its problem kept, for when it comes
//!   back) and never the fields on screen; the event names the repository, so Commit and
//!   Push pushes the one that committed. Loading a message for recall is dropped on a
//!   switch; one for Amend is dropped too, and read again when the repository returns
//!   with Amend still checked.
//! - **Undo row**: after a commit, `Committed <sha>` with Undo under the button,
//!   until `HEAD` moves elsewhere, kept per repository across switches; Undo dispatches
//!   [`UndoLastCommit`].
//! - **Recall** (Alt+↑ in an empty summary): the last commit's message, then older ones on
//!   each press.
//!
//! Bypass hooks and Allow empty commit last for one commit; Add Signed-off-by stays on for
//! the repository.
//!
//! **Crash-surviving drafts**: what the user types (summary, description, co-authors, Amend)
//! is also kept in the [`DraftStore`](lycoris_state::DraftStore) under the repository, written
//! once typing stops, so it comes back after a crash or a kill, not only after a switch. A
//! successful commit clears it at once. A description that is only the template is not a
//! draft.

use std::collections::HashMap;
use std::sync::Arc;

use bstr::ByteSlice as _;
use gpui::{
    AnyElement, App, AppContext as _, ClickEvent, Context, Entity, EventEmitter, FocusHandle,
    Focusable, InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, WeakEntity, Window, div,
    prelude::FluentBuilder as _,
};
use lycoris_assets::IconName;
use lycoris_git::{
    CaptureScope, Change, CoAuthor, CommitOutcome, CommitRequest, ConfigScope, GitError, LargeFile,
    LargeFileVerdict, LfsTrackOutcome, LogPage, LogQuery, LogScope, Oid, OpKind, Operation,
    SigningKey, Status,
};
use lycoris_state::{
    CommitDraft, CommitMessage, Draft as KeptDraft, DraftKey, DraftStoreEvent, Job, JobError,
    JobOutcome, RepositoryModel, SyncEvent,
};
use lycoris_store::RepoId;
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::{
    Avatar, AvatarSize, Button, ButtonSize, CheckState, Checkbox, Icon, IconButton, IconButtonSize,
    ListRow, Menu, MenuEntry, PopoverAnchor, PopoverPlacement, PopoverSurface, StyledExt as _,
    TextArea, TextAreaEvent, TextInput, TextInputEvent, text_actions,
};

use super::actions::{Commit, CommitAndPush, RecallMessage, UndoLastCommit};
use super::co_authors::{self, CoAuthorError};
use super::completion::{self as message_completion, MessageCompletion, MessageField};
use super::message::{self, Draft};
use super::notes::{self, CommitNote, CommitNotes, NoteAction, NoteLevel, NoteSource};
use super::staging;
use crate::AppState;
use crate::conversation::{
    AcceptCompletion, DismissCompletion, NextCompletion, PreviousCompletion,
};
use crate::diff_pane::shortcut_text;
use crate::fuzzy;

/// Summary length past which the counter shows (GitHub truncates titles around here).
const SUMMARY_SOFT_LIMIT: usize = 50;
/// Summary length past which the counter turns `warning`.
const SUMMARY_HARD_LIMIT: usize = 72;
/// How many commits of the current branch the co-author suggestions and recall look at.
const HISTORY_DEPTH: usize = 500;
/// How many suggestions the co-author popover lists.
const SUGGESTIONS_SHOWN: usize = 6;
/// Why an amend was not made: the last commit is no longer the one whose message Amend loaded.
const AMEND_TARGET_MOVED: &str = "The last commit changed after Amend was turned on, so the \
    message shown belongs to an older commit. Nothing was amended; turn Amend off and on again \
    to amend the new last commit.";

/// Why a commit asked for on `onto` is not made with `head` checked out: a checkout asked for
/// before it came first. `past_hook`, for a commit without the hook that refused it, nothing
/// may have been committed since either.
fn elsewhere(onto: &Place, head: &lycoris_git::Head, past_hook: bool) -> Option<String> {
    let name = |branch: Option<&str>| branch.unwrap_or("a detached HEAD").to_owned();
    let now = head
        .branch_name()
        .map(|branch| branch.to_str_lossy().into_owned());
    if onto.branch.as_deref() != now.as_deref() {
        return Some(format!(
            "Nothing was committed: it was meant for {}, but {} is checked out now.",
            name(onto.branch.as_deref()),
            name(now.as_deref()),
        ));
    }
    (past_hook && onto.head != head.oid()).then(|| {
        format!(
            "Nothing was committed: {} has changed since the hook refused it. Commit again.",
            name(now.as_deref()),
        )
    })
}

/// Shown when its repository comes back: another one was opened while a commit waited for the
/// size of the staged files.
const COMMIT_DROPPED: &str = "Nothing was committed: another repository was opened while the \
    staged files were being checked. Commit again.";

/// What the composer needs to know about the repository; the screen sets it from the
/// snapshot with [`Composer::set_context`].
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct CommitContext {
    /// The active repository.
    pub(crate) repo: Option<RepoId>,
    /// Files with a staged change.
    pub(crate) staged: usize,
    /// Of those, the ones the list's filter hides.
    pub(crate) hidden_staged: usize,
    /// The branch commits go to; `None` when `HEAD` is detached.
    pub(crate) branch: Option<SharedString>,
    /// `HEAD` points at a commit, not a branch: new commits would be on no branch.
    pub(crate) detached: bool,
    /// The commit `HEAD` points at; `None` on an unborn branch.
    pub(crate) head: Option<Oid>,
    /// The remote of the upstream when `HEAD` is already on it (amending then needs a force
    /// push).
    pub(crate) pushed_to: Option<SharedString>,
    /// Why git would refuse to amend right now, if it would.
    pub(crate) amend_blocked: Option<AmendBlock>,
}

/// An operation in progress during which amending is refused: git refuses `commit --amend`
/// itself during a merge and a stopped cherry-pick, and would amend the wrong commit during
/// a stopped revert or a rebase stopped on conflicts. There `HEAD` is still the commit below
/// the one being made, so the amend would fold the revert, or the commit being rebased,
/// into it without a word.
///
/// A rebase stopped at an `edit` step is deliberately not here: amending the commit it
/// stopped at is what the stop is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AmendBlock {
    /// A merge waits for its commit ("You are in the middle of a merge -- cannot amend").
    Merge,
    /// A cherry-pick stopped on a commit that waits to be made ("You are in the middle of a
    /// cherry-pick -- cannot amend").
    CherryPick,
    /// A rebase stopped on conflicts whose commit is not made yet
    /// ([`Operation::Rebase::awaits_commit`]).
    Rebase,
    /// A revert stopped on a commit that waits to be made.
    Revert,
}

impl AmendBlock {
    /// The block `operation` puts on amending, if any.
    pub(crate) fn of(operation: &Operation) -> Option<Self> {
        match operation {
            Operation::Merge { .. } => Some(Self::Merge),
            // Without a commit being picked (the sequence is between two picks) git amends.
            Operation::CherryPick { oid: Some(_), .. } => Some(Self::CherryPick),
            Operation::Rebase {
                awaits_commit: true,
                ..
            } => Some(Self::Rebase),
            Operation::Revert { oid: Some(_), .. } => Some(Self::Revert),
            Operation::None
            | Operation::CherryPick { oid: None, .. }
            | Operation::Rebase {
                awaits_commit: false,
                ..
            }
            | Operation::Revert { oid: None, .. }
            | Operation::Bisect
            | Operation::ApplyMailbox => None,
        }
    }

    /// The reason in a sentence, for the checkbox's tooltip and the command's notice.
    pub(crate) fn reason(self) -> &'static str {
        match self {
            Self::Merge => "Finish or abort the merge before amending",
            Self::CherryPick => "Finish or abort the cherry-pick before amending",
            Self::Rebase => "Continue or abort the rebase before amending",
            Self::Revert => "Finish or abort the revert before amending",
        }
    }
}

/// What a commit asks git to do besides committing (the more menu).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent switches, one per menu entry"
)]
struct Options {
    no_verify: bool,
    signoff: bool,
    allow_empty: bool,
    /// The last commit is replaced instead of a new one added.
    amend: bool,
}

/// How commits are signed, for the lock icon's tooltip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Signing {
    Ssh,
    Gpg,
    X509,
}

impl Signing {
    /// From `commit.gpgSign` and `gpg.format`.
    fn from_config(sign: bool, format: Option<&str>) -> Option<Signing> {
        sign.then(|| match format.map(str::to_ascii_lowercase).as_deref() {
            Some("ssh") => Signing::Ssh,
            Some("x509") => Signing::X509,
            _ => Signing::Gpg,
        })
    }

    fn tooltip(self) -> &'static str {
        match self {
            Signing::Ssh => "Signed with SSH key",
            Signing::Gpg => "Signed with GPG key",
            Signing::X509 => "Signed with X.509 certificate",
        }
    }
}

/// What a problem line offers besides Details.
#[derive(Clone, Debug, PartialEq, Eq)]
enum ProblemAction {
    /// A hook rejected the commit: commit again without hooks.
    CommitWithoutHooks {
        /// Push after committing (Ctrl+Shift+Enter started it).
        push: bool,
        /// Where the refused commit was to go. The offer ends when something else is
        /// checked out.
        onto: Place,
    },
    /// The filter hides staged files: commit them too.
    CommitAll {
        /// Push after committing (Ctrl+Shift+Enter started it).
        push: bool,
    },
}

impl ProblemAction {
    /// The button's id and label.
    fn button(&self) -> (&'static str, String) {
        match self {
            ProblemAction::CommitWithoutHooks { push: false, .. } => {
                ("commit-without-hooks", "Commit without hooks".to_owned())
            }
            ProblemAction::CommitWithoutHooks { push: true, onto } => {
                let label = match &onto.branch {
                    Some(branch) => {
                        let branch = crate::sync::shortened(branch);
                        format!("Commit without hooks, then push {branch}")
                    }
                    None => "Commit without hooks, then push".to_owned(),
                };
                ("commit-without-hooks", label)
            }
            ProblemAction::CommitAll { .. } => ("commit-all", "Commit all".to_owned()),
        }
    }
}

/// What a commit is put on: the branch checked out and its last commit.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Place {
    branch: Option<SharedString>,
    head: Option<Oid>,
}

impl Place {
    fn of(context: &CommitContext) -> Place {
        Place {
            branch: context.branch.clone(),
            head: context.head,
        }
    }
}

/// Why the last commit attempt made no commit, shown under the button.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Problem {
    title: SharedString,
    /// A question to answer rather than a failure: drawn in `warning`, not `danger`.
    warning: bool,
    action: Option<ProblemAction>,
    /// git's or the hook's output, behind Details.
    output: SharedString,
    details_open: bool,
}

impl Problem {
    /// A failure with git's `output` behind Details.
    fn failed(title: impl Into<SharedString>, output: impl Into<SharedString>) -> Problem {
        Problem {
            title: title.into(),
            warning: false,
            action: None,
            output: output.into(),
            details_open: false,
        }
    }
}

/// What the repository says about committing, read once per repository.
#[derive(Clone, Debug, Default)]
struct RepoFacts {
    /// `commit.template`'s content, comment lines removed.
    template: Option<String>,
    signing: Option<Signing>,
    /// `user.name` and `user.email`: the committer, never suggested.
    committer: (Option<String>, Option<String>),
    /// People who wrote the current branch's history, newest first.
    authors: Vec<CoAuthor>,
    /// What the co-author field suggests: `authors`, then the collaborators
    /// (`co_authors::merge`).
    suggestions: Vec<CoAuthor>,
    /// The current branch's commits, newest first, for recall.
    history: Vec<Oid>,
    /// The key commits are signed with, read only when they are signed.
    signing_key: Option<SigningKey>,
}

/// What the composer tells the screen.
#[derive(Clone, Debug)]
pub(crate) enum ComposerEvent {
    /// A commit was made in `model`'s repository, which may no longer be the active one;
    /// `push` when the user asked to push it right after, `typing` when the fields on screen
    /// hold text typed while it ran.
    Committed {
        push: bool,
        typing: bool,
        model: Entity<RepositoryModel>,
    },
}

/// A repository's composer while another one is active.
#[derive(Clone, Debug, Default)]
struct SavedDraft {
    draft: Draft,
    options: Options,
    /// `Composer::set_aside`.
    set_aside: Vec<Draft>,
    /// `Composer::undone`.
    undone: Option<(Oid, Draft)>,
    /// The commit whose message Amend loaded (`Composer::amend_of`).
    amend_of: Option<Oid>,
    /// How many hidden staged files the user agreed to commit there.
    confirmed_hidden: Option<usize>,
    /// Why its last commit made no commit, also when that commit ended after the switch.
    problem: Option<Problem>,
    /// The commit its composer made last, for the Undo row, also when that commit ended
    /// after the switch; dropped on return if it is no longer `HEAD`.
    committed: Option<Oid>,
    /// Amend was checked and the last commit's message had not loaded yet when it was left:
    /// the message is read again on return.
    amend_pending: bool,
}

/// `repo`'s draft as the draft store kept it (after a crash or a restart); co-authors that no
/// longer parse are left out.
fn stored_draft(repo: Option<RepoId>, cx: &App) -> SavedDraft {
    let kept = repo
        .zip(cx.try_global::<AppState>())
        .and_then(
            |(repo, state)| match state.drafts.read(cx).get(&DraftKey::Commit(repo)) {
                Some(KeptDraft::Commit(kept)) => Some(kept.clone()),
                _ => None,
            },
        );
    let Some(kept) = kept else {
        return SavedDraft::default();
    };
    let fields = |kept: CommitMessage| Draft {
        summary: kept.summary,
        description: kept.description,
        co_authors: kept
            .co_authors
            .iter()
            .filter_map(|text| co_authors::parse(text).ok())
            .collect(),
    };
    SavedDraft {
        draft: fields(CommitMessage {
            summary: kept.summary,
            description: kept.description,
            co_authors: kept.co_authors,
        }),
        set_aside: kept.set_aside.into_iter().map(fields).collect(),
        options: Options {
            amend: kept.amend,
            ..Options::default()
        },
        amend_of: kept.amend_of.and_then(|oid| oid.parse().ok()),
        ..SavedDraft::default()
    }
}

/// A commit running.
struct Committing {
    /// The fields it was made from. A field edited since so that it no longer starts with what
    /// was sent is empty here: all of it was typed since ([`Draft::without`]).
    sent: Draft,
    _work: Task<()>,
}

/// The composer view.
pub(crate) struct Composer {
    focus_handle: FocusHandle,
    summary: Entity<TextInput>,
    description: Entity<TextArea>,
    co_author_field: Entity<TextInput>,
    co_authors: Vec<CoAuthor>,
    co_authors_open: bool,
    /// The co-author field shows why its text was refused.
    co_author_error: bool,
    options: Options,
    options_menu: Option<Entity<Menu>>,
    context: CommitContext,
    model: Option<WeakEntity<RepositoryModel>>,
    /// Drafts of the repositories that are not active.
    drafts: HashMap<RepoId, SavedDraft>,
    /// Messages that made room for the one in the fields, the last one to come back first
    /// (module docs). Checking Amend always puts one here, an empty one too, which unchecking
    /// it takes back.
    set_aside: Vec<Draft>,
    /// The commit "Undo last commit" took back and its message as it went into the fields:
    /// when that commit returns (the undo undone), a message set aside for it does too.
    undone: Option<(Oid, Draft)>,
    /// The commit whose message Amend loaded: the only commit the amend may replace, so a
    /// commit made since (in a terminal, by a queued job) never gets this message. `None`
    /// while Amend is unchecked, and for a draft an older version kept across a restart,
    /// which amends `HEAD` as the repository was last read.
    amend_of: Option<Oid>,
    facts: RepoFacts,
    facts_task: Option<Task<()>>,
    /// The GitHub repository's collaborators, for suggestions; empty without GitHub.
    collaborators: Vec<CoAuthor>,
    collaborators_task: Option<Task<()>>,
    problem: Option<Problem>,
    /// The commits running, by the repository each started in.
    committing: HashMap<RepoId, Committing>,
    /// The commit an Alt+↑ loaded last (index into `facts.history`).
    recalled: Option<usize>,
    recall_task: Option<Task<()>>,
    amend_task: Option<Task<()>>,
    /// The commit this composer just made, for the Undo row.
    committed: Option<Oid>,
    /// How many hidden staged files the user agreed to commit (asked once).
    confirmed_hidden: Option<usize>,
    /// The notes of the repository on screen, set by the checks that run off-thread.
    notes: CommitNotes,
    /// Whether the notes past the stack's ceiling are unfolded ([`notes::fold`]); folded
    /// again when another repository comes on screen.
    notes_fold: notes::Fold,
    /// Waits for idle, then asks GitHub about the bound account's identity (once per run),
    /// with the account it is for.
    identity_task: Option<(lycoris_store::AccountKey, Task<()>)>,
    /// Sets the commit address "Use <address>" offered.
    address_task: Option<Task<()>>,
    /// The status whose staged files were measured last, by identity, and whether
    /// the repository had a GitHub remote then (only GitHub's refusal blocks a commit).
    measured: Option<(Arc<Status>, bool)>,
    /// Measures the staged files of `measured`; `None` once done.
    large_files_task: Option<Task<()>>,
    /// Woken when the measuring in flight ends: a commit asked for meanwhile waits on it.
    measured_waiters: Vec<futures::channel::oneshot::Sender<()>>,
    /// A commit waiting for the measuring to end.
    commit_waiting: Option<Task<()>>,
    /// "Track with LFS" or "Unstage" running.
    large_files_job: Option<Task<()>>,
    /// `#`, `@` and `:` completion in the summary and the description.
    completion: MessageCompletion,
    /// Waits for idle after a sign-in, then reads the collaborators the repository lacked.
    collaborators_idle: Option<Task<()>>,
    /// Whether the commit box has been used this run: the message focused or edited, or a
    /// co-author chosen. GitHub is asked about the account and the collaborators only from
    /// then on, so visiting Changes costs no request.
    engaged: bool,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ComposerEvent> for Composer {}

impl Composer {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let summary = cx.new(|cx| TextInput::new(window, cx).placeholder("Summary"));
        let description = cx.new(|cx| TextArea::new(cx).placeholder("Description").rows(3, 8));
        let co_author_field =
            cx.new(|cx| TextInput::new(window, cx).placeholder("Search or type Name <email>"));
        let mut subscriptions = vec![
            cx.subscribe_in(&summary, window, Self::on_summary_event),
            cx.subscribe(&description, |this, _, event: &TextAreaEvent, cx| {
                // Ctrl+Enter also reaches the `changes::Commit` binding of the editor context,
                // which commits; the field's own confirmation would commit twice.
                if *event == TextAreaEvent::Changed {
                    this.edited(cx);
                    this.update_completion(MessageField::Description, cx);
                }
            }),
            cx.subscribe_in(&co_author_field, window, Self::on_co_author_event),
        ];
        // The attribution and signing notes are drawn from what GitHub said about the account.
        if let Some(identities) = crate::identity::model(cx) {
            subscriptions.push(cx.observe(&identities, |_, _, cx| cx.notify()));
        }
        // The account a repository is bound to can appear after the repository (a sign-in, the
        // sync target read): its identity is asked for then.
        if let Some(state) = cx.try_global::<AppState>() {
            let (session, sync) = (state.session.clone(), state.sync.clone());
            subscriptions.push(cx.observe(&session, |this, _, cx| {
                this.load_identity_at_idle(cx);
                this.load_missing_github_lists(cx);
            }));
            subscriptions.push(cx.observe(&sync, |this, _, cx| this.load_identity_at_idle(cx)));
            // Pointing sync at the repository's GitHub remote only emits an event.
            subscriptions.push(cx.subscribe(&sync, |this, _, _: &SyncEvent, cx| {
                this.load_identity_at_idle(cx);
            }));
        }
        // Drafts kept before a crash arrive once the store has read them.
        if let Some(state) = cx.try_global::<AppState>() {
            let drafts = state.drafts.clone();
            subscriptions.push(cx.subscribe(&drafts, |this, _, event, cx| match event {
                DraftStoreEvent::Loaded => this.fill_from_store(cx),
            }));
        }
        Composer {
            focus_handle: cx.focus_handle(),
            summary,
            description,
            co_author_field,
            co_authors: Vec::new(),
            co_authors_open: false,
            co_author_error: false,
            options: Options::default(),
            options_menu: None,
            context: CommitContext::default(),
            model: None,
            drafts: HashMap::new(),
            set_aside: Vec::new(),
            undone: None,
            amend_of: None,
            facts: RepoFacts::default(),
            facts_task: None,
            collaborators: Vec::new(),
            collaborators_task: None,
            problem: None,
            committing: HashMap::new(),
            recalled: None,
            recall_task: None,
            amend_task: None,
            committed: None,
            confirmed_hidden: None,
            notes: CommitNotes::default(),
            notes_fold: notes::Fold::Folded,
            identity_task: None,
            address_task: None,
            measured: None,
            large_files_task: None,
            measured_waiters: Vec::new(),
            commit_waiting: None,
            large_files_job: None,
            completion: MessageCompletion::default(),
            collaborators_idle: None,
            engaged: false,
            _subscriptions: subscriptions,
        }
    }

    /// The summary field, which Ctrl+G focuses.
    pub(crate) fn summary_focus(&self, cx: &App) -> FocusHandle {
        self.summary.focus_handle(cx)
    }

    /// Updates what the composer knows about the repository. Switching repositories keeps
    /// the old draft for when it comes back and reads the new one's template, signing and
    /// history.
    pub(crate) fn set_context(
        &mut self,
        context: CommitContext,
        model: Option<&Entity<RepositoryModel>>,
        cx: &mut Context<'_, Self>,
    ) {
        if context == self.context {
            return;
        }
        let repo_changed = context.repo != self.context.repo;
        let head_changed = context.head != self.context.head;
        let mut reload_amend = false;
        if repo_changed {
            // A commit waiting for the size check was asked of the repository just left: it
            // must not run in the one coming on screen.
            self.measured_waiters.clear();
            if self.commit_waiting.take().is_some() {
                self.problem = Some(Problem {
                    warning: true,
                    ..Problem::failed(COMMIT_DROPPED, SharedString::default())
                });
            }
            if let Some(old) = self.context.repo {
                let saved = SavedDraft {
                    draft: self.draft(cx),
                    options: self.options,
                    set_aside: std::mem::take(&mut self.set_aside),
                    undone: self.undone.take(),
                    amend_of: self.amend_of.take(),
                    confirmed_hidden: self.confirmed_hidden.take(),
                    problem: self.problem.take(),
                    committed: self.committed.take(),
                    amend_pending: self.amend_task.take().is_some(),
                };
                self.drafts.insert(old, saved);
            }
            let saved = context
                .repo
                .and_then(|repo| self.drafts.remove(&repo))
                .unwrap_or_else(|| stored_draft(context.repo, cx));
            self.options = saved.options;
            self.set_aside = saved.set_aside;
            self.undone = saved.undone;
            self.amend_of = saved.amend_of;
            self.confirmed_hidden = saved.confirmed_hidden;
            self.problem = saved.problem;
            self.committed = saved.committed;
            reload_amend = saved.amend_pending;
            self.recalled = None;
            // A message still loading belongs to the repository just left.
            self.amend_task = None;
            self.recall_task = None;
            self.facts = RepoFacts::default();
            // Notes are about the repository they were read for.
            self.notes.clear();
            self.notes_fold = notes::Fold::Folded;
            self.set_draft(&saved.draft, cx);
        }
        // Amend makes no sense without a commit to replace.
        if context.head.is_none() && self.options.amend {
            self.options.amend = false;
            self.amend_of = None;
            // What Amend put aside; the text of the commit that is gone stays in the fields.
            if self.set_aside.last().is_some_and(Draft::is_empty) {
                self.set_aside.pop();
            }
        }
        // The question about hidden files is about the count it named.
        if context.hidden_staged != self.context.hidden_staged
            && self.problem.as_ref().is_some_and(|problem| {
                matches!(problem.action, Some(ProblemAction::CommitAll { .. }))
            })
        {
            self.problem = None;
        }
        // So is the way past a hook about the branch and the commit the refused commit was for:
        // anywhere else it would commit, and push, what was never meant to go there.
        if let Some(Problem {
            action: Some(ProblemAction::CommitWithoutHooks { onto, .. }),
            ..
        }) = &self.problem
            && *onto != Place::of(&context)
        {
            self.problem = None;
        }
        // The Undo row is about the commit just made, while it is still `HEAD`.
        if self.committed.is_some() && self.committed != context.head {
            self.committed = None;
        }
        self.context = context;
        self.model = model.map(Entity::downgrade);
        // Amend ticked before a merge or cherry-pick stopped: git would refuse the commit, so
        // the box unticks and the message written before it comes back.
        if self.context.amend_blocked.is_some() && self.options.amend {
            self.set_amend(false, cx);
        }
        if head_changed && !repo_changed {
            self.follow_undone(cx);
        }
        if let (true, true, Some(head)) = (reload_amend, self.options.amend, self.context.head) {
            self.load_amend_message(head, cx);
        }
        if repo_changed || head_changed {
            self.load_facts(model, repo_changed, cx);
        }
        self.load_identity_at_idle(cx);
        cx.notify();
    }

    /// Marks the commit box as used (the message focused, or the co-author picker opened)
    /// and starts what waited for it: the account checks and the collaborators, at idle.
    fn engage(&mut self, cx: &mut Context<'_, Self>) {
        if self.engaged {
            return;
        }
        self.engaged = true;
        self.load_identity_at_idle(cx);
        self.load_missing_github_lists(cx);
    }

    /// Starts the once-per-run identity reads of the bound account at idle; nothing when no account
    /// is bound or they already ran.
    fn load_identity_at_idle(&mut self, cx: &mut Context<'_, Self>) {
        if !self.engaged {
            return;
        }
        let Some(bound) = crate::identity::bound_account(cx) else {
            return;
        };
        if self
            .identity_task
            .as_ref()
            .is_some_and(|(account, _)| *account == bound.key)
        {
            return;
        }
        let account = bound.key.clone();
        self.identity_task =
            crate::identity::load_at_idle(bound.key, cx).map(|task| (account, task));
    }

    /// Reads the template, signing configuration and history of the active repository. The
    /// template only goes into an empty draft, and only when the repository changed.
    fn load_facts(
        &mut self,
        model: Option<&Entity<RepositoryModel>>,
        fill_template: bool,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(model) = model else {
            self.facts_task = None;
            return;
        };
        let Some(repository) = model.read(cx).repository().cloned() else {
            self.facts_task = None;
            return;
        };
        // The collaborators are a GitHub request: only for a commit box in use. Until then
        // `engage` asks for them at idle.
        if self.engaged {
            self.load_collaborators(model, cx);
        } else {
            self.collaborators.clear();
            self.collaborators_task = None;
        }
        self.completion
            .load_references(model, cx, |this: &mut Self| &mut this.completion);
        let log = (self.context.head.is_some()).then(|| {
            model.update(cx, |model, cx| {
                model.log(
                    LogQuery {
                        scope: LogScope::Head,
                        offset: 0,
                        limit: HISTORY_DEPTH,
                    },
                    cx,
                )
            })
        });
        let config = cx.background_spawn(async move {
            let value = |key: &str| repository.config_value(key).ok().flatten();
            let template = read_template(&repository);
            let signing = Signing::from_config(
                repository.config_flag("commit.gpgSign").unwrap_or(false),
                value("gpg.format").as_deref(),
            );
            let signing_key = signing
                .is_some()
                .then(|| repository.signing_key().ok().flatten())
                .flatten();
            (
                template,
                (signing, signing_key),
                value("user.name"),
                value("user.email"),
            )
        });
        self.facts_task = Some(cx.spawn(async move |this, cx| {
            let (template, signing, name, email) = config.await;
            let page = match log {
                Some(log) => log.await.ok(),
                None => None,
            };
            this.update(cx, |this, cx| {
                this.apply_facts(
                    template,
                    signing,
                    (name, email),
                    page.as_deref(),
                    fill_template,
                    cx,
                );
            })
            .ok();
        }));
    }

    fn apply_facts(
        &mut self,
        template: Option<String>,
        (signing, signing_key): (Option<Signing>, Option<SigningKey>),
        committer: (Option<String>, Option<String>),
        page: Option<&LogPage>,
        fill_template: bool,
        cx: &mut Context<'_, Self>,
    ) {
        let email = committer.1.as_deref();
        self.facts = RepoFacts {
            template,
            signing,
            authors: page.map_or_else(Vec::new, |page| co_authors::suggestions(page, email)),
            committer,
            suggestions: Vec::new(),
            history: page.map_or_else(Vec::new, |page| {
                page.commits.iter().map(|commit| commit.oid).collect()
            }),
            signing_key,
        };
        self.merge_suggestions();
        if fill_template && self.draft(cx).is_empty() {
            self.fill_template(cx);
        }
        cx.notify();
    }

    /// After a sign-in: reads the collaborators and the cached issues again when the
    /// repository had none (they need the account). Never per keystroke.
    fn load_missing_github_lists(&mut self, cx: &mut Context<'_, Self>) {
        let Some(model) = self.model.as_ref().and_then(WeakEntity::upgrade) else {
            return;
        };
        // The collaborators are a request: at idle once the commit box is used, like the
        // account checks.
        if self.engaged && self.collaborators.is_empty() && self.collaborators_idle.is_none() {
            let timer = cx.background_executor().timer(crate::identity::IDLE_DELAY);
            self.collaborators_idle = Some(cx.spawn(async move |this, cx| {
                timer.await;
                this.update(cx, |this, cx| {
                    this.collaborators_idle = None;
                    let model = this.model.as_ref().and_then(WeakEntity::upgrade);
                    if let Some(model) = model.filter(|_| this.collaborators.is_empty()) {
                        this.load_collaborators(&model, cx);
                    }
                })
                .ok();
            }));
        }
        if !self.completion.has_references() {
            self.completion
                .load_references(&model, cx, |this: &mut Self| &mut this.completion);
        }
    }

    /// Asks for the GitHub repository's collaborators of `model`, which join the suggestions
    /// when they arrive (from memory or the cache at once, else when GitHub answers).
    fn load_collaborators(&mut self, model: &Entity<RepositoryModel>, cx: &mut Context<'_, Self>) {
        self.collaborators.clear();
        let collaborators = crate::pull_requests::collaborators(model, cx);
        self.collaborators_task = Some(cx.spawn(async move |this, cx| {
            let collaborators = collaborators.await;
            this.update(cx, |this, cx| {
                this.collaborators = collaborators;
                this.merge_suggestions();
                cx.notify();
            })
            .ok();
        }));
    }

    /// Recomputes the suggestions from the history's authors and the collaborators.
    fn merge_suggestions(&mut self) {
        let (name, email) = &self.facts.committer;
        self.facts.suggestions = co_authors::merge(
            &self.facts.authors,
            &self.collaborators,
            name.as_deref(),
            email.as_deref(),
        );
    }

    /// Puts the template into the description.
    fn fill_template(&mut self, cx: &mut Context<'_, Self>) {
        if let Some(template) = self.facts.template.clone() {
            self.description
                .update(cx, |description, cx| description.set_text(&template, cx));
        }
    }

    /// The fields as a draft.
    fn draft(&self, cx: &App) -> Draft {
        Draft {
            summary: self.summary.read(cx).text().to_owned(),
            description: self.description.read(cx).text().to_owned(),
            co_authors: self.co_authors.clone(),
        }
    }

    /// Fills the fields from `draft`. An open completion list belonged to the text that was
    /// there, so it closes.
    fn set_draft(&mut self, draft: &Draft, cx: &mut Context<'_, Self>) {
        self.completion.close();
        self.summary
            .update(cx, |summary, cx| summary.set_text(&draft.summary, cx));
        self.description.update(cx, |description, cx| {
            description.set_text(&draft.description, cx);
        });
        self.co_authors.clone_from(&draft.co_authors);
        cx.notify();
    }

    /// Whether `draft` holds nothing the user typed: empty fields, or only the template.
    fn is_untouched(&self, draft: &Draft) -> bool {
        let only_template = self
            .facts
            .template
            .as_deref()
            .is_some_and(|template| template.trim() == draft.description.trim());
        draft.summary.trim().is_empty()
            && draft.co_authors.is_empty()
            && (only_template || draft.description.trim().is_empty())
    }

    /// Puts a message into the fields: a squash merge's, or that of the commit `undone` by
    /// "Undo last commit". What was typed there is set aside.
    ///
    /// With Amend checked the typed message is aside already, and the fields hold the last
    /// commit's text: when that is the commit undone, they stay as edited.
    pub(crate) fn restore_message(
        &mut self,
        message: &str,
        undone: Option<Oid>,
        cx: &mut Context<'_, Self>,
    ) {
        let message = message::split(message);
        let editing_it = self.options.amend
            && undone.is_some()
            && self.amend_of == undone
            && self.amend_task.is_none();
        let current = self.draft(cx);
        if self.options.amend {
            self.options.amend = false;
            self.amend_of = None;
            self.amend_task = None;
        } else if !self.is_untouched(&current) && current != message {
            self.set_aside.push(current);
        }
        self.recall_task = None;
        self.recalled = None;
        self.problem = None;
        self.undone = undone.map(|oid| (oid, message.clone()));
        if !editing_it {
            self.set_draft(&message, cx);
        }
        self.keep_draft(cx);
        cx.notify();
    }

    /// `HEAD` moved: when it is the commit "Undo last commit" took back, and its message is
    /// still in the fields as it came, the message set aside for it returns.
    fn follow_undone(&mut self, cx: &mut Context<'_, Self>) {
        let Some((oid, message)) = &self.undone else {
            return;
        };
        if self.context.head != Some(*oid) {
            return;
        }
        let unchanged = !self.options.amend && self.draft(cx) == *message;
        self.undone = None;
        if unchanged && let Some(aside) = take_set_aside(&mut self.set_aside) {
            self.set_draft(&aside, cx);
            self.keep_draft(cx);
        }
    }

    /// "Switch to it": the message set aside last and the one in the fields change places.
    fn switch_message(&mut self, cx: &mut Context<'_, Self>) {
        let Some(aside) = take_set_aside(&mut self.set_aside) else {
            return;
        };
        let current = self.draft(cx);
        if !self.is_untouched(&current) {
            self.set_aside.push(current);
        }
        self.undone = None;
        self.recalled = None;
        self.set_draft(&aside, cx);
        self.keep_draft(cx);
    }

    fn edited(&mut self, cx: &mut Context<'_, Self>) {
        self.recalled = None;
        let now = self.draft(cx);
        let running = self.context.repo.as_ref();
        if let Some(running) = running.and_then(|repo| self.committing.get_mut(repo)) {
            let sent = &mut running.sent;
            for (now, sent) in [
                (&now.summary, &mut sent.summary),
                (&now.description, &mut sent.description),
            ] {
                if !now.starts_with(sent.as_str()) {
                    sent.clear();
                }
            }
        }
        self.keep_draft(cx);
        cx.notify();
    }

    /// Keeps what the user typed in the draft store (in memory now, on disk once typing
    /// stops). Untouched fields (empty, or only the template) keep nothing.
    fn keep_draft(&self, cx: &mut Context<'_, Self>) {
        let Some(repo) = self.context.repo else {
            return;
        };
        let mut draft = self.draft(cx);
        let only_template = self
            .facts
            .template
            .as_deref()
            .is_some_and(|template| template.trim() == draft.description.trim());
        if only_template {
            draft.description.clear();
        }
        Self::store_draft(
            repo,
            draft,
            &self.set_aside,
            self.options.amend,
            self.amend_of,
            cx,
        );
    }

    /// Puts `draft` into the draft store as `repo`'s, with the messages set aside for it.
    fn store_draft(
        repo: RepoId,
        draft: Draft,
        set_aside: &[Draft],
        amend: bool,
        amend_of: Option<Oid>,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(state) = cx.try_global::<AppState>() else {
            return;
        };
        let store = state.drafts.clone();
        let kept = KeptDraft::Commit(CommitDraft {
            summary: draft.summary,
            description: draft.description,
            amend,
            amend_of: amend_of.map(|oid| oid.to_string()),
            co_authors: draft.co_authors.iter().map(co_authors::display).collect(),
            set_aside: set_aside
                .iter()
                .map(|draft| CommitMessage {
                    summary: draft.summary.clone(),
                    description: draft.description.clone(),
                    co_authors: draft.co_authors.iter().map(co_authors::display).collect(),
                })
                .collect(),
        });
        store.update(cx, |store, cx| store.set(DraftKey::Commit(repo), kept, cx));
    }

    /// Fills untouched fields from the draft store once it has read the stored drafts.
    fn fill_from_store(&mut self, cx: &mut Context<'_, Self>) {
        let untouched = self.draft(cx).summary.is_empty()
            && self.co_authors.is_empty()
            && !self.options.amend
            && self.facts.template.as_deref().map_or_else(
                || self.description.read(cx).text().is_empty(),
                |template| self.description.read(cx).text() == template,
            );
        let saved = stored_draft(self.context.repo, cx);
        let nothing_kept = saved.draft == Draft::default()
            && !saved.options.amend
            && saved.set_aside.iter().all(Draft::is_empty);
        if !untouched || nothing_kept {
            return;
        }
        self.set_aside = saved.set_aside;
        self.options.amend = saved.options.amend && self.context.head.is_some();
        self.amend_of = saved.amend_of.filter(|_| self.options.amend);
        self.set_draft(&saved.draft, cx);
    }

    /// Drops `repo`'s kept draft at once (it was committed).
    fn forget_draft(repo: RepoId, cx: &mut Context<'_, Self>) {
        if let Some(state) = cx.try_global::<AppState>() {
            let store = state.drafts.clone();
            store.update(cx, |store, cx| store.clear(&DraftKey::Commit(repo), cx));
        }
    }

    fn on_summary_event(
        &mut self,
        _: &Entity<TextInput>,
        event: &TextInputEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        match event {
            TextInputEvent::Changed => {
                self.edited(cx);
                self.update_completion(MessageField::Summary, cx);
            }
            TextInputEvent::Confirmed => {
                // The summary is one line; Enter continues in the description.
                self.description.focus_handle(cx).focus(window, cx);
            }
            _ => {}
        }
    }

    // Completion.

    /// Recomputes the completion list for the word at `field`'s caret, from memory.
    fn update_completion(&mut self, field: MessageField, cx: &mut Context<'_, Self>) {
        let (text, caret) = match field {
            MessageField::Summary => {
                let summary = self.summary.read(cx);
                (summary.text().to_owned(), summary.selection().end)
            }
            MessageField::Description => {
                let description = self.description.read(cx);
                (description.text().to_owned(), description.selection().end)
            }
        };
        let model = self.model.as_ref().and_then(WeakEntity::upgrade);
        let app: &App = cx;
        self.completion.update(field, &text, caret, || {
            model.map_or_else(Vec::new, |model| message_completion::people(&model, app))
        });
        cx.notify();
    }

    /// Inserts completion entry `index` in place of the word being typed.
    fn accept_completion_at(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(field) = self.completion.open_in() else {
            return;
        };
        let unicode = cx.try_global::<AppState>().is_some_and(|state| {
            state.settings.read(cx).settings().commit.emoji == lycoris_store::EmojiStyle::Unicode
        });
        match field {
            MessageField::Summary => {
                let text = self.summary.read(cx).text().to_owned();
                if let Some((range, insertion)) = self.completion.replacement(&text, index, unicode)
                {
                    let range = crate::conversation::completion::utf16_range(&text, &range);
                    self.summary.update(cx, |input, cx| {
                        gpui::EntityInputHandler::replace_text_in_range(
                            input,
                            Some(range),
                            &insertion,
                            window,
                            cx,
                        );
                    });
                }
            }
            MessageField::Description => {
                let text = self.description.read(cx).text().to_owned();
                if let Some((range, insertion)) = self.completion.replacement(&text, index, unicode)
                {
                    let range = crate::conversation::completion::utf16_range(&text, &range);
                    self.description.update(cx, |area, cx| {
                        gpui::EntityInputHandler::replace_text_in_range(
                            area,
                            Some(range),
                            &insertion,
                            window,
                            cx,
                        );
                    });
                }
            }
        }
        self.completion.close();
        cx.notify();
    }

    /// The completion list under `field`, while it is open there.
    fn completion_popover(
        &self,
        field: MessageField,
        cx: &mut Context<'_, Self>,
    ) -> Option<AnyElement> {
        if self.completion.open_in() != Some(field) {
            return None;
        }
        let this = cx.weak_entity();
        Some(self.completion.render(
            move |index, window, cx| {
                this.update(cx, |this, cx| this.accept_completion_at(index, window, cx))
                    .ok();
            },
            cx,
        ))
    }

    // Co-authors.

    fn on_co_author_event(
        &mut self,
        field: &Entity<TextInput>,
        event: &TextInputEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        match event {
            TextInputEvent::Changed => {
                self.co_author_error = false;
                field.update(cx, |field, cx| field.set_error(None, cx));
                cx.notify();
            }
            TextInputEvent::Confirmed => self.add_typed_co_author(cx),
            TextInputEvent::Cancelled => self.close_co_authors(window, cx),
            _ => {}
        }
    }

    /// Adds what the co-author field holds: `Name <email>`, else the best suggestion.
    fn add_typed_co_author(&mut self, cx: &mut Context<'_, Self>) {
        let text = self.co_author_field.read(cx).text().to_owned();
        if text.trim().is_empty() {
            return;
        }
        let parsed = co_authors::parse(&text);
        let co_author = match parsed {
            Ok(co_author) => Ok(co_author),
            Err(CoAuthorError::Format) => self
                .matching_suggestions(&text)
                .into_iter()
                .next()
                .ok_or(CoAuthorError::Format),
            Err(error) => Err(error),
        };
        match co_author {
            Ok(co_author) => {
                self.add_co_author(co_author, cx);
                self.co_author_field
                    .update(cx, |field, cx| field.set_text("", cx));
            }
            Err(error) => self.refuse_co_author(error, cx),
        }
    }

    fn refuse_co_author(&mut self, error: CoAuthorError, cx: &mut Context<'_, Self>) {
        self.co_authors_open = true;
        self.co_author_error = true;
        self.co_author_field.update(cx, |field, cx| {
            field.set_error(Some(error.message().into()), cx);
        });
        cx.notify();
    }

    fn add_co_author(&mut self, co_author: CoAuthor, cx: &mut Context<'_, Self>) {
        if let Err(error) = co_authors::validate(&co_author) {
            self.refuse_co_author(error, cx);
            return;
        }
        let known = self
            .co_authors
            .iter()
            .any(|existing| existing.email.eq_ignore_ascii_case(&co_author.email));
        if !known {
            self.co_authors.push(co_author);
            self.keep_draft(cx);
        }
        cx.notify();
    }

    fn remove_co_author(&mut self, index: usize, cx: &mut Context<'_, Self>) {
        if index < self.co_authors.len() {
            self.co_authors.remove(index);
            self.keep_draft(cx);
        }
        cx.notify();
    }

    /// Suggestions matching `query`, best first, without the ones already added.
    fn matching_suggestions(&self, query: &str) -> Vec<CoAuthor> {
        let mut scored: Vec<(u32, &CoAuthor)> = self
            .facts
            .suggestions
            .iter()
            .filter(|candidate| {
                !self
                    .co_authors
                    .iter()
                    .any(|added| added.email.eq_ignore_ascii_case(&candidate.email))
            })
            .filter_map(|candidate| {
                if query.trim().is_empty() {
                    return Some((0, candidate));
                }
                fuzzy::score(query.trim(), &co_authors::display(candidate))
                    .map(|score| (score, candidate))
            })
            .collect();
        // Stable: equal scores keep the newest-first order of the history.
        scored.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
        scored
            .into_iter()
            .map(|(_, candidate)| candidate.clone())
            .take(SUGGESTIONS_SHOWN)
            .collect()
    }

    fn toggle_co_authors(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.co_authors_open {
            self.close_co_authors(window, cx);
        } else {
            self.co_authors_open = true;
            self.co_author_field.focus_handle(cx).focus(window, cx);
            self.engage(cx);
            cx.notify();
        }
    }

    fn close_co_authors(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if !self.co_authors_open {
            return;
        }
        self.co_authors_open = false;
        self.co_author_error = false;
        self.co_author_field.update(cx, |field, cx| {
            field.set_text("", cx);
            field.set_error(None, cx);
        });
        self.summary.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    /// A paste into the co-author field that holds a line break is refused instead of
    /// having its line breaks turned into spaces (which would hide what was pasted).
    fn capture_paste(
        &mut self,
        _: &text_actions::Paste,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if !self.co_author_field.focus_handle(cx).is_focused(window) {
            cx.propagate();
            return;
        }
        let text = cx.read_from_clipboard().and_then(|item| item.text());
        if text.is_some_and(|text| text.trim_end().chars().any(char::is_control)) {
            self.refuse_co_author(CoAuthorError::LineBreak, cx);
            cx.stop_propagation();
        } else {
            cx.propagate();
        }
    }

    // Amend and options.

    /// Checks or unchecks Amend; checking it loads the last commit's message. Checking is
    /// ignored on an unborn branch and while [`CommitContext::amend_blocked`] says git
    /// would refuse the amend.
    pub(crate) fn set_amend(&mut self, amend: bool, cx: &mut Context<'_, Self>) {
        if amend == self.options.amend {
            return;
        }
        if amend {
            // The checkbox is off while a commit runs, too: the last commit is about to change.
            if self.context.amend_blocked.is_some() || self.is_committing() {
                return;
            }
            let Some(head) = self.context.head else {
                return;
            };
            self.options.amend = true;
            let draft = self.draft(cx);
            self.set_aside.push(if self.is_untouched(&draft) {
                Draft::default()
            } else {
                draft
            });
            self.load_amend_message(head, cx);
        } else {
            self.options.amend = false;
            self.amend_of = None;
            self.amend_task = None;
            let draft = self.set_aside.pop().unwrap_or_default();
            self.set_draft(&draft, cx);
            if draft.is_empty() {
                self.fill_template(cx);
            }
            self.keep_draft(cx);
        }
        self.problem = None;
        cx.notify();
    }

    /// Loads the message of `head`, the commit Amend replaces, into the fields once read. The
    /// load is kept in `amend_task` until it ends, so leaving the repository first marks it
    /// to be read again on return (`SavedDraft::amend_pending`).
    fn load_amend_message(&mut self, head: Oid, cx: &mut Context<'_, Self>) {
        self.amend_of = Some(head);
        let message = self.read_message(head, cx);
        self.amend_task = Some(cx.spawn(async move |this, cx| {
            let text = message.await;
            this.update(cx, |this, cx| {
                this.amend_task = None;
                if let Some(text) = text
                    && this.options.amend
                {
                    this.set_draft(&message::split(&text), cx);
                    // Kept with Amend checked: after a crash the message comes back as edited.
                    this.keep_draft(cx);
                }
            })
            .ok();
        }));
    }

    /// Reads the full message of `oid` in the background.
    fn read_message(&self, oid: Oid, cx: &mut Context<'_, Self>) -> Task<Option<String>> {
        let repository = self
            .model
            .as_ref()
            .and_then(WeakEntity::upgrade)
            .and_then(|model| model.read(cx).repository().cloned());
        let Some(repository) = repository else {
            return Task::ready(None);
        };
        cx.background_spawn(async move {
            repository
                .commit(oid)
                .ok()
                .map(|detail| detail.message.to_str_lossy().into_owned())
        })
    }

    fn open_options(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let composer = cx.weak_entity();
        let options = self.options;
        let toggle = move |change: fn(&mut Options)| {
            let composer = composer.clone();
            move |_: &mut Window, cx: &mut App| {
                composer
                    .update(cx, |composer, cx| {
                        change(&mut composer.options);
                        cx.notify();
                    })
                    .ok();
            }
        };
        let menu = Menu::build(window, cx, |menu| {
            menu.entry(
                MenuEntry::new("Bypass hooks", toggle(|o| o.no_verify = !o.no_verify))
                    .checked(options.no_verify),
            )
            .entry(
                MenuEntry::new("Add Signed-off-by", toggle(|o| o.signoff = !o.signoff))
                    .checked(options.signoff),
            )
            .entry(
                MenuEntry::new(
                    "Allow empty commit",
                    toggle(|o| o.allow_empty = !o.allow_empty),
                )
                .checked(options.allow_empty),
            )
        });
        cx.subscribe(&menu, |this, _, _: &gpui::DismissEvent, cx| {
            this.options_menu = None;
            cx.notify();
        })
        .detach();
        self.options_menu = Some(menu);
        cx.notify();
    }

    // Recall.

    fn recall(&mut self, _: &RecallMessage, _: &mut Window, cx: &mut Context<'_, Self>) {
        let summary_empty = self.summary.read(cx).text().trim().is_empty();
        if !summary_empty && self.recalled.is_none() {
            return;
        }
        let next = self.recalled.map_or(0, |index| index + 1);
        let Some(&oid) = self.facts.history.get(next) else {
            return;
        };
        let message = self.read_message(oid, cx);
        self.recall_task = Some(cx.spawn(async move |this, cx| {
            let Some(text) = message.await else {
                return;
            };
            this.update(cx, |this, cx| {
                // The first recall replaces what the user typed, later ones only a recalled
                // message.
                let current = this.draft(cx);
                if this.recalled.is_none() && !this.is_untouched(&current) {
                    this.set_aside.push(current);
                }
                this.set_draft(&message::split(&text), cx);
                this.recalled = Some(next);
                this.keep_draft(cx);
            })
            .ok();
        }));
    }

    // Committing.

    /// Why the commit button is disabled, if it is: its tooltip. Reads only what is in
    /// memory, so the button follows a staging change in the frame it happens.
    pub(crate) fn blocked(&self, cx: &App) -> Option<SharedString> {
        if self.is_committing() {
            return Some("Committing…".into());
        }
        let nothing_staged =
            self.context.staged == 0 && !self.options.amend && !self.options.allow_empty;
        if self.context.repo.is_none() || nothing_staged {
            return Some("Nothing staged".into());
        }
        if let Some(note) = self.notes.blocking() {
            return Some(note.text.clone());
        }
        if self.summary.read(cx).text().trim().is_empty() {
            return Some("Write a summary".into());
        }
        None
    }

    /// Sets `source`'s note (`None` clears it) and redraws when it changed.
    pub(crate) fn set_note(
        &mut self,
        source: NoteSource,
        note: Option<CommitNote>,
        cx: &mut Context<'_, Self>,
    ) {
        if self.notes.set(source, note) {
            cx.notify();
        }
    }

    /// Each note's sentence and the labels of its buttons, in stack order.
    pub(crate) fn note_labels(&mut self, cx: &mut Context<'_, Self>) -> Vec<(String, Vec<String>)> {
        self.note_stack(cx)
            .into_iter()
            .map(|note| {
                let actions = note
                    .actions
                    .iter()
                    .map(|action| action.label.to_string())
                    .collect();
                (note.text.to_string(), actions)
            })
            .collect()
    }

    /// The notes to draw: the stored ones, and those worked out from what is in memory (the
    /// rules cache, the account's identity, the facts read at open), so drawing them never
    /// waits on anything.
    fn note_stack(&self, cx: &mut Context<'_, Self>) -> Vec<CommitNote> {
        let rules = crate::sync::direct_push_note(cx).map(|sentence| {
            CommitNote::new(NoteSource::BranchRules, NoteLevel::Warns, sentence).action(
                NoteAction::new("branch-off", crate::sync::BRANCH_OFF, |window, cx| {
                    window.dispatch_action(Box::new(crate::sync::BranchOff), cx);
                }),
            )
        });
        let mut extra: Vec<CommitNote> = rules.into_iter().collect();
        if let Some(bound) = crate::identity::bound_account(cx) {
            extra.extend(self.identity_notes(&bound, cx));
        }
        self.notes.stack(extra)
    }

    /// The attribution, co-author and signing notes for commits made as `bound`.
    fn identity_notes(
        &self,
        bound: &crate::identity::Bound,
        cx: &mut Context<'_, Self>,
    ) -> Vec<CommitNote> {
        let identities = crate::identity::model(cx);
        let identity = identities
            .as_ref()
            .and_then(|model| model.read(cx).identity(&bound.key).cloned());
        let login = &bound.key.login;
        let mut notes = Vec::new();
        let email = self.facts.committer.1.as_deref().unwrap_or_default();
        if let Some(address) = crate::identity::unlinked_email(identity.as_ref(), bound, email) {
            let composer = cx.weak_entity();
            let label = format!("Use {address}");
            notes.push(
                CommitNote::new(
                    NoteSource::Attribution,
                    NoteLevel::Warns,
                    format!("GitHub won't link these commits to @{login}"),
                )
                .action(NoteAction::new("use-address", label, move |_, cx| {
                    composer
                        .update(cx, |composer, cx| composer.use_address(address.clone(), cx))
                        .ok();
                })),
            );
        }
        let unknown = self.unknown_co_authors(&bound.key.host);
        if unknown > 0 {
            let text = if unknown == 1 {
                "A co-author is an unknown user on GitHub and won't be credited".to_owned()
            } else {
                format!("{unknown} co-authors are unknown users on GitHub and won't be credited")
            };
            notes.push(CommitNote::new(
                NoteSource::CoAuthors,
                NoteLevel::Informs,
                text,
            ));
        }
        let unverified = self
            .facts
            .signing_key
            .as_ref()
            .is_some_and(|key| crate::identity::unverified_signature(identity.as_ref(), key));
        if unverified {
            let settings = format!("https://{}/settings/keys", bound.key.host);
            notes.push(
                CommitNote::new(
                    NoteSource::Signing,
                    NoteLevel::Warns,
                    "GitHub will show these commits as Unverified",
                )
                .action(NoteAction::new(
                    "key-settings",
                    "Open key settings",
                    move |_, cx| {
                        crate::github_status::open_web(&settings, cx);
                    },
                )),
            );
        }
        notes
    }

    /// Whether `co_author` is someone GitHub will not recognise; only known while the
    /// repository's collaborators are (module docs of [`crate::identity`]).
    fn is_unknown_co_author(&self, co_author: &CoAuthor, host: &str) -> bool {
        !self.collaborators.is_empty()
            && crate::identity::unknown_co_author(co_author, &self.facts.suggestions, host)
    }

    /// How many chosen co-authors GitHub will not recognise.
    fn unknown_co_authors(&self, host: &str) -> usize {
        self.co_authors
            .iter()
            .filter(|co_author| self.is_unknown_co_author(co_author, host))
            .count()
    }

    /// Whether the staged files are being measured for the large-file guard right now.
    pub(crate) fn is_measuring_large_files(&self) -> bool {
        self.large_files_task.is_some()
    }

    /// Measures the staged files of `model`'s current status for the large-file guard,
    /// unless that status was measured already. Off the UI thread; a newer status
    /// replaces a measuring in flight. The Changes screen calls it on every refresh.
    pub(crate) fn check_large_files(
        &mut self,
        model: &Entity<RepositoryModel>,
        cx: &mut Context<'_, Self>,
    ) {
        let read = model.read(cx);
        let (Some(snapshot), Some(repository)) = (read.snapshot(), read.repository().cloned())
        else {
            return;
        };
        let status = snapshot.status.clone();
        // github.com, or a GitHub Enterprise host an account is known for: any other host
        // (a self-hosted forge) has limits of its own.
        let on_github = crate::pull_requests::context::github_repo(snapshot)
            .is_some_and(|github| github.host == "github.com" || github.has_account(cx));
        if self
            .measured
            .as_ref()
            .is_some_and(|(measured, was_on_github)| {
                Arc::ptr_eq(measured, &status) && *was_on_github == on_github
            })
        {
            return;
        }
        self.measured = Some((status.clone(), on_github));
        let repo = read.id;
        let measuring = cx.background_spawn(async move {
            let staged: Vec<&bstr::BStr> = status
                .entries
                .iter()
                .filter(|entry| entry.index.is_some_and(|change| change != Change::Deleted))
                .map(|entry| entry.path.as_bstr())
                .collect();
            repository.large_files(&staged).unwrap_or_else(|error| {
                tracing::warn!(%error, "could not measure the staged files");
                Vec::new()
            })
        });
        self.large_files_task = Some(cx.spawn(async move |this, cx| {
            let found = measuring.await;
            this.update(cx, |this, cx| {
                this.large_files_task = None;
                if this.context.repo == Some(repo) {
                    let note = Self::large_files_note(&found, on_github, cx);
                    this.set_note(NoteSource::LargeFiles, note, cx);
                }
                for waiter in this.measured_waiters.drain(..) {
                    waiter.send(()).ok();
                }
            })
            .ok();
        }));
    }

    /// The note for the staged `files` over GitHub's limits, if any. A file over 100 MB
    /// blocks the commit only `on_github` (a repository with a GitHub remote), where the push
    /// would be refused; elsewhere the note only warns.
    fn large_files_note(
        files: &[LargeFile],
        on_github: bool,
        cx: &mut Context<'_, Self>,
    ) -> Option<CommitNote> {
        let of = |verdict| -> Vec<bstr::BString> {
            files
                .iter()
                .filter(|file| file.verdict() == verdict)
                .map(|file| file.path.clone())
                .collect()
        };
        let (too_large, large) = (of(LargeFileVerdict::TooLarge), of(LargeFileVerdict::Large));
        let name = |paths: &[bstr::BString]| match paths {
            [one] => one
                .rsplit_str("/")
                .next()
                .unwrap_or(one.as_slice())
                .to_str_lossy()
                .into_owned(),
            many => format!("{} files", many.len()),
        };
        let composer = cx.weak_entity();
        let track = |paths: Vec<bstr::BString>| {
            let composer = composer.clone();
            NoteAction::new("track-lfs", "Track with LFS", move |_, cx| {
                let paths = paths.clone();
                composer
                    .update(cx, |composer, cx| composer.track_with_lfs(paths, cx))
                    .ok();
            })
        };
        if !too_large.is_empty() {
            let remove = {
                let composer = composer.clone();
                let paths = too_large.clone();
                NoteAction::new("remove-large", "Unstage", move |_, cx| {
                    let paths = paths.clone();
                    composer
                        .update(cx, |composer, cx| composer.unstage_large(paths, cx))
                        .ok();
                })
            };
            let (level, text) = if on_github {
                let text = format!("GitHub rejects files over 100 MB: {}", name(&too_large));
                (NoteLevel::Blocks, text)
            } else {
                let text = format!(
                    "GitHub would reject files over 100 MB if this were pushed there: {}",
                    name(&too_large)
                );
                (NoteLevel::Warns, text)
            };
            return Some(
                CommitNote::new(NoteSource::LargeFiles, level, text)
                    .action(track(too_large))
                    .action(remove),
            );
        }
        if !large.is_empty() {
            let text = format!(
                "{} over 50 MB; GitHub warns about it on push",
                match large.as_slice() {
                    [_] => format!("{} is", name(&large)),
                    _ => format!("{} are", name(&large)),
                }
            );
            return Some(
                CommitNote::new(NoteSource::LargeFiles, NoteLevel::Warns, text)
                    .action(track(large)),
            );
        }
        None
    }

    /// "Track with LFS": puts each path's pattern in LFS and stages it again as a pointer.
    fn track_with_lfs(&mut self, paths: Vec<bstr::BString>, cx: &mut Context<'_, Self>) {
        let Some(model) = self.model.as_ref().and_then(WeakEntity::upgrade) else {
            return;
        };
        let repo = model.read(cx).id;
        let job = Job::local("Tracking with Git LFS", move |job| {
            let repository = job.repository();
            for path in &paths {
                let pattern = lycoris_git::lfs_pattern_for(path.as_bstr());
                match repository.lfs_track(pattern.as_bstr(), &[path.as_bstr()])? {
                    LfsTrackOutcome::Tracked => {}
                    other => return Ok::<_, GitError>(Some(other)),
                }
            }
            Ok(None)
        });
        let task = model.update(cx, |model, cx| model.enqueue(job, cx));
        self.large_files_job = Some(cx.spawn(async move |_, cx| {
            let Ok(outcome) = task.await else {
                return;
            };
            let refusal = match outcome.value {
                None | Some(LfsTrackOutcome::Tracked) => return,
                Some(LfsTrackOutcome::ToolMissing) => {
                    "Git LFS isn't installed, so nothing was tracked.".to_owned()
                }
                Some(LfsTrackOutcome::NotInstalled(_)) => {
                    "Git LFS couldn't be set up for this repository: a hook is in the way."
                        .to_owned()
                }
            };
            cx.update(|cx| {
                crate::notices::post(lycoris_state::NewNotice::error(refusal).scope(repo), cx);
            });
        }));
    }

    /// "Unstage" on the large-file note: unstages `paths`; the files stay in the working
    /// tree. It goes through [`staging::unstage`], so `Ctrl+Z` stages them again like any
    /// other unstage.
    fn unstage_large(&mut self, paths: Vec<bstr::BString>, cx: &mut Context<'_, Self>) {
        let Some(model) = self.model.as_ref().and_then(WeakEntity::upgrade) else {
            return;
        };
        let task = staging::unstage(&model, paths, cx);
        self.large_files_job = Some(cx.spawn(async move |_, _| {
            task.await.ok();
        }));
    }

    /// Makes `address` this repository's commit email (`user.email` in its own config), the
    /// opt-in behind "Use <address>". The attribution note leaves once it is set.
    fn use_address(&mut self, address: String, cx: &mut Context<'_, Self>) {
        let Some(model) = self.model.as_ref().and_then(WeakEntity::upgrade) else {
            return;
        };
        let job = {
            let address = address.clone();
            Job::local("Setting the commit address", move |job| {
                job.repository()
                    .config_set("user.email", Some(&address), ConfigScope::Local)?;
                Ok::<_, GitError>(())
            })
        };
        let repo = self.context.repo;
        let task = model.update(cx, |model, cx| model.enqueue(job, cx));
        self.address_task = Some(cx.spawn(async move |this, cx| {
            if task.await.is_err() {
                return;
            }
            this.update(cx, |this, cx| {
                if this.context.repo == repo {
                    this.facts.committer.1 = Some(address);
                    this.merge_suggestions();
                    cx.notify();
                }
            })
            .ok();
        }));
    }

    /// Whether a commit started in the repository on screen is still running.
    fn is_committing(&self) -> bool {
        self.context
            .repo
            .is_some_and(|repo| self.committing.contains_key(&repo))
    }

    /// Commits what is staged (Ctrl+Enter), then pushes when `push` (Ctrl+Shift+Enter).
    pub(crate) fn commit(&mut self, push: bool, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.commit_onto(push, Place::of(&self.context), false, window, cx);
    }

    /// Commits to the branch `onto` names, and nowhere else: the job looks before it commits.
    /// `past_hook` leaves the hooks out, for this one commit.
    fn commit_onto(
        &mut self,
        push: bool,
        onto: Place,
        past_hook: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.blocked(cx).is_some() {
            return;
        }
        // The large-file guard is still measuring this staging: commit once it said its word.
        if self.large_files_task.is_some() {
            let (sender, receiver) = futures::channel::oneshot::channel();
            self.measured_waiters.push(sender);
            self.commit_waiting = Some(cx.spawn_in(window, async move |this, cx| {
                if receiver.await.is_ok() {
                    this.update_in(cx, |this, window, cx| {
                        this.commit_waiting = None;
                        this.commit_onto(push, onto, past_hook, window, cx);
                    })
                    .ok();
                }
            }));
            return;
        }
        let Some(model) = self.model.as_ref().and_then(WeakEntity::upgrade) else {
            return;
        };
        // A co-author still in the field counts, so a pasted or typed one is checked too.
        if !self.co_author_field.read(cx).text().trim().is_empty() {
            match co_authors::parse(self.co_author_field.read(cx).text()) {
                Ok(co_author) => {
                    self.add_co_author(co_author, cx);
                    self.co_author_field
                        .update(cx, |field, cx| field.set_text("", cx));
                }
                Err(error) => {
                    self.refuse_co_author(error, cx);
                    self.co_author_field.focus_handle(cx).focus(window, cx);
                    return;
                }
            }
        }
        if let Some(error) = self
            .co_authors
            .iter()
            .find_map(|co_author| co_authors::validate(co_author).err())
        {
            self.refuse_co_author(error, cx);
            return;
        }
        let hidden = self.context.hidden_staged;
        let ask_about_hidden = AppState::global(cx)
            .settings
            .read(cx)
            .settings()
            .behaviour
            .ask_before_committing_hidden;
        if ask_about_hidden
            && hidden > 0
            && !self.options.amend
            && self.confirmed_hidden != Some(hidden)
        {
            // Asked once: a second Ctrl+Enter (or "Commit all") goes ahead.
            self.confirmed_hidden = Some(hidden);
            let hidden_files = if hidden == 1 {
                "1 staged file is".to_owned()
            } else {
                format!("{hidden} staged files are")
            };
            self.problem = Some(Problem {
                title: format!("{hidden_files} hidden by the filter and will be committed too")
                    .into(),
                warning: true,
                action: Some(ProblemAction::CommitAll { push }),
                output: SharedString::default(),
                details_open: false,
            });
            cx.notify();
            return;
        }
        let request = CommitRequest {
            message: message::assemble(
                self.summary.read(cx).text(),
                self.description.read(cx).text(),
            ),
            amend: self.options.amend,
            co_authors: self.co_authors.clone(),
            signoff: self.options.signoff,
            no_verify: self.options.no_verify || past_hook,
            allow_empty: self.options.allow_empty,
        };
        let (label, kind) = if request.amend {
            ("Amending the last commit", OpKind::Amend)
        } else {
            ("Committing", OpKind::Commit)
        };
        // The commit an amend replaces: the one whose message the fields were loaded from.
        let amends = request
            .amend
            .then(|| self.amend_of.or(self.context.head))
            .flatten();
        // Each line a hook prints shows as the job's progress while it runs. Cancel in the task
        // list stops a commit whose hook hangs; the value says whether it came too late.
        let place = onto.clone();
        let job = Job::local(label, move |job| {
            let head = job.repository().head()?;
            if let Some(reason) = elsewhere(&place, &head, past_hook) {
                return Err(GitError::Refused { reason });
            }
            if let Some(loaded) = amends
                && head.oid() != Some(loaded)
            {
                return Err(GitError::Refused {
                    reason: AMEND_TARGET_MOVED.to_owned(),
                });
            }
            let outcome =
                job.repository()
                    .create_commit_reporting(&request, job.interrupt(), |line| {
                        job.report(lycoris_git::Progress {
                            phase: line.to_owned(),
                            done: 0,
                            total: None,
                            bytes: None,
                            finished: false,
                        });
                    })?;
            Ok((outcome, job.interrupt().is_interrupted()))
        })
        .destructive(kind, CaptureScope::new())
        .cancellable();
        let target = model.read(cx).id;
        let task = model.update(cx, |model, cx| model.enqueue(job, cx));
        self.problem = None;
        let sent = self.draft(cx);
        let work = cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            this.update(cx, |this, cx| {
                if let Some(Committing { sent, .. }) = this.committing.remove(&target) {
                    this.finish_commit(&model, result, &sent, push, onto, cx);
                }
            })
            .ok();
        });
        self.committing
            .insert(target, Committing { sent, _work: work });
        cx.notify();
    }

    /// Shows how the commit started in `model`'s repository ended. When that repository is
    /// no longer on screen, only its saved draft changes. Of the fields, a commit takes away
    /// what it was made from (`sent`): what was typed while it ran is the next message.
    fn finish_commit(
        &mut self,
        model: &Entity<RepositoryModel>,
        result: Result<JobOutcome<(CommitOutcome, bool)>, JobError>,
        sent: &Draft,
        push: bool,
        onto: Place,
        cx: &mut Context<'_, Self>,
    ) {
        // A failed job was posted by the queue, a cancelled one changed nothing; the draft stays
        // for another try.
        let Ok(outcome) = result else {
            cx.notify();
            return;
        };
        let target = model.read(cx).id;
        let shown = self.context.repo == Some(target);
        let (value, cancelled) = outcome.value;
        let problem = match value {
            CommitOutcome::Committed { oid, .. } => {
                Self::forget_draft(target, cx);
                let typing;
                if shown {
                    let next = self.draft(cx).without(sent);
                    typing = !next.is_empty();
                    self.start_next(next, cx);
                    self.committed = Some(oid);
                } else {
                    typing = false;
                    let mut saved = self.drafts.remove(&target).unwrap_or_default();
                    let typed = saved.draft.without(sent);
                    let draft = next_message(typed, &mut saved.set_aside);
                    Self::store_draft(target, draft.clone(), &saved.set_aside, false, None, cx);
                    let options = Options {
                        signoff: saved.options.signoff,
                        ..Options::default()
                    };
                    self.drafts.insert(
                        target,
                        SavedDraft {
                            draft,
                            set_aside: saved.set_aside,
                            options,
                            committed: Some(oid),
                            ..SavedDraft::default()
                        },
                    );
                }
                if cancelled {
                    crate::notices::post(
                        lycoris_state::NewNotice::info(
                            "The commit was already made when you cancelled it",
                        )
                        .detail(if push {
                            "It was not pushed. Undo last commit takes it back."
                        } else {
                            "Undo last commit takes it back."
                        })
                        .scope(target),
                        cx,
                    );
                }
                cx.emit(ComposerEvent::Committed {
                    // Cancelling "Commit and push" must at least stop the push.
                    push: push && !cancelled,
                    typing,
                    model: model.clone(),
                });
                None
            }
            CommitOutcome::HookRejected { hook, output } => {
                let title = match hook {
                    Some(hook) => format!("The {hook} hook rejected the commit"),
                    None => "A hook rejected the commit".to_owned(),
                };
                // Another branch was checked out while the hook ran: only the refusal is said.
                let still_there = !shown || onto == Place::of(&self.context);
                Some(Problem {
                    action: still_there.then_some(ProblemAction::CommitWithoutHooks { push, onto }),
                    ..Problem::failed(title, output)
                })
            }
            CommitOutcome::SigningFailed { output } => {
                Some(Problem::failed("Couldn't sign the commit", output))
            }
            CommitOutcome::NothingToCommit => Some(Problem::failed(
                "Nothing to commit; stage changes first",
                SharedString::default(),
            )),
        };
        if shown {
            self.problem = problem;
        } else if problem.is_some() {
            self.drafts.entry(target).or_default().problem = problem;
        }
        cx.notify();
    }

    /// Starts the message after a commit with `typed`, what was typed while it ran, else with
    /// the message set aside last; the template comes back into an empty description. A field
    /// that stays as it is keeps its caret.
    fn start_next(&mut self, typed: Draft, cx: &mut Context<'_, Self>) {
        let next = next_message(typed, &mut self.set_aside);
        self.options = Options {
            signoff: self.options.signoff,
            ..Options::default()
        };
        self.undone = None;
        self.amend_of = None;
        self.recalled = None;
        self.confirmed_hidden = None;
        if self.draft(cx) != next {
            self.completion.close();
        }
        self.summary.update(cx, |summary, cx| {
            if summary.text() != next.summary {
                summary.set_text(&next.summary, cx);
            }
        });
        self.description.update(cx, |description, cx| {
            if description.text() != next.description {
                description.set_text(&next.description, cx);
            }
        });
        self.co_authors.clone_from(&next.co_authors);
        if next.description.is_empty() {
            self.fill_template(cx);
        }
        self.keep_draft(cx);
        cx.notify();
    }

    // Rendering.

    fn render_summary_hint(&self, cx: &App) -> Option<AnyElement> {
        let length = self.summary.read(cx).text().chars().count();
        if length <= SUMMARY_SOFT_LIMIT {
            return None;
        }
        let colors = cx.theme().colors;
        let color = if length > SUMMARY_HARD_LIMIT {
            colors.warning
        } else {
            colors.text_tertiary
        };
        Some(
            div()
                .type_style(cx.theme().typography.xs())
                .text_color(color)
                .child(length.to_string())
                .into_any_element(),
        )
    }

    fn render_co_authors(&self, cx: &mut Context<'_, Self>) -> AnyElement {
        let popover = self
            .co_authors_open
            .then(|| self.render_co_author_popover(cx));
        let theme = cx.theme();
        let button = Button::new("co-authors", "Co-authors")
            .ghost()
            .size(ButtonSize::Sm)
            .icon(IconName::UserPlus)
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                this.toggle_co_authors(window, cx);
            }));
        let avatars = div().flex().items_center().gap_0p5().children(
            self.co_authors
                .iter()
                .map(|co_author| Avatar::new(co_author.name.clone()).size(AvatarSize::Xs)),
        );
        div()
            .flex()
            .items_center()
            .gap_1()
            .min_w_0()
            .text_color(theme.colors.text_secondary)
            .child(
                div().debug_selector(|| "co-authors-button".into()).child(
                    PopoverAnchor::new(button)
                        .placement(PopoverPlacement::BelowStart)
                        .popover(popover),
                ),
            )
            .child(avatars)
            .into_any_element()
    }

    fn render_co_author_popover(&self, cx: &mut Context<'_, Self>) -> AnyElement {
        let theme = cx.theme();
        let query = self.co_author_field.read(cx).text().to_owned();
        let suggestions = self.matching_suggestions(&query);
        let host = crate::identity::bound_account(cx).map(|bound| bound.key.host);
        let chosen = self
            .co_authors
            .iter()
            .enumerate()
            .map(|(index, co_author)| {
                // GitHub will not credit an address it does not know.
                let unknown = host
                    .as_deref()
                    .is_some_and(|host| self.is_unknown_co_author(co_author, host));
                let secondary: SharedString = if unknown {
                    format!("Unknown user · {}", co_author.email).into()
                } else {
                    co_author.email.clone().into()
                };
                ListRow::new(("co-author", index))
                    .leading(Avatar::new(co_author.name.clone()).size(AvatarSize::Xs))
                    .label(co_author.name.clone())
                    .secondary(secondary)
                    .trailing(
                        IconButton::new(("remove-co-author", index), IconName::X)
                            .size(IconButtonSize::Sm)
                            .tooltip("Remove", None)
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.remove_co_author(index, cx);
                            })),
                    )
            });
        let offered = suggestions
            .into_iter()
            .enumerate()
            .map(|(index, co_author)| {
                let label = co_author.name.clone();
                let email = co_author.email.clone();
                ListRow::new(("co-author-suggestion", index))
                    .leading(Avatar::new(label.clone()).size(AvatarSize::Xs))
                    .label(label)
                    .secondary(email)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.add_co_author(co_author.clone(), cx);
                        this.co_author_field
                            .update(cx, |field, cx| field.set_text("", cx));
                    }))
            });
        let empty = self.facts.suggestions.is_empty() && self.co_authors.is_empty();
        div()
            .on_mouse_down_out(cx.listener(|this, _, window, cx| {
                this.close_co_authors(window, cx);
            }))
            .child(
                PopoverSurface::new()
                    .w(metrics::CO_AUTHOR_POPOVER_WIDTH)
                    .gap_1()
                    .child(
                        div()
                            .p_1()
                            .when(self.co_author_error, |field| {
                                field.debug_selector(|| "co-author-error".into())
                            })
                            .child(self.co_author_field.clone()),
                    )
                    .children(chosen)
                    .when(!self.co_authors.is_empty(), |surface| {
                        surface.child(div().h(metrics::HAIRLINE).bg(theme.colors.border_subtle))
                    })
                    .children(offered)
                    .when(empty, |surface| {
                        surface.child(
                            div()
                                .px_2()
                                .py_1()
                                .type_style(theme.typography.sm())
                                .text_color(theme.colors.text_tertiary)
                                .child("Type a co-author as Name <email>"),
                        )
                    }),
            )
            .into_any_element()
    }

    fn render_amend(&self, cx: &mut Context<'_, Self>) -> AnyElement {
        let state = if self.options.amend {
            CheckState::Checked
        } else {
            CheckState::Unchecked
        };
        let composer = cx.weak_entity();
        Checkbox::new("amend", state)
            .label("Amend last commit")
            .small()
            .disabled(
                self.context.head.is_none()
                    || self.context.amend_blocked.is_some()
                    || self.is_committing(),
            )
            .when_some(self.context.amend_blocked, |checkbox, block| {
                checkbox.tooltip(block.reason())
            })
            .on_change(move |state, _, cx| {
                composer
                    .update(cx, |composer, cx| {
                        composer.set_amend(state == CheckState::Checked, cx);
                    })
                    .ok();
            })
            .into_any_element()
    }

    fn render_button(&self, window: &mut Window, cx: &mut Context<'_, Self>) -> AnyElement {
        let blocked = self.blocked(cx);
        let shortcut = shortcut_text(&Commit, &self.summary.focus_handle(cx), window, cx);
        let tooltip = blocked
            .clone()
            .or_else(|| self.facts.signing.map(|signing| signing.tooltip().into()));
        let mut button = Button::new("commit", button_label(&self.context, self.options.amend))
            .primary()
            .size(ButtonSize::Lg)
            .full_width()
            .loading(self.is_committing())
            .disabled(blocked.is_some())
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                this.commit(false, window, cx);
            }));
        if let Some(tooltip) = tooltip {
            button = button.tooltip(tooltip, if blocked.is_none() { shortcut } else { None });
        }
        if self.facts.signing.is_some() {
            button = button.icon(IconName::Lock);
        }
        button.into_any_element()
    }

    fn render_problem(problem: &Problem, cx: &mut Context<'_, Self>) -> AnyElement {
        let theme = cx.theme();
        let has_output = !problem.output.trim().is_empty();
        let tone = if problem.warning {
            theme.colors.warning
        } else {
            theme.colors.danger
        };
        let action = problem.action.clone().map(|action| {
            let (id, label) = action.button();
            Button::new(id, label)
                .ghost()
                .size(ButtonSize::Sm)
                .on_click(
                    cx.listener(move |this, _: &ClickEvent, window, cx| match action {
                        ProblemAction::CommitWithoutHooks { push, ref onto } => {
                            this.commit_onto(push, onto.clone(), true, window, cx);
                        }
                        ProblemAction::CommitAll { push } => this.commit(push, window, cx),
                    }),
                )
        });
        div()
            .debug_selector(|| "commit-problem".into())
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap_1p5()
                    .child(
                        div().flex_none().pt_0p5().child(
                            Icon::new(IconName::TriangleAlert)
                                .size(metrics::ICON_SM)
                                .color(tone),
                        ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .type_style(theme.typography.sm())
                            .text_color(tone)
                            .child(problem.title.clone()),
                    ),
            )
            .when(action.is_some() || has_output, |column| {
                column.child(div().flex().items_center().gap_1().children(action).when(
                    has_output,
                    |row| {
                        let label = if problem.details_open {
                            "Hide details"
                        } else {
                            "Details"
                        };
                        row.child(
                            Button::new("commit-problem-details", label)
                                .ghost()
                                .size(ButtonSize::Sm)
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    if let Some(problem) = &mut this.problem {
                                        problem.details_open = !problem.details_open;
                                    }
                                    cx.notify();
                                })),
                        )
                    },
                ))
            })
            .when(problem.details_open && has_output, |column| {
                column.child(
                    div()
                        .id("commit-problem-output")
                        .max_h(metrics::COMMIT_OUTPUT_MAX_HEIGHT)
                        .overflow_y_scroll()
                        .p_2()
                        .rounded(metrics::RADIUS_SM)
                        .bg(theme.colors.bg_inset)
                        .type_style(theme.typography.code_sm())
                        .font_family(theme.typography.code_family.clone())
                        .text_color(theme.colors.text_secondary)
                        .child(problem.output.clone()),
                )
            })
            .into_any_element()
    }
}

/// Takes the message set aside last, past the empty ones Amend leaves.
fn take_set_aside(set_aside: &mut Vec<Draft>) -> Option<Draft> {
    while let Some(draft) = set_aside.pop() {
        if !draft.is_empty() {
            return Some(draft);
        }
    }
    None
}

/// What the fields hold after a commit: `typed` while it ran, else the message set aside last.
fn next_message(typed: Draft, set_aside: &mut Vec<Draft>) -> Draft {
    if typed.is_empty() {
        take_set_aside(set_aside).unwrap_or(typed)
    } else {
        typed
    }
}

impl Composer {
    /// The line that says a message is set aside. Amend's own is the checkbox's to bring back.
    fn render_set_aside(&self, cx: &mut Context<'_, Self>) -> Option<AnyElement> {
        if self.options.amend || self.set_aside.iter().all(Draft::is_empty) {
            return None;
        }
        let theme = cx.theme();
        Some(
            div()
                .debug_selector(|| "message-set-aside".into())
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .type_style(theme.typography.sm())
                .text_color(theme.colors.text_secondary)
                .child(div().flex_1().min_w_0().child("Another message is kept."))
                .child(
                    div().flex_none().child(
                        Button::new("switch-message", "Switch to it")
                            .ghost()
                            .size(ButtonSize::Sm)
                            .tooltip("It comes back by itself after this commit", None)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.switch_message(cx);
                            })),
                    ),
                )
                .into_any_element(),
        )
    }

    fn render_undo_row(oid: Oid, cx: &mut Context<'_, Self>) -> AnyElement {
        let theme = cx.theme();
        let short: String = oid.to_string().chars().take(7).collect();
        div()
            .debug_selector(|| "commit-undo-row".into())
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .type_style(theme.typography.sm())
            .text_color(theme.colors.text_secondary)
            .child(format!("Committed {short}"))
            .child(
                Button::new("undo-commit", "Undo")
                    .ghost()
                    .size(ButtonSize::Sm)
                    .on_click(|_, window, cx| {
                        window.dispatch_action(Box::new(UndoLastCommit), cx);
                    }),
            )
            .into_any_element()
    }
}

/// `commit.template`'s content without comment lines, if one is configured; a template that
/// cannot be read is logged and left out, so the composer still opens.
fn read_template(repository: &lycoris_git::Repository) -> Option<String> {
    repository.commit_template().unwrap_or_else(|error| {
        tracing::warn!(%error, "couldn't read the commit template");
        None
    })
}

impl Focusable for Composer {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.summary.focus_handle(cx)
    }
}

impl Render for Composer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        // The first frame with the message focused marks the commit box as used. Read here,
        // not from focus events, which a window only sends while it is active.
        if !self.engaged
            && (self.summary.focus_handle(cx).is_focused(window)
                || self
                    .description
                    .focus_handle(cx)
                    .contains_focused(window, cx))
        {
            cx.defer_in(window, |this, _, cx| this.engage(cx));
        }
        let co_authors = self.render_co_authors(cx);
        let amend = self.render_amend(cx);
        let button = self.render_button(window, cx);
        let undo = self.committed.map(|oid| Self::render_undo_row(oid, cx));
        let problem = self
            .problem
            .clone()
            .map(|problem| Self::render_problem(&problem, cx));
        let set_aside = self.render_set_aside(cx);
        let summary_hint = self.render_summary_hint(cx);
        let notes = {
            let composer = cx.weak_entity();
            notes::render(
                self.note_stack(cx),
                self.notes_fold,
                move |_, cx| {
                    composer
                        .update(cx, |composer, cx| {
                            composer.notes_fold = composer.notes_fold.toggled();
                            cx.notify();
                        })
                        .ok();
                },
                cx,
            )
        };
        let summary_completion = self.completion_popover(MessageField::Summary, cx);
        let description_completion = self.completion_popover(MessageField::Description, cx);
        let theme = cx.theme();
        let colors = theme.colors;
        let warning = self
            .options
            .amend
            .then(|| self.context.pushed_to.clone())
            .flatten();
        let options_button = IconButton::new("commit-options", IconName::Ellipsis)
            .size(IconButtonSize::Sm)
            .toggled(self.options_menu.is_some())
            .tooltip("Commit options", None)
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                this.open_options(window, cx);
            }));
        let active_options: Vec<&str> = [
            (self.options.no_verify, "Hooks bypassed"),
            (self.options.signoff, "Signed-off-by"),
            (self.options.allow_empty, "Empty allowed"),
        ]
        .into_iter()
        .filter_map(|(on, label)| on.then_some(label))
        .collect();
        let mut key_context = gpui::KeyContext::default();
        key_context.add("CommitEditor");
        if self.completion.open_in().is_some() {
            key_context.add("completing");
        }
        div()
            .id("composer")
            .debug_selector(|| "commit-composer".into())
            .key_context(key_context)
            .on_action(cx.listener(|this, _: &NextCompletion, _, cx| {
                this.completion.step(true);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &PreviousCompletion, _, cx| {
                this.completion.step(false);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &AcceptCompletion, window, cx| {
                let index = this.completion.highlighted();
                this.accept_completion_at(index, window, cx);
            }))
            .on_action(cx.listener(|this, _: &DismissCompletion, _, cx| {
                this.completion.close();
                cx.notify();
            }))
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &Commit, window, cx| this.commit(false, window, cx)))
            .on_action(
                cx.listener(|this, _: &CommitAndPush, window, cx| this.commit(true, window, cx)),
            )
            .on_action(cx.listener(Self::recall))
            .capture_action(cx.listener(Self::capture_paste))
            .flex()
            .flex_col()
            .gap_2()
            .pt_3()
            .px_4()
            .pb_4()
            .border_t(metrics::HAIRLINE)
            .border_color(colors.border_subtle)
            .children(notes)
            .child(
                div()
                    .relative()
                    .child(PopoverAnchor::new(self.summary.clone()).popover(summary_completion))
                    .children(summary_hint.map(|hint| {
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .right_2()
                            .flex()
                            .items_center()
                            .child(hint)
                    })),
            )
            .child(PopoverAnchor::new(self.description.clone()).popover(description_completion))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(co_authors)
                    .child(
                        div().flex().items_center().gap_1().child(amend).child(
                            PopoverAnchor::new(options_button)
                                .placement(PopoverPlacement::BelowEnd)
                                .popover(self.options_menu.clone()),
                        ),
                    ),
            )
            .children(set_aside)
            .when_some(warning, |column, remote| {
                column.child(
                    div()
                        .type_style(theme.typography.sm())
                        .text_color(colors.warning)
                        .child(format!(
                            "Already on {remote}; pushing will need a force push."
                        )),
                )
            })
            .when(self.context.detached && !self.options.amend, |column| {
                column.child(
                    div()
                        .debug_selector(|| "detached-warning".into())
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .type_style(theme.typography.sm())
                        .text_color(colors.warning)
                        // Short enough for one line beside the button in the narrow column; the
                        // commit button already names the commit it builds on.
                        .child(div().flex_1().min_w_0().child("Not on a branch."))
                        .child(
                            div().flex_none().child(
                            Button::new("detached-create-branch", "Create branch…")
                                .ghost()
                                .size(ButtonSize::Sm)
                                .on_click(|_: &ClickEvent, window, cx| {
                                    window.dispatch_action(
                                        Box::new(crate::branches::actions::CreateBranch {
                                            start: None,
                                        }),
                                        cx,
                                    );
                                }),
                            ),
                        ),
                )
            })
            .when(!active_options.is_empty(), |column| {
                column.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_x_3()
                        .type_style(theme.typography.sm())
                        .text_color(colors.text_tertiary)
                        .children(active_options),
                )
            })
            .child(button)
            .children(undo)
            .children(problem)
    }
}

impl std::fmt::Debug for Composer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Composer")
            .field("context", &self.context)
            .field("options", &self.options)
            .field("problem", &self.problem)
            .finish_non_exhaustive()
    }
}

/// Characters of the short SHA the commit button names while `HEAD` is detached.
const SHORT_SHA: usize = 7;

/// The commit button's text: "Commit 2 files to main", "Commit 1 file at a1b2c3d" (detached
/// `HEAD`: the commit the new one goes on), "Amend last commit", with the staged files the
/// filter hides counted.
fn button_label(context: &CommitContext, amend: bool) -> String {
    if amend {
        return "Amend last commit".to_owned();
    }
    let files = match context.staged {
        0 => "Commit".to_owned(),
        1 => "Commit 1 file".to_owned(),
        n => format!("Commit {n} files"),
    };
    let files = match &context.branch {
        Some(branch) => format!("{files} to {branch}"),
        None if context.detached => match context.head {
            Some(head) => format!("{files} at {}", head.short(SHORT_SHA)),
            None => format!("{files} (detached HEAD)"),
        },
        None => files,
    };
    if context.hidden_staged > 0 {
        format!("{files} ({} hidden by filter)", context.hidden_staged)
    } else {
        files
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signing_follows_git_config() {
        assert_eq!(Signing::from_config(false, Some("ssh")), None);
        assert_eq!(Signing::from_config(true, Some("ssh")), Some(Signing::Ssh));
        assert_eq!(Signing::from_config(true, None), Some(Signing::Gpg));
        assert_eq!(
            Signing::from_config(true, Some("x509")),
            Some(Signing::X509)
        );
    }

    #[test]
    fn the_button_names_where_the_commit_goes() {
        let mut context = CommitContext {
            staged: 2,
            branch: Some("main".into()),
            ..CommitContext::default()
        };
        assert_eq!(button_label(&context, false), "Commit 2 files to main");
        assert_eq!(button_label(&context, true), "Amend last commit");
        context.branch = None;
        context.detached = true;
        context.staged = 1;
        context.head = Some("a1b2c3d4e5f60718293a4b5c6d7e8f9012345678".parse().unwrap());
        assert_eq!(button_label(&context, false), "Commit 1 file at a1b2c3d");
        context.hidden_staged = 1;
        assert_eq!(
            button_label(&context, false),
            "Commit 1 file at a1b2c3d (1 hidden by filter)"
        );
        // An unborn branch has no name yet and is not detached.
        context.detached = false;
        context.hidden_staged = 0;
        context.staged = 0;
        assert_eq!(button_label(&context, false), "Commit");
    }

    #[test]
    fn amend_is_blocked_while_a_commit_waits_to_be_made_but_not_at_an_edit_stop() {
        let oid: Oid = "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678".parse().unwrap();
        let merge = Operation::Merge {
            heads: vec![oid],
            message: None,
        };
        assert_eq!(AmendBlock::of(&merge), Some(AmendBlock::Merge));
        let pick = |oid| Operation::CherryPick {
            oid,
            sequence: true,
        };
        assert_eq!(
            AmendBlock::of(&pick(Some(oid))),
            Some(AmendBlock::CherryPick)
        );
        assert_eq!(AmendBlock::of(&pick(None)), None, "between two picks");
        // An `edit` stop of a rebase is where a commit is amended; a stop on conflicts has
        // not made its commit yet, so amending would rewrite the commit below it.
        let rebase = |awaits_commit| Operation::Rebase {
            step: 1,
            total: 2,
            head_name: None,
            onto: Some(oid),
            stopped_at: Some(oid),
            awaits_commit,
        };
        assert_eq!(AmendBlock::of(&rebase(false)), None);
        assert_eq!(AmendBlock::of(&rebase(true)), Some(AmendBlock::Rebase));
        // git amends during a stopped revert too, folding the revert into the last commit.
        let revert = |oid| Operation::Revert {
            oid,
            sequence: false,
        };
        assert_eq!(AmendBlock::of(&revert(Some(oid))), Some(AmendBlock::Revert));
        assert_eq!(AmendBlock::of(&revert(None)), None, "between two reverts");
        assert_eq!(AmendBlock::of(&Operation::None), None);
        assert_ne!(AmendBlock::Merge.reason(), AmendBlock::CherryPick.reason());
    }
}
