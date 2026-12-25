//! `Repository::commit_files` and `commit_line_counts`: a commit's changed files without its
//! patch. The parsed diff of the same commit is the oracle for the list
//! (same sides, same rename detection), and git's own `--numstat` for the counts.

use lycoris_diff::{Content, FileStatus, LineKind};
use lycoris_git::{ChangedFile, DiffRequest, DiffTarget, Interrupt, LineCounts, Oid};
use lycoris_testkit::TestRepo;

use crate::support::open;

/// Every kind of change, in one commit: modified, added, deleted, renamed with an edit, a
/// binary file, a mode change, a type change (a file replaced by a symlink) and an odd path.
const EVERY_KIND: &str = "
    write a.txt one\\ntwo\\nthree
    write becomes-link.txt one\\ntwo
    write gone.txt bye
    write move-me.txt this file is long enough for git to see it as a rename\\nline two\\nline three
    printf logo.bin \\x00\\x01\\x02
    write tool.sh echo hi
    commit base
    write a.txt one\\n2\\nthree\\nfour
    write fresh.txt new\\nfile
    write \"name with spaces é.txt\" odd
    rm gone.txt
    mv move-me.txt moved.txt
    write moved.txt this file is long enough for git to see it as a rename\\nline two\\nline 3
    printf logo.bin \\x00\\x01\\x03
    chmod +x tool.sh
    rm becomes-link.txt
    symlink a.txt becomes-link.txt
    commit every kind
";

fn head(repo: &TestRepo, rev: &str) -> Oid {
    repo.rev_parse(rev).parse().unwrap()
}

/// The list as the parsed diff of the commit names it.
fn from_diff(repo: &TestRepo, oid: Oid) -> Vec<ChangedFile> {
    let diff = open(repo)
        .diff(
            &DiffRequest::new(DiffTarget::Commit(oid)),
            &Interrupt::new(),
        )
        .unwrap();
    diff.files
        .into_iter()
        .map(|file| ChangedFile {
            old_path: file.old_path,
            new_path: file.new_path,
            status: file.status,
            similarity: file.similarity,
        })
        .collect()
}

#[test]
fn the_list_names_what_the_commits_diff_names() {
    let repo = TestRepo::script(EVERY_KIND);
    let oid = head(&repo, "HEAD");
    let files = open(&repo).commit_files(oid, &Interrupt::new()).unwrap();
    // The parsed diff states no old path for an added file and no new path for a deleted
    // one; neither does the list. A mode change and a binary change are modifications. Same
    // entries, same order.
    assert_eq!(files, from_diff(&repo, oid));
    let kinds: Vec<_> = files
        .iter()
        .map(|file| (file.status, file.path().to_string()))
        .collect();
    assert!(kinds.contains(&(FileStatus::Renamed, "moved.txt".to_owned())));
    assert!(kinds.contains(&(FileStatus::Deleted, "gone.txt".to_owned())));
    assert!(kinds.contains(&(FileStatus::Added, "name with spaces é.txt".to_owned())));
    assert!(kinds.contains(&(FileStatus::Modified, "tool.sh".to_owned())));
    // The type change: two files of the patch, the regular file deleted, then the link added.
    let link: Vec<_> = kinds
        .iter()
        .filter(|(_, path)| path == "becomes-link.txt")
        .map(|(status, _)| *status)
        .collect();
    assert_eq!(link, [FileStatus::Deleted, FileStatus::Added]);
    assert_eq!(files.len(), 9);
}

