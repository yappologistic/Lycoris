//! `TodoList`: the plan of a history edit, and the quick actions that change it.

use std::ops::Range;

use bstr::BString;

use crate::Oid;

/// What a history edit does with one commit, as in git's todo list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verb {
    /// Keep the commit as it is.
    Pick,
    /// Keep the commit with this message instead of its own (byte-exact apart from git's
    /// whitespace cleanup: trailing spaces and surplus blank lines). On the first commit of a
    /// squash group, this is the group's combined message.
    Reword(String),
    /// Keep the commit and stop after it, so the user can amend it before continuing.
    Edit,
    /// Meld the commit into the one above it, appending its message to that commit's.
    Squash,
    /// Meld the commit into the one above it, discarding its message.
    Fixup,
    /// Leave the commit out.
    Drop,
}

impl Verb {
    /// Whether the commit melds into the commit above it.
    pub fn melds(&self) -> bool {
        matches!(self, Verb::Squash | Verb::Fixup)
    }
}

/// One commit of a [`TodoList`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TodoItem {
    /// What happens to the commit.
    pub verb: Verb,
    /// The commit, as it is now.
    pub commit: Oid,
    /// The commit's subject line, for display.
    pub summary: BString,
}

/// The plan of a history edit: every commit of `base..head`, oldest first (git's todo order),
/// each with a [`Verb`].
///
/// Built by [`Repository::history_plan`](crate::Repository::history_plan) and carried out by
/// [`Repository::edit_history`](crate::Repository::edit_history). The quick actions of the
/// history list (squash, reorder, fixup, reword, drop) are plan edits followed by
/// `edit_history`; the editor sets verbs directly. A squash group is a commit followed by the
/// commits that meld into it ([`Verb::Squash`], [`Verb::Fixup`]), skipping dropped ones.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TodoList {
    /// The commit the edited range starts above, or `None` when the range reaches the root
    /// commit (the whole history of `head`).
    pub base: Option<Oid>,
    /// HEAD when the plan was made. `edit_history` refuses the plan if HEAD has moved since,
    /// because the plan would silently leave out the new commits.
    pub head: Oid,
    /// The commits of `base..head` in the order they will be applied.
    pub items: Vec<TodoItem>,
}

/// Why a plan cannot be carried out, or why a quick action does not apply.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum TodoError {
    /// The plan has no commits (`base` is HEAD).
    #[error("there are no commits to edit")]
    NothingToDo,
    /// The first commit kept would meld into a commit outside the edited range.
    #[error("the first commit cannot be squashed or fixed up into a previous commit")]
    LeadingSquash {
        /// The offending item.
        index: usize,
    },
    /// Every commit is dropped.
    #[error("every commit is dropped")]
    AllDropped,
    /// A reworded commit's new message is empty.
    #[error("the new message of commit {} is empty", index + 1)]
    EmptyMessage {
        /// The offending item.
        index: usize,
    },
    /// A quick action named an item the plan does not have.
    #[error("item {index} is out of range for a plan of {len} commits")]
    OutOfRange {
        /// The index given.
        index: usize,
        /// The number of items.
        len: usize,
    },
    /// A quick action was given a range or a pair of items it cannot work on (fewer than two
    /// commits to squash, a commit fixed up into itself).
    #[error("cannot {action} items {range:?}")]
    InvalidItems {
        /// The quick action.
        action: &'static str,
        /// The items given.
        range: Range<usize>,
    },
}

impl TodoList {
    /// Checks the plan can be carried out: it has commits, keeps at least one, its first kept
    /// commit does not meld into a commit outside the range, and no new message is empty.
    pub fn validate(&self) -> Result<(), TodoError> {
        if self.items.is_empty() {
            return Err(TodoError::NothingToDo);
        }
        // Like git, dropped commits before the first kept one do not give a squash a target.
        match self
            .items
            .iter()
            .enumerate()
            .find(|(_, item)| item.verb != Verb::Drop)
        {
            None => return Err(TodoError::AllDropped),
            Some((index, item)) if item.verb.melds() => {
                return Err(TodoError::LeadingSquash { index });
            }
            Some(_) => {}
        }
        for (index, item) in self.items.iter().enumerate() {
            if let Verb::Reword(message) = &item.verb
                && message.trim().is_empty()
            {
                return Err(TodoError::EmptyMessage { index });
            }
        }
        Ok(())
    }

