//! A repository with a sparse index (`git sparse-checkout set --cone --sparse-index`): the
//! index holds a folder outside the chosen ones as one entry, not as its files.

use std::collections::BTreeSet;

use bstr::BString;
use lycoris_git::{
    CaptureScope, Change, DiffRequest, DiffTarget, Discard, FileSource, GitError, Interrupt,
    OpKind, OpRecord, PatchTarget, PathScope, Repository, RepositoryOptions, ResetMode, Resolution,
    Snapshot, StashOutcome, StashUse, StatusEntry, ToolCommand, UndoBlocked, WorktreeState,
};
use lycoris_testkit::{TestRepo, porcelain_status};
use proptest::prelude::*;

use crate::oplog::{round_trip, state};
use crate::status::assert_matches_git;
use crate::support::{env, open};

/// Two commits of `in/`, `out/` (with a folder in it) and files at the top, then only `in/`
/// chosen. The second commit changes a file in each.
fn sparse() -> TestRepo {
    let repo = sparse_with("--sparse-index");
    assert!(folded(&repo), "`out` is one entry of the index");
    repo
}

/// As [`sparse`], with the index `--sparse-index` or `--no-sparse-index` asks for.
fn sparse_with(index: &str) -> TestRepo {
    let repo = TestRepo::script(
        "
        write top.txt top
        write in/a.txt a
        write in/b.txt b
        write out/one.txt one
        write out/deep/two.txt two
        write out.txt sorts before the folder
        commit first
        write top.txt top 2
        write in/a.txt a 2
        write out/one.txt one 2
        write out/new.txt new
        commit second
        ",
    );
    repo.git(&["sparse-checkout", "set", "--cone", index, "in"]);
    assert!(!repo.path().join("out").exists());
    repo
}

/// Whether the index holds `out/` as one entry.
fn folded(repo: &TestRepo) -> bool {
    repo.git(&["ls-files", "--sparse", "--stage"])
        .lines()
        .any(|line| line.starts_with("040000 ") && line.ends_with("\tout/"))
}

fn paths(list: &[&str]) -> Vec<BString> {
    list.iter().map(|path| BString::from(*path)).collect()
}

/// Runs a stage action as the app does: with a picture of the index before and after.
fn staged(engine: &Repository, action: impl FnOnce(&Repository)) -> Option<OpRecord> {
    let capture = engine.capture_index().unwrap();
    action(engine);
    engine.finish_index_capture(capture).unwrap()
}

fn recorded(record: &OpRecord) -> Vec<String> {
    record
        .snapshots
        .iter()
        .filter_map(|snapshot| match snapshot {
            Snapshot::Path(path) => Some(path.path.to_string()),
            _ => None,
        })
        .collect()
}

fn undo(engine: &Repository, record: &OpRecord) {
    let plan = engine.plan_undo(record).unwrap();
    engine.run_undo(&plan).unwrap();
}

#[test]
fn the_status_is_gits() {
    the_status_is_gits_with("--sparse-index");
}

/// The files left out are entries of their own. One that is on disk all the same counts, and
/// so does a new one beside them.
#[test]
fn the_status_is_gits_without_a_sparse_index() {
    the_status_is_gits_with("--no-sparse-index");
}

fn the_status_is_gits_with(index: &str) {
    let repo = sparse_with(index);
    assert_eq!(assert_matches_git(&repo).entries, []);

    repo.write("in/a.txt", "changed");
    repo.write("in/b.txt", "staged");
    repo.git(&["add", "in/b.txt"]);
    repo.git(&["mv", "top.txt", "in/moved.txt"]);
    repo.write("in/new/file.txt", "untracked");
    assert_eq!(assert_matches_git(&repo).entries.len(), 4);

    // A file outside, both untracked and tracked.
    repo.write("out/one.txt", "written by hand");
    repo.write("out/other.txt", "untracked");
    assert_eq!(assert_matches_git(&repo).entries.len(), 6);

    // Taken out of the index and still there: one entry, though git lists it twice.
    repo.git(&["rm", "-q", "--cached", "in/a.txt"]);
    let status = open(&repo).status(&Interrupt::new()).unwrap();
    assert_eq!(status.entries.len(), 6);
    let entry = &status.entries[0];
    assert_eq!(entry.path, "in/a.txt");
    assert_eq!(
        (entry.index, entry.worktree),
        (Some(Change::Deleted), Some(Change::Untracked))
    );
}

#[test]
fn the_files_of_a_folded_folder_are_listed_and_read() {
    let repo = sparse();
    let engine = open(&repo);
    let listed: Vec<String> = repo
        .git(&["ls-files", "--deduplicate"])
        .lines()
        .map(str::to_owned)
        .collect();
    assert!(listed.contains(&"out/deep/two.txt".to_owned()));
    assert_eq!(engine.files(&Interrupt::new()).unwrap(), listed);

    let read = |path: &str| engine.read_file(FileSource::Index, path.into());
    assert_eq!(read("out/deep/two.txt").unwrap(), b"two\n");
    assert_eq!(read("in/a.txt").unwrap(), b"a 2\n");
    for missing in ["out", "out/", "out/deep", "out/none.txt", "none/x.txt"] {
        let outcome = read(missing);
        assert!(
            matches!(outcome, Err(GitError::NotFound { .. })),
            "{missing}: {outcome:?}"
        );
    }
}

