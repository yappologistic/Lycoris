//! The worktree switcher (Ctrl+Alt+W).
//!
//! It draws [`WorktreeLists`]' list for the active repository, which is already in memory:
//! opening it reads nothing from git, so the list is there in the first frame. Which
//! worktrees have uncommitted changes is asked for when it opens and fills in as the
//! answers arrive, without moving a row.
//!
//! Typing filters by branch and folder. ↑/↓ move the highlight, Enter switches to the
//! highlighted worktree, Esc closes.

use std::path::{Path, PathBuf};

use bstr::ByteSlice as _;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, div,
};
use lycoris_assets::IconName;
use lycoris_git::Worktree;
use lycoris_state::{RepositoryModel, WorktreeLists};
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::{
    Button, Dialog, DialogWidth, ListRow, RowSelection, StateTone, StatusDot, StyledExt as _,
    Surface, TextInput, TextInputEvent, menu_actions,
};

use crate::Shell;
use crate::navigation::in_main_window;
use crate::shell::{close_dialog, dialog_handler};

/// Opens the switcher for the active repository; nothing happens without one.
pub(super) fn open(cx: &mut App) {
    let (Some(model), Some(lists)) = (super::active(cx), super::lists(cx)) else {
        return;
    };
    in_main_window(cx, move |window, cx| {
        Shell::open_dialog(window, cx, |window, cx| {
            WorktreeSwitcher::new(model, lists, window, cx)
        });
    });
}

/// One row of the switcher.
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts about one worktree, each drawn on its own"
)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorktreeRow {
    /// The worktree's folder.
    pub path: PathBuf,
    /// The branch checked out, or `Detached at <commit>`.
    pub title: SharedString,
    /// The folder as shown, `~` for the home directory.
    pub shown_path: SharedString,
    /// The repository's main worktree.
    pub is_main: bool,
    /// The worktree the switcher was opened from (the active repository).
    pub is_current: bool,
    /// Whether it has uncommitted changes; `None` until that is read.
    pub dirty: Option<bool>,
    /// git has it locked against moving and removing.
    pub locked: bool,
    /// Its folder is gone ("Prune worktrees" forgets it).
    pub missing: bool,
}

/// The switcher dialog.
pub struct WorktreeSwitcher {
    model: Entity<RepositoryModel>,
    lists: Entity<WorktreeLists>,
    filter: Entity<TextInput>,
    /// The folder of the highlighted row; `None` is the first row, and a folder no longer
    /// listed is no row. Not a position: a worktree added or removed meanwhile moves the
    /// rows, and "Remove" must never act on the one that took the place.
    highlighted: Option<PathBuf>,
    /// Keeps the highlighted row in view.
    scroll: ScrollHandle,
    _subscriptions: [Subscription; 2],
}

impl std::fmt::Debug for WorktreeSwitcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorktreeSwitcher")
            .field("highlighted", &self.highlighted)
            .finish_non_exhaustive()
    }
}

impl WorktreeSwitcher {
    fn new(
        model: Entity<RepositoryModel>,
        lists: Entity<WorktreeLists>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let filter = cx.new(|cx| {
            TextInput::new(window, cx)
                .surface(Surface::Raised)
                .search()
                .placeholder("Filter worktrees")
        });
        let subscriptions = [
            cx.subscribe(&filter, |this, _, event: &TextInputEvent, cx| {
                if *event == TextInputEvent::Changed {
                    this.highlighted = this.rows(cx).into_iter().next().map(|row| row.path);
                    this.scroll.scroll_to_item(0);
                    cx.notify();
                }
            }),
            cx.observe(&lists, |_, _, cx| cx.notify()),
        ];
        filter.focus_handle(cx).focus(window, cx);
        // The list is in memory already. Only the dirty dots are read now, in the
        // background; they arrive after the first frame.
        let repo = model.read(cx).id;
        lists.update(cx, |lists, cx| lists.refresh_dirty(repo, cx));
        let mut switcher = WorktreeSwitcher {
            model,
            lists,
            filter,
            highlighted: None,
            scroll: ScrollHandle::new(),
            _subscriptions: subscriptions,
        };
        // Start on the worktree the user is in, so ↓ goes to the next one.
        let current = switcher
            .rows(cx)
            .into_iter()
            .enumerate()
            .find(|(_, row)| row.is_current);
        if let Some((index, row)) = current {
            switcher.highlighted = Some(row.path);
            switcher.scroll.scroll_to_item(index);
        }
        switcher
    }

