//! The history list's quick actions (reword, squash, fixup, drop, move up and down) as edits
//! of a history-edit plan.
//!
//! A quick action is planned in three steps: the commit whose parent bounds the edit is found
//! ([`QuickAction::oldest_involved`]), the repository plans everything above that parent
//! (`Repository::history_plan`), and [`QuickAction::apply`] changes that plan. The edit names
//! commits by id, never by row, because git may already have arranged `fixup!` commits in the
//! plan (`rebase.autoSquash`). The plan is then carried out by the history-edit runner, which
//! validates it and asks before rewriting pushed commits.
//!
//! Dragging in the list (`crate::drag`) plans the same way: dropping the selected
//! commits between two rows is [`QuickAction::MoveTo`], dropping them onto a commit is
//! [`QuickAction::SquashOnto`]. A drag by one row and a drop onto the parent produce exactly
//! the plan of `Alt+↑/↓` and `S` (tests below).

use std::ops::Range;

use lycoris_git::{Oid, TodoError, TodoList};

/// A quick action on the selected commits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum QuickAction {
    /// The one selected commit gets this message.
    Reword(String),
    /// One commit melds into its parent, or several selected commits into one, with this
    /// combined message.
    Squash(String),
    /// Like squash, keeping the oldest commit's message.
    Fixup,
    /// The selected commits are left out.
    Drop,
    /// The selected commits move above the newer commit next to them.
    MoveUp,
    /// The selected commits move below the older commit next to them.
    MoveDown,
    /// The selected commits move to sit directly on the target commit (a drag dropped on the
    /// line above the target's row).
    MoveTo(Target),
    /// The selected commits meld into the target commit with this combined message (a drag
    /// dropped onto the target's row). The result takes the target's place.
    SquashOnto(Target, String),
}

/// The commit a drag was dropped at, as the list showed it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Target {
    /// The commit.
    pub(crate) commit: Oid,
    /// Its row in the list (newest first) when dropped.
    pub(crate) row: usize,
    /// Whether it is older than the selection (below it in the list).
    pub(crate) below: bool,
    /// The oldest commit the edit changes, whose parent bounds the plan: the commit just
    /// above a target the selection moves down onto, a target the selection melds into from
    /// above, or else the oldest selected commit. The same bound the keys use for a one-row
    /// move or a squash into the parent, so those plans are identical.
    pub(crate) bound: Oid,
}

/// Why a quick action does not fit the plan.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum QuickError {
    /// The selected commits are not next to each other in the plan.
    #[error("the selected commits are not next to each other")]
    NotContiguous,
    /// The drop target is one of the selected commits, or the commits are already there.
    #[error("the commits are already there")]
    NoChange,
    /// The plan refused the edit.
    #[error(transparent)]
    Todo(#[from] TodoError),
}

impl QuickAction {
    /// The commit whose parent bounds the edit: the oldest selected commit, or its parent when
    /// the action reaches one commit further down (melding a single commit into its parent,
    /// moving below the parent). `oldest` is the oldest selected commit and `parent` its
    /// first parent; `count` is how many commits are selected.
    pub(crate) fn oldest_involved(&self, oldest: Oid, parent: Option<Oid>, count: usize) -> Oid {
        let reaches_parent = match self {
            QuickAction::Squash(_) | QuickAction::Fixup => count == 1,
            QuickAction::MoveDown => true,
            QuickAction::Reword(_) | QuickAction::Drop | QuickAction::MoveUp => false,
            QuickAction::MoveTo(target) | QuickAction::SquashOnto(target, _) => {
                return target.bound;
            }
        };
        match parent {
            Some(parent) if reaches_parent => parent,
            _ => oldest,
        }
    }

