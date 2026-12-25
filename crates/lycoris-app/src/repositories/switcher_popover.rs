//! The repository switcher's popover: a filter field, the
//! repositories most recently opened ("Recent", without the active one) and then all of them
//! grouped by owner, each with its branch, how far that branch is ahead of and behind its
//! upstream ("↑2 ↓1" as arrow icons with counts, or "upstream gone") and a dot when it has
//! changes, and the actions that add a repository.
//!
//! Typing filters by name and owner; arrows move, Enter switches, Esc closes. A repository
//! that disappeared from disk is dimmed with "Missing"; clicking it offers Locate… and Remove
//! from list. Right-click on a row opens its context menu: open in the editor or a
//! terminal, show in the file manager, copy the path, the name it shows or its clone URL
//! (GitHub's `https://…/owner/name.git`), view on GitHub, remove from the list, or move the
//! folder to the trash after a confirmation.
//! The repositories still unopened are opened when the popover opens, so their branch shows.
//!
//! Arrangement: the context menu pins a repository to the "Pinned" group
//! on top and sets its alias, shown instead of the folder name (the filter matches both).
//! Alt+↑/↓ move the highlighted repository within its group and rows can be dragged within
//! their group: the workspace's manual order, saved for the next run. Everything shown comes
//! from the workspace in memory, so the popover opens with it in its first frame; the saves
//! run in the background. "Recent" and a filtered list keep their own order, so moves and
//! drags are off there.

use std::path::PathBuf;

use gpui::{
    App, AppContext as _, ClipboardItem, Context, DismissEvent, DragMoveEvent, Entity,
    EventEmitter, FocusHandle, Focusable, InteractiveElement as _, IntoElement, KeyContext,
    MouseButton, ParentElement as _, Pixels, Point, Render, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, div,
    prelude::FluentBuilder as _,
};
use lycoris_assets::IconName;
use lycoris_git::{Head, UpstreamState};
use lycoris_state::{RepoState, RepositoryModel, Workspace, github_remote};
use lycoris_store::RepoId;
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::{
    Icon, ListHeader, ListRow, Menu, MenuEntry, PopoverSurface, RowSelection, StateTone, StatusDot,
    StyledExt as _, Surface, TextInput, TextInputEvent, menu_actions, popover_at,
};

use super::{
    MoveRepositoryDown, MoveRepositoryUp, add, alias_dialog, clone_dialog, create_dialog, remove,
};
use crate::drag::{self, DraggedRows, ListDrag, RowLayout};
use crate::screens::branches::row::upstream_counts;
use crate::{AppState, fuzzy, integrations, keymap};

/// How many repositories "Recent" lists.
const RECENT: usize = 5;

/// The group of repositories without a GitHub remote.
const LOCAL: &str = "Local";

/// The group of pinned repositories, on top.
const PINNED: &str = "Pinned";

/// The group of the repositories most recently opened.
const RECENT_GROUP: &str = "Recent";

/// One repository as the switcher lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SwitcherRow {
    /// The repository.
    pub id: RepoId,
    /// Its folder name.
    pub name: SharedString,
    /// The GitHub owner, or "Local".
    pub owner: SharedString,
    /// The current branch, once read.
    pub branch: Option<SharedString>,
    /// How the current branch relates to its upstream, when it has one.
    pub upstream: Option<UpstreamState>,
    /// Whether it has uncommitted changes.
    pub changed: bool,
    /// Whether its folder is gone.
    pub missing: bool,
    /// Its folder.
    pub path: PathBuf,
    /// Its GitHub page, when it has a GitHub remote.
    pub web_url: Option<String>,
    /// The name the user gave it, shown instead of the folder name.
    pub alias: Option<SharedString>,
    /// Whether it is pinned to the top.
    pub pinned: bool,
    /// For a linked worktree whose repository is listed: that repository's row, which this
    /// one is drawn under.
    pub worktree_of: Option<RepoId>,
}

impl SwitcherRow {
    /// The name the row shows: the alias, else the folder name.
    pub fn shown_name(&self) -> &SharedString {
        self.alias.as_ref().unwrap_or(&self.name)
    }

    fn of(
        model: &RepositoryModel,
        workspace: &Workspace,
        worktree_of: Option<RepoId>,
    ) -> SwitcherRow {
        let snapshot = model.snapshot();
        let remote = snapshot.and_then(|snapshot| github_remote(&snapshot.remotes));
        let branch = snapshot.map(|snapshot| match &snapshot.head {
            Head::Branch { name, .. } | Head::Unborn { name } => name.to_string().into(),
            Head::Detached { .. } => SharedString::from("detached"),
        });
        SwitcherRow {
            id: model.id,
            name: model.name().clone(),
            owner: remote
                .as_ref()
                .map_or_else(|| LOCAL.into(), |remote| remote.owner.clone().into()),
            branch,
            upstream: snapshot
                .and_then(|snapshot| snapshot.current_upstream())
                .map(|upstream| upstream.state),
            changed: snapshot.is_some_and(|snapshot| !snapshot.status.entries.is_empty()),
            missing: matches!(model.state(), RepoState::Missing),
            path: model.path().to_owned(),
            web_url: remote
                .map(|remote| format!("https://{}/{}/{}", remote.host, remote.owner, remote.name)),
            alias: workspace.alias(model.id).cloned(),
            pinned: workspace.is_pinned(model.id),
            worktree_of,
        }
    }
}

