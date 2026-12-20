//! Independent checks of the prototype fast paths (all `#[ignore]`d).
//!
//! These tests compare the prototype algorithms against the engine and git as oracles
//! (sets *and* order, not just counts) and on repositories the prototypes were not run on: a
//! repository without a commit-graph, one whose graph is stale, and one with replace refs.
//!
//! They need `LYCORIS_BENCH_REPO` naming a clone of a large repository. Run with:
//! `GIT_OPTIONAL_LOCKS=0 ionice -c3 nice -n 19 cargo test --profile profiling -p lycoris-git
//! --test it fast_path_oracle -- --ignored --nocapture --test-threads=1`
//!
//! Optional `AUDIT_STALE` / `AUDIT_REPLACE` name scratch copies of `perf-gitgit` with commits
//! newer than its commit-graph, and with a `refs/replace/*` ref.

#![expect(
    clippy::disallowed_methods,
    reason = "opt-in checks find the benchmark clones through environment variables"
)]

use std::collections::{BinaryHeap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Instant;

use bstr::{BStr, BString, ByteSlice as _};
use gix::prelude::Find as _;
use lycoris_git::{
    Branch, BranchKind, CommitQuery, GitEnv, Interrupt, LogRefs, LogScope, Oid, RefKind,
    Repository, RepositoryOptions, SearchDates, Tag,
};

fn existing(p: &str) -> Option<PathBuf> {
    let p = if let Some(rest) = p.strip_prefix("target/") {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target")
            .join(rest)
    } else {
        PathBuf::from(p)
    };
    p.exists().then_some(p)
}

fn env_path(var: &str) -> Option<PathBuf> {
    std::env::var_os(var)
        .map(PathBuf::from)
        .filter(|p| p.exists())
}

fn t3() -> Option<PathBuf> {
    env_path("LYCORIS_BENCH_REPO")
}

fn gitgit() -> Option<PathBuf> {
    existing("target/bench-fixtures/gitgit-full")
}

fn perf_gitgit() -> Option<PathBuf> {
    existing("target/bench-fixtures/perf-gitgit")
}

fn open_ro(path: &Path) -> Repository {
    let env = GitEnv::user().with_var("GIT_OPTIONAL_LOCKS", "0");
    Repository::discover_with(
        path,
        RepositoryOptions {
            env,
            ..RepositoryOptions::default()
        },
    )
    .unwrap()
}

fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}

fn git_lines(engine: &Repository, args: &[&str]) -> Vec<String> {
    let out = engine
        .git()
        .args(args.iter().copied())
        .background_read()
        .run(&Interrupt::new())
        .unwrap();
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::to_owned)
        .collect()
}

// ---------------------------------------------------------------------------------------
// 1. log_refs fast path: exact equality with the engine, on graph / no-graph / stale / replace

/// The prototype's `fast_log_refs` (unchanged logic), returning branches and tags so the engine's
/// own `LogRefs::new` builds the comparable value.
fn prototype_fast_refs(
    repo: &gix::Repository,
    hidden: &lycoris_git::HiddenRefs,
) -> (Vec<Branch>, Vec<Tag>, usize, usize) {
    let graph = repo.commit_graph_if_enabled().ok().flatten();
    let head = repo.head().ok();
    let current = head
        .as_ref()
        .and_then(|h| h.referent_name().map(|n| n.as_bstr().to_owned()));
    let mut branches = Vec::new();
    let mut tags = Vec::new();
    let (mut graph_hits, mut odb_checks) = (0, 0);
    for mut reference in repo.references().unwrap().all().unwrap().flatten() {
        let full = reference.name().as_bstr().to_owned();
        let kind = if full.starts_with(b"refs/heads/") {
            RefKind::Branch
        } else if full.starts_with(b"refs/remotes/") {
            RefKind::RemoteBranch
        } else if full.starts_with(b"refs/tags/") {
            RefKind::Tag
        } else {
            continue;
        };
        if matches!(reference.target(), gix::refs::TargetRef::Symbolic(_))
            || hidden.is_hidden(full.as_bstr())
        {
            continue;
        }
        let direct = if kind == RefKind::Tag {
            reference
                .inner()
                .peeled
                .or_else(|| reference.target().try_id().map(ToOwned::to_owned))
        } else {
            reference.target().try_id().map(ToOwned::to_owned)
        };
        let id = if let Some(id) = direct
            && graph.as_ref().is_some_and(|g| g.lookup(id).is_some())
        {
            graph_hits += 1;
            id
        } else {
            odb_checks += 1;
            let Ok(peeled) = reference.peel_to_id() else {
                continue;
            };
            if !repo
                .find_header(peeled)
                .is_ok_and(|h| h.kind() == gix::object::Kind::Commit)
            {
                continue;
            }
            peeled.detach()
        };
        let name = reference.name().shorten().to_owned();
        let oid = Oid::from(id);
        if kind == RefKind::Tag {
            tags.push(Tag {
                name,
                target: oid,
                annotation: None,
            });
        } else {
            branches.push(Branch {
                name,
                is_head: current.as_ref() == Some(&full),
                full_name: full,
                kind: if kind == RefKind::Branch {
                    BranchKind::Local
                } else {
                    BranchKind::Remote
                },
                oid,
                upstream: None,
                last_commit_time: 0,
            });
        }
    }
    (branches, tags, graph_hits, odb_checks)
}

