//! Index writes: whole-file staging, patches from line selections, ignoring.

use bstr::BString;
use lycoris_diff::{
    Content, FileDiff, LineId, LineKind, LineSelection, PatchMode, selection_patch,
};
use lycoris_git::{DiffRequest, DiffTarget, Interrupt, PatchTarget, Repository};
use lycoris_testkit::{PorcelainEntry, TestRepo, porcelain_status};

use crate::support::open;

fn paths(list: &[&str]) -> Vec<BString> {
    list.iter().map(|path| BString::from(*path)).collect()
}

/// `(XY, path)` for every record of `git status --porcelain=v2`, sorted by path: the oracle
/// for index state.
fn status(repo: &TestRepo) -> Vec<(String, String)> {
    let mut entries: Vec<(String, String)> = porcelain_status(repo.path())
        .into_iter()
        .map(|entry: PorcelainEntry| (entry.xy.clone(), entry.path.to_string()))
        .collect();
    entries.sort_by(|a, b| a.1.cmp(&b.1));
    entries
}

#[test]
fn staging_takes_additions_deletions_and_modifications_of_the_given_paths_only() {
    let repo = TestRepo::script(
        "
        write keep.txt keep
        write gone.txt gone
        write edit.txt one
        commit base
        rm gone.txt
        write edit.txt two
        write 'new file.txt' new
        write other.txt not staged
        ",
    );
    open(&repo)
        .stage(&paths(&["gone.txt", "edit.txt", "new file.txt"]))
        .unwrap();
    assert_eq!(
        status(&repo),
        [
            ("M.".to_owned(), "edit.txt".to_owned()),
            ("D.".to_owned(), "gone.txt".to_owned()),
            ("A.".to_owned(), "new file.txt".to_owned()),
            ("??".to_owned(), "other.txt".to_owned()),
        ]
    );
}

#[test]
fn pathspec_magic_in_names_is_taken_literally() {
    let repo = TestRepo::script(
        "
        write base.txt base
        commit base
        write '*.txt' star
        write ':(glob)x' magic
        write plain.txt plain
        ",
    );
    open(&repo).stage(&paths(&["*.txt", ":(glob)x"])).unwrap();
    let staged = repo.git(&["diff", "--cached", "--name-only"]);
    assert_eq!(
        staged, "*.txt\n:(glob)x\n",
        "plain.txt must not match `*.txt`"
    );
}

#[test]
fn unstaging_returns_entries_to_head_and_new_files_to_untracked() {
    let repo = TestRepo::script(
        "
        write edit.txt one
        commit base
        write edit.txt two
        write new.txt new
        add edit.txt new.txt
        ",
    );
    open(&repo)
        .unstage(&paths(&["edit.txt", "new.txt"]))
        .unwrap();
    assert_eq!(
        status(&repo),
        [
            (".M".to_owned(), "edit.txt".to_owned()),
            ("??".to_owned(), "new.txt".to_owned()),
        ]
    );
    assert_eq!(
        repo.read("edit.txt"),
        b"two\n",
        "file content is never touched"
    );
}

#[test]
fn unstaging_on_an_unborn_branch_untracks_the_files() {
    let repo = TestRepo::script(
        "
        write a.txt a
        write b.txt b
        add a.txt b.txt
        ",
    );
    open(&repo).unstage(&paths(&["a.txt"])).unwrap();
    assert_eq!(
        status(&repo),
        [
            ("??".to_owned(), "a.txt".to_owned()),
            ("A.".to_owned(), "b.txt".to_owned()),
        ]
    );
}

#[test]
fn unstaging_a_rename_restores_its_source() {
    let repo = TestRepo::script(
        "
        write old.txt content long enough for git to call it a rename
        commit base
        git mv old.txt new.txt
        ",
    );
    open(&repo).unstage(&paths(&["new.txt"])).unwrap();
    assert_eq!(
        status(&repo),
        [
            ("??".to_owned(), "new.txt".to_owned()),
            (".D".to_owned(), "old.txt".to_owned()),
        ]
    );
}