    /// The rows drawn: the main worktree first, then the linked ones in git's order, less
    /// those the filter text leaves out.
    pub fn rows(&self, cx: &App) -> Vec<WorktreeRow> {
        let model = self.model.read(cx);
        let lists = self.lists.read(cx);
        let Some(worktrees) = lists.worktrees(model.id) else {
            return Vec::new();
        };
        let needle = self.filter.read(cx).text().trim().to_lowercase();
        // The folder git opened, from memory: no file is looked at here.
        let opened = model.repository().map(|repository| repository.work_dir());
        worktrees
            .iter()
            .map(|worktree| WorktreeRow {
                title: title(worktree),
                shown_path: super::shown_path(&worktree.path, cx).into(),
                is_main: worktree.is_main,
                is_current: is_current(&worktree.path, opened, model.path()),
                dirty: lists.is_dirty(&worktree.path),
                locked: worktree.locked.is_some(),
                missing: worktree.prunable.is_some(),
                path: worktree.path.clone(),
            })
            .filter(|row| {
                needle.is_empty()
                    || row.title.to_lowercase().contains(&needle)
                    || row.shown_path.to_lowercase().contains(&needle)
            })
            .collect()
    }

    /// Whether the footer offers [`PRUNE_MISSING`]: a listed worktree's folder is gone.
    pub fn offers_prune(&self, cx: &App) -> bool {
        let model = self.model.read(cx);
        self.lists
            .read(cx)
            .worktrees(model.id)
            .is_some_and(|worktrees| worktrees.iter().any(|worktree| worktree.prunable.is_some()))
    }

    /// The highlighted row.
    pub fn highlighted(&self, cx: &App) -> Option<WorktreeRow> {
        let rows = self.rows(cx);
        let index = self.position(&rows)?;
        rows.into_iter().nth(index)
    }

    /// Where the highlighted worktree is among `rows`; `None` when it is gone.
    fn position(&self, rows: &[WorktreeRow]) -> Option<usize> {
        match &self.highlighted {
            Some(path) => rows.iter().position(|row| row.path == *path),
            None => Some(0),
        }
    }

    /// The filter field.
    pub fn filter(&self) -> &Entity<TextInput> {
        &self.filter
    }

    fn step(&mut self, forward: bool, cx: &mut Context<'_, Self>) {
        let rows = self.rows(cx);
        let count = rows.len();
        if count == 0 {
            return;
        }
        let current = self.position(&rows);
        let next = match current {
            Some(current) if forward => (current + 1) % count,
            Some(current) => (current + count - 1) % count,
            None if forward => 0,
            None => count - 1,
        };
        self.highlighted = rows.into_iter().nth(next).map(|row| row.path);
        self.scroll.scroll_to_item(next);
        cx.notify();
    }

    /// Switches to the highlighted worktree and closes. A worktree whose folder is gone
    /// cannot be switched to; the dialog stays open.
    pub fn switch(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(row) = self.highlighted(cx) else {
            return;
        };
        if row.missing {
            return;
        }
        close_dialog(window, cx);
        super::switch_to(&row.path, cx);
    }

    /// Opens "Move worktree" for the highlighted worktree.
    pub fn move_highlighted(&mut self, cx: &mut Context<'_, Self>) {
        let Some(row) = self.highlighted(cx).filter(|row| !row.is_main) else {
            return;
        };
        super::move_dialog::open(self.model.clone(), row.path, cx);
    }

    /// Removes the highlighted worktree (asking first when it has uncommitted changes).
    pub fn remove_highlighted(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(row) = self.highlighted(cx).filter(Self::can_remove) else {
            return;
        };
        close_dialog(window, cx);
        super::ops::remove(
            &self.model,
            row.path,
            lycoris_git::WorktreeRemoval::IfClean,
            cx,
        );
    }

