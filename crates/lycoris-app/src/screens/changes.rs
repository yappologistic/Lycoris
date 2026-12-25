//! The Changes screen: the working tree's changed files, their diffs,
//! staging, discarding and the commit composer. The screen the app opens on.
//!
//! # Layout
//!
//! A resizable file column on the left (the list header with the stage-all checkbox, the
//! filter and the tree toggle; the list; the `Composer`) and the [`DiffPane`] of the
//! selected file on the right. Without changes the column says "No local changes" and the
//! right side shows the last commit with the next useful action.
//!
//! # State
//!
//! Everything shown comes from the active repository's snapshot through
//! [`ActiveRepository`] (scope `STATUS | HEAD | BRANCHES`): the list is re-derived off the UI
//! thread on every status refresh (`rows::build`), and the untracked directories that
//! collapse to one row are read from git once per status generation. The checkboxes are the
//! index (simple mode); split mode shows the same index as Staged and Unstaged sections
//! (`behaviour.staging_mode`). Every write is a job (`staging`); the refresh that follows
//! redraws the list, so nothing is updated optimistically.
//!
//! A repository's first snapshot arrives before its working tree is read
//! (`status_pending`): the screen draws at once and only the file column waits, with no list
//! derived from the empty status (`pending`).
//!
//! # Keyboard
//!
//! Key contexts: `Changes` on the screen root, `ChangesList` on the file list, `CommitEditor`
//! on the composer, and `Diff` on the hosted diff (bindings in the `# Changes` section of the
//! default keymap). In the list: ↑/↓ move, Shift+↑/↓ and Shift/Ctrl+click extend, Space
//! stages or unstages the selection and moves on, Enter goes into the diff, Delete
//! discards. In the diff: Enter stages the hunk (or its selected lines), Shift+Enter the
//! file, Space toggles lines, `L` shows or hides the line gutter, Delete discards lines.
//!
//! # Conflicts
//!
//! Conflicted files are not rows: the [`ConflictPanel`] above the list holds them and their
//! resolutions. The selected one shows while no changed file is under the cursor: as its
//! file with markers against git's "ours" side (`DiffSource::Conflict`, read-only, with a
//! [`ConflictLegend`] naming the sides), or, when one side has no file, as a summary of
//! what happened. Space, Enter and Delete there (and Space and Delete on the panel's rows)
//! stage or discard nothing: the panel's guidance says to resolve the file first.
//!
//! # Other packages
//!
//! The content sits in [`RepositoryGate`]; Ctrl+Shift+Enter pushes the repository that
//! committed through the `sync` controller; the file menu opens files through `integrations`.
//! `AmendLastCommit` and `UndoLastCommit` work from anywhere (History dispatches them):
//! they act on the active repository and bring the composer up on this screen.

mod actions;
mod co_authors;
// #, @ and : completion in the commit message.
mod completion;
mod composer;
mod diff_menu;
mod diff_sides;
mod discard_all;
mod list;
mod message;
mod next_step;
mod notes;
mod pending;
mod rows;
mod staging;
mod summary;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use bstr::{BString, ByteSlice as _};
use gpui::{
    AnyElement, App, AppContext as _, ClickEvent, Context, Entity, FocusHandle, Focusable, Global,
    InteractiveElement as _, IntoElement, ParentElement as _, Pixels, Point, Render, SharedString,
    Styled as _, Subscription, Task, UniformListScrollHandle, WeakEntity, Window, div,
    prelude::FluentBuilder as _,
};
use lycoris_diff::{Content, LineSelection};
use lycoris_git::{Discard, Interrupt, Oid, Status};
use lycoris_state::{RefreshScope, RepositoryModel, SettingsModel};
use lycoris_store::{RepoId, StagingMode};
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::{
    Button, DiffViewEvent, EmptyState, LineSelectionMode, Menu, Placeholder, Splitter,
    StyledExt as _, TextInput, TextInputEvent, diff_actions,
};

pub(crate) use actions::{AmendLastCommit, UndoLastCommit};
use actions::{
    Commit, CommitAndPush, Discard as DiscardSelected, DiscardAll, Filter, FocusDiff, FocusSummary,
    Show, StageAll, ToggleLineSelection, ToggleStage, ToggleStagingMode, ToggleTree, UnstageAll,
};
use composer::{AmendBlock, CommitContext, Composer, ComposerEvent};
use diff_sides::DiffSides;
use next_step::NextStep;
use rows::{ChangeList, FileRow, ListOptions, RowKey, Section};
use staging::LineAction;
use summary::ScreenSummary;

use crate::conflicts::{ConflictLegend, ConflictPanel, ConflictPanelEvent, has_content};
use crate::operations::rewrite::is_idle;
use crate::{
    ActiveRepository, AppState, DiffFile, DiffPane, DiffPaneEvent, DiffSource, Screen,
    commands::{Availability, AvailabilityPredicate, Category, Command, CommandRegistry},
    navigate, notices,
    panes::{self, Pane},
    repositories::RepositoryGate,
    shell::ScreenStatus,
};

/// The id of the splitter that resizes the file column; its width is remembered under it
/// (`crate::ui_state::pane_width`).
const LIST_SPLITTER: &str = "changes-splitter";
/// The name the folder tree switch is remembered under (`crate::ui_state::view_flag`).
const TREE_VIEW: &str = "changes-tree";

/// Registers the screen's commands and the actions that work from any screen.
pub(crate) fn init(cx: &mut App) {
    cx.on_action(|_: &Show, cx| {
        navigate(Screen::Changes, cx);
    });
    cx.on_action(|_: &AmendLastCommit, cx| amend_last_commit(cx));
    cx.on_action(|_: &UndoLastCommit, cx| undo_last_commit(cx));
    let has_repository: AvailabilityPredicate =
        Rc::new(|_, cx| AppState::global(cx).workspace.read(cx).active(cx).is_some());
    let has_commit: AvailabilityPredicate = Rc::new(|_, cx| head_commit(cx).is_some());
    for command in [
        Command::new(Show, "Show changes", Category::Changes)
            .synonyms(&["working tree", "status", "stage"])
            .available(Availability::When(has_repository)),
        Command::new(StageAll, "Stage all changes", Category::Changes)
            .synonyms(&["add all", "include all"])
            .available(Availability::InFocus),
        Command::new(UnstageAll, "Unstage all changes", Category::Changes)
            .synonyms(&["reset", "exclude all"])
            .available(Availability::InFocus),
        Command::new(DiscardAll, "Discard all changes", Category::Changes)
            .synonyms(&["revert", "clean", "throw away"])
            .available(Availability::InFocus),
        Command::new(Commit, "Commit", Category::Changes)
            .synonyms(&["save"])
            .available(Availability::InFocus),
        Command::new(CommitAndPush, "Commit and push", Category::Changes)
            .available(Availability::InFocus),
        Command::new(AmendLastCommit, "Amend last commit", Category::Changes)
            .synonyms(&["edit commit", "reword"])
            .available(Availability::When(has_commit.clone())),
        Command::new(UndoLastCommit, "Undo last commit", Category::Changes)
            .synonyms(&["uncommit", "reset soft"])
            .available(Availability::When(has_commit)),
        Command::new(Filter, "Filter changed files", Category::Changes)
            .synonyms(&["search files"])
            .available(Availability::InFocus),
        Command::new(FocusSummary, "Focus commit summary", Category::Changes)
            .synonyms(&["commit message"])
            .available(Availability::InFocus),
        Command::new(
            ToggleStagingMode,
            "Toggle staged and unstaged sections",
            Category::Changes,
        )
        .synonyms(&["split mode", "simple mode", "index"])
        .available(Availability::InFocus),
        Command::new(ToggleTree, "Toggle folder tree", Category::Changes)
            .synonyms(&["tree view", "flat list"])
            .available(Availability::InFocus),
        Command::new(
            ToggleLineSelection,
            "Toggle line selection",
            Category::Changes,
        )
        .synonyms(&["stage lines", "gutter"])
        .available(Availability::InFocus),
    ] {
        CommandRegistry::register(command, cx);
    }
}

/// What "Undo last commit" says while a merge, rebase, cherry-pick or revert is in progress.
const FINISH_OPERATION_FIRST: &str = "Finish the operation in progress first";

/// What "Discard all changes" says during a merge.
const ABORT_MERGE_TO_DISCARD: &str = "Abort the merge to discard everything";

