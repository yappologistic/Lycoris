//! `resolve`, `has_conflict_markers`, `conflict_sides` and `resolution_work`.
//!
//! The seven conflict kinds are built directly in the index (stage 1 = base, 2 = ours,
//! 3 = theirs), which is how git itself defines them; the expected result of each resolution
//! comes from those stages, and git's porcelain status must show the path resolved.

use std::fmt::Write as _;

use bstr::ByteSlice as _;

use lycoris_git::{
    BlockChoice, CaptureScope, ConflictRead, ConflictSide, IntegrationOutcome, Interrupt,
    MergeToolOutcome, OpKind, OpRecord, Operation, OperationId, OplogDecodeError, PathScope,
    Resolution, ResolutionWork, SaveOutcome, UndoBlocked,
};
use lycoris_testkit::{PorcelainKind, TestRepo, porcelain_status};

use crate::sequencer::{DIVERGED, fixture, oid, unmerged};
use crate::support::open;

/// The seven unmerged states and the stages each has.
const KINDS: [(&str, &[u8]); 7] = [
    ("both-deleted.txt", &[1]),
    ("added-by-us.txt", &[2]),
    ("deleted-by-them.txt", &[1, 2]),
    ("added-by-them.txt", &[3]),
    ("deleted-by-us.txt", &[1, 3]),
    ("both-added.txt", &[2, 3]),
    ("both-modified.txt", &[1, 2, 3]),
];

/// A repository whose index holds all seven conflict kinds. The working tree has a file
/// wherever git's merge would leave one (ours, or theirs when ours is missing).
fn seven_kinds() -> TestRepo {
    let repo = TestRepo::script("write keep.txt x\ncommit base");
    let mut info = String::new();
    for (path, stages) in KINDS {
        for &stage in stages {
            let blob = blob(
                &repo,
                ["", "base\n", "ours\n", "theirs\n"][usize::from(stage)],
            );
            writeln!(info, "100644 {blob} {stage}\t{path}").unwrap();
        }
        if stages.contains(&2) {
            repo.write(path, "ours\n");
        } else if stages.contains(&3) {
            repo.write(path, "theirs\n");
        }
    }
    repo.git_with_stdin(&["update-index", "--index-info"], info.as_bytes());
    repo
}

fn blob(repo: &TestRepo, content: &str) -> String {
    repo.git_with_stdin(&["hash-object", "-w", "--stdin"], content.as_bytes())
        .trim()
        .to_owned()
}

/// The index entries of `path` as `<oid> <stage>` lines.
fn index_entries(repo: &TestRepo, path: &str) -> Vec<String> {
    repo.git(&["--literal-pathspecs", "ls-files", "--stage", "--", path])
        .lines()
        .map(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            format!("{} {}", fields[1], fields[2])
        })
        .collect()
}

#[test]
fn every_resolution_of_every_kind_gives_the_expected_index() {
    for resolution in [
        Resolution::Ours,
        Resolution::Theirs,
        Resolution::MarkResolved,
        Resolution::Delete,
    ] {
        let repo = seven_kinds();
        for (path, stages) in KINDS {
            if resolution == Resolution::MarkResolved && repo.path().join(path).exists() {
                repo.write(path, "resolved\n");
            }
            open(&repo).resolve(path.into(), resolution).unwrap();

            let side = match resolution {
                Resolution::Ours => Some(("ours\n", 2)),
                Resolution::Theirs => Some(("theirs\n", 3)),
                _ => None,
            };
            let expected: Option<&str> = match resolution {
                Resolution::Ours | Resolution::Theirs => side
                    .filter(|(_, stage)| stages.contains(stage))
                    .map(|(content, _)| content),
                Resolution::MarkResolved => {
                    (stages.contains(&2) || stages.contains(&3)).then_some("resolved\n")
                }
                Resolution::Delete => None,
            };
            let context = format!("{resolution:?} on {path}");
            if let Some(content) = expected {
                assert_eq!(
                    index_entries(&repo, path),
                    [format!("{} 0", blob(&repo, content))],
                    "{context}"
                );
                assert_eq!(repo.read(path), content.as_bytes(), "{context}");
            } else {
                assert_eq!(
                    index_entries(&repo, path),
                    Vec::<String>::new(),
                    "{context}"
                );
                assert!(!repo.path().join(path).exists(), "{context}");
            }
        }
        let status = porcelain_status(repo.path());
        assert!(
            status
                .iter()
                .all(|entry| entry.kind != PorcelainKind::Unmerged),
            "{resolution:?}: {status:?}"
        );
        assert!(unmerged(&repo).is_empty(), "{resolution:?}");
    }
}

