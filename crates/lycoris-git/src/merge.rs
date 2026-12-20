//! Merging another branch into the current one, as a merge or squashed into staged
//! changes, and the read-only preview that tells the branch picker what a merge would do
//! before anything changes.

use bstr::{BString, ByteSlice as _};

use crate::sequencer::IfUnchanged;
use crate::{GitError, Head, IntegrationOutcome, Interrupt, Oid, Operation, Repository};

/// What merging a commit into HEAD would do, computed without touching the index or the
/// working tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MergePreview {
    /// HEAD already contains the commit.
    UpToDate,
    /// HEAD is an ancestor of the commit: the branch moves forward by `commits` commits (or a
    /// merge commit is created if the merge asks for `no_ff`).
    FastForward {
        /// Commits the commit has that HEAD lacks.
        commits: usize,
    },
    /// The histories diverged and merge without conflicts.
    Clean {
        /// Commits the commit has that HEAD lacks.
        commits: usize,
    },
    /// The histories diverged and these paths would conflict.
    Conflicts {
        /// Conflicted paths, sorted and without duplicates.
        paths: Vec<BString>,
    },
}

/// git's notice that a merge had nothing to bring in (matched in English, as everywhere).
const NOTHING_TO_SQUASH: &[u8] = b"Already up to date";

/// A merge of another branch into the current one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergeRequest {
    /// What to merge, named as the user knows it and as git resolves it: a branch (`main`), a
    /// remote-tracking branch (`origin/main`), a tag or a commit id. git's message follows
    /// the name ("Merge branch 'main'", "Merge remote-tracking branch 'origin/main'"); a full
    /// ref name (`refs/heads/main`) is quoted in full, which is the way to disambiguate a
    /// branch from a tag of the same name.
    pub theirs: BString,
    /// Create a merge commit even when a fast-forward is possible (`--no-ff`). When false, the
    /// user's `merge.ff` setting applies, as on the command line.
    pub no_ff: bool,
    /// Stage the merged result without committing and without recording a merge
    /// (`--squash`): the user commits it as one ordinary commit. `no_ff` does not apply (git
    /// refuses the two together).
    pub squash: bool,
}

impl Repository {
    /// Configuration entries that turn off each merge driver the repository's own
    /// configuration names (`merge.<name>.driver`), for merges Lycoris previews before the
    /// user asked for anything. A `.gitattributes` and `.git/config` that come with
    /// the repository could otherwise run any command as soon as a branch is picked. The
    /// driver becomes `false`, which fails, so the file shows as conflicting: the safe answer
    /// for a preview. Merges the user starts keep the driver.
    pub(crate) fn without_own_merge_drivers(&self) -> Vec<(String, String)> {
        let repo = self.gix();
        let config = repo.config_snapshot();
        let Some(sections) = config.plumbing().sections_by_name("merge") else {
            return Vec::new();
        };
        sections
            .filter(|section| {
                matches!(
                    section.meta().source,
                    gix::config::Source::Local | gix::config::Source::Worktree
                ) && section.body().value("driver").is_some()
            })
            .filter_map(|section| {
                let name = section
                    .header()
                    .subsection_name()?
                    .to_str_lossy()
                    .into_owned();
                Some((format!("merge.{name}.driver"), "false".to_owned()))
            })
            .collect()
    }

    /// What merging `theirs` into HEAD would do, with git's own merge machinery but without
    /// touching the index, the working tree or any ref (`git merge-tree --write-tree`, which
    /// only writes loose objects).
    ///
    /// On an unborn branch the merge would simply adopt `theirs`: a fast-forward over all of
    /// its history. Unrelated histories (no merge base) are a [`GitError::Failed`] from git, as
    /// the merge itself would be.
    pub fn merge_preview(&self, theirs: Oid) -> Result<MergePreview, GitError> {
        let head = match self.head()? {
            Head::Unborn { .. } => {
                let commits = self.count_commits(&[], &[theirs.to_string()])?;
                return Ok(MergePreview::FastForward { commits });
            }
            head => head.oid().ok_or_else(|| GitError::NotFound {
                what: "a commit at HEAD".to_owned(),
            })?,
        };
        if self.is_ancestor(theirs, head)? {
            return Ok(MergePreview::UpToDate);
        }
        let commits = self.count_commits(&[], &[theirs.to_string(), format!("^{head}")])?;
        if self.is_ancestor(head, theirs)? {
            return Ok(MergePreview::FastForward { commits });
        }
        let output = self
            .git()
            .args([
                "merge-tree",
                "--write-tree",
                "-z",
                "--name-only",
                "--no-messages",
                "--end-of-options",
            ])
            .arg(head.to_string())
            .arg(theirs.to_string())
            .background_read()
            .configs(self.without_own_merge_drivers())
            .run(&Interrupt::new())?;
        match output.code() {
            Some(0) => Ok(MergePreview::Clean { commits }),
            // `<tree>\0<path>\0<path>\0...`: the merged tree first, then each conflicted path.
            Some(1) => {
                let mut paths: Vec<BString> = output
                    .stdout
                    .split_str("\0")
                    .skip(1)
                    .filter(|path| !path.is_empty())
                    .map(BString::from)
                    .collect();
                paths.sort();
                paths.dedup();
                Ok(MergePreview::Conflicts { paths })
            }
            _ => Err(output.into_failure()),
        }
    }

