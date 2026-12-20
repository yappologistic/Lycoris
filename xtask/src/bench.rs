//! `cargo xtask bench`: measures the performance budgets and fails when one is
//! exceeded by more than 20 %.
//!
//! The engine rows are measured by the `budgets` bench program of `lycoris-state`
//! (`crates/lycoris-state/benches/budgets.rs`), built once with the `profiling` profile and run
//! once per row, each in a fresh process, on the fixtures of `cargo xtask bench-fixtures`. This
//! command owns the budgets: it prints every speed row with its median and 95th percentile, marks
//! the rows that need a display (or the release build) as manual with the command to run, and
//! appends the results to `target/bench-history.jsonl`.
//!
//! `cargo xtask bench <row>…` measures only the named rows (the names in the `budgets` docs).

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, bail, ensure};
use serde_json::Value;

use crate::bench_fixtures::fixtures_dir;

/// Build jobs for the bench program, the limit for this machine.
const BUILD_JOBS: &str = "3";
/// A median may exceed its budget by this factor before the run fails.
const TOLERANCE: f64 = 1.2;

/// What a row is held to.
#[derive(Clone, Copy)]
enum Budget {
    /// At most this many milliseconds (median).
    Ms(f64),
    /// At most this many megabytes.
    Mb(f64),
    /// At most `factor` times the median of the reference row `of`.
    TimesRow { of: &'static str, factor: f64 },
    /// Reported for comparison, held to nothing.
    Info,
}

/// One measured row: the program's row name, what the report calls it, its budget.
struct Row {
    name: &'static str,
    title: &'static str,
    budget: Budget,
}

/// The measured rows, in report order.
const ROWS: &[Row] = &[
    Row {
        name: "open-status-5k",
        title: "Start -> status shown, 5k files (headless: open + status)",
        budget: Budget::Ms(400.0),
    },
    Row {
        name: "git-status-clean",
        title: "  reference: git status, 100k files, clean",
        budget: Budget::Info,
    },
    Row {
        name: "status-clean",
        title: "Status, 100k files, clean",
        budget: Budget::Ms(300.0),
    },
    Row {
        name: "status-clean",
        title: "Status, 100k files, clean, vs git status",
        budget: Budget::TimesRow {
            of: "git-status-clean",
            factor: 1.5,
        },
    },
    Row {
        name: "git-status-dirty",
        title: "  reference: git status, 100k files, 1k modified + 1k untracked",
        budget: Budget::Info,
    },
    Row {
        name: "status-dirty",
        title: "Status, 100k files, 1k modified + 1k untracked",
        budget: Budget::Ms(500.0),
    },
    Row {
        name: "status-memory",
        title: "Extra memory for a 100k-file status (VmHWM)",
        budget: Budget::Mb(60.0),
    },
    Row {
        name: "log-1000",
        title: "First 1,000 commits (engine; graph layout is app-side)",
        budget: Budget::Ms(150.0),
    },
    Row {
        name: "log-1000-nograph",
        title: "  same, without a commit-graph",
        budget: Budget::Info,
    },
    Row {
        name: "deep-page-50",
        title: "History page 50 of 100 (resumed walk)",
        budget: Budget::Ms(150.0),
    },
    Row {
        name: "deep-page-50-rewalk",
        title: "  same page walked from the tips",
        budget: Budget::Info,
    },
    Row {
        name: "diff-50k",
        title: "Parse + view-model, 50k-line diff",
        budget: Budget::Ms(50.0),
    },
    Row {
        name: "highlight-5k",
        title: "Syntax highlighting, 5k-line file",
        budget: Budget::Ms(150.0),
    },
];

/// The speed rows this command cannot measure, with how to measure them.
const MANUAL: &[(&str, &str)] = &[
    (
        "Start -> first frame (<= 250 ms)",
        "lycoris --exit-after-first-frame <repo>  (on a display)",
    ),
    (
        "Diff view, 50k lines: first paint <= 100 ms, frames <= 8.3 ms",
        "GPUI frame timings in a manual run (on a display)",
    ),
    (
        "Idle CPU < 0.1 % over 60 s; idle memory <= 150 MB PSS",
        "lycoris --measure-idle 60 <repo>  (on a display)",
    ),
    (
        "Release binary <= 30 MB",
        "cargo xtask dist  (prints the binary size)",
    ),
    (
        "Helper mode start <= 5 ms",
        "hyperfine 'lycoris git-credential get </dev/null'",
    ),
];

/// One row's result.
struct Result {
    unit: String,
    samples: Vec<f64>,
}

impl Result {
    fn median(&self) -> f64 {
        percentile(&self.samples, 50)
    }