#[test]
fn a_submodule_conflict_takes_the_chosen_commit() {
    let repo = TestRepo::script("write keep.txt x\ncommit one\nwrite keep.txt y\ncommit two");
    let (one, two) = (repo.rev_parse("HEAD~1"), repo.rev_parse("HEAD"));
    repo.git_with_stdin(
        &["update-index", "--index-info"],
        format!("160000 {one} 2\tsub\n160000 {two} 3\tsub\n").as_bytes(),
    );
    open(&repo)
        .resolve("sub".into(), Resolution::Theirs)
        .unwrap();
    assert_eq!(index_entries(&repo, "sub"), [format!("{two} 0")]);
}

#[test]
fn paths_are_literal() {
    let repo = seven_kinds();
    let theirs = blob(&repo, "theirs\n");
    let ours = blob(&repo, "ours\n");
    repo.git_with_stdin(
        &["update-index", "--index-info"],
        format!("100644 {ours} 2\t*.txt\n100644 {theirs} 3\t*.txt\n").as_bytes(),
    );
    repo.write("*.txt", "ours\n");
    open(&repo)
        .resolve("*.txt".into(), Resolution::Theirs)
        .unwrap();
    assert_eq!(index_entries(&repo, "*.txt"), [format!("{theirs} 0")]);
    assert_eq!(unmerged(&repo).len(), 7, "no other conflict was touched");
}

#[test]
fn a_path_without_a_conflict_is_refused_and_untouched() {
    let repo = seven_kinds();
    repo.write("keep.txt", "edited\n");
    let error = open(&repo)
        .resolve("keep.txt".into(), Resolution::Delete)
        .unwrap_err();
    assert!(
        matches!(error, lycoris_git::GitError::NotFound { .. }),
        "{error:?}"
    );
    assert_eq!(repo.read("keep.txt"), b"edited\n");
}

#[test]
fn during_a_rebase_ours_is_the_onto_side_and_the_sides_say_so() {
    let repo = fixture(DIVERGED);
    repo.run("switch topic\ngit! rebase main");
    let sides = open(&repo).conflict_sides().unwrap().unwrap();
    assert_eq!(
        sides.ours,
        ConflictSide {
            label: "main".into(),
            commit: Some(oid(&repo, "main")),
        }
    );
    assert_eq!(sides.theirs.label, "topic");
    assert_eq!(sides.theirs.commit, Some(oid(&repo, "topic~1")));

    open(&repo)
        .resolve("f.txt".into(), Resolution::Ours)
        .unwrap();
    assert_eq!(repo.read("f.txt"), b"main\n", "ours is main's content");
}

#[test]
fn during_a_merge_ours_is_the_current_branch() {
    let repo = fixture(DIVERGED);
    let outcome = open(&repo)
        .merge(&lycoris_git::MergeRequest {
            theirs: "topic".into(),
            no_ff: false,
            squash: false,
        })
        .unwrap();
    assert!(matches!(outcome, IntegrationOutcome::Stopped { .. }));
    let sides = open(&repo).conflict_sides().unwrap().unwrap();
    assert_eq!(sides.ours.label, "main");
    assert_eq!(sides.theirs.label, "topic");
    assert_eq!(sides.theirs.commit, Some(oid(&repo, "topic")));
    open(&repo)
        .resolve("f.txt".into(), Resolution::Ours)
        .unwrap();
    assert_eq!(repo.read("f.txt"), b"main\n");
}

