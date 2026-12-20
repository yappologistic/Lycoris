//! The real-repository benchmark (opt-in): Lycoris over a large, busy team repository, by
//! default a clone of the T3 Code repository (about 56k commits, 6.2k remote-tracking
//! branches, 1.1k tags, 34k tracked files).
//!
//! Every test here is `#[ignore]`d and needs `LYCORIS_BENCH_REPO` naming the clone; `cargo
//! xtask bench-t3code` sets it up, runs the tests one at a time and prints the table. Each
//! test measures a group of steps and appends one JSON line per row to [`results_file`]:
//! the samples in milliseconds, the budget the row is held to (when one applies),
//! and the memory the step took (peak RSS above the RSS before it, `VmHWM` reset through
//! `/proc/self/clear_refs`).
//!
//! # The clone is never written
//!
//! Nothing here runs git in the clone or opens it with the engine. [`mirror`] builds a
//! private repository that reads exactly like it: the clone's object store as an alternate,
//! copies of its refs, `HEAD`, config, index and commit-graph, and its working tree copied
//! with `cp --reflink=always` (copy-on-write, so it costs almost no disk, and new inodes, so
//! no write can reach the clone's files). That needs the temporary directory on the clone's
//! file system; the xtask points `TMPDIR` under `target/`. The clone has no stashes, so the
//! mirror gets synthetic ones (commits and `git stash store`, no working-tree writes).
//!
//! # What is measured
//!
//! - `engine_*`: the `lycoris-git` reads the screens are built on (open, status, branches,
//!   tags, stashes, history pages and deep walks, the largest commits' diffs, the largest file
//!   diff, highlighting the largest file).
//! - `app_*`: the same through the real app in a test window (the deterministic executor runs
//!   background work inline, so wall time is the work): opening the repository, History's
//!   first page in every scope, revealing the 10,000th and 50,000th commit, the Branches and
//!   Stashes screens, the branch switcher and its filter, and the History detail of the
//!   largest commit.
//!
//! History's scopes each get two rows: the first rows drawn, which the speed budget is about,
//! and the screen settled, which adds the signature badges of the rows on screen. Those run
//! the verifier (gpg) once per signed commit after the rows are shown, so the settled row
//! follows how many signed commits the clone's last fetch put on top of a scope (a default
//! branch merged through GitHub is all signed commits), not the walk. The default scope
//! ("all branches, remote-only hidden") must draw its rows within
//! [`HIDDEN_OVER_SHOWN_MAX`] of "remote-only shown", which walks more tips.
//!
//! The test binary is a debug build unless the xtask runs with `--profile profiling`; the
//! budgets are written for optimised builds, so debug rows read high.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Instant;

use gpui::{Entity, TestAppContext, VisualTestContext};
use lycoris_app::Screen;
use lycoris_app::history::{HistoryScreen, Scope, Show};
use lycoris_git::{
    DiffRequest, DiffTarget, GitEnv, Interrupt, LogScope, Oid, Repository, RepositoryOptions,
    SignatureStatus,
};
use lycoris_testkit::TestRepo;
use serde_json::json;

use crate::support::{TestApp, active_model};

/// The variable naming the clone to measure.
const REPO_VAR: &str = "LYCORIS_BENCH_REPO";

/// How many synthetic stashes the mirror gets.
const STASHES: usize = 40;

/// The engine's history page size in these rows (the first 1,000 commits).
const PAGE: usize = 1_000;

/// How much longer the default History scope ("all branches", remote-only hidden) may take
/// to draw its first rows than "remote-only shown", as a factor and an allowance for timer
/// noise in milliseconds. Hiding the remote-only branches walks fewer tips (about 20 ms
/// against 40 ms for a 500-row page on the profiling build), so the default is never the
/// slower of the two unless something is computed per hidden branch or per row.
const HIDDEN_OVER_SHOWN_MAX: (f64, f64) = (1.5, 20.0);

/// How many of a scope's first rows the "signed" note of its settled row counts: more than
/// the rows on screen and the margin asked for with them.
const SIGNED_ROWS: usize = 150;

/// The clone named by [`REPO_VAR`], when set.
#[expect(
    clippy::disallowed_methods,
    reason = "the repository to measure is the caller's choice"
)]
pub(crate) fn source() -> Option<PathBuf> {
    std::env::var_os(REPO_VAR).map(PathBuf::from)
}

/// Where the rows go: one JSON object per line, appended by every test of this module.
pub(crate) fn results_file() -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("bench-t3code");
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("results.jsonl")
}

// ---------------------------------------------------------------------------------------
// The mirror

/// Runs `cp -a --reflink=always <sources…> <target>/`: a copy-on-write copy that fails
/// instead of falling back to a full copy.
#[expect(
    clippy::disallowed_methods,
    reason = "copying a tree is not a git operation; no lycoris-git wrapper applies"
)]
fn reflink(sources: &[PathBuf], target: &Path) {
    let output = std::process::Command::new("cp")
        .args(["-a", "--reflink=always", "-t"])
        .arg(target)
        .args(sources)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "cp --reflink=always failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// The mirror of the clone at `source`, built once per test process (the benches run one at
/// a time in one process; it is never written after it is built). Its temporary directory
/// outlives the process, so the xtask removes `TMPDIR` afterwards.
pub(crate) fn shared_mirror(source: &Path) -> &'static TestRepo {
    static MIRROR: std::sync::OnceLock<TestRepo> = std::sync::OnceLock::new();
    MIRROR.get_or_init(|| mirror(source))
}

/// A private repository that reads exactly like the clone at `source` (see the module docs),
/// with [`STASHES`] synthetic stashes. Never writes inside `source`.
pub(crate) fn mirror(source: &Path) -> TestRepo {
    use std::os::unix::fs::MetadataExt as _;

    let source = std::fs::canonicalize(source).unwrap();
    let git_dir = source.join(".git");
    assert!(
        git_dir.join("objects").is_dir(),
        "{} is not a non-bare clone with a .git directory",
        source.display()
    );
    let repo = TestRepo::new();
    let same_disk =
        std::fs::metadata(&source).unwrap().dev() == std::fs::metadata(repo.path()).unwrap().dev();
    assert!(
        same_disk,
        "the temporary directory ({}) is not on the clone's file system; set TMPDIR to a \
         directory beside it (cargo xtask bench-t3code does)",
        repo.path().display()
    );
    let ours = repo.path().join(".git");
    std::fs::write(
        ours.join("objects/info/alternates"),
        format!("{}\n", git_dir.join("objects").display()),
    )
    .unwrap();
    let graphs = git_dir.join("objects/info/commit-graphs");
    if graphs.is_dir() {
        reflink(&[graphs], &ours.join("objects/info"));
    }
    let single_graph = git_dir.join("objects/info/commit-graph");
    if single_graph.is_file() {
        reflink(&[single_graph], &ours.join("objects/info"));
    }
    for file in ["packed-refs", "HEAD", "config", "index", "info/exclude"] {
        let from = git_dir.join(file);
        if from.is_file() {
            std::fs::copy(&from, ours.join(file)).unwrap();
        }
    }
    let refs: Vec<PathBuf> = std::fs::read_dir(git_dir.join("refs"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    reflink(&refs, &ours.join("refs"));
    let tree: Vec<PathBuf> = std::fs::read_dir(&source)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.file_name().is_some_and(|name| name != ".git"))
        .collect();
    reflink(&tree, repo.path());
    // New inodes: let git record them, so status compares like the clone's.
    repo.git_output(&["update-index", "-q", "--refresh"]);
    add_stashes(&repo);
    repo
}

/// Stores [`STASHES`] stashes made of real history: stash `i` holds the change of
/// `HEAD~i` over `HEAD~(i+1)`, the way a stash of that work would look.
fn add_stashes(repo: &TestRepo) {
    for i in (0..STASHES).rev() {
        let base = repo.rev_parse(&format!("HEAD~{}", i + 1));
        let work_tree = repo.rev_parse(&format!("HEAD~{i}^{{tree}}"));
        let base_tree = repo.rev_parse(&format!("{base}^{{tree}}"));
        let index = repo.git(&["commit-tree", &base_tree, "-p", &base, "-m", "index"]);
        let message = format!("WIP on main: {} bench stash {i}", &base[..7]);
        let stash = repo.git(&[
            "commit-tree",
            &work_tree,
            "-p",
            &base,
            "-p",
            index.trim(),
            "-m",
            &message,
        ]);
        repo.git(&["stash", "store", "-m", &message, stash.trim()]);
    }
}

/// The engine options for `repo`: git configured only by the fixture home.
fn options(repo: &TestRepo) -> RepositoryOptions {
    RepositoryOptions {
        env: GitEnv::hermetic(repo.home()),
        ..RepositoryOptions::default()
    }
}

fn open(repo: &TestRepo) -> Repository {
    Repository::discover_with(repo.path(), options(repo)).unwrap()
}

// ---------------------------------------------------------------------------------------
// Measuring

/// A `kB` field of `/proc/self/status`.
fn proc_kb(field: &str) -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    status
        .lines()
        .find_map(|line| line.strip_prefix(field)?.strip_prefix(':'))
        .and_then(|value| value.trim().trim_end_matches("kB").trim().parse().ok())
        .unwrap()
}

#[expect(clippy::cast_precision_loss, reason = "kilobyte counts far below 2^52")]
fn megabytes(kb: u64) -> f64 {
    kb as f64 / 1024.0
}

/// The memory a step took: the peak RSS during it above the RSS before it, and that peak.
#[derive(Clone, Copy, Debug)]
struct Memory {
    delta_mb: f64,
    peak_mb: f64,
}

/// Runs `step` with the peak RSS reset first, returning its result and memory.
fn with_memory<T>(step: impl FnOnce() -> T) -> (T, Memory) {
    let before = proc_kb("VmRSS");
    // Writing 5 resets the peak RSS to the current RSS (proc(5), `clear_refs`).
    std::fs::write("/proc/self/clear_refs", "5").unwrap();
    let value = step();
    let peak = proc_kb("VmHWM");
    let memory = Memory {
        delta_mb: megabytes(peak.saturating_sub(before)),
        peak_mb: megabytes(peak),
    };
    (value, memory)
}

/// Milliseconds since `started`.
fn ms(started: Instant) -> f64 {
    started.elapsed().as_secs_f64() * 1_000.0
}

/// One measured row of the report.
struct Row {
    group: &'static str,
    name: String,
    samples: Vec<f64>,
    budget_ms: Option<f64>,
    memory: Memory,
    note: String,
}

impl Row {
    fn new(group: &'static str, name: impl Into<String>, samples: Vec<f64>, memory: Memory) -> Row {
        Row {
            group,
            name: name.into(),
            samples,
            budget_ms: None,
            memory,
            note: String::new(),
        }
    }

    fn budget(mut self, ms: f64) -> Row {
        self.budget_ms = Some(ms);
        self
    }