    fn p95(&self) -> f64 {
        percentile(&self.samples, 95)
    }
}

/// Runs the command.
pub(crate) fn run(root: &Path, args: &[String]) -> anyhow::Result<()> {
    let fixtures = fixtures_dir(root);
    ensure!(
        fixtures.join("history-100k").exists() && fixtures.join("files-100k/dirty").exists(),
        "no fixtures in {}: run `cargo xtask bench-fixtures` first",
        fixtures.display()
    );
    let wanted: Vec<&str> = if args.is_empty() {
        ROWS.iter().map(|row| row.name).collect()
    } else {
        for arg in args {
            ensure!(
                ROWS.iter().any(|row| row.name == arg),
                "unknown row `{arg}`"
            );
        }
        args.iter().map(String::as_str).collect()
    };
    let program = build(root)?;

    let mut results: Vec<(&str, Result)> = Vec::new();
    for row in ROWS {
        let needed = wanted.contains(&row.name)
            || wanted
                .iter()
                .any(|name| reference_of(name) == Some(row.name));
        if needed && !results.iter().any(|(name, _)| *name == row.name) {
            eprintln!("bench: {}", row.name);
            results.push((row.name, measure(&program, &fixtures, row.name)?));
        }
    }

    let mut report = String::new();
    let _ = writeln!(
        report,
        "{:<66} {:>10} {:>10} {:>12}  result",
        "row", "median", "p95", "budget"
    );
    let mut over = Vec::new();
    for row in ROWS.iter().filter(|row| wanted.contains(&row.name)) {
        let Some((_, result)) = results.iter().find(|(name, _)| *name == row.name) else {
            continue;
        };
        let (budget, verdict) = judge(row, result, &results);
        if verdict == "OVER" {
            over.push(row.title.trim());
        }
        let _ = writeln!(
            report,
            "{:<66} {:>7.1} {:<2} {:>7.1} {:<2} {:>12}  {verdict}",
            row.title,
            result.median(),
            result.unit,
            result.p95(),
            result.unit,
            budget
        );
    }
    if args.is_empty() {
        for (title, how) in MANUAL {
            let _ = writeln!(report, "{title:<66} manual: {how}");
        }
    }
    print!("{report}");
    record(root, &results)?;
    if !over.is_empty() {
        bail!("over budget (x{TOLERANCE}): {}", over.join("; "));
    }
    Ok(())
}

/// The reference row a `TimesRow` row of `name` compares with.
fn reference_of(name: &str) -> Option<&'static str> {
    ROWS.iter()
        .filter(|row| row.name == name)
        .find_map(|row| match row.budget {
            Budget::TimesRow { of, .. } => Some(of),
            _ => None,
        })
}

/// The budget as shown and the verdict: `ok`, `OVER` or `info`.
fn judge(row: &Row, result: &Result, results: &[(&str, Result)]) -> (String, &'static str) {
    let median = result.median();
    let (limit, shown) = match row.budget {
        Budget::Ms(ms) => (ms, format!("{ms:.0} ms")),
        Budget::Mb(mb) => (mb, format!("{mb:.0} MB")),
        Budget::TimesRow { of, factor } => {
            let Some((_, reference)) = results.iter().find(|(name, _)| *name == of) else {
                return ("-".to_owned(), "info");
            };
            let limit = reference.median() * factor;
            (limit, format!("{factor}x = {limit:.0}"))
        }
        Budget::Info => return ("-".to_owned(), "info"),
    };
    let verdict = if median > limit * TOLERANCE {
        "OVER"
    } else if median > limit {
        "ok (within 20 %)"
    } else {
        "ok"
    };
    (shown, verdict)
}

