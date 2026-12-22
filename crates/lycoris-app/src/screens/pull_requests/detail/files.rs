//! The Files tab: what a pull request changes, as a file tree beside the
//! shared [`DiffPane`].
//!
//! - **Sources.** The file list is GitHub's (`PullFilesScope`: cached, so it is drawn in the
//!   tab's first frame), and each file's diff comes from its patch. When the pull request's
//!   base repository is the active repository, the clone takes over: the head is fetched into
//!   `refs/lycoris/pr/<n>` when missing, with the base branch (a network job in the task
//!   centre). The clone lists the picked commits' files without building any patch (`git
//!   diff --name-status`), counts their lines after the list is drawn (`--numstat`), and
//!   reads each file's patch alone when it is shown, through the repository model's diff
//!   cache, so a pull request of thousands of files draws as fast as a small one, never holds
//!   its whole diff, and showing a file again never reads it twice. "All commits" is the head
//!   against its merge base with GitHub's base commit (`baseRefOid`), never with the clone's
//!   remote-tracking ref, which can be behind a base the branch merged in. Until git answers, GitHub's list stays on screen.
//! - **The 3,000-file cap.** GitHub lists at most 3,000 files; a capped listing says so above
//!   the tree, with the pull request's real count, unless the clone shows the whole diff.
//! - **Tree** (`tree.rs`): folders with their file and line counts, collapsible; a filter
//!   field narrows it to matching paths. Each file has a "Viewed" checkbox; `V` ticks the
//!   selected file and moves to the next one. Ticks are optimistic: they show in the same
//!   frame and are sent as `markFileAsViewed` / `unmarkFileAsViewed` through `GitHubWrites`
//!   (`PullViewedScope`); a refusal unticks the file and says why.
//! - **Commit picker** (`picker.rs`): "All commits", one commit, a range (Shift+click the
//!   last commit of it) or everything since a commit the viewer reviewed. Picking needs the
//!   clone; without it the picker says so and GitHub's whole-pull-request list stays.
//! - **For other features**: [`PullFilesView::for_pull`] builds the tab for any pull request
//!   and range; [`PullFilesView::diff_view`] and [`PullFilesView::set_annotator`] let review
//!   threads sit in the diff, and [`PullFilesEvent`] reports the file shown and the lines
//!   picked for a new comment. [`OpenPullCommit`] opens a commit of the shown pull request in
//!   this tab.
//! - **Review threads** (`threads.rs`): [`PullFilesView::set_threads`] draws a pull request's
//!   threads under their lines, with the thread filter bar in the toolbar. Inside the detail,
//!   the first time the tab is shown it sends [`PullFilesEvent::Shown`] and the detail hands
//!   it the threads its conversation draws, so both follow one filter.
//! - **New comments on lines** (`comment.rs`): a range picked on the line numbers (the "+"
//!   on hover), `Shift+C` ([`CommentOnLines`]) or the diff menu's "Comment on lines …" opens
//!   the review composer under the lines; it adds to the pending review the detail hands over
//!   ([`PullFilesView::set_pending_review`]), or posts a single comment, and pending comments
//!   show under their lines.
//! - **Threads and comments under a commit range** (`anchor.rs`): GitHub knows only the lines
//!   of the whole pull request at its head, so with one commit, a run of them or "Since your
//!   last review" shown, git relates the shown file to the whole pull request off the UI
//!   thread. Threads and pending comments then sit where their line is certain, and a new
//!   comment is sent for the same line at the head, or refused in words under it.
//!
//! # Threading
//!
//! Building the tree, parsing a patch and asking git which commits to diff all run off the UI
//! thread, each in a task kept in a field (latest wins). Drawing only reads what they left.

mod anchor;
mod comment;
mod picker;
mod source;
mod threads;
mod tree;

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use bstr::BString;
use gpui::{
    Action, AnyElement, App, AppContext as _, ClickEvent, Context, Entity, EventEmitter,
    FocusHandle, Focusable, InteractiveElement as _, IntoElement, ParentElement as _, Pixels,
    Render, SharedString, Styled as _, Subscription, Task, UniformListScrollHandle, Window,
    actions, div, prelude::FluentBuilder as _, uniform_list,
};
use lycoris_assets::IconName;
use lycoris_git::{Interrupt, RemoteRepo};
use lycoris_github::{FileChange, MAX_PULL_FILES, PullDetail, PullFiles, PushedCommit};
use lycoris_state::{
    PendingReview, PullCommitsScope, PullFilesScope, PullViewedScope, RepositoryModel, ScopeEvent,
    ScopeSync, set_viewed,
};
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::{
    Annotation, Button, ButtonSize, CheckState, Checkbox, DiffStat, DiffView, DiffViewEvent, Icon,
    LineRef, ListRow, RowSelection, StatusLetter, StyledExt as _, TextInput, TextInputEvent,
};

use crate::commands::{Availability, Category, Command, CommandRegistry};
use crate::diff_pane::{DiffFile, DiffPane, DiffPaneEvent, DiffSource};
use crate::pull_requests::context::github_repo;
use crate::{AppState, github_status};

pub use comment::{ADD_REVIEW_COMMENT, ADD_SINGLE_COMMENT, MAY_NOT_BE_SENT};
use source::{LocalDiff, LocalPull, Resolved, RestDiff};
pub use tree::{FileEntry, TreeRow};

pub use super::commits::CopySha;

actions!(
    pull_requests,
    [
        /// Shows the Files tab of the pull request detail (Alt+4).
        ShowFiles,
        /// Ticks the selected file of the Files tab as viewed and moves to the next file, or
        /// unticks it (`V`).
        ToggleViewed,
        /// Opens the review composer under the line cursor's line, or the range Shift+↑/↓
        /// picked, in the Files tab's diff (`Shift+C`).
        CommentOnLines,
    ]
);

/// Opens commit `oid` of pull request `number` of `repo` in its detail's Files tab: the
/// commit's own diff, through the clone. A review thread's commit link dispatches it.
///
/// Dispatched in code only (it carries data), so it cannot be built from a keymap file.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Action)]
#[action(namespace = pull_requests, no_json)]
pub struct OpenPullCommit {
    /// The hosted repository: host, owner and name.
    pub repo: RemoteRepo,
    /// The pull request's number.
    pub number: u64,
    /// The commit (full id).
    pub oid: String,
}

/// The commits whose changes the tab shows.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum CommitRange {
    /// Every commit: the head against its merge base with the base branch, as GitHub shows a
    /// pull request.
    #[default]
    All,
    /// One commit against its parent.
    One(String),
    /// From the first commit (its parent, really) through the last, in the pull request's
    /// order.
    Range {
        /// The oldest commit included.
        first: String,
        /// The newest commit included.
        last: String,
    },
    /// Everything after this commit, through the head ("since your last review").
    Since(String),
}

/// What the tab tells its host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PullFilesEvent {
    /// File `path`'s diff is in the view (after selecting it, or after its source changed).
    FileShown {
        /// The file's path after the change.
        path: String,
    },
    /// Lines `start` through `end` of file `path` were picked for a comment.
    LinesSelected {
        /// The file's path.
        path: String,
        /// The first line picked.
        start: LineRef,
        /// The last line picked.
        end: LineRef,
    },
    /// The picked commits changed.
    RangeChanged(CommitRange),
    /// The tab became visible.
    Shown,
}

/// Builds the annotations of one file for the diff view: review threads and their markers.
pub type Annotator = Rc<dyn Fn(&str, &mut App) -> Vec<Annotation>>;

/// The pull request facts the tab needs from the detail.
#[derive(Clone, Debug, PartialEq, Eq)]
struct PullFacts {
    /// The node id the viewed mutations take.
    id: String,
    /// The head commit.
    head: String,
    /// The base branch.
    base: String,
    /// The base commit GitHub compares the head with; empty when unknown.
    base_oid: String,
    /// Files changed, as GitHub counts them (beyond its 3,000-file listing).
    changed_files: u64,
}

/// Where the shown list and diffs come from.
#[derive(Clone, Debug)]
enum Shown {
    /// Nothing yet.
    Nothing,
    /// GitHub's listing, of this scope generation.
    Rest(u64, Arc<PullFiles>),
    /// The clone's diff.
    Local {
        model: Entity<RepositoryModel>,
        diff: LocalDiff,
    },
}

