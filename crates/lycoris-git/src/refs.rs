//! `HEAD`, branches and their upstreams.
//!
//! # Unreadable refs
//!
//! A crash or power loss during a ref update can leave a zero-length ref file, and a pruned
//! object can leave a ref that names nothing. git lists the other refs and warns ("ignoring
//! broken ref"); the listings here do the same: such a ref is left out and returned beside
//! the list as an [`UnreadableRef`], so one bad ref never hides the rest of the repository
//! and the caller can say which refs are missing and why. `HEAD` on such a branch reads as
//! [`Head::Unborn`], as `git status` shows it ("No commits yet").

use std::collections::HashMap;

use bstr::{BStr, BString, ByteSlice as _};
use gix::remote::Direction;

use crate::graph::HybridGraph;
use crate::ref_scan::{RefTargets, present};
use crate::{GitError, Interrupt, Oid, Repository};

/// What `HEAD` points at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Head {
    /// On a branch with at least one commit.
    Branch {
        /// The short branch name (`main`).
        name: BString,
        /// The commit at its tip.
        oid: Oid,
    },
    /// Detached at a commit.
    Detached {
        /// The commit.
        oid: Oid,
    },
    /// On a branch that has no commits yet (a new repository, or after `switch --orphan`).
    Unborn {
        /// The short branch name.
        name: BString,
    },
}

impl Head {
    /// The commit `HEAD` resolves to, if any.
    pub fn oid(&self) -> Option<Oid> {
        match self {
            Head::Branch { oid, .. } | Head::Detached { oid } => Some(*oid),
            Head::Unborn { .. } => None,
        }
    }

    /// The current branch's short name, unless `HEAD` is detached.
    pub fn branch_name(&self) -> Option<&BStr> {
        match self {
            Head::Branch { name, .. } | Head::Unborn { name } => Some(name.as_bstr()),
            Head::Detached { .. } => None,
        }
    }
}

/// Whether a branch is local or a remote-tracking branch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BranchKind {
    /// Under `refs/heads/`.
    Local,
    /// Under `refs/remotes/`.
    Remote,
}

/// A local or remote-tracking branch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Branch {
    /// The short name (`main`, `origin/main`).
    pub name: BString,
    /// The full ref name (`refs/heads/main`).
    pub full_name: BString,
    /// Local or remote-tracking.
    pub kind: BranchKind,
    /// The commit at its tip.
    pub oid: Oid,
    /// Whether `HEAD` points at this branch.
    pub is_head: bool,
    /// The configured upstream of a local branch.
    pub upstream: Option<Upstream>,
    /// Committer time of the tip, in seconds since the Unix epoch (for "recent" ordering).
    pub last_commit_time: i64,
}

/// A local branch's upstream (`branch.<name>.merge`), as the fetch refspec maps it locally.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Upstream {
    /// The short name of the tracking ref (`origin/main`).
    pub name: BString,
    /// The full name of the tracking ref (`refs/remotes/origin/main`).
    pub full_name: BString,
    /// How the branch relates to it.
    pub state: UpstreamState,
}

/// How a branch relates to its upstream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpstreamState {
    /// The tracking ref exists.
    Tracking(AheadBehind),
    /// The upstream is configured but its tracking ref no longer exists (deleted on the remote
    /// and pruned).
    Gone,
}

/// Commit counts between a branch and its upstream, as `git rev-list --left-right --count`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AheadBehind {
    /// Commits on the branch that are not on the upstream.
    pub ahead: usize,
    /// Commits on the upstream that are not on the branch.
    pub behind: usize,
}

/// A ref left out of a listing because it could not be read: its file is empty or garbled,
/// or it names an object the repository does not have.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnreadableRef {
    /// The full ref name (`refs/heads/topic`); empty when the failure did not name the ref.
    pub name: BString,
    /// Why it could not be read, in the reading library's words.
    pub reason: String,
}

impl UnreadableRef {
    /// A ref that was found by name but could not be resolved to what it should name.
    pub(crate) fn unresolved(name: &BStr, error: impl std::fmt::Display) -> UnreadableRef {
        UnreadableRef {
            name: name.to_owned(),
            reason: error.to_string(),
        }
    }

