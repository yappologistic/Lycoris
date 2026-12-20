//! Dragging rows in the rebase editor: what a drop at a place on screen does to the
//! plan.
//!
//! The list may be drawn newest first, so a drop place is in screen rows and the plan is in
//! git's order (oldest first); [`drop_edit`] turns one into the other. A drop between rows
//! moves the commit there with [`TodoList::move_item`], the same edit Alt+↑ and Alt+↓ make
//! one row at a time, so a drag and the keys reach the same plan. A drop onto a row melds
//! the commit into that row's commit: it goes to the end of the row's group
//! ([`TodoList::fixup_into`]) as a squash, keeping its message for the combined one (the
//! row's verb says so and F makes it a fixup).
//!
//! # Threading
//!
//! Plain data, used on the UI thread while the editor handles the drop.
//!
//! [`TodoList::move_item`]: lycoris_git::TodoList::move_item
//! [`TodoList::fixup_into`]: lycoris_git::TodoList::fixup_into

use lycoris_git::{TodoError, TodoList, Verb};

use crate::drag::DropPlace;

/// What a drop does to the plan, in plan indices.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DropEdit {
    /// The commit moves to index `to`.
    Move { to: usize },
    /// The commit melds into the commit at `into`.
    Meld { into: usize },
}

/// The plan index of screen row `row` (and the other way round): the same when the list is
/// drawn oldest first, mirrored when it is drawn newest first.
fn mirrored(len: usize, newest_first: bool, row: usize) -> usize {
    if newest_first {
        len.saturating_sub(1).saturating_sub(row)
    } else {
        row
    }
}

/// What dropping the plan item `from` at `place` (screen rows) does, or `None` when the
/// drop leaves the plan as it is (on the item itself, or on a line next to it).
pub(super) fn drop_edit(
    len: usize,
    newest_first: bool,
    from: usize,
    place: DropPlace,
) -> Option<DropEdit> {
    if from >= len {
        return None;
    }
    let shown = mirrored(len, newest_first, from);
    match place {
        DropPlace::Before(line) => {
            if line == shown || line == shown + 1 || line > len {
                return None;
            }
            let to_shown = if line > shown { line - 1 } else { line };
            Some(DropEdit::Move {
                to: mirrored(len, newest_first, to_shown),
            })
        }
        DropPlace::Onto(row) => {
            if row == shown || row >= len {
                return None;
            }
            Some(DropEdit::Meld {
                into: mirrored(len, newest_first, row),
            })
        }
    }
}

/// Carries out `edit` for the item at `from` and returns where that commit is afterwards.
pub(super) fn apply(plan: &mut TodoList, from: usize, edit: DropEdit) -> Result<usize, TodoError> {
    match edit {
        DropEdit::Move { to } => {
            plan.move_item(from, to)?;
            Ok(to)
        }
        DropEdit::Meld { into } => {
            let commit =
                plan.items
                    .get(from)
                    .map(|item| item.commit)
                    .ok_or(TodoError::OutOfRange {
                        index: from,
                        len: plan.items.len(),
                    })?;
            plan.fixup_into(from, into)?;
            let at = plan
                .items
                .iter()
                .position(|item| item.commit == commit)
                .ok_or(TodoError::OutOfRange {
                    index: from,
                    len: plan.items.len(),
                })?;
            if let Some(item) = plan.items.get_mut(at) {
                item.verb = Verb::Squash;
            }
            Ok(at)
        }
    }
}

#[cfg(test)]
mod tests {
    use lycoris_git::{Oid, TodoItem};

    use super::*;

    fn oid(n: u8) -> Oid {
        format!("{n:02x}").repeat(20).parse().unwrap()
    }

    /// A plan of commits 1..=n, oldest first, every one picked.
    fn plan(n: u8) -> TodoList {
        TodoList {
            base: Some(oid(0)),
            head: oid(n),
            items: (1..=n)
                .map(|i| TodoItem {
                    verb: Verb::Pick,
                    commit: oid(i),
                    summary: format!("c{i}").into(),
                })
                .collect(),
        }
    }

