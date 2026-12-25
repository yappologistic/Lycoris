//! [`FileHistorySheet`]: the commits that changed one file, or a range of its lines.
//!
//! It opens over the main window as a full sheet, like the blame sheet and the conflict
//! editor, with [`open`] (a file's history: from a file's menu in Changes, from the blame
//! sheet, and from the palette's "File history…", which asks for the file) or
//! [`open_lines`] (the history of a range of lines: `L` in the blame sheet, "Line history"
//! in a diff line's menu). Left is the list of commits, newest first, each with its
//! summary, short id, author and age, and the name the file had there when it differs
//! (the walk follows renames unless "Follow renames" is turned off). Right is the selected
//! commit's diff of the file, in the same pane every other diff uses. For a line range the
//! pane shows the commit's whole diff of the file, not only the range.
//!
//! # Keyboard
//!
//! In the list (`FileHistoryList`): Up, Down, Home and End select; Enter shows the commit
//! in History; `B` blames the file as it was at the commit. Esc closes (`FileHistory`).
//! A right click on a commit opens its menu: "Show in History", "Blame at this commit" and
//! "Copy SHA".
//!
//! # Threading and speed
//!
//! The walk is `git log` streaming through `stream`: commits are drawn as git prints
//! them (the first rows long before a deep history has been walked), in batches of at most
//! one redraw per frame, into a virtualized list. Closing the sheet, or opening another
//! over it, drops the stream and interrupts git at once. A partial clone that lacks old
//! contents is never fetched from on its own: the sheet offers the download.

pub mod actions;
mod from_diff;
pub mod picker;
pub(crate) mod stream;

use std::cell::Cell;
use std::ops::{Range, RangeInclusive};
use std::rc::Rc;
use std::sync::Arc;

use bstr::{BStr, BString, ByteSlice as _};
use gpui::{
    AnyElement, App, AppContext as _, ClipboardItem, Context, Entity, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, MouseButton, MouseDownEvent, ParentElement as _, Pixels,
    Point, Render, ScrollStrategy, SharedString, StatefulInteractiveElement as _, Styled as _,
    Task, UniformListScrollHandle, Window, deferred, div, prelude::FluentBuilder as _,
    uniform_list,
};
use lycoris_assets::IconName;
use lycoris_git::{FileCommit, FileLogOutcome, GitError, HistoryRead, Oid, Repository};
use lycoris_state::{NewNotice, RepositoryModel};
use lycoris_theme::{ActiveTheme as _, Elevation, metrics};
use lycoris_ui::{
    Button, ButtonSize, HoverFill as _, IconButton, IconButtonSize, Menu, MenuEntry,
    ScrollbarOverlay, StyledExt as _, popover_at,
};

pub use actions::{
    Blame, Close, Open, SelectFirst, SelectLast, SelectNext, SelectPrevious, ShowCommit,
    ToggleFollow,
};
pub(crate) use from_diff::LineTarget;
use stream::StreamTask;

use crate::clock::{self, Age};
use crate::commands::{Availability, Category, Command, CommandRegistry};
use crate::diff_pane::{DiffFile, DiffPane, DiffSource, shortcut_text};
use crate::navigation::in_main_window;
use crate::operations::active_model;
use crate::{AppState, Shell, blame, git_jobs, notices};

/// The sheet's key context.
const CONTEXT: &str = "FileHistory";
/// The commit list's key context.
const LIST_CONTEXT: &str = "FileHistoryList";

/// How many characters of a commit id a row shows.
const SHORT_ID: usize = 7;

/// What the sheet walks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Scope {
    /// Every commit that changed the file.
    File {
        /// Whether the walk continues under the file's earlier names.
        follow: bool,
    },
    /// The commits that changed these lines (1-based, both ends included) of the file as
    /// it is at the starting commit.
    Lines(RangeInclusive<u32>),
}

/// Where the walk stands.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Progress {
    /// git is walking; rows arrive.
    Reading,
    /// The list is complete.
    Done,
    /// The walk stopped at contents a partial clone has not downloaded.
    Missing,
    /// The missing contents are being downloaded.
    Downloading,
    /// There is nothing to list, or the walk failed: why.
    Stopped(SharedString),
}