#[test]
fn a_discard_is_undone() {
    let repo = sparse();
    repo.write("in/a.txt", "changed");
    repo.write("in/b.txt", "staged");
    repo.git(&["add", "in/b.txt"]);
    repo.write("in/b.txt", "and changed");
    repo.write("in/new.txt", "untracked");
    let scope = CaptureScope::new().with_paths(PathScope::AllChanges);
    round_trip(&repo, OpKind::Discard, &scope, |engine| {
        engine.discard(&Discard::All).unwrap();
    });
}

/// git folds and unfolds the folders by itself as it writes the index. That is no change to
/// any file, and no part of what is undone.
#[test]
fn a_stage_records_only_what_it_staged() {
    let repo = sparse();
    repo.write("in/a.txt", "changed");
    let engine = open(&repo);
    let before = state(&repo);

    let record = staged(&engine, |engine| {
        engine.stage(&paths(&["in/a.txt"])).unwrap();
    });
    assert_eq!(recorded(&record.clone().unwrap()), ["in/a.txt"]);
    undo(&engine, &record.unwrap());
    assert_eq!(state(&repo), before);

    let record = staged(&engine, |engine| {
        engine.stage(&paths(&["in/a.txt"])).unwrap();
        repo.git(&["sparse-checkout", "reapply", "--no-sparse-index"]);
        assert!(!folded(&repo));
    });
    assert_eq!(recorded(&record.unwrap()), ["in/a.txt"]);

    let record = staged(&engine, |_| {
        repo.git(&["sparse-checkout", "reapply", "--sparse-index"]);
        assert!(folded(&repo), "folded again");
    });
    assert_eq!(record, None);
}

#[test]
fn a_stage_in_a_folded_folder_records_the_file() {
    let repo = sparse();
    let engine = open(&repo);
    let before = state(&repo);
    let record = staged(&engine, |_| {
        repo.git(&["rm", "--cached", "--sparse", "-q", "out/one.txt"]);
    })
    .unwrap();
    assert_eq!(recorded(&record), ["out/one.txt"]);
    assert_eq!(
        repo.git(&["diff", "--cached", "--name-only"]),
        "out/one.txt\n"
    );
    undo(&engine, &record);
    assert_eq!(state(&repo), before);
    assert_eq!(repo.git(&["status", "--porcelain"]), "");
}

/// The commit a reset goes back to has other files in the folder left out. They stay off the
/// disk, and git does not take them for deleted.
#[test]
fn a_reset_is_undone() {
    for index in ["--sparse-index", "--no-sparse-index"] {
        for mode in [ResetMode::Hard, ResetMode::Mixed, ResetMode::Soft] {
            let (repo, by_git) = (sparse_with(index), sparse_with(index));
            let engine = open(&repo);
            let to = repo.rev_parse("HEAD^").parse().unwrap();
            let scope = CaptureScope::new().with_paths(PathScope::ResetTo(to));
            let record = {
                let mut record = engine.capture(OpKind::Reset, &scope).unwrap();
                engine.reset(to, mode).unwrap();
                engine.finish_capture(&mut record).unwrap();
                record
            };
            undo(&engine, &record);
            assert_eq!(state(&repo), state(&by_git), "{index} {mode:?}");
            assert_eq!(repo.git(&["status", "--porcelain"]), "", "{index} {mode:?}");

            round_trip(&repo, OpKind::Reset, &scope, |engine| {
                engine.reset(to, mode).unwrap();
            });
            open(&by_git).reset(to, mode).unwrap();
            assert_eq!(
                repo.git(&["status", "--porcelain"]),
                by_git.git(&["status", "--porcelain"]),
                "{index} {mode:?}: done again"
            );
        }
    }
}

/// Entries recorded before a file left out was told apart from one on disk say that it matched
/// the index. They can still be undone.
#[test]
fn an_older_record_of_a_file_left_out_is_undone() {
    let repo = sparse_with("--no-sparse-index");
    let engine = open(&repo);
    let to = repo.rev_parse("HEAD^").parse().unwrap();
    let scope = CaptureScope::new().with_paths(PathScope::ResetTo(to));
    let mut record = engine.capture(OpKind::Reset, &scope).unwrap();
    engine.reset(to, ResetMode::Hard).unwrap();
    engine.finish_capture(&mut record).unwrap();
    let mut older = 0;
    for snapshot in &mut record.snapshots {
        let Snapshot::Path(path) = snapshot else {
            continue;
        };
        for state in [Some(&mut path.before), path.after.as_mut()] {
            if let Some(state) = state.filter(|state| state.worktree == WorktreeState::LeftOut) {
                state.worktree = WorktreeState::MatchesIndex;
                older += 1;
            }
        }
    }
    assert_eq!(older, 3, "out/one.txt before and after, out/new.txt before");
    undo(&engine, &record);
    assert_eq!(repo.git(&["status", "--porcelain"]), "");
}

const BOTH: [&str; 2] = ["--sparse-index", "--no-sparse-index"];

fn git_status(repo: &TestRepo) -> String {
    repo.git(&["status", "--porcelain"])
}

