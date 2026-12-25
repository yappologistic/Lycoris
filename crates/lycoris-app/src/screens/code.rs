//! The Code screen: the active repository's
//! files at a revision.
//!
//! - **Tree** (280 px, resizable): the revision's files, folders first. A folder's entries
//!   are read when it is opened, one level per read, so the root of a large repository
//!   costs one small object read (`browse::tree`).
//! - **File**: the selected file in the [`FileViewer`] (text with line numbers and syntax
//!   colours, Markdown rendered, images drawn, binary and LFS files named with their size).
//! - **Overview**: while no file is open, the revision's README in a reading column and,
//!   for a repository on GitHub, its About facts (`browse::overview`). The README comes from
//!   the clone and is drawn without waiting for GitHub.
//! - **Search**: `/` searches the revision's text with `git grep`, results streaming in
//!   (`browse::search`). The panel takes the content pane; Enter on a result opens the file
//!   at that line, and `/` returns to the results.
//!
//! **Keys beyond the tree's arrows.** `J`/`K` move the tree's cursor like Down and Up. In
//! the open file `Ctrl+F` finds and `Ctrl+G` goes to a line (`browse::viewer`). `Ctrl+Shift+G`
//! opens what the screen shows on GitHub: the open file at the shown commit with the
//! cursor's lines, else the shown commit's tree.
//!
//! The toolbar names the revision (a button that opens the picker, `browse::PickRevision`),
//! shows the open path as a breadcrumb of buttons, and offers "Go to file" (`T`) and
//! "Search code" (`/`), both dialogs or panels of `browse::pick` and `browse::search`.
//!
//! # Which revision
//!
//! The screen follows `HEAD` until told otherwise: as commits arrive or the branch changes
//! the tree re-reads the levels that are open and the open file is read again. A revision
//! picked in the ref picker, or named by [`OpenCode`] (History's "Browse files at this
//! commit", a link to a file on GitHub, `lycoris <file>`), is resolved once to its commit
//! and stays put; "HEAD" in the picker returns to following.
//!
//! # Threading
//!
//! Every read runs on the background executor: resolving a revision (`git rev-parse`),
//! one directory level, one path's kind, a file's contents. Tasks live in fields, keyed by
//! what they read; replacing the revision drops them all (latest wins).

use std::collections::HashMap;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;

use bstr::{BStr, BString, ByteSlice as _};
use futures::FutureExt as _;
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement as _, Pixels, Render, ScrollStrategy,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Task,
    UniformListScrollHandle, WeakEntity, Window, div, prelude::FluentBuilder as _, uniform_list,
};
use lycoris_assets::IconName;
use lycoris_git::{BranchKind, GitError, Interrupt, Oid, Repository, TreeEntry, TreeEntryKind};
use lycoris_state::{NewNotice, RefreshScope, github_remote};
use lycoris_store::RepoId;
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::{
    Button, ButtonSize, EmptyState, Icon, IconButton, IconButtonSize, Placeholder,
    ScrollbarOverlay, Splitter, StyledExt as _,
};

use crate::browse::actions::{
    Back, Collapse, Expand, Find, GoToFile, GoToLine, Open, OpenOnGitHub, PickRevision, SearchCode,
    SelectNext, SelectPrevious, TogglePreview,
};
use crate::browse::overview::{Overview, OverviewEvent};
use crate::browse::pick::{Choices, CodePicker, Listing, PickKind, Picked};
use crate::browse::search::{CodeSearch, SearchEvent};
use crate::browse::tree::{TreeModel, TreeRow};
use crate::browse::viewer::{Bar, FileViewer, FileViewerEvent, ViewTarget};
use crate::browse::{OpenCode, SHORT_ID};
use crate::diff_pane::shortcut_text;
use crate::panes::{self, Pane};
use crate::repositories::RepositoryGate;
use crate::shell::ScreenStatus;
use crate::{ActiveRepository, AppState, Refresh, Screen, Shell, notices};

/// The key context of the whole screen.
const CONTEXT: &str = "Code";

/// The key context of the tree.
const TREE_CONTEXT: &str = "CodeTree";

/// The id of the splitter that resizes the tree; its width is remembered under it
/// (`crate::ui_state::pane_width`).
const TREE_SPLITTER: &str = "code-splitter";

/// The revision the screen shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Revision {
    /// `HEAD`, followed as it moves.
    Head,
    /// A revision that was named (a branch, a tag, a commit id), resolved once.
    Named(SharedString),
}

/// A place to show once the repository and the revision's commit are known.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Request {
    repo_path: PathBuf,
    rev: Option<String>,
    path: BString,
    line: Option<u32>,
}

/// The screen (module docs).
pub struct CodeScreen {
    focus_handle: FocusHandle,
    active: ActiveRepository,
    /// The repository the state below belongs to.
    repo: Option<RepoId>,
    revision: Revision,
    /// The commit shown: `HEAD`'s, or the named revision's once resolved.
    commit: Option<Oid>,
    tree: TreeModel,
    /// The tree's cursor.
    selected: Option<BString>,
    /// The row to scroll into view once it exists (a path opened from elsewhere).
    reveal: Option<BString>,
    /// The directory reads in flight, by directory.
    reads: HashMap<BString, Task<()>>,
    /// How many directory levels were read since the screen was built (the lazy-tree guard).
    levels_read: usize,
    viewer: Entity<FileViewer>,
    overview: Entity<Overview>,
    search: Entity<CodeSearch>,
    /// Whether the search panel takes the place of the file and the overview.
    searching: bool,
    /// Whether the screen is the one shown (the overview asks GitHub only then).
    shown: bool,
    /// The shown commit's file paths for "Go to file": listed once per commit, shared by
    /// every opening of the dialog.
    files: Option<(Oid, Listing)>,
    /// How many times a commit's files were listed for "Go to file".
    listings: usize,
    /// The open file; `None` shows the overview.
    file: Option<BString>,
    /// An [`OpenCode`] waiting for its repository to open.
    pending: Option<Request>,
    /// Resolving a named revision, or what a requested path is.
    resolve: Option<Task<()>>,
    tree_width: Pixels,
    scroll: UniformListScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl std::fmt::Debug for CodeScreen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CodeScreen")
            .field("revision", &self.revision)
            .field("commit", &self.commit)
            .field("file", &self.file)
            .finish_non_exhaustive()
    }
}

