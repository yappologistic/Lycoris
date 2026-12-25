//! The commit list: the left pane of the History screen.
//!
//! - **Header**: the search field with its syntax help, the scope menu (current branch,
//!   local branches, all branches, or one local branch) and the graph toggle.
//! - **Remote-only branches**: remote-tracking branches that no local branch tracks and
//!   that are not a remote's default branch. A team repository can have thousands, each a
//!   lane of its own that runs down to where it forked, so "All branches" leaves them out
//!   once there are more than [`REMOTE_ONLY_SHOWN_UP_TO`]; the scope menu says how many
//!   there are and shows them on request ([`RemoteOnly`]). The choice is remembered per
//!   repository by its model and applied again when the repository is shown.
//! - **Rows**: a virtualized list of [`CommitRow`]s. Pages of [`PAGE`] commits are read with
//!   `RepositoryModel::log` as the visible range nears the end of what is loaded; the read
//!   runs off the UI thread and the task lives in a field, so scrolling never waits.
//! - **Selection**: one contiguous run of rows ([`Selection`]); ↑/↓ move it (presses that
//!   run ahead of the rows loading apply when they land), Shift extends it, Home jumps to
//!   `HEAD`. Right-click opens the [context menu](super::menu); with two or
//!   more commits selected, a floating action bar offers the commands that work on a run.
//! - **Search** (`super::search`): the field takes the engine's query language.
//!   Every keystroke shows at once the loaded rows that surely match (judged off the UI
//!   thread); [`search::DEBOUNCE`] after the last one the engine searches the whole history
//!   of the scope and streams its matches in, with "Searching… 41,200 of 83,187" and then
//!   the count under the rows. The latest search wins; Esc clears it and selects what was
//!   selected before. The graph is hidden while searching.
//!
//! - **Drag** (`crate::drag`): the selected commits (or the grabbed one) of the
//!   current branch can be dragged between two rows to move them, or onto a row to squash
//!   into it. The rules are `abilities::drop_verdict`, decided from the rows in memory on
//!   every move; a refused place shows its reason on the indicator. A drop emits
//!   [`CommitListEvent::Dropped`] for the screen to plan, and a move shows its new order at
//!   once (a [`DropPreview`]) until the rewrite lands or fails. The edges autoscroll; Esc
//!   cancels.
//! - **Commit-graph offer**: when the repository has no commit-graph and the walk had to read
//!   a large history whole (seconds before the first page), a banner above the rows offers
//!   to write one ("Speed up", a job with progress in the task centre) or to be dismissed
//!   for the session (`CommitGraphOffer`).
//!
//! The list reloads when the active repository's refs move or another repository becomes
//! active, keeping the selected commits selected when they are still there. The screen
//! hears about changes through [`CommitListEvent`].

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;

use bstr::{BStr, ByteSlice as _};
use gpui::{
    App, AppContext as _, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, MouseDownEvent, ParentElement as _, Pixels, Point,
    Render, ScrollStrategy, SharedString, StatefulInteractiveElement as _, StyleRefinement,
    Styled as _, Subscription, Task, UniformListScrollHandle, Window, div,
    prelude::FluentBuilder as _, uniform_list,
};
use lycoris_assets::IconName;
use lycoris_git::{
    Branch, BranchKind, Head, LogPage, LogQuery, LogScope, Oid, Operation, SearchDates,
    UpstreamState,
};
use lycoris_state::{
    CommitGraphOffer, RefreshScope, RemoteOnlyBranches, RepoSnapshot, RepoState, RepositoryModel,
    github_remote,
};
use lycoris_store::RepoId;
use lycoris_theme::{ActiveTheme as _, Elevation, metrics};
use lycoris_ui::{
    Banner, Button, EmptyState, HoverFill as _, IconButton, Menu, MenuEntry, Placeholder,
    PopoverAnchor, RowSelection, ScrollbarOverlay, Spinner, StyledExt as _, TextInput,
    TextInputEvent, Tone, ToolbarButton, popover_at, row_menu_anchor,
};

use super::abilities::{Abilities, DropVerdict, RepoFacts, drop_verdict};
use super::actions::{
    CherryPick, Drop as DropCommits, ExtendNext, ExtendPrevious, FixupIntoParent, JumpToHead,
    MoveDown, MoveUp, OpenFiles, SelectNext, SelectPrevious, SquashIntoParent, ToggleGraph,
};
use super::avatar::Avatars;
use super::graph::{GraphCell, GraphSpacing};
use super::lanes::Passing;
use super::log::{HistoryLog, LogContext, Row, UpstreamTip};
use super::menu::{Labels, MenuFacts, commit_menu, shortcut};
use super::quick_actions::{QuickAction, Target};
use super::row::{self, ChipRoom, Chips, CommitRow, OpenCommitPull};
use super::search::{self, LoadedPage, Search, SearchCommits};
use super::selection::Selection;
use super::{signature, time};
use crate::ActiveRepository;
use crate::drag::{self, DraggedRows, DropPlace, ListDrag, RowLayout};
use crate::panes::ContextMenu;

mod graph_scroll;
mod lane_hover;
mod shallow;

/// The id of the splitter that resizes the list; its width is remembered under it
/// (`crate::ui_state::pane_width`).
pub(crate) const LIST_SPLITTER: &str = "history-splitter";
/// The name the graph switch is remembered under (`crate::ui_state::view_flag`).
const GRAPH_VIEW: &str = "history-graph";
/// The name a repository's scope is remembered under (`crate::ui_state::repository_view`).
const SCOPE_VIEW: &str = "history-scope";

/// Commits per page while browsing.
const PAGE: usize = 500;
/// Rows above and below the visible ones whose signatures are asked for after them, so a
/// short scroll finds them read. Each signed row costs a verifier run (a few milliseconds of
/// gpg), so the margin is under a screen: with about 30 rows on screen, a screen asks for
/// about 80 at most, 55 at the top.
const SIGNATURE_MARGIN: usize = 25;
/// The next page is read when the visible rows come this close to the end of what is loaded.
const PREFETCH: usize = 200;
/// How far past its old row a reload looks for the commit that was selected. A commit
/// still in the walk is near its old row (new commits land above it); one that is gone
/// (amended, rebased away, outside a narrower scope) is given up on there, so a reload
/// never reads a whole long history looking for it.
const RESTORE_SEARCH_ROWS: usize = 2 * PAGE;

/// What a reload keeps in place on the screen.
#[derive(Clone, Copy, Debug)]
struct Place {
    /// How far the list was scrolled when it was last looked at: anything else is the user
    /// scrolling since. `None` once another commit was selected, which scrolls too.
    scrolled: Option<Pixels>,
    /// The commit whose row was at the top, its row, and how far the list was scrolled;
    /// `None` when the list was at its top.
    top: Option<(Oid, usize, Pixels)>,
    /// Whether the cursor's row was on the screen. One the user scrolled away from stays away.
    cursor_shown: bool,
}

/// A selection a reload looks for further down than its first page.
#[derive(Clone, Copy, Debug)]
struct Restoring {
    /// The rows selected before.
    before: Selection,
    /// How many rows are read looking for its commits.
    until: usize,
    /// Whether it comes into view: not when the user had scrolled away from it.
    into_view: bool,
}

/// What changed in the list, for the screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CommitListEvent {
    /// The selection or the commit under the cursor changed.
    SelectionChanged,
    /// Enter or a double click: the keyboard should move to the commit's files.
    OpenFiles,
    /// The rows changed (a page arrived, a reload, a search).
    RowsChanged,
    /// Commits were dragged and dropped: the screen plans the edit.
    Dropped(DroppedCommits),
}

/// A drop the screen turns into a history edit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DroppedCommits {
    /// The dragged commits, oldest first.
    pub(crate) selected: Vec<Oid>,
    /// [`QuickAction::MoveTo`], or [`QuickAction::SquashOnto`] with an empty message for the
    /// message editor to fill.
    pub(crate) action: QuickAction,
    /// The dragged rows, top and bottom.
    pub(crate) rows: (usize, usize),
}

/// The order a dropped move shows before the rewrite lands: the shown rows `start..` drawn
/// from the log rows in `order`. Dropped when the rewritten history's first page arrives,
/// when the rewrite ends without moving the refs, or on the next click or key.
#[derive(Clone, Debug, PartialEq, Eq)]
struct DropPreview {
    start: usize,
    order: Vec<usize>,
    /// The repository's write queue was seen busy since the drop (the rewrite started).
    job_seen: bool,
}

/// "All branches" shows the remote-only branches by itself while a repository has at most
/// this many; with more, they wait until the scope menu asks for them.
pub(crate) const REMOTE_ONLY_SHOWN_UP_TO: usize = 50;

/// Whether "All branches" shows the remote-only branches.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum RemoteOnly {
    /// When there are at most [`REMOTE_ONLY_SHOWN_UP_TO`] (until the menu is used).
    #[default]
    Automatic,
    /// Always, as chosen in the scope menu.
    Shown,
    /// Never, as chosen in the scope menu.
    Hidden,
}

impl From<RemoteOnlyBranches> for RemoteOnly {
    fn from(stored: RemoteOnlyBranches) -> Self {
        match stored {
            RemoteOnlyBranches::Automatic => Self::Automatic,
            RemoteOnlyBranches::Shown => Self::Shown,
            RemoteOnlyBranches::Hidden => Self::Hidden,
        }
    }
}

/// The tips "All branches" walks while the remote-only branches are left out, and how many
/// are left out, read from a snapshot.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct AllBranches {
    /// `HEAD`, every local branch, the remote-tracking branches local ones track, each
    /// remote's default branch and every tag, in that order, without repeats.
    pub(crate) tips: Vec<Oid>,
    /// How many remote-tracking branches are left out.
    pub(crate) remote_only: usize,
}

impl AllBranches {
    /// Sorts the refs of `branches` and `tags` (as a snapshot holds them) for `HEAD` at
    /// `head`. A remote-tracking branch is kept when a local branch tracks it or has its
    /// name (`origin/topic` beside `topic`), or when it is its remote's `main` or `master`.
    ///
    /// Linear in the refs: names, upstreams and tips already kept are looked up in hash sets,
    /// so thousands of tags or remote branches cost a pass, not a pass per ref.
    pub(crate) fn read(head: Option<Oid>, branches: &[Branch], tags: &[lycoris_git::Tag]) -> Self {
        let locals: Vec<&Branch> = branches
            .iter()
            .filter(|branch| branch.kind == BranchKind::Local)
            .collect();
        let local_names: HashSet<&BStr> = locals.iter().map(|local| local.name.as_bstr()).collect();
        let upstreams: HashSet<&BStr> = locals
            .iter()
            .filter_map(|local| local.upstream.as_ref())
            .map(|upstream| upstream.full_name.as_bstr())
            .collect();
        let tracked = |remote: &Branch| {
            let short = remote
                .name
                .split_once_str("/")
                .map_or(remote.name.as_bstr(), |(_, rest)| rest.as_bstr());
            short == "main"
                || short == "master"
                || local_names.contains(short)
                || upstreams.contains(remote.full_name.as_bstr())
        };
        let mut tips: Vec<Oid> = Vec::new();
        let mut kept: HashSet<Oid> = HashSet::new();
        let mut keep = |oid: Oid| {
            if kept.insert(oid) {
                tips.push(oid);
            }
        };
        if let Some(head) = head {
            keep(head);
        }
        for local in &locals {
            keep(local.oid);
        }
        let mut remote_only = 0;
        for remote in branches
            .iter()
            .filter(|branch| branch.kind != BranchKind::Local)
        {
            if tracked(remote) {
                keep(remote.oid);
            } else {
                remote_only += 1;
            }
        }
        for tag in tags {
            keep(tag.target);
        }
        Self { tips, remote_only }
    }
}

/// Which commits the list walks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Scope {
    /// The current branch's history (the default).
    Current,
    /// The current branch and every local branch.
    Local,
    /// Every branch, remote-tracking branch and tag; the remote-only branches only when
    /// `RemoteOnly` says so.
    All,
    /// One local branch.
    Branch {
        /// Its short name.
        name: SharedString,
        /// Its tip.
        tip: Oid,
    },
}

impl Scope {
    fn label(&self) -> SharedString {
        match self {
            Scope::Current => "Current branch".into(),
            Scope::Local => "Local branches".into(),
            Scope::All => "All branches".into(),
            Scope::Branch { name, .. } => name.clone(),
        }
    }
}

/// Where the list is in reading its history.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Load {
    /// No repository is open.
    Idle,
    /// The first page is being read.
    Loading,
    /// At least one page is shown.
    Ready,
    /// The history could not be read.
    Failed(SharedString),
}

/// Rows to select once the next reload in which `HEAD` moved lands: where a quick action's
/// result ends up.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Pending {
    head_before: Option<Oid>,
    rows: Range<usize>,
}