/// The file history sheet (module docs).
pub struct FileHistorySheet {
    focus_handle: FocusHandle,
    list_focus: FocusHandle,
    model: Entity<RepositoryModel>,
    repository: Arc<Repository>,
    path: BString,
    at: Oid,
    scope: Scope,
    commits: Vec<FileCommit>,
    selected: Option<usize>,
    progress: Progress,
    scroll: UniformListScrollHandle,
    pane: Entity<DiffPane>,
    /// The running walk; dropping it interrupts git.
    stream: Option<StreamTask>,
    download: Option<Task<()>>,
    /// How many batches of commits the list has taken (tests: one per frame at most).
    batches_applied: usize,
    /// The rows the last frame drew (tests).
    drawn: Rc<Cell<Range<usize>>>,
    /// A commit's menu, open at a window position.
    row_menu: Option<(Point<Pixels>, Entity<Menu>)>,
}

impl std::fmt::Debug for FileHistorySheet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FileHistorySheet")
            .field("path", &self.path)
            .field("scope", &self.scope)
            .field("commits", &self.commits.len())
            .field("progress", &self.progress)
            .finish_non_exhaustive()
    }
}

/// Registers the file history commands and the action that works from anywhere.
pub(crate) fn init(cx: &mut App) {
    cx.on_action(|_: &Open, cx| picker::open(picker::Purpose::FileHistory, cx));
    let has_repository = Availability::When(Rc::new(|_, cx| {
        AppState::global(cx).workspace.read(cx).active(cx).is_some()
    }));
    let in_sheet = || Availability::InFocus;
    let commands = [
        Command::new(Open, "File history…", Category::History)
            .synonyms(&["log of a file", "follow file", "file log"])
            .available(has_repository),
        Command::new(
            ShowCommit,
            "Show the selected commit in History",
            Category::History,
        )
        .available(in_sheet()),
        Command::new(
            Blame,
            "Blame the file at the selected commit",
            Category::History,
        )
        .available(in_sheet()),
        Command::new(
            ToggleFollow,
            "Follow renames in the file history",
            Category::History,
        )
        .synonyms(&["git log --follow"])
        .available(in_sheet()),
        Command::new(Close, "Close file history", Category::History).available(in_sheet()),
    ];
    for command in commands {
        CommandRegistry::register(command, cx);
    }
}

/// The open repository of `model` and the commit to start at: `at`, or `HEAD`. `None`,
/// with a notice, when the repository has no commit yet; `None` when it is not open.
pub(crate) fn resolve(
    model: &Entity<RepositoryModel>,
    at: Option<Oid>,
    cx: &mut App,
) -> Option<(Arc<Repository>, Oid)> {
    let (repository, head) = {
        let model = model.read(cx);
        (
            model.repository().cloned()?,
            model.snapshot().and_then(|snapshot| snapshot.head.oid()),
        )
    };
    let Some(at) = at.or(head) else {
        notices::post(
            NewNotice::info("There are no commits yet, so there is no history to show"),
            cx,
        );
        return None;
    };
    Some((repository, at))
}

/// Closes the dialog layer only while it shows `sheet`: a dialog that replaced it stays.
pub(crate) fn close_if_shown(sheet: gpui::EntityId, window: &mut Window, cx: &mut App) {
    let Some(shell) = AppState::global(cx).shell() else {
        return;
    };
    let shown = shell
        .read(cx)
        .dialog()
        .is_some_and(|view| view.entity_id() == sheet);
    if shown {
        shell.update(cx, |shell, cx| shell.close_dialog(window, cx));
    }
}

/// Opens the history of `path` (relative to the working directory) of the active
/// repository, walking back from `at` (`HEAD` when `None`) and following renames. Returns
/// `false` when there is nothing to open it on. Safe from global handlers.
pub fn open(path: impl Into<BString>, at: Option<Oid>, cx: &mut App) -> bool {
    open_scope(path.into(), at, Scope::File { follow: true }, cx)
}

/// Opens the history of `lines` (1-based, both ends included) of `path` as it is at `at`
/// (`HEAD` when `None`). Returns `false` when there is nothing to open it on.
pub fn open_lines(
    path: impl Into<BString>,
    at: Option<Oid>,
    lines: RangeInclusive<u32>,
    cx: &mut App,
) -> bool {
    open_scope(path.into(), at, Scope::Lines(lines), cx)
}

fn open_scope(path: BString, at: Option<Oid>, scope: Scope, cx: &mut App) -> bool {
    let Some(model) = active_model(cx) else {
        return false;
    };
    let Some((repository, at)) = resolve(&model, at, cx) else {
        return false;
    };
    in_main_window(cx, move |window, cx| {
        Shell::open_dialog(window, cx, |window, cx| {
            FileHistorySheet::new(model, repository, path, at, scope, window, cx)
        });
    })
}