/// A footer row: its id, label, icon, the action whose shortcut it shows, and what it does.
type FooterAction = (
    &'static str,
    &'static str,
    IconName,
    Box<dyn gpui::Action>,
    fn(&mut App),
);

/// A line of the list: a group header or a repository.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Line {
    Header(SharedString),
    Row(SwitcherRow),
}

/// The popover.
pub struct SwitcherPopover {
    focus_handle: FocusHandle,
    filter: Entity<TextInput>,
    /// The lines shown for the filter.
    lines: Vec<Line>,
    /// Index into `lines` of the highlighted repository.
    highlighted: Option<usize>,
    context_menu: Option<(Entity<Menu>, Point<Pixels>)>,
    restore_focus: Option<FocusHandle>,
    dismissed: bool,
    /// The list's scroll position (drop places and autoscroll read it).
    scroll: ScrollHandle,
    /// A row drag over the list, while one is.
    drag: ListDrag,
    /// While a row is dragged: its line, and the line the drop would go before (`None`
    /// when the drop would change nothing).
    dragging: Option<(usize, Option<usize>)>,
    /// Counts rebuilds, so a drag started over older lines is ignored.
    generation: u64,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<DismissEvent> for SwitcherPopover {}

impl std::fmt::Debug for SwitcherPopover {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SwitcherPopover")
            .field("lines", &self.lines.len())
            .field("highlighted", &self.highlighted)
            .finish_non_exhaustive()
    }
}

impl SwitcherPopover {
    /// The popover over the workspace's repositories, remembering what had focus.
    pub fn new(window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let restore_focus = window.focused(cx);
        let filter = cx.new(|cx| {
            TextInput::new(window, cx)
                .surface(Surface::Raised)
                .search()
                .placeholder("Find a repository")
        });
        let workspace = AppState::global(cx).workspace.clone();
        // Unopened repositories are read now, so their branch and changes show.
        let models: Vec<Entity<RepositoryModel>> = workspace.read(cx).repositories().to_vec();
        let mut subscriptions = vec![
            cx.subscribe_in(&filter, window, Self::on_filter_event),
            cx.observe(&workspace, |popover, _, cx| popover.rebuild(cx)),
        ];
        for model in &models {
            if matches!(model.read(cx).state(), RepoState::Idle) {
                model.update(cx, RepositoryModel::load);
            }
            subscriptions.push(cx.observe(model, |popover, _, cx| popover.rebuild(cx)));
        }
        let mut popover = SwitcherPopover {
            focus_handle: cx.focus_handle(),
            filter,
            lines: Vec::new(),
            highlighted: None,
            context_menu: None,
            restore_focus,
            dismissed: false,
            scroll: ScrollHandle::new(),
            drag: ListDrag::default(),
            dragging: None,
            generation: 0,
            _subscriptions: subscriptions,
        };
        popover.rebuild(cx);
        popover
    }

