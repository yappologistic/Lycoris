//! The command palette and go to anything: a centred overlay that finds
//! commands and places and runs them.
//!
//! The shell opens it in one of two [`Mode`]s, remembering the element that had focus:
//! commands ([`Toggle`]: Ctrl+K, Ctrl+Shift+P, or a click on the title-bar trigger) or go to
//! anything (`goto::Toggle`, Ctrl+P). A prefix picks another scope in either mode: `>`
//! commands, `@` branches, `#` open pull requests, `:` a line in the focused diff
//! (`search`).
//!
//! Commands are listed with the keys of each in the active keymap, as available *for the
//! element that had focus*; an unavailable one appears, disabled with its reason, only when
//! its title is typed exactly. An empty query lists the commands run recently first.
//!
//! Enter (or a click) closes the palette, gives focus back, and runs the selected row from
//! the element that had focus, so a command runs exactly as its shortcut would (`item`).
//! Tab ([`SecondaryActions`]) lists the selected row's other actions (a branch: switch,
//! merge, rebase onto, delete, copy name); Esc goes back to the results, and Esc again closes
//! the palette and gives focus back.
//!
//! # Threading
//!
//! What the palette lists is copied when it opens (`sources`); queries are matched on the
//! background executor (latest wins: a newer query interrupts the older one), except the
//! empty query, which lists at once from memory. The index paths load in the background.

pub(crate) mod item;
pub(crate) mod search;
mod sources;

use std::sync::Arc;

use gpui::{
    Action, AnyElement, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle,
    Focusable, InteractiveElement as _, IntoElement, ParentElement as _, Render, ScrollHandle,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window,
    actions, div, prelude::FluentBuilder as _,
};
use lycoris_assets::IconName;
use lycoris_git::Interrupt;
use lycoris_theme::{ActiveTheme as _, Elevation, metrics};
use lycoris_ui::{
    Icon, ListHeader, ListRow, RowHeight, RowSelection, Surface, TextInput, TextInputEvent,
    menu_actions::{SelectFirst, SelectLast, SelectNext, SelectPrevious},
};

use crate::{commands::CommandRegistry, keymap};
use item::{Group, Item, ItemAction};
pub use search::Mode;
use search::{FileIndex, FileMatches, Results, Sources};

actions!(
    palette,
    [
        /// Opens the command palette, or closes it when it is open.
        Toggle,
        /// Lists the selected row's secondary actions (Tab).
        SecondaryActions,
    ]
);

/// Moves the focused diff to a line: what `:42` in the palette runs. Dispatched from the
/// element that had focus before the palette opened; a diff handles it.
///
/// Dispatched in code only (it carries a line), so it cannot be built from a keymap file.
#[derive(Clone, Debug, PartialEq, Eq, Action)]
#[action(namespace = palette, no_json)]
pub struct GoToLine {
    /// The 1-based line on the diff's new side.
    pub line: u32,
}

/// A row the user chose and what to do with it.
#[derive(Clone, Debug, PartialEq)]
pub struct Choice {
    pub(crate) item: Item,
    pub(crate) action: ItemAction,
}

/// What the palette asks its owner to do.
#[derive(Clone, Debug, PartialEq)]
pub enum PaletteEvent {
    /// Close the palette and give focus back.
    Dismissed,
    /// Close the palette, give focus back, and carry out the choice.
    Run(Choice),
}

/// The secondary actions listed for one row (Tab).
#[derive(Debug)]
struct Secondary {
    item: Item,
    actions: Vec<(ItemAction, &'static str)>,
    selected: usize,
}

/// A key pressed while a search was still running, applied to its results when they arrive,
/// so typing a query and pressing Enter at once runs what that query found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pending {
    /// Enter: run the first row.
    Confirm,
    /// Tab: list the first row's other actions.
    Secondary,
}

/// A search on the background executor and the flag that stops it.
struct Search {
    interrupt: Interrupt,
    _task: Task<()>,
}

impl Drop for Search {
    fn drop(&mut self) {
        self.interrupt.interrupt();
    }
}

