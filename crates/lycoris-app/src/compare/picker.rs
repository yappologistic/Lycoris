//! [`ComparePicker`]: the dialog that asks what to compare the current branch with.
//!
//! A search field over the local branches other than the current one (most recently
//! committed first), the remote-tracking branches and the tags, fuzzy-filtered as the user
//! types with the selection kept by name. Text that could be a commit id (four or more hex
//! digits) adds a last row for that commit, so an id pasted into the field compares with it.
//! ↑ and ↓ move (the `Menu` key context), Enter compares, Esc closes.

use std::cell::Cell;
use std::ops::Range;

use bstr::ByteSlice as _;
use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, ScrollStrategy, SharedString, Styled as _,
    Subscription, UniformListScrollHandle, Window, div, prelude::FluentBuilder as _, uniform_list,
};
use lycoris_assets::IconName;
use lycoris_git::Oid;
use lycoris_state::{RepoSnapshot, RepositoryModel};
use lycoris_theme::ActiveTheme as _;
use lycoris_ui::{
    Button, Dialog, DialogWidth, ListRow, RowSelection, StyledExt as _, Surface, TextInput,
    TextInputEvent, menu_actions,
};

use super::Target;
use crate::Shell;
use crate::fuzzy;
use crate::operations::{candidates, list_height};
use crate::shell::close_dialog;

/// The fewest hex digits the field reads as a commit id.
const MIN_ID_DIGITS: usize = 4;

/// What a row of the picker names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    /// A local branch.
    Branch,
    /// A remote-tracking branch.
    Remote,
    /// A tag.
    Tag,
    /// A commit, by the id typed.
    Commit,
}

/// Something to compare with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Choice {
    /// The name git resolves: `main`, `origin/main`, `v1.0`, an id.
    pub(super) name: SharedString,
    /// Its commit; `None` for a typed id, which is resolved when the comparison opens.
    pub(super) oid: Option<Oid>,
    pub(super) kind: Kind,
}

/// The branches and tags of `snapshot` to offer: branches as the merge dialog orders them,
/// then tags by name.
pub(super) fn choices(snapshot: &RepoSnapshot) -> Vec<Choice> {
    let branches = candidates(&snapshot.branches)
        .into_iter()
        .map(|candidate| Choice {
            name: candidate.name,
            oid: Some(candidate.oid),
            kind: if candidate.remote {
                Kind::Remote
            } else {
                Kind::Branch
            },
        });
    let tags = snapshot.tags.iter().map(|tag| Choice {
        name: tag.name.to_str_lossy().into_owned().into(),
        oid: Some(tag.target),
        kind: Kind::Tag,
    });
    branches.chain(tags).collect()
}

/// `text` as the commit id it could be: four to forty hex digits.
fn typed_id(text: &str) -> Option<&str> {
    let text = text.trim();
    ((MIN_ID_DIGITS..=40).contains(&text.len())
        && text.bytes().all(|byte| byte.is_ascii_hexdigit()))
    .then_some(text)
}

/// One row in [`ComparePicker::shown`]: either an index into `choices` (zero clones on
/// filter/open) or a typed commit id that matched no existing choice.
#[derive(Clone, Debug, PartialEq, Eq)]
enum ShownChoice {
    Indexed(usize),
    TypedCommit(SharedString),
}

/// The rows for `query`: indices into `choices`, best first (all of them, in order, for an
/// empty query), then the commit the query could name.
fn filter_indices(choices: &[Choice], query: &str) -> Vec<ShownChoice> {
    let pattern = fuzzy::Pattern::new(query);
    let mut shown: Vec<ShownChoice> = if pattern.is_empty() {
        (0..choices.len()).map(ShownChoice::Indexed).collect()
    } else {
        let mut scored: Vec<(usize, u32)> = choices
            .iter()
            .enumerate()
            .filter_map(|(index, choice)| pattern.score(&choice.name).map(|score| (index, score)))
            .collect();
        scored.sort_by(|(a, a_score), (b, b_score)| b_score.cmp(a_score).then(a.cmp(b)));
        scored
            .into_iter()
            .map(|(index, _)| ShownChoice::Indexed(index))
            .collect()
    };
    if let Some(id) = typed_id(query)
        && !shown.iter().any(|entry| match entry {
            ShownChoice::Indexed(index) => {
                choices.get(*index).is_some_and(|c| c.name.as_ref() == id)
            }
            ShownChoice::TypedCommit(name) => name.as_ref() == id,
        })
    {
        shown.push(ShownChoice::TypedCommit(id.to_owned().into()));
    }
    shown
}