#[test]
#[ignore = "opt-in check on large repositories"]
fn log_refs_equality_and_cost() {
    let repos: Vec<(&str, PathBuf)> = [
        ("T3 (graph, 41 loose commits)", t3()),
        ("gitgit-full (no graph)", gitgit()),
        ("perf-gitgit (graph)", perf_gitgit()),
        ("stale copy", env_path("AUDIT_STALE")),
        ("replace copy", env_path("AUDIT_REPLACE")),
    ]
    .into_iter()
    .filter_map(|(n, p)| p.map(|p| (n, p)))
    .collect();
    println!("=== CHECK 1: log_refs fast path vs engine ===");
    for (name, path) in repos {
        let engine = open_ro(&path);
        let mut gix_repo = gix::open(&path).unwrap();
        gix_repo.object_cache_size_if_unset(32 * 1024 * 1024);
        let graph_enabled = gix_repo.commit_graph_if_enabled().ok().flatten().is_some();
        let mut base = Vec::new();
        let mut want = None;
        for _ in 0..5 {
            let t = Instant::now();
            want = Some(engine.log_refs().unwrap());
            base.push(ms(t));
        }
        let mut fast = Vec::new();
        let mut got = None;
        let mut hits = (0, 0);
        for _ in 0..5 {
            let t = Instant::now();
            let (b, tg, g, o) = prototype_fast_refs(&gix_repo, engine.hidden_refs());
            got = Some(LogRefs::new(&engine.head().unwrap(), &b, &tg));
            hits = (g, o);
            fast.push(ms(t));
        }
        println!(
            "{name}: graph_enabled={graph_enabled} base {:.1} ms -> fast {:.1} ms; graph hits {} / odb fallbacks {}; EQUAL={}",
            median(base),
            median(fast),
            hits.0,
            hits.1,
            want == got
        );
    }
}

// ---------------------------------------------------------------------------------------
// 2. list_branches: what the commit-graph timestamp swap alone saves

#[test]
#[ignore = "opt-in check on large repositories"]
fn list_branches_breakdown() {
    let Some(path) = t3() else { return };
    let engine = open_ro(&path);
    let mut gix_repo = gix::open(&path).unwrap();
    gix_repo.object_cache_size_if_unset(32 * 1024 * 1024);
    let mut total = Vec::new();
    let mut listed = None;
    for _ in 0..5 {
        let t = Instant::now();
        listed = Some(engine.list_branches().unwrap());
        total.push(ms(t));
    }
    let listed = listed.unwrap();
    let oids: Vec<gix::ObjectId> = listed.items.iter().map(|b| b.oid.into()).collect();
    let mut find = Vec::new();
    for _ in 0..5 {
        let t = Instant::now();
        let mut s = 0i64;
        for id in &oids {
            s = s.wrapping_add(
                gix_repo
                    .find_commit(*id)
                    .ok()
                    .and_then(|c| c.time().ok())
                    .map_or(0, |t| t.seconds),
            );
        }
        std::hint::black_box(s);
        find.push(ms(t));
    }
    let mut via_graph = Vec::new();
    let mut mismatched = 0;
    for _ in 0..5 {
        let t = Instant::now();
        let graph = gix_repo.commit_graph_if_enabled().unwrap().unwrap();
        mismatched = 0;
        for (id, b) in oids.iter().zip(&listed.items) {
            let ts = graph.commit_by_id(id).map_or_else(
                || {
                    gix_repo
                        .find_commit(*id)
                        .ok()
                        .and_then(|c| c.time().ok())
                        .map_or(0, |t| t.seconds)
                },
                |c| c.committer_timestamp().cast_signed(),
            );
            if ts != b.last_commit_time {
                mismatched += 1;
            }
        }
        via_graph.push(ms(t));
    }
    let tracking = listed.items.iter().filter(|b| b.upstream.is_some()).count();
    println!("=== CHECK 2: list_branches breakdown on T3 ===");
    println!(
        "list_branches total {:.1} ms ({} branches, {tracking} with upstream); find_commit timestamps alone {:.1} ms; graph timestamps {:.1} ms; timestamp mismatches {mismatched}",
        median(total.clone()),
        listed.items.len(),
        median(find.clone()),
        median(via_graph.clone())
    );
    println!(
        "=> realistic list_branches after swap ~ {:.1} ms",
        median(total) - median(find) + median(via_graph)
    );
}

// ---------------------------------------------------------------------------------------
// 3. Compare: sets and order against git rev-list --topo-order