/// Undo takes the file off the disk again, and redo brings it back.
#[test]
fn what_an_operation_wrote_outside_is_taken_back() {
    for index in BOTH {
        // An older version of a file.
        let repo = sparse_with(index);
        let to = repo.rev_parse("HEAD^").parse().unwrap();
        let scope = CaptureScope::restore_file("out/one.txt");
        round_trip(&repo, OpKind::RestoreFile, &scope, |engine| {
            engine.restore_path(to, "out/one.txt".into()).unwrap();
        });
        assert!(repo.path().join("out/one.txt").exists(), "{index}: redone");

        // A stash.
        for kept in [StashUse::Apply, StashUse::Pop] {
            let repo = sparse_with(index);
            repo.write("out/one.txt", "in the stash");
            repo.git(&["stash", "push", "-q"]);
            assert!(!repo.path().join("out").exists());
            let engine = open(&repo);
            let stash = engine.stashes().unwrap()[0].oid;
            let (kind, scope) = match kept {
                StashUse::Apply => (OpKind::StashApply, CaptureScope::stash_apply(stash)),
                StashUse::Pop => (OpKind::StashPop, CaptureScope::stash_pop(stash)),
            };
            round_trip(&repo, kind, &scope, |engine| {
                let outcome = engine.stash_apply(stash, kept).unwrap();
                assert_eq!(outcome, StashOutcome::Applied);
            });
            assert_eq!(git_status(&repo), " M out/one.txt\n", "{index}: redone");
        }
    }
}

fn blocked(engine: &Repository, record: &OpRecord) -> Vec<String> {
    match engine.plan_undo(record) {
        Err(UndoBlocked::LocalChanges { paths }) => paths.iter().map(ToString::to_string).collect(),
        other => panic!("{other:?}"),
    }
}

fn captured(
    engine: &Repository,
    kind: OpKind,
    scope: &CaptureScope,
    action: impl FnOnce(),
) -> OpRecord {
    let mut record = engine.capture(kind, scope).unwrap();
    action();
    engine.finish_capture(&mut record).unwrap();
    record
}

/// Something of the user's own has the name of a folder that a redo writes a file in.
#[test]
fn a_file_in_place_of_a_folder_left_out_survives_a_redo() {
    for index in BOTH {
        for link in [false, true] {
            let repo = sparse_with(index);
            let engine = open(&repo);
            let to = repo.rev_parse("HEAD^").parse().unwrap();
            let scope = CaptureScope::restore_file("out/one.txt");
            let record = captured(&engine, OpKind::RestoreFile, &scope, || {
                engine.restore_path(to, "out/one.txt".into()).unwrap();
            });
            let plan = engine.plan_undo(&record).unwrap();
            let redo = captured(
                &engine,
                OpKind::Undo,
                &CaptureScope::undo_of(&record),
                || {
                    engine.run_undo(&plan).unwrap();
                },
            );
            let out = repo.path().join("out");
            assert!(!out.exists());
            if link {
                std::os::unix::fs::symlink("in", &out).unwrap();
            } else {
                repo.write("out", "mine");
            }
            assert_eq!(blocked(&engine, &redo), ["out"], "{index} {link}");
            assert!(out.is_symlink() || repo.read("out") == b"mine");
            std::fs::remove_file(&out).unwrap();
            undo(&engine, &redo);
            assert_eq!(repo.read("out/one.txt"), b"one\n", "{index} {link}");
        }
    }
}

/// `git checkout-index --force` removes a folder in a file's place with all that is in it.
#[test]
fn a_new_file_in_a_folder_that_took_a_files_place_survives_an_undo() {
    let repo = TestRepo::script(
        "
        write a/b.txt inside
        commit first
        git rm -q -r a
        write a a file
        commit second
        ",
    );
    let engine = open(&repo);
    let to = repo.rev_parse("HEAD^").parse().unwrap();
    let scope = CaptureScope::new().with_paths(PathScope::ResetTo(to));
    let record = captured(&engine, OpKind::Reset, &scope, || {
        repo.git(&["reset", "-q", "--hard", "HEAD^"]);
    });
    repo.write("a/mine.txt", "mine");
    assert_eq!(blocked(&engine, &record), ["a/mine.txt"]);
    std::fs::remove_file(repo.path().join("a/mine.txt")).unwrap();
    undo(&engine, &record);
    assert_eq!(repo.read("a"), b"a file\n");
}

/// Refused before anything is written, also when the new folder is empty.
#[test]
fn an_empty_folder_in_a_folder_that_took_a_files_place_is_named() {
    let repo = TestRepo::script(
        "
        write a/deep/b.txt inside
        commit first
        git rm -q -r a
        write a a file
        commit second
        ",
    );
    let engine = open(&repo);
    let to = repo.rev_parse("HEAD^").parse().unwrap();
    let scope = CaptureScope::new().with_paths(PathScope::ResetTo(to));
    let record = captured(&engine, OpKind::Reset, &scope, || {
        repo.git(&["reset", "-q", "--hard", "HEAD^"]);
    });
    let empty = repo.path().join("a/deep/empty");
    std::fs::create_dir(&empty).unwrap();
    assert_eq!(blocked(&engine, &record), ["a/deep/empty"]);
    std::fs::remove_dir(empty).unwrap();
    undo(&engine, &record);
    assert_eq!(repo.read("a"), b"a file\n");
}

