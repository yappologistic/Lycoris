//! Benchmarks of prototype fast paths (all `#[ignore]` so regular test runs stay fast).
//!
//! They need `LYCORIS_BENCH_REPO` naming a clone of a large repository. Run with:
//! `GIT_OPTIONAL_LOCKS=0 ionice -c3 nice -n 19 cargo test --profile profiling -p lycoris-git --test it fast_path_prototypes -- --ignored --nocapture --test-threads=1`

use std::collections::{BinaryHeap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Instant;

use bstr::{BStr, BString, ByteSlice as _};
use gix::prelude::Find as _;
use lycoris_git::{
    CommitQuery, GitEnv, Interrupt, LogRefs, LogScope, Oid, RefKind, RefLabel, Repository,
    RepositoryOptions, SearchDates,
};

#[expect(
    clippy::disallowed_methods,
    reason = "opt-in prototype benchmark; reads LYCORIS_BENCH_REPO"
)]
fn t3_path() -> Option<PathBuf> {
    let p = PathBuf::from(std::env::var_os("LYCORIS_BENCH_REPO")?);
    p.exists().then_some(p)
}

fn gitgit_path() -> Option<PathBuf> {
    let p =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/bench-fixtures/gitgit-full");
    p.exists().then_some(p)
}

fn perf_gitgit_path() -> Option<PathBuf> {
    let p =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/bench-fixtures/perf-gitgit");
    p.exists().then_some(p)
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

// ============================================================================
// Prototype 1: Fast log_refs() & list_branches() using commit-graph
// ============================================================================

/// Single-pass ref scan using commit-graph lookup instead of per-ref `find_header` / `peel_to_id`.
fn fast_log_refs(
    repo: &gix::Repository,
    hidden: &lycoris_git::HiddenRefs,
) -> (HashMap<Oid, Vec<RefLabel>>, Vec<Oid>, usize) {
    let graph = repo.commit_graph_if_enabled().ok().flatten();
    let mut labels: HashMap<Oid, Vec<RefLabel>> = HashMap::new();
    let mut tips: Vec<Oid> = Vec::new();
    let head = repo.head().ok();
    let current_branch = head
        .as_ref()
        .and_then(|h| h.referent_name().map(|n| n.shorten().to_owned()));
    if let Some(h) = head
        && h.referent_name().is_none()
        && let Ok(id) = h.into_peeled_id()
    {
        let oid = Oid::from(id.detach());
        tips.push(oid);
        labels.entry(oid).or_default().push(RefLabel {
            kind: RefKind::DetachedHead,
            name: "HEAD".into(),
        });
    }
    let platform = repo.references().unwrap();
    let mut graph_hits = 0usize;
    let mut odb_checks = 0usize;
    for mut reference in platform.all().unwrap().flatten() {
        let name = reference.name().shorten().to_owned();
        let full = reference.name().as_bstr();
        let kind = if full.starts_with(b"refs/heads/") {
            RefKind::Branch
        } else if full.starts_with(b"refs/remotes/") {
            RefKind::RemoteBranch
        } else if full.starts_with(b"refs/tags/") {
            RefKind::Tag
        } else {
            continue;
        };
        if matches!(reference.target(), gix::refs::TargetRef::Symbolic(_)) || hidden.is_hidden(full)
        {
            continue;
        }
        // For branches (refs/heads/* and refs/remotes/*), targets are direct commit OIDs:
        // check the commit-graph first (O(log N) in mmap, zero packfile/zlib work!).
        let target_id = if kind == RefKind::Tag {
            // For tags, check peeled id in packed-refs first, then commit-graph!
            let fast_peeled = reference
                .inner()
                .peeled
                .or_else(|| reference.target().try_id().map(ToOwned::to_owned));
            if let Some(id) = fast_peeled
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
            }
        } else {
            let Some(id) = reference.target().try_id().map(ToOwned::to_owned) else {
                continue;
            };
            if graph.as_ref().is_some_and(|g| g.lookup(id).is_some()) {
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
            }
        };
        let oid = Oid::from(target_id);
        let kind = if kind == RefKind::Branch && current_branch.as_ref() == Some(&name) {
            RefKind::CurrentBranch
        } else {
            kind
        };
        tips.push(oid);
        labels.entry(oid).or_default().push(RefLabel { kind, name });
    }
    (labels, tips, graph_hits + odb_checks)
}

