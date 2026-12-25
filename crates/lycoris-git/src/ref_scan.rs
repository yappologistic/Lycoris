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
//!   are active, which is when git ignores the graph too. The commits a history walk of this
//!   repository read and kept ([`CommitCache`](crate::history::CommitCache)) then answer in
//!   its place, with the times in the objects; before the first walk every ref takes the
//!   object path.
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
//! # Refs packed while they are listed
//!
//! `git pack-refs` (which `git gc` runs in the background) writes the loose refs into
//! `packed-refs` and then deletes their files. gix reads `packed-refs` first and the files
//! after, so a listing that overlaps it can miss a ref in both places, or fail on a file that
//! is gone. [`present`] looks a ref whose file is gone up again, as git does, and
//! [`Repository::list_refs`] lists again when `packed-refs` changed on the way.
//!
//! # Threading
//!
//! Blocking reads of the repository's files; build one [`RefTargets`] per listing, on the
//! thread that lists.

use std::io::ErrorKind;
use std::sync::Arc;
use std::time::SystemTime;

use bstr::ByteSlice as _;

use crate::history::Commits;
use crate::{GitError, Repository};

/// How often a listing starts again because the refs were packed under it.
const LISTING_TRIES: usize = 4;

/// Resolves refs to commits for one listing, from the commit-graph where it can (module docs).
pub(crate) struct RefTargets<'repo> {
    repo: &'repo gix::Repository,
    /// The commit-graph, when git would use one for this repository.
    graph: Option<gix::commitgraph::Graph>,
    /// The commits a history walk of this repository read, when there is no graph.
    commits: Option<Arc<Commits>>,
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
            commits: match graph {
                Some(_) => None,
                None => repository.commits().kept(repo),
            },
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

    /// The committer time of `id` if the commit-graph (or, without one, a walk of the history
    /// before) lists it and the object database has it: then `id` is a commit, known without
    /// reading it.
    fn graph_commit_time(&self, id: &gix::oid) -> Option<i64> {
        let time = match &self.graph {
            Some(graph) => i64::try_from(graph.commit_by_id(id)?.committer_timestamp()).ok()?,
            None => self.commits.as_ref()?.commit_time(id)?,
        };
        self.repo.has_object(id).then_some(time)
    }
}

/// One ref of a listing. When its file is gone since the directory was read (module docs), the
/// ref is looked up again: `None` if it was deleted, else where it is now.
pub(crate) fn present<'repo>(
    repo: &'repo gix::Repository,
    listed: gix::Result<gix::Reference<'repo>>,
) -> Option<gix::Result<gix::Reference<'repo>>> {
    let error = match listed {
        Err(error) if is_file_not_found(&error) => error,
        other => return Some(other),
    };
    let path = error
        .metadata()
        .find_map(|values| match values.get("path") {
            Some(gix::error::MetadataValue::Path(path)) => Some(path.as_path()),
            _ => None,
        });
    let Some(name) = path.and_then(|path| {
        let relative = path
            .strip_prefix(repo.git_dir())
            .or_else(|_| path.strip_prefix(repo.common_dir()))
            .ok()?;
        gix::refs::FullName::try_from(relative.as_os_str().as_encoded_bytes().as_bstr()).ok()
    }) else {
        return Some(Err(error));
    };
    match repo.try_find_reference(name.as_ref()) {
        Ok(found) => found.filter(|found| found.name() == name.as_ref()).map(Ok),
        Err(error) => Some(Err(error)),
    }
}

impl Repository {
    /// The listing `read` makes of the refs, made again when they were packed (or a ref was
    /// deleted) while it ran (module docs). A listing that never finds the refs at rest gives
    /// its last answer: the change that disturbed it makes the watcher read them again.
    pub(crate) fn list_refs<T>(
        &self,
        mut read: impl FnMut() -> Result<T, GitError>,
    ) -> Result<T, GitError> {
        for _ in 1..LISTING_TRIES {
            let before = self.packed_refs_stamp();
            let listed = read();
            let gone =
                matches!(&listed, Err(GitError::Gix { source, .. }) if is_file_not_found(source));
            if !gone && self.packed_refs_stamp() == before {
                return listed;
            }
        }
        read()
    }

    /// What changes when `packed-refs` is replaced: it is only ever renamed into place.
    fn packed_refs_stamp(&self) -> Option<(u64, u64, SystemTime)> {
        use std::os::unix::fs::MetadataExt as _;
        let file = std::fs::metadata(self.layout().common_dir.join("packed-refs")).ok()?;
        Some((file.ino(), file.len(), file.modified().ok()?))
    }
}

/// Whether a read failed on a file that is not there (or no longer).
fn is_file_not_found(error: &gix::Error) -> bool {
    error
        .downcast_any_ref::<std::io::Error>()
        .is_some_and(|error| error.kind() == ErrorKind::NotFound)
}
