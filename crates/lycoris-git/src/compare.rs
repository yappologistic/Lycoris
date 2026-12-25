//! Comparing two commits: what each has that the other lacks.
//!
//! [`Repository::compare_ids`] answers with the commit ids of both sides and their merge base
//! without decoding commit objects, so a caller can decode only the visible page on demand
//! ([`Repository::commit_summaries`]). [`Repository::compare`] decodes up to
//! [`COMPARE_LIMIT`] rows per side eagerly. Each list is exactly
//! `git rev-list --topo-order <a>..<b>` for its direction, capped at [`COMPARE_LIMIT`] commits
//! a side (the rest are counted, not kept). Two independent topological orderings rather than
//! one `--left-right` walk, so each list is in exactly the order `git log --topo-order <a>..<b>`
//! prints: a symmetric walk orders the two sides together, which can order one side's branches
//! differently.
//!
//! # Where the lists come from
//!
//! - **The hybrid commit-graph, in process** ([`crate::graph::HybridGraph`]), when git would
//!   use the commit-graph too: one single generation-ordered walk produces `ahead`, `behind`
//!   and the merge base together, reading no object for commits covered by the graph and
//!   reading commits newer than the graph (the common case right after a commit or fetch) once
//!   from the object database with exact bottom-up generation numbers.
//! - **git** (`git rev-list --topo-order`, streamed through `GitCommand::on_stdout`)
//!   otherwise: no graph, `core.commitGraph=false`, a shallow clone, replace refs, a grafts
//!   file, or a graph without usable generation numbers.
//!
//! # Threading
//!
//! Blocking; run on a background executor. A background read that takes no locks. Setting
//! the [`Interrupt`] stops the walk or git and returns [`GitError::Cancelled`].

use bstr::ByteSlice as _;

use crate::graph::{CompareWalkResult, HybridGraph};
use crate::history::CommitReader;
use crate::{CommitSummary, GitError, Interrupt, LogRefs, Oid, Repository};

/// The most commits a side of a [`Comparison`] keeps; more are only counted.
pub const COMPARE_LIMIT: usize = 10_000;

/// Two commits compared: [`Repository::compare`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Comparison {
    /// The best common ancestor, as `git merge-base` picks it; `None` when the two histories
    /// share no commit.
    pub merge_base: Option<Oid>,
    /// What `base` has that `other` lacks: `git log other..base`.
    pub ahead: ComparedSide,
    /// What `other` has that `base` lacks: `git log base..other`.
    pub behind: ComparedSide,
}

/// One direction of a [`Comparison`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ComparedSide {
    /// The commits, children before parents (`--topo-order`), at most [`COMPARE_LIMIT`].
    pub commits: Vec<CommitSummary>,
    /// How many more commits there are than `commits` holds.
    pub more: usize,
}

impl ComparedSide {
    /// How many commits the side has, kept or not.
    pub fn total(&self) -> usize {
        self.commits.len() + self.more
    }
}

/// Two commits compared without decoding row summaries ([`Repository::compare_ids`]): callers
/// can render totals immediately and decode only visible pages with
/// [`Repository::commit_summaries`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComparisonIds {
    /// The best common ancestor, as `git merge-base` picks it; `None` when the two histories
    /// share no commit.
    pub merge_base: Option<Oid>,
    /// What `base` has that `other` lacks: `git rev-list --topo-order other..base`.
    pub ahead: ComparedIds,
    /// What `other` has that `base` lacks: `git rev-list --topo-order base..other`.
    pub behind: ComparedIds,
}

/// One direction of a [`ComparisonIds`], holding commit ids before row decoding.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ComparedIds {
    /// The commit ids, children before parents (`--topo-order`), at most [`COMPARE_LIMIT`].
    pub oids: Vec<Oid>,
    /// How many more commits there are than `oids` holds.
    pub more: usize,
}

impl ComparedIds {
    /// How many commits the side has, kept or not.
    pub fn total(&self) -> usize {
        self.oids.len() + self.more
    }

    /// How many kept commit ids are available to page through (`oids.len()`).
    pub fn len(&self) -> usize {
        self.oids.len()
    }

    /// Whether no kept commits exist on this side.
    pub fn is_empty(&self) -> bool {
        self.oids.is_empty()
    }

