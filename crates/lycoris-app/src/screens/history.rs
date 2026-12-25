//! The History screen: the commits of the active repository with an
//! optional graph, and the selected commit's details, files and diffs.
//!
//! - `list`: the virtualized commit list, its search field (`search`: what the field has
//!   found, from memory at once and from the engine as it streams), scope and graph, the
//!   selection, the context menu and the floating action bar for a run of commits.
//! - `detail`: the commit's message and metadata, its files and the shared diff pane, and
//!   the inline message editor of reword and squash.
//! - Commands on commits: checking out, reverting, cherry-picking and resetting
//!   (`commit_actions`, with `dialogs` for the reset mode and a merge's side); creating a
//!   branch or tag at a commit (the branches and tags features' dialogs); copying; opening on
//!   GitHub; and the quick history edits (reword, squash, fixup, move, drop), which plan the
//!   edit (`quick_actions`) and hand it to the history-edit runner, which asks before
//!   rewriting pushed commits. "Edit history from here…" opens the rebase editor.
//!
//! Every command is an action of this module, so a key, a menu item, the action bar and the
//! palette run the same handler; `abilities` decides which apply to the selection.
//!
//! The list and the detail sit in the repository gate, which shows why a repository that is
//! missing, untrusted or broken has no history to show.
//!
//! # Threading
//!
//! History pages, commits, diffs, messages and plans are all read off the UI thread; each task
//! lives in a field of the view that asked for it (latest wins).

mod abilities;
mod actions;
mod avatar;
mod commit_actions;
mod detail;
mod dialogs;
mod graph;
mod lanes;
mod list;
mod log;
mod menu;
mod quick_actions;
mod row;
mod search;
mod selection;
mod signature;
mod split;
mod summary;
mod time;

use std::rc::Rc;

use bstr::{BString, ByteSlice as _};
use gpui::{
    App, AppContext as _, ClipboardItem, Context, Entity, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement as _, Pixels, Point, Render, SharedString,
    Styled as _, Subscription, Task, Window, div,
};
use lycoris_git::{GitError, Oid, PlanError, TodoList};
use lycoris_state::{NewNotice, RepositoryModel, github_remote};
use lycoris_theme::metrics;
use lycoris_ui::Splitter;

pub use actions::{
    Back, CheckoutCommit, CherryPick, CopyMessage, CopySha, CopyShortSha, CreateBranchHere,
    CreateTagHere, Drop, EditHistoryFromHere, ExtendNext, ExtendPrevious, FixupIntoParent,
    JumpToHead, MoveDown, MoveUp, OpenFiles, ResetToHere, RevertCommit, Reword, SelectNext,
    SelectPrevious, Show, ShowCommit, SquashIntoParent, ToggleGraph, ViewOnGitHub,
};
// The rewrites on a selection and their dialogs.
pub use actions::{AmendWithStaged, CherryPickOnto, MoveToNewBranch, SplitCommit};
pub use dialogs::{MoveToBranchDialog, PickOntoDialog};
pub use split::{PreviewSplitFile, SplitCommitSheet, ToggleSplitFile};

pub(crate) use self::detail::{Between, DetailPane};
use self::detail::{DetailEvent, EditKind};
use self::dialogs::{MergeSide, ResetDialog, RevertMergeDialog};
pub use self::list::Scope;
use self::list::{CommitList, CommitListEvent, DroppedCommits};
use self::quick_actions::{QuickAction, QuickError};
pub use self::row::OpenCommitPull;
pub use self::search::{DEBOUNCE as SEARCH_DEBOUNCE, SearchCommits};
use self::summary::{Counts, HistorySummary};
use super::Screen;
use crate::AppState;
use crate::commands::{Availability, Category, Command, CommandRegistry};
use crate::notices;
use crate::operations::{Refusal, run_history_edit, todo_error_message};
use crate::panes::{self, Pane};
use crate::repositories::RepositoryGate;
use crate::shell::ScreenStatus;

/// Characters of a short SHA.
const SHORT_SHA: usize = 7;

/// `oid` as the screen writes it short.
fn short(oid: Oid) -> String {
    oid.short(SHORT_SHA)
}

