//! Actions on very many files give git a list instead of path arguments. They must leave the
//! index, the status and the files exactly as the same action in portions too small for a
//! list, which goes git's usual way.

use std::os::unix::fs::PermissionsExt as _;

use bstr::BString;
use lycoris_git::{Discard, GitError, Interrupt, Repository, Status, command_log};
use lycoris_testkit::TestRepo;
use proptest::prelude::*;

use crate::oplog::state;
use crate::support::open;

/// Enough ordinary files for a list on every way: whatever is done, more than 500 of them are
/// staged, changed in the working tree, and in `HEAD`.
const FILLER: usize = 900;

/// The names whose states vary. Two are in one directory, and one is a pattern to git.
const NAMES: [&str; 6] = [
    "plain",
    "in/one",
    "in/two",
    "with space\nand line",
    "*",
    ":(top)x",
];

/// What is at a name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Content {
    Nothing,
    First,
    Second,
    Executable,
    Link,
    /// A directory with one file.
    Directory,
}

fn content() -> impl Strategy<Value = Content> {
    prop_oneof![
        2 => Just(Content::Nothing),
        3 => Just(Content::First),
        3 => Just(Content::Second),
        1 => Just(Content::Executable),
        1 => Just(Content::Link),
        1 => Just(Content::Directory),
    ]
}

/// The contents of one name in `HEAD`, the index and the working tree.
type Slot = (Content, Content, Content);

#[derive(Clone, Copy, Debug)]
enum Action {
    Stage,
    Unstage,
    DiscardPaths,
    DiscardUnstaged,
    DiscardAll,
}

