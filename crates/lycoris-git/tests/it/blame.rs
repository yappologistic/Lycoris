//! Blame against `git blame --porcelain`: the commit of every line, across moves inside the
//! file, a rename and a merge; stepping back to the previous version; the outcomes; and a
//! partial clone, where a blame must report missing contents instead of downloading them.

use std::path::Path;

use bstr::BStr;
use lycoris_git::{
    BlameChunk, BlameFile, BlameOutcome, FileLogOutcome, GitError, HistoryRead, Interrupt, Oid,
    Repository, RepositoryOptions,
};
use lycoris_testkit::{TestRepo, git_in};

use crate::support::{env, open};

/// A file moved around inside itself, renamed with an edit, changed on a side branch under
/// its old name and merged.
pub(crate) fn storied_repo() -> TestRepo {
    TestRepo::script(
        r"printf code.rs alpha\nbeta\ngamma\ndelta\nepsilon\nzeta\neta\ntheta\n
          commit first
          printf code.rs alpha\nBETA\ngamma\ndelta\nepsilon\nzeta\neta\ntheta\n
          commit second
          printf code.rs zeta\neta\nalpha\nBETA\ngamma\ndelta\nepsilon\ntheta\n
          commit move a block
          branch side
          mv code.rs 'src/new name.rs'
          printf 'src/new name.rs' zeta\neta\nalpha\nBETA\ngamma\nDELTA\nepsilon\ntheta\n
          commit rename and edit
          switch -q side
          printf code.rs zeta\neta\nalpha\nBETA\ngamma\ndelta\nepsilon\ntheta\niota\n
          commit side adds a line
          switch -q main
          merge side
          printf 'src/new name.rs' zeta\nETA\nalpha\nBETA\ngamma\nDELTA\nepsilon\ntheta\niota\n
          commit after the merge",
    )
}

pub(crate) fn oid(repo: &TestRepo, rev: &str) -> Oid {
    repo.rev_parse(rev).parse().unwrap()
}

/// The commit of each line (index 0 = line 1) according to `git blame --porcelain`.
fn porcelain_commits(repo: &TestRepo, rev: &str, path: &str) -> Vec<String> {
    let output = repo.git_output(&["blame", "--porcelain", rev, "--", path]);
    assert!(output.status.success(), "git blame {rev} -- {path}");
    let mut commits: Vec<(usize, String)> = Vec::new();
    for line in output.stdout.split(|&byte| byte == b'\n') {
        // Content lines start with a tab; a header line is `<id> <original> <final> [count]`.
        let Ok(text) = std::str::from_utf8(line) else {
            continue;
        };
        let fields: Vec<&str> = text.split(' ').collect();
        let is_header = matches!(fields.len(), 3 | 4)
            && fields[0].len() == 40
            && fields[0].bytes().all(|byte| byte.is_ascii_hexdigit())
            && fields[1..].iter().all(|field| field.parse::<u32>().is_ok());
        if is_header {
            commits.push((fields[2].parse().unwrap(), fields[0].to_owned()));
        }
    }
    commits.sort();
    for (index, (line, _)) in commits.iter().enumerate() {
        assert_eq!(*line, index + 1, "porcelain names every line once");
    }
    commits.into_iter().map(|(_, commit)| commit).collect()
}

/// Runs the engine's blame and returns its chunks and the commit of each line.
fn engine_blame(engine: &Repository, at: Oid, path: &str) -> (Vec<BlameChunk>, Vec<String>) {
    let mut chunks = Vec::new();
    let outcome = engine
        .blame(
            BStr::new(path),
            at,
            |chunk| chunks.push(chunk),
            &Interrupt::new(),
        )
        .unwrap();
    assert_eq!(outcome, BlameOutcome::Done);
    let total: u32 = chunks.iter().map(|chunk| chunk.lines).sum();
    let mut lines: Vec<Option<String>> = vec![None; total as usize];
    for chunk in &chunks {
        for offset in 0..chunk.lines {
            let slot = &mut lines[(chunk.final_line - 1 + offset) as usize];
            assert!(
                slot.is_none(),
                "line {} blamed twice",
                chunk.final_line + offset
            );
            *slot = Some(chunk.commit.oid.to_string());
        }
    }
    let lines = lines
        .into_iter()
        .map(|line| line.expect("every line is blamed"))
        .collect();
    (chunks, lines)
}