/// Which diff is on screen, or on its way there.
#[derive(Clone, Debug, PartialEq, Eq)]
struct OnScreen {
    range: CommitRange,
    path: String,
    /// The clone's diff it is from; `None` for GitHub's patch.
    diff: Option<LocalDiff>,
}

/// Where the shown file's lines are in the whole pull request (`anchor.rs`).
struct Anchored {
    /// The diff on screen this is about.
    of: OnScreen,
    /// The pull request's ends it was read for.
    pull: LocalPull,
    /// `None` when git could not say.
    anchors: Option<Rc<anchor::Anchors>>,
}

/// The clone's side of the tab.
#[derive(Debug, Default)]
enum Local {
    /// Not asked yet (the tab was not shown, or the pull request is not known yet).
    #[default]
    Idle,
    /// Asking git which commits to diff, or reading the diff.
    Working,
    /// Fetching the pull request's head into the clone.
    Fetching,
    /// The clone cannot help: not the active repository, or git could not say.
    Unavailable,
    /// The clone's diff is shown.
    Ready,
}

/// The Files tab of one pull request.
pub struct PullFilesView {
    repo: RemoteRepo,
    number: u64,
    focus: FocusHandle,
    range: CommitRange,
    files_sync: Entity<ScopeSync<PullFilesScope>>,
    viewed_sync: Entity<ScopeSync<PullViewedScope>>,
    /// The pull request's commits, for the picker (shared with the Commits tab when hosted
    /// in the detail).
    commits: Option<Entity<ScopeSync<PullCommitsScope>>>,
    /// The viewer's last reviewed commit, when known ("since your last review").
    last_review: Option<String>,
    pull: Option<PullFacts>,
    shown_from: Shown,
    /// The commits `shown_from` shows: `range`, once its files are known.
    shown_range: CommitRange,
    /// The diff the view has now, once it was read.
    loaded: Option<OnScreen>,
    /// What git found for the diff on screen of a range that is not "All commits".
    anchored: Option<Anchored>,
    /// The commits around the shown range, kept from file to file.
    ends: Option<Arc<anchor::Ends>>,
    /// Lines picked for a comment before their diff or its anchors were read.
    wanted: Option<(LineRef, LineRef)>,
    entries: Arc<Vec<FileEntry>>,
    rows: Arc<Vec<TreeRow>>,
    /// File indices in tree order (collapsed folders included), for next and previous.
    order: Arc<Vec<usize>>,
    collapsed: HashSet<String>,
    filter: Entity<TextInput>,
    /// The selected file's path.
    selected: Option<String>,
    pane: Entity<DiffPane>,
    local: Local,
    /// The head and base commits fetched for once (a second miss is not fetched again).
    fetched: Option<LocalPull>,
    /// Parsed patches by path, for the listing they came from.
    rest_diffs: HashMap<String, RestDiff>,
    /// The clone's lists with their line counts, by the diff they list: commits never change,
    /// so picking commits already shown lists them again without asking git (counting the
    /// lines of a large pull request takes git a second).
    local_lists: HashMap<LocalDiff, Arc<Vec<FileEntry>>>,
    /// The selected file's patch has no diff GitHub can show.
    too_large: bool,
    picker_open: bool,
    annotator: Option<Annotator>,
    /// The review threads drawn in the diff ([`PullFilesView::set_threads`]).
    threads: Option<threads::FileThreads>,
    /// New comments on lines: the composer and the pending comments (`comment.rs`).
    comments: comment::LineComments,
    threads_changed: Option<Subscription>,
    error: Option<SharedString>,
    shown: bool,
    scroll: UniformListScrollHandle,
    rows_task: Option<Task<()>>,
    local_task: Option<Task<()>>,
    diff_task: Option<Task<()>>,
    anchor_task: Option<Task<()>>,
    sending: Vec<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<PullFilesEvent> for PullFilesView {}

impl std::fmt::Debug for PullFilesView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PullFilesView")
            .field("repo", &self.repo)
            .field("number", &self.number)
            .field("range", &self.range)
            .finish_non_exhaustive()
    }
}

/// Registers the tab's commands (their keys work inside the pull request detail).
pub(crate) fn init(cx: &mut App) {
    for command in [
        Command::new(ShowFiles, "Show files changed", Category::PullRequests)
            .synonyms(&["files changed", "pull request diff", "review files"])
            .available(Availability::InFocus),
        Command::new(ToggleViewed, "Mark file as viewed", Category::PullRequests)
            .synonyms(&["viewed", "unmark viewed", "next file"])
            .available(Availability::InFocus),
        Command::new(CommentOnLines, "Comment on lines", Category::PullRequests)
            .synonyms(&["review comment", "comment on line", "suggest change"])
            .available(Availability::InFocus),
        Command::new(CopySha, "Copy commit SHA", Category::PullRequests)
            .synonyms(&["copy commit id", "copy hash"])
            .available(Availability::InFocus),
    ] {
        CommandRegistry::register(command, cx);
    }
}

impl PullFilesView {
    /// The Files tab of pull request `number` of `repo`, showing `range`. Cached data is read
    /// at once; nothing is asked of GitHub or git until it is shown
    /// ([`PullFilesView::set_shown`]), and the clone takes part once the pull request is known
    /// ([`PullFilesView::set_pull`]).
    pub fn for_pull(
        repo: RemoteRepo,
        number: u64,
        range: CommitRange,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let context = AppState::global(cx).github.clone();
        let files_sync = cx.new(|cx| {
            ScopeSync::new(
                PullFilesScope {
                    repo: repo.clone(),
                    number,
                },
                context.clone(),
                cx,
            )
        });
        let viewed_sync = cx.new(|cx| {
            ScopeSync::new(
                PullViewedScope {
                    repo: repo.clone(),
                    number,
                },
                context,
                cx,
            )
        });
        let filter = cx.new(|cx| {
            TextInput::new(window, cx)
                .search()
                .placeholder("Filter files")
        });
        let pane = cx.new(|cx| DiffPane::new(window, cx));
        pane.update(cx, |pane, _| {
            pane.set_comment_lines(Some(Box::new(CommentOnLines)));
        });
        let view = pane.read(cx).view().clone();
        view.update(cx, |view, cx| view.set_range_selection(true, cx));
        let subscriptions = vec![
            cx.subscribe(&files_sync, |this, _, event: &ScopeEvent, cx| {
                if matches!(event, ScopeEvent::Changed) {
                    this.files_changed(cx);
                }
            }),
            cx.subscribe(&viewed_sync, |this, _, event: &ScopeEvent, cx| {
                if let ScopeEvent::WriteFailed { error, .. } = event {
                    this.error = Some(error.to_string().into());
                }
                cx.notify();
            }),
            cx.subscribe(&filter, |this, _, event: &TextInputEvent, cx| {
                if matches!(event, TextInputEvent::Changed) {
                    this.rebuild_rows(cx);
                }
            }),
            cx.subscribe_in(
                &pane,
                window,
                |this, _, event: &DiffPaneEvent, window, cx| match event {
                    DiffPaneEvent::Loaded => this.file_loaded(window, cx),
                    DiffPaneEvent::NextFile => this.step_file(1, cx),
                    DiffPaneEvent::PreviousFile => this.step_file(-1, cx),
                },
            ),
            cx.subscribe_in(
                &view,
                window,
                |this, _, event: &DiffViewEvent, window, cx| {
                    if let DiffViewEvent::LinesSelected { start, end } = event
                        && let Some(path) = this.selected.clone()
                    {
                        cx.emit(PullFilesEvent::LinesSelected {
                            path,
                            start: *start,
                            end: *end,
                        });
                        this.open_comment(*start, *end, window, cx);
                    }
                },
            ),
        ];
        let comments = comment::LineComments::new(repo.clone(), number);
        let mut tab = Self {
            repo,
            number,
            focus: cx.focus_handle(),
            range,
            files_sync,
            viewed_sync,
            commits: None,
            last_review: None,
            pull: None,
            shown_from: Shown::Nothing,
            shown_range: CommitRange::All,
            loaded: None,
            anchored: None,
            ends: None,
            wanted: None,
            entries: Arc::default(),
            rows: Arc::default(),
            order: Arc::default(),
            collapsed: HashSet::new(),
            filter,
            selected: None,
            pane,
            local: Local::Idle,
            fetched: None,
            rest_diffs: HashMap::new(),
            local_lists: HashMap::new(),
            too_large: false,
            picker_open: false,
            annotator: None,
            threads: None,
            threads_changed: None,
            comments,
            error: None,
            shown: false,
            scroll: UniformListScrollHandle::new(),
            rows_task: None,
            local_task: None,
            diff_task: None,
            anchor_task: None,
            sending: Vec::new(),
            _subscriptions: subscriptions,
        };
        tab.files_changed(cx);
        tab
    }