    /// Focuses the filter field.
    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        let filter = self.filter.focus_handle(cx);
        filter.focus(window, cx);
    }

    /// The repositories listed for the filter, in order (a repository in "Recent" also shows
    /// in its owner's group).
    pub fn rows(&self) -> impl Iterator<Item = &SwitcherRow> {
        self.lines.iter().filter_map(|line| match line {
            Line::Row(row) => Some(row),
            Line::Header(_) => None,
        })
    }

    /// The open context menu, if any (tests).
    pub fn context_menu(&self) -> Option<&Entity<Menu>> {
        self.context_menu.as_ref().map(|(menu, _)| menu)
    }

    /// The group titles and rows as listed, a row by its shown name (tests): "# Pinned",
    /// "web app", …
    pub fn listed(&self) -> Vec<String> {
        self.lines
            .iter()
            .map(|line| match line {
                Line::Header(title) => format!("# {title}"),
                Line::Row(row) => row.shown_name().to_string(),
            })
            .collect()
    }

    /// The highlighted repository.
    pub fn highlighted(&self) -> Option<&SwitcherRow> {
        match self.lines.get(self.highlighted?)? {
            Line::Row(row) => Some(row),
            Line::Header(_) => None,
        }
    }

    /// Closes the popover: gives focus back and emits [`DismissEvent`]. Closing twice does
    /// nothing.
    pub fn dismiss(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.dismissed {
            return;
        }
        self.dismissed = true;
        if let Some(focus) = self.restore_focus.take() {
            window.focus(&focus, cx);
        }
        cx.emit(DismissEvent);
    }

    /// Switches to the highlighted repository, or offers Locate… for a missing one.
    pub fn confirm(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(row) = self.highlighted().cloned() else {
            return;
        };
        if row.missing {
            let position = window.mouse_position();
            self.open_context_menu(&row, position, window, cx);
            return;
        }
        let workspace = AppState::global(cx).workspace.clone();
        workspace.update(cx, |workspace, cx| workspace.activate(row.id, cx));
        self.dismiss(window, cx);
    }

    fn rebuild(&mut self, cx: &mut Context<'_, Self>) {
        let previous = self.highlighted().map(|row| row.id);
        let previous_group = self.highlighted.and_then(|line| self.group_of(line));
        self.generation = self.generation.wrapping_add(1);
        let query = self.filter.read(cx).text().trim().to_owned();
        let workspace = AppState::global(cx).workspace.read(cx);
        let rows: Vec<SwitcherRow> = workspace
            .repositories()
            .iter()
            .map(|model| {
                let model = model.read(cx);
                SwitcherRow::of(model, workspace, workspace.main_worktree(model.id, cx))
            })
            .collect();
        let active = workspace.active(cx).map(|model| model.read(cx).id);
        let recent: Vec<RepoId> = workspace
            .recent_repositories(RECENT + 1, cx)
            .iter()
            .map(|model| model.read(cx).id)
            .filter(|id| Some(*id) != active)
            .take(RECENT)
            .collect();
        self.lines = lines(rows, &recent, &query);
        let first = self
            .lines
            .iter()
            .position(|line| matches!(line, Line::Row(_)));
        let find = |id: RepoId| {
            self.lines
                .iter()
                .position(|line| matches!(line, Line::Row(row) if row.id == id))
        };
        // A repository shown twice (in "Recent" and in its group) stays highlighted where it
        // was, so Alt+↑/↓ keep moving it.
        let in_group = previous.zip(previous_group).and_then(|(id, group)| {
            (0..self.lines.len()).find(|&index| {
                matches!(self.lines.get(index), Some(Line::Row(row)) if row.id == id)
                    && self.group_of(index).as_ref() == Some(&group)
            })
        });
        self.highlighted = in_group
            .or_else(|| previous.and_then(find))
            .or_else(|| {
                if query.is_empty() {
                    active.and_then(find)
                } else {
                    None
                }
            })
            .or(first);
        cx.notify();
    }

    fn move_highlight(&mut self, forward: bool, cx: &mut Context<'_, Self>) {
        let rows: Vec<usize> = self
            .lines
            .iter()
            .enumerate()
            .filter(|(_, line)| matches!(line, Line::Row(_)))
            .map(|(index, _)| index)
            .collect();
        let current = self
            .highlighted
            .and_then(|highlighted| rows.iter().position(|&index| index == highlighted));
        let next = match (current, forward) {
            (None, _) => rows.first(),
            (Some(at), true) => rows.get(at + 1).or(rows.last()),
            (Some(at), false) => rows.get(at.saturating_sub(1)),
        };
        self.highlighted = next.copied();
        if let Some(line) = self.highlighted {
            self.scroll.scroll_to_item(line);
        }
        cx.notify();
    }

    /// The title of the group line `index` is in.
    fn group_of(&self, index: usize) -> Option<SharedString> {
        self.lines
            .get(..=index)?
            .iter()
            .rev()
            .find_map(|line| match line {
                Line::Header(title) => Some(title.clone()),
                Line::Row(_) => None,
            })
    }

    /// Whether the rows of the group line `index` is in follow the manual order: not while
    /// filtering, and not in "Recent".
    fn can_arrange(&self, index: usize, cx: &App) -> bool {
        self.filter.read(cx).text().trim().is_empty()
            && self
                .group_of(index)
                .is_some_and(|group| group.as_ref() != RECENT_GROUP)
    }

    /// Alt+↑/↓: moves the highlighted repository past its neighbour in its group.
    fn move_highlighted(&mut self, up: bool, cx: &mut Context<'_, Self>) {
        let Some(at) = self.highlighted.filter(|&at| self.can_arrange(at, cx)) else {
            return;
        };
        let Some(neighbour) = (if up { at.checked_sub(1) } else { Some(at + 1) }) else {
            return;
        };
        let (Some(Line::Row(row)), Some(Line::Row(next))) =
            (self.lines.get(at), self.lines.get(neighbour))
        else {
            return;
        };
        let (id, next) = (row.id, next.id);
        self.scroll.scroll_to_item(neighbour);
        move_next_to(id, next, cx);
    }

    /// The rows as drop places see them: header and row heights from the theme's metrics,
    /// from the list's top.
    fn line_top(&self, index: usize, cx: &App) -> Pixels {
        let row = cx.theme().list_row_height();
        self.lines
            .iter()
            .take(index)
            .map(|line| line_height(line, row))
            .fold(Pixels::ZERO, |top, height| top + height)
    }

    /// Where a dragged row `from` would drop for a pointer `y` from the list's top (scroll
    /// included): before a row of its own group, or after the group's last row. `None` when
    /// the drop changes nothing.
    fn drop_line(&self, from: usize, y: Pixels, cx: &App) -> Option<usize> {
        let is_header = |index: usize| matches!(self.lines.get(index), Some(Line::Header(_)));
        let start = (0..from)
            .rev()
            .find(|&index| is_header(index))
            .map_or(0, |header| header + 1);
        let end = (from..self.lines.len())
            .find(|&index| is_header(index))
            .unwrap_or(self.lines.len());
        let mut line = end;
        let row = cx.theme().list_row_height();
        for (index, shown) in self.lines.iter().enumerate().take(end).skip(start) {
            let middle = self.line_top(index, cx) + line_height(shown, row) / 2.;
            if y < middle {
                line = index;
                break;
            }
        }
        (line != from && line != from + 1).then_some(line)
    }

    fn on_drag_move(
        &mut self,
        event: &DragMoveEvent<DraggedRows>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let dragged = event.drag(cx);
        if dragged.source != cx.entity_id() || dragged.generation != self.generation {
            return;
        }
        let from = dragged.rows.start;
        if self.dragging.is_none() {
            drag::show_grabbing(window, cx);
        }
        let layout = RowLayout {
            row_height: cx.theme().list_row_height(),
            rows: 0,
            inset_top: Pixels::ZERO,
            scroll_top: Pixels::ZERO,
            onto: false,
        };
        self.drag.track(event.event.position, event.bounds, layout);
        let line = self
            .drag
            .pointer_y()
            .and_then(|y| self.drop_line(from, y - self.scroll.offset().y, cx));
        if self.dragging != Some((from, line)) {
            self.dragging = Some((from, line));
            cx.notify();
        }
        if self.drag.wants_autoscroll() {
            let task = drag::autoscroll(cx, Self::autoscroll_tick);
            self.drag.set_autoscroll(task);
        }
    }

    /// One autoscroll step; returns whether to go on.
    fn autoscroll_tick(&mut self, cx: &mut Context<'_, Self>) -> bool {
        let step = self.drag.step();
        let Some((from, _)) = self.dragging.filter(|_| cx.has_active_drag()) else {
            self.drag.autoscroll_finished();
            return false;
        };
        if step == Pixels::ZERO {
            self.drag.autoscroll_finished();
            return false;
        }
        let offset = self.scroll.offset();
        let lowest = -self.scroll.max_offset().y;
        self.scroll.set_offset(gpui::point(
            offset.x,
            (offset.y - step).clamp(lowest.min(Pixels::ZERO), Pixels::ZERO),
        ));
        let line = self
            .drag
            .pointer_y()
            .and_then(|y| self.drop_line(from, y - self.scroll.offset().y, cx));
        self.dragging = Some((from, line));
        cx.notify();
        true
    }

    fn on_drop(&mut self, dragged: &DraggedRows, _: &mut Window, cx: &mut Context<'_, Self>) {
        let dropped = self.dragging.take();
        self.drag.end();
        cx.notify();
        if dragged.source != cx.entity_id() || dragged.generation != self.generation {
            return;
        }
        let Some((from, Some(line))) = dropped else {
            return;
        };
        // Up: before the row now at `line`; down: after the row above `line`.
        let next = if line < from { line } else { line - 1 };
        let (Some(Line::Row(row)), Some(Line::Row(next))) =
            (self.lines.get(from), self.lines.get(next))
        else {
            return;
        };
        let (id, next) = (row.id, next.id);
        self.highlighted = Some(from);
        move_next_to(id, next, cx);
    }

    /// The drop line while a row is dragged.
    fn render_drop_indicator(&self, cx: &App) -> Option<gpui::AnyElement> {
        let (_, Some(line)) = self.dragging? else {
            return None;
        };
        let top = self.line_top(line, cx) + self.scroll.offset().y;
        Some(drag::drop_line(top, Pixels::ZERO, false, cx))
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
                self.highlighted = None;
                self.rebuild(cx);
            }
            TextInputEvent::Confirmed => self.confirm(window, cx),
            TextInputEvent::Cancelled => self.dismiss(window, cx),
            TextInputEvent::Focused | TextInputEvent::Blurred => {}
        }
    }

    /// The context menu of `row` at `position`.
    fn open_context_menu(
        &mut self,
        row: &SwitcherRow,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let popover = cx.weak_entity();
        let row = row.clone();
        let can_watch = crate::watch::can_watch_repo(row.id, cx);
        let can_trash = remove::can_trash(cx);
        let menu = Menu::build(window, cx, move |menu| {
            let id = row.id;
            let close = {
                let popover = popover.clone();
                move |window: &mut Window, cx: &mut App| {
                    popover
                        .update(cx, |popover, cx| popover.dismiss(window, cx))
                        .ok();
                }
            };
            if row.missing {
                let (close_locate, close_remove) = (close.clone(), close);
                return menu
                    .entry(MenuEntry::new("Locate…", move |window, cx| {
                        close_locate(window, cx);
                        add::locate(id, cx);
                    }))
                    .separator()
                    .entry(
                        MenuEntry::new("Remove from list", move |window, cx| {
                            close_remove(window, cx);
                            remove::remove(id, cx);
                        })
                        .destructive(),
                    );
            }
            let path = row.path.clone();
            let (editor, terminal, files, copy) = (path.clone(), path.clone(), path.clone(), path);
            let web_url = row.web_url.clone();
            let clone_url = row.web_url.as_ref().map(|url| format!("{url}.git"));
            let shown_name = row.shown_name().to_string();
            let close_remove = close.clone();
            let close_alias = close.clone();
            let close_watch = close.clone();
            let close_settings = close.clone();
            let close_trash = close;
            let pinned = row.pinned;
            menu.entry(MenuEntry::new(
                if pinned { "Unpin" } else { "Pin to top" },
                move |_, cx| {
                    let workspace = AppState::global(cx).workspace.clone();
                    workspace.update(cx, |workspace, cx| {
                        workspace.set_pinned(id, !pinned, cx).detach();
                    });
                },
            ))
            .entry(MenuEntry::new("Set alias…", move |window, cx| {
                close_alias(window, cx);
                alias_dialog::open(id, window, cx);
            }))
            .separator()
            .entry(MenuEntry::new("Open in editor", move |_, cx| {
                integrations::open_in_editor(&editor, None, cx).detach();
            }))
            .entry(MenuEntry::new("Open in terminal", move |_, cx| {
                integrations::open_terminal(&terminal, cx).detach();
            }))
            .entry(MenuEntry::new("Show in file manager", move |_, cx| {
                integrations::reveal_in_file_manager(&files, cx).detach();
            }))
            .separator()
            .entry(MenuEntry::new("Copy path", move |_, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(copy.display().to_string()));
            }))
            .entry(MenuEntry::new("Copy name", move |_, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(shown_name.clone()));
            }))
            .entry(
                MenuEntry::new("Copy clone URL", {
                    let clone_url = clone_url.clone();
                    move |_, cx| {
                        if let Some(url) = &clone_url {
                            cx.write_to_clipboard(ClipboardItem::new_string(url.clone()));
                        }
                    }
                })
                .disabled(clone_url.is_none()),
            )
            .entry(
                MenuEntry::new("View on GitHub", move |_, cx| {
                    if let Some(url) = &web_url {
                        crate::github_status::open_web(url, cx);
                    }
                })
                .disabled(row.web_url.is_none()),
            )
            // Slot: watch a repository.
            .entry(
                MenuEntry::new("Watch…", move |window, cx| {
                    close_watch(window, cx);
                    crate::watch::open_for_workspace_repo(id, cx);
                })
                .disabled(!can_watch),
            )
            .entry(MenuEntry::new("Repository settings…", move |window, cx| {
                close_settings(window, cx);
                super::settings::open(id, cx);
            }))
            .separator()
            .entry(
                MenuEntry::new("Remove from list", move |window, cx| {
                    close_remove(window, cx);
                    remove::remove(id, cx);
                })
                .destructive(),
            )
            // The folder itself goes to the trash, after a confirmation.
            .entry(
                MenuEntry::new("Move to trash…", move |window, cx| {
                    close_trash(window, cx);
                    remove::confirm_trash(id, window, cx);
                })
                .destructive()
                .disabled(!can_trash),
            )
        });
        cx.subscribe(&menu, |popover, _, _: &DismissEvent, cx| {
            popover.context_menu = None;
            cx.notify();
        })
        .detach();
        self.context_menu = Some((menu, position));
        cx.notify();
    }

    fn render_line(
        &self,
        index: usize,
        line: &Line,
        cx: &mut Context<'_, Self>,
    ) -> gpui::AnyElement {
        let row = match line {
            Line::Header(title) => {
                return ListHeader::new(title.clone()).compact().into_any_element();
            }
            Line::Row(row) => row,
        };
        let highlighted = self.highlighted == Some(index);
        // A worktree drawn under its repository is set in by one icon column.
        let nested = row.worktree_of.is_some()
            && index
                .checked_sub(1)
                .and_then(|above| self.lines.get(above))
                .is_some_and(|above| match above {
                    Line::Row(above) => {
                        Some(above.id) == row.worktree_of || above.worktree_of == row.worktree_of
                    }
                    Line::Header(_) => false,
                });
        let mut list_row = ListRow::new(("switcher-row", index)).surface(Surface::Raised);
        list_row = if nested {
            list_row.leading(
                div()
                    .pl(metrics::ICON_MD)
                    .child(Icon::new(IconName::GitBranch).size(metrics::ICON_MD)),
            )
        } else {
            list_row.icon(IconName::Folder)
        };
        let mut list_row = list_row
            .label(row.shown_name().clone())
            .selection(if highlighted {
                RowSelection::Focused
            } else {
                RowSelection::None
            })
            .disabled(row.missing);
        if row.missing {
            list_row = list_row.secondary("Missing");
        } else if let Some(branch) = &row.branch {
            list_row = list_row.secondary(branch.clone()).code_secondary();
        }
        let upstream = row.upstream.and_then(|state| {
            let meta = cx.theme().colors.text_tertiary;
            upstream_counts(state, "upstream gone", meta, cx)
        });
        if upstream.is_some() || row.changed {
            list_row = list_row.trailing(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .type_style(cx.theme().typography.sm())
                    .children(upstream)
                    .when(row.changed, |trailing| {
                        trailing.child(StatusDot::new(StateTone::Warning))
                    }),
            );
        }
        let (left, right) = (row.clone(), row.clone());
        let dragged = self.can_arrange(index, cx).then(|| DraggedRows {
            source: cx.entity_id(),
            rows: index..index + 1,
            generation: self.generation,
            label: row.shown_name().clone(),
        });
        div()
            .id(("switcher-line", index))
            .debug_selector(move || format!("switcher-line-{index}"))
            .when_some(dragged, |line, dragged| {
                line.on_drag(dragged, DraggedRows::ghost)
            })
            .on_click(cx.listener(move |popover, _, window, cx| {
                popover.highlighted = Some(index);
                if left.missing {
                    let position = window.mouse_position();
                    popover.open_context_menu(&left, position, window, cx);
                } else {
                    popover.confirm(window, cx);
                }
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |popover, event: &gpui::MouseDownEvent, window, cx| {
                    popover.highlighted = Some(index);
                    popover.open_context_menu(&right, event.position, window, cx);
                    // Keeps the popover from taking focus back from the menu on this press,
                    // so the menu answers the keyboard at once.
                    window.prevent_default();
                }),
            )
            .child(list_row)
            .into_any_element()
    }

    fn render_footer(window: &Window, cx: &mut Context<'_, Self>) -> gpui::AnyElement {
        let colors = cx.theme().colors;
        let keys = |action: &dyn gpui::Action, cx: &App| {
            keymap::shown_binding(action, None, window, cx).map(|binding| keymap::keycaps(&binding))
        };
        let actions: [FooterAction; 3] = [
            (
                "switcher-clone",
                super::names::CLONE,
                IconName::Download,
                Box::new(super::Clone),
                clone_dialog::open,
            ),
            (
                "switcher-add",
                super::names::ADD_LOCAL,
                IconName::FolderOpen,
                Box::new(super::AddLocal),
                add::add_local,
            ),
            (
                "switcher-create",
                super::names::CREATE,
                IconName::FolderPlus,
                Box::new(super::Create),
                create_dialog::open,
            ),
        ];
        div()
            .flex()
            .flex_col()
            .pt_1()
            .mt_1()
            .border_t_1()
            .border_color(colors.border_subtle)
            .children(actions.into_iter().map(|(id, label, icon, action, run)| {
                let keys = keys(action.as_ref(), cx);
                ListRow::new(id)
                    .surface(Surface::Raised)
                    .icon(icon)
                    .label(label)
                    .trailing(div().children(keys))
                    .on_click(cx.listener(move |popover, _, window, cx| {
                        popover.dismiss(window, cx);
                        run(cx);
                    }))
            }))
            .into_any_element()
    }
}

