//! The Branches screen view (without the compare view): the 360 px list of
//! [`sections::rows`] with Tags, a search field that doubles as "Create branch", and a detail
//! pane for the selected branch or tag with its actions.
//!
//! The selection follows the ref, not the row index, so a refresh that adds or removes
//! branches keeps the same branch selected.

use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;

use bstr::{BString, ByteSlice as _};
use gpui::{
    AnyElement, App, AppContext as _, AsyncApp, ClipboardItem, Context, Entity, FocusHandle,
    Focusable, InteractiveElement as _, IntoElement, MouseButton, ParentElement as _, Pixels,
    Point, Render, ScrollStrategy, SharedString, Styled as _, Subscription, Task,
    UniformListScrollHandle, WeakEntity, Window, div, uniform_list,
};
use lycoris_assets::IconName;
use lycoris_git::{
    Branch, BranchKind, CheckoutTarget, CommitDetail, Oid, RemoteRepo, Tag, UpstreamState,
};
use lycoris_github::RepoRef;
use lycoris_state::{NewNotice, RefreshScope, RepoSnapshot, RepositoryModel};
use lycoris_theme::{ActiveTheme as _, Theme, Typography, metrics};
use lycoris_ui::{
    Button, ButtonSize, EmptyState, IconButton, IconButtonSize, Menu, MenuEntry, Placeholder,
    RowSelection, StyledExt as _, Surface, TextInput, TextInputEvent, menu_actions, popover_at,
    row_menu_anchor,
};

use super::actions::{CheckoutSelected, DeleteSelected, RenameSelected};
use super::badges::{self, Badge, Badges};
use super::dialogs::{
    CreateBranchDialog, DeleteBranchDialog, DeleteRemoteBranchDialog, RenameBranchDialog,
    SetUpstreamDialog,
};
use super::ops::{self, commit_label, split_remote_branch};
use super::rebase::RebaseDialog;
use super::row::{self, now_seconds};
use super::sections::{self, ListIndex, ListInput, Row, Section};
use super::switch;
use crate::active_repository::ActiveRepository;
use crate::clock::Age;
use crate::navigation::in_main_window;
use crate::panes::{self, Pane};
use crate::repositories::RepositoryGate;
use crate::shell::ScreenStatus;
use crate::sync::verb::{MissingUpstream, default_remote, name_on_remote, remote_of};
use crate::tags;
use crate::{AppState, Shell, pull_requests};

/// "Copy name" in a branch row's menu, here and in the branch switcher.
pub(crate) const COPY_NAME: &str = "Copy name";
/// "Copy tag name" in a tag row's menu, here and in the branch switcher.
pub(crate) const COPY_TAG_NAME: &str = "Copy tag name";
/// "Copy link" in a published branch row's menu, here and in the branch switcher: the
/// address "Open on GitHub" opens.
pub(crate) const COPY_LINK: &str = "Copy link";
/// "Open on GitHub" in a branch row's menu, here and in the branch switcher.
pub(crate) const OPEN_ON_GITHUB: &str = "Open on GitHub";

/// What is selected, by identity.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Selected {
    /// A branch, by full ref name.
    Branch(String),
    /// A tag, by name.
    Tag(String),
    /// The "Create branch" row.
    Create,
}

impl Selected {
    fn of(row: &Row) -> Option<Selected> {
        match row {
            Row::Branch(branch) => Some(Selected::Branch(branch.full_name.to_string())),
            Row::Tag(tag) => Some(Selected::Tag(tag.name.to_string())),
            Row::Create { .. } => Some(Selected::Create),
            Row::Header { .. } => None,
        }
    }
}

/// The last commit of the selected ref, read in the background.
enum LastCommit {
    Loading(Oid),
    Loaded(Box<CommitDetail>),
    Failed(Oid),
}

impl LastCommit {
    fn oid(&self) -> Oid {
        match self {
            LastCommit::Loading(oid) | LastCommit::Failed(oid) => *oid,
            LastCommit::Loaded(detail) => detail.oid,
        }
    }
}

/// What every row of one frame shares.
struct RowFrame {
    /// The selected row's index.
    selected: Option<usize>,
    /// Whether the list has the focus, so the selection shows as focused.
    focused: bool,
    /// Now, in Unix seconds, for the age column.
    now: i64,
    /// What "Create branch" starts from.
    current: SharedString,
}

/// The Branches screen.
pub struct BranchesScreen {
    focus: FocusHandle,
    repository: ActiveRepository,
    filter: Entity<TextInput>,
    expanded: HashSet<Section>,
    /// The snapshot's refs sorted once, so a keystroke only scores names
    /// ([`ListIndex`]); built again when the snapshot's ref lists change.
    index: Option<Rc<ListIndex>>,
    rows: Vec<Row>,
    /// The branches checked out most recently, newest first.
    recent: Vec<BString>,
    recent_task: Option<Task<()>>,
    selected: Option<Selected>,
    scroll: UniformListScrollHandle,
    menu: Option<(Point<Pixels>, Entity<Menu>)>,
    last_commit: Option<LastCommit>,
    load: Option<Task<()>>,
    /// Each branch's pull request, from memory and the cache.
    badges: Badges,
    /// The repository whose cached pull requests were read: once per repository while the
    /// screen is open.
    badges_read: Option<RemoteRepo>,
    badges_task: Option<Task<()>>,
    /// The status bar's summary while the screen is current.
    summary: Entity<BranchesSummary>,
    _subscriptions: Vec<Subscription>,
}

impl std::fmt::Debug for BranchesScreen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BranchesScreen")
            .field("rows", &self.rows.len())
            .field("selected", &self.selected)
            .finish_non_exhaustive()
    }
}

