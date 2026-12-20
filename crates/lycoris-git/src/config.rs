//! git configuration through `git config`: reading and writing one file's values (identity,
//! `pull.rebase`, `commit.gpgSign` in Settings), the value git itself uses
//! (`commit.gpgSign`, `gpg.format`), and trusting a folder (`safe.directory`).
//!
//! Everything runs the user's `git`, so includes, conditional includes and the
//! `GIT_CONFIG_COUNT` entries of the environment count exactly as on the command line, and a
//! write edits the file the way `git config` does (locking it, keeping the rest of it). The
//! key always comes right after `--end-of-options`, so a value starting with `-` is a value.
//!
//! Writes here are not destructive (no oplog entry): a configuration value is not work that
//! can be lost, and Settings shows the value it replaces.

use std::path::Path;

use crate::{GitCommand, GitEnv, GitError, Interrupt, Repository};

/// The configuration file a read or write uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ConfigScope {
    /// The user's global file (`~/.gitconfig` or `$XDG_CONFIG_HOME/git/config`; git picks it).
    Global,
    /// The repository's own file (`.git/config`, the common one for a linked worktree).
    Local,
}

impl ConfigScope {
    fn flag(self) -> &'static str {
        match self {
            ConfigScope::Global => "--global",
            ConfigScope::Local => "--local",
        }
    }
}

impl Repository {
    /// The value of `key` in one configuration file (`git config <scope> --get`), `None` when
    /// that file does not set it. With several values the last one wins, as in git. Blocks.
    pub fn config_get(&self, key: &str, scope: ConfigScope) -> Result<Option<String>, GitError> {
        get(self.git(), key, Some(scope), &[])
    }

    /// The value of `key` as git uses it in this repository: every file (system, global,
    /// local, worktree, includes) and the environment's `GIT_CONFIG_COUNT` entries, the last
    /// one winning. `None` when nothing sets it. For settings that change what git does
    /// (`commit.template`, `commit.gpgSign`, `gpg.format`). Blocks.
    pub fn config_value(&self, key: &str) -> Result<Option<String>, GitError> {
        get(self.git(), key, None, &[])
    }

    /// Sets `key` to `value` in one configuration file, replacing every value it had there
    /// (`git config <scope> --replace-all`), or with `None` removes it (`--unset-all`; a key
    /// that was not set is not an error).
    ///
    /// Not destructive: no oplog entry. A local write changes the configuration the open
    /// repository read at open; the state layer re-opens it after a job that writes the
    /// configuration. Blocks.
    pub fn config_set(
        &self,
        key: &str,
        value: Option<&str>,
        scope: ConfigScope,
    ) -> Result<(), GitError> {
        set(self.git(), key, value, scope)
    }
}

/// The value of `key` in the user's global configuration file and the files it includes,
/// without a repository (the first-run identity step, Settings). `None` when they do not set
/// it. Includes are followed (`--includes`, which git leaves off when one file is named): a
/// dotfiles layout often keeps `user.name` in an included file, and git uses it. Blocks.
pub fn config_get_global(key: &str, env: &GitEnv) -> Result<Option<String>, GitError> {
    get(
        outside_repositories(env),
        key,
        Some(ConfigScope::Global),
        &["--includes"],
    )
}

/// [`config_get_global`] for a setting that is a boolean or a word (`commit.gpgSign`,
/// `pull.rebase`), read as git reads it (`--type=bool-or-str`): a key written with no `=`
/// is `"true"`, one written `key =` is `"false"`, any other boolean spelling is `"true"` or
/// `"false"`, and a word (`merges`) is kept. The raw value cannot tell the first two apart:
/// both are empty. Not for names or paths, which a word like `yes` would turn into `"true"`.
/// Blocks.
pub fn config_get_global_flag(key: &str, env: &GitEnv) -> Result<Option<String>, GitError> {
    get(
        outside_repositories(env),
        key,
        Some(ConfigScope::Global),
        &["--includes", "--type=bool-or-str"],
    )
}

/// Sets (or with `None` removes) `key` in the user's global configuration file, without a
/// repository (the first-run identity step). Blocks.
pub fn config_set_global(key: &str, value: Option<&str>, env: &GitEnv) -> Result<(), GitError> {
    set(outside_repositories(env), key, value, ConfigScope::Global)
}

/// Adds `path` to the user's `safe.directory` list (`git config --global --add`), so git works
/// in a repository another user owns ("Trust this folder"). Run it only on the user's
/// explicit request: it is the one place Lycoris edits the global configuration on its own
/// initiative. Adding a folder that is already listed adds it again, which git ignores. Blocks.
pub fn trust_directory(path: &Path, env: &GitEnv) -> Result<(), GitError> {
    // Outside the untrusted repository, which git would refuse to discover.
    outside_repositories(env)
        .args([
            "config",
            "--global",
            "--add",
            "--end-of-options",
            "safe.directory",
        ])
        .arg(path)
        .run(&Interrupt::new())?
        .ensure_success()
        .map(drop)
}

/// A git command that runs outside every repository, for global configuration.
fn outside_repositories(env: &GitEnv) -> GitCommand<'static> {
    GitCommand::new(Path::new("/")).env(env)
}

/// `git config <scope> <options> --get key`: `options` are read flags such as `--includes`
/// and `--type=…`.
fn get(
    command: GitCommand<'_>,
    key: &str,
    scope: Option<ConfigScope>,
    options: &[&str],
) -> Result<Option<String>, GitError> {
    let output = command
        .arg("config")
        .args(scope.map(ConfigScope::flag))
        .args(options)
        .args(["--get", "--end-of-options", key])
        .background_read()
        .run(&Interrupt::new())?;
    match output.code() {
        // git ends every value with a newline; the value itself may hold more.
        Some(0) => {
            let mut value = String::from_utf8_lossy(&output.stdout).into_owned();
            if value.ends_with('\n') {
                value.pop();
            }
            Ok(Some(value))
        }
        // Exit code 1 with nothing on stderr means "not set"; an invalid key also exits 1 but
        // says why.
        Some(1) if output.stderr.trim_ascii().is_empty() => Ok(None),
        _ => Err(output.into_failure()),
    }
}

fn set(
    command: GitCommand<'_>,
    key: &str,
    value: Option<&str>,
    scope: ConfigScope,
) -> Result<(), GitError> {
    let command = command.args(["config", scope.flag()]);
    let output = match value {
        Some(value) => command
            .args(["--replace-all", "--end-of-options", key, value])
            .run(&Interrupt::new())?,
        None => command
            .args(["--unset-all", "--end-of-options", key])
            .run(&Interrupt::new())?,
    };
    match output.code() {
        Some(0) => Ok(()),
        // `--unset-all` of a key the file does not have: already the wanted state.
        Some(5) if value.is_none() => Ok(()),
        _ => Err(output.into_failure()),
    }
}
