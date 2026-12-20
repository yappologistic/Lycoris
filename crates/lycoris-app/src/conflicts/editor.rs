//! [`ConflictEditor`]: the built-in three-way conflict editor.
//!
//! It opens over the main window as a full sheet (the dialog layer: modal, Esc closes, focus
//! returns where it was) with [`ConflictEditor::open`]: from the conflicts panel's
//! "Resolve…" (Enter on a row), and from a pull request whose conflicts are resolved
//! locally. Layout, top to bottom:
//!
//! - the file and how many conflicts are left, with Open in editor and Close;
//! - the current conflict ("Conflict 2 of 5") with its choices: use the current side, the
//!   incoming side, both (either order), or edit the block by hand;
//! - the current and incoming sides side by side, with the common ancestor between them
//!   when git wrote it (`merge.conflictStyle` diff3 or zdiff3), each the whole file with the
//!   conflict's lines filled;
//! - the result: the file as the choices resolve it, unresolved blocks still showing their
//!   markers (never coloured as code), or the current block's text field while editing;
//! - Save and mark resolved, enabled once every block is resolved.
//!
//! Choices stay in the editor until saved; Ctrl+Z inside it takes them back. Saving runs
//! `Repository::save_resolution` as a job recorded as `OpKind::Resolve` (Undo brings the
//! conflict back), and refuses to overwrite a file changed outside the app since it was read.
//! What is saved equals `git merge-file`'s result for the same choices (`lycoris_git::ConflictText`).
//!
//! # Keyboard (key context `ConflictEditor`)
//!
//! F7 / Shift+F7 move between conflicts; Alt+1, Alt+2 and Alt+3 use the current side, the
//! incoming side, or both; Enter edits the block (Ctrl+Enter applies the edit, Esc cancels
//! it); Ctrl+Z / Ctrl+Shift+Z undo and redo choices; Ctrl+S saves; Esc closes.
//!
//! # Threading and speed
//!
//! Opening draws the sheet at once; one background read (`Repository::read_conflict` and
//! `conflict_sides`) parses the file and builds the panes, which show in plain text first;
//! syntax colours follow from a second background task. Every choice rebuilds the result
//! pane off the UI thread, latest wins. Moving between conflicts only scrolls: the panes
//! jump in the next frame.

mod actions;
mod code;
mod document;

use std::ops::Range;
use std::path::Path;
use std::sync::Arc;

use bstr::{BStr, BString, ByteSlice as _};
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ListHorizontalSizingBehavior, ParentElement as _, Pixels,
    Render, ScrollStrategy, SharedString, Styled as _, Task, UniformListScrollHandle, Window,
    deferred, div, prelude::FluentBuilder as _, uniform_list,
};
use lycoris_assets::IconName;
use lycoris_git::{
    BlockChoice, BlockSide, CaptureScope, ConflictRead, ConflictSides, ConflictText, GitError,
    OpKind, PathScope, SaveOutcome,
};
use lycoris_state::{Job, NewNotice, RepositoryModel};
use lycoris_syntax::{Language, Span, highlight_lines};
use lycoris_theme::{ActiveTheme as _, Elevation, metrics};
use lycoris_ui::{
    Button, ButtonSize, IconButton, IconButtonSize, Placeholder, ScrollbarOverlay, StyledExt as _,
    TextArea, TextAreaEvent,
};

pub use actions::{
    CloseEditor, EditBlock, NextConflict, PreviousConflict, RedoChoice, SaveResolution, TakeBoth,
    TakeBothTheirsFirst, TakeOurs, TakeTheirs, ToggleBase, UndoChoice,
};
use document::{Document, Pane, Sides, result_pane, side_pane};

use super::describe::labels;
use crate::diff_pane::shortcut_text;
use crate::integrations;
use crate::navigation::in_main_window;
use crate::operations::active_model;
use crate::{AppState, Shell, notices};

/// The editor's key context.
const CONTEXT: &str = "ConflictEditor";

/// Lines shown above a conflict when a pane jumps to it.
const CONTEXT_LINES: usize = 3;

/// Why a side cannot be taken for an ambiguous block.
/// Why a block is not opened for a hand edit: its text is not UTF-8, and the field would
/// change bytes it cannot show.
pub const NOT_UTF8_BLOCK: &str = "This conflict isn't UTF-8 text, so editing it here would \
                                  change its bytes. Choose a side, or edit the file in your \
                                  editor.";
const AMBIGUOUS_BLOCK: &str = "This conflict holds a line like git's own markers, so its sides can't be \
     told apart. Press Enter to edit it by hand.";

/// One of the editor's four code panes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaneId {
    /// git's "ours" side, the current one.
    Ours,
    /// The common ancestor.
    Base,
    /// git's "theirs" side, the incoming one.
    Theirs,
    /// The file as the choices resolve it.
    Result,
}

impl PaneId {
    const ALL: [PaneId; 4] = [PaneId::Ours, PaneId::Base, PaneId::Theirs, PaneId::Result];

    fn element_id(self) -> &'static str {
        match self {
            PaneId::Ours => "conflict-editor-ours",
            PaneId::Base => "conflict-editor-base",
            PaneId::Theirs => "conflict-editor-theirs",
            PaneId::Result => "conflict-editor-result",
        }
    }

    fn scrollbar_id(self) -> &'static str {
        match self {
            PaneId::Ours => "conflict-editor-ours-scrollbar",
            PaneId::Base => "conflict-editor-base-scrollbar",
            PaneId::Theirs => "conflict-editor-theirs-scrollbar",
            PaneId::Result => "conflict-editor-result-scrollbar",
        }
    }
}

/// One value for each pane.
#[derive(Clone, Debug, Default)]
struct ByPane<T> {
    ours: T,
    base: T,
    theirs: T,
    result: T,
}

