//! Patches checked by git itself: diffs come from `git diff`, and the generated patches are
//! applied by `git apply` to plain files and to real indexes. Together with the strict
//! applier in `main.rs` this gives two independent oracles that must agree.

use bstr::BString;
use lycoris_diff::{
    FileDiff, FileStatus, LineId, LineSelection, PatchMode, parse, selection_patch,
};
use lycoris_testkit::{TestRepo, apply_check, apply_to, diff_no_index};
use proptest::prelude::*;

use crate::support::{apply, pick, show, text};

fn only_file(diff: &[u8]) -> FileDiff {
    let mut files = parse(diff).files;
    assert_eq!(files.len(), 1, "expected one file in {:?}", show(diff));
    files.remove(0)
}

/// The file's diff as `git diff --default-prefix <args> -- <path>` prints it.
fn git_diff(repo: &TestRepo, args: &[&str], path: &str) -> FileDiff {
    let mut full = vec!["diff", "--default-prefix"];
    full.extend_from_slice(args);
    full.extend(["--", path]);
    only_file(&repo.git_output(&full).stdout)
}

fn index_content(repo: &TestRepo, path: &str) -> BString {
    repo.git_output(&["show", &format!(":{path}")])
        .stdout
        .into()
}

fn ids(pairs: &[(usize, usize)]) -> LineSelection {
    pairs
        .iter()
        .map(|&(hunk, line)| LineId { hunk, line })
        .collect()
}

/// Applies `patch` to the index (`git apply --cached`), checking it first like the app does.
fn apply_cached(repo: &TestRepo, patch: &[u8], reverse: bool) {
    if !reverse && let Err(error) = apply_check(repo.path(), patch, true) {
        panic!(
            "git apply --cached --check refused:\n{error}\n{}",
            show(patch)
        );
    }
    let mut args = vec!["apply", "--cached"];
    if reverse {
        args.push("-R");
    }
    args.push("-");
    repo.git_with_stdin(&args, patch);
}

fn two_texts() -> impl Strategy<Value = (Vec<u8>, Vec<u8>, Vec<bool>)> {
    (text(), text(), prop::collection::vec(any::<bool>(), 0..40))
        .prop_filter("texts differ", |(old, new, _)| old != new)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// For random texts, the full-selection patch built from `git diff --no-index` applies to
    /// the old text with `git apply` and yields the new one, and a selection followed by its
    /// complement gets there too.
    #[test]
    fn no_index_round_trip((old, new, mask) in two_texts()) {
        let file = only_file(&diff_no_index(&old, &new));
        let git_apply = |text: &[u8], patch: Option<Vec<u8>>| -> BString {
            match patch {
                Some(patch) => apply_to(text, &patch)
                    .unwrap_or_else(|error| panic!("git apply refused:\n{error}\n{}", show(&patch)))
                    .into(),
                None => text.into(),
            }
        };

        let all = selection_patch(&file, &LineSelection::all(&file), PatchMode::Stage);
        prop_assert_eq!(git_apply(&old, all), BString::from(new.as_slice()));

        let staged = pick(&file, &mask).with_eof_partners(&file, PatchMode::Stage);
        let middle = git_apply(&old, selection_patch(&file, &staged, PatchMode::Stage));
        let rest = selection_patch(&file, &staged.complement(&file), PatchMode::Unstage);
        prop_assert_eq!(git_apply(&middle, rest), BString::from(new.as_slice()));
    }

    /// Stage a selection into a real index, unstage everything staged, then discard a
    /// selection from the worktree; after each step the index or worktree holds exactly what
    /// the strict oracle predicts.
    #[test]
    fn stage_unstage_and_discard_in_a_real_repository((old, new, mask) in two_texts()) {
        let repo = TestRepo::new();
        repo.write("f", &old);
        repo.run("commit base");
        repo.write("f", &new);

        let worktree_diff = git_diff(&repo, &[], "f");
        let selection = pick(&worktree_diff, &mask);
        if let Some(patch) = selection_patch(&worktree_diff, &selection, PatchMode::Stage) {
            apply_cached(&repo, &patch, false);
            let expected = apply(&old, &patch, false).unwrap();
            prop_assert_eq!(index_content(&repo, "f"), BString::from(expected));

            let staged_diff = git_diff(&repo, &["--cached"], "f");
            let unstage = selection_patch(&staged_diff, &LineSelection::all(&staged_diff), PatchMode::Unstage)
                .expect("something is staged");
            apply_cached(&repo, &unstage, true);
            prop_assert_eq!(index_content(&repo, "f"), BString::from(old.as_slice()));
        }

        let worktree_diff = git_diff(&repo, &[], "f");
        if let Some(patch) = selection_patch(&worktree_diff, &pick(&worktree_diff, &mask), PatchMode::Discard) {
            repo.git_with_stdin(&["apply", "-R", "-"], &patch);
            let expected = apply(&new, &patch, true).unwrap();
            prop_assert_eq!(BString::from(repo.read("f")), BString::from(expected));
        }
    }
}

