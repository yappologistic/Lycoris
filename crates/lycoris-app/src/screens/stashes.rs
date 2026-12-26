//! The Stashes screen and the stash commands.
//!
//! - **List** (360 px): every stash of the active repository, newest first, as 56 px
//!   two-line rows: the message (git's automatic "WIP on `<branch>`" in a quieter colour) over
//!   the branch, the age and the number of files. ↑/↓ move the selection; Enter applies and
//!   Delete drops the selected stash.
//! - **Detail**: the selected stash's title and actions (Apply stash, Pop, Drop, Create branch
//!   from stash…), its files, and the selected file's diff in the shared [`DiffPane`].
//! - **Stashing**: `Ctrl+Shift+S` stashes every change at once, untracked files included;
//!   the palette's "Stash with message…" asks for a message first.
//!
//! Pop and drop are undoable (the notice's Undo and `Ctrl+Z`). Conflicts from applying a
//! stash show in the operation banner like any other conflict. The writes live in [`write`].
//!
//! # Threading
//!
//! The list comes from the repository snapshot. Each stash's file list is read once, off the
//! UI thread: the stash commit's changed files against the commit it was made on, from their
//! two trees without building any patch (`RepositoryModel::commit_files`, cached per commit),
//! plus, when the stash holds untracked files (`Stash::has_untracked`), those files against
//! nothing (`RepositoryModel::diff` of `DiffTarget::StashUntracked`: git keeps them in the
//! stash's third parent). The selected stash's list is read first. Only the selected file's
//! patch is built, by the [`DiffPane`]. The tasks live in a field keyed by stash.

mod actions;
mod dialogs;
mod entry;
mod write;

/// Pops the stash `stash` in `model`'s repository, recorded for Undo, with the Stashes
/// screen's notices (the branch switch's "Restore stash" uses it).
pub(crate) fn pop_stash(model: &Entity<RepositoryModel>, stash: Oid, cx: &mut App) {
    write::apply(model, stash, StashUse::Pop, cx);
}

use std::collections::HashMap;
use std::rc::Rc;

use bstr::{BString, ByteSlice as _};
use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable, InteractiveElement as _,
    IntoElement, MouseButton, MouseDownEvent, ParentElement as _, Pixels, Point, Render,
    ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Task,
    WeakEntity, Window, div, prelude::FluentBuilder as _,
};
use lycoris_diff::{Diff, FileStatus};
use lycoris_git::{ChangedFile, DiffRequest, DiffTarget, Oid, StashUse};
use lycoris_state::{RefreshScope, RepositoryModel};
use lycoris_theme::{ActiveTheme as _, Typography, metrics};
use lycoris_ui::{
    Button, Counter, EmptyState, FileChange, HoverFill as _, KeyHint, LazyRow, ListRow, Menu,
    MenuEntry, Placeholder, RowSelection, ScrollbarOverlay, Spinner, Splitter, StatusLetter,
    StyledExt as _, menu_actions, popover_at,
};

pub use actions::CompareWithWorkingTree;
pub use actions::{
    ApplySelected, BranchFromSelected, DropSelected, PopSelected, Show, StashAll, StashWithMessage,
};
pub use dialogs::{BranchFromStashDialog, StashMessageDialog};
pub use entry::StashEntry;
pub(crate) use write::{stash_files as stash_selected_files, stash_staged};

use super::Screen;
use super::branches::row::now_seconds;
use crate::clock::Age;
use crate::commands::{Availability, Category, Command, CommandRegistry};
use crate::diff_pane::shortcut_text;
use crate::navigation::in_main_window;
use crate::panes::{self, ContextMenu, Pane};
use crate::repositories::RepositoryGate;
use crate::{
    ActiveRepository, AppState, DiffFile, DiffPane, DiffPaneEvent, DiffSource, Shell, keymap,
};

/// The id of the splitter that resizes the stash list; its width is remembered under it
/// (`crate::ui_state::pane_width`).
const LIST_SPLITTER: &str = "stashes-splitter";

