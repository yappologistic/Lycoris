//! `Repository::enable_commit_graph`: give a repository Lycoris cloned a commit-graph, and keep
//! it current on every later fetch; `Repository::write_commit_graph`: write one for a
//! repository the user opened, when they ask for it.
//!
//! A commit-graph file (`.git/objects/info/commit-graph`) lets git and gix walk history
//! without inflating every commit, and its changed-path Bloom filters make `git log -- <path>`
//! skip the commits that did not touch the path. A fresh clone has none until the first
//! `git gc`, so History on a large clone would be slow until then.
//!
//! Lycoris writes one on its own only for repositories it cloned
//! ([`CloneOptions::write_commit_graph`]): a repository the user opens is never modified on
//! Lycoris's own initiative, so History offers to write one there instead. Everything used
//! here exists in the minimum supported git (2.41).
//!
//! [`CloneOptions::write_commit_graph`]: crate::CloneOptions::write_commit_graph

use crate::{ConfigScope, GitError, Interrupt, Progress, Repository};

impl Repository {
    /// Writes a commit-graph of every commit reachable from a ref, with changed-path Bloom
    /// filters (`git commit-graph write --reachable --changed-paths --progress`), then sets
    /// `fetch.writeCommitGraph=true` in the repository's own configuration (never the global
    /// one), so every fetch that downloads a pack extends the graph.
    ///
    /// Only for a repository Lycoris created; never call it on one the user opened. With
    /// `core.commitGraph=false` git writes nothing and still succeeds (it prints a warning),
    /// and the setting is still written. Not destructive: no oplog entry, and nothing the
    /// user made changes. The configuration this repository read at open does not see the
    /// new setting, which only git's own fetch reads. Blocks; can take a while on a large
    /// repository, reporting git's progress phases to `progress`, and stops through
    /// `interrupt` ([`GitError::Cancelled`], the graph is then not written).
    pub fn enable_commit_graph(
        &self,
        progress: impl FnMut(Progress),
        interrupt: &Interrupt,
    ) -> Result<(), GitError> {
        self.commit_graph_write(&["--changed-paths"], progress, interrupt)?;
        self.config_set("fetch.writeCommitGraph", Some("true"), ConfigScope::Local)
    }

    /// Writes a commit-graph of every commit reachable from a ref (`git commit-graph write
    /// --reachable --progress`), replacing any older one; nothing else changes, no setting
    /// included. For a repository the user opened, only when they ask for it (History offers
    /// it when a walk had to read a large history whole: [`LogWalk::needs_commit_graph`]).
    ///
    /// Not destructive: no oplog entry, and nothing the user made changes (`git gc` and `git
    /// maintenance` write the same file). With `core.commitGraph=false` git writes nothing
    /// and still succeeds. Blocks; takes a few seconds on a large repository, reporting git's
    /// progress phases to `progress`, and stops through `interrupt` ([`GitError::Cancelled`],
    /// the graph is then not written).
    ///
    /// [`LogWalk::needs_commit_graph`]: crate::LogWalk::needs_commit_graph
    pub fn write_commit_graph(
        &self,
        progress: impl FnMut(Progress),
        interrupt: &Interrupt,
    ) -> Result<(), GitError> {
        self.commit_graph_write(&[], progress, interrupt)
    }

    /// `git commit-graph write --reachable --progress` with `extra` arguments.
    fn commit_graph_write(
        &self,
        extra: &[&str],
        progress: impl FnMut(Progress),
        interrupt: &Interrupt,
    ) -> Result<(), GitError> {
        self.git()
            .args(["commit-graph", "write", "--reachable", "--progress"])
            .args(extra.iter().copied())
            .on_progress(progress)
            .run(interrupt)?
            .ensure_success()?;
        Ok(())
    }
}