/// How high `line` is drawn: a compact header, or a row of height `row` (the density's list
/// row).
fn line_height(line: &Line, row: Pixels) -> Pixels {
    match line {
        Line::Header(_) => metrics::PALETTE_GROUP_HEIGHT,
        Line::Row(_) => row,
    }
}

/// Moves the repository `id` to where `next` is in the workspace's order (before it when
/// `id` is below it, after it when above), saving in the background.
fn move_next_to(id: RepoId, next: RepoId, cx: &mut App) {
    let workspace = AppState::global(cx).workspace.clone();
    workspace.update(cx, |workspace, cx| {
        let Some(index) = workspace
            .repositories()
            .iter()
            .position(|model| model.read(cx).id == next)
        else {
            return;
        };
        if let Some(save) = workspace.move_repository(id, index, cx) {
            save.detach();
        }
    });
}

/// `rows` with every linked worktree moved to directly below its repository's row,
/// in the order they had, and filed under that row's owner so the two share a group. A
/// worktree whose repository is not among `rows` (pinned, or not listed) stays where it is.
fn under_their_repository(rows: Vec<SwitcherRow>) -> Vec<SwitcherRow> {
    let ids: Vec<RepoId> = rows.iter().map(|row| row.id).collect();
    let nested = |row: &SwitcherRow| row.worktree_of.filter(|main| ids.contains(main));
    let (worktrees, mut ordered): (Vec<SwitcherRow>, Vec<SwitcherRow>) =
        rows.into_iter().partition(|row| nested(row).is_some());
    // Last first, so each lands right below its repository and the first ends up on top.
    for mut worktree in worktrees.into_iter().rev() {
        let main = ordered
            .iter()
            .position(|row| Some(row.id) == worktree.worktree_of);
        match main.and_then(|main| Some((main, ordered.get(main)?.owner.clone()))) {
            Some((main, owner)) => {
                worktree.owner = owner;
                ordered.insert(main + 1, worktree);
            }
            None => ordered.push(worktree),
        }
    }
    ordered
}