#[test]
#[ignore = "prototype benchmark"]
fn fast_refs_and_branches_on_t3() {
    let Some(path) = t3_path() else {
        println!("SKIP: LYCORIS_BENCH_REPO is not set");
        return;
    };
    let engine = open_ro(&path);
    let mut gix_repo = gix::open(&path).unwrap();
    gix_repo.object_cache_size_if_unset(32 * 1024 * 1024);

    // Baseline log_refs()
    let mut base_refs = Vec::new();
    for _ in 0..4 {
        let t = Instant::now();
        let refs = engine.log_refs().unwrap();
        std::hint::black_box(&refs);
        base_refs.push(ms(t));
    }

    // Prototype fast_log_refs()
    let mut fast_refs = Vec::new();
    let mut fast_count = 0;
    for _ in 0..4 {
        let t = Instant::now();
        let (labels, _, cnt) = fast_log_refs(&gix_repo, engine.hidden_refs());
        fast_count = labels.len();
        std::hint::black_box(cnt);
        fast_refs.push(ms(t));
    }

    // Baseline engine.log_walk(&LogScope::Head) + 1000 commits (includes log_refs())
    let mut base_walk_head = Vec::new();
    for _ in 0..4 {
        let t = Instant::now();
        let mut walk = engine.log_walk(&LogScope::Head).unwrap();
        let page = walk.next_page(1000, &Interrupt::new()).unwrap();
        assert_eq!(page.commits.len(), 1000);
        base_walk_head.push(ms(t));
    }

    // Prototype: walk with pre-built LogRefs (representing fast_log_refs cost + walk)
    let cached_refs = engine.log_refs().unwrap();
    let mut walk_only_head = Vec::new();
    for _ in 0..4 {
        let t = Instant::now();
        let mut walk = engine
            .log_walk_with(&LogScope::Head, cached_refs.clone())
            .unwrap();
        let page = walk.next_page(1000, &Interrupt::new()).unwrap();
        assert_eq!(page.commits.len(), 1000);
        walk_only_head.push(ms(t));
    }
    let mut walk_only_all = Vec::new();
    for _ in 0..4 {
        let t = Instant::now();
        let mut walk = engine
            .log_walk_with(&LogScope::All, cached_refs.clone())
            .unwrap();
        let page = walk.next_page(1000, &Interrupt::new()).unwrap();
        assert_eq!(page.commits.len(), 1000);
        walk_only_all.push(ms(t));
    }

    // Baseline list_branches() vs commit-graph timestamp lookup
    let mut base_branches = Vec::new();
    let mut n_branches = 0;
    for _ in 0..4 {
        let t = Instant::now();
        let listed = engine.list_branches().unwrap();
        n_branches = listed.items.len();
        base_branches.push(ms(t));
    }
    let mut fast_branches = Vec::new();
    for _ in 0..4 {
        let t = Instant::now();
        let graph = gix_repo.commit_graph_if_enabled().unwrap();
        let platform = gix_repo.references().unwrap();
        let mut count = 0usize;
        let mut ts_sum = 0i64;
        for reference in platform.all().unwrap().flatten() {
            let full = reference.name().as_bstr();
            if !(full.starts_with(b"refs/heads/") || full.starts_with(b"refs/remotes/")) {
                continue;
            }
            if matches!(reference.target(), gix::refs::TargetRef::Symbolic(_))
                || engine.hidden_refs().is_hidden(full)
            {
                continue;
            }
            if let Some(id) = reference.target().try_id() {
                let ts = graph.as_ref().and_then(|g| g.commit_by_id(id)).map_or_else(
                    || {
                        gix_repo
                            .find_commit(id)
                            .ok()
                            .and_then(|c| c.time().ok())
                            .map_or(0, |t| t.seconds)
                    },
                    |c| c.committer_timestamp().cast_signed(),
                );
                ts_sum = ts_sum.wrapping_add(ts);
                count += 1;
            }
        }
        std::hint::black_box((count, ts_sum));
        fast_branches.push(ms(t));
    }

    // Baseline path: search vs search_commits_with (separating log_refs() from git log -- <path>)
    let largest_ts = "packages/effect/src/http-api/internal/httpApiScalar.ts";
    let query = CommitQuery::parse(&format!("path:.repos/effect/{largest_ts}")).unwrap();
    let mut base_path = Vec::new();
    let mut fast_path = Vec::new();
    for _ in 0..4 {
        let t = Instant::now();
        engine
            .search_commits(
                &query,
                &LogScope::Head,
                |_| std::ops::ControlFlow::Continue(()),
                &Interrupt::new(),
            )
            .unwrap();
        base_path.push(ms(t));
    }
    for _ in 0..4 {
        let t = Instant::now();
        let head_only_refs = LogRefs::new(&engine.head().unwrap(), &[], &[]);
        engine
            .search_commits_with(
                &query,
                &LogScope::Head,
                head_only_refs,
                SearchDates::default(),
                |_| std::ops::ControlFlow::Continue(()),
                &Interrupt::new(),
            )
            .unwrap();
        fast_path.push(ms(t));
    }

    println!("=== PROTO 1: REFS / WALK / BRANCHES / PATH: SEARCH ON T3 ===");
    println!(
        "log_refs() baseline: {:.1} ms  -> fast_log_refs ({fast_count} oids): {:.1} ms  ({:.1}x)",
        median(base_refs.clone()),
        median(fast_refs.clone()),
        median(base_refs) / median(fast_refs.clone())
    );
    println!(
        "log_walk(Head)+1000 baseline: {:.1} ms  -> walk_only: {:.1} ms (+fast_log_refs {:.1} ms = {:.1} ms)",
        median(base_walk_head.clone()),
        median(walk_only_head.clone()),
        median(fast_refs.clone()),
        median(walk_only_head) + median(fast_refs.clone())
    );
    println!(
        "log_walk_with(All)+1000 walk_only: {:.1} ms (+fast_log_refs {:.1} ms = {:.1} ms)",
        median(walk_only_all.clone()),
        median(fast_refs.clone()),
        median(walk_only_all) + median(fast_refs)
    );
    println!(
        "list_branches() ({n_branches} branches) baseline: {:.1} ms  -> graph timestamps: {:.1} ms  ({:.1}x)",
        median(base_branches.clone()),
        median(fast_branches.clone()),
        median(base_branches) / median(fast_branches)
    );
    println!(
        "search_commits(path:) baseline: {:.1} ms  -> head-only LogRefs: {:.1} ms  ({:.1}x)",
        median(base_path.clone()),
        median(fast_path.clone()),
        median(base_path) / median(fast_path)
    );
}

