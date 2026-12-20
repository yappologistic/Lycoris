//! File history and line history against `git log --follow`, the plain path-limited `git
//! log` and `git log -L`: the same commits in the same order, each with the file's path in
//! that commit.

use bstr::BStr;
use lycoris_diff::FileStatus;
use lycoris_git::{FileCommit, FileLogOutcome, GitError, Interrupt, Repository};
use lycoris_testkit::TestRepo;

use crate::blame::{oid, storied_repo};
use crate::support::open;

/// A file renamed twice, with changes between and at the renames.
fn twice_renamed() -> TestRepo {
    TestRepo::script(
        r"printf a.txt one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\n
          write other.txt unrelated
          commit add a
          printf a.txt one\nTWO\nthree\nfour\nfive\nsix\nseven\neight\n
          commit change two
          mv a.txt b.txt
          commit rename a to b
          write other.txt still unrelated
          commit elsewhere
          printf b.txt one\nTWO\nthree\nfour\nfive\nsix\nSEVEN\neight\n
          commit change seven
          mv b.txt 'dir/c d.txt'
          printf 'dir/c d.txt' one\nTWO\nthree\nfour\nfive\nsix\nSEVEN\neight\nnine\n
          commit rename b to c with a line
          printf 'dir/c d.txt' ONE\nTWO\nthree\nfour\nfive\nsix\nSEVEN\neight\nnine\n
          commit change one",
    )
}

fn hashes(repo: &TestRepo, args: &[&str]) -> Vec<String> {
    repo.git(args).lines().map(str::to_owned).collect()
}

fn file_log(
    engine: &Repository,
    repo: &TestRepo,
    rev: &str,
    path: &str,
    follow: bool,
) -> Vec<FileCommit> {
    let mut commits = Vec::new();
    let outcome = engine
        .file_log(
            BStr::new(path),
            oid(repo, rev),
            follow,
            |commit| commits.push(commit),
            &Interrupt::new(),
        )
        .unwrap();
    assert_eq!(outcome, FileLogOutcome::Done);
    commits
}

fn ids(commits: &[FileCommit]) -> Vec<String> {
    commits
        .iter()
        .map(|commit| commit.oid.to_string())
        .collect()
}

#[test]
fn following_equals_git_log_follow_across_two_renames() {
    let repo = twice_renamed();
    let engine = open(&repo);
    let commits = file_log(&engine, &repo, "HEAD", "dir/c d.txt", true);
    assert_eq!(
        ids(&commits),
        hashes(
            &repo,
            &[
                "log",
                "--follow",
                "--format=%H",
                "HEAD",
                "--",
                "dir/c d.txt"
            ]
        )
    );
    let shown: Vec<(&str, &str, Option<&str>, Option<FileStatus>)> = commits
        .iter()
        .map(|commit| {
            (
                std::str::from_utf8(&commit.summary).unwrap(),
                std::str::from_utf8(&commit.path).unwrap(),
                commit
                    .previous_path
                    .as_ref()
                    .map(|path| std::str::from_utf8(path).unwrap()),
                commit.status,
            )
        })
        .collect();
    assert_eq!(
        shown,
        [
            (
                "change one",
                "dir/c d.txt",
                None,
                Some(FileStatus::Modified)
            ),
            (
                "rename b to c with a line",
                "dir/c d.txt",
                Some("b.txt"),
                Some(FileStatus::Renamed)
            ),
            ("change seven", "b.txt", None, Some(FileStatus::Modified)),
            (
                "rename a to b",
                "b.txt",
                Some("a.txt"),
                Some(FileStatus::Renamed)
            ),
            ("change two", "a.txt", None, Some(FileStatus::Modified)),
            ("add a", "a.txt", None, Some(FileStatus::Added)),
        ]
    );
    // Every row's details are git's.
    for commit in &commits {
        let id = commit.oid.to_string();
        let expected = repo.git(&["log", "-1", "--format=%P%n%aN%n%at%n%s", &id]);
        let parents: Vec<String> = commit.parents.iter().map(ToString::to_string).collect();
        let ours = format!(
            "{}\n{}\n{}\n{}\n",
            parents.join(" "),
            commit.author,
            commit.author_time,
            commit.summary
        );
        assert_eq!(ours, expected);
    }
}

