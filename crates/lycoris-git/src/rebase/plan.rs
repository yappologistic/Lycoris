//! `Repository::history_plan`: the [`TodoList`] for a range of the current branch, with
//! `fixup!`, `squash!` and `amend!` commits arranged as git's autosquash would.

use std::collections::HashMap;
use std::path::PathBuf;

use bstr::{BStr, BString, ByteSlice as _};

use super::{TodoError, TodoItem, TodoList, Verb};
use crate::history::find_commit;
use crate::sequencer::parse_oid_lines;
use crate::{GitError, Interrupt, Oid, Repository};

/// Why a history edit cannot be planned or carried out.
#[derive(Debug, thiserror::Error)]
pub enum PlanError {
    /// The base is not an ancestor of HEAD, so there is no range of the branch above it.
    #[error("{base} is not an ancestor of HEAD")]
    NotAnAncestor {
        /// The base given.
        base: Oid,
    },
    /// The range holds merge commits; Lycoris refuses to flatten or replay them.
    #[error("the range contains merge commits")]
    ContainsMerges {
        /// The merge commits, oldest first.
        merges: Vec<Oid>,
    },
    /// The plan fails [`TodoList::validate`].
    #[error(transparent)]
    Invalid(#[from] TodoError),
    /// The plan no longer matches the branch: HEAD moved, or the plan's commits are not exactly
    /// those of `base..HEAD`. Carrying it out would lose commits; plan again.
    #[error("the branch changed since the history edit was planned")]
    Stale,
    /// The scratch directory's path contains `'`, which cannot be quoted into the sequence
    /// editor command.
    #[error("the scratch directory {} contains a quote", path.display())]
    UnsafeScratch {
        /// The scratch directory.
        path: PathBuf,
    },
    /// The todo file could not be written to the scratch directory.
    #[error("cannot write the todo list in {}", path.display())]
    Scratch {
        /// The file.
        path: PathBuf,
        /// The I/O error.
        #[source]
        source: std::io::Error,
    },
    /// git failed.
    #[error(transparent)]
    Git(#[from] GitError),
}

/// A commit of the range with what planning needs from it.
#[derive(Clone, Debug)]
pub(super) struct RangeCommit {
    pub(super) oid: Oid,
    pub(super) summary: BString,
    pub(super) message: BString,
}

impl Repository {
    /// The plan for editing the commits above `base` on the current branch (`base..HEAD`,
    /// oldest first), every commit picked; `None` plans the whole history down to the root
    /// commit.
    ///
    /// When `rebase.autoSquash` is set, `fixup!`, `squash!` and `amend!` commits are arranged
    /// after the commits they name, as git would: a fixup becomes [`Verb::Fixup`], a squash
    /// [`Verb::Squash`], and an amend a fixup whose message replaces its target's
    /// ([`Verb::Reword`] on the target).
    ///
    /// Refuses a base that is not an ancestor of HEAD ([`PlanError::NotAnAncestor`]), a range
    /// with merge commits ([`PlanError::ContainsMerges`]) and one that holds the commit a
    /// shallow clone's history is cut at ([`GitError::NotFound`]). Read-only.
    pub fn history_plan(&self, base: Option<Oid>) -> Result<TodoList, PlanError> {
        let head = self.head_commit()?;
        if let Some(base) = base
            && !self.is_ancestor(base, head)?
        {
            return Err(PlanError::NotAnAncestor { base });
        }
        let commits = self.edit_range(base, head)?;
        let items = if self.config_flag("rebase.autoSquash")? {
            autosquash(&commits)
        } else {
            commits
                .into_iter()
                .map(|commit| TodoItem {
                    verb: Verb::Pick,
                    commit: commit.oid,
                    summary: commit.summary,
                })
                .collect()
        };
        Ok(TodoList { base, head, items })
    }

    /// The commits of `base..head` oldest first, refusing merges and a commit whose parent a
    /// shallow clone never fetched.
    pub(super) fn edit_range(
        &self,
        base: Option<Oid>,
        head: Oid,
    ) -> Result<Vec<RangeCommit>, PlanError> {
        let mut command = self
            .git()
            .args([
                "rev-list",
                "--reverse",
                "--topo-order",
                "--parents",
                "--end-of-options",
            ])
            .arg(head.to_string());
        if let Some(base) = base {
            command = command.arg(format!("^{base}"));
        }
        let output = command
            .background_read()
            .run(&Interrupt::new())?
            .ensure_success()?;
        let lines = parse_oid_lines(&output)?;
        let merges: Vec<Oid> = lines
            .iter()
            .filter(|line| line.len() > 2)
            .filter_map(|line| line.first().copied())
            .collect();
        if !merges.is_empty() {
            return Err(PlanError::ContainsMerges { merges });
        }
        let repo = self.gix();
        // Without merges the range is one line, so only its oldest commit can be the one the
        // clone is cut at. git reads that commit as a root and would write it anew without
        // its parent: the branch would lose all the history below it. A real root is fine,
        // also when git lists it with the cut-off commits (a depth that just reaches it).
        if let Some(oldest) = lines.first().and_then(|line| line.first().copied())
            && crate::diff::is_shallow_boundary(&repo, oldest)?
            && find_commit(&repo, oldest)?.parent_ids().next().is_some()
        {
            return Err(GitError::NotFound {
                what: format!("the parent of {oldest}, which this shallow clone has not fetched"),
            }
            .into());
        }
        lines
            .iter()
            .filter_map(|line| line.first().copied())
            .map(|oid| {
                let commit = find_commit(&repo, oid)?;
                let message = commit
                    .message()
                    .map_err(|error| GitError::gix(format!("cannot decode commit {oid}"), error))?;
                Ok(RangeCommit {
                    oid,
                    summary: message.summary().into_owned(),
                    message: commit.message_raw_sloppy().to_owned(),
                })
            })
            .collect()
    }
}

/// How an autosquash commit melds into its target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Melding {
    Fixup,
    Squash,
    Amend,
}

/// The subject prefixes autosquash recognizes.
const PREFIXES: [(&[u8], Melding); 3] = [
    (b"fixup! ", Melding::Fixup),
    (b"squash! ", Melding::Squash),
    (b"amend! ", Melding::Amend),
];

/// Arranges `commits` as git's autosquash does (`todo_list_rearrange_squash` in git's
/// `sequencer.c`): each `fixup!`/`squash!`/`amend!` commit moves after the commit it names
/// and melds into it, in the order those commits appear.
///
/// The name after the prefixes (repeated prefixes are skipped) is matched, in order, against
/// the subject of an earlier commit that is not itself melding, against an earlier commit's id
/// prefix, and as a prefix of an earlier commit's subject. Unmatched commits stay picks where
/// they are.
pub(super) fn autosquash(commits: &[RangeCommit]) -> Vec<TodoItem> {
    let count = commits.len();
    // `next[i]`: the commit melding into the group right after `i`; `tail[i]`: the last
    // commit melding into root `i` so far. Indices into `commits`.
    let mut next: Vec<Option<usize>> = vec![None; count];
    let mut tail: Vec<Option<usize>> = vec![None; count];
    let mut melding: Vec<Option<Melding>> = vec![None; count];
    let mut by_subject: HashMap<&BStr, usize> = HashMap::new();
    for (index, commit) in commits.iter().enumerate() {
        let earlier = commits.get(..index).unwrap_or_default();
        let target = melding_prefix(&commit.summary).and_then(|(kind, name)| {
            by_subject
                .get(name)
                .copied()
                .or_else(|| by_id_prefix(earlier, name))
                .or_else(|| {
                    earlier
                        .iter()
                        .position(|other| other.summary.starts_with(name))
                })
                .map(|target| (kind, target))
        });
        let Some((kind, target)) = target else {
            by_subject.entry(commit.summary.as_bstr()).or_insert(index);
            continue;
        };
        if let Some(slot) = melding.get_mut(index) {
            *slot = Some(kind);
        }
        let after = tail.get(target).copied().flatten().unwrap_or(target);
        let following = next.get(after).copied().flatten();
        set(&mut next, index, following);
        set(&mut next, after, Some(index));
        set(&mut tail, target, Some(index));
    }

    let mut items: Vec<TodoItem> = Vec::with_capacity(count);
    for root in 0..count {
        if melding.get(root).copied().flatten().is_some() {
            continue;
        }
        let group_start = items.len();
        let mut current = Some(root);
        while let Some(index) = current {
            let Some(commit) = commits.get(index) else {
                break;
            };
            let verb = match melding.get(index).copied().flatten() {
                None => Verb::Pick,
                Some(Melding::Fixup) => Verb::Fixup,
                Some(Melding::Squash) => Verb::Squash,
                Some(Melding::Amend) => {
                    // The amend's message replaces the group's (git's `fixup -C`).
                    let body = amend_message(&commit.message);
                    if let Some(root_item) = items.get_mut(group_start)
                        && !body.trim().is_empty()
                    {
                        root_item.verb = Verb::Reword(body.to_str_lossy().into_owned());
                    }
                    Verb::Fixup
                }
            };
            items.push(TodoItem {
                verb,
                commit: commit.oid,
                summary: commit.summary.clone(),
            });
            current = next.get(index).copied().flatten();
        }
    }
    items
}

fn set(slots: &mut [Option<usize>], index: usize, value: Option<usize>) {
    if let Some(slot) = slots.get_mut(index) {
        *slot = value;
    }
}

/// The melding kind of the first prefix of `subject` and the name after all its prefixes.
fn melding_prefix(subject: &[u8]) -> Option<(Melding, &BStr)> {
    let strip = |text: &[u8]| -> Option<(Melding, usize)> {
        PREFIXES
            .iter()
            .find(|(prefix, _)| text.starts_with(prefix))
            .map(|&(prefix, kind)| (kind, prefix.len()))
    };
    let (kind, skip) = strip(subject)?;
    let mut rest = subject.get(skip..).unwrap_or_default();
    loop {
        rest = rest.trim_start();
        match strip(rest) {
            Some((_, skip)) => rest = rest.get(skip..).unwrap_or_default(),
            None => break,
        }
    }
    Some((kind, rest.as_bstr()))
}

/// The earlier commit whose id starts with `name`, if `name` looks like an abbreviated id and
/// exactly one commit matches.
fn by_id_prefix(earlier: &[RangeCommit], name: &BStr) -> Option<usize> {
    let name = name.to_str().ok()?;
    if name.len() < 4 || !name.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let name = name.to_ascii_lowercase();
    let mut matches = earlier
        .iter()
        .enumerate()
        .filter(|(_, commit)| commit.oid.to_string().starts_with(&name));
    let (index, _) = matches.next()?;
    matches.next().is_none().then_some(index)
}

/// The message an `amend!` commit gives its target: everything after its first paragraph
/// (the `amend! <subject>` line) and the blank lines that follow it.
fn amend_message(message: &[u8]) -> &BStr {
    let mut offset = 0;
    // The first paragraph, then the blank lines after it.
    let mut in_subject = true;
    for line in message.lines_with_terminator() {
        let blank = line.trim().is_empty();
        if in_subject && blank {
            in_subject = false;
        } else if !in_subject && !blank {
            break;
        }
        offset += line.len();
    }
    message.get(offset..).unwrap_or_default().as_bstr()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn commits(subjects: &[&str]) -> Vec<RangeCommit> {
        subjects
            .iter()
            .enumerate()
            .map(|(index, subject)| RangeCommit {
                oid: format!("{:02x}{}", index + 0xa0, "0".repeat(38))
                    .parse()
                    .unwrap(),
                summary: (*subject).into(),
                message: format!("{subject}\n").into(),
            })
            .collect()
    }

    fn arranged(subjects: &[&str]) -> Vec<String> {
        autosquash(&commits(subjects))
            .iter()
            .map(|item| {
                let verb = match &item.verb {
                    Verb::Pick => "pick".to_owned(),
                    Verb::Fixup => "fixup".to_owned(),
                    Verb::Squash => "squash".to_owned(),
                    Verb::Reword(message) => format!("reword({message})"),
                    other => format!("{other:?}"),
                };
                format!("{verb} {}", item.summary)
            })
            .collect()
    }

    #[test]
    fn melding_commits_follow_their_targets_in_order() {
        assert_eq!(
            arranged(&["A", "B", "fixup! A", "squash! B", "C", "fixup! A"]),
            [
                "pick A",
                "fixup fixup! A",
                "fixup fixup! A",
                "pick B",
                "squash squash! B",
                "pick C"
            ]
        );
    }

    #[test]
    fn names_match_by_subject_then_id_then_subject_prefix() {
        assert_eq!(
            arranged(&["Add parser", "Add", "fixup! Add"]),
            ["pick Add parser", "pick Add", "fixup fixup! Add"],
            "an exact subject wins over a prefix"
        );
        assert_eq!(
            arranged(&["Add parser", "fixup! Add pa"]),
            ["pick Add parser", "fixup fixup! Add pa"]
        );
        // Ids of the fixture commits start with a0, a1, ...
        assert_eq!(
            arranged(&["One", "Two", "fixup! a0000"]),
            ["pick One", "fixup fixup! a0000", "pick Two"]
        );
        assert_eq!(
            arranged(&["One", "fixup! Unknown"]),
            ["pick One", "pick fixup! Unknown"]
        );
    }

    #[test]
    fn repeated_prefixes_name_the_original_commit() {
        assert_eq!(
            arranged(&["A", "B", "fixup! fixup! A"]),
            ["pick A", "fixup fixup! fixup! A", "pick B"]
        );
    }

    #[test]
    fn an_amend_rewords_its_target() {
        let mut list = commits(&["A", "B", "amend! A"]);
        if let Some(amend) = list.get_mut(2) {
            amend.message = "amend! A\n\nA, better\n\nWith a body\n".into();
        }
        let items = autosquash(&list);
        let verbs: Vec<&Verb> = items.iter().map(|item| &item.verb).collect();
        assert_eq!(
            verbs,
            [
                &Verb::Reword("A, better\n\nWith a body\n".into()),
                &Verb::Fixup,
                &Verb::Pick
            ]
        );
    }

    #[test]
    fn amend_message_skips_the_subject_paragraph() {
        assert_eq!(
            amend_message(b"amend! A\n\n\nNew\n\nBody\n"),
            "New\n\nBody\n"
        );
        assert_eq!(amend_message(b"amend! A\n"), "");
    }
}
