//! [`ConflictPanel`]: the conflicted files of the active repository with their resolutions
//! and the controls of the operation in progress.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use bstr::{BString, ByteSlice as _};
use gpui::{
    Action, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement as _, Pixels, Point, Render, ScrollHandle,
    SharedString, StatefulInteractiveElement as _, Styled as _, Task, Window, div, point,
    prelude::FluentBuilder as _, relative,
};
use lycoris_assets::IconName;
use lycoris_git::{
    CaptureScope, ConflictKind, ConflictSides, GitError, Interrupt, MergeToolOutcome, OpKind,
    Operation, PathScope, Repository, Resolution, ResolutionWork,
};
use lycoris_state::{Job, NewNotice, RefreshScope, RepositoryModel};
use lycoris_store::RepoId;
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::{
    Button, ButtonSize, Counter, FileChange, IconButton, IconButtonSize, LazyRow, ListRow, Menu,
    MenuEntry, RowSelection, ScrollbarOverlay, StatusLetter, StyledExt as _, Surface, menu_actions,
    popover_at,
};

use super::actions::{DeleteFile, MarkResolved, OpenEditor, OpenMergeTool, UseOurs, UseTheirs};
use super::describe::{ResolveChoice, choices, has_content, kind_text, resolve_first};
use super::editor::ConflictEditor;
use crate::diff_pane::shortcut_text;
use crate::integrations;
use crate::operations::{Control, OperationKind, OperationTracker, is_available, run_control};
use crate::panes::ContextMenu;
use crate::{ActiveRepository, AppState, notices};

/// A conflicted file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConflictedFile {
    /// Its path, relative to the working directory.
    pub path: BString,
    /// How the conflict happened.
    pub kind: ConflictKind,
    /// Whether the file still has conflict markers; `None` until read, and for conflicts
    /// without merged content (a deleted side).
    pub markers: Option<bool>,
}

/// What the panel tells its host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConflictPanelEvent {
    /// A conflicted file was selected: the host can show its diff.
    Selected(BString),
}

/// The conflicts of the active repository, laid out in the order the work goes: a line saying
/// what to do, one row per conflicted file, and the operation's Abort, Skip and Continue at
/// the bottom. The selected file's row opens into a block holding that file's resolutions,
/// so every resolve button sits with the file it acts on. Renders nothing while there is no
/// conflict and no operation that had one.
///
/// Embed it in a screen of the active repository (the Changes screen shows it above its file
/// list); it follows the active repository by itself. Its rows sit in the `Conflicts` key
/// context: ↑ and ↓ move, the [`super::actions`] resolve the selected file, and Shift+F10
/// opens its resolutions as a menu. The rows scroll within half of the host's height.
pub struct ConflictPanel {
    active: ActiveRepository,
    focus_handle: FocusHandle,
    /// The repository `files` were read from.
    repo: Option<RepoId>,
    files: Vec<ConflictedFile>,
    sides: Option<ConflictSides>,
    operation: Option<OperationKind>,
    /// Whether the operation had conflicts that are all resolved now.
    resolved_all: bool,
    selected: usize,
    read: Option<Task<()>>,
    /// Asks git whether the files changed since the operation stopped
    /// (`Repository::resolution_work`), to decide `resolved_all`.
    work: Option<Task<()>>,
    /// A staging key was pressed on the selected file: the guidance says to resolve it
    /// first, until another file is selected.
    staging_refused: bool,
    /// The file rows' scroll position, which keeps the selected row in view.
    scroll: ScrollHandle,
    /// The selected file's resolutions as a menu (Shift+F10), at its anchor.
    menu: Option<(Point<Pixels>, Entity<Menu>)>,
}

impl std::fmt::Debug for ConflictPanel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConflictPanel")
            .field("files", &self.files)
            .field("operation", &self.operation)
            .field("selected", &self.selected)
            .finish_non_exhaustive()
    }
}

impl EventEmitter<ConflictPanelEvent> for ConflictPanel {}