#[test]
fn without_following_the_list_is_the_plain_path_limited_log() {
    let repo = twice_renamed();
    let engine = open(&repo);
    let commits = file_log(&engine, &repo, "HEAD", "dir/c d.txt", false);
    assert_eq!(
        ids(&commits),
        hashes(&repo, &["log", "--format=%H", "HEAD", "--", "dir/c d.txt"])
    );
    assert_eq!(commits.len(), 2, "the history starts where the name does");
    assert_eq!(commits[1].status, Some(FileStatus::Added));
    assert!(commits.iter().all(|commit| commit.path == "dir/c d.txt"));
    // The older name's own history, from a commit that still had it.
    let older = file_log(&engine, &repo, "HEAD~3", "b.txt", false);
    assert_eq!(
        ids(&older),
        hashes(&repo, &["log", "--format=%H", "HEAD~3", "--", "b.txt"])
    );
}

#[test]
fn a_merge_is_listed_as_git_lists_it_and_keeps_the_followed_name() {
    let repo = storied_repo();
    let engine = open(&repo);
    for follow in [true, false] {
        let commits = file_log(&engine, &repo, "HEAD", "src/new name.rs", follow);
        let mut args = vec!["log", "--format=%H", "HEAD", "--", "src/new name.rs"];
        if follow {
            args.insert(1, "--follow");
        }
        assert_eq!(ids(&commits), hashes(&repo, &args), "follow: {follow}");
        if !follow {
            let merge = commits
                .iter()
                .find(|commit| commit.parents.len() == 2)
                .expect("the plain log lists the merge");
            assert_eq!(merge.status, None, "git prints no entry for a merge");
            assert_eq!(merge.path, "src/new name.rs");
        }
    }
}

#[test]
fn a_path_that_never_existed_has_an_empty_history() {
    let repo = twice_renamed();
    let engine = open(&repo);
    assert_eq!(
        file_log(&engine, &repo, "HEAD", "nowhere.txt", true),
        Vec::new()
    );
    // A name that would be a pattern or pathspec magic is only ever itself.
    assert_eq!(file_log(&engine, &repo, "HEAD", "*.txt", false), Vec::new());
    assert_eq!(
        file_log(&engine, &repo, "HEAD", ":(top)other.txt", false),
        Vec::new()
    );
}

#[test]
fn the_sink_can_stop_the_walk_after_the_first_rows() {
    let repo = twice_renamed();
    let engine = open(&repo);
    let interrupt = Interrupt::new();
    let mut seen = 0;
    let result = engine.file_log(
        BStr::new("dir/c d.txt"),
        oid(&repo, "HEAD"),
        true,
        |_| {
            seen += 1;
            interrupt.interrupt();
        },
        &interrupt,
    );
    assert!(seen >= 1);
    // git may have finished before the signal reached it; both endings are honest.
    assert!(
        matches!(
            result,
            Err(GitError::Cancelled { .. }) | Ok(FileLogOutcome::Done)
        ),
        "{result:?}"
    );
}

fn line_log(
    engine: &Repository,
    repo: &TestRepo,
    rev: &str,
    path: &str,
    lines: std::ops::RangeInclusive<u32>,
) -> (FileLogOutcome, Vec<FileCommit>) {
    let mut commits = Vec::new();
    let outcome = engine
        .line_log(
            BStr::new(path),
            oid(repo, rev),
            lines,
            |commit| commits.push(commit),
            &Interrupt::new(),
        )
        .unwrap();
    (outcome, commits)
}