/// Registers the stash actions that work from anywhere and the palette commands.
pub(crate) fn init(cx: &mut App) {
    cx.on_action(|_: &Show, cx| {
        crate::navigate(Screen::Stashes, cx);
    });
    cx.on_action(|_: &StashAll, cx| {
        if let Some(model) = model_with_changes(cx) {
            write::stash_all(&model, None, cx);
        }
    });
    cx.on_action(|_: &StashWithMessage, cx| {
        let Some(model) = model_with_changes(cx) else {
            return;
        };
        in_main_window(cx, move |window, cx| {
            Shell::open_dialog(window, cx, |window, cx| {
                StashMessageDialog::new(model, window, cx)
            });
        });
    });
    let has_changes = Availability::When(Rc::new(|_, cx| model_with_changes(cx).is_some()));
    let has_repository = Availability::When(Rc::new(|_, cx| {
        AppState::global(cx).workspace.read(cx).active(cx).is_some()
    }));
    for command in [
        Command::new(Show, "Show stashes", Category::Stashes)
            .synonyms(&["stash list", "stashes"])
            .available(has_repository),
        Command::new(StashAll, "Stash all changes", Category::Stashes)
            .synonyms(&["stash", "save changes", "shelve"])
            .available(has_changes.clone()),
        Command::new(StashWithMessage, "Stash with message…", Category::Stashes)
            .synonyms(&["stash", "shelve"])
            .available(has_changes),
        Command::new(ApplySelected, "Apply stash", Category::Stashes)
            .synonyms(&["unstash", "restore stash"])
            .available(Availability::InFocus),
        Command::new(PopSelected, "Pop stash", Category::Stashes)
            .synonyms(&["unstash", "restore stash"])
            .available(Availability::InFocus),
        Command::new(DropSelected, "Drop stash", Category::Stashes)
            .synonyms(&["delete stash", "remove stash"])
            .available(Availability::InFocus),
        Command::new(
            BranchFromSelected,
            "Create branch from stash…",
            Category::Stashes,
        )
        .synonyms(&["stash branch"])
        .available(Availability::InFocus),
        Command::new(
            CompareWithWorkingTree,
            "Compare stash with working tree",
            Category::Stashes,
        )
        .synonyms(&["stash diff", "what changed since the stash"])
        .available(Availability::InFocus),
    ] {
        CommandRegistry::register(command, cx);
    }
}

/// The active repository's model, when it is open and has changes to stash.
fn model_with_changes(cx: &App) -> Option<Entity<RepositoryModel>> {
    let model = AppState::global(cx).workspace.read(cx).active(cx)?;
    let changed = model
        .read(cx)
        .snapshot()
        .is_some_and(|snapshot| !snapshot.status.entries.is_empty());
    changed.then(|| model.clone())
}

/// One file of a stash.
#[derive(Clone, Debug, PartialEq, Eq)]
struct StashFile {
    path: BString,
    /// The path before a rename, so the diff pairs the two sides.
    old_path: Option<BString>,
    change: FileChange,
    /// Where its diff comes from: the stash itself, or (an untracked file) the stash's
    /// untracked files, against nothing.
    source: DiffSource,
}

/// A stash's file list.
#[derive(Clone, Debug)]
enum Files {
    Loading,
    Loaded(Rc<Vec<StashFile>>),
    Failed(SharedString),
}

/// The Stashes screen's view.
pub struct StashesScreen {
    focus_handle: FocusHandle,
    active: ActiveRepository,
    entries: Vec<StashEntry>,
    selected: Option<Oid>,
    files: HashMap<Oid, Files>,
    file_tasks: HashMap<Oid, Task<()>>,
    selected_file: Option<BString>,
    diff_pane: Entity<DiffPane>,
    scroll: ScrollHandle,
    list_width: Pixels,
    /// The open stash menu (right click, Shift+F10) and where it opened.
    row_menu: Option<(Point<Pixels>, Entity<Menu>)>,
    /// The stash shown against the working tree rather than against the commit it was made
    /// on ("Compare with working tree"), with the commit holding the working tree as it was
    /// when the comparison was asked for.
    compared: Option<Compared>,
    compare_task: Option<Task<()>>,
    _diff_events: Subscription,
}

/// A stash being compared with the working tree.
struct Compared {
    stash: Oid,
    /// What differs between the two; the stash's own files stay in `files`.
    files: Files,
}

impl std::fmt::Debug for StashesScreen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StashesScreen")
            .field("entries", &self.entries.len())
            .field("selected", &self.selected)
            .field("selected_file", &self.selected_file)
            .finish_non_exhaustive()
    }
}

impl StashesScreen {
    /// The screen for the active repository, selecting its newest stash.
    pub fn new(window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let active = ActiveRepository::new(RefreshScope::STASHES, window, cx, |this, _, cx| {
            this.refresh(cx);
        });
        let diff_pane = cx.new(|cx| DiffPane::new(window, cx));
        let diff_events = cx.subscribe(&diff_pane, |this, _, event, cx| match event {
            DiffPaneEvent::NextFile => this.move_file(1, cx),
            DiffPaneEvent::PreviousFile => this.move_file(-1, cx),
            DiffPaneEvent::Loaded => {}
        });
        let mut screen = Self {
            focus_handle: cx.focus_handle(),
            active,
            entries: Vec::new(),
            selected: None,
            files: HashMap::new(),
            file_tasks: HashMap::new(),
            selected_file: None,
            diff_pane,
            scroll: ScrollHandle::new(),
            list_width: crate::ui_state::pane_width(
                LIST_SPLITTER,
                metrics::STASH_LIST_WIDTH,
                (metrics::STASH_LIST_MIN_WIDTH, metrics::STASH_LIST_MAX_WIDTH),
                cx,
            ),
            row_menu: None,
            compared: None,
            compare_task: None,
            _diff_events: diff_events,
        };
        screen.refresh(cx);
        let weak = cx.weak_entity();
        panes::register(cx, move |screen: &Self, cx| screen.panes(&weak, cx));
        screen
    }

    /// The splitter between the stash list and the detail, which resizes the list.
    fn splitter(&self) -> Splitter {
        Splitter::new(LIST_SPLITTER, gpui::Axis::Horizontal, self.list_width)
            .range(metrics::STASH_LIST_MIN_WIDTH, metrics::STASH_LIST_MAX_WIDTH)
    }

