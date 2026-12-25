//! History: paged commit lists in topological order with ref decorations, and commit details.

use std::collections::HashMap;
use std::sync::Arc;

use bstr::{BString, ByteSlice as _};

use crate::ref_scan::{RefTargets, present};
use crate::{Branch, BranchKind, GitError, Head, Interrupt, Oid, Repository, Tag};

mod commits;
mod topo;

pub(crate) use commits::{CommitCache, Commits};
use topo::GraphTopo;

/// Which commits a history page walks from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LogScope {
    /// Everything reachable from `HEAD` (the current branch).
    Head,
    /// Everything reachable from `HEAD` and every local branch.
    LocalBranches,
    /// Everything reachable from `HEAD` and every branch, remote-tracking branch and tag.
    All,
    /// Everything reachable from these commits.
    Tips(Vec<Oid>),
}

/// A request for one page of history.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogQuery {
    /// Where the walk starts.
    pub scope: LogScope,
    /// How many commits of the full walk to skip (the commits on earlier pages).
    pub offset: usize,
    /// The page size.
    pub limit: usize,
}

/// One page of history, children before parents, as `git log --topo-order`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LogPage {
    /// The commits of the page.
    pub commits: Vec<CommitSummary>,
    /// Whether more commits follow this page.
    pub has_more: bool,
}

/// A history walk that resumes where the last page ended: [`Repository::log_walk`].
///
/// It owns everything it reads (an object database handle, the commit-graph, the refs it
/// started from), so it can be kept between pages and moved to another thread. Not `Sync`:
/// one reader at a time.
pub struct LogWalk {
    order: Order,
    objects: WalkObjects,
    object_hash: gix::hash::Kind,
    mailmap: gix::mailmap::Snapshot,
    decorations: HashMap<Oid, Vec<RefLabel>>,
    /// The commit after the last page, read to know whether more follow.
    peeked: Option<Walked>,
    /// How many commits of the walk were consumed (skipped or returned).
    position: usize,
    buffer: Vec<u8>,
}

/// Where a [`LogWalk`] takes its order from.
enum Order {
    /// git's own walk over the commit-graph, when the graph holds every tip: it reads no
    /// objects and starts after a few thousand commits on a git/git-sized history.
    Graph(Box<GraphTopo>),
    /// The same walk when the graph lacks a tip (no commit-graph, a tip newer than the graph,
    /// a shallow clone, where git ignores the graph): the commits above the graph are read as
    /// objects when it starts; without a graph that is the whole history.
    Objects(Box<GraphTopo>),
}

/// One commit of the walk, before it is decoded for its row.
pub(crate) struct Walked {
    pub(crate) id: gix::ObjectId,
    pub(crate) parents: Vec<Oid>,
    /// The committer time in the object, when the walk knows it ([`GraphTopo::next`]).
    pub(crate) commit_time: Option<i64>,
}

/// How many commits a walk without a commit-graph may read before
/// [`LogWalk::needs_commit_graph`] says so: about where its first page stops feeling instant
/// on the reference machine.
pub const LARGE_HISTORY_COMMITS: usize = 20_000;

impl std::fmt::Debug for LogWalk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LogWalk")
            .field("position", &self.position)
            .field("commit_graph", &self.uses_commit_graph())
            .finish_non_exhaustive()
    }
}

impl LogWalk {
    /// How many commits of the walk came before the next page: the offset the next
    /// [`LogWalk::next_page`] starts at.
    pub fn position(&self) -> usize {
        self.position
    }

    /// Whether the walk runs over the repository's commit-graph (fast whatever the history's
    /// size) rather than reading commit objects.
    pub fn uses_commit_graph(&self) -> bool {
        matches!(self.order, Order::Graph(_))
    }

    /// Whether writing a commit-graph would make this history noticeably faster: the walk
    /// needed more than [`LARGE_HISTORY_COMMITS`] commits from objects (without a graph that is
    /// the whole history, before the first page; read once and kept, so only the first walk
    /// after opening the repository is slow), and the repository is not a shallow clone (git
    /// ignores the graph there). A walk that reads objects only because a few tips are newer
    /// than the graph reads the rest from the graph and stays below the threshold.
    pub fn needs_commit_graph(&self) -> bool {
        match &self.order {
            Order::Graph(_) => false,
            Order::Objects(walk) => {
                self.objects.shallow.is_none() && walk.commits_above() > LARGE_HISTORY_COMMITS
            }
        }
    }

