//! Independent oracle checks of the commit-graph walks, with git as the oracle.
//!
//! `merge_base`, `merge_bases`, `compare_ids` (in-process hybrid commit-graph walk) and
//! `contains` / `any_on_remote` against `git merge-base [--all]`, `git rev-list --topo-order`
//! and `git for-each-ref --contains`, on random DAGs with heavy timestamp ties and clock skew,
//! under every commit-graph shape git can leave behind (none, v1, v2, stale, split chains of
//! mixed versions, truncated files, replace refs).

use std::fmt::Write as _;

use lycoris_git::{Interrupt, Oid, Repository};
use lycoris_testkit::TestRepo;
use proptest::prelude::*;

use crate::support::open;

/// One generated commit: parents are earlier indices, `time` is the committer timestamp.
#[derive(Clone, Debug)]
struct Node {
    parents: Vec<usize>,
    time: i64,
}

/// The commit-graph a generated repository is left with.
#[derive(Clone, Copy, Debug)]
enum GraphMode {
    /// No commit-graph at all (gix fallback).
    Missing,
    /// One v2 file covering commits `0..cut` (the rest are newer than the graph).
    V2(usize),
    /// One v1 file covering commits `0..cut`.
    V1(usize),
    /// A split chain: a v1 layer over `0..low`, then a v2 layer up to `high`.
    SplitV1ThenV2(usize, usize),
    /// A split chain: a v2 layer over `0..low`, then a v1 layer up to `high`.
    SplitV2ThenV1(usize, usize),
}

/// Writes `nodes` with `git fast-import`, one branch `n<i>` per commit; returns the ids.
fn build(nodes: &[Node]) -> (TestRepo, Vec<String>) {
    let repo = TestRepo::new();
    let mut stream = String::new();
    for (i, node) in nodes.iter().enumerate() {
        writeln!(stream, "commit refs/heads/n{i}\nmark :{}", i + 1).unwrap();
        writeln!(stream, "committer A <a@e> {} +0000", node.time).unwrap();
        let msg = format!("c{i}");
        writeln!(stream, "data {}\n{msg}", msg.len()).unwrap();
        for (k, parent) in node.parents.iter().enumerate() {
            let keyword = if k == 0 { "from" } else { "merge" };
            writeln!(stream, "{keyword} :{}", parent + 1).unwrap();
        }
        writeln!(stream).unwrap();
    }
    repo.git_with_stdin(&["fast-import", "--quiet"], stream.as_bytes());
    let oids = (0..nodes.len())
        .map(|i| repo.rev_parse(&format!("refs/heads/n{i}")))
        .collect();
    (repo, oids)
}

/// `git commit-graph write --stdin-commits` of `oids[..cut]` with generation `version`,
/// as a new split layer when `split`.
fn write_layer(repo: &TestRepo, oids: &[String], cut: usize, version: u8, split: bool) {
    let cut = cut.min(oids.len());
    if cut == 0 {
        return;
    }
    let mut covered = String::new();
    for oid in &oids[..cut] {
        writeln!(covered, "{oid}").unwrap();
    }
    let version = format!("commitGraph.generationVersion={version}");
    let mut args = vec!["-c", &version, "commit-graph", "write", "--stdin-commits"];
    if split {
        args.push("--split=no-merge");
    }
    repo.git_with_stdin(&args, covered.as_bytes());
}

fn write_graph(repo: &TestRepo, oids: &[String], mode: GraphMode) {
    match mode {
        GraphMode::Missing => {}
        GraphMode::V2(cut) => write_layer(repo, oids, cut, 2, false),
        GraphMode::V1(cut) => write_layer(repo, oids, cut, 1, false),
        GraphMode::SplitV1ThenV2(low, high) => {
            write_layer(repo, oids, low, 1, true);
            write_layer(repo, oids, high.max(low), 2, true);
        }
        GraphMode::SplitV2ThenV1(low, high) => {
            write_layer(repo, oids, low, 2, true);
            write_layer(repo, oids, high.max(low), 1, true);
        }
    }
}