/// Whether a merge has stopped before its commit in `model`'s repository.
fn merge_in_progress(model: &Entity<RepositoryModel>, cx: &App) -> bool {
    model
        .read(cx)
        .snapshot()
        .is_some_and(|snapshot| matches!(*snapshot.operation, lycoris_git::Operation::Merge { .. }))
}

/// The active repository's model and `HEAD` commit, when there is a commit.
fn head_commit(cx: &App) -> Option<(Entity<RepositoryModel>, Oid)> {
    let model = AppState::global(cx).workspace.read(cx).active(cx)?.clone();
    let oid = model.read(cx).snapshot()?.head.oid()?;
    Some((model, oid))
}

/// What another screen asked the composer to do, for the repository it was asked in.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Handoff {
    /// Check Amend.
    Amend,
    /// Put this message into the fields: a squash merge's, or the one of the commit "Undo last
    /// commit" took back.
    Restore {
        message: String,
        undone: Option<Oid>,
    },
}

/// The handoff waiting for the Changes screen; it takes it when it shows.
#[derive(Debug, Default)]
struct PendingHandoff(Option<(RepoId, Handoff)>);

impl Global for PendingHandoff {}

/// The paths with a staged change (with the staged blob) and with an unstaged change in one
/// status (conflicts left out), compared from one status to the next for
/// `behaviour.stage_new_changes`.
#[derive(Debug, Default)]
struct KnownPaths {
    index: HashMap<BString, Option<Oid>>,
    worktree: HashSet<BString>,
}

impl KnownPaths {
    /// The paths of `status`.
    fn of(status: &Status) -> KnownPaths {
        let mut known = KnownPaths::default();
        for entry in status
            .entries
            .iter()
            .filter(|entry| entry.conflict.is_none())
        {
            if entry.index.is_some() {
                known.index.insert(entry.path.clone(), entry.index_oid);
            }
            if entry.worktree.is_some() {
                known.worktree.insert(entry.path.clone());
            }
        }
        known
    }

    /// The paths with a working-tree change now that had none in `previous`, except those
    /// whose staged change was rewritten at the same time: an unstage, whole or one hunk (here
    /// or with `git reset -p` in a terminal), moves a change from the index to the working
    /// tree, and the user meant to leave it there. A path still staged with the same blob was
    /// edited again.
    fn started_changing_since(&self, previous: &KnownPaths) -> Vec<BString> {
        self.worktree
            .iter()
            .filter(|path| !previous.worktree.contains(*path))
            .filter(|path| match previous.index.get(*path) {
                None => true,
                Some(staged) => self.index.get(*path) == Some(staged),
            })
            .cloned()
            .collect()
    }
}

fn hand_off(repo: RepoId, handoff: Handoff, cx: &mut App) {
    cx.set_global(PendingHandoff(Some((repo, handoff))));
    navigate(Screen::Changes, cx);
}

/// Shows Changes with `message` in the commit fields of repository `repo` (a squash merge's
/// list of the commits it staged). What was typed there is set aside.
pub(crate) fn compose_message(repo: RepoId, message: String, cx: &mut App) {
    let undone = None;
    hand_off(repo, Handoff::Restore { message, undone }, cx);
}

/// Shows Changes with Amend checked.
///
/// During a merge, or a cherry-pick stopped on its commit, git refuses to amend
/// ([`AmendBlock`]): the command says so in a sentence and leaves the composer alone, as its
/// checkbox is disabled then. A rebase stopped at an `edit` step amends as usual.
fn amend_last_commit(cx: &mut App) {
    let Some((model, _)) = head_commit(cx) else {
        return;
    };
    let read = model.read(cx);
    let repo = read.id;
    let blocked = read
        .snapshot()
        .and_then(|snapshot| AmendBlock::of(&snapshot.operation));
    if let Some(block) = blocked {
        notices::post(
            lycoris_state::NewNotice::info(block.reason()).scope(repo),
            cx,
        );
        return;
    }
    navigate(Screen::Changes, cx);
    // After the navigation, which gives the focus to the screen: the message takes it, so that
    // what is typed next goes there and not to the file list's one-key commands.
    cx.defer(move |cx| cx.set_global(PendingHandoff(Some((repo, Handoff::Amend)))));
}

/// Undoes the last commit of the active repository: a soft reset to its parent (a root
/// commit leaves its branch unborn again, a merge commit's merge is in progress again), its
/// message back into the composer and a toast with Undo. Unavailable on an unborn branch; a
/// root commit on a detached `HEAD` has nothing to go back to and is left alone. A commit
/// made since the repository was last read is never taken back with it: the undo is refused
/// in a sentence instead.
///
/// Refused in a sentence while a merge, rebase, cherry-pick or revert is in progress, as
/// History's menu leaves it out then: git refuses the reset mid-merge in its own words, and
/// mid-rebase it would quietly take the commit just replayed out of the rebase. The palette,
/// the key and the composer's Undo all arrive here whatever the repository is doing.
fn undo_last_commit(cx: &mut App) {
    let Some((model, _)) = head_commit(cx) else {
        return;
    };
    if !is_idle(&model, cx) {
        let repo = model.read(cx).id;
        let notice = lycoris_state::NewNotice::info(FINISH_OPERATION_FIRST).scope(repo);
        notices::post(notice, cx);
        return;
    }
    let read = staging::read_last_commit(&model, cx);
    cx.spawn(async move |cx| {
        let Some(last) = read.await else {
            return;
        };
        let task = cx.update(|cx| staging::undo_commit(&model, &last, cx));
        let Ok(outcome) = task.await else {
            return;
        };
        cx.update(|cx| {
            let repo = model.read(cx).id;
            let summary = message::split(&last.message).summary;
            let mut notice =
                lycoris_state::NewNotice::success(format!("Undid commit “{summary}”")).scope(repo);
            if let Some(entry) = outcome.oplog {
                notice = notice.undo(entry);
            }
            notices::post(notice, cx);
            let handoff = Handoff::Restore {
                message: last.message,
                undone: Some(last.oid),
            };
            hand_off(repo, handoff, cx);
        });
    })
    .detach();
}

/// The list as last derived, and what it was derived from.
#[derive(Debug, Default)]
struct Derived {
    list: ChangeList,
    /// The repository and status generation the list shows.
    generation: Option<(RepoId, u64)>,
}

/// The Changes screen.
pub struct Changes {
    focus_handle: FocusHandle,
    list_focus: FocusHandle,
    repository: ActiveRepository,
    options: ListOptions,
    derived: Derived,
    /// Untracked directories git reports as wholly new, for the status generation they were
    /// read at.
    untracked_dirs: (Option<(RepoId, u64)>, Arc<Vec<BString>>),
    derive_task: Option<Task<()>>,
    selection: BTreeSet<RowKey>,
    cursor: Option<RowKey>,
    anchor: Option<RowKey>,
    scroll: UniformListScrollHandle,
    filter: Entity<TextInput>,
    filter_open: bool,
    status_menu: Option<Entity<Menu>>,
    row_menu: Option<(Point<Pixels>, Entity<Menu>)>,
    list_width: Pixels,
    composer: Entity<Composer>,
    conflicts: Entity<ConflictPanel>,
    /// The diff header's legend while a conflicted file shows.
    legend: Entity<ConflictLegend>,
    diff: Entity<DiffPane>,
    sides: Entity<DiffSides>,
    /// Simple mode, partially staged file: the staged part is shown instead of the unstaged.
    staged_side: bool,
    /// The line-selection gutter is on (`L`).
    line_selection: bool,
    summary: Entity<ScreenSummary>,
    /// The paths with a staged and with an unstaged change in each repository's last status,
    /// for `behaviour.stage_new_changes`.
    known_paths: HashMap<RepoId, KnownPaths>,
    last_commit: Option<(Oid, SharedString)>,
    last_commit_task: Option<Task<()>>,
    /// Measuring a discard-all before it runs (or asks); latest wins.
    discard_all_task: Option<Task<()>>,
    /// The last staging write (stage, unstage, lines). Dropping an earlier one when a new one
    /// starts does not cancel its job: the write queue runs every job in order.
    staging_task: Option<staging::Pending>,
    /// The default branch of the current branch's remote, for the empty screen's button.
    remote_default: next_step::RemoteDefault,
    _subscriptions: Vec<Subscription>,
}