#[test]
fn partial_staging_of_an_intent_to_add_file() {
    let repo = TestRepo::script(
        "write base x\ncommit base\nwrite n one\nappend n two\nappend n three\ngit add -N n",
    );
    let file = git_diff(&repo, &[], "n");
    assert_eq!(file.status, FileStatus::Added);
    let patch = selection_patch(&file, &ids(&[(0, 0), (0, 2)]), PatchMode::Stage).expect("patch");
    apply_cached(&repo, &patch, false);
    assert_eq!(index_content(&repo, "n"), "one\nthree\n");
}

#[test]
fn partial_staging_of_a_deletion_keeps_the_rest() {
    let repo = TestRepo::script("write d one\nappend d two\ncommit base\nrm d");
    let file = git_diff(&repo, &[], "d");
    assert_eq!(file.status, FileStatus::Deleted);
    let patch = selection_patch(&file, &ids(&[(0, 1)]), PatchMode::Stage).expect("patch");
    apply_cached(&repo, &patch, false);
    assert_eq!(index_content(&repo, "d"), "one\n");
}

#[test]
fn partial_unstaging_of_a_staged_new_file() {
    let repo = TestRepo::script(
        "write base x\ncommit base\nwrite n one\nappend n two\nappend n three\nadd n",
    );
    let file = git_diff(&repo, &["--cached"], "n");
    assert_eq!(file.status, FileStatus::Added);
    let patch = selection_patch(&file, &ids(&[(0, 1)]), PatchMode::Unstage).expect("patch");
    apply_cached(&repo, &patch, true);
    assert_eq!(index_content(&repo, "n"), "one\nthree\n");
}

#[test]
fn unstaging_every_line_of_a_new_file_untracks_it() {
    let repo = TestRepo::script("write base x\ncommit base\nwrite n one\nappend n two\nadd n");
    let file = git_diff(&repo, &["--cached"], "n");
    let patch =
        selection_patch(&file, &LineSelection::all(&file), PatchMode::Unstage).expect("patch");
    apply_cached(&repo, &patch, true);
    assert_eq!(repo.git(&["ls-files", "--", "n"]), "");
}

#[test]
fn partial_unstaging_of_a_staged_rename_keeps_the_rename() {
    let repo = TestRepo::script(
        "write old.txt 1\\n2\\n3\\n4\\n5\\n6\\n7\\n8\\n9
         commit base
         git mv old.txt new.txt
         write new.txt 1\\n2\\n3\\n4\\nfive\\n6\\n7\\n8\\n9
         add new.txt",
    );
    let file = only_file(
        &repo
            .git_output(&["diff", "--default-prefix", "--cached", "-M"])
            .stdout,
    );
    assert_eq!(file.status, FileStatus::Renamed);
    let patch =
        selection_patch(&file, &LineSelection::all(&file), PatchMode::Unstage).expect("patch");
    apply_cached(&repo, &patch, true);
    assert_eq!(
        repo.git(&["diff", "--cached", "-M", "--name-status"]),
        "R100\told.txt\tnew.txt\n"
    );
}

#[test]
fn discarding_lines_after_an_unterminated_line() {
    // a, b⏎̸ → a, b, c: discarding `+c` alone keeps the newline fix and drops `c`.
    let repo = TestRepo::script("printf f a\\nb\ncommit base\nprintf f a\\nb\\nc\\n");
    let file = git_diff(&repo, &[], "f");
    let added_c = file.hunks()[0]
        .lines
        .iter()
        .position(|line| line.text == "c")
        .expect("+c");
    let patch = selection_patch(&file, &ids(&[(0, added_c)]), PatchMode::Discard).expect("patch");
    repo.git_with_stdin(&["apply", "-R", "-"], &patch);
    assert_eq!(BString::from(repo.read("f")), "a\nb\n");
}
