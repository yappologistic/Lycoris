//! [`CompareSheet`]: the current branch compared with another branch, a tag or a commit.
//!
//! `Ctrl+Shift+B` ("Compare with…" in the palette, [`Open`]) asks what to compare with
//! ([`ComparePicker`]: local and remote branches, tags, or a commit id typed in), and
//! [`CompareWith`] compares with a name straight away (the Branches screen and the branch
//! switcher send it). The comparison opens over the main window as a full sheet, like the
//! file history and the blame:
//!
//! - **Behind (n)**: the commits the other side has and the current branch lacks
//!   (`git log current..other`), newest first.
//! - **Ahead (n)**: the commits the current branch has and the other side lacks.
//! - **Files**: what merging the other side would bring, the diff from the merge base to the
//!   other side (`git diff current...other`), as one change.
//!
//! The two lists show the selected commit beside them in the same detail History uses; a list
//! longer than `lycoris_git::COMPARE_LIMIT` commits keeps that many and ends with "and N
//! more". The header says what a merge would do ("Can merge cleanly", "3 files will
//! conflict" with the files on hover; `Repository::merge_preview`, which changes nothing),
//! and "Merge into current" opens the merge dialog with the branch chosen. Tags and commits
//! are compared but not merged from here.
//!
//! # Keyboard
//!
//! In the list (`CompareList`): Up, Down, Home and End select; Enter shows the commit in
//! History. Right-click on a commit opens its menu: Show in History and Copy SHA. Anywhere in the
//! sheet (`Compare`): Left and Right change the tab, Esc leaves the comparison.
//!
//! # Threading and speed
//!
//! The comparison is one background read (`RepositoryModel::compare`: two `git rev-list`
//! walks whose rows are read in process) and the lists are virtualized, so two sides of a
//! thousand commits each are drawn in the frame after the read lands. The merge preview and
//! the files are read after the lists, each in a task of its own; closing the sheet, or a
//! comparison that replaces this one, drops them all and interrupts git. The sheet compares
//! again when `HEAD` or the compared branch moves.

pub mod actions;
mod picker;

use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use bstr::ByteSlice as _;
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, ScrollStrategy, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, UniformListScrollHandle,
    Window, deferred, div, prelude::FluentBuilder as _, uniform_list,
};
use lycoris_assets::IconName;
use lycoris_git::{BranchKind, ChangedFile, ComparedSide, Comparison, GitError, MergePreview, Oid};
use lycoris_state::{NewNotice, ReadError, RepoSnapshot, RepositoryModel};
use lycoris_theme::{ActiveTheme as _, Elevation, metrics};
use lycoris_ui::{
    Button, ButtonSize, IconButton, IconButtonSize, Placeholder, ScrollbarOverlay, StyledExt as _,
    Tabs, Tooltip,
};

pub use actions::{
    Close, CompareWith, MergeIntoCurrent, NextTab, Open, PreviousTab, SelectFirst, SelectLast,
    SelectNext, SelectPrevious, ShowCommit,
};
pub use picker::ComparePicker;

use crate::clock::{self, Age};
use crate::commands::{Availability, Category, Command, CommandRegistry};
use crate::diff_pane::shortcut_text;
use crate::file_history::close_if_shown;
use crate::history::{Between, DetailPane};
use crate::navigation::in_main_window;
use crate::operations::{MergePicker, PreviewState, active_model, current_name};
use crate::{AppState, Shell, notices};

/// The sheet's key context.
const CONTEXT: &str = "Compare";
/// The commit lists' key context.
const LIST_CONTEXT: &str = "CompareList";

/// How many characters of a commit id a row shows.
const SHORT_ID: usize = 7;

/// What the current branch is compared with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Target {
    /// The name as git resolves it: `main`, `origin/main`, `v1.0`, a commit id.
    pub(crate) name: SharedString,
    /// Its commit; `None` until a typed id has been resolved.
    pub(crate) oid: Option<Oid>,
    /// Whether it is a branch, which the merge dialog can merge.
    pub(crate) mergeable: bool,
}

