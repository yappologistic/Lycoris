//! `GraphTopo`: git's incremental topological walk, straight over a commit-graph.
//!
//! The order is the one `git log --topo-order` prints: children before parents, and among
//! the commits that are ready, the one made ready last first (a stack). git gets there
//! without reading the whole history first by keeping the in-degrees (how many not yet shown
//! children each commit has) only down to the lowest *generation* the walk has reached, and
//! extending that frontier when a parent below it turns up. This module is that algorithm
//! (`revision.c`: `init_topo_walk`, `compute_indegrees_to_depth`, `indegree_walk_step`,
//! `expand_topo_walk`), minus the "explore" queue git needs only for hidden (`^rev`) commits,
//! which History never passes.
//!
//! Everything is indexed by commit-graph position, so a commit costs a few array reads and no
//! object lookups. The generation is the corrected commit date when every graph layer has it
//! (generation numbers v2, git ≥ 2.31), as git uses it; otherwise the topological level. On a
//! git/git-sized history the corrected dates stop the in-degree frontier after a few thousand
//! commits where topological levels need most of the history.
//!
//! Commits the graph does not hold (made after it was written, or every commit when there is
//! no graph) are read as objects when the walk starts, as git reads them: their generation is
//! infinite (`GENERATION_NUMBER_INFINITY`) and their date is the committer time in the object,
//! read unsigned (`parse_timestamp` is `strtoumax`, so a date before 1970 counts as a very new
//! one). A commit-graph is closed under parents, so only the commits above it are read; the
//! walk below it stays incremental. Without a graph the whole history is read before the first
//! commit, as any walk without generations must. History, the graphless search
//! (`crate::search`) and `git log --topo-order` then list every history in the same order,
//! tied dates included.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};

use gix::commitgraph::{Graph, Position};
use gix::objs::Find as _;

use crate::{GitError, Oid};

/// The generation of a commit the graph does not hold.
const INFINITY: u64 = u64::MAX;

/// A commit the walk read as an object because the graph does not hold it. Its node number is
/// the graph's commit count plus its index in [`GraphTopo::above`].
struct Above {
    id: gix::ObjectId,
    /// The committer time as git keeps it (module docs).
    commit_time: u64,
    /// Its parents' node numbers, first parent first.
    parents: Vec<u32>,
}

/// The topological walk over one commit-graph; see the module docs.
///
/// State persists between calls to [`GraphTopo::next`], so a reader can stop after a page and
/// resume. Memory: five bytes per commit in the graph (in-degree and a queued flag), plus the
/// frontier and the commits read above the graph.
pub(super) struct GraphTopo {
    /// The commit-graph; `None` when there is none (or git would ignore it).
    graph: Option<Graph>,
    /// How many commits the graph holds: the first node number of [`GraphTopo::above`].
    in_graph: u32,
    /// The commits read as objects (module docs).
    above: Vec<Above>,
    /// Whether generations are corrected commit dates (v2) rather than topological levels.
    corrected_dates: bool,
    /// Per node: 0 while the in-degree walk has not reached the commit, else one more
    /// than the number of its children that the walk reached and that are not shown yet. A
    /// commit is ready when this is 1.
    indegree: Vec<u32>,
    /// Per node: whether the in-degree walk has queued the commit (it is queued once).
    queued: Vec<bool>,
    /// The in-degree walk's frontier, highest generation first (git's `indegree_queue`).
    frontier: BinaryHeap<Frontier>,
    /// How many commits entered `frontier`, for its insertion-order tie-break.
    insertions: u64,
    /// The lowest generation the in-degrees are complete down to.
    min_generation: u64,
    /// Commits ready to show; the last pushed is shown next (git's `topo_queue` in topo order).
    ready: Vec<u32>,
    /// Scratch for one commit's parents.
    parents: Vec<u32>,
}