#[test]
fn line_history_equals_git_log_l() {
    let repo = twice_renamed();
    let engine = open(&repo);
    for (first, last) in [(1, 1), (2, 2), (7, 8), (9, 9), (1, 9), (4, 5)] {
        let (outcome, commits) = line_log(&engine, &repo, "HEAD", "dir/c d.txt", first..=last);
        assert_eq!(outcome, FileLogOutcome::Done);
        let range = format!("-L{first},{last}:dir/c d.txt");
        assert_eq!(
            ids(&commits),
            hashes(&repo, &["log", &range, "-s", "--format=%H", "HEAD"]),
            "lines {first} to {last}"
        );
    }
    // Lines 2 to 2 were last changed under the first name: each commit names the file as it
    // was called then.
    let (_, commits) = line_log(&engine, &repo, "HEAD", "dir/c d.txt", 2..=2);
    let shown: Vec<(String, String)> = commits
        .iter()
        .map(|commit| (commit.summary.to_string(), commit.path.to_string()))
        .collect();
    assert_eq!(
        shown,
        [
            ("change two".to_owned(), "a.txt".to_owned()),
            ("add a".to_owned(), "a.txt".to_owned()),
        ]
    );
    let (_, commits) = line_log(&engine, &repo, "HEAD", "dir/c d.txt", 9..=9);
    assert_eq!(commits.len(), 1);
    assert_eq!(commits[0].path, "dir/c d.txt");
    assert_eq!(
        commits[0].previous_path.as_deref().map(BStr::new),
        Some(BStr::new("b.txt"))
    );
}

#[test]
fn line_history_through_a_merge_equals_git() {
    let repo = storied_repo();
    let engine = open(&repo);
    for (first, last) in [(1, 2), (6, 6), (9, 9), (1, 9)] {
        let (outcome, commits) = line_log(&engine, &repo, "HEAD", "src/new name.rs", first..=last);
        assert_eq!(outcome, FileLogOutcome::Done);
        let range = format!("-L{first},{last}:src/new name.rs");
        assert_eq!(
            ids(&commits),
            hashes(&repo, &["log", &range, "-s", "--format=%H", "HEAD"]),
            "lines {first} to {last}"
        );
    }
}

#[test]
fn a_range_outside_the_file_and_an_unknown_path_are_outcomes() {
    let repo = twice_renamed();
    let engine = open(&repo);
    let (outcome, commits) = line_log(&engine, &repo, "HEAD", "dir/c d.txt", 40..=50);
    assert_eq!(outcome, FileLogOutcome::OutOfRange { lines: 9 });
    assert_eq!(commits, Vec::new());
    let (outcome, _) = line_log(&engine, &repo, "HEAD", "nowhere.txt", 1..=2);
    assert_eq!(outcome, FileLogOutcome::NotFound);
}

// ---------------------------------------------------------------------------------------
// PERF (f): Bloom-accelerated file_log edge cases, oracles, and proptest DAGs.

/// Runs `file_log` with Bloom commit-graph enabled and asserts exact field-for-field equality
/// with `core.commitGraph=false` (git fallback) and with `git log [--follow] --format=%H`.
fn assert_bloom_equals_git(repo: &TestRepo, rev: &str, path: &str, label: &str) {
    let with_bloom = open(repo);
    for follow in [false, true] {
        let bloom_commits = file_log(&with_bloom, repo, rev, path, follow);
        repo.git(&["config", "core.commitGraph", "false"]);
        let git_engine = open(repo);
        let git_commits = file_log(&git_engine, repo, rev, path, follow);
        repo.git(&["config", "--unset", "core.commitGraph"]);
        assert_eq!(
            bloom_commits, git_commits,
            "{label} (follow={follow}, path={path}): Bloom file_log must equal git field-for-field"
        );
        let mut args = vec!["log", "--format=%H", rev, "--", path];
        if follow {
            args.insert(1, "--follow");
        }
        assert_eq!(
            ids(&bloom_commits),
            hashes(repo, &args),
            "{label} (follow={follow}, path={path}): ids vs git log"
        );
    }
}