// ============================================================================
// Prototype 2: In-process commit-graph Compare (HEAD vs 6 months ago)
// ============================================================================

/// In-process reachability + topo order of `without..tip` directly over commit-graph positions.
fn graph_only_in(
    graph: &gix::commitgraph::Graph,
    tip: gix::ObjectId,
    without: gix::ObjectId,
) -> Vec<gix::ObjectId> {
    const WANT: u8 = 1;
    const STOP: u8 = 2;
    let Some(tip_pos) = graph.lookup(tip) else {
        return Vec::new();
    };
    let Some(without_pos) = graph.lookup(without) else {
        return Vec::new();
    };
    if tip_pos == without_pos {
        return Vec::new();
    }
    let n = graph.num_commits() as usize;
    // Bit 0: reachable from tip (INTERESTING); Bit 1: reachable from without (UNINTERESTING)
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
                    if (pf & WANT) != 0 {
                        // Already queued as WANT; decrement when popped or mark STOP now
                    }
                    flags[pp as usize] = pf | STOP;
                    if pf == 0 {
                        heap.push((gen_of(pp), pp));
                    } else if (pf & WANT) != 0 {
                        // Re-push as STOP so its parents get marked STOP too
                        heap.push((gen_of(pp), pp));
                    }
                }
            } else if pf == 0 {
                flags[pp as usize] = WANT;
                want_in_heap += 1;
                heap.push((gen_of(pp), pp));
            }
        }
    }

    // Filter out any candidate that later received STOP, then emit in topo order (Kahn's stack).
    candidates.retain(|&p| (flags[p as usize] & STOP) == 0);
    // Compute in-degrees within the candidate subgraph.
    let mut indeg: HashMap<u32, u32> = HashMap::with_capacity(candidates.len());
    for &p in &candidates {
        indeg.entry(p).or_insert(0);
    }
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
    ordered
}

#[test]
#[ignore = "prototype benchmark"]
fn compare_six_months_on_t3() {
    let Some(path) = t3_path() else {
        println!("SKIP: LYCORIS_BENCH_REPO is not set");
        return;
    };
    let engine = open_ro(&path);
    let mut gix_repo = gix::open(&path).unwrap();
    gix_repo.object_cache_size_if_unset(32 * 1024 * 1024);
    let head = engine.head().unwrap().oid().unwrap();
    let old_out = engine
        .git()
        .args(["rev-list", "-1", "--before=6.months.ago", "HEAD"])
        .background_read()
        .run(&Interrupt::new())
        .unwrap();
    let old: Oid = String::from_utf8_lossy(&old_out.stdout)
        .trim()
        .parse()
        .unwrap();
    let refs = engine.log_refs().unwrap();

    // Baseline Repository::compare()
    let mut base_ms = Vec::new();
    let mut base_ahead = 0;
    let mut base_behind = 0;
    for _ in 0..3 {
        let t = Instant::now();
        let cmp = engine
            .compare(head, old, refs.clone(), &Interrupt::new())
            .unwrap();
        base_ahead = cmp.ahead.total();
        base_behind = cmp.behind.total();
        base_ms.push(ms(t));
    }

    // Prototype A: in-process commit-graph reachability + topo + decode first 200 commits (lazy rest)
    let mut proto_lazy_ms = Vec::new();
    let mut proto_ahead = 0;
    let mut proto_behind = 0;
    for _ in 0..4 {
        let t = Instant::now();
        let graph = gix_repo.commit_graph_if_enabled().unwrap().unwrap();
        let ahead_ids = graph_only_in(&graph, head.into(), old.into());
        let behind_ids = graph_only_in(&graph, old.into(), head.into());
        proto_ahead = ahead_ids.len();
        proto_behind = behind_ids.len();
        let mut buf = Vec::new();
        let mut decoded = 0usize;
        for id in ahead_ids.iter().take(200) {
            let _ = gix_repo.objects.try_find(id, &mut buf).unwrap();
            decoded += 1;
        }
        for id in behind_ids.iter().take(200) {
            let _ = gix_repo.objects.try_find(id, &mut buf).unwrap();
            decoded += 1;
        }
        std::hint::black_box(decoded);
        proto_lazy_ms.push(ms(t));
    }

    // Prototype B: in-process graph + parallel 8-thread decode of ALL 10,000 commits
    let mut proto_par_ms = Vec::new();
    for _ in 0..3 {
        let t = Instant::now();
        let graph = gix_repo.commit_graph_if_enabled().unwrap().unwrap();
        let ahead_ids = graph_only_in(&graph, head.into(), old.into());
        let _behind_ids = graph_only_in(&graph, old.into(), head.into());
        let slice = &ahead_ids[..ahead_ids.len().min(10_000)];
        let chunks = slice.chunks(slice.len().div_ceil(8).max(1));
        std::thread::scope(|s| {
            for ch in chunks {
                let odb = gix_repo.objects.clone();
                s.spawn(move || {
                    let mut buf = Vec::new();
                    let mut n = 0usize;
                    for id in ch {
                        if let Ok(Some(d)) = odb.try_find(id, &mut buf) {
                            n += d.data.len();
                        }
                    }
                    std::hint::black_box(n);
                });
            }
        });
        proto_par_ms.push(ms(t));
    }

    println!("=== PROTO 2: COMPARE HEAD vs 6 MONTHS AGO ON T3 ===");
    println!(
        "Counts: baseline ahead={base_ahead} behind={base_behind} | proto ahead={proto_ahead} behind={proto_behind}"
    );
    assert_eq!(
        base_ahead, proto_ahead,
        "ahead count must match git rev-list"
    );
    assert_eq!(
        base_behind, proto_behind,
        "behind count must match git rev-list"
    );
    println!(
        "Baseline Repository::compare (2 git rev-list + 10k eager decode): {:.1} ms",
        median(base_ms.clone())
    );
    println!(
        "Proto A (graph reachability+topo + lazy first-200 decode):        {:.1} ms  ({:.1}x)",
        median(proto_lazy_ms.clone()),
        median(base_ms.clone()) / median(proto_lazy_ms)
    );
    println!(
        "Proto B (graph reachability+topo + 8-thread eager 10k decode):    {:.1} ms  ({:.1}x)",
        median(proto_par_ms.clone()),
        median(base_ms) / median(proto_par_ms)
    );
}

