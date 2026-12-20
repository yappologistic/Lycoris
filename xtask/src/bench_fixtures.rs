//! `cargo xtask bench-fixtures [--clean]`: generates the repositories and files the budget
//! benchmarks (`cargo xtask bench`) measure, under `target/bench-fixtures/`.
//!
//! Everything is deterministic (a seeded generator, fixed identities and dates), built with
//! `git fast-import` so no fixture takes more than a few seconds of git time, and generated
//! with a hermetic git environment so the user's configuration (hooks, signing, templates)
//! never runs. A fixture that already exists is kept; `--clean` deletes the whole folder.
//!
//! | Fixture | What it is |
//! |---|---|
//! | `files-100k/clean` | 100,000 small files in 5,000 directories, one commit, clean |
//! | `files-100k/dirty` | a linked worktree of the same repository with 1,000 files modified and 1,000 untracked files (half in existing directories, half in 25 new ones) |
//! | `files-5k` | 5,000 files, one commit: the "mid-size repository" of the startup budget |
//! | `history-100k` | 100,000 commits: a main line with a 10-commit topic branch merged after every 100 commits, a tag every tenth merge, the newest 20 topic branches kept, a commit-graph |
//! | `history-100k-nograph` | a copy of the same history without a commit-graph |
//! | `diff-50k.patch` | a 50,000-line unified diff of one file (every fourth line changed) |
//! | `highlight-5k.rs` | 5,000 lines of this repository's own Rust source |
//!
//! The total size is printed at the end (about 0.5 GB on btrfs, where small files are stored
//! inline in metadata).

use std::fmt::Write as _;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context as _, bail, ensure};

/// Directories of the large tree: `TOP × MID × LEAF` leaf directories.
const TOP: usize = 20;
const MID: usize = 25;
const LEAF: usize = 10;
/// Files per leaf directory: 5,000 leaves × 20 = 100,000 files.
const FILES_PER_LEAF: usize = 20;

/// Commits in the history fixture.
const HISTORY_COMMITS: usize = 100_000;
/// A topic branch is merged after this many commits on the main line...
const TOPIC_EVERY: usize = 100;
/// ...and holds this many commits.
const TOPIC_LENGTH: usize = 10;
/// Topic branches in the history: one per `TOPIC_EVERY + TOPIC_LENGTH + 1` commits.
const TOPICS: usize = HISTORY_COMMITS / (TOPIC_EVERY + TOPIC_LENGTH + 1);
/// The newest topics are kept as branches (`topic/<n>`), unmerged-looking decorations.
const KEPT_TOPICS: usize = 20;
/// The branch the other topics are built on, deleted after the import.
const SCRATCH_TOPIC: &str = "scratch-topic";
/// Files the history commits modify (one per commit), in directories of 20.
const HISTORY_FILES: usize = 1_000;
/// The first commit's time; each commit is a minute after the previous one.
const EPOCH: u64 = 1_600_000_000;

/// Lines on the old side of the diff fixture; every fourth one changes, which makes a diff
/// of `40,000 + 10,000` lines in one hunk.
const DIFF_OLD_LINES: usize = 40_000;
/// Lines of Rust in the highlighting fixture.
const HIGHLIGHT_LINES: usize = 5_000;

/// Runs the command.
pub(crate) fn run(root: &Path, args: &[String]) -> anyhow::Result<()> {
    let dir = fixtures_dir(root);
    match args {
        [] => generate(root, &dir),
        [flag] if flag == "--clean" => {
            if dir.exists() {
                fs::remove_dir_all(&dir).with_context(|| format!("removing {}", dir.display()))?;
            }
            println!("bench-fixtures: removed {}", dir.display());
            Ok(())
        }
        _ => bail!("usage: cargo xtask bench-fixtures [--clean]"),
    }
}

/// `target/bench-fixtures` in the workspace.
pub(crate) fn fixtures_dir(root: &Path) -> PathBuf {
    root.join("target").join("bench-fixtures")
}

/// Generates every missing fixture, then prints the folder's size.
fn generate(root: &Path, dir: &Path) -> anyhow::Result<()> {
    fs::create_dir_all(dir)?;
    let files = dir.join("files-100k");
    step("files-100k", &files.join("clean"), || large_tree(&files))?;
    step("files-5k", &dir.join("files-5k"), || {
        small_tree(&dir.join("files-5k"))
    })?;
    step("history-100k", &dir.join("history-100k"), || {
        history(&dir.join("history-100k"))
    })?;
    step(
        "history-100k-nograph",
        &dir.join("history-100k-nograph"),
        || copy_without_graph(&dir.join("history-100k"), &dir.join("history-100k-nograph")),
    )?;
    step("diff-50k.patch", &dir.join("diff-50k.patch"), || {
        diff_patch(dir)
    })?;
    step("highlight-5k.rs", &dir.join("highlight-5k.rs"), || {
        highlight_source(root, &dir.join("highlight-5k.rs"))
    })?;
    let size = du(dir)?;
    println!("bench-fixtures: {} ({size})", dir.display());
    Ok(())
}

