//! Settings serialization round trip of GitHub hosts.

use lycoris_store::{Paths, Settings, load_settings, save_settings};

/// Counterexample: saving `Settings` with `github.hosts = vec![]` over an
/// existing `settings.toml` containing `[[github.hosts]]` empties the `ArrayOfTables`
/// (`merge_array_of_tables`), which `toml_edit` omits completely when serializing. Reloading
/// then resurrects `GitHubSettings::default().hosts` instead of the saved empty vector.
#[test]
fn clearing_github_hosts_over_existing_file_round_trips() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::under(dir.path());

    let initial = Settings::default();
    assert!(
        !initial.github.hosts.is_empty(),
        "default settings include github.com"
    );
    save_settings(&paths, &initial).unwrap();

    let mut cleared = initial;
    cleared.github.hosts.clear();
    save_settings(&paths, &cleared).unwrap();

    let (loaded, _warnings) = load_settings(&paths);
    assert_eq!(
        loaded.github.hosts, cleared.github.hosts,
        "load_settings(save_settings(s)) must preserve an empty github.hosts list"
    );
}
