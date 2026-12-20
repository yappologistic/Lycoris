//! [`BlameSheet`]: who last changed each line of a file, and in which commit.
//!
//! It opens over the main window as a full sheet (the dialog layer, like the conflict
//! editor: modal, Esc closes, focus returns where it was) with [`open`]: from a file's menu
//! in Changes ("Blame"), from a diff line's menu ("Blame this line"), and from the palette
//! ("Blame…", which asks for the file). The sheet is the file as it was at one commit, in a
//! [`CodeView`], with a gutter left of the line numbers: the commit's short id, its author
//! and the change's age on the first line of every run of lines from one commit, and a bar
//! whose strength shows the age (see `gutter`).
//!
//! # Keyboard (key context `Blame`)
//!
//! Arrows, Page Up/Down, Home and End move the line cursor; Shift+Up/Down stretch it to a
//! range. Enter (or a click in the gutter) shows the line's commit in History; a right-click
//! in the gutter opens the commit's menu with Copy SHA. `B` blames
//! the file as it was just before that commit ("blame prior": the parent commit and the
//! file's name there, across renames); Alt+Left returns, through up to [`BACK_LIMIT`]
//! steps. `L` opens the history of the selected lines. Ctrl+Alt+C copies a link to the
//! lines on GitHub at the blamed commit (see `permalink`). Ctrl+F finds, Ctrl+G goes to a
//! line, Esc closes the field and then the sheet.
//!
//! # Threading and speed
//!
//! Nothing here blocks the UI thread. Opening draws the sheet at once and reads the file's
//! text in the background (an in-process object read, no git process); the text is on
//! screen before the blame says anything. Only then `git blame --incremental` starts,
//! through `file_history::stream`: its chunks reach the gutter in batches, at most one
//! redraw per frame, newest commits first. Closing the sheet, blaming another version or
//! opening another sheet drops the stream, which interrupts git at once. The gutter builds
//! cells for the rows drawn and no others, so a 50,000-line file costs what a screenful
//! costs.
//!
//! # Partial clones
//!
//! A blobless clone lacks old file contents. The blame never fetches them on its own
//! (`GIT_NO_LAZY_FETCH`): the sheet says what is missing and offers "Download and blame",
//! a network job the task centre can cancel.

pub mod actions;
mod gutter;
mod permalink;
mod runs;

use std::cell::Cell;
use std::ops::RangeInclusive;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

use bstr::{BString, ByteSlice as _};
use gpui::{
    AnyElement, App, AppContext as _, ClipboardItem, Context, Entity, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString, Styled as _,
    Subscription, Task, Window, deferred, div, prelude::FluentBuilder as _,
};
use lycoris_assets::IconName;
use lycoris_git::{BlameChunk, BlameFile, BlameOutcome, GitError, HistoryRead, Oid, Repository};
use lycoris_state::{NewNotice, RepositoryModel, github_remote};
use lycoris_theme::{ActiveTheme as _, Elevation, metrics};
use lycoris_ui::{
    Button, ButtonSize, CodeGutter, CodeView, CodeViewEvent, IconButton, IconButtonSize,
    StyledExt as _, TextInput, TextInputEvent,
};

pub use actions::{
    Back, BlamePrior, Close, CopyPermalink, Find, GoToLine, LineHistory, Open, ShowCommit,
};
use runs::Attribution;

use crate::commands::{Availability, Category, Command, CommandRegistry};
use crate::diff_pane::shortcut_text;
use crate::file_history::stream::{self, StreamTask};
use crate::file_history::{self, picker};
use crate::navigation::in_main_window;
use crate::operations::active_model;
use crate::{AppState, Shell, git_jobs, notices};

/// The sheet's key context.
const CONTEXT: &str = "Blame";

/// How many "blame prior" steps Alt+Left can take back.
pub const BACK_LIMIT: usize = 20;

/// What a blame shows: a file as it was at a commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlameTarget {
    /// The file, relative to the working directory, as it is named at `at`.
    pub path: BString,
    /// The commit.
    pub at: Oid,
}

/// A blame to return to with Alt+Left.
#[derive(Clone, Debug)]
struct Place {
    target: BlameTarget,
    /// The 0-based line the cursor was on.
    line: usize,
}

/// What the sheet shows where the file goes.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Content {
    /// The file's text is being read.
    Reading,
    /// The text is shown.
    Text,
    /// There is nothing to blame: why, in a sentence.
    Unavailable(SharedString),
}