impl BranchesScreen {
    /// The list as shown, a header as "# Title" and a branch by name (tests).
    pub fn outline(&self) -> Vec<String> {
        self.rows
            .iter()
            .filter_map(|row| match row {
                Row::Header { section, .. } => Some(format!("# {}", section.title())),
                Row::Branch(branch) => Some(branch.name.to_string()),
                Row::Tag(_) | Row::Create { .. } => None,
            })
            .collect()
    }

    /// Creates the screen for the main window.
    pub fn new(window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let scope = RefreshScope::HEAD
            | RefreshScope::BRANCHES
            | RefreshScope::TAGS
            | RefreshScope::REMOTES
            | RefreshScope::STATUS;
        let repository = ActiveRepository::new(scope, window, cx, |this: &mut Self, _, cx| {
            this.load_recent(cx);
            this.rebuild(cx);
        });
        let filter = cx.new(|cx| {
            TextInput::new(window, cx)
                .search()
                .placeholder("Filter, or name a new branch")
        });
        let workspace = AppState::global(cx).workspace.clone();
        let sync = AppState::global(cx).sync.clone();
        let subscriptions = vec![
            cx.subscribe_in(&filter, window, Self::on_filter_event),
            // Branch pins and order live in the workspace.
            cx.observe(&workspace, |this, _, cx| this.rebuild(cx)),
            // The open pull requests the badges show live in the sync service.
            cx.observe(&sync, |this, _, cx| this.load_badges(cx)),
        ];
        let mut screen = BranchesScreen {
            focus: cx.focus_handle(),
            repository,
            filter,
            expanded: HashSet::new(),
            index: None,
            rows: Vec::new(),
            recent: Vec::new(),
            recent_task: None,
            selected: None,
            scroll: UniformListScrollHandle::new(),
            menu: None,
            last_commit: None,
            load: None,
            badges: Badges::default(),
            badges_read: None,
            badges_task: None,
            summary: cx.new(|_| BranchesSummary::default()),
            _subscriptions: subscriptions,
        };
        screen.load_recent(cx);
        screen.rebuild(cx);
        panes::register(cx, |screen: &BranchesScreen, _| {
            vec![Pane::new("Branches", screen.focus.clone())]
        });
        screen
    }

    /// Shift+F10 / Menu: opens the selected row's context menu under it (the first
    /// selectable row when nothing is selected).
    fn open_menu_from_keyboard(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let index = self
            .selected_index()
            .or_else(|| self.rows.iter().position(|row| Selected::of(row).is_some()));
        let Some(index) = index else {
            return;
        };
        self.scroll.scroll_to_item(index, ScrollStrategy::Nearest);
        if let Some(position) = row_menu_anchor(&self.scroll, index, metrics::KEYBOARD_MENU_INSET) {
            self.open_menu(index, position, window, cx);
        }
    }

    /// Reads the recently checked-out branches again, then rebuilds the rows.
    fn load_recent(&mut self, cx: &mut Context<'_, Self>) {
        let Some(model) = self.model(cx) else {
            return;
        };
        let task = sections::load_recent(&model, cx);
        self.recent_task = Some(cx.spawn(async move |this, cx| {
            let recent = task.await;
            this.update(cx, |this, cx| {
                this.recent = recent;
                this.rebuild(cx);
            })
            .ok();
        }));
    }

    /// Takes the open pull requests from memory, and reads the cache for the branches
    /// without one: once per followed repository while the screen is open, off the UI thread.
    /// Never asks GitHub.
    fn load_badges(&mut self, cx: &mut Context<'_, Self>) {
        self.badges.read_open(cx);
        cx.notify();
        let (Some(repo), Some(snapshot)) = (self.badges.repo().cloned(), self.snapshot(cx)) else {
            return;
        };
        if self.badges_read.as_ref() == Some(&repo) {
            return;
        }
        self.badges_read = Some(repo.clone());
        let names = self.badges.without_open(
            snapshot
                .branches
                .iter()
                .filter_map(|branch| branch.name.to_str().ok()),
        );
        let cache = Arc::clone(&AppState::global(cx).github.cache);
        let read = cx.background_spawn({
            let repo = repo.clone();
            async move { badges::read_cached(&cache, &repo, &names) }
        });
        self.badges_task = Some(cx.spawn(async move |this, cx| {
            let cached = read.await;
            this.update(cx, |this, cx| {
                this.badges.set_cached(&repo, cached);
                cx.notify();
            })
            .ok();
        }));
    }

    /// The pull request badge of the branch in row `index`: local branches only.
    fn badge(&self, index: usize, branch: &Branch, cx: &App) -> Option<AnyElement> {
        if branch.kind != BranchKind::Local {
            return None;
        }
        let badge = self.badges.of(branch.name.to_str().ok()?)?;
        Some(badges::element(index, badge, self.badges.repo()?, cx))
    }

    /// The badge the row of the local branch `name` shows (tests).
    pub fn pull_badge(&self, name: &str) -> Option<Badge> {
        self.badges.of(name)
    }

    fn on_filter_event(
        &mut self,
        _: &Entity<TextInput>,
        event: &TextInputEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        match event {
            TextInputEvent::Changed => {
                self.selected = None;
                self.rebuild(cx);
            }
            TextInputEvent::Cancelled => self.focus.focus(window, cx),
            // The field sits in the `BranchList` context and lets Enter through to
            // `CheckoutSelected`, which runs the row; acting here too would run it twice.
            TextInputEvent::Confirmed | TextInputEvent::Focused | TextInputEvent::Blurred => {}
        }
    }

    fn model(&self, cx: &App) -> Option<Entity<RepositoryModel>> {
        self.repository.model(cx).cloned()
    }

    fn snapshot(&self, cx: &App) -> Option<Arc<RepoSnapshot>> {
        self.repository.snapshot(cx)
    }

    /// What the status bar shows while the screen is current: how many branches there are.
    pub(crate) fn status(&self) -> ScreenStatus {
        ScreenStatus::new().summary(self.summary.clone())
    }

