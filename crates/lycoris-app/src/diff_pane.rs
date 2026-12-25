//! [`DiffPane`]: one file's diff with its header, find field and view options, shared by
//! every screen that shows a diff: Changes (the working tree, the index and conflicted
//! files), a commit in History, a stash, a pull request's preview.
//!
//! The pane wraps `lycoris_ui::DiffView` and adds what needs the application:
//!
//! - **Loading.** [`DiffPane::show`] names a [`DiffFile`] (a [`DiffSource`] and a path); the
//!   pane asks the repository model for that file's diff (cached per snapshot generation,
//!   read off the UI thread; a commit's or a stash's file alone, never its whole patch) and
//!   hands the file's entry to the view. Showing the same file again after
//!   a refresh keeps the view untouched when its diff did not change, so a selection in
//!   progress survives unrelated status changes. Showing another file leaves the last one's
//!   diff up until the new one is read, unless that takes longer than
//!   [`motion::LOADING_DELAY`]. [`DiffPane::show_diff`] shows a diff the
//!   caller already holds (a pull request's patch).
//! - **Header**: the path and `+N −N` from the view, an optional screen toolbar
//!   ([`DiffPane::set_toolbar`]), the Unified/Split control and the more menu (hide
//!   whitespace, wrap lines, show full file, ligatures in diffs, copy patch, copy path),
//!   which Shift+F10 also opens while the diff has the focus.
//! - **Context menu** (`context_menu`): a right click on a line or a hunk header opens a
//!   menu at the pointer with what that line can do: copy, the host's staging and discarding
//!   entries ([`DiffPane::set_context_entries`]), a review comment, and the "at this line"
//!   entries. A narrow pane
//!   moves the Unified/Split control into the menu (`DIFF_TOOLBAR_COMPACT_WIDTH`), and a
//!   narrower one shows the file name alone, without its directory and the counts
//!   (`DIFF_HEADER_NARROW_WIDTH`).
//! - **Options** come from the `diff.*` and `appearance.ligatures_in_diffs` settings and
//!   apply live; the toggles save through the settings model, so every pane follows.
//! - **Find** (`Ctrl+F`): a field under the header with the match count; Enter and F3 move
//!   to the next match, Esc closes it and returns to the diff.
//! - **Context expansion**: the view's expand buttons are answered with lines of the file's
//!   new side (`Repository::read_file` from the working tree, the index or the commit),
//!   read in the background as soon as an expandable diff loads (and again when it
//!   changes). Its line count tells the view where the file ends, so a last hunk that
//!   reaches the end has no expand row below it.
//! - **Line selection** is the host's: it sets a mode with [`DiffPane::set_line_selection`]
//!   and reacts to the view's events. While whitespace is hidden the diff cannot build
//!   patches (`--ignore-all-space` output does not apply), so the pane turns selection off
//!   and [`DiffPane::allows_patches`] says so.
//! - **Files**: `Ctrl+Alt+↓/↑` emit [`DiffPaneEvent::NextFile`] /
//!   [`DiffPaneEvent::PreviousFile`]; the host owns the file list and shows the next one.
//! - **Media** ([`media`]): a binary file's change draws as images (2-up, swipe, onion skin),
//!   a video card or "Binary file not shown" with sizes instead of the placeholder, and an
//!   SVG draws as an image with its source a header toggle away ("Image" / "Code"). The
//!   sides come from the clone (the working tree, the index, `HEAD`, the commits of the diff)
//!   or, for a pull request's patch, from GitHub ([`DiffPane::show_pull_diff`]).
//!
//! # Threading
//!
//! Diffs come from `RepositoryModel::diff` and context lines from a background task; both
//! tasks live in fields, so showing another file cancels the previous load (latest wins).

mod actions;
mod context;
mod context_menu;
// Copy selection as patch, restore this version, the diff tool, copy link.
mod extras;
mod links;
mod media;

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use bstr::{BString, ByteSlice as _};
use gpui::{
    AnyElement, AnyView, App, AppContext as _, Bounds, ClipboardItem, Context, Entity,
    EventEmitter, FocusHandle, Focusable, InteractiveElement as _, IntoElement, ParentElement as _,
    Pixels, Render, SharedString, StatefulInteractiveElement as _, StyleRefinement, Styled as _,
    Subscription, Task, WeakEntity, Window, canvas, div, prelude::FluentBuilder as _,
};
use lycoris_assets::IconName;
use lycoris_diff::{Content, FileDiff, FileStatus, LineSelection, PatchMode, selection_patch};
use lycoris_git::{DiffRequest, DiffTarget, FileSource, Oid, Whitespace};
use lycoris_state::{ReadError, RepositoryModel, SettingsModel};
use lycoris_store::{DiffSettings, DiffView as DiffLayoutSetting, Settings};
use lycoris_theme::{ActiveTheme as _, metrics, motion};
use lycoris_ui::{
    Button, ButtonSize, DiffLayout, DiffView, DiffViewEvent, IconButton, IconButtonSize,
    LineSelectionMode, Menu, MenuEntry, PopoverAnchor, PopoverPlacement, Segmented, StyledExt as _,
    Surface, TextInput, TextInputEvent, popover_at,
};

pub(crate) use actions::{Find, NextFile, PreviousFile, ToggleLayout, ToggleWrap};
pub use context_menu::DiffContext;
pub(crate) use extras::{COPY_PATH, COPY_RELATIVE_PATH};
pub(crate) use links::file_url;
use media::GitVersion;
pub use media::{CompareMode, DrawnBox, MediaKind, MediaLoads, MediaView, media_loads};

use crate::{
    AppState,
    commands::{Availability, Category, Command, CommandRegistry},
    keymap,
};

/// Context lines requested for "Show full file": more than any file has, so git prints each
/// changed file whole. Below `i32::MAX`, which git's option parser accepts.
const FULL_FILE_CONTEXT: u32 = 1_000_000_000;

/// The warning above a diff or a file whose text holds bidirectional formatting characters
/// (`lycoris_git::has_bidi_controls`), in github.com's words: such text can make code read
/// differently from how a compiler reads it ("Trojan Source").
pub(crate) const BIDI_WARNING: &str = "This file contains bidirectional Unicode text that may \
    be interpreted or compiled differently than what appears below";

/// Whether a diff holds bidirectional formatting characters, which [`BIDI_WARNING`] announces.
#[derive(Clone, Copy, PartialEq, Eq)]
enum BidiText {
    Absent,
    Present,
}

impl BidiText {
    /// Looks at every line of `diff`, on either side, in one pass over its bytes; run once per
    /// diff put into the view.
    fn of(diff: &FileDiff) -> BidiText {
        let present = match &diff.content {
            Content::Text(hunks) => hunks
                .iter()
                .flat_map(|hunk| &hunk.lines)
                .any(|line| lycoris_git::has_bidi_controls(&line.text)),
            _ => false,
        };
        if present {
            BidiText::Present
        } else {
            BidiText::Absent
        }
    }
}

/// Registers the pane's palette commands; each runs in the diff that has focus.
pub(crate) fn init(cx: &mut App) {
    for command in [
        Command::new(Find, "Find in diff", Category::View).synonyms(&["search diff"]),
        Command::new(ToggleWrap, "Toggle line wrapping in diffs", Category::View)
            .synonyms(&["wrap lines", "soft wrap"]),
        Command::new(ToggleLayout, "Toggle unified or split diff", Category::View).synonyms(&[
            "side by side",
            "split view",
            "unified view",
        ]),
        Command::new(NextFile, "Next file", Category::View).synonyms(&["next diff"]),
        Command::new(PreviousFile, "Previous file", Category::View).synonyms(&["previous diff"]),
    ] {
        CommandRegistry::register(command.available(Availability::InFocus), cx);
    }
}

