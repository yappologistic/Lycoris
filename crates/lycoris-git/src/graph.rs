//! Hybrid commit-graph walks: commit-graph positions for covered history, object database
//! reads for commits newer than the graph.
//!
//! A git commit-graph is closed under parents: every parent of a commit in the graph is also
//! in the graph (encoded as a 32-bit position). Any commit newer than the graph — the common
//! case right after a commit or a fetch — sits in a small acyclic subgraph above the graph,
//! whose leaves point into the graph (or are root commits).
//!
//! [`HybridGraph`] unifies both into one dense `u32` node index space:
//!
//! - `0 .. graph.num_commits()` are commit-graph positions (zero object reads).
//! - `graph.num_commits() ..` are extra commits loaded once from the object database, with
//!   exact generation numbers computed bottom-up from their parents so the strict monotonicity
//!   invariant `order_key(child) > order_key(parent)` holds across every edge (extra → extra,
//!   extra → graph, and graph → graph).
//!
//! # When the graph is usable
//!
//! [`HybridGraph::open`] returns `Some` only when git itself uses the commit-graph:
//! `core.commitGraph` is enabled, the repository is not shallow, no `refs/replace/*` refs are
//! active ([`gix::Repository::commit_graph_if_enabled`]), there is no legacy `info/grafts`
//! file (which git honours by ignoring the commit-graph, while gix does not check it), and
//! generation numbers are present. If any commit has a missing, saturated or non-monotonic
//! generation, or a corrected date below a parent's ([`LAST_PLAIN_DATE`]), operations return
//! [`Unusable`] so the caller falls back to git without the commit-graph.
//!
//! # Operations
//!
//! - [`HybridGraph::compare_walk`]: computes `other..base` (`ahead`) and `base..other`
//!   (`behind`) in exact `git rev-list --topo-order` order in one generation-ordered walk,
//!   plus all merge bases as [`HybridGraph::merge_bases`] finds them.
//! - [`HybridGraph::merge_bases`]: exact `git merge-base --all`, set *and* order. git sorts the
//!   bases by commit date, keeping the order its walk found them in among equal dates, so the
//!   walk replays git's own queue (`paint_down_to_common` in git's `commit-reach.c`): the
//!   graph's generation (corrected commit date, or topological level when a layer lacks
//!   corrected dates), infinite for commits newer than the graph, then commit date, then first
//!   in first out; a commit is queued again each time it gains a flag. It stops early once
//!   one side's non-stale frontier is empty, but only once the commits newer than the graph
//!   are behind it, when children are sure to come before their parents: among the newer
//!   commits, ordered by date alone, a commit already walked can still gain the other side's
//!   flag.
//!
//! # Threading
//!
//! Blocking, single-threaded per instance; build one per background read.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::sync::OnceLock;

use gix::commitgraph::Position;
use gix::objs::Find as _;

use crate::{GitError, Interrupt, Oid};

/// The commit-graph cannot answer this query safely (corrupt, saturated or non-monotonic
/// generations, or a non-commit/missing tip); the caller falls back to git or object traversal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Unusable;

/// The last date a commit-graph holds as it is. The file keeps 34 bits of a date, so one before
/// 1970 reads as `2^34 - s`, above this.
///
/// The corrected dates of its children are raised above it, but git before 2.54 cut that
/// correction off at 32 bits: they order *below* their parent, and a walk that relies on the
/// order misses commits, in git too. Nothing in the file tells which git wrote it, so the whole
/// graph is checked once a walk meets such a date ([`HybridGraph::children_order_last`]).
const LAST_PLAIN_DATE: u64 = (1 << 33) - 1;

/// One extra commit newer than the commit-graph, read once from the object database.
struct ExtraCommit {
    id: gix::ObjectId,
    tree_id: gix::ObjectId,
    parents: Vec<u32>,
    /// Signed Unix committer timestamp, for `merge-base` ordering and tie-breaking.
    commit_time: i64,
    /// Generation metric matching the graph's (`corrected_commit_date` if v2, else v1 level).
    order_key: u64,
}

/// The result of [`HybridGraph::compare_walk`]: both sides in `git rev-list --topo-order`
/// order and all maximal merge bases in `git merge-base --all` order.
#[derive(Debug)]
pub(crate) struct CompareWalkResult {
    /// `git rev-list --topo-order other..base`.
    pub(crate) ahead: Vec<Oid>,
    /// `git rev-list --topo-order base..other`.
    pub(crate) behind: Vec<Oid>,
    /// `git merge-base --all base other`; the first entry is `git merge-base base other`.
    pub(crate) merge_bases: Vec<Oid>,
}

/// Reachable from side 1 (`base` / `a`).
const COMMIT1: u8 = 1 << 0;
/// Reachable from side 2 (`other` / `b`).
const COMMIT2: u8 = 1 << 1;
/// Strictly beneath a common ancestor (or already emitted as a common ancestor).
const STALE: u8 = 1 << 2;
/// Currently queued in the priority queue.
const ENQUEUED: u8 = 1 << 3;
/// Recorded as a merge-base candidate.
const RESULT: u8 = 1 << 4;

