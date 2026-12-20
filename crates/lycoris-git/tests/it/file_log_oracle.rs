//! Independent oracle checks of the file log, with git as the oracle.
//!
//! The in-process `file_log` (Bloom-filtered walk plus an in-process `--follow` rename
//! detector) must list exactly what `git log [--follow] --name-status -z <at> -- <path>`
//! lists: the same commits in the same order, with the same status letter and paths. Every
//! check here parses git's own output (never the engine's fallback parser alone), and also
//! compares every field with the engine's git fallback (`core.commitGraph=false`).

use bstr::BStr;
use lycoris_diff::FileStatus;
use lycoris_git::{FileCommit, FileLogOutcome, Interrupt, Repository};
use lycoris_testkit::TestRepo;

use crate::support::open;

/// One commit of a file history as git prints it: id, status letter (`T` read as `M`, none
/// for a merge) and the paths of the entry (old then new for a rename or copy).
#[derive(Clone, Debug, PartialEq, Eq)]
struct Row {
    oid: String,
    status: Option<char>,
    paths: Vec<String>,
}

/// Parses `git log --format=%x1e%H --name-status -z` output into rows.
fn parse_rows(stdout: &[u8]) -> Vec<Row> {
    let mut rows: Vec<Row> = Vec::new();
    let mut want_paths = 0_usize;
    for token in stdout.split(|&byte| byte == 0) {
        let token = String::from_utf8_lossy(token).into_owned();
        let token = token.trim_start_matches('\n');
        if token.is_empty() {
            continue;
        }
        if let Some(oid) = token.strip_prefix('\u{1e}') {
            rows.push(Row {
                oid: oid.to_owned(),
                status: None,
                paths: Vec::new(),
            });
            want_paths = 0;
            continue;
        }
        let Some(row) = rows.last_mut() else {
            panic!("a token before the first commit: {token:?}");
        };
        if want_paths > 0 {
            row.paths.push(token.to_owned());
            want_paths -= 1;
            continue;
        }
        let letter = token.chars().next().unwrap();
        row.status = Some(if letter == 'T' { 'M' } else { letter });
        want_paths = if matches!(letter, 'R' | 'C') { 2 } else { 1 };
    }
    rows
}

/// `git log [--follow] --name-status -z <rev> -- <path>`, parsed independently of the engine.
fn git_rows(repo: &TestRepo, rev: &str, path: &str, follow: bool) -> Vec<Row> {
    let mut args = vec!["log", "--format=%x1e%H", "--name-status", "-z"];
    if follow {
        args.push("--follow");
    }
    args.extend(["--end-of-options", rev, "--", path]);
    let output = repo.git_output(&args);
    assert!(output.status.success(), "git log failed: {output:?}");
    parse_rows(&output.stdout)
}

/// The engine's commits in [`Row`] form.
fn engine_rows(commits: &[FileCommit]) -> Vec<Row> {
    commits
        .iter()
        .map(|commit| {
            let status = commit.status.map(|status| match status {
                FileStatus::Added => 'A',
                FileStatus::Deleted => 'D',
                FileStatus::Modified => 'M',
                FileStatus::Renamed => 'R',
                FileStatus::Copied => 'C',
            });
            let mut paths = Vec::new();
            if status.is_some() {
                if let Some(previous) = &commit.previous_path {
                    paths.push(previous.to_string());
                }
                paths.push(commit.path.to_string());
            }
            Row {
                oid: commit.oid.to_string(),
                status,
                paths,
            }
        })
        .collect()
}

fn run_file_log(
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
            repo.rev_parse(rev).parse().unwrap(),
            follow,
            |commit| commits.push(commit),
            &Interrupt::new(),
        )
        .unwrap();
    assert_eq!(outcome, FileLogOutcome::Done);
    commits
}

/// The engine's file history with the commit-graph switched off: the `git log` fallback.
fn fallback_file_log(repo: &TestRepo, rev: &str, path: &str, follow: bool) -> Vec<FileCommit> {
    repo.git(&["config", "core.commitGraph", "false"]);
    let commits = run_file_log(&open(repo), repo, rev, path, follow);
    repo.git(&["config", "--unset", "core.commitGraph"]);
    commits
}

/// Asserts the engine's file history equals git's in both modes: rows against git's own
/// output, every field against the git fallback.
fn assert_matches_git(repo: &TestRepo, rev: &str, path: &str, label: &str) {
    for follow in [false, true] {
        let ours = run_file_log(&open(repo), repo, rev, path, follow);
        assert_eq!(
            engine_rows(&ours),
            git_rows(repo, rev, path, follow),
            "{label}: rows differ from git (follow={follow}, path={path})"
        );
        assert_eq!(
            ours,
            fallback_file_log(repo, rev, path, follow),
            "{label}: fields differ from the git fallback (follow={follow}, path={path})"
        );
    }
}

/// How many git processes `file_log(follow = true)` of `path` at HEAD starts: zero when the
/// in-process walk and rename detector decide everything.
fn follow_spawns(repo: &TestRepo, path: &str) -> u64 {
    let engine = open(repo);
    let before = lycoris_git::command_log().recorded();
    let _ = run_file_log(&engine, repo, "HEAD", path, true);
    lycoris_git::command_log().recorded() - before
}

fn write_graph(repo: &TestRepo) {
    repo.git(&["commit-graph", "write", "--reachable", "--changed-paths"]);
}

fn commit_all(repo: &TestRepo, message: &str) {
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-q", "--allow-empty", "-m", message]);
}