/// Runs `build` unless `marker` exists, timing it.
fn step(
    name: &str,
    marker: &Path,
    build: impl FnOnce() -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    if marker.exists() {
        println!("bench-fixtures: {name} exists");
        return Ok(());
    }
    let started = std::time::Instant::now();
    build().with_context(|| format!("generating {name}"))?;
    println!(
        "bench-fixtures: {name} generated in {:.1} s",
        started.elapsed().as_secs_f64()
    );
    Ok(())
}

/// A small deterministic generator (`SplitMix64`), so fixtures are identical on every machine.
struct Seeded(u64);

impl Seeded {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A few lines of text, 120 to 400 bytes, that look like source.
    fn text(&mut self, path: &str) -> String {
        let lines = 3 + self.next() % 8;
        let mut text = String::new();
        for line in 0..lines {
            let _ = writeln!(
                text,
                "let value_{line} = {}; // {path}",
                self.next() % 100_000
            );
        }
        text
    }
}

/// The path of file `file` in leaf `leaf` of the large tree.
fn tree_path(leaf: usize, file: usize) -> String {
    let (top, rest) = (leaf / (MID * LEAF), leaf % (MID * LEAF));
    let (mid, low) = (rest / LEAF, rest % LEAF);
    format!("src{top:02}/module{mid:02}/part{low}/file{file:02}.rs")
}

/// `files-100k/clean` and its `dirty` worktree.
fn large_tree(dir: &Path) -> anyhow::Result<()> {
    let clean = dir.join("clean");
    let leaves = TOP * MID * LEAF;
    let paths =
        (0..leaves).flat_map(|leaf| (0..FILES_PER_LEAF).map(move |file| tree_path(leaf, file)));
    one_commit_repo(&clean, paths, 1)?;

    let dirty = dir.join("dirty");
    let mut worktree = git(&clean, &["worktree", "add", "-q", "-b", "dirty"]);
    worktree.arg(&dirty).arg("main");
    succeed(worktree, "git worktree add")?;
    let mut seeded = Seeded(2);
    // 1,000 modified files spread evenly over the tree.
    for index in (0..leaves * FILES_PER_LEAF).step_by(100) {
        let path = tree_path(index / FILES_PER_LEAF, index % FILES_PER_LEAF);
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(dirty.join(&path))?;
        file.write_all(seeded.text(&path).as_bytes())?;
    }
    // 500 untracked files in existing directories, 500 in 25 new directories.
    for index in 0..500 {
        let path = format!("{}/untracked{index}.rs", parent(&tree_path(index * 10, 0)));
        write_file(&dirty.join(&path), &seeded.text(&path))?;
    }
    for index in 0..500 {
        let path = format!("generated{:02}/out{index}.txt", index / 20);
        write_file(&dirty.join(&path), &seeded.text(&path))?;
    }
    settle(&clean)?;
    settle(&dirty)
}

/// `files-5k`: 250 leaves of the same shape.
fn small_tree(dir: &Path) -> anyhow::Result<()> {
    let paths =
        (0..250).flat_map(|leaf| (0..FILES_PER_LEAF).map(move |file| tree_path(leaf, file)));
    one_commit_repo(dir, paths, 3)?;
    settle(dir)
}

/// A repository on `main` holding `paths` (seeded contents) in one commit, checked out.
fn one_commit_repo(
    dir: &Path,
    paths: impl Iterator<Item = String>,
    seed: u64,
) -> anyhow::Result<()> {
    init(dir)?;
    let mut seeded = Seeded(seed);
    let mut stream = String::new();
    let _ = writeln!(stream, "commit refs/heads/main");
    let _ = writeln!(
        stream,
        "committer Bench <bench@example.invalid> {EPOCH} +0000"
    );
    data(&mut stream, "Add the tree");
    for path in paths {
        let text = seeded.text(&path);
        let _ = writeln!(stream, "M 100644 inline {path}");
        data(&mut stream, &text);
    }
    fast_import(dir, &stream)?;
    succeed(
        git(dir, &["reset", "-q", "--hard", "main"]),
        "git reset --hard",
    )
}