/// The commit list's view.
pub(crate) struct CommitList {
    focus_handle: FocusHandle,
    active: ActiveRepository,
    log: HistoryLog,
    load: Load,
    /// The repository and refs generation `log` was read for.
    source: Option<(RepoId, u64)>,
    /// Bumped on every reload, so pages of an older read are dropped.
    generation: u64,
    scope: Scope,
    facts: RepoFacts,
    branch: Option<SharedString>,
    /// How many paths the working tree has changed, for the working-copy row.
    changed_files: usize,
    local_branches: Vec<(SharedString, Oid)>,
    /// What "All branches" walks without the remote-only branches.
    all_branches: AllBranches,
    /// Whether "All branches" shows the remote-only branches.
    remote_only: RemoteOnly,
    /// Follows the shown repository's model between repository events: its remembered
    /// [`RemoteOnly`] choice arrives from the app database after it opens, and signature
    /// verdicts arrive as they are read (both plain notifies).
    model_watch: Option<(RepoId, Subscription)>,
    /// The shown rows whose signatures were last asked for, and those requests (the visible
    /// rows, then the margin: [`SignatureRequests`]; dropping them interrupts the verifier).
    /// Reset when the rows change, so the next draw asks again.
    signed: Range<usize>,
    signature_tasks: Vec<Task<()>>,
    /// The rows drawn in the current frame, asked for once it is drawn.
    drawn: DrawnRows,
    /// The times of the rows on the screen, in Unix seconds, and how each was last written.
    times: Vec<(i64, SharedString)>,
    /// Draws the list again when one of `times` reads differently ([`Self::follow_clock`]).
    _clock: Task<()>,
    /// How the graph gutter was spaced in the last rows drawn, for the working-copy row.
    graph_spacing: GraphSpacing,
    /// The gutter's window of lanes when not every lane fits (`list/graph_scroll.rs`).
    graph_scroll: graph_scroll::GraphScroll,
    page_task: Option<Task<()>>,
    /// The highest row index the list has shown, to know when to read more.
    wanted: usize,
    selection: Option<Selection>,
    /// Commits to select once the reload lands: the run's anchor and cursor.
    restore: Option<(Oid, Oid)>,
    pending: Option<Pending>,
    /// A run to select as soon as it is loaded (anchor, cursor): a parent clicked in the
    /// detail, `HEAD` far down the list.
    reveal: Option<(Oid, Oid)>,
    /// While `reveal` restores the selection of a reload: the rows selected before it and
    /// the number of loaded rows at which the search for its commits stops
    /// ([`RESTORE_SEARCH_ROWS`]); those rows are then selected again. `None` for any other
    /// reveal, which reads to the end of the history.
    restoring: Option<Restoring>,
    /// What a reload keeps in place on the screen, until its rows are read again.
    place: Option<Place>,
    /// Where to open the context menu once the list has rows and the reveal is done.
    pending_menu: Option<Point<Pixels>>,
    /// ↑/↓ pressed while the rows they would reach were still loading (down positive),
    /// applied when the page lands so keys typed ahead are not lost. Any explicit
    /// selection drops them.
    pending_steps: isize,
    /// Checks whether a commit to show is in the current scope ([`CommitList::show_commit`]).
    show_task: Option<Task<()>>,
    /// The list's width, set by the screen's splitter.
    width: Pixels,
    /// How many frames rendered the list ([`CommitList::times_drawn`]).
    times_drawn: usize,
    /// The rows' author pictures, one URL per email ([`Avatars`]).
    avatars: Avatars,
    /// The loaded pages, for the search to judge from memory.
    pages: Vec<LoadedPage>,
    /// The open pull requests of the repository by their head commit, as the sync service
    /// last listed them: a row at one of these commits shows that pull request's badge.
    open_pull_heads: HashMap<Oid, u64>,
    _open_pulls_watch: Subscription,
    search: Search,
    search_input: Entity<TextInput>,
    /// Whether the search syntax popover is open.
    search_help: bool,
    show_graph: bool,
    scroll: UniformListScrollHandle,
    context_menu: Option<(Point<Pixels>, Entity<Menu>)>,
    scope_menu: Option<Entity<Menu>>,
    /// Clear their menu when it is dismissed; replaced with each new menu.
    context_menu_dismissed: Option<Subscription>,
    scope_menu_dismissed: Option<Subscription>,
    /// A drag over the rows (`crate::drag`).
    drag: ListDrag,
    /// How the rows were laid out at the last drag move, for autoscroll's placing.
    drag_layout: Option<RowLayout>,
    /// The rows being dragged, from the drag's value.
    drag_rows: Option<Range<usize>>,
    /// What dropping at the drag's place would do, decided once per place.
    drop_verdict: Option<(DropPlace, DropVerdict)>,
    /// The graph lane under the pointer, drawn heavier (`list/lane_hover.rs`).
    lane_hover: lane_hover::LaneHover,
    /// How many rows the lane layout has placed since the list was made, across walks: lane
    /// hover must leave it alone (tests).
    rows_laid_out: usize,
    /// The order a dropped move shows until its rewrite lands.
    preview: Option<DropPreview>,
    _search_events: Subscription,
    /// A shallow clone's last row ([`shallow`]).
    shallow: shallow::ShallowRow,
}

impl EventEmitter<CommitListEvent> for CommitList {}

impl std::fmt::Debug for CommitList {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CommitList")
            .field("rows", &self.log.len())
            .field("load", &self.load)
            .field("scope", &self.scope)
            .field("selection", &self.selection)
            .finish_non_exhaustive()
    }
}

impl CommitList {
    /// The list for the active repository, reading its first page.
    pub(crate) fn new(window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let active = ActiveRepository::new(
            // Status for the working-copy row; a status-only change re-reads no commits.
            RefreshScope::HEAD | RefreshScope::BRANCHES | RefreshScope::TAGS | RefreshScope::STATUS,
            window,
            cx,
            |this, _, cx| this.sync(cx),
        );
        let search_input = cx.new(|cx| {
            TextInput::new(window, cx)
                .placeholder("Search commits")
                .search()
        });
        let search_events = cx.subscribe_in(
            &search_input,
            window,
            |this, input, event: &TextInputEvent, window, cx| match event {
                TextInputEvent::Changed => {
                    let text = input.read(cx).text().to_owned();
                    this.set_search(&text, cx);
                }
                TextInputEvent::Cancelled => {
                    input.update(cx, |input, cx| input.set_text("", cx));
                    this.set_search("", cx);
                    this.focus_handle.focus(window, cx);
                }
                TextInputEvent::Confirmed => this.focus_handle.focus(window, cx),
                _ => {}
            },
        );
        let sync = crate::AppState::global(cx).sync.clone();
        let open_pulls_watch = cx.observe(&sync, |this, _, cx| this.read_open_pulls(cx));
        let mut list = Self {
            focus_handle: cx.focus_handle(),
            active,
            log: HistoryLog::default(),
            load: Load::Idle,
            source: None,
            generation: 0,
            scope: Scope::Current,
            facts: RepoFacts::default(),
            branch: None,
            changed_files: 0,
            local_branches: Vec::new(),
            all_branches: AllBranches::default(),
            remote_only: RemoteOnly::default(),
            model_watch: None,
            signed: 0..0,
            signature_tasks: Vec::new(),
            drawn: DrawnRows::default(),
            times: Vec::new(),
            _clock: Self::follow_clock(cx),
            graph_spacing: GraphSpacing::default(),
            graph_scroll: graph_scroll::GraphScroll::default(),
            page_task: None,
            wanted: 0,
            selection: None,
            restore: None,
            pending: None,
            reveal: None,
            restoring: None,
            place: None,
            pending_menu: None,
            pending_steps: 0,
            show_task: None,
            times_drawn: 0,
            width: crate::ui_state::pane_width(
                LIST_SPLITTER,
                metrics::HISTORY_LIST_WIDTH,
                (
                    metrics::HISTORY_LIST_MIN_WIDTH,
                    metrics::HISTORY_LIST_MAX_WIDTH,
                ),
                cx,
            ),
            avatars: Avatars::default(),
            pages: Vec::new(),
            open_pull_heads: HashMap::new(),
            _open_pulls_watch: open_pulls_watch,
            search: Search::default(),
            search_input,
            search_help: false,
            show_graph: crate::ui_state::view_flag(GRAPH_VIEW, cx).unwrap_or(true),
            scroll: UniformListScrollHandle::new(),
            context_menu: None,
            scope_menu: None,
            context_menu_dismissed: None,
            scope_menu_dismissed: None,
            drag: ListDrag::default(),
            drag_layout: None,
            drag_rows: None,
            drop_verdict: None,
            lane_hover: lane_hover::LaneHover::default(),
            rows_laid_out: 0,
            preview: None,
            _search_events: search_events,
            shallow: shallow::ShallowRow::default(),
        };
        list.sync(cx);
        list.read_open_pulls(cx);
        list
    }

    /// Takes the open pull requests' head commits from the sync service, when it follows the
    /// active repository; draws again only when they changed.
    fn read_open_pulls(&mut self, cx: &mut Context<'_, Self>) {
        let state = crate::AppState::global(cx);
        let sync = state.sync.read(cx);
        // The list is the one of the repository set with `set_repository` (the active one's
        // GitHub repository), not of the followed branch's push target, which a branch
        // without an upstream does not have.
        let follows_active = sync
            .open_pulls_repository()
            .zip(self.github_repository(cx))
            .is_some_and(|((host, repo), github)| {
                host == github.host
                    && repo.owner.eq_ignore_ascii_case(&github.owner)
                    && repo.name.eq_ignore_ascii_case(&github.name)
            });
        let heads: HashMap<Oid, u64> = if follows_active {
            sync.open_pulls()
                .pulls
                .iter()
                .filter_map(|pull| Some((pull.head.sha.parse().ok()?, pull.number)))
                .collect()
        } else {
            HashMap::new()
        };
        if heads != self.open_pull_heads {
            self.open_pull_heads = heads;
            cx.notify();
        }
    }

    /// The GitHub repository the listed repository belongs to, when it has a GitHub remote.
    fn github_repository(&self, cx: &App) -> Option<lycoris_git::RemoteRepo> {
        let model = self.model(cx)?;
        github_remote(&model.read(cx).snapshot()?.remotes)
    }

    /// The pull request `commit`'s row shows a badge for: the open one it is the head of,
    /// else the one its summary names.
    fn pull_of(&self, commit: &lycoris_git::CommitSummary) -> Option<u64> {
        self.open_pull_heads
            .get(&commit.oid)
            .copied()
            .or_else(|| self.log.pull_named(commit))
    }

    /// The pull request badge of the row under the cursor, when the repository is on GitHub
    /// (tests, and `P`).
    pub(crate) fn cursor_pull(&self, cx: &App) -> Option<(lycoris_git::RemoteRepo, u64)> {
        let number = self.pull_of(&self.cursor_row()?.commit)?;
        Some((self.github_repository(cx)?, number))
    }

    /// `P`: opens the pull request of the commit under the cursor in the app.
    fn on_open_pull(
        &mut self,
        _: &OpenCommitPull,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if let Some((repo, number)) = self.cursor_pull(cx) {
            window.dispatch_action(
                Box::new(crate::pull_requests::OpenPullRequest { repo, number }),
                cx,
            );
        }
    }

    /// The active repository's model.
    pub(crate) fn model(&self, cx: &App) -> Option<Entity<RepositoryModel>> {
        self.active.model(cx).cloned()
    }

    /// The current branch's name, if `HEAD` is on one.
    pub(crate) fn branch(&self) -> Option<SharedString> {
        self.branch.clone()
    }

    /// The loaded history.
    pub(crate) fn log(&self) -> &HistoryLog {
        &self.log
    }

    /// The label of the highlighted entry of the open commit context menu.
    pub(crate) fn context_menu_highlight(&self, cx: &App) -> Option<SharedString> {
        self.context_menu.as_ref()?.1.read(cx).highlighted_label()
    }

    /// The selected rows, top (newest) first.
    pub(crate) fn selected_rows(&self) -> Vec<&Row> {
        self.selection.map_or_else(Vec::new, |selection| {
            selection
                .rows()
                .filter_map(|index| self.shown_row(index))
                .collect()
        })
    }

    /// The shown indices of the selection's top and bottom rows.
    pub(crate) fn selection_bounds(&self) -> Option<(usize, usize)> {
        self.selection
            .map(|selection| (*selection.rows().start(), *selection.rows().end()))
    }

    /// The row under the cursor: the commit the detail shows.
    pub(crate) fn cursor_row(&self) -> Option<&Row> {
        self.shown_row(self.selection?.cursor())
    }

    /// What the selection allows.
    pub(crate) fn abilities(&self) -> Abilities {
        Abilities::of(&self.selected_rows(), self.facts)
    }

    /// How many rows are shown (the matches while searching).
    pub(crate) fn shown_len(&self) -> usize {
        if self.search.active() {
            self.search.len()
        } else {
            self.log.len()
        }
    }

    /// Whether every commit of the walk is loaded.
    pub(crate) fn fully_loaded(&self) -> bool {
        !self.log.has_more()
    }

    /// Whether the first page of the current walk is still being read: the rows shown, if
    /// any, are the previous walk's (a scope change keeps them until the new page arrives).
    pub(crate) fn is_loading(&self) -> bool {
        self.load == Load::Loading
    }

    /// The shown row at `index`.
    fn shown_row(&self, index: usize) -> Option<&Row> {
        if self.search.active() {
            return self.search.row(index, &self.log);
        }
        let row = if let Some(preview) = &self.preview
            && let Some(&row) = index
                .checked_sub(preview.start)
                .and_then(|offset| preview.order.get(offset))
        {
            row
        } else {
            index
        };
        self.log.row(row)
    }