    /// Squashes the commits in `items` into one with `message`: the first becomes
    /// [`Verb::Reword`] with the combined message and the others [`Verb::Squash`] into it.
    /// The range must hold at least two commits.
    pub fn squash(&mut self, items: Range<usize>, message: String) -> Result<(), TodoError> {
        if items.len() < 2 {
            return Err(TodoError::InvalidItems {
                action: "squash",
                range: items,
            });
        }
        let len = self.items.len();
        let Some((first, rest)) = self
            .items
            .get_mut(items.clone())
            .and_then(<[TodoItem]>::split_first_mut)
        else {
            return Err(TodoError::OutOfRange {
                index: items.end - 1,
                len,
            });
        };
        first.verb = Verb::Reword(message);
        for item in rest {
            item.verb = Verb::Squash;
        }
        Ok(())
    }

    /// Moves the item at `from` so that it ends up at index `to`, keeping its verb.
    pub fn move_item(&mut self, from: usize, to: usize) -> Result<(), TodoError> {
        self.check(from)?;
        self.check(to)?;
        let item = self.items.remove(from);
        self.items.insert(to, item);
        Ok(())
    }

    /// Makes `item` a [`Verb::Fixup`] of `target`: it moves to the end of `target`'s squash
    /// group (after `target` and the commits already melding into it).
    pub fn fixup_into(&mut self, item: usize, target: usize) -> Result<(), TodoError> {
        self.check(item)?;
        self.check(target)?;
        if item == target {
            return Err(TodoError::InvalidItems {
                action: "fix up",
                range: item..item + 1,
            });
        }
        let mut moved = self.items.remove(item);
        moved.verb = Verb::Fixup;
        let target = if item < target { target - 1 } else { target };
        // The group goes on through melding commits; dropped ones do not end it.
        let mut at = target + 1;
        while self
            .verb_at(at)
            .is_some_and(|verb| verb.melds() || *verb == Verb::Drop)
        {
            at += 1;
        }
        // Dropped commits at the end of the group stay after the moved commit.
        while at > target + 1 && self.verb_at(at - 1) == Some(&Verb::Drop) {
            at -= 1;
        }
        self.items.insert(at, moved);
        Ok(())
    }

    /// Gives the commit at `item` a new message ([`Verb::Reword`]).
    pub fn reword(&mut self, item: usize, message: String) -> Result<(), TodoError> {
        self.item_mut(item)?.verb = Verb::Reword(message);
        Ok(())
    }

    /// Leaves the commit at `item` out ([`Verb::Drop`]).
    pub fn drop_item(&mut self, item: usize) -> Result<(), TodoError> {
        self.item_mut(item)?.verb = Verb::Drop;
        Ok(())
    }

    fn check(&self, index: usize) -> Result<(), TodoError> {
        if index < self.items.len() {
            Ok(())
        } else {
            Err(TodoError::OutOfRange {
                index,
                len: self.items.len(),
            })
        }
    }

    fn verb_at(&self, index: usize) -> Option<&Verb> {
        self.items.get(index).map(|item| &item.verb)
    }