// ============================================================================
// Prototype 3: git/git "fix" search WITHOUT commit-graph (single-pass streaming)
// ============================================================================

/// Fast ASCII case-insensitive substring search without allocating a lowercase copy.
fn contains_ascii_ci(haystack: &[u8], needle_lower: &[u8]) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    let first = needle_lower[0];
    let first_up = first.to_ascii_uppercase();
    let nlen = needle_lower.len();
    if haystack.len() < nlen {
        return false;
    }
    let end = haystack.len() - nlen + 1;
    let mut i = 0;
    while i < end {
        let b = haystack[i];
        if (b == first || b == first_up) && haystack[i..i + nlen].eq_ignore_ascii_case(needle_lower)
        {
            return true;
        }
        i += 1;
    }
    false
}

#[test]
#[ignore = "prototype benchmark"]
fn gitgit_search_without_commit_graph() {
    let Some(path) = gitgit_path() else {
        println!("SKIP: gitgit-full fixture not found");
        return;
    };
    let engine = open_ro(&path);
    let mut gix_repo = gix::open(&path).unwrap();
    gix_repo.object_cache_size_if_unset(32 * 1024 * 1024);
    let head = engine.head().unwrap().oid().unwrap();
    let query = CommitQuery::parse("fix").unwrap();

    // Baseline (once, since it takes ~4.4s!)
    let t0 = Instant::now();
    let mut base_first = f64::NAN;
    let mut base_50 = f64::NAN;
    let mut base_matches = 0usize;
    let refs = engine.log_refs().unwrap();
    engine
        .search_commits_with(
            &query,
            &LogScope::Head,
            refs,
            SearchDates::default(),
            |b| {
                base_matches += b.matches.len();
                if base_matches > 0 && base_first.is_nan() {
                    base_first = ms(t0);
                }
                if base_matches >= 50 && base_50.is_nan() {
                    base_50 = ms(t0);
                }
                std::ops::ControlFlow::Continue(())
            },
            &Interrupt::new(),
        )
        .unwrap();
    let base_total = ms(t0);

    // Prototype: Single-pass streaming date-ordered walk (like `git log`), zero double-inflation,
    // raw-byte message prefilter before CommitRef parsing!
    let t1 = Instant::now();
    let mut proto_first = f64::NAN;
    let mut proto_50 = f64::NAN;
    let mut proto_matches = 0usize;
    let mut scanned = 0usize;
    {
        let odb = gix_repo.objects.clone();
        let mut seen: HashSet<gix::ObjectId> = HashSet::with_capacity(90_000);
        let mut heap: BinaryHeap<(i64, gix::ObjectId)> = BinaryHeap::new();
        let head_id: gix::ObjectId = head.into();
        seen.insert(head_id);
        heap.push((i64::MAX, head_id));
        let mut buf = Vec::with_capacity(4096);
        let mut parent_buf = Vec::with_capacity(4);
        while let Some((_, id)) = heap.pop() {
            let Ok(Some(data)) = odb.try_find(&id, &mut buf) else {
                continue;
            };
            scanned += 1;
            let raw = data.data;
            // Parse ONLY parents + committer timestamp + message slice directly from raw commit header
            parent_buf.clear();
            let mut committer_time = 0i64;
            let mut msg_start = raw.len();
            let mut pos = 0;
            while pos < raw.len() {
                let nl = raw[pos..].find_byte(b'\n').map_or(raw.len(), |o| pos + o);
                let line = &raw[pos..nl];
                if line.is_empty() {
                    msg_start = (nl + 1).min(raw.len());
                    break;
                }
                if let Some(hex) = line.strip_prefix(b"parent ") {
                    if let Ok(pid) = gix::ObjectId::from_hex(hex) {
                        parent_buf.push(pid);
                    }
                } else if line.starts_with(b"committer ") {
                    // "... <email> <unix_ts> <tz>"
                    if let Some(gt) = line.rfind_byte(b'>') {
                        let rest = &line[gt + 1..];
                        let rest = rest.trim_ascii_start();
                        if let Some(sp) = rest.find_byte(b' ')
                            && let Ok(s) = std::str::from_utf8(&rest[..sp])
                        {
                            committer_time = s.parse().unwrap_or(0);
                        }
                    }
                }
                pos = nl + 1;
            }
            for &pid in &parent_buf {
                if seen.insert(pid) {
                    heap.push((committer_time, pid));
                }
            }
            let msg = &raw[msg_start..];
            if contains_ascii_ci(msg, b"fix") {
                proto_matches += 1;
                if proto_matches == 1 {
                    proto_first = ms(t1);
                }
                if proto_matches == 50 {
                    proto_50 = ms(t1);
                }
            }
        }
    }
    let proto_total = ms(t1);

    // Also measure perf-gitgit (WITH commit-graph) baseline vs CDAT date fast-path & raw-byte prefilter
    let mut perf_note = String::new();
    if let Some(pg) = perf_gitgit_path() {
        let pe = open_ro(&pg);
        let pg_gix = gix::open(&pg).unwrap();
        let date_q = CommitQuery::parse("after:2020-01-01 before:2021-01-01").unwrap();
        let refs_pg = pe.log_refs().unwrap();
        let td0 = Instant::now();
        let mut dm_base = 0usize;
        pe.search_commits_with(
            &date_q,
            &LogScope::Head,
            refs_pg,
            SearchDates::default(),
            |b| {
                dm_base += b.matches.len();
                std::ops::ControlFlow::Continue(())
            },
            &Interrupt::new(),
        )
        .unwrap();
        let date_base_ms = ms(td0);

        let td1 = Instant::now();
        let graph = pg_gix.commit_graph_if_enabled().unwrap().unwrap();
        let mut dm_fast = 0usize;
        // 2020-01-01 = 1577836800, 2021-01-01 = 1609459200
        let h_pos = graph
            .lookup(gix::ObjectId::from(pe.head().unwrap().oid().unwrap()))
            .unwrap();
        let mut visited = vec![false; graph.num_commits() as usize];
        let mut stack = vec![h_pos.0];
        visited[h_pos.0 as usize] = true;
        while let Some(p) = stack.pop() {
            let c = graph.commit_at(gix::commitgraph::Position(p));
            let ts = c.committer_timestamp();
            if (1_577_836_800..1_609_459_200).contains(&ts) {
                dm_fast += 1;
            }
            for par in c.iter_parents() {
                if let Ok(gix::commitgraph::Position(pp)) = par
                    && !visited[pp as usize]
                {
                    visited[pp as usize] = true;
                    stack.push(pp);
                }
            }
        }
        let date_fast_ms = ms(td1);
        perf_note = format!(
            "perf-gitgit date range (after:2020-01-01 before:2021-01-01): base={date_base_ms:.1} ms ({dm_base}) -> CDAT-only={date_fast_ms:.2} ms ({dm_fast}) ({:.0}x)",
            date_base_ms / date_fast_ms
        );
    }

    println!("=== PROTO 3: GIT/GIT SEARCH WITHOUT COMMIT-GRAPH ===");
    println!(
        "Baseline (double-inflate ObjectTopo): first={base_first:.1} ms, 50th={base_50:.1} ms, whole={base_total:.1} ms ({base_matches} matches)"
    );
    println!(
        "Proto (single-pass streaming + raw):  first={proto_first:.2} ms, 50th={proto_50:.2} ms, whole={proto_total:.1} ms ({proto_matches} matches / {scanned} scanned)"
    );
    println!(
        "Speedups: first={:.0}x, 50th={:.0}x, whole={:.1}x",
        base_first / proto_first,
        base_50 / proto_50,
        base_total / proto_total
    );
    if !perf_note.is_empty() {
        println!("{perf_note}");
    }
}