    /// The shown index of `oid`, if it is loaded and shown.
    fn shown_position(&self, oid: Oid) -> Option<usize> {
        if self.search.active() {
            return self.search.position(oid, &self.log);
        }
        self.log.position(oid)
    }

    /// Asks for `rows` (shown indices) to be selected once the next reload in which `HEAD`
    /// moved lands: where a quick action's result will be.
    pub(crate) fn select_after_rewrite(&mut self, rows: Range<usize>) {
        self.pending = Some(Pending {
            head_before: self.facts.head,
            rows,
        });
    }

    /// Selects `oid`, reading pages until it is loaded; clears the search if it hides it.
    pub(crate) fn reveal(&mut self, oid: Oid, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.reveal_range(oid, oid, window, cx);
    }

    /// The list's width.
    pub(crate) fn width(&self) -> Pixels {
        self.width
    }

    /// The list as an element that draws its last frame again until the list notifies: its rows
    /// are half of what a History frame costs, and most frames (a commit's message, files and
    /// signature arriving) are about the other pane. Everything the rows read reaches them:
    /// the list watches the repository's model and the clock ([`Self::follow_clock`]), and
    /// themes, settings and shortcuts redraw the whole window.
    pub(crate) fn element(list: &Entity<Self>, cx: &App) -> gpui::AnyElement {
        let frame = StyleRefinement::default()
            .flex_none()
            .w(list.read(cx).width)
            .h_full();
        list.clone().cached(frame).into_any_element()
    }

    /// Looks every half minute whether a time on the screen reads differently ("now", then
    /// "1m") and draws the list again only then, so an idle window draws nothing.
    fn follow_clock(cx: &Context<'_, Self>) -> Task<()> {
        cx.spawn(async move |list, cx| {
            loop {
                cx.background_executor().timer(CLOCK_TICK).await;
                let looked = list.update(cx, |list, cx| {
                    let style = crate::clock::date_style(cx);
                    let passed = list
                        .times
                        .iter()
                        .any(|(time, written)| commit_time(*time, style) != written.as_ref());
                    if passed {
                        // Not again until they are drawn: the list may not be on the screen.
                        list.times.clear();
                        cx.notify();
                    }
                });
                if looked.is_err() {
                    break;
                }
            }
        })
    }

    /// The times of the rows on the screen as they were last written.
    pub(crate) fn times_written(&self) -> Vec<SharedString> {
        self.times
            .iter()
            .map(|(_, written)| written.clone())
            .collect()
    }

    /// How many times the list was rendered; a frame that reuses its drawing does not count.
    pub(crate) fn times_drawn(&self) -> usize {
        self.times_drawn
    }

    /// Sets the list's width (the screen's splitter keeps it within its range) and remembers
    /// it for the next launch.
    pub(crate) fn set_width(&mut self, width: Pixels, cx: &mut Context<'_, Self>) {
        if self.width != width {
            self.width = width;
            // A narrower gutter keeps the selected commit's lane in view when it was in view;
            // a window the person scrolled away from it stays where they put it.
            if self
                .cursor_row()
                .is_some_and(|row| self.graph_spacing.shows(row.graph.column))
            {
                self.reveal_cursor_lane();
            }
            crate::ui_state::remember_pane_width(LIST_SPLITTER, width, cx);
            cx.notify();
        }
    }

    /// Shift+F10 or Menu: the selection's context menu below the cursor row (the first
    /// row when nothing is selected), as if it had been right-clicked.
    fn open_menu_from_keyboard(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.shown_len() == 0 {
            return;
        }
        let index = if let Some(selection) = self.selection {
            selection.cursor()
        } else {
            self.select(Selection::single(0), cx);
            0
        };
        self.scroll.scroll_to_item(index, ScrollStrategy::Nearest);
        if let Some(position) = row_menu_anchor(&self.scroll, index, metrics::KEYBOARD_MENU_INSET) {
            self.open_context_menu(index, position, window, cx);
        }
    }

    /// Selects commit `oid` wherever it is (`history::ShowCommit`): when the current scope
    /// cannot contain it (it is not an ancestor of `HEAD`, or of the branch shown), the
    /// list widens to every branch and tag first, then reads pages until the commit is
    /// loaded or the history ends. The ancestry check runs off the UI thread.
    pub(crate) fn show_commit(
        &mut self,
        oid: Oid,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let tip = match &self.scope {
            Scope::All if self.shows_remote_only() => {
                self.show_task = None;
                self.reveal(oid, window, cx);
                return;
            }
            // Without the remote-only branches, a commit on `HEAD` is surely shown; any
            // other widens the list to them.
            Scope::Current | Scope::Local | Scope::All => self.facts.head,
            Scope::Branch { tip, .. } => Some(*tip),
        };
        let repository = self
            .model(cx)
            .and_then(|model| model.read(cx).repository().cloned());
        let (Some(tip), Some(repository)) = (tip, repository) else {
            self.show_everything(cx);
            self.reveal(oid, window, cx);
            return;
        };
        let check = cx.background_spawn(async move { repository.merge_base(oid, tip) });
        self.show_task = Some(cx.spawn_in(window, async move |this, cx| {
            let in_scope = matches!(check.await, Ok(Some(base)) if base == oid);
            this.update_in(cx, |this, window, cx| {
                if !in_scope {
                    this.show_everything(cx);
                }
                this.reveal(oid, window, cx);
            })
            .ok();
        }));
    }

    /// Widens the list to every branch, remote-only ones included, and tag.
    fn show_everything(&mut self, cx: &mut Context<'_, Self>) {
        if self.shows_remote_only() {
            self.set_scope(Scope::All, cx);
        } else {
            self.set_remote_only(true, cx);
        }
    }

    /// Selects the run from `anchor` to `cursor`, reading pages until both are loaded;
    /// clears the search if it does not show them.
    pub(crate) fn reveal_range(
        &mut self,
        anchor: Oid,
        cursor: Oid,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let hidden = |this: &Self, oid| this.shown_position(oid).is_none();
        if self.search.active() && (hidden(self, anchor) || hidden(self, cursor)) {
            // The commit to show is what was asked for, not what was selected before.
            self.search.before = None;
            self.search_input
                .update(cx, |input, cx| input.set_text("", cx));
            self.set_search("", cx);
        }
        self.focus_handle.focus(window, cx);
        self.reveal = Some((anchor, cursor));
        // A commit asked for is read for to the end of the history.
        self.restoring = None;
        if !self.try_reveal(cx) {
            self.load_more(cx);
        }
    }

    /// Selects the run waiting to be revealed, if it is loaded; gives up once everything is.
    fn try_reveal(&mut self, cx: &mut Context<'_, Self>) -> bool {
        let Some((anchor, cursor)) = self.reveal else {
            return false;
        };
        if let (Some(anchor), Some(cursor)) =
            (self.shown_position(anchor), self.shown_position(cursor))
        {
            let selection = Selection::single(anchor).extend_to(cursor);
            let restoring = self.restoring.take();
            self.select_rows(selection, restoring, cx);
            return true;
        }
        let exhausted = if self.search.active() {
            self.search.settled()
        } else {
            self.load == Load::Ready && !self.log.has_more()
        };
        // A reload's selection is looked for only so far (`RESTORE_SEARCH_ROWS`).
        let given_up = !self.search.active()
            && self
                .restoring
                .is_some_and(|restoring| self.log.len() >= restoring.until);
        if exhausted || given_up {
            self.reveal = None;
            if let Some(restoring) = self.restoring.take() {
                // Its commit is not in the walk any more: the rows selected before the
                // reload are selected again, as far as the list has them.
                self.select_rows(restoring.before, Some(restoring), cx);
            }
        }
        false
    }

    /// Opens the context menu for the selection at `position`; while the list is still
    /// loading or revealing a commit, it opens once that is done.
    pub(crate) fn open_menu_for_selection(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        match self.selection {
            Some(selection) if self.reveal.is_none() && self.load == Load::Ready => {
                self.open_context_menu(selection.cursor(), position, window, cx);
            }
            _ => {
                self.pending_menu = Some(position);
                cx.notify();
            }
        }
    }

    /// Re-reads the facts from the snapshot and reloads when the refs or the repository
    /// changed.
    fn sync(&mut self, cx: &mut Context<'_, Self>) {
        let Some(model) = self.active.model(cx).cloned() else {
            self.clear(cx);
            return;
        };
        let (id, state, snapshot) = {
            let model = model.read(cx);
            (model.id, model.state().clone(), model.snapshot().cloned())
        };
        if self
            .model_watch
            .as_ref()
            .is_none_or(|(watched, _)| *watched != id)
        {
            let watch = cx.observe(&model, |this, model, cx| {
                if let Some(preview) = &mut this.preview
                    && model.read(cx).is_busy()
                {
                    preview.job_seen = true;
                }
                this.apply_stored_remote_only(&model, cx);
                // Signature verdicts may have landed; only the visible rows are drawn again.
                cx.notify();
            });
            self.model_watch = Some((id, watch));
        }
        let Some(snapshot) = snapshot.filter(|_| state == RepoState::Open) else {
            if self.source.is_some_and(|(source, _)| source != id) {
                self.clear(cx);
            }
            return;
        };
        // A status refresh (a file saved) leaves the refs as they were: only the facts it can
        // change are read again, and the refs, which can number thousands, are left alone.
        self.read_status_facts(&snapshot);
        let source = (id, snapshot.refs_generation);
        if self.source == Some(source) {
            // A rewrite that ended without moving the refs failed: show the order as it is.
            if self
                .preview
                .as_ref()
                .is_some_and(|preview| preview.job_seen && !model.read(cx).is_busy())
            {
                self.preview = None;
            }
            cx.notify();
            return;
        }
        self.read_ref_facts(&snapshot);
        self.check_shallow(&model, cx);
        let same_repository = self.source.is_some_and(|(source, _)| source == id);
        if !same_repository {
            // The scope this repository was left on, in this run or an earlier one.
            self.scope = remembered_scope(id, cx).unwrap_or(Scope::Current);
            // `None` until the stored choice is read after the repository opens; the watch
            // applies it when it arrives.
            self.remote_only = model
                .read(cx)
                .remote_only_branches()
                .map_or_default(RemoteOnly::from);
            self.selection = None;
            self.pending = None;
        }
        self.source = Some(source);
        self.reload(&snapshot, cx);
    }

    /// Shows nothing: no repository is open.
    fn clear(&mut self, cx: &mut Context<'_, Self>) {
        self.generation += 1;
        self.source = None;
        self.log = HistoryLog::default();
        self.pages.clear();
        self.search.start_over();
        self.page_task = None;
        self.signed = 0..0;
        self.signature_tasks.clear();
        self.selection = None;
        self.load = Load::Idle;
        self.facts = RepoFacts::default();
        cx.emit(CommitListEvent::SelectionChanged);
        cx.emit(CommitListEvent::RowsChanged);
        cx.notify();
    }

    /// Reads what any refresh can change: `HEAD`, the operation in progress, the remotes and
    /// the working tree's changes. Constant work, whatever the number of refs.
    fn read_status_facts(&mut self, snapshot: &RepoSnapshot) {
        self.facts = RepoFacts {
            head: snapshot.head.oid(),
            on_branch: matches!(snapshot.head, Head::Branch { .. }),
            operation: !matches!(*snapshot.operation, Operation::None),
            github: github_remote(&snapshot.remotes).is_some(),
            staged: snapshot
                .status
                .entries
                .iter()
                .any(|entry| entry.index.is_some()),
        };
        self.changed_files = snapshot.status.entries.len();
        self.branch = match &snapshot.head {
            Head::Branch { name, .. } => Some(name.to_str_lossy().into_owned().into()),
            Head::Detached { .. } | Head::Unborn { .. } => None,
        };
    }

    /// Reads what only a change of the refs (or of the repository) can change: the local
    /// branches and what "All branches" walks. Linear in the refs.
    fn read_ref_facts(&mut self, snapshot: &RepoSnapshot) {
        self.local_branches = snapshot
            .branches
            .iter()
            .filter(|branch| branch.kind == BranchKind::Local)
            .map(|branch| (branch.name.to_str_lossy().into_owned().into(), branch.oid))
            .collect();
        self.all_branches =
            AllBranches::read(snapshot.head.oid(), &snapshot.branches, &snapshot.tags);
        if let Scope::Branch { name, tip } = &mut self.scope {
            match self
                .local_branches
                .iter()
                .find(|(branch, _)| branch == name)
            {
                Some((_, oid)) => *tip = *oid,
                None => self.scope = Scope::Current,
            }
        }
    }

