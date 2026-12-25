//! Independent oracle checks of History's search, with git as the oracle.
//!
//! - `path:` (the in-process Bloom walk) against `git --literal-pathspecs log --topo-order --
//!   <path>` run without a commit-graph, on random histories with branches, merges (TREESAME
//!   to one parent, to none, octopus), several roots, tied and skewed dates, a stale graph,
//!   version-1 filters, split chains with and without Bloom layers and truncated files.
//! - Message, author and committer words against a reference written from the module docs
//!   (Unicode lower-casing of the whole text, a hex word also matching the id), so the raw
//!   ASCII prefilter is compared with the definition, not with itself.
//! - `before:`/`after:`/`sha:` against the committer time and id read from the objects, with
//!   pre-1970, zero, far-future and above-the-graph commits.
//! - The order of an empty query (graphless and with a graph) against `git log
//!   --topo-order` and History's own pages, tied dates included.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::ops::ControlFlow;

use lycoris_git::{
    CommitQuery, CommitSummary, GitError, Interrupt, LogQuery, LogScope, Repository, SearchDates,
    SearchEnd,
};
use lycoris_testkit::TestRepo;
use proptest::prelude::*;

use crate::support::open;

/// Files the random histories touch: nested folders, a file that is also a folder name in
/// other commits, glob and pathspec-magic characters, and non-ASCII names.
const FILES: [&str; 8] = [
    "a.txt",
    "d/x.txt",
    "d/e/y.txt",
    "f[1]*.txt",
    ":(glob)m.txt",
    "ü/ñ.txt",
    "t",
    "t/u.txt",
];

/// Paths searched: every file, folders, a prefix that is not a folder, a glob that would
/// match if git globbed, and a path no commit has.
const PATHS: [&str; 14] = [
    "a.txt",
    "d",
    "d/x.txt",
    "d/e",
    "d/e/y.txt",
    "f[1]*.txt",
    "f*",
    ":(glob)m.txt",
    "ü",
    "ü/ñ.txt",
    "t",
    "t/u.txt",
    "a.tx",
    "nothing/here",
];

/// The searcher's clock for every test here: far after every generated date.
fn dates() -> SearchDates {
    SearchDates {
        now: 4_000_000_000,
        utc_offset_seconds: 0,
    }
}

fn scope_args(scope: &LogScope) -> Vec<&'static str> {
    match scope {
        LogScope::Head => vec!["HEAD"],
        LogScope::LocalBranches => vec!["HEAD", "--branches"],
        // `All`, the only other scope these tests search.
        _ => vec!["HEAD", "--branches", "--remotes", "--tags"],
    }
}

/// git's answer without any commit-graph: `git log --topo-order --format=%H`.
fn git_topo(repo: &TestRepo, scope: &LogScope, path: Option<&str>) -> Vec<String> {
    let mut args = vec![
        "-c",
        "core.commitGraph=false",
        "--literal-pathspecs",
        "log",
        "--topo-order",
        "--format=%H",
    ];
    args.extend(scope_args(scope));
    if let Some(path) = path {
        args.push("--");
        args.push(path);
    }
    repo.git(&args).lines().map(str::to_owned).collect()
}

/// The engine's rows for `query` over `scope`, from the refs on disk.
fn engine(
    repository: &Repository,
    query: &str,
    scope: &LogScope,
) -> Result<(Vec<CommitSummary>, SearchEnd), GitError> {
    let query = CommitQuery::parse(query).unwrap();
    let mut rows = Vec::new();
    let end = repository.search_commits_with(
        &query,
        scope,
        repository.log_refs()?,
        dates(),
        |batch| {
            rows.extend_from_slice(batch.matches);
            ControlFlow::Continue(())
        },
        &Interrupt::new(),
    )?;
    Ok((rows, end))
}

/// The engine's rows through `search_commits` (the `LogScope::Head` + `path:` shortcut).
fn engine_head(repository: &Repository, query: &str) -> Vec<CommitSummary> {
    let query = CommitQuery::parse(query).unwrap();
    let mut rows = Vec::new();
    repository
        .search_commits(
            &query,
            &LogScope::Head,
            |batch| {
                rows.extend_from_slice(batch.matches);
                ControlFlow::Continue(())
            },
            &Interrupt::new(),
        )
        .unwrap();
    rows
}

/// `default` proptest cases, or `PERF_AUDIT_CASES` for a longer hunt.
#[expect(
    clippy::disallowed_methods,
    reason = "an opt-in knob for longer audit runs, read only by tests"
)]
fn audit_cases(default: u32) -> u32 {
    std::env::var("PERF_AUDIT_CASES")
        .ok()
        .and_then(|cases| cases.parse().ok())
        .unwrap_or(default)
}

fn ids(rows: &[CommitSummary]) -> Vec<String> {
    rows.iter().map(|row| row.oid.to_string()).collect()
}

// ---------------------------------------------------------------------------------------
// Random histories.

/// What happens to one file in one commit.
#[derive(Clone, Copy, Debug)]
enum Change {
    /// New contents.
    Edit,
    /// Removed.
    Delete,
    /// The executable bit flipped, contents kept.
    Chmod,
    /// At a merge: the version of the merged branch (so the merge is TREESAME to it).
    Theirs,
}

#[derive(Clone, Debug)]
enum Step {
    /// A commit on `branch`; a branch without commits starts from `main`, or as a new root.
    Commit {
        branch: usize,
        root: bool,
        changes: Vec<(usize, Change)>,
    },
    /// A merge into `into` of one or two other branches.
    Merge {
        into: usize,
        from: Vec<usize>,
        changes: Vec<(usize, Change)>,
    },
}

/// How a history's commit-graph is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GraphMode {
    /// One file, version-2 Bloom filters, every commit.
    Full,
    /// One file, version-1 Bloom filters (git hashes non-ASCII bytes signed).
    V1,
    /// A graph of the commits reachable from a few early commits only: later ones are above it.
    Stale,
    /// A split chain: a lower layer with Bloom filters and a top layer without.
    MixedLayers,
}

const BRANCHES: usize = 4;

fn change() -> impl Strategy<Value = (usize, Change)> {
    (
        0..FILES.len(),
        prop_oneof![
            4 => Just(Change::Edit),
            1 => Just(Change::Delete),
            1 => Just(Change::Chmod),
            3 => Just(Change::Theirs),
        ],
    )
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        3 => (0..BRANCHES, prop::bool::weighted(0.1), prop::collection::vec(change(), 0..3))
            .prop_map(|(branch, root, changes)| Step::Commit { branch, root, changes }),
        2 => (0..BRANCHES, prop::collection::vec(0..BRANCHES, 1..=2), prop::collection::vec(change(), 0..3))
            .prop_map(|(into, from, changes)| Step::Merge { into, from, changes }),
    ]
}

/// A generated repository and its commits in creation order.
struct History {
    repo: TestRepo,
    /// Every commit's id, by mark (index 0 is mark 1).
    commits: Vec<String>,
}

type Tree = HashMap<&'static str, (bool, String)>;

