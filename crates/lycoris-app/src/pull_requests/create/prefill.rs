//! What the create dialog fills in before the user types: the commits a pull
//! request would contain, its title and its body.
//!
//! - **Commits**: those on the head that the base lacks, `git log base...head --right-only`,
//!   newest first. [`PullCommits`] reads them from the history walk of the head (children
//!   before parents) and the merge base: a commit is the base's when it is the merge base or
//!   a parent of one of the base's, which the walk order lets it decide on first sight.
//! - **Title**: the only commit's summary, else the branch name read as words.
//! - **Body**: the first template found, else the commit list ("- summary" per commit; the
//!   only commit's message body when there is one commit). Local templates are read from the
//!   head commit at the paths GitHub looks at ([`LOCAL_TEMPLATES`]); without one, the
//!   repository's templates on GitHub are offered, with a picker when there are several.

use std::collections::HashSet;

use bstr::ByteSlice as _;
use lycoris_git::{CommitSummary, Oid};

use crate::pull_requests::context::humanize_branch;

/// Where a repository's default pull request template may live, in the order GitHub checks
/// them (with the lower-case and upper-case spellings people use).
pub(crate) const LOCAL_TEMPLATES: &[&str] = &[
    ".github/pull_request_template.md",
    ".github/PULL_REQUEST_TEMPLATE.md",
    "docs/pull_request_template.md",
    "docs/PULL_REQUEST_TEMPLATE.md",
    "pull_request_template.md",
    "PULL_REQUEST_TEMPLATE.md",
];

/// The most commits a preview lists. GitHub's own pull request pages list 250.
pub(crate) const MAX_COMMITS: usize = 250;

/// Collects a pull request's commits from the head's history walk.
#[derive(Debug)]
pub(crate) struct PullCommits {
    merge_base: Option<Oid>,
    /// Commits known to be the base's: the merge base and every parent of one.
    base: HashSet<Oid>,
    /// Parents of collected commits not seen yet; the walk can stop once this is empty.
    wanted: HashSet<Oid>,
    commits: Vec<CommitSummary>,
    started: bool,
}

impl PullCommits {
    /// A collector for the commits after `merge_base` (`None`: the histories share nothing,
    /// so every commit of the head counts).
    pub(crate) fn new(merge_base: Option<Oid>) -> PullCommits {
        PullCommits {
            merge_base,
            base: merge_base.into_iter().collect(),
            wanted: HashSet::new(),
            commits: Vec::new(),
            started: false,
        }
    }

    /// Takes the next page of the walk, in walk order. Returns whether more pages are
    /// needed.
    pub(crate) fn take(&mut self, page: &[CommitSummary]) -> bool {
        for commit in page {
            if !self.needs_more() {
                return false;
            }
            self.started = true;
            self.wanted.remove(&commit.oid);
            if self.base.contains(&commit.oid) {
                self.base.extend(commit.parents.iter().copied());
            } else {
                self.wanted.extend(commit.parents.iter().copied());
                self.commits.push(commit.clone());
            }
        }
        self.needs_more()
    }

    /// Whether the walk must go on: nothing seen yet, or a collected commit's parent is
    /// still unseen, and the list is not full.
    fn needs_more(&self) -> bool {
        let open = !self.started || !self.wanted.is_empty() || self.merge_base.is_none();
        open && self.commits.len() < MAX_COMMITS
    }

    /// The commits, newest first.
    pub(crate) fn into_commits(self) -> Vec<CommitSummary> {
        self.commits
    }
}

/// The title: the only commit's summary, else the head branch read as words.
pub(crate) fn title(commits: &[CommitSummary], branch: &str) -> String {
    match commits {
        [only] => only.summary.to_str_lossy().into_owned(),
        _ => humanize_branch(branch),
    }
}

/// The body without a template: the only commit's message body, else one line per commit,
/// oldest first (the order they will be read in).
pub(crate) fn commit_list_body(commits: &[CommitSummary], only_body: Option<&str>) -> String {
    match commits {
        [] => String::new(),
        [_] => only_body.unwrap_or_default().trim().to_owned(),
        _ => commits
            .iter()
            .rev()
            .map(|commit| format!("- {}", commit.summary.to_str_lossy()))
            .collect::<Vec<_>>()
            .join("\n"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lycoris_git::Signature;

    fn oid(n: u8) -> Oid {
        format!("{n:02x}").repeat(20).parse().unwrap()
    }

    fn commit(n: u8, parents: &[u8]) -> CommitSummary {
        CommitSummary {
            oid: oid(n),
            parents: parents.iter().map(|parent| oid(*parent)).collect(),
            summary: format!("commit {n}").into(),
            author: Signature {
                name: "Ada".into(),
                email: "ada@example.com".into(),
                time: 0,
                offset_seconds: 0,
            },
            refs: Vec::new(),
        }
    }

    fn collected(merge_base: Option<u8>, walk: &[CommitSummary]) -> Vec<u8> {
        let mut collector = PullCommits::new(merge_base.map(oid));
        collector.take(walk);
        collector
            .into_commits()
            .iter()
            .map(|commit| commit.oid.as_bytes()[0])
            .collect()
    }

    #[test]
    fn a_linear_branch_stops_at_the_merge_base() {
        // 4 → 3 → 2 (merge base) → 1
        let walk = [
            commit(4, &[3]),
            commit(3, &[2]),
            commit(2, &[1]),
            commit(1, &[]),
        ];
        assert_eq!(collected(Some(2), &walk), [4, 3]);
    }

    #[test]
    fn base_commits_merged_into_the_branch_are_left_out() {
        // The branch: 1 ← h1(10) ← M(12, parents h1 and b2(11)) ← h2(13); the base moved
        // 1 ← b2(11), and is merged into the branch, so b2 is the merge base. The walk lists
        // b2 before h1, which still counts.
        let walk = [
            commit(13, &[12]),
            commit(12, &[10, 11]),
            commit(11, &[1]),
            commit(10, &[1]),
            commit(1, &[]),
        ];
        assert_eq!(collected(Some(11), &walk), [13, 12, 10]);
    }

    #[test]
    fn unrelated_histories_list_everything() {
        let walk = [commit(2, &[1]), commit(1, &[])];
        assert_eq!(collected(None, &walk), [2, 1]);
    }

    #[test]
    fn titles_and_bodies_come_from_the_commits() {
        let one = [commit(2, &[1])];
        let two = [commit(3, &[2]), commit(2, &[1])];
        assert_eq!(title(&one, "feature/x"), "commit 2");
        assert_eq!(title(&two, "feature/fix-login"), "Fix login");
        assert_eq!(commit_list_body(&two, None), "- commit 2\n- commit 3");
        assert_eq!(commit_list_body(&one, Some("Why.\n")), "Why.");
        assert_eq!(commit_list_body(&[], None), "");
    }
}
