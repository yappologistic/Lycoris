//! The filterable branch list the integration dialogs pick from: "Merge into current" and
//! "Rebase current branch onto…".
//!
//! A search field over the [`candidates`] (local branches other than the current one, most
//! recently committed first, then remote-tracking ones), fuzzy-filtered as the user types
//! with the selection kept by name, ↑/↓ to move (the `Menu` key context). The picker emits
//! [`PickerEvent::Selected`] whenever the selected branch changes, so the dialog can read its
//! preview. Enter and Esc pass through to the enclosing [`lycoris_ui::Dialog`], whose confirm
//! and cancel handlers act on [`BranchPicker::selection`].

use std::cell::Cell;
use std::ops::Range;

use bstr::{BString, ByteSlice as _};
use gpui::{
    App, AppContext as _, Context, ElementId, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement as _, Pixels, Render, ScrollStrategy,
    SharedString, Styled as _, Subscription, UniformListScrollHandle, Window, div,
    prelude::FluentBuilder as _, uniform_list,
};
use lycoris_git::{BranchKind, Oid};
use lycoris_theme::{ActiveTheme as _, Theme};
use lycoris_ui::{ListRow, RowSelection, Surface, TextInput, TextInputEvent, menu_actions};

use crate::fuzzy;

/// A branch the picker offers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    /// The short name, as shown: `main`, `origin/main`.
    pub name: SharedString,
    /// The full ref name, which is what git gets: a tag may share the short one.
    pub full_name: BString,
    /// Its commit.
    pub oid: Oid,
    /// Whether it is a remote-tracking branch.
    pub remote: bool,
}

/// The branches to offer: local ones other than `HEAD`'s, most recently committed first, then
/// remote-tracking ones by name (without the `<remote>/HEAD` aliases).
pub fn candidates(branches: &[lycoris_git::Branch]) -> Vec<Candidate> {
    let mut local: Vec<&lycoris_git::Branch> = branches
        .iter()
        .filter(|branch| branch.kind == BranchKind::Local && !branch.is_head)
        .collect();
    local.sort_by(|a, b| {
        b.last_commit_time
            .cmp(&a.last_commit_time)
            .then(a.name.cmp(&b.name))
    });
    let mut remote: Vec<&lycoris_git::Branch> = branches
        .iter()
        .filter(|branch| branch.kind == BranchKind::Remote && !branch.name.ends_with(b"/HEAD"))
        .collect();
    remote.sort_by(|a, b| a.name.cmp(&b.name));
    local
        .into_iter()
        .chain(remote)
        .map(|branch| Candidate {
            name: branch.name.to_str_lossy().into_owned().into(),
            full_name: branch.full_name.clone(),
            oid: branch.oid,
            remote: branch.kind == BranchKind::Remote,
        })
        .collect()
}

/// The indices of `candidates` matching `query`, best first; all of them, in order, for an
/// empty query.
fn filter(candidates: &[Candidate], query: &str) -> Vec<usize> {
    let pattern = fuzzy::Pattern::new(query);
    if pattern.is_empty() {
        return (0..candidates.len()).collect();
    }
    let mut scored: Vec<(usize, u32)> = candidates
        .iter()
        .enumerate()
        .filter_map(|(index, candidate)| pattern.score(&candidate.name).map(|score| (index, score)))
        .collect();
    scored.sort_by(|(a, a_score), (b, b_score)| b_score.cmp(a_score).then(a.cmp(b)));
    scored.into_iter().map(|(index, _)| index).collect()
}

/// What the picker tells its dialog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PickerEvent {
    /// The selected branch changed (to none when nothing matches the filter).
    Selected,
}

/// The picker. Create it inside the dialog's builder so its field takes the focus.
pub struct BranchPicker {
    /// The prefix of the rows' element ids (`merge-branch` → `merge-branch-0`, ...).
    id: &'static str,
    filter: Entity<TextInput>,
    candidates: Vec<Candidate>,
    /// Indices into `candidates` that match the filter, in list order.
    shown: Vec<usize>,
    /// Index into `shown`.
    selected: Option<usize>,
    scroll: UniformListScrollHandle,
    /// Rows drawn across frames, for virtualization speed guards.
    rows_drawn: Cell<usize>,
    /// The first and past-the-end row of the last range drawn.
    last_drawn: Cell<(usize, usize)>,
    _filter_events: Subscription,
}

impl EventEmitter<PickerEvent> for BranchPicker {}

impl std::fmt::Debug for BranchPicker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BranchPicker")
            .field("id", &self.id)
            .field("candidates", &self.candidates.len())
            .field("selected", &self.selected)
            .finish_non_exhaustive()
    }
}

impl BranchPicker {
    /// A picker over `candidates` with candidate `preselected` selected (nothing until the
    /// user types or moves when `None`), its filter focused. `id` prefixes the rows' element
    /// ids.
    pub fn new(
        id: &'static str,
        candidates: Vec<Candidate>,
        preselected: Option<usize>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let filter = cx.new(|cx| {
            TextInput::new(window, cx)
                .surface(Surface::Raised)
                .search()
                .placeholder("Filter branches")
        });
        filter.focus_handle(cx).focus(window, cx);
        let subscription = cx.subscribe(&filter, |this, _, event: &TextInputEvent, cx| {
            if *event == TextInputEvent::Changed {
                this.refilter(cx);
            }
        });
        let shown: Vec<usize> = (0..candidates.len()).collect();
        let selected = preselected.filter(|index| *index < shown.len());
        let scroll = UniformListScrollHandle::new();
        // A preselected row far down opens on screen (applied at the first layout).
        if let Some(row) = selected {
            scroll.scroll_to_item(row, ScrollStrategy::Nearest);
        }
        BranchPicker {
            id,
            filter,
            candidates,
            shown,
            selected,
            scroll,
            rows_drawn: Cell::new(0),
            last_drawn: Cell::new((0, 0)),
            _filter_events: subscription,
        }
    }