/// The lines for `rows` (in the workspace's order), `recent` (the repositories most recently
/// opened, newest first, without the active one) and `query`: with no query, "Pinned" (the
/// pinned repositories, in the manual order), "Recent" (when there are more repositories
/// than it holds, so it never just repeats the whole list) and then the other repositories
/// grouped by owner, "Local" last, each linked worktree directly below its repository; with a query, the matches (by folder name or alias) best
/// first, grouped by owner.
fn lines(rows: Vec<SwitcherRow>, recent: &[RepoId], query: &str) -> Vec<Line> {
    let mut lines = Vec::new();
    let rows: Vec<SwitcherRow> = if query.is_empty() {
        let pinned: Vec<&SwitcherRow> = rows.iter().filter(|row| row.pinned).collect();
        if !pinned.is_empty() {
            lines.push(Line::Header(PINNED.into()));
            lines.extend(pinned.into_iter().cloned().map(Line::Row));
        }
        let recent: Vec<&SwitcherRow> = recent
            .iter()
            .filter_map(|id| rows.iter().find(|row| row.id == *id))
            .collect();
        if rows.len() > RECENT && !recent.is_empty() {
            lines.push(Line::Header(RECENT_GROUP.into()));
            lines.extend(recent.into_iter().cloned().map(Line::Row));
        }
        under_their_repository(rows.into_iter().filter(|row| !row.pinned).collect())
    } else {
        let mut scored: Vec<(u32, usize, SwitcherRow)> = rows
            .into_iter()
            .enumerate()
            .filter_map(|(order, row)| {
                // The folder name and the alias both match, alone or after the owner.
                let score = std::iter::once(&row.name)
                    .chain(row.alias.as_ref())
                    .filter_map(|name| {
                        let alone = fuzzy::score(query, name);
                        let full = fuzzy::score(query, &format!("{}/{name}", row.owner));
                        alone.max(full)
                    })
                    .max();
                score.map(|score| (score, order, row))
            })
            .collect();
        scored.sort_by(|(a, a_order, _), (b, b_order, _)| b.cmp(a).then(a_order.cmp(b_order)));
        scored.into_iter().map(|(_, _, row)| row).collect()
    };
    let mut owners: Vec<SharedString> = Vec::new();
    for row in &rows {
        if !owners.contains(&row.owner) {
            owners.push(row.owner.clone());
        }
    }
    if query.is_empty() {
        owners.sort_by_key(|owner| (owner.as_ref() == LOCAL, owner.to_lowercase()));
    }
    for owner in owners {
        lines.push(Line::Header(owner.clone()));
        lines.extend(
            rows.iter()
                .filter(|row| row.owner == owner)
                .cloned()
                .map(Line::Row),
        );
    }
    lines
}