    fn rebuild(&mut self, cx: &mut Context<'_, Self>) {
        let Some(snapshot) = self.snapshot(cx) else {
            self.rows.clear();
            self.summary.update(cx, |summary, cx| {
                summary.set_text(SharedString::default(), cx);
            });
            cx.notify();
            return;
        };
        let index = match &self.index {
            Some(index) if index.is_for(&snapshot.branches, &snapshot.remotes, &snapshot.tags) => {
                Rc::clone(index)
            }
            _ => {
                let index = Rc::new(ListIndex::new(
                    Arc::clone(&snapshot.branches),
                    Arc::clone(&snapshot.remotes),
                    Arc::clone(&snapshot.tags),
                ));
                self.index = Some(Rc::clone(&index));
                index
            }
        };
        // The counts the list shows: a remote branch a local one tracks or shares a name
        // with has no row of its own, so it is not counted either.
        let text = summary_text(index.local_count(), index.remote_only_count());
        self.summary
            .update(cx, |summary, cx| summary.set_text(text, cx));
        let query = self.filter.read(cx).text().to_owned();
        let (pinned, sort) = super::arrange::arrangement(self.model(cx).as_ref(), cx);
        self.rows = sections::rows(&ListInput {
            index: &index,
            with_tags: true,
            recent: &self.recent,
            query: &query,
            expanded: &self.expanded,
            pinned: &pinned,
            sort,
        });
        if self.selected_index().is_none() {
            self.selected = self.rows.iter().find_map(Selected::of);
        }
        self.load_last_commit(cx);
        if self.badges_read.is_none() {
            self.load_badges(cx);
        }
        cx.notify();
    }

    fn selected_index(&self) -> Option<usize> {
        let selected = self.selected.as_ref()?;
        self.rows
            .iter()
            .position(|row| Selected::of(row).as_ref() == Some(selected))
    }

    fn selected_row(&self) -> Option<&Row> {
        self.rows.get(self.selected_index()?)
    }

    fn select(&mut self, index: usize, cx: &mut Context<'_, Self>) {
        if let Some(selected) = self.rows.get(index).and_then(Selected::of) {
            self.selected = Some(selected);
            self.scroll.scroll_to_item(index, ScrollStrategy::Nearest);
            self.load_last_commit(cx);
            cx.notify();
        }
    }

    fn step(&mut self, forward: bool, cx: &mut Context<'_, Self>) {
        let count = self.rows.len();
        if count == 0 {
            return;
        }
        let mut index = self
            .selected_index()
            .unwrap_or(if forward { count - 1 } else { 0 });
        for _ in 0..count {
            index = if forward {
                (index + 1) % count
            } else {
                (index + count - 1) % count
            };
            if self.rows.get(index).is_some_and(Row::is_selectable) {
                self.select(index, cx);
                return;
            }
        }
    }

