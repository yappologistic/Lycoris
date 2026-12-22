//! `[[commands]]`: every entry stands alone, and saving never touches one.

use std::fs;

use lycoris_store::{Paths, Settings, UserCommand, load_settings, save_settings};

fn load(text: &str) -> (tempfile::TempDir, Paths, Settings, Vec<String>) {
    let root = tempfile::tempdir().unwrap();
    let paths = Paths::under(root.path());
    fs::create_dir_all(&paths.config).unwrap();
    fs::write(paths.settings_file(), text).unwrap();
    let (settings, warnings) = load_settings(&paths);
    let warnings = warnings.iter().map(ToString::to_string).collect();
    (root, paths, settings, warnings)
}

const MIXED: &str = r#"# mine
[diff]
tab_width = 2

[[commands]]
name = "Run the tests" # often
run = "cargo test"

[[commands]]
name = "Deploy"
run = "make deploy"
confrim = true

[[commands]]
run = "true"

[[commands]]
name = "Run the tests"
run = "make test"

[[commands]]
name = "Numbers"
run = 3

[[commands]]
name = "two\nlines"
run = "true"

[[commands]]
name = "Clean"
run = "make clean"
confirm = true
"#;

#[test]
fn a_bad_entry_is_named_and_everything_else_still_loads() {
    let (_root, _paths, settings, warnings) = load(MIXED);

    let command = |name: &str, run: &str, confirm| UserCommand {
        name: name.to_owned(),
        run: run.to_owned(),
        confirm,
    };
    assert_eq!(
        settings.commands.usable(),
        [
            command("Run the tests", "cargo test", false),
            command("Clean", "make clean", true),
        ]
    );
    assert_eq!(settings.diff.tab_width, 2, "the rest of the file applies");
    assert_eq!(
        warnings,
        [
            "commands \"Deploy\" is left out: unknown key `confrim`",
            "commands[2] is left out: `name` is missing",
            "commands \"Run the tests\" is left out: another command has this name",
            "commands \"Numbers\" is left out: `run` must be text",
            "commands[5] is left out: `name` must be one line",
        ]
    );
}

#[test]
fn commands_of_the_wrong_kind_are_named_too() {
    let (_root, _paths, settings, warnings) = load("commands = \"make\"\n[diff]\nwrap = true\n");
    assert_eq!(settings.commands.usable(), []);
    assert!(settings.diff.wrap);
    assert_eq!(
        warnings,
        ["commands is left out: expected [[commands]] entries"]
    );
}

/// The file is the only place a command lives: a change made in the app must not cost one,
/// not even an unusable one the user is about to fix.
#[test]
fn saving_another_setting_leaves_every_entry_as_written() {
    let (_root, paths, mut settings, _) = load(MIXED);
    settings.diff.tab_width = 8;
    save_settings(&paths, &settings).unwrap();
    let text = fs::read_to_string(paths.settings_file()).unwrap();
    assert_eq!(text, MIXED.replace("tab_width = 2", "tab_width = 8"));
}
