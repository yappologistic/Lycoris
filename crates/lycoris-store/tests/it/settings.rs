//! `settings.toml`: defaults, round trips, unknown keys, bad values, invalid files, the
//! atomic write, and saves that keep a hand-written file's comments and formatting.

use std::fs::{self, Permissions};
use std::io::Read as _;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::Path;

use expect_test::expect;
use lycoris_store::{
    AccentSetting, DateSetting, DensitySetting, DiffView, FontChoice, GITHUB_COM_CLIENT_ID,
    GitHubHost, Paths, SavedQuery, Settings, SettingsWarning, StagingMode, StoreError,
    SwitchWithChanges, ThemeSetting, carry_changes, load_settings, save_settings,
};

fn temp_paths() -> (tempfile::TempDir, Paths) {
    let root = tempfile::tempdir().unwrap();
    let paths = Paths::under(root.path());
    (root, paths)
}

fn write_settings(paths: &Paths, text: &str) {
    fs::create_dir_all(&paths.config).unwrap();
    fs::write(paths.settings_file(), text).unwrap();
}

fn dir_names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[test]
fn missing_file_loads_defaults_silently_and_creates_nothing() {
    let (_root, paths) = temp_paths();

    let (settings, warnings) = load_settings(&paths);

    assert_eq!(settings, Settings::default());
    assert_eq!(warnings, []);
    assert!(!paths.config.exists());
}