    /// Moves forward to `offset` without reading the commits in between (a walk never moves
    /// back: an offset before [`LogWalk::position`] does nothing). Cancelled with
    /// [`GitError::Cancelled`] when `interrupt` is set; the walk is then unusable.
    pub fn skip_to(&mut self, offset: usize, interrupt: &Interrupt) -> Result<(), GitError> {
        while self.position < offset {
            check(interrupt)?;
            if self.next_commit()?.is_none() {
                break;
            }
            self.position += 1;
        }
        Ok(())
    }

    /// The next `limit` commits, children before parents. Cancelled with
    /// [`GitError::Cancelled`] when `interrupt` is set; the walk is then unusable.
    pub fn next_page(&mut self, limit: usize, interrupt: &Interrupt) -> Result<LogPage, GitError> {
        let mut page = LogPage {
            commits: Vec::with_capacity(limit.min(4_096)),
            has_more: false,
        };
        while page.commits.len() < limit {
            check(interrupt)?;
            let Some(commit) = self.next_commit()? else {
                return Ok(page);
            };
            page.commits.push(self.summary(commit)?);
            self.position += 1;
        }
        page.has_more = match self.peeked.take() {
            Some(commit) => Some(commit),
            None => self.next_commit()?,
        }
        .map(|commit| self.peeked = Some(commit))
        .is_some();
        Ok(page)
    }

    /// The next commit of the walk, the peeked one first.
    fn next_commit(&mut self) -> Result<Option<Walked>, GitError> {
        if let Some(commit) = self.peeked.take() {
            return Ok(Some(commit));
        }
        self.order.next()
    }

    /// What a history row shows of `walked`.
    fn summary(&mut self, walked: Walked) -> Result<CommitSummary, GitError> {
        use gix::objs::FindExt as _;
        let oid = Oid::from(walked.id);
        let decode_error = |error| GitError::gix(format!("cannot decode commit {oid}"), error);
        let data = self
            .objects
            .odb
            .find(&walked.id, &mut self.buffer)
            .map_err(|error| GitError::gix(format!("cannot read commit {oid}"), error))?;
        let commit =
            gix::objs::CommitRef::from_bytes(data.data, self.object_hash).map_err(decode_error)?;
        summarize(
            oid,
            walked.parents,
            &commit,
            &self.mailmap,
            &self.decorations,
        )
    }

    /// Whether the repository is a shallow clone: the walk ends at commits whose parents were
    /// never downloaded, not at the history's roots.
    pub fn is_shallow(&self) -> bool {
        self.objects.shallow.is_some()
    }

    /// Splits the walk into its order and what reads a commit, for a search
    /// (`crate::search`): the order stays with one thread while several readers, each with a
    /// handle of its own ([`CommitReader::another`]), decode the commits it yields. The walk
    /// continues where it is; the order of the commits is the walk's, untouched.
    pub(crate) fn split(self) -> (IdWalk, CommitReader) {
        (
            IdWalk {
                order: self.order,
                peeked: self.peeked,
            },
            CommitReader {
                odb: self.objects.odb,
                object_hash: self.object_hash,
                shared: Arc::new(ReaderShared {
                    mailmap: self.mailmap,
                    decorations: self.decorations,
                    shallow: self.objects.shallow,
                }),
            },
        )
    }
}

impl Order {
    /// The next commit in the walk's order.
    fn next(&mut self) -> Result<Option<Walked>, GitError> {
        match self {
            Order::Graph(walk) | Order::Objects(walk) => walk.next(),
        }
    }
}

/// The order of a [`LogWalk`] alone ([`LogWalk::split`]): commit ids and their parents, in
/// the walk's order, without reading what the rows show. `Send`, not `Sync`.
pub(crate) struct IdWalk {
    order: Order,
    peeked: Option<Walked>,
}

impl IdWalk {
    /// How many commits the whole walk lists, when that is known before its end (without a
    /// commit-graph, where the history is in memory).
    pub(crate) fn total(&self) -> Option<usize> {
        match &self.order {
            Order::Graph(walk) | Order::Objects(walk) => walk.total(),
        }
    }

    /// The next commit of the walk.
    pub(crate) fn next(&mut self) -> Result<Option<Walked>, GitError> {
        if let Some(commit) = self.peeked.take() {
            return Ok(Some(commit));
        }
        self.order.next()
    }
}

/// What reads and decodes the commits of a [`LogWalk`] ([`LogWalk::split`]): an object
/// database handle of its own, and the walk's mailmap and ref labels, shared between the
/// readers made from one walk. `Send`, not `Sync`: one reader per thread.
pub(crate) struct CommitReader {
    odb: gix::OdbHandle,
    object_hash: gix::hash::Kind,
    shared: Arc<ReaderShared>,
}

