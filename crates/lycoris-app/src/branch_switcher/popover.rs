//! The branch switcher's popover: a Branches tab with the sections of
//! [`sections::rows`], a Pull requests tab (the open pull requests with their
//! checks, with a GitHub remote and an account) and a Tags tab, one filter field that doubles as "Create branch “x”",
//! and the question about uncommitted changes asked in place rather than in a dialog (Enter
//! answers it with the primary button, Escape cancels it).
//!
//! A right click on a branch or tag row, or Shift+F10 on the selected one, opens its menu: a
//! branch can be checked out, renamed and deleted (local branches; the current one through
//! "Delete current branch…"), its name copied and its page opened on GitHub, besides the
//! pin and the order; a tag's menu is the Branches screen's.

use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;

use bstr::{BString, ByteSlice as _};
use gpui::{
    AnyElement, App, AppContext as _, ClipboardItem, Context, DismissEvent, Entity, EventEmitter,
    FocusHandle, Focusable, InteractiveElement as _, IntoElement, MouseButton, ParentElement as _,
    Pixels, Point, Render, ScrollStrategy, SharedString, Styled as _, Subscription, Task,
    UniformListScrollHandle, WeakEntity, Window, div, uniform_list,
};
use lycoris_git::{Branch, BranchKind, CarryChanges, CheckoutOutcome, CheckoutTarget, Tag};
use lycoris_github::PullSummary;
use lycoris_state::{NewNotice, OpenPullsState, RefreshScope, RepositoryModel, SyncService};
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::{
    Button, ButtonSize, Menu, MenuEntry, PopoverPadding, PopoverSurface, RowSelection,
    StyledExt as _, Surface, Tabs, TextInput, TextInputEvent, menu_actions, popover_at,
    row_menu_anchor,
};

use super::{Checkout, CheckoutPullRequest, NextTab, recent};
use crate::active_repository::ActiveRepository;
use crate::screens::branches::ops::{self, SwitchPlan, commit_label, split_remote_branch};
use crate::screens::branches::row::{self, now_seconds};
use crate::screens::branches::sections::{self, ListIndex, ListInput, Row, Section};
use crate::screens::branches::{self, arrange, delete_current, same_name, switch};
use crate::{AppState, notices, panes, pull_requests, tags};

/// The filter's hint on the Branches tab, where typing a new name offers to create it.
const BRANCH_PLACEHOLDER: &str = "Filter, or name a new branch";
/// The filter's hint on the Tags tab.
const TAG_PLACEHOLDER: &str = "Filter tags";
/// The filter's hint on the Pull requests tab.
const PULL_PLACEHOLDER: &str = "Filter pull requests";

/// Which tab is showing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tab {
    Branches,
    PullRequests,
    Tags,
}

/// What the popover asks or says below the list.
#[derive(Clone, Debug, PartialEq)]
enum Prompt {
    /// There are uncommitted changes: bring, stash or cancel.
    Ask(CheckoutTarget),
    /// git refused to bring the changes; these files are in the way.
    Overwrite {
        target: CheckoutTarget,
        paths: Vec<BString>,
    },
    /// Creating the branch failed.
    Failed(SharedString),
}

/// What a selected row shows, independent of where it sits in the list.
#[derive(Clone, Debug, PartialEq, Eq)]
enum RowKey {
    /// A branch (by full name) or a tag (by name).
    Ref(BString),
    /// The "Create branch" row.
    Create,
    /// A pull request, by number.
    Pull(u64),
}

/// How many files in the way the prompt names.
const LISTED_PATHS: usize = 4;