#[test]
fn bloom_file_log_matches_git_across_renames_chmod_non_ascii_v1_and_max_new_filters_zero() {
    // 1. Twice renamed (exact + edited rename) with Bloom commit-graph AND stale commit above it.
    let repo = twice_renamed();
    repo.git(&["commit-graph", "write", "--reachable", "--changed-paths"]);
    // Add a chmod-only commit (100644 -> 100755) AND a delete+re-add commit above the graph.
    repo.git(&["update-index", "--chmod=+x", "dir/c d.txt"]);
    repo.git(&["commit", "-q", "-m", "make executable"]);
    assert_bloom_equals_git(&repo, "HEAD", "dir/c d.txt", "stale graph + chmod");

    // Rewrite graph including chmod commit, check zero git spawns for an exact-rename file.
    repo.git(&["commit-graph", "write", "--reachable", "--changed-paths"]);
    assert_bloom_equals_git(&repo, "HEAD", "dir/c d.txt", "current v2 Bloom + chmod");
    // Pure exact-rename chain spawns 0 git processes with Bloom.
    let opened = open(&repo);
    let before = lycoris_git::command_log().recorded();
    let _ = file_log(&opened, &repo, "HEAD~3", "b.txt", true);
    assert_eq!(
        lycoris_git::command_log().recorded() - before,
        0,
        "exact rename chain must resolve in process with zero git spawns"
    );

    // 2. Zero-length (uncomputed) Bloom filters via --max-new-filters=0.
    std::fs::remove_file(repo.path().join(".git/objects/info/commit-graph")).unwrap();
    repo.git(&[
        "commit-graph",
        "write",
        "--reachable",
        "--changed-paths",
        "--max-new-filters=0",
    ]);
    assert_bloom_equals_git(
        &repo,
        "HEAD",
        "dir/c d.txt",
        "max-new-filters=0 (empty slices)",
    );

    // 3. Non-ASCII filename with hash version 1 Bloom filters.
    let non_ascii = TestRepo::script(
        "write src/café.rs v1\ncommit add cafe\n\
         write other.txt x\ncommit unrelated\n\
         write src/café.rs v2\ncommit edit cafe\n\
         mv src/café.rs src/naïve.rs\ncommit rename cafe to naive\n\
         write src/naïve.rs v3\ncommit edit naive",
    );
    non_ascii.git(&[
        "-c",
        "commitGraph.changedPathsVersion=1",
        "commit-graph",
        "write",
        "--reachable",
        "--changed-paths",
    ]);
    assert_bloom_equals_git(
        &non_ascii,
        "HEAD",
        "src/naïve.rs",
        "v1 Bloom + non-ASCII path",
    );

    // 4. Delete and re-add of the same path (no early break on plain Add!).
    let readd = TestRepo::script(
        "write f.txt first\\nline2\\n\ncommit initial add\n\
         rm f.txt\ncommit delete f\n\
         write unrelated.txt u\ncommit unrelated\n\
         write f.txt completely_different_content\\n\ncommit re-add f",
    );
    readd.git(&["commit-graph", "write", "--reachable", "--changed-paths"]);
    assert_bloom_equals_git(&readd, "HEAD", "f.txt", "delete then re-add");
}