    /// Where the result sits in the list once the edit lands, for a selection of the rows
    /// `top..=bottom` (newest first): the melded commit takes the newest row, a dropped run
    /// leaves its place to the next commit, and moved commits shift by one row.
    pub(crate) fn rows_after(&self, top: usize, bottom: usize) -> Range<usize> {
        match self {
            QuickAction::Reword(_) => top..bottom + 1,
            QuickAction::Squash(_) | QuickAction::Fixup | QuickAction::Drop => top..top + 1,
            QuickAction::MoveUp => top.saturating_sub(1)..bottom,
            QuickAction::MoveDown => top + 1..bottom + 2,
            QuickAction::MoveTo(target) => {
                let count = bottom + 1 - top;
                if target.below {
                    target.row.saturating_sub(count)..target.row
                } else {
                    target.row..target.row + count
                }
            }
            QuickAction::SquashOnto(target, _) => {
                let row = if target.below {
                    target.row.saturating_sub(bottom + 1 - top)
                } else {
                    target.row
                };
                row..row + 1
            }
        }
    }

    /// Changes `plan` for the action on `selected`, the selected commits oldest first.
    pub(crate) fn apply(self, plan: &mut TodoList, selected: &[Oid]) -> Result<(), QuickError> {
        let first = contiguous_start(plan, selected)?;
        let count = selected.len();
        let len = plan.items.len();
        let out_of_range = |index: usize| TodoError::OutOfRange { index, len };
        match self {
            QuickAction::Reword(message) => plan.reword(first, message)?,
            QuickAction::Squash(message) if count == 1 => {
                let parent = first.checked_sub(1).ok_or(out_of_range(0))?;
                plan.squash(parent..first + 1, message)?;
            }
            QuickAction::Squash(message) => plan.squash(first..first + count, message)?,
            QuickAction::Fixup if count == 1 => {
                let parent = first.checked_sub(1).ok_or(out_of_range(0))?;
                plan.fixup_into(first, parent)?;
            }
            QuickAction::Fixup => {
                for offset in 1..count {
                    plan.fixup_into(first + offset, first)?;
                }
            }
            QuickAction::Drop => {
                for index in first..first + count {
                    plan.drop_item(index)?;
                }
            }
            QuickAction::MoveUp => plan.move_item(first + count, first)?,
            QuickAction::MoveDown => {
                let below = first.checked_sub(1).ok_or(out_of_range(0))?;
                plan.move_item(below, first + count - 1)?;
            }
            QuickAction::MoveTo(target) => {
                // Moved down onto the commit just under the bound, the run goes first: that
                // commit is the plan's base, not one of its items.
                if target.below && plan.base == Some(target.commit) {
                    if first == 0 {
                        return Err(QuickError::NoChange);
                    }
                    for offset in 0..count {
                        plan.move_item(first + offset, offset)?;
                    }
                    return Ok(());
                }
                let target = position_of(plan, target.commit)?;
                if (first..first + count).contains(&target) || group_end(plan, target) == first {
                    return Err(QuickError::NoChange);
                }
                move_run_after(plan, first, count, target)?;
            }
            QuickAction::SquashOnto(target, message) => {
                let target = position_of(plan, target.commit)?;
                if (first..first + count).contains(&target) {
                    return Err(QuickError::NoChange);
                }
                let (target, run_end) = move_run_after(plan, first, count, target)?;
                plan.squash(target..run_end, message)?;
            }
        }
        Ok(())
    }
}

/// Where `commit` is in `plan`.
fn position_of(plan: &TodoList, commit: Oid) -> Result<usize, QuickError> {
    plan.items
        .iter()
        .position(|item| item.commit == commit)
        .ok_or(QuickError::NotContiguous)
}

/// The index just past `target` and the commits already melding into it (git's autosquash
/// may have put `fixup!` commits there), where commits placed "on" the target go.
fn group_end(plan: &TodoList, target: usize) -> usize {
    let after = target + 1;
    after
        + plan
            .items
            .get(after..)
            .unwrap_or_default()
            .iter()
            .take_while(|item| item.verb.melds())
            .count()
}