    fn note(mut self, note: impl Into<String>) -> Row {
        self.note = note.into();
        self
    }

    fn median(&self) -> f64 {
        let mut sorted = self.samples.clone();
        sorted.sort_by(f64::total_cmp);
        sorted.get(sorted.len() / 2).copied().unwrap_or(f64::NAN)
    }

    fn max(&self) -> f64 {
        self.samples.iter().copied().fold(f64::NAN, f64::max)
    }
}

/// Appends `rows` to [`results_file`] and prints them as a table.
fn report(rows: &[Row]) {
    use std::io::Write as _;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(results_file())
        .unwrap();
    let mut table = String::new();
    for row in rows {
        let line = json!({
            "group": row.group,
            "row": row.name,
            "samples_ms": row.samples,
            "median_ms": row.median(),
            "max_ms": row.max(),
            "budget_ms": row.budget_ms,
            "memory_delta_mb": row.memory.delta_mb,
            "memory_peak_mb": row.memory.peak_mb,
            "note": row.note,
            "profile": if cfg!(debug_assertions) { "debug" } else { "optimised" },
        });
        writeln!(file, "{line}").unwrap();
        let verdict = match row.budget_ms {
            Some(budget) if row.median() <= budget => format!("ok (≤ {budget} ms)"),
            Some(budget) => format!("OVER (≤ {budget} ms)"),
            None => String::new(),
        };
        writeln!(
            table,
            "{:<9} {:<58} {:>10.1} {:>10.1} {:>8.1} {:>8.1}  {verdict}  {}",
            row.group,
            row.name,
            row.median(),
            row.max(),
            row.memory.delta_mb,
            row.memory.peak_mb,
            row.note
        )
        .unwrap();
    }
    println!(
        "{:<9} {:<58} {:>10} {:>10} {:>8} {:>8}\n{table}",
        "group", "row", "median ms", "max ms", "+MB", "peak MB"
    );
}

/// Times `sample` `runs` times after one warm-up run; memory is the warm-up's.
fn timed(runs: usize, mut sample: impl FnMut()) -> (Vec<f64>, Memory) {
    let ((), memory) = with_memory(&mut sample);
    let samples = (0..runs)
        .map(|_| {
            let started = Instant::now();
            sample();
            ms(started)
        })
        .collect();
    (samples, memory)
}

/// Times `step` once, cold, with its memory.
fn once<T>(step: impl FnOnce() -> T) -> (T, Vec<f64>, Memory) {
    let started = Instant::now();
    let (value, memory) = with_memory(step);
    let elapsed = ms(started);
    (value, vec![elapsed], memory)
}

// ---------------------------------------------------------------------------------------
// What to diff: the largest commits and the largest single-file change

/// The commits of the current branch with the most changed lines (largest first, with their
/// line and file counts) and the largest single-file change (commit, path, lines). One `git
/// log --numstat` over the whole branch takes most of a minute, so the answer is cached
/// beside the results, keyed by `HEAD`.
struct Largest {
    commits: Vec<(Oid, u64, u64)>,
    file: (Oid, String, u64),
}

fn largest(repo: &TestRepo) -> Largest {
    let head = repo.rev_parse("HEAD");
    let cache = results_file().with_file_name(format!("largest-{head}.txt"));
    let text = std::fs::read_to_string(&cache).unwrap_or_else(|_| {
        let log = repo.git(&[
            "-c",
            "diff.renameLimit=0",
            "log",
            "--no-merges",
            "--no-renames",
            "--numstat",
            "--format=C %H",
            "HEAD",
        ]);
        let mut totals: Vec<(String, u64, u64)> = Vec::new();
        let mut biggest = (String::new(), String::new(), 0_u64);
        for line in log.lines() {
            if let Some(oid) = line.strip_prefix("C ") {
                totals.push((oid.to_owned(), 0, 0));
                continue;
            }
            let mut fields = line.splitn(3, '\t');
            let (Some(added), Some(removed), Some(path)) =
                (fields.next(), fields.next(), fields.next())
            else {
                continue;
            };
            let lines = added.parse::<u64>().unwrap_or(0) + removed.parse::<u64>().unwrap_or(0);
            if let Some(last) = totals.last_mut() {
                last.1 += lines;
                last.2 += 1;
                if lines > biggest.2 {
                    biggest = (last.0.clone(), path.to_owned(), lines);
                }
            }
        }
        totals.sort_by_key(|(_, lines, _)| std::cmp::Reverse(*lines));
        let mut text = String::new();
        for (oid, lines, files) in totals.iter().take(3) {
            writeln!(text, "commit {oid} {lines} {files}").unwrap();
        }
        writeln!(text, "file {} {} {}", biggest.0, biggest.2, biggest.1).unwrap();
        std::fs::write(&cache, &text).unwrap();
        text
    });
    let mut commits = Vec::new();
    let mut file = None;
    for line in text.lines() {
        let fields: Vec<&str> = line.splitn(4, ' ').collect();
        match fields.as_slice() {
            ["commit", oid, lines, files] => commits.push((
                oid.parse().unwrap(),
                lines.parse().unwrap(),
                files.parse().unwrap(),
            )),
            ["file", oid, lines, path] => {
                file = Some((
                    oid.parse().unwrap(),
                    (*path).to_owned(),
                    lines.parse().unwrap(),
                ));
            }
            _ => {}
        }
    }
    Largest {
        commits,
        file: file.unwrap(),
    }
}

/// Changed lines in a parsed diff, and its file count.
fn diff_size(diff: &lycoris_diff::Diff) -> (usize, usize) {
    let lines = diff
        .files
        .iter()
        .flat_map(lycoris_diff::FileDiff::hunks)
        .map(|hunk| hunk.lines.len())
        .sum();
    (lines, diff.files.len())
}

// ---------------------------------------------------------------------------------------
// Engine rows

/// The ceiling for listing every branch, or every ref's decoration, in an optimised build:
/// refs to commits the commit-graph lists resolve without reading objects (about 5–6 ms on
/// the clone's 7.5k refs; 42–50 ms when every ref read its object).
const REF_SCAN_BUDGET_MS: f64 = 10.0;

/// Opening, status (with `git status` as the reference), branches, tags, stashes.
#[test]
#[ignore = "needs LYCORIS_BENCH_REPO (cargo xtask bench-t3code)"]
fn engine_open_status_and_refs() {
    let source = source().expect(REPO_VAR);
    let (repo, build, build_memory) = once(|| shared_mirror(&source));
    let mut rows = vec![
        Row::new(
            "setup",
            "build the mirror (reflink copy + index refresh)",
            build,
            build_memory,
        )
        .note("not Lycoris: harness cost"),
    ];

    let (samples, memory) = timed(5, || drop(open(repo)));
    rows.push(Row::new("engine", "open (discover)", samples, memory));

    let engine = open(repo);
    let (samples, memory) = timed(5, || {
        std::hint::black_box(engine.status(&Interrupt::new()).unwrap());
    });
    let files = engine.status(&Interrupt::new()).unwrap();
    rows.push(
        Row::new(
            "engine",
            "status, 34k tracked files, clean",
            samples,
            memory,
        )
        .budget(300.0)
        .note(format!("{} entries", files.entries.len())),
    );
    let (git_samples, memory) = timed(5, || {
        repo.git(&[
            "--no-optional-locks",
            "status",
            "--porcelain=v2",
            "--untracked-files=all",
        ]);
    });
    rows.push(
        Row::new(
            "engine",
            "  reference: git status --porcelain=v2 -uall",
            git_samples,
            memory,
        )
        .note("status budget: ≤ 1.5× this"),
    );
    let (samples, memory) = timed(5, || {
        let engine = open(repo);
        std::hint::black_box(engine.status(&Interrupt::new()).unwrap());
    });
    rows.push(
        Row::new(
            "engine",
            "open + status (headless part of start → status)",
            samples,
            memory,
        )
        .budget(400.0),
    );

    let (samples, memory) = timed(5, || {
        std::hint::black_box(engine.head().unwrap());
    });
    rows.push(Row::new("engine", "head", samples, memory));
    let (samples, memory) = timed(5, || {
        std::hint::black_box(engine.branches().unwrap());
    });
    let branches = engine.branches().unwrap();
    rows.push(
        Row::new(
            "engine",
            "branches (local + remote-tracking)",
            samples,
            memory,
        )
        .budget(REF_SCAN_BUDGET_MS)
        .note(format!("{} branches", branches.len())),
    );
    let (samples, memory) = timed(5, || {
        std::hint::black_box(engine.tags().unwrap());
    });
    let tags = engine.tags().unwrap().len();
    rows.push(Row::new("engine", "tags", samples, memory).note(format!("{tags} tags")));
    let (samples, memory) = timed(5, || {
        std::hint::black_box(engine.log_refs().unwrap());
    });
    rows.push(
        Row::new(
            "engine",
            "ref decorations (log_refs: every branch and tag)",
            samples,
            memory,
        )
        .budget(REF_SCAN_BUDGET_MS)
        .note("what engine history walks and searches start with"),
    );
    let (samples, memory) = timed(5, || {
        std::hint::black_box(engine.stashes().unwrap());
    });
    let stashes = engine.stashes().unwrap().len();
    rows.push(Row::new("engine", "stashes", samples, memory).note(format!("{stashes} stashes")));
    let (samples, memory) = timed(5, || {
        std::hint::black_box(engine.recent_branches(10).unwrap());
    });
    rows.push(Row::new(
        "engine",
        "recent branches (HEAD reflog)",
        samples,
        memory,
    ));
    report(&rows);
    assert!(branches.len() > 1_000, "the clone has its remote branches");
    assert_eq!(stashes, STASHES);
}

/// History pages: the first 1,000 commits in each scope, and walking 10k and 50k commits.
#[test]
#[ignore = "needs LYCORIS_BENCH_REPO (cargo xtask bench-t3code)"]
fn engine_history() {
    let source = source().expect(REPO_VAR);
    let repo = shared_mirror(&source);
    let engine = open(repo);
    let mut rows = Vec::new();
    for (name, scope) in [
        ("current branch", LogScope::Head),
        ("local branches", LogScope::LocalBranches),
        ("all (every remote branch and tag)", LogScope::All),
    ] {
        let (samples, memory) = timed(5, || {
            let mut walk = engine.log_walk(&scope).unwrap();
            let page = walk.next_page(PAGE, &Interrupt::new()).unwrap();
            assert_eq!(page.commits.len(), PAGE);
        });
        rows.push(
            Row::new(
                "engine",
                format!("first 1,000 commits, {name}"),
                samples,
                memory,
            )
            .budget(150.0)
            .note("walk only; the graph is the app rows"),
        );
    }
    for (name, scope, depth) in [
        ("current branch", LogScope::Head, 10_000),
        ("all", LogScope::All, 10_000),
        ("all", LogScope::All, 50_000),
    ] {
        let ((last, total), samples, memory) = once(|| {
            let mut walk = engine.log_walk(&scope).unwrap();
            let mut total = 0;
            let mut last = 0.0;
            while total < depth {
                let started = Instant::now();
                let page = walk.next_page(PAGE, &Interrupt::new()).unwrap();
                last = ms(started);
                total += page.commits.len();
                if !page.has_more {
                    break;
                }
            }
            (last, total)
        });
        rows.push(
            Row::new(
                "engine",
                format!("walk to {depth} commits, {name}"),
                samples,
                memory,
            )
            .note(format!(
                "{total} read; last 1,000-page {last:.1} ms (deep-page budget 150)"
            )),
        );
    }
    report(&rows);
}

