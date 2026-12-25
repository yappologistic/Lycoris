//! The commits of a repository without a commit-graph, read once and kept.
//!
//! Without a commit-graph (every fresh clone has none) a topological walk needs the parents
//! and the date of every commit before it can show the first one, and git reads the whole
//! history from objects each time. A repository's history only grows at its tips, and an
//! object never changes, so the engine keeps what it read: the first walk reads the history,
//! and each later one (after a commit, a fetch, a change of scope, a search) reads only the
//! commits that are new.
//!
//! What one commit says depends on its id, on the shallow boundary (a commit there has no
//! parents) and on the replacement refs (`git replace`) the object database was opened with:
//! [`Basis`] holds both, and commits kept for one basis are never used for another.
//!
//! With a commit-graph the same structure holds the commits the graph lacks, for one walk: they
//! are few, and their parents are positions of that graph.
//!
//! The commits are shared, not copied: a walk holds an `Arc` of the ones it started from, and
//! a later walk that needs more extends them in place when no walk holds them, else a copy.
//! About 45 bytes per commit.

use std::collections::HashMap;
use std::sync::Arc;

use gix::commitgraph::{Graph, Position};
use gix::hashtable::hash_table::{Entry, HashTable};
use parking_lot::Mutex;

use super::{WalkObjects, check};
use crate::{GitError, Interrupt};

/// How often a load looks at its interrupt, in commits.
const CHECK_EVERY: usize = 1024;

/// What the commits of a walk depend on besides their ids (module docs).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Basis {
    shallow: Option<Vec<gix::ObjectId>>,
    replacements: Vec<(gix::ObjectId, gix::ObjectId)>,
}

/// The commits kept for one repository, shared by every handle made from it.
#[derive(Debug, Default)]
pub(crate) struct CommitCache {
    kept: Mutex<Option<(Basis, Arc<Commits>)>>,
}

impl CommitCache {
    /// Every commit reachable from `tips`, and the node number of each tip in their order.
    /// Reads through `objects` only the commits not read before. A commit that is missing is
    /// [`GitError::NotFound`].
    ///
    /// Two walks that start together take turns: the second finds what the first read.
    pub(super) fn reachable(
        &self,
        objects: &WalkObjects,
        tips: &[gix::ObjectId],
        interrupt: &Interrupt,
    ) -> Result<(Arc<Commits>, Vec<u32>), GitError> {
        let basis = Basis {
            shallow: objects.shallow.clone(),
            replacements: replacements(&objects.odb),
        };
        let mut kept = loop {
            check(interrupt)?;
            if let Some(kept) = self.kept.try_lock_for(std::time::Duration::from_millis(20)) {
                break kept;
            }
        };
        // Taken out while it grows: a load that fails or is cancelled halfway leaves commits
        // whose parents were not read, which no walk may see.
        let mut commits = match kept.take() {
            Some((of, commits)) if of == basis => commits,
            _ => Arc::default(),
        };
        let known: Option<Vec<u32>> = tips.iter().map(|tip| commits.node(tip)).collect();
        let nodes = match known {
            Some(nodes) => nodes,
            None => Arc::make_mut(&mut commits).load(None, objects, tips, interrupt)?,
        };
        *kept = Some((basis, Arc::clone(&commits)));
        Ok((commits, nodes))
    }
}

impl CommitCache {
    /// The commits kept so far, for their dates alone: a date does not depend on the shallow
    /// boundary, so only the replacements must be those of `repo`. `None` before the first
    /// walk, and while one reads.
    pub(crate) fn kept(&self, repo: &gix::Repository) -> Option<Arc<Commits>> {
        let kept = self.kept.try_lock()?;
        let (basis, commits) = kept.as_ref()?;
        (basis.replacements == replacements(&repo.objects)).then(|| Arc::clone(commits))
    }
}

/// The replaced objects and what replaces each, sorted, as `odb` was opened with them.
fn replacements(odb: &gix::OdbHandle) -> Vec<(gix::ObjectId, gix::ObjectId)> {
    odb.store_ref().replacements().collect()
}

/// The parents of one commit, as node numbers.
#[derive(Clone, Copy, Debug)]
enum Parents {
    Root,
    One(u32),
    Two(u32, u32),
    /// More than two: in [`Commits::octopus`].
    Many,
}

/// Commits by node number, closed under parents. The commits of the commit-graph, if there is
/// one, have the first node numbers, their graph positions; the commits here follow.
#[derive(Clone, Debug, Default)]
pub(crate) struct Commits {
    /// How many commits the graph holds: the first node number here.
    first: u32,
    ids: Vec<gix::ObjectId>,
    /// The committer times as git keeps them ([`super::topo::git_date`]).
    times: Vec<u64>,
    parents: Vec<Parents>,
    octopus: HashMap<u32, Box<[u32]>>,
    /// The node numbers, by the commit's id.
    nodes: HashTable<u32>,
}

impl Commits {
    /// Every commit reachable from `tips` that `graph` does not hold, and the tips' nodes.
    pub(super) fn above(
        graph: &Graph,
        objects: &WalkObjects,
        tips: &[gix::ObjectId],
        interrupt: &Interrupt,
    ) -> Result<(Commits, Vec<u32>), GitError> {
        let mut commits = Commits {
            first: graph.num_commits(),
            ..Commits::default()
        };
        let nodes = commits.load(Some(graph), objects, tips, interrupt)?;
        Ok((commits, nodes))
    }

