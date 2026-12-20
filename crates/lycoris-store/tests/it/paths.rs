//! Directory layout.

use std::path::Path;

use lycoris_store::Paths;

#[test]
fn under_places_every_directory_and_file_below_the_root() {
    let root = Path::new("/tmp/lycoris-paths-test");
    let paths = Paths::under(root);

    assert_eq!(paths.config, root.join("config"));
    assert_eq!(paths.data, root.join("data"));
    assert_eq!(paths.state, root.join("state"));
    assert_eq!(paths.cache, root.join("cache"));
    assert_eq!(
        paths.runtime.as_deref(),
        Some(root.join("runtime").as_path())
    );
    assert_eq!(paths.settings_file(), root.join("config/settings.toml"));
    assert_eq!(paths.keymap_file(), root.join("config/keymap.toml"));
    assert_eq!(paths.log_dir(), root.join("state/logs"));
    assert_eq!(paths.data_db_file(), root.join("data/lycoris.sqlite3"));
    assert_eq!(paths.cache_db_file(), root.join("cache/github.sqlite3"));
    // The desktop's autostart directory is a sibling of the app's configuration directory.
    assert_eq!(
        paths.autostart_file(),
        Some(root.join("autostart/dev.lycoris.Lycoris.desktop"))
    );
}

/// Resolution only reads the environment; nothing is created or written.
#[test]
fn from_env_resolves_absolute_per_app_directories() {
    let paths = Paths::from_env().expect("the test environment has a home directory");

    for dir in [&paths.config, &paths.data, &paths.state, &paths.cache] {
        assert!(dir.is_absolute(), "{} is not absolute", dir.display());
        assert_eq!(
            dir.file_name().and_then(|name| name.to_str()),
            Some("lycoris")
        );
    }
    assert_ne!(paths.config, paths.data);
    assert_ne!(paths.state, paths.cache);
    if let Some(runtime) = &paths.runtime {
        assert!(runtime.ends_with("lycoris"));
    }
}

/// Settings, databases (with their `-wal` and `-shm` files) and the log hold account names and
/// private repositories' data: created from nothing, every directory is `0700` and every file
/// `0600`, though the test runs with the usual `022` umask.
#[test]
fn what_the_app_creates_is_private_to_the_user() {
    use std::os::unix::fs::PermissionsExt as _;

    let root = tempfile::tempdir().unwrap();
    let paths = Paths::under(root.path());
    lycoris_store::save_settings(&paths, &lycoris_store::Settings::default()).unwrap();
    let _data = lycoris_store::DataDb::open(&paths).unwrap();
    let _cache = lycoris_store::CacheDb::open(&paths).unwrap();
    let log = lycoris_store::rotate_log(&paths).unwrap();

    let mut seen = Vec::new();
    let mut pending = vec![root.path().to_owned()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            let meta = std::fs::symlink_metadata(&path).unwrap();
            let mode = meta.permissions().mode() & 0o777;
            let wanted = if meta.is_dir() { 0o700 } else { 0o600 };
            assert_eq!(mode, wanted, "{} is {mode:o}", path.display());
            if meta.is_dir() {
                pending.push(path.clone());
            }
            seen.push(path);
        }
    }
    for expected in [
        paths.settings_file(),
        paths.data_db_file(),
        paths.cache_db_file(),
        log,
    ] {
        assert!(
            seen.contains(&expected),
            "{} was checked",
            expected.display()
        );
    }
    let wal = format!("{}-wal", paths.data_db_file().display());
    assert!(
        seen.iter().any(|path| path.to_str() == Some(wal.as_str())),
        "the write-ahead log was checked: {seen:?}"
    );
}

/// The session fallback lives in a shared temporary directory, where another
/// local user can create the name the app would pick before it runs. A session directory
/// is therefore fresh, unguessable and private, and never one that was already there.
#[test]
fn a_session_directory_is_fresh_private_and_never_one_planted_before() {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

    let shared = tempfile::tempdir().unwrap();
    // What a local attacker prepares: the name derived from the process id, open to all.
    let planted = shared
        .path()
        .join(format!("lycoris-session-{}", std::process::id()));
    std::fs::create_dir(&planted).unwrap();
    std::fs::set_permissions(&planted, std::fs::Permissions::from_mode(0o777)).unwrap();

    let first = Paths::session(shared.path()).unwrap();
    let second = Paths::session(shared.path()).unwrap();
    let root = first.data.parent().unwrap().to_owned();

    assert_eq!(
        first,
        Paths::under(&root),
        "the usual layout under the root"
    );
    assert_eq!(root.parent(), Some(shared.path()));
    assert_ne!(root, planted, "the predictable name is never used");
    assert_ne!(first, second, "each session gets a directory of its own");
    let metadata = std::fs::symlink_metadata(&root).unwrap();
    assert!(metadata.is_dir());
    assert_eq!(metadata.permissions().mode() & 0o777, 0o700);
    assert_eq!(
        metadata.uid(),
        std::fs::metadata(shared.path()).unwrap().uid()
    );
    assert!(
        std::fs::read_dir(&planted).unwrap().next().is_none(),
        "nothing lands in the planted directory"
    );
}

/// A directory the app keeps data in is made the user's alone when it is theirs, and
/// refused when it is another user's (root's `/tmp` stands in for one planted by another
/// user). `write_atomic` leaves the folder it writes into as it is: the desktop shares some
/// (`~/.config/autostart`).
#[test]
fn a_private_directory_is_made_ours_alone_or_refused() {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
    let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o7777;
    let base = tempfile::tempdir().unwrap();

    let open = base.path().join("open");
    std::fs::create_dir(&open).unwrap();
    std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o777)).unwrap();
    lycoris_store::create_private_dir(&open).unwrap();
    assert_eq!(mode(&open), 0o700, "an open directory of ours is closed");

    let fresh = base.path().join("new/nested");
    lycoris_store::create_private_dir(&fresh).unwrap();
    assert_eq!(mode(&fresh), 0o700);
    assert_eq!(mode(fresh.parent().unwrap()), 0o700);

    let tmp = Path::new("/tmp");
    let ours = std::fs::metadata(base.path()).unwrap().uid();
    assert_ne!(
        std::fs::metadata(tmp).unwrap().uid(),
        ours,
        "the fixture is not ours"
    );
    let before = mode(tmp);
    let error = lycoris_store::create_private_dir(tmp).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
    assert!(error.to_string().contains("another user"), "{error}");
    assert_eq!(mode(tmp), before);

    let shared = base.path().join("autostart");
    std::fs::create_dir(&shared).unwrap();
    std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o755)).unwrap();
    lycoris_store::write_atomic(&shared.join("lycoris.desktop"), b"[Desktop Entry]\n").unwrap();
    assert_eq!(mode(&shared), 0o755, "a shared folder keeps its mode");
}