#[test]
fn a_root_commit_lists_everything_as_added_and_a_merge_its_first_parents_changes() {
    let repo = TestRepo::script(
        "
        write a.txt one
        commit root
        branch side
        switch side
        write side.txt from the side
        commit side work
        switch main
        write main.txt from main
        commit main work
        merge side
        ",
    );
    let root = repo.rev_parse("HEAD~1~1");
    let root = open(&repo)
        .commit_files(root.parse().unwrap(), &Interrupt::new())
        .unwrap();
    assert_eq!(root.len(), 1);
    assert_eq!(
        (
            root[0].status,
            root[0].path().to_string(),
            root[0].old_path.clone()
        ),
        (FileStatus::Added, "a.txt".to_owned(), None)
    );
    let merge = head(&repo, "HEAD");
    assert_eq!(
        open(&repo).commit_files(merge, &Interrupt::new()).unwrap(),
        from_diff(&repo, merge)
    );
}

#[test]
fn line_counts_match_gits_numstat_and_the_diff() {
    let repo = TestRepo::script(EVERY_KIND);
    let oid = head(&repo, "HEAD");
    let counts = open(&repo)
        .commit_line_counts(oid, &Interrupt::new())
        .unwrap();
    // git's plain numstat, renames shown as their new path (`-c core.quotePath=false` keeps
    // the odd path readable).
    let numstat = repo.git(&[
        "-c",
        "core.quotePath=false",
        "show",
        "--numstat",
        "--format=",
        "--find-renames",
        "HEAD",
    ]);
    let mut oracle: Vec<(String, String)> = numstat
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| {
            let mut columns = line.splitn(3, '\t');
            let added = columns.next().unwrap();
            let removed = columns.next().unwrap();
            let path = columns.next().unwrap();
            // `old => new` (or `{old => new}` inside a path) names a rename.
            let path = path.rsplit(" => ").next().unwrap().trim_end_matches('}');
            (path.to_owned(), format!("{added}\t{removed}"))
        })
        .collect();
    oracle.sort();
    let mut ours: Vec<(String, String)> = counts
        .iter()
        .map(|file| {
            let counts = match file.counts {
                LineCounts::Text { added, removed } => format!("{added}\t{removed}"),
                LineCounts::Binary => "-\t-".to_owned(),
            };
            (file.path.to_string(), counts)
        })
        .collect();
    ours.sort();
    assert_eq!(ours, oracle);

    // And the counts agree with the parsed diff's lines, path by path (a type change's two
    // files add up under their shared path).
    let diff = open(&repo)
        .diff(
            &DiffRequest::new(DiffTarget::Commit(oid)),
            &Interrupt::new(),
        )
        .unwrap();
    let mut expected: Vec<(String, LineCounts)> = Vec::new();
    for file in &diff.files {
        let path = file.new_path.as_ref().or(file.old_path.as_ref()).unwrap();
        let counts = match &file.content {
            Content::Text(hunks) => {
                let lines = hunks.iter().flat_map(|hunk| &hunk.lines);
                let added = lines.clone().filter(|l| l.kind == LineKind::Added).count();
                let removed = lines.filter(|l| l.kind == LineKind::Removed).count();
                LineCounts::Text {
                    added: added as u64,
                    removed: removed as u64,
                }
            }
            Content::Binary { .. } => LineCounts::Binary,
            Content::Unparsed(_) | Content::Omitted { .. } => panic!("{path} did not parse"),
        };
        match expected.last_mut() {
            Some((last, LineCounts::Text { added, removed }))
                if last.as_bytes() == path.as_slice() =>
            {
                let LineCounts::Text {
                    added: more,
                    removed: fewer,
                } = counts
                else {
                    panic!("{path}: a binary half of a type change");
                };
                *added += more;
                *removed += fewer;
            }
            _ => expected.push((path.to_string(), counts)),
        }
    }
    let ours: Vec<(String, LineCounts)> = counts
        .iter()
        .map(|file| (file.path.to_string(), file.counts))
        .collect();
    assert_eq!(ours, expected, "same paths, same order, same counts");
    assert!(ours.contains(&(
        "becomes-link.txt".to_owned(),
        LineCounts::Text {
            added: 1,
            removed: 2
        }
    )));
}