/// Registers the History actions that work from anywhere and the palette commands.
pub(crate) fn init(cx: &mut App) {
    cx.on_action(|_: &Show, cx| {
        crate::navigate(Screen::History, cx);
    });
    cx.on_action(|action: &ShowCommit, cx| {
        let oid = action.oid;
        crate::navigation::in_main_window(cx, move |window, cx| show_commit(oid, window, cx));
    });
    let has_repository = Availability::When(Rc::new(|_, cx| {
        AppState::global(cx).workspace.read(cx).active(cx).is_some()
    }));
    let in_list = || Availability::InFocus;
    let commands = [
        Command::new(Show, "Show history", Category::History)
            .synonyms(&["log", "commits", "history"])
            .available(has_repository),
        Command::new(CopySha, "Copy commit SHA", Category::History)
            .synonyms(&["hash", "id"])
            .available(in_list()),
        Command::new(CopyShortSha, "Copy short SHA", Category::History)
            .synonyms(&["hash", "id"])
            .available(in_list()),
        Command::new(CopyMessage, "Copy commit message", Category::History).available(in_list()),
        Command::new(Reword, "Reword commit…", Category::History)
            .synonyms(&["edit message", "rename commit"])
            .available(in_list()),
        Command::new(SquashIntoParent, "Squash into parent", Category::History)
            .synonyms(&["combine", "meld", "merge commits"])
            .available(in_list()),
        Command::new(FixupIntoParent, "Fixup into parent", Category::History)
            .synonyms(&["combine", "meld"])
            .available(in_list()),
        Command::new(Drop, "Drop commit", Category::History)
            .synonyms(&["delete commit", "remove commit"])
            .available(in_list()),
        Command::new(MoveUp, "Move commit up", Category::History)
            .synonyms(&["reorder"])
            .available(in_list()),
        Command::new(MoveDown, "Move commit down", Category::History)
            .synonyms(&["reorder"])
            .available(in_list()),
        Command::new(
            EditHistoryFromHere,
            "Edit history from here…",
            Category::History,
        )
        .synonyms(&["interactive rebase", "rebase -i"])
        .available(in_list()),
        Command::new(
            CreateBranchHere,
            "Create branch at commit…",
            Category::History,
        )
        .available(in_list()),
        Command::new(CreateTagHere, "Create tag at commit…", Category::History)
            .synonyms(&["release"])
            .available(in_list()),
        Command::new(CheckoutCommit, "Check out commit", Category::History)
            .synonyms(&["detach", "switch to commit"])
            .available(in_list()),
        Command::new(RevertCommit, "Revert commit…", Category::History)
            .synonyms(&["undo commit"])
            .available(in_list()),
        Command::new(
            CherryPick,
            "Cherry-pick onto current branch",
            Category::History,
        )
        .synonyms(&["apply commit", "copy commit"])
        .available(in_list()),
        Command::new(ResetToHere, "Reset branch to commit…", Category::History)
            .synonyms(&["reset --hard", "reset --soft", "move branch"])
            .available(in_list()),
        Command::new(ViewOnGitHub, "View commit on GitHub", Category::History)
            .synonyms(&["open in browser", "web"])
            .available(in_list()),
        Command::new(ToggleGraph, "Toggle commit graph", Category::History)
            .synonyms(&["lanes", "tree"])
            .available(in_list()),
        Command::new(JumpToHead, "Jump to HEAD", Category::History).available(in_list()),
    ];
    for command in commands {
        CommandRegistry::register(command, cx);
    }
    commit_actions::register_commands(cx);
    CommandRegistry::register(
        Command::new(SearchCommits, "Search commits", Category::History)
            .synonyms(&["find", "filter", "grep", "author", "message"])
            .available(in_list()),
        cx,
    );
    CommandRegistry::register(
        Command::new(
            OpenCommitPull,
            "Open the commit's pull request",
            Category::History,
        )
        .synonyms(&["pr of commit", "which pull request"])
        .available(in_list()),
        cx,
    );
}

/// Navigates to History and selects `oid` there ([`ShowCommit`]). Without an active
/// repository the shell stays where it is, and so does this.
fn show_commit(oid: Oid, window: &mut Window, cx: &mut App) {
    let Some(shell) = AppState::global(cx).shell() else {
        return;
    };
    let screen = shell.update(cx, |shell, cx| {
        shell.navigate(Screen::History, window, cx);
        (shell.screen() == Screen::History)
            .then(|| shell.screen_view(Screen::History))
            .flatten()
    });
    if let Some(history) = screen.and_then(|view| view.downcast::<HistoryScreen>().ok()) {
        history.update(cx, |history, cx| {
            history
                .list
                .update(cx, |list, cx| list.show_commit(oid, window, cx));
        });
    }
}

/// A quick action waiting for the message editor.
#[derive(Clone, Debug)]
struct AwaitingMessage {
    squash: bool,
    selected: Vec<Oid>,
    parent: Option<Oid>,
    rows: (usize, usize),
    /// A drag dropped the commits onto this commit: they squash into it.
    onto: Option<quick_actions::Target>,
}

/// Why a quick action could not be planned.
#[derive(Debug)]
enum PlanFailure {
    Git(GitError),
    Plan(PlanError),
    Quick(QuickError),
}

impl From<GitError> for PlanFailure {
    fn from(error: GitError) -> Self {
        PlanFailure::Git(error)
    }
}

impl From<PlanError> for PlanFailure {
    fn from(error: PlanError) -> Self {
        PlanFailure::Plan(error)
    }
}

impl From<QuickError> for PlanFailure {
    fn from(error: QuickError) -> Self {
        PlanFailure::Quick(error)
    }
}

impl PlanFailure {
    /// The toast for the failure: a warning for a refusal, an error otherwise.
    fn notice(&self) -> NewNotice {
        let refusal = |refusal: Refusal| NewNotice::warning(refusal.message());
        match self {
            PlanFailure::Plan(PlanError::ContainsMerges { .. }) => refusal(Refusal::ContainsMerges),
            PlanFailure::Plan(PlanError::NotAnAncestor { .. }) => refusal(Refusal::NotAnAncestor),
            PlanFailure::Plan(PlanError::Stale) => refusal(Refusal::Stale),
            PlanFailure::Plan(PlanError::Git(GitError::Refused { reason })) => {
                refusal(Refusal::Engine(reason.clone()))
            }
            PlanFailure::Plan(PlanError::Invalid(error))
            | PlanFailure::Quick(QuickError::Todo(error)) => {
                NewNotice::warning(todo_error_message(error))
            }
            PlanFailure::Quick(QuickError::NotContiguous) => {
                NewNotice::warning("Select commits that are next to each other")
            }
            PlanFailure::Quick(QuickError::NoChange) => {
                NewNotice::warning("The commits are already there")
            }
            PlanFailure::Plan(error) => {
                NewNotice::error("Couldn't plan the history edit").caused_by(error)
            }
            PlanFailure::Git(error) => {
                NewNotice::error("Couldn't plan the history edit").caused_by(error)
            }
        }
    }
}