impl ConflictPanel {
    /// A panel following the active repository.
    pub fn new(window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let scope = RefreshScope::STATUS | RefreshScope::OPERATION | RefreshScope::HEAD;
        let active = ActiveRepository::new(scope, window, cx, |panel: &mut Self, _, cx| {
            panel.refresh(cx);
        });
        let mut panel = ConflictPanel {
            active,
            focus_handle: cx.focus_handle(),
            repo: None,
            files: Vec::new(),
            sides: None,
            operation: None,
            resolved_all: false,
            selected: 0,
            read: None,
            work: None,
            staging_refused: false,
            scroll: ScrollHandle::new(),
            menu: None,
        };
        panel.refresh(cx);
        panel
    }

    /// The conflicted files, in status order.
    pub fn files(&self) -> &[ConflictedFile] {
        &self.files
    }

    /// The names of the two sides, once read.
    pub fn sides(&self) -> Option<&ConflictSides> {
        self.sides.as_ref()
    }

    /// The selected file.
    pub fn selection(&self) -> Option<&ConflictedFile> {
        self.files.get(self.selected)
    }

    /// Whether the panel shows anything.
    pub fn is_visible(&self) -> bool {
        !self.files.is_empty() || self.resolved_all
    }

    /// Selects the file at `index` (clamped).
    pub fn select(&mut self, index: usize, cx: &mut Context<'_, Self>) {
        self.selected = index.min(self.files.len().saturating_sub(1));
        self.staging_refused = false;
        self.scroll.scroll_to_item(self.selected);
        if let Some(file) = self.files.get(self.selected) {
            cx.emit(ConflictPanelEvent::Selected(file.path.clone()));
        }
        cx.notify();
    }

    /// Resolves the selected file as `resolution` says (a job; the status refresh after it
    /// updates the list). Mark resolved is refused while the file has conflict markers: the
    /// job looks again right before staging, since the file may have changed since the panel
    /// last read it.
    ///
    /// Every resolution is recorded first ([`OpKind::Resolve`]: the file's content and its
    /// index stages) and its toast offers Undo, during a merge, rebase, cherry-pick or revert
    /// too: Undo puts the conflicted file back, hand edits included, without touching the
    /// operation, so nothing is asked first. Those records belong to the operation and are
    /// dropped once it ends (Continue folds them into the operation's own entry, Abort
    /// takes them back with it).
    pub fn resolve(&mut self, resolution: Resolution, cx: &mut Context<'_, Self>) {
        let (Some(model), Some(file)) = (self.model(cx), self.selection().cloned()) else {
            return;
        };
        if resolution == Resolution::MarkResolved && file.markers == Some(true) {
            return;
        }
        Self::run_resolution(&model, file, resolution, cx);
    }

    /// Runs the resolution job for `file` (see [`Self::resolve`]).
    fn run_resolution(
        model: &Entity<RepositoryModel>,
        file: ConflictedFile,
        resolution: Resolution,
        cx: &mut Context<'_, Self>,
    ) {
        let path = file.path;
        let shown = path.to_str_lossy().into_owned();
        let (label, done) = match resolution {
            Resolution::Delete => (format!("Deleting {shown}"), format!("Deleted {shown}")),
            _ => (format!("Resolving {shown}"), format!("Resolved {shown}")),
        };
        let check_markers = resolution == Resolution::MarkResolved && has_content(file.kind);
        let job_path = path.clone();
        let scope = CaptureScope::new().with_paths(PathScope::Paths(vec![path.clone()]));
        let job = Job::local(label, move |job| -> Result<bool, GitError> {
            let repository = job.repository();
            if check_markers && repository.has_conflict_markers(job_path.as_bstr())? {
                return Ok(false);
            }
            repository.resolve(job_path.as_bstr(), resolution)?;
            Ok(true)
        })
        .destructive(OpKind::Resolve, scope);
        // Failures are posted by the queue.
        let task = model.update(cx, |model, cx| model.enqueue(job, cx));
        let repo = model.read(cx).id;
        // Detached: the next file is often resolved before this one is done, and each says how
        // it ended.
        cx.spawn(async move |panel, cx| {
            let Ok(outcome) = task.await else {
                return;
            };
            if outcome.value {
                cx.update(|cx| {
                    let mut notice = NewNotice::success(done).scope(repo);
                    if let Some(entry) = outcome.oplog {
                        notice = notice.undo(entry);
                    }
                    notices::post(notice, cx);
                });
                return;
            }
            let _ = panel.update(cx, |panel, cx| {
                if let Some(file) = panel.files.iter_mut().find(|file| file.path == path) {
                    file.markers = Some(true);
                }
                let notices = AppState::global(cx).notices.clone();
                notices.update(cx, |notices, cx| {
                    notices.post(
                        NewNotice::warning(format!(
                            "{} still has conflict markers; edit them out first",
                            path.to_str_lossy()
                        ))
                        .scope(repo),
                        cx,
                    );
                });
                cx.notify();
            });
        })
        .detach();
    }