#[test]
fn bloom_file_log_matches_git_on_evil_merge_like_git_manager_ts() {
    // Reproduces T3 Code's `e8dfc42f44` (`GitManager.ts`):
    // - branch `side` creates `old/f.ts`, edits it
    // - branch `main` never had `old/f.ts`
    // - `main` merges `side` AND modifies `old/f.ts` in the merge commit itself (so neither ^1
    //   nor ^2 is TREESAME to the merge, and ^1 lacks `old/f.ts`!)
    // - later `main` renames `old/f.ts` -> `new/f.ts`
    // `--follow` must NOT emit the merge and must NOT run rename detection at the merge;
    // plain `follow = false` MUST emit the merge with `status = None`.
    let repo = TestRepo::script(
        "write base.txt base\ncommit base\n\
         branch side\n\
         write m.txt main1\ncommit main work\n\
         switch side\n\
         write old/f.ts line1\\nline2\\nline3\\nline4\\n\ncommit add old/f\n\
         write old/f.ts line1\\nLINE2\\nline3\\nline4\\n\ncommit edit old/f on side\n\
         switch main\n\
         git merge -q --no-commit side\n\
         write old/f.ts line1\\nLINE2\\nline3\\nMERGE_EDIT\\n\n\
         git add old/f.ts\n\
         git commit -q -m 'evil merge editing old/f'\n\
         mv old/f.ts new/f.ts\n\
         commit rename old to new\n\
         write new/f.ts line1\\nLINE2\\nline3\\nMERGE_EDIT\\nAFTER\\n\n\
         commit edit new/f",
    );
    repo.git(&["commit-graph", "write", "--reachable", "--changed-paths"]);
    assert_bloom_equals_git(&repo, "HEAD", "new/f.ts", "evil merge with rename");
    assert_bloom_equals_git(&repo, "HEAD~2", "old/f.ts", "evil merge directly");

    // Duplicate identical blobs deleted together (basename tie-breaker -> falls back to git).
    let dup = TestRepo::script(
        "write a/dup.txt same_content\\n\nwrite b/other.txt same_content\\n\ncommit both\n\
         rm a/dup.txt\nrm b/other.txt\nwrite c/dup.txt same_content\\n\ncommit move dup",
    );
    dup.git(&["commit-graph", "write", "--reachable", "--changed-paths"]);
    assert_bloom_equals_git(&dup, "HEAD", "c/dup.txt", "ambiguous duplicate exact blob");

    // Copy from an unmodified file in parent tree (`C084` via `--find-copies-harder`, like
    // T3Code `mobileTerminalInput.ts` and `threadFeed.ts`).
    let copy_repo = TestRepo::script(
        "write orig/src.ts line1\\nline2\\nline3\\nline4\\nline5\\nline6\\nline7\\nline8\\n\n\
         commit add orig\n\
         write orig/src.ts line1\\nline2\\nline3\\nline4\\nline5\\nline6\\nline7\\nline8\\nedit1\\n\n\
         commit edit orig\n\
         write copied/dst.ts line1\\nline2\\nline3\\nline4\\nline5\\nline6\\nline7\\nline8\\nedit1\\ncopy_tweak\\n\n\
         commit copy orig to dst without deleting orig\n\
         write copied/dst.ts line1\\nline2\\nline3\\nline4\\nline5\\nline6\\nline7\\nline8\\nedit1\\ncopy_tweak\\nmore\\n\n\
         commit edit copied",
    );
    copy_repo.git(&["commit-graph", "write", "--reachable", "--changed-paths"]);
    assert_bloom_equals_git(
        &copy_repo,
        "HEAD",
        "copied/dst.ts",
        "copy from unmodified parent",
    );
}

mod proptest_bloom_file_log {
    use super::*;
    use proptest::prelude::*;

    #[derive(Clone, Debug)]
    enum Step {
        EditTracked(u8),
        EditOther(u8),
        RenameExact(usize),
        RenameEdited(usize),
        CopyFromTracked {
            target: usize,
            edited: bool,
        },
        Chmod,
        DeleteAndReadd(u8),
        BranchAndMerge {
            edit_in_merge: bool,
            edit_on_side: bool,
        },
    }

    const NAMES: [&str; 5] = [
        "src/alpha.rs",
        "src/beta.rs",
        "pkg/deep/gamma.rs",
        "delta.rs",
        "src/café.rs",
    ];