impl<T> ByPane<T> {
    fn get(&self, pane: PaneId) -> &T {
        match pane {
            PaneId::Ours => &self.ours,
            PaneId::Base => &self.base,
            PaneId::Theirs => &self.theirs,
            PaneId::Result => &self.result,
        }
    }
}

/// The syntax spans of each side pane's lines (ours, base, theirs).
type SideSpans = [Vec<Vec<Span>>; 3];

/// What the background read produced.
struct Loaded {
    document: Document,
    ours: Arc<Pane>,
    base: Arc<Pane>,
    theirs: Arc<Pane>,
    result: Arc<Pane>,
    language: Option<Language>,
    sides: Option<ConflictSides>,
}

/// A file read and parsed, ready to resolve.
struct Ready {
    document: Document,
    /// The lines of each pane.
    panes: ByPane<Arc<Pane>>,
    /// The line drawn widest in each pane (sizes horizontal scrolling).
    widest: ByPane<usize>,
    language: Option<Language>,
    /// Syntax colours, once highlighted.
    spans: Option<Arc<SideSpans>>,
}

/// What the editor shows.
enum Content {
    /// The file is being read.
    Loading,
    /// The file is ready to resolve.
    Ready(Box<Ready>),
    /// Nothing to edit here: why, in a sentence.
    Unavailable(SharedString),
}

/// The block being edited by hand.
struct Editing {
    block: usize,
    field: Entity<TextArea>,
    _events: gpui::Subscription,
}

/// The conflict editor (module docs).
pub struct ConflictEditor {
    focus_handle: FocusHandle,
    model: Entity<RepositoryModel>,
    path: BString,
    content: Content,
    sides: Option<ConflictSides>,
    current: usize,
    show_base: bool,
    editing: Option<Editing>,
    /// Esc was pressed with choices to lose: the footer asks before closing.
    confirm_close: bool,
    /// A line for the footer: why saving did not happen.
    notice: Option<SharedString>,
    scrolls: ByPane<UniformListScrollHandle>,
    number_width: Pixels,
    /// What `number_width` was measured for: the digit count, the code font and its size.
    measured_for: Option<(u32, SharedString, Pixels)>,
    tab_width: usize,
    /// The rows each pane drew in the last frame (tests read the result pane's).
    drawn: ByPane<std::cell::Cell<Option<Range<usize>>>>,
    load: Option<Task<()>>,
    highlight: Option<Task<()>>,
    rebuild: Option<Task<()>>,
    save: Option<Task<()>>,
    save_state: SaveState,
}

/// Where saving the result stands.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum SaveState {
    #[default]
    NotSaved,
    /// The save job is running.
    Saving,
    /// The result was saved: closing loses nothing.
    Saved,
}

impl std::fmt::Debug for ConflictEditor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConflictEditor")
            .field("path", &self.path)
            .field("current", &self.current)
            .finish_non_exhaustive()
    }
}

impl ConflictEditor {
    /// Opens the editor on the conflicted file at `path` (relative to the working directory)
    /// of the active repository, over the main window. Returns `false` when there is no
    /// active repository or main window. Safe from global handlers: the sheet opens once the
    /// current update ends.
    pub fn open(path: impl Into<BString>, cx: &mut App) -> bool {
        let Some(model) = active_model(cx) else {
            return false;
        };
        let path = path.into();
        in_main_window(cx, move |window, cx| {
            Shell::open_dialog(window, cx, |window, cx| {
                ConflictEditor::new(model, path, window, cx)
            });
        })
    }

    /// An editor reading `path` of `model`'s repository. Open it with [`Self::open`].
    fn new(
        model: Entity<RepositoryModel>,
        path: BString,
        _window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let tab_width = AppState::global(cx)
            .settings
            .read(cx)
            .settings()
            .diff
            .tab_width;
        let mut editor = ConflictEditor {
            focus_handle: cx.focus_handle(),
            model,
            path,
            content: Content::Loading,
            sides: None,
            current: 0,
            show_base: true,
            editing: None,
            confirm_close: false,
            notice: None,
            scrolls: ByPane::default(),
            number_width: metrics::DIFF_LINE_NUMBER_MIN_WIDTH,
            measured_for: None,
            tab_width: usize::try_from(tab_width).unwrap_or(4),
            drawn: ByPane::default(),
            load: None,
            highlight: None,
            rebuild: None,
            save: None,
            save_state: SaveState::NotSaved,
        };
        editor.load(cx);
        editor
    }

    /// The path being resolved.
    pub fn path(&self) -> &BStr {
        self.path.as_bstr()
    }

    /// Whether the file has been read and parsed.
    pub fn is_ready(&self) -> bool {
        matches!(self.content, Content::Ready(_))
    }

    /// Why the file cannot be edited here, when it cannot.
    pub fn unavailable(&self) -> Option<&SharedString> {
        match &self.content {
            Content::Unavailable(reason) => Some(reason),
            Content::Loading | Content::Ready(_) => None,
        }
    }

    /// The current block, counted from 0.
    pub fn current_block(&self) -> usize {
        self.current
    }

    /// The number of conflict blocks.
    pub fn block_count(&self) -> usize {
        self.ready().map_or(0, |ready| ready.document.block_count())
    }

    /// The number of blocks still unresolved.
    pub fn unresolved(&self) -> usize {
        self.ready().map_or(0, |ready| ready.document.unresolved())
    }

    /// The choice per block.
    pub fn choices(&self) -> Vec<BlockChoice> {
        self.ready()
            .map_or_else(Vec::new, |ready| ready.document.choices().to_vec())
    }

    /// The file as the choices resolve it: what Save writes.
    pub fn result(&self) -> Option<BString> {
        self.ready().map(|ready| ready.document.result())
    }

    /// The lines the result pane shows now, as text (it lags a choice by one background
    /// rebuild).
    pub fn result_lines(&self) -> Vec<String> {
        self.pane_lines(PaneId::Result)
    }