    /// Resolves the selected file as `resolution` says when the panel offers that resolution
    /// for it (the keys and the menu): a side the file's conflict has no version of, or Mark
    /// resolved while markers remain, does nothing.
    fn resolve_if_offered(&mut self, resolution: Resolution, cx: &mut Context<'_, Self>) {
        let Some(file) = self.selection() else {
            return;
        };
        let offered = if resolution == Resolution::MarkResolved {
            has_content(file.kind) && file.markers != Some(true)
        } else {
            choices(file.kind, self.sides.as_ref())
                .iter()
                .any(|choice| choice.resolution == resolution)
        };
        if offered {
            self.resolve(resolution, cx);
        }
    }

    /// The key that runs `resolution` here, for tooltips and the menu.
    fn shortcut(&self, resolution: Resolution, window: &Window, cx: &App) -> Option<SharedString> {
        let action: &dyn Action = match resolution {
            Resolution::Ours => &UseOurs,
            Resolution::Theirs => &UseTheirs,
            Resolution::MarkResolved => &MarkResolved,
            Resolution::Delete => &DeleteFile,
        };
        shortcut_text(action, &self.focus_handle, window, cx)
    }

    /// Opens the selected file's resolutions as a menu under its row (Shift+F10).
    fn open_menu(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(file) = self.selection().cloned() else {
            return;
        };
        let (Some(row), bounds) = (
            self.scroll.bounds_for_item(self.selected),
            self.scroll.bounds(),
        ) else {
            return;
        };
        let offset = self.scroll.offset().y;
        let y = (row.bottom() + offset).clamp(bounds.top(), bounds.bottom());
        let position = point(row.left() + metrics::KEYBOARD_MENU_INSET, y);
        let mut entries: Vec<(String, Resolution)> = choices(file.kind, self.sides.as_ref())
            .into_iter()
            .map(|ResolveChoice { label, resolution }| (label, resolution))
            .collect();
        if has_content(file.kind) && file.markers != Some(true) {
            entries.push(("Mark resolved".to_owned(), Resolution::MarkResolved));
        }
        let shortcuts: Vec<Option<SharedString>> = entries
            .iter()
            .map(|(_, resolution)| self.shortcut(*resolution, window, cx))
            .collect();
        let panel = cx.weak_entity();
        let tool = merge_tool(cx);
        let menu = Menu::build(window, cx, |mut menu| {
            for ((label, resolution), shortcut) in entries.into_iter().zip(shortcuts) {
                let panel = panel.clone();
                let mut entry = MenuEntry::new(label, move |_: &mut Window, cx: &mut App| {
                    panel
                        .update(cx, |panel, cx| panel.resolve(resolution, cx))
                        .ok();
                });
                if resolution == Resolution::Delete {
                    entry = entry.destructive();
                }
                if let Some(shortcut) = shortcut {
                    entry = entry.shortcut(shortcut);
                }
                menu = menu.entry(entry);
            }
            if has_content(file.kind) {
                let editor_panel = panel.clone();
                menu = menu.separator().entry(MenuEntry::new(
                    "Resolve in the conflict editor…",
                    move |_: &mut Window, cx: &mut App| {
                        editor_panel
                            .update(cx, ConflictPanel::open_conflict_editor)
                            .ok();
                    },
                ));
                if let Some(tool) = tool {
                    let panel = panel.clone();
                    menu = menu.entry(MenuEntry::new(
                        format!("Open in {tool}"),
                        move |_: &mut Window, cx: &mut App| {
                            panel.update(cx, ConflictPanel::open_merge_tool).ok();
                        },
                    ));
                }
            }
            let panel = panel.clone();
            menu.separator().entry(MenuEntry::new(
                "Open in editor",
                move |_: &mut Window, cx: &mut App| {
                    panel.update(cx, ConflictPanel::open_in_editor).ok();
                },
            ))
        });
        cx.subscribe_in(
            &menu,
            window,
            |this, _, _: &gpui::DismissEvent, window, cx| {
                this.menu = None;
                this.focus_handle.focus(window, cx);
                cx.notify();
            },
        )
        .detach();
        menu.read(cx).focus_handle(cx).focus(window, cx);
        self.menu = Some((position, menu));
        cx.notify();
    }