    /// The screen's panes for F6 and Ctrl+9 / Ctrl+8 (`panes::register`): the stash list
    /// (resizable), then the selected file's diff while one is shown.
    fn panes(&self, screen: &WeakEntity<Self>, cx: &App) -> Vec<Pane> {
        let screen = screen.clone();
        let list =
            Pane::new("Stashes", self.focus_handle.clone()).resizable(move |delta, _, cx| {
                screen
                    .update(cx, |screen, cx| {
                        screen.list_width = screen.splitter().nudge(delta);
                        crate::ui_state::remember_pane_width(LIST_SPLITTER, screen.list_width, cx);
                        cx.notify();
                    })
                    .ok();
            });
        let mut panes = vec![list];
        if self.selected_file.is_some() {
            panes.push(Pane::new("Diff", self.diff_pane.focus_handle(cx)));
        }
        panes
    }

    /// Opens the stash menu for `oid` at `position` (window coordinates): the same commands
    /// as the detail's buttons.
    fn open_row_menu(
        &mut self,
        oid: Oid,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.select(oid, cx);
        let screen = cx.weak_entity();
        let compare_label = self.compare_label();
        let apply_key = shortcut_text(&ApplySelected, &self.focus_handle, window, cx);
        let drop_key = shortcut_text(&DropSelected, &self.focus_handle, window, cx);
        let menu = Menu::build(window, cx, |menu| {
            let run = |f: fn(&mut Self, &mut Window, &mut Context<'_, Self>)| {
                let screen = screen.clone();
                move |window: &mut Window, cx: &mut App| {
                    screen.update(cx, |screen, cx| f(screen, window, cx)).ok();
                }
            };
            let mut apply = MenuEntry::new(
                "Apply stash",
                run(|screen, _, cx| screen.apply(StashUse::Apply, cx)),
            );
            if let Some(key) = apply_key {
                apply = apply.shortcut(key);
            }
            let mut drop =
                MenuEntry::new("Drop", run(|screen, _, cx| screen.drop_selected(cx))).destructive();
            if let Some(key) = drop_key {
                drop = drop.shortcut(key);
            }
            menu.entry(apply)
                .entry(MenuEntry::new(
                    "Pop",
                    run(|screen, _, cx| screen.apply(StashUse::Pop, cx)),
                ))
                .entry(MenuEntry::new(
                    "Create branch from stash…",
                    run(Self::branch_from_selected),
                ))
                .entry(MenuEntry::new(
                    compare_label,
                    run(|screen, _, cx| screen.toggle_compare(cx)),
                ))
                .separator()
                .entry(drop)
        });
        cx.subscribe(&menu, |this, _, _: &gpui::DismissEvent, cx| {
            this.row_menu = None;
            cx.notify();
        })
        .detach();
        self.row_menu = Some((position, menu));
        cx.notify();
    }

    /// Shift+F10 or Menu in the list: the selected stash's menu, below its row.
    fn open_row_menu_from_keyboard(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(oid) = self
            .selected
            .or_else(|| self.entries.first().map(|entry| entry.oid))
        else {
            return;
        };
        let Some(index) = self.entries.iter().position(|entry| entry.oid == oid) else {
            return;
        };
        self.scroll.scroll_to_item(index);
        let Some(row) = self.scroll.bounds_for_item(index) else {
            return;
        };
        let position = gpui::point(row.left() + metrics::KEYBOARD_MENU_INSET, row.bottom());
        self.open_row_menu(oid, position, window, cx);
    }

    /// The stashes listed, newest first.
    pub fn entries(&self) -> &[StashEntry] {
        &self.entries
    }

    /// The selected stash.
    pub fn selected(&self) -> Option<&StashEntry> {
        let oid = self.selected?;
        self.entries.iter().find(|entry| entry.oid == oid)
    }

    /// The selected stash's files, once read.
    pub fn selected_files(&self) -> Option<Vec<BString>> {
        match self.listed_files(self.selected?)? {
            Files::Loaded(files) => Some(files.iter().map(|file| file.path.clone()).collect()),
            Files::Loading | Files::Failed(_) => None,
        }
    }

    /// The file whose diff the pane shows.
    pub fn selected_file(&self) -> Option<&BString> {
        self.selected_file.as_ref()
    }

    /// The diff pane.
    pub fn diff_pane(&self) -> &Entity<DiffPane> {
        &self.diff_pane
    }

    /// Whether the selected stash is shown against the working tree.
    pub fn is_comparing(&self) -> bool {
        self.compared
            .as_ref()
            .is_some_and(|compared| Some(compared.stash) == self.selected)
    }

    /// The files the detail lists for stash `oid`: those of the comparison while it is
    /// compared, else its own.
    fn listed_files(&self, oid: Oid) -> Option<&Files> {
        match &self.compared {
            Some(compared) if compared.stash == oid => Some(&compared.files),
            _ => self.files.get(&oid),
        }
    }

