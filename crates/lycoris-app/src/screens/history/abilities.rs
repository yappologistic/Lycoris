//! What the commands of the History screen can do to the current selection: the one place
//! that decides whether a menu item, a floating-bar button, a key or a palette command is
//! available.
//!
//! The rules follow git and the history editor:
//!
//! - Rewriting (reword, squash, fixup, move, drop) works on commits of the current branch and
//!   never while an operation (merge, rebase, ...) is in progress. Squash and fixup of a single
//!   commit need its parent; moving up needs a newer commit of the branch above the
//!   selection; moving down needs a parent below it.
//! - Split takes one commit of the current branch, a merge included: the command answers that
//!   a merge cannot be split, which a greyed entry would leave unsaid.
//! - Cherry-picking applies commits that are *not* on the current branch, never merges;
//!   cherry-picking onto another branch takes any commits that are not merges.
//! - Reword, reset, checkout, the create-here commands and "View on GitHub" act on one
//!   commit. Revert takes one commit (a merge too, which asks for the side to keep) or
//!   several that are not merges. Amend and undo act on `HEAD` when it is a branch.
//! - "Amend with staged changes" takes one commit of the current branch below `HEAD` and
//!   needs something staged; "Move to new branch" takes a run of commits from `HEAD` down
//!   that leaves the branch a commit (whether they are pushed is decided where the command
//!   runs, which says so).
//! - A drag of the selection ([`drop_verdict`]) follows the rewrite rules for
//!   every commit it changes, never crosses a merge, and leaves pushed commits to the keys
//!   and the menu (which ask before rewriting them): a refused drop says why on the drop
//!   indicator and makes no git call. It reads only the rows in memory.

use lycoris_git::Oid;

use super::log::Row;
use crate::drag::DropPlace;

/// Facts about the repository the rules need besides the selected rows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts the rules read one by one, not a state machine"
)]
pub(crate) struct RepoFacts {
    /// The commit `HEAD` points at; `None` on an unborn branch.
    pub(crate) head: Option<Oid>,
    /// Whether `HEAD` is a branch (not detached, not unborn).
    pub(crate) on_branch: bool,
    /// Whether a merge, rebase, cherry-pick or revert is in progress.
    pub(crate) operation: bool,
    /// Whether the repository has a GitHub remote.
    pub(crate) github: bool,
    /// Whether any change is staged.
    pub(crate) staged: bool,
}

/// Which commands the selection allows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "one flag per command, read by name where each command is shown"
)]
pub(crate) struct Abilities {
    pub(crate) reword: bool,
    pub(crate) squash: bool,
    pub(crate) fixup: bool,
    pub(crate) move_up: bool,
    pub(crate) move_down: bool,
    pub(crate) drop: bool,
    pub(crate) edit_from_here: bool,
    pub(crate) revert: bool,
    pub(crate) cherry_pick: bool,
    pub(crate) reset: bool,
    pub(crate) checkout: bool,
    pub(crate) create_ref: bool,
    pub(crate) copy: bool,
    pub(crate) view_on_github: bool,
    pub(crate) amend_head: bool,
    pub(crate) undo_head: bool,
    /// The selection is a commit staged changes could be folded into.
    pub(crate) amend_target: bool,
    /// [`amend_target`](Self::amend_target), and something is staged.
    pub(crate) amend_older: bool,
    pub(crate) move_to_branch: bool,
    pub(crate) pick_onto: bool,
    pub(crate) split: bool,
}

