//! `GitEnv`: the environment overlay every git subprocess (and every gix open) runs with.

use std::ffi::{OsStr, OsString};
use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use super::LoginShell;

/// Variables git exports to hooks and aliases that bind it to one repository
/// (`git rev-parse --local-env-vars`, git 2.56). Lycoris may itself be started from a hook or an
/// alias; inheriting them would point every git command at that repository instead of the one
/// the command names.
const REPOSITORY_LOCAL: &[&str] = &[
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_CONFIG",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_OBJECT_DIRECTORY",
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_IMPLICIT_WORK_TREE",
    "GIT_GRAFT_FILE",
    "GIT_INDEX_FILE",
    "GIT_NO_REPLACE_OBJECTS",
    "GIT_REPLACE_REF_BASE",
    "GIT_PREFIX",
    "GIT_SHALLOW_FILE",
    "GIT_COMMON_DIR",
];

/// The variables of the runner's environment table that hold for every git run.
/// `None` removes the variable. Askpass and IPC variables belong to the credential layer and
/// are added per operation.
const GIT_VARS: &[(&str, Option<&str>)] = &[
    // Never prompt on a terminal: without a helper the operation fails instead of hanging.
    ("GIT_TERMINAL_PROMPT", Some("0")),
    // An unexpected editor launch accepts the default instead of hanging.
    ("GIT_EDITOR", Some("true")),
    ("GIT_SEQUENCE_EDITOR", Some("true")),
    ("GIT_MERGE_AUTOEDIT", Some("no")),
    ("GIT_PAGER", Some("cat")),
    ("PAGER", Some("cat")),
    // Diff output is parsed and turned back into patches: `GIT_DIFF_OPTS` would override the
    // command line's `--unified` (zero-context hunks need `--unidiff-zero` to apply), and an
    // external diff program would replace the patch text.
    ("GIT_DIFF_OPTS", None),
    ("GIT_EXTERNAL_DIFF", None),
    // English messages and progress phases (we match on them); LC_CTYPE and LANG stay so hooks
    // keep their encoding. LC_ALL would override all of that, so it goes.
    ("LC_ALL", None),
    ("LANGUAGE", None),
    ("LC_MESSAGES", Some("C")),
    // Tracing a user left on in their shell would fill the stderr tails shown in errors and
    // logs with request and packet lines (git redacts credentials there, unless told not to
    // with `GIT_TRACE_REDACT=0`, which goes too).
    ("GIT_TRACE", None),
    ("GIT_TRACE_CURL", None),
    ("GIT_TRACE_CURL_NO_DATA", None),
    ("GIT_CURL_VERBOSE", None),
    ("GIT_TRACE_PACKET", None),
    ("GIT_TRACE_PACK_ACCESS", None),
    ("GIT_TRACE_PERFORMANCE", None),
    ("GIT_TRACE_SETUP", None),
    ("GIT_TRACE_SHALLOW", None),
    ("GIT_TRACE2", None),
    ("GIT_TRACE2_EVENT", None),
    ("GIT_TRACE2_PERF", None),
    ("GIT_TRACE_REDACT", None),
];

/// Configuration injected into every git run through `GIT_CONFIG_COUNT` (never `-c`, which is
/// world-readable in `/proc/<pid>/cmdline`). Hooks, signing and credential helpers are left
/// exactly as the user configured them.
///
/// Hooks inherit this, so nothing here may break a git command in a hook. `diff.external` cannot
/// be switched off here for that reason (empty, it makes `git diff` fail): every `git diff` of
/// ours takes `--no-ext-diff` instead.
const GIT_CONFIG: &[(&str, &str)] = &[
    ("color.ui", "false"),
    ("core.quotePath", "false"),
    ("log.showSignature", "false"),
    ("diff.noprefix", "false"),
    ("diff.mnemonicPrefix", "false"),
    ("diff.relative", "false"),
    ("advice.detachedHead", "false"),
    ("advice.statusHints", "false"),
    ("advice.pushNonFFCurrent", "false"),
];

/// Fixed identity and time of the hermetic environment (the testkit uses the same values).
const HERMETIC_NAME: &str = "Lycoris Test";
const HERMETIC_EMAIL: &str = "test@lycoris.invalid";
const HERMETIC_DATE: &str = "@1700000000 +0000";

/// Which configuration files gix reads when opening a repository with this environment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GixConfigFiles {
    /// System, global and repository configuration, as git reads them for the user.
    User,
    /// Repository configuration only: the hermetic environment hides system and global files
    /// from git, so gix must not read the developer's `~/.gitconfig` either.
    RepositoryOnly,
}

