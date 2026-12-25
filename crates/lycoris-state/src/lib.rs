//! The model layer: GPUI entities that hold application state, with no UI.
//!
//! It owns the `Workspace` (the open repositories and the active one), a `RepositoryModel`
//! entity per open repository (its latest status, refs and history snapshots, refreshed off the UI
//! thread), the per-repository write queue that serialises mutating git operations, the file
//! watcher plumbing (inotify via `notify`, debounced, suppressed while our own git process
//! runs), the GitHub session and sync service (stale-while-revalidate over the cache), the
//! notification centre that turns errors into user-facing notices, and undo over the
//! operation log.
//!
//! # Boundary
//!
//! - Renders nothing and knows no element types, windows, actions or keymaps.
//! - Calls engines only from background tasks; never blocks the UI thread.
//!
//! # Invariants
//!
//! - Latest wins: in-flight work lives in a `Task` field, and replacing it cancels the old one.
//! - Mutating operations for one repository run one at a time, in order; reads never wait for
//!   writes.
//! - Every user-facing failure becomes exactly one notice and one log line.
//!
//! # Repository state
//!
//! - [`Workspace`]: the repository list from the app database, the active repository and the
//!   warm budget ([`WARM_REPOSITORIES`]); adds, removes and locates repositories.
//! - [`RepositoryModel`]: one repository's [`RepoState`] and [`RepoSnapshot`] (head, status,
//!   branches, tags, remotes, stashes, operation in progress), scoped refreshes
//!   ([`RefreshScope`]), history pages (each resuming the walk the previous one stopped in)
//!   and diffs cached per snapshot generation, "Trust this folder", undo and redo.
//! - [`Job`] and [`RepositoryModel::enqueue`]: the write queue; a destructive job's oplog entry
//!   is recorded before it runs, and its outcome carries the entry for undo.
//! - [`TaskCenter`]: every job, queued, running and finished, with cancel and retry.
//! - [`DraftStore`]: unsent composer text (comments, replies, review summaries, new items,
//!   commit messages) in memory, written to the app database after typing stops.
//! - [`FsWatcher`]: one inotify instance for the app; each warm repository's events are
//!   classified ([`lycoris_git::classify`]), debounced (150 ms trailing, 1 s at most) and held
//!   while a job of that repository runs.
//!
//! # GitHub data
//!
//! - [`GitHubContext`] (session, cache, write queue, window activity, [`Capabilities`]) is what
//!   every GitHub feature builds on.
//! - [`ScopeSync`]: one [`GitHubScope`] rendered from the cache at once and revalidated (probe,
//!   then fetch) while shown, paused while hidden, offline, rate limited or signed out, with
//!   optimistic edits on top.
//! - [`GitHubWrites`]: every change to GitHub, one serial queue per account, recorded in the data
//!   database; a write left at quit comes back as [`WriteState::NotSent`] and is never retried
//!   on its own.
//! - [`Inbox`]: every account's notification threads, polled as often as GitHub's
//!   `X-Poll-Interval` allows with conditional requests, the subject states of the threads on
//!   screen, the user's writes shown at once, and [`InboxEvent::Arrived`] for new activity.

mod accounts;
mod github;
mod http;
mod jobs;
mod kept_refs;
mod notices;
mod repository;
mod session;
mod settings;
mod snapshot;
mod sync;
mod tasks;
mod undo;
pub mod wall_clock;
mod watcher;
mod workspace;
mod write_queue;
pub use kept_refs::{PULL_REQUEST_REF_AGE, Pruned, UNDO_KEEP, oplog_refs_to_release};