fn lines(prefix: &str, range: std::ops::Range<u32>) -> String {
    use std::fmt::Write as _;
    let mut text = String::new();
    for i in range {
        writeln!(text, "{prefix} line number {i} here").unwrap();
    }
    text
}

// ---------------------------------------------------------------------------------------
// `--follow` walks every parent of a merge.

/// git turns off history simplification with `--follow` (the path changes during the walk),
/// so a side branch is walked even when the merge is TREESAME to its first parent: the side
/// branch's edit and revert are listed. A walk that only follows a TREESAME parent loses
/// them.
#[test]
fn follow_walks_every_parent_even_of_a_treesame_merge() {
    let repo = TestRepo::new();
    repo.write("f.txt", lines("base", 0..20));
    commit_all(&repo, "base");
    repo.git(&["branch", "side"]);
    repo.write("g.txt", "main\n");
    commit_all(&repo, "main work");
    repo.git(&["switch", "-q", "side"]);
    repo.write("f.txt", lines("base", 0..19) + "side edit\n");
    commit_all(&repo, "side edits f");
    repo.write("f.txt", lines("base", 0..20));
    commit_all(&repo, "side reverts f");
    repo.git(&["switch", "-q", "main"]);
    repo.git(&["merge", "-q", "--no-edit", "side"]);
    // A second merge that keeps main's side only (`-s ours`); git still lists the side edit.
    repo.git(&["branch", "side2"]);
    repo.git(&["switch", "-q", "side2"]);
    repo.write("f.txt", lines("base", 0..20) + "dropped by ours\n");
    commit_all(&repo, "side2 edits f");
    repo.git(&["switch", "-q", "main"]);
    repo.git(&["merge", "-q", "-s", "ours", "--no-edit", "side2"]);
    write_graph(&repo);

    let follow = git_rows(&repo, "HEAD", "f.txt", true);
    assert_eq!(follow.len(), 4, "git lists both side branches: {follow:?}");
    assert_matches_git(&repo, "HEAD", "f.txt", "treesame merges");
}

// ---------------------------------------------------------------------------------------
// The in-process rename/copy detector against git's `diffcore-rename`.

/// An exact copy: git scores identical sources by "not used yet" (a deleted file) plus "same
/// basename", and keeps the first of equal scores in path order. An unmodified file with the
/// same basename that sorts first therefore wins over a deleted file with another name: git
/// says `C100 dir1/foo.txt`, not `R100 old/bar.txt`.
#[test]
fn follow_exact_match_ties_go_to_the_first_same_basename_source() {
    let repo = TestRepo::new();
    repo.write("dir1/foo.txt", "x1\nx2\nx3\n");
    repo.write("old/bar.txt", "x1\nx2\nx3\n");
    repo.write("other.txt", "o\n");
    commit_all(&repo, "base");
    repo.git(&["rm", "-q", "old/bar.txt"]);
    repo.write("dir2/foo.txt", "x1\nx2\nx3\n");
    commit_all(&repo, "move bar to dir2/foo");
    write_graph(&repo);

    let rows = git_rows(&repo, "HEAD", "dir2/foo.txt", true);
    assert_eq!(rows.first().and_then(|row| row.status), Some('C'));
    assert_matches_git(&repo, "HEAD", "dir2/foo.txt", "exact copy tie");
    assert_eq!(
        follow_spawns(&repo, "dir2/foo.txt"),
        0,
        "decided in process"
    );
}

/// `old.txt` deleted and `new.txt` added at 56 % similarity to it, next to four unmodified
/// files closer to `new.txt`: equally close (`tied`, so git's slot order decides) or each a
/// line further away.
fn evicting_copies(tied: bool) -> TestRepo {
    let repo = TestRepo::new();
    let base: Vec<String> = (1..=20)
        .map(|i| format!("common line number {i} here\n"))
        .collect();
    let old: String = (1..=8)
        .map(|i| format!("old-only line {i} xxxxxxxx\n"))
        .chain(base[8..].iter().cloned())
        .collect();
    repo.write("old.txt", &old);
    for (i, copy) in ["c1", "c2", "c3", "c4"].into_iter().enumerate() {
        let shared = if tied { 18 } else { 18 - i };
        let own: String = (shared..20)
            .map(|line| [copy, " own line ", &line.to_string(), "\n"].concat())
            .collect();
        repo.write(&format!("{copy}.txt"), base[..shared].concat() + &own);
    }
    commit_all(&repo, "base");
    repo.git(&["rm", "-q", "old.txt"]);
    repo.write("new.txt", base[..19].concat() + "new tail line\n");
    commit_all(&repo, "rename old to new with edits");
    write_graph(&repo);
    repo
}

/// git keeps only the best four sources per destination (`NUM_CANDIDATE_PER_DST`) before
/// it looks for a rename. Four unmodified files more similar than the deleted one push the
/// deleted file out, and git reports a copy from the closest (`C c1.txt`) where the deleted
/// file alone would have been a 56 % rename. With the four tied, git's slot order picks;
/// the engine asks git for that one commit.
#[test]
fn follow_four_closer_copy_sources_evict_a_weaker_rename_source() {
    for tied in [false, true] {
        let repo = evicting_copies(tied);
        let rows = git_rows(&repo, "HEAD", "new.txt", true);
        assert_eq!(
            rows.first().map(|row| (row.status, row.paths.clone())),
            Some((Some('C'), vec!["c1.txt".to_owned(), "new.txt".to_owned()])),
            "tied={tied}"
        );
        assert_matches_git(&repo, "HEAD", "new.txt", "evicted rename source");
        let expected = u64::from(tied);
        assert_eq!(follow_spawns(&repo, "new.txt"), expected, "tied={tied}");
    }
}