    /// Reads the history again from the first page; what is shown stays until it arrives.
    fn reload(&mut self, snapshot: &RepoSnapshot, cx: &mut Context<'_, Self>) {
        self.follow_scrolling(cx);
        if self.load == Load::Ready {
            self.place = self.place(cx);
        }
        self.restore = self.selected_run();
        if snapshot.head.oid().is_none() && matches!(self.scope, Scope::Current) {
            // An unborn branch has no history to walk.
            self.generation += 1;
            self.page_task = None;
            self.log = HistoryLog::new(log_context(snapshot, &self.scope));
            self.log.append(&LogPage::default());
            self.pages.clear();
            self.restart_search(cx);
            self.selection = None;
            self.load = Load::Ready;
            cx.emit(CommitListEvent::SelectionChanged);
            cx.emit(CommitListEvent::RowsChanged);
            cx.notify();
            return;
        }
        if self.load != Load::Ready {
            self.load = Load::Loading;
        }
        self.request_page(0, Some(log_context(snapshot, &self.scope)), cx);
        cx.notify();
    }

    /// Reads the page at `offset`; `context` starts a new walk.
    fn request_page(
        &mut self,
        offset: usize,
        context: Option<LogContext>,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(model) = self.active.model(cx).cloned() else {
            return;
        };
        if context.is_some() {
            self.generation += 1;
        }
        let generation = self.generation;
        let query = LogQuery {
            scope: self.log_scope(),
            offset,
            limit: PAGE,
        };
        let read = model.update(cx, |model, cx| model.log(query, cx));
        self.page_task = Some(cx.spawn(async move |this, cx| {
            let page = read.await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                this.page_task = None;
                match page {
                    Ok(page) => this.page_loaded(page, context, cx),
                    Err(error) => {
                        this.load = Load::Failed(error.to_string().into());
                        cx.notify();
                    }
                }
            });
        }));
    }

    fn page_loaded(
        &mut self,
        page: Arc<LogPage>,
        context: Option<LogContext>,
        cx: &mut Context<'_, Self>,
    ) {
        let first = context.is_some();
        self.follow_scrolling(cx);
        if let Some(context) = context {
            self.preview = None;
            self.log = HistoryLog::new(context);
            self.pages.clear();
            // The history changed under the search: it runs again over the new one.
            self.restart_search(cx);
        }
        let first_row = self.log.len();
        self.rows_laid_out += page.commits.len();
        self.log.append(&page);
        self.signed = 0..0;
        self.pages.push((first_row, page));
        self.load = Load::Ready;
        if first {
            self.restore_selection(cx);
        }
        self.keep_place(cx);
        self.apply_pending_steps(cx);
        self.try_reveal(cx);
        self.remember_loaded(cx);
        cx.emit(CommitListEvent::RowsChanged);
        self.load_more_if_needed(cx);
        cx.notify();
    }

    /// Selects what was selected before a reload, where a quick action's result landed, or
    /// the first row.
    fn restore_selection(&mut self, cx: &mut Context<'_, Self>) {
        let count = self.shown_len();
        let selected_before = self.restore.map(|(_, cursor)| cursor);
        let pending = self.pending.take();
        let selection = match pending {
            Some(pending) if pending.head_before != self.facts.head => {
                let end = pending.rows.end.saturating_sub(1).max(pending.rows.start);
                Selection::single(end)
                    .extend_to(pending.rows.start)
                    .clamp(count)
            }
            other if self.search.active() => {
                // The matches of the new walk are not known yet: select the same run once
                // the search finds it.
                self.pending = other;
                self.reveal = self.restore.take().or(self.reveal);
                self.restoring = None;
                None
            }
            other => {
                self.pending = other;
                let restore = self.restore.take();
                let found = restore.and_then(|(anchor, cursor)| {
                    let cursor = self.shown_position(cursor)?;
                    let anchor = self.shown_position(anchor).unwrap_or(cursor);
                    Some(Selection::single(anchor).extend_to(cursor))
                });
                match restore {
                    // The selected commit is further down than the first page: the pages
                    // are read until it arrives (`try_reveal`), rather than selecting
                    // whatever commit now sits at its old row. Only so far, though: a
                    // commit that left the walk is never found, and its old rows are
                    // selected again instead (`RESTORE_SEARCH_ROWS`).
                    Some(restore) if found.is_none() && self.log.has_more() => {
                        let before = self.selection.unwrap_or_else(|| Selection::single(0));
                        let until = before.rows().end().saturating_add(RESTORE_SEARCH_ROWS);
                        self.reveal = Some(restore);
                        self.restoring = Some(Restoring {
                            before,
                            until,
                            into_view: self.place.as_ref().is_none_or(|place| place.cursor_shown),
                        });
                        None
                    }
                    _ => found
                        .or_else(|| self.selection.and_then(|selection| selection.clamp(count)))
                        .or_else(|| Selection::single(0).clamp(count)),
                }
            }
        };
        self.restore = None;
        self.selection = selection;
        if let Some(selection) = selection {
            // A refresh that keeps the same commit selected keeps what is on the screen, and
            // the gutter's sideways scroll; another commit comes into view with its lane.
            let same = self.cursor_row().map(|row| row.commit.oid) == selected_before;
            if !same {
                self.place = None;
                self.reveal_cursor_lane();
            }
            if self.place.as_ref().is_none_or(|place| place.cursor_shown) {
                self.scroll
                    .scroll_to_item(selection.cursor(), ScrollStrategy::Nearest);
            }
        }
        cx.emit(CommitListEvent::SelectionChanged);
    }

    /// Takes what is on the screen now as the place to keep when the user scrolled while the
    /// rows were read again.
    fn follow_scrolling(&mut self, cx: &App) {
        let Some(place) = &mut self.place else {
            return;
        };
        let handle = self.scroll.0.borrow().base_handle.clone();
        let scrolled = -handle.offset().y;
        match place.scrolled {
            Some(before) if scrolled == before => {}
            // Moved up by the end of a list that has fewer rows so far.
            Some(before) if scrolled < before && scrolled >= handle.max_offset().y => {
                place.scrolled = Some(scrolled);
            }
            _ => self.place = self.place(cx),
        }
    }

    /// What is on the screen now; `None` while no rows are.
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_precision_loss,
        clippy::cast_sign_loss,
        reason = "a row index, never negative and far below f32's exact integer range"
    )]
    fn place(&self, cx: &App) -> Option<Place> {
        let handle = self.scroll.0.borrow().base_handle.clone();
        let (scrolled, height) = (-handle.offset().y, handle.bounds().size.height);
        if self.shown_len() == 0 || height <= Pixels::ZERO {
            return None;
        }
        let row_height = cx.theme().commit_row_height();
        let row = (scrolled / row_height).floor().max(0.0) as usize;
        let cursor_shown = self.selection.is_some_and(|selection| {
            let top = row_height * selection.cursor() as f32;
            top + row_height > scrolled && top < scrolled + height
        });
        Some(Place {
            scrolled: Some(scrolled),
            // At its top the list stays there, and shows what was added above.
            top: (row > 0)
                .then(|| self.shown_row(row).map(|shown| shown.commit.oid))
                .flatten()
                .map(|oid| (oid, row, scrolled)),
            cursor_shown,
        })
    }

    /// Scrolls so that the commit that was at the top of the screen before a reload is there
    /// again, whatever was added above it. A commit further down than what is read is waited
    /// for as far as a selection is ([`RESTORE_SEARCH_ROWS`]).
    #[expect(
        clippy::cast_precision_loss,
        reason = "row indices stay far below f32's exact integer range in practice"
    )]
    fn keep_place(&mut self, cx: &App) {
        let Some((oid, row, scrolled)) = self.place.as_ref().and_then(|place| place.top) else {
            self.place = None;
            return;
        };
        if let Some(now) = self.shown_position(oid) {
            let moved = cx.theme().commit_row_height() * (now as f32 - row as f32);
            let handle = self.scroll.0.borrow().base_handle.clone();
            handle.set_offset(gpui::point(handle.offset().x, -(scrolled + moved)));
            self.place = None;
        } else if self.search.active()
            || !self.log.has_more()
            || self.log.len() >= row.saturating_add(RESTORE_SEARCH_ROWS)
        {
            self.place = None;
        }
    }

    /// Reads the next page when the shown rows near the end of what is loaded, or always
    /// while a reveal needs the rest. A search reads no pages: the engine covers the history
    /// the list has not loaded.
    fn load_more_if_needed(&mut self, cx: &mut Context<'_, Self>) {
        if self.search.active() {
            return;
        }
        let near_end = self.wanted + PREFETCH >= self.shown_len();
        if near_end || self.reveal.is_some() || self.place.is_some() {
            self.load_more(cx);
        }
    }

    fn load_more(&mut self, cx: &mut Context<'_, Self>) {
        if self.page_task.is_none() && self.load == Load::Ready && self.log.has_more() {
            let offset = self.log.len();
            self.request_page(offset, None, cx);
        }
    }

    /// Whether "All branches" shows the remote-only branches now.
    fn shows_remote_only(&self) -> bool {
        match self.remote_only {
            RemoteOnly::Automatic => self.all_branches.remote_only <= REMOTE_ONLY_SHOWN_UP_TO,
            RemoteOnly::Shown => true,
            RemoteOnly::Hidden => false,
        }
    }

    /// What the walk of the current scope starts from.
    fn log_scope(&self) -> LogScope {
        match &self.scope {
            Scope::Current => LogScope::Head,
            Scope::Local => LogScope::LocalBranches,
            Scope::All if self.shows_remote_only() => LogScope::All,
            Scope::All => LogScope::Tips(self.all_branches.tips.clone()),
            Scope::Branch { tip, .. } => LogScope::Tips(vec![*tip]),
        }
    }

    /// Notes the rows being drawn and, once per frame, at its end: settles the graph gutter
    /// for the rows drawn last ([`CommitList::settle_graph`]) and schedules the signature
    /// request for them ([`CommitList::read_signatures`]).
    ///
    /// Not asked for right away: `uniform_list` renders its first row alone to measure the
    /// row height (twice a frame, in layout and prepaint) before the visible rows, so the rows
    /// of the frame's last call are the visible ones. Asking on every call made the measuring
    /// call ask for row 0 and its margin, as if row 0 were all that is on screen; scrolled
    /// away from the top, the two ranges replaced each other's request every frame, which
    /// killed the verifier before it answered.
    fn schedule_signatures(
        &mut self,
        range: &Range<usize>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.drawn.note(range) {
            cx.defer_in(window, |this, _, cx| {
                let drawn = this.drawn.take();
                this.settle_graph(&drawn, cx);
                this.read_signatures(&drawn, cx);
            });
        }
    }

    /// Asks the model to verify the signatures of the rows around `visible`, unless the last
    /// requests covered them. Called once per frame after drawing: the check is
    /// constant time, and requests (off the UI thread) are made only when the visible rows
    /// leave the asked-for ones or the rows change. Kept verdicts are skipped by the model
    /// and reads already running are joined, so asking again is cheap.
    ///
    /// The visible rows go in a request of their own, ahead of the margin
    /// ([`SignatureRequests`]): the verifier runs once per signed commit, so on a page of
    /// signed commits (a default branch merged through GitHub) one batch of visible rows and
    /// margin kept the badges on screen waiting for twice as many verifier runs or more.
    fn read_signatures(&mut self, visible: &Range<usize>, cx: &mut Context<'_, Self>) {
        let len = self.shown_len();
        let Some(requests) = SignatureRequests::around(visible, len) else {
            return;
        };
        if self.signed.start <= requests.visible.start && requests.visible.end <= self.signed.end {
            return;
        }
        let Some(model) = self.active.model(cx).cloned() else {
            return;
        };
        let oid = |index| self.shown_row(index).map(|row| row.commit.oid);
        let visible: Vec<Oid> = requests.visible.clone().filter_map(oid).collect();
        let margin: Vec<Oid> = requests
            .margin
            .clone()
            .into_iter()
            .flatten()
            .filter_map(oid)
            .collect();
        self.signed = requests.covered;
        self.signature_tasks = model.update(cx, |model, cx| {
            vec![
                model.read_signatures(visible, cx),
                model.read_signatures(margin, cx),
            ]
        });
    }

    /// Applies the remembered remote-only choice of `model` when it is the repository shown
    /// and differs from the list's, walking again if "All branches" now shows other commits.
    fn apply_stored_remote_only(
        &mut self,
        model: &Entity<RepositoryModel>,
        cx: &mut Context<'_, Self>,
    ) {
        let model = model.read(cx);
        if self.source.is_none_or(|(source, _)| source != model.id) {
            return;
        }
        let Some(stored) = model.remote_only_branches().map(RemoteOnly::from) else {
            return;
        };
        if stored == self.remote_only {
            return;
        }
        let showed = self.shows_remote_only();
        self.remote_only = stored;
        if self.scope == Scope::All
            && self.shows_remote_only() != showed
            && let Some(snapshot) = self.active.snapshot(cx)
        {
            self.load = Load::Loading;
            self.reload(&snapshot, cx);
        }
        cx.notify();
    }

    /// Shows or hides the remote-only branches, switching to "All branches". The choice is
    /// remembered for the repository (written in the background by the model).
    pub(crate) fn set_remote_only(&mut self, shown: bool, cx: &mut Context<'_, Self>) {
        let unchanged = self.shows_remote_only() == shown && self.scope == Scope::All;
        let (remote_only, stored) = if shown {
            (RemoteOnly::Shown, RemoteOnlyBranches::Shown)
        } else {
            (RemoteOnly::Hidden, RemoteOnlyBranches::Hidden)
        };
        self.remote_only = remote_only;
        if let Some(model) = self.active.model(cx).cloned() {
            model.update(cx, |model, cx| model.set_remote_only_branches(stored, cx));
        }
        if unchanged {
            return;
        }
        self.scope = Scope::All;
        self.remember_scope(cx);
        if let Some(snapshot) = self.active.snapshot(cx) {
            self.load = Load::Loading;
            self.reload(&snapshot, cx);
        }
    }

    /// Changes which commits the list walks, and remembers it for the repository.
    pub(crate) fn set_scope(&mut self, scope: Scope, cx: &mut Context<'_, Self>) {
        if self.scope == scope {
            return;
        }
        self.scope = scope;
        self.remember_scope(cx);
        let snapshot = self.active.snapshot(cx);
        if let Some(snapshot) = snapshot {
            self.load = Load::Loading;
            self.reload(&snapshot, cx);
        }
    }

    /// Remembers the scope for the active repository, so History opens on it at the next
    /// launch. One branch's history is a visit, not a choice of view: it is not remembered.
    fn remember_scope(&self, cx: &mut Context<'_, Self>) {
        let name = match self.scope {
            Scope::Current => "current",
            Scope::Local => "local",
            Scope::All => "all",
            Scope::Branch { .. } => return,
        };
        if let Some(id) = self.active.model(cx).map(|model| model.read(cx).id) {
            crate::ui_state::remember_repository_view(id, SCOPE_VIEW, name, cx);
        }
    }

    // ---- Search ----

    /// Takes the search field's text: the loaded rows that surely match show at once, and
    /// the engine searches the whole history once the field rests. Clearing it shows the
    /// history again with the selection of before the search.
    fn set_search(&mut self, text: &str, cx: &mut Context<'_, Self>) {
        let was_active = self.search.active();
        let selected = self.selected_run();
        if !self.search.set_text(text) {
            return;
        }
        self.signed = 0..0;
        if self.search.active() {
            if !was_active {
                self.search.before = selected;
            }
            // Nothing is selected until the first match is found; the detail follows.
            self.selection = None;
            cx.emit(CommitListEvent::SelectionChanged);
            self.remember_loaded(cx);
            self.schedule_search(cx);
        } else if was_active {
            let before = self.search.before.take().or(selected);
            self.selection = before.and_then(|(anchor, cursor)| {
                let cursor = self.shown_position(cursor)?;
                let anchor = self.shown_position(anchor).unwrap_or(cursor);
                Some(Selection::single(anchor).extend_to(cursor))
            });
            if let Some(index) = self.selection.map(Selection::cursor) {
                self.scroll.scroll_to_item(index, ScrollStrategy::Center);
            }
            cx.emit(CommitListEvent::SelectionChanged);
        }
        cx.emit(CommitListEvent::RowsChanged);
        cx.notify();
    }

    /// The selected run as commits (anchor, cursor).
    fn selected_run(&self) -> Option<(Oid, Oid)> {
        let selection = self.selection?;
        let (top, bottom) = (*selection.rows().start(), *selection.rows().end());
        let anchor = if selection.cursor() == top {
            bottom
        } else {
            top
        };
        Some((
            self.shown_row(anchor)?.commit.oid,
            self.shown_row(selection.cursor())?.commit.oid,
        ))
    }

    /// Runs the search again over rows that changed under it (a reload).
    fn restart_search(&mut self, cx: &mut Context<'_, Self>) {
        self.search.start_over();
        self.signed = 0..0;
        if self.search.active() {
            self.selection = None;
            self.schedule_search(cx);
        }
    }

    /// Judges the rows loaded since the last run from memory, off the UI thread.
    fn remember_loaded(&mut self, cx: &mut Context<'_, Self>) {
        let Some(query) = self.search.query().cloned() else {
            return;
        };
        let (from, to) = (self.search.judged(), self.log.len());
        if self.search.memory_task.is_some() || from >= to {
            return;
        }
        let pages: Vec<LoadedPage> = self
            .pages
            .iter()
            .filter(|(first_row, page)| first_row + page.commits.len() > from)
            .cloned()
            .collect();
        let generation = self.search.generation();
        let judging =
            cx.background_spawn(async move { search::remembered_rows(&pages, &query, from) });
        self.search.memory_task = Some(cx.spawn(async move |this, cx| {
            let rows = judging.await;
            let _ = this.update(cx, |this, cx| {
                if this.search.generation() != generation {
                    return;
                }
                this.search.memory_task = None;
                this.search_changed(cx, |this| this.search.remember(rows, to));
                this.remember_loaded(cx);
            });
        }));
    }

    /// Starts the engine's search once the field has rested for [`search::DEBOUNCE`]. A
    /// newer call replaces the task, which drops the search it ran and so interrupts it.
    fn schedule_search(&mut self, cx: &mut Context<'_, Self>) {
        if self.search.query().is_none() {
            return;
        }
        let generation = self.search.generation();
        self.search.engine_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(search::DEBOUNCE).await;
            let started = this.update(cx, |this, cx| this.start_search(generation, cx));
            let Ok(Some(mut running)) = started else {
                return;
            };
            while let Some(update) = running.next().await {
                let applied = this.update(cx, |this, cx| {
                    if this.search.generation() != generation {
                        return;
                    }
                    let on_head = matches!(this.scope, Scope::Current);
                    this.search_changed(cx, |this| this.search.found(update, &this.log, on_head));
                });
                if applied.is_err() {
                    return;
                }
            }
        }));
    }

    /// Asks the model for the engine's search of the current question.
    fn start_search(
        &mut self,
        generation: u64,
        cx: &mut Context<'_, Self>,
    ) -> Option<lycoris_state::HistorySearch> {
        if self.search.generation() != generation {
            return None;
        }
        let query = self.search.query().cloned()?;
        let model = self.active.model(cx).cloned()?;
        let scope = self.log_scope();
        let now = crate::clock::now();
        let dates = SearchDates {
            now,
            utc_offset_seconds: time::utc_offset_at(now),
        };
        let started = model.update(cx, |model, cx| {
            model.search_history((*query).clone(), scope, dates, cx)
        });
        match started {
            Ok(running) => {
                self.search.searching();
                cx.notify();
                Some(running)
            }
            Err(error) => {
                self.search.failed(error.to_string().into());
                cx.notify();
                None
            }
        }
    }

    /// Applies `change` to the search's results, keeping the selected commits selected (a
    /// match found above them moves their rows down), selecting the first match when
    /// nothing is, and telling the screen.
    fn search_changed(&mut self, cx: &mut Context<'_, Self>, change: impl FnOnce(&mut Self)) {
        let selected = self.selected_run();
        change(self);
        self.signed = 0..0;
        if let Some((anchor, cursor)) = selected {
            let moved = self.shown_position(cursor).map(|cursor| {
                let anchor = self.shown_position(anchor).unwrap_or(cursor);
                Selection::single(anchor).extend_to(cursor)
            });
            if moved.is_some() && moved != self.selection {
                self.selection = moved;
            }
        }
        self.try_reveal(cx);
        if self.selection.is_none() && self.reveal.is_none() && self.shown_len() > 0 {
            self.selection = Some(Selection::single(0));
            cx.emit(CommitListEvent::SelectionChanged);
        }
        cx.emit(CommitListEvent::RowsChanged);
        cx.notify();
    }

    /// Ctrl+F: the keyboard moves to the search field, its text selected.
    fn on_search(&mut self, _: &SearchCommits, window: &mut Window, cx: &mut Context<'_, Self>) {
        let input = self.search_input.clone();
        input.read(cx).focus_handle(cx).focus(window, cx);
        input.update(cx, TextInput::select_all);
    }

    /// Puts `text` in the search field as if it had been typed.
    pub(crate) fn search_for(&mut self, text: &str, cx: &mut Context<'_, Self>) {
        self.search_input
            .update(cx, |input, cx| input.set_text(text, cx));
        self.set_search(text, cx);
    }

    /// The line under the rows while a search is set.
    pub(crate) fn search_footer(&self, cx: &App) -> Option<String> {
        self.search
            .footer(|count| crate::numbers::count_of(count, cx))
    }

    // ---- Selection ----

    /// Selects the rows the user asked for and brings them into view.
    fn select(&mut self, selection: Selection, cx: &mut Context<'_, Self>) {
        self.select_rows(selection, None, cx);
    }

    /// Selects rows: the user's choice, or (`restored`) the ones a reload brings back, which
    /// come into view only when they were there before.
    fn select_rows(
        &mut self,
        selection: Selection,
        restored: Option<Restoring>,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(selection) = selection.clamp(self.shown_len()) else {
            return;
        };
        // ↑/↓ typed while a reload looked for its rows go on from them.
        let steps = std::mem::take(&mut self.pending_steps);
        // A selection made now replaces one still waiting for its rows to load.
        self.reveal = None;
        self.restoring = None;
        // Made while the rows are read again, the user's choice moves the place to keep.
        if restored.is_none()
            && let Some(place) = &mut self.place
        {
            place.scrolled = None;
        }
        self.preview = None;
        // Its commit's lane comes into view even when the gutter was scrolled away from it.
        self.reveal_cursor_lane();
        if self.selection == Some(selection) {
            if self.graph_spacing.scrolls() {
                cx.notify();
            }
            return;
        }
        self.pending = None;
        self.selection = Some(selection);
        if self.restore.is_some() {
            self.restore = self.selected_run();
        }
        if restored.is_none_or(|restored| restored.into_view) {
            self.scroll
                .scroll_to_item(selection.cursor(), ScrollStrategy::Nearest);
        }
        self.wanted = self.wanted.max(selection.cursor());
        self.load_more_if_needed(cx);
        cx.emit(CommitListEvent::SelectionChanged);
        cx.notify();
        if restored.is_some() {
            self.pending_steps = steps;
            self.apply_pending_steps(cx);
        }
    }

    fn step(&mut self, down: bool, extend: bool, cx: &mut Context<'_, Self>) {
        let Some(selection) = self.selection else {
            let looked_for =
                self.load == Load::Ready && self.restoring.is_some() && !self.search.active();
            if self.load == Load::Loading || looked_for {
                // The first page is on its way, or the rows selected before a reload are
                // looked for: once they are selected, these apply.
                self.pending_steps += if down { 1 } else { -1 };
                return;
            }
            self.select(Selection::single(0), cx);
            return;
        };
        let cursor = selection.cursor();
        let next = if down {
            cursor + 1
        } else {
            cursor.saturating_sub(1)
        };
        if next >= self.shown_len() {
            if self.log.has_more() {
                self.pending_steps += 1;
            }
            self.load_more(cx);
            return;
        }
        let selection = if extend {
            selection.extend_to(next)
        } else {
            Selection::single(next)
        };
        self.select(selection, cx);
    }

    /// Moves the cursor by the ↑/↓ typed while rows were loading ([`Self::step`]), clamped to
    /// the rows shown; steps past them wait for the next page when there is one.
    fn apply_pending_steps(&mut self, cx: &mut Context<'_, Self>) {
        let steps = self.pending_steps;
        let (Some(selection), true) = (self.selection, steps != 0) else {
            return;
        };
        let last = self.shown_len().saturating_sub(1);
        let wanted = selection.cursor().saturating_add_signed(steps);
        let target = wanted.min(last);
        self.select(Selection::single(target), cx);
        let left = wanted - target;
        if left > 0 && self.log.has_more() {
            self.pending_steps = isize::try_from(left).unwrap_or(isize::MAX);
            self.load_more(cx);
        }
    }

    fn click(
        &mut self,
        index: usize,
        event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.focus_handle.focus(window, cx);
        let selection = match self.selection {
            Some(selection) if event.modifiers().shift => selection.extend_to(index),
            _ => Selection::single(index),
        };
        self.select(selection, cx);
        if event.click_count() >= 2 {
            cx.emit(CommitListEvent::OpenFiles);
        }
    }

    fn open_context_menu(
        &mut self,
        index: usize,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.focus_handle.focus(window, cx);
        if !self
            .selection
            .is_some_and(|selection| selection.contains(index))
        {
            self.select(Selection::single(index), cx);
        }
        let tags = match self.selected_rows().as_slice() {
            [row] => row
                .commit
                .refs
                .iter()
                .filter(|label| label.kind == lycoris_git::RefKind::Tag)
                .map(|label| label.name.to_string())
                .collect(),
            _ => Vec::new(),
        };
        let facts = MenuFacts {
            abilities: self.abilities(),
            count: self.selection.map_or(1, Selection::len),
            branch: self.branch.clone(),
            github: self.facts.github,
            tags,
        };
        let menu = commit_menu(&facts, &self.focus_handle, window, cx);
        self.context_menu_dismissed =
            Some(cx.subscribe(&menu, |this, _, _: &gpui::DismissEvent, cx| {
                this.context_menu = None;
                cx.notify();
            }));
        self.context_menu = Some((position, menu));
        cx.notify();
    }

    fn open_scope_menu(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let list = cx.weak_entity();
        let current = self.scope.clone();
        let choice = |scope: Scope| {
            let list = list.clone();
            let checked = current == scope;
            MenuEntry::new(scope.label(), move |_, cx| {
                let _ = list.update(cx, |list, cx| list.set_scope(scope.clone(), cx));
            })
            .checked(checked)
        };
        let branches: Vec<MenuEntry> = self
            .local_branches
            .iter()
            .map(|(name, tip)| {
                choice(Scope::Branch {
                    name: name.clone(),
                    tip: *tip,
                })
            })
            .collect();
        let remote_only = self.all_branches.remote_only;
        let shown = self.shows_remote_only();
        let toggle = (remote_only > 0).then(|| {
            let list = list.clone();
            MenuEntry::new(remote_only_label(remote_only), move |_, cx| {
                let _ = list.update(cx, |list, cx| list.set_remote_only(!shown, cx));
            })
            .checked(shown)
        });
        let menu = Menu::build(window, cx, move |menu| {
            let mut menu = menu
                .highlight_checked()
                .entry(choice(Scope::Current))
                .entry(choice(Scope::Local))
                .entry(choice(Scope::All));
            if let Some(toggle) = toggle {
                menu = menu.separator().entry(toggle);
            }
            if !branches.is_empty() {
                menu = menu.separator();
            }
            branches.into_iter().fold(menu, Menu::entry)
        });
        self.scope_menu_dismissed =
            Some(cx.subscribe(&menu, |this, _, _: &gpui::DismissEvent, cx| {
                this.scope_menu = None;
                cx.notify();
            }));
        self.scope_menu = Some(menu);
        cx.notify();
    }

    // ---- Actions ----

    fn on_select_next(&mut self, _: &SelectNext, _: &mut Window, cx: &mut Context<'_, Self>) {
        self.step(true, false, cx);
    }

    fn on_select_previous(
        &mut self,
        _: &SelectPrevious,
        _: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.step(false, false, cx);
    }

    fn on_extend_next(&mut self, _: &ExtendNext, _: &mut Window, cx: &mut Context<'_, Self>) {
        self.step(true, true, cx);
    }

    fn on_extend_previous(
        &mut self,
        _: &ExtendPrevious,
        _: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.step(false, true, cx);
    }

    fn on_jump_to_head(&mut self, _: &JumpToHead, window: &mut Window, cx: &mut Context<'_, Self>) {
        if let Some(head) = self.facts.head {
            self.reveal(head, window, cx);
        }
    }

    fn on_toggle_graph(&mut self, _: &ToggleGraph, _: &mut Window, cx: &mut Context<'_, Self>) {
        self.toggle_graph(cx);
    }

    /// Whether the graph's lanes are drawn (the search results never draw them).
    pub(crate) fn shows_graph(&self) -> bool {
        self.show_graph
    }

    /// Shows or hides the graph, and remembers it for the next launch.
    fn toggle_graph(&mut self, cx: &mut Context<'_, Self>) {
        self.show_graph = !self.show_graph;
        crate::ui_state::remember_view_flag(GRAPH_VIEW, self.show_graph, cx);
        cx.notify();
    }

    // ---- Rendering ----

    fn render_header(&self, window: &mut Window, cx: &mut Context<'_, Self>) -> gpui::AnyElement {
        let colors = cx.theme().colors;
        let graph_key = shortcut(&ToggleGraph, &self.focus_handle, window, cx);
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .h(cx.theme().panel_header_height())
            .px_2()
            .border_b(metrics::HAIRLINE)
            .border_color(colors.border_subtle)
            .child(div().flex_1().min_w_0().child(self.search_input.clone()))
            .child(
                div().flex_none().child(
                    PopoverAnchor::new(
                        IconButton::new("history-search-help", IconName::Info)
                            .toggled(self.search_help)
                            .tooltip("Search syntax", None)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.search_help = !this.search_help;
                                cx.notify();
                            })),
                    )
                    .popover(self.search_help.then(|| {
                        div()
                            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                                this.search_help = false;
                                cx.notify();
                            }))
                            .child(search::syntax_help(cx))
                    })),
                ),
            )
            .child(
                div().flex_none().child(
                    PopoverAnchor::new(
                        ToolbarButton::new("history-scope", self.scope.label())
                            .chevron()
                            .tooltip("Which commits to show", None)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_scope_menu(window, cx);
                            })),
                    )
                    .popover(self.scope_menu.clone()),
                ),
            )
            .child(
                IconButton::new("history-graph", IconName::GitGraph)
                    .toggled(self.show_graph)
                    .tooltip(
                        if self.show_graph {
                            "Hide graph"
                        } else {
                            "Show graph"
                        },
                        graph_key,
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_graph(cx))),
            )
            .into_any_element()
    }

    /// The banner offering to write a commit-graph while the active repository's model
    /// makes the offer. The list watches the model, so it is drawn again when the offer changes.
    fn render_commit_graph_offer(&self, cx: &App) -> Option<gpui::AnyElement> {
        let model = self.model(cx)?;
        if model.read(cx).commit_graph_offer() != CommitGraphOffer::Offered {
            return None;
        }
        let (write, dismiss) = (model.downgrade(), model.downgrade());
        let banner = Banner::new(
            "history-commit-graph-offer",
            Tone::Info,
            "History loads slowly in this repository",
        )
        .primary_action("Speed up", move |_, _, cx| {
            write
                .update(cx, |model, cx| model.write_commit_graph(cx).detach())
                .ok();
        })
        .on_dismiss(move |_, _, cx| {
            dismiss
                .update(cx, RepositoryModel::dismiss_commit_graph_offer)
                .ok();
        });
        Some(banner.into_any_element())
    }

    fn render_rows(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Vec<CommitRow> {
        self.wanted = self.wanted.max(range.end);
        self.load_more_if_needed(cx);
        self.schedule_signatures(&range, window, cx);
        let model = self.active.model(cx).cloned();
        let colors = cx.theme().colors;
        let focused = self.focus_handle.is_focused(window);
        let dates = crate::clock::date_style(cx);
        let mut times = Vec::with_capacity(range.len());
        let spacing = self.graph_spacing_for(range.clone());
        let show_graph = self.show_graph && !self.search.active();
        let head = self.facts.head;
        let head_lane = self.log.head_lane();
        let hovered_lane = self.hovered_lane();
        let lane_tip = self.lane_tip();
        let room = self.chip_room(show_graph.then_some(spacing), window, cx);
        // The lanes passing through the drawn rows in the shown columns, rebuilt once per
        // frame (rows do not store them); none while searching, where rows are matches.
        let passing = if show_graph {
            self.log.passing(range.clone(), spacing.shown())
        } else {
            Passing::default()
        };
        let source = cx.entity_id();
        // Badges only where a pull request can be opened: a repository with a GitHub remote.
        let github = self.github_repository(cx);
        let onto = match self.drop_verdict {
            Some((DropPlace::Onto(row), DropVerdict::Allowed { .. })) => Some(row),
            _ => None,
        };
        let snapshot = model
            .as_ref()
            .and_then(|model| model.read(cx).snapshot())
            .cloned();
        self.avatars.update(
            snapshot.as_ref().map(|snapshot| &snapshot.remotes),
            snapshot
                .as_ref()
                .and_then(|snapshot| snapshot.current_upstream()),
            metrics::AVATAR_XS,
            window.scale_factor(),
        );
        let rows = range
            .filter_map(|index| {
                let row = self.shown_row(index)?;
                let commit = &row.commit;
                let picture = self.avatars.url(&commit.author.email);
                let written = SharedString::from(commit_time(commit.author.time, dates));
                times.push((commit.author.time, written.clone()));
                let selection = match self.selection {
                    Some(selection) if selection.contains(index) && focused => {
                        RowSelection::Focused
                    }
                    Some(selection) if selection.contains(index) => RowSelection::Unfocused,
                    _ => RowSelection::None,
                };
                let mut element = CommitRow::new(
                    ("commit", index),
                    commit.summary.to_str_lossy().into_owned(),
                    written,
                    (commit.author.time, commit.author.offset_seconds),
                )
                .author(
                    commit.author.name.to_str_lossy().into_owned().into(),
                    picture,
                )
                .chips(Chips::fit(&commit.refs, room))
                .lane_tip(
                    hovered_lane
                        .filter(|_| show_graph && lane_tip == Some(index))
                        .map(|lane| colors.graph_lane(self.log.lane_color(lane))),
                )
                .merge(row.is_merge())
                .unpushed(row.unpushed)
                .signature(
                    model
                        .as_ref()
                        .and_then(|model| model.read(cx).signature_status(commit.oid))
                        .and_then(signature::mark),
                )
                .selection(selection)
                .drop_onto(onto == Some(index))
                .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                    this.click(index, event, window, cx);
                }))
                .on_secondary(cx.listener(
                    move |this, event: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        this.open_context_menu(index, event.position, window, cx);
                    },
                ));
                if let Some((repo, number)) = github.clone().zip(self.pull_of(commit)) {
                    element = element.pull(number, move |window, cx| {
                        window.dispatch_action(
                            Box::new(crate::pull_requests::OpenPullRequest {
                                repo: repo.clone(),
                                number,
                            }),
                            cx,
                        );
                    });
                }
                if let Some(dragged) = self.dragged_from(index, source) {
                    element = element.draggable(dragged);
                }
                if show_graph {
                    let log = &self.log;
                    let passing = passing.row(index);
                    let cell = GraphCell::new(
                        &row.graph,
                        passing,
                        log.row(index + 1).map(|next| &next.graph),
                        |lane| colors.graph_lane(log.lane_color(lane)),
                        head == Some(commit.oid),
                        |lane| Some(lane) == head_lane || Some(lane) == hovered_lane,
                        CommitRow::fill(selection, cx),
                        spacing,
                    );
                    element = element.graph(Self::with_lane_hover(
                        index, &row.graph, passing, cell, spacing, cx,
                    ));
                }
                Some(element)
            })
            .collect();
        // The rows of the frame's last call are the ones on the screen ([`DrawnRows`]).
        self.times = times;
        rows
    }

    /// The room the rows' ref chips have: [`row::CHIP_SHARE`] of a row's text width (the
    /// list's width without its padding, the graph gutter and the time column), measured in
    /// the chips' code font.
    fn chip_room(&self, graph: Option<GraphSpacing>, window: &mut Window, cx: &App) -> ChipRoom {
        let theme = cx.theme();
        let style = theme.typography.xs();
        let font = gpui::Font {
            weight: style.weight,
            ..gpui::font(theme.typography.code_family.clone())
        };
        let text_system = window.text_system();
        let advance = text_system
            .advance(text_system.resolve_font(&font), style.size, 'm')
            .map_or(style.size * 0.6, |size| size.width);
        let rem = window.rem_size();
        // The list's and the row's side padding (8 px each side, twice) and the time column.
        let insets = rem * 2.;
        let time_column = rem * 4.;
        let gutter = graph.map_or(Pixels::ZERO, |spacing| {
            spacing.width() + metrics::GRAPH_TEXT_GAP
        });
        // The author's picture and the gap after it.
        let author = metrics::AVATAR_XS + rem * 0.5;
        let text_width = (self.width - insets - time_column - gutter - author).max(Pixels::ZERO);
        ChipRoom {
            budget: text_width * row::CHIP_SHARE,
            advance,
            // `px_1p5` on each side; `gap_2` between chips; a tag's icon and `gap_1`.
            padding: rem * 0.75,
            gap: rem * 0.5,
            tag_icon: metrics::ICON_XS + rem * 0.25,
        }
    }

    fn render_body(&self, cx: &mut Context<'_, Self>) -> gpui::AnyElement {
        let colors = cx.theme().colors;
        let centered =
            |child: gpui::AnyElement| Placeholder::new("history-state", child).into_any_element();
        match &self.load {
            Load::Idle => return div().flex_1().into_any_element(),
            Load::Loading => return centered(Spinner::new("history-loading").into_any_element()),
            Load::Failed(message) if self.log.len() == 0 => {
                return centered(
                    EmptyState::new("Couldn't read the history")
                        .description(message.clone())
                        .into_any_element(),
                );
            }
            Load::Failed(_) | Load::Ready => {}
        }
        if self.log.len() == 0 && !self.log.has_more() {
            return centered(
                EmptyState::new("No commits yet")
                    .description("Make the first commit from Changes.")
                    .into_any_element(),
            );
        }
        if let Some((title, description)) = self.search.empty_state() {
            return centered(
                EmptyState::new(title)
                    .description(description)
                    .into_any_element(),
            );
        }
        let count = self.shown_len();
        let rows = uniform_list(
            "history-rows",
            count,
            cx.processor(|this, range: Range<usize>, window, cx| {
                this.render_rows(range, window, cx)
            }),
        )
        .track_scroll(&self.scroll)
        .size_full()
        .px_2()
        .py_1();
        let base = self.scroll.0.borrow().base_handle.clone();
        let indicator = self.render_drop_indicator(&base, cx);
        let list = div()
            .id("history-rows-area")
            .debug_selector(|| "history-rows-area".into())
            .relative()
            .flex_1()
            .min_h_0()
            .on_drag_move(cx.listener(Self::on_drag_move))
            .on_drop(cx.listener(Self::on_drop))
            .child(rows)
            .children(indicator)
            .child(ScrollbarOverlay::new("history-scrollbar", base))
            .when(matches!(self.load, Load::Failed(_)), |body| {
                body.child(
                    div()
                        .absolute()
                        .bottom_0()
                        .left_0()
                        .right_0()
                        .p_2()
                        .text_color(colors.danger)
                        .child("Couldn't read more of the history"),
                )
            });
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .children(self.render_working_copy(cx))
            .child(list)
            .children(self.render_search_footer(cx))
            .children(self.render_shallow_row(cx))
            .into_any_element()
    }

    /// The line under the rows while a search is set: how far it is, then what it found.
    fn render_search_footer(&self, cx: &App) -> Option<gpui::AnyElement> {
        let text = self.search_footer(cx)?;
        let theme = cx.theme();
        Some(
            div()
                .debug_selector(|| "history-search-footer".into())
                .flex()
                .flex_none()
                .items_center()
                .h(theme.panel_header_height())
                .px_4()
                .border_t(metrics::HAIRLINE)
                .border_color(theme.colors.border_subtle)
                .type_style(theme.typography.sm())
                .font_features(lycoris_theme::Typography::tabular_features())
                .text_color(theme.colors.text_secondary)
                .child(text)
                .into_any_element(),
        )
    }

    /// The row above the commits while the working tree has changes: "Working copy — N
    /// changed files", with a hollow dot in the graph's first lane; a click opens Changes.
    /// It is not a commit, so it stays out of the list's rows, selection and keyboard
    /// movement. Hidden while searching and when the list shows another branch than
    /// `HEAD`'s.
    fn render_working_copy(&self, cx: &mut Context<'_, Self>) -> Option<gpui::AnyElement> {
        let shows_head = match &self.scope {
            Scope::Current | Scope::Local | Scope::All => true,
            Scope::Branch { name, .. } => self.branch.as_ref() == Some(name),
        };
        if self.changed_files == 0 || self.search.active() || !shows_head {
            return None;
        }
        let theme = cx.theme();
        let colors = theme.colors;
        let spacing = self.graph_spacing;
        let count = match self.changed_files {
            1 => "1 changed file".to_owned(),
            n => format!("{} changed files", crate::numbers::count_of(n, cx)),
        };
        let gutter = self.show_graph.then(|| {
            div()
                .flex()
                .flex_none()
                .items_center()
                .w(spacing.width())
                .mr(metrics::GRAPH_TEXT_GAP)
                .h_full()
                .child(
                    div()
                        .ml(spacing.dot_center(0) - metrics::GRAPH_DOT / 2.)
                        .size(metrics::GRAPH_DOT)
                        .rounded_full()
                        .border(metrics::GRAPH_LINE_WIDTH)
                        .border_color(colors.text_tertiary),
                )
        });
        let row = div()
            .id("history-working-copy")
            .debug_selector(|| "history-working-copy".into())
            .flex()
            .flex_none()
            .items_center()
            .h(cx.theme().commit_row_height())
            .px(cx.theme().row_padding())
            .rounded(metrics::RADIUS_MD)
            .overflow_hidden()
            .whitespace_nowrap()
            .type_style(theme.typography.md())
            .cursor_pointer()
            .hover_fill(colors.hover_panel)
            .children(gutter)
            .child(
                div()
                    .flex_none()
                    .text_color(colors.text_secondary)
                    .child("Working copy"),
            )
            .child(
                div()
                    .min_w_0()
                    .pl_2()
                    .text_ellipsis()
                    .overflow_hidden()
                    .text_color(colors.meta_text_on(&[colors.bg_panel, colors.hover_panel]))
                    .child(count),
            )
            .on_click(|_, _, cx| {
                crate::navigate(crate::Screen::Changes, cx);
            });
        Some(
            div()
                .flex_none()
                .px_2()
                .pt_1()
                .child(row)
                .into_any_element(),
        )
    }

    /// The floating bar for a run of two or more commits.
    fn render_action_bar(
        &self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Option<gpui::AnyElement> {
        let count = self.selection.map_or(0, Selection::len);
        if count < 2 {
            return None;
        }
        let theme = cx.theme();
        let colors = theme.colors;
        let appearance = theme.appearance;
        let can = self.abilities();
        let labels = Labels::new(count, self.branch.as_deref());
        let focus = self.focus_handle.clone();
        // Short labels keep the bar inside the list; the tooltip carries the full name.
        let dispatch = |action: Box<dyn gpui::Action>| {
            let focus = focus.clone();
            move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                focus.focus(window, cx);
                window.dispatch_action(action.boxed_clone(), cx);
            }
        };
        let button = |id: &'static str,
                      label: &'static str,
                      tooltip: SharedString,
                      action: Box<dyn gpui::Action>,
                      enabled: bool,
                      window: &mut Window,
                      cx: &mut Context<'_, Self>| {
            let key = shortcut(action.as_ref(), &focus, window, cx);
            Button::new(id, label)
                .ghost()
                .disabled(!enabled)
                .tooltip(tooltip, key)
                .on_click(dispatch(action))
        };
        let icon_button = |id: &'static str,
                           icon: IconName,
                           tooltip: &'static str,
                           action: Box<dyn gpui::Action>,
                           enabled: bool,
                           window: &mut Window,
                           cx: &mut Context<'_, Self>| {
            let key = shortcut(action.as_ref(), &focus, window, cx);
            IconButton::new(id, icon)
                .disabled(!enabled)
                .tooltip(tooltip, key)
                .on_click(dispatch(action))
        };
        let squash = button(
            "bar-squash",
            "Squash",
            labels.squash,
            Box::new(SquashIntoParent),
            can.squash,
            window,
            cx,
        );
        let fixup = button(
            "bar-fixup",
            "Fixup",
            labels.fixup,
            Box::new(FixupIntoParent),
            can.fixup,
            window,
            cx,
        );
        let up = icon_button(
            "bar-up",
            IconName::ArrowUp,
            "Move up",
            Box::new(MoveUp),
            can.move_up,
            window,
            cx,
        );
        let down = icon_button(
            "bar-down",
            IconName::ArrowDown,
            "Move down",
            Box::new(MoveDown),
            can.move_down,
            window,
            cx,
        );
        let pick = button(
            "bar-pick",
            "Cherry-pick",
            labels.cherry_pick,
            Box::new(CherryPick),
            can.cherry_pick,
            window,
            cx,
        );
        let drop = button(
            "bar-drop",
            "Drop",
            labels.drop,
            Box::new(DropCommits),
            can.drop,
            window,
            cx,
        );
        Some(
            div()
                .absolute()
                .bottom_3()
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .child(
                    div()
                        .debug_selector(|| "history-action-bar".into())
                        .flex()
                        .items_center()
                        .gap_1()
                        .h(metrics::ACTION_BAR_HEIGHT)
                        .px_1()
                        .rounded(metrics::RADIUS_LG)
                        // A raised fill and shadow lift it; no outline.
                        .bg(colors.bg_raised)
                        .shadow(Elevation::Level1.shadow(appearance))
                        .child(
                            div()
                                .px_2()
                                .text_color(colors.text_secondary)
                                .child(format!("{count} selected")),
                        )
                        .when(can.squash || can.drop, |bar| {
                            bar.child(squash)
                                .child(fixup)
                                .child(up)
                                .child(down)
                                .child(drop)
                        })
                        .when(can.cherry_pick, |bar| bar.child(pick)),
                )
                .into_any_element(),
        )
    }
}