/// Which diff a pane reads.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum DiffSource {
    /// Index → working tree: unstaged changes.
    Unstaged,
    /// `HEAD` → index: staged changes.
    Staged,
    /// An untracked file, shown as wholly added.
    Untracked(BString),
    /// An unmerged file: the working-tree file with its conflict markers against git's
    /// "ours" side, so each conflict block reads as added lines (`DiffTarget::Conflict`).
    /// Read-only: an unmerged file is resolved as a whole, never staged line by line.
    Conflict(BString),
    /// A commit against its first parent (a root commit against the empty tree).
    Commit(Oid),
    /// One commit against another.
    Range {
        /// The old side.
        from: Oid,
        /// The new side.
        to: Oid,
    },
    /// A stash entry: its working-tree commit against its first parent, the commit it was
    /// made on.
    Stash(Oid),
    /// A stash entry's untracked files (its third parent), each shown as wholly added.
    StashUntracked(Oid),
}

impl DiffSource {
    /// The commit or the stash entry this shows a change of.
    fn entry(&self) -> Option<Oid> {
        match self {
            Self::Commit(oid) | Self::Stash(oid) | Self::StashUntracked(oid) => Some(*oid),
            Self::Unstaged
            | Self::Staged
            | Self::Untracked(_)
            | Self::Conflict(_)
            | Self::Range { .. } => None,
        }
    }

    /// The engine's diff target for this source.
    pub fn target(&self) -> DiffTarget {
        match self {
            Self::Unstaged => DiffTarget::Unstaged,
            Self::Staged => DiffTarget::Staged,
            Self::Untracked(path) => DiffTarget::Untracked { path: path.clone() },
            Self::Conflict(path) => DiffTarget::Conflict { path: path.clone() },
            Self::Commit(oid) | Self::Stash(oid) => DiffTarget::Commit(*oid),
            Self::StashUntracked(oid) => DiffTarget::StashUntracked(*oid),
            Self::Range { from, to } => DiffTarget::Range {
                from: *from,
                to: *to,
            },
        }
    }

    /// Where the lines of the new side live, for context expansion. `None` for untracked
    /// files, which the diff already shows whole.
    pub fn new_side(&self) -> Option<FileSource> {
        match self {
            Self::Unstaged | Self::Conflict(_) => Some(FileSource::Worktree),
            Self::Staged => Some(FileSource::Index),
            Self::Untracked(_) | Self::StashUntracked(_) => None,
            Self::Commit(oid) | Self::Stash(oid) | Self::Range { to: oid, .. } => {
                Some(FileSource::Commit(*oid))
            }
        }
    }

    /// Whether the source is the working tree or the index, whose diffs can be staged,
    /// unstaged and discarded from.
    pub fn is_local(&self) -> bool {
        matches!(self, Self::Unstaged | Self::Staged | Self::Untracked(_))
    }

    /// Whether the new side is the working tree or the index, where a file the diff deletes
    /// is gone.
    fn is_working_copy(&self) -> bool {
        self.is_local() || matches!(self, Self::Conflict(_))
    }

    /// Whether the pane reads the source's whole diff and picks its file from it, rather than
    /// asking for the file's paths alone. Only two sources do, both small or already read
    /// whole by the screen that lists them: a comparison between two commits (whose file
    /// list names no old path, so a rename needs the whole diff to pair its sides) and a
    /// stash's untracked files. A commit or a stash asks for its one file: its listing comes
    /// from a tree diff without patches, and a commit touching thousands of files must never
    /// build all their patches to show one.
    fn requests_whole_diff(&self) -> bool {
        matches!(self, Self::Range { .. } | Self::StashUntracked(_))
    }
}

/// The file a pane shows.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct DiffFile {
    /// The diff it comes from.
    pub source: DiffSource,
    /// Its path relative to the working directory (the new path of a rename).
    pub path: BString,
    /// The old path of a staged rename or copy: the request names both, so git pairs them.
    pub old_path: Option<BString>,
    /// Ask for this file's paths alone even from a range ([`DiffFile::by_paths`]).
    by_paths: bool,
}

impl DiffFile {
    /// `path` in `source`, not renamed.
    pub fn new(source: DiffSource, path: impl Into<BString>) -> DiffFile {
        DiffFile {
            source,
            path: path.into(),
            old_path: None,
            by_paths: false,
        }
    }

    /// Reads this file alone even when its source is a range, whose whole diff the pane would
    /// otherwise read: for a list that names a rename's old path (`git diff --name-status`,
    /// as the pull request Files tab reads it), so a range of thousands of files never builds
    /// all their patches to show one.
    #[must_use]
    pub fn by_paths(mut self) -> DiffFile {
        self.by_paths = true;
        self
    }

    /// The request that reads this file with the given options.
    fn request(&self, settings: &DiffSettings, full_file: bool) -> DiffRequest {
        let mut request = DiffRequest::new(self.source.target());
        if self.by_paths || !self.source.requests_whole_diff() {
            request = request.paths(self.old_path.iter().chain([&self.path]).cloned());
        }
        if full_file {
            request.context_lines = FULL_FILE_CONTEXT;
        }
        if settings.hide_whitespace {
            request.whitespace = Whitespace::IgnoreAll;
        }
        request
    }
}

/// Where a pull request's binary files are on GitHub, for a patch shown without the clone
/// ([`DiffPane::show_pull_diff`]): the old side at the base commit, the new at the head.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullMedia {
    /// The pull request's base repository.
    pub repo: lycoris_git::RemoteRepo,
    /// The base commit GitHub compares the head with (`baseRefOid`).
    pub base: String,
    /// The head commit.
    pub head: String,
}

/// What a pane tells its host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffPaneEvent {
    /// The shown file's diff arrived and is in the view (or the file has no diff any more).
    Loaded,
    /// The user asked for the next file of the host's list.
    NextFile,
    /// The user asked for the previous file of the host's list.
    PreviousFile,
}

/// Where the shown file's diff is.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Load {
    /// Nothing asked for.
    Idle,
    /// Being read; the view keeps what it showed before.
    Loading,
    /// In the view.
    Loaded,
    /// The source has no change for this path (it was staged or discarded meanwhile).
    NoChanges,
    /// The read failed.
    Failed(SharedString),
}

/// The new side of the shown file, split into lines, for context expansion.
struct NewSide {
    file: DiffFile,
    lines: Arc<Vec<SharedString>>,
}

