//! `cargo xtask bench-t3code`: the opt-in real-repository benchmark and visual survey.
//!
//! Runs the `#[ignore]`d tests of `crates/lycoris-app/tests/it/bench_t3code.rs` one at a
//! time over the clone named by `--repo <path>` or `LYCORIS_BENCH_REPO` (a clone of a large
//! team repository; the recorded fixtures are from the T3 Code repository), then prints their rows
//! as one table against the budgets. The tests never write to the clone: they build a
//! copy-on-write mirror in a temporary directory, which must sit on the clone's file system,
//! so this command points `TMPDIR` at `target/tmp/bench-t3code-mirrors/` and removes it
//! afterwards.
//!
//! Options:
//!
//! - `--profile <name>` builds the test binary with that Cargo profile (`profiling` gives
//!   optimised timings comparable with the budgets; the default debug build reads high).
//! - `--github` also runs the replay suite over the recorded GitHub fixtures
//!   (`bench_t3code_github::replay_`), which needs no clone.
//! - `--survey` renders every screen over the clone and the fixtures at four window sizes in
//!   both themes into `.qa/t3code/` (GPU required, one test at a time).
//! - Any other argument filters the bench tests by name (`engine_history`, `app_screens`).
//!
//! The command fails when a test fails, not when a row is over its budget: it is a report.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, bail, ensure};
use serde_json::Value;

/// The variable naming the clone, read by the tests.
const REPO_VAR: &str = "LYCORIS_BENCH_REPO";

/// What the command was asked to do.
struct Options {
    repo: Option<PathBuf>,
    profile: Option<String>,
    github: bool,
    survey: bool,
    filters: Vec<String>,
}

/// The clone named by [`REPO_VAR`], when set.
#[expect(
    clippy::disallowed_methods,
    reason = "a command-line tool reads its environment"
)]
fn repo_from_env() -> Option<PathBuf> {
    std::env::var_os(REPO_VAR).map(PathBuf::from)
}

fn parse(args: &[String]) -> anyhow::Result<Options> {
    let mut options = Options {
        repo: repo_from_env(),
        profile: None,
        github: false,
        survey: false,
        filters: Vec::new(),
    };
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--repo" => {
                options.repo = Some(PathBuf::from(args.next().context("--repo needs a path")?));
            }
            "--profile" => {
                options.profile = Some(args.next().context("--profile needs a name")?.clone());
            }
            "--github" => options.github = true,
            "--survey" => options.survey = true,
            other if other.starts_with("--") => bail!("unknown option `{other}`"),
            filter => options.filters.push(filter.to_owned()),
        }
    }
    Ok(options)
}

pub(crate) fn run(root: &Path, args: &[String]) -> anyhow::Result<()> {
    let options = parse(args)?;
    let repo = options
        .repo
        .clone()
        .with_context(|| format!("name the clone to measure with --repo <path> or {REPO_VAR}"))?;
    ensure!(
        repo.join(".git").is_dir(),
        "{} is not a non-bare clone",
        repo.display()
    );
    let results = root.join("target/tmp/bench-t3code/results.jsonl");
    if results.exists() {
        std::fs::remove_file(&results)
            .with_context(|| format!("removing stale {}", results.display()))?;
    }
    let mirrors = root.join("target/tmp/bench-t3code-mirrors");
    std::fs::create_dir_all(&mirrors).with_context(|| format!("creating {}", mirrors.display()))?;

    let mut filters: Vec<String> = if options.filters.is_empty() {
        vec!["bench_t3code::".to_owned()]
    } else {
        options
            .filters
            .iter()
            .map(|filter| format!("bench_t3code::{filter}"))
            .collect()
    };
    if options.github {
        filters.push("bench_t3code_github::replay_".to_owned());
    }
    let outcome = cargo_test(root, &options, &repo, &mirrors, &filters, &[]);
    let survey = if options.survey {
        let out_dir = root.join(".qa/t3code");
        std::fs::create_dir_all(&out_dir)
            .with_context(|| format!("creating {}", out_dir.display()))?;
        cargo_test(
            root,
            &options,
            &repo,
            &mirrors,
            &["bench_t3code_github::survey_".to_owned()],
            &[
                ("LYCORIS_SCREENS_DIR", out_dir.as_os_str()),
                ("LYCORIS_REQUIRE_GPU", "1".as_ref()),
            ],
        )
    } else {
        Ok(())
    };
    // Mirrors live in temporary directories the tests delete; remove whatever a crash left.
    std::fs::remove_dir_all(&mirrors).with_context(|| format!("removing {}", mirrors.display()))?;

    if results.exists() {
        let text = std::fs::read_to_string(&results)
            .with_context(|| format!("reading {}", results.display()))?;
        println!("{}", table(&text)?);
        println!("rows: {}", results.display());
    }
    outcome.and(survey)
}

/// Runs the named tests of the app's integration binary, niced, one test at a time.
fn cargo_test(
    root: &Path,
    options: &Options,
    repo: &Path,
    mirrors: &Path,
    filters: &[String],
    env: &[(&str, &std::ffi::OsStr)],
) -> anyhow::Result<()> {
    let mut command = crate::command("ionice");
    command.args(["-c3", "nice", "-n", "19", "cargo", "test", "-j", "3"]);
    if let Some(profile) = &options.profile {
        command.args(["--profile", profile]);
    }
    command
        .args(["--package", "lycoris-app", "--test", "it", "--"])
        .args(filters)
        .args(["--ignored", "--test-threads=1", "--nocapture"])
        .env(REPO_VAR, repo)
        .env("TMPDIR", mirrors)
        .current_dir(root);
    for (name, value) in env {
        command.env(name, value);
    }
    let status = command.status().context("running cargo test")?;
    ensure!(status.success(), "the bench tests failed ({status})");
    Ok(())
}

/// The rows of `jsonl` as a table: median and slowest sample, the budget and its verdict, the
/// memory the step took and its peak.
fn table(jsonl: &str) -> anyhow::Result<String> {
    let mut out = String::new();
    writeln!(
        out,
        "{:<8} {:<60} {:>10} {:>10} {:>12} {:>8} {:>8}  note",
        "group", "row", "median ms", "max ms", "budget", "+MB", "peak MB"
    )?;
    let mut profile = String::new();
    for line in jsonl.lines().filter(|line| !line.trim().is_empty()) {
        let row: Value = serde_json::from_str(line).context("a malformed result row")?;
        let number = |key: &str| row.get(key).and_then(Value::as_f64).unwrap_or(f64::NAN);
        let text = |key: &str| {
            row.get(key)
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned()
        };
        let median = number("median_ms");
        let budget = match row.get("budget_ms").and_then(Value::as_f64) {
            Some(budget) if median <= budget => format!("ok ≤{budget:.0}"),
            Some(budget) => format!("OVER ≤{budget:.0}"),
            None => "—".to_owned(),
        };
        writeln!(
            out,
            "{:<8} {:<60} {:>10.1} {:>10.1} {:>12} {:>8.1} {:>8.1}  {}",
            text("group"),
            text("row"),
            median,
            number("max_ms"),
            budget,
            number("memory_delta_mb"),
            number("memory_peak_mb"),
            text("note")
        )?;
        profile = text("profile");
    }
    writeln!(
        out,
        "build: {profile} (the performance budgets are for optimised builds; use --profile profiling)"
    )?;
    Ok(out)
}