impl FileHistorySheet {
    fn new(
        model: Entity<RepositoryModel>,
        repository: Arc<Repository>,
        path: BString,
        at: Oid,
        scope: Scope,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let pane = cx.new(|cx| DiffPane::new(window, cx));
        let list_focus = cx.focus_handle();
        list_focus.focus(window, cx);
        let mut sheet = FileHistorySheet {
            focus_handle: cx.focus_handle(),
            list_focus,
            model,
            repository,
            path,
            at,
            scope,
            commits: Vec::new(),
            selected: None,
            progress: Progress::Reading,
            scroll: UniformListScrollHandle::new(),
            pane,
            stream: None,
            download: None,
            batches_applied: 0,
            drawn: Rc::new(Cell::new(0..0)),
            row_menu: None,
        };
        sheet.load(window, cx);
        sheet
    }

    /// The file whose history is walked, as it is named at the starting commit.
    pub fn path(&self) -> &BStr {
        self.path.as_bstr()
    }

    /// What is walked.
    pub fn scope(&self) -> &Scope {
        &self.scope
    }

    /// The commits read so far, newest first.
    pub fn commits(&self) -> &[FileCommit] {
        &self.commits
    }

    /// The selected row.
    pub fn selected(&self) -> Option<usize> {
        self.selected
    }

    /// Whether the list is complete.
    pub fn is_done(&self) -> bool {
        self.progress == Progress::Done
    }

    /// Whether the walk stopped at contents a partial clone has not downloaded.
    pub fn needs_download(&self) -> bool {
        self.progress == Progress::Missing
    }

    /// Why there is nothing to list or the walk stopped, when it did.
    pub fn stopped(&self) -> Option<&SharedString> {
        match &self.progress {
            Progress::Stopped(reason) => Some(reason),
            _ => None,
        }
    }

    /// How many batches of commits reached the list: each is one redraw.
    pub fn batches_applied(&self) -> usize {
        self.batches_applied
    }

    /// The rows the last frame drew.
    pub fn drawn_rows(&self) -> Range<usize> {
        let drawn = self.drawn.take();
        self.drawn.set(drawn.clone());
        drawn
    }

    /// The pane showing the selected commit's diff of the file.
    pub fn pane(&self) -> &Entity<DiffPane> {
        &self.pane
    }

    /// The read this sheet makes, as the engine names it.
    fn read(&self) -> HistoryRead {
        match &self.scope {
            Scope::File { follow } => HistoryRead::FileLog {
                path: self.path.clone(),
                at: self.at,
                follow: *follow,
            },
            Scope::Lines(lines) => HistoryRead::LineLog {
                path: self.path.clone(),
                at: self.at,
                lines: lines.clone(),
            },
        }
    }

    /// Starts the walk from the beginning.
    fn load(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.commits.clear();
        self.selected = None;
        self.progress = Progress::Reading;
        self.download = None;
        let repository = Arc::clone(&self.repository);
        let read = self.read();
        self.stream = Some(stream::spawn(
            window,
            cx,
            move |sink, interrupt| match read {
                HistoryRead::LineLog { path, at, lines } => repository.line_log(
                    path.as_bstr(),
                    at,
                    lines,
                    |commit| sink.push(commit),
                    interrupt,
                ),
                HistoryRead::FileLog { path, at, follow } => repository.file_log(
                    path.as_bstr(),
                    at,
                    follow,
                    |commit| sink.push(commit),
                    interrupt,
                ),
                // A sheet never reads a blame.
                HistoryRead::Blame { .. } => Ok(FileLogOutcome::Done),
            },
            Self::apply,
            Self::finish,
        ));
        cx.notify();
    }

    /// Takes one batch of commits: one redraw, however many git printed meanwhile.
    fn apply(&mut self, batch: Vec<FileCommit>, cx: &mut Context<'_, Self>) {
        self.commits.extend(batch);
        self.batches_applied += 1;
        if self.selected.is_none() {
            self.select(0, cx);
        }
        cx.notify();
    }