    /// Closes the resolutions menu as Esc does (its subscriber gives the focus back).
    fn close_menu(&self, cx: &mut Context<'_, Self>) {
        if let Some((_, menu)) = &self.menu {
            menu.update(cx, |_, cx| cx.emit(gpui::DismissEvent));
        }
    }

    /// Answers a staging or discarding key pressed on the selected file (in this panel or in
    /// its diff): an unmerged file is resolved as a whole, so the guidance says how, until
    /// another file is selected.
    pub fn explain_resolve_first(&mut self, cx: &mut Context<'_, Self>) {
        if self.selection().is_some() && !self.staging_refused {
            self.staging_refused = true;
            cx.notify();
        }
    }

    /// Opens the selected file in the conflict editor ("Resolve…", Enter), when it has
    /// merged content to resolve (both sides have the file).
    pub fn open_conflict_editor(&mut self, cx: &mut Context<'_, Self>) {
        let Some(file) = self.selection().filter(|file| has_content(file.kind)) else {
            return;
        };
        ConflictEditor::open(file.path.clone(), cx);
    }

    /// Opens the selected file in the merge tool set in Settings (`[merge] tool`), as a job
    /// that waits for the tool to exit. The run is recorded like any resolution, so Undo
    /// puts the conflict back, and its toast says how the tool ended: resolved, or still
    /// conflicted with git's last word on why.
    pub fn open_merge_tool(&mut self, cx: &mut Context<'_, Self>) {
        let (Some(model), Some(tool)) = (self.model(cx), merge_tool(cx)) else {
            return;
        };
        let Some(file) = self.selection().filter(|file| has_content(file.kind)) else {
            return;
        };
        let path = file.path.clone();
        let shown = path.to_str_lossy().into_owned();
        let scope = CaptureScope::new().with_paths(PathScope::Paths(vec![path.clone()]));
        let (job_tool, job_path) = (tool.clone(), path);
        let job = Job::local(format!("Resolving {shown} in {tool}"), move |job| {
            job.repository()
                .run_merge_tool(&job_tool, job_path.as_bstr(), job.interrupt())
        })
        .destructive(OpKind::Resolve, scope);
        let task = model.update(cx, |model, cx| model.enqueue(job, cx));
        let repo = model.read(cx).id;
        cx.spawn(async move |_, cx| {
            // Failures to run git at all are posted by the queue.
            let Ok(outcome) = task.await else {
                return;
            };
            let notice = match outcome.value {
                MergeToolOutcome::Resolved => {
                    let notice = NewNotice::success(format!("Resolved {shown} in {tool}"));
                    match outcome.oplog {
                        Some(entry) => notice.undo(entry),
                        None => notice,
                    }
                }
                MergeToolOutcome::NotConflicted => {
                    NewNotice::info(format!("{shown} has no conflict left"))
                }
                MergeToolOutcome::Unresolved { code, message } => {
                    let ended = match code {
                        Some(code) => format!("{tool} exited with code {code}"),
                        None => format!("{tool} was stopped"),
                    };
                    let detail =
                        message.map_or(ended, |message| message.to_str_lossy().into_owned());
                    NewNotice::warning(format!("{shown} is still conflicted")).detail(detail)
                }
            };
            cx.update(|cx| notices::post(notice.scope(repo), cx));
        })
        .detach();
    }

    /// Opens the selected file in the editor (failures are posted as notices).
    pub fn open_in_editor(&mut self, cx: &mut Context<'_, Self>) {
        let (Some(path), Some(file)) = (self.work_dir(cx), self.selection()) else {
            return;
        };
        let Ok(relative) = file.path.to_path() else {
            return;
        };
        integrations::open_in_editor(&path.join(relative), None, cx).detach();
    }

    fn model(&self, cx: &App) -> Option<Entity<RepositoryModel>> {
        self.active.model(cx).cloned()
    }

