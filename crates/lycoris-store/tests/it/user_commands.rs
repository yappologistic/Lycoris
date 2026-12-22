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

mod proptests {
    use std::collections::HashSet;

    use lycoris_store::{Paths, Settings, UserCommand, load_settings, save_settings};
    use proptest::prelude::*;

    #[derive(Clone, Debug)]
    struct RawEntry {
        name: Option<String>,
        run: Option<String>,
        confirm: Option<bool>,
        extra_key: Option<String>,
    }

    fn raw_entry() -> impl Strategy<Value = RawEntry> {
        let name_val = prop_oneof![
            Just(String::new()),
            Just("   ".to_owned()),
            "[A-Za-z0-9 _-]{1,20}",
            "[A-Za-z]{61,68}",
            Just("two\nlines".to_owned()),
        ];
        let run_val = prop_oneof![
            Just(String::new()),
            Just("  ".to_owned()),
            "[a-z]{1,10}( [a-z0-9-]{1,8}){0,3}",
            Just("echo \0 bad".to_owned()),
        ];
        (
            prop::option::of(name_val),
            prop::option::of(run_val),
            prop::option::of(any::<bool>()),
            prop::option::of(Just("confrim".to_owned())),
        )
            .prop_map(|(name, run, confirm, extra_key)| RawEntry {
                name,
                run,
                confirm,
                extra_key,
            })
    }

    fn to_toml_table(entries: &[RawEntry]) -> String {
        let mut arr = Vec::with_capacity(entries.len());
        for entry in entries {
            let mut table = toml::Table::new();
            if let Some(name) = &entry.name {
                table.insert("name".to_owned(), toml::Value::String(name.clone()));
            }
            if let Some(run) = &entry.run {
                table.insert("run".to_owned(), toml::Value::String(run.clone()));
            }
            if let Some(confirm) = entry.confirm {
                table.insert("confirm".to_owned(), toml::Value::Boolean(confirm));
            }
            if let Some(extra) = &entry.extra_key {
                table.insert(extra.clone(), toml::Value::Boolean(true));
            }
            arr.push(toml::Value::Table(table));
        }
        let mut root = toml::Table::new();
        root.insert("commands".to_owned(), toml::Value::Array(arr));
        toml::to_string_pretty(&root).unwrap()
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(48))]

        /// Every `[[commands]]` entry is either usable or reported as a problem, every usable
        /// command upholds its palette/shell invariants, and saving another setting preserves
        /// the exact raw `commands` value (unusable entries included).
        #[test]
        fn user_commands_partition_and_round_trip_invariants(
            entries in prop::collection::vec(raw_entry(), 0..=8),
            new_tab_width in 1u32..=8,
        ) {
            let text = to_toml_table(&entries);
            let root = tempfile::tempdir().unwrap();
            let paths = Paths::under(root.path());
            std::fs::create_dir_all(&paths.config).unwrap();
            std::fs::write(paths.settings_file(), &text).unwrap();

            let (mut settings, _) = load_settings(&paths);
            let usable = settings.commands.usable();
            let problems = settings.commands.problems();
            prop_assert_eq!(usable.len() + problems.len(), entries.len());

            let mut seen_names = HashSet::new();
            for cmd in usable {
                prop_assert!(!cmd.name.is_empty());
                prop_assert_eq!(cmd.name.as_str(), cmd.name.trim());
                prop_assert!(cmd.name.chars().count() <= UserCommand::MAX_NAME_CHARS);
                prop_assert!(!cmd.name.chars().any(char::is_control));
                prop_assert!(seen_names.insert(cmd.name.clone()), "duplicate usable name");
                prop_assert!(!cmd.run.trim().is_empty());
                prop_assert!(!cmd.run.contains('\0'));
            }

            let before_commands = settings.commands.clone();
            settings.diff.tab_width = new_tab_width;
            save_settings(&paths, &settings).unwrap();
            let (reloaded, _) = load_settings(&paths);
            prop_assert_eq!(reloaded.commands, before_commands);
            prop_assert_eq!(reloaded.diff.tab_width, new_tab_width);
            prop_assert_eq!(reloaded.version, Settings::default().version);
        }
    }
}