    /// Merges `request.theirs` into the current branch (`git merge --no-edit`), keeping git's
    /// prepared message.
    ///
    /// [`IntegrationOutcome::UpToDate`] when there is nothing to merge, `Done` after a
    /// fast-forward or a merge commit, `Stopped` with the conflicted paths, `WouldOverwrite`
    /// with the local changes git names, and `CommitFailed` when a `pre-merge-commit` or
    /// `commit-msg` hook or signing refused the merge commit (the merge stays open).
    ///
    /// Destructive: the write queue records an oplog entry (`OpKind::Merge`) before it runs.
    ///
    /// With [`MergeRequest::squash`] nothing is committed and no merge is in progress
    /// afterwards: `Done` (with the unchanged HEAD) means the merged result is staged,
    /// `UpToDate` that there was nothing to stage, and `Stopped` (with `Operation::None`)
    /// that files are conflicted in the index, to be resolved and committed like any change.
    /// Recorded as `OpKind::Merge` with the paths that differ from `theirs`
    /// (`PathScope::ResetTo`), since only the index and files change.
    pub fn merge(&self, request: &MergeRequest) -> Result<IntegrationOutcome, GitError> {
        if request.squash {
            return self.merge_squash(request);
        }
        let head_before = self.head()?.oid();
        let mut command = self.git().args(["merge", "--no-edit"]);
        if request.no_ff {
            command = command.arg("--no-ff");
        }
        let output = command
            .arg("--end-of-options")
            .arg(request.theirs.to_os_str_lossy())
            .run(&Interrupt::new())?;
        self.settle(head_before, output, IfUnchanged::UpToDate)
    }

    /// `git merge --squash`: see [`merge`](Self::merge).
    fn merge_squash(&self, request: &MergeRequest) -> Result<IntegrationOutcome, GitError> {
        let head = self.head_commit()?;
        let output = self
            .git()
            .args(["merge", "--squash", "--end-of-options"])
            .arg(request.theirs.to_os_str_lossy())
            .run(&Interrupt::new())?;
        if output.success() {
            // "Already up to date. (nothing to squash)": HEAD has everything; whatever is
            // staged was staged before.
            let nothing = output.stdout.contains_str(NOTHING_TO_SQUASH)
                || output.stderr.contains_str(NOTHING_TO_SQUASH);
            return Ok(if nothing {
                IntegrationOutcome::UpToDate
            } else {
                IntegrationOutcome::Done { head }
            });
        }
        if let Some(paths) = self.paths_in_the_way(&output.stderr, &Interrupt::new())? {
            return Ok(IntegrationOutcome::WouldOverwrite { paths });
        }
        let conflicts = self.conflicted_paths()?;
        if conflicts.is_empty() {
            return Err(output.into_failure());
        }
        Ok(IntegrationOutcome::Stopped {
            operation: self.operation()?,
            conflicts,
        })
    }