/// Where the blame itself stands.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Progress {
    /// Not started: the text is not there yet, or there is none.
    Idle,
    /// git is blaming; the gutter fills.
    Blaming,
    /// Every line has its commit.
    Done,
    /// A partial clone lacks contents the blame needs; nothing was fetched.
    Missing,
    /// The missing contents are being downloaded.
    Downloading,
    /// The blame failed: why.
    Failed(SharedString),
}

/// The field open under the header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Bar {
    Find,
    GoToLine,
}

/// The blame sheet (module docs).
pub struct BlameSheet {
    focus_handle: FocusHandle,
    model: Entity<RepositoryModel>,
    repository: Arc<Repository>,
    code: Entity<CodeView>,
    target: BlameTarget,
    back: Vec<Place>,
    content: Content,
    progress: Progress,
    /// Who changed each line, as far as the blame has come.
    attribution: Attribution,
    /// The commit of the line under the cursor: its runs stand out in the gutter.
    cursor_commit: Option<Oid>,
    /// The 0-based line the cursor goes to when the text arrives.
    start_line: usize,
    /// A line of the header for what a key could not do ("This is the file's first version").
    notice: Option<SharedString>,
    bar: Option<Bar>,
    find: Entity<TextInput>,
    go_to: Entity<TextInput>,
    /// The background read of the file's text.
    read: Option<Task<()>>,
    /// The running blame; dropping it interrupts git.
    stream: Option<StreamTask>,
    copy: Option<Task<()>>,
    download: Option<Task<()>>,
    /// How many batches of chunks the gutter has taken (tests: one per frame at most).
    batches_applied: usize,
    /// How many gutter cells were built since the sheet last drew (tests).
    cells_built: Rc<Cell<usize>>,
    /// The open gutter menu and where it opened (window coordinates).
    gutter_menu: Option<(gpui::Point<gpui::Pixels>, Entity<lycoris_ui::Menu>)>,
    _subscriptions: Vec<Subscription>,
}

impl std::fmt::Debug for BlameSheet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BlameSheet")
            .field("target", &self.target)
            .field("content", &self.content)
            .field("progress", &self.progress)
            .finish_non_exhaustive()
    }
}

/// Registers the blame commands and the action that works from anywhere.
pub(crate) fn init(cx: &mut App) {
    cx.on_action(|_: &Open, cx| picker::open(picker::Purpose::Blame, cx));
    let has_repository = Availability::When(Rc::new(|_, cx| {
        AppState::global(cx).workspace.read(cx).active(cx).is_some()
    }));
    let in_sheet = || Availability::InFocus;
    let commands = [
        Command::new(Open, "Blame…", Category::History)
            .synonyms(&["annotate", "who changed this line", "praise"])
            .available(has_repository),
        Command::new(ShowCommit, "Show this line's commit", Category::History)
            .available(in_sheet()),
        Command::new(
            BlamePrior,
            "Blame the version before this line's commit",
            Category::History,
        )
        .synonyms(&["blame prior", "blame parent", "previous blame"])
        .available(in_sheet()),
        Command::new(
            LineHistory,
            "History of the selected lines",
            Category::History,
        )
        .synonyms(&["line history", "log -L"])
        .available(in_sheet()),
        Command::new(Back, "Back to the later blame", Category::History).available(in_sheet()),
        Command::new(
            CopyPermalink,
            "Copy a link to these lines",
            Category::History,
        )
        .synonyms(&["permalink", "copy github link"])
        .available(in_sheet()),
        Command::new(Find, "Find in the blamed file", Category::History).available(in_sheet()),
        Command::new(GoToLine, "Go to line in the blamed file", Category::History)
            .available(in_sheet()),
        Command::new(Close, "Close blame", Category::History).available(in_sheet()),
    ];
    for command in commands {
        CommandRegistry::register(command, cx);
    }
}

/// Opens the blame of `path` (relative to the working directory) of the active repository,
/// as it is at `at` (`HEAD` when `None`), with the cursor on 1-based `line`. Returns `false`
/// when there is nothing to open it on: no active repository, no commit yet, no main
/// window. Safe from global handlers: the sheet opens once the current update ends.
pub fn open(path: impl Into<BString>, at: Option<Oid>, line: Option<usize>, cx: &mut App) -> bool {
    let Some(model) = active_model(cx) else {
        return false;
    };
    let Some((repository, at)) = file_history::resolve(&model, at, cx) else {
        return false;
    };
    let target = BlameTarget {
        path: path.into(),
        at,
    };
    let start_line = line.map_or(0, |line| line.saturating_sub(1));
    in_main_window(cx, move |window, cx| {
        Shell::open_dialog(window, cx, |window, cx| {
            BlameSheet::new(model, repository, target, start_line, window, cx)
        });
    })
}

