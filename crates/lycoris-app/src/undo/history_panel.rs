//! The undo history: every operation `Ctrl+Z` can reach in the active repository,
//! newest first, and "Restore to before this".
//!
//! - [`ShowUndoHistory`] (palette "Show undo history"; no default key) opens the list as a
//!   dialog. Each row says what the operation was, where it left `HEAD`, how long ago it ran,
//!   and whether undoing it would drop commits the branch's upstream already has ("Pushed").
//! - ↑/↓ move the selection; Enter or "Restore to before this" takes back the selected
//!   operation and every one after it ([`restore_to`]). That is one job and **one** new
//!   entry, so `Ctrl+Z` (or the toast's Undo) takes the whole jump back. It is all or
//!   nothing: when an operation on the way cannot be undone, nothing changes and a toast
//!   names it with the reason. A span holding pushed commits asks first, with the sentence
//!   a single pushed undo uses ([`PUSHED_WARNING`]).
//!
//! # Threading
//!
//! The list is `RepositoryModel::undo_history`: kept in memory, read from the data database
//! when the repository opened and by each job that changed the log. Opening the dialog and
//! drawing it read nothing from disk and run no git. The restore is a job on the
//! repository's queue.

use std::sync::Arc;

use gpui::{
    App, Context, ElementId, Entity, FocusHandle, Focusable, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, ScrollHandle, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, Window, actions, div,
};
use lycoris_git::{Oid, OpKind};
use lycoris_state::{NewNotice, RepositoryModel, RestoreOutcome, UndoHistoryEntry};
use lycoris_store::OplogId;
use lycoris_theme::ActiveTheme as _;
use lycoris_ui::{
    Button, Dialog, DialogWidth, ListRow, RowSelection, StyledExt as _, Surface, menu_actions,
};

use super::{PUSHED_WARNING, operation_noun};
use crate::Shell;
use crate::clock::{self, Age};
use crate::commands::{Availability, Category, Command, CommandRegistry};
use crate::navigation::in_main_window;
use crate::notices;
use crate::operations::active_model;
use crate::operations::dialog::ConfirmDialog;
use crate::shell::{close_dialog, dialog_handler};

actions!(
    undo,
    [
        /// Opens the undo history of the active repository.
        ShowUndoHistory,
    ]
);

/// The label of the button (and of Enter) that takes back the selected operation and every
/// one after it.
pub const RESTORE_LABEL: &str = "Restore to before this";

/// What the list says when the repository has no operation to undo.
pub const EMPTY: &str =
    "Nothing to undo yet. What you do to this repository in Lycoris is listed here.";

/// Registers the action and its palette command. Called from [`super::init`].
pub(super) fn init(cx: &mut App) {
    cx.on_action(|_: &ShowUndoHistory, cx| {
        in_main_window(cx, |window, cx| {
            if let Some(model) = active_model(cx) {
                UndoHistoryPanel::open(&model, window, cx);
            }
        });
    });
    CommandRegistry::register(
        Command::new(ShowUndoHistory, "Show undo history", Category::Operations)
            .synonyms(&[
                "undo history",
                "operation log",
                "restore to before",
                "undo several operations",
            ])
            .available(Availability::When(std::rc::Rc::new(|_, cx| {
                active_model(cx).is_some()
            }))),
        cx,
    );
}

/// What a row says the operation was: "Commit", "Delete branch", "Redid the merge",
/// "Restored past 4 operations".
pub fn describe(entry: &UndoHistoryEntry) -> String {
    describe_kind(entry.kind, entry.redid, entry.steps)
}

fn describe_kind(kind: OpKind, redid: Option<OpKind>, steps: usize) -> String {
    match (kind, redid) {
        (OpKind::Restore, _) => format!("Restored past {}", operations(steps)),
        (OpKind::Undo, Some(OpKind::Restore)) => {
            format!("Restored past {} again", operations(steps))
        }
        (OpKind::Undo, Some(kind)) => format!("Redid {}", operation_noun(kind)),
        (kind, _) => title(kind).to_owned(),
    }
}

/// Where the operation left `HEAD`: "main · 1a2b3c4 → 5d6e7f8", or only the one commit when
/// `HEAD` did not move.
pub fn detail(entry: &UndoHistoryEntry) -> String {
    head_move(entry.branch.as_deref(), entry.head_before, entry.head_after)
}