/// Builds a history from `steps` with `fast-import`. `tied` gives every commit the same date;
/// otherwise dates are distinct and run backwards now and then (`skew`).
fn build(steps: &[Step], tied: bool, skew: &[i64]) -> History {
    let repo = TestRepo::new();
    let mut stream = String::new();
    let mut heads: [Option<usize>; BRANCHES] = [None; BRANCHES];
    let mut trees: Vec<Tree> = vec![HashMap::new(); BRANCHES];
    let mut mark = 0_usize;
    let branch_name = |branch: usize| {
        if branch == 0 {
            "main".to_owned()
        } else {
            format!("b{branch}")
        }
    };
    let mut emit = |stream: &mut String,
                    branch: usize,
                    parents: &[usize],
                    tree: &mut Tree,
                    others: &[Tree],
                    changes: &[(usize, Change)]|
     -> usize {
        mark += 1;
        let time = if tied {
            1_600_000_000
        } else {
            1_600_000_000
                + 1_000 * i64::try_from(mark).unwrap()
                + skew.get(mark % skew.len().max(1)).copied().unwrap_or(0)
        };
        writeln!(
            stream,
            "commit refs/heads/{}\nmark :{mark}",
            branch_name(branch)
        )
        .unwrap();
        writeln!(stream, "author A U <a@e> {time} +0000").unwrap();
        writeln!(stream, "committer C O <c@e> {time} +0000").unwrap();
        let message = format!("commit {mark}");
        writeln!(stream, "data {}\n{message}", message.len()).unwrap();
        for (index, parent) in parents.iter().enumerate() {
            let keyword = if index == 0 { "from" } else { "merge" };
            writeln!(stream, "{keyword} :{parent}").unwrap();
        }
        if parents.is_empty() {
            // A new root: start from an empty tree.
            writeln!(stream, "deleteall").unwrap();
            tree.clear();
        }
        for &(file, change) in changes {
            let path = FILES[file];
            let next = match change {
                Change::Edit => Some((
                    tree.get(path).is_some_and(|entry| entry.0),
                    format!("{path} at {mark}\n"),
                )),
                Change::Delete => None,
                Change::Chmod => tree.get(path).map(|(exec, body)| (!exec, body.clone())),
                Change::Theirs => others.iter().find_map(|other| other.get(path)).cloned(),
            };
            if let Some((exec, body)) = next {
                let mode = if exec { "100755" } else { "100644" };
                writeln!(
                    stream,
                    "M {mode} inline {path}\ndata {}\n{body}",
                    body.len()
                )
                .unwrap();
                tree.insert(path, (exec, body));
            } else {
                writeln!(stream, "D {path}").unwrap();
                tree.remove(path);
            }
        }
        writeln!(stream).unwrap();
        mark
    };
    for step in steps {
        match step {
            Step::Commit {
                branch,
                root,
                changes,
            } => {
                let branch = *branch;
                let parents: Vec<usize> = match heads[branch].or(heads[0]) {
                    Some(parent) if !(*root && heads[branch].is_none()) => vec![parent],
                    _ => Vec::new(),
                };
                if heads[branch].is_none() && !parents.is_empty() {
                    trees[branch] = trees[0].clone();
                }
                let mut tree = std::mem::take(&mut trees[branch]);
                let made = emit(&mut stream, branch, &parents, &mut tree, &[], changes);
                trees[branch] = tree;
                heads[branch] = Some(made);
            }
            Step::Merge {
                into,
                from,
                changes,
            } => {
                let Some(base) = heads[*into] else { continue };
                let mut merged: Vec<usize> = Vec::new();
                let mut others: Vec<Tree> = Vec::new();
                for &other in from {
                    if let Some(head) = heads[other]
                        && other != *into
                        && head != base
                        && !merged.contains(&head)
                    {
                        merged.push(head);
                        others.push(trees[other].clone());
                    }
                }
                if merged.is_empty() {
                    continue;
                }
                let mut parents = vec![base];
                parents.extend(merged);
                let mut tree = std::mem::take(&mut trees[*into]);
                let made = emit(&mut stream, *into, &parents, &mut tree, &others, changes);
                trees[*into] = tree;
                heads[*into] = Some(made);
            }
        }
    }
    if heads[0].is_none() {
        // main always has a commit, so HEAD is born.
        let mut tree = HashMap::new();
        emit(&mut stream, 0, &[], &mut tree, &[], &[(0, Change::Edit)]);
    }
    let marks = repo.path().join(".git").join("audit-marks");
    let marks_arg = format!("--export-marks={}", marks.display());
    repo.git_with_stdin(&["fast-import", "--quiet", &marks_arg], stream.as_bytes());
    let exported = std::fs::read_to_string(&marks).unwrap();
    let mut by_mark: HashMap<usize, String> = HashMap::new();
    for line in exported.lines() {
        let (number, oid) = line.split_once(' ').unwrap();
        by_mark.insert(
            number.trim_start_matches(':').parse().unwrap(),
            oid.to_owned(),
        );
    }
    let commits = (1..=by_mark.len())
        .map(|mark| by_mark[&mark].clone())
        .collect();
    repo.git(&["reset", "-q", "--hard", "main"]);
    History { repo, commits }
}

/// The first half of `history`'s commits, as `--stdin-commits` takes them.
fn early_half(history: &History) -> String {
    history
        .commits
        .iter()
        .take(history.commits.len().div_ceil(2))
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join("\n")
}

/// Writes the commit-graph of `history` as `mode` says.
fn write_graph(history: &History, mode: GraphMode) {
    let repo = &history.repo;
    match mode {
        GraphMode::Full => {
            repo.git(&["commit-graph", "write", "--reachable", "--changed-paths"]);
        }
        GraphMode::V1 => {
            repo.git(&[
                "-c",
                "commitGraph.changedPathsVersion=1",
                "commit-graph",
                "write",
                "--reachable",
                "--changed-paths",
            ]);
        }
        GraphMode::Stale => {
            repo.git_with_stdin(
                &[
                    "commit-graph",
                    "write",
                    "--stdin-commits",
                    "--changed-paths",
                ],
                early_half(history).as_bytes(),
            );
        }
        GraphMode::MixedLayers => {
            repo.git_with_stdin(
                &[
                    "commit-graph",
                    "write",
                    "--split",
                    "--stdin-commits",
                    "--changed-paths",
                ],
                early_half(history).as_bytes(),
            );
            repo.git(&[
                "commit-graph",
                "write",
                "--split=no-merge",
                "--reachable",
                "--no-changed-paths",
            ]);
        }
    }
}

/// Adds a remote-tracking ref and an annotated tag so `LogScope::All` has more tips.
fn add_refs(history: &History) {
    let repo = &history.repo;
    let n = history.commits.len();
    repo.git(&[
        "update-ref",
        "refs/remotes/origin/x",
        &history.commits[n / 3],
    ]);
    repo.git(&["tag", "-a", "-m", "tag", "t1", &history.commits[n / 2]]);
}

/// The checks every generated history gets.
fn check_history(
    steps: &[Step],
    tied: bool,
    skew: &[i64],
    mode: GraphMode,
) -> Result<(), TestCaseError> {
    let history = build(steps, tied, skew);
    add_refs(&history);
    let repo = &history.repo;
    let scopes = [LogScope::Head, LogScope::LocalBranches, LogScope::All];

    // Without a graph: the order of every commit (the graphless search) is git's.
    let graphless = open(repo);
    for scope in &scopes {
        let (rows, end) = engine(&graphless, "", scope).unwrap();
        let expected = git_topo(repo, scope, None);
        prop_assert_eq!(&ids(&rows), &expected, "graphless order, {:?}", scope);
        prop_assert_eq!(
            end,
            SearchEnd::Done {
                scanned: expected.len()
            }
        );
        let page = graphless
            .log(
                &LogQuery {
                    scope: scope.clone(),
                    offset: 0,
                    limit: 10_000,
                },
                &Interrupt::new(),
            )
            .unwrap();
        // Tied dates included: History, search and git agree.
        prop_assert_eq!(
            ids(&page.commits),
            expected,
            "History list order, {:?}",
            scope
        );
    }

    write_graph(&history, mode);
    let graphed = open(repo);
    for scope in &scopes {
        let (rows, _) = engine(&graphed, "", scope).unwrap();
        let expected = git_topo(repo, scope, None);
        // A stale graph included: its commits come from the graph, the rest as objects.
        prop_assert_eq!(&ids(&rows), &expected, "graph order, {:?}", scope);
        let page = graphed
            .log(
                &LogQuery {
                    scope: scope.clone(),
                    offset: 0,
                    limit: 10_000,
                },
                &Interrupt::new(),
            )
            .unwrap();
        prop_assert_eq!(
            ids(&page.commits),
            expected,
            "History list order with a {:?} graph, {:?}",
            mode,
            scope
        );
    }
    for path in PATHS {
        let query = format!("path:\"{path}\"");
        for scope in &scopes {
            let expected = git_topo(repo, scope, Some(path));
            let spawned = lycoris_git::command_log().recorded();
            let (rows, end) = engine(&graphed, &query, scope).unwrap();
            let spawns = lycoris_git::command_log().recorded() - spawned;
            prop_assert_eq!(
                &ids(&rows),
                &expected,
                "path {} in {:?} ({:?}, tied {})",
                path,
                scope,
                mode,
                tied
            );
            prop_assert_eq!(
                end,
                SearchEnd::Done {
                    scanned: expected.len()
                }
            );
            if mode != GraphMode::MixedLayers {
                // Not a hollow pass through git: the Bloom walk answered.
                prop_assert_eq!(spawns, 0, "path {} fell back to git", path);
            }
            if *scope == LogScope::Head {
                let fast = engine_head(&graphed, &query);
                prop_assert_eq!(&fast, &rows, "search_commits shortcut, path {}", path);
            }
        }
    }
    Ok(())
}