/// Reading a named pipe would wait for ever.
#[test]
fn a_named_pipe_in_place_of_a_file_is_not_read() {
    for hide in [true, false] {
        let repo = sparse_with("--no-sparse-index");
        if hide {
            repo.git(&["update-index", "--assume-unchanged", "in/a.txt"]);
        }
        let pipe = repo.path().join("in/a.txt");
        std::fs::remove_file(&pipe).unwrap();
        let made = ToolCommand::new("mkfifo").arg(&pipe).run(&Interrupt::new());
        assert!(made.unwrap().success());
        let to = repo.rev_parse("HEAD^").parse().unwrap();
        let scope = CaptureScope::new().with_paths(PathScope::ResetTo(to));
        let (send, receive) = std::sync::mpsc::channel();
        let engine = open(&repo);
        std::thread::spawn(move || {
            let _ = send.send(engine.capture(OpKind::Reset, &scope));
        });
        let outcome = receive.recv_timeout(std::time::Duration::from_secs(20));
        let outcome = outcome.expect("the capture ends");
        assert!(matches!(outcome, Err(GitError::Refused { .. })), "{hide}");
    }
}

/// The files left out are not taken for deleted when an undo stops half way.
#[test]
fn an_undo_that_fails_deletes_nothing_left_out() {
    for index in BOTH {
        let repo = sparse_with(index);
        let engine = open(&repo);
        let to = repo.rev_parse("HEAD^").parse().unwrap();
        let scope = CaptureScope::new().with_paths(PathScope::ResetTo(to));
        let record = captured(&engine, OpKind::Reset, &scope, || {
            engine.reset(to, ResetMode::Hard).unwrap();
        });
        repo.write(".gitattributes", "in/a.txt filter=broken");
        repo.git(&["config", "filter.broken.smudge", "false"]);
        repo.git(&["config", "filter.broken.clean", "cat"]);
        repo.git(&["config", "filter.broken.required", "true"]);
        let plan = engine.plan_undo(&record).unwrap();
        assert!(engine.run_undo(&plan).is_err(), "{index}");
        let status = git_status(&repo);
        assert!(!status.contains("out/"), "{index}: {status}");
    }
}

/// The chosen folders change between an operation and its undo.
#[test]
fn an_undo_follows_the_folders_chosen_since() {
    for index in BOTH {
        let repo = sparse_with(index);
        let engine = open(&repo);
        let to = repo.rev_parse("HEAD^").parse().unwrap();
        let scope = CaptureScope::new().with_paths(PathScope::ResetTo(to));
        let mut record = engine.capture(OpKind::Reset, &scope).unwrap();
        engine.reset(to, ResetMode::Hard).unwrap();
        engine.finish_capture(&mut record).unwrap();
        repo.git(&["sparse-checkout", "disable"]);
        assert_eq!(repo.read("out/one.txt"), b"one\n");
        undo(&engine, &record);
        assert_eq!(repo.read("out/one.txt"), b"one 2\n", "{index}");
        assert_eq!(repo.read("out/new.txt"), b"new\n", "{index}");
        assert_eq!(git_status(&repo), "", "{index}");
        assert!(!repo.git(&["ls-files", "-t"]).contains("S "), "{index}");
    }
}

/// `git sparse-checkout` runs in a terminal while the repository is open.
#[test]
fn an_open_repository_sees_a_sparse_checkout_begin_and_end() {
    let repo = sparse_with("--no-sparse-index");
    repo.git(&["sparse-checkout", "disable"]);
    let engine = open(&repo);
    repo.git(&["sparse-checkout", "set", "--no-sparse-index", "in"]);
    repo.write("out/one.txt", "changed");
    let status = engine.status(&Interrupt::new()).unwrap();
    assert_eq!(status.entries.len(), 1);
    std::fs::remove_file(repo.path().join("out/one.txt")).unwrap();
    repo.git(&["update-index", "--no-skip-worktree", "out/one.txt"]);
    engine.stage(&paths(&["out/one.txt"])).unwrap();
    assert_eq!(git_status(&repo), "D  out/one.txt\n");
    repo.git(&["reset", "-q", "--hard"]);

    let engine = open(&repo);
    repo.git(&["sparse-checkout", "disable"]);
    std::fs::remove_file(repo.path().join("out/one.txt")).unwrap();
    let record = staged(&engine, |engine| {
        engine.stage(&paths(&["out/one.txt"])).unwrap();
    });
    undo(&engine, &record.unwrap());
    assert_eq!(git_status(&repo), " D out/one.txt\n");
}

