//! Regression tests for discarding at the edges (a file replaced by a folder, ignored files),
//! diffs of files named like globs, pathspec magic or `-`, and undo records in the middle
//! of a merge. They failed before the fixes and now pin them.

use std::sync::mpsc;
use std::time::Duration;

use bstr::BString;
use lycoris_git::{CaptureScope, DiffRequest, DiffTarget, Discard, Interrupt, OpKind};
use lycoris_testkit::TestRepo;

use crate::support::open;

/// Replaces the committed file `a.txt` with a directory `a.txt/` holding `x.txt` (untracked)
/// and `secret.env` (ignored by the committed `.gitignore`).
fn file_replaced_by_directory() -> TestRepo {
    let repo = TestRepo::script("write a.txt one\nwrite .gitignore *.env\ncommit first");
    std::fs::remove_file(repo.path().join("a.txt")).unwrap();
    std::fs::create_dir(repo.path().join("a.txt")).unwrap();
    std::fs::write(repo.path().join("a.txt/x.txt"), "keep\n").unwrap();
    std::fs::write(repo.path().join("a.txt/secret.env"), "token\n").unwrap();
    repo
}

#[test]
fn discarding_a_file_replaced_by_a_directory_keeps_or_records_the_files_inside() {
    let repo = file_replaced_by_directory();
    let engine = open(&repo);
    // The Changes list shows ` D a.txt`; discarding that row discards the path `a.txt`.
    let what = Discard::Paths(vec![BString::from("a.txt")]);
    let mut record = engine
        .capture(OpKind::Discard, &CaptureScope::discard(&what))
        .unwrap();
    // Today the discard fails half-way (ENOTDIR on a.txt/x.txt) after `git restore` already
    // replaced the directory; whatever it did must be undoable.
    let discarded = engine.discard(&what);
    engine
        .finish_capture(&mut record)
        .expect("the discard's record can be finished; otherwise Undo is unavailable");
    let inside = repo.path().join("a.txt/x.txt");
    if !inside.exists() {
        eprintln!("the discard returned {discarded:?} and removed a.txt/x.txt");
        let plan = engine
            .plan_undo(&record)
            .expect("the discard can be undone");
        engine.run_undo(&plan).expect("the undo runs");
    }
    assert_eq!(
        std::fs::read(&inside).ok().as_deref(),
        Some(&b"keep\n"[..]),
        "a.txt/x.txt survived the discard or came back with Undo"
    );
}

#[test]
fn discarding_a_file_replaced_by_a_directory_never_deletes_ignored_files() {
    let repo = file_replaced_by_directory();
    let engine = open(&repo);
    let what = Discard::Paths(vec![BString::from("a.txt")]);
    let _record = engine
        .capture(OpKind::Discard, &CaptureScope::discard(&what))
        .unwrap();
    // Refusing is fine; deleting the ignored file is not.
    let _ = engine.discard(&what);
    assert_eq!(
        std::fs::read(repo.path().join("a.txt/secret.env"))
            .ok()
            .as_deref(),
        Some(&b"token\n"[..]),
        "an ignored file is never captured, so it must never be deleted"
    );
}

#[test]
fn undoing_discard_all_brings_back_a_directory_that_replaced_a_file() {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    std::fs::remove_file(repo.path().join("a.txt")).unwrap();
    std::fs::create_dir(repo.path().join("a.txt")).unwrap();
    std::fs::write(repo.path().join("a.txt/x.txt"), "keep\n").unwrap();
    let engine = open(&repo);
    let mut record = engine
        .capture(OpKind::Discard, &CaptureScope::discard(&Discard::All))
        .unwrap();
    let discarded = engine.discard(&Discard::All);
    engine
        .finish_capture(&mut record)
        .expect("the discard's record can be finished; otherwise Undo is unavailable");
    if discarded.is_err() {
        // Refusing is acceptable only when nothing was lost.
        assert_eq!(
            std::fs::read(repo.path().join("a.txt/x.txt"))
                .ok()
                .as_deref(),
            Some(&b"keep\n"[..]),
            "a failed discard ({discarded:?}) left a.txt/x.txt alone"
        );
        return;
    }
    assert_eq!(
        repo.read("a.txt"),
        b"one\n",
        "the discard restored the file"
    );

    let plan = engine
        .plan_undo(&record)
        .expect("the discard can be undone");
    let undone = engine.run_undo(&plan);
    assert!(undone.is_ok(), "the undo runs: {undone:?}");
    assert_eq!(repo.read("a.txt/x.txt"), b"keep\n");
}