    /// Reads the selected ref's commit for the detail pane, unless it is already read.
    fn load_last_commit(&mut self, cx: &mut Context<'_, Self>) {
        let oid = match self.selected_row() {
            Some(Row::Branch(branch)) => branch.oid,
            Some(Row::Tag(tag)) => tag.target,
            _ => {
                self.last_commit = None;
                return;
            }
        };
        if self.last_commit.as_ref().map(LastCommit::oid) == Some(oid) {
            return;
        }
        let Some(repository) = self
            .model(cx)
            .and_then(|model| model.read(cx).repository().cloned())
        else {
            return;
        };
        self.last_commit = Some(LastCommit::Loading(oid));
        let read = cx.background_spawn(async move { repository.commit(oid).ok() });
        self.load = Some(
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let detail = read.await;
                this.update(cx, |this, cx| {
                    if this.last_commit.as_ref().map(LastCommit::oid) == Some(oid) {
                        this.last_commit = Some(match detail {
                            Some(detail) => LastCommit::Loaded(Box::new(detail)),
                            None => LastCommit::Failed(oid),
                        });
                        cx.notify();
                    }
                })
                .ok();
            }),
        );
    }

    fn activate_selected(&mut self, cx: &mut Context<'_, Self>) {
        let Some(row) = self.selected_row().cloned() else {
            return;
        };
        let Some(model) = self.model(cx) else {
            return;
        };
        match row {
            Row::Branch(branch) => checkout_branch(&model, &branch, cx),
            Row::Tag(tag) => tags::checkout(&model, &tag, cx),
            Row::Create { name } => open_create(&model, &name, cx),
            Row::Header { section, .. } => self.toggle(section, cx),
        }
    }

    fn toggle(&mut self, section: Section, cx: &mut Context<'_, Self>) {
        if !self.expanded.remove(&section) {
            self.expanded.insert(section);
        }
        self.rebuild(cx);
    }

    fn rename_selected(&mut self, cx: &mut Context<'_, Self>) {
        if let (Some(Row::Branch(branch)), Some(model)) =
            (self.selected_row().cloned(), self.model(cx))
            && branch.kind == BranchKind::Local
        {
            open_rename(&model, branch.name.to_string(), cx);
        }
    }

    fn delete_selected(&mut self, cx: &mut Context<'_, Self>) {
        let Some(model) = self.model(cx) else {
            return;
        };
        match self.selected_row().cloned() {
            Some(Row::Branch(branch)) => delete_branch(&model, &branch, cx),
            Some(Row::Tag(tag)) => tags::delete_local(&model, &tag, cx),
            _ => {}
        }
    }

    fn open_menu(
        &mut self,
        index: usize,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.select(index, cx);
        let (Some(row), Some(model), Some(snapshot)) = (
            self.rows.get(index).cloned(),
            self.model(cx),
            self.snapshot(cx),
        ) else {
            return;
        };
        let menu = match row {
            Row::Branch(branch) => {
                let actions = branch_actions(&branch, &snapshot);
                let pin = super::arrange::pin_label(&model, &branch, cx);
                let sort = super::arrange::sort_label(&model, cx);
                Menu::build(window, cx, |menu| {
                    let mut menu = menu;
                    for (index, action) in actions.into_iter().enumerate() {
                        // Writes to the branch itself, then copying, each start a group.
                        if index > 0
                            && matches!(action, BranchAction::Rename | BranchAction::CopyName)
                        {
                            menu = menu.separator();
                        }
                        let (model, branch) = (model.clone(), branch.clone());
                        let mut entry = MenuEntry::new(action.label(&branch), move |_, cx| {
                            action.run(&model, &branch, cx);
                        });
                        if action.is_destructive() {
                            entry = entry.destructive();
                        }
                        menu = menu.entry(entry);
                    }
                    // Pinning and the order, a group of their own.
                    let (pin_model, sort_model) = (model.clone(), model.clone());
                    menu.separator()
                        .entry(MenuEntry::new(pin, move |_, cx| {
                            super::arrange::toggle_pin(&pin_model, &branch, cx);
                        }))
                        .entry(MenuEntry::new(sort, move |_, cx| {
                            super::arrange::toggle_sort(&sort_model, cx);
                        }))
                })
            }
            Row::Tag(tag) => {
                let has_remote = !snapshot.remotes.is_empty();
                Menu::build(window, cx, |menu| {
                    let entry = |label: &str, f: fn(&Entity<RepositoryModel>, &Tag, &mut App)| {
                        let (model, tag) = (model.clone(), tag.clone());
                        MenuEntry::new(label.to_owned(), move |_, cx| f(&model, &tag, cx))
                    };
                    menu.entry(entry("Check out", tags::checkout))
                        .entry(entry(COPY_TAG_NAME, copy_tag_name))
                        .entry(entry("Create branch from tag…", tags::branch_from))
                        .separator()
                        .entry(entry("Push tag", tags::push_one).disabled(!has_remote))
                        .separator()
                        .entry(entry("Delete tag", tags::delete_local).destructive())
                        .entry(
                            entry("Delete on remote…", tags::confirm_delete_on_remote)
                                .disabled(!has_remote)
                                .destructive(),
                        )
                })
            }
            Row::Create { .. } | Row::Header { .. } => return,
        };
        cx.subscribe(&menu, |this, _, _: &gpui::DismissEvent, cx| {
            this.menu = None;
            cx.notify();
        })
        .detach();
        self.menu = Some((position, menu));
        cx.notify();
    }

    /// The header's "more" menu: commands about the branches as a whole.
    fn open_more_menu(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let fork = crate::forks::is_fork(cx);
        let menu = Menu::build(window, cx, |menu| {
            let menu = menu
                .entry(MenuEntry::new("Compare with…", |window, cx| {
                    window.dispatch_action(Box::new(crate::compare::Open), cx);
                }))
                .entry(MenuEntry::new(super::cleanup::CLEAN_UP, |window, cx| {
                    window.dispatch_action(Box::new(super::CleanUp), cx);
                }));
            if fork {
                menu.entry(MenuEntry::new(crate::forks::SYNC_FORK, |window, cx| {
                    window.dispatch_action(Box::new(crate::forks::SyncFork), cx);
                }))
            } else {
                menu
            }
        });
        cx.subscribe(&menu, |this, _, _: &gpui::DismissEvent, cx| {
            this.menu = None;
            cx.notify();
        })
        .detach();
        self.menu = Some((position, menu));
        cx.notify();
    }

    /// Draws row `index`. `frame` holds what every row of a frame shares, worked out once
    /// per frame rather than per row.
    fn render_row(&self, index: usize, frame: &RowFrame, cx: &mut Context<'_, Self>) -> AnyElement {
        let selection = match (frame.selected == Some(index), frame.focused) {
            (false, _) => RowSelection::None,
            (true, true) => RowSelection::Focused,
            (true, false) => RowSelection::Unfocused,
        };
        let click = cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
            this.focus.focus(window, cx);
            this.select(index, cx);
            if event.click_count() == 2 {
                this.activate_selected(cx);
            }
        });
        let menu = cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
            cx.stop_propagation();
            this.open_menu(index, event.position, window, cx);
        });
        let element = match self.rows.get(index) {
            Some(Row::Header {
                section,
                count,
                collapsed,
            }) => {
                let owned = section.clone();
                let toggle = cx.listener(move |this, _: &gpui::ClickEvent, _, cx| {
                    this.toggle(owned.clone(), cx);
                });
                return row::section_header(
                    ("branches-header", index),
                    section,
                    *count,
                    *collapsed,
                    toggle,
                    cx,
                );
            }
            Some(Row::Branch(branch)) => {
                let prefix =
                    sections::section_of(&self.rows, index).and_then(|section| match section {
                        Section::Remote(remote) => Some(remote.to_string()),
                        _ => None,
                    });
                row::badged_branch_row(
                    ("branches-branch", index),
                    branch,
                    prefix.as_deref(),
                    selection,
                    frame.now,
                    self.badge(index, branch, cx),
                    cx,
                )
                .on_click(click)
                .into_any_element()
            }
            Some(Row::Tag(tag)) => {
                row::tag_row(("branches-tag", index), tag, selection, Surface::Panel)
                    .on_click(click)
                    .into_any_element()
            }
            Some(Row::Create { name }) => row::create_row(
                ("branches-create", index),
                name,
                &frame.current,
                selection,
                Surface::Panel,
            )
            .on_click(click)
            .into_any_element(),
            None => return div().into_any_element(),
        };
        div()
            .id(("branches-row", index))
            .on_mouse_down(MouseButton::Right, menu)
            .child(element)
            .into_any_element()
    }

    fn render_list(&self, window: &mut Window, cx: &mut Context<'_, Self>) -> AnyElement {
        let focused = self.focus.contains_focused(window, cx);
        let now = now_seconds();
        let screen = cx.entity();
        let count = self.rows.len();
        let list = uniform_list("branches-list", count, move |range, window, cx| {
            screen.update(cx, |screen, cx| {
                let frame = RowFrame {
                    selected: screen.selected_index(),
                    focused: screen.focus.contains_focused(window, cx) || focused,
                    now,
                    current: screen
                        .snapshot(cx)
                        .map_or_else(|| "HEAD".into(), |snapshot| commit_label(&snapshot, None)),
                };
                range
                    .map(|index| screen.render_row(index, &frame, cx))
                    .collect::<Vec<_>>()
            })
        })
        .track_scroll(&self.scroll)
        .size_full();
        let colors = cx.theme().colors;
        div()
            .id("branches-list-area")
            .key_context("BranchList")
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &menu_actions::SelectNext, _, cx| this.step(true, cx)))
            .on_action(
                cx.listener(|this, _: &menu_actions::SelectPrevious, _, cx| this.step(false, cx)),
            )
            .on_action(cx.listener(|this, _: &CheckoutSelected, _, cx| this.activate_selected(cx)))
            .on_action(cx.listener(|this, _: &RenameSelected, _, cx| this.rename_selected(cx)))
            .on_action(cx.listener(|this, _: &DeleteSelected, _, cx| this.delete_selected(cx)))
            .on_action(cx.listener(|this, _: &panes::ContextMenu, window, cx| {
                this.open_menu_from_keyboard(window, cx);
            }))
            .relative()
            .flex()
            .flex_col()
            .flex_none()
            .w(metrics::BRANCH_LIST_WIDTH)
            .h_full()
            .border_r(metrics::HAIRLINE)
            .border_color(colors.border_subtle)
            .child(
                // The panel header height every screen shares, so this divider lines up with
                // the ones in Changes and History.
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .h(cx.theme().panel_header_height())
                    .px_3()
                    .border_b(metrics::HAIRLINE)
                    .border_color(colors.border_subtle)
                    .gap_2()
                    .child(div().flex_1().min_w_0().child(self.filter.clone()))
                    .children(self.model(cx).map(|model| {
                        let sort = super::arrange::sort_of(&model, cx);
                        Button::new("branches-sort", super::arrange::sort_name(sort))
                            .ghost()
                            .size(ButtonSize::Sm)
                            .tooltip(super::arrange::sort_label(&model, cx), None)
                            .on_click(move |_, _, cx| super::arrange::toggle_sort(&model, cx))
                    }))
                    .child(
                        IconButton::new("branches-more", IconName::Ellipsis)
                            .size(IconButtonSize::Sm)
                            .tooltip("More branch commands", None)
                            .on_click(cx.listener(|this, event: &gpui::ClickEvent, window, cx| {
                                this.open_more_menu(event.position(), window, cx);
                            })),
                    ),
            )
            .child(div().flex_1().min_h_0().px_2().py_1().child(list))
            .children(panes::ring(&self.focus, window, cx))
            .into_any_element()
    }

    fn render_detail(&self, cx: &mut Context<'_, Self>) -> AnyElement {
        let (Some(row), Some(snapshot), Some(model)) = (
            self.selected_row().cloned(),
            self.snapshot(cx),
            self.model(cx),
        ) else {
            return div().flex_1().into_any_element();
        };
        let theme = cx.theme();
        let colors = theme.colors;
        let now = now_seconds();
        let meta = |label: &str, value: AnyElement| {
            div()
                .flex()
                .items_center()
                .h(metrics::DETAIL_META_ROW_HEIGHT)
                .child(
                    div()
                        .w(metrics::BRANCH_DETAIL_LABEL_WIDTH)
                        .flex_none()
                        .whitespace_nowrap()
                        .text_color(colors.text_tertiary)
                        .child(label.to_owned()),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(colors.text_primary)
                        .child(value),
                )
                .into_any_element()
        };
        let commit_lines = |oid: Oid| -> Vec<AnyElement> {
            let short: String = oid.to_string().chars().take(7).collect();
            let commit = div()
                .font_family(theme.typography.code_family.clone())
                .type_style(theme.typography.code_sm())
                .child(short)
                .into_any_element();
            let mut lines = vec![meta("Commit", commit)];
            match &self.last_commit {
                Some(LastCommit::Loaded(detail)) if detail.oid == oid => {
                    lines.insert(
                        0,
                        meta(
                            "Last commit",
                            div()
                                .flex()
                                .gap_2()
                                .child(
                                    div()
                                        .truncate()
                                        .child(detail.summary.to_str_lossy().into_owned()),
                                )
                                .child(
                                    div()
                                        .flex_none()
                                        .font_features(Typography::tabular_features())
                                        .text_color(colors.text_tertiary)
                                        .child(
                                            Age::short("branch-commit-age", detail.committer.time)
                                                .seen_at(now),
                                        ),
                                )
                                .into_any_element(),
                        ),
                    );
                    lines.push(meta(
                        "Author",
                        div()
                            .child(detail.author.name.to_str_lossy().into_owned())
                            .into_any_element(),
                    ));
                }
                _ => {}
            }
            lines
        };
        let (title, lines, buttons): (SharedString, Vec<AnyElement>, Vec<AnyElement>) = match &row {
            Row::Branch(branch) => {
                let mut lines = vec![meta("Upstream", upstream_line(branch, &snapshot, theme))];
                lines.extend(commit_lines(branch.oid));
                let buttons = branch_actions(branch, &snapshot)
                    .into_iter()
                    .filter(|action| action.in_detail())
                    .enumerate()
                    .map(|(index, action)| {
                        let (model, branch) = (model.clone(), branch.clone());
                        let mut button =
                            Button::new(("branch-action", index), action.label(&branch))
                                .size(ButtonSize::Sm)
                                .on_click(move |_, _, cx| action.run(&model, &branch, cx));
                        button = if index == 0 && action.is_next_step() {
                            button.primary()
                        } else if action.is_destructive() {
                            button.danger()
                        } else {
                            button
                        };
                        button.into_any_element()
                    })
                    .collect();
                (branch.name.to_string().into(), lines, buttons)
            }
            Row::Tag(tag) => {
                let mut lines = Vec::new();
                if let Some(annotation) = &tag.annotation {
                    lines.push(meta(
                        "Message",
                        div()
                            .child(
                                annotation
                                    .message
                                    .lines()
                                    .next()
                                    .map_or_else(String::new, |line| {
                                        line.to_str_lossy().into_owned()
                                    }),
                            )
                            .into_any_element(),
                    ));
                }
                lines.extend(commit_lines(tag.target));
                let tag_button =
                    |id: &'static str,
                     label: &str,
                     f: fn(&Entity<RepositoryModel>, &Tag, &mut App)| {
                        let (model, tag) = (model.clone(), tag.clone());
                        Button::new(id, label.to_owned())
                            .size(ButtonSize::Sm)
                            .on_first_click(move |_, _, cx| f(&model, &tag, cx))
                    };
                let has_remote = !snapshot.remotes.is_empty();
                let buttons = vec![
                    tag_button("tag-checkout", "Check out", tags::checkout)
                        .primary()
                        .into_any_element(),
                    tag_button("tag-branch", "Create branch…", tags::branch_from)
                        .into_any_element(),
                    tag_button("tag-push", "Push", tags::push_one)
                        .disabled(!has_remote)
                        .into_any_element(),
                    tag_button("tag-delete", "Delete", tags::delete_local)
                        .danger()
                        .into_any_element(),
                ];
                (tag.name.to_string().into(), lines, buttons)
            }
            Row::Create { .. } | Row::Header { .. } => {
                return div().flex_1().into_any_element();
            }
        };
        div()
            .id("branch-detail")
            .debug_selector(|| "branch-detail".into())
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_4()
            .px_6()
            .py_5()
            .child(
                // A branch or tag name: code font at the detail title's size.
                div()
                    .font_family(theme.typography.code_family.clone())
                    .type_style(theme.typography.xl())
                    .text_color(colors.text_primary)
                    .truncate()
                    .child(title),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .type_style(theme.typography.md())
                    .children(lines),
            )
            .child(div().flex().flex_wrap().gap_2().children(buttons))
            .into_any_element()
    }

    fn render_empty() -> AnyElement {
        Placeholder::new(
            "branches-empty",
            EmptyState::new("No branches yet")
                .description("Make the first commit in Changes; its branch shows here."),
        )
        .into_any_element()
    }
}

