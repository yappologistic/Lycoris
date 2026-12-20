//! Resolving many refs to their commits without reading objects, through the commit-graph.
//!
//! Listing branches, tags and history decorations means resolving every ref to the commit it
//! leads to. `peel_to_id` does that by reading the object the ref names, to learn whether it
//! is an annotated tag to follow, and the caller then reads it again for its kind or its
//! committer time. On a repository with thousands of remote-tracking branches those object
//! reads are nearly the whole cost of the listing (≈ 36 ms of ≈ 46 ms for 6,351 refs).
//!
//! A commit-graph lists commits only. So when a ref's direct target is in the graph, the ref
//! names a commit: there is no tag to peel, its kind is known, and the graph records its
//! committer time. [`RefTargets`] answers from the graph in that case and reads objects only
//! for the rest, which keeps the result exactly what the object reads would give:
//!
//! - **No graph, or one git would not use**: [`gix::Repository::commit_graph_if_enabled`]
//!   returns `None` with `core.commitGraph=false`, in a shallow clone and when replace refs
//!   are active, which is when git ignores the graph too. Every ref then takes the object
//!   path, as before.
//! - **A stale graph** (commits made or fetched after it was written): a ref to a newer commit
//!   is simply not in the graph and takes the object path.
//! - **Annotated tags**: a tag object is never in the graph, so the tag is peeled as before;
//!   only the commit it leads to may then be answered from the graph.
//! - **A ref to a commit the graph lists but the object database lost** (a pruned object): the
//!   graph alone would list it, so its existence is checked in the object database (an index
//!   lookup, not a read), and a missing object takes the object path, which reports the ref
//!   as unreadable, as git ignores a broken ref.
//!
//! Grafts (`info/grafts`) change parents only, never what an object is or its committer time,
//! so they do not matter here.
//!
//! # Threading
//!
//! Blocking reads of the repository's files; build one [`RefTargets`] per listing, on the
//! thread that lists.

use crate::Repository;

/// Resolves refs to commits for one listing, from the commit-graph where it can (module docs).
pub(crate) struct RefTargets<'repo> {
    repo: &'repo gix::Repository,
    /// The commit-graph, when git would use one for this repository.
    graph: Option<gix::commitgraph::Graph>,
    /// The packed refs, read once for every peel of the listing.
    packed: Option<gix::refs::file::packed::SharedBufferSnapshot>,
}

/// Where a ref leads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Resolved {
    /// The object the ref leads to after peeling annotated tags (and tags of tags).
    pub(crate) id: gix::ObjectId,
    /// The committer time of `id` in seconds since the Unix epoch, when the commit-graph
    /// shows `id` is a commit (and the object database has it); `None` when that is not
    /// known without reading the object.
    pub(crate) graph_commit_time: Option<i64>,
}

impl Resolved {
    /// Whether the commit-graph shows the ref leads to a commit.
    pub(crate) fn is_graph_commit(&self) -> bool {
        self.graph_commit_time.is_some()
    }
}

impl<'repo> RefTargets<'repo> {
    /// Prepares to resolve the refs of `repository`. A commit-graph that cannot be read is
    /// treated as absent: every ref then takes the object path, which is always correct.
    pub(crate) fn new(repository: &Repository, repo: &'repo gix::Repository) -> RefTargets<'repo> {
        let graph = match repo.commit_graph_if_enabled() {
            Ok(graph) => graph,
            Err(error) => {
                tracing::debug!(
                    repo = %repository.work_dir().display(),
                    %error,
                    "cannot read the commit-graph; resolving refs through objects"
                );
                None
            }
        };
        // A packed-refs file that cannot be read now fails each peel that needs it, as a
        // plain `peel_to_id` would.
        let packed = repo.refs.cached_packed_buffer().ok().flatten();
        RefTargets {
            repo,
            graph,
            packed,
        }
    }

    /// Resolves the direct (non-symbolic) ref `reference` to the object it leads to.
    ///
    /// A ref whose direct target is a commit in the commit-graph reads no object (module
    /// docs). Any other ref is peeled as [`gix::Reference::peel_to_id`] does; an error means
    /// the ref cannot be resolved (a missing or undecodable object).
    pub(crate) fn resolve(&self, reference: &mut gix::Reference<'_>) -> gix::Result<Resolved> {
        if let Some(direct) = reference.target().try_id()
            && let Some(time) = self.graph_commit_time(direct)
        {
            return Ok(Resolved {
                id: direct.to_owned(),
                graph_commit_time: Some(time),
            });
        }
        let id = reference
            .peel_to_id_packed(self.packed.as_ref().map(|packed| &***packed))?
            .detach();
        Ok(Resolved {
            id,
            graph_commit_time: self.graph_commit_time(&id),
        })
    }

    /// The committer time of `id` if the commit-graph lists it and the object database has
    /// it: then `id` is a commit, known without reading it.
    fn graph_commit_time(&self, id: &gix::oid) -> Option<i64> {
        let commit = self.graph.as_ref()?.commit_by_id(id)?;
        if !self.repo.has_object(id) {
            return None;
        }
        i64::try_from(commit.committer_timestamp()).ok()
    }
}