#[test]
fn discard_all_and_its_undo_work_over_a_file_that_replaced_a_directory() {
    // `dir.txt/inner.txt` is committed; in the working tree it became the file `dir.txt`.
    let repo = TestRepo::script("write dir.txt/inner.txt inner\ncommit first");
    std::fs::remove_dir_all(repo.path().join("dir.txt")).unwrap();
    std::fs::write(repo.path().join("dir.txt"), "a file now\n").unwrap();
    let engine = open(&repo);
    let mut record = engine
        .capture(OpKind::Discard, &CaptureScope::discard(&Discard::All))
        .unwrap();
    engine.discard(&Discard::All).unwrap();
    engine.finish_capture(&mut record).unwrap();
    assert_eq!(repo.read("dir.txt/inner.txt"), b"inner\n");

    let plan = engine
        .plan_undo(&record)
        .expect("the discard can be undone");
    let undone = engine.run_undo(&plan);
    assert!(undone.is_ok(), "the undo runs: {undone:?}");
    assert_eq!(repo.read("dir.txt"), b"a file now\n");
}

/// The unstaged diff of exactly `path`, as the diff pane asks for it.
fn unstaged_diff_of(repo: &TestRepo, path: &str) -> Result<lycoris_diff::Diff, String> {
    open(repo)
        .diff(
            &DiffRequest::new(DiffTarget::Unstaged).paths([path]),
            &Interrupt::new(),
        )
        .map_err(|error| error.to_string())
}

#[test]
fn the_diff_of_a_file_named_like_a_glob_is_that_file_only() {
    let repo = TestRepo::script("write a.txt one\nwrite star.txt one\ncommit first");
    std::fs::write(repo.path().join("*.txt"), "one\n").unwrap();
    repo.git(&["add", "--", ":(literal)*.txt"]);
    repo.git(&["commit", "-q", "-m", "star"]);
    for name in ["a.txt", "star.txt", "*.txt"] {
        std::fs::write(repo.path().join(name), "two\n").unwrap();
    }
    let diff = unstaged_diff_of(&repo, "*.txt").unwrap();
    let names: Vec<String> = diff
        .files
        .iter()
        .filter_map(|file| file.new_path.as_ref().map(ToString::to_string))
        .collect();
    assert_eq!(names, ["*.txt"]);
}

#[test]
fn the_diff_of_a_file_named_with_pathspec_magic_loads() {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    std::fs::write(repo.path().join(":(foo)bar"), "one\n").unwrap();
    repo.git(&["add", "--", ":(literal):(foo)bar"]);
    repo.git(&["commit", "-q", "-m", "magic"]);
    std::fs::write(repo.path().join(":(foo)bar"), "two\n").unwrap();
    let diff = unstaged_diff_of(&repo, ":(foo)bar");
    assert!(diff.is_ok(), "{diff:?}");
    assert_eq!(diff.unwrap().files.len(), 1);
}

#[test]
fn the_diff_of_an_untracked_file_named_dash_shows_its_content() {
    // Claimed a hang on stdin: REJECTED, this passes today.
    let repo = TestRepo::script("write a.txt one\ncommit first");
    std::fs::write(repo.path().join("-"), "dash\n").unwrap();
    let engine = open(&repo);
    // A guard against a hang: the runner gives git a null stdin, so it never waits on it.
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let diff = engine.diff(
            &DiffRequest::new(DiffTarget::Untracked { path: "-".into() }),
            &Interrupt::new(),
        );
        sender.send(diff.map(|diff| diff.files.len())).ok();
    });
    let files = receiver
        .recv_timeout(Duration::from_secs(30))
        .expect("the diff of `-` returns instead of waiting on stdin")
        .unwrap();
    assert_eq!(files, 1, "the new file `-` shows as added");
}

/// 1.2: the refusal names what would be lost and touches nothing, so the record finishes
/// with every path as it was.
#[test]
fn a_folder_holding_an_ignored_file_is_refused_untouched() {
    let repo = file_replaced_by_directory();
    let engine = open(&repo);
    let what = Discard::Paths(vec![BString::from("a.txt")]);
    let error = engine.discard(&what).unwrap_err();
    let lycoris_git::GitError::Refused { reason } = &error else {
        panic!("{error:?}");
    };
    // One sentence for a person, with no run of spaces in it.
    assert_eq!(
        reason,
        "Can't discard the changes to a.txt: a folder took its place, and a.txt/secret.env in \
         it would be lost. Move the folder away first."
    );
    assert_eq!(repo.read("a.txt/x.txt"), b"keep\n");
    assert_eq!(repo.read("a.txt/secret.env"), b"token\n");
}