/// The popover. It emits [`DismissEvent`] when it is done.
pub(crate) struct SwitcherPopover {
    repository: ActiveRepository,
    filter: Entity<TextInput>,
    tab: Tab,
    expanded: HashSet<Section>,
    /// The snapshot's refs sorted once, so a keystroke only scores names
    /// ([`ListIndex`]); built again when the snapshot's ref lists change.
    index: Option<Rc<ListIndex>>,
    rows: Vec<Row>,
    tags: Vec<Tag>,
    /// The branches checked out most recently, newest first: the cached list at first
    /// ([`super::recent`]), then the one read when the popover opened.
    recent: Vec<BString>,
    recent_task: Option<Task<()>>,
    /// The open pull requests matching the filter.
    pulls: Vec<PullSummary>,
    /// Whether the Pull requests tab is offered.
    pulls_available: bool,
    sync: Entity<SyncService>,
    selected: Option<usize>,
    scroll: UniformListScrollHandle,
    prompt: Option<Prompt>,
    busy: bool,
    menu: Option<(Point<Pixels>, Entity<Menu>)>,
    restore_focus: Option<FocusHandle>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<DismissEvent> for SwitcherPopover {}

impl SwitcherPopover {
    /// A popover on the active repository, its filter focused.
    pub(crate) fn new(window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let restore_focus = window.focused(cx);
        let scope = RefreshScope::HEAD
            | RefreshScope::BRANCHES
            | RefreshScope::TAGS
            | RefreshScope::REMOTES
            | RefreshScope::STATUS;
        let repository = ActiveRepository::new(scope, window, cx, |this: &mut Self, _, cx| {
            this.load_recent(cx);
            this.rebuild(false, cx);
        });
        let filter = cx.new(|cx| {
            TextInput::new(window, cx)
                .surface(Surface::Raised)
                .search()
                .placeholder(BRANCH_PLACEHOLDER)
        });
        filter.focus_handle(cx).focus(window, cx);
        let sync = AppState::global(cx).sync.clone();
        let workspace = AppState::global(cx).workspace.clone();
        let subscriptions = vec![
            cx.subscribe_in(&filter, window, Self::on_filter_event),
            cx.observe(&sync, |this, _, cx| this.rebuild(false, cx)),
            // Branch pins and order live in the workspace.
            cx.observe(&workspace, |this, _, cx| this.rebuild(false, cx)),
        ];
        let recent = repository
            .model(cx)
            .map_or_else(Vec::new, |model| recent::cached(model.read(cx).id, cx));
        let mut popover = SwitcherPopover {
            repository,
            filter,
            tab: Tab::Branches,
            expanded: HashSet::new(),
            index: None,
            rows: Vec::new(),
            tags: Vec::new(),
            recent,
            recent_task: None,
            pulls: Vec::new(),
            pulls_available: false,
            sync,
            selected: None,
            scroll: UniformListScrollHandle::new(),
            prompt: None,
            busy: false,
            menu: None,
            restore_focus,
            _subscriptions: subscriptions,
        };
        popover.load_recent(cx);
        popover.rebuild(true, cx);
        popover
    }

