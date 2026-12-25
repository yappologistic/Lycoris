//! Which branches and tags contain a commit: [`Repository::contains`].
//!
//! When the commit-graph is usable ([`crate::graph::HybridGraph`]), answers in process in a
//! single ref scan with memoized generation-pruned reachability (zero subprocesses, a few
//! milliseconds even on 7,500+ refs). Otherwise falls back to `git for-each-ref --contains`
//! once per ref kind so each list stops at [`CONTAINED_LIMIT`] names on its own.
//!
//! # Threading
//!
//! Blocking; run on a background executor. A background read that takes no locks. Setting
//! the [`Interrupt`] stops the walk or git and returns [`GitError::Cancelled`].

use bstr::{BString, ByteSlice as _};

use crate::graph::HybridGraph;
use crate::ref_scan::{RefTargets, present};
use crate::{GitError, Interrupt, Oid, Repository};

/// The most names of each kind a [`Containment`] lists.
pub const CONTAINED_LIMIT: usize = 50;

/// The refs whose history holds a commit: [`Repository::contains`]. Names are short
/// (`main`, `origin/main`, `v1.0`) and in git's order (by name).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Containment {
    /// Local branches.
    pub branches: Vec<BString>,
    /// Remote-tracking branches (a remote's symbolic `HEAD` left out).
    pub remote_branches: Vec<BString>,
    /// Tags.
    pub tags: Vec<BString>,
    /// Whether a list was cut at [`CONTAINED_LIMIT`]: more refs contain the commit.
    pub truncated: bool,
}

impl Containment {
    /// Whether no ref contains the commit.
    pub fn is_empty(&self) -> bool {
        self.branches.is_empty() && self.remote_branches.is_empty() && self.tags.is_empty()
    }
}

impl Repository {
    /// The branches, remote-tracking branches and tags that contain commit `oid`, the first
    /// [`CONTAINED_LIMIT`] of each. Hidden ref namespaces are left out.
    pub fn contains(&self, oid: Oid, interrupt: &Interrupt) -> Result<Containment, GitError> {
        if let Some(containment) = self.list_refs(|| self.contains_in_graph(oid, interrupt))? {
            return Ok(containment);
        }
        let mut containment = Containment::default();
        let (branches, cut_branches) = self.refs_containing(oid, "refs/heads/", interrupt)?;
        let (remote_branches, cut_remotes) =
            self.refs_containing(oid, "refs/remotes/", interrupt)?;
        let (tags, cut_tags) = self.refs_containing(oid, "refs/tags/", interrupt)?;
        containment.branches = branches;
        containment.remote_branches = remote_branches;
        containment.tags = tags;
        containment.truncated = cut_branches || cut_remotes || cut_tags;
        Ok(containment)
    }