    /// Whether `row` can be removed from here: never the main worktree, and not the one the
    /// user is in (its job would delete the folder it runs in).
    fn can_remove(row: &WorktreeRow) -> bool {
        !row.is_main && !row.is_current
    }
}

/// The footer button shown while a listed worktree's folder is gone.
pub const PRUNE_MISSING: &str = "Prune missing";

/// The word beside a dirty worktree's dot.
pub const DIRTY_WORD: &str = "uncommitted";

/// Whether the listed `worktree` is the one the open repository is in. The engine lists
/// worktrees by their real folders, and `opened` is the real folder git opened, so a
/// repository added through a symlink still finds itself; `listed` (the path as the
/// repository list has it) answers until the repository is open.
fn is_current(worktree: &Path, opened: Option<&Path>, listed: &Path) -> bool {
    opened == Some(worktree) || worktree == listed
}

/// Why `row` cannot be moved, for the disabled button's tooltip.
fn move_refusal(row: &WorktreeRow) -> Option<&'static str> {
    if row.is_main {
        Some("The main worktree can't be moved")
    } else if row.missing {
        Some("This worktree's folder is gone")
    } else {
        None
    }
}

/// Why `row` cannot be removed from here, for the disabled button's tooltip.
fn remove_refusal(row: &WorktreeRow) -> Option<&'static str> {
    if row.is_main {
        Some("The main worktree can't be removed")
    } else if row.is_current {
        Some("Switch to another worktree before removing this one")
    } else {
        None
    }
}

/// What a worktree is called in the list: its branch, or where its detached `HEAD` is.
fn title(worktree: &Worktree) -> SharedString {
    match (worktree.branch_name(), worktree.head) {
        (Some(branch), _) => branch.to_str_lossy().into_owned().into(),
        (None, Some(head)) => {
            let short: String = head.to_string().chars().take(7).collect();
            format!("Detached at {short}").into()
        }
        (None, None) => "No commits yet".into(),
    }
}

impl Focusable for WorktreeSwitcher {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.filter.focus_handle(cx)
    }
}