/// The prototype's `graph_only_in`, unchanged.
fn graph_only_in(
    graph: &gix::commitgraph::Graph,
    tip: gix::ObjectId,
    without: gix::ObjectId,
) -> Option<Vec<gix::ObjectId>> {
    const WANT: u8 = 1;
    const STOP: u8 = 2;
    let tip_pos = graph.lookup(tip)?;
    let without_pos = graph.lookup(without)?;
    if tip_pos == without_pos {
        return Some(Vec::new());
    }
    let n = graph.num_commits() as usize;
    let mut flags = vec![0u8; n];
    let mut heap: BinaryHeap<(u64, u32)> = BinaryHeap::new();
    let gen_of = |p: u32| -> u64 {
        let c = graph.commit_at(gix::commitgraph::Position(p));
        c.corrected_commit_date()
            .ok()
            .flatten()
            .unwrap_or_else(|| u64::from(c.generation()))
    };
    flags[tip_pos.0 as usize] = WANT;
    heap.push((gen_of(tip_pos.0), tip_pos.0));
    flags[without_pos.0 as usize] = STOP;
    heap.push((gen_of(without_pos.0), without_pos.0));
    let mut want_in_heap = 1usize;
    let mut candidates: Vec<u32> = Vec::new();
    while want_in_heap > 0 {
        let Some((_, pos)) = heap.pop() else { break };
        let f = flags[pos as usize];
        if (f & STOP) == 0 {
            want_in_heap -= 1;
            candidates.push(pos);
        }
        let propagate = if (f & STOP) != 0 { STOP } else { WANT };
        for parent in graph
            .commit_at(gix::commitgraph::Position(pos))
            .iter_parents()
        {
            let Ok(gix::commitgraph::Position(pp)) = parent else {
                continue;
            };
            let pf = flags[pp as usize];
            if propagate == STOP {
                if (pf & STOP) == 0 {
                    flags[pp as usize] = pf | STOP;
                    heap.push((gen_of(pp), pp));
                }
            } else if pf == 0 {
                flags[pp as usize] = WANT;
                want_in_heap += 1;
                heap.push((gen_of(pp), pp));
            }
        }
    }
    candidates.retain(|&p| (flags[p as usize] & STOP) == 0);
    let mut indeg: HashMap<u32, u32> = candidates.iter().map(|&p| (p, 0)).collect();
    for &p in &candidates {
        for parent in graph
            .commit_at(gix::commitgraph::Position(p))
            .iter_parents()
        {
            if let Ok(gix::commitgraph::Position(pp)) = parent
                && let Some(d) = indeg.get_mut(&pp)
            {
                *d += 1;
            }
        }
    }
    let mut ready: Vec<u32> = candidates
        .iter()
        .copied()
        .filter(|p| indeg.get(p) == Some(&0))
        .collect();
    let mut ordered = Vec::with_capacity(candidates.len());
    while let Some(p) = ready.pop() {
        ordered.push(graph.id_at(gix::commitgraph::Position(p)).to_owned());
        for parent in graph
            .commit_at(gix::commitgraph::Position(p))
            .iter_parents()
        {
            if let Ok(gix::commitgraph::Position(pp)) = parent
                && let Some(d) = indeg.get_mut(&pp)
            {
                *d -= 1;
                if *d == 0 {
                    ready.push(pp);
                }
            }
        }
    }
    Some(ordered)
}

fn compare_case(engine: &Repository, gix_repo: &gix::Repository, label: &str, a: &str, b: &str) {
    let resolve = |r: &str| -> Option<gix::ObjectId> {
        git_lines(
            engine,
            &["rev-parse", "--verify", "-q", &format!("{r}^{{commit}}")],
        )
        .first()
        .and_then(|s| gix::ObjectId::from_hex(s.as_bytes()).ok())
    };
    let (Some(a_id), Some(b_id)) = (resolve(a), resolve(b)) else {
        println!("{label}: cannot resolve {a} / {b}");
        return;
    };
    let graph = gix_repo.commit_graph_if_enabled().ok().flatten();
    for (side, tip, without) in [("ahead", a_id, b_id), ("behind", b_id, a_id)] {
        let git: Vec<String> = git_lines(
            engine,
            &["rev-list", "--topo-order", &format!("{without}..{tip}")],
        );
        let merges = git_lines(
            engine,
            &[
                "rev-list",
                "--count",
                "--merges",
                &format!("{without}..{tip}"),
            ],
        );
        let t = Instant::now();
        let proto = graph.as_ref().and_then(|g| graph_only_in(g, tip, without));
        let proto_ms = ms(t);
        match proto {
            None => println!(
                "{label} {side}: git {} commits; PROTO: tip/without NOT IN GRAPH -> proto returns empty (silently wrong unless it falls back)",
                git.len()
            ),
            Some(p) => {
                let p: Vec<String> = p.iter().map(ToString::to_string).collect();
                let set_eq = p.iter().collect::<HashSet<_>>() == git.iter().collect::<HashSet<_>>();
                let first_diff = p.iter().zip(&git).position(|(x, y)| x != y);
                println!(
                    "{label} {side}: git {} ({} merges) vs proto {} in {proto_ms:.1} ms; SET_EQUAL={set_eq}; ORDER_EQUAL={}; first order difference at {:?}",
                    git.len(),
                    merges.first().map_or("?", String::as_str),
                    p.len(),
                    p == git,
                    first_diff
                );
            }
        }
    }
}