/// What the readers of one walk share.
struct ReaderShared {
    mailmap: gix::mailmap::Snapshot,
    decorations: HashMap<Oid, Vec<RefLabel>>,
    /// As [`WalkObjects::shallow`].
    shallow: Option<Vec<gix::ObjectId>>,
}

impl CommitReader {
    /// A reader over `refs`' labels without a walk, for commits named by something else (the
    /// ids `git log` prints for a path or a pickaxe search, the two sides of a comparison).
    pub(crate) fn new(repository: &Repository, refs: LogRefs) -> Result<CommitReader, GitError> {
        let repo = repository.gix();
        Ok(CommitReader {
            odb: repo.objects.clone(),
            object_hash: repo.object_hash(),
            shared: Arc::new(ReaderShared {
                mailmap: repo.open_mailmap(),
                decorations: refs.labels,
                shallow: shallow_boundary(&repo)?,
            }),
        })
    }

    /// Another reader of the same walk for another thread, with an object database handle
    /// (and so object caches) of its own.
    pub(crate) fn another(&self) -> CommitReader {
        CommitReader {
            odb: self.odb.clone(),
            object_hash: self.object_hash,
            shared: Arc::clone(&self.shared),
        }
    }

    /// Reads raw commit bytes for `id` into `buffer` without decoding headers.
    pub(crate) fn read_raw<'a>(
        &self,
        id: &gix::hash::oid,
        buffer: &'a mut Vec<u8>,
    ) -> Result<&'a [u8], GitError> {
        use gix::objs::FindExt as _;
        let data = self
            .odb
            .find(id, buffer)
            .map_err(|error| GitError::gix(format!("cannot read commit {id}"), error))?;
        Ok(data.data)
    }

    /// Decodes a commit from raw bytes previously read by [`CommitReader::read_raw`].
    pub(crate) fn decode<'a>(
        &self,
        id: &gix::hash::oid,
        raw: &'a [u8],
    ) -> Result<gix::objs::CommitRef<'a>, GitError> {
        gix::objs::CommitRef::from_bytes(raw, self.object_hash)
            .map_err(|error| GitError::gix(format!("cannot decode commit {id}"), error))
    }

    /// Reads commit `id` into `buffer` and decodes it.
    pub(crate) fn read<'a>(
        &self,
        id: &gix::hash::oid,
        buffer: &'a mut Vec<u8>,
    ) -> Result<gix::objs::CommitRef<'a>, GitError> {
        let raw = self.read_raw(id, buffer)?;
        self.decode(id, raw)
    }

    /// `raw` as the rows show a person: after `.mailmap`.
    pub(crate) fn person(&self, raw: gix::actor::SignatureRef<'_>) -> Signature {
        signature(&self.shared.mailmap, raw)
    }

    /// [`CommitReader::summary`] of a commit no walk gave the parents of: those it names, none
    /// where a shallow clone's history is cut.
    pub(crate) fn summary_of(
        &self,
        oid: Oid,
        commit: &gix::objs::CommitRef<'_>,
    ) -> Result<CommitSummary, GitError> {
        let cut = is_boundary(self.shared.shallow.as_deref(), &oid.into());
        let parents = commit.parents().filter(|_| !cut).map(Oid::from).collect();
        self.summary(oid, parents, commit)
    }

    /// What a history row shows of `commit`, read as `oid` with `parents`.
    pub(crate) fn summary(
        &self,
        oid: Oid,
        parents: Vec<Oid>,
        commit: &gix::objs::CommitRef<'_>,
    ) -> Result<CommitSummary, GitError> {
        summarize(
            oid,
            parents,
            commit,
            &self.shared.mailmap,
            &self.shared.decorations,
        )
    }
}

/// What a history row shows of `commit`: its subject, its author after `mailmap` and the refs
/// `decorations` has for it.
fn summarize(
    oid: Oid,
    parents: Vec<Oid>,
    commit: &gix::objs::CommitRef<'_>,
    mailmap: &gix::mailmap::Snapshot,
    decorations: &HashMap<Oid, Vec<RefLabel>>,
) -> Result<CommitSummary, GitError> {
    let author = commit
        .author()
        .map_err(|error| GitError::gix(format!("cannot decode commit {oid}"), error))?;
    let refs = if decorations.is_empty() {
        Vec::new()
    } else {
        decorations.get(&oid).cloned().unwrap_or_default()
    };
    Ok(CommitSummary {
        oid,
        parents,
        summary: commit.message().summary().into_owned(),
        author: signature(mailmap, author),
        refs,
    })
}