    /// In-process containment via [`HybridGraph`] + [`RefTargets`]. Returns `Ok(None)` when
    /// the commit-graph is unavailable or unusable, letting [`Repository::contains`] fall back
    /// to `git for-each-ref`.
    fn contains_in_graph(
        &self,
        oid: Oid,
        interrupt: &Interrupt,
    ) -> Result<Option<Containment>, GitError> {
        if interrupt.is_interrupted() {
            return Err(GitError::Cancelled {
                what: "containment walk".to_owned(),
            });
        }
        let repo = self.gix();
        let Some(mut hybrid) = HybridGraph::open(&repo) else {
            return Ok(None);
        };
        // A missing/non-commit target must produce git's error, so let the git fallback run.
        if !repo.has_object(gix::ObjectId::from(oid)) {
            return Ok(None);
        }
        let Ok(target_node) = hybrid.load(oid, interrupt)? else {
            return Ok(None);
        };
        let Ok(target_key) = hybrid.order_key(target_node) else {
            return Ok(None);
        };
        let target_in_graph = target_node < hybrid.graph_len();

        let platform = repo
            .references()
            .map_err(|error| GitError::gix("cannot list refs", error))?;
        let iter = platform
            .all()
            .map_err(|error| GitError::gix("cannot list refs", error))?;
        let targets = RefTargets::new(self, &repo);

        let mut heads: Vec<(BString, Oid)> = Vec::new();
        let mut remotes: Vec<(BString, Oid)> = Vec::new();
        let mut tags: Vec<(BString, Oid)> = Vec::new();

        for reference in iter.filter_map(|listed| present(&repo, listed)) {
            let mut reference = match reference {
                Ok(reference) => reference,
                Err(error) if crate::UnreadableRef::undecodable(&error).is_some() => continue,
                Err(error) => return Err(GitError::gix("cannot read a ref", error)),
            };
            if matches!(reference.target(), gix::refs::TargetRef::Symbolic(_)) {
                continue;
            }
            let (bucket_idx, short) = {
                let full = reference.name().as_bstr();
                if self.hidden_refs().is_hidden(full) {
                    continue;
                }
                if let Some(short) = full.strip_prefix(b"refs/heads/") {
                    (0_u8, BString::from(short))
                } else if let Some(short) = full.strip_prefix(b"refs/remotes/") {
                    (1_u8, BString::from(short))
                } else if let Some(short) = full.strip_prefix(b"refs/tags/") {
                    (2_u8, BString::from(short))
                } else {
                    continue;
                }
            };
            let Ok(resolved) = targets.resolve(&mut reference) else {
                continue;
            };
            let is_commit = resolved.is_graph_commit()
                || repo
                    .find_header(resolved.id)
                    .is_ok_and(|h| h.kind() == gix::object::Kind::Commit);
            if !is_commit {
                continue;
            }
            let entry = (short, Oid::from(resolved.id));
            match bucket_idx {
                0 => heads.push(entry),
                1 => remotes.push(entry),
                _ => tags.push(entry),
            }
        }

        heads.sort_by(|a, b| a.0.cmp(&b.0));
        remotes.sort_by(|a, b| a.0.cmp(&b.0));
        tags.sort_by(|a, b| a.0.cmp(&b.0));

        let mut state = vec![0_u8; hybrid.len()];
        if let Some(slot) = state.get_mut(target_node as usize) {
            *slot = 1;
        }

        let mut filter =
            |entries: Vec<(BString, Oid)>| -> Result<Option<(Vec<BString>, bool)>, GitError> {
                let mut kept = Vec::new();
                let mut truncated = false;
                for (name, tip) in entries {
                    let Ok(reaches) = hybrid.reaches_marked(
                        tip,
                        target_key,
                        target_in_graph,
                        &mut state,
                        interrupt,
                    )?
                    else {
                        return Ok(None);
                    };
                    if reaches {
                        if kept.len() == CONTAINED_LIMIT {
                            truncated = true;
                            break;
                        }
                        kept.push(name);
                    }
                }
                Ok(Some((kept, truncated)))
            };

        let Some((branches, cut_branches)) = filter(heads)? else {
            return Ok(None);
        };
        let Some((remote_branches, cut_remotes)) = filter(remotes)? else {
            return Ok(None);
        };
        let Some((tags, cut_tags)) = filter(tags)? else {
            return Ok(None);
        };

        Ok(Some(Containment {
            branches,
            remote_branches,
            tags,
            truncated: cut_branches || cut_remotes || cut_tags,
        }))
    }

    /// The short names of the refs under `prefix` that contain `oid`, at most
    /// [`CONTAINED_LIMIT`], and whether there are more.
    fn refs_containing(
        &self,
        oid: Oid,
        prefix: &str,
        interrupt: &Interrupt,
    ) -> Result<(Vec<BString>, bool), GitError> {
        // One more than is kept tells whether the list was cut. Symbolic refs
        // (`origin/HEAD`) and hidden namespaces are dropped afterwards, so a few more are
        // asked for than can be dropped in a usual repository.
        let asked = CONTAINED_LIMIT + 1 + self.hidden_refs().prefixes().len() + 8;
        let output = self
            .git()
            // Where git would use a commit-graph, `HybridGraph` found it unusable.
            .config("core.commitGraph", "false")
            .args(["for-each-ref", "--format=%(refname)%00%(symref)"])
            .arg(format!("--count={asked}"))
            .arg("--contains")
            .arg(oid.to_string())
            .arg(prefix)
            .background_read()
            .run(interrupt)?
            .ensure_success()?;
        let mut names: Vec<BString> = output
            .stdout
            .lines()
            .filter_map(|line| {
                let (name, symref) = line.split_once_str(&[0u8])?;
                (symref.is_empty() && !self.hidden_refs().is_hidden(name.as_bstr()))
                    .then(|| name.strip_prefix(prefix.as_bytes()).unwrap_or(name).into())
            })
            .collect();
        let cut = names.len() > CONTAINED_LIMIT;
        names.truncate(CONTAINED_LIMIT);
        Ok((names, cut))
    }
}