impl BlameSheet {
    fn new(
        model: Entity<RepositoryModel>,
        repository: Arc<Repository>,
        target: BlameTarget,
        start_line: usize,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let tab_width = AppState::global(cx)
            .settings
            .read(cx)
            .settings()
            .diff
            .tab_width;
        let cells_built = Rc::new(Cell::new(0));
        let code = cx.new(CodeView::new);
        let sheet = cx.weak_entity();
        let built = Rc::clone(&cells_built);
        code.update(cx, |code, cx| {
            code.set_tab_width(usize::try_from(tab_width).unwrap_or(4), cx);
            code.set_gutter(
                Some(CodeGutter::new(
                    metrics::BLAME_GUTTER_WIDTH,
                    move |row, _, cx| {
                        built.set(built.get() + 1);
                        match sheet.upgrade() {
                            Some(sheet) => gutter::cell(&sheet, row, cx),
                            None => div().into_any_element(),
                        }
                    },
                )),
                cx,
            );
        });
        let find = cx.new(|cx| {
            TextInput::new(window, cx)
                .placeholder("Find in file")
                .search()
        });
        let go_to = cx.new(|cx| TextInput::new(window, cx).placeholder("Line number"));
        let subscriptions = vec![
            cx.subscribe(&code, Self::on_code_event),
            cx.subscribe_in(&find, window, Self::on_find_event),
            cx.subscribe_in(&go_to, window, Self::on_go_to_event),
        ];
        let mut sheet = BlameSheet {
            focus_handle: cx.focus_handle(),
            model,
            repository,
            code,
            target,
            back: Vec::new(),
            content: Content::Reading,
            progress: Progress::Idle,
            attribution: Attribution::default(),
            cursor_commit: None,
            start_line,
            notice: None,
            bar: None,
            find,
            go_to,
            read: None,
            stream: None,
            copy: None,
            download: None,
            batches_applied: 0,
            cells_built,
            gutter_menu: None,
            _subscriptions: subscriptions,
        };
        sheet.load(window, cx);
        sheet
    }

    /// The file and commit blamed.
    pub fn target(&self) -> &BlameTarget {
        &self.target
    }

    /// The file's view.
    pub fn code(&self) -> &Entity<CodeView> {
        &self.code
    }

    /// Whether the file's text is shown.
    pub fn has_text(&self) -> bool {
        self.content == Content::Text
    }

    /// Why there is nothing to blame, when there is nothing.
    pub fn unavailable(&self) -> Option<&SharedString> {
        match &self.content {
            Content::Unavailable(reason) => Some(reason),
            Content::Reading | Content::Text => None,
        }
    }

    /// Whether every line has its commit.
    pub fn is_done(&self) -> bool {
        self.progress == Progress::Done
    }

    /// Whether the blame stopped at contents a partial clone has not downloaded.
    pub fn needs_download(&self) -> bool {
        self.progress == Progress::Missing
    }

    /// How many chunks the blame has delivered.
    pub fn chunk_count(&self) -> usize {
        self.attribution.chunk_count()
    }

    /// How many lines have their commit.
    pub fn known_lines(&self) -> usize {
        self.attribution.known_lines()
    }

    /// The commit blamed for 0-based `line`, once known.
    pub fn commit_at(&self, line: usize) -> Option<Oid> {
        self.attribution.commit_at(line)
    }

    /// How many batches of chunks reached the gutter: each is one redraw.
    pub fn batches_applied(&self) -> usize {
        self.batches_applied
    }

    /// How many gutter cells were built since the sheet last drew.
    pub fn gutter_cells_built(&self) -> usize {
        self.cells_built.get()
    }

    /// How many blames Alt+Left can still return through.
    pub fn back_depth(&self) -> usize {
        self.back.len()
    }

    /// What the header says a key could not do, if anything.
    pub fn notice(&self) -> Option<&SharedString> {
        self.notice.as_ref()
    }

    /// Reads the target's text; the blame starts when it is shown.
    fn load(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        // The blame of the version shown before stops here.
        self.stream = None;
        self.download = None;
        self.attribution = Attribution::default();
        self.cursor_commit = None;
        self.content = Content::Reading;
        self.progress = Progress::Idle;
        let repository = Arc::clone(&self.repository);
        let target = self.target.clone();
        let read =
            cx.background_spawn(
                async move { repository.blame_file(target.path.as_bstr(), target.at) },
            );
        self.read = Some(cx.spawn_in(window, async move |this, cx| {
            let file = read.await;
            this.update_in(cx, |this, window, cx| this.show_text(file, window, cx))
                .ok();
        }));
        cx.notify();
    }