/// The user's `diff.renameLimit` bounds `--follow`'s inexact search: with a limit of 1 and
/// more than one changed source, git finds no inexact rename and lists the file as added.
#[test]
fn follow_honours_the_users_rename_limit() {
    let repo = TestRepo::new();
    repo.write("old.txt", lines("tracked", 0..20));
    repo.write("a.txt", lines("a", 0..20));
    repo.write("b.txt", lines("b", 0..20));
    commit_all(&repo, "base");
    repo.git(&["rm", "-q", "old.txt"]);
    repo.write("new.txt", lines("tracked", 0..18) + "edit one\nedit two\n");
    repo.write("a.txt", lines("a", 0..21));
    repo.write("b.txt", lines("b", 0..21));
    commit_all(&repo, "rename with edits among other changes");
    write_graph(&repo);
    assert_matches_git(&repo, "HEAD", "new.txt", "default rename limit");
    assert_eq!(
        follow_spawns(&repo, "new.txt"),
        0,
        "an edited rename is decided in process"
    );
    repo.git(&["config", "diff.renameLimit", "1"]);
    let rows = git_rows(&repo, "HEAD", "new.txt", true);
    assert_eq!(
        rows.first().and_then(|row| row.status),
        Some('A'),
        "{rows:?}"
    );
    assert_matches_git(&repo, "HEAD", "new.txt", "rename limit 1");
    assert_eq!(
        follow_spawns(&repo, "new.txt"),
        1,
        "a set rename limit asks git"
    );
}

/// `log.showRoot=false` hides the root commit's diff, and with `--follow` (which shows only
/// commits whose diff says something) the root commit itself. `diff.renames=false` changes
/// nothing: `--follow` always looks for copies.
#[test]
fn follow_honours_show_root_and_ignores_diff_renames() {
    let repo = TestRepo::new();
    repo.write("a.txt", lines("tracked", 0..20));
    commit_all(&repo, "root adds a");
    repo.git(&["mv", "a.txt", "b.txt"]);
    commit_all(&repo, "rename a to b");
    repo.write("b.txt", lines("tracked", 0..21));
    commit_all(&repo, "edit b");
    write_graph(&repo);
    repo.git(&["config", "diff.renames", "false"]);
    assert_matches_git(&repo, "HEAD", "b.txt", "diff.renames=false");
    repo.git(&["config", "--unset", "diff.renames"]);
    repo.git(&["config", "log.showRoot", "false"]);
    let rows = git_rows(&repo, "HEAD", "b.txt", true);
    assert_eq!(rows.len(), 2, "git hides the root commit: {rows:?}");
    assert_matches_git(&repo, "HEAD", "b.txt", "log.showRoot=false");
}

/// A rename next to its old name added back in the same commit, CRLF text, a binary file,
/// an empty file, a symlink rename and a file replaced by a symlink: each as git lists it.
#[test]
fn follow_edge_shapes_match_git() {
    let repo = TestRepo::new();
    repo.write("keep/a.txt", lines("alpha", 0..12));
    repo.write("crlf.txt", lines("crlf", 0..12).replace('\n', "\r\n"));
    repo.write(
        "bin.dat",
        [&[0_u8, 1, 2, 3][..], lines("bin", 0..12).as_bytes()].concat(),
    );
    repo.write("empty.txt", "");
    commit_all(&repo, "base");
    repo.git(&["mv", "keep/a.txt", "keep/b.txt"]);
    repo.write("keep/a.txt", lines("fresh", 0..12));
    commit_all(&repo, "rename a to b and re-add a");
    repo.git(&["rm", "-q", "crlf.txt"]);
    repo.write("lf.txt", lines("crlf", 0..11) + "changed\n");
    commit_all(&repo, "crlf to lf");
    repo.git(&["rm", "-q", "bin.dat"]);
    repo.write(
        "deep/dir/bin2.dat",
        [&[0_u8, 1, 2, 9][..], lines("bin", 0..12).as_bytes()].concat(),
    );
    commit_all(&repo, "binary moved");
    repo.git(&["mv", "empty.txt", "still-empty.txt"]);
    commit_all(&repo, "empty renamed");
    std::os::unix::fs::symlink("keep/b.txt", repo.path().join("link")).unwrap();
    commit_all(&repo, "add link");
    repo.git(&["mv", "link", "link2"]);
    commit_all(&repo, "rename link");
    std::fs::remove_file(repo.path().join("lf.txt")).unwrap();
    std::os::unix::fs::symlink("keep/a.txt", repo.path().join("lf.txt")).unwrap();
    commit_all(&repo, "lf becomes a link");
    // A CRLF file the attributes call binary, renamed with LF endings.
    repo.write(".gitattributes", "*.bin.txt binary\n");
    repo.write("w.bin.txt", lines("attr", 0..12).replace('\n', "\r\n"));
    commit_all(&repo, "binary by attribute");
    repo.git(&["rm", "-q", "w.bin.txt"]);
    repo.write("w2.bin.txt", lines("attr", 0..12));
    commit_all(&repo, "attribute file to lf");
    write_graph(&repo);
    for path in [
        "w2.bin.txt",
        "keep/b.txt",
        "keep/a.txt",
        "lf.txt",
        "deep/dir/bin2.dat",
        "still-empty.txt",
        "link2",
    ] {
        assert_matches_git(&repo, "HEAD", path, "edge shapes");
    }
}