impl CodeScreen {
    /// The screen for the active repository, at `HEAD`.
    pub fn new(window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let active = ActiveRepository::new(
            RefreshScope::HEAD | RefreshScope::REMOTES,
            window,
            cx,
            Self::refresh,
        );
        let viewer = cx.new(|cx| FileViewer::new(window, cx));
        let overview = cx.new(Overview::new);
        let search = cx.new(|cx| CodeSearch::new(window, cx));
        let mut subscriptions = vec![
            cx.subscribe(&viewer, |_, _, event, cx| match event {
                FileViewerEvent::Loaded => cx.notify(),
            }),
            cx.subscribe_in(
                &overview,
                window,
                |this, _, event, window, cx| match event {
                    OverviewEvent::OpenFile(path) => {
                        this.reveal_in_tree(path, false, cx);
                        this.show_file(path.clone(), None, window, cx);
                    }
                },
            ),
            cx.subscribe_in(&search, window, |this, _, event, window, cx| match event {
                SearchEvent::Open { path, line } => {
                    this.searching = false;
                    this.reveal_in_tree(path, false, cx);
                    this.show_file(path.clone(), Some(*line), window, cx);
                    window.focus(&this.viewer.focus_handle(cx), cx);
                    this.sync_overview(cx);
                }
                SearchEvent::Closed => this.close_search(window, cx),
            }),
        ];
        // Hidden behind another screen, the overview asks GitHub nothing.
        if let Some(shell) = AppState::global(cx).shell() {
            subscriptions.push(cx.observe(&shell, |this, shell, cx| {
                let shown = shell.read(cx).screen() == Screen::Code;
                this.set_shown(shown, cx);
            }));
        }
        let mut screen = CodeScreen {
            focus_handle: cx.focus_handle(),
            active,
            repo: None,
            revision: Revision::Head,
            commit: None,
            tree: TreeModel::new(),
            selected: None,
            reveal: None,
            reads: HashMap::new(),
            levels_read: 0,
            viewer,
            overview,
            search,
            searching: false,
            shown: false,
            files: None,
            listings: 0,
            file: None,
            pending: None,
            resolve: None,
            tree_width: crate::ui_state::pane_width(
                TREE_SPLITTER,
                metrics::CODE_TREE_WIDTH,
                (metrics::CODE_TREE_MIN_WIDTH, metrics::CODE_TREE_MAX_WIDTH),
                cx,
            ),
            scroll: UniformListScrollHandle::new(),
            _subscriptions: subscriptions,
        };
        screen.refresh(window, cx);
        let weak = cx.weak_entity();
        panes::register(cx, move |screen: &Self, cx| screen.panes(&weak, cx));
        screen
    }

    /// The status bar's hints while the screen is shown.
    pub(crate) fn status() -> ScreenStatus {
        ScreenStatus::new()
            .hint(GoToFile, "Go to file")
            .hint(SearchCode, "Search")
    }

    /// The README and About shown while no file is open.
    pub fn overview(&self) -> &Entity<Overview> {
        &self.overview
    }

    /// The code search.
    pub fn search(&self) -> &Entity<CodeSearch> {
        &self.search
    }

    /// Whether the search panel is what the content pane shows.
    pub fn is_searching(&self) -> bool {
        self.searching
    }

    /// How many times a commit's files were listed for "Go to file": once per commit,
    /// however often the dialog opens.
    pub fn file_listings(&self) -> usize {
        self.listings
    }

    /// The revision shown.
    pub fn revision(&self) -> &Revision {
        &self.revision
    }

    /// The commit whose files are shown, once known.
    pub fn commit(&self) -> Option<Oid> {
        self.commit
    }

    /// The tree's visible rows as `(path, depth)`, top to bottom.
    pub fn tree_rows(&self) -> Vec<(BString, usize)> {
        self.tree
            .rows()
            .iter()
            .map(|row| (row.path.clone(), row.depth))
            .collect()
    }

    /// The tree's selected path.
    pub fn selected(&self) -> Option<&BStr> {
        self.selected.as_ref().map(|path| path.as_bstr())
    }

    /// The open file, if one is open.
    pub fn open_file(&self) -> Option<&BStr> {
        self.file.as_ref().map(|path| path.as_bstr())
    }

    /// The file viewer.
    pub fn viewer(&self) -> &Entity<FileViewer> {
        &self.viewer
    }

    /// How many directory levels were read since the screen was built: one per folder
    /// opened, never more.
    pub fn levels_read(&self) -> usize {
        self.levels_read
    }

    /// The tree pane's focus handle.
    pub fn tree_focus(&self) -> &FocusHandle {
        &self.focus_handle
    }

    /// Sets the tree pane's width and remembers it for the next launch
    /// (`crate::ui_state::pane_width`).
    fn set_tree_width(&mut self, width: Pixels, cx: &mut Context<'_, Self>) {
        self.tree_width = width;
        crate::ui_state::remember_pane_width(TREE_SPLITTER, width, cx);
        cx.notify();
    }