#[test]
#[ignore = "opt-in check on large repositories"]
fn compare_sets_and_order() {
    println!("=== CHECK 3: compare (graph_only_in) vs git rev-list --topo-order ===");
    if let Some(path) = t3() {
        let engine = open_ro(&path);
        let gix_repo = gix::open(&path).unwrap();
        let old = git_lines(
            &engine,
            &["rev-list", "-1", "--before=6.months.ago", "HEAD"],
        );
        compare_case(&engine, &gix_repo, "T3 HEAD vs 6mo", "HEAD", &old[0]);
        // Divergent pairs with merges on both sides: HEAD vs the most-diverged remote branches.
        let mut cands: Vec<(usize, String)> = git_lines(
            &engine,
            &[
                "for-each-ref",
                "--sort=-committerdate",
                "--count=400",
                "--format=%(refname)",
                "refs/remotes/",
            ],
        )
        .into_iter()
        .filter_map(|r| {
            let lr = git_lines(
                &engine,
                &[
                    "rev-list",
                    "--left-right",
                    "--count",
                    &format!("HEAD...{r}"),
                ],
            );
            let mut it = lr.first()?.split_whitespace();
            let l: usize = it.next()?.parse().ok()?;
            let rr: usize = it.next()?.parse().ok()?;
            (l > 0 && rr > 0).then_some((l.min(rr), r))
        })
        .collect();
        cands.sort();
        cands.reverse();
        for (_, r) in cands.iter().take(3) {
            compare_case(&engine, &gix_repo, &format!("T3 HEAD vs {r}"), "HEAD", r);
        }
        // Timing: engine compare vs proto (graph walk + merge base, which proto omitted).
        let head = engine.head().unwrap().oid().unwrap();
        let old: Oid = old[0].parse().unwrap();
        let refs = engine.log_refs().unwrap();
        let mut base = Vec::new();
        for _ in 0..3 {
            let t = Instant::now();
            std::hint::black_box(
                engine
                    .compare(head, old, refs.clone(), &Interrupt::new())
                    .unwrap(),
            );
            base.push(ms(t));
        }
        let mut mb = Vec::new();
        for _ in 0..3 {
            let t = Instant::now();
            std::hint::black_box(engine.merge_base(head, old).unwrap());
            mb.push(ms(t));
        }
        println!(
            "T3 timing: engine.compare {:.1} ms; git merge-base alone {:.1} ms (excluded from the prototype's 3.4 ms)",
            median(base),
            median(mb)
        );
    }
    for (label, path) in [
        ("perf-gitgit", perf_gitgit()),
        ("stale copy", env_path("AUDIT_STALE")),
    ] {
        let Some(path) = path else { continue };
        let engine = open_ro(&path);
        let gix_repo = gix::open(&path).unwrap();
        compare_case(
            &engine,
            &gix_repo,
            &format!("{label} master vs origin/next"),
            "master",
            "origin/next",
        );
        compare_case(
            &engine,
            &gix_repo,
            &format!("{label} origin/seen vs origin/maint"),
            "origin/seen",
            "origin/maint",
        );
    }
}

// ---------------------------------------------------------------------------------------
// 4. Graphless search prefilter: false negatives and order

fn contains_ascii_ci(haystack: &[u8], needle_lower: &[u8]) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    haystack
        .windows(needle_lower.len())
        .any(|w| w.eq_ignore_ascii_case(needle_lower))
}

struct Raw {
    time: i64,
    parents: Vec<gix::ObjectId>,
    message: Vec<u8>,
}

fn parse_raw(raw: &[u8]) -> Raw {
    let mut parents = Vec::new();
    let mut time = 0;
    let mut pos = 0;
    let mut msg_start = raw.len();
    while pos < raw.len() {
        let nl = raw[pos..].find_byte(b'\n').map_or(raw.len(), |o| pos + o);
        let line = &raw[pos..nl];
        if line.is_empty() {
            msg_start = (nl + 1).min(raw.len());
            break;
        }
        if let Some(hex) = line.strip_prefix(b"parent ") {
            if let Ok(p) = gix::ObjectId::from_hex(hex) {
                parents.push(p);
            }
        } else if line.starts_with(b"committer ")
            && let Some(gt) = line.rfind_byte(b'>')
        {
            let rest = line[gt + 1..].trim_ascii_start();
            if let Some(sp) = rest.find_byte(b' ') {
                time = std::str::from_utf8(&rest[..sp])
                    .ok()
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0);
            }
        }
        pos = nl + 1;
    }
    Raw {
        time,
        parents,
        message: raw[msg_start..].to_vec(),
    }
}

/// The prototype's walk order: parents queued under the *child's* committer time.
fn prototype_order(odb: &gix::OdbHandle, head: gix::ObjectId, limit: usize) -> Vec<gix::ObjectId> {
    let mut seen = HashSet::new();
    let mut heap = BinaryHeap::new();
    seen.insert(head);
    heap.push((i64::MAX, head));
    let mut buf = Vec::new();
    let mut out = Vec::new();
    while let Some((_, id)) = heap.pop() {
        let Ok(Some(d)) = odb.try_find(&id, &mut buf) else {
            continue;
        };
        let r = parse_raw(d.data);
        out.push(id);
        if out.len() >= limit {
            break;
        }
        for p in r.parents {
            if seen.insert(p) {
                heap.push((r.time, p));
            }
        }
    }
    out
}

/// A corrected date-order walk: each commit queued under its *own* committer time (read when
/// queued, kept, so every commit is still inflated once), ties in insertion order, as
/// `git rev-list` without `--topo-order` does.
fn date_order(
    odb: &gix::OdbHandle,
    head: gix::ObjectId,
    mut visit: impl FnMut(gix::ObjectId, &Raw) -> bool,
) {
    let mut buf = Vec::new();
    let mut seen = HashSet::new();
    let mut heap: BinaryHeap<(i64, std::cmp::Reverse<u64>, gix::ObjectId)> = BinaryHeap::new();
    let mut pending: HashMap<gix::ObjectId, Raw> = HashMap::new();
    let mut seq = 0u64;
    let mut queue = |id: gix::ObjectId,
                     heap: &mut BinaryHeap<_>,
                     pending: &mut HashMap<gix::ObjectId, Raw>,
                     buf: &mut Vec<u8>| {
        if let Ok(Some(d)) = odb.try_find(&id, buf) {
            let r = parse_raw(d.data);
            heap.push((r.time, std::cmp::Reverse(seq), id));
            seq += 1;
            pending.insert(id, r);
        }
    };
    seen.insert(head);
    queue(head, &mut heap, &mut pending, &mut buf);
    while let Some((_, _, id)) = heap.pop() {
        let r = pending.remove(&id).unwrap();
        if !visit(id, &r) {
            return;
        }
        for p in &r.parents {
            if seen.insert(*p) {
                queue(*p, &mut heap, &mut pending, &mut buf);
            }
        }
    }
}