#[test]
fn every_line_has_the_commit_git_blames() {
    let repo = storied_repo();
    let engine = open(&repo);
    for (rev, path) in [
        ("HEAD", "src/new name.rs"),
        ("HEAD~1", "src/new name.rs"),
        ("side", "code.rs"),
        ("HEAD~4", "code.rs"),
    ] {
        let (_, lines) = engine_blame(&engine, oid(&repo, rev), path);
        assert_eq!(
            lines,
            porcelain_commits(&repo, rev, path),
            "{path} at {rev}"
        );
    }
    // The fixture really exercises a merge, a rename and several commits.
    let (chunks, lines) = engine_blame(&engine, oid(&repo, "HEAD"), "src/new name.rs");
    let distinct: std::collections::BTreeSet<&String> = lines.iter().collect();
    assert!(distinct.len() >= 5, "{distinct:?}");
    assert!(chunks.iter().any(|chunk| chunk.path == "code.rs"));
    assert!(chunks.iter().any(|chunk| chunk.path == "src/new name.rs"));
}

#[test]
fn chunks_name_the_author_summary_and_original_lines() {
    let repo = storied_repo();
    let engine = open(&repo);
    let (chunks, _) = engine_blame(&engine, oid(&repo, "HEAD"), "src/new name.rs");
    let renamed = chunks
        .iter()
        .find(|chunk| chunk.commit.summary == "rename and edit")
        .expect("the rename's edited line is blamed on it");
    assert_eq!(renamed.commit.oid, oid(&repo, "HEAD~2"));
    assert_eq!((renamed.final_line, renamed.lines), (6, 1));
    assert_eq!(
        renamed.commit.author,
        repo.git(&["log", "-1", "--format=%aN"]).trim()
    );
    assert_eq!(
        renamed.commit.author_mail,
        repo.git(&["log", "-1", "--format=%aE"]).trim()
    );
    assert_eq!(
        renamed.commit.author_time.to_string(),
        repo.git(&["log", "-1", "--format=%at", "HEAD~2"]).trim()
    );
    // "alpha" was line 1 when first committed and is line 3 now.
    let first = chunks
        .iter()
        .find(|chunk| chunk.commit.summary == "first" && chunk.final_line == 3)
        .expect("alpha is blamed on the first commit");
    assert_eq!(first.original_line, 1);
    assert_eq!(first.path, "code.rs");
    assert_eq!(
        first.commit.previous, None,
        "the first commit added the file"
    );
}

#[test]
fn blame_prior_steps_to_the_parent_and_the_old_name() {
    let repo = storied_repo();
    let engine = open(&repo);
    let (chunks, _) = engine_blame(&engine, oid(&repo, "HEAD"), "src/new name.rs");
    let renamed = chunks
        .iter()
        .find(|chunk| chunk.commit.summary == "rename and edit")
        .unwrap();
    let previous = renamed
        .commit
        .previous
        .clone()
        .expect("the rename has a parent");
    assert_eq!(previous.commit, oid(&repo, "HEAD~2^"));
    assert_eq!(previous.path, "code.rs", "the path before the rename");
    let (_, lines) = engine_blame(&engine, previous.commit, "code.rs");
    assert_eq!(lines, porcelain_commits(&repo, "HEAD~2^", "code.rs"));
    assert!(
        !lines.contains(&renamed.commit.oid.to_string()),
        "one step back, the commit stepped over blames nothing"
    );
}