/// [`GitError::Cancelled`] once `interrupt` is set.
fn check(interrupt: &Interrupt) -> Result<(), GitError> {
    if interrupt.is_interrupted() {
        return Err(GitError::Cancelled {
            what: "history walk".to_owned(),
        });
    }
    Ok(())
}

/// The commits a shallow clone's history is cut at, sorted; `None` in any other repository.
fn shallow_boundary(repo: &gix::Repository) -> Result<Option<Vec<gix::ObjectId>>, GitError> {
    let boundary = repo
        .shallow_commits()
        .map_err(|error| GitError::gix("cannot read the shallow boundary", error))?;
    Ok(boundary.map(|commits| {
        let mut commits: Vec<gix::ObjectId> = commits.iter().copied().collect();
        commits.sort_unstable();
        commits
    }))
}

/// Whether `id` is one of `boundary`, from [`shallow_boundary`].
fn is_boundary(boundary: Option<&[gix::ObjectId]>, id: &gix::ObjectId) -> bool {
    boundary.is_some_and(|commits| commits.binary_search(id).is_ok())
}

/// The object database as a walk reads it: an owned handle, with the commits at a shallow
/// clone's boundary read as roots (their parents are missing), as git does.
#[derive(Clone)]
struct WalkObjects {
    odb: gix::OdbHandle,
    /// The shallow boundary, sorted; `None` outside shallow clones.
    shallow: Option<Vec<gix::ObjectId>>,
}

impl WalkObjects {
    fn new(repo: &gix::Repository) -> Result<WalkObjects, GitError> {
        Ok(WalkObjects {
            odb: repo.objects.clone(),
            shallow: shallow_boundary(repo)?,
        })
    }
}

impl gix::objs::Find for WalkObjects {
    fn try_find<'a>(
        &self,
        id: &gix::hash::oid,
        buffer: &'a mut Vec<u8>,
    ) -> gix::Result<Option<gix::objs::Data<'a>>> {
        if !is_boundary(self.shallow.as_deref(), &id.to_owned()) {
            return self.odb.try_find(id, buffer);
        }
        let Some(data) = self.odb.try_find(id, buffer)? else {
            return Ok(None);
        };
        let (kind, object_hash) = (data.kind, data.object_hash);
        if kind.is_commit() {
            // Rewrite the boundary commit without its parents.
            let mut commit =
                gix::objs::CommitRef::from_bytes(data.data, object_hash)?.into_owned()?;
            commit.parents.clear();
            let mut rewritten = Vec::new();
            gix::objs::WriteTo::write_to(&commit, &mut rewritten)
                .map_err(gix::Error::from_error)?;
            *buffer = rewritten;
        }
        Ok(Some(gix::objs::Data {
            kind,
            object_hash,
            data: buffer,
        }))
    }
}

/// What a history row shows of a commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitSummary {
    /// The commit.
    pub oid: Oid,
    /// Its parents, first parent first.
    pub parents: Vec<Oid>,
    /// The subject: the first paragraph of the message with line breaks folded into spaces.
    pub summary: BString,
    /// The author, after `.mailmap`.
    pub author: Signature,
    /// The refs pointing at it, current branch first, then branches, remote branches and tags.
    pub refs: Vec<RefLabel>,
}

/// A commit in full, for the commit detail view.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitDetail {
    /// The commit.
    pub oid: Oid,
    /// Its parents, first parent first.
    pub parents: Vec<Oid>,
    /// The author, after `.mailmap`.
    pub author: Signature,
    /// The committer, after `.mailmap`.
    pub committer: Signature,
    /// The subject, as in [`CommitSummary::summary`].
    pub summary: BString,
    /// The message after the subject paragraph, trimmed; empty when there is none.
    pub body: BString,
    /// The raw message.
    pub message: BString,
}

/// A person and a moment, as recorded in a commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Signature {
    /// The name.
    pub name: BString,
    /// The email address.
    pub email: BString,
    /// Seconds since the Unix epoch.
    pub time: i64,
    /// The recorded time zone, as an offset from UTC in seconds.
    pub offset_seconds: i32,
}

/// A ref shown next to a commit.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct RefLabel {
    /// What kind of ref it is.
    pub kind: RefKind,
    /// The short name (`main`, `origin/main`, `v1.0`; `HEAD` for a detached head).
    pub name: BString,
}