impl Focusable for SwitcherPopover {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.filter.focus_handle(cx)
    }
}

impl Render for SwitcherPopover {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        // The rows read the whole list while they render (a row's group decides whether it
        // can be dragged), so it stays in place.
        let lines: Vec<_> = self
            .lines
            .iter()
            .enumerate()
            .map(|(index, line)| self.render_line(index, line, cx))
            .collect();
        let empty = lines.is_empty();
        let footer = Self::render_footer(window, cx);
        // A drag released outside the list ends without a drop.
        if self.dragging.is_some() && !cx.has_active_drag() {
            self.dragging = None;
            self.drag.end();
        }
        let indicator = self.render_drop_indicator(cx);
        let mut key_context = KeyContext::default();
        key_context.add("Menu");
        key_context.add("RepositorySwitcher");
        let context_menu = self
            .context_menu
            .as_ref()
            .map(|(menu, position)| popover_at(*position, menu.clone()));
        let (colors, small) = {
            let theme = cx.theme();
            (theme.colors, theme.typography.sm())
        };
        PopoverSurface::new()
            .w(metrics::REPO_SWITCHER_POPOVER_WIDTH)
            .child(
                div()
                    .id("repository-switcher-popover")
                    .debug_selector(|| "repository-switcher-popover".into())
                    .track_focus(&self.focus_handle)
                    .key_context(key_context)
                    .on_action(cx.listener(|popover, _: &MoveRepositoryUp, _, cx| {
                        popover.move_highlighted(true, cx);
                    }))
                    .on_action(cx.listener(|popover, _: &MoveRepositoryDown, _, cx| {
                        popover.move_highlighted(false, cx);
                    }))
                    .on_action(cx.listener(|popover, _: &menu_actions::SelectNext, _, cx| {
                        popover.move_highlight(true, cx);
                    }))
                    .on_action(
                        cx.listener(|popover, _: &menu_actions::SelectPrevious, _, cx| {
                            popover.move_highlight(false, cx);
                        }),
                    )
                    .on_action(
                        cx.listener(|popover, _: &menu_actions::Confirm, window, cx| {
                            popover.confirm(window, cx);
                        }),
                    )
                    .on_action(
                        cx.listener(|popover, _: &menu_actions::Cancel, window, cx| {
                            popover.dismiss(window, cx);
                        }),
                    )
                    .on_mouse_down_out(cx.listener(|popover, _, window, cx| {
                        if popover.context_menu.is_none() {
                            popover.dismiss(window, cx);
                        }
                    }))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().p_1().child(self.filter.clone()))
                    .child(
                        div().relative().children(indicator).child(
                            div()
                                .id("repository-switcher-list")
                                .debug_selector(|| "repository-switcher-list".into())
                                .track_scroll(&self.scroll)
                                .on_drag_move(cx.listener(Self::on_drag_move))
                                .on_drop(cx.listener(Self::on_drop))
                                .max_h(metrics::REPO_SWITCHER_LIST_HEIGHT)
                                .overflow_y_scroll()
                                .flex()
                                .flex_col()
                                .children(lines)
                                .when(empty, |list| {
                                    list.child(
                                        div()
                                            .p_2()
                                            .type_style(small)
                                            .text_color(colors.text_tertiary)
                                            .child("No repository matches"),
                                    )
                                }),
                        ),
                    )
                    .child(footer)
                    .children(context_menu),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Hands out real repository ids, from a data database in a temporary folder.
    struct Ids {
        _dir: tempfile::TempDir,
        db: lycoris_store::DataDb,
    }