    /// Shows the text that was read and starts the blame.
    fn show_text(
        &mut self,
        file: Result<BlameFile, GitError>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.read = None;
        let short = self.target.at.short(gutter::SHORT_ID);
        let path = self.target.path.to_str_lossy().into_owned();
        let text = match file {
            Ok(BlameFile::Text(text)) => text,
            Ok(BlameFile::NotFound) => {
                self.unavailable_because(format!("{path} doesn't exist in {short}."), cx);
                return;
            }
            Ok(BlameFile::Binary) => {
                self.unavailable_because("Binary files have no lines to blame.".to_owned(), cx);
                return;
            }
            Ok(BlameFile::MissingObjects) => {
                self.content =
                    Content::Unavailable("This version of the file isn't downloaded yet.".into());
                self.progress = Progress::Missing;
                cx.notify();
                return;
            }
            Err(error) => {
                self.unavailable_because(format!("Couldn't read the file: {error}"), cx);
                return;
            }
        };
        let start_line = self.start_line;
        let lines = self.code.update(cx, |code, cx| {
            code.set_source(Path::new(&path), Arc::from(text), cx);
            let lines = code.line_count();
            if lines > 0 {
                let line = start_line.min(lines - 1);
                code.set_cursor(line, cx);
                if line > 0 {
                    code.go_to_line(line + 1, cx);
                }
            }
            lines
        });
        self.attribution = Attribution::new(lines);
        self.content = Content::Text;
        if self.bar.is_none() && self.focus_handle.contains_focused(window, cx) {
            window.focus(&self.code.focus_handle(cx), cx);
        }
        self.start_blame(window, cx);
        cx.notify();
    }

    fn unavailable_because(&mut self, reason: String, cx: &mut Context<'_, Self>) {
        self.content = Content::Unavailable(reason.into());
        cx.notify();
    }

    /// Starts `git blame` for the text shown; its chunks fill the gutter as they arrive.
    fn start_blame(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let repository = Arc::clone(&self.repository);
        let target = self.target.clone();
        self.progress = Progress::Blaming;
        self.stream = Some(stream::spawn(
            window,
            cx,
            move |sink, interrupt| {
                repository.blame(
                    target.path.as_bstr(),
                    target.at,
                    |chunk| sink.push(chunk),
                    interrupt,
                )
            },
            Self::apply,
            Self::finish,
        ));
    }

    /// Takes one batch of chunks: one redraw, however many chunks git printed meanwhile.
    fn apply(&mut self, batch: Vec<BlameChunk>, cx: &mut Context<'_, Self>) {
        for chunk in batch {
            self.attribution.add(chunk);
        }
        self.batches_applied += 1;
        self.follow_cursor(cx);
        cx.notify();
    }

    fn finish(&mut self, result: Result<BlameOutcome, GitError>, cx: &mut Context<'_, Self>) {
        self.progress = match result {
            Ok(BlameOutcome::Done) => Progress::Done,
            Ok(BlameOutcome::MissingObjects) => Progress::Missing,
            Ok(BlameOutcome::NotFound | BlameOutcome::Binary) => {
                Progress::Failed("git found nothing to blame in this file.".into())
            }
            // The sheet let go of this blame; whatever replaced it reports for itself.
            Err(GitError::Cancelled { .. }) => return,
            Err(error) => Progress::Failed(format!("The blame failed: {error}").into()),
        };
        cx.notify();
    }

    /// Downloads what the blame lacks in a partial clone and blames again.
    fn download(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.progress != Progress::Missing {
            return;
        }
        let read = HistoryRead::Blame {
            path: self.target.path.clone(),
            at: self.target.at,
        };
        let (access, runtime) = crate::sync::controller::network_access(cx);
        let job = git_jobs::network_job(
            "Downloading file contents",
            access,
            runtime,
            move |job, net| {
                job.repository()
                    .download_history_contents(&read, net, job.interrupt())
            },
        );
        let downloaded = self.model.update(cx, |model, cx| model.enqueue(job, cx));
        self.progress = Progress::Downloading;
        self.download = Some(cx.spawn_in(window, async move |this, cx| {
            let ok = downloaded.await.is_ok();
            this.update_in(cx, |this, window, cx| {
                this.download = None;
                if ok {
                    this.load(window, cx);
                } else {
                    // The task centre reports the failure with git's output.
                    this.progress = Progress::Missing;
                    cx.notify();
                }
            })
            .ok();
        }));
        cx.notify();
    }