    fn work_dir(&self, cx: &App) -> Option<PathBuf> {
        let model = self.active.model(cx)?;
        Some(model.read(cx).repository()?.work_dir().to_owned())
    }

    /// Decides whether the operation in progress had conflicts that are all resolved now:
    /// no conflicted file is left and git's record shows the files were changed since it
    /// stopped (`ResolutionWork::Changed`). Without a record (`Unknown`: no `AUTO_MERGE`)
    /// the tracker's count of conflicts seen during the operation decides. The record is
    /// read off the UI thread; until it arrives the previous answer stays.
    fn check_resolved_all(
        &mut self,
        operation: &Operation,
        repository: &Arc<Repository>,
        cx: &mut Context<'_, Self>,
    ) {
        if !self.files.is_empty() || matches!(operation, Operation::None | Operation::Bisect) {
            self.resolved_all = false;
            self.work = None;
            return;
        }
        let repo = self.active.model(cx).map(|model| model.read(cx).id);
        let peak = match (OperationTracker::global(cx), repo) {
            (Some(tracker), Some(repo)) => tracker.read(cx).peak_conflicts(repo),
            _ => 0,
        };
        let repository = repository.clone();
        let read =
            cx.background_spawn(async move { repository.resolution_work(&Interrupt::new()) });
        self.work = Some(cx.spawn(async move |this, cx| {
            let resolved_all = match read.await {
                Ok(ResolutionWork::Changed { .. }) => true,
                Ok(ResolutionWork::Untouched) => false,
                Ok(ResolutionWork::Unknown) => peak > 0,
                Err(error) => {
                    tracing::warn!(%error, "couldn't compare the files with git's merge result");
                    peak > 0
                }
            };
            this.update(cx, |this, cx| {
                this.resolved_all = resolved_all;
                cx.notify();
            })
            .ok();
        }));
    }

    /// Re-reads the conflicted files from the snapshot, then their markers and the sides'
    /// names in the background (latest refresh wins).
    fn refresh(&mut self, cx: &mut Context<'_, Self>) {
        let snapshot = self.active.snapshot(cx);
        let repository = self
            .active
            .model(cx)
            .and_then(|model| model.read(cx).repository().cloned());
        let (Some(snapshot), Some(repository)) = (snapshot, repository) else {
            self.files.clear();
            self.close_menu(cx);
            self.operation = None;
            self.resolved_all = false;
            self.read = None;
            self.work = None;
            cx.notify();
            return;
        };
        let repo = self.active.model(cx).map(|model| model.read(cx).id);
        let mut previous = std::mem::take(&mut self.files);
        if std::mem::replace(&mut self.repo, repo) != repo {
            // A file of the same name in another repository is another file.
            previous.clear();
        }
        let selected_path = previous.get(self.selected).map(|file| file.path.clone());
        let known: HashMap<&BString, Option<bool>> = previous
            .iter()
            .map(|file| (&file.path, file.markers))
            .collect();
        self.files = snapshot
            .status
            .entries
            .iter()
            .filter_map(|entry| {
                let kind = entry.conflict?;
                Some(ConflictedFile {
                    path: entry.path.clone(),
                    kind,
                    // What is known, until the read below replaces it.
                    markers: known.get(&entry.path).copied().flatten(),
                })
            })
            .collect();
        self.operation = OperationKind::of(&snapshot.operation);
        self.check_resolved_all(&snapshot.operation, &repository, cx);
        let kept = selected_path
            .as_ref()
            .and_then(|path| self.files.iter().position(|file| &file.path == path));
        // The refusal was about the file that was selected; once it is resolved it no
        // longer applies.
        self.staging_refused &= kept.is_some();
        // An open menu was about that file too: its entries must not reach the next one.
        if kept.is_none() {
            self.close_menu(cx);
        }
        self.selected = kept
            .unwrap_or(self.selected)
            .min(self.files.len().saturating_sub(1));
        cx.notify();
        if self.files.is_empty() {
            self.read = None;
            return;
        }
        let paths: Vec<BString> = self
            .files
            .iter()
            .filter(|file| has_content(file.kind))
            .map(|file| file.path.clone())
            .collect();
        // Dropped with the task: a newer refresh also stops the reading for this one.
        let interrupt = Interrupt::new();
        let superseded = interrupt.on_drop();
        let read = cx.background_spawn(async move {
            let sides = repository.conflict_sides().ok().flatten();
            (sides, read_markers(&repository, &paths, &interrupt))
        });
        self.read = Some(cx.spawn(async move |this, cx| {
            let _superseded = superseded;
            let (sides, markers) = read.await;
            this.update(cx, |panel, cx| {
                panel.sides = sides;
                for file in &mut panel.files {
                    file.markers = markers.get(&file.path).copied();
                }
                cx.notify();
            })
            .ok();
        }));
    }