/// One file's diff with header, find and options. See the module docs.
pub struct DiffPane {
    view: Entity<DiffView>,
    find: Entity<TextInput>,
    find_open: bool,
    menu: Option<Entity<Menu>>,
    toolbar: Option<AnyView>,
    model: Option<WeakEntity<RepositoryModel>>,
    file: Option<DiffFile>,
    /// The file whose diff was last put into the view: the one shown before while `file` is
    /// read.
    viewed: Option<DiffFile>,
    load: Load,
    load_task: Option<Task<()>>,
    /// Takes another file's diff away once the shown one has been read for a while.
    outstayed_task: Option<Task<()>>,
    /// The mode the host asked for; applied while the diff can build patches.
    selection_mode: Option<LineSelectionMode>,
    full_file: bool,
    /// The pane's width when last laid out, so a narrow pane can move its layout control
    /// into the more menu ([`metrics::DIFF_TOOLBAR_COMPACT_WIDTH`]).
    width: Rc<Cell<Pixels>>,
    /// The settings last applied, to tell which change needs a reload.
    applied: DiffSettings,
    new_side: Option<NewSide>,
    /// Expansion requests waiting for the new side to be read.
    pending_context: Vec<lycoris_ui::ContextRequest>,
    /// A [`DiffPane::go_to_line`] asked for while the diff was being read.
    pending_line: Option<u32>,
    new_side_task: Option<Task<()>>,
    /// Draws a binary file's change (module docs, "Media").
    media: Entity<MediaView>,
    /// Where a pull request's patch has its binary files on GitHub.
    pull_media: Option<PullMedia>,
    /// The user asked for an SVG's source rather than its picture.
    svg_source: bool,
    /// The latest restore or diff tool Job started from the menu.
    extra_job: Option<Task<()>>,
    /// Whether the diff in the view holds bidirectional formatting characters; found once,
    /// when the diff is put into the view.
    bidi: BidiText,
    /// The host's action for "Comment on lines …" at the top of the menu, whose key
    /// the entry shows; `None` offers no such entry.
    comment_lines: Option<Box<dyn gpui::Action>>,
    /// The context menu a right click opened, and the pointer's position then (see
    /// `context_menu`).
    context_menu: Option<(gpui::Point<Pixels>, Entity<Menu>)>,
    /// The host's entries for the context menu.
    context_entries: Option<context_menu::ContextEntries>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<DiffPaneEvent> for DiffPane {}

impl std::fmt::Debug for DiffPane {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DiffPane")
            .field("file", &self.file)
            .field("load", &self.load)
            .field("find_open", &self.find_open)
            .finish_non_exhaustive()
    }
}

impl Focusable for DiffPane {
    /// The diff view's handle: focusing the pane puts the keyboard in the diff.
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.view.focus_handle(cx)
    }
}

impl DiffPane {
    /// An empty pane following the diff settings.
    pub fn new(window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let view = cx.new(DiffView::new);
        let find = cx.new(|cx| {
            TextInput::new(window, cx)
                .placeholder("Find in diff")
                .search()
        });
        let settings = AppState::global(cx).settings.clone();
        let subscriptions = vec![
            cx.subscribe_in(&view, window, Self::on_view_event),
            cx.subscribe_in(&find, window, Self::on_find_event),
            cx.observe(&settings, |pane, _, cx| pane.apply_settings(cx)),
        ];
        let mut pane = Self {
            view,
            find,
            find_open: false,
            menu: None,
            toolbar: None,
            model: None,
            file: None,
            viewed: None,
            load: Load::Idle,
            load_task: None,
            outstayed_task: None,
            selection_mode: None,
            full_file: false,
            width: Rc::new(Cell::new(Pixels::MAX)),
            applied: settings.read(cx).settings().diff.clone(),
            new_side: None,
            pending_context: Vec::new(),
            pending_line: None,
            new_side_task: None,
            media: cx.new(MediaView::new),
            pull_media: None,
            svg_source: false,
            extra_job: None,
            bidi: BidiText::Absent,
            comment_lines: None,
            context_menu: None,
            context_entries: None,
            _subscriptions: subscriptions,
        };
        pane.apply_view_options(cx);
        pane
    }

    /// The diff view, for the host's selection and staging events.
    pub fn view(&self) -> &Entity<DiffView> {
        &self.view
    }

    /// The file the pane shows or is loading, if any.
    pub fn file(&self) -> Option<&DiffFile> {
        self.file.as_ref()
    }

    /// The diff in the view, if one is loaded.
    pub fn diff(&self, cx: &App) -> Option<Arc<FileDiff>> {
        self.view.read(cx).file().cloned()
    }

    /// The diff in the view when it is the finished read of the shown file: what patches
    /// (staging, unstaging, discarding lines) are built from. `None` while a read is in
    /// flight, because the view then still shows the previous file, or this file as it was
    /// before the last write; a patch made from that would apply to the wrong side or to
    /// content that has moved on.
    pub fn current_diff(&self, cx: &App) -> Option<Arc<FileDiff>> {
        if self.load == Load::Loaded {
            self.diff(cx)
        } else {
            None
        }
    }

    /// Whether the pane warns that the diff in the view holds bidirectional formatting
    /// characters (the `diff-bidi-warning` banner).
    pub fn warns_of_bidi(&self, cx: &App) -> bool {
        self.bidi == BidiText::Present && self.view.read(cx).file().is_some()
    }

    /// Whether the shown file's diff is being read.
    pub fn is_loading(&self) -> bool {
        self.load == Load::Loading
    }

    /// Whether the diff in the view can build patches for staging and discarding: not while
    /// whitespace is hidden.
    pub fn allows_patches(&self) -> bool {
        !self.applied.hide_whitespace
    }

    /// Shows `file` from `model`'s repository, reading its diff in the background. Showing
    /// the file already shown reads it again (a refresh may have changed it) and replaces the
    /// view's content only when the diff differs.
    pub fn show(
        &mut self,
        model: &Entity<RepositoryModel>,
        file: DiffFile,
        cx: &mut Context<'_, Self>,
    ) {
        if self.file.as_ref() != Some(&file) {
            self.new_side = None;
            self.pending_context.clear();
            self.pending_line = None;
            self.new_side_task = None;
            // One wait for all the files stepped through, however many there are.
            if self.outstayed_task.is_none() {
                self.outstayed_task = Some(cx.spawn(async move |pane, cx| {
                    cx.background_executor().timer(motion::LOADING_DELAY).await;
                    pane.update(cx, |pane, cx| {
                        pane.outstayed_task = None;
                        if pane.load == Load::Loading {
                            pane.view.update(cx, |view, cx| {
                                view.set_media(None, cx);
                                view.clear(cx);
                            });
                        }
                    })
                    .ok();
                }));
            }
        }
        self.model = Some(model.downgrade());
        self.file = Some(file);
        self.reload(cx);
    }

    /// Shows a diff the caller already holds, such as a pull request's patch. Context
    /// expansion is off: there is no repository to read the file from.
    pub fn show_diff(&mut self, diff: Arc<FileDiff>, cx: &mut Context<'_, Self>) {
        self.show_held(diff, None, cx);
    }

    /// Shows a pull request's patch, as [`DiffPane::show_diff`] does, reading its binary
    /// files' sides from GitHub (`media`) when the clone does not show the pull request.
    pub fn show_pull_diff(
        &mut self,
        diff: Arc<FileDiff>,
        media: Option<PullMedia>,
        cx: &mut Context<'_, Self>,
    ) {
        self.show_held(diff, media, cx);
    }

    /// The media view of the shown binary file, if one is drawn.
    pub fn media(&self, cx: &App) -> Option<&Entity<MediaView>> {
        self.view.read(cx).has_media().then_some(&self.media)
    }

    /// The pane's media view, drawn or not: its compare mode lasts from file to file.
    pub fn media_view(&self) -> &Entity<MediaView> {
        &self.media
    }

    /// Shows an SVG's source (`true`) or its picture (`false`, the default).
    pub fn set_svg_source(&mut self, source: bool, cx: &mut Context<'_, Self>) {
        if self.svg_source != source {
            self.svg_source = source;
            if let Some(diff) = self.diff(cx) {
                self.update_media(&diff, cx);
            }
            cx.notify();
        }
    }

    fn show_held(
        &mut self,
        diff: Arc<FileDiff>,
        pull_media: Option<PullMedia>,
        cx: &mut Context<'_, Self>,
    ) {
        self.pull_media = pull_media;
        self.model = None;
        self.file = None;
        self.viewed = None;
        self.new_side = None;
        self.pending_context.clear();
        self.load_task = None;
        self.load = Load::Loaded;
        self.update_media(&diff, cx);
        self.bidi = BidiText::of(&diff);
        self.view.update(cx, |view, cx| {
            view.set_file(diff, cx);
            view.set_context_expansion(false, cx);
        });
        cx.emit(DiffPaneEvent::Loaded);
        cx.notify();
    }