/// The upstream line of the detail: the upstream's name in the code font, then how far
/// apart the branches are ("2 ahead, 0 behind", "up to date", "gone from the remote", or "not
/// published yet" when nothing of its remote was ever fetched: [`MissingUpstream`]); "No
/// upstream" or "Remote branch" without one.
fn upstream_line(branch: &Branch, snapshot: &RepoSnapshot, theme: &Theme) -> AnyElement {
    let plain = |text: &'static str| div().child(text).into_any_element();
    if branch.kind == BranchKind::Remote {
        return plain("Remote branch");
    }
    let Some(upstream) = &branch.upstream else {
        return plain("No upstream");
    };
    let state = match upstream.state {
        UpstreamState::Gone => MissingUpstream::of(upstream, &snapshot.branches, &snapshot.remotes)
            .unwrap_or(MissingUpstream::Gone)
            .phrase()
            .to_owned(),
        UpstreamState::Tracking(counts) if counts.ahead == 0 && counts.behind == 0 => {
            "up to date".to_owned()
        }
        UpstreamState::Tracking(counts) => {
            format!("{} ahead, {} behind", counts.ahead, counts.behind)
        }
    };
    div()
        .flex()
        .items_baseline()
        .gap_3()
        .min_w_0()
        .child(
            div()
                .min_w_0()
                .truncate()
                .font_family(theme.typography.code_family.clone())
                .type_style(theme.typography.code_sm())
                .child(upstream.name.to_string()),
        )
        .child(
            div()
                .flex_none()
                .font_features(Typography::tabular_features())
                .text_color(theme.colors.text_secondary)
                .child(state),
        )
        .into_any_element()
}