impl Abilities {
    /// The commands available for `rows`, the selected rows top (newest) first.
    pub(crate) fn of(rows: &[&Row], facts: RepoFacts) -> Self {
        let (Some(top), Some(oldest)) = (rows.first(), rows.last()) else {
            return Self::default();
        };
        let single = rows.len() == 1;
        let has_head = facts.head.is_some();
        let idle = !facts.operation;
        let all_on_head = rows.iter().all(|row| row.on_head);
        let any_merge = rows.iter().any(|row| row.is_merge());
        let top_is_head = facts.head == Some(top.commit.oid);
        let oldest_has_parent = !oldest.commit.parents.is_empty();
        // A pick onto another branch replays a commit's change against its one parent: a merge
        // has several, the first commit of a history none.
        let one_parent_each = rows.iter().all(|row| row.commit.parents.len() == 1);
        let rewrite = has_head && idle && all_on_head && !any_merge;
        // Each row is the first parent of the one above it.
        let run = rows
            .windows(2)
            .all(|pair| matches!(pair, [newer, older] if newer.commit.parents.first() == Some(&older.commit.oid)));
        let amend_target = rewrite && single && facts.on_branch && !top_is_head;
        Self {
            reword: rewrite && single,
            squash: rewrite && (!single || oldest_has_parent),
            fixup: rewrite && (!single || oldest_has_parent),
            move_up: rewrite && !top_is_head,
            move_down: rewrite && oldest_has_parent,
            drop: rewrite,
            edit_from_here: has_head && idle && single && all_on_head,
            revert: has_head && idle && (single || !any_merge),
            cherry_pick: has_head && idle && !any_merge && rows.iter().all(|row| !row.on_head),
            reset: has_head && idle && single,
            checkout: idle && single,
            create_ref: single,
            copy: true,
            view_on_github: single && facts.github,
            amend_head: single && top_is_head && facts.on_branch && idle,
            undo_head: single && top_is_head && facts.on_branch && idle && oldest_has_parent,
            amend_target,
            amend_older: amend_target && facts.staged,
            move_to_branch: rewrite && facts.on_branch && top_is_head && run && oldest_has_parent,
            pick_onto: idle && one_parent_each,
            split: has_head && idle && single && all_on_head,
        }
    }
}

/// What dropping the selected rows `top..=bottom` at a place would do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DropVerdict {
    /// Nothing changes there (onto or beside the selection itself): no indicator.
    Nothing,
    /// The drop is allowed.
    Allowed {
        /// The row of the commit the selection goes onto (a line's lower row) or melds into.
        target: usize,
        /// The row of the oldest commit the edit changes (see `quick_actions::Target`).
        bound: usize,
        /// Onto the target (squash) rather than on the line above it (move).
        onto: bool,
        /// The target is older than the selection.
        below: bool,
    },
    /// The drop is refused, for this reason (shown on the indicator).
    Refused(&'static str),
}

/// Refusal: `HEAD` is not a branch.
pub(crate) const DROP_NEEDS_BRANCH: &str = "Check out a branch to rearrange its commits";
/// Refusal: a merge, rebase, cherry-pick or revert is in progress.
pub(crate) const DROP_BUSY: &str = "Finish the operation in progress first";
/// Refusal: the drop reaches a commit that is not on the current branch.
pub(crate) const DROP_OTHER_BRANCH: &str = "Only the current branch's commits can be rearranged";
/// Refusal: the drop would move commits across a merge.
pub(crate) const DROP_ACROSS_MERGE: &str = "Can't move commits across a merge";
/// Refusal: the drop would rewrite a pushed commit.
pub(crate) const DROP_PUSHED: &str =
    "Pushed commits aren't rewritten by dragging; use the menu, which asks first";

/// Decides a drop of the selected rows `top..=bottom` at `place` (module docs), reading the
/// rows through `row` (`None` past what is loaded). `has_upstream` says whether rows that
/// are not marked unpushed are on the remote.
pub(crate) fn drop_verdict<'a>(
    row: impl Fn(usize) -> Option<&'a Row>,
    (top, bottom): (usize, usize),
    place: DropPlace,
    facts: RepoFacts,
    has_upstream: bool,
) -> DropVerdict {
    let (target, onto) = match place {
        DropPlace::Before(line) if (top..=bottom + 1).contains(&line) => {
            return DropVerdict::Nothing;
        }
        DropPlace::Onto(onto) if (top..=bottom).contains(&onto) => return DropVerdict::Nothing,
        DropPlace::Before(line) => (line, false),
        DropPlace::Onto(onto) => (onto, true),
    };
    if row(target).is_none() {
        return DropVerdict::Nothing;
    }
    if facts.head.is_none() || !facts.on_branch {
        return DropVerdict::Refused(DROP_NEEDS_BRANCH);
    }
    if facts.operation {
        return DropVerdict::Refused(DROP_BUSY);
    }
    let below = target > bottom;
    // A line's target stays as it is; a target melded into is changed with the rest.
    let (span, bound) = match (below, onto) {
        (true, false) => (top..=target - 1, target - 1),
        (true, true) => (top..=target, target),
        (false, _) => (target..=bottom, bottom),
    };
    for index in span {
        let Some(row) = row(index) else {
            return DropVerdict::Nothing;
        };
        if !row.on_head {
            return DropVerdict::Refused(DROP_OTHER_BRANCH);
        }
        if row.is_merge() {
            return DropVerdict::Refused(DROP_ACROSS_MERGE);
        }
    }
    if has_upstream && row(bound).is_some_and(|row| !row.unpushed) {
        return DropVerdict::Refused(DROP_PUSHED);
    }
    DropVerdict::Allowed {
        target,
        bound,
        onto,
        below,
    }
}