    /// How many rows this picker has rendered so far (virtualization guard).
    pub fn rows_drawn(&self) -> usize {
        self.rows_drawn.get()
    }

    /// The rows of the shown list drawn last, the ones on screen once a frame is painted.
    pub fn drawn_rows(&self) -> Range<usize> {
        let (start, end) = self.last_drawn.get();
        start..end
    }

    /// Whether there is any branch to pick, filter aside.
    pub fn is_empty(&self) -> bool {
        self.candidates.is_empty()
    }

    /// The branches listed, in order.
    pub fn shown(&self) -> impl Iterator<Item = &Candidate> {
        self.shown
            .iter()
            .filter_map(|&index| self.candidates.get(index))
    }

    /// The selected branch.
    pub fn selection(&self) -> Option<&Candidate> {
        self.selected
            .and_then(|row| self.shown.get(row))
            .and_then(|&index| self.candidates.get(index))
    }

    fn refilter(&mut self, cx: &mut Context<'_, Self>) {
        let query = self.filter.read(cx).text().to_owned();
        let previous = self.selection().map(|candidate| candidate.name.clone());
        self.shown = filter(&self.candidates, &query);
        let keep =
            previous.and_then(|name| self.shown().position(|candidate| candidate.name == name));
        let first = (!self.shown.is_empty()).then_some(0);
        self.select(keep.or(first), cx);
    }

    /// Selects row `row` of the shown list and scrolls it into view: after a move, and after
    /// the filter changed, where the row kept by name may be anywhere in the new list.
    fn select(&mut self, row: Option<usize>, cx: &mut Context<'_, Self>) {
        let before = self.selection().map(|candidate| candidate.name.clone());
        if let Some(row) = row {
            self.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
        }
        self.selected = row;
        if self.selection().map(|candidate| &candidate.name) != before.as_ref() {
            cx.emit(PickerEvent::Selected);
        }
        cx.notify();
    }

    fn move_selection(&mut self, delta: isize, cx: &mut Context<'_, Self>) {
        if self.shown.is_empty() {
            return;
        }
        let last = self.shown.len() - 1;
        let row = match self.selected {
            None => 0,
            Some(row) => row.saturating_add_signed(delta).min(last),
        };
        self.select(Some(row), cx);
    }
}

/// The tallest a picker's list grows before it scrolls, in rem: 16, the `max_h_64` the list
/// had before it was virtualized (256 px at the default rem).
const LIST_MAX_REMS: f32 = 16.;

/// The height of a picker list of `count` rows: every row, up to [`LIST_MAX_REMS`]. A
/// virtualized list needs a definite height, so it cannot size to its content.
pub(crate) fn list_height(count: usize, window: &Window, theme: &Theme) -> Pixels {
    (theme.list_row_height() * u16::try_from(count).map_or(f32::MAX, f32::from))
        .min(window.rem_size() * LIST_MAX_REMS)
}

impl Focusable for BranchPicker {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.filter.focus_handle(cx)
    }
}

impl Render for BranchPicker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let count = self.shown.len();
        let list_id = SharedString::from(format!("{}-list", self.id));
        let picker = cx.entity();
        let height = list_height(count, window, cx.theme());
        let list = uniform_list(list_id, count, move |range, _, cx| {
            picker.update(cx, |picker, cx| {
                picker.rows_drawn.set(picker.rows_drawn.get() + range.len());
                picker.last_drawn.set((range.start, range.end));
                range
                    .filter_map(|row| {
                        let index = *picker.shown.get(row)?;
                        let candidate = picker.candidates.get(index)?;
                        let row_view =
                            ListRow::new(ElementId::NamedInteger(picker.id.into(), row as u64))
                                .surface(Surface::Raised)
                                .icon(lycoris_assets::IconName::GitBranch)
                                .label(candidate.name.clone())
                                .when(candidate.remote, |row_view| row_view.secondary("remote"))
                                .selection(if picker.selected == Some(row) {
                                    RowSelection::Focused
                                } else {
                                    RowSelection::None
                                })
                                .on_click(cx.listener(move |picker, _, _, cx| {
                                    picker.select(Some(row), cx);
                                }));
                        Some(row_view)
                    })
                    .collect::<Vec<_>>()
            })
        })
        .track_scroll(&self.scroll)
        .h(height);
        // Only ↑/↓ are handled here: Enter and Esc reach the dialog.
        div()
            .key_context("Menu")
            .debug_selector(|| format!("{}-picker", self.id))
            .on_action(cx.listener(|picker, _: &menu_actions::SelectNext, _, cx| {
                picker.move_selection(1, cx);
            }))
            .on_action(
                cx.listener(|picker, _: &menu_actions::SelectPrevious, _, cx| {
                    picker.move_selection(-1, cx);
                }),
            )
            .flex()
            .flex_col()
            .gap_2()
            .child(self.filter.clone())
            .child(list)
    }
}
