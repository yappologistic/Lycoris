//! Reads that look something up for navigation and comparisons: the merge base of two
//! commits, the commit a revision names, which hashes in a text name commits, the paths in
//! the index and the branches checked out most recently.
//!
//! Each one is a single short read: `resolve_commit` asks git itself (so every revision
//! syntax and every edge case is git's); `merge_base`, `merge_bases`, `commits_exist`,
//! `files` and `recent_branches` read the commit-graph, object database, index and `HEAD`
//! reflog in process (`merge_base` asks git when the commit-graph cannot answer).

use std::collections::HashSet;

use bstr::{BString, ByteSlice as _};

use crate::graph::{HybridGraph, peel_to_commit};
use crate::{GitError, Head, Interrupt, Oid, Output, Repository};

/// What git writes into the `HEAD` reflog when `checkout` or `switch` moves to another
/// branch or commit: `checkout: moving from <old> to <new>`.
const CHECKOUT_PREFIX: &[u8] = b"checkout: moving from ";

impl Repository {
    /// Whether each of `hashes` (full or abbreviated hexadecimal object ids, 4 to 40 digits)
    /// names exactly one commit, in order, as `git cat-file --batch-check` answers
    /// `<hash>^{commit}`: a tag is peeled to its commit, a tree or a blob is not a commit, and
    /// a prefix several objects share counts when exactly one of them is a commit (git's
    /// commit-ish disambiguation). Anything that is not 4 to 40 hex digits is `false`. Only
    /// objects are looked at, never ref names. One in-process pass over the object database
    /// for the whole batch (no subprocess), for resolving commit links in Markdown. Blocks.
    pub fn commits_exist(&self, hashes: &[&str]) -> Result<Vec<bool>, GitError> {
        let repo = self.gix();
        hashes
            .iter()
            .map(|hash| names_one_commit(&repo, hash))
            .collect()
    }

    /// The best common ancestor of `a` and `b`, as `git merge-base a b` picks it, or `None`
    /// when the two histories share no commit. With several equally good bases (criss-cross
    /// merges) git's choice is returned. Runs in process through the hybrid commit-graph when
    /// git would use the graph too, and asks `git merge-base --all` otherwise. Blocks.
    pub fn merge_base(&self, a: Oid, b: Oid) -> Result<Option<Oid>, GitError> {
        Ok(self.merge_bases(a, b)?.into_iter().next())
    }

    /// All maximal common ancestors of `a` and `b`, in `git merge-base --all a b` order
    /// (descending committer timestamp with git's traversal tie-break), or empty when the two
    /// histories share no commit. Runs in process through the hybrid commit-graph when git
    /// would use the graph too; otherwise (no graph, `core.commitGraph=false`, replace refs,
    /// legacy `info/grafts`, a shallow clone, unusable generations) asks
    /// `git merge-base --all`. Blocks.
    pub fn merge_bases(&self, a: Oid, b: Oid) -> Result<Vec<Oid>, GitError> {
        let repo = self.gix();
        let has_grafts = repo.common_dir().join("info").join("grafts").exists();
        let is_shallow = repo.is_shallow().unwrap_or(true);
        if has_grafts || is_shallow {
            return self.merge_bases_from_git(a, b);
        }
        if let Some(mut hybrid) = HybridGraph::open(&repo) {
            let a_commit = peel_to_commit(&repo, Some(hybrid.commit_graph()), a)?;
            let b_commit = peel_to_commit(&repo, Some(hybrid.commit_graph()), b)?;
            if let Ok(bases) = hybrid.merge_bases(a_commit, b_commit, &Interrupt::new())? {
                return Ok(bases);
            }
        }
        // Without a usable commit-graph git answers: gix's `merge_bases_many` can return a
        // base that is an ancestor of another (a redundant, wrong first answer) on histories
        // with equal commit times, and git's date-ordered walk decides the order of ties.
        self.merge_bases_from_git(a, b)
    }