/// Moves the run `first..first + count` to sit right after `target`'s group, keeping its
/// order, and returns where `target` is afterwards and the index just past the moved run
/// (so `target..end` is the target, its group and the run).
fn move_run_after(
    plan: &mut TodoList,
    first: usize,
    count: usize,
    target: usize,
) -> Result<(usize, usize), QuickError> {
    let end = group_end(plan, target);
    if target < first {
        // Melding commits of the run itself never count as the target's group.
        let end = end.min(first);
        // Down: each commit of the run, oldest first, goes to the next slot after the group.
        for offset in 0..count {
            plan.move_item(first + offset, end + offset)?;
        }
        Ok((target, end + count))
    } else {
        // Up: the oldest commit of the run leaves its place each time and goes in after the
        // group, which has moved one slot towards it.
        for _ in 0..count {
            plan.move_item(first, end - 1)?;
        }
        Ok((target - count, end))
    }
}

/// Where `selected` starts in `plan`, when the commits sit next to each other in that order.
fn contiguous_start(plan: &TodoList, selected: &[Oid]) -> Result<usize, QuickError> {
    let position = |oid: &Oid| plan.items.iter().position(|item| item.commit == *oid);
    let first = selected
        .first()
        .and_then(position)
        .ok_or(QuickError::NotContiguous)?;
    let in_order = selected
        .iter()
        .enumerate()
        .all(|(offset, oid)| position(oid) == Some(first + offset));
    if in_order {
        Ok(first)
    } else {
        Err(QuickError::NotContiguous)
    }
}

#[cfg(test)]
mod tests {
    use lycoris_git::{TodoItem, Verb};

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