    /// The slice of commit ids for the page starting at `offset` with at most `limit` rows.
    pub fn page(&self, offset: usize, limit: usize) -> &[Oid] {
        let start = offset.min(self.oids.len());
        let end = start.saturating_add(limit).min(self.oids.len());
        self.oids.get(start..end).unwrap_or_default()
    }
}

impl Repository {
    /// Compares `base` with `other`, returning commit ids in `git rev-list --topo-order`
    /// order and their merge base without reading commit row summaries. Decode visible pages
    /// on demand with [`Repository::commit_summaries`].
    pub fn compare_ids(
        &self,
        base: Oid,
        other: Oid,
        interrupt: &Interrupt,
    ) -> Result<ComparisonIds, GitError> {
        if let Some(mut graph) = HybridGraph::open(&self.gix())
            && let Ok(CompareWalkResult {
                ahead,
                behind,
                merge_bases,
            }) = graph.compare_walk(base, other, interrupt)?
        {
            return Ok(ComparisonIds {
                merge_base: merge_bases.into_iter().next(),
                ahead: cap_side(ahead),
                behind: cap_side(behind),
            });
        }
        let (ahead_oids, ahead_more) = self.rev_list(base, other, interrupt)?;
        let (behind_oids, behind_more) = self.rev_list(other, base, interrupt)?;
        Ok(ComparisonIds {
            merge_base: self.merge_base(base, other)?,
            ahead: ComparedIds {
                oids: ahead_oids,
                more: ahead_more,
            },
            behind: ComparedIds {
                oids: behind_oids,
                more: behind_more,
            },
        })
    }

    /// Decodes row summaries for `oids` in order, attaching decorations from `refs` (a
    /// snapshot's: [`LogRefs::new`]). Use with [`Repository::compare_ids`] to read only the
    /// visible page on demand.
    pub fn commit_summaries(
        &self,
        oids: &[Oid],
        refs: &LogRefs,
    ) -> Result<Vec<CommitSummary>, GitError> {
        if oids.is_empty() {
            return Ok(Vec::new());
        }
        let reader = CommitReader::new(self, refs.clone());
        summaries(oids, &reader)
    }

    /// Compares `base` with `other`: the commits each has that the other lacks and their
    /// merge base. The rows carry the labels of `refs` (a snapshot's: [`LogRefs::new`]).
    pub fn compare(
        &self,
        base: Oid,
        other: Oid,
        refs: LogRefs,
        interrupt: &Interrupt,
    ) -> Result<Comparison, GitError> {
        let ids = self.compare_ids(base, other, interrupt)?;
        let reader = CommitReader::new(self, refs);
        let ahead = ComparedSide {
            commits: summaries(&ids.ahead.oids, &reader)?,
            more: ids.ahead.more,
        };
        let behind = ComparedSide {
            commits: summaries(&ids.behind.oids, &reader)?,
            more: ids.behind.more,
        };
        Ok(Comparison {
            merge_base: ids.merge_base,
            ahead,
            behind,
        })
    }

    /// `git rev-list --topo-order <without>..<tip>`: the first [`COMPARE_LIMIT`] ids, and how
    /// many more there are.
    fn rev_list(
        &self,
        tip: Oid,
        without: Oid,
        interrupt: &Interrupt,
    ) -> Result<(Vec<Oid>, usize), GitError> {
        let mut tail: Vec<u8> = Vec::new();
        let mut kept: Vec<Oid> = Vec::new();
        let mut more = 0;
        let mut unreadable = false;
        self.git()
            // Where git would use a commit-graph, `HybridGraph` found it unusable.
            .config("core.commitGraph", "false")
            .args(["rev-list", "--topo-order", "--end-of-options"])
            .arg(format!("{without}..{tip}"))
            .background_read()
            .on_stdout(|chunk| {
                tail.extend_from_slice(chunk);
                let complete = tail.rfind_byte(b'\n').map_or(0, |last| last + 1);
                for line in tail.get(..complete).unwrap_or_default().lines() {
                    if kept.len() >= COMPARE_LIMIT {
                        more += 1;
                    } else if let Ok(oid) = line.to_str_lossy().parse() {
                        kept.push(oid);
                    } else {
                        unreadable = true;
                    }
                }
                tail.drain(..complete);
            })
            .run(interrupt)?
            .ensure_success()?;
        if unreadable {
            return Err(GitError::Parse {
                command: "git rev-list".to_owned(),
                detail: "a line is not a commit id".to_owned(),
            });
        }
        Ok((kept, more))
    }
}