    /// Shows nothing.
    pub fn clear(&mut self, cx: &mut Context<'_, Self>) {
        self.pull_media = None;
        self.view.update(cx, |view, cx| view.set_media(None, cx));
        self.model = None;
        self.file = None;
        self.new_side = None;
        self.pending_context.clear();
        self.load_task = None;
        self.outstayed_task = None;
        self.load = Load::Idle;
        self.view.update(cx, DiffView::clear);
        cx.notify();
    }

    /// Offers line selection with `mode`, or makes the diff read-only with `None`. The mode
    /// is held back while whitespace is hidden.
    pub fn set_line_selection(
        &mut self,
        mode: Option<LineSelectionMode>,
        cx: &mut Context<'_, Self>,
    ) {
        if self.selection_mode == mode {
            return;
        }
        self.selection_mode = mode;
        self.apply_selection_mode(cx);
    }

    /// Whether line selection is on (the host asked for it and the diff allows patches).
    pub fn line_selection_enabled(&self) -> bool {
        self.selection_mode.is_some() && self.allows_patches()
    }

    /// Offers "Comment on line N" / "Comment on lines N–M" (the line cursor's line or the
    /// range picked) at the top of the menu, showing `action`'s key; choosing it picks those
    /// lines (`DiffViewEvent::LinesSelected`), which the host answers with its composer.
    pub fn set_comment_lines(&mut self, action: Option<Box<dyn gpui::Action>>) {
        self.comment_lines = action;
    }

    /// The menu's "Comment on lines …" entry, when the host offers it.
    fn comment_entry(&self, window: &Window, cx: &App) -> Option<MenuEntry> {
        let action = self.comment_lines.as_ref()?;
        let view = self.view.read(cx);
        let lines = view.cursor_lines();
        let label = match lines {
            Some((start, end)) if start != end => {
                format!("Comment on lines {}\u{2013}{}", start.line, end.line)
            }
            Some((_, end)) => format!("Comment on line {}", end.line),
            None => "Comment on line".to_owned(),
        };
        let shortcut = shortcut_text(action.as_ref(), &self.view.focus_handle(cx), window, cx);
        let view = self.view.downgrade();
        let mut entry = MenuEntry::new(label, move |_, cx| {
            view.update(cx, DiffView::select_cursor_lines).ok();
        })
        .disabled(lines.is_none());
        if let Some(shortcut) = shortcut {
            entry = entry.shortcut(shortcut);
        }
        Some(entry)
    }

    /// Puts `toolbar` in the header, before the layout control, or removes it with `None`.
    pub fn set_toolbar(&mut self, toolbar: Option<AnyView>, cx: &mut Context<'_, Self>) {
        self.toolbar = toolbar;
        cx.notify();
    }

    /// Moves the diff's cursor to new-side line `line` (1-based), or to the shown line
    /// nearest to it, and scrolls it into view (`DiffView::go_to_line`). While the diff is
    /// being read the move waits for it; showing another file drops it.
    pub fn go_to_line(&mut self, line: u32, cx: &mut Context<'_, Self>) {
        if self.load == Load::Loading {
            self.pending_line = Some(line);
        } else {
            self.pending_line = None;
            self.view.update(cx, |view, cx| view.go_to_line(line, cx));
        }
    }

    /// Opens the find field and moves focus into it with its text selected.
    pub fn open_find(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.find_open = true;
        self.find.update(cx, TextInput::select_all);
        window.focus(&self.find.focus_handle(cx), cx);
        cx.notify();
    }

    /// Reads the shown file again.
    pub fn reload(&mut self, cx: &mut Context<'_, Self>) {
        let (Some(model), Some(file)) = (
            self.model.as_ref().and_then(WeakEntity::upgrade),
            self.file.clone(),
        ) else {
            return;
        };
        let request = file.request(&self.applied, self.full_file);
        let read = model.update(cx, |model, cx| model.diff(request, cx));
        let shown = self.view.read(cx).file().cloned();
        self.load = Load::Loading;
        self.load_task = Some(cx.spawn(async move |pane, cx| {
            let result = read.await;
            // Picking the entry and comparing it with what is shown walk the whole diff, so
            // they happen off the UI thread.
            let picked = cx
                .background_spawn(async move {
                    result.map(|diff| {
                        let picked = context::pick(&diff, file.path.as_bstr()).cloned();
                        let unchanged = picked
                            .as_ref()
                            .zip(shown.as_deref())
                            .is_some_and(|(new, old)| new == old);
                        (picked.map(Arc::new), unchanged, file)
                    })
                })
                .await;
            pane.update(cx, |pane, cx| pane.finish_load(picked, cx))
                .ok();
        }));
        cx.notify();
    }

    /// Puts a finished read into the view, unless the pane moved on to another file.
    fn finish_load(
        &mut self,
        result: Result<(Option<Arc<FileDiff>>, bool, DiffFile), ReadError>,
        cx: &mut Context<'_, Self>,
    ) {
        // A diff taken away while this one was read has to go back in, even an equal one.
        let empty = self.view.read(cx).file().is_none();
        match &result {
            Ok((_, _, file)) if self.file.as_ref() != Some(file) => return,
            _ => self.outstayed_task = None,
        }
        match result {
            Ok((Some(diff), unchanged, file)) => {
                self.load = Load::Loaded;
                // Before the diff goes in, so the first frame of a binary file is its media.
                self.pull_media = None;
                self.update_media(&diff, cx);
                // What another commit did to the same path starts at its top, with nothing
                // unfolded, even when it is the same change.
                let viewed = self.viewed.replace(file.clone());
                let another_commit =
                    viewed.is_some_and(|viewed| viewed.source.entry() != file.source.entry());
                if another_commit {
                    self.view.update(cx, DiffView::clear);
                }
                if !unchanged || empty || another_commit {
                    let expandable = file.source.new_side().is_some()
                        && !self.full_file
                        && matches!(diff.content, Content::Text(_));
                    // A changed diff means the new side may have changed too: the lines read
                    // for the old one, and expansions waiting on them, no longer apply.
                    self.new_side = None;
                    self.new_side_task = None;
                    self.pending_context.clear();
                    self.bidi = BidiText::of(&diff);
                    self.view.update(cx, |view, cx| {
                        view.set_file(diff, cx);
                        view.set_context_expansion(expandable, cx);
                    });
                    if expandable {
                        self.read_new_side(file, cx);
                    }
                }
            }
            Ok((None, ..)) => {
                self.load = Load::NoChanges;
                self.pending_line = None;
                self.view.update(cx, |view, cx| {
                    view.set_media(None, cx);
                    view.clear(cx);
                });
            }
            Err(error) => {
                tracing::warn!(%error, "could not read a diff");
                self.load = Load::Failed(error.to_string().into());
                self.pending_line = None;
                // The error is about the file asked for: another one's diff is not left
                // under it.
                if self.viewed != self.file {
                    self.view.update(cx, |view, cx| {
                        view.set_media(None, cx);
                        view.clear(cx);
                    });
                }
            }
        }
        if self.load == Load::Loaded
            && let Some(line) = self.pending_line.take()
        {
            self.view.update(cx, |view, cx| view.go_to_line(line, cx));
        }
        cx.emit(DiffPaneEvent::Loaded);
        cx.notify();
    }

    /// Draws `diff` as media when it is a binary file (or an SVG whose source was not asked
    /// for) and its sides can be found, else as the diff itself.
    fn update_media(&mut self, diff: &FileDiff, cx: &mut Context<'_, Self>) {
        let media = self.media_file(diff, cx).map(|file| {
            self.media.update(cx, |media, cx| media.show(file, cx));
            AnyView::from(self.media.clone())
        });
        self.view.update(cx, |view, cx| view.set_media(media, cx));
    }