/// On a history whose commits all have the same date, History's pages, the search
/// and `git log --topo-order` list the commits in the same order, without a commit-graph and
/// with one that misses the newer half.
#[test]
fn tied_dates_order_history_search_and_git_alike() {
    let steps = [
        Step::Commit {
            branch: 0,
            root: false,
            changes: vec![(0, Change::Edit)],
        },
        Step::Commit {
            branch: 1,
            root: false,
            changes: vec![(1, Change::Edit)],
        },
        Step::Commit {
            branch: 2,
            root: false,
            changes: vec![(2, Change::Edit)],
        },
        Step::Commit {
            branch: 0,
            root: false,
            changes: vec![(3, Change::Edit)],
        },
        Step::Commit {
            branch: 1,
            root: false,
            changes: vec![(4, Change::Edit)],
        },
        Step::Merge {
            into: 0,
            from: vec![1, 2],
            changes: Vec::new(),
        },
        Step::Commit {
            branch: 2,
            root: true,
            changes: vec![(5, Change::Edit)],
        },
        Step::Commit {
            branch: 3,
            root: false,
            changes: vec![(6, Change::Edit)],
        },
        Step::Commit {
            branch: 0,
            root: false,
            changes: vec![(7, Change::Edit)],
        },
        Step::Merge {
            into: 3,
            from: vec![0, 2],
            changes: Vec::new(),
        },
        Step::Commit {
            branch: 1,
            root: false,
            changes: vec![(0, Change::Edit)],
        },
    ];
    for mode in [None, Some(GraphMode::Stale)] {
        let history = build(&steps, true, &[0]);
        add_refs(&history);
        if let Some(mode) = mode {
            write_graph(&history, mode);
        }
        let repository = open(&history.repo);
        for scope in [LogScope::Head, LogScope::LocalBranches, LogScope::All] {
            let expected = git_topo(&history.repo, &scope, None);
            let page = repository
                .log(
                    &LogQuery {
                        scope: scope.clone(),
                        offset: 0,
                        limit: 10_000,
                    },
                    &Interrupt::new(),
                )
                .unwrap();
            assert_eq!(ids(&page.commits), expected, "History, {mode:?}, {scope:?}");
            let (rows, _) = engine(&repository, "", &scope).unwrap();
            assert_eq!(ids(&rows), expected, "search, {mode:?}, {scope:?}");
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: audit_cases(24),
        ..ProptestConfig::default()
    })]

    /// The core property: on any history, `path:` over the Bloom walk lists what `git log
    /// -- <path>` lists in the same order, for every scope; the graphless and graph orders
    /// of the whole history are git's too.
    #[test]
    fn path_search_matches_git_on_random_merge_histories(
        steps in prop::collection::vec(step(), 1..24),
        tied in prop::bool::weighted(0.25),
        skew in prop::collection::vec(-5_000_i64..5_000, 1..6),
        mode in prop_oneof![
            Just(GraphMode::Full),
            Just(GraphMode::V1),
            Just(GraphMode::Stale),
            Just(GraphMode::MixedLayers),
        ],
    ) {
        check_history(&steps, tied, &skew, mode)?;
    }
}

/// A merge TREESAME to its second parent only, an evil merge, an octopus and a criss-cross,
/// written by hand so the cases are always there whatever proptest draws.
#[test]
fn path_search_follows_gits_merge_simplification() {
    use Change::{Edit, Theirs};
    let commit = |branch: usize, root: bool, changes: Vec<(usize, Change)>| Step::Commit {
        branch,
        root,
        changes,
    };
    let merge = |into: usize, from: Vec<usize>, changes: Vec<(usize, Change)>| Step::Merge {
        into,
        from,
        changes,
    };
    let steps = vec![
        commit(0, false, vec![(0, Edit), (1, Edit), (5, Edit)]),
        commit(1, false, vec![(0, Edit)]),
        commit(2, false, vec![(1, Edit), (2, Edit)]),
        commit(0, false, vec![(5, Edit)]),
        // TREESAME to b1 for a.txt (takes theirs), changes d/ by its own hand (evil).
        merge(0, vec![1], vec![(0, Theirs), (2, Edit)]),
        commit(3, true, vec![(0, Edit), (6, Edit)]),
        commit(1, false, vec![(5, Edit)]),
        // Octopus of b2 and b3 into main.
        merge(0, vec![2, 3], vec![(1, Theirs)]),
        // Criss-cross.
        merge(1, vec![0], vec![]),
        commit(0, false, vec![(7, Edit)]),
        merge(0, vec![1], vec![(5, Theirs)]),
    ];
    for mode in [
        GraphMode::Full,
        GraphMode::V1,
        GraphMode::Stale,
        GraphMode::MixedLayers,
    ] {
        for tied in [false, true] {
            check_history(&steps, tied, &[0, 3_000, -2_500], mode).unwrap();
        }
    }
}

/// A merge TREESAME to every parent follows the first, as git does: the first parent's
/// commits that touched the path and came back to the same entry (a mode flipped twice, a
/// file deleted on both sides) are listed, the other side's are not.
#[test]
fn a_merge_treesame_to_every_parent_follows_the_first() {
    use Change::{Chmod, Delete, Edit};
    let commit = |branch: usize, changes: Vec<(usize, Change)>| Step::Commit {
        branch,
        root: false,
        changes,
    };
    let steps = vec![
        commit(0, vec![(0, Edit), (1, Edit)]),
        commit(1, vec![(3, Edit)]),
        commit(0, vec![(0, Chmod)]),
        commit(1, vec![(0, Chmod)]),
        commit(0, vec![(0, Chmod), (1, Delete)]),
        commit(1, vec![(0, Chmod), (1, Delete)]),
        Step::Merge {
            into: 0,
            from: vec![1],
            changes: vec![],
        },
        commit(0, vec![(2, Edit)]),
    ];
    for mode in [GraphMode::Full, GraphMode::Stale] {
        check_history(&steps, false, &[0], mode).unwrap();
    }
    let history = build(&steps, false, &[0]);
    for path in ["a.txt", "d/x.txt"] {
        let listed = git_topo(&history.repo, &LogScope::Head, Some(path));
        assert!(
            listed.len() >= 2,
            "{path}: the first parent's side is listed"
        );
    }
}