fn put(repo: &TestRepo, name: &str, content: Content) {
    let path = repo.path().join(name);
    if path.is_dir() && !path.is_symlink() {
        std::fs::remove_dir_all(&path).unwrap();
    } else if path.symlink_metadata().is_ok() {
        std::fs::remove_file(&path).unwrap();
    }
    // Shared between names, so that git finds renames.
    let text = |which: &str| format!("{which} {}\nline\nline\nline\n", name.len() % 3);
    match content {
        Content::Nothing => {}
        Content::First => repo.write(name, text("first")),
        Content::Second => repo.write(name, text("second")),
        Content::Executable => {
            repo.write(name, text("first"));
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        Content::Link => {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::os::unix::fs::symlink("somewhere", &path).unwrap();
        }
        Content::Directory => repo.write(&format!("{name}/inside"), text("first")),
    }
}

fn filler(index: usize) -> String {
    format!("filler/{}/{index}.txt", index % 7)
}

/// A repository with `slots` at [`NAMES`] and [`FILLER`] ordinary files in many states.
fn repository(slots: &[Slot]) -> TestRepo {
    let repo = TestRepo::script("write keep.txt x\ncommit first");
    let write = |kinds: &[usize], text: &str| {
        for index in (0..FILLER).filter(|index| kinds.contains(&(index % 8))) {
            repo.write(&filler(index), format!("{text} {index}\n"));
        }
    };
    write(&[0, 1, 2, 3, 4, 7], "head");
    for (name, slot) in NAMES.iter().zip(slots) {
        put(&repo, name, slot.0);
    }
    repo.git(&["add", "--all"]);
    repo.git(&["commit", "--quiet", "--message", "many"]);
    write(&[0, 1, 2, 3, 4, 5], "index");
    for (name, slot) in NAMES.iter().zip(slots) {
        put(&repo, name, slot.1);
    }
    repo.git(&["add", "--all"]);
    write(&[0, 1, 2, 3, 5, 6], "worktree");
    for index in (0..FILLER).filter(|index| matches!(index % 8, 4 | 7)) {
        std::fs::remove_file(repo.path().join(filler(index))).unwrap();
    }
    for (name, slot) in NAMES.iter().zip(slots) {
        put(&repo, name, slot.2);
    }
    repo
}

/// The paths the action takes in `status`, as the app gives them.
fn paths_of(action: Action, status: &Status) -> Vec<BString> {
    status
        .entries
        .iter()
        .filter(|entry| match action {
            Action::Stage | Action::DiscardUnstaged => entry.worktree.is_some(),
            Action::Unstage => entry.index.is_some(),
            Action::DiscardPaths | Action::DiscardAll => true,
        })
        .map(|entry| entry.path.clone())
        .collect()
}

fn run(engine: &Repository, action: Action, paths: Vec<BString>) -> Result<(), GitError> {
    match action {
        Action::Stage => engine.stage(&paths),
        Action::Unstage => engine.unstage(&paths),
        Action::DiscardPaths => engine.discard(&Discard::Paths(paths)).map(drop),
        Action::DiscardUnstaged => engine.discard(&Discard::Unstaged(paths)).map(drop),
        Action::DiscardAll => engine.discard(&Discard::All).map(drop),
    }
}

/// What git still lists of the kind of change that `action` was to end; nothing when it did.
fn left_over(action: Action, repo: &TestRepo) -> String {
    match action {
        Action::Stage => {
            repo.git(&["diff", "--name-only"])
                + &repo.git(&["ls-files", "--others", "--exclude-standard"])
        }
        Action::Unstage => repo.git(&["diff", "--cached", "--name-only"]),
        Action::DiscardPaths | Action::DiscardAll => repo.git(&["status", "--porcelain"]),
        // Leaves a file whose place a directory took: only the comparison can tell.
        Action::DiscardUnstaged => String::new(),
    }
}

/// Runs `action` at once in one repository and in portions in another that `make` built the
/// same way, and compares what is left. Returns the commands the one at once ran.
fn compare(action: Action, make: impl Fn() -> TestRepo) -> Result<Vec<String>, TestCaseError> {
    let (at_once, in_portions) = (make(), make());
    prop_assert_eq!(state(&at_once), state(&in_portions), "built the same way");
    let engine = open(&at_once);
    let mut paths = paths_of(action, &engine.status(&Interrupt::new()).unwrap());
    // The app can give them in any order; a tree view lists folders first.
    paths.reverse();
    prop_assert!(paths.len() >= 500, "{} paths are too few", paths.len());

    let since = command_log().recorded();
    let result = run(&engine, action, paths.clone());
    let commands = command_log()
        .entries()
        .into_iter()
        .filter(|entry| entry.sequence > since)
        .map(|entry| entry.line)
        .collect();

    let (fillers, named): (Vec<BString>, Vec<BString>) = paths
        .into_iter()
        .partition(|path| path.starts_with(b"filler/"));
    // `All` has no portions; giving every path is the same.
    let small = match action {
        Action::DiscardAll => Action::DiscardPaths,
        action => action,
    };
    let engine = open(&in_portions);
    let mut expected = if named.is_empty() {
        Ok(())
    } else {
        run(&engine, small, named)
    };
    if expected.is_ok() {
        for portion in fillers.chunks(100) {
            expected = expected.and(run(&engine, small, portion.to_vec()));
        }
    }
    if result.is_err() {
        prop_assert!(expected.is_err(), "{:?}", result);
        return Ok(commands);
    }
    prop_assert_eq!(left_over(action, &at_once), "");
    if matches!(action, Action::DiscardUnstaged) {
        prop_assert!(expected.is_ok(), "{:?}", expected);
    }
    // git's own way fails for some that a list can do, such as unstaging a file and a
    // directory that has taken its name in the index.
    if expected.is_ok() {
        prop_assert_eq!(state(&at_once), state(&in_portions));
        prop_assert_eq!(
            at_once.git(&["status", "--porcelain=v2", "-z"]),
            in_portions.git(&["status", "--porcelain=v2", "-z"])
        );
    }
    Ok(commands)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(8))]

    #[test]
    fn many_files_at_once_end_as_in_portions(
        slots in prop::collection::vec((content(), content(), content()), NAMES.len()),
        action in prop_oneof![
            Just(Action::Stage),
            Just(Action::Unstage),
            Just(Action::DiscardPaths),
            Just(Action::DiscardUnstaged),
            Just(Action::DiscardAll),
        ],
    ) {
        compare(action, || repository(&slots))?;
    }
}

const ACTIONS: [Action; 5] = [
    Action::Stage,
    Action::Unstage,
    Action::DiscardPaths,
    Action::DiscardUnstaged,
    Action::DiscardAll,
];

fn uses_a_list(commands: &[String]) -> bool {
    let list = |line: &String| {
        line.contains("update-index --add")
            || line.contains("--index-info")
            || line.contains("checkout-index")
    };
    commands.iter().any(list)
}

#[test]
fn many_ordinary_files_go_as_a_list() {
    for action in ACTIONS {
        let commands = compare(action, || repository(&[])).unwrap();
        assert!(uses_a_list(&commands), "{action:?}: {commands:?}");
        assert!(
            !commands.iter().any(|line| line.contains("pathspec")),
            "{action:?}: {commands:?}"
        );
    }
}