    impl Ids {
        fn new() -> Ids {
            let dir = tempfile::tempdir().unwrap();
            let db = lycoris_store::DataDb::open(&lycoris_store::Paths::under(dir.path())).unwrap();
            Ids { _dir: dir, db }
        }

        fn row(&self, name: &str, owner: &str) -> SwitcherRow {
            let path = PathBuf::from(format!("/work/{name}"));
            SwitcherRow {
                id: self.db.add_repo(&path, chrono::Utc::now()).unwrap(),
                name: name.to_owned().into(),
                owner: owner.to_owned().into(),
                branch: None,
                upstream: None,
                changed: false,
                missing: false,
                path,
                web_url: None,
                alias: None,
                pinned: false,
                worktree_of: None,
            }
        }
    }

    fn shown(lines: &[Line]) -> Vec<String> {
        lines
            .iter()
            .map(|line| match line {
                Line::Header(title) => format!("# {title}"),
                Line::Row(row) => row.name.to_string(),
            })
            .collect()
    }

    #[test]
    fn repositories_are_grouped_by_owner_with_local_last() {
        let ids = Ids::new();
        let rows = vec![
            ids.row("notes", LOCAL),
            ids.row("tools", "lovelace-lab"),
            ids.row("app", "ada"),
        ];
        assert_eq!(
            shown(&lines(rows, &[], "")),
            [
                "# ada",
                "app",
                "# lovelace-lab",
                "tools",
                "# Local",
                "notes"
            ]
        );
    }