    fn steps_strategy() -> impl Strategy<Value = (Vec<Step>, bool)> {
        let step = prop_oneof![
            4 => any::<u8>().prop_map(Step::EditTracked),
            3 => any::<u8>().prop_map(Step::EditOther),
            3 => (0..NAMES.len()).prop_map(Step::RenameExact),
            2 => (0..NAMES.len()).prop_map(Step::RenameEdited),
            2 => (0..NAMES.len(), any::<bool>())
                .prop_map(|(target, edited)| Step::CopyFromTracked { target, edited }),
            2 => Just(Step::Chmod),
            1 => any::<u8>().prop_map(Step::DeleteAndReadd),
            2 => (any::<bool>(), any::<bool>()).prop_map(|(edit_in_merge, edit_on_side)| {
                Step::BranchAndMerge { edit_in_merge, edit_on_side }
            }),
        ];
        // Steps + whether to leave the final commit stale (outside the commit-graph).
        (prop::collection::vec(step, 3..10), any::<bool>())
    }

    proptest! {
        #![proptest_config(ProptestConfig {
            cases: 16,
            failure_persistence: None,
            ..ProptestConfig::default()
        })]

        /// For any sequence of edits, exact/edited renames, chmods, deletes/re-adds and
        /// clean/evil merges (with current or stale `--changed-paths` commit-graph), Bloom
        /// `file_log` (both `follow = false` and `follow = true`) equals git field-for-field.
        #[test]
        fn bloom_file_log_matches_git_for_any_history((steps, stale) in steps_strategy()) {
            use std::fmt::Write as _;

            let repo = TestRepo::new();
            let mut cur_idx = 0_usize;
            let mut content = String::new();
            for i in 0..12 {
                writeln!(content, "stable line {i} of the tracked file").unwrap();
            }
            let write_file = |repo: &TestRepo, path: &str, body: &str| {
                let full = repo.path().join(path);
                if let Some(parent) = full.parent() {
                    std::fs::create_dir_all(parent).unwrap();
                }
                std::fs::write(full, body).unwrap();
            };
            write_file(&repo, NAMES[cur_idx], &content);
            repo.git(&["add", "-A"]);
            repo.git(&["commit", "-q", "-m", "initial"]);

            for (step_no, step) in steps.iter().enumerate() {
                // Optionally write commit-graph right before the last step to test stale tail.
                if stale && step_no + 1 == steps.len() {
                    repo.git(&["commit-graph", "write", "--reachable", "--changed-paths"]);
                }
                match *step {
                    Step::EditTracked(v) => {
                        writeln!(content, "edit {step_no} {v}").unwrap();
                        write_file(&repo, NAMES[cur_idx], &content);
                        repo.git(&["add", "-A"]);
                        repo.git(&["commit", "-q", "-m", &format!("edit {step_no}")]);
                    }
                    Step::EditOther(v) => {
                        write_file(&repo, "other.txt", &format!("other {step_no} {v}\n"));
                        repo.git(&["add", "-A"]);
                        repo.git(&["commit", "-q", "-m", &format!("other {step_no}")]);
                    }
                    Step::RenameExact(target) => {
                        if target != cur_idx {
                            let old = NAMES[cur_idx];
                            let new = NAMES[target];
                            std::fs::remove_file(repo.path().join(old)).unwrap();
                            write_file(&repo, new, &content);
                            cur_idx = target;
                            repo.git(&["add", "-A"]);
                            repo.git(&["commit", "-q", "-m", &format!("rename exact {step_no}")]);
                        }
                    }
                    Step::RenameEdited(target) => {
                        if target != cur_idx {
                            let old = NAMES[cur_idx];
                            let new = NAMES[target];
                            std::fs::remove_file(repo.path().join(old)).unwrap();
                            writeln!(content, "tiny rename tweak {step_no}").unwrap();
                            write_file(&repo, new, &content);
                            cur_idx = target;
                            repo.git(&["add", "-A"]);
                            repo.git(&["commit", "-q", "-m", &format!("rename edit {step_no}")]);
                        }
                    }
                    Step::CopyFromTracked { target, edited } => {
                        if target != cur_idx && !repo.path().join(NAMES[target]).exists() {
                            let new = NAMES[target];
                            if edited {
                                writeln!(content, "tiny copy tweak {step_no}").unwrap();
                            }
                            write_file(&repo, new, &content);
                            cur_idx = target;
                            repo.git(&["add", "-A"]);
                            repo.git(&["commit", "-q", "-m", &format!("copy {step_no}")]);
                        }
                    }
                    Step::Chmod => {
                        let flag = if step_no % 2 == 0 { "--chmod=+x" } else { "--chmod=-x" };
                        repo.git(&["update-index", flag, NAMES[cur_idx]]);
                        let _ = repo.git_output(&["commit", "-q", "-m", &format!("chmod {step_no}")]);
                    }
                    Step::DeleteAndReadd(v) => {
                        std::fs::remove_file(repo.path().join(NAMES[cur_idx])).unwrap();
                        repo.git(&["add", "-A"]);
                        repo.git(&["commit", "-q", "-m", &format!("delete {step_no}")]);
                        content = format!("brand new content {step_no} {v}\n");
                        write_file(&repo, NAMES[cur_idx], &content);
                        repo.git(&["add", "-A"]);
                        repo.git(&["commit", "-q", "-m", &format!("readd {step_no}")]);
                    }
                    Step::BranchAndMerge { edit_in_merge, edit_on_side } => {
                        let br = format!("side-{step_no}");
                        repo.git(&["branch", &br]);
                        write_file(&repo, "main_only.txt", &format!("m {step_no}\n"));
                        repo.git(&["add", "-A"]);
                        repo.git(&["commit", "-q", "-m", &format!("main {step_no}")]);
                        repo.git(&["switch", "-q", &br]);
                        if edit_on_side {
                            writeln!(content, "side {step_no}").unwrap();
                            write_file(&repo, NAMES[cur_idx], &content);
                        } else {
                            write_file(&repo, "side_only.txt", &format!("s {step_no}\n"));
                        }
                        repo.git(&["add", "-A"]);
                        repo.git(&["commit", "-q", "-m", &format!("side {step_no}")]);
                        repo.git(&["switch", "-q", "main"]);
                        repo.git(&["merge", "-q", "--no-commit", &br]);
                        if edit_in_merge {
                            writeln!(content, "merge {step_no}").unwrap();
                            write_file(&repo, NAMES[cur_idx], &content);
                            repo.git(&["add", "-A"]);
                        }
                        repo.git(&["commit", "-q", "-m", &format!("merge {step_no}")]);
                    }
                }
            }
            if !stale {
                repo.git(&["commit-graph", "write", "--reachable", "--changed-paths"]);
            }
            assert_bloom_equals_git(&repo, "HEAD", NAMES[cur_idx], "proptest");
        }
    }
}