/// Subject lines that span several lines, a `.mailmap` and a legacy commit encoding: the
/// in-process decode gives what `%s` and `%aN` print.
#[test]
fn decoded_fields_match_git_for_multiline_subjects_mailmap_and_latin1() {
    let repo = TestRepo::new();
    repo.write("f.txt", "one\n");
    commit_all(&repo, "first line\nsecond line of the subject\n\nbody");
    let email = repo.git(&["log", "-1", "--format=%ae"]);
    repo.write(".mailmap", format!("Proper Name <{}>\n", email.trim()));
    repo.write("f.txt", "two\n");
    commit_all(&repo, "  leading spaces and trailing  ");
    repo.git(&["config", "i18n.commitEncoding", "ISO-8859-1"]);
    repo.write("f.txt", "three\n");
    repo.git(&["add", "-A"]);
    repo.git_with_stdin(&["commit", "-q", "-F", "-"], b"caf\xe9 latin1 subject\n");
    repo.git(&["config", "--unset", "i18n.commitEncoding"]);
    write_graph(&repo);
    assert_matches_git(&repo, "HEAD", "f.txt", "decoded fields");
}

// ---------------------------------------------------------------------------------------
// The GitManager.ts shape: a file absent from a merge's first parent.

/// The shape of T3's `apps/server/src/git/GitManager.ts` around merge `e8dfc42f44`: the file
/// is created and moved on a feature branch, main never has it, a "merge main into feature"
/// merge, then main merges the feature with the file absent from its first parent (and edits
/// it in the merge). Both modes equal git.
#[test]
fn a_file_absent_from_a_merges_first_parent_matches_git() {
    let repo = TestRepo::new();
    repo.write("base.txt", "base\n");
    commit_all(&repo, "base");
    repo.git(&["branch", "feature"]);
    repo.write("main.txt", "main 1\n");
    commit_all(&repo, "main 1");
    repo.git(&["switch", "-q", "feature"]);
    repo.write("src/GitManager.ts", lines("manager", 0..30));
    commit_all(&repo, "add manager");
    repo.git(&["switch", "-q", "main"]);
    repo.write("main.txt", "main 2\n");
    commit_all(&repo, "main 2");
    repo.git(&["switch", "-q", "feature"]);
    repo.git(&["merge", "-q", "--no-edit", "main"]);
    repo.git(&["rm", "-q", "src/GitManager.ts"]);
    repo.write(
        "src/git/Layers/GitManager.ts",
        lines("manager", 0..29) + "layered\n",
    );
    commit_all(&repo, "move manager into layers");
    repo.write(
        "src/git/Layers/GitManager.ts",
        lines("manager", 0..29) + "layered fmt\n",
    );
    commit_all(&repo, "fmt");
    repo.git(&["switch", "-q", "main"]);
    repo.write("main.txt", "main 3\n");
    commit_all(&repo, "main 3");
    repo.git(&["merge", "-q", "--no-commit", "feature"]);
    repo.write(
        "src/git/Layers/GitManager.ts",
        lines("manager", 0..29) + "merge edit\n",
    );
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-q", "-m", "Merge feature into main"]);
    repo.git(&[
        "mv",
        "src/git/Layers/GitManager.ts",
        "src/git/GitManager.ts",
    ]);
    commit_all(&repo, "move back up");
    write_graph(&repo);
    assert_matches_git(&repo, "HEAD", "src/git/GitManager.ts", "GitManager shape");
    assert_matches_git(
        &repo,
        "feature",
        "src/git/Layers/GitManager.ts",
        "feature side",
    );
}

// ---------------------------------------------------------------------------------------
// Random histories near git's 50 % similarity threshold, with several candidate sources.

mod near_threshold {
    use super::*;
    use proptest::prelude::*;

    /// One step of a random history. Files have `LINES` lines; a step keeps `keep` of them
    /// so that similarity lands near git's 50 % threshold.
    #[derive(Clone, Debug)]
    enum Step {
        /// Rename the tracked file to name `to`, keeping `keep` of its lines.
        Rename { to: usize, keep: usize },
        /// Add an unused name `to` keeping `keep` lines of the tracked file (the old file
        /// stays) and follow the new file from now on.
        CopyAndFollow { to: usize, keep: usize },
        /// Add a decoy (never followed) that keeps `keep` lines of the tracked file.
        Decoy { name: usize, keep: usize },
        /// Rename the tracked file to `to` (keeping `keep` lines) in the same commit that
        /// deletes a decoy keeping `decoy_keep` lines: two deleted candidates.
        RenameAmongDeletes {
            to: usize,
            keep: usize,
            decoy_keep: usize,
        },
        /// Edit the tracked file.
        Edit,
        /// Branch, edit the tracked file on the side (maybe revert it), merge (maybe `-s ours`).
        SideBranch { revert: bool, ours: bool },
    }

    const LINES: usize = 16;
    const NAMES: [&str; 6] = [
        "a.txt",
        "dir/b.txt",
        "dir/a.txt",
        "z/c.txt",
        "z/a.txt",
        "e.txt",
    ];

    fn text(seed: &str, keep: usize, base: &[String]) -> String {
        base.iter()
            .enumerate()
            .map(|(i, line)| {
                if i < keep {
                    line.clone()
                } else {
                    format!("{seed} replaced line {i}\n")
                }
            })
            .collect()
    }

    fn split(text: &str) -> Vec<String> {
        text.lines().map(|line| format!("{line}\n")).collect()
    }