pub use accounts::{Account, AccountStatus, GhCli, GhCliCommand, TokenSource};
pub use github::FAILED_MAX_RETRY;
pub use github::UNAVAILABLE_RETRIES;
pub use github::base_refusal;
pub use github::{
    ActivityEvent, Capabilities, FetchContext, GitHubContext, GitHubScope, GitHubWrites, NewWrite,
    Partial, ProbeRequest, ScopeAnswer, ScopeEvent, ScopeProblem, ScopeSync, SubmittedWrite,
    WindowActivity, WriteEntry, WriteError, WriteEvent, WriteId, WriteState,
};
pub use github::{
    Arrival, Inbox, InboxEvent, InboxFilter, InboxProblem, InboxThread, InboxView, MAX_PAGES,
    MIN_POLL_INTERVAL, NotificationsScope, ReadHold, ReasonGroup, RepoKey, ThreadKey, arrivals,
    merge_listing, poll_delay, wants_next_page,
};
pub use github::{Blocker, StackLink, link_to_stack, stack_numbers};
pub use github::{
    CACHED_PULLS, DASHBOARD_INTERVAL, DashboardScope, MyPullGroup, PULL_LIST_INTERVAL,
    PULL_SEARCH_INTERVAL, PullList, PullListScope, PullQuery, PullTab, SEARCH_FRESH_FOR, is_unread,
    mark_pull_viewed, pull_views,
};
pub use github::{
    CACHED_ROWS, Completion, CompletionValues, ISSUE_DETAIL_INTERVAL, ISSUE_LIST_INTERVAL,
    IssueDetailScope, IssueDetailValue, IssueList, IssueListScope, IssueQuery, IssueTab, MAX_SLUG,
    QUALIFIERS, apply_completion, branch_name_for_issue, closing_reference, complete_qualifier,
    create_issue_branch, issue_branch_start, issue_for_branch, issue_link_key,
    link_branch_to_issue, load_issue_templates,
};
pub use github::{
    MAX_MERGE_POLL, MERGE_POLL, MergeJob, MergeJobEvent, MergeLine, MergeOffer, MergeRoute,
    MergeStatus, MergeTone, RECHECK_DELAYS, method_label, method_verb,
};
// An issue's linked branch.
pub use github::check_out_linked_branch;
pub use github::{
    COMMIT_CHECKS_POLL, CommitChecks, CommitChecksScope, JobAnnotation, RUN_DETAIL_POLL,
    RUN_LIST_ACTIVE_POLL, RUN_LIST_IDLE_POLL, RunDetail, RunDetailScope, RunList, RunListScope,
    RunWithJobs, WorkflowsScope, run_matches, submit_run_write,
};
pub use github::{
    Collaborators, PublishError, PublishRequest, Published, RepoList, RepoListState, github_remote,
    publish,
};
pub use github::{
    DETAIL_POLL, PullChange, PullCommitsScope, PullConversation, PullDetailScope,
    is_pending_comment, submit_pull_change,
};
pub use github::{
    JobLogRequest, LOG_MEMORY_BUDGET, LogError, load_job_log, load_step_log, recent_job_log,
    set_log_memory_budget,
};
pub use github::{
    PROGRESS_INTERVAL, Upload, UploadId, UploadProgress, UploadRefused, UploadState, Uploads,
    UploadsEvent,
};
pub use github::{ReviewThreadsScope, ReviewThreadsValue, ThreadChange, submit_thread_change};
pub use github::{RunListWatch, RunLists};
pub use github::{Seed, clear_github_memory};
pub use github::{TaskToggle, current_toggle, toggle_issue_task, toggle_pull_task};
pub use github::{WARM_SCOPES, warm_list_scopes, warm_scope};
pub use http::{AVATAR_MAX_AGE, AvatarClient};
pub use http::{AvatarHosts, GITHUB_AVATAR_HOST};
pub use jobs::{Job, JobContext, JobError, JobFailure, JobKind, JobOutcome, RecordError};
pub use lycoris_store::RemoteOnlyBranches;
pub use notices::{
    ACTION_TOAST_DURATION, InlineTarget, MAX_SECONDARY_ACTIONS, NewNotice, Notice, NoticeAction,
    NoticeCenter, NoticeEvent, NoticeId, Placement, Severity, TOAST_DURATION,
};
pub use repository::CommitGraphOffer;
pub use repository::KnownSignature;
pub use repository::{ReadError, RepoState, RepositoryEvent, RepositoryModel, Services};
pub use session::AUTHORIZE_SSO;
pub use session::RepositoryBinding;
pub use session::{
    Connectivity, CredentialPrompt, DeviceSignIn, DeviceSignInState, GitAccess, NEEDED_SCOPES,
    NetworkEnv, PromptId, Session, SessionEvent, SessionServices, SignInError, SignedIn,
};
pub use settings::SettingsModel;
pub use snapshot::{RefreshScope, RepoSnapshot};
pub use sync::{
    BranchState, BranchTarget, CHECKS_HIDDEN_INTERVAL, CHECKS_VISIBLE_INTERVAL,
    OFFLINE_FIRST_RETRY, OFFLINE_MAX_RETRY, OPEN_PULLS_MIN_AGE, OpenPullList, OpenPullsState,
    PULL_INTERVAL, SyncEvent, SyncService, SyncStatus,
};
pub use tasks::{FINISHED_KEPT, Retry, TaskCenter, TaskEntry, TaskId, TaskScope, TaskState};
pub use undo::{HISTORY_DEPTH, RestoreOutcome, STAGE_FOLD_WINDOW, UndoHistoryEntry, UndoOutcome};
pub use watcher::{FsWatcher, RepoWatcher, WatchEvent, WatcherError};
pub use workspace::{AddError, Added, Removal, WARM_REPOSITORIES, Workspace, WorkspaceEvent};
pub use write_queue::{REMOVE_LOCK_AND_RETRY, failed_output, is_index_lock_of, stale_index_lock};
mod branch_pins;
pub use branch_pins::BranchPins;
pub use lycoris_store::BranchSort;
mod drafts;
pub use drafts::{
    CommitDraft, CommitMessage, DRAFT_SAVE_DELAY, Draft, DraftItem, DraftKey, DraftSlot,
    DraftStore, DraftStoreEvent, GitHubDraftKey, ReleaseDraft,
};
pub use github::{
    PendingReview, PendingReviewEvent, PendingReviewScope, PendingReviewValue,
    is_unconfirmed_comment,
};
pub use github::{PullFilesScope, PullFilesValue, PullViewedScope, set_viewed};
// The choices of the lists' filter menus.
pub use github::{FILTER_OPTIONS_FRESH_FOR, FilterOptions, FilterOptionsScope};
// Hover cards.
pub use github::{HOVERCARD_CAPACITY, Hovercards, Known};
pub use github::{
    ItemSearch, SEARCH_CAPACITY, SEARCH_DEBOUNCE, SEARCH_MIN_INTERVAL, SEARCH_REFRESH,
    SearchResults,
};
// Saved replies for the composer's picker.
pub use github::{SavedReplies, SavedRepliesState};
// Actions: artifact downloads, deployment review, earlier attempts, running a workflow.
pub use github::{
    ActionsReadError, DispatchFormKey, cached_dispatch_trigger, load_dispatch_trigger,
    load_run_attempt, submit_deployment_review, submit_workflow_dispatch,
};
pub use github::{
    ArtifactRequest, AssetRequest, DOWNLOAD_PROGRESS_TICK, Destination, DownloadState, Downloads,
};
// History: search, the pull requests a commit belongs to.
pub use github::{COMMIT_PULLS_CAPACITY, CommitPulls, CommitPullsForgotten};
// Branch rules and forks.
pub use github::{
    BranchRulesCache, FORK_POLL_INTERVAL, FORK_POLL_LIMIT, ForkState, Forking, sync_fork,
};
pub use repository::{HistorySearch, SearchEnded, SearchUpdate};
// Config directory watch (live reload of keymap.toml and settings.toml).
mod config_watch;
pub use config_watch::{CONFIG_WATCH_DEBOUNCE, ConfigChange, ConfigWatcher, classify_event};
// Commit attribution and signing-key checks.
pub use github::{AccountIdentities, AccountIdentity};
// Worktree lists.
mod worktrees;
pub use worktrees::WorktreeLists;
// The Code screen's About column and the Releases screen.
pub use github::{
    ABOUT_FRESH_FOR, About, AboutScope, ContributorsScope, RELEASES_INTERVAL, Releases,
    ReleasesScope, TopContributors,
};
// Saving a release with its files.
pub use github::{
    LocalFile, NewReleaseJob, ReleaseDone, ReleaseFile, ReleaseFileId, ReleaseFileState,
    ReleaseJob, ReleaseJobId, ReleaseUploads, ReleaseUploadsEvent, SaveWrite,
};
// Moving a repository folder to the freedesktop trash.
mod trash;
pub use trash::move_to_trash;