/// A fixture per kind of change, each with one file `f` (or `g` after a rename) that has
/// changes both staged and unstaged, so every patch target has a diff to work on.
const FIXTURES: &[(&str, &str)] = &[
    (
        "modification",
        "write f one\\ntwo\\nthree\\nfour\\nfive\\nsix\\nseven
         commit base
         write f one\\nTWO\\nthree\\nfour\\nfive\\nsix\\nseven
         add f
         write f one\\nTWO\\nthree\\nfour\\nFIVE\\nsix\\nseven\\neight",
    ),
    (
        "addition",
        "write base base
         commit base
         write f one\\ntwo
         add f
         write f one\\ntwo\\nthree\\nfour",
    ),
    (
        "deletion",
        "write f one\\ntwo\\nthree
         commit base
         git rm -q f",
    ),
    (
        "rename",
        "write f line one of a file long enough\\nline two\\nline three\\nline four
         commit base
         git mv f g
         write g line one of a file long enough\\nline 2\\nline three\\nline four
         add g
         write g line one of a file long enough\\nline 2\\nline three\\nline 4",
    ),
    (
        "mode change",
        "write f one\\ntwo\\nthree
         commit base
         chmod +x f
         write f one\\n2\\nthree
         add f
         write f one\\n2\\n3",
    ),
    (
        "no newline at the end",
        "printf f one\\ntwo
         commit base
         printf f one\\ntwo\\nthree
         add f
         write f one\\ntwo\\nthree",
    ),
];

fn file_diff(repo: &Repository, target: DiffTarget) -> Option<FileDiff> {
    repo.diff(&DiffRequest::new(target), &Interrupt::new())
        .unwrap()
        .files
        .into_iter()
        .next()
}

/// Every changed line of `file`, one selection each.
fn single_lines(file: &FileDiff) -> Vec<LineSelection> {
    let Content::Text(hunks) = &file.content else {
        return Vec::new();
    };
    let mut selections = Vec::new();
    for (hunk, lines) in hunks.iter().enumerate() {
        for (line, entry) in lines.lines.iter().enumerate() {
            if entry.kind != LineKind::Context {
                let mut selection = LineSelection::new();
                selection.insert(LineId { hunk, line });
                selections.push(selection);
            }
        }
    }
    selections
}

/// For each fixture and each target: every single-line patch applies, and the full patch
/// empties the diff it was built from (index = worktree, `HEAD` = index, or worktree =
/// index), judged by git.
#[test]
fn every_selection_patch_applies_in_all_three_targets() {
    let targets = [
        (PatchTarget::Index, DiffTarget::Unstaged, PatchMode::Stage),
        (
            PatchTarget::IndexReverse,
            DiffTarget::Staged,
            PatchMode::Unstage,
        ),
        (
            PatchTarget::WorktreeReverse,
            DiffTarget::Unstaged,
            PatchMode::Discard,
        ),
    ];
    let mut applied = 0;
    for (name, script) in FIXTURES {
        for (target, diff_target, mode) in targets.clone() {
            let fresh = || TestRepo::script(script);
            let repo = fresh();
            let Some(file) = file_diff(&open(&repo), diff_target.clone()) else {
                continue;
            };
            for selection in single_lines(&file) {
                let repo = fresh();
                let engine = open(&repo);
                let file = file_diff(&engine, diff_target.clone()).unwrap();
                let patch = selection_patch(&file, &selection, mode).unwrap();
                engine
                    .apply_patch(&patch, target)
                    .unwrap_or_else(|error| panic!("{name}, {target:?}, {selection:?}: {error}"));
                applied += 1;
            }

            let engine = open(&repo);
            let patch = selection_patch(&file, &LineSelection::all(&file), mode).unwrap();
            engine
                .apply_patch(&patch, target)
                .unwrap_or_else(|error| panic!("{name}, {target:?}, full: {error}"));
            // Patches carry content only; a mode change is staged with the whole file.
            let remaining = match diff_target {
                DiffTarget::Staged => repo.git(&["-c", "core.fileMode=false", "diff", "--cached"]),
                _ => repo.git(&["-c", "core.fileMode=false", "diff"]),
            };
            let remaining: Vec<&str> = remaining
                .lines()
                .filter(|line| line.starts_with('+') || line.starts_with('-'))
                .filter(|line| !line.starts_with("+++") && !line.starts_with("---"))
                .collect();
            assert!(
                remaining.is_empty(),
                "{name}, {target:?}: changes left after the full patch: {remaining:?}"
            );
        }
    }
    assert!(
        applied > 30,
        "the fixtures produced only {applied} single-line patches"
    );
}