/// The environment overlay for git subprocesses: variables set or removed on top of the
/// inherited environment, plus configuration passed through `GIT_CONFIG_COUNT`.
///
/// [`GitEnv::user`] is what the application uses. [`GitEnv::hermetic`] is for tests: no system
/// or global configuration except the fixture home's, a fixed identity and date, UTC, so the
/// developer's own git setup can never change a result. Both remove the repository-local
/// variables git exports to hooks.
///
/// The overlay never holds a token: credentials reach git through the helper protocol.
#[derive(Clone, Debug)]
pub struct GitEnv {
    /// Variables in application order; a later entry for the same name wins.
    vars: Vec<(OsString, Option<OsString>)>,
    /// `GIT_CONFIG_COUNT` entries in order (later entries win inside git).
    config: Vec<(String, String)>,
    scope: GixConfigFiles,
    /// The login shell whose environment lies under the overlay, if any.
    login: Option<Arc<LoginShell>>,
}

impl GitEnv {
    /// The environment for running git on the user's behalf: their configuration, hooks,
    /// signing and credential helpers, plus the runner's fixed overlay.
    pub fn user() -> GitEnv {
        let mut env = GitEnv {
            vars: Vec::new(),
            config: GIT_CONFIG
                .iter()
                .map(|&(key, value)| (key.to_owned(), value.to_owned()))
                .collect(),
            scope: GixConfigFiles::User,
            login: None,
        };
        for name in REPOSITORY_LOCAL {
            env.vars.push((name.into(), None));
        }
        for &(name, value) in GIT_VARS {
            env.vars.push((name.into(), value.map(OsString::from)));
        }
        env
    }

    /// A hermetic environment for tests whose global configuration is `home/.gitconfig` (which
    /// need not exist) and which ignores the system configuration.
    pub fn hermetic(home: &Path) -> GitEnv {
        let mut env = GitEnv::user();
        env.scope = GixConfigFiles::RepositoryOnly;
        let date = OsString::from(HERMETIC_DATE);
        let vars: [(&str, OsString); 12] = [
            ("HOME", home.into()),
            ("XDG_CONFIG_HOME", home.join(".config").into()),
            ("GIT_CONFIG_GLOBAL", home.join(".gitconfig").into()),
            ("GIT_CONFIG_NOSYSTEM", "1".into()),
            ("GIT_AUTHOR_NAME", HERMETIC_NAME.into()),
            ("GIT_AUTHOR_EMAIL", HERMETIC_EMAIL.into()),
            ("GIT_AUTHOR_DATE", date.clone()),
            ("GIT_COMMITTER_NAME", HERMETIC_NAME.into()),
            ("GIT_COMMITTER_EMAIL", HERMETIC_EMAIL.into()),
            ("GIT_COMMITTER_DATE", date),
            ("TZ", "UTC".into()),
            ("LC_CTYPE", "C".into()),
        ];
        for (name, value) in vars {
            env.vars.push((name.into(), Some(value)));
        }
        env
    }

    /// Lays the environment of `shell` under every command run with this environment: what
    /// the user's login shell adds or changes (`PATH` above all), so hooks, credential helpers
    /// and signers find what they find in a terminal. The overlay's own
    /// variables still win. The shell is read once, on the first command.
    #[must_use]
    pub fn with_login_shell(mut self, shell: Arc<LoginShell>) -> GitEnv {
        self.login = Some(shell);
        self
    }

    /// Sets `name` to `value` for every command run with this environment.
    #[must_use]
    pub fn with_var(mut self, name: impl Into<OsString>, value: impl Into<OsString>) -> GitEnv {
        self.vars.push((name.into(), Some(value.into())));
        self
    }

    /// Removes `name` from the environment of every command run with this environment.
    #[must_use]
    pub fn without_var(mut self, name: impl Into<OsString>) -> GitEnv {
        self.vars.push((name.into(), None));
        self
    }

    /// Adds a configuration entry passed through `GIT_CONFIG_COUNT`. It overrides every
    /// configuration file, so use it only for settings Lycoris must control.
    #[must_use]
    pub fn with_config(mut self, key: impl Into<String>, value: impl Into<String>) -> GitEnv {
        self.config.push((key.into(), value.into()));
        self
    }

    /// The effective value of `name` in the overlay: `Some(Some(v))` set, `Some(None)` removed,
    /// `None` inherited unchanged.
    #[expect(
        clippy::option_option,
        reason = "three states mirror Command::get_envs: set, removed, inherited"
    )]
    pub fn var(&self, name: impl AsRef<OsStr>) -> Option<Option<&OsStr>> {
        let name = name.as_ref();
        self.vars
            .iter()
            .rev()
            .find(|(candidate, _)| candidate == name)
            .map(|(_, value)| value.as_deref())
    }

    /// The configuration entries passed through `GIT_CONFIG_COUNT`, in order.
    pub fn config(&self) -> &[(String, String)] {
        &self.config
    }

    pub(crate) fn gix_config_files(&self) -> GixConfigFiles {
        self.scope
    }

    /// Applies the whole overlay to `command`, with `extra` configuration after this
    /// environment's own entries.
    pub(crate) fn apply(&self, command: &mut Command, extra: &[(String, String)]) {
        self.apply_vars(command);
        // Our count replaces any inherited GIT_CONFIG_COUNT (removed with the local variables).
        let entries = self.config.iter().chain(extra);
        let mut count = 0usize;
        for (index, (key, value)) in entries.enumerate() {
            command
                .env(format!("GIT_CONFIG_KEY_{index}"), key)
                .env(format!("GIT_CONFIG_VALUE_{index}"), value);
            count = index + 1;
        }
        if count > 0 {
            command.env("GIT_CONFIG_COUNT", count.to_string());
        }
    }

    /// Applies only the variables (no git configuration): for programs that are not git.
    pub(crate) fn apply_vars(&self, command: &mut Command) {
        if let Some(login) = &self.login {
            for (name, value) in login.environment() {
                command.env(name, value);
            }
        }
        for (name, value) in &self.vars {
            match value {
                Some(value) => command.env(name, value),
                None => command.env_remove(name),
            };
        }
    }
}