    /// Uses `commits` (the Commits tab's scope) for the picker instead of reading them again.
    pub(crate) fn set_commits(
        &mut self,
        commits: Entity<ScopeSync<PullCommitsScope>>,
        cx: &mut Context<'_, Self>,
    ) {
        cx.observe(&commits, |_, _, cx| cx.notify()).detach();
        self.commits = Some(commits);
    }

    /// The pull request as the detail read it: its head, base and node id. A moved head
    /// re-reads the clone's diff while shown.
    pub fn set_pull(&mut self, pull: &PullDetail, cx: &mut Context<'_, Self>) {
        self.set_head(
            &pull.id,
            &pull.head.sha,
            &pull.base,
            &pull.base_oid,
            pull.changed_files,
            cx,
        );
    }

    /// The pull request's node id (`id`, for the viewed marks), head commit, base branch,
    /// the base commit GitHub compares with (`base_oid`, empty when unknown) and the number of
    /// files GitHub says it changes, for a host that has them without the detail
    /// ([`PullFilesView::set_pull`] is the detail's way). A moved head or base re-reads the
    /// clone's diff while shown.
    pub fn set_head(
        &mut self,
        id: &str,
        head: &str,
        base: &str,
        base_oid: &str,
        changed_files: u64,
        cx: &mut Context<'_, Self>,
    ) {
        let facts = PullFacts {
            id: id.to_owned(),
            head: head.to_owned(),
            base: base.to_owned(),
            base_oid: base_oid.to_owned(),
            changed_files,
        };
        if self.pull.as_ref() == Some(&facts) {
            return;
        }
        let moved = self.pull.as_ref().is_none_or(|old| {
            old.head != facts.head || old.base != facts.base || old.base_oid != facts.base_oid
        });
        self.pull = Some(facts);
        if moved {
            self.local = Local::Idle;
            self.local_task = None;
            if self.shown {
                self.resolve_local(cx);
            }
        }
        cx.notify();
    }

    /// The viewer's last reviewed commit, which offers "Since your last review" in the picker.
    pub fn set_last_review(&mut self, oid: Option<String>, cx: &mut Context<'_, Self>) {
        self.last_review = oid;
        cx.notify();
    }

    /// The tab became visible (`true`) or hidden: only a shown tab asks GitHub and git.
    pub fn set_shown(&mut self, shown: bool, cx: &mut Context<'_, Self>) {
        if self.shown == shown {
            return;
        }
        self.shown = shown;
        self.files_sync
            .update(cx, |sync, cx| sync.set_shown(shown, cx));
        self.viewed_sync
            .update(cx, |sync, cx| sync.set_shown(shown, cx));
        if shown && matches!(self.local, Local::Idle) {
            self.resolve_local(cx);
        }
        if shown {
            cx.emit(PullFilesEvent::Shown);
        }
    }

    /// Asks GitHub for the files and the marks again (F5), each once read: a tab never opened
    /// is read when it first shows.
    pub fn refresh(&mut self, cx: &mut Context<'_, Self>) {
        self.files_sync.update(cx, |sync, cx| {
            if super::read_so_far(sync) {
                sync.refresh(cx);
            }
        });
        self.viewed_sync.update(cx, |sync, cx| {
            if super::read_so_far(sync) {
                sync.refresh(cx);
            }
        });
    }

    /// The commits shown.
    pub fn range(&self) -> &CommitRange {
        &self.range
    }

    /// Shows `range`'s changes.
    pub fn set_range(&mut self, range: CommitRange, cx: &mut Context<'_, Self>) {
        self.picker_open = false;
        if self.range == range {
            cx.notify();
            return;
        }
        self.range = range.clone();
        self.local = Local::Idle;
        self.local_task = None;
        self.wanted = None;
        self.comments.clear_refusal();
        if self.range == CommitRange::All {
            self.shown_from = Shown::Nothing;
            self.files_changed(cx);
        }
        if self.shown {
            self.resolve_local(cx);
        }
        cx.emit(PullFilesEvent::RangeChanged(range));
        cx.notify();
    }

    /// The diff view, for annotations (review threads) and their keys.
    pub fn diff_view(&self, cx: &App) -> Entity<DiffView> {
        self.pane.read(cx).view().clone()
    }

    /// The diff pane, for its context menu.
    pub fn diff_pane(&self) -> &Entity<DiffPane> {
        &self.pane
    }

    /// What the diff pane reads from the clone for the selected file; `None` while the diff
    /// comes from GitHub's listing.
    pub fn diff_file(&self, cx: &App) -> Option<DiffFile> {
        self.pane.read(cx).file().cloned()
    }

    /// Builds each shown file's annotations with `annotator` from now on, and for the file
    /// shown now.
    pub fn set_annotator(&mut self, annotator: Option<Annotator>, cx: &mut Context<'_, Self>) {
        self.annotator = annotator;
        self.refresh_annotations(cx);
    }

    /// Draws `threads` under their lines in each shown file (see `threads.rs`), with their
    /// filter bar in the toolbar; `None` draws none.
    pub fn set_threads(
        &mut self,
        threads: Option<Entity<crate::review::ReviewThreads>>,
        cx: &mut Context<'_, Self>,
    ) {
        self.threads_changed = threads.as_ref().map(|threads| {
            cx.subscribe(
                threads,
                |this, _, _: &crate::review::ReviewThreadsEvent, cx| {
                    this.refresh_annotations(cx);
                    cx.notify();
                },
            )
        });
        self.threads = threads.map(threads::FileThreads::new);
        self.refresh_annotations(cx);
        cx.notify();
    }

    /// The review threads drawn in the diff, if any.
    pub fn threads(&self) -> Option<&Entity<crate::review::ReviewThreads>> {
        self.threads.as_ref().map(threads::FileThreads::entity)
    }

    /// Builds the shown file's annotations again (the threads changed): its review threads
    /// and pending comments (under a commit range, those whose line is certain there), the
    /// open composer, and what the annotator adds.
    pub fn refresh_annotations(&mut self, cx: &mut Context<'_, Self>) {
        let Some(path) = self.selected.clone() else {
            return;
        };
        let mut annotations = Vec::new();
        let anchors = self.anchors();
        let placing = if self.range == CommitRange::All {
            Some(anchor::Placing::Whole(&path))
        } else {
            anchors.as_deref().map(anchor::Placing::Part)
        };
        if let Some(placing) = placing {
            let pending = self.comments.pending_ids(cx);
            if let Some(threads) = self.threads.as_mut() {
                annotations = threads.annotations(placing, &pending, cx);
            }
            let listed = self
                .threads
                .as_ref()
                .and_then(|threads| threads.entity().read(cx).threads().cloned());
            annotations.extend(self.comments.annotations(placing, listed.as_ref(), cx));
        }
        if self.range == self.shown_range {
            annotations.extend(self.comments.written_here(&self.range, &path));
        }
        if let Some(annotator) = self.annotator.clone() {
            annotations.extend(annotator(&path, cx));
        }
        let view = self.diff_view(cx);
        view.update(cx, |view, cx| view.set_annotations(annotations, cx));
    }