    /// The screen's panes for F6 and Ctrl+9 / Ctrl+8: the tree (resizable), then the file
    /// while one is open.
    fn panes(&self, screen: &WeakEntity<Self>, cx: &App) -> Vec<Pane> {
        let screen = screen.clone();
        let tree = Pane::new("Files", self.focus_handle.clone()).resizable(move |delta, _, cx| {
            screen
                .update(cx, |screen, cx| {
                    let width = screen.splitter().nudge(delta);
                    screen.set_tree_width(width, cx);
                })
                .ok();
        });
        let mut panes = vec![tree];
        if self.file.is_some() {
            panes.push(Pane::new("File", self.viewer.focus_handle(cx)));
        }
        panes
    }

    fn splitter(&self) -> Splitter {
        Splitter::new(TREE_SPLITTER, gpui::Axis::Horizontal, self.tree_width)
            .range(metrics::CODE_TREE_MIN_WIDTH, metrics::CODE_TREE_MAX_WIDTH)
    }

    /// The open repository, when the active one is open.
    fn repository(&self, cx: &App) -> Option<Arc<Repository>> {
        self.active.model(cx)?.read(cx).repository().cloned()
    }

    /// Follows the active repository: another repository starts over at `HEAD`; a moved
    /// `HEAD` is followed while the screen shows `HEAD`; a waiting [`OpenCode`] is carried
    /// out once its repository is open.
    fn refresh(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let model = self.active.model(cx).cloned();
        let repo = model.as_ref().map(|model| model.read(cx).id);
        if repo != self.repo {
            self.repo = repo;
            self.revision = Revision::Head;
            self.reset_tree(None, cx);
            self.close_file(cx);
        }
        let head = self
            .active
            .snapshot(cx)
            .and_then(|snapshot| snapshot.head.oid());
        if self.revision == Revision::Head && head != self.commit {
            self.set_commit(head, window, cx);
        }
        self.run_pending(window, cx);
        self.sync_overview(cx);
        cx.notify();
    }

    /// The screen came on screen or left it.
    fn set_shown(&mut self, shown: bool, cx: &mut Context<'_, Self>) {
        if self.shown != shown {
            self.shown = shown;
            self.sync_overview(cx);
            if shown {
                self.viewer.update(cx, FileViewer::ask_image_proxy_again);
            }
        }
    }

    /// Hands the overview the shown commit and tells it whether it is what the user sees.
    fn sync_overview(&mut self, cx: &mut Context<'_, Self>) {
        let target = self.repository(cx).zip(self.commit);
        let github = self
            .active
            .snapshot(cx)
            .and_then(|snapshot| github_remote(&snapshot.remotes));
        let visible = self.shown && self.file.is_none() && !self.searching;
        self.overview.update(cx, |overview, cx| {
            overview.show(target, github, cx);
            overview.set_shown(visible, cx);
        });
    }

    /// F5: the overview asks GitHub for the About facts again, and the overview and the open
    /// file for the proxied images GitHub could not give before.
    fn refresh_github(&mut self, cx: &mut Context<'_, Self>) {
        self.overview.update(cx, Overview::refresh);
        self.viewer.update(cx, FileViewer::ask_image_proxy_again);
    }

    /// Carries out the waiting request when its repository is the active, open one.
    fn run_pending(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let ready = self.pending.as_ref().is_some_and(|request| {
            self.active.model(cx).is_some_and(|model| {
                let model = model.read(cx);
                model.path() == request.repo_path
                    && model.repository().is_some()
                    && model.snapshot().is_some()
            })
        });
        if !ready {
            return;
        }
        let Some(request) = self.pending.take() else {
            return;
        };
        match request.rev {
            None => {
                self.revision = Revision::Head;
                let head = self
                    .active
                    .snapshot(cx)
                    .and_then(|snapshot| snapshot.head.oid());
                if head != self.commit {
                    self.set_commit(head, window, cx);
                }
                self.show_path(request.path, request.line, window, cx);
            }
            Some(rev) => self.show_revision(rev, request.path, request.line, window, cx),
        }
    }

    /// Opens the place an [`OpenCode`] names (its repository is, or is becoming, active).
    pub(crate) fn open(
        &mut self,
        action: &OpenCode,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.pending = Some(Request {
            repo_path: action.repo_path.clone(),
            rev: action.rev.clone(),
            path: action.path.clone(),
            line: action.line,
        });
        self.run_pending(window, cx);
    }

    /// Shows the files of `rev` (anything git resolves to a commit), then `path` there.
    /// An unknown revision says so and changes nothing.
    pub(crate) fn show_revision(
        &mut self,
        rev: String,
        path: BString,
        line: Option<u32>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(repository) = self.repository(cx) else {
            return;
        };
        let spec = rev.clone();
        let resolving = cx.background_spawn(async move { repository.resolve_commit(&spec) });
        self.resolve = Some(cx.spawn_in(window, async move |this, cx| {
            let resolved = resolving.await;
            this.update_in(cx, |this, window, cx| {
                this.resolve = None;
                match resolved {
                    Ok(Some(commit)) => {
                        this.revision = Revision::Named(rev.into());
                        if this.commit != Some(commit) {
                            this.set_commit(Some(commit), window, cx);
                        }
                        this.show_path(path, line, window, cx);
                    }
                    Ok(None) => {
                        notices::post(
                            NewNotice::warning(format!("{rev} doesn't name a commit here")),
                            cx,
                        );
                    }
                    Err(error) => {
                        notices::post(
                            NewNotice::error(format!("Couldn't resolve {rev}"))
                                .detail(error.to_string()),
                            cx,
                        );
                    }
                }
                cx.notify();
            })
            .ok();
        }));
    }