/// An entry of the in-degree frontier, ordered as git's `compare_commits_by_gen_then_commit_date`
/// with its priority queue's tie-break: higher generation first, then newer commit time,
/// then the earlier insertion.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Frontier {
    generation: u64,
    commit_time: u64,
    insertion: Reverse<u64>,
    position: u32,
}

impl GraphTopo {
    /// Starts a walk from `tips`, in the order they were given (duplicates after the first
    /// are ignored). The commits `graph` does not hold are read through `objects` now, down
    /// to the graph (module docs); a missing one is [`GitError::NotFound`].
    pub(super) fn new(
        graph: Option<Graph>,
        objects: &super::WalkObjects,
        tips: &[gix::ObjectId],
    ) -> Result<GraphTopo, GitError> {
        let in_graph = graph.as_ref().map_or(0, Graph::num_commits);
        let mut walk = GraphTopo {
            corrected_dates: graph
                .as_ref()
                .is_some_and(Graph::corrected_commit_dates_available),
            graph,
            in_graph,
            above: Vec::new(),
            indegree: vec![0; in_graph as usize],
            queued: vec![false; in_graph as usize],
            frontier: BinaryHeap::new(),
            insertions: 0,
            min_generation: INFINITY,
            ready: Vec::new(),
            parents: Vec::new(),
        };
        let mut positions = walk.read_above(objects, tips)?;
        // Thousands of tags make thousands of tips: a set keeps the dedup linear.
        let mut seen: HashSet<u32> = HashSet::with_capacity(positions.len());
        positions.retain(|&position| seen.insert(position));
        // git sorts the starting commits by commit time, newest first, keeping the given
        // order among equal times (`commit_list_sort_by_date`, a stable sort).
        positions.sort_by_key(|&position| Reverse(walk.commit_time(position)));
        for &position in &positions {
            walk.queue(position)?;
            *walk.indegree(position)? = 1;
            walk.min_generation = walk.min_generation.min(walk.generation(position)?);
        }
        walk.compute_indegrees(walk.min_generation)?;
        // The ready stack pops its last entry, so the newest tip goes on last.
        walk.ready = positions
            .into_iter()
            .rev()
            .filter(|&position| walk.indegree.get(position as usize) == Some(&1))
            .collect();
        Ok(walk)
    }

    /// The node numbers of `tips`, in their order, after reading every commit reachable from
    /// them that the graph does not hold into [`GraphTopo::above`].
    fn read_above(
        &mut self,
        objects: &super::WalkObjects,
        tips: &[gix::ObjectId],
    ) -> Result<Vec<u32>, GitError> {
        let mut nodes: HashMap<gix::ObjectId, u32> = HashMap::new();
        let mut pending: Vec<u32> = Vec::new();
        let mut node_of = |walk: &mut GraphTopo, id: &gix::ObjectId, pending: &mut Vec<u32>| {
            if let Some(Position(position)) = walk.graph.as_ref().and_then(|g| g.lookup(id)) {
                return position;
            }
            *nodes.entry(*id).or_insert_with(|| {
                let node = walk
                    .in_graph
                    .saturating_add(u32::try_from(walk.above.len()).unwrap_or(u32::MAX));
                walk.above.push(Above {
                    id: *id,
                    commit_time: 0,
                    parents: Vec::new(),
                });
                walk.indegree.push(0);
                walk.queued.push(false);
                pending.push(node);
                node
            })
        };
        let positions: Vec<u32> = tips
            .iter()
            .map(|tip| node_of(self, tip, &mut pending))
            .collect();
        let (mut buffer, mut parent_ids) = (Vec::new(), Vec::new());
        while let Some(node) = pending.pop() {
            let index = (node - self.in_graph) as usize;
            let id = self
                .above
                .get(index)
                .map(|above| above.id)
                .ok_or_else(outside)?;
            let commit_time = read_object(objects, &id, &mut parent_ids, &mut buffer)?;
            let parents = parent_ids
                .iter()
                .map(|parent| node_of(self, parent, &mut pending))
                .collect();
            let above = self.above.get_mut(index).ok_or_else(outside)?;
            above.commit_time = commit_time;
            above.parents = parents;
        }
        Ok(positions)
    }

