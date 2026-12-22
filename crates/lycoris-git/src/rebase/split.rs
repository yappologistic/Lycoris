//! `Repository::split_commit`: one commit of the current branch becomes two.
//!
//! The caller names what goes into the *first* commit ([`SplitPart`]: whole files, or lines of
//! a file as a patch from `lycoris_diff::selection_patch`); everything else of the original
//! commit is the second one. Nothing is checked out and nothing is replayed as a patch:
//!
//! 1. The first commit's tree is built in a scratch index: the parent's tree, plus the parts.
//! 2. The second commit has the original commit's own tree, whatever the parts were, so the
//!    two together are the original byte for byte (a mode change, a binary file or a
//!    submodule that no part names is simply part of the second commit).
//! 3. Each commit above is made again with the tree it had, on its new parent. No tree is
//!    merged, so there is never a conflict.
//! 4. `HEAD`'s branch moves to the new tip with a compare-and-swap `update-ref`.
//!
//! The new tip has the old tip's tree, so the index and the working tree (local changes,
//! staged or not, included) are still right and are never read or written, here or in another
//! worktree that has the same branch checked out. Until the last step only new objects
//! exist: whatever fails before it leaves the branch where it was.
//!
//! Authors, author dates and the messages of the commits above are kept (`commit-tree`, as
//! `pick_onto` uses it); commits are signed when `commit.gpgSign` is set. Hooks do not run:
//! the content was committed before. Notes follow the rewritten commits as `notes.rewrite*`
//! says for a rebase. Other branches and tags in the range keep the old commits, as after any
//! history edit.

use std::collections::HashMap;

use bstr::{BStr, BString, ByteSlice as _};

use super::PlanError;
use crate::diff::EMPTY_TREE;
use crate::pick_onto::parse_oid;
use crate::stash::ScratchIndex;
use crate::{GitEnv, GitError, Interrupt, Oid, Operation, Repository};

/// The mode git's index input uses for "remove this path".
const REMOVED: &str = "000000";

/// Something of the original commit that goes into the first of the two.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SplitPart {
    /// Everything the commit did to one file: content, mode, addition, deletion, rename.
    /// Right for any kind of file (binary, symlink, submodule).
    File {
        /// The path before the commit; `None` for a file it added.
        old_path: Option<BString>,
        /// The path after the commit; `None` for a file it deleted.
        new_path: Option<BString>,
    },
    /// Some lines of one text file: `selection_patch(.., PatchMode::Stage)` of the commit's
    /// own diff of that file. A rename goes with the lines; a mode change does not.
    Lines {
        /// The patch.
        patch: Vec<u8>,
    },
}

/// The message of one of the two commits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SplitMessage {
    /// The original commit's, byte for byte, in the encoding it was written in.
    Original,
    /// This text, tidied as git tidies a commit message (trailing blanks, extra blank lines).
    /// Lines starting with `#` are kept.
    Text(String),
}

/// What to split and how.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SplitRequest {
    /// The commit to split, on the current branch.
    pub commit: Oid,
    /// What goes into the first commit; the rest goes into the second.
    pub first: Vec<SplitPart>,
    /// The first commit's message.
    pub first_message: SplitMessage,
    /// The second commit's message.
    pub second_message: SplitMessage,
}

/// What [`Repository::split_commit`] did. Every outcome but [`Done`](Self::Done) left the
/// repository as it was.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SplitOutcome {
    /// The two commits took the original's place.
    Done {
        /// The first commit.
        first: Oid,
        /// The second commit, whose tree is the original's.
        second: Oid,
        /// The new `HEAD` commit: `second`, or the last commit above it.
        head: Oid,
    },
    /// The parts change nothing: the first commit would be empty.
    EmptyFirst,
    /// The parts are the whole commit: the second commit would be empty.
    EmptySecond,
    /// One of the messages is blank.
    EmptyMessage,
    /// The commit is a merge: its change is not one diff that could be divided.
    IsMerge,
    /// A merge, rebase or similar is in progress.
    OperationInProgress,
    /// The branch moved while the commits were being made.
    BranchMoved,
}