/// A folder is given for the changes in it, whether or not anything of it is left on disk.
#[test]
fn a_folder_outside_is_staged() {
    for index in BOTH {
        for left in ["", "out/more.txt", "out/one.txt/file.txt", "out"] {
            for given in [&["out/"][..], &["in/a.txt", "out"], &["out", "out/one.txt"]] {
                let repo = sparse_with(index);
                repo.write("in/a.txt", "changed");
                for path in ["out/one.txt", "out/deep/two.txt"] {
                    repo.write(path, "on disk");
                }
                // git sees both on disk, and then gone.
                repo.git(&["update-index", "--no-skip-worktree", "out/one.txt"]);
                repo.git(&["update-index", "--no-skip-worktree", "out/deep/two.txt"]);
                std::fs::remove_dir_all(repo.path().join("out")).unwrap();
                if !left.is_empty() {
                    repo.write(left, "left");
                }
                let what = format!("{index} {left:?} {given:?}");
                let engine = open(&repo);
                engine.stage(&paths(given)).unwrap();
                let staged = repo.git(&["diff", "--cached", "--name-only", "--no-renames"]);
                for path in ["out/one.txt", "out/deep/two.txt", left] {
                    assert!(staged.contains(path), "{what}: {staged}");
                }
                assert_eq!(staged.contains("in/a.txt"), given.contains(&"in/a.txt"));
                // Left out from the start, so not deleted.
                assert_eq!(staged.contains("out/new.txt"), left == "out", "{what}");
                let missing = engine.stage(&paths(&["in/a.txt", "none.txt"]));
                assert!(missing.is_err(), "{what}");
            }
        }
    }
}

/// A folder and each file in it, all of them gone.
#[test]
fn a_folder_is_staged_along_with_its_files() {
    let repo = sparse_with("--no-sparse-index");
    repo.git(&["update-index", "--no-skip-worktree", "out/one.txt"]);
    let engine = open(&repo);
    engine.stage(&paths(&["out", "out/one.txt"])).unwrap();
    assert_eq!(git_status(&repo), "D  out/one.txt\n");
}

/// A folder, a link or nothing at all where a file of the chosen folders was.
#[test]
fn what_took_the_place_of_a_file_is_staged() {
    for index in BOTH {
        let repo = sparse_with(index);
        let a = repo.path().join("in/a.txt");
        std::fs::remove_file(&a).unwrap();
        std::fs::create_dir(&a).unwrap();
        let engine = open(&repo);
        engine.stage(&paths(&["in/a.txt"])).unwrap();
        assert_eq!(
            git_status(&repo),
            "D  in/a.txt\n",
            "{index}: an empty folder"
        );
        repo.git(&["reset", "-q", "--hard"]);

        std::fs::remove_file(&a).unwrap();
        repo.write("in/a.txt/file.txt", "new");
        engine.stage(&paths(&["in/a.txt"])).unwrap();
        let staged = repo.git(&["diff", "--cached", "--name-status", "--no-renames"]);
        assert_eq!(staged, "D\tin/a.txt\nA\tin/a.txt/file.txt\n", "{index}");
        repo.git(&["reset", "-q", "--hard"]);

        std::fs::remove_dir_all(repo.path().join("in")).unwrap();
        std::os::unix::fs::symlink("elsewhere", repo.path().join("in")).unwrap();
        engine.stage(&paths(&["in"])).unwrap();
        let staged = repo.git(&["diff", "--cached", "--name-status", "--no-renames"]);
        assert_eq!(
            staged, "A\tin\nD\tin/a.txt\nD\tin/b.txt\n",
            "{index}: a link"
        );
    }
}

/// As git does it: the file is left out again, and not deleted on disk.
#[test]
fn unstaging_a_deletion_outside_leaves_the_file_out() {
    for index in BOTH {
        let repo = sparse_with(index);
        repo.git(&["rm", "-q", "--sparse", "out/one.txt"]);
        repo.git(&["commit", "-q", "-m", "delete"]);
        repo.git(&["reset", "-q", "--soft", "HEAD^"]);
        assert_eq!(git_status(&repo), "D  out/one.txt\n");
        open(&repo).unstage(&paths(&["out/one.txt"])).unwrap();
        assert_eq!(git_status(&repo), "", "{index}");
    }
}

/// A linked worktree has chosen folders of its own.
#[test]
fn a_linked_worktree_is_a_sparse_checkout_of_its_own() {
    let repo = sparse_with("--no-sparse-index");
    repo.git(&["sparse-checkout", "disable"]);
    let at = repo.home().join("linked");
    let linked = at.to_str().unwrap();
    repo.git(&["worktree", "add", "-q", "--detach", linked]);
    let options = RepositoryOptions {
        env: env(&repo),
        ..RepositoryOptions::default()
    };
    let engine = Repository::discover_with(&at, options).unwrap();
    repo.git(&[
        "-C",
        linked,
        "sparse-checkout",
        "set",
        "--sparse-index",
        "in",
    ]);
    let to = repo.rev_parse("HEAD^").parse().unwrap();
    let scope = CaptureScope::restore_file("out/one.txt");
    let record = captured(&engine, OpKind::RestoreFile, &scope, || {
        engine.restore_path(to, "out/one.txt".into()).unwrap();
    });
    assert_eq!(engine.status(&Interrupt::new()).unwrap().entries.len(), 1);
    undo(&engine, &record);
    assert_eq!(repo.git(&["-C", linked, "status", "--porcelain"]), "");
    assert!(!at.join("out").exists());
    assert!(repo.path().join("out/one.txt").exists());
}

