//! The engine half of the performance budgets, driven by `cargo xtask bench`.
//!
//! Each run measures one row and prints one JSON line, `{"row", "unit", "samples"}`, so the
//! caller runs every row in a fresh process (memory rows need that) and owns the budgets,
//! statistics and report. Run by hand:
//!
//! ```text
//! cargo bench --profile profiling -p lycoris-state --bench budgets -- <fixtures> <row>
//! ```
//!
//! where `<fixtures>` is the folder `cargo xtask bench-fixtures` generated. Rows:
//!
//! | Row | What one sample is |
//! |---|---|
//! | `status-clean`, `status-dirty` | [`Repository::status`] of `files-100k/{clean,dirty}` |
//! | `git-status-clean`, `git-status-dirty` | `git status --porcelain=v2 --untracked-files=all` there, the reference |
//! | `status-memory` | one status in a fresh process: peak RSS (`VmHWM`, reset through `/proc/self/clear_refs`) minus RSS before, in MB |
//! | `open-status-5k` | open `files-5k` and read its status: the headless part of "start → status shown" |
//! | `log-1000`, `log-1000-nograph` | the first 1,000 commits of `history-100k` (with and without a commit-graph) |
//! | `deep-page-50` | page 50 of 1,000-commit pages, resuming the walk that read page 49 (what `RepositoryModel::log` does) |
//! | `deep-page-50-rewalk` | the same page read from the tips with `Repository::log` (the old cost) |
//! | `diff-50k` | parse `diff-50k.patch`, sort it into its size tier and pair and word-diff every changed line (the diff view's data) |
//! | `highlight-5k` | highlight `highlight-5k.rs` |
//!
//! The diff view's own row list (`lycoris-ui`, crate-private) is a linear pass over the same
//! hunks and is not included.
#![expect(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "a benchmark program reports on standard output"
)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

use lycoris_diff::{Content, intraline, size_class};
use lycoris_git::{GitEnv, Interrupt, LogQuery, LogScope, Repository, RepositoryOptions};
use lycoris_syntax::{Language, highlight};

/// Samples per timed row.
const SAMPLES: usize = 10;
/// The page size of the history rows.
const PAGE: usize = 1_000;

fn main() -> ExitCode {
    // Cargo passes `--bench` when it runs every bench target; this program only runs rows it
    // is asked for.
    let args: Vec<String> = std::env::args()
        .skip(1)
        .filter(|arg| arg != "--bench")
        .collect();
    let [fixtures, row] = args.as_slice() else {
        eprintln!("usage: budgets <fixtures-dir> <row>");
        return ExitCode::FAILURE;
    };
    match measure(Path::new(fixtures), row) {
        Ok((unit, samples)) => {
            let line = serde_json::json!({ "row": row, "unit": unit, "samples": samples });
            println!("{line}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{row}: {error}");
            ExitCode::FAILURE
        }
    }
}

type Measured = Result<(&'static str, Vec<f64>), String>;

fn measure(fixtures: &Path, row: &str) -> Measured {
    let files = fixtures.join("files-100k");
    let history = fixtures.join("history-100k");
    match row {
        "status-clean" => status(&files.join("clean")),
        "status-dirty" => status(&files.join("dirty")),
        "git-status-clean" => git_status(&files.join("clean")),
        "git-status-dirty" => git_status(&files.join("dirty")),
        "status-memory" => status_memory(&files.join("clean")),
        "open-status-5k" => open_status(&fixtures.join("files-5k")),
        "log-1000" => first_page(&history),
        "log-1000-nograph" => first_page(&fixtures.join("history-100k-nograph")),
        "deep-page-50" => deep_page(&history),
        "deep-page-50-rewalk" => deep_page_rewalk(&history),
        "diff-50k" => diff(&fixtures.join("diff-50k.patch")),
        "highlight-5k" => highlight_file(&fixtures.join("highlight-5k.rs")),
        other => Err(format!("unknown row `{other}`")),
    }
}

/// Opens `path` with no user or system git configuration.
fn open(path: &Path) -> Result<Repository, String> {
    let home = std::env::temp_dir();
    Repository::discover_with(
        path,
        RepositoryOptions {
            env: GitEnv::hermetic(&home),
            ..RepositoryOptions::default()
        },
    )
    .map_err(|error| format!("cannot open {}: {error}", path.display()))
}

/// Runs `sample` once to warm up, then `SAMPLES` times, in milliseconds.
fn timed(mut sample: impl FnMut() -> Result<(), String>) -> Measured {
    sample()?;
    let mut samples = Vec::with_capacity(SAMPLES);
    for _ in 0..SAMPLES {
        let started = Instant::now();
        sample()?;
        samples.push(started.elapsed().as_secs_f64() * 1_000.0);
    }
    Ok(("ms", samples))
}

fn status(path: &Path) -> Measured {
    let repo = open(path)?;
    timed(|| {
        let status = repo.status(&Interrupt::new()).map_err(|e| e.to_string())?;
        std::hint::black_box(status);
        Ok(())
    })
}

fn git_status(path: &Path) -> Measured {
    let repo = open(path)?;
    timed(|| {
        repo.git()
            .args([
                "--no-optional-locks",
                "status",
                "--porcelain=v2",
                "--untracked-files=all",
            ])
            .run(&Interrupt::new())
            .and_then(lycoris_git::Output::ensure_success)
            .map(std::hint::black_box)
            .map(drop)
            .map_err(|e| e.to_string())
    })
}

fn status_memory(path: &Path) -> Measured {
    let repo = open(path)?;
    let before = proc_status_kb("VmRSS")?;
    // Writing 5 resets the peak RSS to the current RSS (proc(5), `clear_refs`).
    fs::write("/proc/self/clear_refs", "5").map_err(|e| format!("clear_refs: {e}"))?;
    let status = repo.status(&Interrupt::new()).map_err(|e| e.to_string())?;
    let peak = proc_status_kb("VmHWM")?;
    std::hint::black_box(status);
    #[expect(
        clippy::cast_precision_loss,
        reason = "a kilobyte count far below 2^52"
    )]
    let megabytes = peak.saturating_sub(before) as f64 / 1024.0;
    Ok(("MB", vec![megabytes]))
}