/// 1.2: a folder whose files are all discarded (and so recorded) gives way to the file, and
/// Undo brings the folder back.
#[test]
fn a_folder_of_discarded_files_gives_way_and_comes_back_with_undo() {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    std::fs::remove_file(repo.path().join("a.txt")).unwrap();
    std::fs::create_dir_all(repo.path().join("a.txt/deep")).unwrap();
    std::fs::write(repo.path().join("a.txt/deep/x.txt"), "keep\n").unwrap();
    let engine = open(&repo);
    let what = Discard::Paths(vec![BString::from("a.txt")]);
    let mut record = engine
        .capture(OpKind::Discard, &CaptureScope::discard(&what))
        .unwrap();
    engine.discard(&what).unwrap();
    engine.finish_capture(&mut record).unwrap();
    assert_eq!(repo.read("a.txt"), b"one\n");
    let plan = engine
        .plan_undo(&record)
        .expect("the discard can be undone");
    engine.run_undo(&plan).unwrap();
    assert_eq!(repo.read("a.txt/deep/x.txt"), b"keep\n");
}

/// Discarding only what is not staged brings the staged file back in the folder's place, and
/// is refused in the same way.
#[test]
fn a_folder_in_a_staged_files_place_gives_way_when_only_unstaged_changes_go() {
    let repo = TestRepo::script("write a.txt one\ncommit first\nwrite a.txt two\nadd a.txt");
    std::fs::remove_file(repo.path().join("a.txt")).unwrap();
    std::fs::create_dir_all(repo.path().join("a.txt/deep")).unwrap();
    std::fs::write(repo.path().join("a.txt/deep/x.txt"), "keep\n").unwrap();
    std::fs::write(repo.path().join("a.txt/secret.env"), "token\n").unwrap();
    let engine = open(&repo);
    let only_one = Discard::Unstaged(vec!["a.txt/deep/x.txt".into(), "a.txt".into()]);
    let what = Discard::Unstaged(vec![
        "a.txt/deep/x.txt".into(),
        "a.txt".into(),
        "a.txt/secret.env".into(),
    ]);

    std::fs::write(repo.path().join(".git/info/exclude"), "*.env\n").unwrap();
    let error = engine.discard(&only_one).unwrap_err();
    assert!(error.to_string().contains("a.txt/secret.env"), "{error}");
    assert_eq!(repo.read("a.txt/deep/x.txt"), b"keep\n");

    std::fs::write(repo.path().join(".git/info/exclude"), "").unwrap();
    let index = repo.git(&["ls-files", "--stage"]);
    let scope = CaptureScope::discard(&what);
    let mut record = engine.capture(OpKind::Discard, &scope).unwrap();
    engine.discard(&what).unwrap();
    engine.finish_capture(&mut record).unwrap();
    assert_eq!(repo.read("a.txt"), b"two\n");
    assert_eq!(repo.git(&["ls-files", "--stage"]), index);
    engine
        .run_undo(&engine.plan_undo(&record).unwrap())
        .unwrap();
    assert_eq!(repo.read("a.txt/deep/x.txt"), b"keep\n");
    assert_eq!(repo.read("a.txt/secret.env"), b"token\n");
    assert_eq!(repo.git(&["ls-files", "--stage"]), index);
}

/// A file added with `add -N` holds nothing staged to bring back: with a folder in its place
/// it goes like any other new file, and undo brings the folder back.
#[test]
fn a_folder_in_the_place_of_a_file_only_marked_to_be_added_leaves_nothing_behind() {
    let repo = TestRepo::script("write b.txt one\ncommit first\nwrite a new");
    repo.git(&["add", "-N", "a"]);
    std::fs::remove_file(repo.path().join("a")).unwrap();
    std::fs::create_dir(repo.path().join("a")).unwrap();
    std::fs::write(repo.path().join("a/child"), "keep\n").unwrap();
    let engine = open(&repo);
    let what = Discard::Unstaged(vec!["a".into(), "a/child".into()]);
    let mut record = engine
        .capture(OpKind::Discard, &CaptureScope::discard(&what))
        .unwrap();
    engine.discard(&what).unwrap();
    engine.finish_capture(&mut record).unwrap();
    assert!(!repo.path().join("a").exists());
    assert_eq!(repo.git(&["status", "--porcelain"]), "");
    engine
        .run_undo(&engine.plan_undo(&record).unwrap())
        .unwrap();
    assert_eq!(repo.read("a/child"), b"keep\n");
}