impl Changes {
    /// Builds the screen over the active repository.
    pub(crate) fn new(window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let repository = ActiveRepository::new(
            RefreshScope::STATUS | RefreshScope::HEAD | RefreshScope::BRANCHES,
            window,
            cx,
            |this: &mut Self, _, cx| this.repository_changed(cx),
        );
        let filter = cx.new(|cx| {
            TextInput::new(window, cx)
                .search()
                .placeholder("Filter files")
        });
        let composer = cx.new(|cx| Composer::new(window, cx));
        let conflicts = cx.new(|cx| ConflictPanel::new(window, cx));
        let legend = cx.new(|_| ConflictLegend::default());
        let diff = cx.new(|cx| DiffPane::new(window, cx));
        let changes = cx.weak_entity();
        diff.update(cx, |diff, _| {
            let changes = changes.clone();
            diff.set_context_entries(move |context, window, cx| {
                changes.upgrade().map_or_else(Vec::new, |screen| {
                    screen
                        .read(cx)
                        .diff_context_entries(&changes, context, window, cx)
                })
            });
        });
        let sides = cx.new(|_| DiffSides::new(changes));
        let summary = cx.new(|_| ScreenSummary::default());
        let settings = AppState::global(cx).settings.clone();
        let mode = settings.read(cx).settings().behaviour.staging_mode;
        let focus_handle = cx.focus_handle();
        let view = diff.read(cx).view().clone();
        let subscriptions = vec![
            cx.subscribe_in(&filter, window, Self::on_filter_event),
            cx.subscribe_in(&composer, window, |this, _, event, window, cx| {
                this.on_composer_event(event, window, cx);
            }),
            cx.subscribe(&conflicts, Self::on_conflict_event),
            cx.observe(&conflicts, |this, panel, cx| {
                this.conflicts_changed(&panel, cx);
            }),
            cx.subscribe(&diff, |this, _, event, cx| {
                this.on_diff_pane_event(*event, cx);
            }),
            cx.subscribe(&view, Self::on_diff_view_event),
            cx.observe(&settings, |this, settings, cx| {
                this.settings_changed(&settings, cx);
            }),
            // The empty screen's button follows the current branch's pull request.
            cx.observe(&AppState::global(cx).sync.clone(), |_, _, cx| cx.notify()),
            cx.observe_global_in::<PendingHandoff>(window, |this, window, cx| {
                this.take_handoff(window, cx);
            }),
        ];
        let mut changes = Changes {
            focus_handle,
            list_focus: cx.focus_handle(),
            repository,
            options: ListOptions {
                mode,
                tree: crate::ui_state::view_flag(TREE_VIEW, cx).unwrap_or(false),
                ..ListOptions::default()
            },
            derived: Derived::default(),
            untracked_dirs: (None, Arc::default()),
            derive_task: None,
            selection: BTreeSet::new(),
            cursor: None,
            anchor: None,
            scroll: UniformListScrollHandle::new(),
            filter,
            filter_open: false,
            status_menu: None,
            row_menu: None,
            list_width: crate::ui_state::pane_width(
                LIST_SPLITTER,
                metrics::CHANGES_LIST_WIDTH,
                (
                    metrics::CHANGES_LIST_MIN_WIDTH,
                    metrics::CHANGES_LIST_MAX_WIDTH,
                ),
                cx,
            ),
            composer,
            conflicts,
            legend,
            diff,
            sides,
            staged_side: false,
            line_selection: true,
            summary,
            known_paths: HashMap::new(),
            last_commit: None,
            last_commit_task: None,
            discard_all_task: None,
            staging_task: None,
            remote_default: next_step::RemoteDefault::default(),
            _subscriptions: subscriptions,
        };
        changes.repository_changed(cx);
        changes.take_handoff(window, cx);
        let weak = cx.weak_entity();
        panes::register(cx, move |changes: &Self, cx| changes.panes(&weak, cx));
        changes
    }

    /// The diff of the file under the cursor (or the last commit's, without changes): tests
    /// wait on it to have loaded before acting on the diff.
    pub fn diff_pane(&self) -> &Entity<DiffPane> {
        &self.diff
    }

    /// The conflicts panel above the file list: tests read its guidance.
    pub fn conflict_panel(&self) -> &Entity<ConflictPanel> {
        &self.conflicts
    }

    /// The legend a conflicted file's diff carries in its header.
    pub fn conflict_legend(&self) -> &Entity<ConflictLegend> {
        &self.legend
    }

    /// Why the commit button is disabled right now (its tooltip), or `None` while it can be
    /// pressed.
    pub fn commit_blocked(&self, cx: &App) -> Option<SharedString> {
        self.composer.read(cx).blocked(cx)
    }

    /// The commit box's notes as they are stacked, worst first, folded ones included: each
    /// note's sentence and the labels of its buttons.
    pub fn commit_notes(&self, cx: &mut App) -> Vec<(String, Vec<String>)> {
        self.composer.update(cx, Composer::note_labels)
    }

    /// Whether the staged files are still being measured for the large-file note.
    /// The commit button does not wait for it.
    pub fn is_measuring_staged_files(&self, cx: &App) -> bool {
        self.composer.read(cx).is_measuring_large_files()
    }

    /// "2 of 12 files staged", as the status bar shows it.
    pub(crate) fn summary(&self) -> SharedString {
        summary::text(
            self.derived.list.staged,
            self.derived.list.files,
            self.derived.list.conflicts,
        )
    }

    fn model(&self, cx: &App) -> Option<Entity<RepositoryModel>> {
        self.repository.model(cx).cloned()
    }

    fn repo_id(&self, cx: &App) -> Option<RepoId> {
        self.repository.model(cx).map(|model| model.read(cx).id)
    }

    // Following the repository.

    /// Re-derives everything the snapshot feeds: the list (off the UI thread), the composer's
    /// context and the last commit for the empty state.
    fn repository_changed(&mut self, cx: &mut Context<'_, Self>) {
        let Some(model) = self.model(cx) else {
            self.derived = Derived::default();
            self.derive_task = None;
            self.diff.update(cx, DiffPane::clear);
            self.composer.update(cx, |composer, cx| {
                composer.set_context(CommitContext::default(), None, cx);
            });
            cx.notify();
            return;
        };
        let repo = model.read(cx).id;
        if self
            .derived
            .generation
            .is_some_and(|(shown, _)| shown != repo)
        {
            // Another repository's files: gone at once, not when the new list is ready, so
            // nothing pressed meanwhile acts on them in this repository.
            self.forget_list(cx);
        }
        let Some(snapshot) = model.read(cx).snapshot().cloned() else {
            cx.notify();
            return;
        };
        self.read_remote_default(&model, &snapshot, cx);
        if snapshot.status_pending {
            // The working tree is still being read: an empty status is not a clean one.
            self.wait_for_status(&model, cx);
            cx.notify();
            return;
        }
        let generation = (repo, snapshot.status_generation);
        self.update_composer_context(&model, cx);
        self.load_last_commit(&model, cx);
        if self.derived.generation != Some(generation) || self.derive_task.is_some() {
            self.derive(&model, Arc::clone(&snapshot.status), generation, cx);
        } else {
            self.after_derive(cx);
        }
        cx.notify();
    }

    /// Derives the list for `status`; when the untracked directories of this generation are
    /// not known yet, reads them first. Latest wins.
    fn derive(
        &mut self,
        model: &Entity<RepositoryModel>,
        status: Arc<Status>,
        generation: (RepoId, u64),
        cx: &mut Context<'_, Self>,
    ) {
        let options = self.options.clone();
        let known_dirs =
            (self.untracked_dirs.0 == Some(generation)).then(|| Arc::clone(&self.untracked_dirs.1));
        let has_untracked = status
            .entries
            .iter()
            .any(|entry| entry.worktree == Some(lycoris_git::Change::Untracked));
        let repository = model.read(cx).repository().cloned();
        // A derivation that is replaced stops its git read.
        let interrupt = Interrupt::new();
        let guard = interrupt.on_drop();
        self.derive_task = Some(cx.spawn(async move |this, cx| {
            let _interrupt_on_drop = guard;
            let (dirs, list, known) = cx
                .background_spawn(async move {
                    let dirs = match known_dirs {
                        Some(dirs) => dirs,
                        None if has_untracked => Arc::new(
                            repository
                                .map_or_else(Vec::new, |repo| untracked_dirs(&repo, &interrupt)),
                        ),
                        None => Arc::default(),
                    };
                    let list = rows::build(&status, &dirs, &options);
                    (dirs, list, KnownPaths::of(&status))
                })
                .await;
            this.update(cx, |this, cx| {
                this.derive_task = None;
                if this.repo_id(cx) != Some(generation.0) {
                    // Another repository was opened meanwhile: this list is not its.
                    return;
                }
                this.untracked_dirs = (Some(generation), dirs);
                this.derived = Derived {
                    list,
                    generation: Some(generation),
                };
                this.stage_new_changes(known, cx);
                this.after_derive(cx);
                cx.notify();
            })
            .ok();
        }));
    }