#[test]
fn during_a_cherry_pick_theirs_is_the_picked_commit() {
    let repo = fixture(DIVERGED);
    let picked = oid(&repo, "topic~1");
    open(&repo).cherry_pick(&[picked], false).unwrap();
    let sides = open(&repo).conflict_sides().unwrap().unwrap();
    assert_eq!(sides.ours.label, "main");
    assert_eq!(
        sides.theirs,
        ConflictSide {
            label: picked.short(7).into(),
            commit: Some(picked),
        }
    );
}

#[test]
fn during_a_revert_theirs_is_named_as_the_revert_of_the_commit() {
    let repo =
        fixture("write f.txt base\ncommit base\nwrite f.txt a\ncommit a\nwrite f.txt b\ncommit b");
    let reverted = oid(&repo, "HEAD~1");
    repo.run("git! revert --no-edit HEAD~1");
    let sides = open(&repo).conflict_sides().unwrap().unwrap();
    assert_eq!(sides.ours.label, "main");
    assert_eq!(
        sides.theirs,
        ConflictSide {
            label: format!("revert of {}", reverted.short(7)).into(),
            commit: Some(reverted),
        }
    );
}

#[test]
fn resolution_work_compares_the_files_with_what_git_left() {
    let repo = fixture(DIVERGED);
    repo.run("switch topic\ngit! rebase main");
    let engine = open(&repo);
    let interrupt = Interrupt::new();
    assert_eq!(
        engine.resolution_work(&interrupt).unwrap(),
        ResolutionWork::Untouched,
        "nothing resolved yet"
    );

    // Marking the file resolved without editing it throws nothing away.
    repo.git(&["add", "f.txt"]);
    assert_eq!(
        engine.resolution_work(&interrupt).unwrap(),
        ResolutionWork::Untouched
    );

    // Editing out the markers is the work aborting would lose.
    repo.write("f.txt", "resolved\n");
    assert_eq!(
        engine.resolution_work(&interrupt).unwrap(),
        ResolutionWork::Changed {
            paths: vec!["f.txt".into()]
        }
    );
    // git agrees: these are "changes you've made so far to resolve textual conflicts".
    assert_eq!(repo.git(&["diff", "--name-only", "AUTO_MERGE"]), "f.txt\n");
}

#[test]
fn resolution_work_is_unknown_when_git_kept_nothing_to_compare_with() {
    // A rebase stopped by a failing `exec` step merged nothing, so git wrote no AUTO_MERGE.
    let repo = fixture(
        "write f.txt base\ncommit base\nwrite f.txt a\ncommit a\ngit! rebase --exec false HEAD~1",
    );
    assert!(matches!(
        open(&repo).operation().unwrap(),
        Operation::Rebase { .. }
    ));
    assert_eq!(
        open(&repo).resolution_work(&Interrupt::new()).unwrap(),
        ResolutionWork::Unknown
    );
}

#[test]
fn there_are_no_sides_without_an_operation() {
    let repo = fixture(DIVERGED);
    assert_eq!(open(&repo).operation().unwrap(), Operation::None);
    assert_eq!(open(&repo).conflict_sides().unwrap(), None);
}

#[test]
fn markers_are_detected_until_resolved() {
    let repo = fixture(DIVERGED);
    repo.run("git! merge topic");
    let engine = open(&repo);
    assert!(engine.has_conflict_markers("f.txt".into()).unwrap());
    assert!(!engine.has_conflict_markers("h.txt".into()).unwrap());
    assert!(!engine.has_conflict_markers("missing.txt".into()).unwrap());

    repo.write("f.txt", "both\n");
    assert!(!engine.has_conflict_markers("f.txt".into()).unwrap());
    engine
        .resolve("f.txt".into(), Resolution::MarkResolved)
        .unwrap();
    assert!(!engine.has_conflict_markers("f.txt".into()).unwrap());
}