    /// The lines `pane` shows now, as text.
    pub fn pane_lines(&self, pane: PaneId) -> Vec<String> {
        self.ready().map_or_else(Vec::new, |ready| {
            let pane = ready.panes.get(pane);
            (0..pane.lines.len())
                .map(|index| pane.line_text(index).to_str_lossy().into_owned())
                .collect()
        })
    }

    /// The first line of the current block in `pane`.
    pub fn block_start(&self, pane: PaneId) -> Option<usize> {
        self.ready()
            .map(|ready| ready.panes.get(pane).block_start(self.current))
    }

    /// The rows `pane` drew in the last frame.
    pub fn drawn_rows(&self, pane: PaneId) -> Option<Range<usize>> {
        let cell = self.drawn.get(pane);
        let range = cell.take();
        cell.set(range.clone());
        range
    }

    /// Whether syntax colours have arrived.
    pub fn is_highlighted(&self) -> bool {
        self.ready().is_some_and(|ready| ready.spans.is_some())
    }

    /// Whether the base pane shows (git wrote the base, and it is not hidden).
    pub fn shows_base(&self) -> bool {
        self.show_base && self.has_base()
    }

    /// Whether a block is being edited by hand.
    pub fn is_editing(&self) -> bool {
        self.editing.is_some()
    }

    /// The text field of the block being edited.
    pub fn edit_field(&self) -> Option<&Entity<TextArea>> {
        self.editing.as_ref().map(|editing| &editing.field)
    }

    /// The footer's line about the last save that did not happen.
    pub fn notice(&self) -> Option<&SharedString> {
        self.notice.as_ref()
    }

    /// Whether Esc asked before closing.
    pub fn is_confirming_close(&self) -> bool {
        self.confirm_close
    }

    fn ready(&self) -> Option<&Ready> {
        match &self.content {
            Content::Ready(ready) => Some(ready),
            Content::Loading | Content::Unavailable(_) => None,
        }
    }

    fn ready_mut(&mut self) -> Option<&mut Ready> {
        match &mut self.content {
            Content::Ready(ready) => Some(ready),
            Content::Loading | Content::Unavailable(_) => None,
        }
    }

    fn has_base(&self) -> bool {
        self.ready()
            .is_some_and(|ready| ready.document.text().has_base())
    }

    /// Reads and parses the file in the background, then shows it in plain text and starts
    /// the highlighter.
    fn load(&mut self, cx: &mut Context<'_, Self>) {
        let Some(repository) = self.model.read(cx).repository().cloned() else {
            self.content = Content::Unavailable("The repository is not open.".into());
            return;
        };
        let path = self.path.clone();
        let read = cx.background_spawn(async move { read_file(&repository, path.as_bstr()) });
        self.load = Some(cx.spawn(async move |this, cx| {
            let loaded = read.await;
            this.update(cx, |this, cx| {
                match loaded {
                    Ok(loaded) => this.show(loaded, cx),
                    Err(reason) => this.content = Content::Unavailable(reason),
                }
                cx.notify();
            })
            .ok();
        }));
    }

    fn show(&mut self, loaded: Loaded, cx: &mut Context<'_, Self>) {
        let Loaded {
            document,
            ours,
            base,
            theirs,
            result,
            language,
            sides,
        } = loaded;
        let tab_width = self.tab_width;
        let widest = ByPane {
            ours: code::widest_line(&ours, tab_width),
            base: code::widest_line(&base, tab_width),
            theirs: code::widest_line(&theirs, tab_width),
            result: code::widest_line(&result, tab_width),
        };
        let panes = ByPane {
            ours,
            base,
            theirs,
            result,
        };
        self.sides = sides;
        self.current = 0;
        self.content = Content::Ready(Box::new(Ready {
            document,
            panes,
            widest,
            language,
            spans: None,
        }));
        self.scroll_to_current();
        self.start_highlight(cx);
    }

    /// Highlights the three side panes in the background; the result pane borrows their
    /// colours line by line.
    fn start_highlight(&mut self, cx: &mut Context<'_, Self>) {
        let Some(ready) = self.ready() else {
            return;
        };
        let Some(language) = ready.language else {
            return;
        };
        let sides = [
            Arc::clone(&ready.panes.ours),
            Arc::clone(&ready.panes.base),
            Arc::clone(&ready.panes.theirs),
        ];
        let work = cx.background_spawn(async move {
            sides.map(|pane| {
                let lines: Vec<&[u8]> = (0..pane.lines.len())
                    .map(|index| pane.line_text(index))
                    .collect();
                highlight_lines(language, &lines)
            })
        });
        self.highlight = Some(cx.spawn(async move |this, cx| {
            let spans = work.await;
            this.update(cx, |this, cx| {
                if let Some(ready) = this.ready_mut() {
                    ready.spans = Some(Arc::new(spans));
                    cx.notify();
                }
            })
            .ok();
        }));
    }

    /// Rebuilds the result pane for the current choices in the background; a newer
    /// rebuild replaces an older one.
    fn rebuild_result(&mut self, cx: &mut Context<'_, Self>) {
        let Some(ready) = self.ready() else {
            return;
        };
        let text = Arc::clone(ready.document.text());
        let choices = ready.document.choices().to_vec();
        let ByPane {
            ours, base, theirs, ..
        } = ready.panes.clone();
        let tab_width = self.tab_width;
        let work = cx.background_spawn(async move {
            let sides = Sides {
                ours: &ours,
                base: &base,
                theirs: &theirs,
            };
            let pane = result_pane(&text, &choices, &sides);
            let widest = code::widest_line(&pane, tab_width);
            (pane, widest)
        });
        self.rebuild = Some(cx.spawn(async move |this, cx| {
            let (pane, widest) = work.await;
            this.update(cx, |this, cx| {
                let current = this.current;
                if let Some(ready) = this.ready_mut() {
                    let start = pane.block_start(current);
                    ready.panes.result = Arc::new(pane);
                    ready.widest.result = widest;
                    // Where `go_to` puts it, so the result lines up with the side panes.
                    this.scrolls.result.scroll_to_item_strict(
                        start.saturating_sub(CONTEXT_LINES),
                        ScrollStrategy::Top,
                    );
                    cx.notify();
                }
            })
            .ok();
        }));
    }

