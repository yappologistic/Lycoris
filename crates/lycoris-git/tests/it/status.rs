//! `Repository::status` against `git status --porcelain=v2 -z --untracked-files=all`.

use std::fmt::Write as _;

use lycoris_git::{Change, ConflictKind, Interrupt, Status, StatusEntry, StatusWarning};
use lycoris_testkit::{PorcelainKind, TestRepo, porcelain_status};

use crate::support::open;

/// One status record in porcelain terms: (kind letter, XY, submodule field, path, source).
type Record = (char, String, String, String, Option<String>);

fn change_letter(change: Option<Change>) -> char {
    match change {
        None => '.',
        Some(Change::Added) => 'A',
        Some(Change::Modified) => 'M',
        Some(Change::Deleted) => 'D',
        Some(Change::Renamed) => 'R',
        Some(Change::Copied) => 'C',
        Some(Change::TypeChanged) => 'T',
        Some(Change::Untracked) => '?',
    }
}

fn conflict_xy(kind: ConflictKind) -> &'static str {
    match kind {
        ConflictKind::BothDeleted => "DD",
        ConflictKind::AddedByUs => "AU",
        ConflictKind::DeletedByThem => "UD",
        ConflictKind::AddedByThem => "UA",
        ConflictKind::DeletedByUs => "DU",
        ConflictKind::BothAdded => "AA",
        ConflictKind::BothModified => "UU",
    }
}

fn ours(entry: &StatusEntry) -> Record {
    let submodule = match entry.submodule {
        None => "N...".to_owned(),
        Some(changes) => format!(
            "S{}{}{}",
            if changes.commit_changed { 'C' } else { '.' },
            if changes.modified { 'M' } else { '.' },
            if changes.untracked { 'U' } else { '.' },
        ),
    };
    let (kind, xy) = if let Some(conflict) = entry.conflict {
        ('u', conflict_xy(conflict).to_owned())
    } else if entry.worktree == Some(Change::Untracked) {
        ('?', "??".to_owned())
    } else if entry.renamed_from.is_some() {
        (
            '2',
            format!(
                "{}{}",
                change_letter(entry.index),
                change_letter(entry.worktree)
            ),
        )
    } else {
        (
            '1',
            format!(
                "{}{}",
                change_letter(entry.index),
                change_letter(entry.worktree)
            ),
        )
    };
    (
        kind,
        xy,
        submodule,
        entry.path.to_string(),
        entry.renamed_from.as_ref().map(ToString::to_string),
    )
}

/// Asserts that the engine's status equals git's, and returns it for further checks.
#[track_caller]
pub(crate) fn assert_matches_git(repo: &TestRepo) -> Status {
    let status = open(repo).status(&Interrupt::new()).unwrap();
    let mut actual: Vec<Record> = status.entries.iter().map(ours).collect();
    let mut expected: Vec<Record> = porcelain_status(repo.path())
        .into_iter()
        .map(|entry| {
            let kind = match entry.kind {
                PorcelainKind::Ordinary => '1',
                PorcelainKind::Renamed => '2',
                PorcelainKind::Unmerged => 'u',
                PorcelainKind::Untracked => '?',
                PorcelainKind::Ignored => '!',
            };
            (
                kind,
                entry.xy,
                entry.submodule,
                entry.path.to_string(),
                entry.orig_path.map(|path| path.to_string()),
            )
        })
        .collect();
    actual.sort();
    expected.sort();
    assert_eq!(actual, expected, "engine (left) vs git status (right)");
    assert!(
        status
            .entries
            .windows(2)
            .all(|pair| pair[0].path < pair[1].path),
        "entries are sorted by path"
    );
    status
}

#[test]
fn every_change_kind_matches_git() {
    let repo = TestRepo::script(
        "
        write modified-staged.txt a
        write modified-unstaged.txt a
        write modified-both.txt a
        write deleted-staged.txt a
        write deleted-unstaged.txt a
        write to-rename.txt some content long enough to count as a rename
        write to-symlink.txt a
        write exec.sh echo
        write 'with space/ünïcode file.txt' a
        write .gitignore *.log\\nignored-dir/
        write ignored-dir/tracked.txt a
        git add -f ignored-dir/tracked.txt
        commit base

        write modified-staged.txt b
        add modified-staged.txt
        write modified-unstaged.txt b
        write modified-both.txt b
        add modified-both.txt
        write modified-both.txt c
        git rm -q deleted-staged.txt
        rm deleted-unstaged.txt
        git mv to-rename.txt renamed.txt
        rm to-symlink.txt
        symlink exec.sh to-symlink.txt
        chmod +x exec.sh
        write 'with space/ünïcode file.txt' b
        write added.txt new
        add added.txt
        write intent.txt new
        git add -N intent.txt
        write untracked.txt x
        write deep/er/untracked.txt x
        write debug.log ignored
        write ignored-dir/other.txt ignored
        write ignored-dir/tracked.txt changed
        mkdir empty-dir
        ",
    );
    let status = assert_matches_git(&repo);
    let renamed = status
        .entries
        .iter()
        .find(|entry| entry.index == Some(Change::Renamed))
        .unwrap();
    assert_eq!(renamed.path, "renamed.txt");
    assert_eq!(renamed.renamed_from.as_ref().unwrap(), "to-rename.txt");
    let fully_staged: Vec<String> = status
        .entries
        .iter()
        .filter(|entry| {
            entry.index.is_some() && entry.worktree.is_none() && entry.conflict.is_none()
        })
        .map(|entry| entry.path.to_string())
        .collect();
    assert_eq!(
        fully_staged,
        [
            "added.txt",
            "deleted-staged.txt",
            "modified-staged.txt",
            "renamed.txt"
        ]
    );
}