    /// The operation's controls: Abort and Skip, then Continue (the next step, filled) when
    /// git can continue it.
    fn controls(&self, cx: &mut Context<'_, Self>) -> (Vec<Button>, Option<Button>) {
        let (Some(kind), Some(model)) = (self.operation, self.model(cx)) else {
            return (Vec::new(), None);
        };
        let mut buttons = vec![
            Button::new("conflicts-abort", kind.abort_label())
                .ghost()
                .size(ButtonSize::Sm)
                .disabled(!is_available(&model, Control::Abort, cx))
                .on_click({
                    let model = model.clone();
                    move |_, window, cx| run_control(&model, Control::Abort, window, cx)
                }),
        ];
        if kind.can_skip() {
            buttons.push(
                Button::new("conflicts-skip", kind.skip_label())
                    .ghost()
                    .size(ButtonSize::Sm)
                    .disabled(!is_available(&model, Control::Skip, cx))
                    .on_first_click({
                        let model = model.clone();
                        move |_, window, cx| run_control(&model, Control::Skip, window, cx)
                    }),
            );
        }
        let next = kind.can_continue().then(|| {
            let can_continue = is_available(&model, Control::Continue, cx);
            let button = Button::new("conflicts-continue", kind.continue_label())
                .primary()
                .size(ButtonSize::Sm)
                .disabled(!can_continue)
                .on_first_click(move |_, window, cx| {
                    run_control(&model, Control::Continue, window, cx);
                });
            if can_continue {
                button
            } else {
                button.tooltip("Resolve every conflicted file first", None)
            }
        });
        (buttons, next)
    }

    fn actions(&self, window: &Window, cx: &mut Context<'_, Self>) -> Vec<Button> {
        let Some(file) = self.selection() else {
            return Vec::new();
        };
        // The one-click sides first, then the editor for anything in between.
        let mut buttons: Vec<Button> = choices(file.kind, self.sides.as_ref())
            .into_iter()
            .enumerate()
            .map(|(index, ResolveChoice { label, resolution })| {
                let shortcut = self.shortcut(resolution, window, cx);
                let button = Button::new(("conflict-choice", index), label.clone())
                    .size(ButtonSize::Sm)
                    .on_first_click(
                        cx.listener(move |panel, _, _, cx| panel.resolve(resolution, cx)),
                    );
                match shortcut {
                    Some(shortcut) => button.tooltip(label, Some(shortcut)),
                    None => button,
                }
            })
            .collect();
        if has_content(file.kind) {
            let resolve = Button::new("conflict-open-resolver", "Resolve…")
                .size(ButtonSize::Sm)
                .on_click(cx.listener(|panel, _, _, cx| panel.open_conflict_editor(cx)));
            buttons.push(
                match shortcut_text(&OpenEditor, &self.focus_handle, window, cx) {
                    Some(shortcut) => {
                        resolve.tooltip("Resolve in the conflict editor", Some(shortcut))
                    }
                    None => resolve,
                },
            );
        }
        if has_content(file.kind) {
            let markers = file.markers == Some(true);
            let mut mark = Button::new("conflict-mark-resolved", "Mark resolved")
                .size(ButtonSize::Sm)
                .disabled(markers)
                .on_first_click(cx.listener(|panel, _, _, cx| {
                    panel.resolve(Resolution::MarkResolved, cx);
                }));
            if markers {
                mark = mark.tooltip("The file still has conflict markers", None);
            } else if let Some(shortcut) = self.shortcut(Resolution::MarkResolved, window, cx) {
                mark = mark.tooltip("Mark resolved", Some(shortcut));
            }
            buttons.push(mark);
        }
        buttons
    }

