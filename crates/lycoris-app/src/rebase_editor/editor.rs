//! The rebase editor dialog: the plan as a list, oldest commit at the top (git's todo
//! order), with the resulting commits beside it.
//!
//! "Oldest first / Newest first" above the list turns both lists upside down, newest commit
//! at the top as in History; the choice lasts for the session. The plan keeps git's order
//! underneath, so only what the keys mean on screen follows the view: ↑ and ↓, Home and End,
//! Alt+↑ and Alt+↓ and "the next row" after a verb all go by what is drawn, and a squash or
//! fixup melds "into the commit below".
//!
//! The list owns the `RebaseEditor` key context: P, E, S, F and D set the selected row's verb
//! and select the next row, Alt+↑ and Alt+↓ move the row, Ctrl+Enter (or the dialog's Enter)
//! starts and Esc cancels. R makes the row a reword and moves focus to the message field below
//! the list, filled with the commit's full message; the field sits outside the list's context,
//! so typing there never changes a verb. A reword needs its message typed before moving on, so
//! R advances when the message is done instead: Esc in the field goes back to the list with the
//! next row selected, like the other verbs.
//!
//! Drag: the whole row is the handle. A drop between rows moves the commit, the same
//! edit as Alt+↑ and Alt+↓ (`super::drag`); a drop onto a row squashes the commit into it. The
//! drop line or hint is placed from row index × row height and the scroll offset,
//! the list scrolls when the pointer nears its top or bottom edge, and Esc cancels.
//!
//! Autosquash: when `rebase.autoSquash` arranged an `amend!` commit, its target carries the
//! combined message as a reword. That message only fits the group it was made for, so once the
//! group changes (a row moved in or out, a verb changed) and the message was not edited, the
//! reword goes back to a pick ("a stale reword is dropped"). The pick is held, not
//! final: when the group is whole again and the row is still that pick, the reword comes
//! back. So the plan depends on where the rows are, not on the way they got there, and a
//! drag and the same move made one row at a time with the keys reach the same plan.
//! Choosing any other verb for the row, or editing the message, ends it.

use bstr::ByteSlice as _;
use gpui::{
    App, AppContext as _, Context, DragMoveEvent, Entity, FocusHandle, Focusable, Global,
    InteractiveElement as _, IntoElement, ParentElement as _, Pixels, Render, ScrollHandle,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, div,
    prelude::FluentBuilder as _,
};
use lycoris_git::{Oid, TodoError, TodoItem, TodoList, Verb};
use lycoris_state::RepositoryModel;
use lycoris_theme::{ActiveTheme as _, Colors, Theme};
use lycoris_ui::{
    Button, Dialog, DialogWidth, KeyHint, LazyRow, ListRow, RowSelection, Segmented,
    StyledExt as _, Surface, TextArea, TextAreaEvent, dialog as dialog_actions, menu_actions,
};

use super::actions::{Cancel, Drop, Edit, Fixup, MoveDown, MoveUp, Pick, Reword, Squash, Start};
use super::drag::{DropEdit, drop_edit};
use super::preview::{ResultCommit, group_members, resulting_commits};
use crate::Shell;
use crate::drag::{self, DraggedRows, DropPlace, ListDrag, RowLayout};
use crate::keymap;
use crate::operations::{run_history_edit, todo_error_message};
use crate::shell::close_dialog;

/// How many characters of a commit id the rows show.
const SHORT_ID: usize = 7;

/// Whether the editor shows the newest commit at the top: the last choice of the session.
#[derive(Clone, Copy, Debug, Default)]
struct NewestFirst(bool);

impl Global for NewestFirst {}

/// A reword `rebase.autoSquash` made for an `amend!` commit, and the group it was made for.
#[derive(Clone, Debug)]
struct AutosquashReword {
    commit: Oid,
    message: String,
    group: Vec<Oid>,
    /// The group is broken and the row was turned into a pick for now (module docs).
    held: bool,
}