impl Target {
    /// `name` as `snapshot` knows it: a branch, else a tag, else something for git to
    /// resolve.
    fn named(name: &str, snapshot: &RepoSnapshot) -> Self {
        let branch = snapshot
            .branches
            .iter()
            .filter(|branch| branch.name == name.as_bytes())
            // A local branch wins over a remote-tracking one of the same name, as in git.
            .min_by_key(|branch| branch.kind != BranchKind::Local);
        let oid = branch.map(|branch| branch.oid).or_else(|| {
            snapshot
                .tags
                .iter()
                .find(|tag| tag.name == name.as_bytes())
                .map(|tag| tag.target)
        });
        Target {
            name: name.to_owned().into(),
            oid,
            mergeable: branch.is_some(),
        }
    }
}

/// The sheet's tabs, in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    /// What the other side has that the current branch lacks.
    Behind,
    /// What the current branch has that the other side lacks.
    Ahead,
    /// What merging the other side would bring, as one diff.
    Files,
}

impl Tab {
    const ALL: [Tab; 3] = [Tab::Behind, Tab::Ahead, Tab::Files];

    fn index(self) -> usize {
        match self {
            Tab::Behind => 0,
            Tab::Ahead => 1,
            Tab::Files => 2,
        }
    }
}

/// Where the comparison stands.
#[derive(Clone, Debug)]
enum Lists {
    /// Being read.
    Reading,
    /// Read.
    Ready(Arc<Comparison>),
    /// It could not be read: why.
    Failed(SharedString),
}

/// What the header says a merge would do: the line, the conflicted files for its tooltip,
/// and whether it warns.
fn merge_line(preview: &PreviewState, cx: &App) -> (String, Option<String>, bool) {
    match preview {
        PreviewState::Loading => ("Checking the merge…".to_owned(), None, false),
        PreviewState::Failed(message) => (message.to_string(), None, true),
        PreviewState::Ready(MergePreview::UpToDate) => (
            "Already merged; nothing to bring in".to_owned(),
            None,
            false,
        ),
        PreviewState::Ready(MergePreview::FastForward { .. }) => {
            ("Can merge cleanly (fast-forward)".to_owned(), None, false)
        }
        PreviewState::Ready(MergePreview::Clean { .. }) => {
            ("Can merge cleanly".to_owned(), None, false)
        }
        PreviewState::Ready(MergePreview::Conflicts { paths }) => {
            let line = match paths.len() {
                1 => "1 file will conflict".to_owned(),
                count => format!(
                    "{} files will conflict",
                    crate::numbers::count_of(count, cx)
                ),
            };
            let files: Vec<String> = paths
                .iter()
                .map(|path| path.to_str_lossy().into_owned())
                .collect();
            (line, Some(files.join("\n")), true)
        }
    }
}

/// The compare sheet (module docs).
pub struct CompareSheet {
    focus_handle: FocusHandle,
    list_focus: FocusHandle,
    model: Entity<RepositoryModel>,
    /// The current branch, or the short id of a detached `HEAD`.
    current: SharedString,
    /// The commit `HEAD` was at when the comparison was read.
    base: Oid,
    target: Target,
    tab: Tab,
    lists: Lists,
    /// The selected row of Behind and of Ahead.
    selected: [Option<usize>; 2],
    scroll: [UniformListScrollHandle; 2],
    /// The selected commit, or the comparison's files as one change.
    detail: Entity<DetailPane>,
    preview: Option<PreviewState>,
    /// Reads the comparison; dropping it interrupts git.
    load_task: Option<Task<()>>,
    preview_task: Option<Task<()>>,
    /// The open commit menu and where it opened (window coordinates).
    row_menu: Option<(gpui::Point<gpui::Pixels>, Entity<lycoris_ui::Menu>)>,
    _model_watch: Subscription,
}

impl std::fmt::Debug for CompareSheet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CompareSheet")
            .field("current", &self.current)
            .field("target", &self.target)
            .field("tab", &self.tab)
            .finish_non_exhaustive()
    }
}