    /// The media file `diff` is drawn as, with where its sides are: GitHub for a pull
    /// request's patch, else the versions of the shown source in the clone. `None` for a
    /// text file, a conflict (resolved as text) and a stash's untracked files (whose commit
    /// the pane does not know).
    fn media_file(&self, diff: &FileDiff, cx: &App) -> Option<media::MediaFile> {
        let path = diff.new_path.clone().or_else(|| diff.old_path.clone())?;
        let kind = MediaKind::of(path.as_bytes());
        let binary = matches!(diff.content, Content::Binary { .. });
        let svg_picture = kind == MediaKind::Svg
            && !self.svg_source
            && matches!(&diff.content, Content::Text(hunks) if !hunks.is_empty());
        if !binary && !svg_picture {
            return None;
        }
        let old_path = diff.old_path.clone().unwrap_or_else(|| path.clone());
        if let Some(pull) = &self.pull_media {
            let side = |oid: &str, path: &BString| media::Origin::GitHub {
                repo: pull.repo.clone(),
                oid: oid.to_owned(),
                path: path.to_str_lossy().into_owned(),
            };
            return Some(media::media_file(
                &path,
                diff.status,
                (!pull.base.is_empty()).then(|| side(&pull.base, &old_path)),
                Some(side(&pull.head, &path)),
                Some(pull.repo.clone()),
            ));
        }
        let file = self.file.as_ref()?;
        let model = self.model.as_ref().and_then(WeakEntity::upgrade)?;
        let model = model.read(cx);
        let repository = model.repository().cloned()?;
        let (old, new) = match &file.source {
            DiffSource::Unstaged => (Some(GitVersion::Index), GitVersion::Worktree),
            DiffSource::Staged => (Some(GitVersion::Head), GitVersion::Index),
            DiffSource::Untracked(_) => (None, GitVersion::Worktree),
            DiffSource::Commit(oid) | DiffSource::Stash(oid) => {
                (Some(GitVersion::ParentOf(*oid)), GitVersion::Commit(*oid))
            }
            DiffSource::Range { from, to } => {
                (Some(GitVersion::Commit(*from)), GitVersion::Commit(*to))
            }
            DiffSource::Conflict(_) | DiffSource::StashUntracked(_) => return None,
        };
        let side = |version: GitVersion, path: &BString| media::Origin::Git {
            repository: repository.clone(),
            version,
            path: path.clone(),
        };
        let github = model
            .snapshot()
            .and_then(|snapshot| lycoris_state::github_remote(&snapshot.remotes));
        Some(media::media_file(
            &path,
            diff.status,
            old.map(|version| side(version, &old_path)),
            Some(side(new, &path)),
            github,
        ))
    }

    fn on_view_event(
        &mut self,
        _: &Entity<DiffView>,
        event: &DiffViewEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        match event {
            DiffViewEvent::ExpandContext(request) => self.expand(request.clone(), cx),
            DiffViewEvent::FindChanged => cx.notify(),
            DiffViewEvent::ContextMenu { line, hunk } => {
                self.open_context_menu(*line, *hunk, window, cx);
            }
            DiffViewEvent::SelectionChanged
            | DiffViewEvent::HunkAction(_)
            | DiffViewEvent::FileAction
            | DiffViewEvent::LinesSelected { .. } => {}
        }
    }

    /// Answers an expand button from the new side, reading it first if needed.
    fn expand(&mut self, request: lycoris_ui::ContextRequest, cx: &mut Context<'_, Self>) {
        let Some(file) = self.file.clone() else {
            return;
        };
        if let Some(side) = self.new_side.as_ref().filter(|side| side.file == file) {
            let lines = context::slice(&side.lines, &request.new_lines);
            self.view.update(cx, |view, cx| {
                view.provide_context(request.gap, request.new_lines.start, lines, cx);
            });
            return;
        }
        self.pending_context.push(request);
        self.read_new_side(file, cx);
    }

    /// Reads the new side of `file` in the background, unless a read is under way. The lines
    /// answer expand requests, and their count tells the view where the file ends, so a last
    /// hunk that reaches the end gets no expand row below it.
    fn read_new_side(&mut self, file: DiffFile, cx: &mut Context<'_, Self>) {
        if self.new_side_task.is_some() {
            return;
        }
        let Some(source) = file.source.new_side() else {
            return;
        };
        let Some(repository) = self
            .model
            .as_ref()
            .and_then(WeakEntity::upgrade)
            .and_then(|model| model.read(cx).repository().cloned())
        else {
            return;
        };
        let path = file.path.clone();
        self.new_side_task = Some(cx.spawn(async move |pane, cx| {
            let lines = cx
                .background_spawn(async move {
                    let bytes = repository.read_file(source, path.as_bstr())?;
                    if bytes.len() > context::MAX_CONTEXT_FILE_BYTES {
                        return Ok(None);
                    }
                    Ok::<_, lycoris_git::GitError>(Some(context::split_lines(&bytes)))
                })
                .await;
            pane.update(cx, |pane, cx| pane.finish_new_side(file, lines, cx))
                .ok();
        }));
    }

    fn finish_new_side(
        &mut self,
        file: DiffFile,
        lines: Result<Option<Vec<SharedString>>, lycoris_git::GitError>,
        cx: &mut Context<'_, Self>,
    ) {
        self.new_side_task = None;
        if self.file.as_ref() != Some(&file) {
            return;
        }
        let pending = std::mem::take(&mut self.pending_context);
        let lines = match lines {
            Ok(Some(lines)) => Arc::new(lines),
            Ok(None) => {
                self.view
                    .update(cx, |view, cx| view.set_context_expansion(false, cx));
                return;
            }
            Err(error) => {
                tracing::warn!(%error, "could not read the file for context lines");
                self.view
                    .update(cx, |view, cx| view.set_context_expansion(false, cx));
                return;
            }
        };
        let count = context::line_count(&lines);
        self.view.update(cx, |view, cx| {
            view.set_new_line_count(Some(count), cx);
            for request in pending {
                let slice = context::slice(&lines, &request.new_lines);
                view.provide_context(request.gap, request.new_lines.start, slice, cx);
            }
        });
        self.new_side = Some(NewSide { file, lines });
    }

    fn on_find_event(
        &mut self,
        find: &Entity<TextInput>,
        event: &TextInputEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        match event {
            TextInputEvent::Changed => {
                let query = SharedString::from(find.read(cx).text().to_owned());
                self.view.update(cx, |view, cx| view.find(query, cx));
            }
            TextInputEvent::Confirmed => self.view.update(cx, DiffView::find_next),
            TextInputEvent::Cancelled => self.close_find(window, cx),
            TextInputEvent::Focused | TextInputEvent::Blurred => {}
        }
    }

    /// Closes the find field, clears the matches and returns focus to the diff.
    fn close_find(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.find_open = false;
        self.find.update(cx, |find, cx| find.set_text("", cx));
        self.view.update(cx, |view, cx| view.find("", cx));
        window.focus(&self.view.focus_handle(cx), cx);
        cx.notify();
    }

    /// Applies changed settings: view options at once, a whitespace change by reading the
    /// diff again.
    fn apply_settings(&mut self, cx: &mut Context<'_, Self>) {
        let settings = AppState::global(cx)
            .settings
            .read(cx)
            .settings()
            .diff
            .clone();
        let reload = settings.hide_whitespace != self.applied.hide_whitespace;
        self.applied = settings;
        self.apply_view_options(cx);
        if reload {
            self.apply_selection_mode(cx);
            self.reload(cx);
        }
    }