    /// Derives the list again with the current options (filter, tree, mode).
    fn rederive(&mut self, cx: &mut Context<'_, Self>) {
        let Some(model) = self.model(cx) else {
            return;
        };
        let Some(snapshot) = model.read(cx).snapshot().cloned() else {
            return;
        };
        if snapshot.status_pending {
            // Nothing to derive from yet; the first status derives with these options.
            return;
        }
        let generation = (model.read(cx).id, snapshot.status_generation);
        self.derive(&model, Arc::clone(&snapshot.status), generation, cx);
    }

    /// After the list changed: keeps the selection on rows that still exist (the cursor falls
    /// to its neighbour), lets the diff follow, and updates the counts shown elsewhere.
    fn after_derive(&mut self, cx: &mut Context<'_, Self>) {
        let list = &self.derived.list;
        list.retain_listed(&mut self.selection);
        if let Some(cursor) = &self.cursor
            && list.find(cursor).is_none()
        {
            // The row moved: a split-mode file changes section once fully staged or unstaged.
            let moved = list
                .file_rows()
                .find(|row| row.key.path == cursor.path)
                .map(|row| row.key.clone());
            self.cursor = moved.or_else(|| list.file_rows().next().map(|row| row.key.clone()));
            self.selection.clear();
            self.selection.extend(self.cursor.clone());
        }
        // While a conflict is selected the diff stays on it until a changed file is picked.
        if self.cursor.is_none() && self.conflicts.read(cx).selection().is_none() {
            self.cursor = list.file_rows().next().map(|row| row.key.clone());
            self.selection.extend(self.cursor.clone());
        }
        self.sync_diff(cx);
        self.update_counts(cx);
    }

    fn update_counts(&mut self, cx: &mut Context<'_, Self>) {
        let text = self.summary();
        self.summary
            .update(cx, |summary, cx| summary.set_text(text, cx));
        if let Some(model) = self.model(cx) {
            self.update_composer_context(&model, cx);
        }
    }

    fn update_composer_context(&self, model: &Entity<RepositoryModel>, cx: &mut Context<'_, Self>) {
        let read = model.read(cx);
        let snapshot = read.snapshot();
        let head = snapshot.map(|snapshot| &snapshot.head);
        let branch = head
            .and_then(|head| head.branch_name())
            .map(|name| SharedString::from(name.to_str_lossy().into_owned()));
        let pushed_to = snapshot.and_then(|snapshot| {
            let branch = snapshot.branches.iter().find(|branch| branch.is_head)?;
            let upstream = branch.upstream.as_ref()?;
            match upstream.state {
                lycoris_git::UpstreamState::Tracking(counts) if counts.ahead == 0 => {
                    let name = upstream.name.to_str_lossy();
                    let remote = name.split_once('/').map_or(&*name, |(remote, _)| remote);
                    Some(SharedString::from(remote.to_owned()))
                }
                _ => None,
            }
        });
        let context = CommitContext {
            repo: Some(read.id),
            staged: self.derived.list.staged,
            hidden_staged: self.derived.list.hidden_staged,
            branch,
            detached: matches!(head, Some(lycoris_git::Head::Detached { .. })),
            head: head.and_then(lycoris_git::Head::oid),
            pushed_to,
            amend_blocked: snapshot.and_then(|snapshot| AmendBlock::of(&snapshot.operation)),
        };
        let model = model.clone();
        self.composer.update(cx, |composer, cx| {
            composer.set_context(context, Some(&model), cx);
            composer.check_large_files(&model, cx);
        });
    }

    /// Reads the summary of `HEAD`'s commit for the empty state.
    fn load_last_commit(&mut self, model: &Entity<RepositoryModel>, cx: &mut Context<'_, Self>) {
        let read = model.read(cx);
        let head = read.snapshot().and_then(|snapshot| snapshot.head.oid());
        if self.last_commit.as_ref().map(|(oid, _)| *oid) == head && head.is_some() {
            return;
        }
        let (Some(repository), Some(head)) = (read.repository().cloned(), head) else {
            self.last_commit = None;
            self.last_commit_task = None;
            return;
        };
        let read = cx.background_spawn(async move {
            repository
                .commit(head)
                .ok()
                .map(|detail| SharedString::from(detail.summary.to_str_lossy().into_owned()))
        });
        self.last_commit_task = Some(cx.spawn(async move |this, cx| {
            let summary = read.await;
            this.update(cx, |this, cx| {
                this.last_commit = summary.map(|summary| (head, summary));
                cx.notify();
            })
            .ok();
        }));
    }

    /// Stages paths whose working tree started changing between the last status and `now`, when
    /// `behaviour.stage_new_changes` is on. The first status of a repository only
    /// records what is there.
    ///
    /// A staged file edited again gains a working-tree change, so it is staged again. A file
    /// the user unstages, wholly or one hunk, gains one too, but its staged blob changes (or
    /// disappears) in the same status (the change moved from the index to the working tree):
    /// that is not new work, so it stays unstaged.
    fn stage_new_changes(&mut self, now: KnownPaths, cx: &mut Context<'_, Self>) {
        let Some(model) = self.model(cx) else {
            return;
        };
        let repo = model.read(cx).id;
        let enabled = AppState::global(cx)
            .settings
            .read(cx)
            .settings()
            .behaviour
            .stage_new_changes;
        let new = self
            .known_paths
            .get(&repo)
            .filter(|_| enabled)
            .map(|previous| now.started_changing_since(previous));
        self.known_paths.insert(repo, now);
        if let Some(new) = new.filter(|new| !new.is_empty()) {
            self.staging_task = Some(staging::stage_new(&model, new, cx));
        }
    }

    fn take_handoff(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(repo) = self.repo_id(cx) else {
            return;
        };
        let pending = cx
            .try_global::<PendingHandoff>()
            .and_then(|pending| pending.0.clone());
        let Some((for_repo, handoff)) = pending else {
            return;
        };
        if for_repo != repo {
            return;
        }
        cx.set_global(PendingHandoff(None));
        self.composer.update(cx, |composer, cx| match handoff {
            Handoff::Amend => composer.set_amend(true, cx),
            Handoff::Restore { message, undone } => composer.restore_message(&message, undone, cx),
        });
        let focus = self.composer.read(cx).summary_focus(cx);
        focus.focus(window, cx);
    }

    // Events.

    fn settings_changed(&mut self, settings: &Entity<SettingsModel>, cx: &mut Context<'_, Self>) {
        let mode = settings.read(cx).settings().behaviour.staging_mode;
        if mode != self.options.mode {
            self.options.mode = mode;
            self.selection.clear();
            self.cursor = None;
            self.rederive(cx);
        }
    }

    /// What the status bar shows while the screen is current: the staged count and the
    /// Commit and Stage hints.
    pub(crate) fn status(&self) -> ScreenStatus {
        ScreenStatus::new()
            .summary(self.summary.clone())
            .hint(Commit, "Commit")
            .hint(ToggleStage, "Stage")
    }

    fn on_filter_event(
        &mut self,
        filter: &Entity<TextInput>,
        event: &TextInputEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        match event {
            TextInputEvent::Changed => {
                self.options.text = filter.read(cx).text().to_owned();
                self.rederive(cx);
            }
            TextInputEvent::Confirmed => window.focus(&self.list_focus, cx),
            TextInputEvent::Cancelled => self.close_filter(window, cx),
            _ => {}
        }
    }

    /// A commit was made: the focus returns to the list when that repository is still on
    /// screen and the next message was not begun meanwhile, and Commit and Push pushes the repository that committed, whichever is active
    /// now.
    fn on_composer_event(
        &mut self,
        event: &ComposerEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let ComposerEvent::Committed {
            push,
            typing,
            model,
        } = event;
        if !typing && self.model(cx).as_ref() == Some(model) {
            window.focus(&self.list_focus, cx);
        }
        if *push && let Some(controller) = crate::sync::SyncController::global(cx) {
            controller.update(cx, |controller, cx| controller.push_repository(model, cx));
        }
    }