/// `history-100k`.
fn history(dir: &Path) -> anyhow::Result<()> {
    init(dir)?;
    let mut stream = String::new();
    let mut mark = 0_usize;
    let mut time = EPOCH;
    let mut main_tip: Option<usize> = None;
    let mut topic = 0_usize;
    let mut made = 0_usize;
    // Commits on the main line since the last merge.
    let mut on_main = 0_usize;
    let mut commit = |stream: &mut String,
                      branch: &str,
                      from: Option<usize>,
                      merge: Option<usize>,
                      message: &str,
                      file: usize| {
        mark += 1;
        time += 60;
        let _ = writeln!(stream, "commit refs/heads/{branch}");
        let _ = writeln!(stream, "mark :{mark}");
        let _ = writeln!(
            stream,
            "author Developer {} <dev{}@example.invalid> {time} +0000",
            file % 7,
            file % 7
        );
        let _ = writeln!(
            stream,
            "committer Bench <bench@example.invalid> {time} +0000"
        );
        data(stream, message);
        if let Some(from) = from {
            let _ = writeln!(stream, "from :{from}");
        }
        if let Some(merge) = merge {
            let _ = writeln!(stream, "merge :{merge}");
        }
        let path = format!("area{:02}/file{:03}.txt", file % 50, file % HISTORY_FILES);
        let _ = writeln!(stream, "M 100644 inline {path}");
        data(stream, &format!("revision {mark}\n"));
        mark
    };
    while made < HISTORY_COMMITS {
        let tip = commit(
            &mut stream,
            "main",
            main_tip,
            None,
            &format!("Change {made}"),
            made,
        );
        main_tip = Some(tip);
        made += 1;
        on_main += 1;
        if on_main == TOPIC_EVERY && made + TOPIC_LENGTH < HISTORY_COMMITS {
            on_main = 0;
            topic += 1;
            // The last few topics stay as branches; the others are built on one scratch
            // branch that is deleted at the end, like merged branches that were cleaned up.
            let branch = if topic > TOPICS - KEPT_TOPICS {
                format!("topic/{topic}")
            } else {
                SCRATCH_TOPIC.to_owned()
            };
            let mut topic_tip = tip;
            for step in 0..TOPIC_LENGTH {
                topic_tip = commit(
                    &mut stream,
                    &branch,
                    Some(topic_tip),
                    None,
                    &format!("Topic {topic} step {step}"),
                    made + step,
                );
            }
            made += TOPIC_LENGTH;
            let merged = commit(
                &mut stream,
                "main",
                main_tip,
                Some(topic_tip),
                &format!("Merge topic {topic}"),
                made,
            );
            main_tip = Some(merged);
            made += 1;
            if topic.is_multiple_of(10) {
                let _ = writeln!(stream, "reset refs/tags/v{}.0", topic / 10);
                let _ = writeln!(stream, "from :{merged}\n");
            }
        }
    }
    fast_import(dir, &stream)?;
    succeed(
        git(
            dir,
            &["update-ref", "-d", &format!("refs/heads/{SCRATCH_TOPIC}")],
        ),
        "git update-ref -d",
    )?;
    succeed(
        git(dir, &["reset", "-q", "--hard", "main"]),
        "git reset --hard",
    )?;
    succeed(
        git(dir, &["commit-graph", "write", "--reachable"]),
        "git commit-graph write",
    )
}

/// `history-100k-nograph`: a clone that copies the objects but not the commit-graph.
fn copy_without_graph(from: &Path, to: &Path) -> anyhow::Result<()> {
    let mut command = git(from, &["clone", "-q", "--no-local"]);
    command.arg(from).arg(to);
    succeed(command, "git clone")?;
    let info = to.join(".git/objects/info");
    ensure!(
        !info.join("commit-graph").exists() && !info.join("commit-graphs").exists(),
        "the copy has a commit-graph"
    );
    Ok(())
}

/// `diff-50k.patch`: `git diff --no-index` of two generated files.
fn diff_patch(dir: &Path) -> anyhow::Result<()> {
    let scratch = dir.join("diff-scratch");
    fs::create_dir_all(&scratch)?;
    let mut seeded = Seeded(4);
    let (mut old, mut new) = (String::new(), String::new());
    for line in 0..DIFF_OLD_LINES {
        let text = format!(
            "    let item_{line} = compute({}, \"{}\");\n",
            seeded.next() % 1000,
            line * 7
        );
        old.push_str(&text);
        if line % 4 == 0 {
            let _ = writeln!(
                new,
                "    let item_{line} = compute_fast({}, \"{}\");",
                seeded.next() % 1000,
                line * 7
            );
        } else {
            new.push_str(&text);
        }
    }
    fs::write(scratch.join("old.rs"), old)?;
    fs::write(scratch.join("new.rs"), new)?;
    let output = git(
        &scratch,
        &[
            "diff",
            "--no-index",
            "--no-color",
            "--unified=3",
            "old.rs",
            "new.rs",
        ],
    )
    .output()
    .context("git diff --no-index")?;
    // `--no-index` exits 1 when the files differ.
    ensure!(
        output.status.code() == Some(1),
        "git diff --no-index failed"
    );
    fs::write(dir.join("diff-50k.patch"), &output.stdout)?;
    fs::remove_dir_all(&scratch)?;
    let lines = String::from_utf8_lossy(&output.stdout).lines().count();
    println!("bench-fixtures: diff-50k.patch has {lines} lines");
    Ok(())
}

