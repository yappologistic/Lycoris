//! Property tests that generalise the git engine bugs fixed so far:
//! each example regression test pins one input, these
//! cover the class of inputs the fix belongs to, with git as the oracle wherever git has an
//! answer.
//!
//! Case counts are small so the suite stays fast; `PROPTEST_CASES=<n>` raises every property
//! here for a long fuzz run. Failures are not persisted to files: a counterexample worth keeping
//! becomes an ignored example test below the properties.

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use bstr::{BString, ByteSlice as _};
use lycoris_git::{
    BlockChoice, BlockSide, CaptureScope, CarryChanges, Change, CheckoutOutcome, CheckoutTarget,
    ConflictKind, ConflictText, DiffRequest, DiffTarget, Discard, GitError, Interrupt, OpKind,
    OpRecord, Suggestion, apply_to_text, display_safe, parse_overwritten, suggestion_block,
    suggestions_in,
};
use lycoris_testkit::{PorcelainKind, TestRepo, porcelain_status};
use proptest::prelude::*;
use proptest::test_runner::Config;

use crate::support::open;

/// `default` cases, or `PROPTEST_CASES` when set; no failure files.
#[expect(
    clippy::disallowed_methods,
    reason = "`PROPTEST_CASES` is proptest's own knob for a longer run, read by its tests"
)]
fn config(default: u32) -> Config {
    let cases = std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default);
    Config {
        cases,
        failure_persistence: None,
        max_shrink_iters: 512,
        ..Config::default()
    }
}

// ---------------------------------------------------------------------------------------------
// File names
// ---------------------------------------------------------------------------------------------

/// A file name built from pieces that once broke path handling: glob characters and pathspec
/// magic, a lone `-` (`git diff` read it as stdin), quotes,
/// backslashes, tabs and newlines (git C-quotes those), spaces and non-ASCII text.
fn name() -> impl Strategy<Value = String> {
    let piece = prop_oneof![
        Just("a"),
        Just("b"),
        Just("sp ace"),
        Just("*"),
        Just("?"),
        Just("[ab]"),
        Just(":(top)x"),
        Just(":!y"),
        Just("-"),
        Just("-n"),
        Just("\"q\""),
        Just("back\\slash"),
        Just("tab\tbed"),
        Just("new\nline"),
        Just("ünï"),
        Just("日本"),
        Just("#h"),
        Just("x.txt"),
    ];
    prop::collection::vec(piece, 1..3).prop_map(|pieces| pieces.concat())
}

/// Two to five distinct names.
fn names() -> impl Strategy<Value = Vec<String>> {
    prop::collection::btree_set(name(), 2..6).prop_map(|set| set.into_iter().collect())
}

/// `git --literal-pathspecs <args> -- <path>`: the fixture's own commands must not glob either.
fn git_path(repo: &TestRepo, args: &[&str], path: &str) {
    let mut all = vec!["--literal-pathspecs"];
    all.extend_from_slice(args);
    all.extend_from_slice(&["--", path]);
    repo.git(&all);
}

fn commit_all(repo: &TestRepo, message: &str) {
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-q", "--allow-empty", "-m", message]);
}

// ---------------------------------------------------------------------------------------------
// Status against `git status --porcelain=v2 -z`
// ---------------------------------------------------------------------------------------------

/// What happens to one file before the status is read.
#[derive(Clone, Copy, Debug)]
enum FileChange {
    Clean,
    Modify,
    Delete,
    StageModify,
    StageThenModify,
    StageDelete,
    Chmod,
    Untracked,
    StageNew,
    StageNewThenModify,
}

impl FileChange {
    fn committed(self) -> bool {
        !matches!(
            self,
            FileChange::Untracked | FileChange::StageNew | FileChange::StageNewThenModify
        )
    }
}

fn file_change() -> impl Strategy<Value = FileChange> {
    prop_oneof![
        Just(FileChange::Clean),
        Just(FileChange::Modify),
        Just(FileChange::Delete),
        Just(FileChange::StageModify),
        Just(FileChange::StageThenModify),
        Just(FileChange::StageDelete),
        Just(FileChange::Chmod),
        Just(FileChange::Untracked),
        Just(FileChange::StageNew),
        Just(FileChange::StageNewThenModify),
    ]
}

/// One status record in porcelain terms: (kind, XY, path, source).
type Record = (char, String, BString, Option<BString>);