#[test]
fn a_custom_marker_size_is_honoured() {
    let repo = fixture(&format!(
        "{DIVERGED}\nwrite .gitattributes f.txt conflict-marker-size=10\ncommit attributes"
    ));
    repo.run("git! merge topic");
    let contents = String::from_utf8(repo.read("f.txt")).unwrap();
    assert!(contents.contains("<<<<<<<<<< "), "{contents}");
    assert!(open(&repo).has_conflict_markers("f.txt".into()).unwrap());

    // Seven-character markers are not markers in a file whose size is ten.
    repo.write("f.txt", "<<<<<<< ours\nx\n=======\ny\n>>>>>>> theirs\n");
    assert!(!open(&repo).has_conflict_markers("f.txt".into()).unwrap());
}

#[test]
fn a_path_outside_the_working_directory_is_refused() {
    let repo = fixture(DIVERGED);
    assert!(
        open(&repo)
            .has_conflict_markers("../outside".into())
            .is_err()
    );
}

#[test]
fn the_batched_marker_check_agrees_with_the_single_one_and_keeps_the_order() {
    // `wide.txt` uses ten-character markers, so its seven-character block is not a conflict,
    // while `narrow.txt` keeps the default.
    let repo = fixture(&format!(
        "{DIVERGED}\nwrite .gitattributes wide.txt conflict-marker-size=10\ncommit attributes"
    ));
    let block = "<<<<<<< ours\nx\n=======\ny\n>>>>>>> theirs\n";
    repo.write("narrow.txt", block);
    repo.write("wide.txt", block);
    repo.write("dir/also.txt", block);
    repo.write("clean.txt", "nothing here\n");
    let engine = open(&repo);
    let paths: Vec<bstr::BString> = [
        "dir/also.txt",
        "clean.txt",
        "wide.txt",
        "missing.txt",
        "narrow.txt",
    ]
    .into_iter()
    .map(Into::into)
    .collect();

    let marked = engine
        .files_with_conflict_markers(&paths, &Interrupt::new())
        .unwrap();

    assert_eq!(marked, ["dir/also.txt", "narrow.txt"]);
    for path in &paths {
        assert_eq!(
            marked.contains(path),
            engine.has_conflict_markers(path.as_ref()).unwrap(),
            "{path}"
        );
    }
    assert_eq!(
        engine
            .files_with_conflict_markers(&[], &Interrupt::new())
            .unwrap(),
        Vec::<bstr::BString>::new()
    );
    assert!(
        engine
            .files_with_conflict_markers(&["../outside".into()], &Interrupt::new())
            .is_err()
    );
}

/// A staged symlink is a link, not the file it points at. Read through, a
/// link to a directory failed the whole Continue check (so the leftover-marker warning was
/// skipped) and a link to `/dev/zero` read forever. Only regular files are looked into.
#[test]
fn links_and_special_files_hold_no_markers_and_never_stop_the_check() {
    let repo = fixture(DIVERGED);
    let block = "<<<<<<< ours\nx\n=======\ny\n>>>>>>> theirs\n";
    repo.write("narrow.txt", block);
    repo.write("folder/inside.txt", block);
    for (link, target) in [
        ("to-folder", "folder"),
        ("to-zero", "/dev/zero"),
        ("to-narrow", "narrow.txt"),
    ] {
        std::os::unix::fs::symlink(target, repo.path().join(link)).unwrap();
    }
    let engine = open(&repo);
    let paths: Vec<bstr::BString> = [
        "to-folder",
        "to-zero",
        "to-narrow",
        "narrow.txt/under-a-file",
        "narrow.txt",
    ]
    .into_iter()
    .map(Into::into)
    .collect();

    // A guard: a read through `/dev/zero` would never end.
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        sender
            .send(engine.files_with_conflict_markers(&paths, &Interrupt::new()))
            .ok();
    });
    let marked = receiver
        .recv_timeout(std::time::Duration::from_secs(30))
        .expect("the check returns")
        .unwrap();
    assert_eq!(marked, ["narrow.txt"]);
}