/// The palette overlay. The shell creates one each time the palette opens and drops it
/// when it closes.
pub struct Palette {
    mode: Mode,
    input: Entity<TextInput>,
    /// The element focused before the palette opened: availability and shortcuts are
    /// computed for it, and rows run from it.
    origin: Option<FocusHandle>,
    sources: Arc<Sources>,
    files: Option<Arc<FileIndex>>,
    /// What the last finished query matched among the files, to narrow from.
    file_matches: Option<FileMatches>,
    rows: Vec<(Group, Item)>,
    /// The query `rows` answer.
    answered: String,
    selected: usize,
    secondary: Option<Secondary>,
    scroll: ScrollHandle,
    search: Option<Search>,
    /// A key waiting for the running search.
    pending: Option<Pending>,
    loading_files: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<PaletteEvent> for Palette {}

impl Palette {
    /// Creates the palette in `mode` for rows available at `origin` and focuses its input.
    pub(crate) fn new(
        mode: Mode,
        origin: Option<FocusHandle>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let input = cx.new(|cx| {
            TextInput::new(window, cx)
                .borderless()
                .placeholder(placeholder(mode))
        });
        let subscriptions = vec![cx.subscribe_in(&input, window, Self::on_input_event)];
        input.read(cx).focus_handle(cx).focus(window, cx);
        let sources = Arc::new(sources::collect(origin.as_ref(), window, cx));
        let mut palette = Self {
            mode,
            input,
            origin,
            sources,
            files: None,
            file_matches: None,
            rows: Vec::new(),
            answered: String::new(),
            selected: 0,
            secondary: None,
            scroll: ScrollHandle::new(),
            search: None,
            pending: None,
            loading_files: None,
            _subscriptions: subscriptions,
        };
        palette.start_loading_files(cx);
        palette.refresh(cx);
        palette
    }

    /// Which palette this is.
    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// Switches to `mode`, keeping the query.
    pub(crate) fn set_mode(&mut self, mode: Mode, cx: &mut Context<'_, Self>) {
        if self.mode == mode {
            return;
        }
        self.mode = mode;
        self.input
            .update(cx, |input, cx| input.set_placeholder(placeholder(mode), cx));
        self.start_loading_files(cx);
        self.refresh(cx);
    }