    /// Makes `block` the current block and scrolls every pane to it.
    fn go_to(&mut self, block: usize, cx: &mut Context<'_, Self>) {
        let count = self.block_count();
        if count == 0 {
            return;
        }
        self.current = block.min(count - 1);
        self.confirm_close = false;
        self.scroll_to_current();
        cx.notify();
    }

    /// Scrolls each pane so the current block starts a few lines from its top.
    fn scroll_to_current(&self) {
        let Some(ready) = self.ready() else {
            return;
        };
        for pane in PaneId::ALL {
            let start = ready.panes.get(pane).block_start(self.current);
            self.scrolls
                .get(pane)
                .scroll_to_item_strict(start.saturating_sub(CONTEXT_LINES), ScrollStrategy::Top);
        }
    }

    /// Moves to the next (`forward`) or previous block, if there is one.
    fn step(&mut self, forward: bool, cx: &mut Context<'_, Self>) {
        // The open field edits its own block: moving would leave it behind (Ctrl+Enter or Esc
        // first).
        if self.editing.is_some() {
            return;
        }
        let count = self.block_count();
        let next = if forward {
            (self.current + 1 < count).then_some(self.current + 1)
        } else {
            self.current.checked_sub(1)
        };
        if let Some(next) = next {
            self.go_to(next, cx);
        }
    }

    /// Sets the current block's choice, then moves to the next unresolved block. A side
    /// (or both) is refused for a block whose sections the file cannot tell apart
    /// ([`lycoris_git::ConflictBlock::ambiguous`]): only a hand edit resolves it.
    fn take(&mut self, choice: BlockChoice, cx: &mut Context<'_, Self>) {
        let current = self.current;
        let by_side = !matches!(choice, BlockChoice::Custom(_) | BlockChoice::Unresolved);
        let ambiguous = self.ready().is_some_and(|ready| {
            ready
                .document
                .text()
                .blocks()
                .get(current)
                .is_some_and(|block| block.ambiguous)
        });
        if by_side && ambiguous {
            self.notice = Some(AMBIGUOUS_BLOCK.into());
            cx.notify();
            return;
        }
        let Some(ready) = self.ready_mut() else {
            return;
        };
        if !ready.document.choose(current, choice) {
            return;
        }
        let next = ready.document.next_unresolved(current);
        self.notice = None;
        self.rebuild_result(cx);
        if let Some(next) = next.filter(|&next| next > current) {
            self.go_to(next, cx);
        } else {
            cx.notify();
        }
    }

    fn undo(&mut self, cx: &mut Context<'_, Self>) {
        let block = self.ready_mut().and_then(|ready| ready.document.undo());
        if let Some(block) = block {
            self.rebuild_result(cx);
            self.go_to(block, cx);
        }
    }

    fn redo(&mut self, cx: &mut Context<'_, Self>) {
        let block = self.ready_mut().and_then(|ready| ready.document.redo());
        if let Some(block) = block {
            self.rebuild_result(cx);
            self.go_to(block, cx);
        }
    }

    /// Opens the current block's text in a field in place of the result.
    fn edit(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let block = self.current;
        if self
            .ready()
            .is_some_and(|ready| !ready.document.editable_by_hand(block))
        {
            self.notice = Some(NOT_UTF8_BLOCK.into());
            cx.notify();
            return;
        }
        let Some(text) = self.ready().map(|ready| ready.document.edit_text(block)) else {
            return;
        };
        if self.block_count() == 0 {
            return;
        }
        let field = cx.new(|cx| TextArea::new(cx).with_text(&text).rows(6, 24));
        let events = cx.subscribe_in(&field, window, |this, _, event, window, cx| match event {
            TextAreaEvent::Confirmed => this.apply_edit(window, cx),
            TextAreaEvent::Cancelled => this.cancel_edit(window, cx),
            TextAreaEvent::Changed => {}
        });
        field.read(cx).focus_handle(cx).focus(window, cx);
        self.editing = Some(Editing {
            block,
            field,
            _events: events,
        });
        cx.notify();
    }

    /// Uses the edited text for its block and returns to the result.
    fn apply_edit(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(editing) = self.editing.take() else {
            return;
        };
        let block = editing.block;
        let typed = editing.field.read(cx).text().to_owned();
        let Some(choice) = self
            .ready()
            .map(|ready| ready.document.edited(block, &typed))
        else {
            return;
        };
        self.focus_handle.focus(window, cx);
        self.current = block;
        self.take(choice, cx);
        cx.notify();
    }

    fn cancel_edit(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.editing.take().is_some() {
            self.focus_handle.focus(window, cx);
            cx.notify();
        }
    }