/// The files come back as the `.gitattributes` that comes back with them says, not as the
/// discarded one did.
#[test]
fn discarded_attributes_do_not_apply_to_what_is_discarded_with_them() {
    for action in [
        Action::DiscardPaths,
        Action::DiscardUnstaged,
        Action::DiscardAll,
    ] {
        let commands = compare(action, || {
            let repo = TestRepo::new();
            repo.write(".gitattributes", "*.md text\n");
            for index in 0..FILLER {
                repo.write(&filler(index), "one\ntwo\n");
            }
            repo.git(&["add", "--all"]);
            repo.git(&["commit", "--quiet", "--message", "many"]);
            repo.write(".gitattributes", "*.txt text eol=crlf\n");
            for index in 0..FILLER {
                repo.write(&filler(index), "changed\n");
            }
            repo
        })
        .unwrap();
        assert!(uses_a_list(&commands), "{action:?}: {commands:?}");
    }
}

/// A file that cannot be written ends the discard with what was staged still in the index.
#[test]
fn a_discard_that_fails_keeps_what_was_staged() {
    for action in [Action::DiscardPaths, Action::DiscardAll] {
        let repo = TestRepo::new();
        repo.write(".gitattributes", "*.txt filter=broken\n");
        for index in 0..FILLER {
            repo.write(&filler(index), "one\n");
        }
        repo.git(&["add", "--all"]);
        repo.git(&["commit", "--quiet", "--message", "many"]);
        for index in 0..FILLER {
            repo.write(&filler(index), "staged\n");
        }
        repo.git(&["add", "--all"]);
        repo.git(&["config", "filter.broken.clean", "cat"]);
        repo.git(&["config", "filter.broken.smudge", "false"]);
        repo.git(&["config", "filter.broken.required", "true"]);
        let staged = repo.git(&["ls-files", "--stage"]);
        let engine = open(&repo);
        let paths = paths_of(action, &engine.status(&Interrupt::new()).unwrap());

        let since = command_log().recorded();
        run(&engine, action, paths).unwrap_err();
        let commands: Vec<String> = command_log()
            .entries()
            .into_iter()
            .filter(|entry| entry.sequence > since)
            .map(|entry| entry.line)
            .collect();
        assert!(uses_a_list(&commands), "{action:?}: {commands:?}");
        assert_eq!(repo.git(&["ls-files", "--stage"]), staged, "{action:?}");
    }
}

/// Before the first commit there is nothing to go back to.
#[test]
fn many_files_are_unstaged_before_the_first_commit() {
    let commands = compare(Action::Unstage, || {
        let repo = TestRepo::new();
        for index in 0..FILLER {
            repo.write(&filler(index), "new\n");
        }
        repo.git(&["add", "--all"]);
        repo
    })
    .unwrap();
    assert!(uses_a_list(&commands), "{commands:?}");
}

/// Makes a repository unusual.
type Change<'a> = &'a dyn Fn(&TestRepo);

/// What a list cannot do as git's own commands do keeps going their way.
#[test]
fn unusual_repositories_do_not_use_a_list() {
    let sparse = |repo: &TestRepo| {
        repo.git(&["update-index", "--skip-worktree", "keep.txt"]);
    };
    let ignore_case = |repo: &TestRepo| {
        repo.git(&["config", "core.ignoreCase", "true"]);
    };
    let conflict = |repo: &TestRepo| {
        let blob = repo.rev_parse("HEAD:keep.txt");
        let entries = format!("100644 {blob} 1\tboth\n100644 {blob} 2\tboth\n");
        repo.git_with_stdin(&["update-index", "--index-info"], entries.as_bytes());
    };
    let hook = |repo: &TestRepo| {
        let hook = repo.path().join(".git/hooks/post-checkout");
        std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
        std::fs::write(&hook, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    let kinds: [(&str, Change<'_>); 4] = [
        ("hook", &hook),
        ("sparse", &sparse),
        ("case", &ignore_case),
        ("conflict", &conflict),
    ];
    for (kind, change) in kinds {
        for action in ACTIONS {
            // One discard is enough, and a conflict is neither staged nor unstaged.
            if matches!(action, Action::DiscardPaths | Action::DiscardUnstaged)
                || (matches!(kind, "conflict" | "hook") && !matches!(action, Action::DiscardAll))
            {
                continue;
            }
            let commands = compare(action, || {
                let repo = repository(&[]);
                change(&repo);
                repo
            })
            .unwrap();
            assert!(
                kind == "conflict" || !uses_a_list(&commands),
                "{kind} {action:?}: {commands:?}"
            );
        }
    }
}