fn lines(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

fn texts(oids: &[Oid]) -> Vec<String> {
    oids.iter().map(ToString::to_string).collect()
}

/// `git merge-base --all a b` (empty when unrelated).
fn git_merge_bases(repo: &TestRepo, a: &str, b: &str) -> Vec<String> {
    let output = repo.git_output(&["merge-base", "--all", a, b]);
    if output.status.success() {
        lines(&String::from_utf8_lossy(&output.stdout))
    } else {
        Vec::new()
    }
}

/// Whether the installed git orders merge bases of one date as `merge_bases` does. git 2.56
/// changed how its walk finds them (by generation, then date, whatever the commit-graph holds,
/// each commit queued once); the versions before it give the same bases in another order,
/// which is all that git promises.
fn git_orders_ties_alike() -> bool {
    static ALIKE: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
        let version = TestRepo::new().git(&["version"]);
        let mut numbers = version
            .trim_start_matches(|c: char| !c.is_ascii_digit())
            .split('.')
            .map(|number| number.trim().parse::<u32>().unwrap());
        (numbers.next().unwrap(), numbers.next().unwrap()) >= (2, 56)
    });
    *ALIKE
}

/// Whether `base` is git's `merge-base`, given all of git's bases.
fn is_git_base(base: Option<&String>, git_bases: &[String]) -> bool {
    if git_orders_ties_alike() {
        base == git_bases.first()
    } else {
        base.map_or(git_bases.is_empty(), |base| git_bases.contains(base))
    }
}

/// Every in-process answer for the pair `(a, b)` against git's: `merge_bases` (the set, and the
/// order where git's versions agree on it), `merge_base`, and both sides plus the merge base of
/// `compare_ids`.
fn check_pair(repo: &TestRepo, opened: &Repository, a: &str, b: &str) -> Result<(), String> {
    let (a_oid, b_oid): (Oid, Oid) = (a.parse().unwrap(), b.parse().unwrap());
    let mut git_bases = git_merge_bases(repo, a, b);
    let mut bases = texts(
        &opened
            .merge_bases(a_oid, b_oid)
            .map_err(|e| e.to_string())?,
    );
    if !git_orders_ties_alike() {
        bases.sort();
        git_bases.sort();
    }
    if bases != git_bases {
        return Err(format!(
            "merge-base --all {a} {b}: got {bases:?}, git {git_bases:?}"
        ));
    }
    let base = opened
        .merge_base(a_oid, b_oid)
        .map_err(|e| e.to_string())?
        .map(|o| o.to_string());
    if !is_git_base(base.as_ref(), &git_bases) {
        return Err(format!(
            "merge-base {a} {b}: got {base:?}, git {git_bases:?}"
        ));
    }
    let compared = opened
        .compare_ids(a_oid, b_oid, &Interrupt::new())
        .map_err(|e| e.to_string())?;
    let git_ahead = lines(&repo.git(&["rev-list", "--topo-order", &format!("{b}..{a}")]));
    let git_behind = lines(&repo.git(&["rev-list", "--topo-order", &format!("{a}..{b}")]));
    // Each side keeps git's first `COMPARE_LIMIT` ids and counts the rest.
    let sides = [
        (&compared.ahead, git_ahead, format!("{b}..{a}")),
        (&compared.behind, git_behind, format!("{a}..{b}")),
    ];
    for (side, mut git_side, range) in sides {
        let total = git_side.len();
        git_side.truncate(lycoris_git::COMPARE_LIMIT);
        let got = texts(&side.oids);
        if got != git_side || side.total() != total {
            return Err(format!(
                "rev-list {range}: got {got:?} (+{}), git {git_side:?} (of {total})",
                side.more
            ));
        }
    }
    let compared_base = compared.merge_base.map(|o| o.to_string());
    if !is_git_base(compared_base.as_ref(), &git_bases) {
        return Err(format!(
            "compare merge base {a} {b}: got {compared_base:?}, git {git_bases:?}"
        ));
    }
    Ok(())
}

/// A random DAG: parents drawn from earlier commits (0–3 of them, so octopus merges and
/// extra roots happen), committer times from a five-second window so ties are the rule and
/// children are often older than their parents.
fn dag() -> impl Strategy<Value = Vec<Node>> {
    (3usize..14).prop_flat_map(|n| {
        let nodes: Vec<BoxedStrategy<Node>> = (0..n)
            .map(|i| {
                let parents = if i == 0 {
                    Just(Vec::new()).boxed()
                } else {
                    prop_oneof![
                        1 => Just(Vec::new()),
                        5 => (0..i).prop_map(|p| vec![p]),
                        5 => proptest::collection::vec(0..i, 2..=3).prop_map(|mut ps| {
                            let mut seen = Vec::new();
                            ps.retain(|p| {
                                let fresh = !seen.contains(p);
                                seen.push(*p);
                                fresh
                            });
                            ps
                        }),
                    ]
                    .boxed()
                };
                let time = prop_oneof![
                    3 => Just(1_700_000_000_i64),
                    2 => 1_699_999_998_i64..1_700_000_003_i64,
                ];
                (parents, time)
                    .prop_map(|(parents, time)| Node { parents, time })
                    .boxed()
            })
            .collect();
        nodes
    })
}