/// `highlight-5k.rs`: the first 5,000 lines of `crates/*/src/**/*.rs`, sorted by path.
fn highlight_source(root: &Path, out: &Path) -> anyhow::Result<()> {
    let mut files = Vec::new();
    collect_rust(&root.join("crates"), &mut files)?;
    files.sort();
    let mut text = String::new();
    let mut lines = 0;
    'files: for file in files {
        for line in fs::read_to_string(&file)?.lines() {
            text.push_str(line);
            text.push('\n');
            lines += 1;
            if lines == HIGHLIGHT_LINES {
                break 'files;
            }
        }
    }
    ensure!(
        lines == HIGHLIGHT_LINES,
        "the workspace has fewer than {HIGHLIGHT_LINES} lines of Rust"
    );
    fs::write(out, text)?;
    Ok(())
}

/// Every `.rs` file under a `src` directory below `dir`.
fn collect_rust(dir: &Path, files: &mut Vec<PathBuf>) -> anyhow::Result<()> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            if path
                .file_name()
                .is_some_and(|name| name == "target" || name == "tests" || name == "benches")
            {
                continue;
            }
            collect_rust(&path, files)?;
        } else if path.extension().is_some_and(|ext| ext == "rs")
            && path
                .components()
                .any(|component| component.as_os_str() == "src")
        {
            files.push(path);
        }
    }
    Ok(())
}

/// `git init` on `main`.
fn init(dir: &Path) -> anyhow::Result<()> {
    fs::create_dir_all(dir)?;
    succeed(git(dir, &["init", "-q", "-b", "main"]), "git init")
}

/// Feeds `stream` to `git fast-import` in `dir`.
fn fast_import(dir: &Path, stream: &str) -> anyhow::Result<()> {
    let mut child = git(dir, &["fast-import", "--quiet", "--done"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .context("starting git fast-import")?;
    let mut stdin = child.stdin.take().context("fast-import's stdin")?;
    stdin.write_all(stream.as_bytes())?;
    stdin.write_all(b"done\n")?;
    drop(stdin);
    ensure!(child.wait()?.success(), "git fast-import failed");
    Ok(())
}

/// Makes the index's stat data current, so status runs against a settled index like on a
/// developer's machine: entries written in the same second as the index would otherwise be
/// "racily clean" and re-read on every status.
fn settle(dir: &Path) -> anyhow::Result<()> {
    // The index must be strictly newer than every file, at whole-second resolution.
    #[expect(
        clippy::disallowed_methods,
        reason = "a command-line tool waiting out the file system's timestamp resolution"
    )]
    std::thread::sleep(Duration::from_millis(1100));
    // Exits 1 in the dirty worktree, where modified files "need update"; that is expected.
    git(dir, &["update-index", "-q", "--refresh"]).status()?;
    Ok(())
}

/// Appends a fast-import `data` command holding `text`.
fn data(stream: &mut String, text: &str) {
    let _ = writeln!(stream, "data {}", text.len());
    stream.push_str(text);
    stream.push('\n');
}

fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(parent, _)| parent)
}

fn write_file(path: &Path, text: &str) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, text)?;
    Ok(())
}

/// A git command in `dir` with a hermetic environment: no system or global configuration,
/// a fixed identity, English messages.
pub(crate) fn git(dir: &Path, args: &[&str]) -> std::process::Command {
    let mut command = crate::command("git");
    command
        .current_dir(dir)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "Bench")
        .env("GIT_AUTHOR_EMAIL", "bench@example.invalid")
        .env("GIT_COMMITTER_NAME", "Bench")
        .env("GIT_COMMITTER_EMAIL", "bench@example.invalid")
        .env("LC_ALL", "C")
        .env("GIT_TERMINAL_PROMPT", "0");
    command
}

/// Runs `command`, failing with `what` when it does not succeed.
fn succeed(mut command: std::process::Command, what: &str) -> anyhow::Result<()> {
    let status = command
        .status()
        .with_context(|| format!("running {what}"))?;
    ensure!(status.success(), "{what} failed");
    Ok(())
}

/// `du -sh` of `dir`.
fn du(dir: &Path) -> anyhow::Result<String> {
    let output = crate::command("du").arg("-sh").arg(dir).output()?;
    Ok(String::from_utf8_lossy(&output.stdout)
        .split_whitespace()
        .next()
        .unwrap_or("?")
        .to_owned())
}