    /// A conflicted file was picked in the conflicts panel: it replaces the list's file.
    fn on_conflict_event(
        &mut self,
        _: Entity<ConflictPanel>,
        event: &ConflictPanelEvent,
        cx: &mut Context<'_, Self>,
    ) {
        let ConflictPanelEvent::Selected(_) = event;
        self.cursor = None;
        self.selection.clear();
        self.sync_diff(cx);
        cx.notify();
    }

    /// The conflicts panel changed: the sides' names, read after each refresh, reach the
    /// legend and the summary of a conflict without a diff.
    fn conflicts_changed(&mut self, panel: &Entity<ConflictPanel>, cx: &mut Context<'_, Self>) {
        let sides = panel.read(cx).sides().cloned();
        self.legend
            .update(cx, |legend, cx| legend.set_sides(sides.as_ref(), cx));
        cx.notify();
    }

    fn on_diff_pane_event(&mut self, event: DiffPaneEvent, cx: &mut Context<'_, Self>) {
        match event {
            DiffPaneEvent::Loaded => self.apply_line_selection(cx),
            DiffPaneEvent::NextFile => self.step_file(true, cx),
            DiffPaneEvent::PreviousFile => self.step_file(false, cx),
        }
    }

    fn on_diff_view_event(
        &mut self,
        _: Entity<lycoris_ui::DiffView>,
        event: &DiffViewEvent,
        cx: &mut Context<'_, Self>,
    ) {
        match event {
            DiffViewEvent::HunkAction(hunk) => self.hunk_action(*hunk, cx),
            DiffViewEvent::FileAction => self.file_action(cx),
            DiffViewEvent::SelectionChanged
            | DiffViewEvent::ExpandContext(_)
            | DiffViewEvent::FindChanged
            | DiffViewEvent::ContextMenu { .. }
            | DiffViewEvent::LinesSelected { .. } => {}
        }
    }

    // The diff.

    /// The diff the cursor row shows: simple mode shows a file's unstaged change, or its
    /// staged change when nothing else is left (or when the toolbar asks for it).
    fn diff_file(&self, row: &FileRow) -> Option<DiffFile> {
        if row.directory_files.is_some() {
            return None;
        }
        let source = match row.key.section {
            Section::Staged => DiffSource::Staged,
            Section::Unstaged | Section::All if row.untracked => {
                DiffSource::Untracked(row.key.path.clone())
            }
            Section::All if row.staged && (!row.unstaged || self.staged_side) => DiffSource::Staged,
            Section::Unstaged | Section::All => DiffSource::Unstaged,
        };
        let mut file = DiffFile::new(source, row.key.path.clone());
        if file.source == DiffSource::Staged {
            file.old_path.clone_from(&row.old_path);
        }
        Some(file)
    }

    fn cursor_row(&self) -> Option<&FileRow> {
        self.cursor
            .as_ref()
            .and_then(|key| self.derived.list.find(key))
    }

    /// The diff of the selected conflict: its file with markers against git's "ours" side.
    /// `None` without a selected conflict, and for one without merged content (a deleted
    /// side), which shows a summary instead ([`Changes::render_conflict_summary`]).
    fn conflict_diff(&self, cx: &App) -> Option<DiffFile> {
        let conflict = self.conflicts.read(cx).selection()?;
        has_content(conflict.kind).then(|| {
            DiffFile::new(
                DiffSource::Conflict(conflict.path.clone()),
                conflict.path.clone(),
            )
        })
    }

    /// Whether the diff shown is a conflicted file's, where staging keys are refused.
    fn shows_conflict(&self, cx: &App) -> bool {
        matches!(
            self.diff.read(cx).file().map(|file| &file.source),
            Some(DiffSource::Conflict(_))
        )
    }

    /// A staging or discarding key on a conflicted file: nothing is staged, and the
    /// conflicts panel says to resolve the file first.
    fn refuse_staging(&mut self, cx: &mut Context<'_, Self>) {
        self.conflicts
            .update(cx, ConflictPanel::explain_resolve_first);
    }

    /// Shows the cursor row's diff, or the selected conflict's without a cursor row; the same
    /// file again only reloads, so a line selection in progress survives a refresh that did
    /// not change it.
    fn sync_diff(&mut self, cx: &mut Context<'_, Self>) {
        let Some(model) = self.model(cx) else {
            return;
        };
        let row = self.cursor_row().cloned();
        Self::record_cursor(row.as_ref(), cx);
        let partial = row
            .as_ref()
            .is_some_and(|row| row.key.section == Section::All && row.staged && row.unstaged);
        if !partial {
            self.staged_side = false;
        }
        let conflict = row.is_none().then(|| self.conflict_diff(cx)).flatten();
        let toolbar: Option<gpui::AnyView> = if partial {
            Some(self.sides.clone().into())
        } else {
            conflict.as_ref().map(|_| self.legend.clone().into())
        };
        let file = row
            .as_ref()
            .and_then(|row| self.diff_file(row))
            .or(conflict);
        let staged_side = self.staged_side;
        self.sides
            .update(cx, |sides, cx| sides.set_staged(staged_side, cx));
        self.diff.update(cx, |diff, cx| {
            diff.set_toolbar(toolbar, cx);
            match file {
                Some(file) if diff.file() == Some(&file) => diff.reload(cx),
                Some(file) => diff.show(&model, file, cx),
                None => diff.clear(cx),
            }
        });
        self.apply_line_selection(cx);
    }

    /// Shows the staged or the unstaged part of a partially staged file (simple mode).
    fn show_staged_side(&mut self, staged: bool, cx: &mut Context<'_, Self>) {
        if self.staged_side != staged {
            self.staged_side = staged;
            self.sync_diff(cx);
        }
    }

    /// The line action of the diff shown: staging lines of an unstaged or untracked diff,
    /// unstaging lines of a staged one. None for a conflicted file's diff, which has no
    /// cursor row: resolving goes through the conflicts panel.
    fn line_action(&self, cx: &App) -> Option<LineAction> {
        self.cursor_row()?;
        match self.diff.read(cx).file()?.source {
            DiffSource::Unstaged | DiffSource::Untracked(_) => Some(LineAction::Stage),
            DiffSource::Staged => Some(LineAction::Unstage),
            DiffSource::Conflict(_)
            | DiffSource::Commit(_)
            | DiffSource::Range { .. }
            | DiffSource::Stash(_)
            | DiffSource::StashUntracked(_) => None,
        }
    }

    fn apply_line_selection(&mut self, cx: &mut Context<'_, Self>) {
        let mode =
            self.line_action(cx)
                .filter(|_| self.line_selection)
                .map(|action| match action {
                    LineAction::Stage => LineSelectionMode {
                        hunk_action: "Stage hunk".into(),
                        selected_word: "selected".into(),
                        patch: lycoris_diff::PatchMode::Stage,
                    },
                    LineAction::Unstage => LineSelectionMode {
                        hunk_action: "Unstage hunk".into(),
                        selected_word: "selected".into(),
                        patch: lycoris_diff::PatchMode::Unstage,
                    },
                });
        let enabled = self.diff.read(cx).line_selection_enabled();
        if enabled != mode.is_some() || mode.is_some() {
            self.diff
                .update(cx, |diff, cx| diff.set_line_selection(mode, cx));
        }
    }

    /// The lines of hunk `hunk` that are selected, or the whole hunk when none is.
    fn hunk_selection(
        &self,
        hunk: usize,
        cx: &App,
    ) -> Option<(Arc<lycoris_diff::FileDiff>, LineSelection)> {
        let file = self.diff.read(cx).current_diff(cx)?;
        let selected = self.diff.read(cx).view().read(cx).selection().clone();
        let mut in_hunk = LineSelection::new();
        for id in selected.iter().filter(|id| id.hunk == hunk) {
            in_hunk.insert(id);
        }
        if in_hunk.is_empty() {
            in_hunk = LineSelection::hunk(&file, hunk);
        }
        Some((file, in_hunk))
    }