fn graph_mode(n: usize) -> impl Strategy<Value = GraphMode> {
    prop_oneof![
        Just(GraphMode::Missing),
        (0..=n).prop_map(GraphMode::V2),
        (0..=n).prop_map(GraphMode::V1),
        (1..=n, 1..=n).prop_map(|(a, b)| GraphMode::SplitV1ThenV2(a.min(b), a.max(b))),
        (1..=n, 1..=n).prop_map(|(a, b)| GraphMode::SplitV2ThenV1(a.min(b), a.max(b))),
    ]
}

/// Proptest cases per property: 32, or `PROPTEST_CASES` for a longer local hunt.
#[expect(
    clippy::disallowed_methods,
    reason = "`PROPTEST_CASES` is proptest's own knob for a longer run, read by its tests"
)]
fn cases() -> u32 {
    std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(32)
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: cases(),
        failure_persistence: None,
        max_shrink_iters: 256,
        ..ProptestConfig::default()
    })]

    /// The core oracle: for random DAGs with heavy timestamp ties and skew, under every
    /// commit-graph shape, `merge_bases` / `merge_base` / `compare_ids` equal git's answers,
    /// sets and order, for four random pairs.
    #[test]
    fn merge_bases_and_compare_match_git_on_tied_and_skewed_dags(
        (nodes, mode, pairs) in dag().prop_flat_map(|nodes| {
            let n = nodes.len();
            (Just(nodes), graph_mode(n), proptest::collection::vec((0..n, 0..n), 4))
        })
    ) {
        let (repo, oids) = build(&nodes);
        write_graph(&repo, &oids, mode);
        let opened = open(&repo);
        for (a, b) in pairs {
            if let Err(message) = check_pair(&repo, &opened, &oids[a], &oids[b]) {
                prop_assert!(false, "{mode:?} n{a} vs n{b}: {message}\nDAG: {nodes:?}");
            }
        }
    }
}

// ---------------------------------------------------------------------------------------
// Counterexamples the property above found in PERF's version, kept as fixed cases.

fn node(parents: &[usize], time: i64) -> Node {
    Node {
        parents: parents.to_vec(),
        time,
    }
}

/// gix's `merge_bases_many` (PERF's fallback without a commit-graph) answered
/// `[n0, n3]` here, n0 being an ancestor of n3: `merge_base` returned the redundant n0.
#[test]
fn without_a_graph_the_merge_base_is_never_an_ancestor_of_another_base() {
    let t = 1_700_000_000;
    let nodes = [
        node(&[], t),
        node(&[], t),
        node(&[0, 1], t + 1),
        node(&[0, 2], t),
        node(&[1, 3], t),
        node(&[0, 3], t + 2),
        node(&[0, 4], t + 2),
    ];
    let (repo, oids) = build(&nodes);
    let opened = open(&repo);
    assert_eq!(
        git_merge_bases(&repo, &oids[5], &oids[6]),
        vec![oids[3].clone()]
    );
    check_pair(&repo, &opened, &oids[5], &oids[6]).unwrap();
    check_pair(&repo, &opened, &oids[6], &oids[5]).unwrap();
}

/// Two root bases with equal dates: git finds them in the order its generation-then-date
/// queue walks them (commits newer than the graph first, by date). PERF's walk used its
/// own bottom-up keys for the newer commits and answered in the other order, for a v1 graph
/// and for a split chain whose lower layer is v1.
#[test]
fn equal_date_bases_come_in_gits_walk_order_with_v1_and_mixed_chains() {
    let t = 1_700_000_000;
    let nodes = [
        node(&[], t),
        node(&[], t),
        node(&[], t),
        node(&[], t),
        node(&[3, 1], t - 2),
        node(&[1], t + 2),
        node(&[2, 1], t),
        node(&[2], t - 2),
        node(&[4], t),
        node(&[8, 5, 7], t),
    ];
    for mode in [
        GraphMode::SplitV1ThenV2(1, 6),
        GraphMode::V1(6),
        GraphMode::V2(6),
        GraphMode::V1(10),
        GraphMode::Missing,
    ] {
        let (repo, oids) = build(&nodes);
        write_graph(&repo, &oids, mode);
        let opened = open(&repo);
        assert_eq!(git_merge_bases(&repo, &oids[6], &oids[9]).len(), 2);
        for (a, b) in [(6, 9), (9, 6)] {
            if let Err(message) = check_pair(&repo, &opened, &oids[a], &oids[b]) {
                panic!("{mode:?}: {message}");
            }
        }
    }
}

