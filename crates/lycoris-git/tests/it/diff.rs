//! `Repository::diff`: git's diff, parsed, for every target.

use lycoris_diff::{Content, FileStatus, LineKind};
use lycoris_git::{DiffRequest, DiffTarget, Interrupt, Oid, Whitespace};
use lycoris_testkit::{TestRepo, apply_check, diff_no_index};

use crate::sequencer::{DIVERGED, fixture, unmerged};
use crate::support::open;

fn diff(repo: &TestRepo, request: &DiffRequest) -> lycoris_diff::Diff {
    open(repo).diff(request, &Interrupt::new()).unwrap()
}

fn paths(diff: &lycoris_diff::Diff) -> Vec<(FileStatus, String)> {
    diff.files
        .iter()
        .map(|file| {
            let path = file.new_path.as_ref().or(file.old_path.as_ref()).unwrap();
            (file.status, path.to_string())
        })
        .collect()
}

const CHANGES: &str = "
    write a.txt one\\ntwo\\nthree
    write b.txt keep
    write rename-me.txt content long enough to be detected as a rename by git
    commit base
    write a.txt one\\n2\\nthree
    add a.txt
    write a.txt one\\n2\\nthree\\nfour
    write b.txt changed
    git mv rename-me.txt renamed.txt
    write new.txt brand new
";

#[test]
fn unstaged_and_staged_diffs_split_at_the_index() {
    let repo = TestRepo::script(CHANGES);
    let unstaged = diff(&repo, &DiffRequest::new(DiffTarget::Unstaged));
    assert_eq!(
        paths(&unstaged),
        [
            (FileStatus::Modified, "a.txt".to_owned()),
            (FileStatus::Modified, "b.txt".to_owned())
        ]
    );
    let staged = diff(&repo, &DiffRequest::new(DiffTarget::Staged));
    assert_eq!(
        paths(&staged),
        [
            (FileStatus::Modified, "a.txt".to_owned()),
            (FileStatus::Renamed, "renamed.txt".to_owned())
        ]
    );
}

#[test]
fn the_raw_diff_applies_back_to_the_index() {
    let repo = TestRepo::script(CHANGES);
    let output = repo.git(&["diff", "--", "a.txt"]);
    // What the engine parsed is what git printed: the same text applies to the index.
    let parsed = diff(
        &repo,
        &DiffRequest::new(DiffTarget::Unstaged).paths(["a.txt"]),
    );
    assert_eq!(parsed.files.len(), 1);
    assert_eq!(apply_check(repo.path(), output.as_bytes(), true), Ok(()));
    let Content::Text(hunks) = &parsed.files[0].content else {
        panic!("text diff expected")
    };
    assert_eq!(hunks.len(), 1);
}

#[test]
fn untracked_files_show_as_added() {
    let repo = TestRepo::script(CHANGES);
    let added = diff(
        &repo,
        &DiffRequest::new(DiffTarget::Untracked {
            path: "new.txt".into(),
        }),
    );
    assert_eq!(paths(&added), [(FileStatus::Added, "new.txt".to_owned())]);
    assert_eq!(added.files[0].stats().added, 1);
}

#[test]
fn commit_diffs_use_the_first_parent_or_the_empty_tree() {
    let repo = TestRepo::script(
        "
        write a.txt one
        commit root
        write a.txt two
        write b.txt new
        commit second
        ",
    );
    let root: Oid = repo.rev_parse("HEAD~1").parse().unwrap();
    let second: Oid = repo.rev_parse("HEAD").parse().unwrap();
    assert_eq!(
        paths(&diff(&repo, &DiffRequest::new(DiffTarget::Commit(root)))),
        [(FileStatus::Added, "a.txt".to_owned())]
    );
    assert_eq!(
        paths(&diff(&repo, &DiffRequest::new(DiffTarget::Commit(second)))),
        [
            (FileStatus::Modified, "a.txt".to_owned()),
            (FileStatus::Added, "b.txt".to_owned())
        ]
    );
    let range = diff(
        &repo,
        &DiffRequest::new(DiffTarget::Range {
            from: second,
            to: root,
        }),
    );
    assert_eq!(
        paths(&range),
        [
            (FileStatus::Modified, "a.txt".to_owned()),
            (FileStatus::Deleted, "b.txt".to_owned())
        ]
    );
}

#[test]
fn a_merge_commit_diffs_against_its_first_parent() {
    let repo = TestRepo::script(
        "
        write a.txt base
        commit base
        switch -c side
        write side.txt side
        commit side
        switch main
        write main.txt main
        commit main
        git merge -q --no-edit side
        ",
    );
    let merge: Oid = repo.rev_parse("HEAD").parse().unwrap();
    assert_eq!(
        paths(&diff(&repo, &DiffRequest::new(DiffTarget::Commit(merge)))),
        [(FileStatus::Added, "side.txt".to_owned())]
    );
}