/// What can be done with a branch, in menu order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BranchAction {
    Checkout,
    MergeIntoCurrent,
    RebaseCurrentOnto,
    CompareWithCurrent,
    Publish,
    PushTo,
    SetUpstream,
    Rename,
    Delete,
    DeleteOnRemote,
    CopyName,
    CopyLink,
    OpenOnGitHub,
}

impl BranchAction {
    fn label(self, branch: &Branch) -> String {
        match self {
            BranchAction::Checkout if branch.kind == BranchKind::Remote => {
                "Check out as local branch".to_owned()
            }
            BranchAction::Checkout => "Check out".to_owned(),
            BranchAction::MergeIntoCurrent => "Merge into current…".to_owned(),
            BranchAction::RebaseCurrentOnto => "Rebase current onto…".to_owned(),
            BranchAction::CompareWithCurrent => "Compare with current".to_owned(),
            BranchAction::Publish => "Publish".to_owned(),
            BranchAction::PushTo => crate::sync::push_to::PUSH_TO.to_owned(),
            BranchAction::SetUpstream => "Set upstream…".to_owned(),
            BranchAction::Rename => "Rename…".to_owned(),
            BranchAction::Delete => "Delete…".to_owned(),
            BranchAction::DeleteOnRemote => "Delete on remote…".to_owned(),
            BranchAction::CopyName => COPY_NAME.to_owned(),
            BranchAction::CopyLink => COPY_LINK.to_owned(),
            BranchAction::OpenOnGitHub => OPEN_ON_GITHUB.to_owned(),
        }
    }