/// A shallow boundary and a replaced commit: the graphless search, the graph walk and
/// `path:` list what git lists (git honours `.git/shallow` and `refs/replace/`).
#[test]
fn shallow_and_replaced_histories_match_git() {
    use Change::Edit;
    let steps: Vec<Step> = (0..12)
        .map(|n| Step::Commit {
            branch: usize::from(n % 4 == 3),
            root: false,
            changes: vec![(n % 3, Edit)],
        })
        .chain([Step::Merge {
            into: 0,
            from: vec![1],
            changes: vec![(2, Edit)],
        }])
        .collect();
    let check = |history: &History, label: &str| {
        let repo = &history.repo;
        for (graph, opened) in [("graphless", open(repo))] {
            for scope in [LogScope::Head, LogScope::All] {
                let (rows, _) = engine(&opened, "", &scope).unwrap();
                assert_eq!(
                    ids(&rows),
                    git_topo(repo, &scope, None),
                    "{label} {graph} {scope:?}"
                );
            }
        }
        repo.git(&["commit-graph", "write", "--reachable", "--changed-paths"]);
        let opened = open(repo);
        for scope in [LogScope::Head, LogScope::All] {
            let (all, _) = engine(&opened, "", &scope).unwrap();
            let mut args = vec!["log", "--topo-order", "--format=%H"];
            args.extend(scope_args(&scope));
            let with_graph: Vec<String> = repo.git(&args).lines().map(str::to_owned).collect();
            assert_eq!(ids(&all), with_graph, "{label} graph {scope:?}");
            for path in ["a.txt", "d", "d/e/y.txt"] {
                let (rows, _) = engine(&opened, &format!("path:{path}"), &scope).unwrap();
                let mut args = args.clone();
                args.extend(["--", path]);
                let expected: Vec<String> = repo.git(&args).lines().map(str::to_owned).collect();
                assert_eq!(ids(&rows), expected, "{label} path:{path} {scope:?}");
                // The rows are History's, parents included: none at the boundary.
                for row in &rows {
                    assert!(all.contains(row), "{label} path:{path}: {row:?}");
                }
            }
        }
    };
    let shallow = build(&steps, false, &[0]);
    std::fs::write(
        shallow.repo.path().join(".git/shallow"),
        format!("{}\n", shallow.commits[5]),
    )
    .unwrap();
    check(&shallow, "shallow");
    let replaced = build(&steps, false, &[0]);
    replaced
        .repo
        .git(&["replace", &replaced.commits[6], &replaced.commits[2]]);
    check(&replaced, "replaced");
}

/// A commit-graph cut short, or its Bloom index made nonsense, never panics: the search
/// falls back and answers as git does.
#[test]
fn truncated_or_garbled_commit_graph_never_panics_and_matches_git() {
    use Change::{Edit, Theirs};
    let steps = vec![
        Step::Commit {
            branch: 0,
            root: false,
            changes: vec![(0, Edit), (1, Edit)],
        },
        Step::Commit {
            branch: 1,
            root: false,
            changes: vec![(0, Edit)],
        },
        Step::Commit {
            branch: 0,
            root: false,
            changes: vec![(1, Edit)],
        },
        Step::Merge {
            into: 0,
            from: vec![1],
            changes: vec![(0, Theirs)],
        },
        Step::Commit {
            branch: 0,
            root: false,
            changes: vec![(2, Edit)],
        },
    ];
    let history = build(&steps, false, &[0]);
    write_graph(&history, GraphMode::Full);
    let repo = &history.repo;
    let all: HashSet<String> = history.commits.iter().cloned().collect();
    let graph = repo.path().join(".git/objects/info/commit-graph");
    let bytes = std::fs::read(&graph).unwrap();
    let cuts = [bytes.len() - 1, bytes.len() - 25, bytes.len() / 2, 40, 8];
    for cut in cuts {
        std::fs::remove_file(&graph).unwrap();
        std::fs::write(&graph, &bytes[..cut]).unwrap();
        let opened = open(repo);
        for path in ["a.txt", "d", "d/x.txt"] {
            let (rows, _) = engine(&opened, &format!("path:{path}"), &LogScope::Head)
                .unwrap_or_else(|error| panic!("cut at {cut}: {error}"));
            assert_eq!(
                ids(&rows),
                git_topo(repo, &LogScope::Head, Some(path)),
                "cut {cut}"
            );
            assert_eq!(engine_head(&opened, &format!("path:{path}")), rows);
        }
        let (rows, _) = engine(&opened, "", &LogScope::All).unwrap();
        assert_eq!(
            ids(&rows),
            git_topo(repo, &LogScope::All, None),
            "cut {cut}"
        );
    }
    // The Bloom index (BIDX) overwritten with huge and decreasing offsets: same size,
    // nonsense. git may answer from garbled filters too; the engine must not panic and must
    // name only commits that exist.
    let mut garbled = bytes;
    let chunks = usize::from(garbled[6]);
    let mut found_index = false;
    for index in 0..chunks {
        let entry = 8 + index * 12;
        if &garbled[entry..entry + 4] == b"BIDX" {
            found_index = true;
            let offset = usize::try_from(u64::from_be_bytes(
                garbled[entry + 4..entry + 12].try_into().unwrap(),
            ))
            .unwrap();
            for (n, byte) in garbled[offset..offset + 4 * history.commits.len()]
                .iter_mut()
                .enumerate()
            {
                *byte = if n % 8 < 4 { 0xff } else { 0x01 };
            }
        }
    }
    assert!(found_index, "the graph has a Bloom index");
    std::fs::remove_file(&graph).unwrap();
    std::fs::write(&graph, &garbled).unwrap();
    let opened = open(repo);
    for path in ["a.txt", "d", "d/x.txt"] {
        if let Ok((rows, _)) = engine(&opened, &format!("path:{path}"), &LogScope::Head) {
            assert!(ids(&rows).iter().all(|oid| all.contains(oid)));
        }
    }
}

// ---------------------------------------------------------------------------------------
// Words, people, ids and dates against the definition.

/// Message fragments: ASCII, case pairs, characters whose lower case is ASCII or longer
/// (`K` U+212A, `İ` U+0130), `ß`/`ẞ`, a final sigma, ligatures, line breaks, overlaps.
const FRAGMENTS: [&str; 23] = [
    "fix",
    // A needle's first letter repeated before it: the scan must retry one byte on.
    "fFfiX",
    "FIX",
    "Fix typo",
    "\u{fb01}x",
    "prefix",
    "\u{212A}elvin",
    "kelvin",
    "\u{130}stanbul",
    "istanbul",
    "stra\u{df}e",
    "STRASSE",
    "\u{1e9e}",
    "\u{3a3}\u{391}\u{3a3}",
    "\u{3c3}\u{3b1}\u{3c2}",
    "\u{c6}var",
    "\u{e6}var",
    "typo",
    "\n\nbody fix line",
    "\n",
    "-fix",
    "deadbeef12",
    "\u{1c4}z",
];

/// Words searched; `#n` is replaced by the first `n` hex digits of a commit's id.
const WORDS: [&str; 26] = [
    "fix",
    "FIX",
    "kelvin",
    "\u{212A}",
    "k",
    "istanbul",
    "i\u{307}stanbul",
    "\u{130}",
    "stra\u{df}e",
    "strasse",
    "\u{1e9e}",
    "\u{3c3}\u{3b1}\u{3c2}",
    "\u{3b1}\u{3c2}",
    "\u{e6}var",
    "\u{c6}VAR",
    "typo",
    "fix typo",
    "body",
    "-fix",
    "deadbeef12",
    "#7",
    "#8",
    "#40",
    "x",
    "\u{1c6}",
    "a u",
];

const PEOPLE: [(&str, &str); 3] = [
    ("\u{c6}var Arnfj\u{f6}r\u{f0}", "aevar@e"),
    ("Plain Fix", "p@e"),
    ("\u{212A}ELVIN", "K@e"),
];

#[derive(Clone, Copy, Debug)]
enum Kind {
    Text,
    Author,
    Committer,
}

#[derive(Clone, Debug)]
struct Term {
    negated: bool,
    kind: Kind,
    word: usize,
}

/// One commit as the reference sees it.
struct Facts {
    oid: String,
    message: String,
    author: String,
    committer: String,
}