    fn step() -> impl Strategy<Value = Step> {
        let keep = 6..=11_usize;
        prop_oneof![
            3 => (0..NAMES.len(), keep.clone()).prop_map(|(to, keep)| Step::Rename { to, keep }),
            2 => (0..NAMES.len(), keep.clone())
                .prop_map(|(to, keep)| Step::CopyAndFollow { to, keep }),
            3 => (0..NAMES.len(), keep.clone())
                .prop_map(|(name, keep)| Step::Decoy { name, keep }),
            2 => (0..NAMES.len(), keep.clone(), keep).prop_map(|(to, keep, decoy_keep)| {
                Step::RenameAmongDeletes { to, keep, decoy_keep }
            }),
            2 => Just(Step::Edit),
            2 => (any::<bool>(), any::<bool>())
                .prop_map(|(revert, ours)| Step::SideBranch { revert, ours }),
        ]
    }

    proptest! {
        #![proptest_config(ProptestConfig {
            cases: 24,
            failure_persistence: None,
            ..ProptestConfig::default()
        })]

        /// Any such history: `file_log` of the followed file equals git in both modes.
        #[test]
        fn file_log_equals_git_near_the_similarity_threshold(
            steps in prop::collection::vec(step(), 2..8),
            stale in any::<bool>(),
        ) {
            let repo = TestRepo::new();
            let mut tracked = 0_usize;
            let mut body: Vec<String> = (0..LINES)
                .map(|i| format!("original line {i} of the file\n"))
                .collect();
            repo.write(NAMES[tracked], body.concat());
            commit_all(&repo, "initial");
            let exists = |repo: &TestRepo, name: usize| repo.path().join(NAMES[name]).exists();
            for (no, step) in steps.iter().enumerate() {
                if stale && no + 1 == steps.len() {
                    write_graph(&repo);
                }
                match *step {
                    Step::Rename { to, keep } if to != tracked && !exists(&repo, to) => {
                        repo.git(&["rm", "-q", NAMES[tracked]]);
                        let new = text(&format!("r{no}"), keep, &body);
                        repo.write(NAMES[to], &new);
                        body = split(&new);
                        tracked = to;
                        commit_all(&repo, &format!("rename {no}"));
                    }
                    Step::CopyAndFollow { to, keep } if to != tracked && !exists(&repo, to) => {
                        let new = text(&format!("c{no}"), keep, &body);
                        repo.write(NAMES[to], &new);
                        body = split(&new);
                        tracked = to;
                        commit_all(&repo, &format!("copy {no}"));
                    }
                    Step::Decoy { name, keep } if name != tracked && !exists(&repo, name) => {
                        repo.write(NAMES[name], text(&format!("d{no}"), keep, &body));
                        commit_all(&repo, &format!("decoy {no}"));
                    }
                    Step::RenameAmongDeletes { to, keep, decoy_keep }
                        if to != tracked && !exists(&repo, to) =>
                    {
                        let decoy = (0..NAMES.len())
                            .find(|&n| n != tracked && n != to && !exists(&repo, n));
                        if let Some(decoy) = decoy {
                            repo.write(NAMES[decoy], text(&format!("x{no}"), decoy_keep, &body));
                            commit_all(&repo, &format!("decoy for delete {no}"));
                            repo.git(&["rm", "-q", NAMES[decoy]]);
                        }
                        repo.git(&["rm", "-q", NAMES[tracked]]);
                        let new = text(&format!("m{no}"), keep, &body);
                        repo.write(NAMES[to], &new);
                        body = split(&new);
                        tracked = to;
                        commit_all(&repo, &format!("rename among deletes {no}"));
                    }
                    Step::SideBranch { revert, ours } => {
                        let branch = format!("side{no}");
                        repo.git(&["branch", &branch]);
                        repo.write("main.txt", format!("main {no}\n"));
                        commit_all(&repo, &format!("main {no}"));
                        repo.git(&["switch", "-q", &branch]);
                        let mut side = body.clone();
                        side.push(format!("side {no}\n"));
                        repo.write(NAMES[tracked], side.concat());
                        commit_all(&repo, &format!("side edit {no}"));
                        if revert {
                            repo.write(NAMES[tracked], body.concat());
                            commit_all(&repo, &format!("side revert {no}"));
                        }
                        repo.git(&["switch", "-q", "main"]);
                        if ours {
                            repo.git(&["merge", "-q", "-s", "ours", "--no-edit", &branch]);
                        } else {
                            repo.git(&["merge", "-q", "--no-edit", &branch]);
                            body = split(
                                &std::fs::read_to_string(repo.path().join(NAMES[tracked]))
                                    .unwrap(),
                            );
                        }
                    }
                    _ => {
                        body.push(format!("edit {no}\n"));
                        repo.write(NAMES[tracked], body.concat());
                        commit_all(&repo, &format!("edit {no}"));
                    }
                }
            }
            if !stale {
                write_graph(&repo);
            }
            assert_matches_git(&repo, "HEAD", NAMES[tracked], "near threshold");
        }
    }
}

// ---------------------------------------------------------------------------------------
// Bloom filter files: layouts, versions and corruption.

/// The commit-graph files of `repo`: the single file and every chain layer.
fn graph_files(repo: &TestRepo) -> Vec<std::path::PathBuf> {
    let info = repo.path().join(".git/objects/info");
    let mut files = Vec::new();
    let single = info.join("commit-graph");
    if single.is_file() {
        files.push(single);
    }
    if let Ok(entries) = std::fs::read_dir(info.join("commit-graphs")) {
        for entry in entries.flatten() {
            if entry.path().extension().is_some_and(|ext| ext == "graph") {
                files.push(entry.path());
            }
        }
    }
    files
}