    /// The ref whose file the ref iterator could not decode, when that is what `error` says.
    /// The iterator yields no name for such a ref, so the name comes from the error, which
    /// records the file's path under the git directory (the ref's full name).
    ///
    /// `None` for any other failure of the listing (a `packed-refs` file that cannot be
    /// parsed, a directory that cannot be read): that is not one broken ref to leave out, and
    /// git stops there too.
    pub(crate) fn undecodable(error: &gix::Error) -> Option<UnreadableRef> {
        let decode = error.downcast_any_ref::<gix::refs::file::find::ReferenceDecode>()?;
        Some(UnreadableRef {
            name: BString::from(decode.relative_path.as_os_str().as_encoded_bytes()),
            reason: error.to_string(),
        })
    }
}

/// What a listing of refs could read, and the refs it had to leave out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listed<T> {
    /// The refs that were read, in the listing's order.
    pub items: Vec<T>,
    /// The refs left out because they could not be read, in the order they were met.
    pub unreadable: Vec<UnreadableRef>,
}

impl Repository {
    /// Whether any remote-tracking branch contains `commit` (`git for-each-ref --contains`
    /// over `refs/remotes/`): rewriting it then means a force push. Read-only; blocks.
    pub fn is_on_remote(&self, commit: Oid) -> Result<bool, GitError> {
        self.any_on_remote(&[commit])
    }

    /// Whether any remote-tracking branch contains any of `commits` (equivalent to
    /// `git for-each-ref --count=1 --contains A --contains B … refs/remotes/`): rewriting a
    /// range then means a force push. No commits is `false`. Uses the hybrid commit-graph in
    /// process when available, falling back to `git for-each-ref` otherwise. Read-only; blocks.
    pub fn any_on_remote(&self, commits: &[Oid]) -> Result<bool, GitError> {
        if commits.is_empty() {
            return Ok(false);
        }
        if let Some(found) = self.list_refs(|| self.any_on_remote_in_graph(commits))? {
            return Ok(found);
        }
        let output = self
            .git()
            // Where git would use a commit-graph, `HybridGraph` found it unusable.
            .config("core.commitGraph", "false")
            .args(["for-each-ref", "--count=1", "--format=%(refname)"])
            .args(
                commits
                    .iter()
                    .flat_map(|commit| ["--contains".to_owned(), commit.to_string()]),
            )
            .arg("refs/remotes/")
            .background_read()
            .run(&Interrupt::new())?
            .ensure_success()?;
        Ok(!output.stdout.trim_ascii().is_empty())
    }

    /// In-process [`Repository::any_on_remote`] via [`HybridGraph`] + [`RefTargets`].
    /// Returns `Ok(None)` when the commit-graph is absent or unusable.
    fn any_on_remote_in_graph(&self, commits: &[Oid]) -> Result<Option<bool>, GitError> {
        let repo = self.gix();
        let Some(mut hybrid) = HybridGraph::open(&repo) else {
            return Ok(None);
        };
        let interrupt = Interrupt::new();
        let mut target_nodes = Vec::with_capacity(commits.len());
        let mut min_target_key = u64::MAX;
        let mut any_target_in_graph = false;
        for &commit in commits {
            if !repo.has_object(gix::ObjectId::from(commit)) {
                return Ok(None);
            }
            let Ok(node) = hybrid.load(commit, &interrupt)? else {
                return Ok(None);
            };
            let Ok(key) = hybrid.order_key(node) else {
                return Ok(None);
            };
            min_target_key = min_target_key.min(key);
            if node < hybrid.graph_len() {
                any_target_in_graph = true;
            }
            target_nodes.push(node);
        }
        let mut state = vec![0_u8; hybrid.len()];
        for node in target_nodes {
            if let Some(slot) = state.get_mut(node as usize) {
                *slot = 1;
            }
        }
        let platform = repo
            .references()
            .map_err(|error| GitError::gix("cannot list refs", error))?;
        let iter = platform
            .remote_branches()
            .map_err(|error| GitError::gix("cannot list remote branches", error))?;
        let targets = RefTargets::new(self, &repo);
        for reference in iter.filter_map(|listed| present(&repo, listed)) {
            let mut reference = match reference {
                Ok(reference) => reference,
                Err(error) if UnreadableRef::undecodable(&error).is_some() => continue,
                Err(error) => return Err(GitError::gix("cannot read a ref", error)),
            };
            // git for-each-ref --contains includes symbolic refs like origin/HEAD (peeled to
            // the target branch), which points to the same commit as the branch itself.
            // Resolving direct targets via RefTargets checks graph commits with 0 ODB reads.
            let tip = if let Some(direct) = reference.target().try_id() {
                if !any_target_in_graph
                    && hybrid
                        .graph_position(Oid::from(direct.to_owned()))
                        .is_some()
                {
                    // Parent-closure shortcut: a graph commit can never reach a non-graph target.
                    continue;
                }
                let Ok(resolved) = targets.resolve(&mut reference) else {
                    continue;
                };
                Oid::from(resolved.id)
            } else {
                let Ok(peeled) = reference.peel_to_id() else {
                    continue;
                };
                Oid::from(peeled.detach())
            };
            match hybrid.reaches_marked(
                tip,
                min_target_key,
                any_target_in_graph,
                &mut state,
                &interrupt,
            )? {
                Ok(true) => return Ok(Some(true)),
                Ok(false) => {}
                Err(_) => return Ok(None),
            }
        }
        Ok(Some(false))
    }