fn head_move(branch: Option<&str>, before: Option<Oid>, after: Option<Oid>) -> String {
    let place = branch.unwrap_or("detached");
    match (before, after) {
        (Some(before), Some(after)) if before != after => {
            format!("{place} · {} → {}", short(before), short(after))
        }
        (_, Some(after)) => format!("{place} · {}", short(after)),
        (_, None) => place.to_owned(),
    }
}

fn short(oid: Oid) -> String {
    let mut text = oid.to_string();
    text.truncate(7);
    text
}

/// "1 operation", "4 operations".
fn operations(count: usize) -> String {
    if count == 1 {
        "1 operation".to_owned()
    } else {
        format!("{count} operations")
    }
}

/// The name of an operation as a row's title.
fn title(kind: OpKind) -> &'static str {
    match kind {
        OpKind::Commit => "Commit",
        OpKind::Amend => "Amend",
        OpKind::Discard => "Discard changes",
        OpKind::Ignore => "Ignore",
        OpKind::BranchCreate => "Create branch",
        OpKind::BranchRename => "Rename branch",
        OpKind::BranchDelete => "Delete branch",
        OpKind::Checkout => "Checkout",
        OpKind::StashPop => "Pop stash",
        OpKind::StashDrop => "Drop stash",
        OpKind::StashApply => "Apply stash",
        OpKind::TagCreate => "Create tag",
        OpKind::TagDelete => "Delete tag",
        OpKind::Reset => "Reset",
        OpKind::FastForward => "Fast-forward",
        OpKind::Merge => "Merge",
        OpKind::Rebase => "Rebase",
        OpKind::HistoryEdit => "Edit history",
        OpKind::CherryPick => "Cherry-pick",
        OpKind::Revert => "Revert",
        OpKind::MoveCommits => "Move commits to a new branch",
        OpKind::Resolve => "Resolve conflict",
        OpKind::RestoreFile => "Restore file from commit",
        OpKind::ApplyPatch => "Apply patch",
        OpKind::Stage => "Stage or unstage",
        OpKind::Undo => "Redo",
        OpKind::Restore => "Restore",
    }
}

/// Takes back `entry` and every operation after it in `model`'s repository, and reports it:
/// a toast with Undo when it worked, the operation that refused when it did not (nothing
/// changed then), the pushed-commits dialog when the span holds pushed commits.
pub fn restore_to(model: &Entity<RepositoryModel>, entry: OplogId, cx: &mut App) {
    run(model, entry, false, cx);
}

fn run(model: &Entity<RepositoryModel>, entry: OplogId, allow_pushed: bool, cx: &mut App) {
    let repo = model.read(cx).id;
    let task = model.update(cx, |model, cx| {
        if allow_pushed {
            model.restore_to_pushed(entry, cx)
        } else {
            model.restore_to(entry, cx)
        }
    });
    let model = model.clone();
    cx.spawn(async move |cx| {
        // Failures are posted by the queue.
        let Ok(outcome) = task.await else {
            return;
        };
        cx.update(|cx| {
            let notice = match outcome.value {
                RestoreOutcome::Restored { entry, steps } => {
                    NewNotice::success(format!("Undid {}", operations(steps))).undo(entry)
                }
                RestoreOutcome::Blocked { kind, reason, .. } => NewNotice::warning(format!(
                    "Can't restore: {} can't be undone",
                    operation_noun(kind)
                ))
                .detail(format!(
                    "{}. Nothing was changed.",
                    sentence(&reason.to_string())
                )),
                RestoreOutcome::Pushed => {
                    confirm_pushed(model, entry, cx);
                    return;
                }
                RestoreOutcome::Gone => {
                    NewNotice::info("That operation is no longer in the undo history")
                }
            };
            notices::post(notice.scope(repo), cx);
        });
    })
    .detach();
}

/// `text` with its first letter in upper case (git's refusals start in lower case).
fn sentence(text: &str) -> String {
    let mut letters = text.chars();
    match letters.next() {
        Some(first) => first.to_uppercase().chain(letters).collect(),
        None => String::new(),
    }
}