/// git's `GENERATION_NUMBER_INFINITY` (`(1 << 63) - 1`, not `u64::MAX`): the generation git
/// gives a commit outside the commit-graph.
const GIT_GENERATION_INFINITY: u64 = (1 << 63) - 1;

/// git's merge-base queue, replayed by [`HybridGraph::merge_base_nodes`] (module docs).
///
/// Entries order by git's generation, then date, then first in first out; a commit is queued
/// again each time it gains a flag, as git does, and a queue entry is stale when its commit is.
struct GitQueue {
    heap: BinaryHeap<(u64, u64, Reverse<u64>, u32)>,
    /// Insertion counter: the first-in-first-out tie-break.
    seq: u64,
    /// `COMMIT1`, `COMMIT2`, `STALE` and `RESULT` per node.
    flags: Vec<u8>,
    /// Queue entries per node.
    entries: Vec<u32>,
    /// Entries whose commit is not stale (git's `queue_has_nonstale`).
    non_stale: usize,
    /// Non-stale entries carrying `COMMIT1` and `COMMIT2`.
    sides: [usize; 2],
}

#[expect(
    clippy::indexing_slicing,
    reason = "node indices come from load() or parents() and are < the graph's len(), the size of every vector"
)]
impl GitQueue {
    fn new(size: usize) -> GitQueue {
        GitQueue {
            heap: BinaryHeap::new(),
            seq: 0,
            flags: vec![0; size],
            entries: vec![0; size],
            non_stale: 0,
            sides: [0; 2],
        }
    }

    /// Adds (`add`) or removes `count` entries of a commit with `flags` to the counts.
    fn count(&mut self, flags: u8, count: usize, add: bool) {
        if flags & STALE != 0 {
            return;
        }
        let change = |value: &mut usize| {
            *value = if add {
                value.saturating_add(count)
            } else {
                value.saturating_sub(count)
            };
        };
        change(&mut self.non_stale);
        if flags & COMMIT1 != 0 {
            change(&mut self.sides[0]);
        }
        if flags & COMMIT2 != 0 {
            change(&mut self.sides[1]);
        }
    }

    /// git's `p->object.flags |= flags; prio_queue_put(queue, p)`.
    fn put(&mut self, graph: &HybridGraph, node: u32, gained: u8) -> Result<(), Unusable> {
        let generation = graph.git_generation(node)?;
        let old = self.flags[node as usize];
        let new = old | gained;
        let queued = self.entries[node as usize] as usize;
        self.count(old, queued, false);
        self.count(new, queued + 1, true);
        self.flags[node as usize] = new;
        self.entries[node as usize] += 1;
        self.heap
            .push((generation, graph.git_date(node), Reverse(self.seq), node));
        self.seq += 1;
        Ok(())
    }

    /// git's `prio_queue_get`.
    fn pop(&mut self) -> Option<u32> {
        let (_, _, _, node) = self.heap.pop()?;
        let flags = self.flags[node as usize];
        self.count(flags, 1, false);
        self.entries[node as usize] = self.entries[node as usize].saturating_sub(1);
        Some(node)
    }

    /// Whether the walk can stop before git's would without changing its answer: the next
    /// entry's generation is below git's infinity, so no commit newer than the graph (nor a
    /// graph commit at or above infinity) is queued or can be queued again; children come
    /// before parents from here on, so every flag a commit gets is final when it is popped;
    /// and one side has no non-stale commit queued, so no commit can become a new candidate.
    fn may_stop_early(&self) -> bool {
        self.sides.contains(&0)
            && self
                .heap
                .peek()
                .is_some_and(|&(generation, _, _, _)| generation < GIT_GENERATION_INFINITY)
    }
}

/// A commit-graph extended with any commits newer than it (module docs).
pub(crate) struct HybridGraph {
    graph: gix::commitgraph::Graph,
    odb: gix::OdbHandle,
    object_hash: gix::hash::Kind,
    /// Number of commits in `graph`: indices below this are graph positions.
    graph_len: u32,
    /// Whether every layer of `graph` has corrected commit dates (generation v2).
    /// One metric is used for all commits so keys are comparable across layers and extras.
    corrected_dates: bool,
    /// What [`HybridGraph::children_order_last`] found, once asked.
    children_order_last: OnceLock<bool>,
    extra: Vec<ExtraCommit>,
    extra_index: HashMap<gix::ObjectId, u32>,
}

impl HybridGraph {
    /// Opens the repository's commit-graph when git itself would use it for revision walks
    /// (module docs).
    pub(crate) fn open(repo: &gix::Repository) -> Option<HybridGraph> {
        if repo.common_dir().join("info").join("grafts").exists() {
            return None;
        }
        let graph = repo.commit_graph_if_enabled().ok().flatten()?;
        if !graph.generation_numbers_available() {
            return None;
        }
        let graph_len = graph.num_commits();
        Some(HybridGraph {
            corrected_dates: graph.corrected_commit_dates_available(),
            children_order_last: OnceLock::new(),
            graph,
            odb: repo.objects.clone(),
            object_hash: repo.object_hash(),
            graph_len,
            extra: Vec::new(),
            extra_index: HashMap::new(),
        })
    }

    /// The underlying commit-graph.
    pub(crate) fn commit_graph(&self) -> &gix::commitgraph::Graph {
        &self.graph
    }