// ---------------------------------------------------------------------------------------
// Odd dates: pre-1970 (git stores them in CDAT as 34-bit two's complement and cannot parse
// them from the commit) and a root dated 0 (corrected commit date 0, which git reads as "no
// generation").

/// Writes a commit object by hand (`--literally`: git refuses negative dates otherwise).
fn raw_commit(repo: &TestRepo, tree: &str, parents: &[&str], time: i64, msg: &str) -> String {
    let mut text = format!("tree {tree}\n");
    for parent in parents {
        writeln!(text, "parent {parent}").unwrap();
    }
    write!(
        text,
        "author A <a@e> {time} +0000\ncommitter A <a@e> {time} +0000\n\n{msg}\n"
    )
    .unwrap();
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

/// Seven commits, three of them roots, with a branch each and dates on both sides of 1970.
fn pre_1970() -> (TestRepo, Vec<String>) {
    let repo = TestRepo::new();
    let tree = repo.git_with_stdin(&["mktree"], b"").trim().to_owned();
    let r0 = raw_commit(&repo, &tree, &[], -864_000, "r0");
    let r1 = raw_commit(&repo, &tree, &[], 0, "r1");
    let r2 = raw_commit(&repo, &tree, &[], -864_000, "r2");
    let a1 = raw_commit(&repo, &tree, &[&r0, &r1], -800_000, "a1");
    let b1 = raw_commit(&repo, &tree, &[&r1, &r0, &r2], -800_000, "b1");
    let a2 = raw_commit(&repo, &tree, &[&a1, &r2], -700_000, "a2");
    let b2 = raw_commit(&repo, &tree, &[&b1], 1_000, "b2");
    let all = [&r0, &r1, &r2, &a1, &b1, &a2, &b2];
    for (i, oid) in all.iter().enumerate() {
        repo.git(&["update-ref", &format!("refs/heads/n{i}"), oid]);
    }
    let oids: Vec<String> = all.iter().map(|s| (*s).clone()).collect();
    (repo, oids)
}

#[test]
fn pre_1970_and_zero_dates_match_git_with_and_without_the_graph() {
    let (repo, oids) = pre_1970();
    for mode in [
        GraphMode::Missing,
        GraphMode::V2(7),
        GraphMode::V2(3),
        GraphMode::V1(7),
        GraphMode::V1(4),
    ] {
        let _ = std::fs::remove_file(repo.path().join(".git/objects/info/commit-graph"));
        write_graph(&repo, &oids, mode);
        let opened = open(&repo);
        for a in 0..oids.len() {
            for b in 0..oids.len() {
                if let Err(message) = check_pair(&repo, &opened, &oids[a], &oids[b]) {
                    panic!("{mode:?} n{a} vs n{b}: {message}");
                }
            }
        }
    }
}

/// Before 2.54, git cut a corrected commit date off at 32 bits when a parent dated before 1970
/// raised it, so in such a commit-graph a child can order below its parents. Rewrites the
/// graph of [`pre_1970_and_zero_dates_match_git_with_and_without_the_graph`]'s commits to the
/// values git 2.43 stores: every offset 0, but for the root dated 0 and `child`.
fn as_older_git_wrote_it(graph: &mut [u8], root: &str, child: &str) {
    let number = |bytes: &[u8]| {
        bytes
            .iter()
            .fold(0_u64, |n, &byte| n << 8 | u64::from(byte))
    };
    let chunk = |graph: &[u8], id: &[u8]| {
        let entry = graph[8..]
            .chunks(12)
            .find(|entry| entry.starts_with(id))
            .unwrap();
        usize::try_from(number(&entry[4..12])).unwrap()
    };
    let (ids, offsets, large) = (
        chunk(graph, b"OIDL"),
        chunk(graph, b"GDA2"),
        chunk(graph, b"GDO2"),
    );
    for position in 0..7 {
        let mut id = String::new();
        for byte in &graph[ids + 20 * position..][..20] {
            write!(id, "{byte:02x}").unwrap();
        }
        let offset = if id == root {
            1_u32
        } else if id == child {
            1 << 31
        } else {
            0
        };
        graph[offsets + 4 * position..][..4].copy_from_slice(&offset.to_be_bytes());
    }
    graph[large..][..8].copy_from_slice(&4_294_166_297_u64.to_be_bytes());
}

/// The walks trusted that a child orders above its parents and stopped before they saw the
/// commit that does not: no merge base for a commit and its own ancestor, every commit of the
/// other side listed, and a branch missing from those that contain a commit. git from 2.56
/// answers such a graph wrongly too, so it is asked without it.
#[test]
fn a_graph_older_git_wrote_for_dates_before_1970_is_not_trusted() {
    let (repo, oids) = pre_1970();
    write_graph(&repo, &oids, GraphMode::V2(7));
    let path = repo.path().join(".git/objects/info/commit-graph");
    let mut graph = std::fs::read(&path).unwrap();
    as_older_git_wrote_it(&mut graph, &oids[1], &oids[6]);
    rewrite(&path, &graph);
    let opened = open(&repo);
    let objects = |args: &[&str]| {
        let mut all = vec!["-c", "core.commitGraph=false"];
        all.extend(args);
        let mut found = lines(&String::from_utf8_lossy(&repo.git_output(&all).stdout));
        found.sort();
        found
    };
    let sorted = |oids: &[Oid]| {
        let mut texts = texts(oids);
        texts.sort();
        texts
    };
    for a in &oids {
        let a_oid: Oid = a.parse().unwrap();
        for b in &oids {
            let b_oid: Oid = b.parse().unwrap();
            let bases = objects(&["merge-base", "--all", a, b]);
            assert_eq!(
                sorted(&opened.merge_bases(a_oid, b_oid).unwrap()),
                bases,
                "{a} {b}"
            );
            let compared = opened.compare_ids(a_oid, b_oid, &Interrupt::new()).unwrap();
            let base = compared.merge_base.map(|base| base.to_string());
            assert!(
                base.map_or(bases.is_empty(), |base| bases.contains(&base)),
                "{a} {b}"
            );
            for (side, range) in [
                (&compared.ahead, format!("{b}..{a}")),
                (&compared.behind, format!("{a}..{b}")),
            ] {
                assert_eq!(
                    sorted(&side.oids),
                    objects(&["rev-list", &range]),
                    "{range}"
                );
            }
        }
        let mut branches: Vec<String> = opened
            .contains(a_oid, &Interrupt::new())
            .unwrap()
            .branches
            .iter()
            .map(ToString::to_string)
            .collect();
        branches.sort();
        let format = "--format=%(refname:lstrip=2)";
        let expected = objects(&["for-each-ref", format, "--contains", a, "refs/heads/"]);
        assert_eq!(branches, expected, "contains {a}");
    }
}

// ---------------------------------------------------------------------------------------
// contains / any_on_remote against git for-each-ref --contains.

/// `git for-each-ref --contains <oid> <prefix>` as the old git path listed it: symbolic refs
/// dropped, the prefix stripped, cut at `CONTAINED_LIMIT`.
fn git_contains(repo: &TestRepo, oid: &str, prefix: &str) -> (Vec<String>, bool) {
    let out = repo.git(&[
        "for-each-ref",
        "--format=%(refname) %(symref)",
        "--contains",
        oid,
        prefix,
    ]);
    let mut names: Vec<String> = out
        .lines()
        .filter_map(|line| {
            let (name, symref) = line.split_once(' ')?;
            symref
                .is_empty()
                .then(|| name.strip_prefix(prefix).unwrap_or(name).to_owned())
        })
        .collect();
    let cut = names.len() > lycoris_git::CONTAINED_LIMIT;
    names.truncate(lycoris_git::CONTAINED_LIMIT);
    (names, cut)
}

fn git_any_on_remote(repo: &TestRepo, oids: &[&str]) -> bool {
    let mut args = vec!["for-each-ref", "--count=1", "--format=%(refname)"];
    for oid in oids {
        args.push("--contains");
        args.push(oid);
    }
    args.push("refs/remotes/");
    !repo.git(&args).trim().is_empty()
}

fn check_contains(repo: &TestRepo, opened: &Repository, oid: &str) -> Result<(), String> {
    let got = opened
        .contains(oid.parse().unwrap(), &Interrupt::new())
        .map_err(|e| e.to_string())?;
    let names = |list: &[bstr::BString]| list.iter().map(ToString::to_string).collect::<Vec<_>>();
    let (heads, cut_heads) = git_contains(repo, oid, "refs/heads/");
    let (remotes, cut_remotes) = git_contains(repo, oid, "refs/remotes/");
    let (tags, cut_tags) = git_contains(repo, oid, "refs/tags/");
    let want = (heads, remotes, tags, cut_heads || cut_remotes || cut_tags);
    let have = (
        names(&got.branches),
        names(&got.remote_branches),
        names(&got.tags),
        got.truncated,
    );
    if have != want {
        return Err(format!("contains {oid}: got {have:?}, git {want:?}"));
    }
    Ok(())
}

/// Ref kinds a generated repository points at its commits.
#[derive(Clone, Copy, Debug)]
enum RefKind {
    Branch,
    Remote,
    Light,
    Annotated,
    TagOfTag,
}

fn ref_kind() -> impl Strategy<Value = RefKind> {
    prop_oneof![
        Just(RefKind::Branch),
        Just(RefKind::Remote),
        Just(RefKind::Light),
        Just(RefKind::Annotated),
        Just(RefKind::TagOfTag),
    ]
}

/// Points refs of `kinds` at commits, plus a symbolic `origin/HEAD`, a tag of a tree and a
/// remote ref to an annotated tag.
fn add_refs(repo: &TestRepo, oids: &[String], refs: &[(usize, RefKind)]) {
    let mut batch = String::new();
    for (i, &(target, kind)) in refs.iter().enumerate() {
        let oid = &oids[target];
        match kind {
            RefKind::Branch => writeln!(batch, "update refs/heads/b{i} {oid}").unwrap(),
            RefKind::Remote => writeln!(batch, "update refs/remotes/origin/r{i} {oid}").unwrap(),
            RefKind::Light => writeln!(batch, "update refs/tags/l{i} {oid}").unwrap(),
            RefKind::Annotated => {
                repo.git(&["tag", "-a", "-m", "t", &format!("a{i}"), oid]);
            }
            RefKind::TagOfTag => {
                repo.git(&["tag", "-a", "-m", "t", &format!("inner{i}"), oid]);
                repo.git(&[
                    "tag",
                    "-a",
                    "-m",
                    "t",
                    &format!("outer{i}"),
                    &format!("inner{i}"),
                ]);
            }
        }
    }
    repo.git_with_stdin(&["update-ref", "--stdin"], batch.as_bytes());
    let last = oids.last().unwrap();
    repo.git(&["tag", "tree-tag", &format!("{last}^{{tree}}")]);
    repo.git(&["tag", "-a", "-m", "t", "remote-tag", &oids[0]]);
    let tag = repo.rev_parse("refs/tags/remote-tag");
    repo.git(&["update-ref", "refs/remotes/origin/to-a-tag", &tag]);
    if let Some(&(target, _)) = refs.first() {
        repo.git(&["update-ref", "refs/remotes/origin/main", &oids[target]]);
        repo.git(&[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/main",
        ]);
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: cases() / 2,
        failure_persistence: None,
        max_shrink_iters: 256,
        ..ProptestConfig::default()
    })]

    /// `contains` (every kind, order) and `any_on_remote` (one to three commits, the shared
    /// memo across refs and targets) equal git's for-each-ref --contains under every graph
    /// shape, for every commit of a random DAG.
    #[test]
    fn contains_and_any_on_remote_match_git_on_random_dags(
        (nodes, mode, refs, targets) in dag().prop_flat_map(|nodes| {
            let n = nodes.len();
            (
                Just(nodes),
                graph_mode(n),
                proptest::collection::vec((0..n, ref_kind()), 1..10),
                proptest::collection::vec(proptest::collection::vec(0..n, 1..=3), 3),
            )
        })
    ) {
        let (repo, oids) = build(&nodes);
        // Branches n<i> would contain everything: keep only the generated refs.
        let mut deletes = String::new();
        for i in 0..oids.len() {
            writeln!(deletes, "delete refs/heads/n{i}").unwrap();
        }
        add_refs(&repo, &oids, &refs);
        write_graph(&repo, &oids, mode);
        repo.git_with_stdin(&["update-ref", "--stdin"], deletes.as_bytes());
        let opened = open(&repo);
        for oid in &oids {
            if let Err(message) = check_contains(&repo, &opened, oid) {
                prop_assert!(false, "{mode:?}: {message}\nrefs {refs:?}\nDAG: {nodes:?}");
            }
        }
        for set in &targets {
            let ids: Vec<&str> = set.iter().map(|&i| oids[i].as_str()).collect();
            let parsed: Vec<Oid> = ids.iter().map(|s| s.parse().unwrap()).collect();
            let got = opened.any_on_remote(&parsed).unwrap();
            let want = git_any_on_remote(&repo, &ids);
            prop_assert_eq!(got, want, "{:?} any_on_remote {:?}\nrefs {:?}\nDAG: {:?}", mode, set, refs, nodes);
        }
    }
}