#[test]
fn a_large_staged_file_in_a_folded_folder_is_found() {
    let repo = sparse();
    let big = std::fs::File::create(repo.path().join("in/big.bin")).unwrap();
    big.set_len(60 * 1024 * 1024).unwrap();
    let oid = repo.git(&["hash-object", "-w", "in/big.bin"]);
    let info = format!("100644,{},out/big.bin", oid.trim());
    repo.git(&["update-index", "--add", "--cacheinfo", &info]);
    repo.git(&["commit", "-q", "-m", "big"]);
    repo.git(&["sparse-checkout", "reapply"]);
    repo.git(&["reset", "-q", "--soft", "HEAD^"]);
    assert!(folded(&repo));
    let large = open(&repo).large_files(&["out/big.bin".into()]).unwrap();
    assert_eq!(large.len(), 1);
}

#[test]
fn a_staged_file_in_a_folded_folder_is_compared() {
    let repo = sparse();
    repo.git(&["reset", "-q", "--soft", "HEAD^"]);
    assert!(folded(&repo));
    let request = DiffRequest::new(DiffTarget::Staged).paths(["out/one.txt"]);
    let engine = open(&repo);
    let diff = engine.diff(&request, &Interrupt::new()).unwrap();
    assert_eq!(diff.files.len(), 1);

    let log = repo.home().join("tool.log");
    let command = format!("cat \"$LOCAL\" \"$REMOTE\" > '{}'", log.display());
    repo.git(&["config", "difftool.fake.cmd", &command]);
    let one = "out/one.txt".into();
    engine
        .run_diff_tool("fake", &DiffTarget::Staged, one, &Interrupt::new())
        .unwrap();
    assert_eq!(std::fs::read(log).unwrap(), b"one\none 2\n");
}

/// git takes a file that is not on disk for deleted once its entry was rewritten.
#[test]
fn unstaging_a_file_left_out_does_not_delete_it() {
    for index in BOTH {
        let repo = sparse_with(index);
        repo.git(&["reset", "-q", "--soft", "HEAD^"]);
        let before = git_status(&repo);
        let engine = open(&repo);
        let record = staged(&engine, |engine| {
            engine
                .unstage(&paths(&["out/one.txt", "out/new.txt", "in/a.txt"]))
                .unwrap();
        });
        assert_eq!(git_status(&repo), " M in/a.txt\nM  top.txt\n", "{index}");
        undo(&engine, &record.unwrap());
        assert_eq!(git_status(&repo), before, "{index}");

        let patch = repo.git(&[
            "-c",
            "index.sparse=false",
            "diff",
            "--cached",
            "--",
            "out/one.txt",
        ]);
        engine
            .apply_patch(patch.as_bytes(), PatchTarget::IndexReverse)
            .unwrap();
        let status = git_status(&repo);
        assert!(!status.contains("out/one.txt"), "{index}: {status}");
    }
}

/// A file that git was told not to look at (`--skip-worktree`, `--assume-unchanged`) has
/// content that nobody else has, and the status says nothing.
#[test]
fn a_hidden_file_survives_an_undo() {
    for hide in ["--skip-worktree", "--assume-unchanged"] {
        let repo = TestRepo::script(
            "
            write config.txt first
            write other.txt first
            commit first
            write config.txt second
            write other.txt second
            commit second
            ",
        );
        repo.git(&["update-index", hide, "config.txt"]);
        repo.write("config.txt", "only here");
        let engine = open(&repo);
        assert_eq!(engine.status(&Interrupt::new()).unwrap().entries, []);
        let to = repo.rev_parse("HEAD^").parse().unwrap();
        let scope = CaptureScope::new().with_paths(PathScope::ResetTo(to));
        let mut record = engine.capture(OpKind::Reset, &scope).unwrap();
        engine.reset(to, ResetMode::Mixed).unwrap();
        engine.finish_capture(&mut record).unwrap();
        undo(&engine, &record);
        assert_eq!(repo.read("config.txt"), b"only here", "{hide}");
        assert_eq!(repo.read("other.txt"), b"second\n", "{hide}");
    }
}

/// `sparse.expectFilesOutsideOfPatterns`: git passes over files outside that are on disk.
#[test]
fn a_file_outside_that_git_passes_over_survives_an_undo() {
    for index in BOTH {
        let repo = sparse_with(index);
        repo.git(&["config", "sparse.expectFilesOutsideOfPatterns", "true"]);
        repo.write("out/one.txt", "only here");
        let engine = open(&repo);
        let to = repo.rev_parse("HEAD^").parse().unwrap();
        let scope = CaptureScope::new().with_paths(PathScope::ResetTo(to));
        let mut record = engine.capture(OpKind::Reset, &scope).unwrap();
        engine.reset(to, ResetMode::Hard).unwrap();
        engine.finish_capture(&mut record).unwrap();
        undo(&engine, &record);
        assert_eq!(repo.read("out/one.txt"), b"only here", "{index}");
        assert_eq!(git_status(&repo), "", "{index}: still passed over");
    }
}