    /// Number of commits inside the commit-graph (`node < graph_len()` is a graph position).
    pub(crate) fn graph_len(&self) -> u32 {
        self.graph_len
    }

    /// The commit-graph position of `oid` if it is covered by the graph (O(log N), no ODB read).
    pub(crate) fn graph_position(&self, oid: Oid) -> Option<u32> {
        self.graph
            .lookup(gix::ObjectId::from(oid))
            .map(|Position(pos)| pos)
    }

    /// Number of commits currently addressable (graph + loaded extras).
    pub(crate) fn len(&self) -> usize {
        self.graph_len as usize + self.extra.len()
    }

    /// The root tree id of `node`. Zero ODB reads for graph commits.
    pub(crate) fn root_tree(&self, node: u32) -> Result<gix::ObjectId, Unusable> {
        if node < self.graph_len {
            Ok(self
                .graph
                .commit_at(Position(node))
                .root_tree_id()
                .to_owned())
        } else {
            self.extra
                .get((node - self.graph_len) as usize)
                .map(|c| c.tree_id)
                .ok_or(Unusable)
        }
    }

    /// Loads `oid` (and any ancestors not yet in the commit-graph) into the unified index
    /// space. Commits in the graph take O(log N) and read no object; extra commits are read
    /// once from the ODB and receive exact bottom-up generation keys.
    pub(crate) fn load(
        &mut self,
        oid: Oid,
        interrupt: &Interrupt,
    ) -> Result<Result<u32, Unusable>, GitError> {
        struct Frame {
            id: gix::ObjectId,
            tree_id: gix::ObjectId,
            commit_time: i64,
            raw_parents: Vec<gix::ObjectId>,
            next_parent: usize,
            resolved_parents: Vec<u32>,
        }

        let id = gix::ObjectId::from(oid);
        if let Some(node) = self.lookup_existing(&id) {
            return Ok(Ok(node));
        }

        // Iterative post-order DFS over the extra subgraph (commits outside the commit-graph).
        // Because the commit-graph is closed under parents, every path stops at either a graph
        // commit, an already-loaded extra commit, or a root commit.
        let mut buffer = Vec::new();
        let mut on_stack: HashSet<gix::ObjectId> = HashSet::new();
        let mut stack: Vec<Frame> = Vec::new();
        let mut reads = 0usize;

        let Some((tree_id, commit_time, raw_parents)) = self.read_extra_commit(&id, &mut buffer)?
        else {
            return Ok(Err(Unusable));
        };
        on_stack.insert(id);
        stack.push(Frame {
            id,
            tree_id,
            commit_time,
            raw_parents,
            next_parent: 0,
            resolved_parents: Vec::new(),
        });

        while let Some(frame) = stack.last_mut() {
            if frame.next_parent < frame.raw_parents.len() {
                let parent_id = frame.raw_parents.get(frame.next_parent).copied();
                frame.next_parent += 1;
                let Some(parent_id) = parent_id else {
                    return Ok(Err(Unusable));
                };
                if let Some(parent_node) = self.lookup_existing(&parent_id) {
                    frame.resolved_parents.push(parent_node);
                    continue;
                }
                if on_stack.contains(&parent_id) {
                    // Cycle in commit history (corrupt repo).
                    return Ok(Err(Unusable));
                }
                reads += 1;
                if reads.is_multiple_of(4_096) && interrupt.is_interrupted() {
                    return Err(GitError::Cancelled {
                        what: "commit graph walk".to_owned(),
                    });
                }
                let Some((p_tree, p_time, p_parents)) =
                    self.read_extra_commit(&parent_id, &mut buffer)?
                else {
                    return Ok(Err(Unusable));
                };
                on_stack.insert(parent_id);
                stack.push(Frame {
                    id: parent_id,
                    tree_id: p_tree,
                    commit_time: p_time,
                    raw_parents: p_parents,
                    next_parent: 0,
                    resolved_parents: Vec::new(),
                });
            } else {
                let Some(finished) = stack.pop() else {
                    break;
                };
                on_stack.remove(&finished.id);
                let Ok(order_key) =
                    self.compute_extra_key(finished.commit_time, &finished.resolved_parents)
                else {
                    return Ok(Err(Unusable));
                };
                let Ok(node) = u32::try_from(self.len()) else {
                    return Ok(Err(Unusable));
                };
                self.extra.push(ExtraCommit {
                    id: finished.id,
                    tree_id: finished.tree_id,
                    parents: finished.resolved_parents,
                    commit_time: finished.commit_time,
                    order_key,
                });
                self.extra_index.insert(finished.id, node);
                if let Some(child) = stack.last_mut() {
                    child.resolved_parents.push(node);
                }
            }
        }

        match self.lookup_existing(&id) {
            Some(node) => Ok(Ok(node)),
            None => Ok(Err(Unusable)),
        }
    }

    fn lookup_existing(&self, id: &gix::hash::oid) -> Option<u32> {
        if let Some(Position(pos)) = self.graph.lookup(id) {
            return Some(pos);
        }
        self.extra_index.get(id).copied()
    }