    /// Reads `HEAD`.
    ///
    /// `HEAD` on a branch whose ref cannot be read (an empty or garbled file, a missing
    /// object) is [`Head::Unborn`] on that branch, which is how `git status` shows it; the
    /// branch itself is reported by [`Repository::list_branches`]. A detached `HEAD` that
    /// cannot be resolved is an error: there is no branch to fall back to.
    pub fn head(&self) -> Result<Head, GitError> {
        let repo = self.gix();
        let head = match repo.head() {
            Ok(head) => head,
            Err(error) => {
                return match current_branch(&repo) {
                    Some(branch) => Ok(Head::Unborn {
                        name: branch.shorten().to_owned(),
                    }),
                    None => Err(GitError::gix("cannot read HEAD", error)),
                };
            }
        };
        let name = head.referent_name().map(|name| name.shorten().to_owned());
        if head.is_unborn() {
            return Ok(Head::Unborn {
                name: name.unwrap_or_default(),
            });
        }
        let oid = match (head.into_peeled_id(), name) {
            (Ok(oid), Some(name)) => {
                return Ok(Head::Branch {
                    name,
                    oid: oid.into(),
                });
            }
            (Ok(oid), None) => oid.into(),
            (Err(_), Some(name)) => return Ok(Head::Unborn { name }),
            (Err(error), None) => return Err(GitError::gix("cannot resolve HEAD", error)),
        };
        Ok(Head::Detached { oid })
    }

    /// The branches [`Repository::list_branches`] could read, without the ones it left out.
    pub fn branches(&self) -> Result<Vec<Branch>, GitError> {
        Ok(self.list_branches()?.items)
    }

    /// Lists local and remote-tracking branches, sorted by full name, with upstreams and
    /// ahead/behind counts. Symbolic refs (`origin/HEAD`) and hidden namespaces are left out.
    ///
    /// A branch that cannot be read is left out and returned in [`Listed::unreadable`] (see
    /// the module docs); a branch whose upstream is such a ref shows the upstream as
    /// [`UpstreamState::Gone`]. Only a failure to list at all is an error.
    ///
    /// Counts come from gix when the repository has a commit-graph (fast); otherwise from one
    /// `git for-each-ref`, since a graph-less walk in gix may visit the whole history.
    /// Tips and their committer times come from the commit-graph too where it lists them, so
    /// no commit object is read for them.
    #[tracing::instrument(skip_all, fields(repo = %self.work_dir().display()))]
    pub fn list_branches(&self) -> Result<Listed<Branch>, GitError> {
        self.list_refs(|| self.read_branches())
    }