/// Real-world oracle check over 50+ renamed-and-edited files in a clone of T3 Code named by
/// `LYCORIS_BENCH_REPO` (including `apps/server/src/git/GitManager.ts` and `httpApiScalar.ts`). Read-only,
/// `GIT_OPTIONAL_LOCKS=0`. Run with `cargo nextest run -p lycoris-git --run-ignored only -E
/// 'test(t3code_bloom_file_log_and_path_search_corpus)'`.
#[test]
#[ignore = "needs LYCORIS_BENCH_REPO; read-only corpus oracle (50+ files)"]
#[expect(
    clippy::disallowed_methods,
    reason = "reads LYCORIS_BENCH_REPO to locate the read-only clone"
)]
fn t3code_bloom_file_log_and_path_search_corpus() {
    use lycoris_git::{CommitQuery, GitEnv, LogScope, RepositoryOptions};
    use std::ops::ControlFlow;
    use std::path::PathBuf;

    let Some(path) = std::env::var_os("LYCORIS_BENCH_REPO").map(PathBuf::from) else {
        return;
    };
    if !path.is_dir() {
        return;
    }
    let env = GitEnv::user().with_var("GIT_OPTIONAL_LOCKS", "0");
    let engine = Repository::discover_with(
        &path,
        RepositoryOptions {
            env,
            ..RepositoryOptions::default()
        },
    )
    .unwrap();
    let head = engine.head().unwrap().oid().unwrap();

    // Find 50 renamed-and-edited files that still exist at HEAD, plus the two known edge cases.
    let head_files: std::collections::HashSet<String> = {
        let out = engine
            .git()
            .args(["ls-tree", "-r", "--name-only", "HEAD"])
            .background_read()
            .run(&Interrupt::new())
            .unwrap();
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(str::to_owned)
            .collect()
    };
    let renames_out = engine
        .git()
        .args([
            "log",
            "--no-merges",
            "--diff-filter=R",
            "--name-status",
            "-n",
            "400",
            "--format=",
            "HEAD",
        ])
        .background_read()
        .run(&Interrupt::new())
        .unwrap();
    let mut files: Vec<String> = vec![
        "apps/server/src/git/GitManager.ts".to_owned(),
        ".repos/effect/packages/effect/src/http-api/internal/httpApiScalar.ts".to_owned(),
    ];
    let mut seen: std::collections::HashSet<String> = files.iter().cloned().collect();
    for line in String::from_utf8_lossy(&renames_out.stdout).lines() {
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() == 3 && parts[0].starts_with('R') {
            let dest = parts[2].to_owned();
            if head_files.contains(&dest) && seen.insert(dest.clone()) {
                files.push(dest);
                if files.len() >= 55 {
                    break;
                }
            }
        }
    }
    assert!(files.len() >= 50, "found only {} files", files.len());

    let mut mismatches = Vec::new();
    for f in &files {
        // Check `file_log(follow = true)` against `git log --follow --format=%H`.
        let mut ours = Vec::new();
        engine
            .file_log(
                BStr::new(f),
                head,
                true,
                |c| ours.push(c.oid.to_string()),
                &Interrupt::new(),
            )
            .unwrap();
        let git_out = engine
            .git()
            .args(["log", "--follow", "--format=%H", "HEAD", "--", f])
            .background_read()
            .run(&Interrupt::new())
            .unwrap();
        let git: Vec<String> = String::from_utf8_lossy(&git_out.stdout)
            .lines()
            .map(str::to_owned)
            .collect();
        if ours != git {
            mismatches.push(format!(
                "file_log(follow) {f}: ours {} vs git {}",
                ours.len(),
                git.len()
            ));
        }

        // Check `search_commits("path:<f>")` against `git log --topo-order --format=%H`.
        let query = CommitQuery::parse(&format!("path:{f}")).unwrap();
        let mut s_ours = Vec::new();
        engine
            .search_commits(
                &query,
                &LogScope::Head,
                |b| {
                    s_ours.extend(b.matches.iter().map(|c| c.oid.to_string()));
                    ControlFlow::Continue(())
                },
                &Interrupt::new(),
            )
            .unwrap();
        let s_git_out = engine
            .git()
            .args(["log", "--topo-order", "--format=%H", "HEAD", "--", f])
            .background_read()
            .run(&Interrupt::new())
            .unwrap();
        let s_git: Vec<String> = String::from_utf8_lossy(&s_git_out.stdout)
            .lines()
            .map(str::to_owned)
            .collect();
        if s_ours != s_git {
            mismatches.push(format!(
                "path: search {f}: ours {} vs git {}",
                s_ours.len(),
                s_git.len()
            ));
        }
    }
    assert_eq!(mismatches, Vec::<String>::new(), "corpus mismatches");
}