    /// Returns to following `HEAD`.
    pub(crate) fn follow_head(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.revision = Revision::Head;
        self.resolve = None;
        self.refresh(window, cx);
    }

    /// Shows the tree of `commit`: the folders that were open are read again (one level
    /// each), and the open file is read at the new commit.
    fn set_commit(&mut self, commit: Option<Oid>, window: &mut Window, cx: &mut Context<'_, Self>) {
        let open: Vec<BString> = self
            .tree
            .rows()
            .iter()
            .filter(|row| row.open)
            .map(|row| row.path.clone())
            .collect();
        self.reset_tree(commit, cx);
        if commit.is_none() {
            self.close_file(cx);
            return;
        }
        self.read_level(BString::default(), cx);
        for dir in open {
            if self.tree.expand(dir.as_bstr()) {
                self.read_level(dir, cx);
            }
        }
        if let Some(path) = self.file.clone() {
            self.show_file(path, None, window, cx);
        }
        if self.searching {
            self.sync_search(window, cx);
        }
        self.sync_overview(cx);
    }

    /// Forgets the tree and every read in flight; `commit` is what is read from now on.
    fn reset_tree(&mut self, commit: Option<Oid>, cx: &mut Context<'_, Self>) {
        self.commit = commit;
        self.tree = TreeModel::new();
        self.reads.clear();
        self.resolve = None;
        if self.files.as_ref().map(|(at, _)| *at) != commit {
            self.files = None;
        }
        cx.notify();
    }

    /// Reads the entries of `dir` at the shown commit in the background: that one level.
    fn read_level(&mut self, dir: BString, cx: &mut Context<'_, Self>) {
        let (Some(repository), Some(commit)) = (self.repository(cx), self.commit) else {
            return;
        };
        if self.reads.contains_key(&dir) {
            return;
        }
        self.levels_read += 1;
        let at = dir.clone();
        let reading =
            cx.background_spawn(async move { repository.tree_entries(commit, at.as_bstr()) });
        let key = dir.clone();
        let task = cx.spawn(async move |this, cx| {
            let entries = reading.await;
            this.update(cx, |this, cx| this.level_read(commit, &dir, entries, cx))
                .ok();
        });
        self.reads.insert(key, task);
    }

    fn level_read(
        &mut self,
        commit: Oid,
        dir: &BString,
        entries: Result<Vec<TreeEntry>, GitError>,
        cx: &mut Context<'_, Self>,
    ) {
        self.reads.remove(dir);
        // A read of the commit shown before: its result is of no use any more.
        if self.commit != Some(commit) {
            return;
        }
        match entries {
            Ok(entries) => self.tree.loaded(dir.as_bstr(), entries),
            Err(error) => self.tree.failed(dir.as_bstr(), error.to_string()),
        }
        self.scroll_to_revealed();
        cx.notify();
    }

    /// Scrolls the row waiting in `reveal` into view once the tree shows it.
    fn scroll_to_revealed(&mut self) {
        let Some(position) = self
            .reveal
            .as_ref()
            .and_then(|path| self.tree.position(path.as_bstr()))
        else {
            return;
        };
        self.reveal = None;
        self.scroll.scroll_to_item(position, ScrollStrategy::Center);
    }

    /// Shows `path` of the shown commit: a file opens in the viewer at `line`, a folder
    /// opens in the tree, the empty path shows the overview. What `path` is gets looked up
    /// in the background; a path the commit does not have says so.
    fn show_path(
        &mut self,
        path: BString,
        line: Option<u32>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if path.is_empty() {
            self.close_file(cx);
            return;
        }
        let (Some(repository), Some(commit)) = (self.repository(cx), self.commit) else {
            return;
        };
        let at = path.clone();
        let looking =
            cx.background_spawn(async move { repository.tree_entry(commit, at.as_bstr()) });
        self.resolve = Some(cx.spawn_in(window, async move |this, cx| {
            let entry = looking.await;
            this.update_in(cx, |this, window, cx| {
                this.resolve = None;
                if this.commit != Some(commit) {
                    return;
                }
                match entry {
                    Ok(Some(entry)) if entry.kind == TreeEntryKind::Directory => {
                        this.reveal_in_tree(&path, true, cx);
                    }
                    Ok(Some(entry)) if entry.kind.is_blob() => {
                        this.reveal_in_tree(&path, false, cx);
                        this.show_file(path, line, window, cx);
                    }
                    Ok(_) => {
                        notices::post(
                            NewNotice::warning(format!(
                                "{path} isn't a file in {}",
                                commit.short(SHORT_ID)
                            )),
                            cx,
                        );
                    }
                    Err(error) => {
                        notices::post(
                            NewNotice::error(format!("Couldn't open {path}"))
                                .detail(error.to_string()),
                            cx,
                        );
                    }
                }
                cx.notify();
            })
            .ok();
        }));
    }

    /// Opens every folder above `path` (and `path` itself when it is a folder), reading the
    /// levels not held yet, and selects `path`.
    fn reveal_in_tree(&mut self, path: &BString, directory: bool, cx: &mut Context<'_, Self>) {
        let mut dirs = TreeModel::ancestors(path.as_bstr());
        if directory {
            dirs.push(path.clone());
        }
        for dir in dirs {
            if self.tree.expand(dir.as_bstr()) {
                self.read_level(dir, cx);
            }
        }
        self.selected = Some(path.clone());
        self.reveal = Some(path.clone());
        self.scroll_to_revealed();
        cx.notify();
    }