/// Dragging commits within the list (module docs, `crate::drag`).
impl CommitList {
    /// What dragging the row at `index` carries: the selection when the row is in it, else
    /// the row alone. Only rows of the current branch can be dragged, and not while
    /// searching (the shown rows are not next to each other in the history then).
    fn dragged_from(&self, index: usize, source: gpui::EntityId) -> Option<DraggedRows> {
        if self.search.active() || !self.shown_row(index)?.on_head {
            return None;
        }
        let rows = match self.selection {
            Some(selection) if selection.contains(index) => {
                *selection.rows().start()..*selection.rows().end() + 1
            }
            _ => index..index + 1,
        };
        let label: SharedString = if rows.len() == 1 {
            self.shown_row(rows.start)?
                .commit
                .summary
                .to_str_lossy()
                .into_owned()
                .into()
        } else {
            format!("{} commits", rows.len()).into()
        };
        Some(DraggedRows {
            source,
            rows,
            generation: self.generation,
            label,
        })
    }

    /// How the rows lie under a drag: one commit row of the density in force each, below the
    /// list's top padding, scrolled by the list's scroll handle.
    fn row_layout(&self, inset_top: Pixels, cx: &App) -> RowLayout {
        let offset = self.scroll.0.borrow().base_handle.offset();
        RowLayout {
            row_height: cx.theme().commit_row_height(),
            rows: self.shown_len(),
            inset_top,
            scroll_top: -offset.y,
            onto: true,
        }
    }