impl Render for WorktreeSwitcher {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (colors, typography) = (theme.colors, theme.typography.clone());
        let rows = self.rows(cx);
        let any_missing = self.offers_prune(cx);
        let highlighted = self.position(&rows);
        let selected = highlighted.and_then(|index| rows.get(index)).cloned();
        // Before the list is read there is nothing to say; "no match" needs a filter.
        let known = self
            .lists
            .read(cx)
            .worktrees(self.model.read(cx).id)
            .is_some();
        let filtering = !self.filter.read(cx).text().trim().is_empty();
        let empty = (rows.is_empty() && known && filtering).then(|| {
            div()
                .p_2()
                .type_style(typography.sm())
                .text_color(colors.text_tertiary)
                .child("No worktree matches")
        });
        let list = div()
            .id("worktree-switcher-list")
            .debug_selector(|| "worktree-switcher-list".into())
            .max_h(metrics::TEMPLATE_LIST_HEIGHT)
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .flex()
            .flex_col()
            .children(rows.into_iter().enumerate().map(|(index, row)| {
                let note = match (row.is_main, row.missing, row.locked) {
                    (_, true, _) => Some("missing"),
                    (_, false, true) => Some("locked"),
                    (true, false, false) => Some("main"),
                    (false, false, false) => None,
                };
                let trailing = div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .type_style(typography.sm())
                    .text_color(colors.text_tertiary)
                    .children((row.dirty == Some(true)).then(|| {
                        div()
                            .debug_selector(move || format!("worktree-dirty-{index}"))
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(StatusDot::new(StateTone::Warning))
                            .child(DIRTY_WORD)
                    }))
                    .children(note);
                ListRow::new(("worktree", index))
                    .debug_selector(move || format!("worktree-row-{index}"))
                    .surface(Surface::Raised)
                    .icon(if row.is_current {
                        IconName::Check
                    } else {
                        IconName::GitBranch
                    })
                    .label(row.title.clone())
                    .code_label()
                    .secondary(row.shown_path.clone())
                    .secondary_middle()
                    .trailing(trailing)
                    .selection(if Some(index) == highlighted {
                        RowSelection::Focused
                    } else {
                        RowSelection::None
                    })
                    .disabled(row.missing)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.highlighted = Some(row.path.clone());
                        this.switch(window, cx);
                    }))
            }))
            .children(empty);
        let body = div()
            .key_context("Menu")
            .on_action(cx.listener(|this, _: &menu_actions::SelectNext, _, cx| {
                this.step(true, cx);
            }))
            .on_action(
                cx.listener(|this, _: &menu_actions::SelectPrevious, _, cx| {
                    this.step(false, cx);
                }),
            )
            .on_action(cx.listener(|this, _: &menu_actions::Confirm, window, cx| {
                this.switch(window, cx);
            }))
            .on_action(|_: &menu_actions::Cancel, window, cx| close_dialog(window, cx))
            .flex()
            .flex_col()
            .gap_2()
            .child(self.filter.clone())
            .child(list);
        let can_move = selected
            .as_ref()
            .is_some_and(|row| !row.is_main && !row.missing);
        let can_remove = selected.as_ref().is_some_and(Self::can_remove);
        let can_switch = selected.as_ref().is_some_and(|row| !row.missing);
        let (move_reason, remove_reason) = selected
            .as_ref()
            .map_or((None, None), |row| (move_refusal(row), remove_refusal(row)));
        let dialog = Dialog::new("worktree-switcher", "Worktrees")
            .width(DialogWidth::Md)
            .on_confirm(dialog_handler(cx, Self::switch))
            .on_cancel(close_dialog)
            .child(body)
            .footer(
                Button::new("worktree-new", "New worktree…")
                    .ghost()
                    .on_click(|_, _, cx| super::new_dialog::open(cx)),
            )
            .footer(
                Button::new("worktree-move", "Move…")
                    .ghost()
                    .disabled(!can_move)
                    .when_some(move_reason, |button, reason| button.tooltip(reason, None))
                    .on_click(cx.listener(|this, _, _, cx| this.move_highlighted(cx))),
            )
            .footer(
                Button::new("worktree-remove", "Remove")
                    .ghost()
                    .disabled(!can_remove)
                    .when_some(remove_reason, |button, reason| button.tooltip(reason, None))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.remove_highlighted(window, cx);
                    })),
            );
        // A missing worktree's next step, offered only while there is one.
        let dialog = if any_missing {
            dialog.footer(
                Button::new("worktree-prune", PRUNE_MISSING)
                    .ghost()
                    .tooltip("Forget the worktrees whose folder is gone", None)
                    .on_click(|_, window, cx| {
                        close_dialog(window, cx);
                        window.dispatch_action(Box::new(super::Prune), cx);
                    }),
            )
        } else {
            dialog
        };
        dialog.footer(
            Button::new("worktree-switch", "Switch")
                .primary()
                .disabled(!can_switch)
                .on_click(cx.listener(|this, _, window, cx| this.switch(window, cx))),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_current_worktree_is_found_by_its_real_folder() {
        let (real, link) = (Path::new("/data/project"), Path::new("/home/me/project"));
        // Listed through a symlink: the engine's list and the opened folder are both real.
        assert!(is_current(real, Some(real), link));
        assert!(!is_current(
            Path::new("/data/project-topic"),
            Some(real),
            link
        ));
        // Not open yet: the listed path is all there is.
        assert!(is_current(link, None, link));
        assert!(!is_current(real, None, link));
    }

    #[test]
    fn a_disabled_button_says_why() {
        let row = |is_main, is_current, missing| WorktreeRow {
            title: "topic".into(),
            shown_path: "~/project-topic".into(),
            is_main,
            is_current,
            dirty: None,
            locked: false,
            missing,
            path: PathBuf::from("/data/project-topic"),
        };
        assert_eq!(
            remove_refusal(&row(true, true, false)),
            Some("The main worktree can't be removed")
        );
        assert_eq!(
            remove_refusal(&row(false, true, false)),
            Some("Switch to another worktree before removing this one")
        );
        assert_eq!(remove_refusal(&row(false, false, false)), None);
        assert_eq!(
            move_refusal(&row(false, false, true)),
            Some("This worktree's folder is gone")
        );
        assert_eq!(move_refusal(&row(false, true, false)), None);
    }
}