    /// Opens the file at `path` in the viewer.
    fn show_file(
        &mut self,
        path: BString,
        line: Option<u32>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let (Some(repository), Some(commit)) = (self.repository(cx), self.commit) else {
            return;
        };
        let snapshot = self.active.snapshot(cx);
        let head = snapshot.as_ref().and_then(|snapshot| snapshot.head.oid());
        let github = snapshot.and_then(|snapshot| github_remote(&snapshot.remotes));
        let target = ViewTarget {
            repository,
            commit,
            path: path.clone(),
            checked_out: head == Some(commit),
            github,
        };
        self.file = Some(path);
        self.viewer
            .update(cx, |viewer, cx| viewer.show(target, line, window, cx));
        self.sync_overview(cx);
        cx.notify();
    }

    /// Closes the open file: the overview shows again.
    fn close_file(&mut self, cx: &mut Context<'_, Self>) {
        self.file = None;
        self.viewer.update(cx, FileViewer::clear);
        self.sync_overview(cx);
        cx.notify();
    }

    /// "Show README and About": closes the file and the search.
    pub(crate) fn show_overview(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.searching = false;
        self.close_file(cx);
        self.focus_handle.focus(window, cx);
    }

    /// `Ctrl+Shift+G`: what the screen shows, on GitHub. The open file at the shown commit
    /// with the cursor's lines; with no file open, the shown commit's tree. A repository
    /// without a GitHub remote says so.
    pub(crate) fn open_on_github(&mut self, cx: &mut Context<'_, Self>) {
        let github = self
            .active
            .snapshot(cx)
            .and_then(|snapshot| github_remote(&snapshot.remotes));
        let (Some(github), Some(commit)) = (github, self.commit) else {
            notices::post(
                NewNotice::info("This repository has no GitHub remote to open"),
                cx,
            );
            return;
        };
        let file = (self.file.is_some() && !self.searching)
            .then(|| self.viewer.read(cx).permalink(cx))
            .flatten();
        let page = file.unwrap_or_else(|| crate::browse::tree_link(&github, commit));
        crate::github_status::open_web(&page, cx);
    }

    /// "Find in file" and "Go to line…" from the palette or from the tree: the open file's
    /// field opens and takes the keyboard. Nothing happens while no file is open.
    pub(crate) fn open_file_bar(
        &mut self,
        bar: Bar,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.file.is_none() {
            return;
        }
        self.searching = false;
        self.viewer
            .update(cx, |viewer, cx| viewer.open_bar(bar, window, cx));
        self.sync_overview(cx);
        cx.notify();
    }

    /// "Go to file" (`T`): a dialog over the shown commit's files. They are listed once per
    /// commit, in the background; the dialog opens at once and fills when the list is in.
    pub(crate) fn go_to_file(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let (Some(repository), Some(commit)) = (self.repository(cx), self.commit) else {
            return;
        };
        let listing = match &self.files {
            Some((at, listing)) if *at == commit => listing.clone(),
            _ => {
                self.listings += 1;
                let listing: Listing = cx
                    .background_spawn(async move {
                        repository
                            .tree_files(commit, &Interrupt::new())
                            .map(|paths| Arc::new(Choices::new(paths)))
                            .map_err(|error| {
                                SharedString::from(format!("Couldn't list the files: {error}"))
                            })
                    })
                    .shared();
                self.files = Some((commit, listing.clone()));
                listing
            }
        };
        let screen = cx.weak_entity();
        Shell::open_dialog(window, cx, |window, cx| {
            CodePicker::new(
                PickKind::File,
                listing,
                move |picked, window, cx| {
                    let Picked::Listed(path) = picked else {
                        return;
                    };
                    screen
                        .update(cx, |screen, cx| {
                            screen.searching = false;
                            screen.reveal_in_tree(&path, false, cx);
                            screen.show_file(path, None, window, cx);
                            window.focus(&screen.viewer.focus_handle(cx), cx);
                        })
                        .ok();
                },
                window,
                cx,
            )
        });
    }

    /// The revision picker: `HEAD`, the branches (the checked-out one first, then local,
    /// then remote ones) and the tags; any other text is taken as a revision to resolve.
    /// Sorting and fuzzy-index preparation run off the UI thread so repositories with
    /// thousands of refs never stall a frame.
    pub(crate) fn pick_revision(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(snapshot) = self.active.snapshot(cx) else {
            return;
        };
        let branches = Arc::clone(&snapshot.branches);
        let tags = Arc::clone(&snapshot.tags);
        let listing: Listing = cx
            .background_spawn(async move {
                let mut names = Vec::with_capacity(1 + branches.len() + tags.len());
                names.push(BString::from("HEAD"));
                let mut sorted: Vec<_> = branches.iter().collect();
                sorted.sort_by_key(|branch| (!branch.is_head, branch.kind != BranchKind::Local));
                names.extend(sorted.into_iter().map(|branch| branch.name.clone()));
                names.extend(tags.iter().map(|tag| tag.name.clone()));
                Ok(Arc::new(Choices::new(names)))
            })
            .shared();
        let screen = cx.weak_entity();
        Shell::open_dialog(window, cx, |window, cx| {
            CodePicker::new(
                PickKind::Revision,
                listing,
                move |picked, window, cx| {
                    let rev = match picked {
                        Picked::Listed(name) => name.to_str_lossy().into_owned(),
                        Picked::Typed(text) => text,
                    };
                    screen
                        .update(cx, |screen, cx| {
                            if rev == "HEAD" {
                                screen.follow_head(window, cx);
                            } else {
                                let path = screen.file.clone().unwrap_or_default();
                                screen.show_revision(rev, path, None, window, cx);
                            }
                        })
                        .ok();
                },
                window,
                cx,
            )
        });
    }