/// The byte range of chunk `id` in commit-graph `data`.
fn chunk(data: &[u8], id: [u8; 4]) -> std::ops::Range<usize> {
    let count = usize::from(data[6]);
    (0..count)
        .find_map(|i| {
            let entry = 8 + i * 12;
            (data[entry..entry + 4] == id).then(|| {
                let start = u64::from_be_bytes(data[entry + 4..entry + 12].try_into().unwrap());
                let end = u64::from_be_bytes(data[entry + 16..entry + 24].try_into().unwrap());
                usize::try_from(start).unwrap()..usize::try_from(end).unwrap()
            })
        })
        .unwrap()
}

/// A history touching several paths (one with a non-ASCII name) for the layout checks.
fn layered_history(repo: &TestRepo, prefix: &str, rounds: u32) {
    for round in 0..rounds {
        repo.write(
            &format!("src/{prefix}{}.rs", round % 3),
            lines(prefix, 0..(10 + round)),
        );
        repo.write("src/café.rs", format!("{prefix} café {round}\n"));
        commit_all(repo, &format!("{prefix} round {round}"));
    }
}

fn assert_paths_match_git(repo: &TestRepo, label: &str) {
    for path in [
        "src/l0.rs",
        "src/l1.rs",
        "src/m1.rs",
        "src/n2.rs",
        "src/café.rs",
        "src/missing.rs",
    ] {
        assert_matches_git(repo, "HEAD", path, label);
    }
}

/// A split chain whose layers differ: version 1 filters, no filters, version 2 filters. A
/// non-ASCII path must not trust the version 1 layer; every layer is probed with its own
/// settings.
#[test]
fn mixed_split_chain_layers_match_git() {
    let repo = TestRepo::new();
    layered_history(&repo, "l", 6);
    repo.git(&[
        "-c",
        "commitGraph.changedPathsVersion=1",
        "commit-graph",
        "write",
        "--reachable",
        "--changed-paths",
        "--split=no-merge",
    ]);
    layered_history(&repo, "m", 6);
    repo.git(&[
        "commit-graph",
        "write",
        "--reachable",
        "--split=no-merge",
        "--no-changed-paths",
    ]);
    layered_history(&repo, "n", 6);
    repo.git(&[
        "-c",
        "commitGraph.changedPathsVersion=2",
        "commit-graph",
        "write",
        "--reachable",
        "--changed-paths",
        "--split=no-merge",
    ]);
    let layers = graph_files(&repo);
    assert_eq!(layers.len(), 3, "three layers: {layers:?}");
    assert_paths_match_git(&repo, "mixed chain");
}

/// When both a single commit-graph file and a chain exist, git and gix read the single file;
/// the Bloom reader must read the same file, or its positions belong to other commits.
#[test]
fn a_leftover_chain_next_to_a_single_file_is_not_read() {
    let repo = TestRepo::new();
    layered_history(&repo, "l", 8);
    repo.git(&[
        "commit-graph",
        "write",
        "--reachable",
        "--changed-paths",
        "--split=no-merge",
    ]);
    layered_history(&repo, "m", 8);
    repo.git(&[
        "commit-graph",
        "write",
        "--reachable",
        "--changed-paths",
        "--split=no-merge",
    ]);
    let chain_dir = repo.path().join(".git/objects/info/commit-graphs");
    let saved = repo.path().join(".git/saved-chain");
    std::fs::rename(&chain_dir, &saved).unwrap();
    // The single file holds the same commits in another order (sorted by id overall).
    write_graph(&repo);
    let _ = std::fs::remove_dir_all(&chain_dir);
    std::fs::rename(&saved, &chain_dir).unwrap();
    assert!(repo.path().join(".git/objects/info/commit-graph").is_file());
    assert!(chain_dir.join("commit-graph-chain").is_file());
    assert_paths_match_git(&repo, "single file and chain");
}

/// Corrupt or truncated Bloom chunks never crash and never change the answer: the walk
/// falls back (per commit or entirely) and still equals git.
#[test]
fn corrupt_or_truncated_bloom_chunks_fall_back_to_the_right_answer() {
    type Corruption = fn(&mut Vec<u8>);
    let corruptions: [(&str, Corruption); 7] = [
        ("bidx far past bdat", |data| {
            for at in chunk(data, *b"BIDX").step_by(4) {
                data[at..at + 4].copy_from_slice(&u32::MAX.to_be_bytes());
            }
        }),
        ("bidx one past bdat", |data| {
            let bdat = chunk(data, *b"BDAT");
            let past = u32::try_from(bdat.end - bdat.start - 12 + 1).unwrap();
            for at in chunk(data, *b"BIDX").step_by(4) {
                data[at..at + 4].copy_from_slice(&past.to_be_bytes());
            }
        }),
        ("bidx decreasing", |data| {
            // Every filter ends before it starts (the first one past the data): no filter
            // may be trusted, and none may borrow another commit's bytes.
            for (i, at) in chunk(data, *b"BIDX").step_by(4).enumerate() {
                let value = u32::MAX - u32::try_from(i).unwrap();
                data[at..at + 4].copy_from_slice(&value.to_be_bytes());
            }
        }),
        ("unknown hash version", |data| {
            let bdat = chunk(data, *b"BDAT");
            data[bdat.start..bdat.start + 4].copy_from_slice(&7_u32.to_be_bytes());
        }),
        ("zero hashes", |data| {
            let bdat = chunk(data, *b"BDAT");
            data[bdat.start + 4..bdat.start + 8].copy_from_slice(&0_u32.to_be_bytes());
        }),
        ("truncated inside bdat", |data| {
            let bdat = chunk(data, *b"BDAT");
            data.truncate(bdat.start + 6);
        }),
        ("chunk table points past the end", |data| {
            let count = usize::from(data[6]);
            let last = 8 + count * 12;
            data[last + 4..last + 12].copy_from_slice(&u64::MAX.to_be_bytes());
        }),
    ];
    for (label, corrupt) in corruptions {
        let repo = TestRepo::new();
        layered_history(&repo, "l", 4);
        repo.git(&["mv", "src/l0.rs", "src/m1.rs"]);
        commit_all(&repo, "rename l0 to m1");
        layered_history(&repo, "n", 4);
        write_graph(&repo);
        let file = repo.path().join(".git/objects/info/commit-graph");
        let mut data = std::fs::read(&file).unwrap();
        corrupt(&mut data);
        std::fs::remove_file(&file).unwrap();
        std::fs::write(&file, &data).unwrap();
        assert_paths_match_git(&repo, label);
    }
}