    /// Enter or the hunk button: stages (or, in a staged diff, unstages) the hunk's selected
    /// lines, or the whole hunk.
    fn hunk_action(&mut self, hunk: usize, cx: &mut Context<'_, Self>) {
        let (Some(model), Some(action)) = (self.model(cx), self.line_action(cx)) else {
            return;
        };
        if !self.diff.read(cx).allows_patches() {
            return;
        }
        let Some((file, selection)) = self.hunk_selection(hunk, cx) else {
            return;
        };
        if let Some(task) = staging::apply_lines(&model, &file, &selection, action, cx) {
            self.staging_task = Some(task);
        }
    }

    /// Shift+Enter: the whole file of the diff shown.
    fn file_action(&mut self, cx: &mut Context<'_, Self>) {
        let (Some(model), Some(action)) = (self.model(cx), self.line_action(cx)) else {
            return;
        };
        let Some(row) = self.cursor_row().cloned() else {
            return;
        };
        let task = match action {
            LineAction::Stage => staging::stage(&model, row.paths(), cx),
            LineAction::Unstage => staging::unstage(&model, row.paths(), cx),
        };
        self.staging_task = Some(task);
    }

    /// Delete in the diff: the selected lines, else the hunk under the cursor, of an unstaged
    /// diff. Staged lines are not discarded from the diff: unstage them first.
    fn discard_in_diff(&mut self, cx: &mut Context<'_, Self>) {
        if self.line_action(cx) != Some(LineAction::Stage) || !self.diff.read(cx).allows_patches() {
            return;
        }
        let Some(file) = self.diff.read(cx).current_diff(cx) else {
            return;
        };
        if !matches!(file.content, Content::Text(_)) {
            return;
        }
        let view = self.diff.read(cx).view().read(cx);
        let mut selection = view.selection().clone();
        if selection.is_empty() {
            let Some(hunk) = view.cursor_hunk() else {
                return;
            };
            selection = LineSelection::hunk(&file, hunk);
        }
        self.discard_lines(&file, &selection, cx);
    }

    /// Discards `selection` of `file` from the working tree, undoable from the toast that
    /// says how many lines went.
    fn discard_lines(
        &mut self,
        file: &lycoris_diff::FileDiff,
        selection: &LineSelection,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(model) = self.model(cx) else {
            return;
        };
        let lines = selection.len();
        let name = file
            .path()
            .map_or_else(String::new, |path| path.to_str_lossy().into_owned());
        if let Some(what) = staging::discard_lines(file, selection) {
            let done = if lines == 1 {
                format!("Discarded 1 line in {name}")
            } else {
                format!("Discarded {lines} lines in {name}")
            };
            staging::discard(&model, what, done, cx);
        }
    }

    // Writes from the list.

    /// The rows an action applies to: the selection when the cursor is in it, else the
    /// cursor row.
    fn targets(&self) -> Vec<FileRow> {
        let list = &self.derived.list;
        let in_selection = self
            .cursor
            .as_ref()
            .is_some_and(|cursor| self.selection.contains(cursor));
        if in_selection && self.selection.len() > 1 {
            list.file_rows()
                .filter(|row| self.selection.contains(&row.key))
                .cloned()
                .collect()
        } else {
            self.cursor_row().cloned().into_iter().collect()
        }
    }

    /// Stages `rows`, or unstages them when they are all fully staged (split mode: by
    /// section).
    fn toggle_rows(&mut self, rows: &[FileRow], cx: &mut Context<'_, Self>) {
        let Some(model) = self.model(cx) else {
            return;
        };
        if rows.is_empty() {
            return;
        }
        let unstage = rows.iter().all(|row| match row.key.section {
            Section::Staged => true,
            Section::Unstaged => false,
            Section::All => row.check == lycoris_ui::CheckState::Checked,
        });
        let paths: Vec<BString> = rows.iter().flat_map(FileRow::paths).collect();
        let task = if unstage {
            staging::unstage(&model, paths, cx)
        } else {
            staging::stage(&model, paths, cx)
        };
        self.staging_task = Some(task);
    }

    /// Discards `rows` (undoable), then moves the cursor past them at once, so a second
    /// Delete pressed before the list refreshes acts on the next file instead of the same
    /// one. The toast says when staged changes went too: a unified-list row stands for the
    /// whole file, index included.
    fn discard_rows(&mut self, rows: &[FileRow], cx: &mut Context<'_, Self>) {
        let Some(model) = self.model(cx) else {
            return;
        };
        if rows.is_empty() {
            return;
        }
        let only_unstaged = rows.iter().all(|row| row.key.section == Section::Unstaged);
        let staged_too = rows
            .iter()
            .any(|row| row.key.section == Section::All && row.staged);
        let paths: Vec<BString> = rows.iter().flat_map(FileRow::paths).collect();
        let what_went = match rows {
            [row] => row.key.path.to_str_lossy().into_owned(),
            rows => staging::files(rows.len()),
        };
        let done = if staged_too {
            format!("Discarded changes in {what_went}, staged changes too")
        } else {
            format!("Discarded changes in {what_went}")
        };
        let what = if only_unstaged {
            Discard::Unstaged(paths)
        } else {
            Discard::Paths(paths)
        };
        staging::discard(&model, what, done, cx);
        self.step_past(rows, cx);
    }

    /// Moves the cursor to the file row after the last of `gone` that is not itself in
    /// `gone`, else the nearest one before it; with none left, clears it (the refresh then
    /// picks the first row). Rows that left the list already move nothing.
    fn step_past(&mut self, gone: &[FileRow], cx: &mut Context<'_, Self>) {
        let list = &self.derived.list;
        if let Some(key) = list.beside(gone).cloned() {
            self.select(key, false, cx);
        } else if gone.iter().any(|row| list.find(&row.key).is_some()) {
            self.cursor = None;
            self.selection.clear();
            cx.notify();
        }
    }

    fn stage_all(&mut self, cx: &mut Context<'_, Self>) {
        if let Some(model) = self.model(cx) {
            self.staging_task = Some(staging::stage(&model, vec![BString::from(".")], cx));
        }
    }

    fn unstage_all(&mut self, cx: &mut Context<'_, Self>) {
        if let Some(model) = self.model(cx) {
            self.staging_task = Some(staging::unstage(&model, vec![BString::from(".")], cx));
        }
    }

    /// Ctrl+Shift+Backspace: every change, asking first for a large discard.
    ///
    /// Not during a merge: everything the merge brought counts as a change there, so with it
    /// all discarded the merge would still be in progress and its commit would record the
    /// other branch as merged without any of its work. Aborting the merge is what drops
    /// everything; one file at a time can still be discarded to keep this side of it.
    fn discard_all(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let files = self.derived.list.files;
        if files == 0 {
            return;
        }
        if let Some(model) = self.model(cx) {
            if merge_in_progress(&model, cx) {
                let repo = model.read(cx).id;
                let notice = lycoris_state::NewNotice::info(ABORT_MERGE_TO_DISCARD).scope(repo);
                notices::post(notice, cx);
                return;
            }
            self.discard_all_task = discard_all::discard_all(&model, files, window, cx);
        }
    }

    // Actions.

    fn toggle_line_selection(&mut self, cx: &mut Context<'_, Self>) {
        self.line_selection = !self.line_selection;
        self.apply_line_selection(cx);
        cx.notify();
    }

    fn open_filter(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.filter_open = true;
        self.filter.update(cx, TextInput::select_all);
        window.focus(&self.filter.focus_handle(cx), cx);
        cx.notify();
    }

    fn close_filter(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.filter_open = false;
        self.filter.update(cx, |filter, cx| filter.set_text("", cx));
        self.options.text.clear();
        self.options.status = None;
        self.rederive(cx);
        window.focus(&self.list_focus, cx);
        cx.notify();
    }

    fn toggle_tree(&mut self, cx: &mut Context<'_, Self>) {
        self.options.tree = !self.options.tree;
        crate::ui_state::remember_view_flag(TREE_VIEW, self.options.tree, cx);
        self.rederive(cx);
        cx.notify();
    }

    fn toggle_staging_mode(cx: &mut App) {
        let settings = AppState::global(cx).settings.clone();
        settings.update(cx, |settings, cx| {
            settings.update(
                |settings| {
                    settings.behaviour.staging_mode = match settings.behaviour.staging_mode {
                        StagingMode::Simple => StagingMode::Split,
                        StagingMode::Split => StagingMode::Simple,
                    };
                },
                cx,
            );
        });
    }

    fn focus_diff(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.diff.read(cx).diff(cx).is_some() {
            window.focus(&self.diff.focus_handle(cx), cx);
        }
    }