/// The conflicted `f.txt` of a `DIVERGED` merge, read for the editor.
fn read_merge_conflict(repo: &TestRepo) -> lycoris_git::ConflictText {
    match open(repo).read_conflict("f.txt".into()).unwrap() {
        ConflictRead::Text(text) => text,
        other => panic!("expected the conflict's text, got {other:?}"),
    }
}

#[test]
fn the_editor_reads_the_blocks_git_wrote_with_the_attribute_marker_size() {
    let repo = fixture(&format!(
        "{DIVERGED}\nwrite .gitattributes f.txt conflict-marker-size=10\ncommit attributes"
    ));
    repo.run("git! merge topic");
    let text = read_merge_conflict(&repo);
    assert_eq!(text.source(), repo.read("f.txt").as_slice());
    let [block] = text.blocks() else {
        panic!("one block expected, got {:?}", text.blocks());
    };
    assert_eq!(block.ours_label, "HEAD");
    assert_eq!(block.theirs_label, "topic");
    assert_eq!(text.render(&[BlockChoice::Theirs]), "topic\n");
}

#[test]
fn saving_a_resolution_stages_exactly_the_result() {
    let repo = fixture(DIVERGED);
    repo.run("git! merge topic");
    let text = read_merge_conflict(&repo);
    let resolved = text.render(&[BlockChoice::TheirsThenOurs]);
    let outcome = open(&repo)
        .save_resolution("f.txt".into(), text.source(), &resolved)
        .unwrap();
    assert_eq!(outcome, SaveOutcome::Saved);
    assert_eq!(repo.read("f.txt"), resolved.as_slice());
    assert_eq!(
        repo.git(&["show", ":f.txt"]).as_bytes(),
        resolved.as_slice()
    );
    let status = porcelain_status(repo.path());
    let entry = status.iter().find(|entry| entry.path == "f.txt").unwrap();
    assert_eq!(entry.kind, PorcelainKind::Ordinary);
    assert_eq!(
        entry.xy, "M.",
        "staged as the result, nothing left unstaged"
    );
    assert_eq!(unmerged(&repo), Vec::<String>::new());
    let leftovers: Vec<_> = std::fs::read_dir(repo.path())
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_string_lossy().contains("lycoris"))
        .collect();
    assert!(leftovers.is_empty(), "no staging file left: {leftovers:?}");
}

#[test]
fn saving_keeps_the_file_mode() {
    use std::os::unix::fs::PermissionsExt as _;

    let repo = fixture(DIVERGED);
    repo.run("git! merge topic");
    let path = repo.path().join("f.txt");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    let text = read_merge_conflict(&repo);
    let resolved = text.render(&[BlockChoice::Ours]);
    open(&repo)
        .save_resolution("f.txt".into(), text.source(), &resolved)
        .unwrap();
    let mode = std::fs::metadata(&path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o755);
}

#[test]
fn a_file_changed_since_it_was_read_is_never_overwritten() {
    let repo = fixture(DIVERGED);
    repo.run("git! merge topic");
    let text = read_merge_conflict(&repo);
    repo.write("f.txt", "edited elsewhere\n");
    let outcome = open(&repo)
        .save_resolution("f.txt".into(), text.source(), b"mine\n")
        .unwrap();
    assert_eq!(outcome, SaveOutcome::ChangedOnDisk);
    assert_eq!(repo.read("f.txt"), b"edited elsewhere\n");
    assert_eq!(unmerged(&repo), ["f.txt"]);
}

#[test]
fn a_path_resolved_meanwhile_is_neither_read_nor_saved() {
    let repo = fixture(DIVERGED);
    repo.run("git! merge topic");
    let text = read_merge_conflict(&repo);
    open(&repo)
        .resolve("f.txt".into(), Resolution::Ours)
        .unwrap();
    let engine = open(&repo);
    assert_eq!(
        engine.read_conflict("f.txt".into()).unwrap(),
        ConflictRead::NotConflicted
    );
    let before = repo.read("f.txt");
    assert_eq!(
        engine
            .save_resolution("f.txt".into(), text.source(), b"x\n")
            .unwrap(),
        SaveOutcome::NotConflicted
    );
    assert_eq!(repo.read("f.txt"), before);
}