    fn is_destructive(self) -> bool {
        matches!(self, BranchAction::Delete | BranchAction::DeleteOnRemote)
    }

    /// Whether the action is the branch's obvious next step, drawn as the detail's one
    /// primary button when it comes first: checking out another branch, or publishing one
    /// that tracks nothing. The current, tracked branch has no next step, so its detail has
    /// no primary button.
    fn is_next_step(self) -> bool {
        matches!(self, BranchAction::Checkout | BranchAction::Publish)
    }

    /// Whether the detail pane shows it as a button (Copy name, Copy link, Open on GitHub, Push
    /// to… and Compare with current stay in the menu).
    fn in_detail(self) -> bool {
        !matches!(
            self,
            BranchAction::CopyName
                | BranchAction::CopyLink
                | BranchAction::OpenOnGitHub
                | BranchAction::PushTo
                | BranchAction::CompareWithCurrent
        )
    }

    fn run(self, model: &Entity<RepositoryModel>, branch: &Branch, cx: &mut App) {
        let name = branch.name.to_string();
        match self {
            BranchAction::Checkout => checkout_branch(model, branch, cx),
            BranchAction::MergeIntoCurrent => {
                let action = crate::operations::MergeIntoCurrent { branch: Some(name) };
                in_main_window(cx, move |window, cx| {
                    window.dispatch_action(Box::new(action), cx);
                });
            }
            BranchAction::RebaseCurrentOnto => RebaseDialog::open(model.clone(), Some(name), cx),
            BranchAction::Publish => {
                let remote = model.read(cx).snapshot().and_then(|snapshot| {
                    default_remote(&snapshot.remotes).map(|r| r.name.to_string())
                });
                if let Some(remote) = remote {
                    ops::publish(model, remote, name, cx).detach();
                }
            }
            BranchAction::CompareWithCurrent => {
                crate::compare::compare_with(&name, cx);
            }
            BranchAction::PushTo => crate::sync::push_to::open(model, name, cx),
            BranchAction::SetUpstream => {
                let model = model.clone();
                in_main_window(cx, move |window, cx| {
                    Shell::open_dialog(window, cx, |window, cx| {
                        SetUpstreamDialog::new(model, name, window, cx)
                    });
                });
            }
            BranchAction::Rename => open_rename(model, name, cx),
            BranchAction::Delete | BranchAction::DeleteOnRemote => delete_branch(model, branch, cx),
            BranchAction::CopyName => cx.write_to_clipboard(ClipboardItem::new_string(name)),
            BranchAction::CopyLink => {
                let url = model
                    .read(cx)
                    .snapshot()
                    .and_then(|snapshot| branch_page(snapshot, branch));
                if let Some(url) = url {
                    cx.write_to_clipboard(ClipboardItem::new_string(url));
                }
            }
            BranchAction::OpenOnGitHub => {
                let url = model
                    .read(cx)
                    .snapshot()
                    .and_then(|snapshot| branch_page(snapshot, branch));
                if let Some(url) = url {
                    crate::github_status::open_web(&url, cx);
                }
            }
        }
    }
}

/// The page of `branch` on its host ("Open on GitHub"): a remote-tracking branch's own, a
/// local branch's upstream's. `None` for a branch that is on no hosted remote: never
/// published, its upstream gone, or a remote that is a plain path.
pub(crate) fn branch_page(snapshot: &RepoSnapshot, branch: &Branch) -> Option<String> {
    let tracking = match branch.kind {
        BranchKind::Remote => branch.name.as_bstr(),
        BranchKind::Local => {
            let upstream = branch.upstream.as_ref()?;
            if !matches!(upstream.state, UpstreamState::Tracking(_)) {
                return None;
            }
            upstream.name.as_bstr()
        }
    };
    let remote = remote_of(tracking, &snapshot.remotes)?;
    let there = name_on_remote(tracking, remote)?;
    let hosted = pull_requests::context::remote_repo(remote)?;
    let repo = RepoRef::new(hosted.owner, hosted.name);
    Some(pull_requests::urls::tree(
        &hosted.host,
        &repo,
        &there.to_str_lossy(),
    ))
}

/// Copies the name of `tag` ("Copy tag name" in a tag row's menu).
pub(crate) fn copy_tag_name(_: &Entity<RepositoryModel>, tag: &Tag, cx: &mut App) {
    cx.write_to_clipboard(ClipboardItem::new_string(tag.name.to_string()));
}

/// The actions that apply to `branch` now, in menu order.
fn branch_actions(branch: &Branch, snapshot: &RepoSnapshot) -> Vec<BranchAction> {
    let has_remote = !snapshot.remotes.is_empty();
    let mut actions = Vec::new();
    if !branch.is_head {
        actions.push(BranchAction::Checkout);
        actions.push(BranchAction::MergeIntoCurrent);
        actions.push(BranchAction::RebaseCurrentOnto);
        actions.push(BranchAction::CompareWithCurrent);
    }
    if branch.kind == BranchKind::Local {
        let tracked = branch
            .upstream
            .as_ref()
            .is_some_and(|upstream| matches!(upstream.state, UpstreamState::Tracking(_)));
        if has_remote && !tracked {
            actions.push(BranchAction::Publish);
        }
        if has_remote {
            actions.push(BranchAction::PushTo);
            actions.push(BranchAction::SetUpstream);
        }
        actions.push(BranchAction::Rename);
        if !branch.is_head {
            actions.push(BranchAction::Delete);
        }
    } else {
        actions.push(BranchAction::DeleteOnRemote);
    }
    actions.push(BranchAction::CopyName);
    if branch_page(snapshot, branch).is_some() {
        actions.push(BranchAction::CopyLink);
        actions.push(BranchAction::OpenOnGitHub);
    }
    actions
}