#[test]
fn odd_file_names_are_blamed_like_any_other() {
    let repo = TestRepo::new();
    for name in [
        "tab\there.txt",
        "quote\"d.txt",
        "-dash.txt",
        "*.txt",
        ":colon.txt",
        "é.txt",
    ] {
        repo.write(name, "one\ntwo\n");
    }
    repo.run("commit odd names");
    repo.write("tab\there.txt", "one\nTWO\n");
    repo.run("git mv 'quote\"d.txt' 'moved \"q\".txt'\ncommit change and rename");
    let engine = open(&repo);
    for name in [
        "tab\there.txt",
        "moved \"q\".txt",
        "-dash.txt",
        "*.txt",
        ":colon.txt",
        "é.txt",
    ] {
        let (chunks, lines) = engine_blame(&engine, oid(&repo, "HEAD"), name);
        assert_eq!(lines.len(), 2, "{name}");
        assert!(
            chunks
                .iter()
                .all(|chunk| chunk.path == name || chunk.path == "quote\"d.txt"),
            "{name}: {chunks:?}"
        );
    }
    let (chunks, _) = engine_blame(&engine, oid(&repo, "HEAD"), "tab\there.txt");
    let changed = chunks.iter().find(|chunk| chunk.final_line == 2).unwrap();
    let previous = changed.commit.previous.as_ref().unwrap();
    assert_eq!(previous.path, "tab\there.txt", "quoted names are decoded");
}

#[test]
fn what_cannot_be_blamed_is_an_outcome() {
    let repo = TestRepo::new();
    repo.write("text.txt", "one\n");
    repo.write("image.bin", b"\x89PNG\0\0binary\n");
    repo.write("dir/inner.txt", "x\n");
    repo.run("commit files");
    let engine = open(&repo);
    let head = oid(&repo, "HEAD");
    let blame = |path: &str| {
        let mut chunks = 0;
        let outcome = engine
            .blame(BStr::new(path), head, |_| chunks += 1, &Interrupt::new())
            .unwrap();
        (outcome, chunks)
    };
    assert_eq!(blame("text.txt"), (BlameOutcome::Done, 1));
    assert_eq!(blame("image.bin"), (BlameOutcome::Binary, 0));
    assert_eq!(blame("missing.txt"), (BlameOutcome::NotFound, 0));
    assert_eq!(
        blame("dir"),
        (BlameOutcome::NotFound, 0),
        "a directory is not a file"
    );
    assert_eq!(blame(""), (BlameOutcome::NotFound, 0));
    assert_eq!(blame("/etc/hostname"), (BlameOutcome::NotFound, 0));

    let file = |path: &str| engine.blame_file(BStr::new(path), head).unwrap();
    assert_eq!(file("text.txt"), BlameFile::Text(b"one\n".to_vec()));
    assert_eq!(file("image.bin"), BlameFile::Binary);
    assert_eq!(file("missing.txt"), BlameFile::NotFound);
    let unknown: Oid = "0123456789012345678901234567890123456789".parse().unwrap();
    assert!(matches!(
        engine.blame_file(BStr::new("text.txt"), unknown),
        Err(GitError::NotFound { .. })
    ));
}

#[test]
fn an_interrupted_blame_is_cancelled() {
    let repo = storied_repo();
    let engine = open(&repo);
    let interrupt = Interrupt::new();
    interrupt.interrupt();
    let result = engine.blame(
        BStr::new("src/new name.rs"),
        oid(&repo, "HEAD"),
        |_| panic!("no chunk after an interrupt set before the start"),
        &interrupt,
    );
    assert!(
        matches!(result, Err(GitError::Cancelled { .. })),
        "{result:?}"
    );
}

/// A blobless clone of [`storied_repo`] whose every fetch from the promisor remote leaves a
/// marker file behind. Returns the fixture holding it, the clone's directory and the marker.
fn partial_clone(origin: &TestRepo) -> (TestRepo, std::path::PathBuf, std::path::PathBuf) {
    origin.git(&["config", "uploadpack.allowFilter", "true"]);
    let holder = TestRepo::new();
    let url = format!("file://{}", origin.path().display());
    holder.git(&[
        "clone",
        "-q",
        "--filter=blob:none",
        "--no-checkout",
        &url,
        "partial",
    ]);
    let clone = holder.path().join("partial");
    let marker = holder.path().join("fetched");
    let upload_pack = format!("touch '{}'; git-upload-pack", marker.display());
    git_in(
        &clone,
        &["config", "remote.origin.uploadpack", &upload_pack],
    );
    (holder, clone, marker)
}