#[test]
fn conflicts_without_editable_text_say_why() {
    let repo = seven_kinds();
    let engine = open(&repo);
    assert_eq!(
        engine.read_conflict("both-deleted.txt".into()).unwrap(),
        ConflictRead::NoFile
    );
    repo.write("both-added.txt", b"bin\0ary\n");
    assert_eq!(
        engine.read_conflict("both-added.txt".into()).unwrap(),
        ConflictRead::Binary
    );
}

#[test]
fn a_side_without_a_final_newline_resolves_without_one() {
    let repo = fixture(
        "printf f.txt a\\nb
         commit base
         switch -c topic
         printf f.txt a\\ntopic
         commit topic
         switch main
         printf f.txt a\\nmain
         commit main",
    );
    repo.run("git! merge topic");
    let text = read_merge_conflict(&repo);
    assert_eq!(text.render(&[BlockChoice::Ours]), "a\nmain");
    assert_eq!(text.render(&[BlockChoice::Theirs]), "a\ntopic");
    assert_eq!(
        text.render(&[BlockChoice::OursThenTheirs]),
        "a\nmain\ntopic"
    );
}

/// Only theirs lacks the final newline, so only the ours resolution keeps one (the
/// stages are told apart, not swapped).
#[test]
fn only_the_side_without_a_final_newline_resolves_without_one() {
    let repo = fixture(
        "printf f.txt a\\nb\\n
         commit base
         switch -c topic
         printf f.txt a\\ntopic
         commit topic
         switch main
         printf f.txt a\\nmain\\n
         commit main",
    );
    repo.run("git! merge topic");
    let text = read_merge_conflict(&repo);
    assert_eq!(text.render(&[BlockChoice::Ours]), "a\nmain\n");
    assert_eq!(text.render(&[BlockChoice::Theirs]), "a\ntopic");
}

/// Through `read_conflict`: a setext heading's `=======` inside ours is settled with the
/// index stages, so each side resolves as `git merge-file` would.
#[test]
fn a_separator_line_inside_a_side_is_settled_by_the_index_stages() {
    let repo = fixture(
        "printf f.txt intro\\n
         commit base
         switch -c topic
         printf f.txt intro\\n\\nNotes\\n-----\\n\\ntheirs\\n
         commit topic
         switch main
         printf f.txt intro\\n\\nChanges\\n=======\\n\\nours\\n
         commit main",
    );
    repo.run("git! merge topic");
    let text = read_merge_conflict(&repo);
    assert!(text.blocks().iter().all(|block| !block.ambiguous));
    let all = |choice: BlockChoice| vec![choice; text.blocks().len()];
    assert_eq!(
        text.render(&all(BlockChoice::Ours)),
        "intro\n\nChanges\n=======\n\nours\n"
    );
    assert_eq!(
        text.render(&all(BlockChoice::Theirs)),
        "intro\n\nNotes\n-----\n\ntheirs\n"
    );
}

// Resolution undo (`OpKind::Resolve`).