/// Registers the compare commands and the actions that work from anywhere.
pub(crate) fn init(cx: &mut App) {
    cx.on_action(|_: &Open, cx| {
        open_picker(cx);
    });
    cx.on_action(|action: &CompareWith, cx| {
        compare_with(&action.name, cx);
    });
    let has_repository = Availability::When(Rc::new(|_, cx| {
        AppState::global(cx).workspace.read(cx).active(cx).is_some()
    }));
    let in_sheet = || Availability::InFocus;
    let commands = [
        Command::new(Open, "Compare with…", Category::History)
            .synonyms(&[
                "compare branches",
                "ahead and behind",
                "diff branches",
                "what would a merge bring",
            ])
            .available(has_repository),
        Command::new(
            ShowCommit,
            "Show the compared commit in History",
            Category::History,
        )
        .available(in_sheet()),
        Command::new(
            MergeIntoCurrent,
            "Merge the compared branch into current…",
            Category::History,
        )
        .available(in_sheet()),
        Command::new(Close, "Close comparison", Category::History).available(in_sheet()),
    ];
    for command in commands {
        CommandRegistry::register(command, cx);
    }
}

/// The active repository's model, its snapshot's current name and `HEAD` commit; `None`,
/// with a notice, when there is no commit to compare from.
fn comparable(cx: &mut App) -> Option<(Entity<RepositoryModel>, Arc<RepoSnapshot>)> {
    let model = active_model(cx)?;
    let snapshot = model.read(cx).snapshot().cloned()?;
    if snapshot.head.oid().is_none() {
        notices::post(
            NewNotice::info("There are no commits yet, so there is nothing to compare"),
            cx,
        );
        return None;
    }
    Some((model, snapshot))
}

/// Opens the picker that asks what to compare the current branch with. Returns `false` when
/// there is nothing to compare. Safe from global handlers.
pub fn open_picker(cx: &mut App) -> bool {
    let Some((model, snapshot)) = comparable(cx) else {
        return false;
    };
    let current: SharedString = current_name(&snapshot.head).into();
    let choices = picker::choices(&snapshot);
    in_main_window(cx, move |window, cx| {
        ComparePicker::open(model, current, choices, window, cx);
    })
}

/// Compares the current branch with the branch, tag or commit `name`. Returns `false` when
/// there is nothing to compare. Safe from global handlers.
pub fn compare_with(name: &str, cx: &mut App) -> bool {
    let Some((model, snapshot)) = comparable(cx) else {
        return false;
    };
    let target = Target::named(name, &snapshot);
    in_main_window(cx, move |window, cx| {
        CompareSheet::open(model, target, window, cx);
    })
}

impl CompareSheet {
    /// Opens the comparison of `model`'s `HEAD` with `target` in the dialog layer, in place of
    /// whatever it shows.
    pub(crate) fn open(
        model: Entity<RepositoryModel>,
        target: Target,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(snapshot) = model.read(cx).snapshot().cloned() else {
            return;
        };
        let Some(base) = snapshot.head.oid() else {
            return;
        };
        let current: SharedString = current_name(&snapshot.head).into();
        Shell::open_dialog(window, cx, |window, cx| {
            let detail = cx.new(|cx| DetailPane::new(window, cx));
            let list_focus = cx.focus_handle();
            list_focus.focus(window, cx);
            let model_watch = cx.observe(&model, |this: &mut Self, _, cx| this.refs_changed(cx));
            let mut sheet = CompareSheet {
                focus_handle: cx.focus_handle(),
                list_focus,
                model,
                current,
                base,
                target,
                tab: Tab::Behind,
                lists: Lists::Reading,
                selected: [None, None],
                scroll: [
                    UniformListScrollHandle::new(),
                    UniformListScrollHandle::new(),
                ],
                detail,
                preview: None,
                load_task: None,
                preview_task: None,
                row_menu: None,
                _model_watch: model_watch,
            };
            sheet.load(cx);
            sheet
        });
    }

    /// The current branch's name, or the short id of a detached `HEAD`.
    pub fn current(&self) -> &SharedString {
        &self.current
    }

    /// What the current branch is compared with, as it was named.
    pub fn other(&self) -> &SharedString {
        &self.target.name
    }

    /// The tab shown.
    pub fn tab(&self) -> Tab {
        self.tab
    }

    /// The comparison, once read.
    pub fn comparison(&self) -> Option<&Arc<Comparison>> {
        match &self.lists {
            Lists::Ready(comparison) => Some(comparison),
            Lists::Reading | Lists::Failed(_) => None,
        }
    }