/// Checks out a local branch, or creates the local branch tracking a remote one.
pub(crate) fn checkout_branch(model: &Entity<RepositoryModel>, branch: &Branch, cx: &mut App) {
    if branch.is_head {
        return;
    }
    let target = match branch.kind {
        BranchKind::Local => Some(CheckoutTarget::Branch(branch.name.clone())),
        BranchKind::Remote => model.read(cx).snapshot().and_then(|snapshot| {
            split_remote_branch(snapshot, &branch.name)
                .map(|(remote, branch)| CheckoutTarget::RemoteBranch { remote, branch })
        }),
    };
    if let Some(target) = target {
        switch::switch(model, target, cx);
    }
}

/// Opens "Create branch" from the current branch with `name` filled in.
pub(crate) fn open_create(model: &Entity<RepositoryModel>, name: &str, cx: &mut App) {
    open_create_at(model, None, name, cx);
}

/// Opens "Create branch" at `start` (`HEAD` when `None`) with `name` filled in.
pub(crate) fn open_create_at(
    model: &Entity<RepositoryModel>,
    start: Option<Oid>,
    name: &str,
    cx: &mut App,
) {
    let Some(snapshot) = model.read(cx).snapshot().cloned() else {
        return;
    };
    let from = commit_label(&snapshot, start);
    let model = model.clone();
    let name = name.to_owned();
    in_main_window(cx, move |window, cx| {
        Shell::open_dialog(window, cx, |window, cx| {
            CreateBranchDialog::new(model, start, from, &name, window, cx)
        });
    });
}

/// Opens "Rename" for the local branch `name`.
pub(crate) fn open_rename(model: &Entity<RepositoryModel>, name: String, cx: &mut App) {
    let model = model.clone();
    in_main_window(cx, move |window, cx| {
        Shell::open_dialog(window, cx, |window, cx| {
            RenameBranchDialog::new(model, name, window, cx)
        });
    });
}

/// Opens the right delete dialog for `branch`: local (undoable, optionally with its remote
/// branch) or remote (confirmed). The checked-out branch gets a notice instead.
pub(crate) fn delete_branch(model: &Entity<RepositoryModel>, branch: &Branch, cx: &mut App) {
    if branch.is_head {
        explain_checked_out(model, &branch.name.to_string(), cx);
        return;
    }
    let model = model.clone();
    match branch.kind {
        BranchKind::Local => {
            let name = branch.name.to_string();
            in_main_window(cx, move |window, cx| {
                Shell::open_dialog(window, cx, |window, cx| {
                    DeleteBranchDialog::new(model, name, window, cx)
                });
            });
        }
        BranchKind::Remote => {
            let Some((remote, there)) = model
                .read(cx)
                .snapshot()
                .and_then(|snapshot| split_remote_branch(snapshot, &branch.name))
            else {
                return;
            };
            let (remote, there) = (remote.to_string(), there.to_string());
            in_main_window(cx, move |window, cx| {
                Shell::open_dialog(window, cx, |window, cx| {
                    DeleteRemoteBranchDialog::new(model, remote, there, window, cx)
                });
            });
        }
    }
}

/// Says why the checked-out branch `name` can't be deleted (git never deletes it) and what
/// to do instead.
fn explain_checked_out(model: &Entity<RepositoryModel>, name: &str, cx: &mut App) {
    let repo = model.read(cx).id;
    let notices = AppState::global(cx).notices.clone();
    notices.update(cx, |notices, cx| {
        notices.post(
            NewNotice::info(format!(
                "{name} is checked out. Switch to another branch to delete it."
            ))
            .scope(repo),
            cx,
        );
    });
}

impl Focusable for BranchesScreen {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

/// The status bar's summary: "4 local branches, 2 remote" (no dot-joined meta).
fn summary_text(local: usize, remote: usize) -> SharedString {
    let local = match local {
        1 => "1 local branch".to_owned(),
        n => format!("{n} local branches"),
    };
    match remote {
        0 => local.into(),
        n => format!("{local}, {n} remote").into(),
    }
}

/// The summary view; the screen updates its text.
#[derive(Debug, Default)]
pub(crate) struct BranchesSummary {
    text: SharedString,
}

impl BranchesSummary {
    fn set_text(&mut self, text: SharedString, cx: &mut Context<'_, Self>) {
        if self.text != text {
            self.text = text;
            cx.notify();
        }
    }
}

impl Render for BranchesSummary {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        let text = self.text.clone();
        div()
            .debug_selector(|| format!("branches-summary {text}"))
            .child(self.text.clone())
    }
}

impl Render for BranchesScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let has_branches = self
            .snapshot(cx)
            .is_some_and(|snapshot| !snapshot.branches.is_empty() || !snapshot.tags.is_empty());
        let content = if has_branches || !self.filter.read(cx).text().is_empty() {
            div()
                .flex()
                .flex_1()
                .min_h_0()
                .child(self.render_list(window, cx))
                .child(self.render_detail(cx))
                .into_any_element()
        } else {
            Self::render_empty()
        };
        let menu = self
            .menu
            .as_ref()
            .map(|(position, menu)| popover_at(*position, menu.clone()));
        div()
            .id("branches")
            .debug_selector(|| "branches".into())
            .size_full()
            .flex()
            .flex_col()
            .child(RepositoryGate::new(content))
            .children(menu)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_summary_counts_local_and_remote_branches() {
        assert_eq!(summary_text(1, 0), "1 local branch");
        assert_eq!(summary_text(4, 2), "4 local branches, 2 remote");
        assert_eq!(summary_text(0, 3), "0 local branches, 3 remote");
    }
}