#[test]
fn the_resolve_kind_adds_a_name_and_leaves_stored_records_as_they_were() {
    // The names stored before `resolve` existed are unchanged, so every stored record still
    // decodes; `resolve` itself is a new stable name. A resolution names the operation it was
    // made in, which only layout version 2 holds; every other record is still version 1.
    let stored_before: Vec<&str> = OpKind::ALL
        .iter()
        .filter(|kind| **kind != OpKind::Resolve)
        .map(|kind| kind.name())
        .collect();
    assert_eq!(
        stored_before,
        [
            "commit",
            "amend",
            "discard",
            "ignore",
            "branch-create",
            "branch-rename",
            "branch-delete",
            "checkout",
            "stash-pop",
            "stash-drop",
            "stash-apply",
            "tag-create",
            "tag-delete",
            "reset",
            "fast-forward",
            "merge",
            "rebase",
            "history-edit",
            "cherry-pick",
            "revert",
            // Added after `resolve`, new stable names of their own.
            "move-commits",
            "restore-file",
            "apply-patch",
            "stage",
            "undo",
            "restore",
        ]
    );
    assert_eq!(OpKind::Resolve.name(), "resolve");

    let repo = fixture(DIVERGED);
    repo.run("git! merge topic");
    let engine = open(&repo);
    let scope = CaptureScope::new().with_paths(PathScope::Paths(vec!["f.txt".into()]));
    let mut record = engine.capture(OpKind::Resolve, &scope).unwrap();
    engine.finish_capture(&mut record).unwrap();
    assert_eq!(
        record.made_in,
        Some(OperationId::Merge {
            heads: vec![oid(&repo, "topic")]
        }),
        "the resolution names the merge it was made in"
    );
    let bytes = record.encode();
    assert_eq!(&bytes[..5], b"LYOP\x02");
    assert_eq!(OpRecord::decode(&bytes).unwrap(), record);

    // Without the operation the same record is version 1, byte for byte the version 2 bytes
    // minus the trailing field: what builds before it wrote and read.
    let older = OpRecord {
        made_in: None,
        ..record.clone()
    };
    let older_bytes = older.encode();
    assert_eq!(&older_bytes[..5], b"LYOP\x01");
    assert_eq!(older_bytes[5..], bytes[5..older_bytes.len()]);
    assert_eq!(OpRecord::decode(&older_bytes).unwrap(), older);
    let mut commit = engine
        .capture(OpKind::Commit, &CaptureScope::new())
        .unwrap();
    engine.finish_capture(&mut commit).unwrap();
    assert_eq!(commit.made_in, None);
    assert_eq!(
        &commit.encode()[..5],
        b"LYOP\x01",
        "other kinds are unchanged"
    );
    // A resolution that does not name its operation (an older build's) is never undone.
    assert!(matches!(
        engine.plan_undo(&older),
        Err(UndoBlocked::OperationEnded)
    ));

    // A build that predates the kind refuses the entry instead of misreading it: the
    // same bytes with a name it doesn't know.
    let unknown =
        bstr::ByteSlice::replace(bytes.as_slice(), b"\x07\0\0\0resolve", b"\x07\0\0\0resolvx");
    assert_ne!(unknown, bytes);
    assert_eq!(
        OpRecord::decode(&unknown),
        Err(OplogDecodeError::Invalid { what: "kind" })
    );
}

#[test]
fn a_resolution_mid_merge_is_undone_with_its_stages_and_hand_edits() {
    let repo = fixture(DIVERGED);
    repo.run("git! merge topic");
    let mut edited = repo.read("f.txt");
    edited.extend_from_slice(b"hand edit\n");
    repo.write("f.txt", &edited);
    let engine = open(&repo);
    let scope = CaptureScope::new().with_paths(PathScope::Paths(vec!["f.txt".into()]));
    let mut record = engine.capture(OpKind::Resolve, &scope).unwrap();
    engine.resolve("f.txt".into(), Resolution::Theirs).unwrap();
    engine.finish_capture(&mut record).unwrap();
    assert_eq!(repo.read("f.txt"), b"topic\n");
    assert_eq!(unmerged(&repo), [] as [String; 0]);

    let plan = engine
        .plan_undo(&record)
        .expect("a resolution is undone while the merge is in progress");
    engine.run_undo(&plan).unwrap();
    assert_eq!(repo.read("f.txt"), edited);
    assert_eq!(unmerged(&repo), ["f.txt"], "the conflict stages are back");
    assert!(matches!(
        engine.operation().unwrap(),
        Operation::Merge { .. }
    ));
}