fn open_at(holder: &TestRepo, dir: &Path) -> Repository {
    Repository::discover_with(
        dir,
        RepositoryOptions {
            env: env(holder),
            ..RepositoryOptions::default()
        },
    )
    .unwrap()
}

#[test]
fn a_partial_clone_reports_missing_contents_and_fetches_nothing() {
    let origin = storied_repo();
    let (holder, clone, marker) = partial_clone(&origin);
    let engine = open_at(&holder, &clone);
    let head = oid(&origin, "HEAD");
    let path = BStr::new("src/new name.rs");

    // Nothing is there yet: not even the file to show.
    assert_eq!(
        engine.blame_file(path, head).unwrap(),
        BlameFile::MissingObjects
    );
    let outcome = engine.blame(path, head, |_| {}, &Interrupt::new()).unwrap();
    assert_eq!(outcome, BlameOutcome::MissingObjects);
    assert!(!marker.exists(), "the blame asked the remote for objects");

    // With only the newest version downloaded (as after a checkout), the file shows, and the
    // blame stops at the first older version it needs.
    git_in(
        &clone,
        &["cat-file", "-p", &format!("{head}:src/new name.rs")],
    );
    assert!(marker.exists(), "the fixture's marker sees a real fetch");
    std::fs::remove_file(&marker).unwrap();
    assert!(matches!(
        engine.blame_file(path, head).unwrap(),
        BlameFile::Text(_)
    ));
    let outcome = engine.blame(path, head, |_| {}, &Interrupt::new()).unwrap();
    assert_eq!(outcome, BlameOutcome::MissingObjects);

    let outcome = engine
        .file_log(path, head, true, |_| {}, &Interrupt::new())
        .unwrap();
    assert_eq!(outcome, FileLogOutcome::MissingObjects);
    let outcome = engine
        .line_log(path, head, 1..=2, |_| {}, &Interrupt::new())
        .unwrap();
    assert_eq!(outcome, FileLogOutcome::MissingObjects);
    assert!(
        !marker.exists(),
        "a history read asked the remote for objects"
    );
}

#[test]
fn downloading_the_missing_contents_makes_each_read_complete() {
    let origin = storied_repo();
    let (holder, clone, marker) = partial_clone(&origin);
    let engine = open_at(&holder, &clone);
    let head = oid(&origin, "HEAD");
    let path = BStr::new("src/new name.rs");
    let reads = [
        HistoryRead::Blame {
            path: path.to_owned(),
            at: head,
        },
        HistoryRead::FileLog {
            path: path.to_owned(),
            at: head,
            follow: true,
        },
        HistoryRead::LineLog {
            path: path.to_owned(),
            at: head,
            lines: 1..=2,
        },
    ];
    for read in &reads {
        engine
            .download_history_contents(read, &env(&holder), &Interrupt::new())
            .unwrap();
    }
    assert!(marker.exists(), "the download fetched from the remote");
    std::fs::remove_file(&marker).unwrap();

    let (_, lines) = engine_blame(&engine, head, "src/new name.rs");
    assert_eq!(lines, porcelain_commits(&origin, "HEAD", "src/new name.rs"));
    let mut followed = 0;
    let outcome = engine
        .file_log(path, head, true, |_| followed += 1, &Interrupt::new())
        .unwrap();
    assert_eq!(outcome, FileLogOutcome::Done);
    assert!(followed >= 4, "{followed}");
    let outcome = engine
        .line_log(path, head, 1..=2, |_| {}, &Interrupt::new())
        .unwrap();
    assert_eq!(outcome, FileLogOutcome::Done);
    assert!(!marker.exists(), "after the download the reads are local");
}