#[test]
fn contains_cuts_each_kind_at_the_limit_with_a_stale_graph() {
    let t = 1_700_000_000;
    let nodes: Vec<Node> = (0..6_usize)
        .map(|i| match i.checked_sub(1) {
            None => node(&[], t),
            Some(parent) => node(&[parent], t + i64::try_from(i).unwrap()),
        })
        .collect();
    let (repo, oids) = build(&nodes);
    write_graph(&repo, &oids, GraphMode::V2(3));
    let mut batch = String::new();
    for i in 0..lycoris_git::CONTAINED_LIMIT + 5 {
        writeln!(batch, "update refs/heads/x{i:03} {}", oids[i % 6]).unwrap();
        writeln!(batch, "update refs/remotes/up/x{i:03} {}", oids[5 - i % 6]).unwrap();
        writeln!(batch, "update refs/tags/x{i:03} {}", oids[i % 3]).unwrap();
    }
    repo.git_with_stdin(&["update-ref", "--stdin"], batch.as_bytes());
    let opened = open(&repo);
    for oid in &oids {
        check_contains(&repo, &opened, oid).unwrap();
    }
}

// ---------------------------------------------------------------------------------------
// Graphs git refuses or cannot read: the in-process answers must still equal git's (they
// fall back), and nothing may panic on a truncated or corrupt file.