/// The kind of a [`RefLabel`], in display order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RefKind {
    /// `HEAD`, detached at this commit.
    DetachedHead,
    /// The branch `HEAD` points at.
    CurrentBranch,
    /// Another local branch.
    Branch,
    /// A remote-tracking branch.
    RemoteBranch,
    /// A tag (annotated tags are peeled to their commit).
    Tag,
}

impl Repository {
    /// Reads one page of history (a topological walk; instant with a commit-graph).
    ///
    /// Hidden ref namespaces are neither walked nor shown. An unborn `HEAD` yields an empty
    /// page. Cancelled with [`GitError::Cancelled`] when `interrupt` is set.
    ///
    /// Each call walks from the tips again, so page *n* costs the walk of the *n* pages
    /// before it; a reader paging through deep history keeps a [`LogWalk`] instead.
    #[tracing::instrument(skip_all, fields(repo = %self.work_dir().display(), offset = query.offset, limit = query.limit))]
    pub fn log(&self, query: &LogQuery, interrupt: &Interrupt) -> Result<LogPage, GitError> {
        if query.limit == 0 {
            return Ok(LogPage::default());
        }
        let mut walk = self.log_walk(&query.scope)?;
        walk.skip_to(query.offset, interrupt)?;
        walk.next_page(query.limit, interrupt)
    }

    /// Starts a resumable walk over the history of `scope`, in the order of
    /// [`Repository::log`]: the refs (tips and decorations) are read now, and the walk then
    /// continues page after page where the previous one ended, so reading page *n* after
    /// page *n − 1* costs one page. Hidden ref namespaces are neither walked nor shown.
    ///
    /// The walk reads objects only; it does not see refs that move after it started, so a
    /// caller keeps one per refs generation. A caller that already holds the refs it keys
    /// pages by passes them with [`Repository::log_walk_with`] instead.
    pub fn log_walk(&self, scope: &LogScope) -> Result<LogWalk, GitError> {
        self.log_walk_with(scope, self.log_refs()?)
    }

    /// [`Repository::log_walk`] from `refs` instead of the refs on disk, so the walk and its
    /// decorations match a snapshot of the refs taken earlier ([`LogRefs::new`]) even when
    /// they have moved on disk since.
    ///
    /// When the repository's commit-graph holds every tip, the walk runs git's own
    /// topological algorithm over the graph and reads objects only for the rows it returns;
    /// otherwise the whole history is read before the first page, from the graph where it can
    /// ([`LogWalk::needs_commit_graph`]); without a graph the commits stay in memory, so the
    /// next walk of this repository reads only those that are new. Both give `git log --topo-order`'s order, ties
    /// included.
    pub fn log_walk_with(&self, scope: &LogScope, refs: LogRefs) -> Result<LogWalk, GitError> {
        self.log_walk_interruptible(scope, refs, &Interrupt::new())
    }

    /// [`Repository::log_walk_with`], stopped by `interrupt` with [`GitError::Cancelled`]
    /// while it reads the history a repository without a commit-graph needs first.
    pub(crate) fn log_walk_interruptible(
        &self,
        scope: &LogScope,
        refs: LogRefs,
        interrupt: &Interrupt,
    ) -> Result<LogWalk, GitError> {
        let repo = self.gix();
        let tips: Vec<gix::ObjectId> = refs.tips(scope).into_iter().map(Into::into).collect();
        let objects = WalkObjects::new(&repo)?;
        // A file git cannot use as a commit-graph (cut short, garbled) is ignored, as git
        // ignores it.
        let commit_graph = repo.commit_graph_if_enabled().unwrap_or_else(|error| {
            tracing::debug!(%error, "cannot read the commit-graph; walking without it");
            None
        });
        let covered = commit_graph
            .as_ref()
            .is_some_and(|graph| GraphTopo::covers(graph, &tips));
        let walk = Box::new(GraphTopo::new(
            // git ignores the commit-graph in a shallow clone.
            commit_graph.filter(|_| covered || objects.shallow.is_none()),
            self.commits(),
            &objects,
            &tips,
            interrupt,
        )?);
        let order = if covered {
            Order::Graph(walk)
        } else {
            Order::Objects(walk)
        };
        Ok(LogWalk {
            order,
            objects,
            object_hash: repo.object_hash(),
            mailmap: repo.open_mailmap(),
            decorations: refs.labels,
            peeked: None,
            position: 0,
            buffer: Vec::new(),
        })
    }