type Groups = Vec<Vec<(bool, Kind, String)>>;

fn term() -> impl Strategy<Value = Term> {
    (
        prop::bool::weighted(0.2),
        prop_oneof![6 => Just(Kind::Text), 1 => Just(Kind::Author), 1 => Just(Kind::Committer)],
        0..WORDS.len(),
    )
        .prop_map(|(negated, kind, word)| Term {
            negated,
            kind,
            word,
        })
}

/// The word `term` searches for in a history whose commits are `facts`.
fn word_of(term: &Term, facts: &[Facts], pick: usize) -> String {
    let word = WORDS[term.word];
    match word.strip_prefix('#') {
        Some(len) => {
            let len: usize = len.parse().unwrap();
            facts[pick % facts.len()].oid[..len].to_owned()
        }
        None => word.to_owned(),
    }
}

/// The module docs' definition of a match.
fn reference_matches(groups: &Groups, facts: &Facts) -> bool {
    if groups.is_empty() {
        return true;
    }
    groups.iter().any(|group| {
        group.iter().all(|(negated, kind, word)| {
            let lower = word.to_lowercase();
            let matched = match kind {
                Kind::Text => {
                    facts.message.to_lowercase().contains(&lower)
                        || ((7..=40).contains(&lower.len())
                            && lower.bytes().all(|byte| byte.is_ascii_hexdigit())
                            && facts.oid.starts_with(&lower))
                }
                Kind::Author => facts.author.to_lowercase().contains(&lower),
                Kind::Committer => facts.committer.to_lowercase().contains(&lower),
            };
            matched != *negated
        })
    })
}

fn render(groups: &Groups) -> String {
    groups
        .iter()
        .map(|group| {
            group
                .iter()
                .map(|(negated, kind, word)| {
                    let prefix = match kind {
                        Kind::Text => "",
                        Kind::Author => "author:",
                        Kind::Committer => "committer:",
                    };
                    let dash = if *negated { "-" } else { "" };
                    // Quote everything: `-fix`, `or` and spaces stay plain text.
                    format!("{dash}{prefix}\"{word}\"")
                })
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect::<Vec<_>>()
        .join(" or ")
}

/// Builds a history with a side branch merged every fifth commit from `messages`, the
/// numbers choosing author and committer from [`PEOPLE`]; the second commit carries an
/// `encoding` header and Latin-1 bytes when `latin1`. Returns the commits in topo order.
fn message_history(messages: &[(String, usize, usize)], latin1: bool) -> (TestRepo, Vec<Facts>) {
    let repo = TestRepo::new();
    let mut stream: Vec<u8> = Vec::new();
    let mut main_head: Option<usize> = None;
    let mut side_head: Option<usize> = None;
    for (index, (message, author, committer)) in messages.iter().enumerate() {
        let mark = index + 1;
        let time = 1_600_000_000 + 60 * i64::try_from(mark).unwrap();
        let (an, ae) = PEOPLE[*author];
        let (cn, ce) = PEOPLE[*committer];
        let on_side = index % 5 == 3 && main_head.is_some();
        let branch = if on_side { "side" } else { "main" };
        let mut head = format!(
            "commit refs/heads/{branch}\nmark :{mark}\nauthor {an} <{ae}> {time} +0000\ncommitter {cn} <{ce}> {time} +0000\n"
        );
        let mut body = message.clone().into_bytes();
        if latin1 && index == 1 {
            head.push_str("encoding iso-8859-1\n");
            body.extend_from_slice(b" \xc6var fix \xe6");
        }
        stream.extend_from_slice(head.as_bytes());
        stream.extend_from_slice(format!("data {}\n", body.len()).as_bytes());
        stream.extend_from_slice(&body);
        stream.push(b'\n');
        if on_side {
            let from = main_head.unwrap_or_default();
            stream.extend_from_slice(format!("from :{from}\n").as_bytes());
            side_head = Some(mark);
        } else {
            if let Some(from) = main_head {
                stream.extend_from_slice(format!("from :{from}\n").as_bytes());
            }
            if let Some(side) = side_head.take() {
                stream.extend_from_slice(format!("merge :{side}\n").as_bytes());
            }
            main_head = Some(mark);
        }
        let contents = format!("{index}\n");
        stream.extend_from_slice(
            format!(
                "M 100644 inline {branch}.txt\ndata {}\n{contents}\n",
                contents.len()
            )
            .as_bytes(),
        );
        stream.extend_from_slice(
            format!("M 100644 inline f\ndata {}\n{contents}\n", contents.len()).as_bytes(),
        );
    }
    repo.git_with_stdin(&["fast-import", "--quiet"], &stream);
    repo.git(&["reset", "-q", "--hard", "main"]);
    let oids: Vec<String> = repo
        .git(&["rev-list", "--topo-order", "HEAD"])
        .lines()
        .map(str::to_owned)
        .collect();
    let facts = oids
        .into_iter()
        .map(|oid| {
            let raw = repo.git_output(&["cat-file", "commit", &oid]).stdout;
            let split = raw
                .windows(2)
                .position(|pair| pair == b"\n\n")
                .map_or(raw.len(), |at| at + 2);
            let message = String::from_utf8_lossy(&raw[split..]).into_owned();
            // The people as the object spells them (no .mailmap here): `git log --format`
            // would re-encode them by the `encoding` header.
            let header = String::from_utf8_lossy(&raw[..split]).into_owned();
            let person = |key: &str| {
                let line = header
                    .lines()
                    .find_map(|line| line.strip_prefix(key))
                    .unwrap();
                line[..=line.rfind('>').unwrap()].to_owned()
            };
            let author = person("author ");
            let committer = person("committer ");
            Facts {
                oid,
                message,
                author,
                committer,
            }
        })
        .collect();
    (repo, facts)
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: audit_cases(32),
        ..ProptestConfig::default()
    })]

    /// Words, people and hex words: the search (graphless, with a graph: the prefilter on
    /// both) finds exactly what the definition finds, in history order.
    #[test]
    fn word_search_with_the_prefilter_equals_the_definition(
        messages in prop::collection::vec(
            (prop::collection::vec(0..FRAGMENTS.len(), 1..4), 0..PEOPLE.len(), 0..PEOPLE.len()),
            3..10,
        ),
        groups in prop::collection::vec(prop::collection::vec(term(), 1..3), 1..3),
        pick in 0_usize..100,
        latin1 in prop::bool::weighted(0.3),
    ) {
        let messages: Vec<(String, usize, usize)> = messages
            .into_iter()
            .map(|(parts, author, committer)| {
                let text = parts.iter().map(|&part| FRAGMENTS[part]).collect::<Vec<_>>().join(" ");
                (text, author, committer)
            })
            .collect();
        let (repo, facts) = message_history(&messages, latin1);
        let groups: Groups = groups
            .iter()
            .map(|group| {
                group
                    .iter()
                    .map(|term| (term.negated, term.kind, word_of(term, &facts, pick)))
                    .collect()
            })
            .collect();
        let query = render(&groups);
        let expected: Vec<String> = facts
            .iter()
            .filter(|facts| reference_matches(&groups, facts))
            .map(|facts| facts.oid.clone())
            .collect();
        let (rows, _) = engine(&open(&repo), &query, &LogScope::Head).unwrap();
        prop_assert_eq!(&ids(&rows), &expected, "graphless: {}", query);
        repo.git(&["commit-graph", "write", "--reachable", "--changed-paths"]);
        let (rows, _) = engine(&open(&repo), &query, &LogScope::Head).unwrap();
        prop_assert_eq!(&ids(&rows), &expected, "graph: {}", query);
        // And through the Bloom `path:` walk (`f` changes in every commit), which has its own
        // copy of the prefilter. Only for a single group: `path:` can't be combined with or.
        if groups.len() == 1 {
            let (rows, _) = engine(&open(&repo), &format!("path:f {query}"), &LogScope::Head).unwrap();
            prop_assert_eq!(ids(&rows), expected, "path:f {}", query);
        }
    }
}