    /// The plan as "verb:commit" words, e.g. "pick:1 squash:2".
    fn shape(plan: &TodoList) -> String {
        plan.items
            .iter()
            .map(|item| {
                let verb = match &item.verb {
                    Verb::Pick => "pick",
                    Verb::Reword(_) => "reword",
                    Verb::Edit => "edit",
                    Verb::Squash => "squash",
                    Verb::Fixup => "fixup",
                    Verb::Drop => "drop",
                };
                format!(
                    "{verb}:{}",
                    item.summary.to_string().trim_start_matches('c')
                )
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn applied(action: QuickAction, n: u8, selected: &[u8]) -> Result<String, QuickError> {
        let mut plan = plan(n);
        let selected: Vec<Oid> = selected.iter().map(|&i| oid(i)).collect();
        action.apply(&mut plan, &selected)?;
        plan.validate()?;
        Ok(shape(&plan))
    }

    #[test]
    fn single_commit_squash_and_fixup_meld_into_the_parent() {
        assert_eq!(
            applied(QuickAction::Squash("m".into()), 3, &[3]).unwrap(),
            "pick:1 reword:2 squash:3"
        );
        assert_eq!(
            applied(QuickAction::Fixup, 3, &[3]).unwrap(),
            "pick:1 pick:2 fixup:3"
        );
    }

    #[test]
    fn several_commits_meld_into_the_oldest() {
        assert_eq!(
            applied(QuickAction::Squash("m".into()), 4, &[2, 3, 4]).unwrap(),
            "pick:1 reword:2 squash:3 squash:4"
        );
        assert_eq!(
            applied(QuickAction::Fixup, 4, &[2, 3, 4]).unwrap(),
            "pick:1 pick:2 fixup:3 fixup:4"
        );
    }

    #[test]
    fn moving_swaps_the_selection_with_its_neighbour() {
        assert_eq!(
            applied(QuickAction::MoveUp, 4, &[2, 3]).unwrap(),
            "pick:1 pick:4 pick:2 pick:3"
        );
        assert_eq!(
            applied(QuickAction::MoveDown, 4, &[2, 3]).unwrap(),
            "pick:2 pick:3 pick:1 pick:4"
        );
    }

    #[test]
    fn drop_and_reword_mark_their_commits() {
        assert_eq!(
            applied(QuickAction::Drop, 3, &[2, 3]).unwrap(),
            "pick:1 drop:2 drop:3"
        );
        assert_eq!(
            applied(QuickAction::Reword("new".into()), 3, &[2]).unwrap(),
            "pick:1 reword:2 pick:3"
        );
    }

    #[test]
    fn edges_of_the_plan_are_refused() {
        assert!(
            applied(QuickAction::MoveUp, 3, &[3]).is_err(),
            "HEAD is the top"
        );
        assert!(applied(QuickAction::MoveDown, 3, &[1]).is_err());
        assert!(applied(QuickAction::Fixup, 3, &[1]).is_err());
        assert!(matches!(
            applied(QuickAction::Drop, 2, &[1, 2]),
            Err(QuickError::Todo(TodoError::AllDropped))
        ));
    }

    #[test]
    fn gaps_and_unknown_commits_are_not_contiguous() {
        assert_eq!(
            applied(QuickAction::Drop, 4, &[1, 3]),
            Err(QuickError::NotContiguous)
        );
        assert_eq!(
            applied(QuickAction::Drop, 4, &[9]),
            Err(QuickError::NotContiguous)
        );
    }

    #[test]
    fn the_result_is_selected_where_it_lands() {
        assert_eq!(QuickAction::Squash("m".into()).rows_after(2, 4), 2..3);
        assert_eq!(QuickAction::Drop.rows_after(2, 2), 2..3);
        assert_eq!(QuickAction::MoveUp.rows_after(2, 3), 1..3);
        assert_eq!(QuickAction::MoveDown.rows_after(2, 3), 3..5);
        assert_eq!(QuickAction::Reword("m".into()).rows_after(5, 5), 5..6);
    }

    fn target(n: u8, row: usize, below: bool) -> Target {
        Target {
            commit: oid(n),
            row,
            below,
            bound: oid(n),
        }
    }

    #[test]
    fn a_drag_by_one_row_plans_exactly_what_alt_up_and_alt_down_plan() {
        // Plans are oldest first; in the list (newest first) "above" is a newer commit.
        for selected in [&[3u8][..], &[3, 4]] {
            let last = *selected.last().unwrap();
            assert_eq!(
                applied(QuickAction::MoveTo(target(last + 1, 0, false)), 5, selected),
                applied(QuickAction::MoveUp, 5, selected),
                "dropped on the line above the newer neighbour"
            );
            let first = selected[0];
            assert_eq!(
                applied(QuickAction::MoveTo(target(first - 2, 0, true)), 5, selected),
                applied(QuickAction::MoveDown, 5, selected),
                "dropped on the line above the commit under the parent"
            );
        }
    }

    #[test]
    fn a_drop_onto_the_parent_plans_exactly_what_squash_plans() {
        assert_eq!(
            applied(
                QuickAction::SquashOnto(target(2, 0, true), "m".into()),
                4,
                &[3]
            ),
            applied(QuickAction::Squash("m".into()), 4, &[3])
        );
    }

    #[test]
    fn a_drag_down_onto_the_plans_base_puts_the_run_first() {
        // The real plan of a drop on the line above row `t` starts at the commit above `t`,
        // so `t` itself is the base.
        assert_eq!(
            applied(QuickAction::MoveTo(target(0, 0, true)), 3, &[3]).unwrap(),
            "pick:3 pick:1 pick:2"
        );
        assert_eq!(
            applied(QuickAction::MoveTo(target(0, 0, true)), 4, &[3, 4]).unwrap(),
            "pick:3 pick:4 pick:1 pick:2"
        );
        assert_eq!(
            applied(QuickAction::MoveTo(target(0, 0, true)), 3, &[1]),
            Err(QuickError::NoChange)
        );
    }

    #[test]
    fn a_drag_moves_the_run_past_several_commits_in_both_directions() {
        assert_eq!(
            applied(QuickAction::MoveTo(target(1, 0, true)), 5, &[4, 5]).unwrap(),
            "pick:1 pick:4 pick:5 pick:2 pick:3"
        );
        assert_eq!(
            applied(QuickAction::MoveTo(target(5, 0, false)), 5, &[1, 2]).unwrap(),
            "pick:3 pick:4 pick:5 pick:1 pick:2"
        );
    }

    #[test]
    fn a_drop_onto_a_distant_commit_melds_into_it_where_it_is() {
        assert_eq!(
            applied(
                QuickAction::SquashOnto(target(1, 0, true), "m".into()),
                4,
                &[3, 4]
            )
            .unwrap(),
            "reword:1 squash:3 squash:4 pick:2"
        );
        assert_eq!(
            applied(
                QuickAction::SquashOnto(target(4, 0, false), "m".into()),
                4,
                &[1]
            )
            .unwrap(),
            "pick:2 pick:3 reword:4 squash:1"
        );
    }

    #[test]
    fn a_drop_into_the_selection_or_where_it_already_is_changes_nothing() {
        let mut plan = plan(4);
        assert_eq!(
            QuickAction::MoveTo(target(2, 0, true)).apply(&mut plan, &[oid(3)]),
            Err(QuickError::NoChange),
            "3 already sits on 2"
        );
        assert_eq!(
            QuickAction::MoveTo(target(3, 0, false)).apply(&mut plan, &[oid(2), oid(3)]),
            Err(QuickError::NoChange)
        );
        assert_eq!(
            QuickAction::SquashOnto(target(2, 0, false), "m".into()).apply(&mut plan, &[oid(2)]),
            Err(QuickError::NoChange)
        );
    }

    #[test]
    fn commits_placed_on_a_target_go_after_its_fixups() {
        let mut plan = plan(4);
        plan.items[1].verb = Verb::Fixup;
        // 1 has a fixup (2): 4 moved onto 1 must not split them.
        QuickAction::MoveTo(target(1, 0, true))
            .apply(&mut plan, &[oid(4)])
            .unwrap();
        assert_eq!(shape(&plan), "pick:1 fixup:2 pick:4 pick:3");
    }

    #[test]
    fn a_dropped_run_is_selected_where_it_lands() {
        // Rows newest first: selection at rows 1..=2 of 6.
        assert_eq!(
            QuickAction::MoveTo(target(0, 5, true)).rows_after(1, 2),
            3..5
        );
        assert_eq!(
            QuickAction::MoveTo(target(0, 0, false)).rows_after(1, 2),
            0..2
        );
        assert_eq!(
            QuickAction::SquashOnto(target(0, 5, true), "m".into()).rows_after(1, 2),
            3..4
        );
        assert_eq!(
            QuickAction::SquashOnto(target(0, 0, false), "m".into()).rows_after(3, 3),
            0..1
        );
    }

    #[test]
    fn a_drag_is_bounded_where_the_list_says() {
        let (oldest, parent) = (oid(5), Some(oid(4)));
        let mut moved = target(2, 0, true);
        moved.bound = oid(3);
        assert_eq!(
            QuickAction::MoveTo(moved).oldest_involved(oldest, parent, 1),
            oid(3)
        );
        assert_eq!(
            QuickAction::SquashOnto(target(2, 0, true), "m".into())
                .oldest_involved(oldest, parent, 1),
            oid(2)
        );
    }

    #[test]
    fn the_bound_reaches_the_parent_only_when_the_action_does() {
        let (oldest, parent) = (oid(5), Some(oid(4)));
        assert_eq!(
            QuickAction::Fixup.oldest_involved(oldest, parent, 1),
            oid(4)
        );
        assert_eq!(
            QuickAction::Fixup.oldest_involved(oldest, parent, 2),
            oid(5)
        );
        assert_eq!(
            QuickAction::MoveDown.oldest_involved(oldest, parent, 2),
            oid(4)
        );
        assert_eq!(QuickAction::Drop.oldest_involved(oldest, parent, 1), oid(5));
        assert_eq!(
            QuickAction::MoveDown.oldest_involved(oldest, None, 1),
            oid(5)
        );
    }
}