    /// The line under the title: what is left to do, naming the operation's next step; after
    /// a refused staging key, how to resolve the selected file.
    pub fn guidance(&self) -> String {
        if let Some(file) = self.selection().filter(|_| self.staging_refused) {
            return resolve_first(file.kind).to_owned();
        }
        let operation = self.operation.filter(|kind| kind.can_continue());
        match (self.files.is_empty(), operation) {
            (false, Some(kind)) => {
                format!("Resolve each file, then continue the {}.", kind.noun())
            }
            (false, None) => "Resolve each file to finish.".to_owned(),
            (true, Some(kind)) => format!("Continue the {} to finish it.", kind.noun()),
            (true, None) => "Nothing is left to resolve.".to_owned(),
        }
    }

    /// The row of the file at `index`; the selected one carries "Open in editor".
    fn row(&self, index: usize, focused: bool, cx: &mut Context<'_, Self>) -> Option<ListRow> {
        let file = self.files.get(index)?;
        let note = if has_content(file.kind) && file.markers == Some(false) {
            "No conflict markers left".to_owned()
        } else {
            kind_text(file.kind, self.sides.as_ref())
        };
        let selected = index == self.selected;
        let selection = match (selected, focused) {
            (false, _) => RowSelection::None,
            (true, true) => RowSelection::Focused,
            (true, false) => RowSelection::Unfocused,
        };
        let row = ListRow::new(("conflict-row", index))
            .debug_selector(|| format!("conflict-row-{index}"))
            .leading(StatusLetter::new(FileChange::Unmerged))
            .label(SharedString::from(file.path.to_str_lossy().into_owned()))
            .secondary(note)
            .selection(selection)
            .on_click(cx.listener(move |panel, _, window, cx| {
                panel.select(index, cx);
                panel.focus_handle.focus(window, cx);
            }));
        if !selected {
            return Some(row);
        }
        Some(
            row.trailing(
                IconButton::new("conflict-open-editor", IconName::ExternalLink)
                    .size(IconButtonSize::Sm)
                    .tooltip("Open in editor", None)
                    .on_click(cx.listener(|panel, _, _, cx| panel.open_in_editor(cx))),
            ),
        )
    }
}