/// A `kB` field of `/proc/self/status`.
fn proc_status_kb(field: &str) -> Result<u64, String> {
    let status = fs::read_to_string("/proc/self/status").map_err(|e| e.to_string())?;
    status
        .lines()
        .find_map(|line| line.strip_prefix(field)?.strip_prefix(':'))
        .and_then(|value| value.trim().trim_end_matches("kB").trim().parse().ok())
        .ok_or_else(|| format!("no {field} in /proc/self/status"))
}

fn open_status(path: &Path) -> Measured {
    timed(|| {
        let repo = open(path)?;
        let status = repo.status(&Interrupt::new()).map_err(|e| e.to_string())?;
        std::hint::black_box(status);
        Ok(())
    })
}

fn first_page(path: &Path) -> Measured {
    let repo = open(path)?;
    timed(|| {
        let mut walk = repo.log_walk(&LogScope::Head).map_err(|e| e.to_string())?;
        let page = walk
            .next_page(PAGE, &Interrupt::new())
            .map_err(|e| e.to_string())?;
        if page.commits.len() != PAGE {
            return Err(format!("the fixture has fewer than {PAGE} commits"));
        }
        Ok(())
    })
}

fn deep_page(path: &Path) -> Measured {
    let repo = open(path)?;
    let mut samples = Vec::with_capacity(SAMPLES);
    for _ in 0..SAMPLES {
        let mut walk = repo.log_walk(&LogScope::Head).map_err(|e| e.to_string())?;
        for _ in 0..49 {
            walk.next_page(PAGE, &Interrupt::new())
                .map_err(|e| e.to_string())?;
        }
        let started = Instant::now();
        let page = walk
            .next_page(PAGE, &Interrupt::new())
            .map_err(|e| e.to_string())?;
        samples.push(started.elapsed().as_secs_f64() * 1_000.0);
        if page.commits.len() != PAGE {
            return Err("the fixture has fewer than 50 pages".to_owned());
        }
    }
    Ok(("ms", samples))
}

fn deep_page_rewalk(path: &Path) -> Measured {
    let repo = open(path)?;
    let query = LogQuery {
        scope: LogScope::Head,
        offset: 49 * PAGE,
        limit: PAGE,
    };
    timed(|| {
        let page = repo
            .log(&query, &Interrupt::new())
            .map_err(|e| e.to_string())?;
        std::hint::black_box(page);
        Ok(())
    })
}

fn diff(path: &Path) -> Measured {
    let bytes = read(path)?;
    timed(|| {
        let diff = lycoris_diff::parse(&bytes);
        let mut words = 0_usize;
        for file in &diff.files {
            std::hint::black_box(size_class(file));
            let Content::Text(_) = &file.content else {
                continue;
            };
            for hunk in file.hunks() {
                for row in hunk.split_rows() {
                    let (Some(old), Some(new)) = (row.old, row.new) else {
                        continue;
                    };
                    if old == new {
                        continue;
                    }
                    if let (Some(old), Some(new)) = (hunk.lines.get(old), hunk.lines.get(new)) {
                        let (removed, added) = intraline(&old.text, &new.text);
                        words += removed.len() + added.len();
                    }
                }
            }
        }
        std::hint::black_box(words);
        Ok(())
    })
}

fn highlight_file(path: &Path) -> Measured {
    let source = read(path)?;
    timed(|| {
        std::hint::black_box(highlight(Language::Rust, &source));
        Ok(())
    })
}

fn read(path: &Path) -> Result<Vec<u8>, String> {
    fs::read(path).map_err(|e| format!("cannot read {}: {e}", PathBuf::from(path).display()))
}