    fn finish(&mut self, result: Result<FileLogOutcome, GitError>, cx: &mut Context<'_, Self>) {
        let short = self.at.short(SHORT_ID);
        let path = self.path.to_str_lossy();
        self.progress = match result {
            Ok(FileLogOutcome::Done) if self.commits.is_empty() => Progress::Stopped(
                format!("No commit reachable from {short} changed {path}.").into(),
            ),
            Ok(FileLogOutcome::Done) => Progress::Done,
            Ok(FileLogOutcome::NotFound) => {
                Progress::Stopped(format!("{path} doesn't exist in {short}.").into())
            }
            Ok(FileLogOutcome::OutOfRange { lines }) => Progress::Stopped(
                format!(
                    "{path} has only {} lines in {short}.",
                    crate::numbers::count_of(lines as usize, cx)
                )
                .into(),
            ),
            Ok(FileLogOutcome::MissingObjects) => Progress::Missing,
            // The sheet let go of this walk; whatever replaced it reports for itself.
            Err(GitError::Cancelled { .. }) => return,
            Err(error) => Progress::Stopped(format!("Reading the history failed: {error}").into()),
        };
        cx.notify();
    }

    /// Downloads what the walk lacks in a partial clone and walks again.
    fn download(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.progress != Progress::Missing {
            return;
        }
        let read = self.read();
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

    /// Selects row `index` and shows that commit's diff of the file.
    fn select(&mut self, index: usize, cx: &mut Context<'_, Self>) {
        let Some(commit) = self.commits.get(index) else {
            return;
        };
        if self.selected == Some(index) {
            return;
        }
        self.selected = Some(index);
        self.scroll.scroll_to_item(index, ScrollStrategy::Nearest);
        let mut file = DiffFile::new(DiffSource::Commit(commit.oid), commit.path.clone());
        file.old_path.clone_from(&commit.previous_path);
        let model = self.model.clone();
        self.pane.update(cx, |pane, cx| pane.show(&model, file, cx));
        cx.notify();
    }

    fn step(&mut self, forward: bool, cx: &mut Context<'_, Self>) {
        let Some(last) = self.commits.len().checked_sub(1) else {
            return;
        };
        let next = match self.selected {
            Some(selected) if forward => (selected + 1).min(last),
            Some(selected) => selected.saturating_sub(1),
            None => 0,
        };
        self.select(next, cx);
    }

    fn select_last(&mut self, cx: &mut Context<'_, Self>) {
        if let Some(last) = self.commits.len().checked_sub(1) {
            self.select(last, cx);
        }
    }

    fn selected_commit(&self) -> Option<&FileCommit> {
        self.commits.get(self.selected?)
    }

    /// Shows the selected commit in History and closes the sheet.
    /// The label of the highlighted entry of the open commit menu (tests).
    pub fn row_menu_highlight(&self, cx: &App) -> Option<SharedString> {
        self.row_menu.as_ref()?.1.read(cx).highlighted_label()
    }

    /// Selects commit `index` and opens its menu at `position` (window coordinates).
    fn open_row_menu(
        &mut self,
        index: usize,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.select(index, cx);
        let Some(oid) = self.selected_commit().map(|commit| commit.oid) else {
            return;
        };
        let sheet = cx.weak_entity();
        let menu = Menu::build(window, cx, move |menu| {
            let (show, blame) = (sheet.clone(), sheet);
            menu.entry(MenuEntry::new("Show in History", move |window, cx| {
                show.update(cx, |this, cx| this.show_commit(window, cx))
                    .ok();
            }))
            .entry(MenuEntry::new("Blame at this commit", move |_, cx| {
                blame.update(cx, Self::blame).ok();
            }))
            .separator()
            .entry(MenuEntry::new("Copy SHA", move |_, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(oid.to_string()));
            }))
        });
        cx.subscribe(&menu, |this, _, _: &gpui::DismissEvent, cx| {
            this.row_menu = None;
            cx.notify();
        })
        .detach();
        self.row_menu = Some((position, menu));
        cx.notify();
    }

    fn show_commit(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(oid) = self.selected_commit().map(|commit| commit.oid) else {
            return;
        };
        self.shut(window, cx);
        cx.dispatch_action(&crate::history::ShowCommit { oid });
    }

    /// Blames the file as it was at the selected commit; that sheet takes this one's place.
    fn blame(&mut self, cx: &mut Context<'_, Self>) {
        let Some(commit) = self.selected_commit() else {
            return;
        };
        blame::open(commit.path.clone(), Some(commit.oid), None, cx);
    }

    /// Turns following renames on or off and walks again.
    fn toggle_follow(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Scope::File { follow } = &mut self.scope else {
            return;
        };
        *follow = !*follow;
        self.load(window, cx);
    }

    /// Closes the sheet. The walk stops here, not when the view is finally dropped.
    fn shut(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.stream = None;
        close_if_shown(cx.entity_id(), window, cx);
    }

    fn title(&self) -> String {
        let path = self.path.to_str_lossy();
        match &self.scope {
            Scope::File { .. } => format!("History of {path}"),
            Scope::Lines(lines) if lines.start() == lines.end() => {
                format!("History of line {} of {path}", lines.start())
            }
            Scope::Lines(lines) => {
                format!(
                    "History of lines {}\u{2013}{} of {path}",
                    lines.start(),
                    lines.end()
                )
            }
        }
    }

    fn status(&self, cx: &App) -> String {
        let count = match self.commits.len() {
            1 => "1 commit".to_owned(),
            count => format!("{} commits", crate::numbers::count_of(count, cx)),
        };
        match &self.progress {
            Progress::Reading if self.commits.is_empty() => "Reading the history…".to_owned(),
            Progress::Reading => format!("Reading… {count}"),
            Progress::Downloading => "Downloading file contents…".to_owned(),
            Progress::Done | Progress::Missing => count,
            Progress::Stopped(_) => String::new(),
        }
    }

    fn header(&self, window: &Window, cx: &mut Context<'_, Self>) -> AnyElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let close = shortcut_text(&Close, &self.list_focus, window, cx);
        let follow = match self.scope {
            Scope::File { follow } => Some(follow),
            Scope::Lines(_) => None,
        };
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
                            .debug_selector(|| "file-history-title".into())
                            .min_w_0()
                            .truncate()
                            .type_style(typography.md_medium())
                            .text_color(colors.text_primary)
                            .child(self.title()),
                    )
                    .child(
                        div()
                            .debug_selector(|| "file-history-status".into())
                            .flex_none()
                            .type_style(typography.sm())
                            .text_color(colors.text_secondary)
                            .child(self.status(cx)),
                    ),
            )
            .children(follow.map(|follow| {
                Button::new("file-history-follow", "Follow renames")
                    .ghost()
                    .size(ButtonSize::Sm)
                    .when(follow, |button| button.icon(IconName::Check))
                    .tooltip(
                        if follow {
                            "The history continues under the file's earlier names"
                        } else {
                            "The history stops where the file got this name"
                        },
                        None,
                    )
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_follow(window, cx)))
            }))
            .child(
                Button::new("file-history-blame", "Blame")
                    .ghost()
                    .size(ButtonSize::Sm)
                    .disabled(self.selected.is_none())
                    .on_click(cx.listener(|this, _, _, cx| this.blame(cx))),
            )
            .child(
                IconButton::new("file-history-close", IconName::X)
                    .size(IconButtonSize::Sm)
                    .tooltip("Close", close)
                    .on_click(cx.listener(|this, _, window, cx| this.shut(window, cx))),
            )
            .into_any_element()
    }

    /// The line under the header for a walk that stopped at missing contents.
    fn banner(&self, cx: &mut Context<'_, Self>) -> Option<AnyElement> {
        if self.progress != Progress::Missing {
            return None;
        }
        let theme = cx.theme();
        let colors = theme.colors;
        Some(
            div()
                .debug_selector(|| "file-history-banner".into())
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
                        .child(
                            "This clone downloads file contents only when they are needed, and \
                             the rest of this history needs older versions of the file.",
                        ),
                )
                .child(
                    Button::new("file-history-download", "Download and continue")
                        .size(ButtonSize::Sm)
                        .icon(IconName::Download)
                        .on_click(cx.listener(|this, _, window, cx| this.download(window, cx))),
                )
                .into_any_element(),
        )
    }

    /// The rows of `range`.
    fn rows(&self, range: Range<usize>, cx: &mut Context<'_, Self>) -> Vec<AnyElement> {
        self.drawn.set(range.clone());
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let height = theme.two_line_row_height();
        let padding = theme.row_text_inset();
        let now = clock::now();
        range
            .filter_map(|index| {
                let commit = self.commits.get(index)?;
                let selected = self.selected == Some(index);
                let renamed = commit
                    .previous_path
                    .as_ref()
                    .map(|previous| format!("was {}", previous.to_str_lossy()));
                Some(
                    div()
                        .id(("file-history-row", index))
                        .debug_selector(move || format!("file-history-row-{index}"))
                        .flex()
                        .flex_col()
                        .justify_center()
                        .gap_0p5()
                        .w_full()
                        .h(height)
                        .px(padding)
                        .when(selected, |row| row.bg(colors.accent_subtle))
                        .hover_fill((!selected).then_some(colors.hover_panel))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.list_focus.focus(window, cx);
                            this.select(index, cx);
                        }))
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                                window.prevent_default();
                                cx.stop_propagation();
                                this.list_focus.focus(window, cx);
                                this.open_row_menu(index, event.position, window, cx);
                            }),
                        )
                        .child(
                            div()
                                .flex()
                                .items_baseline()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .type_style(typography.md())
                                        .text_color(colors.text_primary)
                                        .child(commit.summary.to_str_lossy().into_owned()),
                                )
                                .child(
                                    div()
                                        .flex_none()
                                        .type_style(typography.sm())
                                        .text_color(colors.text_tertiary)
                                        .child(Age::short("age", commit.author_time).seen_at(now)),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_baseline()
                                .gap_2()
                                .type_style(typography.sm())
                                .text_color(colors.text_secondary)
                                .child(
                                    div()
                                        .flex_none()
                                        .font_family(typography.code_family.clone())
                                        .type_style(typography.code_sm())
                                        .child(commit.oid.short(SHORT_ID)),
                                )
                                .child(
                                    div()
                                        .flex_none()
                                        .max_w_1_2()
                                        .truncate()
                                        .child(commit.author.to_str_lossy().into_owned()),
                                )
                                .children(renamed.map(|renamed| {
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_color(colors.text_tertiary)
                                        .child(renamed)
                                })),
                        )
                        .into_any_element(),
                )
            })
            .collect()
    }

    fn list(&self, cx: &mut Context<'_, Self>) -> AnyElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let message = match &self.progress {
            Progress::Stopped(reason) => Some(reason.clone()),
            _ => None,
        };
        div()
            .id("file-history-list")
            .key_context(LIST_CONTEXT)
            .track_focus(&self.list_focus)
            .relative()
            .flex_none()
            .w(metrics::FILE_HISTORY_LIST_WIDTH)
            .h_full()
            .border_r(metrics::HAIRLINE)
            .border_color(colors.border_subtle)
            .bg(colors.bg_panel)
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| this.step(true, cx)))
            .on_action(cx.listener(|this, _: &SelectPrevious, _, cx| this.step(false, cx)))
            .on_action(cx.listener(|this, _: &SelectFirst, _, cx| this.select(0, cx)))
            .on_action(cx.listener(|this, _: &SelectLast, _, cx| this.select_last(cx)))
            .child(
                uniform_list(
                    "file-history-rows",
                    self.commits.len(),
                    cx.processor(|this, range: Range<usize>, _, cx| this.rows(range, cx)),
                )
                .track_scroll(&self.scroll)
                .size_full(),
            )
            .child(ScrollbarOverlay::new(
                "file-history-scrollbar",
                self.scroll.0.borrow().base_handle.clone(),
            ))
            .children(message.map(|message| {
                div()
                    .debug_selector(|| "file-history-message".into())
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .p_4()
                    .type_style(theme.typography.md())
                    .text_color(colors.text_secondary)
                    .child(message)
            }))
            .into_any_element()
    }
}