    /// "Search code" (`/`): the search panel takes the content pane and the keyboard.
    pub(crate) fn search_code(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.commit.is_none() {
            return;
        }
        self.searching = true;
        self.sync_search(window, cx);
        let field = self.search.focus_handle(cx);
        window.focus(&field, cx);
        self.search.update(cx, |search, cx| {
            search.field().update(cx, lycoris_ui::TextInput::select_all);
        });
        self.sync_overview(cx);
        cx.notify();
    }

    /// Opens the code search with `text` as its query and runs it at once, for callers
    /// that hold a whole query. Before the revision is known the search waits for it.
    pub fn search_for(&mut self, text: &str, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.searching = true;
        self.sync_search(window, cx);
        self.search
            .update(cx, |search, cx| search.search_for(text, window, cx));
        let field = self.search.focus_handle(cx);
        window.focus(&field, cx);
        self.sync_overview(cx);
        cx.notify();
    }

    /// Points the search at the shown commit.
    fn sync_search(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let target = self.repository(cx).zip(self.commit);
        self.search
            .update(cx, |search, cx| search.set_target(target, window, cx));
    }

    /// Esc in the search: back to the file or the overview, results kept for the next `/`.
    fn close_search(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.searching = false;
        self.focus_handle.focus(window, cx);
        self.sync_overview(cx);
        cx.notify();
    }

    fn selected_row(&self) -> Option<(usize, &TreeRow)> {
        let path = self.selected.as_ref()?;
        let position = self.tree.position(path.as_bstr())?;
        Some((position, self.tree.rows().get(position)?))
    }

    fn select_position(&mut self, position: usize, cx: &mut Context<'_, Self>) {
        if let Some(row) = self.tree.rows().get(position) {
            self.selected = Some(row.path.clone());
            self.scroll
                .scroll_to_item(position, ScrollStrategy::Nearest);
            cx.notify();
        }
    }

    fn step(&mut self, forward: bool, cx: &mut Context<'_, Self>) {
        let count = self.tree.rows().len();
        if count == 0 {
            return;
        }
        let next = match (self.selected_row(), forward) {
            (None, _) => 0,
            (Some((position, _)), true) => (position + 1).min(count - 1),
            (Some((position, _)), false) => position.saturating_sub(1),
        };
        self.select_position(next, cx);
    }

    /// Opens or closes the folder at `path`.
    fn toggle_folder(&mut self, path: &BString, cx: &mut Context<'_, Self>) {
        if self.tree.is_open(path.as_bstr()) {
            self.tree.collapse(path.as_bstr());
        } else if self.tree.expand(path.as_bstr()) {
            self.read_level(path.clone(), cx);
        }
        cx.notify();
    }

    /// Right: opens the selected folder, or steps into it when it is open.
    fn expand_selected(&mut self, cx: &mut Context<'_, Self>) {
        let Some((position, row)) = self.selected_row() else {
            return;
        };
        if row.kind != TreeEntryKind::Directory {
            return;
        }
        if row.open {
            self.select_position(position + 1, cx);
        } else {
            let path = row.path.clone();
            self.toggle_folder(&path, cx);
        }
    }

    /// Left: closes the selected folder, or moves to the folder the selection lies in.
    fn collapse_selected(&mut self, cx: &mut Context<'_, Self>) {
        let Some((_, row)) = self.selected_row() else {
            return;
        };
        if row.kind == TreeEntryKind::Directory && row.open {
            let path = row.path.clone();
            self.toggle_folder(&path, cx);
            return;
        }
        let parent = TreeModel::parent(row.path.as_bstr()).to_owned();
        if let Some(position) = self.tree.position(parent.as_bstr()) {
            self.select_position(position, cx);
        }
    }

    /// Enter: opens the selected file, or opens and closes the selected folder.
    fn open_selected(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some((_, row)) = self.selected_row() else {
            return;
        };
        let (path, kind) = (row.path.clone(), row.kind);
        self.activate(path, kind, window, cx);
    }

    /// A row was chosen (Enter or a click).
    fn activate(
        &mut self,
        path: BString,
        kind: TreeEntryKind,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.selected = Some(path.clone());
        match kind {
            TreeEntryKind::Directory => self.toggle_folder(&path, cx),
            // A submodule's files live in another repository.
            TreeEntryKind::Submodule => {
                notices::post(
                    NewNotice::info(format!(
                        "{path} is a submodule; add it as a repository to browse it"
                    )),
                    cx,
                );
            }
            TreeEntryKind::File | TreeEntryKind::Executable | TreeEntryKind::Symlink => {
                self.show_file(path, None, window, cx);
                window.focus(&self.viewer.focus_handle(cx), cx);
            }
        }
        cx.notify();
    }

    /// The label of the shown revision: the branch `HEAD` is on, a named revision, or a
    /// short commit id.
    pub fn revision_label(&self, cx: &App) -> SharedString {
        match &self.revision {
            Revision::Named(name) => name.clone(),
            Revision::Head => {
                let branch = self.active.snapshot(cx).and_then(|snapshot| {
                    snapshot
                        .head
                        .branch_name()
                        .map(|name| name.to_str_lossy().into_owned())
                });
                match (branch, self.commit) {
                    (Some(branch), _) => branch.into(),
                    (None, Some(commit)) => commit.short(SHORT_ID).into(),
                    (None, None) => "HEAD".into(),
                }
            }
        }
    }