/// The file a first save writes: documents the format and every default.
#[test]
fn default_settings_serialize_to_the_documented_file() {
    let (_root, paths) = temp_paths();

    save_settings(&paths, &Settings::default()).unwrap();

    expect![[r#"
        version = 1

        [appearance]
        theme = "system"
        ui_font = "bundled"
        ui_size = 13.0
        code_font = "bundled"
        code_size = 12.5
        ligatures = false
        ligatures_in_diffs = false
        colorblind_diffs = false
        accent = "azure"
        dark_theme = "lycoris"
        light_theme = "lycoris"
        density = "default"
        dates = "relative"
        underline_links = false
        thousands_separator = false

        [git]
        default_branch = "main"
        clone_folder = "~/Desktop"
        hidden_refs = [
            "refs/t3/",
            "refs/claude/",
            "refs/jj/",
            "refs/wip/",
            "refs/lycoris/",
        ]
        update_from_default = "follow"

        [behaviour]
        staging_mode = "simple"
        stage_new_changes = false
        ask_before_committing_hidden = true
        on_switch_with_changes = "ask"
        auto_fetch_minutes = 10
        pause_fetch_on_power_saver = true

        [diff]
        view = "unified"
        wrap = false
        hide_whitespace = false
        tab_width = 4
        intraline = true

        [integrations]
        editor = ""
        terminal = ""
        diff_tool = ""

        [[github.hosts]]
        host = "github.com"
        client_id = ""

        [notifications]
        desktop = true
        review_requests = true
        mentions = true
        my_pull_requests = false
        workflow_runs = false

        [merge]
        tool = ""

        [uploads]
        enabled = false

        [background]
        keep_running = false
        start_at_login = false

        [commit]
        emoji = "shortcode"

        [worktrees]
        folder = ""
    "#]]
    .assert_eq(&fs::read_to_string(paths.settings_file()).unwrap());
}

#[test]
fn every_field_survives_a_save_and_load() {
    let (_root, paths) = temp_paths();
    let mut settings = Settings::default();
    settings.appearance.theme = ThemeSetting::Dark;
    settings.appearance.ui_font = FontChoice::Desktop;
    settings.appearance.ui_size = 14.5;
    settings.appearance.code_font = FontChoice::Family("Iosevka Term".to_owned());
    settings.appearance.code_size = 15.0;
    settings.appearance.ligatures = true;
    settings.appearance.ligatures_in_diffs = true;
    settings.appearance.colorblind_diffs = true;
    settings.appearance.accent = AccentSetting::Teal;
    settings.appearance.dark_theme = "tokyo-night".to_owned();
    settings.appearance.light_theme = "solarized-light".to_owned();
    settings.git.default_branch = "trunk".to_owned();
    settings.git.clone_folder = "/srv/src".to_owned();
    settings.behaviour.staging_mode = StagingMode::Split;
    settings.behaviour.stage_new_changes = true;
    settings.behaviour.ask_before_committing_hidden = false;
    settings.behaviour.on_switch_with_changes = SwitchWithChanges::Stash;
    settings.behaviour.auto_fetch_minutes = 0;
    settings.diff.view = DiffView::Split;
    settings.diff.wrap = true;
    settings.diff.hide_whitespace = true;
    settings.diff.tab_width = 8;
    settings.diff.intraline = false;
    settings.integrations.editor = "zed".to_owned();
    settings.integrations.terminal = "foot".to_owned();
    settings.integrations.diff_tool = "meld".to_owned();
    settings.commit.emoji = lycoris_store::EmojiStyle::Unicode;
    let mut enterprise = GitHubHost::default();
    enterprise.host = "github.example.com".to_owned();
    enterprise.client_id = "Iv1.0123456789abcdef".to_owned();
    settings.github.hosts.push(enterprise);
    settings.notifications.desktop = false;
    settings.notifications.review_requests = false;
    settings.notifications.mentions = false;
    settings.notifications.my_pull_requests = true;
    settings.notifications.workflow_runs = true;

    save_settings(&paths, &settings).unwrap();
    let (loaded, warnings) = load_settings(&paths);

    assert_eq!(warnings, []);
    assert_eq!(loaded, settings);
}

#[test]
fn missing_keys_and_sections_take_their_defaults() {
    let (_root, paths) = temp_paths();
    write_settings(&paths, "[appearance]\ntheme = \"light\"\n");

    let (settings, warnings) = load_settings(&paths);

    assert_eq!(warnings, []);
    let mut expected = Settings::default();
    expected.appearance.theme = ThemeSetting::Light;
    assert_eq!(settings, expected);
}

#[test]
fn font_choice_reads_keywords_names_and_empty_strings() {
    let (_root, paths) = temp_paths();
    write_settings(
        &paths,
        "[appearance]\nui_font = \"desktop\"\ncode_font = \"  JetBrains Mono NL \"\n",
    );
    let (settings, _) = load_settings(&paths);
    assert_eq!(settings.appearance.ui_font, FontChoice::Desktop);
    assert_eq!(
        settings.appearance.code_font,
        FontChoice::Family("JetBrains Mono NL".to_owned())
    );

    write_settings(
        &paths,
        "[appearance]\nui_font = \"\"\ncode_font = \"bundled\"\n",
    );
    let (settings, _) = load_settings(&paths);
    assert_eq!(settings.appearance.ui_font, FontChoice::Bundled);
    assert_eq!(settings.appearance.code_font, FontChoice::Bundled);
}

#[test]
fn unknown_keys_are_reported_and_written_back_on_save() {
    let (_root, paths) = temp_paths();
    write_settings(
        &paths,
        r#"
version = 1
telemetry = false

[appearance]
theme = "dark"
cursor = "bar"

[appearance.experimental]
blur = 3

[future_section]
answer = 42

[[github.hosts]]
host = "github.com"
proxy = "socks5://localhost:1080"
"#,
    );

    let (mut settings, warnings) = load_settings(&paths);

    assert_eq!(settings.appearance.theme, ThemeSetting::Dark);
    let unknown: Vec<&str> = warnings
        .iter()
        .map(|warning| match warning {
            SettingsWarning::UnknownKey { key } => key.as_str(),
            other => panic!("unexpected warning {other:?}"),
        })
        .collect();
    assert_eq!(
        unknown,
        [
            "future_section",
            "telemetry",
            "appearance.cursor",
            "appearance.experimental",
            "github.hosts[0].proxy",
        ]
    );

    settings.diff.tab_width = 2;
    save_settings(&paths, &settings).unwrap();

    let written: toml::Table = fs::read_to_string(paths.settings_file())
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(written["telemetry"].as_bool(), Some(false));
    assert_eq!(written["future_section"]["answer"].as_integer(), Some(42));
    assert_eq!(written["appearance"]["cursor"].as_str(), Some("bar"));
    assert_eq!(
        written["appearance"]["experimental"]["blur"].as_integer(),
        Some(3)
    );
    assert_eq!(
        written["github"]["hosts"][0]["proxy"].as_str(),
        Some("socks5://localhost:1080")
    );
    assert_eq!(written["diff"]["tab_width"].as_integer(), Some(2));
    let (reloaded, _) = load_settings(&paths);
    assert_eq!(reloaded, settings);
}

/// 0.1.0 wrote `appearance.density` into every settings file, 0.2.0 retired the key, and it
/// is a setting again: an older file's value is read with no warning (a retired key would be
/// forgotten, an unknown one reported), and a save keeps it.
#[test]
fn an_older_files_density_is_read_without_a_warning_and_kept() {
    assert!(!lycoris_store::RETIRED_KEYS.contains(&"appearance.density"));
    for (text, density) in [
        ("compact", DensitySetting::Compact),
        ("default", DensitySetting::Default),
        ("comfortable", DensitySetting::Comfortable),
    ] {
        let (_root, paths) = temp_paths();
        write_settings(
            &paths,
            &format!("version = 1\n\n[appearance]\ntheme = \"dark\"\ndensity = \"{text}\"\n"),
        );

        let (mut settings, warnings) = load_settings(&paths);

        assert_eq!(settings.appearance.density, density);
        assert_eq!(warnings, [], "{text}");

        settings.diff.tab_width = 2;
        save_settings(&paths, &settings).unwrap();
        let written: toml::Table = fs::read_to_string(paths.settings_file())
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(written["appearance"]["density"].as_str(), Some(text));
        let (reloaded, warnings) = load_settings(&paths);
        assert_eq!(reloaded, settings);
        assert_eq!(warnings, []);
    }
}

/// The dates, link underline and digit grouping settings: off or relative by default, read
/// from the file, and an unknown word falls back to the default with a warning naming the key.
#[test]
fn the_reading_aids_default_off_and_load_from_the_file() {
    let defaults = Settings::default().appearance;
    assert_eq!(defaults.density, DensitySetting::Default);
    assert_eq!(defaults.dates, DateSetting::Relative);
    assert!(!defaults.underline_links);
    assert!(!defaults.thousands_separator);

    let (_root, paths) = temp_paths();
    write_settings(
        &paths,
        "[appearance]\ndates = \"both\"\nunderline_links = true\nthousands_separator = true\n",
    );
    let (settings, warnings) = load_settings(&paths);
    assert_eq!(settings.appearance.dates, DateSetting::Both);
    assert!(settings.appearance.underline_links);
    assert!(settings.appearance.thousands_separator);
    assert_eq!(warnings, []);

    write_settings(
        &paths,
        "[appearance]\ndates = \"absolute\"\ndensity = \"roomy\"\n",
    );
    let (settings, warnings) = load_settings(&paths);
    assert_eq!(settings.appearance.dates, DateSetting::Absolute);
    assert_eq!(settings.appearance.density, DensitySetting::Default);
    assert!(
        matches!(
            warnings.as_slice(),
            [SettingsWarning::InvalidValue { key, .. }] if key == "appearance.density"
        ),
        "{warnings:?}"
    );
}

/// A hand-written file: comments everywhere, keys out of declaration order, odd spacing,
/// literal strings, an integer where the type is a float, missing keys and sections, an
/// unknown key and an array-of-tables entry without its `client_id`.
const HAND_WRITTEN: &str = r#"# My Lycoris settings.
version = 1

[diff]
tab_width   =   2   # two-space projects
view = 'split'

# Looks
[appearance]
ui_size = 13
theme = "dark"     # easier on the eyes
cursor = "bar"   # not a Lycoris key (yet)

[[github.hosts]]
host = "github.com"
"#;

#[test]
fn a_save_rewrites_only_the_text_of_the_changed_value() {
    let (_root, paths) = temp_paths();
    write_settings(&paths, HAND_WRITTEN);
    let (mut settings, _) = load_settings(&paths);

    settings.appearance.theme = ThemeSetting::Light;
    save_settings(&paths, &settings).unwrap();

    let expected = HAND_WRITTEN.replace(r#"theme = "dark""#, r#"theme = "light""#);
    assert_ne!(expected, HAND_WRITTEN);
    assert_eq!(fs::read_to_string(paths.settings_file()).unwrap(), expected);
    assert_eq!(load_settings(&paths).0, settings);
}

#[test]
fn saving_unchanged_settings_leaves_a_hand_written_file_byte_for_byte() {
    let (_root, paths) = temp_paths();
    write_settings(&paths, HAND_WRITTEN);
    let (settings, _) = load_settings(&paths);

    save_settings(&paths, &settings).unwrap();

    assert_eq!(
        fs::read_to_string(paths.settings_file()).unwrap(),
        HAND_WRITTEN
    );
}

/// A key the file does not have is added only when it moves away from its default, in its
/// own section (created when missing), after the keys already there.
#[test]
fn a_short_file_gains_only_the_values_that_differ_from_their_defaults() {
    let (_root, paths) = temp_paths();
    write_settings(&paths, HAND_WRITTEN);
    let (mut settings, _) = load_settings(&paths);

    settings.appearance.ligatures = true;
    settings.behaviour.auto_fetch_minutes = 30;
    settings.diff.wrap = true;
    save_settings(&paths, &settings).unwrap();

    expect![[r#"
        # My Lycoris settings.
        version = 1

        [diff]
        tab_width   =   2   # two-space projects
        view = 'split'
        wrap = true

        # Looks
        [appearance]
        ui_size = 13
        theme = "dark"     # easier on the eyes
        cursor = "bar"   # not a Lycoris key (yet)
        ligatures = true

        [[github.hosts]]
        host = "github.com"

        [behaviour]
        auto_fetch_minutes = 30
    "#]]
    .assert_eq(&fs::read_to_string(paths.settings_file()).unwrap());
    assert_eq!(load_settings(&paths).0, settings);
}

/// Whatever changes, loading the saved file gives back exactly what was saved, and the
/// user's comments and unknown keys are still there.
#[test]
fn every_field_survives_a_save_over_a_hand_written_file() {
    let (_root, paths) = temp_paths();
    write_settings(&paths, HAND_WRITTEN);
    let (mut settings, _) = load_settings(&paths);
    settings.appearance.theme = ThemeSetting::System;
    settings.appearance.ui_font = FontChoice::Family("Inter Display".to_owned());
    settings.appearance.ui_size = 15.5;
    settings.appearance.code_size = 11.0;
    settings.appearance.colorblind_diffs = true;
    settings.git.default_branch = "trunk".to_owned();
    settings.git.clone_folder = "~/src".to_owned();
    settings.behaviour.staging_mode = StagingMode::Split;
    settings.behaviour.on_switch_with_changes = SwitchWithChanges::Bring;
    settings.diff.view = DiffView::Unified;
    settings.diff.tab_width = 8;
    settings.diff.intraline = false;
    settings.integrations.editor = "zed".to_owned();
    settings.github.hosts[0].client_id = "Iv1.0123456789abcdef".to_owned();
    let mut enterprise = GitHubHost::default();
    enterprise.host = "github.example.com".to_owned();
    settings.github.hosts.push(enterprise);

    save_settings(&paths, &settings).unwrap();

    let text = fs::read_to_string(paths.settings_file()).unwrap();
    for kept in [
        "# My Lycoris settings.",
        "# two-space projects",
        "# Looks",
        "# easier on the eyes",
        r#"cursor = "bar"   # not a Lycoris key (yet)"#,
    ] {
        assert!(text.contains(kept), "lost {kept:?} in:\n{text}");
    }
    let (loaded, warnings) = load_settings(&paths);
    assert_eq!(loaded, settings);
    assert_eq!(
        warnings,
        [SettingsWarning::UnknownKey {
            key: "appearance.cursor".to_owned()
        }]
    );
}

#[test]
fn removing_an_array_entry_removes_its_table_and_nothing_else() {
    let (_root, paths) = temp_paths();
    let text = "[[github.hosts]]\nhost = \"github.com\"\n\n# Work\n[[github.hosts]]\nhost = \"github.example.com\"\nclient_id = \"Iv1.x\"\n\n[diff]\nwrap = true # keep\n";
    write_settings(&paths, text);
    let (mut settings, _) = load_settings(&paths);
    assert_eq!(settings.github.hosts.len(), 2);

    settings.github.hosts.truncate(1);
    save_settings(&paths, &settings).unwrap();

    expect![[r#"
        [[github.hosts]]
        host = "github.com"

        [diff]
        wrap = true # keep
    "#]]
    .assert_eq(&fs::read_to_string(paths.settings_file()).unwrap());
    assert_eq!(load_settings(&paths).0, settings);
}

/// The dashboard's saved queries are an array of tables: they load in order, keep
/// keys this version does not know, and a new one is appended without touching the others.
#[test]
fn saved_queries_load_in_order_and_new_ones_are_appended() {
    let (_root, paths) = temp_paths();
    let text = "[[github.saved_queries]]\nname = \"Team\" # mine\nquery = \"is:open org:octo-org\"\npinned = true\n";
    write_settings(&paths, text);
    let (mut settings, warnings) = load_settings(&paths);
    let names: Vec<(&str, &str)> = settings
        .github
        .saved_queries
        .iter()
        .map(|query| (query.name.as_str(), query.query.as_str()))
        .collect();
    assert_eq!(names, [("Team", "is:open org:octo-org")]);
    assert_eq!(
        warnings,
        [SettingsWarning::UnknownKey {
            key: "github.saved_queries[0].pinned".to_owned()
        }]
    );

    settings
        .github
        .saved_queries
        .push(SavedQuery::new("Bugs", "label:bug"));
    save_settings(&paths, &settings).unwrap();

    expect![[r#"
        [[github.saved_queries]]
        name = "Team" # mine
        query = "is:open org:octo-org"
        pinned = true

        [[github.saved_queries]]
        name = "Bugs"
        query = "label:bug"
    "#]]
    .assert_eq(&fs::read_to_string(paths.settings_file()).unwrap());
    assert_eq!(load_settings(&paths).0, settings);
}

/// The lists' saved views are an array of tables like the saved queries: they load
/// in order, say which list they belong to, and a new one is appended.
#[test]
fn saved_views_load_in_order_and_new_ones_are_appended() {
    let (_root, paths) = temp_paths();
    let text =
        "[[github.saved_views]]\nlist = \"issues\"\nname = \"Mine\"\nquery = \"assignee:@me\"\n";
    write_settings(&paths, text);
    let (mut settings, warnings) = load_settings(&paths);
    assert_eq!(warnings, []);
    assert_eq!(
        settings.github.saved_views,
        [lycoris_store::SavedView::new(
            lycoris_store::SavedView::ISSUES,
            "Mine",
            "assignee:@me"
        )]
    );

    settings
        .github
        .saved_views
        .push(lycoris_store::SavedView::new(
            lycoris_store::SavedView::PULLS,
            "Bugs to review",
            "label:bug review:required",
        ));
    save_settings(&paths, &settings).unwrap();

    expect![[r#"
        [[github.saved_views]]
        list = "issues"
        name = "Mine"
        query = "assignee:@me"

        [[github.saved_views]]
        list = "pulls"
        name = "Bugs to review"
        query = "label:bug review:required"
    "#]]
    .assert_eq(&fs::read_to_string(paths.settings_file()).unwrap());
    assert_eq!(load_settings(&paths).0, settings);
}

/// Inline tables and dotted keys are TOML too; their values are edited where they are.
#[test]
fn inline_tables_and_dotted_keys_are_edited_in_place() {
    let (_root, paths) = temp_paths();
    write_settings(
        &paths,
        "appearance = { theme = \"dark\", ui_size = 14.0 }\ndiff.wrap = true # dotted\n",
    );
    let (mut settings, _) = load_settings(&paths);
    assert_eq!(settings.appearance.theme, ThemeSetting::Dark);
    assert!(settings.diff.wrap);

    settings.appearance.ui_size = 15.0;
    settings.diff.wrap = false;
    save_settings(&paths, &settings).unwrap();

    assert_eq!(
        fs::read_to_string(paths.settings_file()).unwrap(),
        "appearance = { theme = \"dark\", ui_size = 15.0 }\ndiff.wrap = false # dotted\n"
    );
}

/// A value that failed to load took its default; the next save writes that default, so the
/// file says what the app uses.
#[test]
fn a_save_replaces_a_value_that_did_not_load() {
    let (_root, paths) = temp_paths();
    write_settings(&paths, "[appearance]\ntheme = \"purple\" # typo\n");
    let (settings, _) = load_settings(&paths);

    save_settings(&paths, &settings).unwrap();

    assert_eq!(
        fs::read_to_string(paths.settings_file()).unwrap(),
        "[appearance]\ntheme = \"system\" # typo\n"
    );
}

#[test]
fn a_bad_value_falls_back_to_its_default_without_losing_the_rest() {
    let (_root, paths) = temp_paths();
    write_settings(
        &paths,
        r#"
diff = 5

[appearance]
theme = "purple"
ui_size = "big"
ligatures = true

[behaviour]
staging_mode = "split"
auto_fetch_minutes = -3
"#,
    );

    let (settings, warnings) = load_settings(&paths);

    let mut invalid: Vec<&str> = warnings
        .iter()
        .map(|warning| match warning {
            SettingsWarning::InvalidValue { key, .. } => key.as_str(),
            other => panic!("unexpected warning {other:?}"),
        })
        .collect();
    invalid.sort_unstable();
    assert_eq!(
        invalid,
        [
            "appearance.theme",
            "appearance.ui_size",
            "behaviour.auto_fetch_minutes",
            "diff"
        ]
    );

    let defaults = Settings::default();
    assert_eq!(settings.appearance.theme, defaults.appearance.theme);
    assert_eq!(settings.appearance.ui_size, defaults.appearance.ui_size);
    assert_eq!(
        settings.behaviour.auto_fetch_minutes,
        defaults.behaviour.auto_fetch_minutes
    );
    assert_eq!(settings.diff, defaults.diff);
    assert!(
        settings.appearance.ligatures,
        "valid neighbours still apply"
    );
    assert_eq!(settings.behaviour.staging_mode, StagingMode::Split);
}

#[test]
fn out_of_range_numbers_are_clamped_with_a_warning() {
    let (_root, paths) = temp_paths();
    write_settings(
        &paths,
        "[appearance]\nui_size = 40.0\ncode_size = nan\n\n[diff]\ntab_width = 0\n",
    );

    let (settings, warnings) = load_settings(&paths);

    assert_eq!(settings.appearance.ui_size, 16.0);
    assert_eq!(
        settings.appearance.code_size,
        Settings::default().appearance.code_size
    );
    assert_eq!(settings.diff.tab_width, 1);
    let clamped: Vec<(&str, f64)> = warnings
        .iter()
        .map(|warning| match warning {
            SettingsWarning::Clamped { key, used, .. } => (*key, *used),
            other => panic!("unexpected warning {other:?}"),
        })
        .collect();
    assert_eq!(
        clamped,
        [
            ("appearance.ui_size", 16.0),
            ("appearance.code_size", 12.5),
            ("diff.tab_width", 1.0)
        ]
    );
}

#[test]
fn values_inside_the_ranges_are_left_alone() {
    let (_root, paths) = temp_paths();
    write_settings(&paths, "[appearance]\nui_size = 12.0\ncode_size = 18.0\n");

    let (settings, warnings) = load_settings(&paths);

    assert_eq!(warnings, []);
    assert_eq!(settings.appearance.ui_size, 12.0);
    assert_eq!(settings.appearance.code_size, 18.0);
}

#[test]
fn a_newer_file_version_loads_with_a_warning() {
    let (_root, paths) = temp_paths();
    write_settings(&paths, "version = 7\n[diff]\nwrap = true\n");

    let (settings, warnings) = load_settings(&paths);

    assert_eq!(warnings, [SettingsWarning::NewerVersion { found: 7 }]);
    assert!(settings.diff.wrap);
    assert_eq!(settings.version, 7, "saving must not claim an older format");
}

/// `settings.toml` as a link into a dotfiles folder, holding `text`. Returns the linked file.
fn link_settings(root: &Path, paths: &Paths, text: &str) -> std::path::PathBuf {
    let kept = root.join("dotfiles-settings.toml");
    fs::write(&kept, text).unwrap();
    fs::create_dir_all(&paths.config).unwrap();
    std::os::unix::fs::symlink(&kept, paths.settings_file()).unwrap();
    kept
}

/// A typo in the file is the user's to fix: starting (defaults load) and saving (refused)
/// leave the file, and the link it may be, exactly as they are.
#[test]
fn an_invalid_file_is_never_moved_or_written() {
    let broken = "[appearance\ntheme = \"dark\"\n";
    for linked in [false, true] {
        let (root, paths) = temp_paths();
        if linked {
            link_settings(root.path(), &paths, broken);
        } else {
            write_settings(&paths, broken);
        }

        let (settings, warnings) = load_settings(&paths);
        assert_eq!(settings, Settings::default());
        let [SettingsWarning::InvalidFile { message }] = warnings.as_slice() else {
            panic!("expected one InvalidFile warning, got {warnings:?}");
        };
        assert_ne!(message, "");

        let mut changed = Settings::default();
        changed.diff.wrap = true;
        let result = save_settings(&paths, &changed);
        assert!(
            matches!(result, Err(StoreError::InvalidSettings { .. })),
            "{result:?}"
        );

        assert_eq!(fs::read_to_string(paths.settings_file()).unwrap(), broken);
        let kind = fs::symlink_metadata(paths.settings_file()).unwrap();
        assert_eq!(kind.file_type().is_symlink(), linked);
        assert_eq!(dir_names(&paths.config), ["settings.toml"]);
    }
}

/// What the user wrote into the file and what they changed in the app since both stay; where
/// both changed the same value, the app's is the later one.
#[test]
fn changes_made_in_the_app_are_carried_over_to_the_fixed_file() {
    let base = Settings::default();
    let mut file = base.clone();
    file.appearance.theme = ThemeSetting::Light;
    file.appearance.ui_size = 15.0;
    file.git.clone_folder = "~/src".to_owned();
    let mut mine = base.clone();
    mine.appearance.ui_size = 14.0;
    mine.diff.wrap = !base.diff.wrap;

    let merged = carry_changes(&file, &base, &mine).unwrap();

    let mut expected = file.clone();
    expected.appearance.ui_size = 14.0;
    expected.diff.wrap = !base.diff.wrap;
    assert_eq!(merged, expected);
    assert_eq!(carry_changes(&file, &base, &base).unwrap(), file);
}

/// The new contents arrive by renaming a fully written temporary file over the old one: a
/// reader holding the old file keeps seeing complete old contents, the file is a new inode,
/// and no temporary file is left behind.
#[test]
fn save_replaces_the_file_by_rename() {
    let (_root, paths) = temp_paths();
    save_settings(&paths, &Settings::default()).unwrap();
    let old_contents = fs::read_to_string(paths.settings_file()).unwrap();
    let mut old_reader = fs::File::open(paths.settings_file()).unwrap();
    let old_inode = old_reader.metadata().unwrap().ino();

    let mut changed = Settings::default();
    changed.appearance.theme = ThemeSetting::Light;
    save_settings(&paths, &changed).unwrap();

    let mut seen_by_old_reader = String::new();
    old_reader.read_to_string(&mut seen_by_old_reader).unwrap();
    assert_eq!(seen_by_old_reader, old_contents);
    assert_ne!(
        fs::metadata(paths.settings_file()).unwrap().ino(),
        old_inode
    );
    assert_eq!(load_settings(&paths).0, changed);
    assert_eq!(dir_names(&paths.config), ["settings.toml"]);
}

#[test]
fn save_keeps_the_permissions_of_the_existing_file() {
    let (_root, paths) = temp_paths();
    write_settings(&paths, "version = 1\n");
    fs::set_permissions(paths.settings_file(), Permissions::from_mode(0o600)).unwrap();

    save_settings(&paths, &Settings::default()).unwrap();

    let mode = fs::metadata(paths.settings_file())
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[test]
fn a_failed_save_leaves_the_old_file_intact() {
    let (_root, paths) = temp_paths();
    let mut original = Settings::default();
    original.diff.wrap = true;
    save_settings(&paths, &original).unwrap();
    let original_text = fs::read_to_string(paths.settings_file()).unwrap();

    // A read-only directory makes the temporary file impossible to create.
    fs::set_permissions(&paths.config, Permissions::from_mode(0o555)).unwrap();
    if fs::write(paths.config.join("probe"), "").is_ok() {
        // Running with CAP_DAC_OVERRIDE (root): permissions cannot make the write fail.
        fs::set_permissions(&paths.config, Permissions::from_mode(0o755)).unwrap();
        return;
    }
    let result = save_settings(&paths, &Settings::default());
    fs::set_permissions(&paths.config, Permissions::from_mode(0o755)).unwrap();

    assert!(result.is_err());
    assert_eq!(
        fs::read_to_string(paths.settings_file()).unwrap(),
        original_text
    );
    assert_eq!(dir_names(&paths.config), ["settings.toml"]);
}

#[test]
fn warnings_read_as_short_lowercase_sentences() {
    let warnings = [
        SettingsWarning::UnknownKey {
            key: "appearance.cursor".to_owned(),
        },
        SettingsWarning::Clamped {
            key: "appearance.ui_size",
            found: 40.0,
            used: 16.0,
        },
        SettingsWarning::NewerVersion { found: 2 },
    ];
    let lines: Vec<String> = warnings.iter().map(ToString::to_string).collect();
    assert_eq!(
        lines,
        [
            "unknown setting `appearance.cursor` kept as is",
            "`appearance.ui_size` = 40 is out of range, using 16",
            "settings file version 2 is newer than 1; newer keys are kept but unused",
        ]
    );
}

#[test]
fn clone_folder_expands_a_leading_tilde() {
    let home = Path::new("/home/someone");
    let mut git = Settings::default().git;
    assert_eq!(git.clone_folder_path(home), home.join("Desktop"));
    git.clone_folder = "~".to_owned();
    assert_eq!(git.clone_folder_path(home), home);
    git.clone_folder = "/srv/src".to_owned();
    assert_eq!(git.clone_folder_path(home), Path::new("/srv/src"));
    git.clone_folder = "~other/src".to_owned();
    assert_eq!(git.clone_folder_path(home), Path::new("~other/src"));
}

// The `[merge]` section.

#[test]
fn the_merge_tool_survives_a_save_and_load_and_an_older_file_has_none() {
    let (_root, paths) = temp_paths();
    let mut settings = Settings::default();
    settings.merge.tool = "meld".to_owned();
    save_settings(&paths, &settings).unwrap();
    let (loaded, warnings) = load_settings(&paths);
    assert_eq!(warnings, []);
    assert_eq!(loaded.merge.tool, "meld");

    // A file from before the section existed loads with no tool and no warning.
    fs::write(
        paths.settings_file(),
        "version = 1\n[diff]\ntab_width = 8\n",
    )
    .unwrap();
    let (loaded, warnings) = load_settings(&paths);
    assert_eq!(warnings, []);
    assert_eq!(loaded.merge, lycoris_store::MergeSettings::default());
    assert_eq!(loaded.diff.tab_width, 8);
}

// THEMES: `appearance.dark_theme` and `appearance.light_theme`.

/// A settings file as 0.2.0 wrote it (before the theme pickers existed) loads with no
/// warning, Lycoris's own themes for both appearances, and every other value it had; saving
/// a theme pick into it adds the new key and keeps the rest of the file as written.
#[test]
fn a_0_2_0_settings_file_loads_with_the_lycoris_themes_and_takes_a_theme_pick() {
    let (_root, paths) = temp_paths();
    let file = r#"version = 1

# My appearance.
[appearance]
theme = "dark"
ui_font = "bundled"
ui_size = 14.0
code_font = "bundled"
code_size = 12.5
ligatures = false
ligatures_in_diffs = false
colorblind_diffs = true
accent = "teal"

[git]
default_branch = "main"
clone_folder = "~/Desktop"
"#;
    write_settings(&paths, file);

    let (mut settings, warnings) = load_settings(&paths);
    assert_eq!(warnings, []);
    assert_eq!(settings.appearance.dark_theme, "lycoris");
    assert_eq!(settings.appearance.light_theme, "lycoris");
    assert_eq!(settings.appearance.theme, ThemeSetting::Dark);
    assert_eq!(settings.appearance.accent, AccentSetting::Teal);
    assert!(settings.appearance.colorblind_diffs);
    assert_eq!(settings.appearance.ui_size, 14.0);

    settings.appearance.dark_theme = "dracula".to_owned();
    save_settings(&paths, &settings).unwrap();
    let saved = fs::read_to_string(paths.settings_file()).unwrap();
    assert!(saved.contains("# My appearance."), "{saved}");
    assert!(saved.contains("dark_theme = \"dracula\""), "{saved}");
    let (reloaded, warnings) = load_settings(&paths);
    assert_eq!(warnings, []);
    assert_eq!(reloaded.appearance.dark_theme, "dracula");
    assert_eq!(reloaded.appearance.light_theme, "lycoris");
}

/// A theme key this version does not know (a theme a newer version added) loads without a
/// warning and survives a save untouched, so the newer version finds it again.
#[test]
fn an_unknown_theme_key_survives_a_round_trip() {
    let (_root, paths) = temp_paths();
    write_settings(
        &paths,
        "[appearance]\ndark_theme = \"a-theme-from-later\"\n",
    );
    let (mut settings, warnings) = load_settings(&paths);
    assert_eq!(warnings, []);
    assert_eq!(settings.appearance.dark_theme, "a-theme-from-later");
    settings.appearance.ui_size = 15.0;
    save_settings(&paths, &settings).unwrap();
    let (reloaded, _) = load_settings(&paths);
    assert_eq!(reloaded.appearance.dark_theme, "a-theme-from-later");
}

// The `[uploads]` section.

#[test]
fn uploads_are_off_by_default_and_turning_them_on_survives_a_save() {
    let (_root, paths) = temp_paths();
    assert!(!Settings::default().uploads.enabled);
    let mut settings = Settings::default();
    settings.uploads.enabled = true;
    save_settings(&paths, &settings).unwrap();
    let (loaded, warnings) = load_settings(&paths);
    assert_eq!(warnings, []);
    assert!(loaded.uploads.enabled);

    // A file from before the section existed loads with uploads off and no warning.
    fs::write(
        paths.settings_file(),
        "version = 1\n[merge]\ntool = \"meld\"\n",
    )
    .unwrap();
    let (loaded, warnings) = load_settings(&paths);
    assert_eq!(warnings, []);
    assert_eq!(loaded.uploads, lycoris_store::UploadSettings::default());
}

// `[background]`, `git.hidden_refs`, `behaviour.pause_fetch_on_power_saver`.

#[test]
fn background_running_is_off_by_default_and_start_at_login_needs_keep_running() {
    let (_root, paths) = temp_paths();
    let defaults = Settings::default();
    assert!(!defaults.background.keep_running);
    assert!(!defaults.background.start_at_login);
    assert!(!defaults.background.starts_at_login());
    assert!(defaults.behaviour.pause_fetch_on_power_saver);

    let mut settings = Settings::default();
    settings.background.start_at_login = true;
    assert!(
        !settings.background.starts_at_login(),
        "start at login does nothing while keep running is off"
    );
    settings.background.keep_running = true;
    assert!(settings.background.starts_at_login());
    settings.behaviour.pause_fetch_on_power_saver = false;
    save_settings(&paths, &settings).unwrap();
    let (loaded, warnings) = load_settings(&paths);
    assert_eq!(warnings, []);
    assert_eq!(loaded, settings);

    // A file from before the keys existed loads with the defaults and no warning.
    fs::write(paths.settings_file(), "version = 1\n").unwrap();
    let (loaded, warnings) = load_settings(&paths);
    assert_eq!(warnings, []);
    assert_eq!(
        loaded.background,
        lycoris_store::BackgroundSettings::default()
    );
    assert!(loaded.behaviour.pause_fetch_on_power_saver);
    assert_eq!(
        loaded.git.hidden_refs,
        lycoris_store::GitSettings::DEFAULT_HIDDEN_REFS
    );
}

#[test]
fn hidden_ref_namespaces_are_normalised_and_bad_entries_never_hide_everything() {
    assert_eq!(
        lycoris_store::GitSettings::hidden_ref_prefix(" refs/foo "),
        Some("refs/foo/".to_owned())
    );
    assert_eq!(
        lycoris_store::GitSettings::hidden_ref_prefix("refs/heads/scratch//"),
        Some("refs/heads/scratch/".to_owned())
    );
    for bad in [
        "",
        "refs",
        "refs/",
        "foo",
        "heads/foo",
        "refs/a b",
        "refs/a..b",
        "refs//a",
        "refs/a*",
        "refs/a:b",
        "refs/a\\b",
        "refs/a~1",
        "refs/a^",
        "refs/a?",
        "refs/[a",
    ] {
        assert_eq!(
            lycoris_store::GitSettings::hidden_ref_prefix(bad),
            None,
            "{bad:?}"
        );
    }

    let (_root, paths) = temp_paths();
    let mut settings = Settings::default();
    settings.git.hidden_refs = vec![
        "refs/foo".to_owned(),
        "refs/".to_owned(),
        "refs/foo/".to_owned(),
        "refs/heads/tmp/".to_owned(),
    ];
    assert_eq!(
        settings.git.hidden_ref_prefixes(),
        ["refs/foo/", "refs/heads/tmp/"]
    );
    save_settings(&paths, &settings).unwrap();
    let (loaded, warnings) = load_settings(&paths);
    assert_eq!(warnings, []);
    assert_eq!(loaded.git.hidden_refs, settings.git.hidden_refs);

    // An empty list is a choice (hide nothing), not "use the defaults".
    settings.git.hidden_refs.clear();
    save_settings(&paths, &settings).unwrap();
    let (loaded, _) = load_settings(&paths);
    assert_eq!(loaded.git.hidden_refs, Vec::<String>::new());
    assert_eq!(loaded.git.hidden_ref_prefixes(), Vec::<String>::new());

    settings.git.hidden_refs = (0..lycoris_store::GitSettings::MAX_HIDDEN_REFS + 5)
        .map(|index| format!("refs/n{index}/"))
        .collect();
    assert_eq!(
        settings.git.hidden_ref_prefixes().len(),
        lycoris_store::GitSettings::MAX_HIDDEN_REFS
    );
}

/// The client ID "Sign in with browser" uses for `host` once `text` is `settings.toml`.
fn client_id_for(text: &str, host: &str) -> Option<String> {
    let (_root, paths) = temp_paths();
    write_settings(&paths, text);
    let (settings, warnings) = load_settings(&paths);
    assert_eq!(warnings, []);
    settings
        .github
        .device_flow_client_id(host)
        .map(str::to_owned)
}

/// Lycoris ships the client ID of its own OAuth App, so the default settings offer the
/// browser sign-in on github.com.
#[test]
fn github_com_uses_the_built_in_client_id_by_default() {
    assert_eq!(GITHUB_COM_CLIENT_ID, "Ov23li0M2hOXPOAl8bxg");
    assert_eq!(
        Settings::default()
            .github
            .device_flow_client_id("github.com"),
        Some(GITHUB_COM_CLIENT_ID)
    );
    assert_eq!(
        client_id_for("", "github.com").as_deref(),
        Some(GITHUB_COM_CLIENT_ID)
    );
}

/// A client ID set for github.com in the file wins over the built-in one, without the
/// spaces around it.
#[test]
fn a_configured_client_id_overrides_the_built_in_one() {
    let text = "[[github.hosts]]\nhost = \"github.com\"\nclient_id = \" Iv1.0123456789abcdef \"\n";
    assert_eq!(
        client_id_for(text, "github.com").as_deref(),
        Some("Iv1.0123456789abcdef")
    );
}

/// Files written before the built-in ID existed say `client_id = ""`; an empty or blank ID
/// means "not set", so they get the built-in one, as does a file with no github.com entry.
#[test]
fn an_empty_client_id_falls_back_to_the_built_in_one() {
    for text in [
        "[[github.hosts]]\nhost = \"github.com\"\nclient_id = \"\"\n",
        "[[github.hosts]]\nhost = \"github.com\"\nclient_id = \"   \"\n",
        "[[github.hosts]]\nhost = \"github.com\"\n",
        "[[github.hosts]]\nhost = \"ghe.example.com\"\nclient_id = \"Iv1.0123456789abcdef\"\n",
    ] {
        assert_eq!(
            client_id_for(text, "github.com").as_deref(),
            Some(GITHUB_COM_CLIENT_ID),
            "{text}"
        );
    }
}

/// The built-in ID belongs to github.com: a GitHub Enterprise Server has a client ID only
/// when its own entry sets one.
#[test]
fn an_enterprise_server_gets_no_built_in_client_id() {
    assert_eq!(
        Settings::default()
            .github
            .device_flow_client_id("ghe.example.com"),
        None
    );
    let unset = "[[github.hosts]]\nhost = \"github.com\"\nclient_id = \"\"\n\n\
                 [[github.hosts]]\nhost = \"ghe.example.com\"\nclient_id = \"\"\n";
    assert_eq!(client_id_for(unset, "ghe.example.com"), None);
    let set =
        "[[github.hosts]]\nhost = \"ghe.example.com\"\nclient_id = \"Iv1.0123456789abcdef\"\n";
    assert_eq!(
        client_id_for(set, "ghe.example.com").as_deref(),
        Some("Iv1.0123456789abcdef")
    );
}

/// The built-in ID is chosen when it is looked up and never becomes part of the settings:
/// saving the defaults, or a file from an earlier version after the ID was used, keeps
/// `client_id = ""` and never writes the built-in ID.
#[test]
fn saving_settings_never_writes_the_built_in_client_id() {
    let (_root, paths) = temp_paths();
    let settings = Settings::default();
    assert!(
        settings
            .github
            .device_flow_client_id("github.com")
            .is_some()
    );
    save_settings(&paths, &settings).unwrap();
    let text = fs::read_to_string(paths.settings_file()).unwrap();
    assert!(text.contains("client_id = \"\""), "{text}");
    assert!(!text.contains(GITHUB_COM_CLIENT_ID), "{text}");

    let (_root, paths) = temp_paths();
    write_settings(
        &paths,
        "[[github.hosts]]\nhost = \"github.com\"\nclient_id = \"\"\n",
    );
    let (mut settings, _) = load_settings(&paths);
    assert_eq!(
        settings.github.device_flow_client_id("github.com"),
        Some(GITHUB_COM_CLIENT_ID)
    );
    settings.diff.wrap = true;
    save_settings(&paths, &settings).unwrap();
    let text = fs::read_to_string(paths.settings_file()).unwrap();
    assert!(text.contains("client_id = \"\""), "{text}");
    assert!(!text.contains(GITHUB_COM_CLIENT_ID), "{text}");
    assert_eq!(load_settings(&paths).0.github.hosts[0].client_id, "");
}

/// A `settings.toml` kept by a dotfiles manager is a symbolic link to a file elsewhere. A
/// change made in the app goes to that file and the link stays a link; replacing the link
/// with a plain file would cut the settings off from the user's dotfiles without a word.
#[test]
fn saving_through_a_symbolic_link_writes_the_linked_file_and_keeps_the_link() {
    let (root, paths) = temp_paths();
    let dotfiles = root.path().join("dotfiles");
    fs::create_dir_all(&dotfiles).unwrap();
    let kept = dotfiles.join("settings.toml");
    fs::write(&kept, "# mine\n[appearance]\ntheme = \"dark\"\n").unwrap();
    fs::create_dir_all(&paths.config).unwrap();
    std::os::unix::fs::symlink(&kept, paths.settings_file()).unwrap();

    let (mut settings, _) = load_settings(&paths);
    settings.appearance.theme = ThemeSetting::Light;
    save_settings(&paths, &settings).unwrap();

    let link = fs::symlink_metadata(paths.settings_file()).unwrap();
    assert!(link.file_type().is_symlink(), "the link is kept");
    assert_eq!(fs::read_link(paths.settings_file()).unwrap(), kept);
    let text = fs::read_to_string(&kept).unwrap();
    assert_eq!(text, "# mine\n[appearance]\ntheme = \"light\"\n");
    assert_eq!(
        dir_names(&dotfiles),
        ["settings.toml"],
        "no temporary file left"
    );
}

mod carry_changes_proptests {
    use lycoris_store::{FontChoice, Settings, ThemeSetting, carry_changes};
    use proptest::prelude::*;

    fn theme() -> impl Strategy<Value = ThemeSetting> {
        prop_oneof![
            Just(ThemeSetting::System),
            Just(ThemeSetting::Light),
            Just(ThemeSetting::Dark),
        ]
    }

    fn font_choice() -> impl Strategy<Value = FontChoice> {
        prop_oneof![
            Just(FontChoice::Bundled),
            Just(FontChoice::Desktop),
            "[a-z]{1,8}".prop_map(FontChoice::Family),
        ]
    }

    fn settings_strategy() -> impl Strategy<Value = Settings> {
        (
            theme(),
            1u32..=8,
            any::<bool>(),
            any::<bool>(),
            font_choice(),
        )
            .prop_map(|(theme, tab_width, wrap, ligatures, font)| {
                let mut s = Settings::default();
                s.appearance.theme = theme;
                s.diff.tab_width = tab_width;
                s.diff.wrap = wrap;
                s.appearance.ligatures = ligatures;
                s.appearance.code_font = font;
                s
            })
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(48))]

        /// Three-way `carry_changes(file, base, mine)` obeys its algebraic laws:
        /// - unchanged in app (`mine == base`) keeps `file` whole;
        /// - unchanged on disk (`file == base`) keeps `mine` whole;
        /// - disjoint edits on `file` and `mine` from `base` both survive.
        #[test]
        fn carry_changes_obeys_three_way_merge_laws(
            base in settings_strategy(),
            file in settings_strategy(),
            mine in settings_strategy(),
        ) {
            prop_assert_eq!(&carry_changes(&file, &base, &base).unwrap(), &file);
            prop_assert_eq!(&carry_changes(&base, &base, &mine).unwrap(), &mine);

            // Disjoint edits: file changes diff.tab_width & appearance.code_font;
            // app (`mine`) changes appearance.theme & diff.wrap.
            let mut f = base.clone();
            f.diff.tab_width = file.diff.tab_width;
            f.appearance.code_font = file.appearance.code_font;
            let mut m = base.clone();
            m.appearance.theme = mine.appearance.theme;
            m.diff.wrap = mine.diff.wrap;

            let merged = carry_changes(&f, &base, &m).unwrap();
            prop_assert_eq!(merged.diff.tab_width, f.diff.tab_width);
            prop_assert_eq!(merged.appearance.code_font, f.appearance.code_font);
            prop_assert_eq!(merged.appearance.theme, m.appearance.theme);
            prop_assert_eq!(merged.diff.wrap, m.diff.wrap);
        }
    }
}
