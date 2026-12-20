//! Where Lycoris keeps its files.

use std::path::{Path, PathBuf};

use etcetera::app_strategy::{AppStrategy, AppStrategyArgs, Xdg};

use crate::StoreError;

/// The per-user directories Lycoris reads and writes, resolved once and passed down.
///
/// `main` builds this with [`Paths::from_env`]; tests build it with [`Paths::under`] so they
/// never touch the real home directory. Nothing else in the app resolves directories.
/// The directories are not created here: each writer creates the one it needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    /// User-editable files: `settings.toml`, `keymap.toml` (`$XDG_CONFIG_HOME/lycoris`).
    pub config: PathBuf,
    /// Data that must survive "Clear cache": `lycoris.sqlite3` (`$XDG_DATA_HOME/lycoris`).
    pub data: PathBuf,
    /// Logs and other state worth keeping across runs (`$XDG_STATE_HOME/lycoris`).
    pub state: PathBuf,
    /// Always safe to delete: `github.sqlite3`, avatars (`$XDG_CACHE_HOME/lycoris`).
    pub cache: PathBuf,
    /// Per-session sockets for the credential helper (`$XDG_RUNTIME_DIR/lycoris`);
    /// `None` when `$XDG_RUNTIME_DIR` is unset or not absolute.
    pub runtime: Option<PathBuf>,
}

impl Paths {
    /// Resolves the XDG base directories from the environment, falling back to the XDG
    /// defaults under the home directory (`~/.config`, `~/.local/share`, ...).
    ///
    /// Relative `$XDG_*` values are ignored, as the XDG specification requires.
    pub fn from_env() -> Result<Paths, StoreError> {
        let strategy = Xdg::new(AppStrategyArgs {
            top_level_domain: "dev".to_owned(),
            author: "Lycoris".to_owned(),
            app_name: "Lycoris".to_owned(),
        })
        .map_err(|_| StoreError::NoHomeDir)?;
        // The XDG strategy always resolves a state directory; the fallback keeps the
        // spec's default should a future version of the crate stop doing so.
        let state = strategy
            .state_dir()
            .unwrap_or_else(|| strategy.home_dir().join(".local/state/lycoris"));
        Ok(Paths {
            config: strategy.config_dir(),
            data: strategy.data_dir(),
            state,
            cache: strategy.cache_dir(),
            runtime: strategy.runtime_dir(),
        })
    }

    /// A fresh set of directories for this run only, under `parent` (the system's temporary
    /// directory), for whatever cannot live in the user's own directories: the app database
    /// when its file cannot be opened, the GitHub cache likewise.
    ///
    /// `parent` is usually a shared `/tmp`, where another local user can create any name
    /// first. So the session directory gets an unpredictable name (`lycoris-session-XXXXXX`)
    /// and is created with mode 0700 in one step that fails rather than reuse an existing
    /// entry: no other user can own it, place files in it or read what the app writes there.
    /// It is kept after the run, as the user's own directories would be. Creates the
    /// directory, unlike [`Paths::under`].
    pub fn session(parent: &Path) -> Result<Paths, StoreError> {
        use std::os::unix::fs::PermissionsExt as _;

        let root = tempfile::Builder::new()
            .prefix("lycoris-session-")
            // tempfile's own default for a directory is 0755 (less the umask).
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in(parent)
            .map_err(StoreError::io("create a session directory in", parent))?
            .keep();
        Ok(Paths::under(&root))
    }

    /// Places every directory under `root` (`root/config`, `root/data`, `root/state`,
    /// `root/cache`, `root/runtime`), for tests and portable runs.
    pub fn under(root: &Path) -> Paths {
        Paths {
            config: root.join("config"),
            data: root.join("data"),
            state: root.join("state"),
            cache: root.join("cache"),
            runtime: Some(root.join("runtime")),
        }
    }

    /// The settings file, `config/settings.toml`.
    pub fn settings_file(&self) -> PathBuf {
        self.config.join("settings.toml")
    }

    /// The user's keymap overrides, `config/keymap.toml`.
    pub fn keymap_file(&self) -> PathBuf {
        self.config.join("keymap.toml")
    }

    /// The directory holding `lycoris.log` and the previous run's `lycoris.log.1`.
    pub fn log_dir(&self) -> PathBuf {
        self.state.join("logs")
    }

    /// The app database, `data/lycoris.sqlite3` (see [`DataDb`](crate::DataDb)).
    pub fn data_db_file(&self) -> PathBuf {
        self.data.join("lycoris.sqlite3")
    }

    /// The GitHub cache database, `cache/github.sqlite3` (see [`CacheDb`](crate::CacheDb)).
    pub fn cache_db_file(&self) -> PathBuf {
        self.cache.join("github.sqlite3")
    }

    /// The desktop's autostart entry for Lycoris,
    /// `$XDG_CONFIG_HOME/autostart/dev.lycoris.Lycoris.desktop`: next to the app's own
    /// configuration directory, where the XDG autostart specification looks. Under
    /// [`Paths::under`] that is `root/autostart/…`, so tests never touch the real one.
    /// `None` when the configuration directory has no parent.
    pub fn autostart_file(&self) -> Option<PathBuf> {
        Some(
            self.config
                .parent()?
                .join("autostart")
                .join("dev.lycoris.Lycoris.desktop"),
        )
    }
}