    fn read_branches(&self) -> Result<Listed<Branch>, GitError> {
        let repo = self.gix();
        // `HEAD` on an unreadable branch still names it; no listed branch is then current.
        let head_ref = match repo.head_name() {
            Ok(name) => name,
            Err(_) => current_branch(&repo),
        };
        let platform = repo
            .references()
            .map_err(|error| GitError::gix("cannot list refs", error))?;
        let targets = RefTargets::new(self, &repo);
        let mut branches = Vec::new();
        let mut unreadable = Vec::new();
        let iters = [
            (BranchKind::Local, platform.local_branches()),
            (BranchKind::Remote, platform.remote_branches()),
        ];
        for (kind, iter) in iters {
            let iter = iter.map_err(|error| GitError::gix("cannot list branches", error))?;
            for reference in iter.filter_map(|listed| present(&repo, listed)) {
                let mut reference = match reference {
                    Ok(reference) => reference,
                    Err(error) => {
                        let Some(broken) = UnreadableRef::undecodable(&error) else {
                            return Err(GitError::gix("cannot list branches", error));
                        };
                        if !self.hidden_refs().is_hidden(broken.name.as_bstr()) {
                            unreadable.push(broken);
                        }
                        continue;
                    }
                };
                let full_name = reference.name().as_bstr().to_owned();
                let symbolic = matches!(reference.target(), gix::refs::TargetRef::Symbolic(_));
                if symbolic || self.hidden_refs().is_hidden(full_name.as_bstr()) {
                    continue;
                }
                let resolved = match targets.resolve(&mut reference) {
                    Ok(resolved) => resolved,
                    Err(error) => {
                        unreadable.push(UnreadableRef::unresolved(full_name.as_bstr(), error));
                        continue;
                    }
                };
                let oid = resolved.id;
                let last_commit_time = resolved.graph_commit_time.unwrap_or_else(|| {
                    repo.find_commit(oid)
                        .ok()
                        .and_then(|commit| commit.time().ok())
                        .map_or(0, |time| time.seconds)
                });
                let upstream = match kind {
                    BranchKind::Local => configured_upstream(&repo, reference.name()),
                    BranchKind::Remote => None,
                };
                branches.push(Branch {
                    name: reference.name().shorten().to_owned(),
                    is_head: head_ref
                        .as_ref()
                        .is_some_and(|head| head.as_bstr() == full_name),
                    full_name,
                    kind,
                    oid: oid.into(),
                    upstream,
                    last_commit_time,
                });
            }
        }
        branches.sort_by(|a, b| a.full_name.cmp(&b.full_name));
        self.fill_ahead_behind(&repo, &mut branches)?;
        Ok(Listed {
            items: branches,
            unreadable,
        })
    }

    /// Replaces the placeholder counts of every tracking upstream with real ones.
    fn fill_ahead_behind(
        &self,
        repo: &gix::Repository,
        branches: &mut [Branch],
    ) -> Result<(), GitError> {
        let tips: HashMap<BString, Oid> = branches
            .iter()
            .map(|branch| (branch.full_name.clone(), branch.oid))
            .collect();
        let needs_counts = branches.iter().any(|branch| {
            matches!(&branch.upstream, Some(upstream) if upstream.state != UpstreamState::Gone)
        });
        if !needs_counts {
            return Ok(());
        }
        // Without a commit-graph, or with one that cannot be read, git counts.
        let Ok(Some(cache)) = repo.commit_graph_if_enabled() else {
            return self.fill_ahead_behind_with_git(branches);
        };
        let mut graph = repo.revision_graph(Some(&cache));
        for branch in branches {
            let local = branch.oid;
            let Some(upstream) = branch.upstream.as_mut() else {
                continue;
            };
            if upstream.state == UpstreamState::Gone {
                continue;
            }
            let remote = if let Some(&remote) = tips.get(&upstream.full_name) {
                remote
            } else if let Ok(remote) = peel(repo, upstream.full_name.as_bstr()) {
                // A tracking ref that exists but is not listed: it lies in a hidden namespace.
                remote
            } else {
                // It was left out as unreadable, which leaves nothing to count against.
                upstream.state = UpstreamState::Gone;
                continue;
            };
            let counts = repo
                .ahead_behind_counts_with_graph(local, remote, &mut graph)
                .map_err(|error| GitError::gix("cannot count ahead/behind", error))?;
            upstream.state = UpstreamState::Tracking(AheadBehind {
                ahead: counts.ahead,
                behind: counts.behind,
            });
        }
        Ok(())
    }

    /// Ahead/behind for every local branch from one `git for-each-ref` (no commit-graph).
    fn fill_ahead_behind_with_git(&self, branches: &mut [Branch]) -> Result<(), GitError> {
        let output = self
            .git()
            .args([
                "for-each-ref",
                "--format=%(refname)%00%(upstream:track,nobracket)",
                "refs/heads",
            ])
            .background_read()
            .run(&Interrupt::new())?
            .ensure_success()?;
        let mut tracks = HashMap::new();
        for line in output.stdout.lines() {
            let Some((name, track)) = line.split_once_str(b"\0") else {
                continue;
            };
            let counts = parse_track(track.as_bstr()).ok_or_else(|| GitError::Parse {
                command: output.command.clone(),
                detail: format!("unrecognised upstream track {:?}", track.as_bstr()),
            })?;
            tracks.insert(BString::from(name), counts);
        }
        for branch in branches {
            if let (Some(upstream), Some(&Some(counts))) =
                (branch.upstream.as_mut(), tracks.get(&branch.full_name))
                && upstream.state != UpstreamState::Gone
            {
                upstream.state = UpstreamState::Tracking(counts);
            }
        }
        Ok(())
    }
}