    fn focus_summary(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let focus = self.composer.read(cx).summary_focus(cx);
        window.focus(&focus, cx);
    }

    fn discard_focused(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.list_focus.is_focused(window) {
            let rows = self.targets();
            self.discard_rows(&rows, cx);
        } else if self.diff.focus_handle(cx).contains_focused(window, cx) {
            if self.shows_conflict(cx) {
                self.refuse_staging(cx);
            } else {
                self.discard_in_diff(cx);
            }
        } else if self.conflicts.focus_handle(cx).contains_focused(window, cx) {
            self.refuse_staging(cx);
        }
    }

    /// Space that no file list took: on the conflicts panel's rows it stages nothing.
    fn toggle_stage_elsewhere(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.conflicts.focus_handle(cx).contains_focused(window, cx) {
            self.refuse_staging(cx);
        }
    }

    fn commit(&mut self, push: bool, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.composer
            .update(cx, |composer, cx| composer.commit(push, window, cx));
    }

    // Rendering.

    fn render_content(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> AnyElement {
        let background = cx.theme().colors.bg_panel;
        // Before the working tree is read the column waits and shows no list (`pending`).
        let pending = self.pending(cx);
        let no_files = self.has_no_files();
        let empty = no_files && self.derived.list.conflicts == 0;
        // Only conflicts: the conflicts panel is the whole story, so no empty list under it.
        let only_conflicts = no_files && !empty;
        let changes = cx.weak_entity();
        let column = div()
            .w(self.list_width)
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .min_h_0()
            .child(self.conflicts.clone())
            .when(empty, |column| column.child(self.render_empty_column(cx)))
            .when_some(pending, |column, pending| {
                column.child(self.render_pending_column(pending, window, cx))
            })
            .when(only_conflicts, |column| {
                // The list's focus lives here while there is no list, so keys still reach
                // the screen; it hands itself on to the conflicts panel, where the work is.
                if self.list_focus.is_focused(window) {
                    let panel = self.conflicts.focus_handle(cx);
                    window.defer(cx, move |window, cx| panel.focus(window, cx));
                }
                column.child(div().track_focus(&self.list_focus).flex_1())
            })
            .when(!no_files && pending.is_none(), |column| {
                column
                    .child(self.render_list_header(window, cx))
                    .when(self.filter_open, |column| {
                        column.child(self.render_filter_row(cx))
                    })
                    .child(self.render_list(window, cx))
            })
            .child(self.composer.clone());
        let right = if empty || pending.is_some() {
            self.render_empty_detail(cx)
        } else {
            let row = self.cursor_row().cloned();
            match row.filter(|row| row.directory_files.is_some()) {
                Some(row) => Self::render_directory_detail(&row, cx),
                None if self.cursor.is_none() => self
                    .render_conflict_summary(cx)
                    .unwrap_or_else(|| self.render_diff(cx)),
                None => self.render_diff(cx),
            }
        };
        div()
            .size_full()
            .flex()
            .bg(background)
            .child(column)
            .child(self.splitter().on_resize(move |width, _, cx| {
                changes
                    .update(cx, |changes, cx| {
                        changes.list_width = width;
                        crate::ui_state::remember_pane_width(LIST_SPLITTER, width, cx);
                        cx.notify();
                    })
                    .ok();
            }))
            .child(right)
            .into_any_element()
    }

    /// The diff pane. On a conflicted file's diff the staging keys stop here, before the
    /// view takes them, and the conflicts panel explains why.
    fn render_diff(&self, cx: &mut Context<'_, Self>) -> AnyElement {
        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .when(self.shows_conflict(cx), |pane| {
                pane.capture_action(cx.listener(|this, _: &diff_actions::ToggleLine, _, cx| {
                    this.refuse_staging(cx);
                    cx.stop_propagation();
                }))
                .capture_action(cx.listener(|this, _: &diff_actions::HunkAction, _, cx| {
                    this.refuse_staging(cx);
                    cx.stop_propagation();
                }))
                .capture_action(cx.listener(
                    |this, _: &diff_actions::FileAction, _, cx| {
                        this.refuse_staging(cx);
                        cx.stop_propagation();
                    },
                ))
            })
            .child(self.diff.clone())
            .into_any_element()
    }

    /// The right side for a selected conflict without merged content (one side deleted the
    /// file or never had it): what happened and how to resolve it, from the panel. `None`
    /// for a conflict whose diff shows it.
    fn render_conflict_summary(&self, cx: &mut Context<'_, Self>) -> Option<AnyElement> {
        let panel = self.conflicts.read(cx);
        let file = panel.selection()?;
        let summary = crate::conflicts::summary(file.kind, panel.sides())?;
        let path = SharedString::from(file.path.to_str_lossy().into_owned());
        let theme = cx.theme();
        Some(
            div()
                .debug_selector(|| "conflict-summary".into())
                .flex_1()
                .min_w_0()
                .h_full()
                .p_8()
                .flex()
                .flex_col()
                .gap_1()
                .border_l(metrics::HAIRLINE)
                .border_color(theme.colors.border_subtle)
                .child(
                    div()
                        .type_style(theme.typography.md_medium())
                        .text_color(theme.colors.text_primary)
                        .child(path),
                )
                .child(
                    div()
                        .type_style(theme.typography.md())
                        .text_color(theme.colors.text_secondary)
                        .child(summary),
                )
                .into_any_element(),
        )
    }

    /// Whether the list, once derived, has no changed file to show (filtering aside):
    /// the column then shows the empty state, or only the conflicts panel.
    fn has_no_files(&self) -> bool {
        self.derived.generation.is_some()
            && self.derived.list.files == 0
            && !self.options.is_filtering()
    }

    /// The splitter between the file column and the diff, which resizes the column.
    fn splitter(&self) -> Splitter {
        Splitter::new(LIST_SPLITTER, gpui::Axis::Horizontal, self.list_width).range(
            metrics::CHANGES_LIST_MIN_WIDTH,
            metrics::CHANGES_LIST_MAX_WIDTH,
        )
    }

    /// The screen's panes for F6 and Ctrl+9 / Ctrl+8 (`panes::register`): the conflicts
    /// panel while it shows, the file list (resizable), the commit message, and the diff
    /// while one is shown (a file's, or a conflicted file's when only conflicts are left).
    fn panes(&self, changes: &WeakEntity<Self>, cx: &App) -> Vec<Pane> {
        let changes = changes.clone();
        let files = Pane::new("Files", self.list_focus.clone()).resizable(move |delta, _, cx| {
            changes
                .update(cx, |changes, cx| {
                    changes.list_width = changes.splitter().nudge(delta);
                    crate::ui_state::remember_pane_width(LIST_SPLITTER, changes.list_width, cx);
                    cx.notify();
                })
                .ok();
        });
        let mut panes = Vec::new();
        if self.conflicts.read(cx).is_visible() {
            panes.push(Pane::new("Conflicts", self.conflicts.focus_handle(cx)));
        }
        // With only conflicts there is no list to visit: its focus hands itself on to the
        // conflicts panel.
        let only_conflicts = self.has_no_files() && self.derived.list.conflicts > 0;
        if !only_conflicts {
            panes.push(files);
        }
        panes.push(Pane::new(
            "Commit message",
            self.composer.read(cx).summary_focus(cx),
        ));
        let file_diff = self.derived.list.files > 0
            && self
                .cursor_row()
                .is_some_and(|row| row.directory_files.is_none());
        let diff_shown = file_diff || (self.cursor.is_none() && self.shows_conflict(cx));
        if diff_shown {
            panes.push(Pane::new("Diff", self.diff.focus_handle(cx)));
        }
        panes
    }

    /// The left column without changes: what to expect, centred in the column like
    /// every other empty state (`Placeholder`).
    fn render_empty_column(&self, cx: &App) -> AnyElement {
        let name = self
            .repository
            .model(cx)
            .map_or_else(SharedString::default, |model| model.read(cx).name().clone());
        // The list's focus lives here while there is no list, so keys still reach the screen.
        Placeholder::new(
            "changes-empty",
            EmptyState::new("No local changes")
                .description(format!("Edits you make in {name} appear here.")),
        )
        .track_focus(&self.list_focus)
        .into_any_element()
    }

    /// The right side without changes: the last commit and the next useful step
    /// ([`NextStep`]).
    fn render_empty_detail(&self, cx: &mut Context<'_, Self>) -> AnyElement {
        let theme = cx.theme();
        let snapshot = self.repository.snapshot(cx);
        let step = NextStep::of(
            snapshot.as_deref(),
            snapshot.as_deref().is_some_and(|snapshot| {
                can_create_pull_request(snapshot, &self.remote_default, cx)
            }),
        );
        let action =
            Button::new(step.id(), step.label()).on_click(move |_: &ClickEvent, window, cx| {
                let action: Box<dyn gpui::Action> = match step {
                    NextStep::PublishBranch => Box::new(crate::sync::PublishBranch),
                    NextStep::Pull { .. } => Box::new(crate::sync::Pull),
                    NextStep::Push { .. } => Box::new(crate::sync::Push),
                    NextStep::CreatePullRequest => Box::new(crate::pull_requests::Create),
                    NextStep::OpenInEditor => Box::new(crate::integrations::OpenInEditor),
                };
                window.dispatch_action(action, cx);
            });
        let last = self.last_commit.clone();
        // Centred in the detail as the left column's empty state is in the list.
        let card = div()
            .w(metrics::CHANGES_EMPTY_CARD_WIDTH)
            .max_w_full()
            .flex()
            .flex_col()
            .items_center()
            .text_center()
            .gap_3();
        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .border_l(metrics::HAIRLINE)
            .border_color(theme.colors.border_subtle)
            .child(Placeholder::new(
                "changes-next-step",
                card.when_some(last, |card, (oid, summary)| {
                    let short: String = oid.to_string().chars().take(7).collect();
                    card.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .max_w_full()
                            .child(
                                div()
                                    .type_style(theme.typography.md_medium())
                                    .text_color(theme.colors.text_primary)
                                    .child(summary),
                            )
                            .child(
                                div()
                                    .type_style(theme.typography.code_sm())
                                    .font_family(theme.typography.code_family.clone())
                                    .text_color(theme.colors.text_tertiary)
                                    .child(short),
                            ),
                    )
                })
                .child(action),
            ))
            .into_any_element()
    }