/// The diffs of the three largest commits, the largest single-file change, and highlighting
/// the largest source file of `HEAD`.
#[test]
#[ignore = "needs LYCORIS_BENCH_REPO (cargo xtask bench-t3code)"]
fn engine_diffs() {
    let source = source().expect(REPO_VAR);
    let repo = shared_mirror(&source);
    let engine = open(repo);
    let largest = largest(repo);
    let mut rows = Vec::new();
    for (oid, lines, files) in &largest.commits {
        let (diff, samples, memory) = once(|| {
            engine
                .diff(
                    &DiffRequest::new(DiffTarget::Commit(*oid)),
                    &Interrupt::new(),
                )
                .unwrap()
        });
        let (parsed_lines, parsed_files) = diff_size(&diff);
        drop(diff);
        rows.push(
            Row::new(
                "engine",
                format!("diff of commit {} (whole commit)", &oid.to_string()[..10]),
                samples,
                memory,
            )
            .note(format!(
                "numstat {lines} lines / {files} files; parsed {parsed_lines} rows / \
                 {parsed_files} files"
            )),
        );
    }
    let (oid, path, lines) = &largest.file;
    let (diff, samples, memory) = once(|| {
        engine
            .diff(
                &DiffRequest::new(DiffTarget::Commit(*oid)).paths([path.as_str()]),
                &Interrupt::new(),
            )
            .unwrap()
    });
    let (parsed_lines, _) = diff_size(&diff);
    rows.push(
        Row::new(
            "engine",
            "largest single-file diff (git + parse)",
            samples,
            memory,
        )
        .note(format!(
            "{path} @ {}: {lines} lines, {parsed_lines} rows",
            &oid.to_string()[..10]
        )),
    );
    let raw = repo.git(&[
        "diff",
        "--no-color",
        "--no-ext-diff",
        &format!("{oid}^"),
        &oid.to_string(),
        "--",
        path,
    ]);
    let (samples, memory) = timed(3, || {
        std::hint::black_box(lycoris_diff::parse(raw.as_bytes()));
    });
    rows.push(
        Row::new(
            "engine",
            "  parse only, largest single-file diff",
            samples,
            memory,
        )
        .budget(50.0 * f64::from(u32::try_from(parsed_lines.div_ceil(50_000)).unwrap()))
        .note("budget scaled from 50 ms per 50k lines"),
    );

    // The largest files of HEAD that have a grammar: the largest by bytes (often a file of a
    // few enormous lines), and the largest with ordinary lines (under 200 bytes on average).
    let listing = repo.git(&["ls-tree", "-r", "-l", "HEAD"]);
    let mut candidates: Vec<(u64, String, lycoris_syntax::Language)> = listing
        .lines()
        .filter_map(|line| {
            let (meta, path) = line.split_once('\t')?;
            let size: u64 = meta.split_whitespace().nth(3)?.parse().ok()?;
            let language = lycoris_syntax::Language::for_path(Path::new(path))?;
            Some((size, path.to_owned(), language))
        })
        .collect();
    candidates.sort_by_key(|(size, _, _)| std::cmp::Reverse(*size));
    let mut picked = Vec::new();
    for (size, path, language) in &candidates {
        let Ok(text) = std::fs::read(repo.path().join(path)) else {
            continue;
        };
        #[expect(
            clippy::naive_bytecount,
            reason = "a one-off count over one file; not worth a bytecount dependency"
        )]
        let line_count = text.iter().filter(|&&byte| byte == b'\n').count().max(1);
        let ordinary = text.len() / line_count < 200;
        let kind = if ordinary {
            "ordinary lines"
        } else {
            "long lines"
        };
        if picked.contains(&kind) {
            continue;
        }
        picked.push(kind);
        let (samples, memory) = timed(1, || {
            std::hint::black_box(lycoris_syntax::highlight(*language, &text));
        });
        rows.push(
            Row::new(
                "engine",
                format!("highlight the largest file of HEAD, {kind}"),
                samples,
                memory,
            )
            .budget(150.0 * f64::from(u32::try_from(line_count.div_ceil(5_000)).unwrap()))
            .note(format!(
                "{path}: {size} bytes, {line_count} lines; budget scaled from 150 ms per 5k lines"
            )),
        );
        if picked.len() == 2 {
            break;
        }
    }
    report(&rows);
}

// ---------------------------------------------------------------------------------------
// App rows

/// The History screen, once built.
fn history(app: &TestApp, cx: &mut VisualTestContext) -> Entity<HistoryScreen> {
    app.shell
        .read_with(cx, |shell, _| shell.screen_view(Screen::History))
        .and_then(|view| view.downcast::<HistoryScreen>().ok())
        .expect("the History screen was built")
}

/// Runs `step` in the app, then its tasks one at a time until `ready` holds (the frame that
/// shows it is drawn at the end of the task that made it so, as GPUI's test mode draws a
/// dirty window after every update), then the rest until everything it started has finished.
/// Returns the time to `ready` and the time to settled, each from the start.
///
/// The test executor runs one task at a time where the app runs several side by side, so
/// the time to `ready` can include a task the app would run beside it; it never includes
/// what starts after `ready` (a detail read, line counts).
fn in_app_until(
    cx: &mut VisualTestContext,
    step: impl FnOnce(&mut VisualTestContext),
    ready: impl Fn(&mut VisualTestContext) -> bool,
) -> (f64, f64, Memory) {
    let started = Instant::now();
    let mut first = None;
    let ((), memory) = with_memory(|| {
        step(cx);
        // Reads run git on threads outside the test executor: with nothing runnable the
        // executor has nothing to run meanwhile, so keep asking until `ready` or a minute
        // has passed.
        let deadline = Instant::now() + std::time::Duration::from_secs(60);
        while first.is_none() && Instant::now() < deadline {
            if ready(cx) {
                first = Some(ms(started));
            } else if !cx.executor().tick() {
                std::thread::yield_now();
            }
        }
        cx.run_until_parked();
    });
    let settled = ms(started);
    (first.unwrap_or(settled), settled, memory)
}

/// Runs `step` in the app and lets everything it started finish, timing both.
fn in_app(
    cx: &mut VisualTestContext,
    step: impl FnOnce(&mut VisualTestContext),
) -> (Vec<f64>, Memory) {
    let started = Instant::now();
    let ((), memory) = with_memory(|| {
        step(cx);
        cx.run_until_parked();
    });
    (vec![ms(started)], memory)
}