#[test]
fn a_resolution_is_undone_only_inside_the_merge_it_was_made_in() {
    let repo = fixture(DIVERGED);
    repo.run("git! merge topic");
    let engine = open(&repo);
    let scope = CaptureScope::new().with_paths(PathScope::Paths(vec!["f.txt".into()]));
    let mut record = engine.capture(OpKind::Resolve, &scope).unwrap();
    engine.resolve("f.txt".into(), Resolution::Ours).unwrap();
    engine.finish_capture(&mut record).unwrap();

    // Rewording the prepared message keeps it the same merge.
    std::fs::write(
        repo.path().join(".git/MERGE_MSG"),
        "Merge topic: reworded\n",
    )
    .unwrap();
    assert!(engine.plan_undo(&record).is_ok(), "same merge, new message");

    // Once the merge is aborted, the file and index equal the record's "after" again, but the
    // conflict belonged to the merge: the undo is refused, nothing is written.
    repo.git(&["merge", "--abort"]);
    assert!(matches!(
        engine.plan_undo(&record),
        Err(UndoBlocked::OperationEnded)
    ));

    // Neither is it undone inside another merge of other commits.
    repo.run("switch topic\nwrite g.txt more\ncommit more\nswitch main\ngit! merge topic");
    assert!(matches!(
        engine.operation().unwrap(),
        Operation::Merge { .. }
    ));
    assert!(matches!(
        engine.plan_undo(&record),
        Err(UndoBlocked::OperationEnded)
    ));
}

// The external merge tool.

#[test]
fn a_merge_tool_that_succeeds_resolves_and_stages_the_file() {
    let repo = fixture(DIVERGED);
    repo.run("git! merge topic");
    repo.git(&[
        "config",
        "mergetool.fake.cmd",
        r#"printf 'by the tool\n' > "$MERGED""#,
    ]);
    repo.git(&["config", "mergetool.fake.trustExitCode", "true"]);
    let outcome = open(&repo)
        .run_merge_tool("fake", "f.txt".into(), &Interrupt::new())
        .unwrap();
    assert_eq!(outcome, MergeToolOutcome::Resolved);
    assert_eq!(repo.read("f.txt"), b"by the tool\n");
    assert_eq!(repo.git(&["show", ":f.txt"]), "by the tool\n");
    assert_eq!(unmerged(&repo), [] as [String; 0]);
    assert!(
        !repo.path().join("f.txt.orig").exists(),
        "no backup is left next to the file"
    );
}

#[test]
fn a_merge_tool_that_fails_or_is_unknown_leaves_the_conflict_and_says_why() {
    let repo = fixture(DIVERGED);
    repo.run("git! merge topic");
    repo.git(&[
        "config",
        "mergetool.broken.cmd",
        "echo the tool crashed >&2; exit 3",
    ]);
    repo.git(&["config", "mergetool.broken.trustExitCode", "true"]);
    let engine = open(&repo);
    let conflicted = repo.read("f.txt");

    let MergeToolOutcome::Unresolved { code, message } = engine
        .run_merge_tool("broken", "f.txt".into(), &Interrupt::new())
        .unwrap()
    else {
        panic!("the failed tool resolved nothing");
    };
    assert_ne!(code, Some(0));
    assert!(message.is_some(), "git's report of the failure is kept");
    assert_eq!(repo.read("f.txt"), conflicted);
    assert_eq!(unmerged(&repo), ["f.txt"]);

    let MergeToolOutcome::Unresolved { message, .. } = engine
        .run_merge_tool("no-such-tool", "f.txt".into(), &Interrupt::new())
        .unwrap()
    else {
        panic!("an unknown tool resolved nothing");
    };
    let message = message.unwrap();
    assert!(message.to_str_lossy().contains("no-such-tool"), "{message}");
    assert_eq!(unmerged(&repo), ["f.txt"]);
    assert_eq!(
        engine
            .run_merge_tool("broken", "h.txt".into(), &Interrupt::new())
            .unwrap(),
        MergeToolOutcome::NotConflicted,
        "a file without a conflict starts no tool"
    );
}
