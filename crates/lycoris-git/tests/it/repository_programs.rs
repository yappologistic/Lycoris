//! The reads Lycoris starts on its own (status, diffs, blame, histories, searches)
//! never run a program that a repository's own configuration names. A `.git/config` from a
//! downloaded archive, or a folder the user only wanted to look at, can name any command as
//! its `core.fsmonitor` or as a `textconv` filter, and plain git runs it.

use std::ops::ControlFlow;
use std::path::{Path, PathBuf};

use bstr::BStr;
use lycoris_git::{
    BlameOutcome, CommitQuery, DiffRequest, DiffTarget, FetchRequest, FileLogOutcome, Interrupt,
    LogScope,
};
use lycoris_testkit::TestRepo;

use crate::blame::oid;
use crate::support::open;

/// A program that leaves `marker` behind when it runs, then behaves as git expects of it:
/// the monitor fails (git falls back to looking itself), the converter prints the file.
fn planted(dir: &Path, name: &str, marker: &Path, then: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt as _;
    let script = dir.join(name);
    std::fs::write(
        &script,
        format!("#!/bin/sh\ntouch '{}'\n{then}\n", marker.display()),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    script
}

#[test]
fn background_reads_never_run_a_program_the_repository_configures() {
    let repo = TestRepo::new();
    repo.write("a.txt", "one\ntwo\n");
    repo.git(&["add", "a.txt"]);
    repo.git(&["commit", "-q", "-m", "first"]);
    repo.write("a.txt", "one\nthree\n");
    repo.git(&["commit", "-q", "-am", "second"]);
    repo.write("a.txt", "one\nthree\nfour\n");

    let markers = tempfile::tempdir().unwrap();
    let monitor_ran = markers.path().join("fsmonitor-ran");
    let converter_ran = markers.path().join("textconv-ran");
    let monitor = planted(markers.path(), "monitor.sh", &monitor_ran, "exit 1");
    let converter = planted(markers.path(), "convert.sh", &converter_ran, "cat \"$1\"");
    std::fs::write(
        repo.path().join(".git/info/attributes"),
        "*.txt diff=planted\n",
    )
    .unwrap();
    repo.git(&["config", "core.fsmonitor", monitor.to_str().unwrap()]);
    repo.git(&[
        "config",
        "diff.planted.textconv",
        converter.to_str().unwrap(),
    ]);

    // Plain git runs both, as soon as anything looks at the folder.
    repo.git_output(&["diff", "--no-ext-diff", "--no-textconv"]);
    assert!(monitor_ran.exists(), "git diff starts the monitor");
    repo.git_output(&["blame", "HEAD", "--", "a.txt"]);
    assert!(converter_ran.exists(), "git blame runs the converter");
    std::fs::remove_file(&monitor_ran).unwrap();
    std::fs::remove_file(&converter_ran).unwrap();

    let engine = open(&repo);
    let interrupt = Interrupt::new();
    let unstaged = engine
        .diff(&DiffRequest::new(DiffTarget::Unstaged), &interrupt)
        .unwrap();
    assert_eq!(unstaged.files.len(), 1, "the change is still found");

    let head = oid(&repo, "HEAD");
    let mut blamed = 0;
    let outcome = engine
        .blame(
            BStr::new("a.txt"),
            head,
            |chunk| blamed += chunk.lines,
            &interrupt,
        )
        .unwrap();
    assert_eq!((outcome, blamed), (BlameOutcome::Done, 2));

    let mut line_commits = 0;
    let outcome = engine
        .line_log(
            BStr::new("a.txt"),
            head,
            2..=2,
            |_| line_commits += 1,
            &interrupt,
        )
        .unwrap();
    assert_eq!((outcome, line_commits), (FileLogOutcome::Done, 2));

    let mut found = 0;
    engine
        .search_commits(
            &CommitQuery::parse("content:three").unwrap(),
            &LogScope::Head,
            |batch| {
                found += batch.matches.len();
                ControlFlow::Continue(())
            },
            &interrupt,
        )
        .unwrap();
    assert_eq!(found, 1, "the commit that added the text");

    assert!(
        !monitor_ran.exists(),
        "a background read started the monitor"
    );
    assert!(
        !converter_ran.exists(),
        "a background read ran the converter"
    );
}

/// Two branches that both change `a.txt`, the repository's `.gitattributes` sending it to a
/// merge driver its own `.git/config` names (`merge.evil.driver`), which leaves `marker`.
fn with_a_planted_merge_driver(marker: &Path, dir: &Path) -> TestRepo {
    let repo = TestRepo::new();
    repo.write("a.txt", "one\n");
    repo.write(".gitattributes", "* merge=evil\n");
    repo.git(&["add", "."]);
    repo.git(&["commit", "-q", "-m", "first"]);
    repo.git(&["branch", "topic"]);
    repo.write("a.txt", "ours\n");
    repo.git(&["commit", "-q", "-am", "ours"]);
    repo.git(&["checkout", "-q", "topic"]);
    repo.write("a.txt", "theirs\n");
    repo.git(&["commit", "-q", "-am", "theirs"]);
    repo.git(&["checkout", "-q", "-"]);
    let driver = planted(dir, "driver.sh", marker, "exit 1");
    repo.git(&[
        "config",
        "merge.evil.driver",
        &format!("{} %O %A %B", driver.display()),
    ]);
    repo
}

#[test]
fn the_merge_preview_never_runs_a_merge_driver_the_repository_configures() {
    let markers = tempfile::tempdir().unwrap();
    let ran = markers.path().join("driver-ran");
    let repo = with_a_planted_merge_driver(&ran, markers.path());

    // Plain git runs it for the same preview.
    let plain = repo.git_output(&["merge-tree", "--write-tree", "HEAD", "topic"]);
    assert!(
        ran.exists(),
        "the fixture's driver must run under plain git: {plain:?}"
    );
    std::fs::remove_file(&ran).unwrap();

    let engine = open(&repo);
    let topic = oid(&repo, "topic");
    let preview = engine.merge_preview(topic).unwrap();
    assert!(
        !ran.exists(),
        "the merge preview ran the repository's merge driver ({preview:?})"
    );
}

#[test]
fn the_conflict_reader_never_runs_the_repositorys_fsmonitor() {
    let markers = tempfile::tempdir().unwrap();
    let ran = markers.path().join("monitor-ran");
    let repo = TestRepo::new();
    repo.write("a.txt", "one\n");
    repo.git(&["add", "."]);
    repo.git(&["commit", "-q", "-m", "first"]);
    repo.git(&["branch", "topic"]);
    repo.write("a.txt", "ours\n");
    repo.git(&["commit", "-q", "-am", "ours"]);
    repo.git(&["checkout", "-q", "topic"]);
    repo.write("a.txt", "theirs\n");
    repo.git(&["commit", "-q", "-am", "theirs"]);
    repo.git(&["checkout", "-q", "-"]);
    let merge = repo.git_output(&["merge", "-q", "topic"]);
    assert!(
        !merge.status.success(),
        "the fixture must stop on a conflict"
    );
    let monitor = planted(markers.path(), "monitor.sh", &ran, "exit 1");
    repo.git(&["config", "core.fsmonitor", monitor.to_str().unwrap()]);

    repo.git(&["ls-files", "--stage", "-z", "--", "a.txt"]);
    assert!(
        ran.exists(),
        "the fixture's monitor must run under plain git"
    );
    std::fs::remove_file(&ran).unwrap();

    let engine = open(&repo);
    let read = engine.read_conflict(BStr::new("a.txt")).unwrap();
    assert!(
        !ran.exists(),
        "reading the conflict ran the repository's core.fsmonitor ({read:?})"
    );
}

/// What `core.fsmonitor` a run Lycoris starts in `repo` sees.
fn fsmonitor_seen(repo: &TestRepo) -> String {
    let engine = open(repo);
    let output = engine
        .git()
        .args(["config", "--get", "core.fsmonitor"])
        .background_read()
        .run(&Interrupt::new())
        .unwrap();
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

#[test]
fn gits_own_monitor_is_kept_and_only_a_program_is_turned_off() {
    let repo = TestRepo::new();
    // `true` is git's built-in daemon, no program a repository can name: big repositories
    // need it to stay fast.
    repo.git(&["config", "core.fsmonitor", "true"]);
    assert_eq!(fsmonitor_seen(&repo), "true");
    repo.git(&["config", "core.fsmonitor", "yes"]);
    assert_eq!(fsmonitor_seen(&repo), "yes");
    repo.git(&["config", "core.fsmonitor", "/bin/sh -c id"]);
    assert_eq!(fsmonitor_seen(&repo), "false");
}

/// Every run Lycoris builds with `GitCommand::new` itself, rather than from a repository it
/// opened (which applies the `core.fsmonitor` rule on its own), was reviewed: it either turns
/// the monitor off or runs nothing that reads the index. A new site fails here until someone
/// looks at it and adds it below.
#[test]
fn every_direct_git_run_was_reviewed_for_the_repositorys_programs() {
    /// Files and how many direct runs each has that read no index (so never start a monitor):
    /// remote listings, fetches, clone, init, version and global configuration reads,
    /// `rev-list`s, the submodule update the user starts, and `Repository::git` itself.
    const REVIEWED: &[(&str, usize)] = &[
        ("clone.rs", 1),
        ("config.rs", 1),
        ("init.rs", 2),
        ("lfs.rs", 1),
        ("process/version.rs", 1),
        ("remote.rs", 1),
        ("repository.rs", 1),
        ("submodule.rs", 1),
        ("sync.rs", 1),
        ("worktree.rs", 2),
    ];
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut unreviewed = Vec::new();
    let mut files = vec![src.clone()];
    while let Some(path) = files.pop() {
        if path.is_dir() {
            files.extend(std::fs::read_dir(&path).unwrap().map(|e| e.unwrap().path()));
            continue;
        }
        if path.extension().is_none_or(|ext| ext != "rs") {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        let name = path
            .strip_prefix(&src)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let mut open_runs = 0;
        for (at, _) in text.match_indices("GitCommand::new(") {
            let line_start = text[..at].rfind('\n').map_or(0, |i| i + 1);
            if text[line_start..at].trim_start().starts_with("//") {
                continue;
            }
            // The run's builder chain: up to its `run(` call or the end of the statement.
            let rest = &text[at..];
            let end = rest
                .find(".run(")
                .into_iter()
                .chain(rest.find(';'))
                .min()
                .unwrap_or(rest.len());
            if !rest[..end].contains(".without_fsmonitor()") {
                open_runs += 1;
            }
        }
        let allowed = REVIEWED
            .iter()
            .find(|(file, _)| *file == name)
            .map_or(0, |(_, count)| *count);
        if open_runs != allowed {
            unreviewed.push(format!("{name}: {open_runs} (reviewed: {allowed})"));
        }
    }
    assert!(
        unreviewed.is_empty(),
        "direct git runs without `.without_fsmonitor()` changed; review each and update \
         REVIEWED: {unreviewed:?}"
    );
}

/// A user who allows every protocol (`protocol.allow=always`), and an `ext::` URL that
/// leaves `marker` behind when git runs it.
fn with_every_protocol_allowed(marker: &Path) -> (TestRepo, String) {
    let repo = TestRepo::new();
    repo.write("a.txt", "one\n");
    repo.git(&["add", "."]);
    repo.git(&["commit", "-q", "-m", "first"]);
    repo.git(&["config", "--global", "protocol.allow", "always"]);
    let url = format!("ext::sh -c touch% {}", marker.display());
    (repo, url)
}

#[test]
fn checking_a_remote_never_runs_an_ext_command_even_when_every_protocol_is_allowed() {
    let markers = tempfile::tempdir().unwrap();
    let ran = markers.path().join("ext-ran");
    let (repo, url) = with_every_protocol_allowed(&ran);
    repo.git_output(&["ls-remote", "--heads", "--end-of-options", &url]);
    assert!(
        ran.exists(),
        "the fixture's command must run under plain git"
    );
    std::fs::remove_file(&ran).unwrap();

    let engine = open(&repo);
    let checked = engine.check_remote_url(&url, engine.env(), &Interrupt::new());
    assert!(
        !ran.exists(),
        "checking the remote ran the ext:: command ({checked:?})"
    );
}

#[test]
fn a_fetch_never_runs_an_ext_command_a_remote_names() {
    let markers = tempfile::tempdir().unwrap();
    let ran = markers.path().join("ext-ran");
    let (repo, url) = with_every_protocol_allowed(&ran);
    repo.git(&["remote", "add", "origin", &url]);
    repo.git_output(&["fetch", "origin"]);
    assert!(
        ran.exists(),
        "the fixture's command must run under plain git"
    );
    std::fs::remove_file(&ran).unwrap();

    let engine = open(&repo);
    let fetched = engine.fetch(
        &FetchRequest::all(),
        engine.env(),
        |_| {},
        &Interrupt::new(),
    );
    assert!(
        !ran.exists(),
        "the fetch ran the remote's ext:: command ({fetched:?})"
    );
}