    /// Whether `graph` holds every one of `tips`. When one is missing (a commit made after the
    /// graph was last written), the walk needs to read objects instead.
    pub(super) fn covers(graph: &Graph, tips: &[gix::ObjectId]) -> bool {
        tips.iter().all(|tip| graph.lookup(tip).is_some())
    }

    /// The next commit in topological order: its id and its parents' ids, first parent first.
    ///
    /// No committer time comes with it: the graph's date is the low 34 bits of git's, so a
    /// commit dated before 1697 or after 2514 (a negative, or a milliseconds-for-seconds
    /// mistake) aliases a date in range, and no value read from the graph alone can tell.
    /// A search by date reads the commit.
    pub(super) fn next(&mut self) -> Result<Option<(gix::ObjectId, Vec<Oid>)>, GitError> {
        let Some(position) = self.ready.pop() else {
            return Ok(None);
        };
        self.read_parents(position)?;
        let parents = std::mem::take(&mut self.parents);
        for &parent in &parents {
            let generation = self.generation(parent)?;
            if generation < self.min_generation {
                self.min_generation = generation;
                self.compute_indegrees(generation)?;
            }
            let indegree = self.indegree(parent)?;
            *indegree = indegree.saturating_sub(1);
            if *indegree == 1 {
                self.ready.push(parent);
            }
        }
        let id = self.id(position)?;
        let parent_ids = parents
            .iter()
            .map(|&parent| self.id(parent).map(Oid::from))
            .collect::<Result<_, _>>()?;
        self.parents = parents;
        Ok(Some((id, parent_ids)))
    }

    /// Extends the in-degrees down to generation `cutoff`: every queued commit at or above
    /// it counts once in each parent's in-degree, and the parents join the frontier.
    fn compute_indegrees(&mut self, cutoff: u64) -> Result<(), GitError> {
        while self
            .frontier
            .peek()
            .is_some_and(|top| top.generation >= cutoff)
        {
            let Some(Frontier { position, .. }) = self.frontier.pop() else {
                break;
            };
            self.read_parents(position)?;
            let parents = std::mem::take(&mut self.parents);
            for &parent in &parents {
                let indegree = self.indegree(parent)?;
                *indegree = if *indegree == 0 { 2 } else { *indegree + 1 };
                self.queue(parent)?;
            }
            self.parents = parents;
        }
        Ok(())
    }

    /// Puts `position` on the frontier unless it was queued before.
    fn queue(&mut self, position: u32) -> Result<(), GitError> {
        let queued = self.queued.get_mut(position as usize).ok_or_else(outside)?;
        if *queued {
            return Ok(());
        }
        *queued = true;
        self.frontier.push(Frontier {
            generation: self.generation(position)?,
            commit_time: self.commit_time(position),
            insertion: Reverse(self.insertions),
            position,
        });
        self.insertions += 1;
        Ok(())
    }

    /// Fills `self.parents` with the parents of `position`, first parent first.
    fn read_parents(&mut self, position: u32) -> Result<(), GitError> {
        self.parents.clear();
        let Some(graph) = self.graph.as_ref().filter(|_| position < self.in_graph) else {
            let index = position.checked_sub(self.in_graph).ok_or_else(outside)?;
            let above = self.above.get(index as usize).ok_or_else(outside)?;
            self.parents.extend_from_slice(&above.parents);
            return Ok(());
        };
        for parent in graph.commit_at(Position(position)).iter_parents() {
            let Position(parent) = parent.map_err(corrupt)?;
            self.parents.push(parent);
        }
        Ok(())
    }

    /// The commit read as an object at node `position` (at or above the graph's count).
    fn above_commit(&self, position: u32) -> Result<&Above, GitError> {
        position
            .checked_sub(self.in_graph)
            .and_then(|index| self.above.get(index as usize))
            .ok_or_else(outside)
    }