    fn apply_view_options(&mut self, cx: &mut Context<'_, Self>) {
        let state = AppState::global(cx).settings.read(cx).settings();
        let ligatures = ligatures_in_diffs(&state.appearance);
        let options = self.applied.clone();
        self.view.update(cx, |view, cx| {
            view.set_layout(layout_of(&options), cx);
            view.set_wrap(options.wrap, cx);
            view.set_tab_width(usize::try_from(options.tab_width).unwrap_or(4), cx);
            view.set_intraline(options.intraline, cx);
            view.set_ligatures(ligatures, cx);
        });
        cx.notify();
    }

    fn apply_selection_mode(&mut self, cx: &mut Context<'_, Self>) {
        let mode = self
            .selection_mode
            .clone()
            .filter(|_| self.allows_patches());
        self.view
            .update(cx, |view, cx| view.set_line_selection(mode, cx));
        cx.notify();
    }

    fn update_settings(change: impl FnOnce(&mut Settings), cx: &mut App) {
        let settings = AppState::global(cx).settings.clone();
        settings.update(cx, |settings: &mut SettingsModel, cx| {
            settings.update(change, cx);
        });
    }

    fn toggle_wrap(cx: &mut App) {
        Self::update_settings(|settings| settings.diff.wrap = !settings.diff.wrap, cx);
    }

    fn toggle_layout(cx: &mut App) {
        Self::update_settings(
            |settings| {
                settings.diff.view = match settings.diff.view {
                    DiffLayoutSetting::Unified => DiffLayoutSetting::Split,
                    DiffLayoutSetting::Split => DiffLayoutSetting::Unified,
                };
            },
            cx,
        );
    }

    fn find_action(&mut self, _: &Find, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.open_find(window, cx);
    }

    /// Toggles "Show full file" and reads the diff again with the new context.
    fn toggle_full_file(&mut self, cx: &mut Context<'_, Self>) {
        self.full_file = !self.full_file;
        self.reload(cx);
    }

    /// The label of the more menu's highlighted entry; `None` while the menu is closed or
    /// nothing in it is highlighted.
    pub fn menu_highlight(&self, cx: &App) -> Option<SharedString> {
        self.menu.as_ref()?.read(cx).highlighted_label()
    }

    fn open_menu(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let pane = cx.weak_entity();
        let settings = AppState::global(cx).settings.read(cx).settings().clone();
        let focus = self.view.focus_handle(cx);
        let wrap_shortcut = shortcut_text(&ToggleWrap, &focus, window, cx);
        let can_copy = self
            .view
            .read(cx)
            .file()
            .is_some_and(|file| matches!(file.content, Content::Text(_)));
        let full_file = self.full_file;
        let compact = self.is_compact();
        let layout_shortcut = shortcut_text(&ToggleLayout, &focus, window, cx);
        let targets = self.open_targets(cx);
        let extras = self.extras(cx);
        let comment = self.comment_entry(window, cx);
        let menu = Menu::build(window, cx, |menu| {
            let menu = match comment {
                Some(entry) => menu.entry(entry).separator(),
                None => menu,
            };
            let whitespace = MenuEntry::new("Hide whitespace", |_, cx| {
                Self::update_settings(
                    |settings| settings.diff.hide_whitespace = !settings.diff.hide_whitespace,
                    cx,
                );
            })
            .checked(settings.diff.hide_whitespace);
            let mut wrap = MenuEntry::new("Wrap lines", |_, cx| {
                Self::update_settings(|settings| settings.diff.wrap = !settings.diff.wrap, cx);
            })
            .checked(settings.diff.wrap);
            if let Some(shortcut) = wrap_shortcut {
                wrap = wrap.shortcut(shortcut);
            }
            let full = {
                let pane = pane.clone();
                MenuEntry::new("Show full file", move |_, cx| {
                    pane.update(cx, DiffPane::toggle_full_file).ok();
                })
                .checked(full_file)
            };
            // Diffs take ligatures only while code has them: turning them on here
            // turns them on for code too, as Settings' two toggles would.
            let ligatures = MenuEntry::new("Ligatures in diffs", |_, cx| {
                Self::update_settings(
                    |settings| {
                        let on = !ligatures_in_diffs(&settings.appearance);
                        settings.appearance.ligatures_in_diffs = on;
                        if on {
                            settings.appearance.ligatures = true;
                        }
                    },
                    cx,
                );
            })
            .checked(ligatures_in_diffs(&settings.appearance));
            let copy = MenuEntry::new("Copy patch", move |_, cx| {
                let file = pane
                    .upgrade()
                    .and_then(|pane| pane.read(cx).view.read(cx).file().cloned());
                if let Some(file) = file {
                    copy_patch(&file, cx);
                }
            })
            .disabled(!can_copy);
            // A narrow header has no Unified/Split control; its menu offers the toggle.
            let menu = if compact {
                let mut split = MenuEntry::new("Split view", |_, cx| Self::toggle_layout(cx))
                    .checked(settings.diff.view == DiffLayoutSetting::Split);
                if let Some(shortcut) = layout_shortcut {
                    split = split.shortcut(shortcut);
                }
                menu.entry(split).separator()
            } else {
                menu
            };
            let menu = menu
                .entry(whitespace)
                .entry(wrap)
                .entry(full)
                .entry(ligatures)
                .separator()
                .entry(copy);
            let menu = extras.add_to(menu);
            targets.add_to(menu, extras.diff_tool_entry())
        });
        let subscription = cx.subscribe(&menu, |pane, _, _: &gpui::DismissEvent, cx| {
            pane.menu = None;
            cx.notify();
        });
        // The subscription ends with the menu: dropping the menu entity drops its emitter.
        subscription.detach();
        self.menu = Some(menu);
        cx.notify();
    }

    /// The line the menu's "at this line" entries open: the cursor's line (its new side),
    /// else the first line of the first hunk, else the file's start.
    fn focused_line(&self, cx: &App) -> u32 {
        let view = self.view.read(cx);
        let file = view.file();
        let at_cursor = view.cursor_line().and_then(|id| {
            let line = file?.hunks().get(id.hunk)?.lines.get(id.line)?;
            line.new_line.or(line.old_line)
        });
        at_cursor
            .or_else(|| file?.hunks().first().map(|hunk| hunk.new.start.max(1)))
            .unwrap_or(1)
    }

    /// Where the menu's open entries lead for the file shown.
    fn open_targets(&self, cx: &App) -> OpenTargets {
        let (Some(file), Some(model)) = (
            self.file.as_ref(),
            self.model.as_ref().and_then(WeakEntity::upgrade),
        ) else {
            return OpenTargets::default();
        };
        let model = model.read(cx);
        let line = self.focused_line(cx);
        let on_disk = model
            .repository()
            .map(|repository| repository.work_dir().join(&*file.path.to_str_lossy()));
        // A file page needs a commit GitHub can have: the commit or the range's new side.
        let commit = match file.source {
            DiffSource::Commit(oid) | DiffSource::Range { to: oid, .. } => Some(oid),
            DiffSource::Unstaged
            | DiffSource::Staged
            | DiffSource::Untracked(_)
            | DiffSource::Conflict(_)
            | DiffSource::Stash(_)
            | DiffSource::StashUntracked(_) => None,
        };
        let github = commit.zip(
            model
                .snapshot()
                .and_then(|snapshot| lycoris_state::github_remote(&snapshot.remotes)),
        );
        // A file the diff deletes is not on its new side: not in the working tree for a
        // local diff, not at the commit for a commit's.
        let deleted = self
            .view
            .read(cx)
            .file()
            .is_some_and(|diff| diff.status == FileStatus::Deleted);
        OpenTargets {
            on_disk: on_disk.filter(|_| !(deleted && file.source.is_working_copy())),
            line,
            github: github
                .filter(|_| !deleted)
                .map(|(oid, remote)| links::blob_url(&remote, oid, file.path.as_bstr(), line)),
            history: crate::file_history::LineTarget::of(file, self.view.read(cx)),
        }
    }