    /// Reads a commit outside the graph from the ODB, returning `(tree, committer_time, parents)`.
    /// Returns `Ok(None)` if the object is missing or not a commit (e.g. a tag or corrupt).
    fn read_extra_commit(
        &self,
        id: &gix::hash::oid,
        buffer: &mut Vec<u8>,
    ) -> Result<Option<(gix::ObjectId, i64, Vec<gix::ObjectId>)>, GitError> {
        let Some(data) = self
            .odb
            .try_find(id, buffer)
            .map_err(|error| GitError::gix(format!("cannot read commit {id}"), error))?
        else {
            return Ok(None);
        };
        if data.kind != gix::object::Kind::Commit {
            return Ok(None);
        }
        let Ok(commit) = gix::objs::CommitRef::from_bytes(data.data, self.object_hash) else {
            return Ok(None);
        };
        let tree_id = commit.tree();
        let commit_time = commit
            .committer()
            .ok()
            .and_then(|sig| sig.time().ok())
            .map_or(0, |t| t.seconds);
        let parents = commit.parents().collect();
        Ok(Some((tree_id, commit_time, parents)))
    }

    /// Computes the exact generation key for an extra commit whose parents are already loaded.
    fn compute_extra_key(&self, commit_time: i64, parents: &[u32]) -> Result<u64, Unusable> {
        let mut max_parent_plus_one: u64 = 0;
        for &parent in parents {
            let parent_key = self.order_key(parent)?;
            let next = parent_key.checked_add(1).ok_or(Unusable)?;
            if next > max_parent_plus_one {
                max_parent_plus_one = next;
            }
        }
        if self.corrected_dates {
            let date = u64::try_from(commit_time).unwrap_or(0);
            let key = date.max(max_parent_plus_one);
            if key == u64::MAX {
                return Err(Unusable);
            }
            Ok(key)
        } else {
            let level = max_parent_plus_one.max(1);
            if level >= u64::from(gix::commitgraph::GENERATION_NUMBER_MAX) {
                return Err(Unusable);
            }
            Ok(level)
        }
    }

    /// Strict generation ordering key for `node`. Returns `Err(Unusable)` if the commit-graph
    /// holds a missing or saturated generation number, or dates before 1970 that git corrected
    /// wrongly ([`LAST_PLAIN_DATE`]).
    pub(crate) fn order_key(&self, node: u32) -> Result<u64, Unusable> {
        if node < self.graph_len {
            let commit = self.graph.commit_at(Position(node));
            if self.corrected_dates {
                if commit.committer_timestamp() > LAST_PLAIN_DATE && !self.children_order_last() {
                    return Err(Unusable);
                }
                let key = commit
                    .corrected_commit_date()
                    .ok()
                    .flatten()
                    .ok_or(Unusable)?;
                if key == u64::MAX {
                    return Err(Unusable);
                }
                Ok(key)
            } else {
                let generation = commit.generation();
                if generation == 0 || generation >= gix::commitgraph::GENERATION_NUMBER_MAX {
                    return Err(Unusable);
                }
                Ok(u64::from(generation))
            }
        } else {
            self.extra
                .get((node - self.graph_len) as usize)
                .map(|c| c.order_key)
                .ok_or(Unusable)
        }
    }