    fn item_mut(&mut self, index: usize) -> Result<&mut TodoItem, TodoError> {
        let len = self.items.len();
        self.items
            .get_mut(index)
            .ok_or(TodoError::OutOfRange { index, len })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn oid(n: u8) -> Oid {
        format!("{n:040x}").parse().unwrap()
    }

    fn plan(verbs: &[Verb]) -> TodoList {
        TodoList {
            base: None,
            head: oid(99),
            items: verbs
                .iter()
                .enumerate()
                .map(|(index, verb)| TodoItem {
                    verb: verb.clone(),
                    commit: oid(u8::try_from(index).unwrap()),
                    summary: format!("c{index}").into(),
                })
                .collect(),
        }
    }

    fn order(list: &TodoList) -> Vec<(String, Verb)> {
        list.items
            .iter()
            .map(|item| (item.summary.to_string(), item.verb.clone()))
            .collect()
    }

    #[test]
    fn validation_rejects_unworkable_plans() {
        use Verb::*;
        assert_eq!(plan(&[]).validate(), Err(TodoError::NothingToDo));
        assert_eq!(plan(&[Drop, Drop]).validate(), Err(TodoError::AllDropped));
        assert_eq!(
            plan(&[Squash, Pick]).validate(),
            Err(TodoError::LeadingSquash { index: 0 })
        );
        assert_eq!(
            plan(&[Drop, Fixup, Pick]).validate(),
            Err(TodoError::LeadingSquash { index: 1 }),
            "a dropped commit gives a fixup nothing to meld into"
        );
        assert_eq!(
            plan(&[Pick, Reword(" \n".into())]).validate(),
            Err(TodoError::EmptyMessage { index: 1 })
        );
        assert_eq!(plan(&[Drop, Pick, Fixup, Squash, Edit]).validate(), Ok(()));
    }

    #[test]
    fn squash_rewords_the_first_and_melds_the_rest() {
        use Verb::*;
        let mut list = plan(&[Pick, Pick, Pick, Pick]);
        list.squash(1..3, "combined".into()).unwrap();
        assert_eq!(
            order(&list),
            [
                ("c0".into(), Pick),
                ("c1".into(), Reword("combined".into())),
                ("c2".into(), Squash),
                ("c3".into(), Pick),
            ]
        );
        assert!(list.squash(1..2, "one".into()).is_err());
        assert_eq!(
            list.squash(3..5, "x".into()),
            Err(TodoError::OutOfRange { index: 4, len: 4 })
        );
    }

    #[test]
    fn move_item_lands_at_the_target_index() {
        let mut list = plan(&[Verb::Pick, Verb::Pick, Verb::Pick]);
        list.move_item(0, 2).unwrap();
        let names: Vec<String> = order(&list).into_iter().map(|(name, _)| name).collect();
        assert_eq!(names, ["c1", "c2", "c0"]);
        list.move_item(2, 0).unwrap();
        let names: Vec<String> = order(&list).into_iter().map(|(name, _)| name).collect();
        assert_eq!(names, ["c0", "c1", "c2"]);
        assert!(list.move_item(0, 3).is_err());
    }

    #[test]
    fn fixup_into_joins_the_end_of_the_target_group() {
        use Verb::*;
        // c0 already has c1 melding into it; c3 is dropped after the group.
        let mut list = plan(&[Pick, Fixup, Pick, Drop, Pick]);
        list.fixup_into(4, 0).unwrap();
        assert_eq!(
            order(&list),
            [
                ("c0".into(), Pick),
                ("c1".into(), Fixup),
                ("c4".into(), Fixup),
                ("c2".into(), Pick),
                ("c3".into(), Drop),
            ]
        );
        // Moving down: the target's index shifts once the item is removed.
        let mut list = plan(&[Pick, Pick, Pick]);
        list.fixup_into(0, 2).unwrap();
        assert_eq!(
            order(&list),
            [
                ("c1".into(), Pick),
                ("c2".into(), Pick),
                ("c0".into(), Fixup)
            ]
        );
        assert!(list.fixup_into(1, 1).is_err());
    }

    #[test]
    fn reword_and_drop_set_the_verb() {
        let mut list = plan(&[Verb::Pick, Verb::Pick]);
        list.reword(0, "new".into()).unwrap();
        list.drop_item(1).unwrap();
        assert_eq!(list.items[0].verb, Verb::Reword("new".into()));
        assert_eq!(list.items[1].verb, Verb::Drop);
        assert_eq!(
            list.drop_item(2),
            Err(TodoError::OutOfRange { index: 2, len: 2 })
        );
    }
}