impl Repository {
    /// Splits `request.commit` into two commits and puts the commits above it back on top
    /// (module docs).
    ///
    /// [`PlanError::NotAnAncestor`] when the commit is not on the current branch,
    /// [`PlanError::ContainsMerges`] when a merge lies above it, and [`GitError::NotFound`]
    /// for a commit whose parent a shallow clone never fetched. A part that is not the
    /// commit's own change is git's failure to apply it.
    ///
    /// Destructive: the write queue records an oplog entry first (`OpKind::HistoryEdit` with
    /// `CaptureScope::new()`), and undoing it moves only the branch.
    pub fn split_commit(&self, request: &SplitRequest) -> Result<SplitOutcome, PlanError> {
        if self.operation()? != Operation::None {
            return Ok(SplitOutcome::OperationInProgress);
        }
        let target = request.commit;
        let head = self.head_commit()?;
        if !self.is_ancestor(target, head)? {
            return Err(PlanError::NotAnAncestor { base: target });
        }
        // Read as a root it would be split into two commits without the history below it.
        if crate::diff::is_shallow_boundary(&self.gix(), target)? {
            return Err(GitError::NotFound {
                what: format!("the parent of {target}, which this shallow clone has not fetched"),
            }
            .into());
        }
        let original = self.raw_commit(target)?;
        if original.parents.len() > 1 {
            return Ok(SplitOutcome::IsMerge);
        }
        let base = original.parents.first().copied();
        let above: Vec<Oid> = self
            .edit_range(base, head)?
            .into_iter()
            .map(|commit| commit.oid)
            .skip_while(|&oid| oid != target)
            .skip(1)
            .collect();

        let base_tree = match base {
            Some(base) => self.tree_of(base)?.to_string(),
            None => EMPTY_TREE.to_owned(),
        };
        let first_tree = self.tree_with_parts(&base_tree, target, &request.first)?;
        if first_tree.to_string() == base_tree {
            return Ok(SplitOutcome::EmptyFirst);
        }
        if first_tree == original.tree {
            return Ok(SplitOutcome::EmptySecond);
        }
        let mut sources = Vec::with_capacity(2);
        for message in [&request.first_message, &request.second_message] {
            let mut source = original.clone();
            if let SplitMessage::Text(text) = message {
                source.message = self.tidy_message(text)?;
                source.encoding = None;
                if source.message.trim().is_empty() {
                    return Ok(SplitOutcome::EmptyMessage);
                }
            }
            sources.push(source);
        }
        let [first_source, second_source] = sources.as_slice() else {
            debug_assert!(false, "one source per message");
            return Err(PlanError::Stale);
        };

        let sign = self.config_flag("commit.gpgSign")?;
        let first =
            self.commit_tree(first_tree, base, first_source, &first_source.message, sign)?;
        let second = self.commit_tree(
            original.tree,
            Some(first),
            second_source,
            &second_source.message,
            sign,
        )?;
        let mut rewritten = vec![(target, second)];
        let mut tip = second;
        for commit in above {
            let source = self.raw_commit(commit)?;
            tip = self.commit_tree(source.tree, Some(tip), &source, &source.message, sign)?;
            rewritten.push((commit, tip));
        }

        let moved = self
            .git()
            .args(["update-ref", "-m"])
            .arg(format!("split: {} into two commits", target.short(7)))
            .args(["--end-of-options", "HEAD"])
            .arg(tip.to_string())
            .arg(head.to_string())
            .run(&Interrupt::new())?;
        if !moved.success() {
            return if self.head_commit()? == head {
                Err(moved.into_failure().into())
            } else {
                Ok(SplitOutcome::BranchMoved)
            };
        }
        self.carry_notes(&rewritten);
        Ok(SplitOutcome::Done {
            first,
            second,
            head: tip,
        })
    }

    /// The tree of `base_tree` with `parts` of `commit` applied, built in a scratch index.
    fn tree_with_parts(
        &self,
        base_tree: &str,
        commit: Oid,
        parts: &[SplitPart],
    ) -> Result<Oid, GitError> {
        let scratch = ScratchIndex::empty(&self.layout().git_dir);
        let env = self
            .env()
            .clone()
            .with_var("GIT_INDEX_FILE", scratch.path().as_os_str());
        self.scratch_git(&env)
            .args(["read-tree", base_tree])
            .run(&Interrupt::new())?
            .ensure_success()?;
        // Whole files first: a deleted file may have to make room for a patched one.
        let entries = self.whole_file_entries(base_tree, commit, parts)?;
        if !entries.is_empty() {
            self.scratch_git(&env)
                // `--replace`: a file that becomes a folder (or the reverse) takes the place
                // of what the parent has there.
                .args(["update-index", "--add", "--replace", "-z", "--index-info"])
                .stdin(entries)
                .run(&Interrupt::new())?
                .ensure_success()?;
        }
        for part in parts {
            if let SplitPart::Lines { patch } = part {
                self.scratch_git(&env)
                    .args(["apply", "--cached", "--recount", "--whitespace=nowarn", "-"])
                    .stdin(patch.clone())
                    .run(&Interrupt::new())?
                    .ensure_success()?;
            }
        }
        let output = self
            .scratch_git(&env)
            .arg("write-tree")
            .run(&Interrupt::new())?
            .ensure_success()?;
        parse_oid(&output, output.stdout.trim_ascii())
    }