    fn render_header(&self, window: &mut Window, cx: &mut Context<'_, Self>) -> AnyElement {
        let layout = self.view.read(cx).layout();
        let focus = self.view.focus_handle(cx);
        let layout_shortcut = shortcut_text(&ToggleLayout, &focus, window, cx);
        let pane = cx.weak_entity();
        let segmented = Segmented::new("diff-layout")
            .segment("Unified")
            .segment("Split")
            .selected(match layout {
                DiffLayout::Unified => 0,
                DiffLayout::Split => 1,
            })
            .on_select(move |index, _, cx| {
                let view = if index == 0 {
                    DiffLayoutSetting::Unified
                } else {
                    DiffLayoutSetting::Split
                };
                Self::update_settings(|settings| settings.diff.view = view, cx);
            });
        let compact = self.is_compact();
        let more = div().debug_selector(|| "diff-more".into()).child(
            IconButton::new("diff-more", IconName::Ellipsis)
                .size(IconButtonSize::Md)
                .surface(Surface::Panel)
                .toggled(self.menu.is_some())
                .tooltip("More options", None)
                .on_click(move |_, window, cx| {
                    pane.update(cx, |pane, cx| pane.open_menu(window, cx)).ok();
                }),
        );
        let header = self.view.read(cx).header();
        let header = if self.width.get() < metrics::DIFF_HEADER_NARROW_WIDTH {
            header.narrow()
        } else {
            header
        };
        let svg_toggle = self.svg_toggle(cx);
        let media_shown = self.view.read(cx).has_media();
        header
            .children(self.toolbar.clone())
            .children(svg_toggle)
            .when(!compact && !media_shown, |header| {
                header.child(
                    div()
                        .id("diff-layout-control")
                        .when_some(layout_shortcut, |control, shortcut| {
                            control.tooltip(lycoris_ui::Tooltip::builder(
                                "Unified or split",
                                Some(shortcut),
                            ))
                        })
                        .child(segmented),
                )
            })
            .child(
                PopoverAnchor::new(more)
                    .placement(PopoverPlacement::BelowEnd)
                    .popover(self.menu.clone()),
            )
            .into_any_element()
    }

    /// The "Image" / "Code" control of an SVG whose diff has lines, `None` for any other file.
    fn svg_toggle(&self, cx: &mut Context<'_, Self>) -> Option<AnyElement> {
        let diff = self.diff(cx)?;
        let path = diff.new_path.as_ref().or(diff.old_path.as_ref())?;
        let text = matches!(&diff.content, Content::Text(hunks) if !hunks.is_empty());
        if MediaKind::of(path.as_bytes()) != MediaKind::Svg || !text {
            return None;
        }
        let pane = cx.weak_entity();
        Some(
            div()
                .debug_selector(|| "diff-svg-view".into())
                .child(
                    Segmented::new("diff-svg-view")
                        .segment("Image")
                        .segment("Code")
                        .selected(usize::from(self.svg_source))
                        .on_select(move |index, _, cx| {
                            pane.update(cx, |pane, cx| pane.set_svg_source(index == 1, cx))
                                .ok();
                        }),
                )
                .into_any_element(),
        )
    }

    /// Whether the pane was narrower than [`metrics::DIFF_TOOLBAR_COMPACT_WIDTH`] when last
    /// laid out.
    fn is_compact(&self) -> bool {
        self.width.get() < metrics::DIFF_TOOLBAR_COMPACT_WIDTH
    }

    /// Which of the header's narrow forms a pane `width` wide draws: compact (no
    /// Unified/Split control) and narrow (the file name alone).
    fn header_form(width: Pixels) -> (bool, bool) {
        (
            width < metrics::DIFF_TOOLBAR_COMPACT_WIDTH,
            width < metrics::DIFF_HEADER_NARROW_WIDTH,
        )
    }

    /// An empty element over the pane that records its width as laid out and asks for
    /// another frame when that changes which header the pane draws.
    fn width_watcher(&self, cx: &Context<'_, Self>) -> impl IntoElement {
        let width = Rc::clone(&self.width);
        let form = Self::header_form(self.width.get());
        let view = cx.entity_id();
        canvas(
            move |bounds: Bounds<Pixels>, window: &mut Window, _: &mut App| {
                width.set(bounds.size.width);
                if Self::header_form(bounds.size.width) != form {
                    window.on_next_frame(move |_, cx| cx.notify(view));
                }
            },
            |_, (), _, _| {},
        )
        .absolute()
        .size_full()
    }

    fn render_find(&self, cx: &mut Context<'_, Self>) -> AnyElement {
        let theme = cx.theme();
        let status = match self.view.read(cx).find_status() {
            Some((_, 0)) => SharedString::from("No matches"),
            Some((current, total)) => format!("{current} of {total}").into(),
            None => SharedString::default(),
        };
        let view = self.view.downgrade();
        let previous = view.clone();
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .py_1p5()
            .px(metrics::DIFF_HUNK_INSET)
            .border_b(metrics::HAIRLINE)
            .border_color(theme.colors.border_subtle)
            .child(div().w_64().child(self.find.clone()))
            .child(
                div()
                    .type_style(theme.typography.sm())
                    .font_features(lycoris_theme::Typography::tabular_features())
                    .text_color(theme.colors.text_secondary)
                    .child(status),
            )
            .child(div().flex_1())
            .child(
                IconButton::new("find-previous", IconName::ArrowUp)
                    .size(IconButtonSize::Sm)
                    .surface(Surface::Panel)
                    .tooltip("Previous match", Some("Shift+F3".into()))
                    .on_click(move |_, _, cx| {
                        previous.update(cx, DiffView::find_previous).ok();
                    }),
            )
            .child(
                IconButton::new("find-next", IconName::ArrowDown)
                    .size(IconButtonSize::Sm)
                    .surface(Surface::Panel)
                    .tooltip("Next match", Some("F3".into()))
                    .on_click(move |_, _, cx| {
                        view.update(cx, DiffView::find_next).ok();
                    }),
            )
            .child(
                IconButton::new("find-close", IconName::X)
                    .size(IconButtonSize::Sm)
                    .surface(Surface::Panel)
                    .tooltip("Close", Some("Esc".into()))
                    .on_click(cx.listener(|pane, _, window, cx| pane.close_find(window, cx))),
            )
            .into_any_element()
    }

    fn render_state(&self, cx: &mut Context<'_, Self>) -> Option<AnyElement> {
        let theme = cx.theme();
        let conflict = matches!(
            self.file.as_ref().map(|file| &file.source),
            Some(DiffSource::Conflict(_))
        );
        let (message, retry) = match &self.load {
            // Equal to git's "ours" side: no block is left, and staging it as it is resolves.
            Load::NoChanges if conflict => (
                SharedString::from(
                    "No conflict markers left: the file matches one side. Mark it resolved to keep it.",
                ),
                false,
            ),
            Load::NoChanges => (
                SharedString::from("No changes to show in this file."),
                false,
            ),
            Load::Failed(error) => (
                SharedString::from(format!("Couldn't load the diff: {error}")),
                true,
            ),
            Load::Idle | Load::Loading | Load::Loaded => return None,
        };
        Some(
            div()
                .flex()
                .flex_col()
                .items_start()
                .gap_3()
                .p(metrics::DIFF_HUNK_INSET)
                .type_style(theme.typography.md())
                .text_color(theme.colors.text_secondary)
                .child(message)
                .when(retry, |state| {
                    state.child(
                        Button::new("diff-retry", "Retry")
                            .size(ButtonSize::Md)
                            .on_click(cx.listener(|pane, _, _, cx| pane.reload(cx))),
                    )
                })
                .into_any_element(),
        )
    }
}

