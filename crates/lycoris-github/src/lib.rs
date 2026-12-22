//! The GitHub API client: authentication, REST and GraphQL, conditional requests.
//!
//! [`Client`] talks to one [`Host`] with one [`Secret`] token. Its methods cover what the
//! app needs: the signed-in [`Viewer`] and its scopes, repository metadata and the user's
//! repositories (clone dialog), pull requests for a branch (title-bar indicator), open pull
//! requests with CI state (branch switcher), creating a pull request with reviewers and its
//! template, the CI [`CheckRollup`] of a commit and re-running failed jobs, Actions
//! [`WorkflowRun`]s (jobs, logs, artifacts and the [`RunWrite`] controls), and for creating
//! and publishing repositories the accounts a repository can belong to ([`Owner`]), creating
//! it ([`NewRepo`]), `.gitignore` templates and [`License`]s. The [`auth`] module gets tokens:
//! the OAuth device flow (client ID configurable per host), refresh, and the token printed by
//! the `gh` CLI.
//!
//! Requests go through the [`Transport`] trait. Production uses [`HttpTransport`], a thin
//! reqwest client (rustls with the aws-lc-rs provider, post-quantum key exchange preferred)
//! driven by a one-thread Tokio runtime owned by this crate; tests use [`ReplayTransport`] over
//! recorded, scrubbed responses (fixtures in `tests/fixtures/`). The replay transport is
//! always compiled, so this crate's own integration tests and its dependants' tests can use it
//! without a feature; nothing in the app references it, so the linker leaves it out of the
//! binary.
//!
//! # Pacing
//!
//! The app wraps its transport in a [`Scheduler`] (`schedule` module docs): per API host, at
//! most [`MAX_READS_IN_FLIGHT`] reads at once with the user's requests ([`Priority::User`])
//! before background polls, writes one at a time at least [`WRITE_SPACING`] apart, and GitHub's
//! rate-limit answers (`retry-after`, an exhausted budget, secondary limits from
//! [`SECONDARY_FIRST_WAIT`] doubling to [`SECONDARY_MAX_WAIT`]) held so later requests fail
//! fast as [`ApiError::RateLimited`] instead of being sent. Typed GraphQL operations
//! ([`GraphQlOperation`]) live as `.graphql` files under `src/graphql/`, each validated in tests
//! against GitHub's vendored public schema. Writes can also be described as plain data
//! ([`WriteRequest`]) so the caller can record them and send them later; [`Resend`] says what
//! sending one again would do when it may already have arrived.
//!
//! # Caching
//!
//! The client caches nothing. Endpoints that the app revalidates take the cached ETag and
//! return [`Fetched`]: a 304 (free of rate limit) is [`Fetched::NotModified`], anything else
//! comes back with the raw body for the caller to store, and [`FromBody`] decodes that body
//! again on the next start. GraphQL has no ETags; [`Client::probe`] asks a one-item REST page
//! conditionally first, and only a change sends the GraphQL query.
//!
//! # Boundary
//!
//! - No GPUI and no git. The only crate that talks to the network.
//! - Tokio never leaks out: the public API is runtime-agnostic futures.
//! - No persistence and no retries: the caller stores ETags and bodies through
//!   `lycoris-store`, serialises writes, and decides when to try again
//!   ([`ApiError::RateLimited`] carries the time).
//!
//! # Invariants
//!
//! - Tokens live in a [`Secret`] whose `Debug` and `Display` print `***`; the `Authorization`
//!   header is marked sensitive and request and response bodies are never printed, so no
//!   `Debug` output of a request, response or error contains a token.
//! - Logs and spans record the route template (`GET /repos/{owner}/{repo}/pulls`), never a URL.
//! - Path segments from callers (owner, name, branch) are percent-encoded, and pagination
//!   links are followed only to the host's own API, so the token never goes anywhere else.
//! - Wire enums that GitHub can extend are `#[non_exhaustive]` with an `Unknown` variant, or
//!   are mapped from strings with a fallback, so a new value never breaks decoding.
//!
//! # Threading
//!
//! All calls are async, `Send`, and cancel their request when their future is dropped. They
//! can be awaited from any executor (GPUI's included). [`Client`] is cheap to clone.

mod actions;
pub mod auth;
mod checks;
mod client;
mod comments;
mod deployments;
mod diffstat;
mod error;
mod graphql;
mod host;
mod http_transport;
mod image_hosts;
mod issue_templates;
mod issues;
mod labels;
mod merge;
mod node_id;
mod notifications;
mod older_servers;
mod pagination;
mod pulls;
mod pulls_list;
mod rate_limit;
mod replay;
mod repos;
mod resend;
mod review_threads;
mod schedule;
mod search;
mod secret;
mod stacks;
mod templates;
mod timeline;
mod transport;
mod users;