    /// Reads one commit in full. [`GitError::NotFound`] if `oid` is not a commit here.
    ///
    /// Only the commit object is read: no ref is listed, so selecting a commit costs the same
    /// in a repository with thousands of tags. The refs pointing at a commit are on its history
    /// row ([`CommitSummary::refs`]) or in [`log_refs`](Self::log_refs).
    pub fn commit(&self, oid: Oid) -> Result<CommitDetail, GitError> {
        let repo = self.gix();
        let commit = find_commit(&repo, oid)?;
        let decode_error = |error| GitError::gix(format!("cannot decode commit {oid}"), error);
        let mailmap = repo.open_mailmap();
        let message = commit.message().map_err(decode_error)?;
        let summary = message.summary().into_owned();
        let body = message
            .body
            .map_or_default(|body| BString::from(body.trim()));
        let author = signature(&mailmap, commit.author().map_err(decode_error)?);
        let committer = signature(&mailmap, commit.committer().map_err(decode_error)?);
        Ok(CommitDetail {
            oid,
            parents: commit.parent_ids().map(Oid::from).collect(),
            author,
            committer,
            summary,
            body,
            message: commit.message_raw_sloppy().to_owned(),
        })
    }

    /// The refs on disk now, as a history walk reads them: every visible branch,
    /// remote-tracking branch and tag (dangling refs and refs to non-commits left out) and
    /// `HEAD`. Refs to commits the commit-graph lists are resolved without reading objects.
    pub fn log_refs(&self) -> Result<LogRefs, GitError> {
        self.list_refs(|| self.read_log_refs())
    }

    fn read_log_refs(&self) -> Result<LogRefs, GitError> {
        let repo = self.gix();
        let mut labels: HashMap<Oid, Vec<RefLabel>> = HashMap::new();
        let head = self.head()?;
        if let Head::Detached { oid } = &head {
            labels.entry(*oid).or_default().push(RefLabel {
                kind: RefKind::DetachedHead,
                name: "HEAD".into(),
            });
        }
        let current = match &head {
            Head::Branch { name, .. } => Some(name.clone()),
            _ => None,
        };
        let platform = repo
            .references()
            .map_err(|error| GitError::gix("cannot list refs", error))?;
        let iter = platform
            .all()
            .map_err(|error| GitError::gix("cannot list refs", error))?;
        let targets = RefTargets::new(self, &repo);
        for reference in iter.filter_map(|listed| present(&repo, listed)) {
            let mut reference = match reference {
                Ok(reference) => reference,
                // An undecodable ref file decorates nothing, as git ignores a broken ref;
                // `list_branches` and `list_tags` report it.
                Err(error) if crate::UnreadableRef::undecodable(&error).is_some() => continue,
                Err(error) => return Err(GitError::gix("cannot read a ref", error)),
            };
            let full_name = reference.name().as_bstr();
            let kind = if full_name.starts_with(b"refs/heads/") {
                RefKind::Branch
            } else if full_name.starts_with(b"refs/remotes/") {
                RefKind::RemoteBranch
            } else if full_name.starts_with(b"refs/tags/") {
                RefKind::Tag
            } else {
                continue;
            };
            let symbolic = matches!(reference.target(), gix::refs::TargetRef::Symbolic(_));
            if symbolic || self.hidden_refs().is_hidden(full_name) {
                continue;
            }
            let Ok(resolved) = targets.resolve(&mut reference) else {
                // A dangling ref decorates nothing.
                continue;
            };
            let target = resolved.id;
            let is_commit = resolved.is_graph_commit()
                || repo
                    .find_header(target)
                    .is_ok_and(|header| header.kind() == gix::object::Kind::Commit);
            if !is_commit {
                continue;
            }
            let name = reference.name().shorten().to_owned();
            let kind = if kind == RefKind::Branch && current.as_ref() == Some(&name) {
                RefKind::CurrentBranch
            } else {
                kind
            };
            labels
                .entry(target.into())
                .or_default()
                .push(RefLabel { kind, name });
        }
        for list in labels.values_mut() {
            list.sort();
        }
        Ok(LogRefs {
            head: head.oid(),
            labels,
        })
    }

    /// The labels [`Repository::log_refs`] gives the `wanted` commits, and no others. A tag
    /// is peeled through packed-refs' peeled ids where they exist; a branch at a wanted
    /// commit reads nothing; a ref at another commit of `graph` (the repository's commit-graph)
    /// is passed over without a read; any other ref is peeled if it points at a tag, so a branch
    /// at an annotated tag still decorates the tag's commit.
    pub(crate) fn log_refs_for_commits(
        &self,
        head: &Head,
        wanted: &std::collections::HashSet<Oid>,
        graph: &gix::commitgraph::Graph,
    ) -> Result<LogRefs, GitError> {
        self.list_refs(|| self.read_log_refs_for_commits(head, wanted, graph))
    }