    /// Saves the result and marks the file resolved, once every block is resolved.
    fn save(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.save_state == SaveState::Saving {
            return;
        }
        // Text typed into an open block is part of the result, as Ctrl+Enter would make it.
        if self.editing.is_some() {
            self.apply_edit(window, cx);
        }
        let Some(ready) = self.ready() else {
            return;
        };
        let left = ready.document.unresolved();
        if left > 0 {
            self.notice = Some(
                match left {
                    1 => "Resolve the conflict that is left first.".to_owned(),
                    left => format!("Resolve the {left} conflicts that are left first."),
                }
                .into(),
            );
            cx.notify();
            return;
        }
        let expected = BString::from(ready.document.text().source());
        let resolved = ready.document.result();
        let path = self.path.clone();
        let shown = path.to_str_lossy().into_owned();
        let job_path = path.clone();
        let job = Job::local(format!("Resolving {shown}"), move |job| {
            job.repository()
                .save_resolution(job_path.as_bstr(), &expected, &resolved)
        })
        .destructive(
            OpKind::Resolve,
            CaptureScope::new().with_paths(PathScope::Paths(vec![path])),
        );
        let model = self.model.clone();
        let repo = model.read(cx).id;
        let task = model.update(cx, |model, cx| model.enqueue(job, cx));
        let window_handle = window.window_handle();
        let editor = cx.entity_id();
        self.save_state = SaveState::Saving;
        self.notice = None;
        cx.notify();
        self.save = Some(cx.spawn(async move |this, cx| {
            let outcome = task.await;
            this.update(cx, |this, cx| {
                this.save_state = SaveState::NotSaved;
                cx.notify();
            })
            .ok();
            // Failures are posted by the queue.
            let Ok(outcome) = outcome else {
                return;
            };
            let message = match outcome.value {
                SaveOutcome::Saved | SaveOutcome::NotConflicted => None,
                SaveOutcome::ChangedOnDisk => Some(format!(
                    "{shown} changed on disk since it opened. Close and reopen it to resolve \
                     what it holds now."
                )),
            };
            if let Some(message) = message {
                this.update(cx, |this, cx| {
                    this.notice = Some(message.into());
                    cx.notify();
                })
                .ok();
                return;
            }
            let done = match outcome.value {
                SaveOutcome::NotConflicted => format!("{shown} was already resolved"),
                SaveOutcome::Saved | SaveOutcome::ChangedOnDisk => format!("Resolved {shown}"),
            };
            cx.update(|cx| {
                let mut notice = NewNotice::success(done).scope(repo);
                if let Some(entry) = outcome.oplog {
                    notice = notice.undo(entry);
                }
                notices::post(notice, cx);
                window_handle
                    .update(cx, |_, window, cx| close_if_shown(editor, window, cx))
                    .ok();
            });
            // Covered by another dialog (the credential sheet), the editor stays until it shows
            // again; there is nothing left to lose then.
            this.update(cx, |this, cx| {
                this.save_state = SaveState::Saved;
                cx.notify();
            })
            .ok();
        }));
    }

    /// Closes the editor; with choices or typed text to lose, the first Esc asks in the
    /// footer.
    fn close(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let changed = self.save_state != SaveState::Saved
            && (self.editing.is_some()
                || self
                    .ready()
                    .is_some_and(|ready| ready.document.is_changed()));
        if changed && !self.confirm_close {
            self.confirm_close = true;
            cx.notify();
            return;
        }
        close_if_shown(cx.entity_id(), window, cx);
    }

    fn open_in_editor(&mut self, cx: &mut Context<'_, Self>) {
        let Some(repository) = self.model.read(cx).repository() else {
            return;
        };
        let Ok(relative) = self.path.to_path() else {
            return;
        };
        let full = repository.work_dir().join(relative);
        integrations::open_in_editor(&full, None, cx).detach();
    }

    /// The rows `range` of `pane`.
    fn rows(&self, pane: PaneId, range: Range<usize>, cx: &App) -> Vec<AnyElement> {
        let Some(ready) = self.ready() else {
            return Vec::new();
        };
        // The list renders row 0 alone to measure it; only the visible range counts as drawn.
        if range.len() > 1 || range.start > 0 {
            self.drawn.get(pane).set(Some(range.clone()));
        }
        let theme = cx.theme();
        let style = code::RowStyle {
            typography: &theme.typography,
            colors: &theme.colors,
            number_width: self.number_width,
            tab_width: self.tab_width,
        };
        let lines = ready.panes.get(pane);
        range
            .map(|index| {
                let line = lines.lines.get(index);
                let spans = line
                    .and_then(|line| line.origin)
                    .zip(ready.spans.as_deref())
                    .and_then(|((side, row), spans)| {
                        spans.get(side_index(side))?.get(row).map(Vec::as_slice)
                    })
                    .unwrap_or_default();
                let current = line.is_some_and(|line| line.block == Some(self.current));
                code::row(lines, index, spans, current, &style)
            })
            .collect()
    }