    /// Whether every commit of the graph has a later corrected date than its parents.
    fn children_order_last(&self) -> bool {
        let date = |commit: &gix::commitgraph::file::Commit<'_>| {
            commit.corrected_commit_date().ok().flatten()
        };
        *self.children_order_last.get_or_init(|| {
            (0..self.graph_len).all(|node| {
                let commit = self.graph.commit_at(Position(node));
                let own = date(&commit);
                commit.iter_parents().all(|parent| {
                    parent.is_ok_and(|parent| {
                        parent.0 < self.graph_len && date(&self.graph.commit_at(parent)) < own
                    })
                })
            })
        })
    }

    /// Committer timestamp of `node` for ordering ties, not an exact time: for graph commits
    /// it is the commit-graph's 34-bit `CDAT` value as git itself reads it (a date before 1970
    /// or after 2514 is not the commit's own), for newer commits the commit's signed time.
    /// [`HybridGraph::merge_bases`] orders by git's unsigned `git_date` instead.
    pub(crate) fn commit_time(&self, node: u32) -> i64 {
        if node < self.graph_len {
            i64::try_from(self.graph.commit_at(Position(node)).committer_timestamp())
                .unwrap_or(i64::MAX)
        } else {
            self.extra
                .get((node - self.graph_len) as usize)
                .map_or(0, |c| c.commit_time)
        }
    }

    /// Object id of `node`.
    pub(crate) fn oid(&self, node: u32) -> Oid {
        if node < self.graph_len {
            Oid::from(self.graph.id_at(Position(node)).to_owned())
        } else if let Some(extra) = self.extra.get((node - self.graph_len) as usize) {
            Oid::from(extra.id)
        } else {
            debug_assert!(false, "node index {node} out of bounds");
            Oid::from(gix::ObjectId::null(self.object_hash))
        }
    }

    /// The first parent of `node`, or `None` for a root commit, without allocating.
    pub(crate) fn first_parent(&self, node: u32) -> Result<Option<u32>, Unusable> {
        if node < self.graph_len {
            let Some(parent) = self.graph.commit_at(Position(node)).iter_parents().next() else {
                return Ok(None);
            };
            let Position(pos) = parent.map_err(|_| Unusable)?;
            if pos >= self.graph_len {
                return Err(Unusable);
            }
            Ok(Some(pos))
        } else {
            let extra = self
                .extra
                .get((node - self.graph_len) as usize)
                .ok_or(Unusable)?;
            Ok(extra.parents.first().copied())
        }
    }

    /// Fills `parents` with the parent node indices of `node`, first parent first.
    pub(crate) fn parents(&self, node: u32, parents: &mut Vec<u32>) -> Result<(), Unusable> {
        parents.clear();
        if node < self.graph_len {
            for parent in self.graph.commit_at(Position(node)).iter_parents() {
                let Position(pos) = parent.map_err(|_| Unusable)?;
                if pos >= self.graph_len {
                    return Err(Unusable);
                }
                parents.push(pos);
            }
        } else {
            let extra = self
                .extra
                .get((node - self.graph_len) as usize)
                .ok_or(Unusable)?;
            parents.extend_from_slice(&extra.parents);
        }
        Ok(())
    }

    /// Computes `ahead` (`other..base`), `behind` (`base..other`), both in exact
    /// `git rev-list --topo-order` order, and `merge_bases` (`git merge-base --all` order)
    /// in **one single generation-ordered walk**.
    pub(crate) fn compare_walk(
        &mut self,
        base: Oid,
        other: Oid,
        interrupt: &Interrupt,
    ) -> Result<Result<CompareWalkResult, Unusable>, GitError> {
        let base_node = match self.load(base, interrupt)? {
            Ok(node) => node,
            Err(Unusable) => return Ok(Err(Unusable)),
        };
        let other_node = match self.load(other, interrupt)? {
            Ok(node) => node,
            Err(Unusable) => return Ok(Err(Unusable)),
        };
        if base_node == other_node {
            return Ok(Ok(CompareWalkResult {
                ahead: Vec::new(),
                behind: Vec::new(),
                merge_bases: vec![base],
            }));
        }
        let painted = match self.paint(base_node, other_node, interrupt)? {
            Ok(painted) => painted,
            Err(Unusable) => return Ok(Err(Unusable)),
        };
        let Ok(ahead_nodes) = self.topo_order(&painted.ahead, &painted.flags, COMMIT1) else {
            return Ok(Err(Unusable));
        };
        let Ok(behind_nodes) = self.topo_order(&painted.behind, &painted.flags, COMMIT2) else {
            return Ok(Err(Unusable));
        };
        let merge_bases = match self.merge_base_nodes(base_node, other_node, interrupt)? {
            Ok(bases) => bases,
            Err(Unusable) => return Ok(Err(Unusable)),
        };
        Ok(Ok(CompareWalkResult {
            ahead: ahead_nodes.into_iter().map(|n| self.oid(n)).collect(),
            behind: behind_nodes.into_iter().map(|n| self.oid(n)).collect(),
            merge_bases: merge_bases.into_iter().map(|n| self.oid(n)).collect(),
        }))
    }

    /// All maximal common ancestors of `a` and `b` (`git merge-base --all`), in git's order:
    /// descending commit date, equal dates in the order git's walk finds them (module docs).
    pub(crate) fn merge_bases(
        &mut self,
        a: Oid,
        b: Oid,
        interrupt: &Interrupt,
    ) -> Result<Result<Vec<Oid>, Unusable>, GitError> {
        let a_node = match self.load(a, interrupt)? {
            Ok(node) => node,
            Err(Unusable) => return Ok(Err(Unusable)),
        };
        let b_node = match self.load(b, interrupt)? {
            Ok(node) => node,
            Err(Unusable) => return Ok(Err(Unusable)),
        };
        if a_node == b_node {
            return Ok(Ok(vec![a]));
        }
        Ok(self
            .merge_base_nodes(a_node, b_node, interrupt)?
            .map(|bases| bases.into_iter().map(|n| self.oid(n)).collect()))
    }

    /// The date git orders `node` by, unsigned as git's `timestamp_t` is: the commit-graph's
    /// 34-bit `CDAT` value for graph commits, the commit's own for newer ones. A pre-1970
    /// date is huge either way (`2^34 - s` in the graph, `2^64 - s` parsed from the commit,
    /// as git's `strtoumax` reads `-s`), so it sorts before every later date.
    pub(crate) fn git_date(&self, node: u32) -> u64 {
        if node < self.graph_len {
            self.graph.commit_at(Position(node)).committer_timestamp()
        } else {
            self.extra
                .get((node - self.graph_len) as usize)
                .map_or(0, |c| c.commit_time.cast_unsigned())
        }
    }

    /// The generation git's merge-base walk orders `node` by: the graph's (corrected commit
    /// date with v2 in every layer, topological level otherwise), and
    /// [`GIT_GENERATION_INFINITY`] for commits outside the graph and for a recorded `0`, which
    /// git reads as "none". A pre-1970 commit's corrected date is above that infinity (its
    /// date is `2^64 - s` to git), so git walks it before the commits newer than the graph.
    fn git_generation(&self, node: u32) -> Result<u64, Unusable> {
        if node >= self.graph_len {
            return Ok(GIT_GENERATION_INFINITY);
        }
        let key = self.order_key(node)?;
        Ok(if key == 0 {
            GIT_GENERATION_INFINITY
        } else {
            key
        })
    }

    /// `git merge-base --all a b` as node indices, `a != b` (module docs: a replay of git's
    /// `paint_down_to_common`, then `remove_redundant` and the sort by date).
    #[expect(
        clippy::indexing_slicing,
        reason = "all node indices come from load() or parents() and are < self.len()"
    )]
    fn merge_base_nodes(
        &self,
        a: u32,
        b: u32,
        interrupt: &Interrupt,
    ) -> Result<Result<Vec<u32>, Unusable>, GitError> {
        let mut queue = GitQueue::new(self.len());
        if queue.put(self, a, COMMIT1).is_err() || queue.put(self, b, COMMIT2).is_err() {
            return Ok(Err(Unusable));
        }
        let mut found = Vec::new();
        let mut parents = Vec::new();
        let mut popped = 0_usize;
        while queue.non_stale > 0 {
            if queue.may_stop_early() {
                break;
            }
            let Some(node) = queue.pop() else {
                break;
            };
            popped += 1;
            if popped % 4_096 == 1 && interrupt.is_interrupted() {
                return Err(GitError::Cancelled {
                    what: "merge base walk".to_owned(),
                });
            }
            let cur = queue.flags[node as usize];
            let mut pass = cur & (COMMIT1 | COMMIT2 | STALE);
            if pass == (COMMIT1 | COMMIT2) {
                if cur & RESULT == 0 {
                    queue.flags[node as usize] |= RESULT;
                    found.push(node);
                }
                pass |= STALE;
            }
            if self.parents(node, &mut parents).is_err() {
                return Ok(Err(Unusable));
            }
            let Ok(key) = self.order_key(node) else {
                return Ok(Err(Unusable));
            };
            for &parent in &parents {
                // Strict monotonicity at every edge guards the early stop and
                // `remove_redundant` against a corrupt graph.
                match self.order_key(parent) {
                    Ok(parent_key) if parent_key < key => {}
                    _ => return Ok(Err(Unusable)),
                }
                if queue.flags[parent as usize] & pass == pass {
                    continue;
                }
                if queue.put(self, parent, pass).is_err() {
                    return Ok(Err(Unusable));
                }
            }
        }
        let flags = queue.flags;

        // git keeps the candidates no later walk made stale, drops any that is an ancestor of
        // another, then sorts by date (stable: equal dates keep the walk's order).
        let mut bases: Vec<u32> = found
            .into_iter()
            .filter(|&node| flags[node as usize] & STALE == 0)
            .collect();
        if bases.len() > 1 {
            bases = match self.remove_redundant(&bases) {
                Ok(bases) => bases,
                Err(Unusable) => return Ok(Err(Unusable)),
            };
        }
        bases.sort_by_key(|&node| Reverse(self.git_date(node)));
        Ok(Ok(bases))
    }

    /// Generation-ordered two-color paint from `a` (`COMMIT1`) and `b` (`COMMIT2`) collecting
    /// the commits only one side reaches, until neither side has a non-stale commit queued.
    /// Strictly decreasing keys mean every commit's flags are final when it is popped.
    #[expect(
        clippy::indexing_slicing,
        reason = "all node indices come from load() or parents() and are < self.len()"
    )]
    fn paint(
        &self,
        a: u32,
        b: u32,
        interrupt: &Interrupt,
    ) -> Result<Result<Painted, Unusable>, GitError> {
        let size = self.len();
        let mut flags = vec![0_u8; size];
        let mut heap: BinaryHeap<(u64, i64, Reverse<u64>, u32)> = BinaryHeap::new();
        let mut seq = 0_u64;
        // Count of ENQUEUED non-stale commits carrying COMMIT1 and COMMIT2 respectively.
        let mut non_stale = [0_usize; 2];

        let update_counts = |non_stale: &mut [usize; 2], f: u8, add: bool| {
            if f & STALE != 0 {
                return;
            }
            if f & COMMIT1 != 0 {
                if add {
                    non_stale[0] += 1;
                } else {
                    non_stale[0] = non_stale[0].saturating_sub(1);
                }
            }
            if f & COMMIT2 != 0 {
                if add {
                    non_stale[1] += 1;
                } else {
                    non_stale[1] = non_stale[1].saturating_sub(1);
                }
            }
        };

        let enqueue = |node: u32,
                       new_flags: u8,
                       flags: &mut [u8],
                       non_stale: &mut [usize; 2],
                       heap: &mut BinaryHeap<(u64, i64, Reverse<u64>, u32)>,
                       seq: &mut u64|
         -> Result<(), Unusable> {
            let cur = flags[node as usize];
            if cur & ENQUEUED != 0 {
                update_counts(non_stale, cur, false);
                let updated = cur | new_flags;
                flags[node as usize] = updated;
                update_counts(non_stale, updated, true);
            } else {
                let key = self.order_key(node)?;
                let time = self.commit_time(node);
                let updated = cur | new_flags | ENQUEUED;
                flags[node as usize] = updated;
                update_counts(non_stale, updated, true);
                heap.push((key, time, Reverse(*seq), node));
                *seq += 1;
            }
            Ok(())
        };

        if enqueue(a, COMMIT1, &mut flags, &mut non_stale, &mut heap, &mut seq).is_err()
            || enqueue(b, COMMIT2, &mut flags, &mut non_stale, &mut heap, &mut seq).is_err()
        {
            return Ok(Err(Unusable));
        }

        let mut ahead = Vec::new();
        let mut behind = Vec::new();
        let mut parents = Vec::new();
        let mut popped = 0_usize;

        while let Some((key, _, _, node)) = heap.pop() {
            if non_stale == [0, 0] {
                break;
            }
            popped += 1;
            if popped % 4_096 == 1 && interrupt.is_interrupted() {
                return Err(GitError::Cancelled {
                    what: "comparison".to_owned(),
                });
            }
            let cur = flags[node as usize];
            update_counts(&mut non_stale, cur, false);
            flags[node as usize] = cur & !ENQUEUED;

            let mut pass = cur & (COMMIT1 | COMMIT2 | STALE);
            if pass == (COMMIT1 | COMMIT2) {
                pass |= STALE;
            } else if pass == COMMIT1 {
                ahead.push(node);
            } else if pass == COMMIT2 {
                behind.push(node);
            }

            if self.parents(node, &mut parents).is_err() {
                return Ok(Err(Unusable));
            }
            for &parent in &parents {
                // Verify strict monotonicity at every edge: guards against corrupt graphs.
                let Ok(parent_key) = self.order_key(parent) else {
                    return Ok(Err(Unusable));
                };
                if parent_key >= key {
                    return Ok(Err(Unusable));
                }
                let p_flags = flags[parent as usize];
                if (p_flags & pass) != pass
                    && enqueue(
                        parent,
                        pass,
                        &mut flags,
                        &mut non_stale,
                        &mut heap,
                        &mut seq,
                    )
                    .is_err()
                {
                    return Ok(Err(Unusable));
                }
            }
        }

        Ok(Ok(Painted {
            flags,
            ahead,
            behind,
        }))
    }

    /// Drops any commit in `candidates` that is an ancestor of another commit in `candidates`,
    /// keeping the order of the rest (as git's `remove_redundant` does).
    #[expect(
        clippy::indexing_slicing,
        reason = "all node indices come from load() or parents() and are < self.len()"
    )]
    fn remove_redundant(&self, candidates: &[u32]) -> Result<Vec<u32>, Unusable> {
        let mut min_key = u64::MAX;
        for &c in candidates {
            min_key = min_key.min(self.order_key(c)?);
        }
        let mut reachable = vec![false; self.len()];
        let mut stack = Vec::new();
        let mut parents = Vec::new();
        for &c in candidates {
            self.parents(c, &mut parents)?;
            for &p in &parents {
                if !reachable[p as usize] && self.order_key(p)? >= min_key {
                    reachable[p as usize] = true;
                    stack.push(p);
                }
            }
        }
        while let Some(node) = stack.pop() {
            self.parents(node, &mut parents)?;
            for &p in &parents {
                if !reachable[p as usize] && self.order_key(p)? >= min_key {
                    reachable[p as usize] = true;
                    stack.push(p);
                }
            }
        }
        Ok(candidates
            .iter()
            .copied()
            .filter(|&c| !reachable[c as usize])
            .collect())
    }

    /// Orders `nodes` (those whose `flags[n] & (COMMIT1 | COMMIT2 | STALE) == side_mask`)
    /// children before parents in git's `--topo-order` (Kahn's algorithm with a LIFO ready
    /// stack, parents readied in parent order so a merge's second-parent line comes right
    /// after the merge).
    #[expect(
        clippy::indexing_slicing,
        reason = "all node indices come from load() or parents() and are < self.len()"
    )]
    fn topo_order(&self, nodes: &[u32], flags: &[u8], side_mask: u8) -> Result<Vec<u32>, Unusable> {
        if nodes.len() <= 1 {
            return Ok(nodes.to_vec());
        }
        let color_mask = COMMIT1 | COMMIT2 | STALE;
        let in_side = |node: u32| (flags[node as usize] & color_mask) == side_mask;
        let mut children = vec![0_u32; self.len()];
        let mut parents = Vec::new();
        for &node in nodes {
            self.parents(node, &mut parents)?;
            for &parent in parents.iter().filter(|&&p| in_side(p)) {
                children[parent as usize] += 1;
            }
        }
        let mut ready: Vec<u32> = nodes
            .iter()
            .copied()
            .filter(|&node| children[node as usize] == 0)
            .collect();
        let mut order = Vec::with_capacity(nodes.len());
        while let Some(node) = ready.pop() {
            order.push(node);
            self.parents(node, &mut parents)?;
            for &parent in parents.iter().filter(|&&p| in_side(p)) {
                children[parent as usize] -= 1;
                if children[parent as usize] == 0 {
                    ready.push(parent);
                }
            }
        }
        if order.len() != nodes.len() {
            return Err(Unusable);
        }
        Ok(order)
    }

    /// Whether `tip` reaches any target commit marked `REACH_YES` (1) in `state`, using
    /// memoized generation-pruned DFS across repeated queries.
    ///
    /// `state` values: `0` = unknown, `1` = reaches a target, `2` = does not reach any target.
    /// Callers initialize `state` with `1` at every target node before querying tips.
    ///
    /// **Parent-closure shortcut:** when `any_target_in_graph` is `false`, any `tip` already
    /// in the commit-graph immediately returns `false` in O(1) without loading or walking.
    #[expect(
        clippy::indexing_slicing,
        reason = "state is grown to self.len() after loading tip; all node indices are < self.len()"
    )]
    pub(crate) fn reaches_marked(
        &mut self,
        tip: Oid,
        min_target_key: u64,
        any_target_in_graph: bool,
        state: &mut Vec<u8>,
        interrupt: &Interrupt,
    ) -> Result<Result<bool, Unusable>, GitError> {
        if !any_target_in_graph && self.graph_position(tip).is_some() {
            return Ok(Ok(false));
        }
        let tip_node = match self.load(tip, interrupt)? {
            Ok(node) => node,
            Err(Unusable) => return Ok(Err(Unusable)),
        };
        if state.len() < self.len() {
            state.resize(self.len(), 0);
        }
        match state[tip_node as usize] {
            1 => return Ok(Ok(true)),
            2 => return Ok(Ok(false)),
            _ => {}
        }
        let Ok(tip_key) = self.order_key(tip_node) else {
            return Ok(Err(Unusable));
        };
        if tip_key < min_target_key {
            state[tip_node as usize] = 2;
            return Ok(Ok(false));
        }
        // Iterative post-order DFS: every visited node is permanently memoized as 1 or 2,
        // so across thousands of refs each commit is visited at most once in total.
        let mut stack: Vec<(u32, usize, Vec<u32>)> = Vec::new();
        let mut parents = Vec::new();
        if self.parents(tip_node, &mut parents).is_err() {
            return Ok(Err(Unusable));
        }
        stack.push((tip_node, 0, std::mem::take(&mut parents)));
        let mut steps = 0_usize;

        while let Some((node, next_idx, node_parents)) = stack.last_mut() {
            let cur_node = *node;
            if state[cur_node as usize] == 1 {
                stack.pop();
                if let Some((caller, _, _)) = stack.last() {
                    state[*caller as usize] = 1;
                }
                continue;
            }
            if *next_idx < node_parents.len() {
                let p = node_parents[*next_idx];
                *next_idx += 1;
                // Parent-closure shortcut for sub-branches when no target is in the graph.
                if !any_target_in_graph && p < self.graph_len {
                    state[p as usize] = 2;
                    continue;
                }
                match state[p as usize] {
                    1 => {
                        // Found a path to a target! Mark current node and unwind.
                        state[cur_node as usize] = 1;
                        stack.pop();
                        if let Some((parent_caller, _, _)) = stack.last() {
                            state[*parent_caller as usize] = 1;
                        }
                        continue;
                    }
                    2 => continue,
                    _ => {}
                }
                let Ok(cur_key) = self.order_key(cur_node) else {
                    return Ok(Err(Unusable));
                };
                let Ok(p_key) = self.order_key(p) else {
                    return Ok(Err(Unusable));
                };
                if p_key >= cur_key {
                    return Ok(Err(Unusable));
                }
                if p_key < min_target_key {
                    state[p as usize] = 2;
                    continue;
                }
                steps += 1;
                if steps.is_multiple_of(4_096) && interrupt.is_interrupted() {
                    return Err(GitError::Cancelled {
                        what: "containment walk".to_owned(),
                    });
                }
                let mut p_parents = Vec::new();
                if self.parents(p, &mut p_parents).is_err() {
                    return Ok(Err(Unusable));
                }
                stack.push((p, 0, p_parents));
            } else {
                if state[cur_node as usize] == 0 {
                    state[cur_node as usize] = 2;
                }
                let reached = state[cur_node as usize] == 1;
                stack.pop();
                if reached && let Some((caller, _, _)) = stack.last() {
                    state[*caller as usize] = 1;
                }
            }
        }
        Ok(Ok(state[tip_node as usize] == 1))
    }
}

/// Output of [`HybridGraph::paint`].
struct Painted {
    flags: Vec<u8>,
    ahead: Vec<u32>,
    behind: Vec<u32>,
}

/// Resolves `oid` to its commit id, peeling annotated tags if needed. Returns `Err(GitError)`
/// if `oid` is missing or names a tree or blob (matching `git merge-base`).
pub(crate) fn peel_to_commit(
    repo: &gix::Repository,
    graph: Option<&gix::commitgraph::Graph>,
    oid: Oid,
) -> Result<Oid, GitError> {
    let id = gix::ObjectId::from(oid);
    if graph.is_some_and(|g| g.lookup(id).is_some()) && repo.has_object(id) {
        return Ok(oid);
    }
    let object = repo
        .find_object(id)
        .map_err(|error| GitError::gix(format!("cannot read {oid}"), error))?;
    let peeled = object
        .peel_to_kind(gix::object::Kind::Commit)
        .map_err(|error| GitError::gix(format!("{oid} is not a commit"), error))?;
    Ok(Oid::from(peeled.id))
}