#[test]
#[ignore = "opt-in check on large repositories"]
fn search_prefilter_and_order() {
    let Some(path) = gitgit() else { return };
    let engine = open_ro(&path);
    let gix_repo = gix::open(&path).unwrap();
    let odb = &gix_repo.objects;
    let head: gix::ObjectId = engine.head().unwrap().oid().unwrap().into();
    println!("=== CHECK 4: graphless search prefilter on gitgit-full ===");

    // Order: the prototype's walk vs a corrected date walk vs `git rev-list HEAD` (default order).
    let n = 3000;
    let git: Vec<String> = git_lines(&engine, &["rev-list", "-n", &n.to_string(), "HEAD"]);
    let prototype: Vec<String> = prototype_order(odb, head, n)
        .iter()
        .map(ToString::to_string)
        .collect();
    let mut fixed = Vec::new();
    date_order(odb, head, |id, _| {
        fixed.push(id.to_string());
        fixed.len() < n
    });
    let topo: Vec<String> = git_lines(
        &engine,
        &["rev-list", "--topo-order", "-n", &n.to_string(), "HEAD"],
    );
    let pos = |a: &[String], b: &[String]| a.iter().zip(b).position(|(x, y)| x != y);
    println!(
        "first {n}: prototype order == git default? {} (first diff {:?}); corrected date order == git default? {} (first diff {:?}); git default == topo (engine's History order)? first diff {:?}",
        prototype == git,
        pos(&prototype, &git),
        fixed == git,
        pos(&fixed, &git),
        pos(&git, &topo)
    );

    // Time to first / 50th match with the corrected walk (each commit inflated once).
    let t = Instant::now();
    let (mut first, mut fiftieth, mut found, mut scanned) = (f64::NAN, f64::NAN, 0usize, 0usize);
    date_order(odb, head, |_, r| {
        scanned += 1;
        if contains_ascii_ci(&r.message, b"fix") {
            found += 1;
            if found == 1 {
                first = ms(t);
            }
            if found == 50 {
                fiftieth = ms(t);
            }
        }
        true
    });
    println!(
        "corrected date walk \"fix\": first {first:.2} ms, 50th {fiftieth:.2} ms, whole {:.1} ms, {found} matches / {scanned}",
        ms(t)
    );

    // False negatives: engine matches vs raw-byte ASCII-case-insensitive prefilter.
    let refs = engine.log_refs().unwrap();
    let mut by_msg: HashMap<String, Vec<u8>> = HashMap::new();
    date_order(odb, head, |id, r| {
        by_msg.insert(id.to_string(), r.message.clone());
        true
    });
    let sha_word = git_lines(&engine, &["rev-parse", "HEAD~1234"])[0][..10].to_owned();
    for q in [
        "fix",
        "FIX",
        "ævar",
        "Ævar",
        "ÆVAR",
        "jean-noël",
        sha_word.as_str(),
    ] {
        let query = CommitQuery::parse(q).unwrap();
        let mut engine_set: HashSet<String> = HashSet::new();
        let t = Instant::now();
        engine
            .search_commits_with(
                &query,
                &LogScope::Head,
                refs.clone(),
                SearchDates::default(),
                |b| {
                    engine_set.extend(b.matches.iter().map(|c| c.oid.to_string()));
                    std::ops::ControlFlow::Continue(())
                },
                &Interrupt::new(),
            )
            .unwrap();
        let engine_ms = ms(t);
        let needle = q.to_lowercase();
        let pre: HashSet<String> = by_msg
            .iter()
            .filter(|(_, m)| contains_ascii_ci(m, needle.as_bytes()))
            .map(|(k, _)| k.clone())
            .collect();
        let missed = engine_set.difference(&pre).count();
        println!(
            "query {q:?}: engine {} matches ({engine_ms:.0} ms), raw prefilter keeps {}; FALSE NEGATIVES (engine match rejected by prefilter) = {missed}",
            engine_set.len(),
            pre.len()
        );
    }
}

// ---------------------------------------------------------------------------------------
// 5. Bloom --follow walker vs git log --follow on renamed-and-edited T3 files