impl Focusable for FileHistorySheet {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for FileHistorySheet {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let appearance = theme.appearance;
        let typography = theme.typography.clone();
        let header = self.header(window, cx);
        let banner = self.banner(cx);
        let list = self.list(cx);
        let sheet = div()
            .id("file-history-sheet")
            .debug_selector(|| "file-history".into())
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
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(header)
            .children(banner)
            .child(
                div().flex().flex_1().min_h_0().child(list).child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .bg(colors.bg_panel)
                        .child(self.pane.clone()),
                ),
            );
        deferred(
            div()
                .id("file-history-overlay")
                .key_context(CONTEXT)
                .track_focus(&self.focus_handle)
                .absolute()
                .inset_0()
                .bg(colors.scrim)
                .occlude()
                .on_action(cx.listener(|this, _: &ShowCommit, window, cx| {
                    this.show_commit(window, cx);
                }))
                .on_action(cx.listener(|this, _: &Blame, _, cx| this.blame(cx)))
                .on_action(cx.listener(|this, _: &ToggleFollow, window, cx| {
                    this.toggle_follow(window, cx);
                }))
                .on_action(cx.listener(|this, _: &Close, window, cx| this.shut(window, cx)))
                .child(sheet)
                .children(
                    self.row_menu
                        .as_ref()
                        .map(|(position, menu)| popover_at(*position, menu.clone())),
                ),
        )
    }
}