#[test]
fn context_whitespace_and_binary_options_reach_git() {
    let repo = TestRepo::script(
        "
        write a.txt 1\\n2\\n3\\n4\\n5\\n6\\n7\\n8\\n9
        printf image.bin \\x00\\x01\\x02
        commit base
        write a.txt 1\\n2\\n3\\n4\\nfive\\n6\\n7\\n8\\n9
        printf image.bin \\x00\\x01\\x03
        write spaces.txt x
        ",
    );
    let mut request = DiffRequest::new(DiffTarget::Unstaged).paths(["a.txt"]);
    request.context_lines = 1;
    let narrow = diff(&repo, &request);
    let Content::Text(hunks) = &narrow.files[0].content else {
        panic!("text diff expected")
    };
    assert_eq!(hunks[0].lines.len(), 4, "one line of context each side");

    let binary = diff(
        &repo,
        &DiffRequest::new(DiffTarget::Unstaged).paths(["image.bin"]),
    );
    assert!(matches!(binary.files[0].content, Content::Binary { .. }));

    repo.run("commit more\nwrite spaces.txt   x");
    let mut request = DiffRequest::new(DiffTarget::Unstaged);
    // Without the option the whitespace change is a real hunk, so the check below is not
    // satisfied by an empty diff.
    let plain = diff(&repo, &request);
    assert!(matches!(
        plain.files.as_slice(),
        [file] if matches!(&file.content, Content::Text(hunks) if !hunks.is_empty())
    ));
    request.whitespace = Whitespace::IgnoreAll;
    assert!(
        diff(&repo, &request)
            .files
            .iter()
            .all(|file| match &file.content {
                Content::Text(hunks) => hunks.is_empty(),
                _ => false,
            })
    );
}

#[test]
fn paths_with_spaces_and_unicode_survive() {
    let repo =
        TestRepo::script("write 'dir/ä file.txt' one\ncommit base\nwrite 'dir/ä file.txt' two");
    let parsed = diff(&repo, &DiffRequest::new(DiffTarget::Unstaged));
    assert_eq!(
        paths(&parsed),
        [(FileStatus::Modified, "dir/ä file.txt".to_owned())]
    );
}

#[test]
fn a_stash_untracked_diff_shows_the_third_parent_as_added_files() {
    let repo = TestRepo::script(
        "write a.txt one
         commit first
         write a.txt two
         write new/u.txt untracked
         write top.txt also untracked",
    );
    repo.git(&["stash", "push", "-q", "--include-untracked"]);
    let stash: Oid = repo.rev_parse("stash@{0}").parse().unwrap();
    let engine = open(&repo);

    let diff = engine
        .diff(
            &DiffRequest::new(DiffTarget::StashUntracked(stash)),
            &Interrupt::new(),
        )
        .unwrap();

    // git's own listing of the untracked commit.
    let expected = repo.git(&["show", "--format=", "--name-only", "stash@{0}^3"]);
    let expected: Vec<&str> = expected.lines().collect();
    let paths: Vec<String> = diff
        .files
        .iter()
        .map(|file| file.new_path.as_ref().unwrap().to_string())
        .collect();
    assert_eq!(paths, expected);
    assert_eq!(paths, ["new/u.txt", "top.txt"]);
    assert!(
        diff.files
            .iter()
            .all(|file| file.status == FileStatus::Added)
    );
}

#[test]
fn a_stash_without_untracked_files_has_no_untracked_diff() {
    let repo = TestRepo::script(
        "write a.txt one
         commit first
         write a.txt two",
    );
    repo.git(&["stash", "push", "-q"]);
    let stash: Oid = repo.rev_parse("stash@{0}").parse().unwrap();

    let result = open(&repo).diff(
        &DiffRequest::new(DiffTarget::StashUntracked(stash)),
        &Interrupt::new(),
    );

    assert!(
        matches!(result, Err(lycoris_git::GitError::NotFound { .. })),
        "{result:?}"
    );
}

/// The engine's diff of the conflicted `path`, checked against git itself: `git diff
/// --no-index` from the blob of index stage 2 ("ours") to the working-tree file must give
/// the same hunks.
fn conflict_matching_ours(repo: &TestRepo, path: &str) -> lycoris_diff::FileDiff {
    let mut engine = diff(
        repo,
        &DiffRequest::new(DiffTarget::Conflict { path: path.into() }),
    );
    assert_eq!(engine.files.len(), 1, "one entry, no notices: {engine:?}");
    let file = engine.files.remove(0);
    let ours = repo.git_output(&["show", &format!(":2:{path}")]).stdout;
    let oracle = lycoris_diff::parse(&diff_no_index(&ours, &repo.read(path)));
    assert_eq!(file.content, oracle.files[0].content);
    assert_eq!(
        file.new_path.as_ref().map(ToString::to_string),
        Some(path.to_owned())
    );
    file
}