fn murmur3(seed: u32, data: &[u8], v1: bool) -> u32 {
    const C1: u32 = 0xcc9e_2d51;
    const C2: u32 = 0x1b87_3593;
    let mut hash = seed;
    let (chunks, rem) = data.as_chunks::<4>();
    for ch in chunks {
        // Version 1 read bytes as (signed) char: bytes >= 0x80 sign-extend.
        let k0 = if v1 {
            let s = |b: u8| i32::from(b.cast_signed()).cast_unsigned();
            s(ch[0]) | (s(ch[1]) << 8) | (s(ch[2]) << 16) | (s(ch[3]) << 24)
        } else {
            u32::from_le_bytes(*ch)
        };
        let k = k0.wrapping_mul(C1).rotate_left(15).wrapping_mul(C2);
        hash ^= k;
        hash = hash
            .rotate_left(13)
            .wrapping_mul(5)
            .wrapping_add(0xe654_6b64);
    }
    let b = |x: u8| {
        if v1 {
            i32::from(x.cast_signed()).cast_unsigned()
        } else {
            u32::from(x)
        }
    };
    let mut k1 = 0u32;
    if rem.len() >= 3 {
        k1 ^= b(rem[2]) << 16;
    }
    if rem.len() >= 2 {
        k1 ^= b(rem[1]) << 8;
    }
    if !rem.is_empty() {
        k1 ^= b(rem[0]);
        k1 = k1.wrapping_mul(C1).rotate_left(15).wrapping_mul(C2);
        hash ^= k1;
    }
    hash ^= u32::try_from(data.len()).unwrap_or(u32::MAX);
    hash ^= hash >> 16;
    hash = hash.wrapping_mul(0x85eb_ca6b);
    hash ^= hash >> 13;
    hash = hash.wrapping_mul(0xc2b2_ae35);
    hash ^= hash >> 16;
    hash
}

struct Layer {
    num_commits: u32,
    num_hashes: u32,
    hash_version: u32,
    bidx: Vec<u32>,
    bdat: Vec<u8>,
}

fn open_layers(common_dir: &Path) -> Option<Vec<Layer>> {
    let info = common_dir.join("objects/info");
    let chain = info.join("commit-graphs/commit-graph-chain");
    let files: Vec<PathBuf> = if chain.exists() {
        std::fs::read_to_string(&chain)
            .ok()?
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|h| info.join(format!("commit-graphs/graph-{}.graph", h.trim())))
            .collect()
    } else {
        vec![info.join("commit-graph")]
    };
    let mut layers = Vec::new();
    for f in files {
        let data = std::fs::read(&f).ok()?;
        let num_chunks = data[6] as usize;
        let (mut bidx, mut bdat, mut oidf) = (None, None, None);
        for i in 0..num_chunks {
            let off = 8 + i * 12;
            let start =
                usize::try_from(u64::from_be_bytes(data[off + 4..off + 12].try_into().ok()?))
                    .ok()?;
            let end = usize::try_from(u64::from_be_bytes(
                data[off + 16..off + 24].try_into().ok()?,
            ))
            .ok()?;
            match &data[off..off + 4] {
                b"OIDF" => oidf = Some(start..end),
                b"BIDX" => bidx = Some(start..end),
                b"BDAT" => bdat = Some(start..end),
                _ => {}
            }
        }
        let oidf = &data[oidf?];
        let num_commits = u32::from_be_bytes(oidf[255 * 4..256 * 4].try_into().ok()?);
        let bdat_raw = &data[bdat?];
        layers.push(Layer {
            num_commits,
            hash_version: u32::from_be_bytes(bdat_raw[0..4].try_into().ok()?),
            num_hashes: u32::from_be_bytes(bdat_raw[4..8].try_into().ok()?),
            bidx: data[bidx?]
                .as_chunks::<4>()
                .0
                .iter()
                .map(|c| u32::from_be_bytes(*c))
                .collect(),
            bdat: bdat_raw[12..].to_vec(),
        });
    }
    Some(layers)
}

/// The prototype's probe, unchanged (version-2 hashing, zero-length filter = "not changed").
fn maybe_contains(layers: &[Layer], mut pos: u32, path: &[u8]) -> bool {
    let trimmed = path.trim_with(|c| c == '/');
    let mut keys = Vec::new();
    for (i, &b) in trimmed.iter().enumerate() {
        if b == b'/' {
            keys.push(&trimmed[..i]);
        }
    }
    keys.push(trimmed);
    for layer in layers {
        if pos < layer.num_commits {
            let end = layer.bidx[pos as usize] as usize;
            let start = if pos == 0 {
                0
            } else {
                layer.bidx[pos as usize - 1] as usize
            };
            let slice = &layer.bdat[start..end];
            if slice.is_empty() || (slice.len() == 1 && slice[0] == 0) {
                return false;
            }
            if slice.len() == 1 && slice[0] == 0xff {
                return true;
            }
            let bits = u32::try_from(slice.len() * 8).unwrap();
            for key in &keys {
                let h0 = murmur3(0x293a_e76f, key, false);
                let h1 = murmur3(0x7e64_6e2c, key, false);
                for i in 0..layer.num_hashes {
                    let bit = h0.wrapping_add(i.wrapping_mul(h1)) % bits;
                    if slice[(bit / 8) as usize] & (1 << (bit % 8)) == 0 {
                        return false;
                    }
                }
            }
            return true;
        }
        pos -= layer.num_commits;
    }
    true
}

fn tree_entry(
    odb: &gix::OdbHandle,
    tree: gix::ObjectId,
    path: &[u8],
    buf: &mut Vec<u8>,
) -> Option<gix::ObjectId> {
    let mut cur = tree;
    for comp in path.split(|&b| b == b'/') {
        let d = odb.try_find(&cur, buf).ok()??;
        if d.kind != gix::object::Kind::Tree {
            return None;
        }
        cur = gix::objs::TreeRefIter::from_bytes(d.data, gix::hash::Kind::Sha1)
            .flatten()
            .find(|e| e.filename.as_bytes() == comp)?
            .oid
            .to_owned();
    }
    Some(cur)
}