    /// Comments go into `pending` (the detail's pending review), and its comments on lines are
    /// drawn under them as pending.
    #[expect(
        clippy::used_underscore_binding,
        reason = "the subscriptions are held, never read"
    )]
    pub fn set_pending_review(
        &mut self,
        pending: Entity<PendingReview>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self._subscriptions
            .push(cx.subscribe_in(&pending, window, comment::on_pending_event));
        self._subscriptions
            .push(cx.observe(&pending, |this, _, cx| {
                this.comments.sync_single(cx);
                this.refresh_annotations(cx);
            }));
        self.comments.set_pending(pending);
        self.read_anchors(window, cx);
        self.refresh_annotations(cx);
    }

    /// The diff the tab is showing, or reading to show.
    fn on_screen(&self) -> Option<OnScreen> {
        let diff = match &self.shown_from {
            Shown::Nothing => return None,
            Shown::Rest(..) => None,
            Shown::Local { diff, .. } => Some(*diff),
        };
        Some(OnScreen {
            range: self.shown_range.clone(),
            path: self.selected.clone()?,
            diff,
        })
    }

    /// Where the lines of the file on screen are in the whole pull request, once git said.
    fn anchors(&self) -> Option<Rc<anchor::Anchors>> {
        self.anchored
            .as_ref()
            .filter(|anchored| self.range == self.shown_range && self.is_current(anchored))
            .and_then(|anchored| anchored.anchors.clone())
    }

    /// Whether `anchored` is about the diff on screen and the pull request as it is now.
    fn is_current(&self, anchored: &Anchored) -> bool {
        Some(&anchored.of) == self.on_screen().as_ref()
            && Some(&anchored.pull) == self.ends_now().as_ref()
    }

    /// The pull request's head and base commit, as the clone is asked about them.
    fn ends_now(&self) -> Option<LocalPull> {
        self.pull.as_ref().map(|pull| LocalPull {
            head: pull.head.clone(),
            base: pull.base_oid.clone(),
        })
    }

    /// Whether the diff in the view is the picked one, and what git says of its lines is known
    /// (needed for every range but "All commits").
    fn lines_known(&self) -> bool {
        let on_screen = self.on_screen();
        self.range == self.shown_range
            && on_screen.is_some()
            && self.loaded == on_screen
            && (self.range == CommitRange::All
                || self
                    .anchored
                    .as_ref()
                    .is_some_and(|anchored| self.is_current(anchored)))
    }

    /// Where GitHub gets a comment on `lines` of the diff on screen, `file`.
    fn target(
        &self,
        file: &lycoris_diff::FileDiff,
        lines: &comment::CommentLines,
    ) -> Result<comment::Target, anchor::Refused> {
        if lines.range == CommitRange::All {
            if !comment::in_one_hunk(file, lines.start, lines.end) {
                return Err(anchor::Refused::OutsidePull);
            }
            let head = match &self.shown_from {
                // The head the clone's diff was read at, even if a newer one is known since.
                Shown::Local {
                    diff: LocalDiff::Range { to, .. },
                    ..
                } => to.to_string(),
                // GitHub's list may be older than the head too, and says which one it is of.
                shown => match shown {
                    Shown::Rest(_, files) => files.head.clone(),
                    _ => None,
                }
                .or_else(|| self.pull.as_ref().map(|pull| pull.head.clone()))
                .unwrap_or_default(),
            };
            return Ok(comment::Target {
                lines: lines.clone(),
                head,
            });
        }
        let anchors = self.anchors().ok_or(anchor::Refused::Unknown)?;
        let (path, start, end) = anchors.github(file, lines.start, lines.end)?;
        Ok(comment::Target {
            lines: comment::CommentLines {
                range: CommitRange::All,
                path,
                start,
                end,
            },
            head: anchors.head().to_owned(),
        })
    }

    /// The text a suggested change on `target` starts from: the lines at the head.
    fn suggestion(
        &self,
        file: &lycoris_diff::FileDiff,
        target: &comment::Target,
    ) -> Option<String> {
        let (start, end) = (target.lines.start, target.lines.end);
        if self.range == CommitRange::All {
            return comment::suggested_lines(file, start, end);
        }
        comment::suggested_lines(self.anchors()?.whole()?, start, end)
    }

    /// Opens the review composer under lines `start` through `end` of the shown file (a range
    /// picked in the diff). Returns `false` when GitHub takes no comment on them, which is
    /// said under the lines, or while git is still finding out where they are in the whole
    /// pull request; the composer opens once it has.
    pub fn open_comment(
        &mut self,
        start: LineRef,
        end: LineRef,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> bool {
        let Some(pending) = self.comments.pending().cloned() else {
            return false;
        };
        let Some(path) = self.selected.clone() else {
            return false;
        };
        self.wanted = None;
        if !self.lines_known() {
            self.wanted = Some((start, end));
            return false;
        }
        let view = self.diff_view(cx);
        let Some(file) = view.read(cx).file().cloned() else {
            return false;
        };
        let lines = comment::CommentLines {
            range: self.range.clone(),
            path,
            start,
            end,
        };
        let host = cx.entity();
        let target = match self.target(&file, &lines) {
            Ok(target) => target,
            Err(why) => {
                view.update(cx, DiffView::clear_line_range);
                self.comments.refuse(lines, why, &host, cx);
                self.refresh_annotations(cx);
                cx.notify();
                return false;
            }
        };
        let suggestion = self.suggestion(&file, &target);
        self.comments
            .open(lines, target, suggestion, None, &host, window, cx);
        // Every comment needs the pull request's node id and head (and a single comment
        // whether a review is pending): read the review once if it never was.
        if !pending.read(cx).is_ready(cx) {
            let sync = pending.read(cx).sync().clone();
            sync.update(cx, ScopeSync::refresh);
        }
        self.refresh_annotations(cx);
        cx.notify();
        true
    }

    /// The diff's focus handle while a file's diff is shown (the detail's F6 pane).
    pub fn diff_focus(&self, cx: &App) -> Option<FocusHandle> {
        let view = self.diff_view(cx);
        let shown = self.selected.is_some() && view.read(cx).file().is_some();
        shown.then(|| view.focus_handle(cx))
    }

    /// The open review composer under lines of the diff, if any.
    pub fn comment_composer(&self, cx: &App) -> Option<Entity<crate::conversation::Composer>> {
        self.comments.composer(cx)
    }

    /// The file and lines the open review composer is about: path, first and last line.
    pub fn comment_lines(&self) -> Option<(&str, LineRef, LineRef)> {
        self.comments
            .open_lines()
            .map(|lines| (lines.path.as_str(), lines.start, lines.end))
    }

    /// [`CommentOnLines`]: the composer for the line cursor's line or the picked range.
    fn comment_on_cursor(&mut self, cx: &mut Context<'_, Self>) {
        let view = self.diff_view(cx);
        // The view answers with `LinesSelected`, which opens the composer.
        view.update(cx, DiffView::select_cursor_lines);
    }

    /// Sends the comment the composer under `lines` submitted; the diff takes focus back.
    fn send_comment(
        &mut self,
        lines: &comment::CommentLines,
        body: &str,
        kind: comment::CommentKind,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.comments.send(lines, body, kind, cx) {
            self.leave_comment(window, cx);
        }
        cx.notify();
    }

    /// "Dismiss" under lines GitHub takes no comment on.
    fn dismiss_refusal(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.comments.clear_refusal() {
            self.leave_comment(window, cx);
        }
    }

    /// Cancel or Esc in the composer: it closes, its draft stays.
    fn close_comment(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.comments.close() {
            self.leave_comment(window, cx);
        }
    }

    /// After the composer closed: the range is let go, and the diff has the keyboard again.
    fn leave_comment(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let view = self.diff_view(cx);
        view.update(cx, DiffView::clear_line_range);
        window.focus(&view.focus_handle(cx), cx);
        self.refresh_annotations(cx);
        cx.notify();
    }

    /// A comment GitHub gave no clear answer to: it may be on GitHub, so it is
    /// not handed back yet. The threads (which list the viewer's pending ones too) and the
    /// pending review are read again; then a comment they show is drawn as GitHub's, and one
    /// they do not comes back under its lines, marked as maybe not sent.
    fn comment_unsure(
        &mut self,
        thread: &lycoris_github::NewReviewThread,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(threads) = self.threads().cloned() else {
            self.comment_failed(thread, None, window, cx);
            return;
        };
        if let Some(pending) = self.comments.pending().cloned() {
            let sync = pending.read(cx).sync().clone();
            sync.update(cx, ScopeSync::refresh);
        }
        threads.update(cx, crate::review::ReviewThreads::refresh);
        let sync = threads.read(cx).sync().clone();
        let read = cx.observe_in(&sync, window, |this, _, window, cx| {
            this.settle_unsure(window, cx);
        });
        self.comments.hold_unsure(thread.clone(), read);
        self.settle_unsure(window, cx);
    }

    /// Once the threads were read again, hands back each held comment they do not show.
    fn settle_unsure(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(threads) = self.threads().cloned() else {
            return;
        };
        let threads = threads.read(cx);
        if !self.comments.has_unsure() || threads.sync().read(cx).is_fetching() {
            return;
        }
        let listed = threads.threads().cloned();
        for thread in self.comments.settle_unsure(listed.as_ref()) {
            self.comment_failed(&thread, None, window, cx);
        }
        self.refresh_annotations(cx);
        cx.notify();
    }

    /// GitHub refused a comment on lines: the composer opens under them again, with its text
    /// and the reason.
    fn comment_failed(
        &mut self,
        thread: &lycoris_github::NewReviewThread,
        error: Option<&lycoris_state::WriteError>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let Some((lines, sent_to, message)) = self.comments.failed(thread, error, cx) else {
            return;
        };
        let file = (self.lines_known()
            && self.range == lines.range
            && self.selected.as_deref() == Some(lines.path.as_str()))
        .then(|| self.diff_view(cx).read(cx).file().cloned())
        .flatten();
        // Away from its diff the comment keeps the lines GitHub was given and their head; they
        // are looked up again when that diff is shown.
        let known = file
            .as_ref()
            .and_then(|file| self.target(file, &lines).ok());
        let picked_at = sent_to.head.clone();
        let target = known.unwrap_or(sent_to);
        let suggestion = file.and_then(|file| self.suggestion(&file, &target));
        let host = cx.entity();
        self.comments
            .open(lines, target, suggestion, Some(message), &host, window, cx);
        self.comments.set_picked_at(picked_at);
        self.refresh_annotations(cx);
        cx.notify();
    }

    /// The files listed, in the source's order.
    pub fn entries(&self) -> &[FileEntry] {
        &self.entries
    }

    /// The tree's rows as drawn.
    pub fn rows(&self) -> &[TreeRow] {
        &self.rows
    }

    /// The selected file's path.
    pub fn selected(&self) -> Option<&str> {
        self.selected.as_deref()
    }

    /// Whether the list and diffs come from the clone.
    pub fn is_local(&self) -> bool {
        matches!(self.shown_from, Shown::Local { .. })
    }

    /// Whether GitHub's listing stopped at its 3,000-file limit, and the clone does not show
    /// the whole diff instead. A count above the listing's length alone is not a cut: the
    /// pull request's count can run ahead of a listing read a moment earlier.
    pub fn is_capped(&self) -> bool {
        match &self.shown_from {
            Shown::Rest(_, files) => files.is_capped(),
            Shown::Nothing | Shown::Local { .. } => false,
        }
    }

    /// Whether `path` is ticked as viewed.
    pub fn is_viewed(&self, path: &str, cx: &App) -> bool {
        self.viewed_sync
            .read(cx)
            .latest()
            .is_some_and(|viewed| viewed.is_viewed(path))
    }

    /// The message after a failed tick, until the next one.
    pub fn error(&self) -> Option<&SharedString> {
        self.error.as_ref()
    }

    /// Selects file `path` and shows its diff.
    pub fn select(&mut self, path: &str, cx: &mut Context<'_, Self>) {
        if self.selected.as_deref() == Some(path) {
            return;
        }
        self.selected = Some(path.to_owned());
        self.show_selected(cx);
        if let Some(row) = self.rows.iter().position(|row| match row {
            TreeRow::File { index, .. } => self
                .entries
                .get(*index)
                .is_some_and(|entry| entry.path == path),
            TreeRow::Folder { .. } => false,
        }) {
            self.scroll
                .scroll_to_item(row, gpui::ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    /// Ticks (or unticks) `path` as viewed: shown at once, sent through `GitHubWrites`.
    pub fn set_viewed(&mut self, path: &str, viewed: bool, cx: &mut Context<'_, Self>) {
        let Some(pull_id) = self.pull.as_ref().map(|pull| pull.id.clone()) else {
            return;
        };
        let Some((account, _)) = super::viewer_account(&self.repo, cx) else {
            self.error =
                Some(format!("Sign in to {} to mark files as viewed.", self.repo.host).into());
            cx.notify();
            return;
        };
        self.error = None;
        let task = self.viewed_sync.update(cx, |sync, cx| {
            set_viewed(sync, account, &pull_id, path, viewed, cx)
        });
        if let Some(task) = task {
            self.sending.retain(|task| !task.is_ready());
            // The outcome shows through the scope (`WriteFailed` unticks the file).
            self.sending.push(cx.background_spawn(async move {
                let _ = task.await;
            }));
        }
        cx.notify();
    }

    /// `V`: ticks the selected file and moves to the next one, or unticks it.
    pub fn toggle_selected_viewed(&mut self, cx: &mut Context<'_, Self>) {
        let Some(path) = self.selected.clone() else {
            return;
        };
        let viewed = !self.is_viewed(&path, cx);
        self.set_viewed(&path, viewed, cx);
        if viewed {
            self.step_file(1, cx);
        }
    }

    /// Selects the file `by` places after (or before) the selected one in tree order.
    fn step_file(&mut self, by: isize, cx: &mut Context<'_, Self>) {
        let position = self.selected.as_deref().and_then(|selected| {
            self.order.iter().position(|index| {
                self.entries
                    .get(*index)
                    .is_some_and(|entry| entry.path == selected)
            })
        });
        let next = match position {
            Some(position) => position.checked_add_signed(by),
            None => Some(0),
        };
        let Some(path) = next
            .and_then(|next| self.order.get(next))
            .and_then(|index| self.entries.get(*index))
            .map(|entry| entry.path.clone())
        else {
            return;
        };
        self.select(&path, cx);
    }

    /// GitHub's listing changed (or was read from the cache): it is the list unless the
    /// clone's diff is shown.
    fn files_changed(&mut self, cx: &mut Context<'_, Self>) {
        let sync = self.files_sync.read(cx);
        let generation = sync.generation();
        let Some(value) = sync.latest() else {
            cx.notify();
            return;
        };
        let files = value.files.clone();
        if matches!(self.shown_from, Shown::Local { .. })
            || matches!(&self.shown_from, Shown::Rest(shown, _) if *shown == generation)
            || self.range != CommitRange::All
        {
            return;
        }
        self.rest_diffs.clear();
        self.set_entries(Arc::new(source::entries_from_rest(&files)), cx);
        self.shown_from = Shown::Rest(generation, files);
        self.shown_range = CommitRange::All;
        self.show_selected(cx);
    }

    /// Replaces the listed files, keeping the selection when the file is still there (else
    /// the first file), and rebuilds the tree off the UI thread.
    fn set_entries(&mut self, entries: Arc<Vec<FileEntry>>, cx: &mut Context<'_, Self>) {
        let keep = self
            .selected
            .as_ref()
            .is_some_and(|selected| entries.iter().any(|entry| &entry.path == selected));
        self.entries = entries;
        if !keep {
            self.selected = None;
        }
        self.rebuild_rows(cx);
    }

    /// Rebuilds the tree for the entries, filter and collapsed folders, off the UI thread;
    /// the first file is selected once the rows are in when nothing is.
    fn rebuild_rows(&mut self, cx: &mut Context<'_, Self>) {
        let entries = self.entries.clone();
        let filter = self.filter.read(cx).text().to_owned();
        let collapsed = self.collapsed.clone();
        let build = cx.background_spawn(async move {
            let rows = tree::rows(&entries, &filter, &collapsed);
            let order = tree::file_order(&entries);
            (rows, order)
        });
        self.rows_task = Some(cx.spawn(async move |this, cx| {
            let (rows, order) = build.await;
            this.update(cx, |this, cx| {
                this.rows = Arc::new(rows);
                this.order = Arc::new(order);
                if this.selected.is_none() {
                    this.step_file(1, cx);
                }
                cx.notify();
            })
            .ok();
        }));
    }

    /// Shows the selected file's diff from the current source.
    fn show_selected(&mut self, cx: &mut Context<'_, Self>) {
        self.too_large = false;
        if self.loaded != self.on_screen() {
            self.wanted = None;
            self.comments.clear_refusal();
        }
        let Some(path) = self.selected.clone() else {
            self.pane.update(cx, DiffPane::clear);
            return;
        };
        match self.shown_from.clone() {
            Shown::Nothing => {}
            Shown::Local { model, diff } => {
                let source = match diff {
                    LocalDiff::Commit(oid) => DiffSource::Commit(oid),
                    LocalDiff::Range { from, to } => DiffSource::Range { from, to },
                };
                let old_path = self
                    .entries
                    .iter()
                    .find(|entry| entry.path == path)
                    .and_then(|entry| entry.previous_path.clone());
                // The list names a rename's old path, so the file is read alone even from a
                // range: never the whole pull request's diff to show one file.
                let mut file = DiffFile::new(source, BString::from(path)).by_paths();
                file.old_path = old_path.map(BString::from);
                self.pane.update(cx, |pane, cx| pane.show(&model, file, cx));
            }
            Shown::Rest(_, files) => {
                if let Some(diff) = self.rest_diffs.get(&path).cloned() {
                    self.show_rest(diff, cx);
                    return;
                }
                let Some(file) = files.get(&path).cloned() else {
                    return;
                };
                let parse = cx.background_spawn(async move { source::rest_file_diff(&file) });
                self.diff_task = Some(cx.spawn(async move |this, cx| {
                    let diff = parse.await;
                    this.update(cx, |this, cx| {
                        if this.selected.as_deref() == Some(path.as_str()) {
                            this.rest_diffs.insert(path, diff.clone());
                            this.show_rest(diff, cx);
                        }
                    })
                    .ok();
                }));
            }
        }
    }

    fn show_rest(&mut self, diff: RestDiff, cx: &mut Context<'_, Self>) {
        match diff {
            RestDiff::Diff(diff) => {
                // A binary file's sides come from GitHub at the base and head commits.
                let media = self.pull.as_ref().map(|pull| crate::diff_pane::PullMedia {
                    repo: self.repo.clone(),
                    base: pull.base_oid.clone(),
                    head: pull.head.clone(),
                });
                self.pane
                    .update(cx, |pane, cx| pane.show_pull_diff(diff, media, cx));
            }
            RestDiff::TooLarge => {
                self.too_large = true;
                self.pane.update(cx, DiffPane::clear);
                cx.notify();
            }
        }
    }

    /// The pane put the selected file's diff in the view: annotate it and say so.
    fn file_loaded(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(path) = self.selected.clone() else {
            return;
        };
        self.loaded = self.on_screen();
        self.read_anchors(window, cx);
        self.lines_read(window, cx);
        cx.emit(PullFilesEvent::FileShown { path });
    }

    /// The shown file's lines are known, or what git says of them changed: the open composer's
    /// lines are looked up again, everything is drawn where it is now, and lines picked
    /// meanwhile get their composer.
    fn lines_read(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.lines_known() {
            let file = self.diff_view(cx).read(cx).file().cloned();
            let lines = self.comments.open_lines().filter(|lines| {
                lines.range == self.range && self.selected.as_ref() == Some(&lines.path)
            });
            if let (Some(file), Some(lines)) = (file, lines) {
                let target = self.target(&file, lines);
                self.comments.set_target(target);
            }
        }
        self.refresh_annotations(cx);
        if self.lines_known()
            && let Some((start, end)) = self.wanted.take()
        {
            self.open_comment(start, end, window, cx);
        }
    }

    /// Asks git where the lines of the diff on screen are in the whole pull request, off the UI
    /// thread, when a range other than "All commits" is shown to someone who can see or write
    /// comments on it. The latest file wins.
    fn read_anchors(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let wanted = self.threads.is_some() || self.comments.pending().is_some();
        let (Some(of), Some(pull)) = (self.on_screen(), self.ends_now()) else {
            return;
        };
        let Shown::Local { model, diff } = &self.shown_from else {
            return;
        };
        if !wanted || of.range == CommitRange::All {
            self.anchor_task = None;
            return;
        }
        if self
            .anchored
            .as_ref()
            .is_some_and(|known| self.is_current(known) && known.anchors.is_some())
        {
            return;
        }
        let Some(repository) = model.read(cx).repository().cloned() else {
            return;
        };
        let (diff, ends) = (*diff, self.ends.clone());
        let old_path = self
            .entries
            .iter()
            .find(|entry| entry.path == of.path)
            .and_then(|entry| entry.previous_path.clone());
        let path = of.path.clone();
        let interrupt = Interrupt::new();
        let guard = interrupt.on_drop();
        let read_for = pull.clone();
        let read = cx.background_spawn(async move {
            anchor::read(
                &repository,
                diff,
                &read_for,
                &path,
                old_path.as_deref(),
                ends,
                &interrupt,
            )
        });
        self.anchor_task = Some(cx.spawn_in(window, async move |this, cx| {
            let _interrupt_on_drop = guard;
            let read = read.await.unwrap_or_else(|error| {
                tracing::warn!(%error, "relating the shown commits to the pull request failed");
                None
            });
            this.update_in(cx, |this, window, cx| {
                if this.on_screen().as_ref() != Some(&of) || this.ends_now().as_ref() != Some(&pull)
                {
                    return;
                }
                let anchors = read.map(|(ends, anchors)| {
                    this.ends = Some(ends);
                    Rc::new(anchors)
                });
                this.anchored = Some(Anchored { of, pull, anchors });
                this.lines_read(window, cx);
                cx.notify();
            })
            .ok();
        }));
    }

    /// Asks the clone which diff the picked commits are, fetching the head first when it is
    /// missing; GitHub's list stays until the clone's diff is read.
    fn resolve_local(&mut self, cx: &mut Context<'_, Self>) {
        let Some(pull) = self.pull.clone() else {
            return;
        };
        let Some((model, remote)) = local_clone(&self.repo, cx) else {
            self.local = Local::Unavailable;
            cx.notify();
            return;
        };
        let Some(repository) = model.read(cx).repository().cloned() else {
            self.local = Local::Unavailable;
            return;
        };
        let local = LocalPull {
            head: pull.head.clone(),
            base: pull.base_oid.clone(),
        };
        let range = self.range.clone();
        self.local = Local::Working;
        let resolving = local.clone();
        let resolve =
            cx.background_spawn(async move { source::resolve(&repository, &resolving, &range) });
        self.local_task = Some(cx.spawn(async move |this, cx| {
            let resolved = resolve.await;
            this.update(cx, |this, cx| match resolved {
                Ok(Resolved::Ready(diff)) => this.read_local(model, diff, cx),
                Ok(Resolved::NeedsFetch) if this.fetched.as_ref() != Some(&local) => {
                    this.fetch_head(&model, remote, local, pull.base.clone(), cx);
                }
                Ok(Resolved::NeedsFetch | Resolved::Unavailable) => {
                    this.local = Local::Unavailable;
                    cx.notify();
                }
                Err(error) => {
                    tracing::warn!(%error, "the clone could not resolve the pull request's commits");
                    this.local = Local::Unavailable;
                    cx.notify();
                }
            })
            .ok();
        }));
        cx.notify();
    }

    /// Fetches the pull request's head into `refs/lycoris/pr/<n>` and its base branch into
    /// its remote-tracking ref (one network job), then asks the clone again. A base commit
    /// still missing after that (the base was force-pushed) leaves GitHub's listing.
    fn fetch_head(
        &mut self,
        model: &Entity<RepositoryModel>,
        remote: String,
        local: LocalPull,
        base: String,
        cx: &mut Context<'_, Self>,
    ) {
        self.fetched = Some(local);
        self.local = Local::Fetching;
        let number = self.number;
        let (access, runtime) = crate::sync::controller::network_access(cx);
        let job = crate::git_jobs::network_job(
            format!("Fetching pull request #{number}"),
            access,
            runtime,
            move |job, net| {
                job.repository().fetch_pull_request(
                    &remote,
                    number,
                    Some(&base),
                    net,
                    |progress| job.report(progress),
                    job.interrupt(),
                )
            },
        );
        let fetched = model.update(cx, |model, cx| model.enqueue(job, cx));
        self.local_task = Some(cx.spawn(async move |this, cx| {
            let ok = fetched.await.is_ok();
            this.update(cx, |this, cx| {
                if ok {
                    this.resolve_local(cx);
                } else {
                    // The task centre reports the failure with git's output.
                    this.local = Local::Unavailable;
                    cx.notify();
                }
            })
            .ok();
        }));
        cx.notify();
    }

    /// Lists the files of the clone's `diff` without building any patch (the range's
    /// `git diff --name-status`, or the commit's file list), shows the selected file's patch
    /// alone, then counts every file's lines (`--numstat` reads every changed blob, so it
    /// comes after the list is drawn and never in its way).
    fn read_local(
        &mut self,
        model: Entity<RepositoryModel>,
        diff: LocalDiff,
        cx: &mut Context<'_, Self>,
    ) {
        if let Some(entries) = self.local_lists.get(&diff).cloned() {
            self.local_task = None;
            self.local = Local::Ready;
            self.shown_from = Shown::Local { model, diff };
            self.shown_range = self.range.clone();
            self.set_entries(entries, cx);
            self.show_selected(cx);
            cx.notify();
            return;
        }
        let files = model.update(cx, |model, cx| match diff {
            LocalDiff::Commit(oid) => model.commit_files(oid, cx),
            LocalDiff::Range { from, to } => model.range_files(from, to, cx),
        });
        self.local_task = Some(cx.spawn(async move |this, cx| {
            let Ok(files) = files.await else {
                this.update(cx, |this, cx| {
                    this.local = Local::Unavailable;
                    cx.notify();
                })
                .ok();
                return;
            };
            let entries = Arc::new(
                cx.background_spawn(async move { source::entries_from_files(&files) })
                    .await,
            );
            let listed = Arc::clone(&entries);
            let Ok(counts) = this.update(cx, |this, cx| {
                this.local = Local::Ready;
                this.shown_from = Shown::Local {
                    model: model.clone(),
                    diff,
                };
                this.shown_range = this.range.clone();
                this.set_entries(listed, cx);
                this.show_selected(cx);
                cx.notify();
                model.update(cx, |model, cx| match diff {
                    LocalDiff::Commit(oid) => model.commit_line_counts(oid, cx),
                    LocalDiff::Range { from, to } => model.range_line_counts(from, to, cx),
                })
            }) else {
                return;
            };
            let counts = match counts.await {
                Ok(counts) => counts,
                Err(error) => {
                    // The list stands without counts.
                    tracing::debug!(%error, "counting the pull request's lines failed");
                    return;
                }
            };
            let counted = cx
                .background_spawn(async move { source::with_line_counts(&entries, &counts) })
                .await;
            this.update(cx, |this, cx| {
                let counted = Arc::new(counted);
                this.local_lists.insert(diff, Arc::clone(&counted));
                this.set_entries(counted, cx);
                cx.notify();
            })
            .ok();
        }));
    }

    fn toggle_folder(&mut self, path: String, cx: &mut Context<'_, Self>) {
        if !self.collapsed.remove(&path) {
            self.collapsed.insert(path);
        }
        self.rebuild_rows(cx);
    }

    fn toggle_picker(&mut self, cx: &mut Context<'_, Self>) {
        self.picker_open = !self.picker_open;
        cx.notify();
    }
}

/// Whether commit `index` of `commits` (the pull request's, oldest first) is part of
/// `range`.
pub(crate) fn range_includes(range: &CommitRange, commits: &[PushedCommit], index: usize) -> bool {
    picker::included(range, commits, index)
}

/// The active repository's model and its GitHub remote's name, when it is `repo`'s clone.
fn local_clone(repo: &RemoteRepo, cx: &App) -> Option<(Entity<RepositoryModel>, String)> {
    let model = AppState::global(cx).workspace.read(cx).active(cx)?.clone();
    let github = github_repo(model.read(cx).snapshot()?)?;
    let same = github.host.eq_ignore_ascii_case(&repo.host)
        && github.repo.owner.eq_ignore_ascii_case(&repo.owner)
        && github.repo.name.eq_ignore_ascii_case(&repo.name);
    same.then_some((model, github.remote))
}

/// A tree row's indent at `depth`.
fn indent(depth: usize) -> Pixels {
    metrics::TREE_INDENT * f32::from(u16::try_from(depth).unwrap_or(u16::MAX))
}

/// The status letter of a change.
fn letter(change: FileChange) -> lycoris_ui::FileChange {
    match change {
        FileChange::Added => lycoris_ui::FileChange::Added,
        FileChange::Removed => lycoris_ui::FileChange::Deleted,
        FileChange::Renamed => lycoris_ui::FileChange::Renamed,
        FileChange::Copied => lycoris_ui::FileChange::Copied,
        FileChange::Modified
        | FileChange::Changed
        | FileChange::Unchanged
        | FileChange::Unknown => lycoris_ui::FileChange::Modified,
    }
}

impl PullFilesView {
    /// The visible rows of the tree, for `uniform_list`.
    fn render_rows(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Vec<AnyElement> {
        let colors = cx.theme().colors;
        let typography = cx.theme().typography.clone();
        let focused = self.focus.contains_focused(window, cx);
        let viewed = self.viewed_sync.read(cx).latest_arc();
        let rows = self.rows.clone();
        let entries = self.entries.clone();
        range
            .filter_map(|index| {
                let row = rows.get(index)?;
                Some(match row {
                    TreeRow::Folder {
                        path,
                        label,
                        depth,
                        files,
                        additions,
                        deletions,
                        collapsed,
                    } => {
                        let toggle = path.clone();
                        let chevron = if *collapsed {
                            IconName::ChevronRight
                        } else {
                            IconName::ChevronDown
                        };
                        ListRow::new(("pull-files-folder", index))
                            .debug_selector(|| format!("pull-files-folder {path}"))
                            .leading(
                                div().flex().items_center().pl(indent(*depth)).child(
                                    Icon::new(chevron)
                                        .size(metrics::ICON_XS)
                                        .color(colors.text_tertiary),
                                ),
                            )
                            .label(label.clone())
                            .code_label()
                            .secondary(format!("{files}"))
                            .trailing(DiffStat::new(*additions, *deletions))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.toggle_folder(toggle.clone(), cx);
                            }))
                            .into_any_element()
                    }
                    TreeRow::File {
                        index: entry,
                        depth,
                    } => {
                        let file = entries.get(*entry)?;
                        let path = file.path.clone();
                        let is_viewed = viewed
                            .as_ref()
                            .is_some_and(|viewed| viewed.is_viewed(&path));
                        let selected = self.selected.as_deref() == Some(path.as_str());
                        let selection = match (selected, focused) {
                            (false, _) => RowSelection::None,
                            (true, true) => RowSelection::Focused,
                            (true, false) => RowSelection::Unfocused,
                        };
                        let tick = path.clone();
                        let open = path.clone();
                        let entity = cx.entity().downgrade();
                        let check = Checkbox::new(
                            ("pull-files-viewed", index),
                            if is_viewed {
                                CheckState::Checked
                            } else {
                                CheckState::Unchecked
                            },
                        )
                        .on_change(move |state, _, cx| {
                            // Gone with the tab: nothing to tick.
                            entity
                                .update(cx, |this, cx| {
                                    this.set_viewed(&tick, state == CheckState::Checked, cx);
                                })
                                .ok();
                        });
                        ListRow::new(("pull-files-file", index))
                            .debug_selector(|| {
                                format!(
                                    "pull-files-file {path}{}{}",
                                    if is_viewed { " viewed" } else { "" },
                                    if selected { " selected" } else { "" }
                                )
                            })
                            .leading(div().flex().items_center().pl(indent(*depth)).child(check))
                            .label(file.name().to_owned())
                            .code_label()
                            .label_middle()
                            .trailing(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .type_style(typography.sm())
                                    .child(DiffStat::new(file.additions, file.deletions))
                                    .child(StatusLetter::new(letter(file.change))),
                            )
                            .selection(selection)
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.focus.focus(window, cx);
                                this.select(&open, cx);
                            }))
                            .into_any_element()
                    }
                })
            })
            .collect()
    }

    fn render_toolbar(
        &self,
        thread_filters: Option<Entity<crate::review::ThreadFilterBar>>,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors;
        let typography = cx.theme().typography.clone();
        let (additions, deletions) = self.entries.iter().fold((0, 0), |(added, removed), entry| {
            (added + entry.additions, removed + entry.deletions)
        });
        let files = self.entries.len() as u64;
        let viewed_count = self.viewed_sync.read(cx).latest().map_or(0, |viewed| {
            self.entries
                .iter()
                .filter(|entry| viewed.is_viewed(&entry.path))
                .count()
        });
        let entity = cx.entity().downgrade();
        let commits = self
            .commits
            .as_ref()
            .and_then(|commits| commits.read(cx).value_arc());
        div()
            .debug_selector(|| "pull-files-toolbar".into())
            .flex()
            .flex_none()
            .items_center()
            .gap_3()
            .h(cx.theme().panel_header_height())
            .px_4()
            .border_b(metrics::HAIRLINE)
            .border_color(colors.border_subtle)
            .child(picker::trigger(
                &self.range,
                commits.as_deref().map(Vec::as_slice),
                self.last_review.as_deref(),
                self.picker_open,
                matches!(self.local, Local::Unavailable),
                entity,
                cx,
            ))
            .child(
                div()
                    .debug_selector(move || {
                        format!("pull-files-summary {files} +{additions} -{deletions}")
                    })
                    .child(DiffStat::new(additions, deletions).files(Some(files))),
            )
            .child(
                div()
                    .debug_selector(move || format!("pull-files-viewed {viewed_count}/{files}"))
                    .flex_none()
                    .type_style(typography.sm())
                    .text_color(colors.text_secondary)
                    .child(format!("{viewed_count} / {files} viewed")),
            )
            .children(thread_filters)
            .child(div().flex_1())
            .children(self.error.clone().map(|error| {
                div()
                    .debug_selector(|| "pull-files-error".into())
                    .min_w_0()
                    .truncate()
                    .type_style(typography.sm())
                    .text_color(colors.danger)
                    .child(error)
            }))
            .into_any_element()
    }

    fn render_cap_note(&self, cx: &mut Context<'_, Self>) -> Option<AnyElement> {
        if !self.is_capped() {
            return None;
        }
        let colors = cx.theme().colors;
        let typography = cx.theme().typography.clone();
        let total = self
            .pull
            .as_ref()
            .filter(|pull| {
                usize::try_from(pull.changed_files).is_ok_and(|count| count > MAX_PULL_FILES)
            })
            .map_or(String::new(), |pull| format!(" of {}", pull.changed_files));
        Some(
            div()
                .debug_selector(|| "pull-files-capped".into())
                .flex_none()
                .px_4()
                .py_2()
                .bg(colors.bg_field)
                .type_style(typography.sm())
                .text_color(colors.text_secondary)
                .child(format!(
                    "GitHub lists the first {MAX_PULL_FILES}{total} files. Open this repository in Lycoris to see them all."
                ))
                .into_any_element(),
        )
    }

    fn render_tree(&self, cx: &mut Context<'_, Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let count = self.rows.len();
        // The tree gives way to the diff: it narrows before the diff gets narrower than its
        // minimum (`render_diff`), so a small window still shows the code.
        div()
            .debug_selector(|| "pull-files-tree-column".into())
            .flex()
            .flex_col()
            .flex_shrink(1.)
            .w(metrics::PULL_FILES_TREE_WIDTH)
            .min_w(metrics::PULL_FILES_TREE_MIN_WIDTH)
            .h_full()
            .border_r(metrics::HAIRLINE)
            .border_color(colors.border_subtle)
            .child(div().flex_none().p_2().child(self.filter.clone()))
            .child(
                uniform_list(
                    "pull-files-tree",
                    count,
                    cx.processor(|this, range: Range<usize>, window, cx| {
                        this.render_rows(range, window, cx)
                    }),
                )
                .track_scroll(&self.scroll)
                .flex_1()
                .px_2()
                .pb_2(),
            )
            .into_any_element()
    }

    fn render_diff(&self) -> AnyElement {
        if self.too_large {
            let url = format!(
                "https://{}/{}/{}/pull/{}/files",
                self.repo.host, self.repo.owner, self.repo.name, self.number
            );
            return github_status::empty(
                "pull-files-too-large",
                "This diff is too large for GitHub to send.",
                None,
                Some(
                    Button::new("pull-files-open-web", "Open on GitHub")
                        .size(ButtonSize::Sm)
                        .on_click(move |_, _: &mut Window, cx: &mut App| {
                            github_status::open_web(&url, cx);
                        })
                        .into_any_element(),
                ),
            );
        }
        div()
            .debug_selector(|| "pull-files-diff".into())
            .flex_1()
            .min_w(metrics::PULL_FILES_DIFF_MIN_WIDTH)
            .h_full()
            .child(self.pane.clone())
            .into_any_element()
    }
}