/// Opening the repository, History in every scope and deep, Branches, the switcher, Stashes,
/// and the History detail of the largest commit, through the real app.
#[gpui::test]
#[ignore = "needs LYCORIS_BENCH_REPO (cargo xtask bench-t3code)"]
fn app_screens(cx: &mut TestAppContext) {
    let source = source().expect(REPO_VAR);
    let repo = mirror(&source);
    let tenth_thousand: Oid = repo
        .git(&["rev-list", "--skip=9999", "-1", "HEAD"])
        .trim()
        .parse()
        .unwrap();
    let fiftieth_thousand: Oid = repo
        .git(&[
            "rev-list",
            "--topo-order",
            "--branches",
            "--remotes",
            "--tags",
            "HEAD",
            "--skip=49999",
            "-1",
        ])
        .trim()
        .parse()
        .unwrap();
    let largest = largest(&repo);
    let mut rows = Vec::new();

    let started = Instant::now();
    let ((app, cx), memory) = with_memory(|| TestApp::with(repo, cx));
    rows.push(
        Row::new(
            "app",
            "open the app over the repository (until settled)",
            vec![ms(started)],
            memory,
        )
        .note("includes status, branches and the Changes screen"),
    );

    // Split in two: the rows on screen, which the budget is about, and
    // the whole screen settled, HEAD's detail (files, first diff, line counts) included.
    let (drawn, settled, memory) = in_app_until(
        cx,
        // Through the window: the test context's `dispatch_action` runs until parked.
        |cx| cx.update(|window, cx| window.dispatch_action(Box::new(Show), cx)),
        |cx| {
            let screen = app
                .shell
                .read_with(cx, |shell, _| shell.screen_view(Screen::History))
                .and_then(|view| view.downcast::<HistoryScreen>().ok());
            screen.is_some_and(|screen| screen.read_with(cx, HistoryScreen::shown_rows) > 0)
        },
    );
    let screen = history(&app, cx);
    let shown = screen.read_with(cx, HistoryScreen::shown_rows);
    rows.push(
        Row::new(
            "app",
            "History first rows drawn, current branch (+ graph)",
            vec![drawn],
            memory,
        )
        .budget(150.0)
        .note(format!("{shown} rows loaded")),
    );
    rows.push(
        Row::new(
            "app",
            "History first page and HEAD's detail settled",
            vec![settled],
            memory,
        )
        .note("rows, then the detail's files, first diff and line counts"),
    );
    // Each scope's rows (budgeted), then the screen settled with the signature badges of
    // the rows on screen (module docs).
    let mut drawn_by_scope = Vec::new();
    for (name, scope, remote_only) in [
        ("local branches", Scope::Local, None),
        (
            "all branches, remote-only hidden (default)",
            Scope::All,
            None,
        ),
        ("all branches, remote-only shown", Scope::All, Some(true)),
    ] {
        let (drawn, settled, memory) = in_app_until(
            cx,
            |cx| {
                cx.update(|_, cx| {
                    screen.update(cx, |screen, cx| {
                        screen.set_scope(scope, cx);
                        if let Some(shown) = remote_only {
                            screen.set_remote_only(shown, cx);
                        }
                    });
                });
            },
            |cx| {
                screen.read_with(cx, |screen, cx| {
                    !screen.is_loading(cx) && screen.shown_rows(cx) > 0
                })
            },
        );
        let shown = screen.read_with(cx, HistoryScreen::shown_rows);
        let signed = signed_rows(&screen, cx);
        rows.push(
            Row::new(
                "app",
                format!("History first rows drawn, {name}"),
                vec![drawn],
                memory,
            )
            .budget(150.0)
            .note(format!("{shown} rows loaded")),
        );
        rows.push(
            Row::new(
                "app",
                format!("History {name}, settled with the signatures on screen"),
                vec![settled],
                memory,
            )
            .note(format!(
                "{signed} of the first {SIGNED_ROWS} rows signed (verifier runs)"
            )),
        );
        drawn_by_scope.push(drawn);
    }

    // Deep: the 10,000th commit of the current branch, the 50,000th of everything.
    for (name, scope, remote_only, target) in [
        (
            "10,000th commit, current branch",
            Scope::Current,
            false,
            tenth_thousand,
        ),
        (
            "50,000th commit, all with remote-only",
            Scope::All,
            true,
            fiftieth_thousand,
        ),
    ] {
        cx.update(|_, cx| {
            screen.update(cx, |screen, cx| {
                screen.set_scope(scope, cx);
                if remote_only {
                    screen.set_remote_only(true, cx);
                }
            });
        });
        cx.run_until_parked();
        let (samples, memory) = in_app(cx, |cx| {
            cx.update(|window, cx| {
                screen.update(cx, |screen, cx| screen.select_commit(target, window, cx));
            });
        });
        let selected = screen.read_with(cx, HistoryScreen::selected_commits);
        let loaded = screen.read_with(cx, |screen, cx| screen.loaded_commits(cx).len());
        rows.push(
            Row::new("app", format!("reveal the {name}"), samples, memory).note(format!(
                "{loaded} rows loaded; selected: {}",
                selected == [target]
            )),
        );
    }

    // The History detail of the largest commit: its files and first diff.
    if let Some((oid, lines, files)) = largest.commits.first().copied() {
        cx.update(|_, cx| screen.update(cx, |screen, cx| screen.set_scope(Scope::Current, cx)));
        cx.run_until_parked();
        let (samples, memory) = in_app(cx, |cx| {
            cx.update(|window, cx| {
                screen.update(cx, |screen, cx| screen.select_commit(oid, window, cx));
            });
        });
        let listed = screen.read_with(cx, |screen, cx| screen.detail_files(cx).map(|f| f.len()));
        rows.push(
            Row::new(
                "app",
                "History detail of the largest commit",
                samples,
                memory,
            )
            .note(format!(
                "{lines} lines / {files} files; detail lists {listed:?} files"
            )),
        );
    }

    let (samples, memory) = in_app(cx, |cx| {
        app.shell.update_in(cx, |shell, window, cx| {
            shell.navigate(Screen::Branches, window, cx);
        });
    });
    rows.push(Row::new(
        "app",
        "Branches screen (6.2k remote branches)",
        samples,
        memory,
    ));
    let (samples, memory) = in_app(cx, |cx| cx.simulate_keystrokes("ctrl-b"));
    let opened = cx.debug_bounds("branch-switcher").is_some();
    rows.push(
        Row::new("app", "branch switcher opens (Ctrl+B)", samples, memory)
            .note(format!("drawn: {opened}")),
    );
    let (samples, memory) = in_app(cx, |cx| cx.simulate_keystrokes("f i x"));
    rows.push(
        Row::new(
            "app",
            "branch switcher filter, three keystrokes",
            samples,
            memory,
        )
        .note("per keystroke budget ≤ 50 ms (go-to row)"),
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    let (samples, memory) = in_app(cx, |cx| {
        app.shell.update_in(cx, |shell, window, cx| {
            shell.navigate(Screen::Stashes, window, cx);
        });
    });
    rows.push(Row::new(
        "app",
        "Stashes screen (40 stashes)",
        samples,
        memory,
    ));
    report(&rows);

    let [_, hidden, shown] = drawn_by_scope[..] else {
        panic!("three History scopes measured: {drawn_by_scope:?}");
    };
    let (factor, allowance) = HIDDEN_OVER_SHOWN_MAX;
    assert!(
        hidden <= shown * factor + allowance,
        "History's default scope drew its first rows in {hidden:.1} ms, against {shown:.1} ms \
         with the remote-only branches shown (at most ×{factor} + {allowance} ms)"
    );
}

/// How many of the first [`SIGNED_ROWS`] rows of `screen` the model holds a signed status for:
/// the verifier runs a settled History row includes (unsigned commits cost no run).
fn signed_rows(screen: &Entity<HistoryScreen>, cx: &mut VisualTestContext) -> usize {
    let commits = screen.read_with(cx, HistoryScreen::loaded_commits);
    let Some(model) = active_model(cx) else {
        return 0;
    };
    model.read_with(cx, |model, _| {
        commits
            .iter()
            .take(SIGNED_ROWS)
            .filter(|oid| {
                model
                    .signature_status(**oid)
                    .is_some_and(|known| matches!(known.status, SignatureStatus::Signed(_)))
            })
            .count()
    })
}

// ---------------------------------------------------------------------------------------
// Blame, file history and line history

/// The variable naming a full (not blobless) clone of git/git for the `engine_gitgit_*`
/// rows. Without it those tests do nothing: blame needs file contents the T3 xtask run
/// does not provide.
const GITGIT_VAR: &str = "LYCORIS_BENCH_GITGIT";

/// Runs `git <args>` in `dir` through the engine's process runner and returns how long it
/// took: git's own time for the same read, output drained and thrown away.
fn git_ms(dir: &Path, env: &GitEnv, args: &[&str]) -> f64 {
    let started = Instant::now();
    let output = lycoris_git::GitCommand::new(dir)
        .args(args)
        .background_read()
        .env(env)
        .on_stdout(|_| {})
        .run(&Interrupt::new())
        .unwrap();
    assert!(output.success(), "git {args:?} failed");
    ms(started)
}

/// The median of `runs` runs of `sample`.
fn median_of(runs: usize, mut sample: impl FnMut() -> f64) -> f64 {
    let mut samples: Vec<f64> = (0..runs).map(|_| sample()).collect();
    samples.sort_by(f64::total_cmp);
    samples.get(samples.len() / 2).copied().unwrap_or(f64::NAN)
}

/// The blame rows for `path` at `at`: reading the text, the first chunk, the whole blame
/// (held to 1.2 × `git blame --incremental` for the same file), and the chunk count.
fn blame_rows(
    group: &'static str,
    what: &str,
    engine: &Repository,
    dir: &Path,
    env: &GitEnv,
    at: Oid,
    path: &str,
) -> Vec<Row> {
    use bstr::{BStr, ByteSlice as _};
    let path_bytes = BStr::new(path);
    let mut lines = 0;
    let (samples, memory) = timed(5, || {
        let lycoris_git::BlameFile::Text(text) = engine.blame_file(path_bytes, at).unwrap() else {
            panic!("{path} is not a text file at {at}");
        };
        lines = text.find_iter(b"\n").count();
    });
    let mut rows = vec![
        Row::new(
            group,
            format!("blame {what}: read the text"),
            samples,
            memory,
        )
        .budget(50.0)
        .note(format!("{path}, {lines} lines; what the first frame draws")),
    ];

    let at_text = at.to_string();
    let git = median_of(3, || {
        git_ms(dir, env, &["blame", "--incremental", &at_text, "--", path])
    });
    let mut first = Vec::new();
    let mut chunks = 0;
    let (whole, memory) = timed(3, || {
        let started = Instant::now();
        let mut first_at = None;
        chunks = 0;
        let outcome = engine
            .blame(
                path_bytes,
                at,
                |_| {
                    first_at.get_or_insert_with(|| ms(started));
                    chunks += 1;
                },
                &Interrupt::new(),
            )
            .unwrap();
        assert_eq!(outcome, lycoris_git::BlameOutcome::Done);
        first.push(first_at.unwrap_or(f64::NAN));
    });
    // `timed` runs one warm-up first: its first-chunk sample is not one of the three.
    let first: Vec<f64> = first.into_iter().skip(1).collect();
    rows.push(
        Row::new(group, format!("blame {what}: first chunk"), first, memory)
            .budget(150.0)
            .note("from the call to the first chunk in the sink"),
    );
    rows.push(
        Row::new(group, format!("blame {what}: complete"), whole, memory)
            .budget(git * 1.2)
            .note(format!(
                "{chunks} chunks; git blame --incremental alone {git:.1} ms (budget 1.2×)"
            )),
    );
    rows
}

/// The file history rows for `path` from `at`: the first 50 commits with `--follow`, the
/// whole list (held to 1.2 × `git log --follow --format=%H`), and the history of its first
/// 20 lines beside `git log -L`.
fn file_log_rows(
    group: &'static str,
    what: &str,
    engine: &Repository,
    dir: &Path,
    env: &GitEnv,
    at: Oid,
    path: &str,
) -> Vec<Row> {
    use bstr::BStr;
    let path_bytes = BStr::new(path);
    let at_text = at.to_string();
    let mut rows = Vec::new();

    let mut seen = 0;
    let (samples, memory) = timed(3, || {
        let interrupt = Interrupt::new();
        seen = 0;
        // Fifty rows are a screenful: stop git there, as closing the sheet would.
        let result = engine.file_log(
            path_bytes,
            at,
            true,
            |_| {
                seen += 1;
                if seen == 50 {
                    interrupt.interrupt();
                }
            },
            &interrupt,
        );
        assert!(result.is_ok() || seen >= 50, "{result:?}");
    });
    rows.push(
        Row::new(
            group,
            format!("file history {what}: first 50 rows (--follow)"),
            samples,
            memory,
        )
        .budget(150.0)
        .note(format!("{path}; {seen} rows, then git is interrupted")),
    );

    let git = median_of(3, || {
        git_ms(
            dir,
            env,
            &["log", "--follow", "--format=%H", &at_text, "--", path],
        )
    });
    let mut count = 0;
    let (samples, memory) = timed(3, || {
        count = 0;
        let outcome = engine
            .file_log(path_bytes, at, true, |_| count += 1, &Interrupt::new())
            .unwrap();
        assert_eq!(outcome, lycoris_git::FileLogOutcome::Done);
    });
    rows.push(
        Row::new(
            group,
            format!("file history {what}: whole list (--follow)"),
            samples,
            memory,
        )
        .budget(git * 1.2)
        .note(format!(
            "{count} commits; git log --follow --format=%H alone {git:.1} ms (budget 1.2×)"
        )),
    );

    let range = format!("-L1,20:{path}");
    let git = median_of(3, || {
        git_ms(dir, env, &["log", &range, "-s", "--format=%H", &at_text])
    });
    let mut count = 0;
    let (samples, memory) = timed(3, || {
        count = 0;
        let outcome = engine
            .line_log(path_bytes, at, 1..=20, |_| count += 1, &Interrupt::new())
            .unwrap();
        assert_eq!(outcome, lycoris_git::FileLogOutcome::Done);
    });
    rows.push(
        Row::new(
            group,
            format!("line history {what}: lines 1-20, whole list"),
            samples,
            memory,
        )
        .note(format!(
            "{count} commits; git log -L1,20 -s alone {git:.1} ms (ours also reads each \
             commit's path from the patch headers)"
        )),
    );
    rows
}

/// The largest `.ts` or `.tsx` file of `HEAD` by size, with its size in bytes.
fn largest_ts(repo: &TestRepo) -> (String, u64) {
    let listing = repo.git(&["ls-tree", "-r", "-l", "HEAD"]);
    listing
        .lines()
        .filter_map(|line| {
            let (meta, path) = line.split_once('\t')?;
            let size = meta.split_whitespace().nth(3)?.parse::<u64>().ok()?;
            let source = Path::new(path)
                .extension()
                .is_some_and(|extension| extension == "ts" || extension == "tsx");
            // Generated declaration files are huge and nobody blames them.
            (source && !path.ends_with(".d.ts")).then(|| (path.to_owned(), size))
        })
        .max_by_key(|(_, size)| *size)
        .expect("the clone has TypeScript sources")
}

/// Blame of the largest TypeScript file of `HEAD`: text, first chunk, complete, beside
/// `git blame --incremental`.
#[test]
#[ignore = "needs LYCORIS_BENCH_REPO (cargo xtask bench-t3code)"]
fn engine_blame_largest_ts() {
    let source = source().expect(REPO_VAR);
    let repo = shared_mirror(&source);
    let engine = open(repo);
    let env = GitEnv::hermetic(repo.home());
    let head: Oid = repo.rev_parse("HEAD").parse().unwrap();
    let (path, _) = largest_ts(repo);
    report(&blame_rows(
        "engine",
        "largest .ts",
        &engine,
        repo.path(),
        &env,
        head,
        &path,
    ));
}

/// File history with `--follow` and line history of the largest TypeScript file of `HEAD`,
/// beside `git log`.
#[test]
#[ignore = "needs LYCORIS_BENCH_REPO (cargo xtask bench-t3code)"]
fn engine_file_log_follow() {
    let source = source().expect(REPO_VAR);
    let repo = shared_mirror(&source);
    let engine = open(repo);
    let env = GitEnv::hermetic(repo.home());
    let head: Oid = repo.rev_parse("HEAD").parse().unwrap();
    let (path, _) = largest_ts(repo);
    report(&file_log_rows(
        "engine",
        "largest .ts",
        &engine,
        repo.path(),
        &env,
        head,
        &path,
    ));
}

/// The blame sheet over the largest TypeScript file, through the real app: the text shown,
/// then the gutter complete.
#[gpui::test]
#[ignore = "needs LYCORIS_BENCH_REPO (cargo xtask bench-t3code)"]
fn app_blame_first_chunk(cx: &mut TestAppContext) {
    use lycoris_app::blame::BlameSheet;

    let source = source().expect(REPO_VAR);
    let repo = mirror(&source);
    let (path, _) = largest_ts(&repo);
    let (app, cx) = TestApp::with(repo, cx);
    let sheet = |cx: &mut VisualTestContext| {
        app.shell
            .read_with(cx, |shell, _| shell.dialog().cloned())
            .and_then(|view| view.downcast::<BlameSheet>().ok())
    };
    let opened = path.clone();
    let (text, settled, memory) = in_app_until(
        cx,
        |cx| {
            cx.update(|_, cx| lycoris_app::blame::open(opened, None, None, cx));
        },
        |cx| sheet(cx).is_some_and(|sheet| sheet.read_with(cx, |sheet, _| sheet.has_text())),
    );
    let sheet = sheet(cx).expect("the blame sheet is open");
    let (lines, chunks, batches, done) = sheet.read_with(cx, |sheet, cx| {
        (
            sheet.code().read(cx).line_count(),
            sheet.chunk_count(),
            sheet.batches_applied(),
            sheet.is_done(),
        )
    });
    assert!(done, "the blame finished");
    report(&[
        Row::new(
            "app",
            "blame sheet, largest .ts: text drawn",
            vec![text],
            memory,
        )
        .budget(50.0)
        .note(format!("{path}, {lines} lines; before any chunk")),
        Row::new(
            "app",
            "blame sheet, largest .ts: gutter complete",
            vec![settled],
            memory,
        )
        .note(format!(
            "{chunks} chunks in {batches} batches; the test executor runs git to its end \
             before the first batch, so the first chunk is the engine row"
        )),
    ]);
}

/// The head of the T3 Code change with the most files (2,491), read as a pull
/// request against its parent.
const LARGEST_PR_HEAD: &str = "c4c0b716c2e144c3f8a0ddedd4dbe8a0d19fd616";

/// The pull request Files tab over the clone for [`LARGEST_PR_HEAD`]: the file
/// list drawn and the tab settled (first diff shown, line counts in). Each run builds a new
/// tab; the first is cold for the repository model's caches, the others are what opening the
/// tab again costs.
#[gpui::test]
#[ignore = "needs LYCORIS_BENCH_REPO (cargo xtask bench-t3code)"]
fn app_pull_files_largest_pr(cx: &mut TestAppContext) {
    use std::cell::RefCell;

    use gpui::AppContext as _;
    use lycoris_app::pull_request_list::detail::files::{CommitRange, PullFilesView};

    let source = source().expect(REPO_VAR);
    let repo = mirror(&source);
    let base = repo.rev_parse(&format!("{LARGEST_PR_HEAD}^"));
    let t3code = lycoris_git::RemoteRepo {
        host: "github.com".to_owned(),
        owner: "pingdotgg".to_owned(),
        name: "t3code".to_owned(),
    };
    let (_app, cx) = TestApp::with(repo, cx);
    let mut rows = Vec::new();
    for run in 0..4 {
        let built: RefCell<Option<Entity<PullFilesView>>> = RefCell::new(None);
        let open = |cx: &mut VisualTestContext| {
            let tab = cx.update(|window, cx| {
                cx.new(|cx| {
                    let mut tab =
                        PullFilesView::for_pull(t3code.clone(), 1, CommitRange::All, window, cx);
                    tab.set_head("PR_1", LARGEST_PR_HEAD, "main", &base, 2_491, cx);
                    tab.set_shown(true, cx);
                    tab
                })
            });
            *built.borrow_mut() = Some(tab);
        };
        let listed = |cx: &mut VisualTestContext| {
            let tab = built.borrow().clone();
            tab.is_some_and(|tab| {
                tab.read_with(cx, |tab, _| tab.is_local() && !tab.entries().is_empty())
            })
        };
        let (list, settled, memory) = in_app_until(cx, open, listed);
        let tab = built.borrow().clone().expect("the tab was built");
        let (files, lines, diff_shown) = tab.read_with(cx, |tab, cx| {
            (
                tab.entries().len(),
                tab.entries()
                    .iter()
                    .map(|entry| entry.additions + entry.deletions)
                    .sum::<u64>(),
                tab.diff_view(cx).read(cx).file().is_some(),
            )
        });
        assert!(
            tab.read_with(cx, |tab, _| tab.is_local()),
            "the clone's list"
        );
        assert_eq!(files, 2_491, "every file of the change is listed");
        assert!(diff_shown, "the first file's diff is shown");
        let when = if run == 0 { "cold" } else { "again" };
        rows.push(
            Row::new(
                "app",
                format!("PR Files tab, largest PR: list drawn ({when})"),
                vec![list],
                memory,
            )
            .note(format!("{files} files, {lines} lines changed")),
        );
        rows.push(Row::new(
            "app",
            format!("PR Files tab, largest PR: settled ({when})"),
            vec![settled],
            memory,
        ));
    }
    report(&rows);
}

/// The engine over the git/git clone named by [`GITGIT_VAR`], opened where it is (reads
/// only, no optional locks) with a throwaway home.
fn gitgit() -> Option<(Repository, PathBuf, GitEnv, Oid, tempfile::TempDir)> {
    #[expect(
        clippy::disallowed_methods,
        reason = "the repository to measure is the caller's choice"
    )]
    let path = PathBuf::from(std::env::var_os(GITGIT_VAR)?);
    let home = tempfile::tempdir().unwrap();
    let env = GitEnv::hermetic(home.path());
    let engine = Repository::discover_with(
        &path,
        RepositoryOptions {
            env: env.clone(),
            ..RepositoryOptions::default()
        },
    )
    .unwrap();
    let head = engine.head().unwrap().oid().expect("git/git has commits");
    Some((engine, path, env, head, home))
}