    /// The committer time of commit `id`, when it is held here and is a plain date after 1970
    /// (any other is left to the reader of the object).
    pub(crate) fn commit_time(&self, id: &gix::hash::oid) -> Option<i64> {
        plain_time(self.time(self.node(id)?)?)
    }

    /// How many commits are held here (the graph's not counted).
    pub(super) fn len(&self) -> usize {
        self.ids.len()
    }

    pub(super) fn id(&self, node: u32) -> Option<gix::ObjectId> {
        self.ids.get(self.index(node)?).copied()
    }

    pub(super) fn time(&self, node: u32) -> Option<u64> {
        self.times.get(self.index(node)?).copied()
    }

    fn index(&self, node: u32) -> Option<usize> {
        Some(node.checked_sub(self.first)? as usize)
    }

    /// Adds the parents of `node` to `out`, first parent first. `None` for a node outside.
    pub(super) fn parents(&self, node: u32, out: &mut Vec<u32>) -> Option<()> {
        match *self.parents.get(self.index(node)?)? {
            Parents::Root => {}
            Parents::One(parent) => out.push(parent),
            Parents::Two(first, second) => out.extend([first, second]),
            Parents::Many => out.extend_from_slice(self.octopus.get(&node)?),
        }
        Some(())
    }

    fn node(&self, id: &gix::hash::oid) -> Option<u32> {
        self.nodes
            .find(hash(id), |&node| {
                self.id(node).is_some_and(|of| of.as_ref() == id)
            })
            .copied()
    }

    /// The node of `id`, made now (and put on `pending`, to be read) when it is new.
    fn node_or_pending(
        &mut self,
        graph: Option<&Graph>,
        id: gix::ObjectId,
        pending: &mut Vec<u32>,
    ) -> Result<u32, GitError> {
        if let Some(Position(position)) = graph.and_then(|graph| graph.lookup(id)) {
            return Ok(position);
        }
        let (first, ids) = (self.first, &self.ids);
        let of = |node: u32| ids.get(node.wrapping_sub(first) as usize);
        let entry = self.nodes.entry(
            hash(&id),
            |&node| of(node) == Some(&id),
            |&node| of(node).map_or(0, |id| hash(id)),
        );
        match entry {
            Entry::Occupied(entry) => Ok(*entry.get()),
            Entry::Vacant(entry) => {
                let node = u32::try_from(ids.len())
                    .ok()
                    .and_then(|index| first.checked_add(index))
                    .ok_or_else(|| GitError::Parse {
                        command: "the history".to_owned(),
                        detail: "more than 2^32 commits".to_owned(),
                    })?;
                entry.insert(node);
                self.ids.push(id);
                self.times.push(0);
                self.parents.push(Parents::Root);
                pending.push(node);
                Ok(node)
            }
        }
    }

    /// Reads every commit reachable from `tips` that is not here yet; the tips' nodes.
    fn load(
        &mut self,
        graph: Option<&Graph>,
        objects: &WalkObjects,
        tips: &[gix::ObjectId],
        interrupt: &Interrupt,
    ) -> Result<Vec<u32>, GitError> {
        let cold = self.ids.is_empty();
        let mut pending = Vec::new();
        let nodes = tips
            .iter()
            .map(|&tip| self.node_or_pending(graph, tip, &mut pending))
            .collect::<Result<_, _>>()?;
        let (mut buffer, mut ids, mut parents) = (Vec::new(), Vec::new(), Vec::new());
        let mut read = 0_usize;
        while let Some(node) = pending.pop() {
            if read.is_multiple_of(CHECK_EVERY) {
                check(interrupt)?;
            }
            read += 1;
            let (Some(index), Some(id)) = (self.index(node), self.id(node)) else {
                continue;
            };
            let time = super::topo::read_object(objects, &id, &mut ids, &mut buffer)?;
            parents.clear();
            for &parent in &ids {
                parents.push(self.node_or_pending(graph, parent, &mut pending)?);
            }
            let of = match *parents.as_slice() {
                [] => Parents::Root,
                [parent] => Parents::One(parent),
                [first, second] => Parents::Two(first, second),
                _ => {
                    self.octopus.insert(node, parents.as_slice().into());
                    Parents::Many
                }
            };
            if let (Some(slot), Some(at)) = (self.parents.get_mut(index), self.times.get_mut(index))
            {
                *slot = of;
                *at = time;
            }
        }
        if cold {
            self.ids.shrink_to_fit();
            self.times.shrink_to_fit();
            self.parents.shrink_to_fit();
        }
        Ok(nodes)
    }
}

/// `time` when it is plainly a date after 1970: not absent, damaged, negative or beyond what
/// a signed time holds.
pub(super) fn plain_time(time: u64) -> Option<i64> {
    i64::try_from(time).ok().filter(|&time| time > 0)
}

/// The hash of a commit id: ids are hashes already.
fn hash(id: &gix::hash::oid) -> u64 {
    id.as_bytes()
        .first_chunk()
        .map_or(0, |bytes| u64::from_le_bytes(*bytes))
}