    #[expect(
        clippy::trivially_copy_pass_by_ref,
        reason = "`cx.subscribe` hands the event by reference"
    )]
    fn on_code_event(
        &mut self,
        _: Entity<CodeView>,
        event: &CodeViewEvent,
        cx: &mut Context<'_, Self>,
    ) {
        match event {
            CodeViewEvent::CursorMoved => {
                self.notice = None;
                self.follow_cursor(cx);
            }
            CodeViewEvent::FindChanged => {}
        }
        cx.notify();
    }

    /// Keeps `cursor_commit` the commit of the line under the cursor.
    fn follow_cursor(&mut self, cx: &mut Context<'_, Self>) {
        self.cursor_commit = self
            .code
            .read(cx)
            .cursor_line()
            .and_then(|line| self.attribution.commit_at(line));
    }

    /// Shows the commit of 0-based `line` in History and closes the sheet.
    pub(crate) fn show_commit_at(
        &mut self,
        line: usize,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(oid) = self.attribution.commit_at(line) else {
            return;
        };
        self.shut(window, cx);
        cx.dispatch_action(&crate::history::ShowCommit { oid });
    }

    /// The label of the highlighted entry of the open gutter menu (tests).
    pub fn gutter_menu_highlight(&self, cx: &App) -> Option<SharedString> {
        self.gutter_menu.as_ref()?.1.read(cx).highlighted_label()
    }

    /// Opens the menu of the commit of 0-based `line` at `position` (a right-click in the
    /// gutter).
    pub(crate) fn open_gutter_menu(
        &mut self,
        line: usize,
        position: gpui::Point<gpui::Pixels>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(oid) = self.attribution.commit_at(line) else {
            return;
        };
        // The menu hands focus back to the file when it closes, as a click there would.
        window.focus(&self.code.focus_handle(cx), cx);
        // A click in the gutter already shows the commit in History, so the menu holds
        // only what a click can't do.
        let menu = lycoris_ui::Menu::build(window, cx, move |menu| {
            menu.entry(lycoris_ui::MenuEntry::new("Copy SHA", move |_, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(oid.to_string()));
            }))
        });
        cx.subscribe(&menu, |this, _, _: &gpui::DismissEvent, cx| {
            this.gutter_menu = None;
            cx.notify();
        })
        .detach();
        self.gutter_menu = Some((position, menu));
        cx.notify();
    }

    fn show_commit(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if let Some(line) = self.code.read(cx).cursor_line() {
            self.show_commit_at(line, window, cx);
        }
    }

    /// Blames the file as it was before the commit of the line under the cursor.
    fn blame_prior(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(line) = self.code.read(cx).cursor_line() else {
            return;
        };
        let Some(chunk) = self.attribution.chunk_at(line) else {
            return;
        };
        let Some(previous) = chunk.commit.previous.clone() else {
            self.notice = Some(
                format!(
                    "{} is where these lines begin: there is no earlier version to blame.",
                    chunk.commit.oid.short(gutter::SHORT_ID)
                )
                .into(),
            );
            cx.notify();
            return;
        };
        // The line as the commit numbered it is the nearest place in its parent's version.
        let offset = u32::try_from(line + 1)
            .unwrap_or(u32::MAX)
            .saturating_sub(chunk.final_line);
        let landing = chunk.original_line.saturating_add(offset).saturating_sub(1) as usize;
        if self.back.len() == BACK_LIMIT {
            self.back.remove(0);
        }
        self.back.push(Place {
            target: self.target.clone(),
            line,
        });
        self.target = BlameTarget {
            path: previous.path,
            at: previous.commit,
        };
        self.start_line = landing;
        self.notice = None;
        self.load(window, cx);
    }

    /// Returns to the blame shown before the last "blame prior".
    fn go_back(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(place) = self.back.pop() else {
            return;
        };
        self.target = place.target;
        self.start_line = place.line;
        self.notice = None;
        self.load(window, cx);
    }

    /// The selected lines, 1-based.
    fn selected_lines(&self, cx: &App) -> Option<RangeInclusive<u32>> {
        let lines = self.code.read(cx).selected_lines()?;
        let first = u32::try_from(lines.start() + 1).ok()?;
        let last = u32::try_from(lines.end() + 1).ok()?;
        Some(first..=last)
    }

    /// Opens the history of the selected lines; that sheet takes this one's place.
    fn line_history(&mut self, cx: &mut Context<'_, Self>) {
        let Some(lines) = self.selected_lines(cx) else {
            return;
        };
        file_history::open_lines(self.target.path.clone(), Some(self.target.at), lines, cx);
    }

    /// Opens the blamed file in the external editor at the current cursor line.
    /// Returns `false` when the file path cannot be opened inside the working tree.
    pub fn open_in_editor(&self, cx: &mut App) -> bool {
        let Some(rel) = crate::goto::url::repository_path(&self.target.path.to_str_lossy()) else {
            return false;
        };
        let full = self.model.read(cx).path().join(rel);
        let line = self
            .code
            .read(cx)
            .cursor_line()
            .and_then(|zero_based| u32::try_from(zero_based + 1).ok())
            .or(Some(1));
        crate::integrations::open_in_editor(&full, line, cx).detach();
        true
    }

    /// Opens the file's history from the blamed commit.
    fn file_history(&mut self, cx: &mut Context<'_, Self>) {
        file_history::open(self.target.path.clone(), Some(self.target.at), cx);
    }

    /// Copies the link to the selected lines at the blamed commit, and says whether the
    /// commit is on GitHub yet.
    fn copy_permalink(&mut self, cx: &mut Context<'_, Self>) {
        let Some(lines) = self.selected_lines(cx) else {
            return;
        };
        let remote = self
            .model
            .read(cx)
            .snapshot()
            .and_then(|snapshot| github_remote(&snapshot.remotes));
        let Some(remote) = remote else {
            notices::post(
                NewNotice::info("This repository has no GitHub remote to link to"),
                cx,
            );
            return;
        };
        let at = self.target.at;
        let link = permalink::permalink(&remote, at, self.target.path.as_bstr(), &lines);
        cx.write_to_clipboard(ClipboardItem::new_string(link));
        let repository = Arc::clone(&self.repository);
        let pushed = cx.background_spawn(async move { repository.is_on_remote(at) });
        self.copy = Some(cx.spawn(async move |this, cx| {
            // A failed check leaves the plain message: the link itself is right either way.
            let pushed = pushed.await.unwrap_or(true);
            this.update(cx, |this, cx| {
                this.copy = None;
                let said = if pushed {
                    permalink::COPIED
                } else {
                    permalink::COPIED_NOT_PUSHED
                };
                notices::post(NewNotice::info(said), cx);
            })
            .ok();
        }));
    }

    fn open_bar(&mut self, bar: Bar, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.content != Content::Text {
            return;
        }
        self.bar = Some(bar);
        let field = match bar {
            Bar::Find => &self.find,
            Bar::GoToLine => &self.go_to,
        };
        field.update(cx, TextInput::select_all);
        window.focus(&field.focus_handle(cx), cx);
        cx.notify();
    }

    /// Closes the open field, clears the find matches and returns focus to the file.
    fn close_bar(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.bar.take() == Some(Bar::Find) {
            self.find.update(cx, |find, cx| find.set_text("", cx));
            self.code.update(cx, |code, cx| code.find("", cx));
        }
        window.focus(&self.code.focus_handle(cx), cx);
        cx.notify();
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
                self.code.update(cx, |code, cx| code.find(query, cx));
            }
            TextInputEvent::Confirmed => self.code.update(cx, CodeView::find_next),
            TextInputEvent::Cancelled => self.close_bar(window, cx),
            TextInputEvent::Focused | TextInputEvent::Blurred => {}
        }
    }

    fn on_go_to_event(
        &mut self,
        field: &Entity<TextInput>,
        event: &TextInputEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        match event {
            TextInputEvent::Confirmed => {
                let line = field.read(cx).text().trim().parse::<usize>().ok();
                let count = self.code.read(cx).line_count();
                match line {
                    Some(line) if count > 0 => {
                        let line = line.clamp(1, count);
                        self.code.update(cx, |code, cx| code.go_to_line(line, cx));
                        field.update(cx, |field, cx| field.set_error(None, cx));
                        self.close_bar(window, cx);
                    }
                    _ => field.update(cx, |field, cx| {
                        field.set_error(Some("Type a line number".into()), cx);
                    }),
                }
            }
            TextInputEvent::Cancelled => self.close_bar(window, cx),
            TextInputEvent::Changed | TextInputEvent::Focused | TextInputEvent::Blurred => {}
        }
    }

    /// Esc: closes the open field first, then the sheet.
    fn close(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.bar.is_some() {
            self.close_bar(window, cx);
            return;
        }
        self.shut(window, cx);
    }

    /// Closes the sheet. The blame stops here, not when the view is finally dropped: git is
    /// interrupted in this very update.
    fn shut(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.stream = None;
        self.read = None;
        file_history::close_if_shown(cx.entity_id(), window, cx);
    }

    /// The key that runs `action` here, for tooltips.
    fn shortcut(
        &self,
        action: &dyn gpui::Action,
        window: &Window,
        cx: &App,
    ) -> Option<SharedString> {
        shortcut_text(action, &self.code.focus_handle(cx), window, cx)
    }

    /// What the header says about the blame's progress.
    fn status(&self, cx: &App) -> String {
        match (&self.content, &self.progress) {
            (Content::Reading, _) => "Reading the file…".to_owned(),
            (Content::Text, Progress::Blaming) => format!(
                "Blaming… {} of {} lines",
                crate::numbers::count_of(self.attribution.known_lines(), cx),
                crate::numbers::count_of(self.attribution.line_count(), cx),
            ),
            (_, Progress::Downloading) => "Downloading file contents…".to_owned(),
            _ => String::new(),
        }
    }

    fn header(&self, window: &Window, cx: &mut Context<'_, Self>) -> AnyElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let back = self.shortcut(&Back, window, cx);
        let link = self.shortcut(&CopyPermalink, window, cx);
        let close = self.shortcut(&Close, window, cx);
        let has_text = self.content == Content::Text;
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
                IconButton::new("blame-back", IconName::ChevronLeft)
                    .size(IconButtonSize::Sm)
                    .disabled(self.back.is_empty())
                    .tooltip("Back to the later blame", back)
                    .on_click(cx.listener(|this, _, window, cx| this.go_back(window, cx))),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_baseline()
                    .gap_2()
                    .child(
                        div()
                            .debug_selector(|| "blame-title".into())
                            .min_w_0()
                            .truncate()
                            .type_style(typography.md_medium())
                            .text_color(colors.text_primary)
                            .child(format!("Blame {}", self.target.path.to_str_lossy())),
                    )
                    .child(
                        div()
                            .debug_selector(|| "blame-at".into())
                            .flex_none()
                            .font_family(typography.code_family.clone())
                            .type_style(typography.code_sm())
                            .text_color(colors.text_secondary)
                            .child(format!("at {}", self.target.at.short(gutter::SHORT_ID))),
                    )
                    .child(
                        div()
                            .debug_selector(|| "blame-status".into())
                            .min_w_0()
                            .truncate()
                            .type_style(typography.sm())
                            .text_color(colors.text_secondary)
                            .child(match &self.notice {
                                Some(notice) => notice.to_string(),
                                None => self.status(cx),
                            }),
                    ),
            )
            .child(
                Button::new("blame-file-history", "File history")
                    .ghost()
                    .size(ButtonSize::Sm)
                    .icon(IconName::History)
                    .on_click(cx.listener(|this, _, _, cx| this.file_history(cx))),
            )
            .child(
                IconButton::new("blame-open-editor", IconName::ExternalLink)
                    .size(IconButtonSize::Sm)
                    .disabled(!has_text)
                    .tooltip("Open in editor at this line", None)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.open_in_editor(cx);
                    })),
            )
            .child(
                IconButton::new("blame-copy-link", IconName::Link)
                    .size(IconButtonSize::Sm)
                    .disabled(!has_text)
                    .tooltip("Copy a link to these lines", link)
                    .on_click(cx.listener(|this, _, _, cx| this.copy_permalink(cx))),
            )
            .child(
                IconButton::new("blame-close", IconName::X)
                    .size(IconButtonSize::Sm)
                    .tooltip("Close", close)
                    .on_click(cx.listener(|this, _, window, cx| this.shut(window, cx))),
            )
            .into_any_element()
    }

    /// The find or go-to-line field under the header.
    fn bar(&self, bar: Bar, cx: &mut Context<'_, Self>) -> AnyElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let (field, status) = match bar {
            Bar::Find => (
                self.find.clone(),
                match self.code.read(cx).find_status() {
                    Some((_, 0)) => SharedString::from("No matches"),
                    Some((current, total)) => format!("{current} of {total}").into(),
                    None => SharedString::default(),
                },
            ),
            Bar::GoToLine => (
                self.go_to.clone(),
                format!(
                    "of {}",
                    crate::numbers::count_of(self.code.read(cx).line_count(), cx)
                )
                .into(),
            ),
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .py_1p5()
            .px_4()
            .border_b(metrics::HAIRLINE)
            .border_color(colors.border_subtle)
            .child(div().w_64().child(field))
            .child(
                div()
                    .debug_selector(|| "blame-bar-status".into())
                    .type_style(theme.typography.sm())
                    .font_features(lycoris_theme::Typography::tabular_features())
                    .text_color(colors.text_secondary)
                    .child(status),
            )
            .child(div().flex_1())
            .child(
                IconButton::new("blame-bar-close", IconName::X)
                    .size(IconButtonSize::Sm)
                    .tooltip("Close", Some("Esc".into()))
                    .on_click(cx.listener(|this, _, window, cx| this.close_bar(window, cx))),
            )
            .into_any_element()
    }

    /// The line under the header for a blame that stopped: what is missing and what to do.
    fn banner(&self, cx: &mut Context<'_, Self>) -> Option<AnyElement> {
        let theme = cx.theme();
        let colors = theme.colors;
        let (text, download) = match &self.progress {
            Progress::Missing => (
                SharedString::from(
                    "This clone downloads file contents only when they are needed, and the \
                     blame needs older versions of this file.",
                ),
                true,
            ),
            Progress::Failed(reason) => (reason.clone(), false),
            Progress::Idle | Progress::Blaming | Progress::Done | Progress::Downloading => {
                return None;
            }
        };
        Some(
            div()
                .debug_selector(|| "blame-banner".into())
                .flex()
                .flex_none()
                .items_center()
                .gap_3()
                .px_4()
                .py_2()
                .border_b(metrics::HAIRLINE)
                .border_color(colors.border_subtle)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .type_style(theme.typography.sm())
                        .text_color(colors.text_secondary)
                        .child(text),
                )
                .when(download, |banner| {
                    banner.child(
                        Button::new("blame-download", "Download and blame")
                            .size(ButtonSize::Sm)
                            .icon(IconName::Download)
                            .on_click(cx.listener(|this, _, window, cx| this.download(window, cx))),
                    )
                })
                .into_any_element(),
        )
    }

    fn body(&self, cx: &mut Context<'_, Self>) -> AnyElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let message = match &self.content {
            Content::Text => {
                return div()
                    .flex_1()
                    .min_h_0()
                    .child(self.code.clone())
                    .into_any_element();
            }
            Content::Reading => SharedString::default(),
            Content::Unavailable(reason) => reason.clone(),
        };
        div()
            .debug_selector(|| "blame-message".into())
            .flex()
            .flex_1()
            .min_h_0()
            .items_center()
            .justify_center()
            .bg(colors.bg_panel)
            .type_style(theme.typography.md())
            .text_color(colors.text_secondary)
            .child(message)
            .into_any_element()
    }
}