    /// The in-degree of `position`. Positions are read from the graph itself, so one outside
    /// it means the graph is damaged.
    fn indegree(&mut self, position: u32) -> Result<&mut u32, GitError> {
        self.indegree.get_mut(position as usize).ok_or_else(outside)
    }

    /// The generation the walk orders by; see the module docs.
    fn generation(&self, position: u32) -> Result<u64, GitError> {
        let Some(graph) = self.graph.as_ref().filter(|_| position < self.in_graph) else {
            return Ok(INFINITY);
        };
        let commit = graph.commit_at(Position(position));
        if !self.corrected_dates {
            return Ok(u64::from(commit.generation()));
        }
        commit
            .corrected_commit_date()
            .map_err(corrupt)?
            .ok_or_else(|| corrupt("a layer lacks corrected commit dates"))
    }

    /// git's date for `position`: the graph's, or the object's for a commit above it.
    fn commit_time(&self, position: u32) -> u64 {
        match self.graph.as_ref().filter(|_| position < self.in_graph) {
            Some(graph) => graph.commit_at(Position(position)).committer_timestamp(),
            None => self
                .above_commit(position)
                .map_or(0, |above| above.commit_time),
        }
    }

    fn id(&self, position: u32) -> Result<gix::ObjectId, GitError> {
        match self.graph.as_ref().filter(|_| position < self.in_graph) {
            Some(graph) => Ok(graph.id_at(Position(position)).to_owned()),
            None => Ok(self.above_commit(position)?.id),
        }
    }
}

/// Reads the commit `id` as an object: its parents into `parents` (first parent first) and
/// its committer time as git keeps it (module docs).
fn read_object(
    objects: &super::WalkObjects,
    id: &gix::ObjectId,
    parents: &mut Vec<gix::ObjectId>,
    buffer: &mut Vec<u8>,
) -> Result<u64, GitError> {
    parents.clear();
    let not_found = || GitError::NotFound {
        what: format!("commit {id}"),
    };
    let data = objects
        .try_find(id, buffer)
        .map_err(|error| GitError::gix(format!("cannot read {id}"), error))?
        .ok_or_else(not_found)?;
    if !data.kind.is_commit() {
        return Err(not_found());
    }
    let mut time = 0;
    for token in gix::objs::CommitRefIter::from_bytes(data.data, data.object_hash) {
        match token.map_err(|error| GitError::gix(format!("cannot read {id}"), error))? {
            gix::objs::commit::ref_iter::Token::Parent { id } => parents.push(id),
            gix::objs::commit::ref_iter::Token::Committer { signature } => {
                time = git_date(signature.time);
                break;
            }
            _ => {}
        }
    }
    Ok(time)
}

/// The committer time as git keeps it: the decimal seconds read with `strtoumax`, so a
/// negative time wraps to a very large one.
fn git_date(raw: &str) -> u64 {
    let seconds = raw.split_ascii_whitespace().next().unwrap_or_default();
    match seconds.strip_prefix('-') {
        Some(magnitude) => magnitude.parse::<u64>().map_or(u64::MAX, u64::wrapping_neg),
        None => seconds.parse::<u64>().unwrap_or(0),
    }
}

/// A node number outside the graph and the commits read above it.
fn outside() -> GitError {
    corrupt("a parent position is outside the commit-graph")
}

/// A damaged commit-graph file. git would ignore it; History reports it so the user can
/// rewrite it (`git commit-graph write`).
fn corrupt(error: impl std::fmt::Display) -> GitError {
    GitError::gix(
        "cannot read the commit-graph",
        gix::Error::from_error(std::io::Error::other(error.to_string())),
    )
}

#[cfg(test)]
mod tests {
    use super::git_date;

    #[test]
    fn dates_read_as_git_reads_them() {
        assert_eq!(git_date("1700000000 +0100"), 1_700_000_000);
        assert_eq!(git_date("0 +0000"), 0);
        assert_eq!(git_date("-100 +0000"), u64::MAX - 99);
        assert_eq!(git_date("garbage"), 0);
    }
}