    /// The right side for a collapsed untracked directory: what it holds and Ignore folder.
    fn render_directory_detail(row: &FileRow, cx: &mut Context<'_, Self>) -> AnyElement {
        let theme = cx.theme();
        let files = row.directory_files.unwrap_or(0);
        let path = row.key.path.clone();
        let changes = cx.weak_entity();
        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .p_8()
            .flex()
            .flex_col()
            .gap_3()
            .border_l(metrics::HAIRLINE)
            .border_color(theme.colors.border_subtle)
            .child(
                div()
                    .type_style(theme.typography.md())
                    .text_color(theme.colors.text_secondary)
                    .child(format!(
                        "{}/ holds {} that git doesn't track yet.",
                        path.to_str_lossy(),
                        staging::files(files)
                    )),
            )
            .child(div().debug_selector(|| "ignore-directory".into()).child(
                Button::new("ignore-directory", "Ignore folder").on_click(
                    move |_: &ClickEvent, _, cx| {
                        let pattern = list::folder_pattern(path.as_bstr());
                        changes
                            .update(cx, |changes, cx| changes.ignore(pattern, cx))
                            .ok();
                    },
                ),
            ))
            .into_any_element()
    }

    fn ignore(&mut self, pattern: BString, cx: &mut Context<'_, Self>) {
        if let Some(model) = self.model(cx) {
            staging::ignore(&model, pattern, cx);
        }
    }

    /// "Ignore only for me": `pattern` goes to `.git/info/exclude`.
    fn exclude_locally(&mut self, pattern: BString, cx: &mut Context<'_, Self>) {
        if let Some(model) = self.model(cx) {
            staging::exclude_locally(&model, pattern, cx);
        }
    }
}

/// Whether the title bar offers "Create pull request…" for `snapshot`'s current branch and
/// the branch is not the `default` one: it is pushed to a GitHub repository an account can
/// reach, and no pull request from it is known. Read from the sync service's memory, which
/// the title bar's indicator keeps on the current branch; nothing is asked of GitHub.
fn can_create_pull_request(
    snapshot: &lycoris_state::RepoSnapshot,
    default: &next_step::RemoteDefault,
    cx: &App,
) -> bool {
    let Some(target) = crate::pull_requests::context::branch_target(snapshot, cx) else {
        return false;
    };
    let sync = AppState::global(cx).sync.read(cx);
    sync.target() == Some(&target)
        && sync.branch().pull.is_none()
        && !default.is_default(&target.branch)
}

/// The untracked directories git reports as wholly new, each with a trailing `/`. Empty when
/// git fails or the read was superseded: the files are then listed one by one.
fn untracked_dirs(repository: &lycoris_git::Repository, interrupt: &Interrupt) -> Vec<BString> {
    match repository.untracked_directories(interrupt) {
        Ok(dirs) => dirs,
        Err(lycoris_git::GitError::Cancelled { .. }) => Vec::new(),
        Err(error) => {
            tracing::warn!(%error, "couldn't list untracked directories");
            Vec::new()
        }
    }
}

impl Focusable for Changes {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.list_focus.clone()
    }
}

impl Render for Changes {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let content = self.render_content(window, cx);
        let gated = RepositoryGate::new(content).keep_focus(&self.list_focus);
        div()
            .id("changes")
            .key_context("Changes")
            .track_focus(&self.focus_handle)
            .size_full()
            .on_action(cx.listener(|this, _: &StageAll, _, cx| this.stage_all(cx)))
            .on_action(cx.listener(|this, _: &UnstageAll, _, cx| this.unstage_all(cx)))
            .on_action(cx.listener(|this, _: &DiscardAll, window, cx| this.discard_all(window, cx)))
            .on_action(cx.listener(|this, _: &DiscardSelected, window, cx| {
                this.discard_focused(window, cx);
            }))
            .on_action(cx.listener(|this, _: &Filter, window, cx| this.open_filter(window, cx)))
            .on_action(
                cx.listener(|this, _: &FocusSummary, window, cx| this.focus_summary(window, cx)),
            )
            .on_action(cx.listener(|this, _: &Commit, window, cx| this.commit(false, window, cx)))
            .on_action(
                cx.listener(|this, _: &CommitAndPush, window, cx| this.commit(true, window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &ToggleLineSelection, _, cx| this.toggle_line_selection(cx)),
            )
            .on_action(cx.listener(|_, _: &ToggleStagingMode, _, cx| Self::toggle_staging_mode(cx)))
            .on_action(cx.listener(|this, _: &ToggleTree, _, cx| this.toggle_tree(cx)))
            .on_action(cx.listener(|this, _: &FocusDiff, window, cx| this.focus_diff(window, cx)))
            .on_action(cx.listener(|this, _: &ToggleStage, window, cx| {
                this.toggle_stage_elsewhere(window, cx);
            }))
            .child(gated)
    }
}

impl std::fmt::Debug for Changes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Changes")
            .field("options", &self.options)
            .field("cursor", &self.cursor)
            .field("selection", &self.selection)
            .finish_non_exhaustive()
    }
}

// Navigation history: the file under the cursor is a place Back and Forward
// return to.
impl Changes {
    /// Reports the cursor's file to the navigation history, when it changed.
    fn record_cursor(row: Option<&FileRow>, cx: &mut Context<'_, Self>) {
        let Some(row) = row else {
            return;
        };
        let list = match row.key.section {
            Section::All => crate::navigation::ChangeSection::All,
            Section::Staged => crate::navigation::ChangeSection::Staged,
            Section::Unstaged => crate::navigation::ChangeSection::Unstaged,
        };
        crate::navigation::selection_changed(
            Screen::Changes,
            crate::navigation::Selection::Path {
                list,
                path: row.key.path.clone(),
            },
            cx,
        );
    }

    /// Moves the cursor back to the file at `path` in `list`, if it is still listed (a file
    /// committed or discarded since is not, and the cursor stays).
    pub(crate) fn restore_cursor(
        &mut self,
        list: crate::navigation::ChangeSection,
        path: &BString,
        cx: &mut Context<'_, Self>,
    ) {
        let section = match list {
            crate::navigation::ChangeSection::All => Section::All,
            crate::navigation::ChangeSection::Staged => Section::Staged,
            crate::navigation::ChangeSection::Unstaged => Section::Unstaged,
        };
        let key = RowKey {
            section,
            path: path.clone(),
        };
        if self.cursor.as_ref() != Some(&key) && self.derived.list.find(&key).is_some() {
            self.select(key, false, cx);
        }
    }
}