/// The rebase editor.
pub struct RebaseEditor {
    model: Entity<RepositoryModel>,
    branch: SharedString,
    plan: TodoList,
    /// Index into `plan.items`.
    selected: usize,
    list_focus: FocusHandle,
    message: Entity<TextArea>,
    /// The commit whose new message the field shows, while the selected row is a reword.
    editing: Option<Oid>,
    /// The commit whose message is being read for a reword, and the read.
    loading: Option<(Oid, Task<()>)>,
    /// Why the last message read failed.
    error: Option<SharedString>,
    autosquash_rewords: Vec<AutosquashReword>,
    /// The lists are drawn newest commit first (module docs).
    newest_first: bool,
    /// The plan list's scroll position (drop places and autoscroll read it).
    scroll: ScrollHandle,
    /// The drag over the list, while one is.
    drag: ListDrag,
    /// The plan item being dragged, while a drag is over the list.
    drag_from: Option<usize>,
    /// Counts plan changes, so a drag started before one is ignored.
    version: u64,
    _message_events: Subscription,
}

impl std::fmt::Debug for RebaseEditor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RebaseEditor")
            .field("branch", &self.branch)
            .field("plan", &self.plan)
            .field("selected", &self.selected)
            .field("newest_first", &self.newest_first)
            .finish_non_exhaustive()
    }
}

impl RebaseEditor {
    /// Opens the editor on `plan` (verbs already set are kept) for `model`'s current branch
    /// `branch`, first row selected. [`super::open`] reads the plan first; this is for callers
    /// that already hold one.
    pub fn open(
        model: Entity<RepositoryModel>,
        branch: SharedString,
        plan: TodoList,
        window: &mut Window,
        cx: &mut App,
    ) {
        let newest_first = cx.try_global::<NewestFirst>().is_some_and(|order| order.0);
        Shell::open_dialog(window, cx, move |window, cx| {
            let message = cx.new(|cx| {
                TextArea::new(cx)
                    .surface(Surface::Raised)
                    .placeholder("Commit message")
                    .rows(3, 8)
            });
            let subscription = cx.subscribe_in(&message, window, Self::on_message_event);
            let autosquash_rewords = plan
                .items
                .iter()
                .enumerate()
                .filter_map(|(index, item)| match &item.verb {
                    Verb::Reword(message) => Some(AutosquashReword {
                        commit: item.commit,
                        message: message.clone(),
                        group: group_members(&plan, index),
                        held: false,
                    }),
                    _ => None,
                })
                .collect();
            let mut editor = RebaseEditor {
                model,
                branch,
                plan,
                selected: 0,
                list_focus: cx.focus_handle(),
                message,
                editing: None,
                loading: None,
                error: None,
                autosquash_rewords,
                newest_first,
                scroll: ScrollHandle::new(),
                drag: ListDrag::default(),
                drag_from: None,
                version: 0,
                _message_events: subscription,
            };
            editor.scroll_to_selected();
            editor.sync_message(cx);
            editor
        });
    }

    /// The plan as edited so far.
    pub fn plan(&self) -> &TodoList {
        &self.plan
    }

    /// The selected row.
    pub fn selected(&self) -> usize {
        self.selected
    }

    /// Whether the plan can be carried out, and why not.
    pub fn validation(&self) -> Result<(), TodoError> {
        self.plan.validate()
    }

    /// The commits the plan produces.
    pub fn result(&self) -> Vec<ResultCommit> {
        resulting_commits(&self.plan)
    }

    /// Whether the lists show the newest commit at the top.
    pub fn newest_first(&self) -> bool {
        self.newest_first
    }

    /// Shows the newest commit at the top, or the oldest; remembered for the session. The
    /// plan and the selected commit stay as they are.
    pub fn set_newest_first(&mut self, newest_first: bool, cx: &mut Context<'_, Self>) {
        self.newest_first = newest_first;
        self.scroll_to_selected();
        cx.set_global(NewestFirst(newest_first));
        cx.notify();
    }

    /// `rows` rows down the screen as a step through the plan: the same, or the other way
    /// while the newest commit is at the top.
    fn on_screen(&self, rows: isize) -> isize {
        if self.newest_first { -rows } else { rows }
    }

    /// Selects the row `rows` rows down the screen (negative is up), stopping at the ends.
    fn select_on_screen(&mut self, rows: isize, cx: &mut Context<'_, Self>) {
        self.select(
            self.selected.saturating_add_signed(self.on_screen(rows)),
            cx,
        );
    }