    /// The code pane `pane` under its header.
    fn pane(&self, pane: PaneId, title: SharedString, cx: &mut Context<'_, Self>) -> AnyElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let (count, widest) = self.ready().map_or((0, 0), |ready| {
            (ready.panes.get(pane).lines.len(), *ready.widest.get(pane))
        });
        let scroll = self.scrolls.get(pane).clone();
        div()
            .debug_selector(move || format!("{}-pane", pane.element_id()))
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .child(
                div()
                    .flex_none()
                    .px_3()
                    .py_1()
                    .truncate()
                    .type_style(typography.sm_medium())
                    .text_color(colors.text_secondary)
                    .child(title),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .bg(colors.bg_panel)
                    .child(
                        uniform_list(
                            pane.element_id(),
                            count,
                            cx.processor(move |this, range: Range<usize>, _, cx| {
                                this.rows(pane, range, cx)
                            }),
                        )
                        .with_width_from_item(Some(widest))
                        .with_horizontal_sizing_behavior(
                            ListHorizontalSizingBehavior::Unconstrained,
                        )
                        .track_scroll(&scroll)
                        .size_full(),
                    )
                    .child(ScrollbarOverlay::new(
                        pane.scrollbar_id(),
                        scroll.0.borrow().base_handle.clone(),
                    )),
            )
            .into_any_element()
    }

    /// The width of the line-number column for the widest number in any pane: measured
    /// again only when the digit count or the code font changes.
    fn measure_numbers(&mut self, window: &Window, cx: &App) {
        let Some(ready) = self.ready() else {
            return;
        };
        let most = PaneId::ALL
            .iter()
            .map(|&pane| ready.panes.get(pane).lines.len())
            .max()
            .unwrap_or(0);
        let typography = &cx.theme().typography;
        let digits = most.max(1).ilog10() + 1;
        let size = typography.code_line_number().size;
        let key = (digits, typography.code_family.clone(), size);
        if self.measured_for.as_ref() == Some(&key) {
            return;
        }
        let font = gpui::font(typography.code_family.clone());
        let id = window.text_system().resolve_font(&font);
        let digit = window
            .text_system()
            .advance(id, size, '0')
            .map_or(size, |size| size.width);
        self.measured_for = Some(key);
        let needed = digit * f32::from(u16::try_from(digits).unwrap_or(u16::MAX))
            + metrics::DIFF_LINE_NUMBER_PADDING * 2.;
        self.number_width = needed.max(metrics::DIFF_LINE_NUMBER_MIN_WIDTH);
    }

    /// The key that runs `action` here, for tooltips.
    fn shortcut(
        &self,
        action: &dyn gpui::Action,
        window: &Window,
        cx: &App,
    ) -> Option<SharedString> {
        shortcut_text(action, &self.focus_handle, window, cx)
    }

    /// The current block's state and choices.
    fn block_bar(&self, window: &Window, cx: &mut Context<'_, Self>) -> AnyElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let count = self.block_count();
        let (ours, theirs) = labels(self.sides.as_ref());
        let choice = self
            .ready()
            .and_then(|ready| ready.document.choices().get(self.current).cloned())
            .unwrap_or_default();
        let state = match &choice {
            BlockChoice::Unresolved => "Unresolved".to_owned(),
            BlockChoice::Ours => format!("Using {ours}"),
            BlockChoice::Theirs => format!("Using {theirs}"),
            BlockChoice::OursThenTheirs => format!("Using both, {ours} first"),
            BlockChoice::TheirsThenOurs => format!("Using both, {theirs} first"),
            BlockChoice::Custom(_) => "Edited".to_owned(),
        };
        let take = |id: &'static str,
                    label: String,
                    action: Box<dyn gpui::Action>,
                    selected: bool,
                    cx: &mut Context<'_, Self>| {
            let tooltip = self.shortcut(action.as_ref(), window, cx);
            let mut button = Button::new(id, label.clone()).size(ButtonSize::Sm);
            if !selected {
                button = button.ghost();
            }
            button
                .disabled(count == 0)
                .tooltip(label, tooltip)
                .on_click(cx.listener(move |_, _, window, cx| {
                    window.dispatch_action(action.boxed_clone(), cx);
                }))
        };
        let previous = self.shortcut(&PreviousConflict, window, cx);
        let next = self.shortcut(&NextConflict, window, cx);
        div()
            .debug_selector(|| "conflict-editor-block".into())
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .gap_1()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(colors.border_subtle)
            .child(
                IconButton::new("conflict-editor-previous", IconName::ArrowUp)
                    .size(IconButtonSize::Sm)
                    .disabled(self.current == 0)
                    .tooltip("Previous conflict", previous)
                    .on_click(cx.listener(|this, _, _, cx| this.step(false, cx))),
            )
            .child(
                IconButton::new("conflict-editor-next", IconName::ArrowDown)
                    .size(IconButtonSize::Sm)
                    .disabled(self.current + 1 >= count)
                    .tooltip("Next conflict", next)
                    .on_click(cx.listener(|this, _, _, cx| this.step(true, cx))),
            )
            .child(
                div()
                    .debug_selector(|| "conflict-editor-position".into())
                    .px_1()
                    .type_style(typography.sm_medium())
                    .text_color(colors.text_primary)
                    .child(if count == 0 {
                        "No conflicts left in the file".to_owned()
                    } else {
                        format!("Conflict {} of {count}", self.current + 1)
                    }),
            )
            .child(
                div()
                    .debug_selector(|| "conflict-editor-state".into())
                    .type_style(typography.sm())
                    .text_color(colors.text_secondary)
                    .child(state),
            )
            .child(div().flex_1())
            .child(take(
                "conflict-editor-take-ours",
                format!("Use {ours}"),
                Box::new(TakeOurs),
                choice == BlockChoice::Ours,
                cx,
            ))
            .child(take(
                "conflict-editor-take-theirs",
                format!("Use {theirs}"),
                Box::new(TakeTheirs),
                choice == BlockChoice::Theirs,
                cx,
            ))
            .child(take(
                "conflict-editor-take-both",
                "Use both".to_owned(),
                Box::new(TakeBoth),
                choice == BlockChoice::OursThenTheirs,
                cx,
            ))
            .child(take(
                "conflict-editor-take-both-reversed",
                format!("Both, {theirs} first"),
                Box::new(TakeBothTheirsFirst),
                choice == BlockChoice::TheirsThenOurs,
                cx,
            ))
            .child(take(
                "conflict-editor-edit",
                "Edit".to_owned(),
                Box::new(EditBlock),
                matches!(choice, BlockChoice::Custom(_)),
                cx,
            ))
            .into_any_element()
    }

    /// The sheet's top line: the file, what is left, Open in editor and Close.
    fn header(&self, window: &Window, cx: &mut Context<'_, Self>) -> AnyElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let left = match (&self.content, self.unresolved()) {
            (Content::Ready(_), 0) => "All conflicts resolved".to_owned(),
            (Content::Ready(_), 1) => "1 conflict left".to_owned(),
            (Content::Ready(_), left) => format!("{left} conflicts left"),
            (Content::Loading, _) => "Reading the file…".to_owned(),
            (Content::Unavailable(_), _) => String::new(),
        };
        let close = self.shortcut(&CloseEditor, window, cx);
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_3()
            .px_4()
            .py_2()
            .border_b_1()
            .border_color(colors.border_subtle)
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_baseline()
                    .gap_2()
                    .child(
                        div()
                            .debug_selector(|| "conflict-editor-title".into())
                            .min_w_0()
                            .truncate()
                            .type_style(typography.md_medium())
                            .text_color(colors.text_primary)
                            .child(format!("Resolve {}", self.path.to_str_lossy())),
                    )
                    .child(
                        div()
                            .debug_selector(|| "conflict-editor-left".into())
                            .flex_none()
                            .type_style(typography.sm())
                            .text_color(colors.text_secondary)
                            .child(left),
                    ),
            )
            .child(
                Button::new("conflict-editor-open-editor", "Open in editor")
                    .ghost()
                    .size(ButtonSize::Sm)
                    .icon(IconName::ExternalLink)
                    .on_click(cx.listener(|this, _, _, cx| this.open_in_editor(cx))),
            )
            .child(
                IconButton::new("conflict-editor-close", IconName::X)
                    .size(IconButtonSize::Sm)
                    .tooltip("Close", close)
                    .on_click(cx.listener(|this, _, window, cx| this.close(window, cx))),
            )
            .into_any_element()
    }

    /// The bottom line: the save button, or the close confirmation.
    fn footer(&self, window: &Window, cx: &mut Context<'_, Self>) -> AnyElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let ready = self.is_ready();
        let left = self.unresolved();
        let row = div()
            .debug_selector(|| "conflict-editor-footer".into())
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .px_4()
            .py_3()
            .border_t_1()
            .border_color(colors.border_subtle);
        if self.confirm_close {
            return row
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .type_style(typography.sm())
                        .text_color(colors.warning)
                        .child("Close without saving? Your choices in this file are lost."),
                )
                .child(
                    Button::new("conflict-editor-keep-editing", "Keep editing")
                        .ghost()
                        .size(ButtonSize::Sm)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.confirm_close = false;
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("conflict-editor-discard", "Discard choices")
                        .danger()
                        .size(ButtonSize::Sm)
                        .on_click(cx.listener(|_, _, window, cx| {
                            close_if_shown(cx.entity_id(), window, cx);
                        })),
                )
                .into_any_element();
        }
        let save_tip = self.shortcut(&SaveResolution, window, cx);
        let mut save = Button::new("conflict-editor-save", "Save and mark resolved")
            .primary()
            .size(ButtonSize::Sm)
            .disabled(!ready || left > 0)
            .loading(self.save_state == SaveState::Saving)
            .on_click(cx.listener(|this, _, window, cx| this.save(window, cx)));
        save = if left > 0 {
            save.tooltip(
                match left {
                    1 => "1 conflict left".to_owned(),
                    left => format!("{left} conflicts left"),
                },
                save_tip,
            )
        } else {
            save.tooltip("Save and mark resolved", save_tip)
        };
        let hint = if self.editing.is_some() {
            "Ctrl+Enter uses the edited text; Esc goes back."
        } else {
            ""
        };
        row.child(
            div()
                .debug_selector(|| "conflict-editor-notice".into())
                .flex_1()
                .min_w_0()
                .type_style(typography.sm())
                .text_color(if self.notice.is_some() {
                    colors.warning
                } else {
                    colors.text_tertiary
                })
                .child(
                    self.notice
                        .clone()
                        .unwrap_or_else(|| SharedString::from(hint)),
                ),
        )
        .child(
            Button::new("conflict-editor-cancel", "Cancel")
                .ghost()
                .size(ButtonSize::Sm)
                .on_click(cx.listener(|this, _, window, cx| this.close(window, cx))),
        )
        .child(save)
        .into_any_element()
    }

    /// The panes, or the reason there are none.
    fn body(&mut self, cx: &mut Context<'_, Self>) -> AnyElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        match &self.content {
            Content::Loading => return div().flex_1().into_any_element(),
            Content::Unavailable(reason) => {
                return Placeholder::new(
                    "conflict-editor-unavailable",
                    div()
                        .text_center()
                        .type_style(typography.md())
                        .text_color(colors.text_secondary)
                        .child(reason.clone()),
                )
                .into_any_element();
            }
            Content::Ready(_) => {}
        }
        let (ours, theirs) = labels(self.sides.as_ref());
        let base_label = self
            .ready()
            .and_then(|ready| {
                ready
                    .document
                    .text()
                    .blocks()
                    .iter()
                    .find_map(|block| block.base_label.clone())
            })
            .map_or_else(
                || "Base".to_owned(),
                |label| format!("Base · {}", label.to_str_lossy()),
            );
        let shows_base = self.shows_base();
        let has_base = self.has_base();
        let sides = div()
            .flex()
            .flex_1()
            .min_h_0()
            .gap_px()
            .bg(colors.border_subtle)
            .child(self.pane(PaneId::Ours, ours.into(), cx))
            .when(shows_base, |row| {
                row.child(self.pane(PaneId::Base, base_label.into(), cx))
            })
            .child(self.pane(PaneId::Theirs, theirs.into(), cx));
        let result: AnyElement = match &self.editing {
            Some(editing) => div()
                .debug_selector(|| "conflict-editor-edit-field".into())
                .flex_1()
                .min_h_0()
                .p_3()
                .child(editing.field.clone())
                .into_any_element(),
            None => self.pane(PaneId::Result, "Result".into(), cx),
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(sides)
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .px_3()
                    .border_t_1()
                    .border_color(colors.border_subtle)
                    .when(has_base, |row| {
                        row.child(
                            Button::new(
                                "conflict-editor-toggle-base",
                                if shows_base { "Hide base" } else { "Show base" },
                            )
                            .ghost()
                            .size(ButtonSize::Sm)
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_base(cx))),
                        )
                    }),
            )
            .child(result)
            .into_any_element()
    }

    fn toggle_base(&mut self, cx: &mut Context<'_, Self>) {
        if self.has_base() {
            self.show_base = !self.show_base;
            self.scroll_to_current();
            cx.notify();
        }
    }
}

