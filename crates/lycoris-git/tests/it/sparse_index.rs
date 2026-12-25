//! A repository with a sparse index (`git sparse-checkout set --cone --sparse-index`): the
//! index holds a folder outside the chosen ones as one entry, not as its files.

use std::collections::BTreeSet;

use bstr::BString;
use lycoris_git::{
    CaptureScope, Change, Discard, FileSource, GitError, Interrupt, OpKind, OpRecord, PathScope,
    Repository, ResetMode, Resolution, Snapshot, StatusEntry, WorktreeState,
};
use lycoris_testkit::{TestRepo, porcelain_status};
use proptest::prelude::*;

use crate::oplog::{round_trip, state};
use crate::status::assert_matches_git;
use crate::support::open;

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
            if let Some(state) = state.filter(|state| state.worktree == WorktreeState::Unrecorded) {
                state.worktree = WorktreeState::MatchesIndex;
                older += 1;
            }
        }
    }
    assert_eq!(older, 3, "out/one.txt before and after, out/new.txt before");
    undo(&engine, &record);
    assert_eq!(repo.git(&["status", "--porcelain"]), "");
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
                if !matches!(step, Step::Write(..) | Step::Remove(_)) {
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