    /// Reads the recently checked-out branches again, then rebuilds the rows.
    fn load_recent(&mut self, cx: &mut Context<'_, Self>) {
        let Some(model) = self.model(cx) else {
            return;
        };
        let task = recent::refresh(&model, cx);
        self.recent_task = Some(cx.spawn(async move |this, cx| {
            let recent = task.await;
            this.update(cx, |this, cx| {
                this.recent = recent;
                this.rebuild(false, cx);
            })
            .ok();
        }));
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
                self.prompt = None;
                self.rebuild(true, cx);
            }
            TextInputEvent::Cancelled => {
                if self.prompt.take().is_some() {
                    cx.notify();
                } else {
                    self.dismiss(window, cx);
                }
            }
            // Enter reaches `Checkout` as well (the field lets its binding through), which
            // runs the row; acting on `Confirmed` too would run it twice.
            TextInputEvent::Confirmed | TextInputEvent::Focused | TextInputEvent::Blurred => {}
        }
    }

    fn model(&self, cx: &App) -> Option<Entity<RepositoryModel>> {
        self.repository.model(cx).cloned()
    }

    /// Rebuilds the rows from the snapshot and the filter; `reset` selects the first row.
    /// Otherwise the selection follows its row by name (a branch, tag or pull request), so
    /// rows arriving above it (the recent branches) never change what Enter runs; a
    /// selection still on the first row stays on the first row.
    fn rebuild(&mut self, reset: bool, cx: &mut Context<'_, Self>) {
        let on_first = self.selected == self.first_selectable();
        let previous = self.selected.and_then(|index| self.key(index));
        let Some(snapshot) = self.repository.snapshot(cx) else {
            self.rows.clear();
            self.tags.clear();
            self.pulls.clear();
            self.pulls_available = false;
            self.selected = None;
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
        let query = self.filter.read(cx).text().to_owned();
        let (pinned, sort) = arrange::arrangement(self.model(cx).as_ref(), cx);
        self.rows = sections::rows(&ListInput {
            index: &index,
            with_tags: false,
            recent: &self.recent,
            query: &query,
            expanded: &self.expanded,
            pinned: &pinned,
            sort,
        });
        let needle = query.trim().to_lowercase();
        self.tags = index.tags_containing(&needle);
        self.pulls_available = pull_requests::listed_repo(&snapshot, cx).is_some();
        self.pulls = if self.pulls_available {
            self.sync
                .read(cx)
                .open_pulls()
                .pulls
                .iter()
                .filter(|pull| pull_requests::matches(pull, &needle))
                .cloned()
                .collect()
        } else {
            Vec::new()
        };
        if !self.pulls_available && self.tab == Tab::PullRequests {
            self.tab = Tab::Branches;
        }
        let count = self.count();
        let same_row = previous
            .filter(|_| !reset && !on_first)
            .and_then(|key| (0..count).find(|index| self.key(*index).as_ref() == Some(&key)));
        self.selected = match (same_row, self.selected) {
            (Some(index), _) => Some(index),
            (None, Some(index)) if !reset && !on_first && index < count => Some(index),
            _ => self.first_selectable(),
        };
        cx.notify();
    }

    /// What row `index` of the current tab shows, to find it again after a rebuild.
    fn key(&self, index: usize) -> Option<RowKey> {
        Some(match self.tab {
            Tab::Branches => match self.rows.get(index)? {
                Row::Branch(branch) => RowKey::Ref(branch.full_name.clone()),
                Row::Tag(tag) => RowKey::Ref(tag.name.clone()),
                Row::Create { .. } => RowKey::Create,
                Row::Header { .. } => return None,
            },
            Tab::PullRequests => RowKey::Pull(self.pulls.get(index)?.number),
            Tab::Tags => RowKey::Ref(self.tags.get(index)?.name.clone()),
        })
    }

    fn count(&self) -> usize {
        match self.tab {
            Tab::Branches => self.rows.len(),
            Tab::PullRequests => self.pulls.len(),
            Tab::Tags => self.tags.len(),
        }
    }

    /// The tabs offered, in order.
    fn tabs(&self) -> Vec<Tab> {
        if self.pulls_available {
            vec![Tab::Branches, Tab::PullRequests, Tab::Tags]
        } else {
            vec![Tab::Branches, Tab::Tags]
        }
    }

    fn is_selectable(&self, index: usize) -> bool {
        match self.tab {
            Tab::Branches => self.rows.get(index).is_some_and(Row::is_selectable),
            Tab::PullRequests => index < self.pulls.len(),
            Tab::Tags => index < self.tags.len(),
        }
    }

    fn first_selectable(&self) -> Option<usize> {
        (0..self.count()).find(|index| self.is_selectable(*index))
    }

    fn step(&mut self, forward: bool, cx: &mut Context<'_, Self>) {
        let count = self.count();
        if count == 0 {
            return;
        }
        let mut index = self.selected.unwrap_or(if forward { count - 1 } else { 0 });
        for _ in 0..count {
            index = if forward {
                (index + 1) % count
            } else {
                (index + count - 1) % count
            };
            if self.is_selectable(index) {
                self.selected = Some(index);
                self.scroll.scroll_to_item(index, ScrollStrategy::Nearest);
                cx.notify();
                return;
            }
        }
    }

    /// Opens the repository's open pull requests on GitHub (offered when they could not be
    /// listed here) and closes the popover, as opening a listed pull request does.
    fn open_pulls_on_web(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(github) = self
            .repository
            .snapshot(cx)
            .and_then(|snapshot| pull_requests::listed_repo(&snapshot, cx))
        else {
            return;
        };
        let repository = pull_requests::urls::repository(&github.host, &github.repo);
        crate::github_status::open_web(&format!("{repository}/pulls"), cx);
        self.dismiss(window, cx);
    }

    fn set_tab(&mut self, tab: Tab, cx: &mut Context<'_, Self>) {
        if self.tab != tab {
            self.tab = tab;
            self.prompt = None;
            self.selected = self.first_selectable();
            let placeholder = match tab {
                Tab::Branches => BRANCH_PLACEHOLDER,
                Tab::PullRequests => PULL_PLACEHOLDER,
                Tab::Tags => TAG_PLACEHOLDER,
            };
            if tab == Tab::PullRequests {
                self.sync.update(cx, SyncService::refresh_open_pulls);
            }
            self.filter
                .update(cx, |filter, cx| filter.set_placeholder(placeholder, cx));
            cx.notify();
        }
    }

    fn dismiss(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if let Some(focus) = self.restore_focus.take() {
            window.focus(&focus, cx);
        }
        cx.emit(DismissEvent);
    }

    /// Enter: answers an open question with its primary button (bring the changes; stash
    /// them when git refused to bring them), else runs the selected row.
    fn activate_selected(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        match self.prompt.clone() {
            Some(Prompt::Ask(target)) => self.run_switch(target, CarryChanges::Carry, window, cx),
            Some(Prompt::Overwrite { target, .. }) => {
                self.run_switch(target, CarryChanges::Stash, window, cx);
            }
            Some(Prompt::Failed(_)) | None => {
                if let Some(index) = self.selected {
                    self.activate(index, window, cx);
                }
            }
        }
    }

    /// Runs row `index`: switch to a branch or tag, create the named branch, or fold a
    /// section.
    fn activate(&mut self, index: usize, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.busy {
            return;
        }
        self.selected = Some(index);
        if self.tab == Tab::PullRequests {
            if let Some(pull) = self.pulls.get(index) {
                crate::github_status::open_web(&pull.url, cx);
                self.dismiss(window, cx);
            }
            return;
        }
        if self.tab == Tab::Tags {
            if let Some(tag) = self.tags.get(index) {
                self.begin_switch(CheckoutTarget::Tag(tag.name.clone()), window, cx);
            }
            return;
        }
        let Some(row) = self.rows.get(index).cloned() else {
            return;
        };
        match row {
            Row::Header { section, .. } => self.toggle_section(section, cx),
            Row::Branch(branch) => self.check_out_branch(&branch, window, cx),
            Row::Create { name } => self.create(name, window, cx),
            Row::Tag(tag) => self.begin_switch(CheckoutTarget::Tag(tag.name), window, cx),
        }
        cx.notify();
    }

    /// Switches to `branch`: a local branch as it is, a remote one as the local branch that
    /// tracks it. The current branch only closes the popover.
    fn check_out_branch(
        &mut self,
        branch: &Branch,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if branch.is_head {
            self.dismiss(window, cx);
            return;
        }
        let target = match branch.kind {
            BranchKind::Local => Some(CheckoutTarget::Branch(branch.name.clone())),
            BranchKind::Remote => self.repository.snapshot(cx).and_then(|snapshot| {
                split_remote_branch(&snapshot, &branch.name)
                    .map(|(remote, branch)| CheckoutTarget::RemoteBranch { remote, branch })
            }),
        };
        if let Some(target) = target {
            self.begin_switch(target, window, cx);
        }
    }

    /// Ctrl+Enter on the Pull requests tab: checks out the selected pull request.
    fn check_out_selected(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.tab != Tab::PullRequests || self.busy {
            return;
        }
        let (Some(pull), Some(model)) = (
            self.selected
                .and_then(|index| self.pulls.get(index))
                .cloned(),
            self.model(cx),
        ) else {
            return;
        };
        pull_requests::check_out(&model, &pull, cx).detach();
        self.dismiss(window, cx);
    }

    fn toggle_section(&mut self, section: Section, cx: &mut Context<'_, Self>) {
        if !self.expanded.remove(&section) {
            self.expanded.insert(section);
        }
        self.rebuild(false, cx);
    }

    /// Switches to `target`, or asks first when the setting says so and there are changes.
    fn begin_switch(
        &mut self,
        target: CheckoutTarget,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(snapshot) = self.repository.snapshot(cx) else {
            return;
        };
        if let CheckoutTarget::RemoteBranch { remote, branch } = &target
            && let Some(same) =
                same_name::collision(&snapshot, &remote.to_str_lossy(), &branch.to_str_lossy())
            && let Some(model) = self.model(cx)
        {
            self.dismiss(window, cx);
            same_name::ask(&model, same, cx);
            return;
        }
        match SwitchPlan::current(&snapshot, cx) {
            SwitchPlan::Go(carry) => self.run_switch(target, carry, window, cx),
            SwitchPlan::Ask => {
                self.prompt = Some(Prompt::Ask(target));
                cx.notify();
            }
        }
    }

    fn run_switch(
        &mut self,
        target: CheckoutTarget,
        carry: CarryChanges,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(model) = self.model(cx) else {
            return;
        };
        if self.busy {
            return;
        }
        self.prompt = None;
        let task = ops::checkout(&model, target.clone(), carry, cx);
        let window_handle = window.window_handle();
        self.busy = true;
        cx.spawn(async move |this, cx| {
            let outcome = task.await;
            let refused = match outcome.as_ref().map(|outcome| &outcome.value) {
                Some(CheckoutOutcome::WouldOverwrite { paths }) => Some(paths.clone()),
                Some(CheckoutOutcome::Switched) | None => None,
            };
            // Closed meanwhile: the refusal shows where every other switch shows it.
            if this.upgrade().is_none() {
                if let (Some(paths), Some(outcome)) = (refused, outcome) {
                    cx.update(|cx| {
                        switch::report_overwrite(&model, target, paths, &outcome, cx);
                    });
                }
                return;
            }
            cx.update_window(window_handle, |_, window, cx| {
                this.update(cx, |this, cx| {
                    this.busy = false;
                    match refused {
                        Some(paths) => {
                            this.prompt = Some(Prompt::Overwrite { target, paths });
                            cx.notify();
                        }
                        // Switched, or failed and the write queue said why.
                        None => this.dismiss(window, cx),
                    }
                })
                .ok();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Creates the branch `name` at `HEAD` and switches to it. A new branch at `HEAD` takes
    /// the changes along without conflict, so nothing is asked.
    fn create(&mut self, name: String, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(model) = self.model(cx) else {
            return;
        };
        let task = ops::create_branch(&model, name.clone(), None, cx);
        let window_handle = window.window_handle();
        self.busy = true;
        // The branch was asked for to work on: closing the popover before it is made still
        // switches to it, so that the next commit does not land on the old one.
        cx.spawn(async move |this, cx| {
            let result = task.await;
            if result.is_ok() {
                let target = CheckoutTarget::Branch(name.clone().into());
                cx.update(|cx| switch::run(&model, target, CarryChanges::Carry, cx));
            }
            if let (Err(error), None) = (&result, this.upgrade()) {
                let notice = NewNotice::warning(format!("Branch {name} was not created"))
                    .detail(error.clone());
                cx.update(|cx| {
                    let notice = notice.scope(model.read(cx).id);
                    notices::post(notice, cx);
                });
            }
            cx.update_window(window_handle, |_, window, cx| {
                this.update(cx, |this, cx| {
                    this.busy = false;
                    match result {
                        Ok(()) => this.dismiss(window, cx),
                        Err(error) => {
                            this.prompt = Some(Prompt::Failed(error));
                            cx.notify();
                        }
                    }
                })
                .ok();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Shift+F10 / Menu: opens the selected row's menu under it, as a right click on it does.
    fn open_menu_from_keyboard(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(index) = self.selected else {
            return;
        };
        self.scroll.scroll_to_item(index, ScrollStrategy::Nearest);
        let Some(position) = row_menu_anchor(&self.scroll, index, metrics::KEYBOARD_MENU_INSET)
        else {
            return;
        };
        match self.tab {
            Tab::Branches => self.open_branch_menu(index, position, window, cx),
            Tab::Tags => self.open_tag_menu(index, position, window, cx),
            Tab::PullRequests => {}
        }
    }

    /// The menu of the branch on row `index`: check it out, rename or delete it (local
    /// branches, with the Branches screen's dialogs), copy its name, open its page on GitHub
    /// (when it is on a hosted remote), then pin or unpin it and the branch order.
    ///
    /// Every entry but the last two is done with the popover and closes it; checking out
    /// may first ask about uncommitted changes in place.
    fn open_branch_menu(
        &mut self,
        index: usize,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let (Some(Row::Branch(branch)), Some(model), Some(snapshot)) = (
            self.rows.get(index).cloned(),
            self.model(cx),
            self.repository.snapshot(cx),
        ) else {
            return;
        };
        self.selected = Some(index);
        let pin = arrange::pin_label(&model, &branch, cx);
        let sort = arrange::sort_label(&model, cx);
        let page = branches::branch_page(&snapshot, &branch);
        let popover = cx.entity().downgrade();
        let menu = Menu::build(window, cx, |menu| {
            let mut menu = menu;
            if !branch.is_head {
                let (branch, popover) = (branch.clone(), popover.clone());
                menu = menu.entry(MenuEntry::new("Check out", move |window, cx| {
                    popover
                        .update(cx, |this, cx| this.check_out_branch(&branch, window, cx))
                        .ok();
                }));
            }
            if branch.kind == BranchKind::Local {
                if !branch.is_head {
                    menu = menu.separator();
                }
                let rename = {
                    let (model, name) = (model.clone(), branch.name.to_string());
                    closing("Rename…", &popover, move |cx| {
                        branches::open_rename(&model, name.clone(), cx);
                    })
                };
                let delete = {
                    let (model, branch) = (model.clone(), branch.clone());
                    closing("Delete…", &popover, move |cx| {
                        // git never deletes the branch `HEAD` is on: that one goes through
                        // "Delete current branch…", which switches away first.
                        if branch.is_head {
                            delete_current::open(&model, cx);
                        } else {
                            branches::delete_branch(&model, &branch, cx);
                        }
                    })
                };
                menu = menu.entry(rename).entry(delete.destructive());
            }
            let name = branch.name.to_string();
            menu = menu
                .separator()
                .entry(closing(branches::COPY_NAME, &popover, move |cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(name.clone()));
                }));
            if let Some(page) = page {
                let link = page.clone();
                menu = menu.entry(closing(branches::COPY_LINK, &popover, move |cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(link.clone()));
                }));
                menu = menu.entry(closing(branches::OPEN_ON_GITHUB, &popover, move |cx| {
                    crate::github_status::open_web(&page, cx);
                }));
            }
            let pin_model = model.clone();
            menu.separator()
                .entry(MenuEntry::new(pin, move |_, cx| {
                    arrange::toggle_pin(&pin_model, &branch, cx);
                }))
                .entry(MenuEntry::new(sort, move |_, cx| {
                    arrange::toggle_sort(&model, cx);
                }))
        });
        cx.subscribe(&menu, |this, _, _: &DismissEvent, cx| {
            this.menu = None;
            cx.notify();
        })
        .detach();
        self.menu = Some((position, menu));
        cx.notify();
    }

    fn open_tag_menu(
        &mut self,
        index: usize,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let (Some(tag), Some(model)) = (self.tags.get(index).cloned(), self.model(cx)) else {
            return;
        };
        let has_remote = self
            .repository
            .snapshot(cx)
            .is_some_and(|snapshot| !snapshot.remotes.is_empty());
        self.selected = Some(index);
        let popover = cx.entity().downgrade();
        let menu = Menu::build(window, cx, |menu| {
            let entry = |label: &str, f: fn(&Entity<RepositoryModel>, &Tag, &mut App)| {
                let (model, tag, popover) = (model.clone(), tag.clone(), popover.clone());
                MenuEntry::new(label.to_owned(), move |window, cx| {
                    f(&model, &tag, cx);
                    popover.update(cx, |this, cx| this.dismiss(window, cx)).ok();
                })
            };
            let checkout = {
                let (tag, popover) = (tag.clone(), popover.clone());
                MenuEntry::new("Check out", move |window, cx| {
                    popover
                        .update(cx, |this, cx| {
                            this.begin_switch(CheckoutTarget::Tag(tag.name.clone()), window, cx);
                        })
                        .ok();
                })
            };
            menu.entry(checkout)
                .entry(entry(branches::COPY_TAG_NAME, branches::copy_tag_name))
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
        });
        cx.subscribe(&menu, |this, _, _: &DismissEvent, cx| {
            this.menu = None;
            cx.notify();
        })
        .detach();
        self.menu = Some((position, menu));
        cx.notify();
    }

    /// Draws row `index`; `current` names what "Create branch" starts from, worked out once
    /// per frame.
    fn render_row(
        &self,
        index: usize,
        now: i64,
        current: &SharedString,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let selection = if self.selected == Some(index) {
            RowSelection::Focused
        } else {
            RowSelection::None
        };
        let click = cx.listener(move |this, _: &gpui::ClickEvent, window, cx| {
            this.activate(index, window, cx);
        });
        if self.tab == Tab::PullRequests {
            let Some(pull) = self.pulls.get(index) else {
                return div().into_any_element();
            };
            return pull_requests::pull_row(("switcher-pull", index), pull, selection, cx)
                .on_click(click)
                .into_any_element();
        }
        if self.tab == Tab::Tags {
            let Some(tag) = self.tags.get(index) else {
                return div().into_any_element();
            };
            return div()
                .id(("switcher-tag-wrap", index))
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        this.open_tag_menu(index, event.position, window, cx);
                    }),
                )
                .child(
                    row::tag_row(("switcher-tag", index), tag, selection, Surface::Raised)
                        .on_click(click),
                )
                .into_any_element();
        }
        match self.rows.get(index) {
            Some(Row::Header {
                section,
                count,
                collapsed,
            }) => {
                let section_owned = section.clone();
                let toggle = cx.listener(move |this, _: &gpui::ClickEvent, _, cx| {
                    this.toggle_section(section_owned.clone(), cx);
                });
                row::section_header(
                    ("switcher-header", index),
                    section,
                    *count,
                    *collapsed,
                    toggle,
                    cx,
                )
            }
            Some(Row::Branch(branch)) => {
                let prefix =
                    sections::section_of(&self.rows, index).and_then(|section| match section {
                        Section::Remote(remote) => Some(remote.to_string()),
                        _ => None,
                    });
                let row = row::branch_row(
                    ("switcher-branch", index),
                    branch,
                    prefix.as_deref(),
                    selection,
                    Surface::Raised,
                    now,
                    cx,
                )
                .on_click(click);
                div()
                    .id(("switcher-branch-wrap", index))
                    .debug_selector(move || format!("switcher-branch-{index}"))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            this.open_branch_menu(index, event.position, window, cx);
                        }),
                    )
                    .child(row)
                    .into_any_element()
            }
            Some(Row::Create { name }) => row::create_row(
                ("switcher-create", index),
                name,
                current,
                selection,
                Surface::Raised,
            )
            .on_click(click)
            .into_any_element(),
            Some(Row::Tag(tag)) => {
                row::tag_row(("switcher-tag", index), tag, selection, Surface::Raised)
                    .on_click(click)
                    .into_any_element()
            }
            None => div().into_any_element(),
        }
    }

    fn render_prompt(prompt: &Prompt, cx: &mut Context<'_, Self>) -> AnyElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let text = |content: String| {
            div()
                .type_style(theme.typography.sm())
                .text_color(colors.text_secondary)
                .child(content)
        };
        let panel = div()
            .flex()
            .flex_col()
            .gap_2()
            .p_2()
            .border_t(metrics::HAIRLINE)
            .border_color(colors.border_subtle);
        match prompt {
            Prompt::Ask(target) => {
                let name = ops::target_label(target);
                let bring = {
                    let target = target.clone();
                    cx.listener(move |this, _: &gpui::ClickEvent, window, cx| {
                        this.run_switch(target.clone(), CarryChanges::Carry, window, cx);
                    })
                };
                let stash = {
                    let target = target.clone();
                    cx.listener(move |this, _: &gpui::ClickEvent, window, cx| {
                        this.run_switch(target.clone(), CarryChanges::Stash, window, cx);
                    })
                };
                panel
                    .child(text("You have uncommitted changes.".to_owned()))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_2()
                            .child(
                                Button::new("switcher-bring", format!("Bring changes to {name}"))
                                    .primary()
                                    .size(ButtonSize::Sm)
                                    .on_click(bring),
                            )
                            .child(
                                div().debug_selector(|| "switcher-stash".into()).child(
                                    Button::new("switcher-stash", "Stash changes")
                                        .size(ButtonSize::Sm)
                                        .on_click(stash),
                                ),
                            )
                            .child(Self::cancel_button(cx)),
                    )
                    .into_any_element()
            }
            Prompt::Overwrite { target, paths } => {
                let listed: Vec<String> = paths
                    .iter()
                    .take(LISTED_PATHS)
                    .map(|path| path.to_str_lossy().into_owned())
                    .collect();
                let more = paths.len().saturating_sub(LISTED_PATHS);
                let stash = {
                    let target = target.clone();
                    cx.listener(move |this, _: &gpui::ClickEvent, window, cx| {
                        this.run_switch(target.clone(), CarryChanges::Stash, window, cx);
                    })
                };
                panel
                    .child(text(format!(
                        "Switching would overwrite your changes to {}{}.",
                        listed.join(", "),
                        if more > 0 {
                            format!(" and {more} more")
                        } else {
                            String::new()
                        }
                    )))
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(
                                Button::new("switcher-overwrite-stash", "Stash changes and switch")
                                    .primary()
                                    .size(ButtonSize::Sm)
                                    .on_click(stash),
                            )
                            .child(Self::cancel_button(cx)),
                    )
                    .into_any_element()
            }
            Prompt::Failed(error) => panel
                .child(
                    div()
                        .type_style(theme.typography.sm())
                        .text_color(colors.danger)
                        .child(error.clone()),
                )
                .into_any_element(),
        }
    }

    fn cancel_button(cx: &mut Context<'_, Self>) -> Button {
        Button::new("switcher-prompt-cancel", "Cancel")
            .ghost()
            .size(ButtonSize::Sm)
            .on_click(cx.listener(|this, _: &gpui::ClickEvent, _, cx| {
                this.prompt = None;
                cx.notify();
            }))
    }

    fn render_tags_footer(&self, cx: &mut Context<'_, Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let can_push_tags = self
            .repository
            .snapshot(cx)
            .is_some_and(|snapshot| !snapshot.tags.is_empty() && !snapshot.remotes.is_empty());
        div()
            .flex()
            .gap_2()
            .p_2()
            .border_t(metrics::HAIRLINE)
            .border_color(colors.border_subtle)
            .child(
                Button::new("switcher-create-tag", "Create tag…")
                    .ghost()
                    .size(ButtonSize::Sm)
                    .icon(lycoris_assets::IconName::Plus)
                    .on_click(cx.listener(|this, _: &gpui::ClickEvent, window, cx| {
                        this.dismiss(window, cx);
                        window.dispatch_action(Box::new(tags::CreateTag::default()), cx);
                    })),
            )
            .child(
                Button::new("switcher-push-tags", "Push all tags")
                    .ghost()
                    .size(ButtonSize::Sm)
                    .disabled(!can_push_tags)
                    .on_click(cx.listener(|this, _: &gpui::ClickEvent, window, cx| {
                        if let Some(model) = this.model(cx) {
                            tags::push_all(&model, cx);
                        }
                        this.dismiss(window, cx);
                    })),
            )
            .into_any_element()
    }
}