impl Render for DiffPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let has_diff = self.view.read(cx).file().is_some();
        let state = self.render_state(cx);
        let header = has_diff.then(|| self.render_header(window, cx));
        let find = (self.find_open && has_diff).then(|| self.render_find(cx));
        let bidi = (self.bidi == BidiText::Present && has_diff).then(|| {
            lycoris_ui::Banner::new("diff-bidi-warning", lycoris_ui::Tone::Warning, BIDI_WARNING)
        });
        let watcher = self.width_watcher(cx);
        // The diff is the costliest part of most frames (a run of text per token of every line
        // on screen), and most frames change something else: the pointer over a list, a menu, a
        // key in the composer. GPUI then draws the view's last frame again.
        let view = if self.view.read(cx).draws_only_itself() {
            let fill = StyleRefinement::default().size_full();
            self.view.clone().cached(fill).into_any_element()
        } else {
            self.view.clone().into_any_element()
        };
        div()
            .id("diff-pane")
            .relative()
            .child(watcher)
            .size_full()
            .flex()
            .flex_col()
            .min_w_0()
            .on_action(cx.listener(|_, _: &ToggleWrap, _, cx| Self::toggle_wrap(cx)))
            .on_action(cx.listener(|_, _: &ToggleLayout, _, cx| Self::toggle_layout(cx)))
            .on_action(cx.listener(Self::find_action))
            .on_action(cx.listener(|_, _: &NextFile, _, cx| cx.emit(DiffPaneEvent::NextFile)))
            .on_action(
                cx.listener(|_, _: &PreviousFile, _, cx| cx.emit(DiffPaneEvent::PreviousFile)),
            )
            // The palette's `:N`, available while a diff is shown; so is the menu: Shift+F10
            // opens the line cursor's context menu from a focused diff (as a right click on
            // that line), else the header's menu, as it opens a list's.
            .when(has_diff, |pane| {
                pane.on_action(cx.listener(|pane, action: &crate::palette::GoToLine, _, cx| {
                    pane.go_to_line(action.line, cx);
                }))
                .on_action(
                    cx.listener(|pane, _: &crate::panes::ContextMenu, window, cx| {
                        let view = pane.view.clone();
                        let on_line = view.focus_handle(cx).contains_focused(window, cx)
                            && view.update(cx, DiffView::context_menu_from_keyboard);
                        if !on_line {
                            pane.open_menu(window, cx);
                        }
                    }),
                )
            })
            .children(header)
            .children(find)
            .children(bidi)
            .children(state)
            .child(div().flex_1().min_h_0().child(view))
            .children(
                self.context_menu
                    .as_ref()
                    .map(|(position, menu)| popover_at(*position, menu.clone())),
            )
    }
}

/// Copies `file`'s content changes to the clipboard as a patch.
/// The diff menu's ways to open the shown file elsewhere.
#[derive(Debug, Default)]
struct OpenTargets {
    /// The file in the working tree.
    on_disk: Option<std::path::PathBuf>,
    /// The line "Open in editor at this line" opens.
    line: u32,
    /// The file's page at the diff's commit, at `line`, when the repository is on GitHub.
    github: Option<String>,
    /// The committed lines "Blame this line" and "Line history" ask about.
    history: Option<crate::file_history::LineTarget>,
}

impl OpenTargets {
    /// Appends the open entries (after a separator) to `menu`, when there are any.
    /// `diff_tool` ("Open in diff tool") joins them after the local ones, and "Copy link to
    /// this line" goes just before "Open on GitHub at this line".
    fn add_to(self, mut menu: Menu, diff_tool: Option<MenuEntry>) -> Menu {
        // "Blame this line" and "Line history", a group of their own above the open
        // entries ("Open on GitHub at this line" stays the menu's last entry).
        if let Some(history) = self.history {
            menu = history.add_to(menu.separator());
        }
        if self.on_disk.is_none() && self.github.is_none() && diff_tool.is_none() {
            return menu;
        }
        menu = menu.separator();
        if let Some(path) = self.on_disk {
            let line = self.line;
            let editor = path.clone();
            menu = menu
                .entry(MenuEntry::new(
                    "Open in editor at this line",
                    move |_, cx| {
                        crate::integrations::open_in_editor(&editor, Some(line), cx).detach();
                    },
                ))
                .entry(MenuEntry::new("Open with default app", move |_, cx| {
                    crate::integrations::open_with_default_app(&path, cx).detach();
                }));
        }
        if let Some(entry) = diff_tool {
            menu = menu.entry(entry);
        }
        if let Some(url) = self.github {
            menu = menu.entry(extras::copy_link_entry(url.clone()));
            menu = menu.entry(MenuEntry::new(
                "Open on GitHub at this line",
                move |_, cx| {
                    crate::github_status::open_web(&url, cx);
                },
            ));
        }
        menu
    }
}

fn copy_patch(file: &FileDiff, cx: &mut App) {
    if let Some(patch) = selection_patch(file, &LineSelection::all(file), PatchMode::Stage) {
        cx.write_to_clipboard(ClipboardItem::new_string(patch.to_str_lossy().into_owned()));
    }
}

/// Whether diffs draw ligatures: `ligatures_in_diffs` counts only while code ligatures are on.
fn ligatures_in_diffs(appearance: &lycoris_store::AppearanceSettings) -> bool {
    appearance.ligatures && appearance.ligatures_in_diffs
}

/// The diff view layout a setting asks for.
fn layout_of(settings: &DiffSettings) -> DiffLayout {
    match settings.view {
        DiffLayoutSetting::Unified => DiffLayout::Unified,
        DiffLayoutSetting::Split => DiffLayout::Split,
    }
}

/// `action`'s binding as menus and tooltips write it ("Ctrl+Alt+V"), resolved for the
/// element `focus`, or `None` when it is unbound.
pub(crate) fn shortcut_text(
    action: &dyn gpui::Action,
    focus: &FocusHandle,
    window: &Window,
    cx: &App,
) -> Option<SharedString> {
    let binding = keymap::shown_binding(action, Some(focus), window, cx)?;
    Some(keymap::shortcut_text(&binding))
}

// One image of a commit shown alone, for the Code screen's viewer.
impl MediaView {
    /// Shows the file at `path` in `commit` alone (no other side to compare with), through
    /// the same loading, limits and decode path as an added image in a diff. `github` is
    /// the clone's GitHub repository, for "Open file".
    pub(crate) fn show_file_at(
        &mut self,
        repository: Arc<lycoris_git::Repository>,
        commit: Oid,
        path: &BString,
        github: Option<lycoris_git::RemoteRepo>,
        cx: &mut Context<'_, Self>,
    ) {
        let origin = media::Origin::Git {
            repository,
            version: GitVersion::Commit(commit),
            path: path.clone(),
        };
        let file = media::media_file(path, FileStatus::Added, None, Some(origin), github);
        self.show(file, cx);
        self.browsing = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diffs_draw_ligatures_only_while_code_does() {
        let mut appearance = lycoris_store::AppearanceSettings::default();
        appearance.ligatures_in_diffs = true;
        assert!(
            !ligatures_in_diffs(&appearance),
            "code ligatures are off, so diffs stay literal"
        );
        appearance.ligatures = true;
        assert!(ligatures_in_diffs(&appearance));
    }
}