    /// Puts the merge that the commit `merge` concluded back in progress, once `HEAD` has
    /// returned to its first parent with the index kept: `MERGE_HEAD` names its other parents
    /// and `MERGE_MSG` holds its message, as when git stops before committing a merge. The
    /// index and the files are not touched.
    ///
    /// Taking a merge commit back that way (a soft reset to its first parent; the undo of
    /// the commit that concluded a stopped merge) leaves everything the merge brought staged
    /// with nothing in progress. A commit made then has one parent: the merge silently
    /// becomes a squash, and the other branch never counts as merged. With the merge in
    /// progress again the next commit is the merge, with every parent, and Abort returns to
    /// the first parent.
    ///
    /// [`GitError::NotFound`] when `merge` has fewer than two parents, when `HEAD` is not on
    /// its first parent, or when an operation is already in progress; nothing is written
    /// then. Not recorded in the oplog: it follows a recorded reset or runs inside an undo.
    pub fn resume_merge(&self, merge: Oid) -> Result<(), GitError> {
        let commit = self.commit(merge)?;
        let resumable = match commit.parents.split_first() {
            Some((first, others)) => {
                !others.is_empty()
                    && self.head()?.oid() == Some(*first)
                    && self.operation()? == Operation::None
            }
            None => false,
        };
        if !resumable {
            return Err(GitError::NotFound {
                what: format!(
                    "a merge commit {} whose first parent is checked out, with nothing in \
                     progress",
                    merge.short(7)
                ),
            });
        }
        let mut heads = String::new();
        for parent in commit.parents.iter().skip(1) {
            heads.push_str(&parent.to_string());
            heads.push('\n');
        }
        let mut message = commit.message.to_vec();
        if message.last().is_some_and(|&last| last != b'\n') {
            message.push(b'\n');
        }
        let git_dir = &self.layout().git_dir;
        // `MERGE_HEAD` last: it is the file that says a merge is in progress.
        let files: [(&str, &[u8]); 3] = [
            ("MERGE_MSG", &message),
            ("MERGE_MODE", b""),
            ("MERGE_HEAD", heads.as_bytes()),
        ];
        for (name, contents) in files {
            let path = git_dir.join(name);
            std::fs::write(&path, contents)
                .map_err(|source| GitError::WriteFile { path, source })?;
        }
        Ok(())
    }

    /// Ends the merge in progress without committing or touching the index and the files
    /// (`git merge --quit`): the state files [`Repository::resume_merge`] writes go away.
    pub(crate) fn quit_merge(&self) -> Result<(), GitError> {
        self.git()
            .args(["merge", "--quit"])
            .run(&Interrupt::new())?
            .ensure_success()?;
        Ok(())
    }

    /// Whether the index differs from HEAD (`git diff --cached --quiet`).
    pub(crate) fn has_staged_changes(&self) -> Result<bool, GitError> {
        let output = self
            .git()
            .args(["diff", "--cached", "--quiet", "--no-ext-diff"])
            .background_read()
            .run(&Interrupt::new())?;
        match output.code() {
            Some(0) => Ok(false),
            Some(1) => Ok(true),
            _ => Err(output.into_failure()),
        }
    }

    /// The subjects of the commits `theirs` has that HEAD lacks, newest first: what a squash
    /// merge's message lists (`git log --format=%s HEAD..<theirs>`). Read-only.
    pub fn squash_summaries(&self, theirs: Oid) -> Result<Vec<BString>, GitError> {
        let head = self.head_commit()?;
        let output = self
            .git()
            .args(["log", "--format=%s", "-z", "--end-of-options"])
            .arg(format!("{head}..{theirs}"))
            .background_read()
            .run(&Interrupt::new())?
            .ensure_success()?;
        Ok(output
            .stdout
            .split_str("\0")
            .filter(|summary| !summary.is_empty())
            .map(BString::from)
            .collect())
    }

    /// The default branch of `remote` as this clone knows it, for "Update from default
    /// branch": its name as git resolves it (`upstream/main`) and its commit. It is the
    /// branch `refs/remotes/<remote>/HEAD` names, else `<remote>/main`, else
    /// `<remote>/master`; `None` when the clone has none of them (fetch first). Read-only.
    pub fn remote_default_branch(&self, remote: &str) -> Result<Option<(BString, Oid)>, GitError> {
        let prefix = format!("refs/remotes/{remote}/");
        let named = self
            .git()
            .args(["symbolic-ref", "--quiet"])
            .arg(format!("{prefix}HEAD"))
            .background_read()
            .run(&Interrupt::new())?;
        let mut candidates: Vec<String> = Vec::new();
        if named.code() == Some(0)
            && let Ok(full) = named.stdout.trim().to_str()
        {
            candidates.push(full.to_owned());
        }
        candidates.extend(["main", "master"].map(|name| format!("{prefix}{name}")));
        for full in candidates {
            let Some(short) = full.strip_prefix("refs/remotes/") else {
                continue;
            };
            let resolved = self
                .git()
                .args(["rev-parse", "--verify", "--quiet", "--end-of-options"])
                .arg(format!("{full}^{{commit}}"))
                .background_read()
                .run(&Interrupt::new())?;
            if resolved.code() != Some(0) {
                continue;
            }
            if let Some(oid) = resolved
                .stdout
                .trim()
                .to_str()
                .ok()
                .and_then(|text| text.parse::<Oid>().ok())
            {
                return Ok(Some((BString::from(short), oid)));
            }
        }
        Ok(None)
    }
}