/// Each line of a text diff as its kind and text.
fn lines(file: &lycoris_diff::FileDiff) -> Vec<(LineKind, String)> {
    file.hunks()
        .iter()
        .flat_map(|hunk| &hunk.lines)
        .map(|line| (line.kind, line.text.to_string()))
        .collect()
}

#[test]
fn a_merge_conflict_shows_the_markers_and_theirs_added_to_ours() {
    let repo = fixture(DIVERGED);
    repo.run("git! merge topic");

    let file = conflict_matching_ours(&repo, "f.txt");

    assert_eq!(
        lines(&file),
        [
            (LineKind::Added, "<<<<<<< HEAD".to_owned()),
            (LineKind::Context, "main".to_owned()),
            (LineKind::Added, "=======".to_owned()),
            (LineKind::Added, "topic".to_owned()),
            (LineKind::Added, ">>>>>>> topic".to_owned()),
        ]
    );
}

#[test]
fn during_a_rebase_the_conflict_diff_is_against_the_branch_rebased_onto() {
    let repo = fixture(DIVERGED);
    repo.run("switch topic\ngit! rebase main");

    let file = conflict_matching_ours(&repo, "f.txt");

    // git's "ours" is `main` here: its line is the context, the replayed commit's is added.
    let lines = lines(&file);
    assert!(
        lines.contains(&(LineKind::Context, "main".to_owned())),
        "{lines:?}"
    );
    assert!(
        lines.contains(&(LineKind::Added, "topic".to_owned())),
        "{lines:?}"
    );
}

#[test]
fn a_conflict_without_ours_or_unchanged_from_ours_has_no_entry() {
    let repo = fixture(
        "write gone.txt base
         write f.txt base
         commit base
         switch -c topic
         write gone.txt topic
         write f.txt topic
         commit topic
         switch main
         rm gone.txt
         write f.txt main
         commit main
         git! merge topic",
    );
    assert_eq!(unmerged(&repo), ["f.txt", "gone.txt"]);
    let conflict = |path: &str| {
        diff(
            &repo,
            &DiffRequest::new(DiffTarget::Conflict { path: path.into() }),
        )
    };

    // Deleted by us: ours has no file, so there is nothing to compare with.
    assert_eq!(conflict("gone.txt").files, []);
    // Edited back to ours exactly: no difference, and no notice line either.
    repo.write("f.txt", "main\n");
    assert_eq!(conflict("f.txt").files, []);
}

#[test]
fn a_binary_conflict_is_binary_content() {
    let repo = TestRepo::script("write keep.txt x\ncommit base");
    repo.write("image.bin", b"base\0");
    repo.run("commit add image\nswitch -c topic");
    repo.write("image.bin", b"topic\0");
    repo.run("commit topic image\nswitch main");
    repo.write("image.bin", b"main\0");
    repo.run("commit main image\ngit! merge topic");
    assert_eq!(unmerged(&repo), ["image.bin"]);
    // git keeps ours in the working tree, so `--ours` alone would show nothing.
    assert_eq!(repo.read("image.bin"), b"main\0");

    let diff = diff(
        &repo,
        &DiffRequest::new(DiffTarget::Conflict {
            path: "image.bin".into(),
        }),
    );

    assert_eq!(diff.files.len(), 1, "{diff:?}");
    assert_eq!(diff.files[0].new_path.as_ref().unwrap(), "image.bin");
    assert!(
        matches!(diff.files[0].content, Content::Binary { .. }),
        "{diff:?}"
    );
}

#[test]
fn unmerged_notices_never_become_entries() {
    let repo = fixture(DIVERGED);
    repo.run("git! merge topic\nwrite h.txt staged\nadd h.txt");
    // git prints `* Unmerged path f.txt` before the staged file's patch.
    assert!(
        repo.git(&["diff", "--cached"])
            .contains("* Unmerged path f.txt"),
        "the case this test is about"
    );

    let staged = diff(&repo, &DiffRequest::new(DiffTarget::Staged));

    // The merge staged `t.txt`; the notice adds nothing.
    assert_eq!(
        paths(&staged),
        [
            (FileStatus::Modified, "h.txt".to_owned()),
            (FileStatus::Added, "t.txt".to_owned())
        ]
    );
}