/// The History screen's view.
pub struct HistoryScreen {
    list: Entity<CommitList>,
    detail: Entity<DetailPane>,
    summary: Entity<HistorySummary>,
    list_focus: FocusHandle,
    awaiting: Option<AwaitingMessage>,
    message_task: Option<Task<()>>,
    plan_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl std::fmt::Debug for HistoryScreen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HistoryScreen")
            .field("awaiting", &self.awaiting)
            .finish_non_exhaustive()
    }
}

impl HistoryScreen {
    /// The screen for the active repository.
    pub fn new(window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let list = cx.new(|cx| CommitList::new(window, cx));
        let detail = cx.new(|cx| DetailPane::new(window, cx));
        let summary = cx.new(|_| HistorySummary::default());
        let list_focus = list.read(cx).focus_handle(cx);
        let subscriptions = vec![
            cx.subscribe_in(&list, window, |this, _, event, window, cx| match event {
                CommitListEvent::SelectionChanged => this.show_cursor(cx),
                CommitListEvent::OpenFiles => {
                    this.detail
                        .update(cx, |detail, cx| detail.focus_files(window, cx));
                }
                CommitListEvent::RowsChanged => this.update_summary(cx),
                CommitListEvent::Dropped(dropped) => this.dropped(dropped.clone(), window, cx),
            }),
            cx.subscribe_in(&detail, window, |this, _, event, window, cx| {
                this.on_detail_event(event, window, cx);
            }),
        ];
        let screen = Self {
            list,
            detail,
            summary,
            list_focus,
            awaiting: None,
            message_task: None,
            plan_task: None,
            _subscriptions: subscriptions,
        };
        screen.show_cursor(cx);
        screen.update_summary(cx);
        panes::register(cx, |screen: &Self, cx| screen.panes(cx));
        screen
    }

    /// The splitter between the commit list and the detail, which resizes the list.
    fn splitter(&self, cx: &App) -> Splitter {
        Splitter::new(
            list::LIST_SPLITTER,
            gpui::Axis::Horizontal,
            self.list.read(cx).width(),
        )
        .range(
            metrics::HISTORY_LIST_MIN_WIDTH,
            metrics::HISTORY_LIST_MAX_WIDTH,
        )
    }

    /// The screen's panes for F6 and Ctrl+9 / Ctrl+8 (`panes::register`): the commit list
    /// (resizable), then the commit's files and its diff while they are shown.
    fn panes(&self, cx: &App) -> Vec<Pane> {
        let list = self.list.downgrade();
        let splitter = self.splitter(cx);
        let commits =
            Pane::new("Commits", self.list_focus.clone()).resizable(move |delta, _, cx| {
                let width = splitter.nudge(delta);
                list.update(cx, |list, cx| list.set_width(width, cx)).ok();
            });
        let detail = self.detail.read(cx);
        let mut panes = vec![commits];
        if detail.oid().is_some() {
            panes.push(Pane::new("Files", detail.focus_handle(cx)));
        }
        if detail.selected_file().is_some() {
            panes.push(Pane::new("Diff", detail.diff_pane().focus_handle(cx)));
        }
        panes
    }

    /// The commit list.
    pub fn list_view(&self) -> gpui::AnyView {
        self.list.clone().into()
    }

    /// The SHAs of the loaded commits, in list order.
    pub fn loaded_commits(&self, cx: &App) -> Vec<Oid> {
        self.list
            .read(cx)
            .log()
            .rows()
            .iter()
            .map(|row| row.commit.oid)
            .collect()
    }

    /// Whether every commit of the walk is loaded.
    pub fn fully_loaded(&self, cx: &App) -> bool {
        self.list.read(cx).fully_loaded()
    }

    /// Whether the first page of the current walk is still being read (after a scope change,
    /// the rows shown until it arrives are the previous scope's).
    pub fn is_loading(&self, cx: &App) -> bool {
        self.list.read(cx).is_loading()
    }

    /// Searches for `text` as if it had been typed in the search field (tests, benches).
    pub fn search(&self, text: &str, cx: &mut App) {
        self.list.update(cx, |list, cx| list.search_for(text, cx));
    }

    /// The line under the rows while a search is set ("Searching… 41,200 of 83,187", then
    /// "312 commits").
    pub fn search_footer(&self, cx: &App) -> Option<String> {
        self.list.read(cx).search_footer(cx)
    }

    /// How many rows the list shows (the matches while searching).
    pub fn shown_rows(&self, cx: &App) -> usize {
        self.list.read(cx).shown_len()
    }

    /// The selected commits, newest first.
    pub fn selected_commits(&self, cx: &App) -> Vec<Oid> {
        self.list
            .read(cx)
            .selected_rows()
            .iter()
            .map(|row| row.commit.oid)
            .collect()
    }

    /// Whether the loaded commit `oid` shows the not-pushed arrow.
    pub fn is_unpushed(&self, oid: Oid, cx: &App) -> Option<bool> {
        let log = self.list.read(cx).log();
        log.row(log.position(oid)?).map(|row| row.unpushed)
    }

    /// The file whose diff the detail shows.
    pub(crate) fn detail_file(&self, cx: &App) -> Option<BString> {
        self.detail.read(cx).selected_file().map(ToOwned::to_owned)
    }

    /// The commit chosen and the file whose diff shows, for a command to act on. While the
    /// last commit is still on screen, this is already the next one, whose file is not known.
    pub fn chosen(&self, cx: &App) -> (Option<Oid>, Option<BString>) {
        let detail = self.detail.read(cx);
        match detail.incoming() {
            Some(next) => (Some(next), None),
            None => (detail.oid(), self.detail_file(cx)),
        }
    }