    /// `git merge-base --all <a> <b>`, used whenever the hybrid commit-graph cannot answer.
    fn merge_bases_from_git(&self, a: Oid, b: Oid) -> Result<Vec<Oid>, GitError> {
        let output = self
            .git()
            // Where git would use a commit-graph, `HybridGraph` found it unusable.
            .config("core.commitGraph", "false")
            .args(["merge-base", "--all", "--end-of-options"])
            .arg(a.to_string())
            .arg(b.to_string())
            .background_read()
            .run(&Interrupt::new())?;
        // Exit 1 with no output means "no common ancestor"; anything else that fails is an
        // error (an unknown object, a broken repository).
        if output.code() == Some(1) && output.stdout.trim_ascii().is_empty() {
            return Ok(Vec::new());
        }
        let output = output.ensure_success()?;
        output
            .stdout
            .lines()
            .filter(|line| !line.is_empty())
            .map(|line| {
                line.to_str()
                    .ok()
                    .and_then(|text| text.parse().ok())
                    .ok_or_else(|| GitError::Parse {
                        command: output.command.clone(),
                        detail: format!("{:?} is not an object id", line.as_bstr()),
                    })
            })
            .collect()
    }

    /// The commit `spec` names (`main`, `HEAD~3`, `v1.0`, an abbreviated id, `origin/x@{1}`,
    /// ...): `git rev-parse --verify --quiet --end-of-options <spec>^{commit}`. A tag is
    /// peeled to its commit. `None` when `spec` names nothing, is ambiguous, or names an
    /// object that is not a commit (a tree, a blob). Blocks.
    ///
    /// Named `resolve_commit` because [`Repository::resolve`] resolves conflicts.
    pub fn resolve_commit(&self, spec: &str) -> Result<Option<Oid>, GitError> {
        let output = self
            .git()
            .args(["rev-parse", "--verify", "--quiet", "--end-of-options"])
            .arg(format!("{spec}^{{commit}}"))
            .background_read()
            .run(&Interrupt::new())?;
        // `--verify --quiet` exits 1 for anything that does not name exactly one commit
        // (unknown, ambiguous, the wrong object type); other failures are errors.
        if !output.success() {
            return match output.code() {
                Some(1) if output.stdout.trim_ascii().is_empty() => Ok(None),
                _ => Err(output.into_failure()),
            };
        }
        parse_oid(&output).map(Some)
    }

    /// The paths in the index, sorted and without duplicates: `git ls-files --deduplicate`.
    /// An unmerged path is listed once (not once per stage); submodules and intent-to-add
    /// entries are listed like files.
    ///
    /// A background read of the index file, no subprocess; `interrupt` stops it with
    /// [`GitError::Cancelled`]. Blocks. An index that holds whole folders as one entry (a sparse
    /// index) is asked of git, which lists their files.
    pub fn files(&self, interrupt: &Interrupt) -> Result<Vec<BString>, GitError> {
        /// How many entries are copied between two looks at the interrupt flag.
        const CHECK_EVERY: usize = 4096;
        let repo = self.gix();
        let index = repo
            .index_or_empty()
            .map_err(|error| GitError::gix("cannot read the index", error))?;
        if index.is_sparse() {
            let output = self
                .git()
                .args(["ls-files", "-z", "--deduplicate"])
                .background_read()
                .run(interrupt)?
                .ensure_success()?;
            return Ok(output
                .stdout
                .split_str("\0")
                .filter(|path| !path.is_empty())
                .map(BString::from)
                .collect());
        }
        let mut files: Vec<BString> = Vec::with_capacity(index.entries().len());
        for (count, entry) in index.entries().iter().enumerate() {
            if count % CHECK_EVERY == 0 && interrupt.is_interrupted() {
                return Err(GitError::Cancelled {
                    what: "listing the index".to_owned(),
                });
            }
            let path = entry.path(&index);
            // Entries are sorted by path, then stage, so an unmerged path's stages follow
            // each other.
            if files.last().is_none_or(|last| last.as_bstr() != path) {
                files.push(path.to_owned());
            }
        }
        Ok(files)
    }

    /// Up to `limit` local branches, most recently checked out first, read from the `HEAD`
    /// reflog: the branch each checkout moved away from, newest checkout first, the way git
    /// resolves `@{-1}`, `@{-2}`, ... Only branches that still exist are listed, each once,
    /// and the current branch is left out. A repository without a `HEAD` reflog (reflogs
    /// disabled, or nothing checked out yet) has none. Short names (`topic`, not
    /// `refs/heads/topic`). Blocks.
    pub fn recent_branches(&self, limit: usize) -> Result<Vec<BString>, GitError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let current = match self.head()? {
            Head::Branch { name, .. } | Head::Unborn { name } => Some(name),
            Head::Detached { .. } => None,
        };
        let repo = self.gix();
        let head = repo
            .find_reference("HEAD")
            .map_err(|error| GitError::gix("cannot read HEAD", error))?;
        let mut platform = head.log_iter();
        let Some(lines) = platform.rev().map_err(|source| GitError::ReadFile {
            path: self.layout().git_dir.join("logs/HEAD"),
            source,
        })?
        else {
            return Ok(Vec::new());
        };

