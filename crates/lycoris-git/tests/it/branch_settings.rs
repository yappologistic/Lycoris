//! The settings of many branches are removed and put back in one edit of the config file. It
//! must leave the file byte for byte as git's own commands do, run once per branch.

use bstr::{BString, ByteSlice as _};
use lycoris_git::{
    CaptureScope, DeleteBranchesOutcome, Oid, OpKind, OpRecord, Repository, command_log,
};
use lycoris_testkit::TestRepo;
use proptest::prelude::*;

use crate::support::open;

/// The branches deleted. Dots, quotes and brackets have a meaning in a config file, and some
/// names are the start of others. (None has a `]`: git's own command cannot remove its section.)
const NAMES: [&str; 12] = [
    "a", "a.b", "a.b.c", "A", "x}y", "q\"r", "topic/a", "topic/b", "é", "remote", "#1", "a;b",
];

/// A piece of a config file: `NAME` stands for a branch.
const PIECES: [&str; 20] = [
    "[branch \"NAME\"]\n\tremote = origin\n\tmerge = refs/heads/NAME\n",
    "[branch \"NAME\"]\n\tremote = origin\n\tremote = other\n",
    "[branch \"NAME\"]\n\tdescription = \" a \\\"b\\\" \\\\ c\\n\\td # e ; f\"\n\n",
    "[branch \"NAME\"]\n\trebase\n\tempty =\n# a comment\n\tlast = \" x \" ; more\n",
    "[branch \"NAME\"]\n",
    "  [branch \"NAME\"]  \r\n\tremote = origin\r\n",
    "[branch \"NAME\"] remote = inline\n",
    "[branch \"kept\"]\n\tremote = origin\n",
    "[branch]\n\tautoSetupMerge = always\n",
    "[Branch \"NAME\"]\n\tremote = capital\n",
    "[branch   \"NAME\"]\n\tremote = spaces\n",
    "# [branch \"NAME\"]\n",
    "; between\n\n\n",
    "[alias]\n\tx = log\n",
    "[alias]\n\tx = log \\\n[branch \"NAME\"]\n",
    "[remote \"origin\"]\n\turl = https://example.com/x.git",
    "[alias] y = log\n",
    "[remote \"NAME\"]\n\turl = https://example.com/y.git\n",
    "[gc]\n\tauto = 0 ; [ not a section\n",
    "\t\n",
];

/// A repository with the branches [`NAMES`] and `pieces` in its config file.
fn repository(pieces: &[(usize, usize)]) -> TestRepo {
    let repo = TestRepo::script("write a.txt x\ncommit first");
    for name in NAMES {
        repo.git(&["branch", "--no-track", name]);
    }
    let mut config = config_of(&repo);
    for &(piece, name) in pieces {
        let quoted = NAMES[name].replace('"', "\\\"");
        config.extend_from_slice(PIECES[piece].replace("NAME", &quoted).as_bytes());
        if !config.ends_with(b"\n") && piece % 2 == 0 {
            config.push(b'\n');
        }
    }
    std::fs::write(repo.path().join(".git/config"), config).unwrap();
    repo
}

fn config_of(repo: &TestRepo) -> BString {
    std::fs::read(repo.path().join(".git/config"))
        .unwrap()
        .into()
}

/// Deletes [`NAMES`]; the finished record.
fn delete(repo: &TestRepo, engine: &Repository) -> OpRecord {
    let tip = repo.rev_parse("main").parse().unwrap();
    let scope = NAMES
        .iter()
        .fold(CaptureScope::new(), |scope, name| scope.with_branch(*name));
    let mut record = engine.capture(OpKind::BranchDelete, &scope).unwrap();
    let doomed: Vec<_> = NAMES.iter().map(|name| ((*name).to_owned(), tip)).collect();
    let outcome = engine.delete_branches(&doomed).unwrap();
    assert_eq!(outcome, DeleteBranchesOutcome::Deleted);
    engine.finish_capture(&mut record).unwrap();
    record
}

/// `variable`, `value` of every setting of `name`, as git lists them.
fn settings(repo: &TestRepo, name: &str) -> Vec<(String, String)> {
    let listed = repo.git_output(&["config", "--local", "--list", "-z"]);
    let prefix = format!("branch.{name}.");
    listed
        .stdout
        .split_str("\0")
        .filter_map(|record| {
            let record = record.to_str().unwrap();
            let (key, value) = record.split_once('\n').unwrap_or((record, ""));
            let variable = key.strip_prefix(&prefix)?;
            (!variable.contains('.')).then(|| (variable.to_owned(), value.to_owned()))
        })
        .collect()
}