// ---------------------------------------------------------------------------------------
// The T3 clone (read-only), `#[ignore]`d: `LYCORIS_BENCH_REPO=<clone>`.

#[expect(
    clippy::disallowed_methods,
    reason = "the benchmark clone is named by the environment"
)]
fn bench_repo() -> Option<Repository> {
    use lycoris_git::{GitEnv, RepositoryOptions};
    let path = std::path::PathBuf::from(std::env::var_os("LYCORIS_BENCH_REPO")?);
    let env = GitEnv::user().with_var("GIT_OPTIONAL_LOCKS", "0");
    let engine = Repository::discover_with(
        &path,
        RepositoryOptions {
            env,
            ..RepositoryOptions::default()
        },
    )
    .ok()?;
    Some(engine)
}

/// `git log [--follow]` of `path` at HEAD in the read-only clone (a background read: no
/// optional locks), with how long it took.
fn bench_git_rows(
    engine: &Repository,
    path: &str,
    follow: bool,
) -> (Vec<Row>, std::time::Duration) {
    let mut args = vec!["log", "--format=%x1e%H", "--name-status", "-z"];
    if follow {
        args.push("--follow");
    }
    args.extend(["HEAD", "--", path]);
    let started = std::time::Instant::now();
    let output = engine
        .git()
        .args(args)
        .background_read()
        .run(&Interrupt::new())
        .unwrap();
    let took = started.elapsed();
    assert!(output.success());
    (parse_rows(&output.stdout), took)
}

/// A counterexample found on the real clone: `GitManager.ts` (merge
/// `e8dfc42f44`, commits `dfe06261c4` and `52681634cd`), in both modes, plus its later name.
#[test]
#[ignore = "needs LYCORIS_BENCH_REPO (the read-only T3 clone)"]
fn t3_git_manager_matches_git() {
    let Some(engine) = bench_repo() else {
        return;
    };
    let head = engine.head().unwrap().oid().unwrap();
    for path in [
        "apps/server/src/git/GitManager.ts",
        "apps/server/src/git/Layers/GitManager.ts",
    ] {
        for follow in [true, false] {
            let mut ours = Vec::new();
            engine
                .file_log(
                    BStr::new(path),
                    head,
                    follow,
                    |c| ours.push(c),
                    &Interrupt::new(),
                )
                .unwrap();
            let (git, _) = bench_git_rows(&engine, path, follow);
            assert_eq!(engine_rows(&ours), git, "{path} follow={follow}");
        }
    }
}

/// Debug-build timing of the largest `.ts` file's history (`--follow`): first 50 rows and the
/// whole list, median of 5, next to `git log --follow`. Asserts equality; prints timings.
#[test]
#[ignore = "needs LYCORIS_BENCH_REPO (the read-only T3 clone); timing"]
#[expect(
    clippy::disallowed_methods,
    reason = "LYCORIS_BENCH_PATH may name another file to time"
)]
fn t3_largest_ts_file_history_timing() {
    use std::time::{Duration, Instant};
    let Some(engine) = bench_repo() else {
        return;
    };
    let path = std::env::var("LYCORIS_BENCH_PATH").unwrap_or_else(|_| {
        ".repos/effect/packages/effect/src/http-api/internal/httpApiScalar.ts".to_owned()
    });
    let path = path.as_str();
    let head = engine.head().unwrap().oid().unwrap();
    let median = |mut samples: Vec<Duration>| {
        samples.sort();
        samples[samples.len() / 2]
    };
    let (mut first, mut whole, mut git) = (Vec::new(), Vec::new(), Vec::new());
    let mut count = 0;
    for _ in 0..5 {
        let started = Instant::now();
        let mut first_at = None;
        let mut list = Vec::new();
        engine
            .file_log(
                BStr::new(path),
                head,
                true,
                |commit| {
                    list.push(commit);
                    if list.len() == 50 {
                        first_at = Some(started.elapsed());
                    }
                },
                &Interrupt::new(),
            )
            .unwrap();
        let took = started.elapsed();
        whole.push(took);
        first.push(first_at.unwrap_or(took));
        let (rows, git_took) = bench_git_rows(&engine, path, true);
        git.push(git_took);
        count = rows.len();
        assert_eq!(engine_rows(&list), rows, "httpApiScalar.ts follow");
    }
    let spawns_before = lycoris_git::command_log().recorded();
    let mut plain = Vec::new();
    let mut plain_count = 0;
    for _ in 0..5 {
        let started = Instant::now();
        let mut list = Vec::new();
        engine
            .file_log(
                BStr::new(path),
                head,
                false,
                |c| list.push(c),
                &Interrupt::new(),
            )
            .unwrap();
        plain.push(started.elapsed());
        plain_count = list.len();
    }
    let plain_spawns = lycoris_git::command_log().recorded() - spawns_before;
    let mut follow_spawns = 0;
    {
        let before = lycoris_git::command_log().recorded();
        engine
            .file_log(BStr::new(path), head, true, |_| {}, &Interrupt::new())
            .unwrap();
        follow_spawns += lycoris_git::command_log().recorded() - before;
    }
    eprintln!(
        "httpApiScalar.ts --follow ({count} rows): first 50 {:?}, whole {:?}, git log --follow {:?}; \
         {follow_spawns} git spawns per follow run; plain ({plain_count} rows) {:?}, {plain_spawns} spawns in 5 runs",
        median(first),
        median(whole),
        median(git),
        median(plain)
    );
}