    /// git on the scratch index of `env`, which must leave no other file behind.
    fn scratch_git(&self, env: &GitEnv) -> crate::GitCommand<'static> {
        self.git()
            .env(env)
            .config("core.splitIndex", "false")
            .config("core.fsmonitor", "false")
    }

    /// `update-index --index-info` input giving every whole-file part of `parts` its state in
    /// `commit`; empty without such parts.
    fn whole_file_entries(
        &self,
        base_tree: &str,
        commit: Oid,
        parts: &[SplitPart],
    ) -> Result<Vec<u8>, GitError> {
        let mut removed: Vec<&BString> = Vec::new();
        let mut kept: Vec<&BString> = Vec::new();
        for part in parts {
            if let SplitPart::File { old_path, new_path } = part {
                removed.extend(
                    old_path
                        .iter()
                        .filter(|old| Some(*old) != new_path.as_ref()),
                );
                kept.extend(new_path);
            }
        }
        if removed.is_empty() && kept.is_empty() {
            return Ok(Vec::new());
        }
        let changed = self.entries_after(base_tree, commit)?;
        let mut input = Vec::new();
        let mut line = |mode: &str, oid: &str, path: &BStr| {
            input.extend_from_slice(format!("{mode} {oid} 0\t").as_bytes());
            input.extend_from_slice(path);
            input.push(0);
        };
        // A path one part leaves and another one takes (a chain of renames) is taken.
        let nothing = "0".repeat(commit.to_string().len());
        for path in removed.iter().filter(|path| !kept.contains(path)) {
            line(REMOVED, &nothing, path.as_bstr());
        }
        for path in kept {
            let (mode, oid) = changed
                .get(path.as_bstr())
                .ok_or_else(|| GitError::NotFound {
                    what: format!("a change to {path} in {commit}"),
                })?;
            line(mode, oid, path.as_bstr());
        }
        Ok(input)
    }

    /// Mode and object, as text, of every path `commit` changes against `base_tree`.
    fn entries_after(
        &self,
        base_tree: &str,
        commit: Oid,
    ) -> Result<HashMap<BString, (String, String)>, GitError> {
        let output = self
            .git()
            .args([
                "diff-tree",
                "-r",
                "--raw",
                "-z",
                "--no-abbrev",
                "--no-renames",
                "--ignore-submodules=none",
                "--end-of-options",
                base_tree,
            ])
            .arg(commit.to_string())
            .background_read()
            .run(&Interrupt::new())?
            .ensure_success()?;
        let unexpected = || GitError::Parse {
            command: output.command.clone(),
            detail: "expected `:<mode> <mode> <id> <id> <status>` and a path".to_owned(),
        };
        let mut entries = HashMap::new();
        let mut fields = output
            .stdout
            .split_str("\0")
            .filter(|field| !field.is_empty());
        while let (Some(record), Some(path)) = (fields.next(), fields.next()) {
            let record = record.to_str().map_err(|_| unexpected())?;
            let mut words = record.trim_start_matches(':').split(' ');
            let (_, Some(mode), _, Some(oid)) =
                (words.next(), words.next(), words.next(), words.next())
            else {
                return Err(unexpected());
            };
            entries.insert(BString::from(path), (mode.to_owned(), oid.to_owned()));
        }
        Ok(entries)
    }

    /// `text` with trailing blanks and extra blank lines removed and one final newline
    /// (`git stripspace`).
    fn tidy_message(&self, text: &str) -> Result<BString, GitError> {
        let output = self
            .git()
            .arg("stripspace")
            .stdin(text.as_bytes())
            .run(&Interrupt::new())?
            .ensure_success()?;
        Ok(BString::from(output.stdout))
    }

    /// Copies notes from the old commits to the new ones when `notes.rewrite*` asks for it, as
    /// a rebase does. The rewrite is done by now, so a failure is only logged.
    fn carry_notes(&self, rewritten: &[(Oid, Oid)]) {
        let mut pairs = Vec::new();
        for (old, new) in rewritten {
            pairs.extend_from_slice(format!("{old} {new}\n").as_bytes());
        }
        let copied = self
            .git()
            .args(["notes", "copy", "--stdin", "--for-rewrite=rebase"])
            .stdin(pairs)
            .run(&Interrupt::new())
            .and_then(crate::Output::ensure_success);
        if let Err(error) = copied {
            tracing::warn!(%error, "cannot copy the notes of split commits");
        }
    }
}