#[cfg(test)]
mod tests {
    use bstr::BString;
    use lycoris_git::{CommitSummary, Signature};

    use super::*;
    use crate::screens::history::lanes::GraphRow;

    fn oid(n: u8) -> Oid {
        format!("{n:02x}").repeat(20).parse().unwrap()
    }

    fn row(n: u8, parents: &[u8], on_head: bool) -> Row {
        Row {
            commit: CommitSummary {
                oid: oid(n),
                parents: parents.iter().map(|&p| oid(p)).collect(),
                summary: BString::from("summary"),
                author: Signature {
                    name: "A".into(),
                    email: "a@example.invalid".into(),
                    time: 0,
                    offset_seconds: 0,
                },
                refs: Vec::new(),
            },
            graph: GraphRow {
                column: 0,
                lane: 0,
                edges: Box::default(),
                link: None,
            },
            on_head,
            unpushed: false,
        }
    }

    fn facts() -> RepoFacts {
        RepoFacts {
            head: Some(oid(9)),
            on_branch: true,
            operation: false,
            github: true,
            staged: false,
        }
    }

    #[test]
    fn head_can_be_rewritten_amended_and_undone_but_not_moved_up() {
        let head = row(9, &[8], true);
        let abilities = Abilities::of(&[&head], facts());
        assert!(abilities.reword && abilities.squash && abilities.fixup && abilities.drop);
        assert!(abilities.move_down && !abilities.move_up);
        assert!(abilities.amend_head && abilities.undo_head);
        assert!(!abilities.cherry_pick, "it is already on the branch");
        assert!(abilities.view_on_github && abilities.reset && abilities.revert);
    }

    #[test]
    fn a_root_commit_has_nothing_to_meld_into_or_move_below() {
        let root = row(1, &[], true);
        let abilities = Abilities::of(&[&root], facts());
        assert!(!abilities.squash && !abilities.fixup && !abilities.move_down);
        assert!(abilities.reword && abilities.move_up && abilities.drop);
    }

    #[test]
    fn several_commits_squash_and_drop_together_but_reword_alone() {
        let (a, b) = (row(5, &[4], true), row(4, &[3], true));
        let abilities = Abilities::of(&[&a, &b], facts());
        assert!(abilities.squash && abilities.fixup && abilities.drop);
        assert!(!abilities.reword && !abilities.reset);
        assert!(abilities.revert, "several commits revert in one sequence");
        assert!(!abilities.create_ref && !abilities.view_on_github);
        assert!(abilities.copy);
        let merge = row(6, &[5, 4], true);
        assert!(
            !Abilities::of(&[&merge, &a], facts()).revert,
            "a merge needs its side chosen, so it reverts alone"
        );
    }

    #[test]
    fn staged_changes_amend_one_commit_below_head() {
        let (head, older) = (row(9, &[8], true), row(8, &[7], true));
        let staged = RepoFacts {
            staged: true,
            ..facts()
        };
        let abilities = Abilities::of(&[&older], staged);
        assert!(abilities.amend_target && abilities.amend_older);
        let unstaged = Abilities::of(&[&older], facts());
        assert!(unstaged.amend_target && !unstaged.amend_older);
        assert!(
            !Abilities::of(&[&head], staged).amend_target,
            "HEAD has its own amend"
        );
        assert!(!Abilities::of(&[&head, &older], staged).amend_target);
        let elsewhere = row(5, &[4], false);
        assert!(!Abilities::of(&[&elsewhere], staged).amend_target);
        let detached = RepoFacts {
            on_branch: false,
            ..staged
        };
        assert!(!Abilities::of(&[&older], detached).amend_target);
    }