    fn on_drag_move(
        &mut self,
        event: &gpui::DragMoveEvent<DraggedRows>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let dragged = event.drag(cx);
        if dragged.source != cx.entity_id() || dragged.generation != self.generation {
            return;
        }
        let dragged_rows = dragged.rows.clone();
        if self.drag.place().is_none() {
            drag::show_grabbing(window, cx);
            // Esc reaches the list only while it has focus.
            if !self.focus_handle.is_focused(window) {
                self.focus_handle.focus(window, cx);
            }
        }
        // The uniform list's `py_1`.
        let layout = self.row_layout(window.rem_size() * 0.25, cx);
        self.drag_layout = Some(layout);
        if self.drag_rows.as_ref() != Some(&dragged_rows) {
            self.drag_rows = Some(dragged_rows.clone());
            self.drop_verdict = None;
        }
        if self.drag.track(event.event.position, event.bounds, layout) {
            self.decide_drop(&dragged_rows);
            cx.notify();
        }
        if self.drag.wants_autoscroll() {
            let task = drag::autoscroll(cx, Self::autoscroll_tick);
            self.drag.set_autoscroll(task);
        }
    }

    /// One autoscroll step: scrolls by the drag's step, places the drop again under the
    /// still pointer and redraws. Returns whether to go on.
    fn autoscroll_tick(&mut self, cx: &mut Context<'_, Self>) -> bool {
        let step = self.drag.step();
        let Some(layout) = self.drag_layout.filter(|_| cx.has_active_drag()) else {
            self.drag.autoscroll_finished();
            return false;
        };
        if step == Pixels::ZERO {
            self.drag.autoscroll_finished();
            return false;
        }
        let handle = self.scroll.0.borrow().base_handle.clone();
        let offset = handle.offset();
        let lowest = -handle.max_offset().y;
        handle.set_offset(gpui::point(
            offset.x,
            (offset.y - step).clamp(lowest.min(Pixels::ZERO), Pixels::ZERO),
        ));
        let layout = self.row_layout(layout.inset_top, cx);
        self.drag_layout = Some(layout);
        self.drag.place_again(layout);
        if let Some(rows) = self.drag_rows.clone() {
            self.decide_drop(&rows);
        }
        cx.notify();
        true
    }