/// The commit the ref `full_name` points at.
fn peel(repo: &gix::Repository, full_name: &BStr) -> Result<Oid, GitError> {
    repo.find_reference(full_name)
        .and_then(|mut reference| reference.peel_to_id())
        .map(Oid::from)
        .map_err(|error| GitError::gix(format!("cannot resolve {full_name}"), error))
}

/// The branch a symbolic `HEAD` names, read from `HEAD` alone: it works when the branch's own
/// ref cannot be read. `None` for a detached or unreadable `HEAD`.
pub(crate) fn current_branch(repo: &gix::Repository) -> Option<gix::refs::FullName> {
    let head = repo.find_reference("HEAD").ok()?;
    match head.target() {
        gix::refs::TargetRef::Symbolic(name) => Some(name.to_owned()),
        gix::refs::TargetRef::Object(_) => None,
    }
}

/// The upstream configured for local branch `name`, with placeholder counts. `None` without
/// one, and for an upstream setting no fetch refspec maps to a tracking ref (git shows such
/// a branch without upstream too). A tracking ref that cannot be read counts as gone.
fn configured_upstream(repo: &gix::Repository, name: &gix::refs::FullNameRef) -> Option<Upstream> {
    // `branch.<name>.remote = .` makes another local branch the upstream: the merge ref
    // itself is tracked, with no fetch refspec to map it through.
    let local_remote = repo
        .branch_remote_name(name.shorten(), Direction::Fetch)
        .is_some_and(|remote| remote.as_bstr() == ".");
    let tracking = if local_remote {
        repo.branch_remote_ref_name(name, Direction::Fetch)
    } else {
        repo.branch_remote_tracking_ref_name(name, Direction::Fetch)
    };
    let tracking = match tracking? {
        Ok(tracking) => tracking,
        Err(error) => {
            tracing::debug!(branch = %name.as_bstr(), %error, "cannot resolve the upstream");
            return None;
        }
    };
    let exists = matches!(repo.try_find_reference(tracking.as_ref()), Ok(Some(_)));
    Some(Upstream {
        name: tracking.as_ref().shorten().to_owned(),
        full_name: tracking.as_bstr().to_owned(),
        state: if exists {
            UpstreamState::Tracking(AheadBehind::default())
        } else {
            UpstreamState::Gone
        },
    })
}

/// Parses `%(upstream:track,nobracket)`: empty (in sync or no upstream), `gone`, `ahead N`,
/// `behind N`, `ahead N, behind M`. `None` for anything else; `Some(None)` for `gone`.
#[expect(
    clippy::option_option,
    reason = "unparseable, gone and counted are three distinct outcomes of one small parser"
)]
fn parse_track(track: &BStr) -> Option<Option<AheadBehind>> {
    let track = track.to_str().ok()?.trim();
    if track == "gone" {
        return Some(None);
    }
    let mut counts = AheadBehind::default();
    for part in track.split(", ").filter(|part| !part.is_empty()) {
        let (word, number) = part.split_once(' ')?;
        let number = number.parse().ok()?;
        match word {
            "ahead" => counts.ahead = number,
            "behind" => counts.behind = number,
            _ => return None,
        }
    }
    Some(Some(counts))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_upstream_tracks() {
        let cases = [
            ("", Some(Some(AheadBehind::default()))),
            ("gone", Some(None)),
            (
                "ahead 3",
                Some(Some(AheadBehind {
                    ahead: 3,
                    behind: 0,
                })),
            ),
            (
                "behind 2",
                Some(Some(AheadBehind {
                    ahead: 0,
                    behind: 2,
                })),
            ),
            (
                "ahead 1, behind 4",
                Some(Some(AheadBehind {
                    ahead: 1,
                    behind: 4,
                })),
            ),
            ("sideways 1", None),
        ];
        for (track, expected) in cases {
            assert_eq!(parse_track(track.into()), expected, "{track:?}");
        }
    }
}