/// git would make the entry and then fail.
#[test]
fn a_stash_git_cannot_finish_is_refused() {
    for index in BOTH {
        let repo = sparse_with(index);
        let engine = open(&repo);
        let refused = |outcome: Result<_, GitError>| {
            assert!(matches!(outcome, Err(GitError::Refused { .. })), "{index}");
            assert_eq!(engine.stashes().unwrap().len(), 0, "{index}");
        };
        repo.write("in/a.txt", "changed");
        repo.write("out/one.txt", "changed");
        refused(engine.stash_paths(None, &paths(&["out/one.txt"])));
        refused(engine.stash_paths(None, &paths(&["in/a.txt", "out"])));
        let stash = engine.stash_paths(None, &paths(&["in/a.txt"])).unwrap();
        assert!(stash.is_some(), "{index}");
        assert_eq!(git_status(&repo), " M out/one.txt\n", "{index}");
        repo.git(&["reset", "-q", "--hard"]);
        repo.git(&["stash", "clear"]);

        // Of a file renamed into the chosen folders, the new name alone.
        repo.git(&["sparse-checkout", "reapply"]);
        std::fs::create_dir_all(repo.path().join("in")).unwrap();
        repo.git(&["mv", "--sparse", "out/deep/two.txt", "in/two.txt"]);
        assert_eq!(git_status(&repo), "R  out/deep/two.txt -> in/two.txt\n");
        refused(engine.stash_paths(None, &paths(&["in/two.txt", "out/deep/two.txt"])));
        let stash = engine.stash_paths(None, &paths(&["in/two.txt"])).unwrap();
        assert!(stash.is_some(), "{index}");
        repo.git(&["reset", "-q", "--hard"]);
        repo.git(&["stash", "clear"]);

        repo.git(&["sparse-checkout", "reapply"]);
        repo.git(&["reset", "-q", "--soft", "HEAD^"]);
        refused(engine.stash_staged(None));
    }
}

#[test]
fn a_conflict_outside_that_is_gone_is_resolved() {
    let repo = TestRepo::script(
        "
        write in/a.txt a
        write out/one.txt one
        commit base
        git switch -q -c theirs
        write out/one.txt theirs
        commit theirs
        git switch -q main
        write out/one.txt ours
        commit ours
        ",
    );
    repo.git(&["sparse-checkout", "set", "--cone", "in"]);
    assert!(!repo.git_output(&["merge", "theirs"]).status.success());
    std::fs::remove_file(repo.path().join("out/one.txt")).unwrap();
    let resolution = Resolution::MarkResolved;
    open(&repo)
        .resolve("out/one.txt".into(), resolution)
        .unwrap();
    assert_eq!(git_status(&repo), "D  out/one.txt\n");
}

/// Without the file with the chosen folders git leaves nothing out, and refuses to say so.
#[test]
fn a_sparse_checkout_without_patterns_is_an_ordinary_one() {
    let repo = TestRepo::script("write a.txt a\ncommit first");
    repo.git(&["config", "core.sparseCheckout", "true"]);
    let _ = std::fs::remove_file(repo.path().join(".git/info/sparse-checkout"));
    std::fs::remove_file(repo.path().join("a.txt")).unwrap();
    let engine = open(&repo);
    let record = staged(&engine, |engine| engine.stage(&paths(&["a.txt"])).unwrap());
    undo(&engine, &record.unwrap());
    assert_eq!(git_status(&repo), " D a.txt\n");
}

/// A submodule outside is not on disk, and its entry says so after an undo.
#[test]
fn a_submodule_left_out_is_not_deleted_by_an_undo() {
    let repo = sparse_with("--no-sparse-index");
    repo.git(&["sparse-checkout", "disable"]);
    for commit in ["HEAD^", "HEAD"] {
        let oid = repo.rev_parse(commit);
        repo.git(&[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{oid},out/sub"),
        ]);
        repo.git(&["commit", "-q", "-m", "submodule"]);
    }
    repo.git(&["sparse-checkout", "set", "--no-sparse-index", "in"]);
    let _ = std::fs::remove_dir_all(repo.path().join("out"));
    assert_eq!(git_status(&repo), "");
    let engine = open(&repo);
    let to = repo.rev_parse("HEAD^").parse().unwrap();
    let scope = CaptureScope::new().with_paths(PathScope::ResetTo(to));
    let mut record = engine.capture(OpKind::Reset, &scope).unwrap();
    engine.reset(to, ResetMode::Mixed).unwrap();
    engine.finish_capture(&mut record).unwrap();
    undo(&engine, &record);
    assert_eq!(git_status(&repo), "");
}

/// A merge writes a conflicted file to disk also outside the chosen folders.
#[test]
fn a_conflict_outside_is_resolved() {
    for index in ["--sparse-index", "--no-sparse-index"] {
        for (path, resolution) in [
            ("out/one.txt", Resolution::Ours),
            ("out/one.txt", Resolution::Theirs),
            ("out/one.txt", Resolution::MarkResolved),
            ("out/gone.txt", Resolution::Delete),
            ("out/gone.txt", Resolution::Theirs),
        ] {
            let repo = TestRepo::script(
                "
                write in/a.txt a
                write out/one.txt one
                write out/gone.txt gone
                commit base
                git switch -q -c theirs
                write out/one.txt theirs
                git rm -q out/gone.txt
                commit theirs
                git switch -q main
                write out/one.txt ours
                write out/gone.txt changed
                commit ours
                ",
            );
            repo.git(&["sparse-checkout", "set", "--cone", index, "in"]);
            assert!(!repo.git_output(&["merge", "theirs"]).status.success());
            let engine = open(&repo);
            let conflicts = |engine: &Repository| {
                let status = engine.status(&Interrupt::new()).unwrap();
                let entries = status.entries.iter();
                entries.filter(|entry| entry.conflict.is_some()).count()
            };
            assert_eq!(conflicts(&engine), 2);
            engine.resolve(path.into(), resolution).unwrap();
            assert_eq!(conflicts(&engine), 1, "{index} {path} {resolution:?}");
        }
    }
}