    /// Decides what dropping `rows` at the drag's place would do, once per place.
    fn decide_drop(&mut self, rows: &Range<usize>) {
        let Some(place) = self.drag.place() else {
            self.drop_verdict = None;
            return;
        };
        if self
            .drop_verdict
            .is_some_and(|(decided, _)| decided == place)
        {
            return;
        }
        let Some(bottom) = rows.end.checked_sub(1) else {
            self.drop_verdict = None;
            return;
        };
        let has_upstream = self.log.context().upstream.is_some();
        let verdict = drop_verdict(
            |index| self.shown_row(index),
            (rows.start, bottom),
            place,
            self.facts,
            has_upstream,
        );
        self.drop_verdict = Some((place, verdict));
    }

    fn on_drop(&mut self, dragged: &DraggedRows, _: &mut Window, cx: &mut Context<'_, Self>) {
        let verdict = self.drop_verdict.take();
        self.end_drag();
        cx.notify();
        if dragged.source != cx.entity_id() || dragged.generation != self.generation {
            return;
        }
        let Some((
            _,
            DropVerdict::Allowed {
                target,
                bound,
                onto,
                below,
            },
        )) = verdict
        else {
            return;
        };
        let (top, bottom) = (dragged.rows.start, dragged.rows.end.saturating_sub(1));
        let commit = |index: usize| self.shown_row(index).map(|row| row.commit.oid);
        let (Some(target_commit), Some(bound_commit)) = (commit(target), commit(bound)) else {
            return;
        };
        let selected: Vec<Oid> = (top..=bottom).rev().filter_map(commit).collect();
        let target = Target {
            commit: target_commit,
            row: target,
            below,
            bound: bound_commit,
        };
        let action = if onto {
            QuickAction::SquashOnto(target, String::new())
        } else {
            QuickAction::MoveTo(target)
        };
        // A move shows its new order now; the rewrite catches up.
        if let QuickAction::MoveTo(target) = &action {
            let after = action.rows_after(top, bottom);
            self.preview = Some(DropPreview::moved(top, bottom, target));
            self.selection = Selection::single(after.start)
                .extend_to(after.end.saturating_sub(1))
                .clamp(self.shown_len());
            cx.emit(CommitListEvent::SelectionChanged);
        } else {
            self.select(Selection::single(top).extend_to(bottom), cx);
        }
        cx.emit(CommitListEvent::Dropped(DroppedCommits {
            selected,
            action,
            rows: (top, bottom),
        }));
    }