    /// Selects the row drawn at the top (`top`) or at the bottom.
    fn select_end(&mut self, top: bool, cx: &mut Context<'_, Self>) {
        self.select(
            if top == self.newest_first {
                usize::MAX
            } else {
                0
            },
            cx,
        );
    }

    /// Whether a commit message is still being read for a reword.
    pub fn is_loading(&self) -> bool {
        self.loading.is_some()
    }

    /// The message field, shown while the selected row is a reword.
    pub fn message_field(&self) -> Option<&Entity<TextArea>> {
        self.editing.map(|_| &self.message)
    }

    /// Whether Start can run: the plan is valid and no message is being read.
    pub fn can_start(&self) -> bool {
        self.validation().is_ok() && self.loading.is_none()
    }

    /// Selects row `index` (clamped to the list) and scrolls the list to it.
    pub fn select(&mut self, index: usize, cx: &mut Context<'_, Self>) {
        self.selected = index.min(self.plan.items.len().saturating_sub(1));
        self.scroll_to_selected();
        self.sync_message(cx);
        cx.notify();
    }

    /// Scrolls the list to the selected row, wherever the order puts it.
    fn scroll_to_selected(&self) {
        let last = self.plan.items.len().saturating_sub(1);
        let row = if self.newest_first {
            last.saturating_sub(self.selected)
        } else {
            self.selected
        };
        self.scroll.scroll_to_item(row);
    }

    /// Gives the selected row `verb` and selects the next row. A reword's message is dropped,
    /// and so is a reword message still loading for the row, which would otherwise turn it
    /// back into a reword when it arrives.
    pub fn set_verb(&mut self, verb: Verb, cx: &mut Context<'_, Self>) {
        let Some(item) = self.plan.items.get_mut(self.selected) else {
            return;
        };
        if self
            .loading
            .as_ref()
            .is_some_and(|(commit, _)| *commit == item.commit)
        {
            self.loading = None;
        }
        item.verb = verb;
        self.after_change();
        self.select_on_screen(1, cx);
    }

    /// Makes the selected row a reword, its message field filled with the commit's message,
    /// and focuses the field. The message is read in the background the first time.
    pub fn reword(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(item) = self.plan.items.get(self.selected) else {
            return;
        };
        let commit = item.commit;
        if matches!(item.verb, Verb::Reword(_)) {
            self.sync_message(cx);
            self.message.focus_handle(cx).focus(window, cx);
            return;
        }
        let Some(repository) = self.model.read(cx).repository().cloned() else {
            return;
        };
        self.error = None;
        let read = cx.background_spawn(async move { repository.commit(commit) });
        let task = cx.spawn_in(window, async move |this, cx| {
            let detail = read.await;
            let _ = this.update_in(cx, |editor, window, cx| {
                editor.loading = None;
                match detail {
                    Ok(detail) => {
                        let message = detail.message.to_str_lossy().trim_end().to_owned();
                        editor.set_reword(commit, message, window, cx);
                    }
                    Err(error) => {
                        editor.error =
                            Some(format!("Can't read the commit message: {error}").into());
                    }
                }
                cx.notify();
            });
        });
        self.loading = Some((commit, task));
        cx.notify();
    }

    /// Leaves the message field for the list, selecting the next row: the end of R, which
    /// advances like the other verbs once the message is written.
    fn finish_reword(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.list_focus.focus(window, cx);
        self.select_on_screen(1, cx);
    }

    /// Moves the selected commit `delta` places in the plan (negative is towards the oldest),
    /// keeping it selected. Alt+↑ and Alt+↓ move it by what is drawn.
    pub fn move_selected(&mut self, delta: isize, cx: &mut Context<'_, Self>) {
        let to = self.selected.saturating_add_signed(delta);
        if to == self.selected || self.plan.move_item(self.selected, to).is_err() {
            return;
        }
        self.after_change();
        self.select(to, cx);
    }

    /// Closes the editor and carries out the plan, when it can start.
    pub fn start(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if !self.can_start() {
            return;
        }
        close_dialog(window, cx);
        run_history_edit(&self.model, self.plan.clone(), window, cx);
    }