impl Focusable for ConflictPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for ConflictPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        if !self.is_visible() {
            return div().into_any_element();
        }
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let focused = self.focus_handle.contains_focused(window, cx);
        // The selected row's fill, which the block holding its resolutions continues.
        let fill = if focused {
            Surface::Panel.selection(&colors)
        } else {
            colors.sel_panel
        };
        let row_height = theme.list_row_height();
        let mut rows = Vec::with_capacity(self.files.len());
        for index in 0..self.files.len() {
            if index != self.selected {
                let panel = cx.entity();
                let row = LazyRow::new(row_height, move |_, cx| {
                    panel.update(cx, |panel, cx| panel.row(index, focused, cx))
                });
                rows.push(row.into_any_element());
                continue;
            }
            let Some(row) = self.row(index, focused, cx) else {
                continue;
            };
            let actions = self.actions(window, cx);
            rows.push(
                div()
                    .debug_selector(|| "conflict-selected".into())
                    .flex()
                    .flex_col()
                    .rounded(metrics::RADIUS_MD)
                    .bg(fill)
                    .child(row)
                    .when(!actions.is_empty(), |block| {
                        block.child(
                            div()
                                .debug_selector(|| "conflict-actions".into())
                                .flex()
                                .flex_wrap()
                                .gap_1()
                                .px_2()
                                .pb_2()
                                .children(actions),
                        )
                    })
                    .into_any_element(),
            );
        }
        let (controls, next) = self.controls(cx);
        let title = if self.files.is_empty() {
            "All conflicts resolved"
        } else {
            "Conflicts"
        };
        div()
            .id("conflict-panel")
            .debug_selector(|| "conflict-panel".into())
            .key_context("Conflicts")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|panel, _: &menu_actions::SelectNext, _, cx| {
                panel.select(panel.selected + 1, cx);
            }))
            .on_action(
                cx.listener(|panel, _: &menu_actions::SelectPrevious, _, cx| {
                    panel.select(panel.selected.saturating_sub(1), cx);
                }),
            )
            .on_action(cx.listener(|panel, _: &UseOurs, _, cx| {
                panel.resolve_if_offered(Resolution::Ours, cx);
            }))
            .on_action(cx.listener(|panel, _: &UseTheirs, _, cx| {
                panel.resolve_if_offered(Resolution::Theirs, cx);
            }))
            .on_action(cx.listener(|panel, _: &MarkResolved, _, cx| {
                panel.resolve_if_offered(Resolution::MarkResolved, cx);
            }))
            .on_action(cx.listener(|panel, _: &DeleteFile, _, cx| {
                panel.resolve_if_offered(Resolution::Delete, cx);
            }))
            .on_action(cx.listener(|panel, _: &OpenEditor, _, cx| {
                panel.open_conflict_editor(cx);
            }))
            .on_action(cx.listener(|panel, _: &OpenMergeTool, _, cx| {
                panel.open_merge_tool(cx);
            }))
            .on_action(cx.listener(|panel, _: &ContextMenu, window, cx| {
                panel.open_menu(window, cx);
            }))
            .flex()
            .flex_col()
            .min_h_0()
            // Many conflicts scroll inside the panel rather than pushing the composer away.
            .max_h(relative(0.5))
            .gap_2()
            .px_2()
            .py_3()
            .border_b_1()
            .border_color(colors.border_subtle)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .px_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .type_style(typography.md_medium())
                            .text_color(colors.text_primary)
                            .child(title)
                            .when(!self.files.is_empty(), |header| {
                                header.child(Counter::new(self.files.len()))
                            }),
                    )
                    .child(
                        div()
                            .debug_selector(|| "conflict-guidance".into())
                            .type_style(typography.sm())
                            .text_color(if self.staging_refused {
                                colors.warning
                            } else {
                                colors.text_secondary
                            })
                            .child(self.guidance()),
                    ),
            )
            .when(!rows.is_empty(), |panel| {
                // The thumb stays shown while rows overflow: the panel is a short list under a
                // count, and nothing else says more rows follow.
                panel.child(
                    div()
                        .relative()
                        .flex()
                        .flex_col()
                        .min_h_0()
                        .child(
                            div()
                                .id("conflict-rows")
                                .debug_selector(|| "conflict-rows".into())
                                .track_scroll(&self.scroll)
                                .overflow_y_scroll()
                                .min_h_0()
                                .flex()
                                .flex_col()
                                .gap_px()
                                .children(rows),
                        )
                        .child(
                            ScrollbarOverlay::new("conflict-scrollbar", self.scroll.clone())
                                .persistent(),
                        ),
                )
            })
            .when(!controls.is_empty() || next.is_some(), |panel| {
                panel.child(
                    div()
                        .debug_selector(|| "conflict-controls".into())
                        .flex()
                        .items_center()
                        .gap_1()
                        .px_2()
                        .children(controls)
                        .child(div().flex_1())
                        .children(next),
                )
            })
            .when_some(self.menu.as_ref(), |panel, (position, menu)| {
                panel.child(popover_at(*position, menu.clone()))
            })
            .into_any_element()
    }
}

/// Whether each of `paths` still has conflict markers, asking git once for all of them; without
/// an entry for a file that could not be read.
fn read_markers(
    repository: &Repository,
    paths: &[BString],
    interrupt: &Interrupt,
) -> HashMap<BString, bool> {
    match repository.files_with_conflict_markers(paths, interrupt) {
        Ok(marked) => {
            let marked: HashSet<BString> = marked.into_iter().collect();
            let answer = |path: &BString| (path.clone(), marked.contains(path));
            paths.iter().map(answer).collect()
        }
        Err(GitError::Cancelled { .. }) => HashMap::new(),
        // One file that cannot be read fails them all: only its own answer is missing.
        Err(_) => paths
            .iter()
            .filter_map(|path| {
                let markers = repository.has_conflict_markers(path.as_bstr()).ok()?;
                Some((path.clone(), markers))
            })
            .collect(),
    }
}

/// The merge tool set in Settings (`[merge] tool`), if any.
fn merge_tool(cx: &App) -> Option<String> {
    let tool = AppState::global(cx)
        .settings
        .read(cx)
        .settings()
        .merge
        .tool
        .trim()
        .to_owned();
    (!tool.is_empty()).then_some(tool)
}