    /// The toolbar: the revision (a button that opens the picker), the breadcrumb of the
    /// open path, "Go to file" and "Search code".
    fn toolbar(&self, window: &Window, cx: &mut Context<'_, Self>) -> AnyElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let name: SharedString = self
            .active
            .model(cx)
            .map_or_default(|model| model.read(cx).name().clone());
        let shown = self.file.clone().or_else(|| {
            self.selected_row()
                .filter(|(_, row)| row.kind == TreeEntryKind::Directory)
                .map(|(_, row)| row.path.clone())
        });
        let mut crumbs: Vec<AnyElement> = vec![
            Button::new("code-crumb-root", name)
                .ghost()
                .size(ButtonSize::Sm)
                .on_click(cx.listener(|this, _, _, cx| this.close_file(cx)))
                .into_any_element(),
        ];
        if let Some(path) = &shown {
            let mut prefix = BString::default();
            let segments: Vec<&[u8]> = path.split(|&byte| byte == b'/').collect();
            let last = segments.len().saturating_sub(1);
            for (index, segment) in segments.into_iter().enumerate() {
                if !prefix.is_empty() {
                    prefix.push(b'/');
                }
                prefix.extend_from_slice(segment);
                crumbs.push(
                    div()
                        .flex_none()
                        .text_color(colors.text_tertiary)
                        .child("/")
                        .into_any_element(),
                );
                let label = segment.to_str_lossy().into_owned();
                if index == last {
                    // Where the screen is: text, not a button.
                    crumbs.push(
                        div()
                            .debug_selector(|| "code-crumb-current".into())
                            .min_w_0()
                            .truncate()
                            // As far from its slash as the folders' buttons are from theirs.
                            .px_2()
                            .type_style(typography.md_medium())
                            .text_color(colors.text_primary)
                            .child(label)
                            .into_any_element(),
                    );
                } else {
                    let dir = prefix.clone();
                    crumbs.push(
                        Button::new(("code-crumb", index), label)
                            .ghost()
                            .size(ButtonSize::Sm)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.reveal_in_tree(&dir, true, cx);
                            }))
                            .into_any_element(),
                    );
                }
            }
        }
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .h(theme.panel_header_height())
            .px_3()
            .border_b(metrics::HAIRLINE)
            .border_color(colors.border_subtle)
            .child(
                div()
                    .id("code-revision")
                    .debug_selector(|| "code-revision".into())
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_1()
                    .px_2()
                    .h(metrics::CHIP_HEIGHT)
                    .rounded(metrics::RADIUS_SM)
                    .bg(colors.chip_fill)
                    .hover(move |style| style.bg(colors.hover_panel))
                    .font_family(typography.code_family.clone())
                    .type_style(typography.code_sm())
                    .text_color(colors.text_secondary)
                    .on_click(cx.listener(|this, _, window, cx| this.pick_revision(window, cx)))
                    .child(
                        Icon::new(match self.revision {
                            Revision::Head => IconName::GitBranch,
                            Revision::Named(_) => IconName::GitCommit,
                        })
                        .size(metrics::ICON_XS)
                        .color(colors.text_tertiary),
                    )
                    .child(self.revision_label(cx))
                    .child(
                        Icon::new(IconName::ChevronDown)
                            .size(metrics::ICON_XS)
                            .color(colors.text_tertiary),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .overflow_hidden()
                    .type_style(typography.md())
                    .children(crumbs),
            )
            .child(
                Button::new("code-go-to-file", "Go to file")
                    .ghost()
                    .size(ButtonSize::Sm)
                    .tooltip(
                        "Go to file",
                        shortcut_text(&GoToFile, &self.focus_handle, window, cx),
                    )
                    .on_click(cx.listener(|this, _, window, cx| this.go_to_file(window, cx))),
            )
            .child(
                IconButton::new("code-search", IconName::Search)
                    .size(IconButtonSize::Sm)
                    .toggled(self.searching)
                    .tooltip(
                        "Search code",
                        shortcut_text(&SearchCode, &self.focus_handle, window, cx),
                    )
                    .on_click(cx.listener(|this, _, window, cx| this.search_code(window, cx))),
            )
            .into_any_element()
    }

    /// The rows of `range`, drawn.
    fn rows(
        &self,
        range: Range<usize>,
        window: &Window,
        cx: &mut Context<'_, Self>,
    ) -> Vec<AnyElement> {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let focused = self.focus_handle.contains_focused(window, cx);
        let row_height = theme.list_row_height();
        let padding = theme.row_padding();
        self.tree
            .rows()
            .get(range.clone())
            .unwrap_or_default()
            .iter()
            .zip(range)
            .map(|(row, position)| {
                let selected = self.selected.as_ref() == Some(&row.path);
                let open_file = self.file.as_ref() == Some(&row.path);
                let fill = match (selected, focused) {
                    (true, true) => Some(colors.accent_subtle),
                    (true, false) => Some(colors.sel_panel),
                    (false, _) if open_file => Some(colors.sel_panel),
                    (false, _) => None,
                };
                let directory = row.kind == TreeEntryKind::Directory;
                let chevron = directory.then(|| {
                    Icon::new(if row.open {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    })
                    .size(metrics::ICON_XS)
                    .color(colors.text_tertiary)
                });
                let icon = match (row.kind, row.open) {
                    (TreeEntryKind::Directory, true) => IconName::FolderOpen,
                    (TreeEntryKind::Directory, false) => IconName::Folder,
                    (TreeEntryKind::Submodule, _) => IconName::Package,
                    (TreeEntryKind::Symlink, _) => IconName::Link,
                    (TreeEntryKind::File | TreeEntryKind::Executable, _) => IconName::File,
                };
                let (path, kind) = (row.path.clone(), row.kind);
                // `depth` steps of indent; the chevron's column is kept for files so names
                // line up with their folder's.
                let indent = metrics::TREE_INDENT * row.depth;
                div()
                    .id(("code-tree-row", position))
                    .debug_selector(move || format!("code-tree-row-{position}"))
                    .flex()
                    .flex_none()
                    // The whole row: the fill and the click target span the pane, and a
                    // long name has an edge to truncate at.
                    .w_full()
                    .items_center()
                    .gap_1()
                    .h(row_height)
                    .pl(padding + indent)
                    .pr(padding)
                    .rounded(metrics::RADIUS_MD)
                    .when_some(fill, gpui::Styled::bg)
                    .when(fill.is_none(), |row| {
                        row.hover(move |style| style.bg(colors.hover_panel))
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.focus_handle.focus(window, cx);
                        this.activate(path.clone(), kind, window, cx);
                    }))
                    .child(div().flex_none().w(metrics::ICON_XS).children(chevron))
                    .child(
                        Icon::new(icon)
                            .size(metrics::ICON_SM)
                            .color(colors.text_tertiary),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .type_style(typography.md())
                            .text_color(colors.text_primary)
                            .child(row.name.to_str_lossy().into_owned()),
                    )
                    .into_any_element()
            })
            .collect()
    }

    fn tree_pane(&self, cx: &mut Context<'_, Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let count = self.tree.rows().len();
        let note = self
            .tree
            .root_failure()
            .map(|reason| format!("Couldn't read the files: {reason}"));
        div()
            .id("code-tree")
            .key_context(TREE_CONTEXT)
            .track_focus(&self.focus_handle)
            .relative()
            .flex_none()
            .w(self.tree_width)
            .h_full()
            .bg(colors.bg_panel)
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| this.step(true, cx)))
            .on_action(cx.listener(|this, _: &SelectPrevious, _, cx| this.step(false, cx)))
            .on_action(cx.listener(|this, _: &Expand, _, cx| this.expand_selected(cx)))
            .on_action(cx.listener(|this, _: &Collapse, _, cx| this.collapse_selected(cx)))
            .on_action(cx.listener(|this, _: &Open, window, cx| this.open_selected(window, cx)))
            .child(
                uniform_list(
                    "code-tree-rows",
                    count,
                    cx.processor(|this, range: Range<usize>, window, cx| {
                        this.rows(range, window, cx)
                    }),
                )
                .track_scroll(&self.scroll)
                .size_full()
                .p_2(),
            )
            .child(ScrollbarOverlay::new(
                "code-tree-scrollbar",
                self.scroll.0.borrow().base_handle.clone(),
            ))
            .children(note.map(|note| {
                div()
                    .debug_selector(|| "code-tree-note".into())
                    .absolute()
                    .inset_0()
                    .p_4()
                    .type_style(cx.theme().typography.sm())
                    .text_color(colors.text_secondary)
                    .child(note)
            }))
            .into_any_element()
    }

    fn content_pane(&self, cx: &mut Context<'_, Self>) -> AnyElement {
        let colors = cx.theme().colors;
        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .bg(colors.bg_panel)
            .map(|pane| {
                if self.searching {
                    pane.child(self.search.clone())
                } else if self.file.is_some() {
                    pane.child(self.viewer.clone())
                } else {
                    pane.child(self.overview.clone())
                }
            })
            .into_any_element()
    }
}