    fn set_reword(
        &mut self,
        commit: Oid,
        message: String,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(item) = self
            .plan
            .items
            .iter_mut()
            .find(|item| item.commit == commit)
        else {
            return;
        };
        item.verb = Verb::Reword(message);
        self.after_change();
        self.sync_message(cx);
        if self.editing == Some(commit) {
            self.message.focus_handle(cx).focus(window, cx);
        }
    }

    /// Turns stale autosquash rewords into picks, and back once their group is whole again
    /// (module docs).
    fn after_change(&mut self) {
        self.version = self.version.wrapping_add(1);
        let plan = &mut self.plan;
        self.autosquash_rewords.retain_mut(|reword| {
            let Some(index) = plan
                .items
                .iter()
                .position(|item| item.commit == reword.commit)
            else {
                return false;
            };
            let whole = group_members(plan, index) == reword.group;
            let Some(item) = plan.items.get_mut(index) else {
                return false;
            };
            if reword.held {
                if item.verb != Verb::Pick {
                    // Another verb was chosen: the user owns it now.
                    return false;
                }
                if whole {
                    item.verb = Verb::Reword(reword.message.clone());
                    reword.held = false;
                }
                return true;
            }
            if !matches!(&item.verb, Verb::Reword(message) if *message == reword.message) {
                // Edited or no longer a reword: the user owns it now.
                return false;
            }
            if !whole {
                item.verb = Verb::Pick;
                reword.held = true;
            }
            true
        });
    }

    /// Shows the selected row's new message in the field when it is a reword.
    fn sync_message(&mut self, cx: &mut Context<'_, Self>) {
        let reword = self
            .plan
            .items
            .get(self.selected)
            .and_then(|item| match &item.verb {
                Verb::Reword(message) => Some((item.commit, message.clone())),
                _ => None,
            });
        match reword {
            Some((commit, message)) => {
                if self.editing != Some(commit) {
                    self.message
                        .update(cx, |field, cx| field.set_text(&message, cx));
                    self.editing = Some(commit);
                }
            }
            None => self.editing = None,
        }
    }

    fn on_message_event(
        &mut self,
        field: &Entity<TextArea>,
        event: &TextAreaEvent,
        _: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        // Esc and Ctrl+Enter reach the dialog's bindings; see `render`.
        if *event != TextAreaEvent::Changed {
            return;
        }
        let Some(commit) = self.editing else {
            return;
        };
        let text = field.read(cx).text().to_owned();
        if let Some(item) = self
            .plan
            .items
            .iter_mut()
            .find(|item| item.commit == commit)
        {
            item.verb = Verb::Reword(text);
            self.after_change();
            cx.notify();
        }
    }

    /// The commit at `index`, to be dragged elsewhere.
    fn drag_row(
        &self,
        index: usize,
        list_focused: bool,
        cx: &mut Context<'_, Self>,
    ) -> Option<impl IntoElement + use<>> {
        let item = self.plan.items.get(index)?;
        let colors = cx.theme().colors;
        let dragged = DraggedRows {
            source: cx.entity_id(),
            rows: index..index + 1,
            generation: self.version,
            label: item.summary.to_str_lossy().into_owned().into(),
        };
        let row = div()
            .id(("rebase-drag-row", index))
            .debug_selector(move || format!("rebase-row-{index}"))
            .on_drag(dragged, DraggedRows::ghost)
            .child(self.row(index, item, list_focused, &colors, cx));
        Some(row)
    }