    /// Why the comparison could not be read, when it could not.
    pub fn failure(&self) -> Option<&SharedString> {
        match &self.lists {
            Lists::Failed(reason) => Some(reason),
            Lists::Reading | Lists::Ready(_) => None,
        }
    }

    /// The tabs' labels: "Behind (2)", "Ahead (1)", "Files".
    pub fn tab_labels(&self, cx: &App) -> [String; 3] {
        let count = |side: fn(&Comparison) -> &ComparedSide, name: &str| match self.comparison() {
            Some(comparison) => format!(
                "{name} ({})",
                crate::numbers::count_of(side(comparison).total(), cx)
            ),
            None => name.to_owned(),
        };
        [
            count(|comparison| &comparison.behind, "Behind"),
            count(|comparison| &comparison.ahead, "Ahead"),
            "Files".to_owned(),
        ]
    }

    /// The selected commit of the tab shown.
    pub fn selected_commit(&self) -> Option<Oid> {
        let index = (*self.selected.get(self.tab.index())?)?;
        Some(self.side(self.tab)?.commits.get(index)?.oid)
    }

    /// What the header says a merge would do, once that is known.
    pub fn merge_line(&self, cx: &App) -> Option<String> {
        let (line, _, _) = merge_line(self.preview.as_ref()?, cx);
        Some(line)
    }

    /// The files the merge would conflict in, when the header says some would.
    pub fn conflicting_files(&self) -> Option<Vec<String>> {
        match self.preview.as_ref()? {
            PreviewState::Ready(MergePreview::Conflicts { paths }) => Some(
                paths
                    .iter()
                    .map(|path| path.to_str_lossy().into_owned())
                    .collect(),
            ),
            _ => None,
        }
    }

    /// Whether "Merge into current" can run: the other side is a branch with something to
    /// merge.
    pub fn can_merge(&self) -> bool {
        self.target.mergeable
            && self.comparison().is_some()
            && !matches!(
                self.preview,
                Some(PreviewState::Ready(MergePreview::UpToDate))
            )
    }

    /// The files of the Files tab, once it has been shown and read.
    pub fn files(&self, cx: &App) -> Option<Arc<Vec<ChangedFile>>> {
        let detail = self.detail.read(cx);
        detail.between()?;
        Some(Arc::clone(&detail.files()?.files))
    }

    /// The lines the Files tab's change adds and removes, once counted.
    pub fn file_lines(&self, cx: &App) -> Option<(u64, u64)> {
        let detail = self.detail.read(cx);
        detail.between()?;
        detail.files()?.lines
    }

    /// The commits of `tab`'s list.
    fn side(&self, tab: Tab) -> Option<&ComparedSide> {
        let comparison = self.comparison()?;
        match tab {
            Tab::Behind => Some(&comparison.behind),
            Tab::Ahead => Some(&comparison.ahead),
            Tab::Files => None,
        }
    }