/// Whether `name` is one of the repository-local variables git exports to hooks.
pub(crate) fn is_repository_local(name: &OsStr) -> bool {
    REPOSITORY_LOCAL.iter().any(|local| name == *local)
}

/// Removes the repository-local git variables from `command` (for programs that are not git
/// but may run git themselves, such as editors and terminals).
pub(crate) fn remove_repository_local(command: &mut Command) {
    for name in REPOSITORY_LOCAL {
        command.env_remove(name);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[expect(
        clippy::disallowed_methods,
        reason = "builds a Command only to inspect its environment; nothing is spawned"
    )]
    fn apply_numbers_configuration_and_sets_the_count() {
        let env = GitEnv::user()
            .with_var("LYCORIS_PROBE", "1")
            .without_var("LYCORIS_GONE")
            .with_config("core.abbrev", "12");
        let mut command = Command::new("git");
        env.apply(
            &mut command,
            &[("user.useConfigOnly".into(), "true".into())],
        );
        let envs: Vec<(&OsStr, Option<&OsStr>)> = command.get_envs().collect();
        let get = |name: &str| {
            envs.iter()
                .find(|(key, _)| *key == OsStr::new(name))
                .map(|(_, value)| *value)
        };
        let total = env.config().len() + 1;
        assert_eq!(
            get("GIT_CONFIG_COUNT"),
            Some(Some(OsStr::new(&total.to_string())))
        );
        let last = total - 1;
        assert_eq!(
            get(&format!("GIT_CONFIG_KEY_{last}")),
            Some(Some(OsStr::new("user.useConfigOnly")))
        );
        assert_eq!(
            get(&format!("GIT_CONFIG_VALUE_{last}")),
            Some(Some(OsStr::new("true")))
        );
        assert_eq!(get("GIT_CONFIG_KEY_0"), Some(Some(OsStr::new("color.ui"))));
        assert_eq!(get("LYCORIS_PROBE"), Some(Some(OsStr::new("1"))));
        assert_eq!(get("LYCORIS_GONE"), Some(None), "removed, not inherited");
        assert_eq!(get("GIT_DIR"), Some(None));
        assert_eq!(get("GIT_TERMINAL_PROMPT"), Some(Some(OsStr::new("0"))));
    }

    #[test]
    fn user_environment_follows_the_runner_table() {
        let env = GitEnv::user();
        assert_eq!(env.var("GIT_TERMINAL_PROMPT"), Some(Some(OsStr::new("0"))));
        assert_eq!(env.var("LC_MESSAGES"), Some(Some(OsStr::new("C"))));
        assert_eq!(env.var("LC_ALL"), Some(None));
        assert_eq!(env.var("GIT_DIR"), Some(None));
        assert_eq!(
            env.var("GIT_DIFF_OPTS"),
            Some(None),
            "it overrides --unified"
        );
        assert_eq!(env.var("GIT_EXTERNAL_DIFF"), Some(None));
        for tracing in [
            "GIT_TRACE",
            "GIT_TRACE_CURL",
            "GIT_CURL_VERBOSE",
            "GIT_TRACE_PACKET",
            "GIT_TRACE2_EVENT",
            "GIT_TRACE_REDACT",
        ] {
            assert_eq!(env.var(tracing), Some(None), "{tracing} is unset");
        }
        assert_eq!(env.var("HOME"), None, "the user's HOME is inherited");
        assert!(
            env.config()
                .contains(&("color.ui".to_owned(), "false".to_owned()))
        );
        assert_eq!(env.gix_config_files(), GixConfigFiles::User);
    }

    #[test]
    fn later_entries_win() {
        let env = GitEnv::user()
            .with_var("LC_ALL", "C.UTF-8")
            .without_var("GIT_PAGER");
        assert_eq!(env.var("LC_ALL"), Some(Some(OsStr::new("C.UTF-8"))));
        assert_eq!(env.var("GIT_PAGER"), Some(None));
    }

    #[test]
    fn hermetic_environment_isolates_configuration() {
        let env = GitEnv::hermetic(Path::new("/fixture/home"));
        assert_eq!(
            env.var("GIT_CONFIG_GLOBAL"),
            Some(Some(OsStr::new("/fixture/home/.gitconfig")))
        );
        assert_eq!(env.var("GIT_CONFIG_NOSYSTEM"), Some(Some(OsStr::new("1"))));
        assert_eq!(env.gix_config_files(), GixConfigFiles::RepositoryOnly);
    }
}