/// What is done to a file, on disk and in the index.
#[derive(Clone, Copy, Debug)]
enum Step {
    Write(&'static str, &'static str),
    Remove(&'static str),
    Stage(&'static str),
    Unstage(&'static str),
    RemoveFromIndex(&'static str),
    /// Leaves the folded folder in the index, with another content than in `HEAD`.
    SoftReset,
}

fn step() -> impl Strategy<Value = Step> {
    let path = || {
        prop::sample::select(vec![
            "top.txt",
            "in/a.txt",
            "in/new.txt",
            "out/one.txt",
            "out/new.txt",
            "out/deep/two.txt",
            "out/deep/none.txt",
            "other/file.txt",
        ])
    };
    prop_oneof![
        (path(), prop::sample::select(vec!["one 2\n", "x\n", "y\n"]))
            .prop_map(|(path, text)| Step::Write(path, text)),
        path().prop_map(Step::Remove),
        path().prop_map(Step::Stage),
        path().prop_map(Step::Unstage),
        path().prop_map(Step::RemoveFromIndex),
        Just(Step::SoftReset),
    ]
}

/// What git refuses changes nothing, which is as good.
fn apply(repo: &TestRepo, step: Step) {
    match step {
        Step::Write(path, text) => repo.write(path, text),
        Step::Remove(path) => {
            let _ = std::fs::remove_file(repo.path().join(path));
        }
        Step::Stage(path) => {
            repo.git_output(&["add", "--sparse", "--", path]);
        }
        Step::Unstage(path) => {
            repo.git_output(&["reset", "-q", "--", path]);
        }
        Step::RemoveFromIndex(path) => {
            repo.git_output(&["rm", "--cached", "--sparse", "-q", "-f", "--", path]);
        }
        Step::SoftReset => {
            repo.git_output(&["reset", "-q", "--soft", "HEAD^"]);
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(12))]

    /// Whatever was done, the status is that of the same files without folded folders, a stage
    /// action is undone, and so is a discard. All of it can be staged and unstaged.
    #[test]
    fn any_changes_are_seen_and_undone(
        first in prop::collection::vec(step(), 0..5),
        then in prop::collection::vec(step(), 1..4),
    ) {
        let (repo, unfolded) = (sparse(), sparse_with("--no-sparse-index"));
        let listed = |repo: &TestRepo| {
            let status = open(repo).status(&Interrupt::new()).unwrap();
            // git has two records for a file taken out of the index and still there.
            let records = porcelain_status(repo.path()).into_iter();
            let paths: BTreeSet<BString> = records.map(|record| record.path).collect();
            let ours: BTreeSet<BString> =
                status.entries.iter().map(|entry| entry.path.clone()).collect();
            (status.entries, ours, paths)
        };
        let engine = open(&repo);
        for step in first {
            apply(&repo, step);
            apply(&unfolded, step);
        }
        let (entries, ours, gits) = listed(&repo);
        prop_assert_eq!(ours, gits);
        prop_assert_eq!(entries, listed(&unfolded).0);
        prop_assert_eq!(
            engine.files(&Interrupt::new()).unwrap().join(&b"\n"[..]),
            repo.git(&["ls-files", "--deduplicate"]).trim_end().as_bytes().to_vec()
        );

        let index = state(&repo).index;
        let record = staged(&engine, |_| {
            for step in then {
                if !matches!(step, Step::Write(..) | Step::Remove(_) | Step::SoftReset) {
                    apply(&repo, step);
                }
            }
        });
        prop_assert_eq!(record.is_some(), state(&repo).index != index);
        if let Some(record) = record {
            undo(&engine, &record);
            prop_assert_eq!(state(&repo).index, index);
        }

        let before = (state(&repo), repo.git(&["status", "--porcelain"]));
        let scope = CaptureScope::new().with_paths(PathScope::AllChanges);
        let mut record = engine.capture(OpKind::Discard, &scope).unwrap();
        engine.discard(&Discard::All).unwrap();
        engine.finish_capture(&mut record).unwrap();
        prop_assert_eq!(repo.git(&["status", "--porcelain"]), "");
        undo(&engine, &record);
        prop_assert_eq!((state(&repo), repo.git(&["status", "--porcelain"])), before);

        let changed = |side: fn(&StatusEntry) -> Option<Change>| -> Vec<BString> {
            let status = engine.status(&Interrupt::new()).unwrap();
            let changed = status.entries.iter().filter(|entry| side(entry).is_some());
            changed.map(|entry| entry.path.clone()).collect()
        };
        engine.stage(&changed(|entry| entry.worktree)).unwrap();
        prop_assert_eq!(changed(|entry| entry.worktree), Vec::<BString>::new());
        engine.unstage(&changed(|entry| entry.index)).unwrap();
        prop_assert_eq!(changed(|entry| entry.index), Vec::<BString>::new());
    }
}
