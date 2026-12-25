//! Persistence: where files live, settings, the app database, the API cache and secrets.
//!
//! - [`Paths`]: the XDG config, data, state, cache and runtime directories, resolved once in
//!   `main` with [`Paths::from_env`] and passed down. Tests use [`Paths::under`] a temporary
//!   directory, so nothing here ever needs the real home directory.
//! - [`Settings`]: the typed `settings.toml` ([`load_settings`], [`save_settings`]). Every
//!   field has a default; unknown keys are kept and reported; bad values fall back to their
//!   defaults one key at a time; a file that is not TOML is backed up and defaults load at
//!   start, while a reload ([`read_settings`]) changes nothing on disk. Loading never fails,
//!   it returns [`SettingsWarning`]s. Saves are atomic and edit the user's file in place
//!   (`toml_edit`): comments, key order and formatting survive, and only changed values are
//!   rewritten.
//! - [`rotate_log`]: one previous log is kept as `lycoris.log.1`.
//! - [`DataDb`] (`data/lycoris.sqlite3`): the repository list ([`RepoId`]), the operation
//!   journal behind undo, queued GitHub writes, unsent composer text ([`DraftRow`]) and
//!   remembered interface state ([`UiScope`]: the window's place, the sidebar, last screens).
//!   Survives "Clear cache".
//! - [`CacheDb`] (`cache/github.sqlite3`): HTTP responses with their validators and
//!   zlib-compressed bodies, sync progress per scope, normalized rows for GitHub lists and an
//!   FTS5 index for offline search. Always safe to delete.
//! - Secrets: the [`SecretStore`] trait keyed by [`AccountKey`]. [`KeyringStore`] keeps
//!   tokens in the Secret Service through `oo7`; [`MemoryStore`] keeps them for this process
//!   only (tests, and sessions without a keyring). There is no plaintext fallback, and
//!   [`StoredToken`] never prints its value.
//!
//! Both databases use WAL, `synchronous=NORMAL`, `foreign_keys=ON` and a 2 s busy timeout,
//! and migrate by `PRAGMA user_version`; a file from a newer build is refused untouched.
//! Opaque record bytes (oplog entries, queued writes, response bodies) are encoded by the
//! crates that own their meaning; the store indexes them by repository, kind and time.
//!
//! # Boundary
//!
//! - No GPUI, no git, no network.
//! - The only crate that writes app files under the XDG directories.
//!
//! # Threading
//!
//! Blocking API, called from background tasks, never from the UI thread. [`DataDb`] and
//! [`CacheDb`] are `Send + Sync` (share them in an `Arc`): writes are serialized on one
//! connection, reads run concurrently on a small pool of read-only connections.
//! [`KeyringStore`] blocks on D-Bus.

mod atomic;
mod cache_db;
mod data_db;
mod error;
mod keyring;
mod log_file;
mod paths;
mod secrets;
mod settings;
mod settings_file;
mod sqlite;

pub use atomic::create_private_dir;
pub use atomic::write_atomic;
pub use cache_db::RecentPush;
pub use cache_db::{
    AVATAR_BUDGET, CacheDb, CachedDetail, CachedIssue, CachedNotification, CachedPull,
    CachedReference, CachedRepo, CachedRepoId, CachedResponse, CachedRun, DETAIL_MAX_AGE, Evicted,
    JOB_LOG_BUDGET, JobLogKey, RESPONSE_MAX_AGE, RUNS_KEPT, SearchEntry, SyncState,
};
pub use data_db::RemoteOnlyBranches;
pub use data_db::{
    DataDb, NewOplogEntry, NewPendingWrite, OplogEntry, OplogId, PendingWrite, PendingWriteId,
    RepoEntry, RepoId,
};
pub use error::StoreError;
pub use keyring::KeyringStore;
pub use log_file::{LOG_FILE_NAME, PREVIOUS_LOG_FILE_NAME, rotate_log};
pub use paths::Paths;
pub use secrets::{AccountKey, MemoryStore, SecretError, SecretStore, StoredToken};
pub use settings::BackgroundSettings;
pub use settings::MergeSettings;
pub use settings::UploadSettings;
pub use settings::{
    AccentSetting, AppearanceSettings, BehaviourSettings, DiffSettings, DiffView, FontChoice,
    GITHUB_COM_CLIENT_ID, GitHubHost, GitHubSettings, GitSettings, IntegrationSettings,
    NotificationSettings, SETTINGS_VERSION, SavedQuery, Settings, StagingMode, SwitchWithChanges,
    ThemeSetting,
};
// `[commit]` (emoji completion).
pub use settings::{CommitSettings, EmojiStyle};
// `[worktrees]`.
pub use settings::SavedView;
pub use settings::WorktreeSettings;
// `[[commands]]`.
pub use settings::{DateSetting, DensitySetting};
pub use settings::{UserCommand, UserCommandProblem, UserCommands};
// `[git] update_from_default`.
pub use settings::UpdateFromDefault;
pub use settings_file::{
    RETIRED_KEYS, SettingsWarning, carry_changes, load_settings, read_settings, save_settings,
};
mod lease;
pub use lease::Lease;
pub use lease::{PrimaryLock, take_primary_in};
mod drafts;
pub use drafts::{DraftChange, DraftRow, DraftRowKey, ItemDraftKey};
mod pins;
pub use pins::{BranchPin, BranchSort, MAX_ALIAS_CHARS, clean_alias};
mod contribution;
pub use contribution::ContributionTarget;
// Per-repository settings (the editor override).
mod repo_settings;
// Remembered interface state (the window, the sidebar, last screens).
mod ui_state;
pub use ui_state::{UiScope, UiStateChange, UiStateEntry};