    /// What the compare command is called right now.
    fn compare_label(&self) -> &'static str {
        if self.is_comparing() {
            "Show the stash's own changes"
        } else {
            "Compare with working tree"
        }
    }

    /// The compare button's short label: the header holds five actions beside the title on a
    /// laptop window, so the full name ([`Self::compare_label`]) is its tooltip.
    fn compare_button_label(&self) -> &'static str {
        if self.is_comparing() {
            "Stash only"
        } else {
            "Compare"
        }
    }

    /// "Compare with working tree": shows what applying the selected stash's state would
    /// change back, as the difference from the stash to the working tree (`git diff
    /// <stash>`); a second time goes back to the stash's own changes.
    ///
    /// The working tree is read once, as a commit (`Repository::worktree_snapshot`, on the
    /// write queue), so the file list and every file's diff show the same moment.
    pub fn toggle_compare(&mut self, cx: &mut Context<'_, Self>) {
        let (Some(model), Some(stash)) = (self.active.model(cx).cloned(), self.selected_stash())
        else {
            return;
        };
        if self.is_comparing() {
            self.end_compare(cx);
            return;
        }
        if self.compare_task.is_some() {
            return;
        }
        let job = lycoris_state::Job::local("Reading the working tree", |job| {
            job.repository().worktree_snapshot()
        })
        .quiet();
        let snapshot = model.update(cx, |model, cx| model.enqueue(job, cx));
        self.compare_task = Some(cx.spawn(async move |this, cx| {
            let worktree = match snapshot.await {
                Ok(outcome) => outcome.value,
                Err(error) => {
                    let _ = this.update(cx, |this, cx| {
                        this.compare_failed(&model, &error.to_string(), cx);
                    });
                    return;
                }
            };
            let target = DiffTarget::Range {
                from: stash,
                to: worktree,
            };
            let read = model.update(cx, |model, cx| model.diff(DiffRequest::new(target), cx));
            let read = read.await;
            let _ = this.update(cx, |this, cx| match read {
                Ok(diff) => {
                    this.compare_task = None;
                    let source = DiffSource::Range {
                        from: stash,
                        to: worktree,
                    };
                    let files = Files::Loaded(Rc::new(stash_files(&diff, &source)));
                    this.compared = Some(Compared { stash, files });
                    this.keep_file(stash, cx);
                }
                Err(error) => this.compare_failed(&model, &error.to_string(), cx),
            });
        }));
        cx.notify();
    }

    fn compare_failed(
        &mut self,
        model: &Entity<RepositoryModel>,
        error: &str,
        cx: &mut Context<'_, Self>,
    ) {
        self.compare_task = None;
        cx.notify();
        let repo = model.read(cx).id;
        crate::notices::post(
            lycoris_state::NewNotice::error("Couldn't compare the stash with the working tree")
                .detail(error.to_owned())
                .scope(repo),
            cx,
        );
    }

    /// Goes back to the compared stash's own changes.
    fn end_compare(&mut self, cx: &mut Context<'_, Self>) {
        self.compare_task = None;
        if let Some(compared) = self.compared.take()
            && self.selected == Some(compared.stash)
        {
            self.keep_file(compared.stash, cx);
        }
        cx.notify();
    }

    /// Shows the file shown so far from the files now listed for stash `oid`, or the first one
    /// when it is not among them.
    fn keep_file(&mut self, oid: Oid, cx: &mut Context<'_, Self>) {
        let kept = match self.listed_files(oid) {
            Some(Files::Loaded(files)) => files
                .iter()
                .map(|file| &file.path)
                .find(|path| Some(*path) == self.selected_file.as_ref())
                .cloned(),
            _ => None,
        };
        self.selected_file = kept.or_else(|| self.first_file(oid));
        self.show_file(cx);
        cx.notify();
    }

    /// Selects the stash `oid`, showing its first file.
    pub fn select(&mut self, oid: Oid, cx: &mut Context<'_, Self>) {
        if self.selected == Some(oid) {
            return;
        }
        // A comparison belongs to the stash it was asked for.
        self.compared = None;
        self.compare_task = None;
        self.selected = Some(oid);
        self.selected_file = self.first_file(oid);
        if let Some(index) = self.entries.iter().position(|entry| entry.oid == oid) {
            self.scroll.scroll_to_item(index);
        }
        self.show_file(cx);
        cx.notify();
    }

    /// Re-reads the list from the snapshot, keeping the selection (or the position of a
    /// stash that went away) and reading file lists not read yet.
    fn refresh(&mut self, cx: &mut Context<'_, Self>) {
        let previous = self
            .selected
            .and_then(|oid| self.entries.iter().position(|entry| entry.oid == oid));
        self.entries = self.active.snapshot(cx).map_or_else(Vec::new, |snapshot| {
            snapshot.stashes.iter().map(StashEntry::new).collect()
        });
        let listed: Vec<Oid> = self.entries.iter().map(|entry| entry.oid).collect();
        if self
            .compared
            .as_ref()
            .is_some_and(|compared| !listed.contains(&compared.stash))
        {
            self.compared = None;
            self.compare_task = None;
        }
        self.files.retain(|oid, _| listed.contains(oid));
        self.file_tasks.retain(|oid, _| listed.contains(oid));
        let keep = self.selected.filter(|oid| listed.contains(oid));
        let selection = keep.or_else(|| {
            let index = previous.unwrap_or(0).min(listed.len().saturating_sub(1));
            listed.get(index).copied()
        });
        // The selected stash's files first: they are what the detail shows.
        for oid in selection.iter().chain(&listed) {
            if !self.files.contains_key(oid) {
                self.load_files(*oid, cx);
            }
        }
        if selection != self.selected {
            // A comparison being read was asked for the stash that went away.
            self.compare_task = None;
            self.selected = selection;
            self.selected_file = selection.and_then(|oid| self.first_file(oid));
            self.show_file(cx);
        }
        cx.notify();
    }

    /// Reads the files of stash `oid` in the background: its tracked changes, then its
    /// untracked files when it has some.
    fn load_files(&mut self, oid: Oid, cx: &mut Context<'_, Self>) {
        let Some(model) = self.active.model(cx).cloned() else {
            return;
        };
        let tracked = model.update(cx, |model, cx| model.commit_files(oid, cx));
        let has_untracked = self
            .entries
            .iter()
            .any(|entry| entry.oid == oid && entry.has_untracked);
        self.files.insert(oid, Files::Loading);
        let task = cx.spawn(async move |this, cx| {
            let mut files = match tracked.await {
                Ok(changed) => changed
                    .iter()
                    .map(|file| changed_file(file, oid))
                    .collect::<Vec<_>>(),
                Err(error) => {
                    let _ = this.update(cx, |this, cx| {
                        this.loaded(oid, Files::Failed(error.to_string().into()), cx);
                    });
                    return;
                }
            };
            if has_untracked {
                let read = model.update(cx, |model, cx| {
                    model.diff(DiffRequest::new(DiffTarget::StashUntracked(oid)), cx)
                });
                match read.await {
                    Ok(diff) => files.extend(stash_files(&diff, &DiffSource::StashUntracked(oid))),
                    Err(error) => {
                        let _ = this.update(cx, |this, cx| {
                            this.loaded(oid, Files::Failed(error.to_string().into()), cx);
                        });
                        return;
                    }
                }
            }
            let _ = this.update(cx, |this, cx| {
                this.loaded(oid, Files::Loaded(Rc::new(files)), cx);
            });
        });
        self.file_tasks.insert(oid, task);
    }

    /// Keeps the file list read for stash `oid`, showing its first file when it is selected.
    fn loaded(&mut self, oid: Oid, files: Files, cx: &mut Context<'_, Self>) {
        self.files.insert(oid, files);
        self.file_tasks.remove(&oid);
        if self.selected == Some(oid) && self.selected_file.is_none() {
            self.selected_file = self.first_file(oid);
            self.show_file(cx);
        }
        cx.notify();
    }

    fn first_file(&self, oid: Oid) -> Option<BString> {
        match self.listed_files(oid)? {
            Files::Loaded(files) => files.first().map(|file| file.path.clone()),
            Files::Loading | Files::Failed(_) => None,
        }
    }

    /// Shows the selected file in the diff pane, or clears the pane.
    fn show_file(&mut self, cx: &mut Context<'_, Self>) {
        let model = self.active.model(cx).cloned();
        let source = self.selected.and_then(|oid| {
            let path = self.selected_file.as_ref()?;
            match self.listed_files(oid)? {
                Files::Loaded(files) => files
                    .iter()
                    .find(|file| &file.path == path)
                    .map(|file| (file.source.clone(), file.old_path.clone())),
                Files::Loading | Files::Failed(_) => None,
            }
        });
        match (model, source, self.selected_file.clone()) {
            (Some(model), Some((source, old_path)), Some(path)) => {
                let mut file = DiffFile::new(source, path);
                file.old_path = old_path;
                self.diff_pane
                    .update(cx, |pane, cx| pane.show(&model, file, cx));
            }
            _ => self.diff_pane.update(cx, DiffPane::clear),
        }
    }

    /// Shows the diff of the selected stash's file at `path`.
    pub fn select_file(&mut self, path: BString, cx: &mut Context<'_, Self>) {
        if self.selected_file.as_ref() == Some(&path) {
            return;
        }
        self.selected_file = Some(path);
        self.show_file(cx);
        cx.notify();
    }

    /// Moves the file selection by `step` within the selected stash.
    fn move_file(&mut self, step: isize, cx: &mut Context<'_, Self>) {
        let Some(Files::Loaded(files)) = self.selected.and_then(|oid| self.listed_files(oid))
        else {
            return;
        };
        let current = self
            .selected_file
            .as_ref()
            .and_then(|path| files.iter().position(|file| &file.path == path));
        let next = match current {
            Some(index) => index.checked_add_signed(step),
            None => Some(0),
        };
        if let Some(file) = next.and_then(|index| files.get(index)) {
            let path = file.path.clone();
            self.select_file(path, cx);
        }
    }

    /// Moves the stash selection to `index`, clamped to the list.
    fn select_index(&mut self, index: usize, cx: &mut Context<'_, Self>) {
        let Some(last) = self.entries.len().checked_sub(1) else {
            return;
        };
        if let Some(entry) = self.entries.get(index.min(last)) {
            let oid = entry.oid;
            self.select(oid, cx);
        }
    }

    /// The selected stash's commit, which names it to the stash writes.
    fn selected_stash(&self) -> Option<Oid> {
        self.selected().map(|entry| entry.oid)
    }

    fn position(&self) -> Option<usize> {
        let oid = self.selected?;
        self.entries.iter().position(|entry| entry.oid == oid)
    }

    fn on_next(
        &mut self,
        _: &menu_actions::SelectNext,
        _: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let next = self.position().map_or(0, |index| index + 1);
        self.select_index(next, cx);
    }

    fn on_previous(
        &mut self,
        _: &menu_actions::SelectPrevious,
        _: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let previous = self.position().map_or(0, |index| index.saturating_sub(1));
        self.select_index(previous, cx);
    }

    fn on_first(
        &mut self,
        _: &menu_actions::SelectFirst,
        _: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.select_index(0, cx);
    }

    fn on_last(
        &mut self,
        _: &menu_actions::SelectLast,
        _: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.select_index(usize::MAX, cx);
    }

    /// Applies the selected stash, keeping it ([`StashUse::Pop`] drops it after a clean apply).
    fn apply(&mut self, kept: StashUse, cx: &mut Context<'_, Self>) {
        if let (Some(model), Some(stash)) = (self.active.model(cx).cloned(), self.selected_stash())
        {
            write::apply(&model, stash, kept, cx);
        }
    }

    fn drop_selected(&mut self, cx: &mut Context<'_, Self>) {
        if let (Some(model), Some(stash)) = (self.active.model(cx).cloned(), self.selected_stash())
        {
            write::drop_stash(&model, stash, cx);
        }
    }

    fn branch_from_selected(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let (Some(model), Some(stash)) = (self.active.model(cx).cloned(), self.selected_stash())
        else {
            return;
        };
        Shell::open_dialog(window, cx, |window, cx| {
            BranchFromStashDialog::new(model, stash, window, cx)
        });
    }

    fn render_list(&self, window: &Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let focused = self.focus_handle.contains_focused(window, cx);
        let now = now_seconds();
        let rows = self.entries.iter().enumerate().map(|(position, entry)| {
            let selected = self.selected == Some(entry.oid);
            let fill = match (selected, focused) {
                (false, _) => None,
                (true, true) => Some(colors.accent_subtle),
                (true, false) => Some(colors.sel_panel),
            };
            let files = match self.files.get(&entry.oid) {
                Some(Files::Loaded(files)) => Some(entry::file_count(files.len())),
                _ => None,
            };
            // Tertiary metadata drops below 4.5:1 on selection fills, so a selected row
            // steps it up, as list rows do.
            let meta_color = if fill.is_some() {
                colors.text_secondary
            } else {
                colors.meta_text_on(&[colors.bg_panel, colors.hover_panel])
            };
            let branch = entry.branch.as_ref().map(|branch| {
                div()
                    .flex_shrink(1.)
                    .min_w_0()
                    .truncate()
                    .font_family(typography.code_family.clone())
                    .type_style(typography.code_sm())
                    .child(branch.to_string())
            });
            let oid = entry.oid;
            div()
                .id(("stash-row", position))
                .debug_selector(move || format!("stash-row-{position}"))
                .flex()
                .flex_col()
                .justify_center()
                .flex_none()
                .h(cx.theme().two_line_row_height())
                .px(cx.theme().row_padding())
                .rounded(metrics::RADIUS_MD)
                .when_some(fill, gpui::Styled::bg)
                .hover_fill(fill.is_none().then_some(colors.hover_panel))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.focus_handle.focus(window, cx);
                    this.select(oid, cx);
                }))
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                        // The list takes focus first, so the menu gives it back when it closes;
                        // the press stops here, or the list would take it again from the menu.
                        this.focus_handle.focus(window, cx);
                        window.prevent_default();
                        cx.stop_propagation();
                        this.open_row_menu(oid, event.position, window, cx);
                    }),
                )
                .child(
                    div()
                        .truncate()
                        .type_style(typography.md())
                        .text_color(if entry.automatic {
                            colors.text_secondary
                        } else {
                            colors.text_primary
                        })
                        .child(entry.title.clone()),
                )
                .child(
                    div()
                        .flex()
                        .items_baseline()
                        .gap_3()
                        .min_w_0()
                        .whitespace_nowrap()
                        .type_style(typography.sm())
                        .font_features(Typography::tabular_features())
                        .text_color(meta_color)
                        .children(branch)
                        .child(
                            div()
                                .flex_none()
                                .child(Age::short("stash-age", entry.time).seen_at(now)),
                        )
                        .children(files.map(|files| div().flex_none().child(files))),
                )
        });
        div()
            .flex()
            .flex_col()
            .flex_none()
            .w(self.list_width)
            .h_full()
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_2()
                    .h(cx.theme().panel_header_height())
                    .px(cx.theme().row_text_inset())
                    .border_b(metrics::HAIRLINE)
                    .border_color(colors.border_subtle)
                    .type_style(typography.md_medium())
                    .text_color(colors.text_primary)
                    .child("Stashes")
                    .child(Counter::new(self.entries.len())),
            )
            .child(
                // `Menu` gives the list ↑/↓, Home and End; `StashList` (nearer the focus)
                // wins for Enter and Delete.
                div()
                    .key_context("Menu")
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                        .id("stash-list")
                        .key_context("StashList")
                        .track_focus(&self.focus_handle)
                        .on_action(cx.listener(Self::on_next))
                        .on_action(cx.listener(Self::on_previous))
                        .on_action(cx.listener(Self::on_first))
                        .on_action(cx.listener(Self::on_last))
                        .on_action(cx.listener(|this, _: &ApplySelected, _, cx| {
                            this.apply(StashUse::Apply, cx);
                        }))
                        .on_action(cx.listener(|this, _: &PopSelected, _, cx| {
                            this.apply(StashUse::Pop, cx);
                        }))
                        .on_action(cx.listener(|this, _: &DropSelected, _, cx| {
                            this.drop_selected(cx);
                        }))
                        .on_action(cx.listener(|this, _: &BranchFromSelected, window, cx| {
                            this.branch_from_selected(window, cx);
                        }))
                        .on_action(cx.listener(|this, _: &CompareWithWorkingTree, _, cx| {
                            this.toggle_compare(cx);
                        }))
                        .on_action(cx.listener(|this, _: &ContextMenu, window, cx| {
                            this.open_row_menu_from_keyboard(window, cx);
                        }))
                        .size_full()
                        .flex()
                        .flex_col()
                        .gap_px()
                        // The Changes list's inset, so the first row clears the header divider.
                        .px_2()
                        .py_1()
                        .overflow_y_scroll()
                        .track_scroll(&self.scroll)
                        .children(rows),
                    )
                    .child(
                        ScrollbarOverlay::new("stash-list-scrollbar", self.scroll.clone())
                            .persistent(),
                    ),
            )
    }

    /// The row of `file`, at `position` in the selected stash.
    fn file_row(&self, position: usize, file: &StashFile, cx: &mut Context<'_, Self>) -> ListRow {
        let path = file.path.to_str_lossy();
        let (directory, name) = lycoris_ui::PathLabel::split(&path);
        let selected = self.selected_file.as_ref() == Some(&file.path);
        let target = file.path.clone();
        ListRow::new(("stash-file", position))
            .debug_selector(|| format!("stash-file-{position}"))
            .label(name.to_owned())
            .secondary(directory.trim_end_matches('/').to_owned())
            .trailing(StatusLetter::new(file.change))
            .selection(if selected {
                RowSelection::Unfocused
            } else {
                RowSelection::None
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                this.select_file(target.clone(), cx);
            }))
    }

    fn render_detail(&self, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let Some(entry) = self.selected().cloned() else {
            return div().flex_1().into_any_element();
        };
        let files = self.listed_files(entry.oid).cloned();
        let file_rows = match &files {
            Some(Files::Loaded(files)) => (0..files.len())
                .map(|position| {
                    let (screen, files) = (cx.entity(), files.clone());
                    LazyRow::new(theme.list_row_height(), move |_, cx| {
                        let file = files.get(position)?;
                        Some(screen.update(cx, |this, cx| this.file_row(position, file, cx)))
                    })
                    .into_any_element()
                })
                .collect(),
            Some(Files::Failed(error)) => vec![
                div()
                    .px_2()
                    .text_color(colors.danger)
                    .child(error.clone())
                    .into_any_element(),
            ],
            Some(Files::Loading) | None => vec![Spinner::new("stash-files").into_any_element()],
        };
        let actions = div()
            .debug_selector(|| "stash-actions".into())
            .flex()
            .flex_none()
            // Five buttons outgrow a narrow detail: they wrap among themselves rather than
            // leave the sheet.
            .flex_wrap()
            .max_w_full()
            .gap_x_2()
            .gap_y_1()
            .child(
                // Flush: when the actions wrap under the title, the label starts on its edge;
                // beside the title, the overhang sits inside the header's column gap.
                Button::new("stash-compare", self.compare_button_label())
                    .ghost()
                    .flush()
                    .loading(self.compare_task.is_some())
                    .tooltip(self.compare_label(), None)
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_compare(cx))),
            )
            .child(
                Button::new("stash-branch", "Create branch…")
                    .ghost()
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.branch_from_selected(window, cx);
                    })),
            )
            .child(
                Button::new("stash-drop", "Drop")
                    .ghost()
                    .tooltip("Drop the stash; you can undo this", None)
                    .on_first_click(cx.listener(|this, _, _, cx| this.drop_selected(cx))),
            )
            .child(
                Button::new("stash-pop", "Pop")
                    .tooltip("Apply and drop the stash", None)
                    .on_first_click(cx.listener(|this, _, _, cx| this.apply(StashUse::Pop, cx))),
            )
            .child(
                Button::new("stash-apply", "Apply stash")
                    .primary()
                    .on_first_click(cx.listener(|this, _, _, cx| this.apply(StashUse::Apply, cx))),
            );
        let meta = entry.branch.clone().map_or_else(
            || "Detached HEAD".to_owned(),
            |branch| format!("On {branch}"),
        );
        let meta = if self.is_comparing() {
            format!("{meta} · from the stash to the working tree")
        } else {
            meta
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(
                // On a narrow detail the actions wrap under the title instead of covering
                // it; one line keeps the 44 px header.
                div()
                    .debug_selector(|| "stash-header".into())
                    .flex()
                    .flex_none()
                    .flex_wrap()
                    .items_center()
                    .gap_x_3()
                    .gap_y_2()
                    .min_h(cx.theme().panel_header_height())
                    .px_4()
                    .py_1()
                    .border_b(metrics::HAIRLINE)
                    .border_color(colors.border_subtle)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .flex_basis(metrics::STASH_TITLE_MIN_WIDTH)
                            .min_w_0()
                            .child(
                                div()
                                    .debug_selector(|| "stash-title".into())
                                    .truncate()
                                    .type_style(typography.md_medium())
                                    .text_color(colors.text_primary)
                                    .child(entry.title.clone()),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_baseline()
                                    .gap_3()
                                    .min_w_0()
                                    .text_color(colors.text_tertiary)
                                    .child(div().truncate().type_style(typography.sm()).child(meta))
                                    .child(
                                        div()
                                            .flex_none()
                                            .font_family(typography.code_family.clone())
                                            .type_style(typography.code_sm())
                                            .child(format!("stash@{{{}}}", entry.index)),
                                    ),
                            ),
                    )
                    .child(actions),
            )
            .child(
                div()
                    .id("stash-files")
                    .flex()
                    .flex_col()
                    .flex_none()
                    .max_h(metrics::STASH_FILES_MAX_HEIGHT)
                    .overflow_y_scroll()
                    .p_2()
                    .border_b(metrics::HAIRLINE)
                    .border_color(colors.border_subtle)
                    .children(file_rows),
            )
            .child(div().flex_1().min_h_0().child(self.diff_pane.clone()))
            .into_any_element()
    }

    fn render_empty(&self, window: &Window, cx: &App) -> impl IntoElement {
        // The key as keycaps, like every other shortcut the app shows.
        let hint = keymap::shown_binding(&StashAll, Some(&self.focus_handle), window, cx)
            .map(|binding| KeyHint::with_keycaps(keymap::keycaps(&binding), "Stash all changes"));
        let description = if hint.is_some() {
            "Stash changes from Changes."
        } else {
            "Stash changes from Changes with the command palette."
        };
        let colors = cx.theme().colors;
        let empty = EmptyState::new("No stashes").description(description);
        let empty = match hint {
            Some(hint) => empty.action(div().text_color(colors.text_secondary).child(hint)),
            None => empty,
        };
        Placeholder::new("stashes-empty", empty).track_focus(&self.focus_handle)
    }
}