    /// The commit the detail shows.
    pub fn detail_commit(&self, cx: &App) -> Option<Oid> {
        self.detail.read(cx).oid()
    }

    /// The loaded commits whose dot sits on the graph lane the pointer is over, newest
    /// first; `None` while no lane is hovered.
    pub fn hovered_lane_commits(&self, cx: &App) -> Option<Vec<Oid>> {
        self.list.read(cx).hovered_lane_commits()
    }

    /// How many rows the graph's lane layout has placed since the screen was made, across
    /// walks (tests: lane hover lays out nothing).
    pub fn rows_laid_out(&self, cx: &App) -> usize {
        self.list.read(cx).rows_laid_out()
    }

    /// How many times moving the pointer over the graph drew the commit list again (tests:
    /// once per change of the highlighted lane, never for a move that keeps it).
    pub fn lane_redraws(&self, cx: &App) -> usize {
        self.list.read(cx).lane_redraws()
    }

    /// The graph columns the gutter showed in their own slot at the last draw: every
    /// column the rows on screen need, or the window the gutter is scrolled to when they
    /// do not all fit (tests: no lane is out of reach).
    pub fn graph_shown_lanes(&self, cx: &App) -> std::ops::Range<u16> {
        self.list.read(cx).graph_spacing().shown()
    }

    /// Whether the graph gutter showed only a window of the lanes at the last draw, so it
    /// scrolls sideways.
    pub fn graph_scrolls(&self, cx: &App) -> bool {
        self.list.read(cx).graph_spacing().scrolls()
    }

    /// The graph gutter's width at the last draw, without the gap before the text.
    pub fn graph_gutter_width(&self, cx: &App) -> Pixels {
        self.list.read(cx).graph_spacing().width()
    }

    /// The graph column of the selected commit's dot.
    pub fn cursor_graph_column(&self, cx: &App) -> Option<u16> {
        self.list.read(cx).cursor_row().map(|row| row.graph.column)
    }

    /// What the commit page's "Branches" row reads once "Show branches and tags" was pressed
    /// and the read landed.
    pub fn detail_branches(&self, cx: &App) -> Option<String> {
        self.detail.read(cx).branches_text()
    }

    /// Whether the detail has asked for its commit's line counts (they wait for the first
    /// file's diff).
    pub fn detail_counting_lines(&self, cx: &App) -> bool {
        self.detail.read(cx).lines_asked()
    }

    /// The paths of the detail's files, once read.
    pub fn detail_files(&self, cx: &App) -> Option<Vec<String>> {
        let files = self.detail.read(cx).files()?;
        Some(
            files
                .files
                .iter()
                .map(|file| file.path().to_str_lossy().into_owned())
                .collect(),
        )
    }

    /// The file whose diff the detail shows.
    pub fn detail_selected_file(&self, cx: &App) -> Option<String> {
        let path = self.detail.read(cx).selected_file()?;
        Some(path.to_str_lossy().into_owned())
    }

    /// The label of the highlighted entry of the detail's open file menu; `None` while no
    /// menu is open or nothing in it is highlighted.
    pub fn detail_file_menu_highlight(&self, cx: &App) -> Option<SharedString> {
        self.detail.read(cx).file_menu_highlight(cx)
    }

    /// Selects `oid` in the list, reading pages until it is loaded.
    pub fn select_commit(&self, oid: Oid, window: &mut Window, cx: &mut App) {
        self.list
            .update(cx, |list, cx| list.reveal(oid, window, cx));
    }

    /// Selects the run of commits from `anchor` to `cursor` (the detail shows `cursor`),
    /// reading pages until both are loaded.
    pub fn select_range(&self, anchor: Oid, cursor: Oid, window: &mut Window, cx: &mut App) {
        self.list
            .update(cx, |list, cx| list.reveal_range(anchor, cursor, window, cx));
    }

    /// The label of the highlighted entry of the open commit context menu; `None` while no
    /// menu is open or nothing in it is highlighted.
    pub fn commit_menu_highlight(&self, cx: &App) -> Option<SharedString> {
        self.list.read(cx).context_menu_highlight(cx)
    }

    /// Opens the commit context menu for the selection at `position` (window coordinates),
    /// once the list has loaded.
    pub fn open_context_menu(&self, position: Point<Pixels>, window: &mut Window, cx: &mut App) {
        self.list.update(cx, |list, cx| {
            list.open_menu_for_selection(position, window, cx);
        });
    }

    /// Whether the list draws the commit graph (the toolbar's switch, remembered across
    /// restarts).
    pub fn shows_graph(&self, cx: &App) -> bool {
        self.list.read(cx).shows_graph()
    }

    /// Changes which commits the list walks.
    pub fn set_scope(&self, scope: Scope, cx: &mut App) {
        self.list.update(cx, |list, cx| list.set_scope(scope, cx));
    }

    /// Shows or hides the remote-only branches in "All branches", switching to it, as the
    /// scope menu's toggle does.
    pub fn set_remote_only(&self, shown: bool, cx: &mut App) {
        self.list
            .update(cx, |list, cx| list.set_remote_only(shown, cx));
    }

    /// Resizes the commit list, as dragging the splitter does (within the same range).
    pub fn set_list_width(&self, width: Pixels, cx: &mut App) {
        let width = width.clamp(
            metrics::HISTORY_LIST_MIN_WIDTH,
            metrics::HISTORY_LIST_MAX_WIDTH,
        );
        self.list.update(cx, |list, cx| list.set_width(width, cx));
    }