    /// Forgets the drag: no place, no timer, nothing decided.
    fn end_drag(&mut self) {
        self.drag.end();
        self.drag_layout = None;
        self.drag_rows = None;
        self.drop_verdict = None;
    }

    /// Forgets a dropped move's order (its plan could not be made).
    pub(crate) fn clear_drop_preview(&mut self, cx: &mut Context<'_, Self>) {
        if self.preview.take().is_some() {
            cx.notify();
        }
    }

    /// The drop line or hint for the drag's place, from row index × row height.
    fn render_drop_indicator(
        &self,
        scroll: &gpui::ScrollHandle,
        cx: &App,
    ) -> Vec<gpui::AnyElement> {
        let (Some((place, verdict)), Some(layout)) = (self.drop_verdict, self.drag_layout) else {
            return Vec::new();
        };
        let row_top = |row: usize| {
            #[expect(
                clippy::cast_precision_loss,
                reason = "row indices stay far below f32's exact integer range in practice"
            )]
            let rows = row as f32;
            layout.inset_top + layout.row_height * rows + scroll.offset().y
        };
        // The rows' own inset from the list's sides (`px_2`).
        let inset = layout.inset_top * 2.;
        let top = row_top(place.row());
        let (refused, hint) = match verdict {
            DropVerdict::Nothing => return Vec::new(),
            DropVerdict::Refused(reason) => (true, Some(SharedString::from(reason))),
            DropVerdict::Allowed { target, .. } => {
                let hint = matches!(place, DropPlace::Onto(_)).then(|| {
                    let summary = self.shown_row(target).map_or_else(String::new, |row| {
                        row.commit.summary.to_str_lossy().into_owned()
                    });
                    SharedString::from(format!("Squash into \u{201c}{summary}\u{201d}"))
                });
                (false, hint)
            }
        };
        let mut shown = Vec::new();
        if matches!(place, DropPlace::Before(_)) || refused {
            shown.push(drag::drop_line(top, inset, refused, cx));
        }
        if let Some(hint) = hint {
            shown.push(drag::drop_hint(top, inset, hint, refused, cx));
        }
        shown
    }

    /// The shown commits, top first (tests).
    pub(crate) fn shown_commits(&self) -> Vec<Oid> {
        (0..self.shown_len())
            .filter_map(|index| self.shown_row(index).map(|row| row.commit.oid))
            .collect()
    }

    /// Where a drag would drop, while one is over the list (tests).
    pub(crate) fn drop_place(&self) -> Option<DropPlace> {
        self.drop_verdict.map(|(place, _)| place)
    }

    /// What dropping at the drag's place would do (tests).
    pub(crate) fn drop_decision(&self) -> Option<DropVerdict> {
        self.drop_verdict.map(|(_, verdict)| verdict)
    }

    /// Whether the drag's autoscroll timer is running (tests).
    pub(crate) fn is_autoscrolling(&self) -> bool {
        self.drag.is_autoscrolling()
    }

    /// The list's scroll offset from the top (tests).
    pub(crate) fn scroll_top(&self) -> Pixels {
        -self.scroll.0.borrow().base_handle.offset().y
    }
}

impl DropPreview {
    /// The order after moving the rows `top..=bottom` onto `target` (module docs).
    fn moved(top: usize, bottom: usize, target: &Target) -> DropPreview {
        let run = top..bottom + 1;
        if target.below {
            DropPreview {
                start: top,
                order: (bottom + 1..target.row).chain(run).collect(),
                job_seen: false,
            }
        } else {
            DropPreview {
                start: target.row,
                order: run.chain(target.row..top).collect(),
                job_seen: false,
            }
        }
    }
}

/// The scope menu's toggle for `count` remote-only branches: "Show 6,185 remote-only
/// branches".
fn remote_only_label(count: usize) -> String {
    let digits = count.to_string();
    let mut grouped = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    let noun = if count == 1 { "branch" } else { "branches" };
    format!("Show {grouped} remote-only {noun}")
}

/// How often the list looks whether a time it shows reads differently by now.
const CLOCK_TICK: Duration = Duration::from_secs(30);

/// The time column's text for a commit written at `time` (Unix seconds).
fn commit_time(time: i64, style: crate::clock::DateStyle) -> String {
    crate::clock::column_time(time, time::list_time(time), style)
}

/// The rows a frame draws, for the signature request made once it is drawn
/// (`CommitList::schedule_signatures`): `uniform_list` renders its first row alone to measure
/// the row height before it renders the visible rows, so the rows of the frame's last call
/// are the visible ones.
#[derive(Debug, Default)]
struct DrawnRows {
    /// The rows of the frame's latest call.
    last: Range<usize>,
    /// Whether the request for this frame is scheduled.
    scheduled: bool,
}

impl DrawnRows {
    /// Notes the rows of one call; true for the frame's first call, which schedules the
    /// request.
    fn note(&mut self, rows: &Range<usize>) -> bool {
        self.last = rows.clone();
        !std::mem::replace(&mut self.scheduled, true)
    }

    /// The rows the frame drew last, ending the frame: the next call schedules again.
    fn take(&mut self) -> Range<usize> {
        self.scheduled = false;
        self.last.clone()
    }
}

/// The rows whose signatures one draw asks for: the visible rows first, in a request of their
/// own, then up to [`SIGNATURE_MARGIN`] rows above and below them in a second one. Together
/// they cover exactly `covered`, the visible rows widened by the margin within the list.
#[derive(Clone, Debug, PartialEq, Eq)]
struct SignatureRequests {
    /// The visible rows, within the list.
    visible: Range<usize>,
    /// The margin above the visible rows, then the one below.
    margin: [Range<usize>; 2],
    /// Every row asked for.
    covered: Range<usize>,
}

impl SignatureRequests {
    /// The requests for the rows `visible` of a list of `len` rows; `None` when none of
    /// them is in the list.
    fn around(visible: &Range<usize>, len: usize) -> Option<SignatureRequests> {
        let visible = visible.start..visible.end.min(len);
        if visible.is_empty() {
            return None;
        }
        let covered = visible.start.saturating_sub(SIGNATURE_MARGIN)
            ..visible.end.saturating_add(SIGNATURE_MARGIN).min(len);
        Some(SignatureRequests {
            margin: [covered.start..visible.start, visible.end..covered.end],
            visible,
            covered,
        })
    }
}

/// The scope remembered for repository `id` (`CommitList::remember_scope`), if any.
fn remembered_scope(id: RepoId, cx: &App) -> Option<Scope> {
    match crate::ui_state::repository_view(id, SCOPE_VIEW, cx)?.as_str() {
        "current" => Some(Scope::Current),
        "local" => Some(Scope::Local),
        "all" => Some(Scope::All),
        _ => None,
    }
}

/// What the marks of a new walk are measured against.
fn log_context(snapshot: &RepoSnapshot, scope: &Scope) -> LogContext {
    let current = snapshot
        .branches
        .iter()
        .find(|branch| branch.is_head && branch.kind == BranchKind::Local);
    LogContext {
        head: snapshot.head.oid(),
        upstream: current.and_then(|branch| upstream_tip(branch, &snapshot.branches)),
        head_in_walk: !matches!(scope, Scope::Branch { .. }),
    }
}

/// `branch`'s upstream tip and how far ahead of it the branch is, when the upstream exists.
fn upstream_tip(branch: &Branch, branches: &[Branch]) -> Option<UpstreamTip> {
    let upstream = branch.upstream.as_ref()?;
    let UpstreamState::Tracking(counts) = upstream.state else {
        return None;
    };
    let tracking = branches
        .iter()
        .find(|candidate| candidate.full_name == upstream.full_name)?;
    Some(UpstreamTip {
        oid: tracking.oid,
        ahead: counts.ahead,
    })
}

impl Focusable for CommitList {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for CommitList {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        self.times_drawn += 1;
        if self.selection.is_some()
            && self.reveal.is_none()
            && let Some(position) = self.pending_menu.take()
        {
            cx.defer_in(window, move |this, window, cx| {
                this.open_menu_for_selection(position, window, cx);
            });
        }
        if !cx.has_active_drag() && self.drag_rows.is_some() {
            self.end_drag();
        }
        let dragging = self.drag.place().is_some();
        let colors = cx.theme().colors;
        let header = self.render_header(window, cx);
        let offer = self.render_commit_graph_offer(cx);
        let body = self.render_body(cx);
        let bar = self.render_action_bar(window, cx);
        // The search field and the menus sit outside `HistoryList`, so its single-letter keys
        // (S, F, B, T) never fire while typing in the field or a menu.
        div()
            .relative()
            .flex()
            .flex_col()
            .flex_none()
            .w(self.width)
            .h_full()
            .bg(colors.bg_panel)
            .child(header)
            .children(offer)
            .child(
                div()
                    .id("history-list")
                    .key_context(drag::key_context("HistoryList", dragging))
                    .track_focus(&self.focus_handle)
                    .on_action(cx.listener(|this, _: &drag::Cancel, window, cx| {
                        this.drag.cancel(window, cx);
                        this.end_drag();
                        cx.notify();
                    }))
                    .on_action(cx.listener(Self::on_select_next))
                    .on_action(cx.listener(Self::on_select_previous))
                    .on_action(cx.listener(Self::on_extend_next))
                    .on_action(cx.listener(Self::on_extend_previous))
                    .on_action(cx.listener(Self::on_jump_to_head))
                    .on_action(cx.listener(Self::on_toggle_graph))
                    .on_action(cx.listener(Self::on_search))
                    .on_action(cx.listener(Self::on_open_pull))
                    .on_action(cx.listener(|_, _: &OpenFiles, _, cx| {
                        cx.emit(CommitListEvent::OpenFiles);
                    }))
                    .on_action(cx.listener(|this, _: &ContextMenu, window, cx| {
                        this.open_menu_from_keyboard(window, cx);
                    }))
                    .relative()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .child(body)
                    .children(bar),
            )
            .children(
                self.context_menu
                    .as_ref()
                    .map(|(position, menu)| popover_at(*position, menu.clone())),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The rows asked for before the visible ones got a request of their own (one request of
    /// the visible rows widened by the margin), as the reference for the split.
    fn one_request(visible: &Range<usize>, len: usize) -> Option<Range<usize>> {
        let visible = visible.start..visible.end.min(len);
        (!visible.is_empty()).then(|| {
            visible.start.saturating_sub(SIGNATURE_MARGIN)
                ..visible.end.saturating_add(SIGNATURE_MARGIN).min(len)
        })
    }

    #[test]
    fn a_frame_asks_once_for_the_rows_it_drew_last() {
        let mut drawn = DrawnRows::default();
        // A frame scrolled to row 1,000: the measuring calls (row 0, in layout and prepaint),
        // then the visible rows.
        assert!(
            drawn.note(&(0..1)),
            "the frame's first call schedules the request"
        );
        assert!(!drawn.note(&(0..1)));
        assert!(!drawn.note(&(1_000..1_030)));
        assert_eq!(drawn.take(), 1_000..1_030, "the visible rows, not row 0");
        // The next frame schedules again.
        assert!(drawn.note(&(0..1)));
        assert!(!drawn.note(&(1_001..1_031)));
        assert_eq!(drawn.take(), 1_001..1_031);
    }

    #[test]
    fn signatures_ask_for_the_visible_rows_first_and_the_same_rows_as_one_request() {
        let mut checked = 0;
        for len in [0, 1, 7, 30, 49, 50, 51, 120, 500, 1_000] {
            for start in (0..len + 3).step_by(7) {
                for count in [0, 1, 12, 33, 60, 600] {
                    let visible = start..start + count;
                    let reference = one_request(&visible, len);
                    let requests = SignatureRequests::around(&visible, len);
                    let Some(requests) = requests else {
                        assert_eq!(reference, None, "{visible:?} of {len}");
                        continue;
                    };
                    assert_eq!(
                        Some(requests.covered.clone()),
                        reference,
                        "{visible:?} of {len}"
                    );
                    assert_eq!(requests.visible, start..(start + count).min(len));
                    // Visible first, then the margin: disjoint, and together the same rows.
                    let mut rows: Vec<usize> = requests.visible.clone().collect();
                    rows.extend(requests.margin.iter().cloned().flatten());
                    rows.sort_unstable();
                    let expected: Vec<usize> = requests.covered.clone().collect();
                    assert_eq!(rows, expected, "{visible:?} of {len}");
                    assert!(
                        requests
                            .margin
                            .iter()
                            .all(|margin| margin.len() <= SIGNATURE_MARGIN),
                        "{requests:?}"
                    );
                    checked += 1;
                }
            }
        }
        assert!(checked > 500, "{checked}");
        let middle = SignatureRequests::around(&(200..230), 500);
        assert_eq!(
            middle,
            Some(SignatureRequests {
                visible: 200..230,
                margin: [175..200, 230..255],
                covered: 175..255,
            })
        );
    }

    #[test]
    fn the_remote_only_toggle_counts_with_thousands_separators() {
        assert_eq!(remote_only_label(1), "Show 1 remote-only branch");
        assert_eq!(remote_only_label(51), "Show 51 remote-only branches");
        assert_eq!(remote_only_label(6185), "Show 6,185 remote-only branches");
        assert_eq!(
            remote_only_label(1_234_567),
            "Show 1,234,567 remote-only branches"
        );
    }
}