/// Blame of git/git's `sequencer.c` (about 7,000 lines, 1,000 commits), beside
/// `git blame --incremental`.
#[test]
#[ignore = "needs LYCORIS_BENCH_GITGIT, a full clone of git/git"]
fn engine_gitgit_blame() {
    let Some((engine, path, env, head, _home)) = gitgit() else {
        println!("{GITGIT_VAR} is not set: skipped");
        return;
    };
    report(&blame_rows(
        "gitgit",
        "sequencer.c",
        &engine,
        &path,
        &env,
        head,
        "sequencer.c",
    ));
}

/// File history of git/git's `builtin/log.c` (renamed from `builtin-log.c`) and of
/// `sequencer.c`, with `--follow`, beside `git log`.
#[test]
#[ignore = "needs LYCORIS_BENCH_GITGIT, a full clone of git/git"]
fn engine_gitgit_file_log() {
    let Some((engine, path, env, head, _home)) = gitgit() else {
        println!("{GITGIT_VAR} is not set: skipped");
        return;
    };
    let mut rows = file_log_rows(
        "gitgit",
        "builtin/log.c",
        &engine,
        &path,
        &env,
        head,
        "builtin/log.c",
    );
    rows.extend(file_log_rows(
        "gitgit",
        "sequencer.c",
        &engine,
        &path,
        &env,
        head,
        "sequencer.c",
    ));
    report(&rows);
}