impl Focusable for PullFilesView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for PullFilesView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let has_list = !matches!(self.shown_from, Shown::Nothing);
        let thread_filters = self
            .threads
            .as_mut()
            .and_then(|threads| threads.bar(window, cx));
        let problem = self.files_sync.read(cx).problem().cloned();
        let body = if has_list && self.entries.is_empty() && self.filter.read(cx).text().is_empty()
        {
            github_status::empty("pull-files-empty", "No files changed.", None, None)
        } else if has_list {
            div()
                .flex()
                .flex_1()
                .min_h_0()
                .child(self.render_tree(cx))
                .child(self.render_diff())
                .into_any_element()
        } else if let Some(problem) = problem {
            let sync = self.files_sync.downgrade();
            github_status::problem_state_with(
                "pull-files-problem",
                "pull-files-retry",
                &problem,
                github_status::message(&problem),
                move |_, cx| {
                    // Gone with the pull request: nothing left to ask for.
                    sync.update(cx, ScopeSync::refresh).ok();
                },
            )
        } else {
            github_status::skeleton(
                "pull-files-loading",
                github_status::SkeletonColumn::Parent,
                cx,
            )
        };
        div()
            .id("pull-files")
            .key_context("PullFiles")
            .track_focus(&self.focus)
            .debug_selector(|| "pull-files".into())
            .on_action(cx.listener(|this, _: &ToggleViewed, _, cx| {
                this.toggle_selected_viewed(cx);
            }))
            .on_action(cx.listener(|this, _: &CommentOnLines, _, cx| {
                this.comment_on_cursor(cx);
            }))
            .flex()
            .flex_col()
            .size_full()
            .when(has_list, |tab| {
                tab.child(self.render_toolbar(thread_filters, cx))
            })
            .children(self.render_cap_note(cx))
            .child(body)
    }
}