/// The index of `side`'s spans in [`SideSpans`].
/// Closes the dialog layer only while it shows `editor`: a dialog that replaced it, or the
/// credential sheet that covers it while git waits for an answer, stays open.
fn close_if_shown(editor: gpui::EntityId, window: &mut Window, cx: &mut App) {
    let Some(shell) = AppState::global(cx).shell() else {
        return;
    };
    let shown = shell
        .read(cx)
        .dialog()
        .is_some_and(|view| view.entity_id() == editor);
    if shown {
        shell.update(cx, |shell, cx| shell.close_dialog(window, cx));
    }
}

fn side_index(side: BlockSide) -> usize {
    match side {
        BlockSide::Ours => 0,
        BlockSide::Base => 1,
        BlockSide::Theirs => 2,
    }
}

/// Reads and parses `path` for the editor, with the sides' names and every pane built.
/// Blocking: runs in the background.
fn read_file(repository: &lycoris_git::Repository, path: &BStr) -> Result<Loaded, SharedString> {
    let shown = path.to_str_lossy();
    let reason = |text: String| SharedString::from(text);
    let read = repository.read_conflict(path).map_err(|error: GitError| {
        tracing::warn!(%error, "couldn't read a conflicted file");
        reason(format!("Couldn't read {shown}: {error}"))
    })?;
    let text = match read {
        ConflictRead::Text(text) => text,
        ConflictRead::NotConflicted => {
            return Err(reason(format!("{shown} is no longer conflicted.")));
        }
        ConflictRead::NoFile => {
            return Err(reason(format!(
                "{shown} has no file to edit: one side deleted it. Resolve it from the \
                 conflicts panel."
            )));
        }
        ConflictRead::Binary => {
            return Err(reason(format!(
                "{shown} is a binary file. Use one side from the conflicts panel."
            )));
        }
        ConflictRead::TooLarge { size } => {
            return Err(reason(format!(
                "{shown} is too large to resolve here ({} MB). Open it in your editor.",
                size / (1024 * 1024)
            )));
        }
    };
    let sides = repository.conflict_sides().ok().flatten();
    let language = path
        .to_path()
        .ok()
        .and_then(|relative| Language::detect(Path::new(relative), text.source()));
    Ok(build(&Arc::new(text), language, sides))
}