/// A fixed set of cases, against the definition, and against `git log -i -F --grep`
/// for the ASCII ones.
#[test]
fn prefilter_cases_match_the_definition_and_git() {
    let messages: Vec<(String, usize, usize)> = vec![
        ("Fix the parser".into(), 0, 1),
        ("\u{212A}elvin scale".into(), 1, 1),
        ("\u{130}stanbul trip".into(), 2, 0),
        ("Gro\u{df}e \u{1e9e} STRASSE".into(), 1, 2),
        ("\u{3a3}\u{391}\u{3a3} final".into(), 0, 0),
        ("subject only\n\nbody has FIX and typo".into(), 1, 1),
        ("nothing here".into(), 1, 0),
        ("prefix-fix".into(), 1, 1),
    ];
    let (repo, facts) = message_history(&messages, true);
    let opened = open(&repo);
    repo.git(&["commit-graph", "write", "--reachable", "--changed-paths"]);
    let graphed = open(&repo);
    let sha7 = facts[2].oid[..7].to_uppercase();
    let sha40 = facts[3].oid.clone();
    let one = |kind: Kind, word: &str| -> Groups { vec![vec![(false, kind, word.to_owned())]] };
    let cases: Vec<(String, Groups)> = vec![
        ("fix".into(), one(Kind::Text, "fix")),
        ("FIX".into(), one(Kind::Text, "FIX")),
        ("\u{e6}var".into(), one(Kind::Text, "\u{e6}var")),
        ("\u{c6}VAR".into(), one(Kind::Text, "\u{c6}VAR")),
        (sha7.clone(), one(Kind::Text, &sha7)),
        (sha40.clone(), one(Kind::Text, &sha40)),
        ("-fix".into(), vec![vec![(true, Kind::Text, "fix".into())]]),
        (
            "fix or typo".into(),
            vec![
                vec![(false, Kind::Text, "fix".into())],
                vec![(false, Kind::Text, "typo".into())],
            ],
        ),
        ("author:\u{e6}var".into(), one(Kind::Author, "\u{e6}var")),
        ("author:kelvin".into(), one(Kind::Author, "kelvin")),
        ("committer:fix".into(), one(Kind::Committer, "fix")),
        ("kelvin".into(), one(Kind::Text, "kelvin")),
        ("\u{212A}ELVIN".into(), one(Kind::Text, "\u{212A}ELVIN")),
        ("istanbul".into(), one(Kind::Text, "istanbul")),
        ("i\u{307}stanbul".into(), one(Kind::Text, "i\u{307}stanbul")),
        ("stra\u{df}e".into(), one(Kind::Text, "stra\u{df}e")),
        ("strasse".into(), one(Kind::Text, "strasse")),
        (
            "\u{3c3}\u{3b1}\u{3c2}".into(),
            one(Kind::Text, "\u{3c3}\u{3b1}\u{3c2}"),
        ),
        ("\"fix and\"".into(), one(Kind::Text, "fix and")),
        ("body".into(), one(Kind::Text, "body")),
    ];
    for (query, groups) in &cases {
        let expected: Vec<String> = facts
            .iter()
            .filter(|facts| reference_matches(groups, facts))
            .map(|facts| facts.oid.clone())
            .collect();
        for (name, repository) in [("graphless", &opened), ("graph", &graphed)] {
            let (rows, _) = engine(repository, query, &LogScope::Head).unwrap();
            assert_eq!(ids(&rows), expected, "{name}: {query}");
        }
    }
    // The ASCII ones against git itself.
    for word in ["fix", "FIX", "typo", "parser", "body has"] {
        let expected: Vec<String> = repo
            .git(&[
                "log",
                "--topo-order",
                "--format=%H",
                "-i",
                "-F",
                &format!("--grep={word}"),
                "HEAD",
            ])
            .lines()
            .map(str::to_owned)
            .collect();
        let (rows, _) = engine(&graphed, &format!("\"{word}\""), &LogScope::Head).unwrap();
        assert_eq!(ids(&rows), expected, "git --grep {word}");
    }
    assert_eq!(
        ids(&engine(&graphed, "fix", &LogScope::Head).unwrap().0).len(),
        4,
        "fix: subject, the Latin-1 commit, a body and prefix-fix"
    );
}

/// Days from 1970-01-01 to a day, times a day's seconds: the test's own bounds.
fn day(year: i32, month: u32, day: u32) -> i64 {
    let year = i64::from(year) - i64::from(month <= 2);
    let era = year.div_euclid(400);
    let yoe = year.rem_euclid(400);
    let month = i64::from(month);
    let doy = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + i64::from(day) - 1;
    (era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468) * 86_400
}

/// Committer times as `before:`/`after:` read them, around every edge of the graph's 34-bit
/// date: before 1970, zero, past 2^33 and past 2^34 seconds, and above the graph; `sha:` of
/// every length and letter case.
#[test]
fn date_and_sha_terms_match_the_committer_time_in_the_object() {
    type Keep = Box<dyn Fn(i64) -> bool>;
    // (author time, committer time): the query reads the committer's.
    let times: [(i64, i64); 10] = [
        (1_600_000_000, -864_000),
        (1_600_000_000, 0),
        (0, 1_600_000_000),
        (1_600_000_000, 1_700_000_000),
        (1_600_000_000, (1_i64 << 33) + 5),
        (1_600_000_000, (1_i64 << 34) + 1_000),
        (1_600_000_000, 1_700_086_400),
        (1_600_000_000, -(1_i64 << 34) + 1_700_000_000),
        (1_600_000_000, 1_699_999_999),
        (1_600_000_000, 1_700_000_001),
    ];
    let repo = TestRepo::new();
    let mut stream = String::new();
    for (index, (author, committer)) in times.iter().enumerate() {
        let mark = index + 1;
        let message = format!("commit {mark}");
        writeln!(
            stream,
            "commit refs/heads/main\nmark :{mark}\nauthor A <a@e> {author} +0000\ncommitter C <c@e> {committer} +0000\ndata {}\n{message}",
            message.len()
        )
        .unwrap();
        if index > 0 {
            writeln!(stream, "from :{index}").unwrap();
        }
        writeln!(stream, "M 100644 inline f\ndata 2\n{}\n", index % 10).unwrap();
    }
    repo.git_with_stdin(&["fast-import", "--quiet"], stream.as_bytes());
    repo.git(&["reset", "-q", "--hard", "main"]);
    let oids: Vec<String> = repo
        .git(&["rev-list", "--topo-order", "HEAD"])
        .lines()
        .map(str::to_owned)
        .collect();
    let committed: HashMap<String, i64> = oids
        .iter()
        .map(|oid| {
            let raw = repo.git(&["cat-file", "commit", oid]);
            let line = raw
                .lines()
                .find(|line| line.starts_with("committer "))
                .unwrap();
            let time: i64 = line.rsplit(' ').nth(1).unwrap().parse().unwrap();
            (oid.clone(), time)
        })
        .collect();
    let queries: Vec<(&str, Keep)> = vec![
        ("after:1970-01-01", Box::new(|t| t >= 0)),
        ("before:1970-01-01", Box::new(|t| t < 0)),
        ("after:2023-11-14", Box::new(|t| t >= day(2023, 11, 14))),
        ("before:2023-11-15", Box::new(|t| t < day(2023, 11, 15))),
        (
            "after:2023-11-14 before:2023-11-15",
            Box::new(|t| t >= day(2023, 11, 14) && t < day(2023, 11, 15)),
        ),
        ("-after:2000-01-01", Box::new(|t| t < day(2000, 1, 1))),
        ("after:2200-01-01", Box::new(|t| t >= day(2200, 1, 1))),
        (
            "before:2000-01-01 or after:2100-01-01",
            Box::new(|t| t < day(2000, 1, 1) || t >= day(2100, 1, 1)),
        ),
    ];
    let check = |repository: &Repository, label: &str| {
        for (query, keep) in &queries {
            let expected: Vec<String> = oids
                .iter()
                .filter(|oid| keep(committed[*oid]))
                .cloned()
                .collect();
            let (rows, _) = engine(repository, query, &LogScope::Head).unwrap();
            assert_eq!(ids(&rows), expected, "{label}: {query}");
            if !query.contains(" or ") {
                let (rows, _) =
                    engine(repository, &format!("path:f {query}"), &LogScope::Head).unwrap();
                assert_eq!(ids(&rows), expected, "{label}: path:f {query}");
            }
        }
        for oid in &oids {
            for len in [1, 2, 3, 7, 8, 39, 40] {
                let prefix = &oid[..len];
                let expected: Vec<String> = oids
                    .iter()
                    .filter(|other| other.starts_with(prefix))
                    .cloned()
                    .collect();
                let rest: Vec<String> = oids
                    .iter()
                    .filter(|other| !other.starts_with(prefix))
                    .cloned()
                    .collect();
                for typed in [prefix.to_owned(), prefix.to_uppercase()] {
                    let (rows, _) =
                        engine(repository, &format!("sha:{typed}"), &LogScope::Head).unwrap();
                    assert_eq!(ids(&rows), expected, "{label}: sha:{typed}");
                    let (rows, _) =
                        engine(repository, &format!("-sha:{typed}"), &LogScope::Head).unwrap();
                    assert_eq!(ids(&rows), rest, "{label}: -sha:{typed}");
                }
            }
        }
    };
    check(&open(&repo), "graphless");
    // A graph of the five oldest commits only: the rest is above it.
    let early: Vec<&str> = oids.iter().rev().take(5).map(String::as_str).collect();
    repo.git_with_stdin(
        &[
            "commit-graph",
            "write",
            "--stdin-commits",
            "--changed-paths",
        ],
        early.join("\n").as_bytes(),
    );
    check(&open(&repo), "stale graph");
    repo.git(&["commit-graph", "write", "--reachable", "--changed-paths"]);
    check(&open(&repo), "graph");
    // git itself (no graph) agrees for the non-negative times it reads as we do.
    for (bound, flag) in [
        ("after:2023-11-14", "--since-as-filter=@1699920000"),
        ("before:2023-11-15", "--until=@1700006399"),
    ] {
        let from_git: HashSet<String> = repo
            .git(&[
                "-c",
                "core.commitGraph=false",
                "log",
                "--topo-order",
                "--format=%H",
                flag,
                "HEAD",
            ])
            .lines()
            .map(str::to_owned)
            .filter(|oid| committed[oid] >= 0)
            .collect();
        let (rows, _) = engine(&open(&repo), bound, &LogScope::Head).unwrap();
        let ours: HashSet<String> = ids(&rows)
            .into_iter()
            .filter(|oid| committed[oid] >= 0)
            .collect();
        assert_eq!(ours, from_git, "git agrees on {bound}");
    }
}