impl PullFilesView {
    /// The tab inside pull request `number`'s detail: its picker shares the Commits tab's
    /// commits.
    pub(super) fn in_detail(
        repo: &RemoteRepo,
        number: u64,
        commits: &Entity<super::commits::CommitsTab>,
        window: &mut Window,
        cx: &mut App,
    ) -> Entity<PullFilesView> {
        let shared = commits.read(cx).sync();
        let repo = repo.clone();
        cx.new(|cx| {
            let mut tab = PullFilesView::for_pull(repo, number, CommitRange::All, window, cx);
            tab.set_commits(shared, cx);
            tab
        })
    }
}

impl super::PullRequestDetail {
    /// Shows commit `oid` of this pull request in the Files tab ([`OpenPullCommit`], a commit
    /// row of the Commits tab).
    pub(crate) fn open_commit(
        &mut self,
        oid: String,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.files
            .update(cx, |files, cx| files.set_range(CommitRange::One(oid), cx));
        self.show_tab(super::Tab::Files, window, cx);
    }

    /// [`OpenPullCommit`] for this pull request opens the commit here; one for another pull
    /// request goes on to the screen.
    pub(super) fn on_open_pull_commit(
        &mut self,
        action: &OpenPullCommit,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if action.repo == self.repo && action.number == self.number {
            self.open_commit(action.oid.clone(), window, cx);
        } else {
            cx.propagate();
        }
    }