/// Truncates `oids` to [`COMPARE_LIMIT`] and records how many commits were left out.
fn cap_side(mut oids: Vec<Oid>) -> ComparedIds {
    let more = oids.len().saturating_sub(COMPARE_LIMIT);
    oids.truncate(COMPARE_LIMIT);
    ComparedIds { oids, more }
}

/// Lists shorter than this are read on the calling thread: starting readers costs more.
const PARALLEL_FROM: usize = 512;

/// The most reader threads one list is read with.
const MAX_READERS: usize = 8;

/// What the rows show of `commits`, in their order. A long list (a side of thousands of
/// commits, each read and decoded from the object database) is split into consecutive runs
/// read on scoped threads, each with its own reader (object caches), and joined in order.
fn summaries(commits: &[Oid], reader: &CommitReader) -> Result<Vec<CommitSummary>, GitError> {
    if commits.is_empty() {
        return Ok(Vec::new());
    }
    let read_run = |reader: &CommitReader, run: &[Oid]| {
        let mut buffer = Vec::new();
        run.iter()
            .map(|&oid| {
                let commit = reader.read(&gix::ObjectId::from(oid), &mut buffer)?;
                reader.summary(oid, commit.parents().map(Oid::from).collect(), &commit)
            })
            .collect::<Result<Vec<CommitSummary>, GitError>>()
    };
    let readers = std::thread::available_parallelism()
        .map_or(1, |cores| cores.get().saturating_sub(1))
        .clamp(1, MAX_READERS);
    if commits.len() < PARALLEL_FROM || readers == 1 {
        return read_run(reader, commits);
    }
    let run_length = commits.len().div_ceil(readers);
    let runs: Vec<Result<Vec<CommitSummary>, GitError>> = std::thread::scope(|scope| {
        let handles: Vec<_> = commits
            .chunks(run_length)
            .map(|run| {
                let reader = reader.another();
                scope.spawn(move || read_run(&reader, run))
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| {
                handle.join().unwrap_or_else(|_| {
                    Err(GitError::Parse {
                        command: "compare".to_owned(),
                        detail: "a reader thread stopped".to_owned(),
                    })
                })
            })
            .collect()
    });
    let mut summaries = Vec::with_capacity(commits.len());
    for run in runs {
        summaries.extend(run?);
    }
    Ok(summaries)
}

impl Repository {
    /// The old side of the combined diff of a run of commits whose oldest is `oldest`: its
    /// first parent, or the empty tree for a root commit (`git diff <oldest>^ <newest>`).
    pub fn diff_base(&self, oldest: Oid) -> Result<Oid, GitError> {
        let base = self.parent(oldest, 0)?;
        base.as_deref()
            .unwrap_or(crate::diff::EMPTY_TREE)
            .parse()
            .map_err(|_| GitError::Parse {
                command: "commit parents".to_owned(),
                detail: "a parent is not an object id".to_owned(),
            })
    }

    /// The files that differ between `from` and `to` (commits, or the tree of
    /// [`Repository::diff_base`]), in git's path order, without building any patch: the
    /// file list of a comparison or of several commits read as one change.
    pub fn range_files(
        &self,
        from: Oid,
        to: Oid,
        interrupt: &Interrupt,
    ) -> Result<Vec<crate::ChangedFile>, GitError> {
        let listing = self.range_listing(from, to, "--name-status", interrupt)?;
        crate::changed_files::parse_name_status(&listing)
    }

    /// The lines each file gained and lost between `from` and `to`, in the order of
    /// [`Repository::range_files`]. Reads every changed blob: ask after the list is shown.
    pub fn range_line_counts(
        &self,
        from: Oid,
        to: Oid,
        interrupt: &Interrupt,
    ) -> Result<Vec<crate::FileLineCounts>, GitError> {
        let listing = self.range_listing(from, to, "--numstat", interrupt)?;
        crate::changed_files::parse_numstat(&listing)
    }

    /// `git diff <format> -z <from> <to>`, with the rename detection of the diff itself.
    fn range_listing(
        &self,
        from: Oid,
        to: Oid,
        format: &str,
        interrupt: &Interrupt,
    ) -> Result<Vec<u8>, GitError> {
        let output = self
            .git()
            .args([
                "diff",
                "--no-color",
                "--no-ext-diff",
                "--no-textconv",
                "--submodule=short",
                format,
                "-z",
                "--find-renames",
                "--end-of-options",
            ])
            .arg(from.to_string())
            .arg(to.to_string())
            .arg("--")
            .background_read()
            .run(interrupt)?
            .ensure_success()?;
        Ok(output.stdout)
    }
}

#[cfg(test)]
mod tests {
    use lycoris_testkit::TestRepo;

    use super::*;

    fn oid(repo: &TestRepo, rev: &str) -> Oid {
        repo.rev_parse(rev).parse().unwrap()
    }

    fn walk(repo: &TestRepo) -> Option<HybridGraph> {
        HybridGraph::open(&gix::open(repo.path()).unwrap())
    }

    fn rev_list(repo: &TestRepo, range: &str) -> Vec<Oid> {
        repo.git(&["rev-list", "--topo-order", range])
            .lines()
            .map(|line| line.parse().unwrap())
            .collect()
    }

    /// The hybrid walk handles both current commit-graphs and stale commit-graphs (tips newer
    /// than the graph) in process, while refusing grafts and missing graphs.
    #[test]
    fn the_hybrid_graph_answers_both_current_and_stale_tips_and_refuses_grafts() {
        let repo = TestRepo::script(
            "write a.txt one\ncommit first\nbranch topic\n\
             write a.txt two\ncommit second\n\
             switch topic\nwrite b.txt b\ncommit topic\nswitch main\nmerge topic",
        );
        assert!(walk(&repo).is_none(), "no graph");
        repo.git(&["commit-graph", "write", "--reachable"]);
        let mut graph = walk(&repo).unwrap();
        let (main, first) = (oid(&repo, "main"), oid(&repo, "main~1~1"));
        let res = graph
            .compare_walk(main, first, &Interrupt::new())
            .unwrap()
            .unwrap();
        assert_eq!(res.ahead, rev_list(&repo, "main~1~1..main"));
        assert_eq!(res.behind, Vec::<Oid>::new());
        assert_eq!(res.merge_bases, vec![first]);

        // Add commits newer than the graph: the hybrid walk STILL answers in process!
        repo.run("write c.txt c\ncommit after the graph");
        let mut graph = walk(&repo).unwrap();
        let newer = oid(&repo, "main");
        let stale = graph
            .compare_walk(newer, first, &Interrupt::new())
            .unwrap()
            .unwrap();
        assert_eq!(stale.ahead, rev_list(&repo, "main~1~1~1..main"));
        assert_eq!(stale.behind, Vec::<Oid>::new());
        assert_eq!(stale.merge_bases, vec![first]);
        let rev = graph
            .compare_walk(first, newer, &Interrupt::new())
            .unwrap()
            .unwrap();
        assert_eq!(rev.ahead, Vec::<Oid>::new());
        assert_eq!(rev.behind, rev_list(&repo, "main~1~1~1..main"));
        assert_eq!(rev.merge_bases, vec![first]);

        repo.write(".git/info/grafts", format!("{main}\n"));
        assert!(walk(&repo).is_none(), "grafts");
    }

    #[test]
    fn an_interrupted_walk_is_cancelled() {
        let repo = TestRepo::script("write a.txt 0\ncommit c0\nwrite a.txt 1\ncommit c1");
        repo.git(&["commit-graph", "write", "--reachable"]);
        let mut graph = walk(&repo).unwrap();
        let interrupt = Interrupt::new();
        interrupt.interrupt();
        let root = oid(&repo, "main~1");
        let result = graph.compare_walk(oid(&repo, "main"), root, &interrupt);
        assert!(
            matches!(result, Err(GitError::Cancelled { .. })),
            "{result:?}"
        );
    }
}