fn letter(change: Option<Change>) -> char {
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

/// The engine's status and git's, both as sorted records.
fn both_statuses(repo: &TestRepo) -> (Vec<Record>, Vec<Record>) {
    let status = open(repo).status(&Interrupt::new()).unwrap();
    let mut ours: Vec<Record> = status
        .entries
        .iter()
        .map(|entry| {
            let (kind, xy) = if let Some(conflict) = entry.conflict {
                ('u', conflict_xy(conflict).to_owned())
            } else if entry.worktree == Some(Change::Untracked) {
                ('?', "??".to_owned())
            } else {
                let kind = if entry.renamed_from.is_some() {
                    '2'
                } else {
                    '1'
                };
                (
                    kind,
                    format!("{}{}", letter(entry.index), letter(entry.worktree)),
                )
            };
            (kind, xy, entry.path.clone(), entry.renamed_from.clone())
        })
        .collect();
    let mut git: Vec<Record> = porcelain_status(repo.path())
        .into_iter()
        .map(|entry| {
            let kind = match entry.kind {
                PorcelainKind::Ordinary => '1',
                PorcelainKind::Renamed => '2',
                PorcelainKind::Unmerged => 'u',
                PorcelainKind::Untracked => '?',
                PorcelainKind::Ignored => '!',
            };
            (kind, entry.xy, entry.path, entry.orig_path)
        })
        .collect();
    ours.sort();
    git.sort();
    (ours, git)
}

/// Builds a repository where each name gets its change.
fn repo_with_changes(files: &[(String, FileChange)]) -> TestRepo {
    let repo = TestRepo::new();
    for (name, change) in files {
        if change.committed() {
            repo.write(name, "base\n");
        }
    }
    commit_all(&repo, "base");
    for (name, change) in files {
        let full = repo.path().join(name);
        match change {
            FileChange::Clean => {}
            FileChange::Modify => repo.write(name, "changed\n"),
            FileChange::Delete => std::fs::remove_file(&full).unwrap(),
            FileChange::StageModify => {
                repo.write(name, "staged\n");
                git_path(&repo, &["add"], name);
            }
            FileChange::StageThenModify => {
                repo.write(name, "staged\n");
                git_path(&repo, &["add"], name);
                repo.write(name, "and changed\n");
            }
            FileChange::StageDelete => git_path(&repo, &["rm", "-q"], name),
            FileChange::Chmod => {
                std::fs::set_permissions(&full, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            FileChange::Untracked => repo.write(name, "new\n"),
            FileChange::StageNew => {
                repo.write(name, "new\n");
                git_path(&repo, &["add"], name);
            }
            FileChange::StageNewThenModify => {
                repo.write(name, "new\n");
                git_path(&repo, &["add"], name);
                repo.write(name, "new and changed\n");
            }
        }
    }
    repo
}

proptest! {
    #![proptest_config(config(24))]

    /// `Repository::status` equals `git status --porcelain=v2 -z` for any file names and any
    /// mix of staged, unstaged, new and deleted files.
    ///
    /// Covers: the status read of quoted and non-ASCII paths (the "with space/ünïcode"
    /// example in `status.rs`), the untracked file named `-` that hung reads, and the
    /// fully-staged predicate automatic staging relies on, through the XY letters it is
    /// computed from.
    #[test]
    fn status_matches_git_for_any_names_and_changes(
        files in names().prop_flat_map(|names| {
            let count = names.len();
            (Just(names), prop::collection::vec(file_change(), count))
        }).prop_map(|(names, changes)| names.into_iter().zip(changes).collect::<Vec<_>>())
    ) {
        let repo = repo_with_changes(&files);
        let (ours, git) = both_statuses(&repo);
        prop_assert_eq!(ours, git, "engine (left) vs git status (right)");
    }

    /// Commands that take paths treat each name literally: the diff of one file is that
    /// file's diff, staging one file stages only it, and discarding one file restores only it,
    /// whatever glob characters or pathspec magic the names hold.
    ///
    /// Covers: `Repository::diff` taking paths as pathspecs (`*.txt` matched every text file,
    /// `:(top)` was magic; the fix added `--literal-pathspecs`), the same flag on `commit`, and
    /// "discard only touches paths with changes".
    #[test]
    fn path_commands_take_names_literally(names in names(), pick in any::<prop::sample::Index>()) {
        let repo = TestRepo::new();
        for name in &names {
            repo.write(name, "base\n");
        }
        commit_all(&repo, "base");
        for name in &names {
            repo.write(name, format!("changed {name}\n"));
        }
        let engine = open(&repo);
        let chosen = pick.index(names.len());
        let target = &names[chosen];

        let diff = engine
            .diff(&DiffRequest::new(DiffTarget::Unstaged).paths([target.as_str()]), &Interrupt::new())
            .unwrap();
        let paths: Vec<BString> = diff.files.iter().filter_map(|file| file.path().map(BString::from)).collect();
        prop_assert_eq!(paths, vec![BString::from(target.as_str())], "the diff of one file");

        engine.stage(&[BString::from(target.as_str())]).unwrap();
        let staged: Vec<BString> = porcelain_status(repo.path())
            .into_iter()
            .filter(|entry| !entry.xy.starts_with('.'))
            .map(|entry| entry.path)
            .collect();
        prop_assert_eq!(staged, vec![BString::from(target.as_str())], "staging one file");

        let other = &names[(chosen + 1) % names.len()];
        engine.discard(&Discard::Paths(vec![BString::from(other.as_str())])).unwrap();
        let changed: Vec<BString> = porcelain_status(repo.path()).into_iter().map(|entry| entry.path).collect();
        let mut expected: Vec<BString> = names
            .iter()
            .filter(|name| *name != other)
            .map(|name| BString::from(name.as_str()))
            .collect();
        expected.sort();
        let mut changed = changed;
        changed.sort();
        prop_assert_eq!(changed, expected, "discarding one file leaves the others");
    }
}

// ---------------------------------------------------------------------------------------------
// Discard everything, then undo
// ---------------------------------------------------------------------------------------------

/// The committed files of the discard fixture (a nested directory included).
const TRACKED: [&str; 5] = ["a", "b", "d/x", "d/y", "e/f/g"];
/// Names for untracked files.
const UNTRACKED: [&str; 3] = ["n", "d/n", "u/v"];

/// One change to the discard fixture's working tree or index.
#[derive(Clone, Copy, Debug)]
enum Edit {
    Modify(usize),
    Delete(usize),
    Stage(usize),
    /// The file is deleted and a directory holding one file takes its place, with an ignored
    /// `secret.env` beside it when the flag is set.
    FileToDirectory(usize, bool),
    /// The directory `d` is deleted and a file takes its place.
    DirectoryToFile,
    Chmod(usize),
    Symlink(usize),
    Untracked(usize),
}

fn edit() -> impl Strategy<Value = Edit> {
    let tracked = 0..TRACKED.len();
    prop_oneof![
        tracked.clone().prop_map(Edit::Modify),
        tracked.clone().prop_map(Edit::Delete),
        tracked.clone().prop_map(Edit::Stage),
        (tracked.clone(), any::<bool>())
            .prop_map(|(file, secret)| Edit::FileToDirectory(file, secret)),
        Just(Edit::DirectoryToFile),
        tracked.clone().prop_map(Edit::Chmod),
        tracked.prop_map(Edit::Symlink),
        (0..UNTRACKED.len()).prop_map(Edit::Untracked),
    ]
}

/// Applies `edit` when it still makes sense (an edit of a file that a previous edit removed is
/// skipped).
fn apply_edit(repo: &TestRepo, edit: Edit) {
    let path = |name: &str| repo.path().join(name);
    let is_file = |name: &str| {
        std::fs::symlink_metadata(path(name)).is_ok_and(|metadata| metadata.file_type().is_file())
    };
    match edit {
        Edit::Modify(file) if is_file(TRACKED[file]) => repo.write(TRACKED[file], "changed\n"),
        Edit::Delete(file) if is_file(TRACKED[file]) => {
            std::fs::remove_file(path(TRACKED[file])).unwrap();
        }
        Edit::Stage(file) if is_file(TRACKED[file]) => {
            repo.write(TRACKED[file], "staged\n");
            git_path(repo, &["add"], TRACKED[file]);
        }
        Edit::FileToDirectory(file, secret) if is_file(TRACKED[file]) => {
            std::fs::remove_file(path(TRACKED[file])).unwrap();
            repo.write(&format!("{}/inner", TRACKED[file]), "inner\n");
            if secret {
                repo.write(&format!("{}/secret.env", TRACKED[file]), "token\n");
            }
        }
        Edit::DirectoryToFile if path("d").is_dir() => {
            std::fs::remove_dir_all(path("d")).unwrap();
            repo.write("d", "a file now\n");
        }
        Edit::Chmod(file) if is_file(TRACKED[file]) => {
            std::fs::set_permissions(path(TRACKED[file]), std::fs::Permissions::from_mode(0o755))
                .unwrap();
        }
        Edit::Symlink(file) if is_file(TRACKED[file]) => {
            std::fs::remove_file(path(TRACKED[file])).unwrap();
            std::os::unix::fs::symlink("elsewhere", path(TRACKED[file])).unwrap();
        }
        Edit::Untracked(file) => {
            let name = UNTRACKED[file];
            let parent_is_file = Path::new(name)
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .is_some_and(|parent| path(&parent.to_string_lossy()).is_file());
            if !parent_is_file && !path(name).exists() {
                repo.write(name, "untracked\n");
            }
        }
        _ => {}
    }
}

/// Whether `name` is one of the ignored `*.env` files (`.gitignore` of the discard property).
fn is_env(name: &str) -> bool {
    Path::new(name)
        .extension()
        .is_some_and(|extension| extension == "env")
}

/// Everything a discard and its undo may change: the index and every file (kind, mode,
/// content), ignoring empty directories.
#[derive(Debug, PartialEq, Eq)]
struct WorkState {
    index: String,
    files: BTreeMap<String, (String, Vec<u8>)>,
}

fn work_state(repo: &TestRepo) -> WorkState {
    fn walk(root: &Path, dir: &Path, files: &mut BTreeMap<String, (String, Vec<u8>)>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let relative = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .into_owned();
            if relative == ".git" {
                continue;
            }
            let metadata = std::fs::symlink_metadata(&path).unwrap();
            if metadata.is_symlink() {
                let target = std::fs::read_link(&path).unwrap();
                files.insert(
                    relative,
                    ("link".into(), target.into_os_string().into_encoded_bytes()),
                );
            } else if metadata.is_dir() {
                walk(root, &path, files);
            } else {
                let mode = format!("{:o}", metadata.permissions().mode() & 0o111);
                files.insert(relative, (mode, std::fs::read(&path).unwrap()));
            }
        }
    }
    let mut files = BTreeMap::new();
    walk(repo.path(), repo.path(), &mut files);
    WorkState {
        index: String::from_utf8_lossy(&repo.git_output(&["ls-files", "-s"]).stdout).into_owned(),
        files,
    }
}

proptest! {
    #![proptest_config(config(24))]

    /// For any mix of edits, staged changes, files replaced by directories and back, symlinks
    /// and untracked files: "Discard all changes" either refuses and changes nothing, or leaves
    /// a clean working tree (git status empty) with every ignored file still in place; and
    /// undoing it brings back every file and the index exactly, then redoing it is clean again.
    ///
    /// Covers: discard over a file replaced by a directory, and an undo whose reversal was
    /// lost; discard misreading a path's kind; "discard only touches paths with changes"; and
    /// "discards can be undone".
    #[test]
    fn discard_all_is_clean_and_undo_restores_everything(edits in prop::collection::vec(edit(), 1..7)) {
        let repo = TestRepo::new();
        for name in TRACKED {
            repo.write(name, format!("{name}\n"));
        }
        repo.write(".gitignore", "*.env\n");
        commit_all(&repo, "base");
        for edit in &edits {
            apply_edit(&repo, *edit);
        }
        let before = work_state(&repo);
        let ignored: BTreeMap<_, _> = before.files.iter().filter(|(name, _)| is_env(name)).collect();
        let engine = open(&repo);
        let mut record = engine.capture(OpKind::Discard, &CaptureScope::discard(&Discard::All)).unwrap();
        match engine.discard(&Discard::All) {
            Err(GitError::Refused { .. }) => {
                prop_assert_eq!(work_state(&repo), before, "a refused discard changes nothing");
                return Ok(());
            }
            Err(error) => return Err(TestCaseError::fail(format!("discard failed: {error}"))),
            Ok(_) => {}
        }
        prop_assert_eq!(porcelain_status(repo.path()), Vec::new(), "discard all leaves nothing");
        let after = work_state(&repo);
        // An ignored file is never captured, so no discard may delete it.
        let kept: BTreeMap<_, _> = after.files.iter().filter(|(name, _)| is_env(name)).collect();
        prop_assert_eq!(kept, ignored, "ignored files survive the discard");
        engine.finish_capture(&mut record).unwrap();
        let record = OpRecord::decode(&record.encode()).unwrap();

        let mut undo = engine.capture(OpKind::Undo, &CaptureScope::undo_of(&record)).unwrap();
        let plan = engine.plan_undo(&record).map_err(|blocked| TestCaseError::fail(format!("undo refused: {blocked:?}")))?;
        engine.run_undo(&plan).unwrap();
        engine.finish_capture(&mut undo).unwrap();
        prop_assert_eq!(work_state(&repo), before, "undo restores every file and the index");

        let undo = OpRecord::decode(&undo.encode()).unwrap();
        let redo = engine.plan_undo(&undo).map_err(|blocked| TestCaseError::fail(format!("redo refused: {blocked:?}")))?;
        engine.run_undo(&redo).unwrap();
        prop_assert_eq!(work_state(&repo), after, "redo discards again");
    }
}

// ---------------------------------------------------------------------------------------------
// ConflictText against `git merge-file`
// ---------------------------------------------------------------------------------------------

/// Lines from a small alphabet so versions conflict often, with CRLF lines, blank lines and
/// lines that look like conflict markers of another size.
fn version() -> impl Strategy<Value = Vec<u8>> {
    let line = prop_oneof![
        Just("a"),
        Just("b"),
        Just("c"),
        Just(""),
        Just("a\r"),
        Just("c\r"),
        Just("<<<<<<<<"),
        Just("========"),
        Just(">>>>>>>>"),
        Just("||||||||"),
        Just("<<<<<<<x"),
    ];
    (prop::collection::vec(line, 0..10), any::<bool>()).prop_map(|(lines, final_newline)| {
        let mut text = lines.join("\n");
        if final_newline && !text.is_empty() {
            text.push('\n');
        }
        text.into_bytes()
    })
}

fn merge_file(repo: &TestRepo, flags: &[&str]) -> (BString, i32) {
    let mut args = vec![
        "merge-file",
        "-p",
        "-L",
        "HEAD",
        "-L",
        "base",
        "-L",
        "topic",
    ];
    args.extend_from_slice(flags);
    args.extend_from_slice(&["ours.txt", "base.txt", "theirs.txt"]);
    let output = repo.git_output(&args);
    let code = output.status.code().unwrap();
    assert!(code >= 0, "merge-file failed: {}", output.stderr.as_bstr());
    (output.stdout.into(), code)
}

proptest! {
    #![proptest_config(config(32))]

    /// For any three versions holding CRLF lines, blank lines and lines that look like markers
    /// of a different size, in every conflict style: parsing git's conflicted file and taking
    /// every block one way gives what `git merge-file --ours/--theirs/--union` gives, leaving
    /// it unresolved gives the file back, and each side's text is the file with every block
    /// from that side.
    ///
    /// Covers: line endings and a missing final newline kept, a stray `<<<<<<<+` line fixing
    /// the marker size, and the corpus cases of
    /// `conflict_text.rs`, generalised to lines that resemble markers.
    #[test]
    fn conflict_text_with_marker_like_and_crlf_lines_matches_git(
        base in version(),
        ours in version(),
        theirs in version(),
    ) {
        let repo = TestRepo::new();
        repo.write("base.txt", &base);
        repo.write("ours.txt", &ours);
        repo.write("theirs.txt", &theirs);
        let missing = |side: &[u8]| side.last().is_some_and(|&byte| byte != b'\n');
        for style in [None, Some("--diff3"), Some("--zdiff3")] {
            let flags: Vec<&str> = style.into_iter().collect();
            let (conflicted, conflicts) = merge_file(&repo, &flags);
            let text = ConflictText::parse(conflicted.clone(), 7)
                .with_missing_final_newline(missing(&ours), missing(&theirs));
            prop_assert_eq!(text.blocks().len(), usize::try_from(conflicts).unwrap(), "{:?}: blocks", style);
            let all = |choice: BlockChoice| vec![choice; text.blocks().len()];
            prop_assert_eq!(text.render(&all(BlockChoice::Unresolved)), conflicted, "{:?}: unresolved", style);
            for (choice, favor) in [
                (BlockChoice::Ours, "--ours"),
                (BlockChoice::Theirs, "--theirs"),
                (BlockChoice::OursThenTheirs, "--union"),
            ] {
                let mut favored = flags.clone();
                favored.push(favor);
                let (expected, _) = merge_file(&repo, &favored);
                let rendered = text.render(&all(choice));
                prop_assert_eq!(rendered.as_bstr(), expected.as_bstr(), "{:?}: {}", style, favor);
            }
            prop_assert_eq!(text.side_text(BlockSide::Ours), text.render(&all(BlockChoice::Ours)));
            prop_assert_eq!(text.side_text(BlockSide::Theirs), text.render(&all(BlockChoice::Theirs)));
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Suggestions
// ---------------------------------------------------------------------------------------------

/// A file of up to eight lines, each LF or CRLF, maybe without a final line break.
fn file_text() -> impl Strategy<Value = Vec<u8>> {
    (
        prop::collection::vec(("[a-c ]{0,3}", any::<bool>()), 1..8),
        any::<bool>(),
    )
        .prop_map(|(lines, final_break)| {
            let mut out = Vec::new();
            let count = lines.len();
            for (index, (line, crlf)) in lines.into_iter().enumerate() {
                out.extend_from_slice(line.as_bytes());
                if index + 1 < count || final_break {
                    out.extend_from_slice(if crlf { b"\r\n" } else { b"\n" });
                }
            }
            out
        })
}

/// A body line that is plain prose: never a fence.
fn prose() -> impl Strategy<Value = String> {
    "[a-z >#*-]{0,12}"
}

/// Lines of a suggestion's text, including fences of every length that must not close it.
fn suggested_text() -> impl Strategy<Value = String> {
    let line = prop_oneof![
        Just("x"),
        Just(""),
        Just("```"),
        Just("````"),
        Just("~~~"),
        Just("```suggestion"),
        Just("    ```"),
        Just("a `b` c"),
    ];
    (prop::collection::vec(line, 0..6), any::<bool>()).prop_map(|(lines, final_break)| {
        let mut text = lines.join("\n");
        if final_break {
            text.push('\n');
        }
        text
    })
}

proptest! {
    #![proptest_config(config(256))]

    /// `apply_to_text` replacing any line range with that range's own text gives the file back
    /// byte for byte, CRLF lines and a missing final line break included, when the range's lines
    /// share one line ending; and the result always has the lines before and after the range
    /// untouched.
    ///
    /// Covers: applying a suggestion (line endings follow the replaced lines; a file without
    /// a final newline keeps it so), and the wrong range replaced.
    #[test]
    fn applying_a_suggestion_keeps_everything_outside_its_range(
        contents in file_text(),
        start in any::<prop::sample::Index>(),
        length in any::<prop::sample::Index>(),
        replacement in "[x-z]{0,3}(\n[x-z]{0,3}){0,2}",
    ) {
        let lines: Vec<&[u8]> = contents.split_inclusive(|byte| *byte == b'\n').collect();
        prop_assume!(!lines.is_empty());
        let start = start.index(lines.len());
        let end = start + 1 + length.index(lines.len() - start);
        // Made the replacement lines; the text form here (empty deletes) maps to
        // them as before.
        let suggestion = |replacement: String| Suggestion {
            path: "f".into(),
            start_line: start + 1,
            end_line: end,
            replacement: if replacement.is_empty() {
                Vec::new()
            } else {
                replacement.split('\n').map(str::to_owned).collect()
            },
        };
        let range = &lines[start..end];
        let crlf = range[0].ends_with(b"\r\n");
        let uniform = range.iter().enumerate().all(|(index, line)| {
            line.ends_with(b"\r\n") == crlf || (index + 1 == range.len() && !line.ends_with(b"\n"))
        });
        if uniform {
            let own: Vec<String> = range
                .iter()
                .map(|line| {
                    let line = line.strip_suffix(b"\n").unwrap_or(line);
                    let line = line.strip_suffix(b"\r").unwrap_or(line);
                    String::from_utf8_lossy(line).into_owned()
                })
                .collect();
            // The range's own lines, a lone blank line included (`[""]` keeps one blank line,
            // as the example test below checks).
            let same = apply_to_text(&contents, &Suggestion { replacement: own, ..suggestion(String::new()) });
            prop_assert_eq!(same.as_deref().map(BString::from), Some(BString::from(contents.clone())), "own text is identity");
        }
        let applied = apply_to_text(&contents, &suggestion(replacement)).expect("the range is there");
        let before: Vec<u8> = lines[..start].concat();
        let after: Vec<u8> = lines[end..].concat();
        prop_assert!(applied.starts_with(&before), "the lines before stay");
        prop_assert!(applied.ends_with(&after), "the lines after stay");
    }

    /// Any text, put in a block by `suggestion_block` and surrounded by prose, reads back from
    /// `suggestions_in` as exactly that text (without its final line break): fences inside the
    /// text never close the block early.
    ///
    /// Covers: suggestion blocks (a fence longer than any backtick run inside) and their
    /// rendering, on the round-trip side.
    #[test]
    fn a_suggestion_block_reads_back_as_its_text(
        before in prop::collection::vec(prose(), 0..3),
        text in suggested_text(),
        after in prop::collection::vec(prose(), 0..3),
    ) {
        let mut body = before.join("\n");
        if !body.is_empty() {
            body.push('\n');
        }
        body.push_str(&suggestion_block(&text));
        for line in &after {
            body.push('\n');
            body.push_str(line);
        }
        let expected: Vec<String> = text
            .strip_suffix('\n')
            .unwrap_or(&text)
            .split('\n')
            .map(str::to_owned)
            .collect();
        prop_assert_eq!(suggestions_in(&body), vec![expected]);
    }

    /// `display_safe` leaves no character that hides or reorders text, keeps the character
    /// count, and changes nothing in text without such characters.
    ///
    /// Covers: signer text from the verifier shown unfiltered (a bidi
    /// override in a key's user id could make the verdict beside it read differently).
    #[test]
    fn display_safe_leaves_nothing_that_hides_text(text in "(\\PC|[\u{0}-\u{1f}\u{7f}-\u{9f}\u{200b}-\u{200f}\u{202a}-\u{202e}\u{2066}-\u{2069}\u{2028}\u{2029}\u{feff}\u{2060}\u{61c}]){0,24}") {
        let hides = |c: char| {
            c.is_control()
                || matches!(c, '\u{061C}' | '\u{200B}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}' | '\u{2066}'..='\u{2069}' | '\u{2028}' | '\u{2029}' | '\u{FEFF}')
        };
        let safe = display_safe(&text);
        prop_assert!(!safe.chars().any(hides), "{:?} -> {:?}", text, safe);
        prop_assert_eq!(safe.chars().count(), text.chars().count());
        if !text.chars().any(hides) {
            prop_assert_eq!(safe.as_ref(), text.as_str());
        }
    }
}

proptest! {
    #![proptest_config(config(128))]

    /// A suggestion fence inside another fenced code block is code, not a suggestion: GitHub
    /// renders it as text of the outer block, and applying it would replace lines nobody
    /// suggested.
    ///
    /// Covers a fence inside a fence (open when this was written: `suggestions_in` tracked
    /// only suggestion fences, so a `` ```suggestion `` line inside a four-backtick block
    /// opened one).
    #[test]
    fn a_suggestion_fence_inside_another_code_block_is_not_a_suggestion(
        text in suggested_text(),
        info in "(|rust|md|text)",
    ) {
        let inner = suggestion_block(&text);
        let longest = inner.split(|c| c != '`').map(str::len).max().unwrap_or(0);
        let outer = "`".repeat(longest + 1);
        let body = format!("{outer}{info}\n{inner}\n{outer}\n");
        prop_assert_eq!(suggestions_in(&body), Vec::<Vec<String>>::new());
    }
}

// ---------------------------------------------------------------------------------------------
// Files in the way
// ---------------------------------------------------------------------------------------------

/// What a refused checkout of `main` over local changes named, sorted.
struct Refusal {
    /// What `parse_overwritten` read from git's stderr alone.
    parsed: Vec<BString>,
    /// What the engine's own checkout reported (`CheckoutOutcome::WouldOverwrite`).
    reported: Vec<BString>,
    /// The names changed locally.
    expected: Vec<BString>,
    /// git's stderr.
    stderr: BString,
}

/// Checks out `main` over local changes to some of `names`, with git and with the engine.
fn files_in_the_way(names: &[String], dirty: &[bool]) -> Option<Refusal> {
    let repo = TestRepo::new();
    for name in names {
        repo.write(name, "base\n");
    }
    commit_all(&repo, "base");
    repo.git(&["branch", "-q", "other"]);
    for name in names {
        repo.write(name, "theirs\n");
    }
    commit_all(&repo, "change on main");
    repo.git(&["switch", "-q", "other"]);
    let mut expected: Vec<BString> = Vec::new();
    for (name, dirty) in names
        .iter()
        .zip(dirty.iter().chain(std::iter::repeat(&true)))
    {
        if *dirty {
            repo.write(name, "local\n");
            expected.push(BString::from(name.as_str()));
        }
    }
    if expected.is_empty() {
        return None;
    }
    let output = repo.git_output(&["-c", "core.quotePath=false", "checkout", "main"]);
    assert!(!output.status.success(), "git refused");
    let mut parsed = parse_overwritten(&output.stderr).unwrap_or_default();
    parsed.sort();
    expected.sort();
    let target = CheckoutTarget::Branch(BString::from("main"));
    let mut reported = match open(&repo).checkout(&target, CarryChanges::Carry) {
        Ok(CheckoutOutcome::WouldOverwrite { paths }) => paths,
        other => panic!("the engine's checkout was not refused for files in the way: {other:?}"),
    };
    reported.sort();
    Some(Refusal {
        parsed,
        reported,
        expected,
        stderr: output.stderr.into(),
    })
}

/// [`name`] without the one piece git prints in a way no reader of the text can tell from two
/// paths: a newline.
fn one_line_name() -> impl Strategy<Value = String> {
    name().prop_filter("printed on one line", |name| !name.contains('\n'))
}

proptest! {
    #![proptest_config(config(16))]

    /// When a checkout refuses because local changes would be overwritten, `parse_overwritten`
    /// reads back exactly the files git named, for any file name git prints on one line (glob
    /// characters, backslashes, tabs, spaces, double quotes, non-ASCII text): git prints them
    /// raw, so nothing is unquoted.
    ///
    /// Covers: "refusals always name the files in the way".
    #[test]
    fn the_files_in_the_way_are_read_back_exactly(
        names in prop::collection::btree_set(one_line_name(), 2..6),
        dirty in prop::collection::vec(any::<bool>(), 5),
    ) {
        let names: Vec<String> = names.into_iter().collect();
        if let Some(refusal) = files_in_the_way(&names, &dirty) {
            prop_assert_eq!(&refusal.parsed, &refusal.expected, "stderr: {}", refusal.stderr);
            prop_assert_eq!(&refusal.reported, &refusal.expected, "stderr: {}", refusal.stderr);
        }
    }

    /// The engine's refused checkout names exactly the files in the way for every name, a
    /// name holding a newline included: git prints that one as two lines, and the engine puts
    /// it back together from the status (`Repository::paths_in_the_way`).
    #[test]
    fn the_files_in_the_way_are_read_back_exactly_for_any_name(
        names in names(),
        dirty in prop::collection::vec(any::<bool>(), 5),
    ) {
        if let Some(refusal) = files_in_the_way(&names, &dirty) {
            prop_assert_eq!(&refusal.reported, &refusal.expected, "stderr: {}", refusal.stderr);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Counterexamples kept as examples
// ---------------------------------------------------------------------------------------------

/// Shrunk by `applying_a_suggestion_keeps_everything_outside_its_range`: a suggestion that keeps
/// one blank line as it is deleted it while an empty replacement meant "delete". GitHub tells
/// the two apart (an empty block deletes, a block with one empty line keeps a blank line).
/// Written as an ignored reproduction; the fix (replacement as lines, `[""]` one blank line)
/// landed in parallel and this passes now.
#[test]
fn replacing_a_blank_line_with_a_blank_line_keeps_it() {
    let suggestion = Suggestion {
        path: "f".into(),
        start_line: 1,
        end_line: 1,
        replacement: vec![String::new()],
    };
    assert_eq!(
        apply_to_text(b"\n", &suggestion).as_deref(),
        Some(&b"\n"[..])
    );
}

/// Shrunk by `the_files_in_the_way_are_read_back_exactly_for_any_name`: git 2.56 prints the
/// paths of "Your local changes to the following files would be overwritten" raw, under any
/// `core.quotePath` and with a double quote in the name, so a file named `"q"` read back as
/// `q` while `parse_overwritten` unquoted every listed path. Listed paths are now taken as
/// printed.
#[test]
fn a_file_named_in_double_quotes_is_named_as_it_is() {
    let names = ["\"q\"".to_owned(), "a".to_owned()];
    let refusal = files_in_the_way(&names, &[true, false]).unwrap();
    assert_eq!(
        refusal.parsed, refusal.expected,
        "stderr: {}",
        refusal.stderr
    );
    assert_eq!(
        refusal.reported, refusal.expected,
        "stderr: {}",
        refusal.stderr
    );
}

/// The other shape that property shrank to: a name holding a newline is printed as two lines,
/// which read as one path (`new`) and ended the list, losing the files after it. The engine's
/// checkout now puts the name back together from the status and keeps the rest.
#[test]
fn a_file_named_with_a_newline_is_named_whole_with_the_files_after_it() {
    let names = ["new\nline".to_owned(), "z".to_owned()];
    let refusal = files_in_the_way(&names, &[true, true]).unwrap();
    assert_ne!(
        refusal.parsed, refusal.expected,
        "the text alone cannot say"
    );
    assert_eq!(
        refusal.reported, refusal.expected,
        "stderr: {}",
        refusal.stderr
    );
}