/// The document and every pane of `text`.
fn build(
    text: &Arc<ConflictText>,
    language: Option<Language>,
    sides: Option<ConflictSides>,
) -> Loaded {
    let document = Document::new(Arc::clone(text));
    let ours = side_pane(text, BlockSide::Ours);
    let base = side_pane(text, BlockSide::Base);
    let theirs = side_pane(text, BlockSide::Theirs);
    let result = result_pane(
        text,
        document.choices(),
        &Sides {
            ours: &ours,
            base: &base,
            theirs: &theirs,
        },
    );
    Loaded {
        document,
        ours: Arc::new(ours),
        base: Arc::new(base),
        theirs: Arc::new(theirs),
        result: Arc::new(result),
        language,
        sides,
    }
}

impl Focusable for ConflictEditor {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for ConflictEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        self.measure_numbers(window, cx);
        let theme = cx.theme();
        let colors = theme.colors;
        let appearance = theme.appearance;
        let typography = theme.typography.clone();
        let header = self.header(window, cx);
        let block_bar = self.is_ready().then(|| self.block_bar(window, cx));
        let body = self.body(cx);
        let footer = self.footer(window, cx);
        let sheet = div()
            .id("conflict-editor-sheet")
            .debug_selector(|| "conflict-editor".into())
            .absolute()
            .inset(metrics::CONFLICT_EDITOR_INSET)
            .flex()
            .flex_col()
            .overflow_hidden()
            .rounded(metrics::RADIUS_DIALOG)
            .bg(colors.bg_raised)
            .shadow(Elevation::Level2.shadow(appearance))
            .font_family(typography.ui_family.clone())
            .type_style(typography.md())
            .text_color(colors.text_primary)
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(header)
            .children(block_bar)
            .child(body)
            .child(footer);
        deferred(
            div()
                .id("conflict-editor-overlay")
                .key_context(CONTEXT)
                .track_focus(&self.focus_handle)
                .absolute()
                .inset_0()
                .bg(colors.scrim)
                .occlude()
                .on_action(cx.listener(|this, _: &NextConflict, _, cx| this.step(true, cx)))
                .on_action(cx.listener(|this, _: &PreviousConflict, _, cx| this.step(false, cx)))
                .on_action(cx.listener(|this, _: &TakeOurs, _, cx| {
                    this.take(BlockChoice::Ours, cx);
                }))
                .on_action(cx.listener(|this, _: &TakeTheirs, _, cx| {
                    this.take(BlockChoice::Theirs, cx);
                }))
                .on_action(cx.listener(|this, _: &TakeBoth, _, cx| {
                    this.take(BlockChoice::OursThenTheirs, cx);
                }))
                .on_action(cx.listener(|this, _: &TakeBothTheirsFirst, _, cx| {
                    this.take(BlockChoice::TheirsThenOurs, cx);
                }))
                .on_action(cx.listener(|this, _: &EditBlock, window, cx| this.edit(window, cx)))
                .on_action(cx.listener(|this, _: &ToggleBase, _, cx| this.toggle_base(cx)))
                .on_action(cx.listener(|this, _: &UndoChoice, _, cx| this.undo(cx)))
                .on_action(cx.listener(|this, _: &RedoChoice, _, cx| this.redo(cx)))
                .on_action(
                    cx.listener(|this, _: &SaveResolution, window, cx| this.save(window, cx)),
                )
                .on_action(cx.listener(|this, _: &CloseEditor, window, cx| this.close(window, cx)))
                .child(sheet),
        )
    }
}