// ---------------------------------------------------------------------------------------
// Decorations, limits and interrupts.

/// The `search_commits` shortcut decorates matches as `log_refs` does, for every kind of
/// ref: current branch, other branches, remote branches, lightweight, annotated and nested
/// tags, packed and loose refs, a branch pointing at a tag object, a detached HEAD.
#[test]
fn head_shortcut_decorations_equal_log_refs() {
    let repo = TestRepo::new();
    let mut stream = String::new();
    for mark in 1..=6 {
        let message = format!("c{mark}");
        let time = 1_600_000_000 + mark;
        writeln!(
            stream,
            "commit refs/heads/main\nmark :{mark}\nauthor A <a@e> {time} +0000\ncommitter A <a@e> {time} +0000\ndata {}\n{message}",
            message.len()
        )
        .unwrap();
        if mark > 1 {
            writeln!(stream, "from :{}", mark - 1).unwrap();
        }
        writeln!(stream, "M 100644 inline p\ndata 2\n{mark}\n").unwrap();
    }
    repo.git_with_stdin(&["fast-import", "--quiet"], stream.as_bytes());
    repo.git(&["reset", "-q", "--hard", "main"]);
    repo.git(&["branch", "feature", "HEAD~1"]);
    repo.git(&["update-ref", "refs/remotes/origin/main", "HEAD~2"]);
    repo.git(&["tag", "light", "HEAD~3"]);
    repo.git(&["tag", "-a", "-m", "annotated", "annotated", "HEAD~3"]);
    repo.git(&["tag", "-a", "-m", "nested", "nested", "annotated"]);
    repo.git(&["pack-refs", "--all"]);
    repo.git(&["tag", "-a", "-m", "loose", "loose", "HEAD~4"]);
    let tag_object = repo.rev_parse("annotated");
    // git refuses to point a branch at a tag object; a hand-written ref file does it.
    std::fs::write(
        repo.path().join(".git/refs/heads/at-tag"),
        format!("{tag_object}\n"),
    )
    .unwrap();
    std::fs::create_dir_all(repo.path().join(".git/refs/remotes/origin")).unwrap();
    std::fs::write(
        repo.path().join(".git/refs/remotes/origin/at-tag"),
        format!("{tag_object}\n"),
    )
    .unwrap();
    repo.git(&["commit-graph", "write", "--reachable", "--changed-paths"]);
    let check = |label: &str| {
        let opened = open(&repo);
        let (with_refs, _) = engine(&opened, "path:p", &LogScope::Head).unwrap();
        let fast = engine_head(&opened, "path:p");
        let page = opened
            .log(
                &LogQuery {
                    scope: LogScope::Head,
                    offset: 0,
                    limit: 100,
                },
                &Interrupt::new(),
            )
            .unwrap();
        assert_eq!(
            with_refs, page.commits,
            "{label}: search rows are History's rows"
        );
        assert_eq!(
            fast, with_refs,
            "{label}: the shortcut decorates as log_refs"
        );
    };
    check("on main");
    repo.git(&["checkout", "-q", "--detach", "HEAD~1"]);
    check("detached");
}

/// A sink that stops early ends the search as `Stopped`; an interrupt set before the search
/// cancels it, on the Bloom walk, the graph walk and the graphless one.
#[test]
fn stopping_and_interrupting_every_search_path() {
    let steps: Vec<Step> = (0..40)
        .map(|n| Step::Commit {
            branch: n % 2,
            root: false,
            changes: vec![(n % 3, Change::Edit)],
        })
        .collect();
    let history = build(&steps, false, &[0]);
    let repo = &history.repo;
    let run = |repository: &Repository, query: &str, stop: bool, interrupt: &Interrupt| {
        let query = CommitQuery::parse(query).unwrap();
        let mut batches = 0;
        let result = repository.search_commits_with(
            &query,
            &LogScope::All,
            repository.log_refs().unwrap(),
            dates(),
            |batch| {
                batches += usize::from(!batch.matches.is_empty());
                if stop && !batch.matches.is_empty() {
                    ControlFlow::Break(())
                } else {
                    ControlFlow::Continue(())
                }
            },
            interrupt,
        );
        (result, batches)
    };
    let mut ends = Vec::new();
    for label in ["graphless", "graph"] {
        if label == "graph" {
            write_graph(&history, GraphMode::Full);
        }
        let repository = &open(repo);
        ends.push(
            run(repository, "commit", false, &Interrupt::new())
                .0
                .unwrap(),
        );
        for query in ["commit", "path:a.txt", "path:a.txt commit"] {
            let (result, batches) = run(repository, query, true, &Interrupt::new());
            assert_eq!(result.unwrap(), SearchEnd::Stopped, "{label} {query}");
            assert_eq!(batches, 1, "{label} {query}");
            let interrupt = Interrupt::new();
            interrupt.interrupt();
            let (result, _) = run(repository, query, false, &interrupt);
            assert!(
                matches!(result, Err(GitError::Cancelled { .. })),
                "{label} {query}: {result:?}"
            );
        }
    }
    assert_eq!(ends[0], ends[1], "scanned counts the same walk");
    assert_eq!(
        ends[0],
        SearchEnd::Done {
            scanned: history.commits.len()
        }
    );
}