/// Asks before a restore that drops commits the upstream already has; "Restore locally"
/// runs it anyway.
fn confirm_pushed(model: Entity<RepositoryModel>, entry: OplogId, cx: &mut App) {
    in_main_window(cx, move |window, cx| {
        ConfirmDialog::open(
            "Restore past pushed commits?",
            PUSHED_WARNING,
            "Restore locally",
            move |_, cx| run(&model, entry, true, cx),
            window,
            cx,
        );
    });
}

/// The undo history dialog.
pub struct UndoHistoryPanel {
    focus_handle: FocusHandle,
    model: Entity<RepositoryModel>,
    /// The model's list as last seen; replaced when the model changes.
    entries: Arc<Vec<UndoHistoryEntry>>,
    /// The selected row's entry, kept by id so a new entry above does not move it.
    selected: Option<OplogId>,
    /// Keeps the selected row in view.
    scroll: ScrollHandle,
    _model_changed: Subscription,
}

impl UndoHistoryPanel {
    /// Opens the history of `model`'s repository, from memory. While it is open the model
    /// keeps the "pushed" marks current (they cost git calls, so no job pays for them while
    /// no panel shows them; `RepositoryModel::want_undo_marks`).
    pub fn open(model: &Entity<RepositoryModel>, window: &mut Window, cx: &mut App) {
        let model = model.clone();
        Shell::open_dialog(window, cx, |_, cx| {
            model.update(cx, |model, cx| model.want_undo_marks(true, cx));
            cx.on_release(|this: &mut Self, cx| {
                this.model
                    .update(cx, |model, cx| model.want_undo_marks(false, cx));
            })
            .detach();
            let entries = model.read(cx).undo_history();
            let subscription = cx.observe(&model, |this: &mut Self, model, cx| {
                let entries = model.read(cx).undo_history();
                if Arc::ptr_eq(&entries, &this.entries) {
                    return;
                }
                this.entries = entries;
                if this.selected_index().is_none() {
                    this.selected = this.entries.first().map(|entry| entry.id);
                }
                cx.notify();
            });
            UndoHistoryPanel {
                focus_handle: cx.focus_handle(),
                selected: entries.first().map(|entry| entry.id),
                scroll: ScrollHandle::new(),
                entries,
                model,
                _model_changed: subscription,
            }
        });
    }

    /// The listed operations, newest first.
    pub fn entries(&self) -> &[UndoHistoryEntry] {
        &self.entries
    }

    /// The selected row.
    pub fn selected_index(&self) -> Option<usize> {
        let selected = self.selected?;
        self.entries.iter().position(|entry| entry.id == selected)
    }

    /// Selects row `index` (clamped to the list).
    pub fn select(&mut self, index: usize, cx: &mut Context<'_, Self>) {
        let index = index.min(self.entries.len().saturating_sub(1));
        self.selected = self.entries.get(index).map(|entry| entry.id);
        self.scroll.scroll_to_item(index);
        cx.notify();
    }

    fn move_selection(&mut self, by: isize, cx: &mut Context<'_, Self>) {
        let current = self.selected_index().unwrap_or(0);
        self.select(current.saturating_add_signed(by), cx);
    }

    /// What the dialog says under the list about the selected row.
    pub fn note(&self) -> Option<String> {
        let index = self.selected_index()?;
        Some(match index {
            0 => "Takes back this operation. You can undo the restore.".to_owned(),
            after => format!(
                "Takes back this and the {} after it. You can undo the restore.",
                operations(after)
            ),
        })
    }

    /// "Restore to before this" on the selected row; closes the dialog.
    pub fn restore(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(entry) = self.selected else {
            return;
        };
        close_dialog(window, cx);
        restore_to(&self.model, entry, cx);
    }
}

impl std::fmt::Debug for UndoHistoryPanel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UndoHistoryPanel")
            .field("entries", &self.entries.len())
            .field("selected", &self.selected)
            .finish_non_exhaustive()
    }
}