impl Focusable for CodeScreen {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for CodeScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        // Drawn means shown (the observer of the shell tells when it is hidden again).
        if !self.shown {
            let entity = cx.entity();
            cx.defer(move |cx| entity.update(cx, |screen, cx| screen.set_shown(true, cx)));
        }
        let content = if self.commit.is_none() {
            Placeholder::new(
                "code-empty",
                EmptyState::new("No commits yet")
                    .description("The files of this repository show here after its first commit."),
            )
            .track_focus(&self.focus_handle)
            .into_any_element()
        } else {
            let screen = cx.weak_entity();
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .child(self.toolbar(window, cx))
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .min_h_0()
                        .child(self.tree_pane(cx))
                        .child(self.splitter().on_resize(move |width, _, cx| {
                            screen
                                .update(cx, |screen, cx| screen.set_tree_width(width, cx))
                                .ok();
                        }))
                        .child(self.content_pane(cx)),
                )
                .into_any_element()
        };
        div()
            .id("code")
            .key_context(CONTEXT)
            .size_full()
            .flex()
            .flex_col()
            .on_action(cx.listener(|this, _: &Back, window, cx| {
                this.focus_handle.focus(window, cx);
            }))
            .on_action(cx.listener(|this, _: &PickRevision, window, cx| {
                this.pick_revision(window, cx);
            }))
            // Handled here, not in the viewer: it works wherever the keyboard is in the
            // screen (the tree, a rendered README that takes no focus).
            .on_action(cx.listener(|this, _: &TogglePreview, window, cx| {
                this.viewer
                    .update(cx, |viewer, cx| viewer.toggle_preview(window, cx));
            }))
            .on_action(cx.listener(|this, _: &OpenOnGitHub, _, cx| this.open_on_github(cx)))
            // The file's own keys reach the viewer first; these serve the palette and the
            // keyboard in the tree, and exist only while a file is open (so the palette
            // offers them only then).
            .when(self.file.is_some(), |screen| {
                screen
                    .on_action(cx.listener(|this, _: &Find, window, cx| {
                        this.open_file_bar(Bar::Find, window, cx);
                    }))
                    .on_action(cx.listener(|this, _: &GoToLine, window, cx| {
                        this.open_file_bar(Bar::GoToLine, window, cx);
                    }))
            })
            // F5 refreshes the repository as everywhere; here it also asks GitHub for the
            // About facts again.
            .on_action(cx.listener(|this, _: &Refresh, _, cx| {
                this.refresh_github(cx);
                cx.propagate();
            }))
            .child(RepositoryGate::new(content).keep_focus(&self.focus_handle))
    }
}