/// Cherry-picking the ten newest non-merge commits of `HEAD` onto a branch that is
/// not checked out (`Repository::pick_onto`: `merge-tree`, `commit-tree`, one leased
/// `update-ref`), on a private mirror of its own because it writes a ref. The branch starts
/// at the parent of the oldest of the ten, so on a linear history every pick applies; the
/// row's note says how the run ended and that no tracked file was touched.
#[test]
#[ignore = "needs LYCORIS_BENCH_REPO (cargo xtask bench-t3code)"]
fn engine_pick_onto_10() {
    let source = source().expect(REPO_VAR);
    // Not the shared mirror: this bench moves a ref.
    let repo = mirror(&source);
    let engine = open(&repo);
    let newest: Vec<Oid> = repo
        .git(&[
            "rev-list",
            "--no-merges",
            "--first-parent",
            "-n",
            "10",
            "HEAD",
        ])
        .lines()
        .map(|line| line.parse().unwrap())
        .collect();
    let oldest = newest.last().copied().expect("the clone has commits");
    let base = repo.rev_parse(&format!("{oldest}^"));
    let reset = || {
        repo.git(&["update-ref", "refs/heads/lycoris-bench-onto", &base]);
    };
    let index = repo.path().join(".git/index");
    let index_before = std::fs::metadata(&index).unwrap().modified().unwrap();
    let head_before = repo.rev_parse("HEAD");

    let mut outcome = None;
    let (samples, memory) = timed(5, || {
        reset();
        outcome = Some(
            engine
                .pick_onto(&newest, "lycoris-bench-onto".into(), false)
                .unwrap(),
        );
    });
    let note = match outcome {
        Some(lycoris_git::PickOntoOutcome::Done { picked, .. }) => {
            format!("{picked} of {} commits picked", newest.len())
        }
        Some(lycoris_git::PickOntoOutcome::Conflicts { paths, .. }) => {
            format!(
                "stopped on conflicts in {} files (no ref moved)",
                paths.len()
            )
        }
        other => format!("{other:?}"),
    };
    assert_eq!(repo.rev_parse("HEAD"), head_before, "HEAD is untouched");
    assert_eq!(
        std::fs::metadata(&index).unwrap().modified().unwrap(),
        index_before,
        "the index is untouched"
    );
    // The samples include the `update-ref` that puts the branch back (one git process).
    report(&[Row::new(
        "engine",
        "pick_onto: 10 commits onto another branch",
        samples,
        memory,
    )
    .note(format!(
        "{note}; checkout untouched; includes one update-ref to reset"
    ))]);
}
// ---------------------------------------------------------------------------------------
// History search and compare

/// The search rows for `text` in `HEAD`'s history: the first match, the 50th (≤ 150 ms) and
/// the whole scan, held to 1.2 × `git <oracle>` (and to `cap` when given), with git's time.
fn search_rows(
    group: &'static str,
    what: &str,
    engine: &Repository,
    dir: &Path,
    env: &GitEnv,
    text: &str,
    oracle: &[&str],
    cap: Option<f64>,
) -> Vec<Row> {
    let query = lycoris_git::CommitQuery::parse(text).unwrap();
    let mut first = Vec::new();
    let mut fiftieth = Vec::new();
    let mut matches = 0;
    let (samples, memory) = timed(3, || {
        let started = Instant::now();
        let mut found = 0usize;
        let mut at_first = f64::NAN;
        let mut at_fiftieth = f64::NAN;
        engine
            .search_commits(
                &query,
                &LogScope::Head,
                |batch| {
                    found += batch.matches.len();
                    if found > 0 && at_first.is_nan() {
                        at_first = ms(started);
                    }
                    if found >= 50 && at_fiftieth.is_nan() {
                        at_fiftieth = ms(started);
                    }
                    std::ops::ControlFlow::Continue(())
                },
                &Interrupt::new(),
            )
            .unwrap();
        first.push(at_first);
        fiftieth.push(at_fiftieth);
        matches = found;
    });
    // The first sample of each is the warm-up's.
    first.remove(0);
    fiftieth.remove(0);
    let git = median_of(3, || git_ms(dir, env, oracle));
    let budget = cap.map_or(1.2 * git, |cap| cap.min(1.2 * git));
    let mut rows = vec![Row::new(
        group,
        format!("search {what}: first match"),
        first,
        memory,
    )];
    // A search with fewer than 50 matches has no 50th to time.
    if matches >= 50 {
        rows.push(
            Row::new(
                group,
                format!("search {what}: 50th match"),
                fiftieth,
                memory,
            )
            .budget(150.0),
        );
    }
    rows.push(
        Row::new(group, format!("search {what}: whole scan"), samples, memory)
            .budget(budget)
            .note(format!(
                "{matches} matches; git {} {git:.0} ms",
                oracle.join(" ")
            )),
    );
    rows
}

/// Message and author search over the T3 mirror and, with [`GITGIT_VAR`], git/git.
#[test]
#[ignore = "needs LYCORIS_BENCH_REPO (cargo xtask bench-t3code)"]
fn engine_search_message() {
    let mut rows = Vec::new();
    if let Some(source) = source() {
        let repo = shared_mirror(&source);
        let engine = open(repo);
        let env = GitEnv::hermetic(repo.home());
        rows.extend(search_rows(
            "engine",
            "T3 \"fix\"",
            &engine,
            repo.path(),
            &env,
            "fix",
            &["log", "-i", "--grep=fix", "--format=%H", "HEAD"],
            Some(1_000.0),
        ));
    }
    if let Some((engine, path, env, _head, _home)) = gitgit() {
        for (what, text, oracle) in [
            ("\"fix\"", "fix", "--grep=fix"),
            ("author:junio", "author:junio", "--author=junio"),
        ] {
            rows.extend(search_rows(
                "gitgit",
                what,
                &engine,
                &path,
                &env,
                text,
                &["log", "-i", oracle, "--format=%H", "HEAD"],
                Some(1_000.0),
            ));
        }
    }
    report(&rows);
}

/// `path:` search over the T3 mirror (its largest TypeScript file) and, with
/// [`GITGIT_VAR`], git/git's `sequencer.c`.
#[test]
#[ignore = "needs LYCORIS_BENCH_REPO (cargo xtask bench-t3code)"]
fn engine_search_path() {
    let mut rows = Vec::new();
    if let Some(source) = source() {
        let repo = shared_mirror(&source);
        let engine = open(repo);
        let env = GitEnv::hermetic(repo.home());
        let (path, _) = largest_ts(repo);
        rows.extend(search_rows(
            "engine",
            "T3 path:<largest .ts>",
            &engine,
            repo.path(),
            &env,
            &format!("path:{path}"),
            &["log", "--format=%H", "HEAD", "--", &path],
            None,
        ));
    }
    if let Some((engine, path, env, _head, _home)) = gitgit() {
        rows.extend(search_rows(
            "gitgit",
            "path:sequencer.c",
            &engine,
            &path,
            &env,
            "path:sequencer.c",
            &["log", "--format=%H", "HEAD", "--", "sequencer.c"],
            None,
        ));
    }
    report(&rows);
}

/// A search typed in History over the T3 mirror: the first rows (matched from memory in the
/// keystroke's frame), then the whole scan ended ("N commits").
#[gpui::test]
#[ignore = "needs LYCORIS_BENCH_REPO (cargo xtask bench-t3code)"]
fn app_search_first_rows(cx: &mut TestAppContext) {
    let source = source().expect(REPO_VAR);
    let (app, cx) = TestApp::with(mirror(&source), cx);
    cx.dispatch_action(Show);
    cx.run_until_parked();
    let screen = history(&app, cx);
    let started = Instant::now();
    let mut first = f64::NAN;
    let ((), memory) = with_memory(|| {
        screen.update(cx, |screen, cx| screen.search("fix", cx));
        // The test clock stands still: the engine's search starts once the typing debounce
        // is over, so the clock is moved past it (the first rows come before, from the loaded
        // rows).
        let mut debounced = false;
        let deadline = Instant::now() + std::time::Duration::from_secs(60);
        while Instant::now() < deadline {
            let (rows, footer) = screen.read_with(cx, |screen, cx| {
                (screen.shown_rows(cx), screen.search_footer(cx))
            });
            if rows > 0 && first.is_nan() {
                first = ms(started);
            }
            if !first.is_nan() && !debounced {
                debounced = true;
                cx.executor()
                    .advance_clock(lycoris_app::history::SEARCH_DEBOUNCE);
            }
            if footer.is_some_and(|footer| !footer.starts_with("Searching")) {
                break;
            }
            if !cx.executor().tick() {
                std::thread::yield_now();
            }
        }
    });
    let whole = ms(started);
    let footer = screen.read_with(cx, HistoryScreen::search_footer);
    report(&[
        Row::new(
            "app",
            "History search \"fix\": first rows",
            vec![first],
            memory,
        )
        .budget(150.0)
        .note("matched from the loaded rows, before the engine answers"),
        Row::new(
            "app",
            "History search \"fix\": scan ended",
            vec![whole],
            memory,
        )
        .note(footer.unwrap_or_default()),
    ]);
}

/// Compare (Ctrl+Shift+B) of `HEAD` with a branch at its commit of six months ago (or its
/// root, in a younger history), over the T3 mirror: the lists drawn.
#[gpui::test]
#[ignore = "needs LYCORIS_BENCH_REPO (cargo xtask bench-t3code)"]
fn app_compare_lists(cx: &mut TestAppContext) {
    use lycoris_app::compare::CompareSheet;

    let source = source().expect(REPO_VAR);
    let repo = mirror(&source);
    let old = six_months_ago(&repo);
    repo.git(&["branch", "-f", "bench-six-months", &old]);
    let (app, cx) = TestApp::with(repo, cx);
    let sheet = |cx: &mut VisualTestContext| {
        app.shell
            .read_with(cx, |shell, _| shell.dialog().cloned())
            .and_then(|view| view.downcast::<CompareSheet>().ok())
    };
    let (drawn, settled, memory) = in_app_until(
        cx,
        |cx| {
            cx.update(|_, cx| lycoris_app::compare::compare_with("bench-six-months", cx));
        },
        |cx| {
            sheet(cx)
                .is_some_and(|sheet| sheet.read_with(cx, |sheet, _| sheet.comparison().is_some()))
        },
    );
    let sheet = sheet(cx).expect("the comparison is open");
    let (ahead, behind) = sheet.read_with(cx, |sheet, _| {
        sheet.comparison().map_or((0, 0), |comparison| {
            (
                comparison.ahead.commits.len() + comparison.ahead.more,
                comparison.behind.commits.len() + comparison.behind.more,
            )
        })
    });
    report(&[Row::new(
        "app",
        "compare HEAD with six months ago: lists drawn",
        vec![drawn],
        memory,
    )
    .budget(150.0)
    .note(format!(
        "ahead {ahead}, behind {behind}; settled {settled:.0} ms"
    ))]);
}

/// The first commit of `HEAD` older than six months, or its root when there is none.
fn six_months_ago(repo: &TestRepo) -> String {
    let old = repo.git(&["rev-list", "-1", "--before=6.months.ago", "HEAD"]);
    let old = if old.trim().is_empty() {
        repo.git(&["rev-list", "--max-parents=0", "HEAD"])
    } else {
        old
    };
    old.lines().last().unwrap_or_default().trim().to_owned()
}