    /// The current query.
    pub fn query<'a>(&self, cx: &'a App) -> &'a str {
        self.input.read(cx).text()
    }

    /// Replaces the query, for example to open the palette with a scope already typed.
    pub fn set_query(&mut self, query: &str, _: &mut Window, cx: &mut Context<'_, Self>) {
        self.input.update(cx, |input, cx| input.set_text(query, cx));
        self.refresh(cx);
    }

    /// The rows listed, as their main text, in order; the secondary actions' labels while
    /// they are listed.
    pub fn titles(&self, _: &App) -> Vec<SharedString> {
        match &self.secondary {
            Some(secondary) => secondary
                .actions
                .iter()
                .map(|(_, label)| SharedString::from(*label))
                .collect(),
            None => self.rows.iter().map(|(_, item)| item.label()).collect(),
        }
    }

    /// The group headers of the listed rows, in order.
    pub fn groups(&self) -> Vec<&'static str> {
        let mut groups: Vec<&'static str> = Vec::new();
        for (group, _) in &self.rows {
            if groups.last() != Some(&group.title()) {
                groups.push(group.title());
            }
        }
        groups
    }

    /// The disabled rows' reasons, in row order (`None` for rows that can run).
    pub fn disabled_reasons(&self) -> Vec<Option<SharedString>> {
        self.rows
            .iter()
            .map(|(_, item)| item.disabled().cloned())
            .collect()
    }

    /// Whether the selected row's secondary actions are listed.
    pub fn shows_secondary(&self) -> bool {
        self.secondary.is_some()
    }

    /// The index of the highlighted row.
    pub fn selected(&self) -> usize {
        self.secondary
            .as_ref()
            .map_or(self.selected, |secondary| secondary.selected)
    }

    /// Whether the index paths have loaded (or there are none to load).
    pub fn files_loaded(&self) -> bool {
        self.loading_files.is_none()
    }

    /// Whether a background search is still running.
    pub fn is_searching(&self) -> bool {
        self.search.is_some()
    }

    fn on_input_event(
        &mut self,
        _: &Entity<TextInput>,
        event: &TextInputEvent,
        _: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        match event {
            TextInputEvent::Changed => {
                self.secondary = None;
                // Typing after Enter or Tab means the earlier query is no longer wanted.
                self.pending = None;
                self.refresh(cx);
            }
            TextInputEvent::Confirmed => self.confirm(cx),
            TextInputEvent::Cancelled => {
                if self.secondary.take().is_some() {
                    self.select(self.selected, cx);
                } else {
                    cx.emit(PaletteEvent::Dismissed);
                }
            }
            TextInputEvent::Focused | TextInputEvent::Blurred => {}
        }
    }

    /// Starts reading the index paths, in go-to mode, once per palette.
    fn start_loading_files(&mut self, cx: &mut Context<'_, Self>) {
        if self.mode != Mode::GoTo || self.files.is_some() || self.loading_files.is_some() {
            return;
        }
        let Some(read) = sources::load_files(cx) else {
            return;
        };
        self.loading_files = Some(cx.spawn(async move |this, cx| {
            let files = read.await;
            // The palette may have closed meanwhile; then nothing is left to update.
            let _ = this.update(cx, |palette, cx| {
                palette.loading_files = None;
                palette.files = files.map(Arc::new);
                palette.file_matches = None;
                palette.refresh(cx);
            });
        }));
    }

    /// Lists the rows for the current query: at once for an empty query, else from a
    /// background search that replaces (and stops) the previous one.
    fn refresh(&mut self, cx: &mut Context<'_, Self>) {
        let typed = self.query(cx).to_owned();
        let query = search::parse(self.mode, &typed);
        self.search = None;
        if query.text.is_empty() {
            let results = search::search(&query, &self.sources, None, None, &Interrupt::new());
            self.apply(typed, results.unwrap_or_default(), cx);
            return;
        }
        let interrupt = Interrupt::new();
        let (sources, files, previous) = (
            self.sources.clone(),
            self.files.clone(),
            self.file_matches.clone(),
        );
        let stop = interrupt.clone();
        let found = cx.background_spawn(async move {
            search::search(&query, &sources, files.as_deref(), previous.as_ref(), &stop)
        });
        let task = cx.spawn(async move |this, cx| {
            let Some(results) = found.await else {
                return;
            };
            let _ = this.update(cx, |palette, cx| {
                palette.search = None;
                palette.apply(typed, results, cx);
                match palette.pending.take() {
                    Some(Pending::Confirm) => palette.confirm(cx),
                    Some(Pending::Secondary) => palette.show_secondary(cx),
                    None => {}
                }
            });
        });
        self.search = Some(Search {
            interrupt,
            _task: task,
        });
    }

    /// Shows `results` and selects the first row. The same query answered again, now that the
    /// files are read, leaves the highlight on the row the user went to, and the actions Tab
    /// lists open.
    fn apply(&mut self, typed: String, results: Results, cx: &mut Context<'_, Self>) {
        if results.files.is_some() {
            self.file_matches = results.files;
        }
        let same = std::mem::replace(&mut self.answered, typed) == self.answered;
        let chosen = if same && self.selected > 0 {
            self.rows.get(self.selected).map(|(_, item)| item.clone())
        } else {
            None
        };
        self.rows = results.rows;
        let row = chosen
            .and_then(|chosen| self.rows.iter().position(|(_, item)| *item == chosen))
            .unwrap_or(0);
        if self.secondary.is_some() {
            self.selected = row;
            cx.notify();
        } else {
            self.select(row, cx);
        }
    }

    /// The number of rows listed (secondary actions while they show).
    fn row_count(&self) -> usize {
        self.secondary
            .as_ref()
            .map_or(self.rows.len(), |secondary| secondary.actions.len())
    }

    /// Moves the highlight by `delta` rows, wrapping around the ends.
    fn move_selection(&mut self, delta: isize, cx: &mut Context<'_, Self>) {
        let count = self.row_count();
        if count == 0 {
            return;
        }
        let count = isize::try_from(count).unwrap_or(isize::MAX);
        let current = isize::try_from(self.selected()).unwrap_or(0);
        self.select(
            usize::try_from((current + delta).rem_euclid(count)).unwrap_or(0),
            cx,
        );
    }

    /// Moves the highlight to row `index` and scrolls it into view.
    fn select(&mut self, index: usize, cx: &mut Context<'_, Self>) {
        let index = index.min(self.row_count().saturating_sub(1));
        if let Some(secondary) = &mut self.secondary {
            secondary.selected = index;
            // One header precedes the actions.
            self.scroll.scroll_to_item(index + 1);
        } else {
            self.selected = index;
            self.scroll.scroll_to_item(self.child_index(index));
        }
        cx.notify();
    }

    /// The position of row `row` among the list's children, which also holds a header
    /// before the first row of each group.
    fn child_index(&self, row: usize) -> usize {
        let headers = self
            .rows
            .iter()
            .take(row + 1)
            .enumerate()
            .filter(|(index, (group, _))| {
                index
                    .checked_sub(1)
                    .and_then(|previous| self.rows.get(previous))
                    .is_none_or(|(previous, _)| previous != group)
            })
            .count();
        row + headers
    }

    /// Runs the highlighted row or secondary action, unless it is disabled. While a search
    /// runs, waits for its results.
    fn confirm(&mut self, cx: &mut Context<'_, Self>) {
        if self.search.is_some() && self.secondary.is_none() {
            self.pending = Some(Pending::Confirm);
            return;
        }
        let choice = match &self.secondary {
            Some(secondary) => secondary
                .actions
                .get(secondary.selected)
                .map(|(action, _)| Choice {
                    item: secondary.item.clone(),
                    action: *action,
                }),
            None => self
                .rows
                .get(self.selected)
                .filter(|(_, item)| item.disabled().is_none())
                .map(|(_, item)| Choice {
                    item: item.clone(),
                    action: ItemAction::Default,
                }),
        };
        if let Some(choice) = choice {
            cx.emit(PaletteEvent::Run(choice));
        }
    }

    fn on_secondary_actions(
        &mut self,
        _: &SecondaryActions,
        _: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.secondary_actions(cx);
    }

    /// What Tab does: lists the highlighted row's secondary actions, once a running search
    /// has shown its results.
    pub fn secondary_actions(&mut self, cx: &mut Context<'_, Self>) {
        if self.search.is_some() {
            self.pending = Some(Pending::Secondary);
            return;
        }
        self.show_secondary(cx);
    }

    /// Lists the highlighted row's secondary actions, if it has any.
    fn show_secondary(&mut self, cx: &mut Context<'_, Self>) {
        if self.secondary.is_some() {
            return;
        }
        let Some((_, item)) = self.rows.get(self.selected) else {
            return;
        };
        let actions = item.secondary_actions();
        if actions.is_empty() {
            return;
        }
        self.secondary = Some(Secondary {
            item: item.clone(),
            actions,
            selected: 0,
        });
        self.select(0, cx);
    }

    fn on_select_next(&mut self, _: &SelectNext, _: &mut Window, cx: &mut Context<'_, Self>) {
        self.move_selection(1, cx);
    }

    fn on_select_previous(
        &mut self,
        _: &SelectPrevious,
        _: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.move_selection(-1, cx);
    }

    fn on_select_first(&mut self, _: &SelectFirst, _: &mut Window, cx: &mut Context<'_, Self>) {
        self.select(0, cx);
    }

    fn on_select_last(&mut self, _: &SelectLast, _: &mut Window, cx: &mut Context<'_, Self>) {
        self.select(self.row_count().saturating_sub(1), cx);
    }

    /// The list's children: group headers and rows, laid out as [`Self::child_index`]
    /// expects; or the secondary actions under their header.
    fn list_items(&self, window: &Window, cx: &mut Context<'_, Self>) -> Vec<AnyElement> {
        if let Some(secondary) = &self.secondary {
            return Self::secondary_items(secondary, cx);
        }
        if self.rows.is_empty() {
            return vec![self.empty_row(cx)];
        }
        let mut items = Vec::with_capacity(self.rows.len() + 4);
        let mut header = None;
        for (row, (group, item)) in self.rows.iter().enumerate() {
            if header != Some(*group) {
                header = Some(*group);
                items.push(ListHeader::new(group.title()).compact().into_any_element());
            }
            let keys = match item {
                Item::Command { index, .. } => cx
                    .try_global::<CommandRegistry>()
                    .and_then(|registry| registry.command(*index))
                    .and_then(|command| {
                        keymap::shown_binding(
                            command.action.as_ref(),
                            self.origin.as_ref(),
                            window,
                            cx,
                        )
                    })
                    .map(|binding| keymap::keycaps(&binding)),
                _ => None,
            };
            let selection = if row == self.selected {
                RowSelection::Focused
            } else {
                RowSelection::None
            };
            let choice = Choice {
                item: item.clone(),
                action: ItemAction::Default,
            };
            let disabled = item.disabled().is_some();
            items.push(
                ListRow::new(("palette-row", row))
                    .height(RowHeight::Palette)
                    .surface(Surface::Raised)
                    .when_some(item.icon(), ListRow::icon)
                    .label(item.label())
                    .when(item.code_label(), ListRow::code_label)
                    .when_some(item.detail(), ListRow::secondary)
                    .when(item.code_detail(), ListRow::code_secondary)
                    .when_some(keys, ListRow::trailing)
                    .selection(selection)
                    .disabled(disabled)
                    .on_click(cx.listener(move |palette, _, _, cx| {
                        palette.select(row, cx);
                        if !disabled {
                            cx.emit(PaletteEvent::Run(choice.clone()));
                        }
                    }))
                    .into_any_element(),
            );
        }
        items
    }

    /// The secondary actions of one row, under "Actions for <row>".
    fn secondary_items(secondary: &Secondary, cx: &mut Context<'_, Self>) -> Vec<AnyElement> {
        let title = format!("Actions for {}", secondary.item.subject());
        let mut items = vec![ListHeader::new(title).compact().into_any_element()];
        for (row, (action, label)) in secondary.actions.iter().enumerate() {
            let selection = if row == secondary.selected {
                RowSelection::Focused
            } else {
                RowSelection::None
            };
            let choice = Choice {
                item: secondary.item.clone(),
                action: *action,
            };
            items.push(
                ListRow::new(("palette-action", row))
                    .height(RowHeight::Palette)
                    .surface(Surface::Raised)
                    .label(*label)
                    .selection(selection)
                    .on_click(cx.listener(move |palette, _, _, cx| {
                        palette.select(row, cx);
                        cx.emit(PaletteEvent::Run(choice.clone()));
                    }))
                    .into_any_element(),
            );
        }
        items
    }

    /// The one row shown when nothing is listed.
    fn empty_row(&self, cx: &Context<'_, Self>) -> AnyElement {
        let query = self.query(cx).trim();
        let text = if query.is_empty() {
            match self.mode {
                Mode::Commands => "No commands".to_owned(),
                Mode::GoTo => {
                    "Type to find repositories, branches, tags, commits, files and pull requests"
                        .to_owned()
                }
            }
        } else if self.is_searching() {
            // The previous rows were replaced by nothing yet: keep the space, say nothing.
            String::new()
        } else {
            format!("No matches for \u{201c}{query}\u{201d}")
        };
        div()
            .flex()
            .items_center()
            .h(metrics::PALETTE_ROW_HEIGHT)
            // Row labels sit 12 px inside the list's 8 px inset.
            .px_3()
            .text_color(cx.theme().colors.text_tertiary)
            .child(text)
            .into_any_element()
    }
}