// ---------------------------------------------------------------------------------------
// Timing on a real history.

/// `search_commits` with `path:<the largest .ts file>` over the whole history of the clone
/// `LYCORIS_BENCH_REPO` names (read only), median of 5, beside `git log --topo-order --
/// <path>`; also checks the answer equals git's.
#[test]
#[ignore = "needs LYCORIS_BENCH_REPO; timing"]
#[expect(
    clippy::disallowed_methods,
    reason = "the repository to measure is the caller's choice"
)]
fn t3_path_search_timing_beside_git() {
    let Some(source) = std::env::var_os("LYCORIS_BENCH_REPO").map(std::path::PathBuf::from) else {
        eprintln!("LYCORIS_BENCH_REPO is not set");
        return;
    };
    let git = |args: &[&str]| -> std::process::Output {
        std::process::Command::new("git")
            .arg("-C")
            .arg(&source)
            .args(args)
            .env("GIT_OPTIONAL_LOCKS", "0")
            .output()
            .unwrap()
    };
    let listing = String::from_utf8(git(&["ls-tree", "-r", "-l", "HEAD"]).stdout).unwrap();
    let path = listing
        .lines()
        .filter_map(|line| {
            let (meta, path) = line.split_once('\t')?;
            let size: u64 = meta.split_whitespace().nth(3)?.parse().ok()?;
            let typescript = std::path::Path::new(path)
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("ts"));
            typescript.then(|| (size, path.to_owned()))
        })
        .max()
        .unwrap()
        .1;
    let repository = Repository::discover(&source).unwrap();
    let query = CommitQuery::parse(&format!("path:\"{path}\"")).unwrap();
    let median = |mut samples: Vec<f64>| {
        samples.sort_by(f64::total_cmp);
        samples[samples.len() / 2]
    };
    let mut ours = Vec::new();
    let mut found = Vec::new();
    for _ in 0..5 {
        found.clear();
        let start = std::time::Instant::now();
        repository
            .search_commits(
                &query,
                &LogScope::Head,
                |batch| {
                    found.extend(batch.matches.iter().map(|row| row.oid.to_string()));
                    ControlFlow::Continue(())
                },
                &Interrupt::new(),
            )
            .unwrap();
        ours.push(start.elapsed().as_secs_f64() * 1e3);
    }
    let mut theirs = Vec::new();
    let mut expected = Vec::new();
    for _ in 0..5 {
        let start = std::time::Instant::now();
        let output = git(&[
            "--literal-pathspecs",
            "log",
            "--topo-order",
            "--format=%H",
            "HEAD",
            "--",
            &path,
        ]);
        theirs.push(start.elapsed().as_secs_f64() * 1e3);
        expected = String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect();
    }
    assert_eq!(found, expected, "the answer is git's");
    // Exactness on real merges: the top-level folders and the 25 most-changed files.
    let changed =
        String::from_utf8(git(&["log", "--format=", "--name-only", "-n", "3000", "HEAD"]).stdout)
            .unwrap();
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for name in changed.lines().filter(|name| !name.is_empty()) {
        *counts.entry(name).or_default() += 1;
    }
    let mut busiest: Vec<(usize, &str)> = counts.into_iter().map(|(name, n)| (n, name)).collect();
    busiest.sort_unstable_by(|a, b| b.cmp(a));
    let top = String::from_utf8(git(&["ls-tree", "--name-only", "HEAD"]).stdout).unwrap();
    let mut checked = 0;
    for path in top
        .lines()
        .map(str::to_owned)
        .chain(busiest.iter().take(25).map(|(_, name)| (*name).to_owned()))
    {
        let query = CommitQuery::parse(&format!("path:\"{path}\"")).unwrap();
        let mut ours = Vec::new();
        repository
            .search_commits(
                &query,
                &LogScope::Head,
                |batch| {
                    ours.extend(batch.matches.iter().map(|row| row.oid.to_string()));
                    ControlFlow::Continue(())
                },
                &Interrupt::new(),
            )
            .unwrap();
        let output = git(&[
            "--literal-pathspecs",
            "log",
            "--topo-order",
            "--format=%H",
            "HEAD",
            "--",
            &path,
        ]);
        let theirs: Vec<String> = String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect();
        assert_eq!(ours, theirs, "path:{path}");
        checked += 1;
    }
    eprintln!("{checked} more T3 paths equal git's answer, order included");
    eprintln!(
        "path:{path}: {} commits; search_commits median {:.1} ms (debug build), git log median {:.1} ms",
        found.len(),
        median(ours),
        median(theirs)
    );
}

// ---------------------------------------------------------------------------------------
// The Bloom `path:` walk orders its tips as git does. git reads a
// pre-1970 committer date parsed from a commit above the graph as an unsigned `2^64 - s`
// (`strtoumax`), so such a tip sorts before every later one.

/// Writes a commit object by hand (`--literally`: git refuses negative dates otherwise).
fn literal_commit(repo: &TestRepo, tree: &str, parent: &str, time: i64, msg: &str) -> String {
    let text = format!(
        "tree {tree}\nparent {parent}\nauthor A <a@e> {time} +0000\n\
         committer A <a@e> {time} +0000\n\n{msg}\n"
    );
    repo.git_with_stdin(
        &[
            "hash-object",
            "-t",
            "commit",
            "-w",
            "--literally",
            "--stdin",
        ],
        text.as_bytes(),
    )
    .trim()
    .to_owned()
}

/// A tree holding `files` (name, content).
fn tree_of(repo: &TestRepo, files: &[(&str, &str)]) -> String {
    let mut listing = String::new();
    for (name, content) in files {
        let blob = repo.git_with_stdin(&["hash-object", "-w", "--stdin"], content.as_bytes());
        writeln!(listing, "100644 blob {}\t{name}", blob.trim()).unwrap();
    }
    repo.git_with_stdin(&["mktree"], listing.as_bytes())
        .trim()
        .to_owned()
}

#[test]
fn path_search_orders_a_pre_1970_tip_above_the_graph_as_git_does() {
    let repo = TestRepo::new();
    let base_tree = tree_of(&repo, &[("g", "base\n")]);
    let base = repo
        .git_with_stdin(
            &["hash-object", "-t", "commit", "-w", "--stdin"],
            format!(
                "tree {base_tree}\nauthor A <a@e> 1600000000 +0000\n\
                 committer A <a@e> 1600000000 +0000\n\nbase\n"
            )
            .as_bytes(),
        )
        .trim()
        .to_owned();
    let a = literal_commit(
        &repo,
        &tree_of(&repo, &[("f", "a\n"), ("g", "base\n")]),
        &base,
        1_600_000_100,
        "A",
    );
    repo.git(&["update-ref", "refs/heads/main", &a]);
    repo.git(&["symbolic-ref", "HEAD", "refs/heads/main"]);
    repo.git(&["commit-graph", "write", "--reachable", "--changed-paths"]);
    let b = literal_commit(
        &repo,
        &tree_of(&repo, &[("f", "b\n"), ("g", "base\n")]),
        &base,
        -864_000,
        "B",
    );
    repo.git(&["update-ref", "refs/heads/b", &b]);

    let repository = open(&repo);
    for scope in [LogScope::LocalBranches, LogScope::All] {
        let want = git_topo(&repo, &scope, Some("f"));
        assert_eq!(want, [b.clone(), a.clone()], "git's own order");
        let (rows, _) = engine(&repository, "path:f", &scope).unwrap();
        assert_eq!(ids(&rows), want, "{scope:?}");
    }
}