impl Focusable for UndoHistoryPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for UndoHistoryPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let selected = self.selected_index();
        // One clock read for the whole list, so its rows agree.
        let now = clock::now();
        let rows: Vec<_> = self
            .entries
            .iter()
            .enumerate()
            .map(|(index, entry)| {
                let age = Age::short(
                    ElementId::NamedInteger("undo-history-age".into(), index as u64),
                    entry.recorded_at.timestamp(),
                )
                .seen_at(now);
                let mut trailing = div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .type_style(typography.sm())
                    .text_color(colors.text_tertiary);
                if entry.pushed {
                    trailing = trailing.child(
                        div()
                            .debug_selector(move || format!("undo-history-pushed-{index}"))
                            .text_color(colors.warning)
                            .child("Pushed"),
                    );
                }
                ListRow::new(ElementId::NamedInteger(
                    "undo-history-row".into(),
                    index as u64,
                ))
                .debug_selector(move || format!("undo-history-row-{index}"))
                .surface(Surface::Raised)
                .label(describe(entry))
                .secondary(detail(entry))
                .trailing(trailing.child(age))
                .selection(if selected == Some(index) {
                    RowSelection::Focused
                } else {
                    RowSelection::None
                })
                .on_click(cx.listener(move |panel, _, _, cx| panel.select(index, cx)))
            })
            .collect();
        let empty = rows.is_empty();
        let note: SharedString = if empty {
            EMPTY.into()
        } else {
            self.note().unwrap_or_default().into()
        };
        Dialog::new("undo-history", "Undo history")
            .width(DialogWidth::Md)
            .on_confirm(dialog_handler(cx, Self::restore))
            .on_cancel(close_dialog)
            .child(
                div()
                    .track_focus(&self.focus_handle)
                    .key_context("Menu")
                    .debug_selector(|| "undo-history-panel".into())
                    .on_action(cx.listener(|panel, _: &menu_actions::SelectNext, _, cx| {
                        panel.move_selection(1, cx);
                    }))
                    .on_action(
                        cx.listener(|panel, _: &menu_actions::SelectPrevious, _, cx| {
                            panel.move_selection(-1, cx);
                        }),
                    )
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .id("undo-history-list")
                            .debug_selector(|| "undo-history-list".into())
                            .max_h_80()
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .flex()
                            .flex_col()
                            .children(rows),
                    )
                    .child(
                        div()
                            .debug_selector(|| "undo-history-note".into())
                            .type_style(typography.sm())
                            .text_color(colors.text_tertiary)
                            .child(note),
                    ),
            )
            .footer(
                Button::new("undo-history-close", "Close")
                    .ghost()
                    .on_click(|_, window, cx| close_dialog(window, cx)),
            )
            .footer(
                Button::new("undo-history-restore", RESTORE_LABEL)
                    .primary()
                    .disabled(selected.is_none())
                    .on_click(cx.listener(|this, _, window, cx| this.restore(window, cx))),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn oid(digit: char) -> Option<Oid> {
        digit.to_string().repeat(40).parse().ok()
    }

    #[test]
    fn rows_name_the_operation_a_redo_and_a_jump() {
        assert_eq!(
            describe_kind(OpKind::BranchDelete, None, 1),
            "Delete branch"
        );
        assert_eq!(
            describe_kind(OpKind::Undo, Some(OpKind::Merge), 1),
            "Redid the merge"
        );
        assert_eq!(
            describe_kind(OpKind::Restore, None, 4),
            "Restored past 4 operations"
        );
        assert_eq!(
            describe_kind(OpKind::Undo, Some(OpKind::Restore), 1),
            "Restored past 1 operation again"
        );
    }

    #[test]
    fn every_kind_has_a_title_of_its_own() {
        let mut titles: Vec<&str> = OpKind::ALL.into_iter().map(title).collect();
        titles.sort_unstable();
        titles.dedup();
        assert_eq!(titles.len(), OpKind::ALL.len());
    }

    #[test]
    fn the_detail_shows_the_move_of_head_or_the_one_commit() {
        assert_eq!(
            head_move(Some("main"), oid('1'), oid('2')),
            "main · 1111111 → 2222222"
        );
        assert_eq!(
            head_move(Some("main"), oid('2'), oid('2')),
            "main · 2222222"
        );
        assert_eq!(head_move(None, None, oid('2')), "detached · 2222222");
        assert_eq!(head_move(Some("main"), None, None), "main");
    }

    #[test]
    fn a_refusal_reads_as_a_sentence() {
        assert_eq!(sentence("HEAD changed since"), "HEAD changed since");
        assert_eq!(
            sentence("the stash list changed since"),
            "The stash list changed since"
        );
    }
}
