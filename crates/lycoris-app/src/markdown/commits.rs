//! Which commit hashes in a text GitHub would link.
//!
//! GitHub links a 7 to 40 digit hexadecimal word only when it names a commit it has,
//! whatever its shape: `8788998` links when that commit exists and `a1b2c3d` stays text
//! when it does not. Offline, [`CommitReference::looks_like_hash`] decides by shape (its docs
//! say why that rule). When a clone of the text's repository is open in the workspace
//! ([`clone_for`]), it settles what the shape rule gets wrong in one direction: a hash the
//! shape rule leaves as text (all digits or all letters) links when it names a commit of
//! the clone.
//!
//! The clone can say that a commit exists but not that it does not. GitHub keeps every
//! commit ever pushed to a pull request (`refs/pull/*/head`), while a clone has the commits
//! of the branches it fetched: the commits of squash-merged or force-pushed pull requests
//! are gone from it but still linked on GitHub. Measured on a busy repository's 59,000
//! bodies against an up-to-date clone, linking only what the clone has made 15,000 of them
//! differ from GitHub (they reference pull request commits); so a hash the clone lacks keeps
//! the shape rule's answer.
//!
//! Only references to the text's own repository are looked up (`8788998`, and
//! `owner/repo@8788998` naming that repository); a reference to another repository keeps
//! the shape rule, as does every reference when the lookup fails. The candidates of one
//! render ([`lycoris_markdown::parse_unverified`]) are looked up together in one pass over the
//! clone's object database ([`Repository::commits_exist`], in process, no subprocess;
//! [`verify`]), and the answers are cached per repository: a
//! commit that exists stays known for the rest of the run; a hash that names none is asked
//! about again after [`MISSING_FOR`], since a fetch may bring its commit.
//!
//! # Threading
//!
//! [`clone_for`] reads workspace entities on the UI thread and does no I/O. [`verify`] reads
//! the object database and blocks: it runs inside the background render task. The cache is a process-wide
//! mutex held only to read or record answers, never across the git call.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use gpui::App;
use lycoris_git::{GitError, Repository};
use lycoris_markdown::{CommitReference, Document};
use parking_lot::Mutex;

use super::LinkContext;
use crate::AppState;

/// How long a hash that names no commit is remembered before the clone is asked again.
pub(crate) const MISSING_FOR: Duration = Duration::from_secs(60);

/// The most answers remembered for one repository; past it the repository's answers are
/// dropped and asked for again (a typical session remembers a few hundred).
const MAX_ANSWERS: usize = 50_000;

/// The clone of `context`'s repository open in the workspace, if one is: a repository with
/// any remote (not only `origin`; a fork's `upstream` counts) naming the same host, owner
/// and name. Reads entities only.
pub(crate) fn clone_for(context: &LinkContext, cx: &App) -> Option<Arc<Repository>> {
    let state = cx.try_global::<AppState>()?;
    state
        .workspace
        .read(cx)
        .repositories()
        .iter()
        .find_map(|model| {
            let model = model.read(cx);
            let names_context = model.snapshot()?.remotes.iter().any(|remote| {
                [&remote.fetch_url, &remote.push_url]
                    .into_iter()
                    .filter_map(|url| lycoris_git::parse_remote_url(url.as_ref()))
                    .any(|named| {
                        named.host.eq_ignore_ascii_case(&context.host)
                            && named.owner.eq_ignore_ascii_case(&context.owner)
                            && named.name.eq_ignore_ascii_case(&context.repo)
                    })
            });
            names_context.then(|| model.repository().cloned()).flatten()
        })
}

/// Keeps the commit references of `document` that GitHub would link and turns the rest back
/// into text: those that [look like a hash](CommitReference::looks_like_hash), and those to
/// `context`'s own repository that name a commit of `clone`. `document` comes from
/// [`lycoris_markdown::parse_unverified`]. Blocks on git; call it off the UI thread.
pub(crate) fn verify(document: &mut Document, context: &LinkContext, clone: Option<&Repository>) {
    let own = |commit: &CommitReference| {
        commit.repository.as_ref().is_none_or(|repository| {
            repository.owner.eq_ignore_ascii_case(&context.owner)
                && repository.name.eq_ignore_ascii_case(&context.repo)
        })
    };
    // Only the hashes the shape rule refuses can change the answer.
    let existing = clone
        .and_then(|clone| {
            let wanted: Vec<&str> = document
                .commits()
                .into_iter()
                .filter(|commit| own(commit) && !commit.looks_like_hash())
                .map(|commit| commit.sha.as_str())
                .collect();
            existing_commits(clone, &wanted, Instant::now())
                .inspect_err(
                    |error| tracing::debug!(%error, "commit hashes could not be looked up"),
                )
                .ok()
        })
        .unwrap_or_default();
    document.retain_commits(|commit| {
        commit.looks_like_hash() || (own(commit) && existing.contains(&commit.sha))
    });
}

/// What one repository's clone said about hashes, as written in text.
#[derive(Default)]
struct Answers {
    /// Hashes that name exactly one commit.
    found: HashSet<String>,
    /// Hashes that named no commit (or several), and when the clone said so.
    missing: HashMap<String, Instant>,
}