    #[test]
    fn only_a_run_from_head_moves_to_a_new_branch() {
        let (head, second, third) = (row(9, &[8], true), row(8, &[7], true), row(7, &[6], true));
        assert!(Abilities::of(&[&head], facts()).move_to_branch);
        assert!(Abilities::of(&[&head, &second], facts()).move_to_branch);
        assert!(
            !Abilities::of(&[&second], facts()).move_to_branch,
            "not at the tip"
        );
        assert!(
            !Abilities::of(&[&head, &third], facts()).move_to_branch,
            "a gap in the run"
        );
        let only = row(9, &[], true);
        assert!(
            !Abilities::of(&[&only], facts()).move_to_branch,
            "the branch keeps a commit"
        );
        let detached = RepoFacts {
            on_branch: false,
            ..facts()
        };
        assert!(!Abilities::of(&[&head], detached).move_to_branch);
    }

    #[test]
    fn any_commits_but_merges_pick_onto_another_branch() {
        let (here, there) = (row(9, &[8], true), row(5, &[4], false));
        assert!(Abilities::of(&[&here, &there], facts()).pick_onto);
        let merge = row(6, &[5, 4], false);
        assert!(!Abilities::of(&[&merge], facts()).pick_onto);
    }

    #[test]
    fn other_branches_are_cherry_picked_not_rewritten() {
        let (a, b) = (row(5, &[4], false), row(4, &[3], false));
        let abilities = Abilities::of(&[&a, &b], facts());
        assert!(abilities.cherry_pick);
        assert!(!abilities.squash && !abilities.drop && !abilities.move_up);
        let merge = row(6, &[5, 4], false);
        assert!(
            !Abilities::of(&[&merge], facts()).cherry_pick,
            "merges are not cherry-picked"
        );
    }

    #[test]
    fn nothing_rewrites_during_an_operation() {
        let head = row(9, &[8], true);
        let busy = RepoFacts {
            operation: true,
            ..facts()
        };
        let abilities = Abilities::of(&[&head], busy);
        assert!(!abilities.reword && !abilities.drop && !abilities.revert && !abilities.reset);
        assert!(!abilities.amend_head && !abilities.checkout);
        assert!(abilities.copy && abilities.create_ref);
    }

    #[test]
    fn merges_are_not_rewritten_by_quick_actions() {
        let merge = row(9, &[8, 7], true);
        let abilities = Abilities::of(&[&merge], facts());
        assert!(!abilities.reword && !abilities.squash && !abilities.drop);
        assert!(abilities.revert && abilities.edit_from_here);
    }

    #[test]
    fn a_detached_head_cannot_be_amended() {
        let head = row(9, &[8], true);
        let detached = RepoFacts {
            on_branch: false,
            ..facts()
        };
        let abilities = Abilities::of(&[&head], detached);
        assert!(!abilities.amend_head && !abilities.undo_head);
        assert!(abilities.reword);
    }

    /// Rows 0..n of a linear branch: row `i` is commit `n - i`, parent `n - i - 1`.
    fn branch(n: u8, unpushed_rows: usize) -> Vec<Row> {
        (0..n)
            .map(|i| {
                let commit = n - i;
                let mut row = row(commit, &[commit - 1], true);
                row.unpushed = usize::from(i) < unpushed_rows;
                row
            })
            .collect()
    }

    fn verdict(rows: &[Row], selection: (usize, usize), place: DropPlace) -> DropVerdict {
        let head = RepoFacts {
            head: Some(rows[0].commit.oid),
            ..facts()
        };
        drop_verdict(|index| rows.get(index), selection, place, head, true)
    }