    fn row(
        &self,
        index: usize,
        item: &TodoItem,
        list_focused: bool,
        colors: &Colors,
        cx: &mut Context<'_, Self>,
    ) -> ListRow {
        let theme = cx.theme();
        let code = theme.typography.code_sm();
        let code_family = theme.typography.code_family.clone();
        // Verbs stay neutral: a changed verb is simply louder than "pick". Only "drop" takes
        // a colour, because it removes a commit (the word says it too).
        let (verb, verb_color) = match &item.verb {
            Verb::Pick => ("pick", colors.text_tertiary),
            Verb::Reword(_) => ("reword", colors.text_primary),
            Verb::Edit => ("edit", colors.text_primary),
            Verb::Squash => ("squash", colors.text_primary),
            Verb::Fixup => ("fixup", colors.text_primary),
            Verb::Drop => ("drop", colors.danger),
        };
        let summary = match &item.verb {
            Verb::Reword(message) => message.lines().next().unwrap_or_default().to_owned(),
            _ => item.summary.to_str_lossy().into_owned(),
        };
        let loading = self
            .loading
            .as_ref()
            .is_some_and(|(commit, _)| *commit == item.commit);
        let selection = match (index == self.selected, list_focused) {
            (false, _) => RowSelection::None,
            (true, true) => RowSelection::Focused,
            (true, false) => RowSelection::Unfocused,
        };
        let row = ListRow::new(("rebase-row", index))
            .surface(Surface::Raised)
            .leading(
                div()
                    .w_16()
                    .flex_none()
                    .font_family(code_family.clone())
                    .type_style(code)
                    .text_color(verb_color)
                    .child(verb),
            )
            .label(summary)
            .trailing(
                div()
                    .font_family(code_family)
                    .type_style(code)
                    .text_color(colors.text_tertiary)
                    .child(item.commit.short(SHORT_ID)),
            )
            .selection(selection)
            .on_click(cx.listener(move |editor, _, window, cx| {
                editor.select(index, cx);
                editor.list_focus.focus(window, cx);
            }));
        if loading {
            row.secondary("reading message…")
        } else if item.verb.melds() && self.newest_first {
            row.secondary("into the commit below")
        } else if item.verb.melds() {
            row.secondary("into the commit above")
        } else {
            row
        }
    }

    /// A key hint for `action` as the active keymap binds it in the list, if it is bound.
    fn hint(
        &self,
        action: &dyn gpui::Action,
        label: &'static str,
        window: &Window,
        cx: &App,
    ) -> Option<KeyHint> {
        let binding = keymap::shown_binding(action, Some(&self.list_focus), window, cx)?;
        Some(KeyHint::with_keycaps(keymap::keycaps(&binding), label))
    }
}

/// Drag (module docs).
impl RebaseEditor {
    /// Where a drag would drop, in screen rows, while one is over the list (tests): the row
    /// and whether it is onto the row (else the line above it).
    pub fn drop_target(&self) -> Option<(usize, bool)> {
        self.drag.place().map(|place| match place {
            DropPlace::Before(row) => (row, false),
            DropPlace::Onto(row) => (row, true),
        })
    }

    /// Whether the drag's autoscroll timer runs (tests).
    pub fn is_drag_autoscrolling(&self) -> bool {
        self.drag.is_autoscrolling()
    }

    /// How far the plan list is scrolled from its top (tests).
    pub fn list_scroll_top(&self) -> Pixels {
        -self.scroll.offset().y
    }

    /// The rows as the drop places see them: one list row of the density in force each,
    /// from the list's top.
    fn row_layout(&self, cx: &App) -> RowLayout {
        RowLayout {
            row_height: cx.theme().list_row_height(),
            rows: self.plan.items.len(),
            inset_top: Pixels::ZERO,
            scroll_top: -self.scroll.offset().y,
            onto: true,
        }
    }

    fn on_drag_move(
        &mut self,
        event: &DragMoveEvent<DraggedRows>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let dragged = event.drag(cx);
        if dragged.source != cx.entity_id() || dragged.generation != self.version {
            return;
        }
        let from = dragged.rows.start;
        if self.drag_from.is_none() {
            drag::show_grabbing(window, cx);
            // Esc reaches the list only while it has focus.
            if !self.list_focus.is_focused(window) {
                self.list_focus.focus(window, cx);
            }
            self.drag_from = Some(from);
            cx.notify();
        }
        if self
            .drag
            .track(event.event.position, event.bounds, self.row_layout(cx))
        {
            cx.notify();
        }
        if self.drag.wants_autoscroll() {
            let task = drag::autoscroll(cx, Self::autoscroll_tick);
            self.drag.set_autoscroll(task);
        }
    }