/// The prototype's walker (same control flow: Bloom prune, TREESAME parent, exact-OID then `-M`,
/// `break` when the file is added without a rename).
fn prototype_follow(
    engine: &Repository,
    gix_repo: &gix::Repository,
    layers: &[Layer],
    head: Oid,
    start: &str,
) -> (Vec<Oid>, usize) {
    let graph = gix_repo.commit_graph_if_enabled().unwrap().unwrap();
    let odb = gix_repo.objects.clone();
    let mut cur_path = BString::from(start);
    let mut buf = Vec::new();
    let mut seen = vec![false; graph.num_commits() as usize];
    let mut heap: BinaryHeap<(u64, u32)> = BinaryHeap::new();
    let Some(h) = graph.lookup(gix::ObjectId::from(head)) else {
        return (Vec::new(), usize::MAX);
    };
    seen[h.0 as usize] = true;
    heap.push((graph.commit_at(h).committer_timestamp(), h.0));
    let mut found = Vec::new();
    let mut spawns = 0;
    let push = |p: u32, seen: &mut Vec<bool>, heap: &mut BinaryHeap<(u64, u32)>| {
        if !seen[p as usize] {
            seen[p as usize] = true;
            heap.push((
                graph
                    .commit_at(gix::commitgraph::Position(p))
                    .committer_timestamp(),
                p,
            ));
        }
    };
    while let Some((_, pos)) = heap.pop() {
        let c = graph.commit_at(gix::commitgraph::Position(pos));
        let parents: Vec<u32> = c
            .iter_parents()
            .filter_map(|r| r.ok().map(|p| p.0))
            .collect();
        if !maybe_contains(layers, pos, &cur_path) {
            if let Some(&p0) = parents.first() {
                push(p0, &mut seen, &mut heap);
            }
            continue;
        }
        let cur_blob = tree_entry(&odb, c.root_tree_id().to_owned(), &cur_path, &mut buf);
        if parents.is_empty() {
            if cur_blob.is_some() {
                found.push(Oid::from(c.id().to_owned()));
            }
            continue;
        }
        let mut treesame = None;
        let mut p0_blob = None;
        for (i, &pp) in parents.iter().enumerate() {
            let pb = tree_entry(
                &odb,
                graph
                    .commit_at(gix::commitgraph::Position(pp))
                    .root_tree_id()
                    .to_owned(),
                &cur_path,
                &mut buf,
            );
            if i == 0 {
                p0_blob = pb;
            }
            if pb == cur_blob {
                treesame = Some(pp);
                break;
            }
        }
        if let Some(tp) = treesame {
            push(tp, &mut seen, &mut heap);
            continue;
        }
        let oid = Oid::from(c.id().to_owned());
        found.push(oid);
        if let Some(target) = cur_blob
            && p0_blob.is_none()
        {
            let p0 = graph
                .id_at(gix::commitgraph::Position(parents[0]))
                .to_string();
            spawns += 1;
            let del = engine
                .git()
                .args([
                    "diff-tree",
                    "-r",
                    "--no-renames",
                    "--diff-filter=D",
                    "--raw",
                    "-z",
                    "--no-commit-id",
                ])
                .arg(&p0)
                .arg(oid.to_string())
                .background_read()
                .run(&Interrupt::new())
                .unwrap();
            let mut from = None;
            let hex = target.to_string();
            let mut parts = del.stdout.split(|&b| b == 0);
            while let Some(meta) = parts.next() {
                if meta.is_empty() {
                    break;
                }
                let Some(p) = parts.next() else { break };
                if meta.find(hex.as_bytes()).is_some() {
                    from = Some(BString::from(p));
                    break;
                }
            }
            if from.is_none() && !del.stdout.is_empty() {
                spawns += 1;
                let out = engine
                    .git()
                    .args([
                        "diff-tree",
                        "-r",
                        "-M",
                        "--name-status",
                        "-z",
                        "--no-commit-id",
                    ])
                    .arg(&p0)
                    .arg(oid.to_string())
                    .background_read()
                    .run(&Interrupt::new())
                    .unwrap();
                let mut parts = out.stdout.split(|&b| b == 0);
                while let Some(st) = parts.next() {
                    if st.starts_with(b"R") || st.starts_with(b"C") {
                        let old = parts.next().unwrap_or_default();
                        let new = parts.next().unwrap_or_default();
                        if new == cur_path.as_slice() {
                            from = Some(BString::from(old));
                            break;
                        }
                    } else if !st.is_empty() {
                        let _ = parts.next();
                    }
                }
            }
            match from {
                Some(old) => cur_path = old,
                None => break,
            }
        }
        for &pp in &parents {
            push(pp, &mut seen, &mut heap);
        }
    }
    (found, spawns)
}