/// Builds the `budgets` program with the `profiling` profile and returns its path.
fn build(root: &Path) -> anyhow::Result<PathBuf> {
    let output = crate::command("cargo")
        .current_dir(root)
        .args([
            "bench",
            "--profile",
            "profiling",
            "--package",
            "lycoris-state",
        ])
        .args(["--bench", "budgets", "--no-run", "--jobs", BUILD_JOBS])
        .args(["--message-format", "json-render-diagnostics"])
        .stderr(std::process::Stdio::inherit())
        .output()
        .context("running cargo bench --no-run")?;
    ensure!(output.status.success(), "building the budgets bench failed");
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|message| {
            message
                .get("target")
                .and_then(|target| target.get("name"))
                .is_some_and(|name| name == "budgets")
        })
        .find_map(|message| message.get("executable")?.as_str().map(PathBuf::from))
        .context("cargo did not report the budgets executable")
}

/// Runs `program` for one row and reads its JSON line.
fn measure(program: &Path, fixtures: &Path, row: &str) -> anyhow::Result<Result> {
    let output = crate::command(&program.to_string_lossy())
        .arg(fixtures)
        .arg(row)
        .stderr(std::process::Stdio::inherit())
        .output()
        .with_context(|| format!("running the {row} row"))?;
    ensure!(output.status.success(), "the {row} row failed");
    let line: Value = serde_json::from_slice(&output.stdout)
        .with_context(|| format!("the {row} row printed no result"))?;
    let samples: Vec<f64> = line
        .get("samples")
        .and_then(Value::as_array)
        .context("no samples")?
        .iter()
        .filter_map(Value::as_f64)
        .collect();
    ensure!(!samples.is_empty(), "the {row} row has no samples");
    Ok(Result {
        unit: line
            .get("unit")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        samples,
    })
}

/// Appends this run to `target/bench-history.jsonl`.
fn record(root: &Path, results: &[(&str, Result)]) -> anyhow::Result<()> {
    let target = fixtures_dir(root)
        .parent()
        .map_or_else(|| root.join("target"), Path::to_path_buf);
    let time = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    let rows: serde_json::Map<String, Value> = results
        .iter()
        .map(|(name, result)| {
            let value = serde_json::json!({
                "unit": result.unit,
                "median": result.median(),
                "p95": result.p95(),
                "samples": result.samples,
            });
            ((*name).to_owned(), value)
        })
        .collect();
    let line = serde_json::json!({ "time": time, "rows": rows });
    let mut history = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(target.join("bench-history.jsonl"))?;
    std::io::Write::write_all(&mut history, format!("{line}\n").as_bytes())?;
    Ok(())
}

/// The nearest-rank percentile `p` (0 to 100) of `samples`: the smallest sample at least
/// `p` % of the samples are not above.
fn percentile(samples: &[f64], p: usize) -> f64 {
    let mut sorted = samples.to_vec();
    sorted.sort_by(f64::total_cmp);
    let rank = (p * sorted.len()).div_ceil(100).max(1);
    sorted.get(rank - 1).copied().unwrap_or(f64::NAN)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentiles_use_the_nearest_rank() {
        let samples = [5.0, 1.0, 4.0, 2.0, 3.0, 10.0, 9.0, 8.0, 7.0, 6.0];
        assert_eq!(percentile(&samples, 50), 5.0);
        assert_eq!(percentile(&samples, 95), 10.0);
        assert_eq!(percentile(&[3.0], 95), 3.0);
    }

    #[test]
    fn a_median_over_budget_by_more_than_a_fifth_fails() {
        let row = Row {
            name: "x",
            title: "x",
            budget: Budget::Ms(100.0),
        };
        let result = |ms: f64| Result {
            unit: "ms".to_owned(),
            samples: vec![ms],
        };
        assert_eq!(judge(&row, &result(90.0), &[]).1, "ok");
        assert_eq!(judge(&row, &result(115.0), &[]).1, "ok (within 20 %)");
        assert_eq!(judge(&row, &result(121.0), &[]).1, "OVER");
    }

    #[test]
    fn a_ratio_budget_compares_with_its_reference_row() {
        let row = Row {
            name: "ours",
            title: "ours",
            budget: Budget::TimesRow {
                of: "theirs",
                factor: 1.5,
            },
        };
        let result = |ms: f64| Result {
            unit: "ms".to_owned(),
            samples: vec![ms],
        };
        let reference = [("theirs", result(100.0))];
        assert_eq!(judge(&row, &result(150.0), &reference).1, "ok");
        assert_eq!(judge(&row, &result(190.0), &reference).1, "OVER");
    }
}