        let mut seen: HashSet<BString> = HashSet::new();
        let mut recent = Vec::new();
        for line in lines {
            let line =
                line.map_err(|error| GitError::gix("cannot parse the HEAD reflog", error))?;
            let Some(from) = checked_out_from(line.message.as_bstr()) else {
                continue;
            };
            if current.as_ref().is_some_and(|name| name == from) || !seen.insert(from.to_owned()) {
                continue;
            }
            let full = format!("refs/heads/{}", from.to_str_lossy());
            let exists = repo
                .try_find_reference(full.as_str())
                .map_err(|error| GitError::gix("cannot read a branch", error))?
                .is_some();
            if exists {
                recent.push(from.to_owned());
                if recent.len() == limit {
                    break;
                }
            }
        }
        Ok(recent)
    }
}

/// The name a checkout moved away from, for a `checkout: moving from <old> to <new>` reflog
/// message; `None` for any other message. Reference names cannot contain spaces, so `<old>`
/// ends at the first space.
fn checked_out_from(message: &bstr::BStr) -> Option<&bstr::BStr> {
    let rest = message.strip_prefix(CHECKOUT_PREFIX)?;
    let (from, _to) = rest.split_once_str(" to ")?;
    (!from.is_empty()).then(|| from.as_bstr())
}

/// The object id a successful command printed.
/// Whether `hash` names exactly one commit of `repo` ([`Repository::commits_exist`]).
fn names_one_commit(repo: &gix::Repository, hash: &str) -> Result<bool, GitError> {
    if !(4..=40).contains(&hash.len()) || !hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Ok(false);
    }
    let Ok(prefix) = gix::hash::Prefix::from_hex(&hash.to_ascii_lowercase()) else {
        return Ok(false);
    };
    let failed = |error| GitError::gix(format!("cannot look up {hash}"), error);
    match repo.objects.lookup_prefix(prefix, None).map_err(failed)? {
        None => Ok(false),
        Some(Ok(id)) => is_commitish(repo, id),
        Some(Err(())) => {
            // Ambiguous: git's `^{commit}` takes the one candidate that is a commit, if only
            // one is.
            let mut candidates = HashSet::new();
            repo.objects
                .lookup_prefix(prefix, Some(&mut candidates))
                .map_err(failed)?;
            let mut commits = 0;
            for id in candidates {
                if is_commitish(repo, id)? {
                    commits += 1;
                }
            }
            Ok(commits == 1)
        }
    }
}

/// Whether the object `id` is a commit, or a tag that peels to one.
fn is_commitish(repo: &gix::Repository, id: gix::ObjectId) -> Result<bool, GitError> {
    let header = repo
        .find_header(id)
        .map_err(|error| GitError::gix(format!("cannot read {id}"), error))?;
    Ok(match header.kind() {
        gix::object::Kind::Commit => true,
        gix::object::Kind::Tag => repo
            .find_object(id)
            .is_ok_and(|tag| tag.peel_to_kind(gix::object::Kind::Commit).is_ok()),
        gix::object::Kind::Tree | gix::object::Kind::Blob => false,
    })
}

fn parse_oid(output: &Output) -> Result<Oid, GitError> {
    let text = output.stdout.trim_ascii();
    text.to_str()
        .ok()
        .and_then(|text| text.parse().ok())
        .ok_or_else(|| GitError::Parse {
            command: output.command.clone(),
            detail: format!("{:?} is not an object id", text.as_bstr()),
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checkout_messages_name_the_branch_moved_away_from() {
        assert_eq!(
            checked_out_from(b"checkout: moving from main to topic".as_bstr()),
            Some(b"main".as_bstr())
        );
        assert_eq!(
            checked_out_from(b"checkout: moving from a1b2c3d to main".as_bstr()),
            Some(b"a1b2c3d".as_bstr())
        );
        assert_eq!(checked_out_from(b"commit: second".as_bstr()), None);
        assert_eq!(
            checked_out_from(b"checkout: moving from  to x".as_bstr()),
            None
        );
    }
}