    fn read_log_refs_for_commits(
        &self,
        head: &Head,
        wanted: &std::collections::HashSet<Oid>,
        graph: &gix::commitgraph::Graph,
    ) -> Result<LogRefs, GitError> {
        let mut labels: HashMap<Oid, Vec<RefLabel>> = HashMap::new();
        if wanted.is_empty() {
            return Ok(LogRefs {
                head: head.oid(),
                labels,
            });
        }
        if let Head::Detached { oid } = head
            && wanted.contains(oid)
        {
            labels.entry(*oid).or_default().push(RefLabel {
                kind: RefKind::DetachedHead,
                name: "HEAD".into(),
            });
        }
        let current = match head {
            Head::Branch { name, .. } => Some(name.clone()),
            _ => None,
        };
        let repo = self.gix();
        let platform = repo
            .references()
            .map_err(|error| GitError::gix("cannot list refs", error))?;
        let iter = platform
            .all()
            .map_err(|error| GitError::gix("cannot list refs", error))?;
        let packed = repo.refs.cached_packed_buffer().ok().flatten();
        for reference in iter.filter_map(|listed| present(&repo, listed)) {
            let mut reference = match reference {
                Ok(reference) => reference,
                Err(error) if crate::UnreadableRef::undecodable(&error).is_some() => continue,
                Err(error) => return Err(GitError::gix("cannot read a ref", error)),
            };
            let full_name = reference.name().as_bstr();
            let kind = if full_name.starts_with(b"refs/heads/") {
                RefKind::Branch
            } else if full_name.starts_with(b"refs/remotes/") {
                RefKind::RemoteBranch
            } else if full_name.starts_with(b"refs/tags/") {
                RefKind::Tag
            } else {
                continue;
            };
            if matches!(reference.target(), gix::refs::TargetRef::Symbolic(_))
                || self.hidden_refs().is_hidden(full_name)
            {
                continue;
            }
            let target = reference.inner().peeled.or_else(|| {
                let direct = reference.target().try_id()?.to_owned();
                if wanted.contains(&Oid::from(direct)) {
                    return Some(direct);
                }
                // A commit in the graph is no tag, so there is nothing to peel.
                if graph.commit_by_id(direct).is_some()
                    || !repo
                        .find_header(direct)
                        .is_ok_and(|header| header.kind() == gix::object::Kind::Tag)
                {
                    return None;
                }
                let peeled = reference.peel_to_id_packed(packed.as_ref().map(|p| &***p));
                peeled.ok().map(gix::Id::detach)
            });
            let Some(candidate) = target else {
                continue;
            };
            let candidate_oid = Oid::from(candidate);
            if !wanted.contains(&candidate_oid) || !repo.has_object(candidate) {
                continue;
            }
            let name = reference.name().shorten().to_owned();
            let kind = if kind == RefKind::Branch && current.as_ref() == Some(&name) {
                RefKind::CurrentBranch
            } else {
                kind
            };
            labels
                .entry(candidate_oid)
                .or_default()
                .push(RefLabel { kind, name });
        }
        for list in labels.values_mut() {
            list.sort();
        }
        Ok(LogRefs {
            head: head.oid(),
            labels,
        })
    }
}

/// The refs a history walk starts from and labels its rows with, as read at one moment:
/// `HEAD` and every visible branch, remote-tracking branch and tag, by commit.
///
/// [`Repository::log_walk`] reads them from disk ([`Repository::log_refs`]). A caller that
/// caches pages under a snapshot of the refs builds them from that snapshot instead
/// ([`LogRefs::new`]), so a page always shows the refs it is cached under.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LogRefs {
    /// The commit `HEAD` points at; `None` while it is unborn.
    head: Option<Oid>,
    /// The labels of each decorated commit, in display order.
    labels: HashMap<Oid, Vec<RefLabel>>,
}