/// `index_oid` is the blob in the index, as `git rev-parse :<path>` names it, for every staged
/// change that leaves an index entry; a staged deletion and a path with only unstaged
/// changes have none. Staging one hunk of a fully staged file's rewrite changes it.
#[test]
fn the_staged_blob_is_the_index_entry() {
    let repo = TestRepo::script(
        "
        write modified-staged.txt a
        write modified-both.txt a
        write modified-unstaged.txt a
        write deleted-staged.txt a
        write to-rename.txt some content long enough to count as a rename
        commit base

        write modified-staged.txt b
        add modified-staged.txt
        write modified-both.txt b
        add modified-both.txt
        write modified-both.txt c
        write modified-unstaged.txt b
        git rm -q deleted-staged.txt
        git mv to-rename.txt renamed.txt
        write added.txt new
        add added.txt
        ",
    );
    let status = open(&repo).status(&Interrupt::new()).unwrap();
    let staged = |path: &str| {
        status
            .entries
            .iter()
            .find(|entry| entry.path == path)
            .unwrap_or_else(|| panic!("{path} is listed"))
            .index_oid
            .map(|oid| oid.to_string())
    };
    for path in [
        "modified-staged.txt",
        "modified-both.txt",
        "renamed.txt",
        "added.txt",
    ] {
        assert_eq!(
            staged(path),
            Some(repo.rev_parse(&format!(":{path}"))),
            "{path}"
        );
    }
    assert_eq!(staged("deleted-staged.txt"), None);
    assert_eq!(staged("modified-unstaged.txt"), None);

    let before = staged("modified-both.txt");
    repo.git(&["add", "modified-both.txt"]);
    let after = open(&repo).status(&Interrupt::new()).unwrap();
    let restaged = after
        .entries
        .iter()
        .find(|entry| entry.path == "modified-both.txt")
        .and_then(|entry| entry.index_oid.map(|oid| oid.to_string()));
    assert_ne!(restaged, before, "a new staged blob reads as a new id");
    assert_eq!(restaged, Some(repo.rev_parse(":modified-both.txt")));
}

/// Builds every unmerged state directly in the index (stage 1 = base, 2 = ours, 3 = theirs),
/// which is how git itself defines the seven kinds.
#[test]
fn all_seven_conflict_kinds_match_git() {
    let repo = TestRepo::script("write keep.txt x\ncommit base");
    let blob = |content: &str| {
        repo.git_with_stdin(&["hash-object", "-w", "--stdin"], content.as_bytes())
            .trim()
            .to_owned()
    };
    let (base, ours, theirs) = (blob("base\n"), blob("ours\n"), blob("theirs\n"));
    let stages: [(&str, &[u8]); 7] = [
        ("both-deleted.txt", &[1]),
        ("added-by-us.txt", &[2]),
        ("deleted-by-them.txt", &[1, 2]),
        ("added-by-them.txt", &[3]),
        ("deleted-by-us.txt", &[1, 3]),
        ("both-added.txt", &[2, 3]),
        ("both-modified.txt", &[1, 2, 3]),
    ];
    let mut info = String::new();
    for (path, stages) in stages {
        for stage in stages {
            let oid = match stage {
                1 => &base,
                2 => &ours,
                _ => &theirs,
            };
            writeln!(info, "100644 {oid} {stage}\t{path}").unwrap();
        }
        if stages.contains(&2) {
            repo.write(path, "ours\n");
        }
    }
    repo.git_with_stdin(&["update-index", "--index-info"], info.as_bytes());

    let status = assert_matches_git(&repo);
    let kinds: Vec<(String, ConflictKind)> = status
        .entries
        .iter()
        .map(|entry| (entry.path.to_string(), entry.conflict.unwrap()))
        .collect();
    assert_eq!(kinds.len(), 7);
    assert!(kinds.contains(&("both-modified.txt".to_owned(), ConflictKind::BothModified)));
    assert!(kinds.contains(&("deleted-by-us.txt".to_owned(), ConflictKind::DeletedByUs)));
}

#[test]
fn a_real_merge_conflict_matches_git() {
    let repo = TestRepo::script(
        "
        write f.txt base
        write gone.txt base
        commit base
        switch -c other
        write f.txt theirs
        write gone.txt theirs
        write new.txt theirs
        commit theirs
        switch main
        write f.txt ours
        rm gone.txt
        write new.txt ours
        commit ours
        git! merge other
        ",
    );
    let status = assert_matches_git(&repo);
    assert!(status.entries.iter().all(|entry| entry.conflict.is_some()));
    assert!(
        status
            .entries
            .iter()
            .all(|entry| entry.index.is_none() && entry.worktree.is_none())
    );
}