    #[test]
    fn a_drop_beside_or_onto_the_selection_does_nothing() {
        let rows = branch(6, 6);
        assert_eq!(
            verdict(&rows, (1, 2), DropPlace::Before(1)),
            DropVerdict::Nothing
        );
        assert_eq!(
            verdict(&rows, (1, 2), DropPlace::Before(3)),
            DropVerdict::Nothing
        );
        assert_eq!(
            verdict(&rows, (1, 2), DropPlace::Onto(2)),
            DropVerdict::Nothing
        );
        assert_eq!(
            verdict(&rows, (1, 2), DropPlace::Before(6)),
            DropVerdict::Nothing,
            "below the last row loaded"
        );
    }

    #[test]
    fn moves_and_squashes_name_their_target_and_bound() {
        let rows = branch(6, 6);
        assert_eq!(
            verdict(&rows, (1, 1), DropPlace::Before(4)),
            DropVerdict::Allowed {
                target: 4,
                bound: 3,
                onto: false,
                below: true
            }
        );
        assert_eq!(
            verdict(&rows, (2, 3), DropPlace::Before(0)),
            DropVerdict::Allowed {
                target: 0,
                bound: 3,
                onto: false,
                below: false
            }
        );
        assert_eq!(
            verdict(&rows, (0, 0), DropPlace::Onto(1)),
            DropVerdict::Allowed {
                target: 1,
                bound: 1,
                onto: true,
                below: true
            }
        );
    }

    #[test]
    fn a_drop_across_a_merge_or_onto_another_branch_is_refused() {
        let mut rows = branch(6, 6);
        rows[2] = row(4, &[3, 9], true);
        assert_eq!(
            verdict(&rows, (0, 0), DropPlace::Before(4)),
            DropVerdict::Refused(DROP_ACROSS_MERGE)
        );
        assert_eq!(
            verdict(&rows, (0, 0), DropPlace::Before(2)),
            DropVerdict::Allowed {
                target: 2,
                bound: 1,
                onto: false,
                below: true
            },
            "onto the merge, without moving past it"
        );
        let mut rows = branch(6, 6);
        rows[3].on_head = false;
        assert_eq!(
            verdict(&rows, (0, 0), DropPlace::Onto(3)),
            DropVerdict::Refused(DROP_OTHER_BRANCH)
        );
    }

    #[test]
    fn a_drop_that_rewrites_a_pushed_commit_is_left_to_the_keys() {
        // Rows 0 and 1 are unpushed; 2 and below are on the remote.
        let rows = branch(6, 2);
        assert_eq!(
            verdict(&rows, (0, 0), DropPlace::Before(2)),
            DropVerdict::Allowed {
                target: 2,
                bound: 1,
                onto: false,
                below: true
            },
            "onto the newest pushed commit rewrites only unpushed ones"
        );
        assert_eq!(
            verdict(&rows, (0, 0), DropPlace::Onto(2)),
            DropVerdict::Refused(DROP_PUSHED)
        );
        assert_eq!(
            verdict(&rows, (0, 0), DropPlace::Before(3)),
            DropVerdict::Refused(DROP_PUSHED)
        );
        // Without an upstream nothing counts as pushed.
        let head = RepoFacts {
            head: Some(rows[0].commit.oid),
            ..facts()
        };
        assert!(matches!(
            drop_verdict(
                |index| rows.get(index),
                (0, 0),
                DropPlace::Before(3),
                head,
                false
            ),
            DropVerdict::Allowed { .. }
        ));
    }

    #[test]
    fn a_detached_head_or_an_operation_refuses_every_drop() {
        let rows = branch(4, 4);
        let detached = RepoFacts {
            head: Some(rows[0].commit.oid),
            on_branch: false,
            ..facts()
        };
        assert_eq!(
            drop_verdict(
                |index| rows.get(index),
                (0, 0),
                DropPlace::Before(2),
                detached,
                true
            ),
            DropVerdict::Refused(DROP_NEEDS_BRANCH)
        );
        let busy = RepoFacts {
            head: Some(rows[0].commit.oid),
            operation: true,
            ..facts()
        };
        assert_eq!(
            drop_verdict(
                |index| rows.get(index),
                (0, 0),
                DropPlace::Before(2),
                busy,
                true
            ),
            DropVerdict::Refused(DROP_BUSY)
        );
    }
}