impl Answers {
    /// The hashes of `wanted` with no fresh answer at `now`, without duplicates.
    fn unanswered<'s>(&self, wanted: &[&'s str], now: Instant) -> Vec<&'s str> {
        let mut unanswered: Vec<&str> = wanted
            .iter()
            .copied()
            .filter(|sha| {
                !self.found.contains(*sha)
                    && self
                        .missing
                        .get(*sha)
                        .is_none_or(|&when| now.saturating_duration_since(when) >= MISSING_FOR)
            })
            .collect();
        unanswered.sort_unstable();
        unanswered.dedup();
        unanswered
    }

    fn record(&mut self, sha: &str, exists: bool, now: Instant) {
        if self.found.len() + self.missing.len() >= MAX_ANSWERS {
            *self = Answers::default();
        }
        if exists {
            self.missing.remove(sha);
            self.found.insert(sha.to_owned());
        } else {
            self.missing.insert(sha.to_owned(), now);
        }
    }
}

/// Every repository's answers, by its common git directory (shared by its worktrees).
static ANSWERS: LazyLock<Mutex<HashMap<PathBuf, Answers>>> = LazyLock::new(Mutex::default);

/// The hashes of `wanted` that name a commit in `clone`, asking git only about those with no
/// fresh answer cached.
fn existing_commits(
    clone: &Repository,
    wanted: &[&str],
    now: Instant,
) -> Result<HashSet<String>, GitError> {
    let key = clone.layout().common_dir.clone();
    let unanswered = {
        let answers = ANSWERS.lock();
        answers.get(&key).map_or_else(
            || Answers::default().unanswered(wanted, now),
            |a| a.unanswered(wanted, now),
        )
    };
    let looked_up = if unanswered.is_empty() {
        Vec::new()
    } else {
        clone.commits_exist(&unanswered)?
    };
    let mut answers = ANSWERS.lock();
    let answers = answers.entry(key).or_default();
    for (sha, exists) in unanswered.iter().zip(looked_up) {
        answers.record(sha, exists, now);
    }
    Ok(wanted
        .iter()
        .filter(|sha| answers.found.contains(**sha))
        .map(|sha| (*sha).to_owned())
        .collect())
}

#[cfg(test)]
mod tests {
    use lycoris_git::{GitEnv, RepositoryOptions};
    use lycoris_testkit::TestRepo;

    use super::*;

    fn open(repo: &TestRepo) -> Repository {
        Repository::discover_with(
            repo.path(),
            RepositoryOptions {
                env: GitEnv::hermetic(repo.home()),
                ..RepositoryOptions::default()
            },
        )
        .unwrap()
    }

    fn context() -> LinkContext {
        LinkContext::new("github.com", "acme", "widgets")
    }

    /// The commit hashes `markdown` links once verified against `clone`.
    fn linked(markdown: &str, clone: Option<&Repository>) -> Vec<String> {
        let mut document = lycoris_markdown::parse_unverified(markdown);
        verify(&mut document, &context(), clone);
        document.commits().iter().map(ToString::to_string).collect()
    }

    #[test]
    fn a_clone_links_the_hashes_of_its_commits_that_the_shape_rule_refuses() {
        // Commit dates are fixed, so these hashes are the same on every run. Commit until one
        // abbreviates to a hash the shape rule leaves as text (all digits or all letters);
        // about one in twenty-four does.
        let repo = TestRepo::script("write a.txt 0\ncommit c0");
        let mut unusual = None;
        for round in 1..200 {
            repo.run(&format!("write a.txt {round}\ncommit c{round}"));
            let sha = repo.rev_parse("HEAD");
            let short = &sha[..7];
            if short.bytes().all(|b| b.is_ascii_digit())
                || short.bytes().all(|b| b.is_ascii_alphabetic())
            {
                unusual = Some(sha);
                break;
            }
        }
        let unusual = unusual.expect("a hash of one shape within 200 commits");
        let short = &unusual[..7];
        let first = repo.rev_parse("HEAD~1");
        let missing = if unusual.starts_with("abc1234") {
            "abc1235"
        } else {
            "abc1234"
        };
        let clone = open(&repo);
        let markdown = format!(
            "{short} and acme/widgets@{short} and other/repo@{short} and {first} and {missing} \
             and deadbeef and 0000000"
        );

        assert_eq!(
            linked(&markdown, Some(&clone)),
            [
                short.to_owned(),
                format!("acme/widgets@{short}"),
                // Mixed hashes link as offline, whether the clone has them or not: it lacks
                // the pull request commits GitHub keeps.
                first.clone(),
                missing.to_owned(),
            ]
        );
        assert_eq!(
            linked(&markdown, None),
            [first, missing.to_owned()],
            "without a clone, only mixed hashes"
        );
    }

    #[test]
    fn a_lookup_that_fails_falls_back_to_the_offline_rule() {
        let repo = TestRepo::script("write a.txt one\ncommit first");
        let clone = open(&repo);
        std::fs::remove_dir_all(repo.path().join(".git")).unwrap();
        assert_eq!(linked("1234567 and a1b2c3d", Some(&clone)), ["a1b2c3d"]);
    }

    #[test]
    fn answers_are_cached_and_missing_ones_asked_again_later() {
        let now = Instant::now();
        let mut answers = Answers::default();
        answers.record("a1b2c3d", true, now);
        answers.record("bbbbbbb", false, now);
        assert_eq!(
            answers.unanswered(&["a1b2c3d", "bbbbbbb", "ccccccc", "ccccccc"], now),
            ["ccccccc"]
        );
        let later = now + MISSING_FOR;
        assert_eq!(
            answers.unanswered(&["a1b2c3d", "bbbbbbb"], later),
            ["bbbbbbb"],
            "a missing commit may have been fetched since"
        );
    }
}