/// Materialises `shown` entries into [`Choice`] values (used by tests).
#[cfg(test)]
fn filter(choices: &[Choice], query: &str) -> Vec<Choice> {
    filter_indices(choices, query)
        .into_iter()
        .filter_map(|entry| match entry {
            ShownChoice::Indexed(index) => choices.get(index).cloned(),
            ShownChoice::TypedCommit(name) => Some(Choice {
                name,
                oid: None,
                kind: Kind::Commit,
            }),
        })
        .collect()
}

/// The picker dialog (module docs).
pub struct ComparePicker {
    model: Entity<RepositoryModel>,
    /// The current branch, or the short id of a detached `HEAD`.
    current: SharedString,
    filter: Entity<TextInput>,
    choices: Vec<Choice>,
    shown: Vec<ShownChoice>,
    selected: Option<usize>,
    scroll: UniformListScrollHandle,
    /// Rows drawn across frames, for virtualization speed guards.
    rows_drawn: Cell<usize>,
    /// The first and past-the-end row of the last range drawn.
    last_drawn: Cell<(usize, usize)>,
    _filter_events: Subscription,
}

impl std::fmt::Debug for ComparePicker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ComparePicker")
            .field("current", &self.current)
            .field("choices", &self.choices.len())
            .field("selected", &self.selected)
            .finish_non_exhaustive()
    }
}