impl Focusable for BlameSheet {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for BlameSheet {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        self.cells_built.set(0);
        let theme = cx.theme();
        let colors = theme.colors;
        let appearance = theme.appearance;
        let typography = theme.typography.clone();
        let header = self.header(window, cx);
        let bar = self.bar.map(|bar| self.bar(bar, cx));
        let banner = self.banner(cx);
        let body = self.body(cx);
        let sheet = div()
            .id("blame-sheet")
            .debug_selector(|| "blame".into())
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
            .children(bar)
            .children(banner)
            .child(body);
        deferred(
            div()
                .id("blame-overlay")
                .key_context(CONTEXT)
                .track_focus(&self.focus_handle)
                .absolute()
                .inset_0()
                .bg(colors.scrim)
                .occlude()
                .on_action(cx.listener(|this, _: &ShowCommit, window, cx| {
                    this.show_commit(window, cx);
                }))
                .on_action(cx.listener(|this, _: &BlamePrior, window, cx| {
                    this.blame_prior(window, cx);
                }))
                .on_action(cx.listener(|this, _: &LineHistory, _, cx| this.line_history(cx)))
                .on_action(cx.listener(|this, _: &Back, window, cx| this.go_back(window, cx)))
                .on_action(cx.listener(|this, _: &CopyPermalink, _, cx| this.copy_permalink(cx)))
                .on_action(cx.listener(|this, _: &Find, window, cx| {
                    this.open_bar(Bar::Find, window, cx);
                }))
                .on_action(cx.listener(|this, _: &GoToLine, window, cx| {
                    this.open_bar(Bar::GoToLine, window, cx);
                }))
                .on_action(cx.listener(|this, _: &Close, window, cx| this.close(window, cx)))
                .child(sheet)
                .children(
                    self.gutter_menu
                        .as_ref()
                        .map(|(position, menu)| lycoris_ui::popover_at(*position, menu.clone())),
                ),
        )
    }
}