/// A small DAG with criss-cross merges and a second root, and its ids.
fn criss_cross() -> (TestRepo, Vec<String>) {
    let t = 1_700_000_000;
    build(&[
        node(&[], t),
        node(&[0], t + 1),
        node(&[0], t + 1),
        node(&[1, 2], t + 2),
        node(&[2, 1], t + 2),
        node(&[3], t + 3),
        node(&[4], t + 3),
        node(&[], t + 4),
        node(&[6, 7], t + 5),
    ])
}

/// Every in-process read of these checks for all pairs and commits, against git.
fn check_everything(repo: &TestRepo, oids: &[String], label: &str) {
    let opened = open(repo);
    for a in oids {
        for b in oids {
            if let Err(message) = check_pair(repo, &opened, a, b) {
                panic!("{label}: {message}");
            }
        }
        if let Err(message) = check_contains(repo, &opened, a) {
            panic!("{label}: {message}");
        }
        let got = opened.any_on_remote(&[a.parse().unwrap()]).unwrap();
        assert_eq!(
            got,
            git_any_on_remote(repo, &[a]),
            "{label}: any_on_remote {a}"
        );
    }
}

#[test]
fn replace_refs_grafts_and_a_missing_chain_layer_match_git() {
    let (repo, oids) = criss_cross();
    repo.git(&["update-ref", "refs/remotes/origin/x", &oids[5]]);
    write_graph(&repo, &oids, GraphMode::V2(9));
    check_everything(&repo, &oids, "plain v2 graph");

    // Replace n6 by a commit with n5 as its parent: git stops using the graph.
    let tree = repo.rev_parse(&format!("{}^{{tree}}", oids[6]));
    let replacement = repo
        .git(&["commit-tree", &tree, "-p", &oids[5], "-m", "replacement"])
        .trim()
        .to_owned();
    repo.git(&["replace", &oids[6], &replacement]);
    check_everything(&repo, &oids, "replace ref");
    // core.useReplaceRefs=false: git ignores the replacement and uses the graph again.
    repo.git(&["config", "core.useReplaceRefs", "false"]);
    check_everything(&repo, &oids, "replace ref, core.useReplaceRefs=false");
    repo.git(&["config", "--unset", "core.useReplaceRefs"]);
    repo.git(&["replace", "-d", &oids[6]]);

    repo.write(".git/info/grafts", format!("{} {}\n", oids[8], oids[0]));
    check_everything(&repo, &oids, "grafts");
    std::fs::remove_file(repo.path().join(".git/info/grafts")).unwrap();

    // A split chain whose lower layer file is gone.
    std::fs::remove_file(repo.path().join(".git/objects/info/commit-graph")).unwrap();
    write_graph(&repo, &oids, GraphMode::SplitV2ThenV1(3, 9));
    let chain = repo.path().join(".git/objects/info/commit-graphs");
    let first = std::fs::read_to_string(chain.join("commit-graph-chain")).unwrap();
    let first = first.lines().next().unwrap().to_owned();
    std::fs::remove_file(chain.join(format!("graph-{first}.graph"))).unwrap();
    check_everything(&repo, &oids, "chain with a missing layer");
}