impl LogRefs {
    /// The refs as `head`, `branches` and `tags` describe them, as a repository snapshot holds
    /// them (hidden namespaces and symbolic refs already left out, tags peeled to commits).
    pub fn new(head: &Head, branches: &[Branch], tags: &[Tag]) -> LogRefs {
        let mut labels: HashMap<Oid, Vec<RefLabel>> = HashMap::new();
        if let Head::Detached { oid } = head {
            labels.entry(*oid).or_default().push(RefLabel {
                kind: RefKind::DetachedHead,
                name: "HEAD".into(),
            });
        }
        for branch in branches {
            let kind = match branch.kind {
                BranchKind::Local if branch.is_head => RefKind::CurrentBranch,
                BranchKind::Local => RefKind::Branch,
                BranchKind::Remote => RefKind::RemoteBranch,
            };
            labels.entry(branch.oid).or_default().push(RefLabel {
                kind,
                name: branch.name.clone(),
            });
        }
        for tag in tags {
            labels.entry(tag.target).or_default().push(RefLabel {
                kind: RefKind::Tag,
                name: tag.name.clone(),
            });
        }
        for list in labels.values_mut() {
            list.sort();
        }
        LogRefs {
            head: head.oid(),
            labels,
        }
    }

    /// Minimal `LogRefs` carrying only `HEAD` (no ref decorations).
    pub(crate) fn head_only(head: Option<Oid>) -> LogRefs {
        LogRefs {
            head,
            labels: HashMap::new(),
        }
    }

    /// Labels attached to `oid`, if any.
    pub(crate) fn labels_for(&self, oid: &Oid) -> Option<&[RefLabel]> {
        self.labels.get(oid).map(Vec::as_slice)
    }

    /// The walk's starting commits for `scope`: `HEAD` first, then the decorated commits of
    /// the kinds the scope names, in a fixed order (labels, then oid) so pages are stable.
    pub(crate) fn tips(&self, scope: &LogScope) -> Vec<Oid> {
        let kinds: &[RefKind] = match scope {
            LogScope::Tips(tips) => return tips.clone(),
            LogScope::Head => return self.head.into_iter().collect(),
            LogScope::LocalBranches => &[RefKind::CurrentBranch, RefKind::Branch],
            LogScope::All => &[
                RefKind::CurrentBranch,
                RefKind::Branch,
                RefKind::RemoteBranch,
                RefKind::Tag,
            ],
        };
        let mut tips: Vec<Oid> = self.head.into_iter().collect();
        let mut decorated: Vec<(&Oid, &Vec<RefLabel>)> = self.labels.iter().collect();
        // Deterministic tip order (a HashMap's is not), so pages are stable between calls.
        decorated.sort_by(|a, b| a.1.cmp(b.1).then(a.0.cmp(b.0)));
        for (oid, labels) in decorated {
            // Map keys are unique, so only `HEAD`, already first, can repeat: no search of
            // `tips` (with thousands of tags that search was quadratic).
            if labels.iter().any(|label| kinds.contains(&label.kind)) && self.head != Some(*oid) {
                tips.push(*oid);
            }
        }
        tips
    }
}

/// The commit `oid` in `repo`; [`GitError::NotFound`] if it is missing or not a commit.
pub(crate) fn find_commit(repo: &gix::Repository, oid: Oid) -> Result<gix::Commit<'_>, GitError> {
    let not_found = || GitError::NotFound {
        what: format!("commit {oid}"),
    };
    repo.try_find_object(oid)
        .map_err(|error| GitError::gix(format!("cannot read {oid}"), error))?
        .ok_or_else(not_found)?
        .try_into_commit()
        .map_err(|_| not_found())
}

fn signature(mailmap: &gix::mailmap::Snapshot, raw: gix::actor::SignatureRef<'_>) -> Signature {
    let time = raw.time().unwrap_or_default();
    let resolved = mailmap.resolve(raw.trim());
    Signature {
        name: resolved.name,
        email: resolved.email,
        time: time.seconds,
        offset_seconds: time.offset,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn oid(byte: u8) -> Oid {
        format!("{byte:02x}").repeat(20).parse().unwrap()
    }

    fn label(kind: RefKind, name: &str) -> RefLabel {
        RefLabel {
            kind,
            name: name.into(),
        }
    }

    /// `HEAD`'s commit, also decorated by its branch and a tag, is one tip.
    #[test]
    fn heads_commit_is_one_tip_however_many_refs_point_at_it() {
        let head = oid(1);
        let refs = LogRefs {
            head: Some(head),
            labels: HashMap::from([
                (
                    head,
                    vec![
                        label(RefKind::CurrentBranch, "main"),
                        label(RefKind::Tag, "v1"),
                    ],
                ),
                (oid(2), vec![label(RefKind::Tag, "v0")]),
                (oid(3), vec![label(RefKind::RemoteBranch, "origin/main")]),
            ]),
        };
        assert_eq!(refs.tips(&LogScope::All), [head, oid(3), oid(2)]);
        assert_eq!(refs.tips(&LogScope::LocalBranches), [head]);
    }
}