impl ComparePicker {
    /// Opens the picker over `model`'s repository.
    pub(super) fn open(
        model: Entity<RepositoryModel>,
        current: SharedString,
        choices: Vec<Choice>,
        window: &mut Window,
        cx: &mut App,
    ) {
        Shell::open_dialog(window, cx, |window, cx| {
            let filter = cx.new(|cx| {
                TextInput::new(window, cx)
                    .surface(Surface::Raised)
                    .search()
                    .placeholder("Branch, tag or commit id")
            });
            filter.focus_handle(cx).focus(window, cx);
            let subscription = cx.subscribe(&filter, |this: &mut Self, _, event, cx| {
                if *event == TextInputEvent::Changed {
                    this.refilter(cx);
                }
            });
            let selected = (!choices.is_empty()).then_some(0);
            let shown = (0..choices.len()).map(ShownChoice::Indexed).collect();
            ComparePicker {
                model,
                current,
                filter,
                shown,
                choices,
                selected,
                scroll: UniformListScrollHandle::new(),
                rows_drawn: Cell::new(0),
                last_drawn: Cell::new((0, 0)),
                _filter_events: subscription,
            }
        });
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

    /// The names listed, in order.
    pub fn shown(&self) -> Vec<SharedString> {
        self.shown
            .iter()
            .filter_map(|entry| self.choice_name(entry).cloned())
            .collect()
    }

    /// The selected name.
    pub fn selection(&self) -> Option<SharedString> {
        self.selected_choice().map(|choice| choice.name)
    }

    fn choice_name<'a>(&'a self, entry: &'a ShownChoice) -> Option<&'a SharedString> {
        match entry {
            ShownChoice::Indexed(index) => self.choices.get(*index).map(|c| &c.name),
            ShownChoice::TypedCommit(name) => Some(name),
        }
    }

    fn choice_at(&self, row: usize) -> Option<Choice> {
        match self.shown.get(row)? {
            ShownChoice::Indexed(index) => self.choices.get(*index).cloned(),
            ShownChoice::TypedCommit(name) => Some(Choice {
                name: name.clone(),
                oid: None,
                kind: Kind::Commit,
            }),
        }
    }

    fn selected_choice(&self) -> Option<Choice> {
        self.choice_at(self.selected?)
    }

    fn refilter(&mut self, cx: &mut Context<'_, Self>) {
        let query = self.filter.read(cx).text().to_owned();
        let previous = self.selection();
        self.shown = filter_indices(&self.choices, &query);
        let keep = previous
            .and_then(|name| {
                self.shown
                    .iter()
                    .position(|entry| self.choice_name(entry) == Some(&name))
            })
            // A query narrows to its best match; only an unchanged list keeps its place.
            .filter(|_| query.trim().is_empty());
        self.selected = keep.or((!self.shown.is_empty()).then_some(0));
        if let Some(row) = self.selected {
            self.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    fn move_selection(&mut self, delta: isize, cx: &mut Context<'_, Self>) {
        let Some(last) = self.shown.len().checked_sub(1) else {
            return;
        };
        let row = match self.selected {
            None => 0,
            Some(row) => row.saturating_add_signed(delta).min(last),
        };
        self.selected = Some(row);
        self.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
        cx.notify();
    }

    /// Compares with the selected row and closes the picker.
    fn confirm(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(choice) = self.selected_choice() else {
            return;
        };
        let target = Target {
            name: choice.name,
            oid: choice.oid,
            mergeable: matches!(choice.kind, Kind::Branch | Kind::Remote),
        };
        // The sheet takes the picker's place in the dialog layer.
        super::CompareSheet::open(self.model.clone(), target, window, cx);
    }
}

impl Focusable for ComparePicker {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.filter.focus_handle(cx)
    }
}

impl Render for ComparePicker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let count = self.shown.len();
        let empty = count == 0;
        let can_compare = self.selected_choice().is_some();
        let picker = cx.entity();
        let height = list_height(count, window, theme);
        let list = uniform_list("compare-ref-list", count, move |range, _, cx| {
            picker.update(cx, |picker, cx| {
                picker.rows_drawn.set(picker.rows_drawn.get() + range.len());
                picker.last_drawn.set((range.start, range.end));
                range
                    .filter_map(|row| {
                        let choice = picker.choice_at(row)?;
                        let (icon, secondary) = match choice.kind {
                            Kind::Branch => (IconName::GitBranch, None),
                            Kind::Remote => (IconName::GitBranch, Some("remote")),
                            Kind::Tag => (IconName::Tag, Some("tag")),
                            Kind::Commit => (IconName::GitCommit, Some("commit")),
                        };
                        Some(
                            ListRow::new(("compare-ref", row))
                                .surface(Surface::Raised)
                                .icon(icon)
                                .label(choice.name)
                                .when_some(secondary, ListRow::secondary)
                                .selection(if picker.selected == Some(row) {
                                    RowSelection::Focused
                                } else {
                                    RowSelection::None
                                })
                                .on_click(cx.listener(move |picker, _, _, cx| {
                                    picker.selected = Some(row);
                                    cx.notify();
                                })),
                        )
                    })
                    .collect::<Vec<_>>()
            })
        })
        .track_scroll(&self.scroll)
        .h(height);
        let on_confirm = cx.entity().downgrade();
        Dialog::new("compare-picker", format!("Compare {} with…", self.current))
            .width(DialogWidth::Md)
            .on_confirm(move |window, cx| {
                on_confirm
                    .update(cx, |picker, cx| picker.confirm(window, cx))
                    .ok();
            })
            .on_cancel(close_dialog)
            .child(
                // Only ↑ and ↓ are handled here: Enter and Esc reach the dialog.
                div()
                    .key_context("Menu")
                    .debug_selector(|| "compare-picker".into())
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
                    .when(empty, |picker| {
                        picker.child(
                            div()
                                .debug_selector(|| "compare-picker-empty".into())
                                .type_style(typography.sm())
                                .text_color(colors.text_tertiary)
                                .child(if self.choices.is_empty() {
                                    "There is no other branch or tag. Type a commit id to compare with it."
                                } else {
                                    "No branch or tag matches. A commit id works too."
                                }),
                        )
                    }),
            )
            .footer(
                Button::new("compare-cancel", "Cancel").ghost().on_click(|_, window, cx| {
                    close_dialog(window, cx);
                }),
            )
            .footer(
                Button::new("compare-confirm", "Compare")
                    .primary()
                    .disabled(!can_compare)
                    .on_click(cx.listener(|picker, _, window, cx| picker.confirm(window, cx))),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn choice(name: &str, kind: Kind) -> Choice {
        Choice {
            name: name.to_owned().into(),
            oid: "07".repeat(20).parse().ok(),
            kind,
        }
    }

    fn names(shown: &[Choice]) -> Vec<(&str, Kind)> {
        shown
            .iter()
            .map(|choice| (choice.name.as_ref(), choice.kind))
            .collect()
    }

    #[test]
    fn text_that_could_be_a_commit_id_adds_a_row_for_the_commit() {
        let choices = [
            choice("main", Kind::Branch),
            choice("origin/main", Kind::Remote),
            choice("v1.0", Kind::Tag),
            choice("deadbeef", Kind::Branch),
        ];
        // No text: everything, in order, and no commit row.
        assert_eq!(filter(&choices, "  ").len(), 4);
        // A name narrows the list.
        assert_eq!(
            names(&filter(&choices, "main")),
            [("main", Kind::Branch), ("origin/main", Kind::Remote)]
        );
        // Hex digits: the refs that match, then the commit.
        assert_eq!(
            names(&filter(&choices, "dead")),
            [("deadbeef", Kind::Branch), ("dead", Kind::Commit)]
        );
        // A ref with exactly that name is not offered twice.
        assert_eq!(
            names(&filter(&choices, "deadbeef")),
            [("deadbeef", Kind::Branch)]
        );
        // Too short for an id, or not hex.
        assert_eq!(typed_id("abc"), None);
        assert_eq!(typed_id("abcg1234"), None);
        assert_eq!(typed_id(" 0123abcd "), Some("0123abcd"));
        assert_eq!(typed_id(&"a".repeat(41)), None);
        // Nothing matches and it is no id: no rows.
        assert_eq!(filter(&choices, "zzzz"), []);
    }

    #[test]
    fn filter_indices_matches_naive_fuzzy_score_on_thousands_of_choices() {
        let choices: Vec<Choice> = (0..6_200)
            .map(|i| {
                let kind = if i % 20 == 0 {
                    Kind::Tag
                } else if i % 5 == 0 {
                    Kind::Branch
                } else {
                    Kind::Remote
                };
                choice(&format!("origin/feature-{i:04}-fix"), kind)
            })
            .collect();
        for query in [
            "",
            "  ",
            "feat-42",
            "fix",
            "deadbeef",
            "origin/feature-0100-fix",
        ] {
            let actual = filter(&choices, query);
            // Reference implementation using one-off `fuzzy::score` + cloned Vec.
            let mut expected: Vec<Choice> = if query.trim().is_empty() {
                choices.clone()
            } else {
                let mut scored: Vec<(usize, u32)> = choices
                    .iter()
                    .enumerate()
                    .filter_map(|(i, c)| fuzzy::score(query, &c.name).map(|s| (i, s)))
                    .collect();
                scored.sort_by(|(a, sa), (b, sb)| sb.cmp(sa).then(a.cmp(b)));
                scored
                    .into_iter()
                    .map(|(i, _)| choices[i].clone())
                    .collect()
            };
            if let Some(id) = typed_id(query)
                && !expected.iter().any(|c| c.name.as_ref() == id)
            {
                expected.push(Choice {
                    name: id.to_owned().into(),
                    oid: None,
                    kind: Kind::Commit,
                });
            }
            assert_eq!(actual, expected, "mismatch for query {query:?}");
        }
    }
}