    /// One autoscroll step: scrolls by the drag's step and places the drop again under the
    /// still pointer. Returns whether to go on.
    fn autoscroll_tick(&mut self, cx: &mut Context<'_, Self>) -> bool {
        let step = self.drag.step();
        if step == Pixels::ZERO || self.drag_from.is_none() || !cx.has_active_drag() {
            self.drag.autoscroll_finished();
            return false;
        }
        let offset = self.scroll.offset();
        let lowest = -self.scroll.max_offset().y;
        self.scroll.set_offset(gpui::point(
            offset.x,
            (offset.y - step).clamp(lowest.min(Pixels::ZERO), Pixels::ZERO),
        ));
        self.drag.place_again(self.row_layout(cx));
        cx.notify();
        true
    }

    fn on_drop(&mut self, dragged: &DraggedRows, _: &mut Window, cx: &mut Context<'_, Self>) {
        let place = self.drag.place();
        self.end_drag();
        cx.notify();
        if dragged.source != cx.entity_id() || dragged.generation != self.version {
            return;
        }
        let from = dragged.rows.start;
        let Some(edit) = place
            .and_then(|place| drop_edit(self.plan.items.len(), self.newest_first, from, place))
        else {
            return;
        };
        if let Ok(at) = super::drag::apply(&mut self.plan, from, edit) {
            self.after_change();
            self.select(at, cx);
        }
    }

    /// Forgets the drag: no place, no timer.
    fn end_drag(&mut self) {
        self.drag.end();
        self.drag_from = None;
    }

    /// The drop line, or the squash hint, for the drag's place.
    fn render_drop_indicator(&self, cx: &App) -> Vec<gpui::AnyElement> {
        let (Some(from), Some(place)) = (self.drag_from, self.drag.place()) else {
            return Vec::new();
        };
        let Some(edit) = drop_edit(self.plan.items.len(), self.newest_first, from, place) else {
            return Vec::new();
        };
        #[expect(
            clippy::cast_precision_loss,
            reason = "a plan has far fewer rows than f32 counts exactly"
        )]
        let top = cx.theme().list_row_height() * place.row() as f32 + self.scroll.offset().y;
        match edit {
            DropEdit::Move { .. } => vec![drag::drop_line(top, Pixels::ZERO, false, cx)],
            DropEdit::Meld { into } => {
                let summary = self
                    .plan
                    .items
                    .get(into)
                    .map_or_default(|item| item.summary.to_str_lossy().into_owned());
                let hint = format!("Squash into \u{201c}{summary}\u{201d}");
                vec![drag::drop_hint(top, Pixels::ZERO, hint.into(), false, cx)]
            }
        }
    }
}

/// The row of the preview for `commit`, the commit at `index` once the plan is carried out.
fn result_row(index: usize, commit: ResultCommit, theme: &Theme) -> ListRow {
    let notes = [
        (commit.melded > 0).then(|| {
            if commit.melded == 1 {
                "+1 commit".to_owned()
            } else {
                format!("+{} commits", commit.melded)
            }
        }),
        commit.stops.then(|| "stops to amend".to_owned()),
    ];
    let notes: Vec<String> = notes.into_iter().flatten().collect();
    let row = ListRow::new(("rebase-result", index))
        .surface(Surface::Raised)
        .icon(lycoris_assets::IconName::GitCommit)
        .label(commit.summary);
    if notes.is_empty() {
        return row;
    }
    // Trailing, so a long subject truncates instead of the note: the note is what the preview
    // is for.
    row.trailing(
        div()
            .debug_selector(move || format!("rebase-result-note-{index}"))
            .type_style(theme.typography.sm())
            .text_color(theme.colors.text_tertiary)
            .child(notes.join(", ")),
    )
}

impl Focusable for RebaseEditor {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.list_focus.clone()
    }
}