/// The engine half of "compare HEAD with six months ago": both lists (the first
/// `COMPARE_LIMIT` rows of a side read for display) and the merge base, with git's two
/// `rev-list --topo-order` walks for the same ends as the reference. With a commit-graph
/// that lists both ends the lists come from it in process.
#[test]
#[ignore = "needs LYCORIS_BENCH_REPO (cargo xtask bench-t3code)"]
fn engine_compare() {
    let source = source().expect(REPO_VAR);
    let repo = shared_mirror(&source);
    let engine = open(repo);
    let head = engine.head().unwrap().oid().unwrap();
    let old: Oid = six_months_ago(repo).parse().unwrap();
    let compare = || {
        engine
            .compare(
                head,
                old,
                lycoris_git::LogRefs::default(),
                &Interrupt::new(),
            )
            .unwrap()
    };
    let (samples, memory) = timed(3, || {
        std::hint::black_box(compare());
    });
    let compared = compare();
    // The same with the graph turned off for a fresh handle: the lists come from git.
    repo.git(&["config", "core.commitGraph", "false"]);
    let without_graph = open(repo);
    let (git_samples, git_memory) = timed(3, || {
        std::hint::black_box(
            without_graph
                .compare(
                    head,
                    old,
                    lycoris_git::LogRefs::default(),
                    &Interrupt::new(),
                )
                .unwrap(),
        );
    });
    repo.git(&["config", "--unset", "core.commitGraph"]);
    let env = options(repo).env;
    let git = median_of(3, || {
        git_ms(
            repo.path(),
            &env,
            &["rev-list", "--topo-order", &format!("{old}..{head}")],
        ) + git_ms(
            repo.path(),
            &env,
            &["rev-list", "--topo-order", &format!("{head}..{old}")],
        )
    });
    report(&[
        Row::new(
            "engine",
            "compare HEAD with six months ago (lists + merge base)",
            samples,
            memory,
        )
        .note(format!(
            "ahead {}, behind {}",
            compared.ahead.total(),
            compared.behind.total()
        )),
        Row::new(
            "engine",
            "  the same with the commit-graph off (lists from git)",
            git_samples,
            git_memory,
        ),
        Row::new(
            "engine",
            "  reference: git rev-list --topo-order, both directions",
            vec![git],
            Memory {
                delta_mb: 0.0,
                peak_mb: 0.0,
            },
        ),
    ]);
}

/// The git half of the undo-history read that runs after
/// every destructive job (`lycoris-state` `undo::refresh_history`): the operation in
/// progress, the followed branch's upstream, and which of the history's tips it reaches.
/// Twenty tips of the current branch stand for the history's rewind entries.
#[test]
#[ignore = "needs LYCORIS_BENCH_REPO (cargo xtask bench-t3code)"]
fn engine_undo_history_refresh() {
    let source = source().expect(REPO_VAR);
    let repo = shared_mirror(&source);
    let engine = open(repo);
    let branch = engine
        .git()
        .args(["symbolic-ref", "--short", "-q", "HEAD"])
        .run(&Interrupt::new())
        .unwrap();
    let branch = String::from_utf8_lossy(&branch.stdout).trim().to_owned();
    let tips: Vec<Oid> = (0..20)
        .filter_map(|back| {
            engine
                .resolve_commit(&format!("HEAD~{back}"))
                .ok()
                .flatten()
        })
        .collect();
    let (samples, memory) = timed(20, || {
        std::hint::black_box(engine.operation().unwrap());
        let upstream = engine
            .resolve_commit(&format!("{branch}@{{upstream}}"))
            .unwrap()
            .or_else(|| engine.resolve_commit("HEAD").unwrap())
            .unwrap();
        std::hint::black_box(engine.not_reachable_from(&tips, upstream).unwrap());
    });
    report(&[Row::new(
        "engine",
        "undo history refresh (operation + upstream + reach, 20 tips)",
        samples,
        memory,
    )]);
}

// The reads behind the Code screen

/// The Code screen's reads at `HEAD`: one level of the tree (the root, and the root folder
/// with the most entries), every file's path for "Go to file", and the code search (its
/// first result, its 10,000-line cap, a word nothing has, and how fast a running search
/// stops when the query changes).
#[test]
#[ignore = "needs LYCORIS_BENCH_REPO (cargo xtask bench-t3code)"]
fn engine_browse() {
    use bstr::{BString, ByteSlice as _};
    use lycoris_git::{GrepOutcome, GrepQuery, TreeEntryKind};

    /// The code search's cap (`lycoris_app::browse::search::RESULT_LIMIT`).
    const LIMIT: usize = lycoris_app::browse::search::RESULT_LIMIT;

    let source = source().expect(REPO_VAR);
    let repo = shared_mirror(&source);
    let engine = open(repo);
    let head: Oid = repo.rev_parse("HEAD").parse().unwrap();
    let mut rows = Vec::new();

    // One level per read: the root, then its largest folder.
    let root = engine.tree_entries(head, b"".as_bstr()).unwrap();
    let (samples, memory) = timed(20, || {
        std::hint::black_box(engine.tree_entries(head, b"".as_bstr()).unwrap());
    });
    rows.push(
        Row::new("engine", "code tree: the root level", samples, memory)
            .budget(50.0)
            .note(format!("{} entries", root.len())),
    );
    let largest = root
        .iter()
        .filter(|entry| entry.kind == TreeEntryKind::Directory)
        .map(|entry| {
            let entries = engine.tree_entries(head, entry.name.as_bstr()).unwrap();
            (entries.len(), entry.name.clone())
        })
        .max();
    if let Some((entries, dir)) = largest {
        let (samples, memory) = timed(20, || {
            std::hint::black_box(engine.tree_entries(head, dir.as_bstr()).unwrap());
        });
        rows.push(
            Row::new(
                "engine",
                "code tree: the largest root folder's level",
                samples,
                memory,
            )
            .budget(50.0)
            .note(format!("{dir}: {entries} entries")),
        );
    }

    // "Go to file": every path, once per commit.
    let files: Vec<BString> = engine.tree_files(head, &Interrupt::new()).unwrap();
    let (samples, memory) = timed(3, || {
        std::hint::black_box(engine.tree_files(head, &Interrupt::new()).unwrap());
    });
    rows.push(
        Row::new("engine", "go to file: every path of HEAD", samples, memory).note(format!(
            "{} files; read once per commit, in the background",
            files.len()
        )),
    );

    // The code search. A common word: when the first line arrives, and the cap.
    let word = |pattern: &str| GrepQuery {
        pattern: pattern.to_owned(),
        regex: false,
        case_sensitive: false,
    };
    let common = word("function");
    let mut first = Vec::new();
    let mut whole = Vec::new();
    let mut found = 0;
    let mut outcome = GrepOutcome::Done;
    let ((), memory) = with_memory(|| {
        for _ in 0..5 {
            let started = Instant::now();
            let mut first_at = None;
            let mut lines = 0;
            outcome = engine
                .grep(
                    head,
                    &common,
                    LIMIT,
                    |_| {
                        first_at.get_or_insert_with(|| ms(started));
                        lines += 1;
                    },
                    &Interrupt::new(),
                )
                .unwrap();
            whole.push(ms(started));
            first.push(first_at.expect("the word is common"));
            found = lines;
        }
    });
    rows.push(
        Row::new(
            "engine",
            "code search: first result (\"function\")",
            first,
            memory,
        )
        .budget(150.0)
        .note("git grep at HEAD; the first line handed to the view"),
    );
    rows.push(
        Row::new(
            "engine",
            "code search: up to the 10,000-line cap",
            whole,
            memory,
        )
        .note(format!("{found} lines, {outcome:?}")),
    );

    // A word nothing has: git reads every file before it can say so.
    let (samples, memory) = timed(3, || {
        let outcome = engine
            .grep(
                head,
                &word("zzqqxxnosuchtextzz"),
                LIMIT,
                |_| {},
                &Interrupt::new(),
            )
            .unwrap();
        assert_eq!(outcome, GrepOutcome::Done);
    });
    rows.push(
        Row::new(
            "engine",
            "code search: no match, every file read",
            samples,
            memory,
        )
        .note(format!("{} files", files.len())),
    );

    // A new query stops the running search: from the interrupt to git gone.
    let mut stops = Vec::new();
    let ((), memory) = with_memory(|| {
        for _ in 0..5 {
            let interrupt = Interrupt::new();
            let mut asked = None;
            let result = engine.grep(
                head,
                &common,
                LIMIT,
                |_| {
                    if asked.is_none() {
                        interrupt.interrupt();
                        asked = Some(Instant::now());
                    }
                },
                &interrupt,
            );
            assert!(matches!(
                result,
                Err(lycoris_git::GitError::Cancelled { .. })
            ));
            stops.push(ms(asked.expect("the word is common")));
        }
    });
    rows.push(
        Row::new(
            "engine",
            "code search: a running search stopped",
            stops,
            memory,
        )
        .budget(16.0)
        .note("from the interrupt to git reaped: within a frame"),
    );
    report(&rows);
}

// ---------------------------------------------------------------------------------------
// The worktree list and the folder scan

/// The worktree list of the clone (one worktree: answered from `HEAD`, no process), and the
/// same after the mirror gained a linked worktree's bookkeeping, which makes the engine ask
/// `git worktree list`.
#[test]
#[ignore = "needs LYCORIS_BENCH_REPO (cargo xtask bench-t3code)"]
fn engine_worktree_list() {
    let source = source().expect(REPO_VAR);
    let repo = shared_mirror(&source);
    let engine = open(repo);
    let before = lycoris_git::command_log().recorded();
    let (samples, memory) = timed(20, || {
        let listed = engine.worktrees().unwrap();
        assert_eq!(listed.len(), 1);
        std::hint::black_box(listed);
    });
    let processes = lycoris_git::command_log().recorded() - before;
    report(&[
        Row::new("engine", "worktree list (one worktree)", samples, memory)
            .budget(16.0)
            .note(format!("{processes} git processes")),
    ]);
}

/// The folder scan's walk over 2,000 folders holding 40 repositories: the first repository
/// reported, and the whole walk.
#[test]
#[ignore = "needs LYCORIS_BENCH_REPO (cargo xtask bench-t3code)"]
fn scan_2000_folders() {
    use std::sync::atomic::AtomicBool;

    let dir = tempfile::tempdir().unwrap();
    for group in 0..40 {
        let group_dir = dir.path().join(format!("group-{group:02}"));
        for project in 0..7 {
            for part in 0..6 {
                std::fs::create_dir_all(group_dir.join(format!("p{project}/part{part}"))).unwrap();
            }
        }
        std::fs::create_dir_all(group_dir.join("repo/.git")).unwrap();
    }
    let mut firsts = Vec::new();
    let mut looked_at = 0;
    let (samples, memory) = timed(10, || {
        let started = Instant::now();
        let mut first = None;
        let mut found = 0;
        looked_at =
            lycoris_app::repositories::scan::walk(dir.path(), &AtomicBool::new(false), |_| {
                first.get_or_insert_with(|| ms(started));
                found += 1;
            });
        assert_eq!(found, 40);
        firsts.extend(first);
    });
    // `timed` runs the step once more for the memory reading; the rows keep ten samples.
    let firsts = firsts.split_off(firsts.len().saturating_sub(samples.len()));
    report(&[
        Row::new(
            "scan",
            "scan 2,000 folders: first repository",
            firsts,
            memory,
        )
        .budget(150.0)
        .note(format!("{looked_at} folders looked at, 40 repositories")),
        Row::new("scan", "scan 2,000 folders: whole walk", samples, memory),
    ]);
}