/// The same without anything in its place: no empty file is written.
#[test]
fn a_deleted_file_only_marked_to_be_added_leaves_nothing_behind() {
    let repo = TestRepo::script("write b.txt one\ncommit first\nwrite a new");
    repo.git(&["add", "-N", "a"]);
    std::fs::remove_file(repo.path().join("a")).unwrap();
    open(&repo)
        .discard(&Discard::Unstaged(vec!["a".into()]))
        .unwrap();
    assert!(!repo.path().join("a").exists());
    assert_eq!(repo.git(&["status", "--porcelain"]), "");
}

/// A link in the place of a folder of new files: the files behind the link are others, of the
/// folder it leads to, here outside the repository. A discard never deletes them, and undo
/// brings a discarded link back.
#[test]
fn files_behind_a_link_in_the_place_of_a_folder_are_never_deleted() {
    for (marked, discard) in [
        (false, Discard::All),
        (false, Discard::Paths(vec!["d/x".into()])),
        (true, Discard::All),
        (
            true,
            Discard::Unstaged(vec!["d/x".into(), "c".into(), "c/y".into()]),
        ),
    ] {
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("x"), "theirs\n").unwrap();
        let repo = TestRepo::script("write b.txt one\nwrite c one\ncommit first\nwrite d/x new");
        repo.git(if marked {
            &["add", "-N", "d/x"]
        } else {
            &["add", "d/x"]
        });
        std::fs::remove_dir_all(repo.path().join("d")).unwrap();
        std::os::unix::fs::symlink(outside.path(), repo.path().join("d")).unwrap();
        std::fs::remove_file(repo.path().join("c")).unwrap();
        std::fs::create_dir(repo.path().join("c")).unwrap();
        std::fs::write(repo.path().join("c/y"), "new\n").unwrap();
        let theirs = || std::fs::read(outside.path().join("x")).ok();
        let engine = open(&repo);
        let mut record = engine
            .capture(OpKind::Discard, &CaptureScope::discard(&discard))
            .unwrap();
        engine.discard(&discard).unwrap();
        assert_eq!(theirs().as_deref(), Some(&b"theirs\n"[..]), "{discard:?}");
        engine.finish_capture(&mut record).unwrap();
        // A link that was not discarded is in the way of the folder, and undo says so.
        let undone = engine
            .plan_undo(&record)
            .is_ok_and(|plan| engine.run_undo(&plan).is_ok());
        assert_eq!(undone, discard == Discard::All, "{discard:?}");
        assert_eq!(theirs().as_deref(), Some(&b"theirs\n"[..]), "{discard:?}");
        let link = std::fs::symlink_metadata(repo.path().join("d")).unwrap();
        assert!(link.is_symlink(), "{discard:?}");
    }
}

/// Undo takes the link away before it looks for an empty folder in the place of the file, or
/// it would remove one behind the link.
#[test]
fn undo_leaves_an_empty_folder_behind_a_link_alone() {
    let outside = tempfile::tempdir().unwrap();
    std::fs::create_dir(outside.path().join("x")).unwrap();
    let repo = TestRepo::script("write b.txt one\ncommit first");
    let place = repo.path().join("d");
    std::os::unix::fs::symlink(outside.path(), &place).unwrap();
    repo.git(&["add", "d"]);
    repo.git(&["commit", "-qm", "a link"]);
    std::fs::remove_file(&place).unwrap();
    repo.write("d/x", "mine\n");
    let engine = open(&repo);
    let mut record = engine
        .capture(OpKind::Discard, &CaptureScope::discard(&Discard::All))
        .unwrap();
    engine.discard(&Discard::All).unwrap();
    engine.finish_capture(&mut record).unwrap();
    assert!(std::fs::symlink_metadata(&place).unwrap().is_symlink());
    engine
        .run_undo(&engine.plan_undo(&record).unwrap())
        .unwrap();
    assert_eq!(repo.read("d/x"), b"mine\n");
    assert!(outside.path().join("x").is_dir());
}