// ---------------------------------------------------------------------------------------
// Walk order: pre-1970 and equal committer dates, in and above the commit-graph.

/// A commit object written as is (`hash-object --literally`, which a pre-1970 date needs):
/// `tree`, `parents`, author and committer time `time`.
fn raw_commit(repo: &TestRepo, tree: &str, parents: &[&str], time: i64, message: &str) -> String {
    use std::fmt::Write as _;
    let mut text = format!("tree {tree}\n");
    for parent in parents {
        writeln!(text, "parent {parent}").unwrap();
    }
    writeln!(text, "author A U Thor <author@example.com> {time} +0000").unwrap();
    writeln!(
        text,
        "committer C O Mitter <committer@example.com> {time} +0000"
    )
    .unwrap();
    writeln!(text, "\n{message}").unwrap();
    repo.git_with_stdin(
        &[
            "hash-object",
            "-t",
            "commit",
            "-w",
            "--stdin",
            "--literally",
        ],
        text.as_bytes(),
    )
    .trim()
    .to_owned()
}

/// The tree holding `f.txt` with `content` (and `g.txt` with `other`).
fn tree_of(repo: &TestRepo, content: &str, other: &str) -> String {
    repo.write("f.txt", content);
    repo.write("g.txt", other);
    repo.git(&["add", "f.txt", "g.txt"]);
    repo.git(&["write-tree"]).trim().to_owned()
}

/// Branches and merges whose commits have pre-1970 and equal committer dates; `main` points
/// at the tip. Returns the commits oldest first.
#[expect(
    clippy::many_single_char_names,
    reason = "commits named as in a history diagram"
)]
fn dated_history(repo: &TestRepo) -> Vec<String> {
    const T: i64 = 1_700_000_000;
    let t = |f: &str, g: &str| tree_of(repo, f, g);
    let a = raw_commit(repo, &t("v1\n", "g\n"), &[], T, "root");
    let b = raw_commit(repo, &t("v2\n", "g\n"), &[&a], -864_000, "pre-1970 edit");
    let b2 = raw_commit(
        repo,
        &t("v2\n", "g2\n"),
        &[&b],
        -800_000,
        "pre-1970 other file",
    );
    let c = raw_commit(repo, &t("v3\n", "g\n"), &[&a], T + 10, "side edit");
    let m = raw_commit(
        repo,
        &t("v4\n", "g2\n"),
        &[&c, &b2],
        T + 20,
        "merge with edit",
    );
    let d = raw_commit(repo, &t("v5\n", "g2\n"), &[&m], T + 20, "equal date one");
    let e = raw_commit(repo, &t("v6\n", "g2\n"), &[&m], T + 20, "equal date two");
    let e2 = raw_commit(
        repo,
        &t("v6\n", "g3\n"),
        &[&e],
        T + 20,
        "equal date, other file",
    );
    let n = raw_commit(
        repo,
        &t("v7\n", "g3\n"),
        &[&d, &e2],
        T + 20,
        "merge equal dates",
    );
    let o = raw_commit(repo, &t("v8\n", "g3\n"), &[&n], -1, "pre-1970 tip");
    repo.git(&["update-ref", "refs/heads/main", &o]);
    repo.git(&["reset", "-q", "--hard", "main"]);
    vec![a, b, b2, c, m, d, e, e2, n, o]
}

/// The walk is ordered by committer date as git's queue orders it (a pre-1970 date reads as
/// a huge unsigned one, in the commit-graph as its low 34 bits), ties by insertion: with the
/// whole history in the graph, with only the root in it, and with none.
#[test]
fn pre_1970_and_equal_dates_are_walked_in_gits_order() {
    for cut in ["all", "root", "middle"] {
        let repo = TestRepo::new();
        let commits = dated_history(&repo);
        let graph_tips = match cut {
            "all" => commits.last().cloned().unwrap(),
            "root" => commits[0].clone(),
            _ => commits[4].clone(),
        };
        repo.git_with_stdin(
            &[
                "commit-graph",
                "write",
                "--stdin-commits",
                "--changed-paths",
            ],
            graph_tips.as_bytes(),
        );
        assert_matches_git(&repo, "HEAD", "f.txt", cut);
        assert_matches_git(&repo, "HEAD", "g.txt", cut);
    }
}