    /// Reads the comparison from the beginning.
    fn load(&mut self, cx: &mut Context<'_, Self>) {
        self.lists = Lists::Reading;
        self.selected = [None, None];
        self.preview = None;
        self.preview_task = None;
        let model = self.model.clone();
        self.detail
            .update(cx, |detail, cx| detail.show(Some(model.clone()), None, cx));
        let (base, name, known) = (self.base, self.target.name.clone(), self.target.oid);
        let repository = model.read(cx).repository().cloned();
        self.load_task = Some(cx.spawn(async move |this, cx| {
            let other = match (known, repository) {
                (Some(oid), _) => Some(oid),
                (None, Some(repository)) => {
                    let spec = name.to_string();
                    cx.background_spawn(async move { repository.resolve_commit(&spec) })
                        .await
                        .ok()
                        .flatten()
                }
                (None, None) => None,
            };
            let Some(other) = other else {
                let _ = this.update(cx, |this, cx| {
                    this.lists = Lists::Failed(
                        format!("There is no branch, tag or commit named {name}.").into(),
                    );
                    cx.notify();
                });
                return;
            };
            let compared = model
                .update(cx, |model, cx| model.compare(base, other, cx))
                .await;
            let _ = this.update(cx, |this, cx| {
                this.target.oid = Some(other);
                match compared {
                    Ok(comparison) => {
                        // The tab to open on: the first that has something to show.
                        if this.tab == Tab::Behind
                            && comparison.behind.total() == 0
                            && comparison.ahead.total() > 0
                        {
                            this.tab = Tab::Ahead;
                        }
                        this.selected = [
                            (!comparison.behind.commits.is_empty()).then_some(0),
                            (!comparison.ahead.commits.is_empty()).then_some(0),
                        ];
                        this.lists = Lists::Ready(comparison);
                        this.read_preview(other, cx);
                    }
                    // The sheet let go of this read; whatever replaced it reports.
                    Err(ReadError::Git(GitError::Cancelled { .. })) => return,
                    Err(error) => {
                        this.lists = Lists::Failed(format!("Comparing failed: {error}").into());
                    }
                }
                this.show_selected(cx);
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Reads what merging `other` into `HEAD` would do (latest wins).
    fn read_preview(&mut self, other: Oid, cx: &mut Context<'_, Self>) {
        let Some(repository) = self.model.read(cx).repository().cloned() else {
            return;
        };
        self.preview = Some(PreviewState::Loading);
        let read = cx.background_spawn(async move { repository.merge_preview(other) });
        self.preview_task = Some(cx.spawn(async move |this, cx| {
            let preview = match read.await {
                Ok(preview) => PreviewState::Ready(preview),
                Err(error) => {
                    PreviewState::Failed(format!("Can't preview a merge: {error}").into())
                }
            };
            let _ = this.update(cx, |this, cx| {
                this.preview = Some(preview);
                cx.notify();
            });
        }));
    }

    /// Compares again when `HEAD` or the compared branch or tag moved.
    fn refs_changed(&mut self, cx: &mut Context<'_, Self>) {
        let Some(snapshot) = self.model.read(cx).snapshot().cloned() else {
            return;
        };
        let Some(base) = snapshot.head.oid() else {
            return;
        };
        let named = Target::named(&self.target.name, &snapshot);
        // A typed commit id stays what it resolved to.
        let other = named.oid.or(self.target.oid);
        // Named again even when no commit moved: another branch at the same commit may be
        // checked out by now, or the compared branch may be gone.
        let current: SharedString = current_name(&snapshot.head).into();
        if self.current != current || self.target.mergeable != named.mergeable {
            self.current = current;
            self.target.mergeable = named.mergeable;
            cx.notify();
        }
        if base == self.base && other == self.target.oid {
            return;
        }
        self.base = base;
        self.target.oid = other;
        self.load(cx);
    }

    /// Shows what the tab's selection names in the detail.
    fn show_selected(&mut self, cx: &mut Context<'_, Self>) {
        let model = self.model.clone();
        let files = match (self.tab, self.comparison(), self.target.oid) {
            (Tab::Files, Some(comparison), Some(other)) => {
                comparison.merge_base.map(|merge_base| Between {
                    from: Some(merge_base),
                    oldest: other,
                    to: other,
                    heading: format!("What merging {} would bring", self.target.name).into(),
                    crooked: None,
                })
            }
            _ => None,
        };
        let commit = self.selected_commit();
        self.detail.update(cx, |detail, cx| match files {
            Some(between) => detail.show_between(&model, between, None, cx),
            None => detail.show(Some(model), commit, cx),
        });
    }

    /// Shows `tab`.
    fn set_tab(&mut self, tab: Tab, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.tab == tab {
            return;
        }
        self.tab = tab;
        self.show_selected(cx);
        if tab == Tab::Files {
            // The files take the keyboard; with nothing to list, the sheet itself keeps it.
            self.focus_handle.focus(window, cx);
            self.detail
                .update(cx, |detail, cx| detail.focus_files(window, cx));
        } else {
            self.list_focus.focus(window, cx);
        }
        cx.notify();
    }

    fn step_tab(&mut self, forward: bool, window: &mut Window, cx: &mut Context<'_, Self>) {
        let index = self.tab.index();
        let next = if forward {
            index + 1
        } else {
            index.wrapping_sub(1)
        };
        if let Some(&tab) = Tab::ALL.get(next) {
            self.set_tab(tab, window, cx);
        }
    }

    /// Selects row `index` of the tab's list and shows that commit.
    fn select(&mut self, index: usize, cx: &mut Context<'_, Self>) {
        let tab = self.tab.index();
        let listed = self.side(self.tab).map_or(0, |side| side.commits.len());
        if index >= listed {
            return;
        }
        let Some(selected) = self.selected.get_mut(tab) else {
            return;
        };
        if *selected == Some(index) {
            return;
        }
        *selected = Some(index);
        if let Some(scroll) = self.scroll.get(tab) {
            scroll.scroll_to_item(index, ScrollStrategy::Nearest);
        }
        self.show_selected(cx);
        cx.notify();
    }

    fn step(&mut self, forward: bool, cx: &mut Context<'_, Self>) {
        let Some(last) = self
            .side(self.tab)
            .and_then(|side| side.commits.len().checked_sub(1))
        else {
            return;
        };
        let selected = self.selected.get(self.tab.index()).copied().flatten();
        let next = match selected {
            Some(selected) if forward => (selected + 1).min(last),
            Some(selected) => selected.saturating_sub(1),
            None => 0,
        };
        self.select(next, cx);
    }

    fn select_last(&mut self, cx: &mut Context<'_, Self>) {
        if let Some(last) = self
            .side(self.tab)
            .and_then(|side| side.commits.len().checked_sub(1))
        {
            self.select(last, cx);
        }
    }

    /// The label of the highlighted entry of the open commit menu (tests).
    pub fn row_menu_highlight(&self, cx: &App) -> Option<SharedString> {
        self.row_menu.as_ref()?.1.read(cx).highlighted_label()
    }

    /// Selects commit `index` of the shown list and opens its menu at `position`.
    fn open_row_menu(
        &mut self,
        index: usize,
        position: gpui::Point<gpui::Pixels>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.select(index, cx);
        let Some(oid) = self.selected_commit() else {
            return;
        };
        let sheet = cx.weak_entity();
        let menu = lycoris_ui::Menu::build(window, cx, move |menu| {
            menu.entry(lycoris_ui::MenuEntry::new(
                "Show in History",
                move |window, cx| {
                    sheet
                        .update(cx, |this, cx| this.show_commit(window, cx))
                        .ok();
                },
            ))
            .separator()
            .entry(lycoris_ui::MenuEntry::new("Copy SHA", move |_, cx| {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(oid.to_string()));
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

    /// Shows the selected commit in History and closes the sheet.
    fn show_commit(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(oid) = self.selected_commit() else {
            return;
        };
        self.shut(window, cx);
        cx.dispatch_action(&crate::history::ShowCommit { oid });
    }

    /// Opens the merge dialog with the compared branch chosen; it takes the sheet's place.
    fn merge(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if !self.can_merge() {
            return;
        }
        let (model, name) = (self.model.clone(), self.target.name.clone());
        self.load_task = None;
        MergePicker::open(&model, Some(name.as_ref()), window, cx);
    }

    /// Closes the sheet. The reads stop here, not when the view is finally dropped.
    fn shut(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.load_task = None;
        self.preview_task = None;
        close_if_shown(cx.entity_id(), window, cx);
    }

    fn header(&self, window: &Window, cx: &mut Context<'_, Self>) -> AnyElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let close = shortcut_text(&Close, &self.list_focus, window, cx);
        let preview = self.preview.as_ref().map(|preview| merge_line(preview, cx));
        let can_merge = self.can_merge();
        let merge_tooltip = if self.target.mergeable {
            format!("Merge {} into {}", self.target.name, self.current)
        } else {
            "Only a branch can be merged from here".to_owned()
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_3()
            .px_4()
            .py_2()
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_baseline()
                    .gap_2()
                    .child(
                        div()
                            .debug_selector(|| "compare-title".into())
                            .min_w_0()
                            .truncate()
                            .type_style(typography.md_medium())
                            .text_color(colors.text_primary)
                            .child(format!(
                                "Comparing {} with {}",
                                self.current, self.target.name
                            )),
                    )
                    .children(preview.map(|(line, files, warns)| {
                        div()
                            .id("compare-merge-line")
                            .debug_selector(|| "compare-merge-line".into())
                            .flex_none()
                            .type_style(typography.sm())
                            .text_color(if warns {
                                colors.warning
                            } else {
                                colors.text_secondary
                            })
                            .when_some(files, |line, files| {
                                line.tooltip(Tooltip::builder(files, None))
                            })
                            .child(line)
                    })),
            )
            .child(
                Button::new("compare-merge", "Merge into current")
                    .ghost()
                    .size(ButtonSize::Sm)
                    .icon(IconName::GitMerge)
                    .disabled(!can_merge)
                    .tooltip(merge_tooltip, None)
                    .on_click(cx.listener(|this, _, window, cx| this.merge(window, cx))),
            )
            .child(
                IconButton::new("compare-close", IconName::X)
                    .size(IconButtonSize::Sm)
                    .tooltip("Close", close)
                    .on_click(cx.listener(|this, _, window, cx| this.shut(window, cx))),
            )
            .into_any_element()
    }

    fn tabs(&self, cx: &mut Context<'_, Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let [behind, ahead, files] = self.tab_labels(cx);
        let sheet = cx.entity().downgrade();
        div()
            .debug_selector(|| "compare-tabs".into())
            .flex_none()
            .px_4()
            .border_b(metrics::HAIRLINE)
            .border_color(colors.border_subtle)
            .child(
                Tabs::new("compare-tabs")
                    .tab(behind, None)
                    .tab(ahead, None)
                    .tab(files, None)
                    .selected(self.tab.index())
                    .on_host_divider()
                    .on_select(move |index, window, cx| {
                        let Some(&tab) = Tab::ALL.get(index) else {
                            return;
                        };
                        sheet
                            .update(cx, |sheet, cx| sheet.set_tab(tab, window, cx))
                            .ok();
                    }),
            )
            .into_any_element()
    }

    /// The rows of `range` of the tab's list; the row after the commits says how many more
    /// there are.
    fn rows(&self, range: Range<usize>, cx: &mut Context<'_, Self>) -> Vec<AnyElement> {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let height = theme.two_line_row_height();
        let padding = theme.row_text_inset();
        let now = clock::now();
        let Some(side) = self.side(self.tab) else {
            return Vec::new();
        };
        let selected = self.selected.get(self.tab.index()).copied().flatten();
        range
            .filter_map(|index| {
                let Some(commit) = side.commits.get(index) else {
                    // The one row past the commits kept.
                    return (index == side.commits.len() && side.more > 0).then(|| {
                        div()
                            .debug_selector(|| "compare-more".into())
                            .flex()
                            .items_center()
                            .w_full()
                            .h(height)
                            .px(padding)
                            .type_style(typography.sm())
                            .text_color(colors.text_tertiary)
                            .child(format!(
                                "and {} more",
                                crate::numbers::count_of(side.more, cx)
                            ))
                            .into_any_element()
                    });
                };
                let is_selected = selected == Some(index);
                Some(
                    div()
                        .id(("compare-row", index))
                        .debug_selector(move || format!("compare-row-{index}"))
                        .flex()
                        .flex_col()
                        .justify_center()
                        .gap_0p5()
                        .w_full()
                        .h(height)
                        .px(padding)
                        .when(is_selected, |row| row.bg(colors.accent_subtle))
                        .when(!is_selected, |row| {
                            row.hover(|row| row.bg(colors.hover_panel))
                        })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.list_focus.focus(window, cx);
                            this.select(index, cx);
                        }))
                        .on_mouse_down(
                            gpui::MouseButton::Right,
                            cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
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
                                        .child(Age::short("age", commit.author.time).seen_at(now)),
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
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .child(commit.author.name.to_str_lossy().into_owned()),
                                ),
                        )
                        .into_any_element(),
                )
            })
            .collect()
    }

    /// A line in the middle of a list or of the sheet: an empty side, a failure.
    fn message(text: impl Into<SharedString>, cx: &App) -> AnyElement {
        let theme = cx.theme();
        // Over the list it stands in for, which stays drawn underneath (see `body`).
        div()
            .absolute()
            .inset_0()
            .flex()
            .child(Placeholder::new(
                "compare-message",
                div()
                    .text_center()
                    .type_style(theme.typography.md())
                    .text_color(theme.colors.text_secondary)
                    .child(text.into()),
            ))
            .into_any_element()
    }

    fn list(&self, cx: &mut Context<'_, Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let tab = self.tab.index();
        let (count, empty) = match self.side(self.tab) {
            Some(side) => (
                side.commits.len() + usize::from(side.more > 0),
                side.total() == 0,
            ),
            None => (0, false),
        };
        let message = empty.then(|| match self.tab {
            Tab::Ahead => format!("{} has every commit of {}.", self.target.name, self.current),
            Tab::Behind | Tab::Files => {
                format!("{} has every commit of {}.", self.current, self.target.name)
            }
        });
        let scroll = self.scroll.get(tab).cloned().unwrap_or_default();
        div()
            .id("compare-list")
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
                    ("compare-rows", tab),
                    count,
                    cx.processor(|this, range: Range<usize>, _, cx| this.rows(range, cx)),
                )
                .track_scroll(&scroll)
                .size_full(),
            )
            .child(ScrollbarOverlay::new(
                ("compare-scrollbar", tab),
                scroll.0.borrow().base_handle.clone(),
            ))
            .children(message.map(|message| Self::message(message, cx)))
            .into_any_element()
    }

    /// What is under the tabs.
    fn body(&self, cx: &mut Context<'_, Self>) -> AnyElement {
        let colors = cx.theme().colors;
        // What covers the tab while there is nothing of it to show. The list (or the files)
        // stays drawn underneath: it holds the keyboard focus, and an element that is not
        // drawn loses it.
        let cover = match (&self.lists, self.tab) {
            (Lists::Reading, _) => {
                Some(Placeholder::spinner("compare-reading", "compare-reading").into_any_element())
            }
            (Lists::Failed(reason), _) => Some(Self::message(reason.clone(), cx)),
            (Lists::Ready(comparison), Tab::Files) if comparison.merge_base.is_none() => {
                Some(Self::message(
                    format!(
                        "{} and {} share no commit, so there is no common point to diff from.",
                        self.current, self.target.name
                    ),
                    cx,
                ))
            }
            (Lists::Ready(_), _) => None,
        };
        let detail = div()
            .flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .bg(colors.bg_panel)
            .child(self.detail.clone());
        div()
            .relative()
            .flex()
            .flex_1()
            .min_h_0()
            .when(self.tab != Tab::Files, |body| body.child(self.list(cx)))
            .child(detail)
            .children(cover.map(|cover| {
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .bg(colors.bg_raised)
                    .child(div().relative().flex().flex_1().child(cover))
            }))
            .into_any_element()
    }
}

impl Focusable for CompareSheet {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for CompareSheet {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let appearance = theme.appearance;
        let typography = theme.typography.clone();
        let header = self.header(window, cx);
        let tabs = self.tabs(cx);
        let body = self.body(cx);
        let sheet = div()
            .id("compare-sheet")
            .debug_selector(|| "compare".into())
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
            .child(tabs)
            .child(body);
        deferred(
            div()
                .id("compare-overlay")
                .key_context(CONTEXT)
                .track_focus(&self.focus_handle)
                .absolute()
                .inset_0()
                .bg(colors.scrim)
                .occlude()
                .on_action(cx.listener(|this, _: &ShowCommit, window, cx| {
                    this.show_commit(window, cx);
                }))
                .on_action(cx.listener(|this, _: &NextTab, window, cx| {
                    this.step_tab(true, window, cx);
                }))
                .on_action(cx.listener(|this, _: &PreviousTab, window, cx| {
                    this.step_tab(false, window, cx);
                }))
                .on_action(cx.listener(|this, _: &MergeIntoCurrent, window, cx| {
                    this.merge(window, cx);
                }))
                .on_action(cx.listener(|this, _: &Close, window, cx| this.shut(window, cx)))
                .child(sheet)
                .children(
                    self.row_menu
                        .as_ref()
                        .map(|(position, menu)| lycoris_ui::popover_at(*position, menu.clone())),
                ),
        )
    }
}