#[test]
fn a_commit_that_is_not_there_is_an_error() {
    let repo = TestRepo::script("write a.txt one\ncommit root");
    let missing: Oid = "1111111111111111111111111111111111111111".parse().unwrap();
    assert!(
        open(&repo)
            .commit_files(missing, &Interrupt::new())
            .is_err()
    );
}

/// The process's resident and peak resident memory in MB, from `/proc/self/status`.
fn memory_mb() -> (u64, u64) {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let field = |name: &str| {
        status
            .lines()
            .find_map(|line| line.strip_prefix(name))
            .and_then(|rest| rest.split_whitespace().next()?.parse::<u64>().ok())
            .unwrap()
            / 1024
    };
    (field("VmRSS:"), field("VmHWM:"))
}

/// On the T3 Code clone (`LYCORIS_BENCH_REPO`, never written: read through
/// a refs-only mirror, see `history_ref_costs`): the biggest commit of the benchmark, listed,
/// counted and, for comparison, diffed whole as the History detail did before. Debug build.
#[test]
#[ignore = "needs LYCORIS_BENCH_REPO; measurement"]
fn perf_engine_t3_big_commit_listing() {
    let Some(source) = crate::history_ref_costs::bench_repo() else {
        eprintln!("LYCORIS_BENCH_REPO is not set");
        return;
    };
    let mirror = crate::history_ref_costs::refs_mirror(&source);
    let repository = open(&mirror);
    let oid: Oid = "43bf0babd4b41d22466640e5d9c8d08e190fff9c".parse().unwrap();
    let measure = |what: &str, run: &mut dyn FnMut() -> usize| {
        let (before, _) = memory_mb();
        let started = std::time::Instant::now();
        let items = run();
        let elapsed = started.elapsed();
        let (after, peak) = memory_mb();
        eprintln!(
            "{what}: {elapsed:.2?}, {items} items, RSS {before} → {after} MB, peak so far {peak} MB"
        );
    };
    measure("commit_files", &mut || {
        repository
            .commit_files(oid, &Interrupt::new())
            .unwrap()
            .len()
    });
    measure("commit_files again", &mut || {
        repository
            .commit_files(oid, &Interrupt::new())
            .unwrap()
            .len()
    });
    measure("commit_line_counts", &mut || {
        repository
            .commit_line_counts(oid, &Interrupt::new())
            .unwrap()
            .len()
    });
    measure("whole diff (before)", &mut || {
        repository
            .diff(
                &DiffRequest::new(DiffTarget::Commit(oid)),
                &Interrupt::new(),
            )
            .unwrap()
            .files
            .len()
    });
}

/// Paths git would quote or an argument parser could misread: a newline, a leading `-`, and
/// bytes that are not UTF-8. The `-z` listing keeps them byte for byte, and the parsed diff
/// agrees, entry for entry.
#[test]
fn odd_paths_are_listed_byte_for_byte() {
    use std::os::unix::ffi::OsStrExt as _;

    let repo = TestRepo::script("write a.txt one\ncommit root");
    repo.write("-starts-with-dash.txt", "dash");
    repo.write("new\nline.txt", "newline");
    let latin1 = std::ffi::OsStr::from_bytes(b"caf\xe9.txt");
    std::fs::write(repo.path().join(latin1), "latin-1").unwrap();
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-q", "-m", "odd paths"]);
    let oid = head(&repo, "HEAD");
    let files = open(&repo).commit_files(oid, &Interrupt::new()).unwrap();
    assert_eq!(files, from_diff(&repo, oid));
    let mut paths: Vec<&[u8]> = files.iter().map(|file| file.path().as_ref()).collect();
    paths.sort_unstable();
    assert_eq!(
        paths,
        [
            b"-starts-with-dash.txt".as_slice(),
            b"caf\xe9.txt",
            b"new\nline.txt"
        ]
    );
    let counts = open(&repo)
        .commit_line_counts(oid, &Interrupt::new())
        .unwrap();
    assert_eq!(counts.len(), 3);
}