impl Render for RebaseEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let list_focused = self.list_focus.contains_focused(window, cx);
        // A drag released outside the list ends without a drop.
        if self.drag_from.is_some() && !cx.has_active_drag() {
            self.end_drag();
        }
        let dragging = self.drag_from.is_some();
        let indicator = self.render_drop_indicator(cx);
        let row_height = theme.list_row_height();
        let mut rows: Vec<_> = (0..self.plan.items.len())
            .map(|index| {
                let editor = cx.entity();
                LazyRow::new(row_height, move |_, cx| {
                    editor.update(cx, |editor, cx| editor.drag_row(index, list_focused, cx))
                })
            })
            .collect();
        let newest_first = self.newest_first;
        if newest_first {
            rows.reverse();
        }
        let result = self.result();
        let (status, status_color) = match (&self.error, self.validation()) {
            (Some(error), _) => (error.to_string(), colors.danger),
            (None, Err(error)) => (todo_error_message(&error), colors.danger),
            (None, Ok(())) => (
                becomes(self.plan.items.len(), result.len()),
                colors.text_tertiary,
            ),
        };
        let hints: Vec<KeyHint> = [
            (&Pick as &dyn gpui::Action, "Pick"),
            (&Reword, "Reword"),
            (&Edit, "Edit"),
            (&Squash, "Squash"),
            (&Fixup, "Fixup"),
            (&Drop, "Drop"),
            (&MoveUp, "Move up"),
            (&MoveDown, "Move down"),
        ]
        .into_iter()
        .filter_map(|(action, label)| self.hint(action, label, window, cx))
        .collect();
        let mut preview_rows: Vec<_> = result
            .into_iter()
            .enumerate()
            .map(|(index, commit)| {
                LazyRow::new(row_height, move |_, cx| {
                    Some(result_row(index, commit, cx.theme()))
                })
            })
            .collect();
        if newest_first {
            preview_rows.reverse();
        }
        let order = cx.entity().downgrade();
        let can_start = self.can_start();
        let start = cx.entity().downgrade();
        let editing = self.editing.is_some();
        Dialog::new("rebase-editor", format!("Edit history of {}", self.branch))
            .width(DialogWidth::Lg)
            .on_confirm(move |window, cx| {
                start.update(cx, |editor, cx| editor.start(window, cx)).ok();
            })
            .on_cancel(close_dialog)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .min_w_0()
                            .type_style(typography.sm())
                            .text_color(colors.text_secondary)
                            .child(if newest_first {
                                "Newest commit first: the commits are applied from the bottom up."
                            } else {
                                "Oldest commit first: the commits are applied from the top down."
                            }),
                    )
                    .child(
                        div().debug_selector(|| "rebase-order".into()).child(
                            Segmented::new("rebase-order")
                                .surface(Surface::Raised)
                                .segment("Oldest first")
                                .segment("Newest first")
                                .selected(usize::from(newest_first))
                                .on_select(move |index, _, cx| {
                                    order
                                        .update(cx, |editor, cx| {
                                            editor.set_newest_first(index == 1, cx);
                                        })
                                        .ok();
                                }),
                        ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .gap_3()
                    .child(
                        // `Menu` gives the list ↑/↓, Home/End and Enter; the list's own
                        // context is deeper, so its Esc wins.
                        div()
                            .key_context("Menu")
                            .relative()
                            .flex_1()
                            .min_w_0()
                            .on_action(cx.listener(
                                |editor, _: &menu_actions::SelectNext, _, cx| {
                                    editor.select_on_screen(1, cx);
                                },
                            ))
                            .on_action(cx.listener(
                                |editor, _: &menu_actions::SelectPrevious, _, cx| {
                                    editor.select_on_screen(-1, cx);
                                },
                            ))
                            .on_action(cx.listener(
                                |editor, _: &menu_actions::SelectFirst, _, cx| {
                                    editor.select_end(true, cx);
                                },
                            ))
                            .on_action(cx.listener(
                                |editor, _: &menu_actions::SelectLast, _, cx| {
                                    editor.select_end(false, cx);
                                },
                            ))
                            .on_action(cx.listener(
                                |editor, _: &menu_actions::Confirm, window, cx| {
                                    editor.start(window, cx);
                                },
                            ))
                            .on_action(cx.listener(|_, _: &menu_actions::Cancel, window, cx| {
                                close_dialog(window, cx);
                            }))
                            .child(
                                div()
                                    .id("rebase-list")
                                    .key_context(drag::key_context("RebaseEditor", dragging))
                                    .track_focus(&self.list_focus)
                                    .track_scroll(&self.scroll)
                                    .debug_selector(|| "rebase-list".into())
                                    .on_drag_move(cx.listener(Self::on_drag_move))
                                    .on_drop(cx.listener(Self::on_drop))
                                    .on_action(cx.listener(
                                        |editor, _: &drag::Cancel, window, cx| {
                                            editor.drag.cancel(window, cx);
                                            editor.end_drag();
                                            cx.notify();
                                        },
                                    ))
                                    .on_action(cx.listener(|editor, _: &Pick, _, cx| {
                                        editor.set_verb(Verb::Pick, cx);
                                    }))
                                    .on_action(cx.listener(|editor, _: &Reword, window, cx| {
                                        editor.reword(window, cx);
                                    }))
                                    .on_action(cx.listener(|editor, _: &Edit, _, cx| {
                                        editor.set_verb(Verb::Edit, cx);
                                    }))
                                    .on_action(cx.listener(|editor, _: &Squash, _, cx| {
                                        editor.set_verb(Verb::Squash, cx);
                                    }))
                                    .on_action(cx.listener(|editor, _: &Fixup, _, cx| {
                                        editor.set_verb(Verb::Fixup, cx);
                                    }))
                                    .on_action(cx.listener(|editor, _: &Drop, _, cx| {
                                        editor.set_verb(Verb::Drop, cx);
                                    }))
                                    .on_action(cx.listener(|editor, _: &MoveUp, _, cx| {
                                        editor.move_selected(editor.on_screen(-1), cx);
                                    }))
                                    .on_action(cx.listener(|editor, _: &MoveDown, _, cx| {
                                        editor.move_selected(editor.on_screen(1), cx);
                                    }))
                                    .on_action(cx.listener(|editor, _: &Start, window, cx| {
                                        editor.start(window, cx);
                                    }))
                                    .on_action(cx.listener(|_, _: &Cancel, window, cx| {
                                        close_dialog(window, cx);
                                    }))
                                    .max_h_96()
                                    .overflow_y_scroll()
                                    .flex()
                                    .flex_col()
                                    .children(rows),
                            )
                            .children(indicator),
                    )
                    .child(
                        div()
                            .id("rebase-result")
                            .debug_selector(|| "rebase-result".into())
                            .w_1_3()
                            .flex_none()
                            .max_h_96()
                            .overflow_y_scroll()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .type_style(typography.sm_medium())
                                    .text_color(colors.text_secondary)
                                    .child("Result"),
                            )
                            .children(preview_rows),
                    ),
            )
            .when(editing, |dialog| {
                // Outside the list's key context, so letters type; Esc returns to the list
                // (on the next row) instead of closing the dialog.
                dialog.child(
                    div()
                        .debug_selector(|| "rebase-message".into())
                        .on_action(
                            cx.listener(|editor, _: &dialog_actions::Cancel, window, cx| {
                                editor.finish_reword(window, cx);
                            }),
                        )
                        .child(self.message.clone()),
                )
            })
            .child(
                div()
                    .debug_selector(|| "rebase-status".into())
                    .type_style(typography.sm())
                    .text_color(status_color)
                    .child(status),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_x_3()
                    .gap_y_1()
                    .type_style(typography.xs())
                    .text_color(colors.text_tertiary)
                    .children(hints),
            )
            .footer(
                Button::new("rebase-cancel", "Cancel")
                    .ghost()
                    .on_click(|_, window, cx| {
                        close_dialog(window, cx);
                    }),
            )
            .footer(
                Button::new("rebase-start", "Edit history")
                    .primary()
                    .disabled(!can_start)
                    .on_click(cx.listener(|editor, _, window, cx| editor.start(window, cx))),
            )
    }
}

/// What the plan does to the number of commits: "5 commits become 3", or "5 commits" when
/// it stays the same.
fn becomes(before: usize, after: usize) -> String {
    let commits = |count: usize| {
        if count == 1 {
            "1 commit".to_owned()
        } else {
            format!("{count} commits")
        }
    };
    if before == after {
        commits(before)
    } else {
        format!("{} become {after}", commits(before))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_status_line_counts_the_commits_before_and_after() {
        assert_eq!(becomes(3, 3), "3 commits");
        assert_eq!(becomes(1, 1), "1 commit");
        assert_eq!(becomes(5, 2), "5 commits become 2");
    }
}