/// A menu entry that is done with the popover: it runs `run`, then the popover closes and
/// hands the focus back (a dialog `run` opens comes up after that, over the screen).
fn closing(
    label: &'static str,
    popover: &WeakEntity<SwitcherPopover>,
    run: impl Fn(&mut App) + 'static,
) -> MenuEntry {
    let popover = popover.clone();
    MenuEntry::new(label, move |window, cx| {
        run(cx);
        popover.update(cx, |this, cx| this.dismiss(window, cx)).ok();
    })
}

impl Focusable for SwitcherPopover {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.filter.focus_handle(cx)
    }
}

impl Render for SwitcherPopover {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let count = self.count();
        let now = now_seconds();
        let popover = cx.entity();
        let list = uniform_list("switcher-rows", count, move |range, _, cx| {
            popover.update(cx, |popover, cx| {
                let current = popover
                    .repository
                    .snapshot(cx)
                    .map_or_else(|| "HEAD".into(), |snapshot| commit_label(&snapshot, None));
                range
                    .map(|index| popover.render_row(index, now, &current, cx))
                    .collect::<Vec<_>>()
            })
        })
        .track_scroll(&self.scroll)
        .h((cx.theme().list_row_height()
            * u16::try_from(count).map_or(f32::MAX, f32::from))
        .min(metrics::BRANCH_SWITCHER_LIST_HEIGHT));
        // The pull requests could not be listed (GitHub failing on its side only after the
        // quiet retries): a way to ask again, and the list on the web meanwhile.
        let pulls_failed = count == 0
            && self.tab == Tab::PullRequests
            && matches!(
                self.sync.read(cx).open_pulls().state,
                OpenPullsState::Failed(_)
            )
            && self.filter.read(cx).text().trim().is_empty();
        let failed_actions = pulls_failed.then(|| {
            div()
                .flex()
                .gap_2()
                .pt_2()
                .child(
                    Button::new("switcher-pulls-retry", "Try again")
                        .size(ButtonSize::Sm)
                        .on_click(cx.listener(|this, _: &gpui::ClickEvent, _, cx| {
                            this.sync.update(cx, SyncService::refresh_open_pulls);
                        })),
                )
                .child(
                    Button::new("switcher-pulls-web", "Open on GitHub")
                        .ghost()
                        .size(ButtonSize::Sm)
                        .on_click(cx.listener(|this, _: &gpui::ClickEvent, window, cx| {
                            this.open_pulls_on_web(window, cx);
                        })),
                )
        });
        let empty = (count == 0).then(|| {
            let theme = cx.theme();
            div()
                .p_3()
                .type_style(theme.typography.sm())
                .text_color(theme.colors.text_tertiary)
                .child(match self.tab {
                    Tab::Branches => "No branches match.".to_owned(),
                    Tab::PullRequests => pull_requests::empty_text(
                        &self.sync.read(cx).open_pulls().state,
                        !self.filter.read(cx).text().trim().is_empty(),
                    ),
                    Tab::Tags if self.filter.read(cx).text().trim().is_empty() => {
                        "No tags yet. Create one with Create tag…".to_owned()
                    }
                    Tab::Tags => "No tags match.".to_owned(),
                })
                .children(failed_actions)
        });
        let offered = self.tabs();
        let tab_index = offered.iter().position(|tab| *tab == self.tab).unwrap_or(0);
        let tabs = offered
            .iter()
            .fold(Tabs::new("switcher-tabs"), |tabs, tab| {
                tabs.tab(
                    match tab {
                        Tab::Branches => "Branches",
                        Tab::PullRequests => "Pull requests",
                        Tab::Tags => "Tags",
                    },
                    None,
                )
            })
            .selected(tab_index)
            .on_select({
                let view = cx.entity().downgrade();
                move |index, _, cx| {
                    if let Some(tab) = offered.get(index).copied() {
                        view.update(cx, |this, cx| this.set_tab(tab, cx)).ok();
                    }
                }
            });
        let prompt = self
            .prompt
            .clone()
            .map(|prompt| Self::render_prompt(&prompt, cx));
        let footer = (self.tab == Tab::Tags).then(|| self.render_tags_footer(cx));
        let menu = self
            .menu
            .as_ref()
            .map(|(position, menu)| popover_at(*position, menu.clone()));
        div()
            .id("branch-switcher")
            .debug_selector(|| "branch-switcher".into())
            .key_context("BranchSwitcher")
            .on_action(cx.listener(|this, _: &menu_actions::SelectNext, _, cx| this.step(true, cx)))
            .on_action(
                cx.listener(|this, _: &menu_actions::SelectPrevious, _, cx| this.step(false, cx)),
            )
            .on_action(
                cx.listener(|this, _: &Checkout, window, cx| this.activate_selected(window, cx)),
            )
            .on_action(cx.listener(|this, _: &NextTab, _, cx| {
                let tabs = this.tabs();
                let current = tabs.iter().position(|tab| *tab == this.tab).unwrap_or(0);
                if let Some(next) = tabs.get((current + 1) % tabs.len()).copied() {
                    this.set_tab(next, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &CheckoutPullRequest, window, cx| {
                this.check_out_selected(window, cx);
            }))
            .on_action(cx.listener(|this, _: &panes::ContextMenu, window, cx| {
                this.open_menu_from_keyboard(window, cx);
            }))
            .on_mouse_down_out(cx.listener(|this, _, window, cx| {
                if this.menu.is_none() {
                    this.dismiss(window, cx);
                }
            }))
            .child(
                PopoverSurface::new().padding(PopoverPadding::List).child(
                    div()
                        .w(metrics::BRANCH_SWITCHER_WIDTH)
                        .flex()
                        .flex_col()
                        .child(div().px_2().child(tabs))
                        .child(div().p_1().child(self.filter.clone()))
                        .child(list)
                        .children(empty)
                        .children(prompt)
                        .children(footer),
                ),
            )
            .children(menu)
    }
}