#[test]
#[ignore = "opt-in check on large repositories"]
fn bloom_follow_vs_git() {
    let Some(path) = t3() else { return };
    let engine = open_ro(&path);
    let mut gix_repo = gix::open(&path).unwrap();
    gix_repo.object_cache_size_if_unset(32 * 1024 * 1024);
    let layers = open_layers(gix_repo.common_dir()).unwrap();
    let zero_len: usize = layers
        .iter()
        .map(|l| {
            (0..l.num_commits as usize)
                .filter(|&i| l.bidx[i] == if i == 0 { 0 } else { l.bidx[i - 1] })
                .count()
        })
        .sum();
    println!("=== CHECK 5: Bloom --follow walker vs engine.file_log(follow) on T3 ===");
    println!(
        "layers: {} (hash versions {:?}, num_hashes {:?}); commits with ZERO-LENGTH (not computed) filters: {zero_len}",
        layers.len(),
        layers.iter().map(|l| l.hash_version).collect::<Vec<_>>(),
        layers.iter().map(|l| l.num_hashes).collect::<Vec<_>>()
    );
    let head = engine.head().unwrap().oid().unwrap();
    let list = std::env::var("AUDIT_FOLLOW_FILES").unwrap_or_default();
    let mut files: Vec<String> = list
        .lines()
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect();
    files.push(".repos/effect/packages/effect/src/http-api/internal/httpApiScalar.ts".into());
    let (mut ok, mut bad) = (0, 0);
    for f in &files {
        let t = Instant::now();
        let mut want = Vec::new();
        engine
            .file_log(
                BStr::new(f),
                head,
                true,
                |c| want.push(c.oid),
                &Interrupt::new(),
            )
            .unwrap();
        let git_ms = ms(t);
        let t = Instant::now();
        let (got, spawns) = prototype_follow(&engine, &gix_repo, &layers, head, f);
        let proto_ms = ms(t);
        let equal = got == want;
        if equal {
            ok += 1;
        } else {
            bad += 1;
        }
        if !equal {
            let m: Vec<String> = want
                .iter()
                .filter(|o| !got.contains(o))
                .map(ToString::to_string)
                .collect();
            let x: Vec<String> = got
                .iter()
                .filter(|o| !want.contains(o))
                .map(ToString::to_string)
                .collect();
            println!("  missing {m:?} extra {x:?}");
        }
        let missing = want.iter().filter(|o| !got.contains(o)).count();
        let extra = got.iter().filter(|o| !want.contains(o)).count();
        println!(
            "{f}: git {} commits {git_ms:.0} ms | proto {} commits {proto_ms:.0} ms ({spawns} git spawns) | EQUAL={equal} missing={missing} extra={extra}",
            want.len(),
            got.len()
        );
    }
    println!("Bloom follow: {ok} equal / {bad} different");
}

/// `list_branches` cost split with cold object caches (a fresh `gix::open` per sample).
#[test]
#[ignore = "opt-in check on large repositories"]
fn list_branches_cold_split() {
    let Some(path) = t3() else { return };
    let engine = open_ro(&path);
    let (mut iter_peel, mut with_find, mut with_graph, mut total) =
        (vec![], vec![], vec![], vec![]);
    for _ in 0..5 {
        let t = Instant::now();
        std::hint::black_box(engine.list_branches().unwrap());
        total.push(ms(t));
        for mode in 0..3 {
            let repo = gix::open(&path).unwrap();
            let graph = (mode == 2).then(|| repo.commit_graph_if_enabled().unwrap().unwrap());
            let t = Instant::now();
            let platform = repo.references().unwrap();
            let mut s = 0i64;
            for iter in [
                platform.local_branches().unwrap(),
                platform.remote_branches().unwrap(),
            ] {
                for r in iter.flatten() {
                    let mut r = r;
                    if matches!(r.target(), gix::refs::TargetRef::Symbolic(_)) {
                        continue;
                    }
                    let Ok(id) = r.peel_to_id() else { continue };
                    let id = id.detach();
                    s += match mode {
                        1 => repo
                            .find_commit(id)
                            .ok()
                            .and_then(|c| c.time().ok())
                            .map_or(0, |t| t.seconds),
                        2 => graph
                            .as_ref()
                            .unwrap()
                            .commit_by_id(id)
                            .map_or(0, |c| c.committer_timestamp().cast_signed()),
                        _ => 0,
                    };
                }
            }
            std::hint::black_box(s);
            [&mut iter_peel, &mut with_find, &mut with_graph][mode].push(ms(t));
        }
    }
    println!("=== CHECK 2b: list_branches cold split on T3 ===");
    println!(
        "engine list_branches {:.1} ms | iterate+peel only {:.1} | +find_commit (cold) {:.1} | +graph ts {:.1}",
        median(total),
        median(iter_peel),
        median(with_find),
        median(with_graph)
    );
}

/// Where `list_branches`' time goes on a long-lived handle: `peel_to_id` vs reading the target.
#[test]
#[ignore = "opt-in check on large repositories"]
fn peel_cost_of_refs() {
    let Some(path) = t3() else { return };
    let repo = gix::open(&path).unwrap();
    let graph = repo.commit_graph_if_enabled().unwrap().unwrap();
    let (mut direct, mut peel, mut graph_ts) = (vec![], vec![], vec![]);
    for _ in 0..5 {
        for mode in 0..3 {
            let t = Instant::now();
            let platform = repo.references().unwrap();
            let mut n = 0u64;
            for r in platform.remote_branches().unwrap().flatten() {
                let mut r = r;
                if matches!(r.target(), gix::refs::TargetRef::Symbolic(_)) {
                    continue;
                }
                n += match mode {
                    0 => u64::from(r.target().try_id().is_some()),
                    1 => u64::from(r.peel_to_id().is_ok()),
                    _ => r
                        .target()
                        .try_id()
                        .and_then(|id| graph.commit_by_id(id))
                        .map_or(0, |c| c.committer_timestamp()),
                };
            }
            std::hint::black_box(n);
            [&mut direct, &mut peel, &mut graph_ts][mode].push(ms(t));
        }
    }
    println!("=== CHECK 2c: 6,351 remote branches on one warm handle ===");
    println!(
        "read target only {:.1} ms | peel_to_id {:.1} ms | target + graph timestamp {:.1} ms",
        median(direct),
        median(peel),
        median(graph_ts)
    );
}