/// Replaces the read-only file git wrote at `path` with `bytes`.
fn rewrite(path: &std::path::Path, bytes: &[u8]) {
    let _ = std::fs::remove_file(path);
    std::fs::write(path, bytes).unwrap();
}

#[test]
fn truncated_and_corrupt_commit_graphs_never_panic_and_truncation_matches_git() {
    let (repo, oids) = criss_cross();
    repo.git(&["update-ref", "refs/remotes/origin/x", &oids[5]]);
    write_graph(&repo, &oids, GraphMode::V2(7));
    let path = repo.path().join(".git/objects/info/commit-graph");
    let bytes = std::fs::read(&path).unwrap();
    let (a, b) = (&oids[8], &oids[5]);
    for cut in (0..bytes.len()).step_by(7) {
        rewrite(&path, &bytes[..cut]);
        let label = format!("truncated at {cut} of {}", bytes.len());
        let opened = open(&repo);
        if let Err(message) = check_pair(&repo, &opened, a, b) {
            panic!("{label}: {message}");
        }
        if let Err(message) = check_contains(&repo, &opened, b) {
            panic!("{label}: {message}");
        }
        let _ = opened.any_on_remote(&[b.parse().unwrap()]);
    }
    // Corrupt bytes: git may answer anything from a corrupt graph; only no panic is required.
    for position in (0..bytes.len()).step_by(3) {
        let mut corrupt = bytes.clone();
        corrupt[position] ^= 0xa5;
        rewrite(&path, &corrupt);
        let opened = open(&repo);
        for x in &oids {
            let x_oid: Oid = x.parse().unwrap();
            let _ = opened.merge_bases(x_oid, b.parse().unwrap());
            let _ = opened.compare_ids(x_oid, a.parse().unwrap(), &Interrupt::new());
            let _ = opened.contains(x_oid, &Interrupt::new());
            let _ = opened.any_on_remote(&[x_oid]);
        }
    }
}

