//! Shallow clones: fetching more of a history that was cloned with a depth
//! ([`Repository::deepen`], [`Repository::unshallow`]).
//!
//! A shallow clone's history ends at commits whose parents were never downloaded
//! ([`crate::LogWalk::is_shallow`]); History shows them as the end and offers to fetch more.
//! Both reads here are network operations: `git fetch --deepen=<n> <remote>` and `git fetch
//! --unshallow <remote>`, with `--progress`, in the network environment the caller built
//! (credentials, askpass), like every fetch. Nothing the user has is rewritten: the refs
//! stay where they are and only older commits arrive, so there is no oplog entry.
//!
//! # Threading
//!
//! Blocking; run as a network job. Setting the [`Interrupt`] stops git (the whole process
//! group) and returns [`GitError::Cancelled`]; what was downloaded before that is kept by
//! git or not as for any interrupted fetch.

use bstr::BString;

use crate::history::find_commit;
use crate::{GitEnv, GitError, Interrupt, Oid, Progress, Repository};

/// The way out every refusal below ends with: the button is where History shows the cut.
const FETCH_REST: &str = "Fetch the rest of the history first (\u{201c}Fetch all\u{201d}, at the \
     end of the History list).";

/// What a history walk depends on besides `HEAD`, the branches and the tags: where a shallow
/// clone's history is cut (`shallow`), the old graft file (`info/grafts`) and the
/// replacement refs (`refs/replace/`, `git replace`). A fetch that deepens a shallow clone
/// changes the first and moves no ref; a replacement rewrites the history and moves no
/// branch. Compared, not shown: equal means the history read before is still the history.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HistoryBasis {
    shallow: Vec<u8>,
    grafts: Vec<u8>,
    replacements: Vec<(BString, Oid)>,
}

/// How fetching more history ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeepenOutcome {
    /// More commits arrived (or none: the remote had no more within the asked depth) and the
    /// clone is still shallow.
    StillShallow,
    /// The clone now has its whole history.
    Complete,
}

impl Repository {
    /// Reads the [`HistoryBasis`]: two small files in the common git dir (a file that is not
    /// there reads as empty) and the `refs/replace/` refs. Blocks.
    pub fn history_basis(&self) -> Result<HistoryBasis, GitError> {
        let common = &self.layout().common_dir;
        let read = |relative: &str| {
            let path = common.join(relative);
            match std::fs::read(&path) {
                Ok(bytes) => Ok(bytes),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
                Err(source) => Err(GitError::Io {
                    command: format!("read {}", path.display()),
                    source,
                }),
            }
        };
        let repo = self.gix();
        let platform = repo
            .references()
            .map_err(|error| GitError::gix("cannot list refs", error))?;
        let mut replacements = Vec::new();
        for reference in platform
            .prefixed("refs/replace/")
            .map_err(|error| GitError::gix("cannot list replacement refs", error))?
        {
            // A ref that cannot be read is left out, as git leaves it out of the walk.
            let Ok(reference) = reference else {
                continue;
            };
            if let Some(id) = reference.target().try_id() {
                replacements.push((
                    reference.name().as_bstr().to_owned(),
                    Oid::from(id.to_owned()),
                ));
            }
        }
        Ok(HistoryBasis {
            shallow: read("shallow")?,
            grafts: read("info/grafts")?,
            replacements,
        })
    }

    /// Whether this is a shallow clone now (read from disk on each call, so it is right
    /// after a fetch that completed the history). A boundary file that cannot be read counts
    /// as none, as the history walk then also finds none.
    pub fn is_shallow(&self) -> bool {
        self.gix().is_shallow().unwrap_or_else(|error| {
            tracing::debug!(%error, "cannot tell whether the clone is shallow");
            false
        })
    }