/// Removes the settings of a branch with git; whether it found any.
fn remove(repo: &TestRepo, name: &str) -> bool {
    let section = format!("branch.{name}");
    let output = repo.git_output(&["config", "--local", "--remove-section", &section]);
    output.status.success()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    #[test]
    fn many_branches_end_with_the_config_file_git_would_write(
        pieces in prop::collection::vec((0..PIECES.len(), 0..NAMES.len()), 0..14),
        usual in any::<bool>(),
        added in prop::option::of(0..NAMES.len()),
    ) {
        // The first pieces are the ones git writes; the others make it step in.
        let pieces: Vec<_> = pieces
            .into_iter()
            .map(|(piece, name)| (if usual { piece % 4 } else { piece }, name))
            .collect();
        let (ours, theirs) = (repository(&pieces), repository(&pieces));
        prop_assume!(theirs.git_output(&["config", "--local", "--list"]).status.success());
        let before: Vec<_> = NAMES.iter().map(|name| settings(&theirs, name)).collect();

        let engine = open(&ours);
        let record = delete(&ours, &engine);
        for name in NAMES {
            remove(&theirs, name);
        }
        prop_assert_eq!(config_of(&ours), config_of(&theirs), "deleted");

        // One of the branches got a setting again meanwhile.
        if let Some(added) = added {
            for repo in [&ours, &theirs] {
                repo.git(&["config", &format!("branch.{}.remote", NAMES[added]), "again"]);
            }
        }
        let plan = engine.plan_undo(&record).unwrap();
        let undone = engine.run_undo(&plan);
        for (name, before) in NAMES.iter().zip(before) {
            if !settings(&theirs, name).is_empty() && !remove(&theirs, name) {
                // A header git lists the settings of but does not find by its name.
                prop_assert!(undone.is_err());
                return Ok(());
            }
            for (variable, value) in before {
                let key = format!("branch.{name}.{variable}");
                theirs.git(&["config", "--local", "--add", &key, &value]);
            }
        }
        prop_assert!(undone.is_ok(), "{:?}", undone);
        prop_assert_eq!(config_of(&ours), config_of(&theirs), "undone");
    }
}

#[test]
fn deleting_many_branches_and_undoing_it_takes_a_fixed_number_of_git_processes() {
    let pieces: Vec<_> = (0..NAMES.len()).map(|name| (1, name)).collect();
    let repo = repository(&pieces);
    let config = config_of(&repo);
    let engine = open(&repo);
    let since = command_log().recorded();
    let record = delete(&repo, &engine);
    assert_eq!(settings(&repo, "a").len(), 0);
    let plan = engine.plan_undo(&record).unwrap();
    engine.run_undo(&plan).unwrap();
    let spawned = command_log().recorded() - since;
    assert!(
        spawned <= 6,
        "{spawned} processes for {} branches",
        NAMES.len()
    );
    assert_eq!(config_of(&repo), config);
}

#[test]
fn a_locked_config_file_is_never_written() {
    let pieces: Vec<_> = (0..NAMES.len()).map(|name| (1, name)).collect();
    let repo = repository(&pieces);
    let config = config_of(&repo);
    let lock = repo.path().join(".git/config.lock");
    std::fs::write(&lock, "another git").unwrap();
    let tip = repo.rev_parse("main").parse().unwrap();
    let doomed: Vec<_> = NAMES.iter().map(|name| ((*name).to_owned(), tip)).collect();
    let error = open(&repo).delete_branches(&doomed).unwrap_err();
    assert!(
        error.to_string().contains("could not lock config file"),
        "{error}"
    );
    assert_eq!(config_of(&repo), config);
    assert_eq!(
        std::fs::read(&lock).unwrap(),
        b"another git",
        "left to its owner"
    );
}

#[test]
fn a_linked_config_file_stays_a_link_and_keeps_its_permissions() {
    use std::os::unix::fs::PermissionsExt as _;

    let pieces: Vec<_> = (0..NAMES.len()).map(|name| (1, name)).collect();
    let repo = repository(&pieces);
    let (link, target) = (
        repo.path().join(".git/config"),
        repo.path().join("elsewhere"),
    );
    std::fs::rename(&link, &target).unwrap();
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o640)).unwrap();
    std::os::unix::fs::symlink(&target, &link).unwrap();
    delete(&repo, &open(&repo));
    assert!(link.is_symlink());
    assert_eq!(
        target.metadata().unwrap().permissions().mode() & 0o7777,
        0o640
    );
    assert!(NAMES.iter().all(|name| settings(&repo, name).is_empty()));
}

/// git leaves the file alone when no branch has settings, and what watches it sees nothing.
#[test]
fn a_config_file_without_settings_to_remove_is_not_replaced() {
    use std::os::unix::fs::MetadataExt as _;

    let repo = TestRepo::script("write a.txt one\ncommit first");
    let at = repo.rev_parse("HEAD").parse().unwrap();
    let branches: Vec<(String, Oid)> = (0..12).map(|index| (format!("b{index}"), at)).collect();
    for (name, _) in &branches {
        repo.git(&["branch", name]);
    }
    let config = repo.path().join(".git/config");
    let before = std::fs::metadata(&config).unwrap().ino();
    open(&repo).delete_branches(&branches).unwrap();
    assert_eq!(std::fs::metadata(&config).unwrap().ino(), before);
    assert!(!repo.path().join(".git/config.lock").exists());
}