    /// A commit row of the Commits tab asked for its diff.
    pub(super) fn on_commits_event(
        &mut self,
        _: &Entity<super::commits::CommitsTab>,
        event: &super::commits::CommitsEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let super::commits::CommitsEvent::Open(oid) = event;
        self.open_commit(oid.clone(), window, cx);
    }

    /// The Files tab picked other commits: the Commits tab tints them too. Shown the first
    /// time, it gets the review threads the conversation draws (one filter for both).
    pub(super) fn on_files_event(
        &mut self,
        _: Entity<PullFilesView>,
        event: &PullFilesEvent,
        cx: &mut Context<'_, Self>,
    ) {
        match event {
            PullFilesEvent::RangeChanged(range) => {
                self.commits
                    .update(cx, |commits, cx| commits.set_picked(range, cx));
            }
            PullFilesEvent::Shown if self.files.read(cx).threads().is_none() => {
                let threads = self.threads.clone();
                self.files
                    .update(cx, |files, cx| files.set_threads(Some(threads), cx));
            }
            PullFilesEvent::Shown
            | PullFilesEvent::FileShown { .. }
            | PullFilesEvent::LinesSelected { .. } => {}
        }
    }

    /// The Files tab.
    pub fn files(&self) -> &Entity<PullFilesView> {
        &self.files
    }
}