    /// Refuses ([`GitError::Refused`]) to write commit `oid` anew when a shallow clone's
    /// history is cut at it. git reads such a commit as a root, so an amend or a history
    /// edit would drop its parent, and with it all the history below, from the branch: a
    /// force push would then replace the full history on the remote.
    ///
    /// A real root is fine, also when git lists it with the cut-off commits (a depth that
    /// just reaches it): it names no parent.
    pub fn refuse_at_cut(&self, oid: Oid) -> Result<(), GitError> {
        if !self.is_cut_at(oid)? {
            return Ok(());
        }
        Err(GitError::Refused {
            reason: format!(
                "This clone has only part of the history, and {} is the oldest commit it has. \
                 Changing that commit would cut the branch off from the commits before it. \
                 {FETCH_REST}",
                oid.short(7)
            ),
        })
    }

    /// Refuses ([`GitError::Refused`]) to revert, pick or replay `commits` when a shallow
    /// clone's history is cut at one of them. git reads such a commit as a root that brought
    /// every file it holds, so a revert would delete them all, a pick or a rebase bring them all.
    pub(crate) fn refuse_change_at_cut(&self, commits: &[Oid]) -> Result<(), GitError> {
        for oid in commits {
            if self.is_cut_at(*oid)? {
                return Err(GitError::Refused {
                    reason: format!(
                        "This clone does not have the files as they were before {}, so what \
                         that commit changed is not known. {FETCH_REST}",
                        oid.short(7)
                    ),
                });
            }
        }
        Ok(())
    }

    /// Whether a shallow clone's history is cut at `oid`: it names a parent git does not follow.
    fn is_cut_at(&self, oid: Oid) -> Result<bool, GitError> {
        let repo = self.gix();
        Ok(crate::diff::is_shallow_boundary(&repo, oid)?
            && find_commit(&repo, oid)?.parent_ids().next().is_some())
    }

    /// The commit a shallow clone is cut at whose missing parent is `parent`; `None` when
    /// `parent` is here or nothing here names it.
    pub(crate) fn cut_above(&self, parent: Oid) -> Result<Option<Oid>, GitError> {
        let repo = self.gix();
        let parent = gix::ObjectId::from(parent);
        if repo.has_object(parent) {
            return Ok(None);
        }
        let cut = repo
            .shallow_commits()
            .map_err(|error| GitError::gix("cannot read the shallow boundary", error))?;
        for oid in cut.iter().flat_map(|commits| commits.iter()) {
            let oid = Oid::from(*oid);
            if find_commit(&repo, oid)?.parent_ids().any(|id| id == parent) {
                return Ok(Some(oid));
            }
        }
        Ok(None)
    }

    /// Fetches `commits` more commits of history below the shallow boundary from `remote`:
    /// `git fetch --deepen=<commits> <remote>`. A clone that is not shallow is left alone
    /// ([`DeepenOutcome::Complete`]).
    pub fn deepen(
        &self,
        remote: &str,
        commits: u32,
        net: &GitEnv,
        progress: impl FnMut(Progress),
        interrupt: &Interrupt,
    ) -> Result<DeepenOutcome, GitError> {
        let depth = format!("--deepen={commits}");
        self.fetch_history(&depth, remote, net, progress, interrupt)
    }

    /// Fetches the whole history from `remote`: `git fetch --unshallow <remote>`. How much
    /// that downloads is not known beforehand. A clone that is not shallow is left alone
    /// ([`DeepenOutcome::Complete`]; git itself refuses `--unshallow` there).
    pub fn unshallow(
        &self,
        remote: &str,
        net: &GitEnv,
        progress: impl FnMut(Progress),
        interrupt: &Interrupt,
    ) -> Result<DeepenOutcome, GitError> {
        self.fetch_history("--unshallow", remote, net, progress, interrupt)
    }

    fn fetch_history(
        &self,
        depth: &str,
        remote: &str,
        net: &GitEnv,
        progress: impl FnMut(Progress),
        interrupt: &Interrupt,
    ) -> Result<DeepenOutcome, GitError> {
        if !self.is_shallow() {
            return Ok(DeepenOutcome::Complete);
        }
        self.network(net)
            .args(["fetch", "--progress", depth, "--end-of-options", remote])
            .on_progress(progress)
            .run(interrupt)?
            .ensure_success()?;
        Ok(if self.is_shallow() {
            DeepenOutcome::StillShallow
        } else {
            DeepenOutcome::Complete
        })
    }
}