/// The input's placeholder in `mode`.
fn placeholder(mode: Mode) -> &'static str {
    match mode {
        Mode::Commands => "Search or run a command",
        Mode::GoTo => "Go to a repository, branch, commit, file or pull request",
    }
}

impl std::fmt::Debug for Palette {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Palette")
            .field("mode", &self.mode)
            .field("rows", &self.rows.len())
            .field("selected", &self.selected)
            .finish_non_exhaustive()
    }
}

impl Render for Palette {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let items = self.list_items(window, cx);
        let theme = cx.theme();
        let colors = theme.colors;
        div()
            .id("palette")
            .debug_selector(|| "palette".into())
            .key_context("Palette")
            .on_action(cx.listener(Self::on_select_next))
            .on_action(cx.listener(Self::on_select_previous))
            .on_action(cx.listener(Self::on_select_first))
            .on_action(cx.listener(Self::on_select_last))
            .on_action(cx.listener(Self::on_secondary_actions))
            .occlude()
            .on_mouse_down_out(cx.listener(|_, _, _, cx| cx.emit(PaletteEvent::Dismissed)))
            .flex()
            .flex_col()
            .w(metrics::PALETTE_WIDTH)
            .overflow_hidden()
            .rounded(metrics::RADIUS_DIALOG)
            // A raised fill and shadow lift it; no outline.
            .bg(colors.bg_raised)
            .shadow(Elevation::Level2.shadow(theme.appearance))
            .child(
                div()
                    .debug_selector(|| "palette-input".into())
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_2()
                    .h(metrics::PALETTE_INPUT_HEIGHT)
                    .px_4()
                    .border_b_1()
                    .border_color(colors.border_subtle)
                    .child(Icon::new(IconName::Search).size(metrics::ICON_MD))
                    .child(self.input.clone()),
            )
            .child(
                div()
                    .id("palette-results")
                    .flex()
                    .flex_col()
                    .p_2()
                    .max_h(metrics::PALETTE_MAX_LIST_HEIGHT)
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .children(items),
            )
    }
}

impl Focusable for Palette {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.read(cx).focus_handle(cx)
    }
}