// ============================================================================
// Prototype 4: Pure-Rust BIDX/BDAT Changed-Path Bloom Filter File History on T3!
// ============================================================================

fn murmur3_seeded_v2(seed: u32, data: &[u8]) -> u32 {
    const C1: u32 = 0xcc9e_2d51;
    const C2: u32 = 0x1b87_3593;
    let mut hash = seed;
    let (chunks, rem) = data.as_chunks::<4>();
    for ch in chunks {
        let mut k = u32::from_le_bytes(*ch);
        k = k.wrapping_mul(C1).rotate_left(15).wrapping_mul(C2);
        hash ^= k;
        hash = hash
            .rotate_left(13)
            .wrapping_mul(5)
            .wrapping_add(0xe654_6b64);
    }
    let mut k1 = 0u32;
    if rem.len() >= 3 {
        k1 ^= u32::from(rem[2]) << 16;
    }
    if rem.len() >= 2 {
        k1 ^= u32::from(rem[1]) << 8;
    }
    if !rem.is_empty() {
        k1 ^= u32::from(rem[0]);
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

struct BloomLayer {
    num_commits: u32,
    num_hashes: u32,
    hash_version: u32,
    bidx: Vec<u32>,
    bdat: Vec<u8>,
}

struct BloomChain {
    layers: Vec<BloomLayer>,
}

impl BloomChain {
    fn open(common_dir: &Path) -> Option<Self> {
        let info = common_dir.join("objects/info");
        let chain_path = info.join("commit-graphs/commit-graph-chain");
        let files: Vec<PathBuf> = if chain_path.exists() {
            std::fs::read_to_string(&chain_path)
                .ok()?
                .lines()
                .filter(|l| !l.trim().is_empty())
                .map(|h| info.join(format!("commit-graphs/graph-{}.graph", h.trim())))
                .collect()
        } else {
            let single = info.join("commit-graph");
            if !single.exists() {
                return None;
            }
            vec![single]
        };
        let mut layers = Vec::with_capacity(files.len());
        for f in files {
            let data = std::fs::read(&f).ok()?;
            if data.len() < 8 || &data[0..4] != b"CGPH" {
                return None;
            }
            let num_chunks = data[6] as usize;
            let mut bidx_range = None;
            let mut bdat_range = None;
            let mut oidf_range = None;
            for i in 0..num_chunks {
                let off = 8 + i * 12;
                let id = &data[off..off + 4];
                let start =
                    usize::try_from(u64::from_be_bytes(data[off + 4..off + 12].try_into().ok()?))
                        .ok()?;
                let end = usize::try_from(u64::from_be_bytes(
                    data[off + 16..off + 24].try_into().ok()?,
                ))
                .ok()?;
                match id {
                    b"OIDF" => oidf_range = Some(start..end),
                    b"BIDX" => bidx_range = Some(start..end),
                    b"BDAT" => bdat_range = Some(start..end),
                    _ => {}
                }
            }
            let oidf = &data[oidf_range?];
            let num_commits = u32::from_be_bytes(oidf[255 * 4..256 * 4].try_into().ok()?);
            let bidx_raw = &data[bidx_range?];
            let bdat_raw = &data[bdat_range?];
            if bdat_raw.len() < 12 {
                return None;
            }
            let hash_version = u32::from_be_bytes(bdat_raw[0..4].try_into().ok()?);
            let num_hashes = u32::from_be_bytes(bdat_raw[4..8].try_into().ok()?);
            let bidx: Vec<u32> = bidx_raw
                .as_chunks::<4>()
                .0
                .iter()
                .map(|c| u32::from_be_bytes(*c))
                .collect();
            layers.push(BloomLayer {
                num_commits,
                num_hashes,
                hash_version,
                bidx,
                bdat: bdat_raw[12..].to_vec(),
            });
        }
        Some(BloomChain { layers })
    }

    fn key_hashes(path: &[u8]) -> Vec<(u32, u32)> {
        // Git hashes every directory prefix and the full path (no leading/trailing slash)
        let mut keys = Vec::new();
        let trimmed = path.trim_with(|c| c == '/');
        for (i, &b) in trimmed.iter().enumerate() {
            if b == b'/' {
                let sub = &trimmed[..i];
                keys.push((
                    murmur3_seeded_v2(0x293a_e76f, sub),
                    murmur3_seeded_v2(0x7e64_6e2c, sub),
                ));
            }
        }
        keys.push((
            murmur3_seeded_v2(0x293a_e76f, trimmed),
            murmur3_seeded_v2(0x7e64_6e2c, trimmed),
        ));
        keys
    }

    /// Returns true if commit at global `pos` MAY have modified `path` vs its first parent.
    fn maybe_contains(&self, mut pos: u32, keys: &[(u32, u32)]) -> bool {
        for layer in &self.layers {
            if pos < layer.num_commits {
                if layer.hash_version != 1 && layer.hash_version != 2 {
                    return true;
                }
                let end = layer.bidx[pos as usize] as usize;
                let start = if pos == 0 {
                    0
                } else {
                    layer.bidx[pos as usize - 1] as usize
                };
                let slice = &layer.bdat[start..end];
                if slice.is_empty() || (slice.len() == 1 && slice[0] == 0x00) {
                    return false;
                }
                if slice.len() == 1 && slice[0] == 0xff {
                    return true; // truncated filter
                }
                let bit_len = u32::try_from(slice.len() * 8).unwrap_or(u32::MAX);
                for &(h0, h1) in keys {
                    for i in 0..layer.num_hashes {
                        let bit = h0.wrapping_add(i.wrapping_mul(h1)) % bit_len;
                        if (slice[(bit / 8) as usize] & (1u8 << (bit % 8))) == 0 {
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
}

/// Look up the blob/tree OID of `path` inside root tree `tree_id`.
fn tree_entry_oid(
    odb: &gix::OdbHandle,
    tree_id: gix::ObjectId,
    components: &[&[u8]],
    buf: &mut Vec<u8>,
) -> Option<gix::ObjectId> {
    let mut cur = tree_id;
    for (idx, &comp) in components.iter().enumerate() {
        let data = odb.try_find(&cur, buf).ok()??;
        if data.kind != gix::object::Kind::Tree {
            return None;
        }
        let tree = gix::objs::TreeRefIter::from_bytes(data.data, gix::hash::Kind::Sha1);
        let mut found = None;
        for entry in tree.flatten() {
            if entry.filename.as_bytes() == comp {
                found = Some(entry.oid.to_owned());
                break;
            }
        }
        cur = found?;
        if idx + 1 == components.len() {
            return Some(cur);
        }
    }
    Some(cur)
}

#[test]
#[ignore = "prototype benchmark"]
fn bloom_file_history_follow_on_t3() {
    let Some(path) = t3_path() else {
        println!("SKIP: LYCORIS_BENCH_REPO is not set");
        return;
    };
    let engine = open_ro(&path);
    let mut gix_repo = gix::open(&path).unwrap();
    gix_repo.object_cache_size_if_unset(32 * 1024 * 1024);
    let head = engine.head().unwrap().oid().unwrap();

    // Test on T3's largest TS file (same file as bench_t3code engine_file_log_follow!)
    let target_file = ".repos/effect/packages/effect/src/http-api/internal/httpApiScalar.ts";

    // Baseline: Repository::file_log(..., follow = true)
    let mut base_ms = Vec::new();
    let mut base_oids = Vec::new();
    for _ in 0..2 {
        let t = Instant::now();
        let mut oids = Vec::new();
        engine
            .file_log(
                BStr::new(target_file),
                head,
                true,
                |c| oids.push(c.oid),
                &Interrupt::new(),
            )
            .unwrap();
        base_oids = oids;
        base_ms.push(ms(t));
    }

    // Prototype: Bloom-filtered first-parent/DAG walk with rename detection only on file addition
    let mut proto_ms = Vec::new();
    let mut proto_oids = Vec::new();
    let mut bloom_probes = 0usize;
    let mut bloom_hits = 0usize;
    for _ in 0..4 {
        let t = Instant::now();
        let graph = gix_repo.commit_graph_if_enabled().unwrap().unwrap();
        let bloom = BloomChain::open(gix_repo.common_dir()).unwrap();
        let odb = gix_repo.objects.clone();

        let mut cur_path = BString::from(target_file);
        let mut keys = BloomChain::key_hashes(&cur_path);
        let mut comps: Vec<Vec<u8>> = cur_path.split(|&b| b == b'/').map(<[u8]>::to_vec).collect();
        let mut buf = Vec::with_capacity(64 * 1024);

        // Walk reachable commits from HEAD in commit-date order (like git log --follow)
        let mut seen = vec![false; graph.num_commits() as usize];
        let mut heap: BinaryHeap<(u64, u32)> = BinaryHeap::new();
        let h_pos = graph.lookup(gix::ObjectId::from(head)).unwrap().0;
        seen[h_pos as usize] = true;
        heap.push((
            graph
                .commit_at(gix::commitgraph::Position(h_pos))
                .committer_timestamp(),
            h_pos,
        ));

        let mut found = Vec::new();
        let mut probes = 0usize;
        let mut hits = 0usize;
        while let Some((_, pos)) = heap.pop() {
            let c = graph.commit_at(gix::commitgraph::Position(pos));
            let parents: Vec<u32> = c
                .iter_parents()
                .filter_map(|r| r.ok().map(|p| p.0))
                .collect();
            probes += 1;
            // For non-merges (single parent) and roots: Bloom filter encodes diff vs parent1!
            let should_check = if parents.len() <= 1 {
                bloom.maybe_contains(pos, &keys)
            } else {
                // For merges, follow TREESAME parent(s); Bloom filter checks diff vs parent1.
                // If Bloom says parent1 did NOT change path, path is TREESAME to parent1 -> follow only parent1!
                bloom.maybe_contains(pos, &keys)
            };
            if !should_check {
                if let Some(&p0) = parents.first()
                    && !seen[p0 as usize]
                {
                    seen[p0 as usize] = true;
                    heap.push((
                        graph
                            .commit_at(gix::commitgraph::Position(p0))
                            .committer_timestamp(),
                        p0,
                    ));
                }
                continue;
            }
            hits += 1;
            let comp_refs: Vec<&[u8]> = comps.iter().map(Vec::as_slice).collect();
            let cur_tree = c.root_tree_id().to_owned();
            let cur_blob = tree_entry_oid(&odb, cur_tree, &comp_refs, &mut buf);

            if parents.is_empty() {
                if cur_blob.is_some() {
                    found.push(Oid::from(c.id().to_owned()));
                }
                continue;
            }
            // Check TREESAME against parents
            let mut treesame_parent = None;
            let mut p0_blob = None;
            for (idx, &pp) in parents.iter().enumerate() {
                let pt = graph
                    .commit_at(gix::commitgraph::Position(pp))
                    .root_tree_id()
                    .to_owned();
                let pb = tree_entry_oid(&odb, pt, &comp_refs, &mut buf);
                if idx == 0 {
                    p0_blob = pb;
                }
                if pb == cur_blob {
                    treesame_parent = Some(pp);
                    break;
                }
            }
            if let Some(tp) = treesame_parent {
                if !seen[tp as usize] {
                    seen[tp as usize] = true;
                    heap.push((
                        graph
                            .commit_at(gix::commitgraph::Position(tp))
                            .committer_timestamp(),
                        tp,
                    ));
                }
                continue;
            }
            // Commit genuinely modified `cur_path`!
            let oid = Oid::from(c.id().to_owned());
            found.push(oid);
            // If file was ADDED here (present in cur, absent in p0), check for rename using
            // 1-to-D exact blob OID match first (O(changed trees), zero similarity matrix!),
            // only falling back to `-M` if deleted files exist and none matches `cur_blob` exactly.
            if let Some(target_blob) = cur_blob
                && p0_blob.is_none()
            {
                let p0_oid = Oid::from(
                    graph
                        .id_at(gix::commitgraph::Position(parents[0]))
                        .to_owned(),
                );
                let del_out = engine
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
                    .arg(p0_oid.to_string())
                    .arg(oid.to_string())
                    .background_read()
                    .run(&Interrupt::new())
                    .unwrap();
                let mut renamed_from = None;
                if !del_out.stdout.is_empty() {
                    let target_hex = target_blob.to_hex().to_string();
                    // `--raw -z` emits `:oldmode 000000 oldoid 000000... D\0path\0` pairs.
                    let mut parts = del_out.stdout.split(|&b| b == 0);
                    while let Some(meta) = parts.next() {
                        if meta.is_empty() {
                            break;
                        }
                        let Some(del_path) = parts.next() else {
                            break;
                        };
                        if meta.find(target_hex.as_bytes()).is_some() {
                            renamed_from = Some(BString::from(del_path));
                            break;
                        }
                    }
                    // Fallback to `-M` only for modified renames (non-identical blobs)
                    if renamed_from.is_none() {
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
                            .arg(p0_oid.to_string())
                            .arg(oid.to_string())
                            .background_read()
                            .run(&Interrupt::new())
                            .unwrap();
                        let mut parts = out.stdout.split(|&b| b == 0);
                        while let Some(st) = parts.next() {
                            if st.starts_with(b"R") || st.starts_with(b"C") {
                                let old_p = parts.next().unwrap_or_default();
                                let new_p = parts.next().unwrap_or_default();
                                if new_p == cur_path.as_slice() {
                                    renamed_from = Some(BString::from(old_p));
                                    break;
                                }
                            } else if !st.is_empty() {
                                let _ = parts.next();
                            }
                        }
                    }
                }
                if let Some(old_p) = renamed_from {
                    cur_path = old_p;
                    keys = BloomChain::key_hashes(&cur_path);
                    comps = cur_path.split(|&b| b == b'/').map(<[u8]>::to_vec).collect();
                } else {
                    // Truly added from scratch -> stop!
                    break;
                }
            }
            for &pp in &parents {
                if !seen[pp as usize] {
                    seen[pp as usize] = true;
                    heap.push((
                        graph
                            .commit_at(gix::commitgraph::Position(pp))
                            .committer_timestamp(),
                        pp,
                    ));
                }
            }
        }
        proto_oids = found;
        bloom_probes = probes;
        bloom_hits = hits;
        proto_ms.push(ms(t));
    }

    println!("=== PROTO 4: BLOOM-FILTERED FILE HISTORY --follow ON T3 ===");
    println!("File: {target_file}");
    println!(
        "Baseline `git log --follow`: {:.1} ms ({} commits)",
        median(base_ms.clone()),
        base_oids.len()
    );
    println!(
        "Proto Bloom+rename walker:   {:.2} ms ({} commits; {bloom_probes} probes, {bloom_hits} hits = {:.2}%)",
        median(proto_ms.clone()),
        proto_oids.len(),
        100.0 * f64::from(u32::try_from(bloom_hits).unwrap_or(u32::MAX))
            / f64::from(u32::try_from(bloom_probes.max(1)).unwrap_or(u32::MAX))
    );
    println!(
        "Speedup: {:.1}x  | Exact OID match with git: {}",
        median(base_ms) / median(proto_ms),
        base_oids == proto_oids
    );
    assert_eq!(
        base_oids, proto_oids,
        "Bloom walker must match git log --follow exactly"
    );
}