    #[test]
    fn linked_worktrees_follow_their_repository_in_its_group() {
        let ids = Ids::new();
        let app = ids.row("app", "ada");
        let tools = ids.row("tools", "ada");
        // Added to the list before and after the other repositories, and read before their
        // remotes were (so still "Local").
        let hotfix = SwitcherRow {
            worktree_of: Some(app.id),
            ..ids.row("app-hotfix", LOCAL)
        };
        let review = SwitcherRow {
            worktree_of: Some(app.id),
            ..ids.row("app-review", "ada")
        };
        // Its repository is not in the list: it stays an ordinary row.
        let stray = SwitcherRow {
            worktree_of: None,
            ..ids.row("stray", LOCAL)
        };
        let rows = vec![hotfix, tools, app, stray, review];
        assert_eq!(
            shown(&lines(rows.clone(), &[], "")),
            [
                "# ada",
                "tools",
                "app",
                "app-hotfix",
                "app-review",
                "# Local",
                "stray"
            ]
        );
        // A pinned repository leaves the owner groups, so its worktrees stay ordinary rows.
        let pinned: Vec<SwitcherRow> = rows
            .into_iter()
            .map(|row| SwitcherRow {
                pinned: row.name.as_ref() == "app",
                ..row
            })
            .collect();
        assert_eq!(
            shown(&lines(pinned, &[], "")),
            [
                "# Pinned",
                "app",
                "# ada",
                "tools",
                "app-review",
                "# Local",
                "app-hotfix",
                "stray"
            ]
        );
    }

    #[test]
    fn recent_lists_the_given_repositories_newest_first_only_when_the_list_is_longer() {
        let ids = Ids::new();
        let rows: Vec<SwitcherRow> = (1..=6).map(|n| ids.row(&format!("r{n}"), LOCAL)).collect();
        let recent = [rows[4].id, rows[1].id];
        assert_eq!(
            shown(&lines(rows.clone(), &recent, "")),
            [
                "# Recent", "r5", "r2", "# Local", "r1", "r2", "r3", "r4", "r5", "r6"
            ]
        );
        let few = rows[..RECENT].to_vec();
        assert_eq!(
            shown(&lines(few, &recent, ""))[0],
            "# Local",
            "five or fewer repositories are listed once"
        );
        assert_eq!(
            shown(&lines(rows, &recent, "r6")),
            ["# Local", "r6"],
            "a query lists matches only"
        );
    }

    #[test]
    fn a_query_keeps_the_matches() {
        let ids = Ids::new();
        let rows = vec![
            ids.row("notes", LOCAL),
            ids.row("tools", "lovelace-lab"),
            ids.row("toolbox", "ada"),
        ];
        assert_eq!(
            shown(&lines(rows, &[], "tool")),
            ["# lovelace-lab", "tools", "# ada", "toolbox"]
        );
    }
}