/// A new file or link where the folder of a deleted file was is recorded and gives way, or
/// the discard is refused; it is never deleted unseen. The link leads to a folder with a file
/// where the lost file's folder was, which is not in the way.
#[test]
fn a_file_in_the_place_of_a_folder_is_not_lost() {
    for link in [false, true] {
        let repo = TestRepo::script(
            "write d/e/f.txt one\nwrite b.txt one\nwrite other/e one\ncommit first",
        );
        let place = repo.path().join("d");
        std::fs::remove_dir_all(&place).unwrap();
        if link {
            std::os::unix::fs::symlink("other", &place).unwrap();
        } else {
            std::fs::write(&place, "mine\n").unwrap();
        }
        std::fs::write(repo.path().join("b.txt"), "edited\n").unwrap();
        let there = || {
            let found = std::fs::symlink_metadata(&place).unwrap();
            assert_eq!((found.is_symlink(), found.is_file()), (link, !link));
        };
        let engine = open(&repo);
        for discard in [Discard::Paths, Discard::Unstaged] {
            let only_deleted = discard(vec!["b.txt".into(), "d/e/f.txt".into()]);
            let error = engine.discard(&only_deleted).unwrap_err();
            assert!(error.to_string().contains("Move d away first"), "{error}");
            there();
            assert_eq!(repo.read("b.txt"), b"edited\n");

            let both = discard(vec!["d".into(), "d/e/f.txt".into()]);
            let scope = CaptureScope::discard(&both);
            let mut record = engine.capture(OpKind::Discard, &scope).unwrap();
            engine.discard(&both).unwrap();
            engine.finish_capture(&mut record).unwrap();
            assert_eq!(repo.read("d/e/f.txt"), b"one\n");
            assert_eq!(repo.read("other/e"), b"one\n");
            engine
                .run_undo(&engine.plan_undo(&record).unwrap())
                .unwrap();
            there();
        }
    }
}

/// A merge stopped on `f.txt`, hand-edited by the user.
fn merge_stopped_on_a_hand_edit() -> TestRepo {
    let repo = TestRepo::script(
        "write f.txt base\ncommit base\nbranch topic\nswitch topic\nwrite f.txt theirs\n\
         commit theirs\nswitch main\nwrite f.txt ours\ncommit ours",
    );
    let merge = repo.git_output(&["merge", "-q", "topic"]);
    assert!(!merge.status.success(), "the merge stops on f.txt");
    repo.write("f.txt", "my careful resolution\n");
    repo
}

/// 1.1 (engine): "Use ours" over a hand-resolved file mid-merge is recorded as a paths-only
/// change, and its undo runs while the merge is still in progress: the hand edit and the
/// file's conflict stages come back, and the merge stays as it was.
#[test]
fn a_paths_only_record_is_undone_mid_merge() {
    let repo = merge_stopped_on_a_hand_edit();
    let engine = open(&repo);
    let scope =
        CaptureScope::new().with_paths(lycoris_git::PathScope::Paths(vec![BString::from("f.txt")]));
    let mut record = engine.capture(OpKind::Discard, &scope).unwrap();
    repo.git(&["checkout", "--ours", "--", "f.txt"]);
    repo.git(&["add", "--", "f.txt"]);
    engine.finish_capture(&mut record).unwrap();
    assert_eq!(repo.read("f.txt"), b"ours\n");

    let plan = engine
        .plan_undo(&record)
        .expect("a paths-only record is undone mid-merge");
    engine.run_undo(&plan).unwrap();
    assert_eq!(repo.read("f.txt"), b"my careful resolution\n");
    let stages = repo.git(&["ls-files", "--stage", "--", "f.txt"]);
    let stages: Vec<&str> = stages
        .lines()
        .filter_map(|line| line.split('\t').next()?.rsplit(' ').next())
        .collect();
    assert_eq!(stages, ["1", "2", "3"], "f.txt is conflicted again");
    assert!(
        repo.path().join(".git/MERGE_HEAD").exists(),
        "the merge goes on"
    );
}

/// 1.1 (engine): anything beyond paths still waits for the operation to end.
#[test]
fn a_record_that_moved_head_is_still_refused_mid_merge() {
    let repo = merge_stopped_on_a_hand_edit();
    let engine = open(&repo);
    let mut record = engine
        .capture(OpKind::Commit, &CaptureScope::new())
        .unwrap();
    // HEAD moves (as a commit would) while the merge is in progress.
    repo.git(&["update-ref", "HEAD", "HEAD~1"]);
    engine.finish_capture(&mut record).unwrap();
    assert!(matches!(
        engine.plan_undo(&record),
        Err(lycoris_git::UndoBlocked::OperationInProgress)
    ));
}