    /// The plan as "verb:n" words.
    fn shape(plan: &TodoList) -> String {
        plan.items
            .iter()
            .map(|item| {
                let verb = match item.verb {
                    Verb::Pick => "pick",
                    Verb::Squash => "squash",
                    Verb::Fixup => "fixup",
                    _ => "other",
                };
                format!(
                    "{verb}:{}",
                    item.summary.to_string().trim_start_matches('c')
                )
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// The plan after Alt+↓ (`delta` 1) or Alt+↑ (-1) `times` times from `from`, as the
    /// editor's `move_selected` does it.
    fn keyed(n: u8, from: usize, delta: isize, times: usize) -> TodoList {
        let mut plan = plan(n);
        let mut at = from;
        for _ in 0..times {
            let to = at.saturating_add_signed(delta);
            if to == at || plan.move_item(at, to).is_err() {
                break;
            }
            at = to;
        }
        plan
    }

    fn dragged(n: u8, newest_first: bool, from: usize, place: DropPlace) -> Option<TodoList> {
        let mut plan = plan(n);
        let edit = drop_edit(plan.items.len(), newest_first, from, place)?;
        apply(&mut plan, from, edit).unwrap();
        Some(plan)
    }

    #[test]
    fn a_drop_between_rows_plans_what_the_alt_arrows_plan() {
        // Oldest first: row 0 dropped above row 3 is three Alt+↓ less one (it lands at 2).
        assert_eq!(
            dragged(5, false, 0, DropPlace::Before(3)),
            Some(keyed(5, 0, 1, 2))
        );
        assert_eq!(
            dragged(5, false, 4, DropPlace::Before(1)),
            Some(keyed(5, 4, -1, 3))
        );
        assert_eq!(
            dragged(5, false, 1, DropPlace::Before(5)),
            Some(keyed(5, 1, 1, 3)),
            "the line under the last row"
        );
    }

    #[test]
    fn newest_first_mirrors_the_rows_onto_the_plan() {
        // Drawn newest first, screen row 0 is plan item 4. Plan item 0 (the bottom row)
        // dropped on the line above the top row becomes the newest.
        assert_eq!(
            dragged(5, true, 0, DropPlace::Before(0)),
            Some(keyed(5, 0, 1, 4))
        );
        // Plan item 3 (screen row 1) dropped under screen row 2 (plan item 2): one step
        // down the screen is one Alt+↓ there, which is towards the oldest in the plan.
        assert_eq!(
            dragged(5, true, 3, DropPlace::Before(3)),
            Some(keyed(5, 3, -1, 1))
        );
    }

    #[test]
    fn a_drop_next_to_itself_changes_nothing() {
        for (newest_first, from, place) in [
            (false, 2, DropPlace::Before(2)),
            (false, 2, DropPlace::Before(3)),
            (false, 2, DropPlace::Onto(2)),
            (true, 2, DropPlace::Onto(2)),
            (true, 0, DropPlace::Before(5)),
            (false, 0, DropPlace::Before(9)),
            (false, 7, DropPlace::Before(0)),
        ] {
            assert_eq!(drop_edit(5, newest_first, from, place), None, "{place:?}");
        }
    }

    #[test]
    fn a_drop_onto_the_commit_above_plans_what_s_plans() {
        let mut keyed = plan(4);
        keyed.items[2].verb = Verb::Squash;
        assert_eq!(dragged(4, false, 2, DropPlace::Onto(1)), Some(keyed));
    }

    #[test]
    fn a_drop_onto_a_distant_commit_melds_into_it_where_it_is() {
        assert_eq!(
            dragged(4, false, 3, DropPlace::Onto(0)).map(|plan| shape(&plan)),
            Some("pick:1 squash:4 pick:2 pick:3".to_owned())
        );
        assert_eq!(
            dragged(4, false, 0, DropPlace::Onto(2)).map(|plan| shape(&plan)),
            Some("pick:2 pick:3 squash:1 pick:4".to_owned())
        );
    }
}