    /// Where a drag over the list would drop, while one is over it: the row of the line
    /// below it or of the row dropped onto, and whether it is onto (tests).
    pub fn drop_target(&self, cx: &App) -> Option<(usize, bool)> {
        self.list.read(cx).drop_place().map(|place| match place {
            crate::drag::DropPlace::Before(row) => (row, false),
            crate::drag::DropPlace::Onto(row) => (row, true),
        })
    }

    /// How many times the commit list was rendered (tests).
    pub fn list_times_drawn(&self, cx: &App) -> usize {
        self.list.read(cx).times_drawn()
    }

    /// The times of the commits on the screen as the list last wrote them (tests).
    pub fn list_times_written(&self, cx: &App) -> Vec<SharedString> {
        self.list.read(cx).times_written()
    }

    /// The commits as the list shows them, top first: the loaded history, or a dropped
    /// move's new order until its rewrite lands (tests).
    pub fn shown_commits(&self, cx: &App) -> Vec<Oid> {
        self.list.read(cx).shown_commits()
    }

    /// Why dropping at the drag's place is refused, when it is (tests).
    pub fn drop_refusal(&self, cx: &App) -> Option<&'static str> {
        match self.list.read(cx).drop_decision()? {
            abilities::DropVerdict::Refused(reason) => Some(reason),
            _ => None,
        }
    }

    /// Whether a drag's autoscroll timer is running (tests).
    pub fn is_drag_autoscrolling(&self, cx: &App) -> bool {
        self.list.read(cx).is_autoscrolling()
    }

    /// How far the commit list is scrolled from its top (tests).
    pub fn list_scroll_top(&self, cx: &App) -> Pixels {
        self.list.read(cx).scroll_top()
    }

    /// Whether the detail shows its message editor.
    pub fn is_editing_message(&self, cx: &App) -> bool {
        self.detail.read(cx).is_editing()
    }

    /// Whether the detail shows the commit's whole body ("Show less") rather than clamped.
    pub fn is_body_expanded(&self, cx: &App) -> bool {
        self.detail.read(cx).is_body_expanded()
    }

    /// The diff pane of the detail.
    pub fn diff_pane(&self, cx: &App) -> Entity<crate::DiffPane> {
        self.detail.read(cx).diff_pane().clone()
    }

    /// The number on the pull request badge of the commit under the cursor, when its row
    /// shows one.
    pub fn cursor_pull(&self, cx: &App) -> Option<u64> {
        self.list.read(cx).cursor_pull(cx).map(|(_, number)| number)
    }

    /// The header over the combined diff of several selected commits ("4 commits · +120
    /// −30" once the lines are counted); `None` while one commit is shown.
    pub fn combined_header(&self, cx: &App) -> Option<String> {
        self.detail.read(cx).between_header(cx)
    }

    /// Whether the detail says the selected commits aren't a straight line of history, and
    /// the commits their diff holds besides them once those are read.
    pub fn combined_extras(&self, cx: &App) -> Option<Vec<Oid>> {
        let detail = self.detail.read(cx);
        detail.between()?.crooked.as_ref()?;
        Some(detail.extra_commits().unwrap_or_default())
    }

    /// Shows the commit under the list's cursor in the detail, or what the selected commits
    /// change together.
    fn show_cursor(&self, cx: &mut Context<'_, Self>) {
        let (model, oid, between) = {
            let list = self.list.read(cx);
            (
                list.model(cx),
                list.cursor_row().map(|row| row.commit.oid),
                Between::of_rows(&list.selected_rows(), cx),
            )
        };
        // Several selected commits show what they change together.
        self.detail
            .update(cx, |detail, cx| match (model.clone(), between) {
                (Some(model), Some(between)) => detail.show_between(&model, between, oid, cx),
                _ => detail.show(model, oid, cx),
            });
        // Back and Forward return to the commit selected.
        if let Some(oid) = oid {
            crate::navigation::selection_changed(
                Screen::History,
                crate::navigation::Selection::Commit(oid),
                cx,
            );
        }
    }

    fn update_summary(&self, cx: &mut Context<'_, Self>) {
        let counts = {
            let list = self.list.read(cx);
            let log = list.log();
            Counts {
                commits: log.len(),
                more: log.has_more(),
                unpushed: log.context().upstream.map_or(0, |tip| tip.ahead),
            }
        };
        self.summary
            .update(cx, |summary, cx| summary.set(counts, cx));
    }

    /// What the status bar shows while the screen is current: the commit counts and the
    /// Move commit hint.
    pub(crate) fn status(&self) -> ScreenStatus {
        ScreenStatus::new()
            .summary(self.summary.clone())
            .hint(MoveUp, "Move commit")
    }

    fn on_detail_event(
        &mut self,
        event: &DetailEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        match event {
            DetailEvent::ParentClicked(oid) => {
                let oid = *oid;
                self.list
                    .update(cx, |list, cx| list.reveal(oid, window, cx));
            }
            DetailEvent::MessageConfirmed(message) => {
                self.list_focus.focus(window, cx);
                if let Some(awaiting) = self.awaiting.take() {
                    let action = if let Some(target) = awaiting.onto {
                        QuickAction::SquashOnto(target, message.clone())
                    } else if awaiting.squash {
                        QuickAction::Squash(message.clone())
                    } else {
                        QuickAction::Reword(message.clone())
                    };
                    self.plan(
                        action,
                        awaiting.selected,
                        awaiting.parent,
                        awaiting.rows,
                        window,
                        cx,
                    );
                }
            }
            DetailEvent::EditCancelled => {
                self.awaiting = None;
                self.list_focus.focus(window, cx);
            }
        }
    }

    fn model(&self, cx: &App) -> Option<Entity<RepositoryModel>> {
        self.list.read(cx).model(cx)
    }

    /// The commit under the cursor, with its summary.
    fn cursor(&self, cx: &App) -> Option<(Oid, SharedString)> {
        let list = self.list.read(cx);
        let row = list.cursor_row()?;
        Some((
            row.commit.oid,
            row.commit.summary.to_str_lossy().into_owned().into(),
        ))
    }

    // ---- Copy and open ----

    fn copy_sha(&mut self, short_form: bool, cx: &mut Context<'_, Self>) {
        let text = self
            .list
            .read(cx)
            .selected_rows()
            .iter()
            .map(|row| {
                if short_form {
                    short(row.commit.oid)
                } else {
                    row.commit.oid.to_string()
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        if !text.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    fn copy_message(&mut self, cx: &mut Context<'_, Self>) {
        let Some((oid, _)) = self.cursor(cx) else {
            return;
        };
        let shown = self
            .detail
            .read(cx)
            .detail()
            .filter(|detail| detail.oid == oid);
        if let Some(detail) = shown {
            let message = detail.message.to_str_lossy().trim_end().to_owned();
            cx.write_to_clipboard(ClipboardItem::new_string(message));
            return;
        }
        let Some(repository) = self
            .model(cx)
            .and_then(|model| model.read(cx).repository().cloned())
        else {
            return;
        };
        let read = cx.background_spawn(async move { repository.commit(oid) });
        self.message_task = Some(cx.spawn(async move |_, cx| {
            if let Ok(detail) = read.await {
                let message = detail.message.to_str_lossy().trim_end().to_owned();
                cx.update(|cx| cx.write_to_clipboard(ClipboardItem::new_string(message)));
            }
        }));
    }

    fn view_on_github(&mut self, cx: &mut Context<'_, Self>) {
        let Some((oid, _)) = self.cursor(cx) else {
            return;
        };
        let remote = self
            .list
            .read(cx)
            .model(cx)
            .and_then(|model| model.read(cx).snapshot().cloned())
            .and_then(|snapshot| github_remote(&snapshot.remotes));
        if let Some(remote) = remote {
            crate::github_status::open_web(&commit_url(&remote, oid), cx);
        }
    }

    // ---- Writes ----

    fn checkout(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let (Some(model), Some((oid, _))) = (self.model(cx), self.cursor(cx)) else {
            return;
        };
        if self.list.read(cx).abilities().checkout {
            commit_actions::checkout(&model, oid, window, cx);
        }
    }

    fn revert(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let (Some(model), Some((oid, summary))) = (self.model(cx), self.cursor(cx)) else {
            return;
        };
        if commit_actions::revert_selected(&self.list, window, cx)
            || !self.list.read(cx).abilities().revert
        {
            return;
        }
        let parents = self
            .list
            .read(cx)
            .cursor_row()
            .map_or_else(Vec::new, |row| row.commit.parents.clone());
        if parents.len() < 2 {
            commit_actions::revert(&model, oid, None, summary, window, cx);
            return;
        }
        let sides = merge_sides(&parents, &summary, self.list.read(cx).log());
        RevertMergeDialog::open(model, oid, summary, sides, window, cx);
    }

    fn cherry_pick(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(model) = self.model(cx) else {
            return;
        };
        let list = self.list.read(cx);
        if !list.abilities().cherry_pick {
            return;
        }
        let commits: Vec<Oid> = list
            .selected_rows()
            .iter()
            .rev()
            .map(|row| row.commit.oid)
            .collect();
        commit_actions::cherry_pick(&model, commits, window, cx);
    }

    fn reset(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let (Some(model), Some((oid, _))) = (self.model(cx), self.cursor(cx)) else {
            return;
        };
        let list = self.list.read(cx);
        if !list.abilities().reset {
            return;
        }
        let branch = list.branch();
        ResetDialog::open(model, oid, branch, window, cx);
    }

    fn create_branch(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if let Some((oid, _)) = self.cursor(cx) {
            window.dispatch_action(
                Box::new(super::branches::actions::CreateBranch { start: Some(oid) }),
                cx,
            );
        }
    }

    fn create_tag(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if let Some((oid, _)) = self.cursor(cx) {
            window.dispatch_action(Box::new(crate::tags::CreateTag { target: Some(oid) }), cx);
        }
    }

    fn edit_history_from_here(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let list = self.list.read(cx);
        if !list.abilities().edit_from_here {
            return;
        }
        let Some(row) = list.cursor_row() else {
            return;
        };
        let base = match row.commit.parents.first() {
            Some(parent) => crate::rebase_editor::EditBase::Above(parent.to_string()),
            None => crate::rebase_editor::EditBase::Root,
        };
        window.dispatch_action(Box::new(crate::rebase_editor::Open { base }), cx);
    }

    // ---- Quick actions ----

    /// Starts a quick action on the selection: reword and squash open the message editor
    /// first; the others are planned at once.
    fn quick(&mut self, action: QuickAction, window: &mut Window, cx: &mut Context<'_, Self>) {
        let list = self.list.read(cx);
        let can = list.abilities();
        let allowed = match &action {
            QuickAction::Reword(_) => can.reword,
            QuickAction::Squash(_) => can.squash,
            QuickAction::Fixup => can.fixup,
            QuickAction::Drop => can.drop,
            QuickAction::MoveUp => can.move_up,
            QuickAction::MoveDown => can.move_down,
            // Drops come through `dropped`, decided by `abilities::drop_verdict`.
            QuickAction::MoveTo(_) | QuickAction::SquashOnto(..) => false,
        };
        let rows = list.selected_rows();
        let Some(oldest) = rows.last() else {
            return;
        };
        if !allowed {
            return;
        }
        let Some(span) = list.selection_bounds() else {
            return;
        };
        let selected: Vec<Oid> = rows.iter().rev().map(|row| row.commit.oid).collect();
        let parent = oldest.commit.parents.first().copied();
        match action {
            QuickAction::Reword(_) => {
                self.open_editor(false, selected, parent, None, span, window, cx);
            }
            QuickAction::Squash(_) => {
                self.open_editor(true, selected, parent, None, span, window, cx);
            }
            action => self.plan(action, selected, parent, span, window, cx),
        }
    }

    /// Commits dragged in the list were dropped: a move is planned at once, a squash opens
    /// the message editor first, as `S` does.
    fn dropped(
        &mut self,
        dropped: DroppedCommits,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let DroppedCommits {
            selected,
            action,
            rows,
        } = dropped;
        match action {
            QuickAction::SquashOnto(target, _) => {
                self.open_editor(true, selected, None, Some(target), rows, window, cx);
            }
            action => self.plan(action, selected, None, rows, window, cx),
        }
    }

    /// Reads the messages the editor starts from, then opens it.
    fn open_editor(
        &mut self,
        squash: bool,
        selected: Vec<Oid>,
        parent: Option<Oid>,
        onto: Option<quick_actions::Target>,
        rows: (usize, usize),
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(repository) = self
            .model(cx)
            .and_then(|model| model.read(cx).repository().cloned())
        else {
            return;
        };
        // A single commit squashes into its parent, whose message comes first; a drop onto
        // a commit squashes into that commit, whose message comes first.
        let mut sources = selected.clone();
        if let Some(target) = onto {
            sources.insert(0, target.commit);
        } else if squash
            && selected.len() == 1
            && let Some(parent) = parent
        {
            sources.insert(0, parent);
        }
        let kind = if squash {
            EditKind::Squash {
                count: sources.len(),
            }
        } else {
            EditKind::Reword
        };
        let read = cx.background_spawn(async move {
            sources
                .iter()
                .map(|&oid| {
                    repository
                        .commit(oid)
                        .map(|detail| detail.message.to_str_lossy().trim().to_owned())
                })
                .collect::<Result<Vec<_>, GitError>>()
        });
        self.awaiting = Some(AwaitingMessage {
            squash,
            selected,
            parent,
            rows,
            onto,
        });
        // The editor opens and takes focus now; the message follows once read.
        self.detail
            .update(cx, |detail, cx| detail.edit_message(kind, window, cx));
        self.message_task = Some(cx.spawn(async move |this, cx| {
            let messages = read.await;
            let _ = this.update(cx, |this, cx| match messages {
                Ok(messages) => {
                    let message = messages.join("\n\n");
                    this.detail
                        .update(cx, |detail, cx| detail.fill_message(&message, cx));
                }
                Err(error) => {
                    this.detail.update(cx, DetailPane::cancel_edit);
                    notices::post(
                        NewNotice::error("Couldn't read the commit message").caused_by(&error),
                        cx,
                    );
                }
            });
        }));
    }

    /// Plans `action` in the background, then hands the plan to the history-edit runner.
    fn plan(
        &mut self,
        action: QuickAction,
        selected: Vec<Oid>,
        parent: Option<Oid>,
        rows: (usize, usize),
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let (Some(model), Some(&oldest)) = (self.model(cx), selected.first()) else {
            return;
        };
        let Some(repository) = model.read(cx).repository().cloned() else {
            return;
        };
        let involved = action.oldest_involved(oldest, parent, selected.len());
        let after = action.rows_after(rows.0, rows.1);
        let planned =
            cx.background_spawn(async move { plan_edit(&repository, action, &selected, involved) });
        let window_handle = window.window_handle();
        let repo = model.read(cx).id;
        self.plan_task = Some(cx.spawn(async move |this, cx| {
            let planned = planned.await;
            let _ = window_handle.update(cx, |_, window, cx| match planned {
                Ok(plan) => {
                    let _ = this.update(cx, |this, cx| {
                        this.list
                            .update(cx, |list, _| list.select_after_rewrite(after));
                    });
                    run_history_edit(&model, plan, window, cx);
                }
                Err(failure) => {
                    let _ = this.update(cx, |this, cx| {
                        this.list.update(cx, CommitList::clear_drop_preview);
                    });
                    notices::post(failure.notice().scope(repo), cx);
                }
            });
        }));
    }
}

/// The plan for `action` on `selected` (oldest first): everything above the parent of
/// `involved`, edited.
fn plan_edit(
    repository: &lycoris_git::Repository,
    action: QuickAction,
    selected: &[Oid],
    involved: Oid,
) -> Result<TodoList, PlanFailure> {
    let base = repository.commit(involved)?.parents.first().copied();
    let mut plan = repository.history_plan(base)?;
    action.apply(&mut plan, selected)?;
    Ok(plan)
}

/// How the revert dialog names each parent of a merge: a branch at the parent, the branch
/// the merge message names for the second parent, or the parent's short SHA and summary.
fn merge_sides(parents: &[Oid], summary: &str, log: &log::HistoryLog) -> Vec<MergeSide> {
    let merged = merged_branch(summary);
    parents
        .iter()
        .enumerate()
        .map(|(index, &parent)| {
            let row = log.position(parent).and_then(|position| log.row(position));
            let named = row
                .and_then(|row| row.commit.refs.first())
                .map(|label| label.name.to_str_lossy().into_owned());
            let from_message = (index == 1).then(|| merged.clone()).flatten();
            let label = named.or(from_message).unwrap_or_else(|| {
                let summary = row.map_or_else(String::new, |row| {
                    format!(" {}", row.commit.summary.to_str_lossy())
                });
                format!("{}{summary}", short(parent))
            });
            MergeSide {
                label: label.into(),
            }
        })
        .collect()
}

/// The branch git's default merge message names: "Merge branch 'topic' into main" → topic.
fn merged_branch(summary: &str) -> Option<String> {
    let rest = summary
        .strip_prefix("Merge branch '")
        .or_else(|| summary.strip_prefix("Merge remote-tracking branch '"))?;
    let end = rest.find('\'')?;
    rest.get(..end).map(str::to_owned)
}

/// The GitHub page of `oid`.
fn commit_url(remote: &lycoris_git::RemoteRepo, oid: Oid) -> String {
    format!(
        "https://{}/{}/{}/commit/{oid}",
        remote.host, remote.owner, remote.name
    )
}

impl Focusable for HistoryScreen {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.list_focus.clone()
    }
}

impl Render for HistoryScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let list = self.list.downgrade();
        let content = div()
            .size_full()
            .flex()
            .child(CommitList::element(&self.list, cx))
            .child(self.splitter(cx).on_resize(move |width, _, cx| {
                list.update(cx, |list, cx| list.set_width(width, cx)).ok();
            }))
            .child(self.detail.clone());
        let gated = RepositoryGate::new(content).keep_focus(&self.list_focus);
        div()
            .id("history")
            .key_context("History")
            .on_action(cx.listener(|this, _: &CopySha, _, cx| this.copy_sha(false, cx)))
            .on_action(cx.listener(|this, _: &CopyShortSha, _, cx| this.copy_sha(true, cx)))
            .on_action(cx.listener(|this, _: &CopyMessage, _, cx| this.copy_message(cx)))
            .on_action(cx.listener(|this, _: &Back, window, cx| {
                this.list_focus.focus(window, cx);
            }))
            .on_action(cx.listener(|this, _: &Reword, window, cx| {
                this.quick(QuickAction::Reword(String::new()), window, cx);
            }))
            .on_action(cx.listener(|this, _: &SquashIntoParent, window, cx| {
                this.quick(QuickAction::Squash(String::new()), window, cx);
            }))
            .on_action(cx.listener(|this, _: &FixupIntoParent, window, cx| {
                this.quick(QuickAction::Fixup, window, cx);
            }))
            .on_action(cx.listener(|this, _: &Drop, window, cx| {
                this.quick(QuickAction::Drop, window, cx);
            }))
            .on_action(cx.listener(|this, _: &MoveUp, window, cx| {
                this.quick(QuickAction::MoveUp, window, cx);
            }))
            .on_action(cx.listener(|this, _: &MoveDown, window, cx| {
                this.quick(QuickAction::MoveDown, window, cx);
            }))
            .on_action(cx.listener(|this, _: &EditHistoryFromHere, window, cx| {
                this.edit_history_from_here(window, cx);
            }))
            .on_action(cx.listener(|this, _: &CreateBranchHere, window, cx| {
                this.create_branch(window, cx);
            }))
            .on_action(cx.listener(|this, _: &CreateTagHere, window, cx| {
                this.create_tag(window, cx);
            }))
            .on_action(
                cx.listener(|this, _: &CheckoutCommit, window, cx| this.checkout(window, cx)),
            )
            .on_action(cx.listener(|this, _: &RevertCommit, window, cx| this.revert(window, cx)))
            .on_action(cx.listener(|this, _: &CherryPick, window, cx| this.cherry_pick(window, cx)))
            .on_action(cx.listener(|this, _: &ResetToHere, window, cx| this.reset(window, cx)))
            .on_action(cx.listener(|this, _: &ViewOnGitHub, _, cx| this.view_on_github(cx)))
            .on_action(cx.listener(|this, _: &AmendWithStaged, window, cx| {
                commit_actions::amend_with_staged(&this.list, window, cx);
            }))
            .on_action(cx.listener(|this, _: &MoveToNewBranch, window, cx| {
                commit_actions::move_to_new_branch(&this.list, window, cx);
            }))
            .on_action(cx.listener(|this, _: &SplitCommit, window, cx| {
                commit_actions::split_commit(&this.list, window, cx);
            }))
            .on_action(cx.listener(|this, _: &CherryPickOnto, window, cx| {
                commit_actions::cherry_pick_onto(&this.list, window, cx);
            }))
            .size_full()
            .flex()
            .flex_col()
            .child(div().flex_1().min_h_0().child(gated))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_messages_name_the_merged_branch() {
        assert_eq!(
            merged_branch("Merge branch 'main' into fetch-scheduler").as_deref(),
            Some("main")
        );
        assert_eq!(
            merged_branch("Merge remote-tracking branch 'origin/main'").as_deref(),
            Some("origin/main")
        );
        assert_eq!(merged_branch("Merge pull request #4 from x/y"), None);
    }

    #[test]
    fn commit_urls_point_at_the_commit_page() {
        let remote = lycoris_git::RemoteRepo {
            host: "github.com".into(),
            owner: "octo".into(),
            name: "repo".into(),
        };
        let oid: Oid = "ab".repeat(20).parse().unwrap();
        assert_eq!(
            commit_url(&remote, oid),
            format!("https://github.com/octo/repo/commit/{}", "ab".repeat(20))
        );
    }
}