pub use actions::{
    Artifact, Job, RUNS_PER_PAGE, RunArtifacts, RunFilter, RunJobs, RunPage, RunState,
    RunValidators, RunWrite, StatusFilter, Step, Workflow, WorkflowRun,
};
pub use checks::{
    Annotation, AnnotationLevel, Check, CheckAnnotations, CheckCounts, CheckOutcome, CheckRollup,
    CheckRunDetail, CommitCheckRuns, CommitStatus, CommitStatuses, RollupState,
};
pub use client::{Client, Fetched, FromBody, Probe, WriteRequest};
pub use comments::{BodyOf, MAX_IMAGE_BYTES};
pub use diffstat::DiffStat;
pub use error::ApiError;
pub use graphql::{GraphQlOperation, OperationKind};
pub use host::{GITHUB_COM, Host, InvalidHost};
pub use http_transport::{HttpTransport, RuntimeClock, TransportInitError, TransportOptions};
pub use image_hosts::is_github_image_host;
pub use issue_templates::{
    CheckboxOption, ContactLink, FieldCommon, FieldValue, FormElement, IssueTemplate,
    IssueTemplates, MAX_TEMPLATE_BYTES, MAX_TEMPLATE_FILES, NO_RESPONSE, TEMPLATE_DIR,
    TemplateContent, TemplateFile, TemplateProblem, TextField, missing_required, render_form_body,
};
pub use issues::{
    CreatedIssue, IssueDetail, IssuePage, IssueSearch, IssueState, IssueStates, IssueSummary,
    IssueUpdate, IssueViewer, MAX_ISSUE_TIMELINE_PAGES, NewIssue, RepoPermission, StateChange,
    SubIssueProgress,
};
pub use labels::{Label, Milestone};
pub use merge::{
    AllowedMethods, AutoMerge, CheckTally, MergeAction, MergeAsync, MergeFacts, MergeMessage,
    MergeMethod, MergePermissions, MergeProgress, MergeRequest, MergeStateStatus, Mergeable,
    QueueEntry, QueueState,
};
pub use node_id::{CommentNodeId, PullNodeId, ReviewNodeId, ThreadNodeId};
pub use notifications::{
    NotificationPoll, NotificationThread, PollValidators, Reason, RunOutcome, Subject, SubjectKind,
    SubjectRef, SubjectState, SubjectStatus, SubjectTarget, ThreadId, WorkflowRunSubject,
};
pub use older_servers::{DocumentKind, ServerSchemas};
pub use pagination::{Page, PageCursor};
pub use pulls::reverted_pull_number;
pub use pulls::{AuthorAssociation, MAX_REVIEW_COMMENT_PAGES_TOTAL};
pub use pulls::{
    Conversation, MAX_TIMELINE_PAGES, NewPull, OpenPulls, PullDetail, PullHead, PullPermissions,
    PullState, PullStateChange, PullSummary, PullTemplate, PullUpdate, ReviewDecision, Reviewer,
    ReviewerState, Subscription,
};
pub use pulls_list::{
    CachedRow, ChecksSummary, PullListState, PullPage, PullProbe, PullRow, RowReview, RowReviewer,
};
pub use rate_limit::{RateLimit, RateResource};
pub use replay::{Exchange, FixtureError, ReplayTransport};
pub use repos::{NewRepo, Owner, OwnerKind, Permissions, Repo, RepoRef, RepoSummary};
pub use resend::Delivery;
pub use resend::Resend;
pub use review_threads::{
    DiffSide, HideReason, MAX_THREAD_PAGES, ReviewThread, ReviewThreads, THREAD_COMMENTS_PAGE,
    ThreadComment,
};
pub use schedule::{
    Clock, MAX_READS_IN_FLIGHT, ManualClock, SECONDARY_FIRST_WAIT, SECONDARY_MAX_WAIT, Scheduler,
    WRITE_SPACING,
};
pub use search::{DashboardSection, PullSearch};
pub use secret::Secret;
pub use stacks::{PullStack, RowStack, StackLayer, StackLookup, StackRecord};
pub use templates::{License, LicenseSummary};
pub use timeline::DeploymentState;
pub use timeline::{
    Actor, CloseReason, Comment, Event, EventKind, LabelRef, LockReason, PushedCommit, Reaction,
    ReactionContent, Reference, ReferenceState, RequestedReviewer, Review, ReviewComment,
    ReviewState, TimelineItem,
};
pub use transport::{BodyTooLarge, DEFAULT_MAX_BODY_BYTES};
pub use transport::{
    BoxError, InvalidToken, Priority, Request, RequestClass, Response, Transport, TransportError,
};
pub use users::{Scopes, UserSummary, Viewer};
mod reviews;
pub use deployments::Deployment;
pub use pulls::OpenPullsPage;
pub use pulls::{SuggestedReviewer, TeamSummary};
pub use reviews::{
    NewReviewThread, PendingComment, PendingReviewData, PendingReviewState, ReviewEvent,
    ReviewWriteAnswer,
};
// Suggested changes on GitHub.
mod commit_on_branch;
pub use commit_on_branch::{BranchCommit, committed_oid, is_stale_head};
// Files changed and viewed marks.
mod pull_files;
mod viewed;
pub use pull_files::{FileChange, MAX_FILE_PAGES, MAX_PULL_FILES, PullFile, PullFiles};
pub use viewed::{MAX_VIEWED_PAGES, ViewedFiles, ViewedState};
// Attachments.
mod uploads;
pub use uploads::{
    ATTACHMENT_TYPES, Attachment, AttachmentFile, AttachmentKind, MAX_UPLOAD_IMAGE_BYTES,
    MAX_UPLOAD_VIDEO_BYTES, UploadError,
};
// One side of a binary file for the media view of a diff.
mod raw_file;
pub use raw_file::RawFile;
// The search syntax as data, the lists' filter choices, filtered pages with counts.
mod filter_options;
mod filtered_search;
mod search_query;
pub use filter_options::RepoFilterOptions;
pub use filtered_search::{FilteredQueries, StateCounts};
pub use search_query::{
    Facts, Qualifier, SearchQuery, Sort, SortChoice, StateFilter, Term, Verdict, quote_value,
};
// Hover cards and telling issues from pull requests.
mod hovercards;
pub use hovercards::{ItemCard, ItemKind, UserCard};
// Search across repositories.
mod search_items;
pub use search_items::{SearchItem, SearchItemsPage};
// Saved replies for the composer's picker.
mod saved_replies;
pub use saved_replies::{MAX_SAVED_REPLIES, SavedReply};
// Actions: running a workflow by hand, deployment review, streamed downloads.
mod pending_deployments;
mod workflow_inputs;
pub use pending_deployments::{
    DeploymentReview, DeploymentReviewer, PendingDeployment, ReviewVerdict,
};
pub use replay::DOWNLOAD_CHUNK;
pub use transport::{
    DownloadProgress, DownloadProgressFn, DownloadSink, SinkFailed, SourceFailed, UploadProgressFn,
    UploadSource,
};
pub use workflow_inputs::{
    DispatchTrigger, DispatchedRun, InputKind, MAX_WORKFLOW_FILE_BYTES, WorkflowDispatch,
    WorkflowInput,
};
// History: the pull requests a commit belongs to.
mod commit_pulls;
pub use commit_pulls::CommitPull;
// Forks, branch rules and push-protection bypasses.
mod branch_rules;
mod forks;
mod push_protection;
pub use branch_rules::{BranchRule, BranchRules, NamePattern, PatternOperator};
pub use forks::{NewFork, SyncFork, SyncKind, SyncOutcome};
pub use push_protection::{BypassReason, BypassReceipt, PushProtectionBypass};
// Issue extras, comment edit history, lock.
mod comment_edits;
mod linked_branches;
mod lock;
pub use comment_edits::{CommentEdit, CommentEdits, MAX_COMMENT_EDITS};
pub use issues::{
    IssueFieldValue, IssueType, IssueTypeColor, LinkedBranch, PinnedIssues, RelatedIssue,
    RelatedIssues,
};
pub use linked_branches::NewLinkedBranch;
// Repository watch subscriptions.
mod subscription;
pub use subscription::RepositorySubscription;
// Account emails and public signing keys (module docs).
mod identity;
pub use identity::{AccountEmail, GpgKey, SshSigningKey, is_noreply};
// The Code screen's About column and README fallback, and the Releases screen.
mod about;
mod contents;
mod releases;
pub use about::{CONTRIBUTORS_SHOWN, Contributor, Contributors, RepoAbout};
pub use contents::{MAX_README_BYTES, MAX_RENDERED_BYTES};
pub use releases::{
    ArchiveFormat, GeneratedNotes, NotesRequest, RELEASES_PAGE, Release, ReleaseAsset, ReleaseForm,
    ReleaseId, ReleasesPage, SavedRelease,
};
// The files uploaded to a release, and downloads the API redirects.
mod redirected_download;
mod release_assets;
pub use release_assets::{
    AssetError, AssetFile, AssetId, MAX_ASSET_BYTES, Settled, StoredAsset, safe_file_name,
};
// Template repositories.
mod repo_templates;
pub use repo_templates::{
    CreatedFromTemplate, MAX_TEMPLATE_PAGES, NewFromTemplate, TemplateOwner, TemplateRepositories,
    TemplateRepository, TemplateVisibility,
};
