//! The editor's preview: the commits a plan produces, oldest first.

use bstr::ByteSlice as _;
use lycoris_git::{Oid, TodoList, Verb};

/// One commit the plan will produce.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResultCommit {
    /// The commit it starts from (the first of its squash group).
    pub commit: Oid,
    /// Its subject: the new message's first line for a reword, else the original subject.
    pub summary: String,
    /// How many later commits meld into it (squash and fixup).
    pub melded: usize,
    /// Whether the edit stops after it so it can be amended.
    pub stops: bool,
}

/// The commits `plan` produces: dropped commits disappear, squashed and fixed-up commits fold
/// into the commit above them, the rest stay in plan order.
pub fn resulting_commits(plan: &TodoList) -> Vec<ResultCommit> {
    let mut result: Vec<ResultCommit> = Vec::new();
    for item in &plan.items {
        match &item.verb {
            Verb::Drop => {}
            Verb::Squash | Verb::Fixup => {
                // A meld with nothing above it is a validation error the editor shows; the
                // preview simply leaves it out.
                if let Some(last) = result.last_mut() {
                    last.melded += 1;
                }
            }
            verb => result.push(ResultCommit {
                commit: item.commit,
                summary: match verb {
                    Verb::Reword(message) => message.lines().next().unwrap_or_default().to_owned(),
                    _ => item.summary.to_str_lossy().into_owned(),
                },
                melded: 0,
                stops: *verb == Verb::Edit,
            }),
        }
    }
    result
}

/// The commits of the squash group that starts at item `index`: the item itself and the
/// commits melding into it, skipping dropped ones; empty when that item is dropped or melds
/// into an earlier one.
pub fn group_members(plan: &TodoList, index: usize) -> Vec<Oid> {
    let Some(first) = plan.items.get(index) else {
        return Vec::new();
    };
    if first.verb == Verb::Drop || first.verb.melds() {
        return Vec::new();
    }
    let melded = plan
        .items
        .iter()
        .skip(index + 1)
        .take_while(|item| item.verb == Verb::Drop || item.verb.melds())
        .filter(|item| item.verb.melds())
        .map(|item| item.commit);
    std::iter::once(first.commit).chain(melded).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use lycoris_git::TodoItem;

    fn plan(verbs: &[Verb]) -> TodoList {
        let oid = |n: usize| -> Oid { format!("{n:040x}").parse().unwrap() };
        TodoList {
            base: None,
            head: oid(99),
            items: verbs
                .iter()
                .enumerate()
                .map(|(index, verb)| TodoItem {
                    verb: verb.clone(),
                    commit: oid(index),
                    summary: format!("c{index}").into(),
                })
                .collect(),
        }
    }

    fn summaries(plan: &TodoList) -> Vec<(String, usize, bool)> {
        resulting_commits(plan)
            .into_iter()
            .map(|commit| (commit.summary, commit.melded, commit.stops))
            .collect()
    }

    #[test]
    fn drops_vanish_melds_fold_and_rewords_rename() {
        use Verb::*;
        let plan = plan(&[
            Pick,
            Squash,
            Drop,
            Fixup,
            Reword("new subject\n\nbody".into()),
            Edit,
        ]);
        assert_eq!(
            summaries(&plan),
            [
                ("c0".into(), 2, false),
                ("new subject".into(), 0, false),
                ("c5".into(), 0, true),
            ]
        );
    }

    #[test]
    fn a_group_is_its_first_commit_and_the_commits_melding_into_it() {
        use Verb::*;
        let plan = plan(&[Pick, Fixup, Drop, Squash, Pick, Fixup]);
        let commits = |indices: &[usize]| -> Vec<Oid> {
            indices
                .iter()
                .map(|&index| plan.items[index].commit)
                .collect()
        };
        assert_eq!(group_members(&plan, 0), commits(&[0, 1, 3]));
        assert_eq!(group_members(&plan, 4), commits(&[4, 5]));
        assert_eq!(group_members(&plan, 1), []);
        assert_eq!(group_members(&plan, 2), []);
        assert_eq!(group_members(&plan, 9), []);
    }

    #[test]
    fn a_leading_meld_has_nothing_to_fold_into() {
        use Verb::*;
        assert_eq!(summaries(&plan(&[Fixup, Pick])), [("c1".into(), 0, false)]);
    }
}