#[test]
fn submodule_states_match_git() {
    let library = TestRepo::script("write lib.txt v1\ncommit lib");
    let repo = TestRepo::script("write top.txt x\ncommit top");
    let url = library.path().display().to_string();
    for name in ["new-commits", "modified", "untracked", "staged", "clean"] {
        repo.git(&["submodule", "add", "-q", &url, name]);
    }
    repo.run(
        "
        commit add submodules
        git -C new-commits commit -q --allow-empty -m moved
        write modified/lib.txt changed
        write untracked/extra.txt new
        git -C staged commit -q --allow-empty -m moved
        add staged
        ",
    );
    let status = assert_matches_git(&repo);
    let paths: Vec<String> = status.entries.iter().map(|e| e.path.to_string()).collect();
    assert_eq!(paths, ["modified", "new-commits", "staged", "untracked"]);
    assert!(status.entries.iter().all(|entry| entry.submodule.is_some()));
}

#[test]
fn an_uninitialized_submodule_is_not_a_change() {
    let library = TestRepo::script("write lib.txt v1\ncommit lib");
    let origin = TestRepo::script("write top.txt x\ncommit top");
    origin.git(&[
        "submodule",
        "add",
        "-q",
        &library.path().display().to_string(),
        "lib",
    ]);
    origin.run("commit add submodule");
    let clone = TestRepo::clone_of(&origin);
    assert_eq!(assert_matches_git(&clone).entries, Vec::new());
}

#[test]
fn untracked_directories_and_nested_repositories_match_git() {
    let repo = TestRepo::script(
        "
        write tracked.txt x
        commit base
        write build/a/one.o x
        write build/a/two.o x
        write build/b.o x
        mkdir build/empty
        git init -q nested
        write nested/file.txt x
        ",
    );
    let status = assert_matches_git(&repo);
    assert!(status.entries.iter().any(|entry| entry.path == "nested/"));
}

#[test]
fn an_unborn_branch_matches_git() {
    let repo = TestRepo::script("write staged.txt x\nadd staged.txt\nwrite untracked.txt y");
    let status = assert_matches_git(&repo);
    assert_eq!(status.entries.len(), 2);
}

#[test]
fn a_detached_head_matches_git() {
    let repo = TestRepo::script(
        "
        write a.txt one
        commit first
        write a.txt two
        commit second
        git switch -q --detach HEAD~1
        write a.txt three
        ",
    );
    assert_matches_git(&repo);
}

#[test]
fn a_clean_tree_has_no_entries() {
    let repo = TestRepo::script("write a.txt x\ncommit base");
    assert_eq!(assert_matches_git(&repo), Status::default());
}

#[test]
fn outdated_stat_data_is_reported_not_listed() {
    let repo = TestRepo::script("write a.txt same\ncommit base");
    // Rewriting identical content changes the mtime, so the index's stat data is stale.
    let index_time = std::fs::metadata(repo.path().join(".git/index"))
        .unwrap()
        .modified()
        .unwrap();
    let file = std::fs::File::options()
        .write(true)
        .open(repo.path().join("a.txt"))
        .unwrap();
    file.set_modified(index_time + std::time::Duration::from_secs(10))
        .unwrap();
    let status = assert_matches_git(&repo);
    assert_eq!(
        status.warnings,
        [StatusWarning::StaleIndexStat { entries: 1 }]
    );
}

#[test]
fn an_interrupted_status_is_cancelled() {
    let repo = TestRepo::script("write a.txt x\ncommit base\nwrite b.txt y");
    let interrupt = Interrupt::new();
    interrupt.interrupt();
    let result = open(&repo).status(&interrupt);
    assert!(
        matches!(result, Err(lycoris_git::GitError::Cancelled { .. })),
        "{result:?}"
    );
}

#[test]
fn untracked_directories_are_those_git_lists_as_wholly_new() {
    let repo = TestRepo::script(
        "
        write .gitignore *.log
        write tracked/a.txt one
        commit first
        write tracked/new.txt new
        write fresh/one.txt one
        write fresh/deep/two.txt two
        write logs/only.log ignored
        mkdir empty
        write loose.txt loose
        ",
    );
    let dirs = open(&repo)
        .untracked_directories(&Interrupt::new())
        .unwrap();
    assert_eq!(
        dirs,
        ["fresh/"],
        "not a tracked, ignored-only or empty folder, nor a file"
    );
    let git: Vec<String> = repo
        .git(&["status", "--porcelain", "--untracked-files=normal"])
        .lines()
        .filter_map(|line| line.strip_prefix("?? "))
        .filter(|path| path.ends_with('/'))
        .map(str::to_owned)
        .collect();
    assert_eq!(git, ["fresh/"], "git status agrees");

    let interrupted = Interrupt::new();
    interrupted.interrupt();
    assert!(matches!(
        open(&repo).untracked_directories(&interrupted),
        Err(lycoris_git::GitError::Cancelled { .. })
    ));
}