// ---------------------------------------------------------------------------------------
// PERF: targeted rows for stale-graph compare, merge_base, app-level path: search,
// sha:/date search, graphless/stale walks, contains and any_on_remote.

/// Additional engine rows for the engine targets (a)–(g) and the app-level `path:` search.
/// Uses a private mirror for the stale-graph commit so `shared_mirror` stays untouched.
#[test]
#[ignore = "needs LYCORIS_BENCH_REPO (cargo xtask bench-t3code)"]
fn engine_perf_targets() {
    let source = source().expect(REPO_VAR);
    let repo = shared_mirror(&source);
    let engine = open(repo);
    let head = engine.head().unwrap().oid().unwrap();
    let old: Oid = six_months_ago(repo).parse().unwrap();
    let env = options(repo).env;
    let mut rows = Vec::new();

    // (a) Compare under a stale commit-graph (one loose commit newer than the graph).
    let stale_repo = mirror(&source);
    let stale_tip: Oid = stale_repo
        .git(&[
            "commit-tree",
            "HEAD^{tree}",
            "-p",
            "HEAD",
            "-m",
            "stale bench tip",
        ])
        .trim()
        .parse()
        .unwrap();
    let stale_engine = open(&stale_repo);
    let (samples, memory) = timed(3, || {
        std::hint::black_box(
            stale_engine
                .compare(
                    stale_tip,
                    old,
                    lycoris_git::LogRefs::default(),
                    &Interrupt::new(),
                )
                .unwrap(),
        );
    });
    let stale_compared = stale_engine
        .compare(
            stale_tip,
            old,
            lycoris_git::LogRefs::default(),
            &Interrupt::new(),
        )
        .unwrap();
    rows.push(
        Row::new(
            "engine",
            "compare stale tip vs six months ago (lists + merge base)",
            samples,
            memory,
        )
        .note(format!(
            "ahead {}, behind {}; tip is newer than commit-graph",
            stale_compared.ahead.total(),
            stale_compared.behind.total()
        )),
    );

    // (b) merge_base: current graph, stale tip, and diverged remote branch.
    let (samples, memory) = timed(10, || {
        std::hint::black_box(engine.merge_base(head, old).unwrap());
    });
    let git_mb = median_of(5, || {
        git_ms(
            repo.path(),
            &env,
            &["merge-base", &head.to_string(), &old.to_string()],
        )
    });
    rows.push(
        Row::new(
            "engine",
            "merge_base (HEAD vs six months ago)",
            samples,
            memory,
        )
        .note(format!("git merge-base {git_mb:.1} ms")),
    );
    let (samples, memory) = timed(10, || {
        std::hint::black_box(stale_engine.merge_base(stale_tip, old).unwrap());
    });
    rows.push(Row::new(
        "engine",
        "merge_base (stale tip vs six months ago)",
        samples,
        memory,
    ));

    // (d) App-level `path:` search (LogRefs::new from snapshot, as the app does)
    // plus `sha:` and date-range searches.
    let snapshot_refs = lycoris_git::LogRefs::new(
        &engine.head().unwrap(),
        &engine.branches().unwrap(),
        &engine.tags().unwrap(),
    );
    let (path, _) = largest_ts(repo);
    let path_query = lycoris_git::CommitQuery::parse(&format!("path:{path}")).unwrap();
    let mut path_matches = 0;
    let (samples, memory) = timed(5, || {
        let mut found = 0;
        engine
            .search_commits_with(
                &path_query,
                &LogScope::Head,
                snapshot_refs.clone(),
                lycoris_git::SearchDates::default(),
                |batch| {
                    found += batch.matches.len();
                    std::ops::ControlFlow::Continue(())
                },
                &Interrupt::new(),
            )
            .unwrap();
        path_matches = found;
    });
    let git_path = median_of(3, || {
        git_ms(
            repo.path(),
            &env,
            &["log", "--topo-order", "--format=%H", "HEAD", "--", &path],
        )
    });
    rows.push(
        Row::new(
            "engine",
            "app-style search_commits_with T3 path:<largest .ts>",
            samples,
            memory,
        )
        .budget(35.0)
        .note(format!(
            "{path_matches} matches; git log --topo-order {git_path:.1} ms"
        )),
    );

    let sha_prefix = &old.to_string()[..8];
    let sha_query = lycoris_git::CommitQuery::parse(&format!("sha:{sha_prefix}")).unwrap();
    let mut sha_matches = 0;
    let (samples, memory) = timed(3, || {
        let mut found = 0;
        engine
            .search_commits_with(
                &sha_query,
                &LogScope::Head,
                snapshot_refs.clone(),
                lycoris_git::SearchDates::default(),
                |batch| {
                    found += batch.matches.len();
                    std::ops::ControlFlow::Continue(())
                },
                &Interrupt::new(),
            )
            .unwrap();
        sha_matches = found;
    });
    rows.push(
        Row::new(
            "engine",
            "search T3 sha:<8-hex> (whole scan)",
            samples,
            memory,
        )
        .note(format!("{sha_matches} matches")),
    );

    let date_query = lycoris_git::CommitQuery::parse("after:2025-10-01 before:2025-11-01").unwrap();
    let mut date_matches = 0;
    let (samples, memory) = timed(3, || {
        let mut found = 0;
        engine
            .search_commits_with(
                &date_query,
                &LogScope::Head,
                snapshot_refs.clone(),
                lycoris_git::SearchDates::default(),
                |batch| {
                    found += batch.matches.len();
                    std::ops::ControlFlow::Continue(())
                },
                &Interrupt::new(),
            )
            .unwrap();
        date_matches = found;
    });
    rows.push(
        Row::new(
            "engine",
            "search T3 after:2025-10-01 before:2025-11-01",
            samples,
            memory,
        )
        .note(format!("{date_matches} matches")),
    );

    // (e) Stale-graph and graphless History first 1,000 commits + graphless search.
    let (samples, memory) = timed(3, || {
        let mut walk = stale_engine
            .log_walk_with(
                &LogScope::Tips(vec![stale_tip]),
                lycoris_git::LogRefs::default(),
            )
            .unwrap();
        let page = walk.next_page(PAGE, &Interrupt::new()).unwrap();
        assert_eq!(page.commits.len(), PAGE);
    });
    rows.push(
        Row::new(
            "engine",
            "first 1,000 commits, stale tip (1 commit above graph)",
            samples,
            memory,
        )
        .budget(150.0),
    );

    stale_repo.git(&["config", "core.commitGraph", "false"]);
    let graphless = open(&stale_repo);
    let (samples, memory) = timed(1, || {
        let mut walk = graphless
            .log_walk_with(&LogScope::Head, snapshot_refs.clone())
            .unwrap();
        let page = walk.next_page(PAGE, &Interrupt::new()).unwrap();
        assert_eq!(page.commits.len(), PAGE);
    });
    rows.push(Row::new(
        "engine",
        "first 1,000 commits, graphless (commitGraph=false)",
        samples,
        memory,
    ));

    let fix_query = lycoris_git::CommitQuery::parse("fix").unwrap();
    let mut gl_first = Vec::new();
    let mut gl_matches = 0;
    let (samples, memory) = timed(1, || {
        let started = Instant::now();
        let mut found = 0;
        let mut at_first = f64::NAN;
        graphless
            .search_commits_with(
                &fix_query,
                &LogScope::Head,
                snapshot_refs.clone(),
                lycoris_git::SearchDates::default(),
                |batch| {
                    found += batch.matches.len();
                    if found > 0 && at_first.is_nan() {
                        at_first = ms(started);
                    }
                    std::ops::ControlFlow::Continue(())
                },
                &Interrupt::new(),
            )
            .unwrap();
        gl_first.push(at_first);
        gl_matches = found;
    });
    gl_first.remove(0);
    rows.push(Row::new(
        "engine",
        "search T3 \"fix\" graphless: first match",
        gl_first,
        memory,
    ));
    rows.push(
        Row::new(
            "engine",
            "search T3 \"fix\" graphless: whole scan",
            samples,
            memory,
        )
        .note(format!("{gl_matches} matches")),
    );
    stale_repo.git(&["config", "--unset", "core.commitGraph"]);

    // (g) contains() and any_on_remote().
    let (samples, memory) = timed(5, || {
        std::hint::black_box(engine.contains(old, &Interrupt::new()).unwrap());
    });
    let contained = engine.contains(old, &Interrupt::new()).unwrap();
    rows.push(
        Row::new("engine", "contains(six months ago)", samples, memory).note(format!(
            "{} local, {} remote, {} tags, truncated={}",
            contained.branches.len(),
            contained.remote_branches.len(),
            contained.tags.len(),
            contained.truncated
        )),
    );
    let (samples, memory) = timed(5, || {
        std::hint::black_box(stale_engine.any_on_remote(&[stale_tip]).unwrap());
    });
    rows.push(Row::new(
        "engine",
        "any_on_remote(stale tip, false case)",
        samples,
        memory,
    ));
    let (samples, memory) = timed(5, || {
        std::hint::black_box(engine.any_on_remote(&[old]).unwrap());
    });
    rows.push(Row::new(
        "engine",
        "any_on_remote(six months ago, true case)",
        samples,
        memory,
    ));

    // (c) Lazy/paged compare: compare_ids + first 200 commit_summaries (vs eager 10k decode).
    let mut lazy_counts = (0usize, 0usize, 0usize);
    let (samples, memory) = timed(5, || {
        let ids = engine.compare_ids(head, old, &Interrupt::new()).unwrap();
        let page = engine
            .commit_summaries(ids.ahead.page(0, 200), &snapshot_refs)
            .unwrap();
        lazy_counts = (ids.ahead.total(), ids.behind.total(), page.len());
    });
    rows.push(
        Row::new(
            "engine",
            "compare_ids + first 200 summaries (HEAD vs 6mo)",
            samples,
            memory,
        )
        .note(format!(
            "ahead {} behind {}, decoded {}",
            lazy_counts.0, lazy_counts.1, lazy_counts.2
        )),
    );
    let mut stale_lazy_counts = (0usize, 0usize, 0usize);
    let (samples, memory) = timed(5, || {
        let ids = stale_engine
            .compare_ids(stale_tip, old, &Interrupt::new())
            .unwrap();
        let page = stale_engine
            .commit_summaries(ids.ahead.page(0, 200), &snapshot_refs)
            .unwrap();
        stale_lazy_counts = (ids.ahead.total(), ids.behind.total(), page.len());
    });
    rows.push(
        Row::new(
            "engine",
            "compare_ids + first 200 summaries (stale tip vs 6mo)",
            samples,
            memory,
        )
        .note(format!(
            "ahead {} behind {}, decoded {}",
            stale_lazy_counts.0, stale_lazy_counts.1, stale_lazy_counts.2
        )),
    );

    report(&rows);
}