/// The files of one of a stash's diffs, in the diff's order, each shown from `source`.
fn stash_files(diff: &Diff, source: &DiffSource) -> Vec<StashFile> {
    diff.files
        .iter()
        .filter_map(|file| {
            Some(StashFile {
                path: file.path()?.to_owned(),
                old_path: None,
                change: file_change(file.status),
                source: source.clone(),
            })
        })
        .collect()
}

/// A tracked file of stash `oid` as its listing names it.
fn changed_file(file: &ChangedFile, oid: Oid) -> StashFile {
    let renamed = matches!(file.status, FileStatus::Renamed | FileStatus::Copied);
    StashFile {
        path: file.path().to_owned(),
        old_path: file.old_path.clone().filter(|_| renamed),
        change: file_change(file.status),
        source: DiffSource::Stash(oid),
    }
}

/// How the file list marks a change.
fn file_change(status: FileStatus) -> FileChange {
    match status {
        FileStatus::Added => FileChange::Added,
        FileStatus::Deleted => FileChange::Deleted,
        FileStatus::Modified => FileChange::Modified,
        FileStatus::Renamed => FileChange::Renamed,
        FileStatus::Copied => FileChange::Copied,
    }
}

impl Focusable for StashesScreen {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for StashesScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let content = if self.entries.is_empty() {
            self.render_empty(window, cx).into_any_element()
        } else {
            let screen = cx.weak_entity();
            div()
                .flex()
                .flex_1()
                .min_h_0()
                .child(self.render_list(window, cx))
                .child(self.splitter().on_resize(move |width, _, cx| {
                    screen
                        .update(cx, |screen, cx| {
                            screen.list_width = width;
                            crate::ui_state::remember_pane_width(LIST_SPLITTER, width, cx);
                            cx.notify();
                        })
                        .ok();
                }))
                .child(self.render_detail(cx))
                .into_any_element()
        };
        let menu = self
            .row_menu
            .as_ref()
            .map(|(position, menu)| popover_at(*position, menu.clone()));
        div()
            .id("stashes")
            .size_full()
            .flex()
            .flex_col()
            .child(RepositoryGate::new(content).keep_focus(&self.focus_handle))
            .children(menu)
    }
}