#[test]
fn a_new_untracked_file_can_be_staged_line_by_line() {
    let repo = TestRepo::script(
        "
        write base base
        commit base
        write new.txt one\\ntwo\\nthree
        ",
    );
    let engine = open(&repo);
    let file = file_diff(
        &engine,
        DiffTarget::Untracked {
            path: BString::from("new.txt"),
        },
    )
    .unwrap();
    let mut first = LineSelection::new();
    first.insert(LineId { hunk: 0, line: 0 });
    let patch = selection_patch(&file, &first, PatchMode::Stage).unwrap();
    engine.apply_patch(&patch, PatchTarget::Index).unwrap();
    assert_eq!(repo.git(&["show", ":new.txt"]), "one\n");
    assert_eq!(repo.read("new.txt"), b"one\ntwo\nthree\n");
}

#[test]
fn a_patch_that_no_longer_applies_fails_without_changing_anything() {
    let repo = TestRepo::script(
        "
        write f one\\ntwo
        commit base
        write f one\\n2
        ",
    );
    let engine = open(&repo);
    let file = file_diff(&engine, DiffTarget::Unstaged).unwrap();
    let patch = selection_patch(&file, &LineSelection::all(&file), PatchMode::Stage).unwrap();
    repo.git(&["add", "f"]);
    assert!(engine.apply_patch(&patch, PatchTarget::Index).is_err());
    assert_eq!(repo.git(&["show", ":f"]), "one\n2\n");
}

#[test]
fn ignoring_appends_a_line_and_repairs_a_missing_final_newline() {
    let repo = TestRepo::script(
        "
        printf .gitignore target/
        commit base
        write build.log noise
        ",
    );
    let engine = open(&repo);
    engine.ignore(b"*.log".into()).unwrap();
    assert_eq!(repo.read(".gitignore"), b"target/\n*.log\n");
    assert_eq!(repo.git(&["status", "--porcelain"]), " M .gitignore\n");

    let fresh = TestRepo::script("write a a\ncommit base");
    open(&fresh).ignore(b"build/".into()).unwrap();
    assert_eq!(fresh.read(".gitignore"), b"build/\n");
}

/// "Ignore only for me" writes the repository's own `info/exclude` (created when missing),
/// never `.gitignore`; from a linked worktree it writes the one every worktree shares.
#[test]
fn excluding_locally_ignores_without_touching_the_gitignore() {
    let repo = TestRepo::script(
        "
        printf .gitignore target/
        commit base
        write build.log noise
        write notes.txt mine
        ",
    );
    let exclude = repo.path().join(".git/info/exclude");
    let _ = std::fs::remove_file(&exclude);
    std::fs::write(&exclude, "# local").unwrap();
    open(&repo).exclude_locally(b"/notes.txt".into()).unwrap();
    assert_eq!(std::fs::read(&exclude).unwrap(), b"# local\n/notes.txt\n");
    assert_eq!(repo.read(".gitignore"), b"target/", "untouched");
    assert_eq!(repo.git(&["status", "--porcelain"]), "?? build.log\n");

    let linked = repo.path().with_extension("linked");
    repo.git(&[
        "worktree",
        "add",
        "-q",
        &linked.to_string_lossy(),
        "-b",
        "side",
    ]);
    std::fs::write(linked.join("scratch.txt"), "x").unwrap();
    let engine = Repository::discover_with(
        &linked,
        lycoris_git::RepositoryOptions {
            env: crate::support::env(&repo),
            ..lycoris_git::RepositoryOptions::default()
        },
    )
    .unwrap();
    engine.exclude_locally(b"/scratch.txt".into()).unwrap();
    assert_eq!(
        std::fs::read(&exclude).unwrap(),
        b"# local\n/notes.txt\n/scratch.txt\n",
        "the shared exclude file"
    );
    std::fs::remove_dir_all(&linked).unwrap();
}

/// Before the first commit, a file edited after staging can be unstaged too.
#[test]
fn an_edited_file_is_unstaged_before_the_first_commit() {
    let repo = TestRepo::new();
    repo.write("a.txt", "staged\n");
    repo.git(&["add", "a.txt"]);
    repo.write("a.txt", "edited\n");
    open(&repo).unstage(&[BString::from("a.txt")]).unwrap();
    assert_eq!(repo.git(&["status", "--porcelain"]), "?? a.txt\n");
    assert_eq!(repo.read("a.txt"), b"edited\n");
}