// ---------------------------------------------------------------------------------------
// T3 Code (opt-in): debug-build timings next to git's, and the answers against git's.

/// Median of five runs of `f`, in milliseconds.
fn median_ms(mut f: impl FnMut()) -> f64 {
    let mut runs: Vec<f64> = (0..5)
        .map(|_| {
            let start = std::time::Instant::now();
            f();
            start.elapsed().as_secs_f64() * 1_000.0
        })
        .collect();
    runs.sort_by(f64::total_cmp);
    runs[2]
}

#[test]
#[ignore = "needs LYCORIS_BENCH_REPO (the T3 Code clone); prints timings"]
fn t3code_merge_base_and_compare_timings_and_answers() {
    let Some(source) = crate::history_ref_costs::bench_repo() else {
        return;
    };
    let repo = crate::history_ref_costs::refs_mirror(&source);
    let head = repo.rev_parse("HEAD");
    let old = repo
        .git(&["rev-list", "-1", "--before=6 months ago", "HEAD"])
        .trim()
        .to_owned();
    let opened = open(&repo);
    let (head_oid, old_oid): (Oid, Oid) = (head.parse().unwrap(), old.parse().unwrap());
    check_pair(&repo, &opened, &head, &old).unwrap();
    check_pair(&repo, &opened, &old, &head).unwrap();
    let before = lycoris_git::command_log().recorded();
    let merge_base = median_ms(|| {
        opened.merge_bases(head_oid, old_oid).unwrap();
    });
    let compare = median_ms(|| {
        opened
            .compare_ids(head_oid, old_oid, &Interrupt::new())
            .unwrap();
    });
    let spawned = lycoris_git::command_log().recorded() - before;
    let git = median_ms(|| {
        repo.git(&["merge-base", &head, &old]);
    });
    let git_all = median_ms(|| {
        repo.git(&["merge-base", "--all", &head, &old]);
    });
    println!(
        "T3 HEAD vs {old}: merge_bases {merge_base:.2} ms, compare_ids {compare:.2} ms \
         ({spawned} git spawns); git merge-base {git:.2} ms, --all {git_all:.2} ms"
    );
}
