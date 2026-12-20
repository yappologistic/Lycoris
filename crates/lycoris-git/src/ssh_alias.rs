//! SSH host aliases in remote URLs.
//!
//! People with two GitHub accounts usually tell them apart with an alias in `~/.ssh/config`:
//!
//! ```text
//! Host github-work
//!     HostName github.com
//!     IdentityFile ~/.ssh/work
//! ```
//!
//! and remotes such as `git@github-work:me/repo.git`. git and ssh connect to github.com, but
//! the URL names `github-work`, so [`parse_remote_url`](crate::parse_remote_url) alone would
//! report a host no account belongs to. [`SshAliases`] maps such an alias to the host ssh
//! really connects to, as `ssh -G <alias>` prints it.
//!
//! How it is used:
//!
//! - [`Repository::remotes`](crate::Repository::remotes), a background read, calls
//!   [`SshAliases::resolve`] for every remote URL. That runs `ssh -G` at most once per alias
//!   for the life of the process (with a [`RESOLVE_DEADLINE`]), and never for `https://`
//!   URLs, for github.com and its other names, or for hosts registered with
//!   [`SshAliases::add_known_host`] (the hosts of signed-in accounts).
//! - [`parse_remote_url`](crate::parse_remote_url) only reads the cache, so it stays cheap on
//!   any thread. A URL parsed before its alias was resolved keeps the alias as its host.
//!
//! The output of ssh is untrusted: only a `hostname` line holding one plain host name is
//! taken (letters, digits, `-` and `.`), anything else leaves the alias as it is. Edits to
//! the ssh configuration are seen at the next start.
//!
//! Threading: every method is safe from any thread; [`SshAliases::resolve`] blocks (it may
//! run ssh) and belongs off the UI thread. Two threads resolving the same alias at once run
//! ssh once; the second waits for the first.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use bstr::{BStr, ByteSlice};
use parking_lot::{Mutex, RwLock};

use crate::{GitEnv, Interrupt, ToolCommand};

/// The longest `ssh -G` may take. It reads configuration files and connects nowhere, but a
/// `Match exec` line can run any command.
pub const RESOLVE_DEADLINE: Duration = Duration::from_secs(2);

/// Host names that are github.com itself, never an alias to resolve.
const GITHUB_HOSTS: [&str; 3] = ["github.com", "ssh.github.com", "www.github.com"];

/// Reads the effective ssh configuration for one host. The application uses
/// [`SshConfigResolver`]; tests use a fake.
pub trait HostResolver: Send + Sync {
    /// The output of `ssh -G <alias>` (one `keyword value` pair per line), or `None` when ssh
    /// could not answer. The text is untrusted.
    fn ssh_config(&self, alias: &str, env: &GitEnv) -> Option<String>;
}

/// Runs `ssh -G -- <alias>` through [`ToolCommand`] with a [`RESOLVE_DEADLINE`].
///
/// When the environment overrides `HOME` (the hermetic test environment), ssh is pointed at
/// `$HOME/.ssh/config` with `-F`: ssh looks up the home folder in the password database, not
/// in `HOME`, and would otherwise read the developer's own configuration.
#[derive(Debug, Default, Clone, Copy)]
pub struct SshConfigResolver;

impl HostResolver for SshConfigResolver {
    fn ssh_config(&self, alias: &str, env: &GitEnv) -> Option<String> {
        let mut command = ToolCommand::new("ssh").arg("-G");
        if let Some(Some(home)) = env.var("HOME") {
            let config = std::path::Path::new(home).join(".ssh").join("config");
            command = command.arg("-F").arg(config);
        }
        let output = command
            .args(["--", alias])
            .deadline(RESOLVE_DEADLINE)
            .run(&Interrupt::new())
            .map_err(|error| tracing::debug!(%error, "ssh -G did not run"))
            .ok()?;
        if !output.success() {
            tracing::debug!(code = ?output.code(), "ssh -G failed");
            return None;
        }
        String::from_utf8(output.stdout).ok()
    }
}

/// The process-wide cache of resolved SSH host aliases:
/// [`Repository::remotes`](crate::Repository::remotes) fills it, at most one `ssh -G` per
/// alias, and [`parse_remote_url`](crate::parse_remote_url) reads it without running ssh.
pub struct SshAliases {
    resolver: Box<dyn HostResolver>,
    /// Lower-case hosts never to resolve: the hosts of configured accounts.
    known: RwLock<HashSet<String>>,
    /// Alias (lower case) to the host ssh connects to; `None` when it is no alias (ssh named
    /// the same host) or could not be resolved. The cell makes concurrent resolutions of one
    /// alias run ssh once.
    hosts: Mutex<HashMap<String, Arc<OnceLock<Option<String>>>>>,
}

impl std::fmt::Debug for SshAliases {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SshAliases").finish_non_exhaustive()
    }
}

static GLOBAL: OnceLock<SshAliases> = OnceLock::new();

/// The cache [`Repository::remotes`](crate::Repository::remotes) fills and
/// [`parse_remote_url`](crate::parse_remote_url) reads, with [`SshConfigResolver`] unless a
/// test installed another resolver first ([`install_host_resolver`]).
pub fn ssh_aliases() -> &'static SshAliases {
    GLOBAL.get_or_init(|| SshAliases::new(SshConfigResolver))
}

/// Makes the process-wide cache use `resolver`. For tests (each runs in its own process under
/// nextest); returns `false`, changing nothing, once the cache exists.
pub fn install_host_resolver(resolver: impl HostResolver + 'static) -> bool {
    GLOBAL.set(SshAliases::new(resolver)).is_ok()
}

impl SshAliases {
    /// An empty cache over `resolver`.
    pub fn new(resolver: impl HostResolver + 'static) -> SshAliases {
        SshAliases {
            resolver: Box::new(resolver),
            known: RwLock::new(HashSet::new()),
            hosts: Mutex::new(HashMap::new()),
        }
    }

    /// Registers `host` as a real host (an account's), so it is never sent to ssh.
    pub fn add_known_host(&self, host: &str) {
        self.known.write().insert(host.to_ascii_lowercase());
    }

    /// Resolves the host of `url` if it is an SSH URL whose host may be an alias. Blocks
    /// while ssh runs, the first time for each alias only; call it off the UI thread.
    pub fn resolve(&self, url: &BStr, env: &GitEnv) {
        let Some(alias) = self.candidate(url) else {
            return;
        };
        let cell = self.hosts.lock().entry(alias.clone()).or_default().clone();
        cell.get_or_init(|| {
            let resolved = self
                .resolver
                .ssh_config(&alias, env)
                .and_then(|output| hostname_line(&output))
                .filter(|host| *host != alias);
            if let Some(host) = &resolved {
                tracing::debug!(%alias, %host, "resolved an ssh host alias");
            }
            resolved
        });
    }

    /// The host `alias` stands for, if it was resolved to another host. Never runs ssh.
    pub fn resolved(&self, alias: &str) -> Option<String> {
        self.hosts
            .lock()
            .get(&alias.to_ascii_lowercase())
            .and_then(|cell| cell.get().cloned().flatten())
    }

    /// The lower-case host of `url` when it is worth asking ssh about: an SSH URL (scp-like
    /// or `ssh://`) with a host that is not github.com, not known, and plain enough to pass
    /// to ssh as an argument.
    fn candidate(&self, url: &BStr) -> Option<String> {
        let parsed = gix::url::parse(url.trim().as_bstr()).ok()?;
        if parsed.scheme != gix::url::Scheme::Ssh {
            return None;
        }
        let host = parsed.host()?.to_ascii_lowercase();
        let plain = !host.is_empty()
            && host.len() <= 253
            && !host.starts_with(['-', '.'])
            && host
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_'));
        let known = GITHUB_HOSTS.contains(&host.as_str()) || self.known.read().contains(&host);
        (plain && !known).then_some(host)
    }
}

/// The host name of the first `hostname` line of `ssh -G` output, in lower case, when it is a
/// plain DNS name or IPv4 address: labels of 1 to 63 letters, digits and inner `-`, at most
/// 253 characters in all. Anything else (spaces, `%` tokens, options) gives `None`.
fn hostname_line(output: &str) -> Option<String> {
    let line = output.lines().find_map(|line| {
        let mut words = line.split_ascii_whitespace();
        (words.next()? == "hostname").then_some(words)
    });
    let mut words = line?;
    let host = words.next()?;
    if words.next().is_some() {
        return None;
    }
    let host = host.strip_suffix('.').unwrap_or(host).to_ascii_lowercase();
    let label_ok = |label: &str| {
        (1..=63).contains(&label.len())
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    };
    (host.len() <= 253 && host.split('.').all(label_ok)).then_some(host)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use bstr::ByteSlice;
    use parking_lot::Mutex;

    use super::{HostResolver, SshAliases, hostname_line};
    use crate::GitEnv;

    /// Records every alias it is asked about and answers nothing.
    #[derive(Clone, Default)]
    struct Recorder(Arc<Mutex<Vec<String>>>);

    impl HostResolver for Recorder {
        fn ssh_config(&self, alias: &str, _env: &GitEnv) -> Option<String> {
            self.0.lock().push(alias.to_owned());
            None
        }
    }

    #[test]
    fn a_host_that_could_pass_for_an_ssh_option_never_reaches_ssh() {
        let recorder = Recorder::default();
        let aliases = SshAliases::new(recorder.clone());
        let env = GitEnv::user();
        for url in [
            "ssh://-oProxyCommand=touch/me/repo.git",
            "ssh://git@-oProxyCommand=touch/me/repo.git",
            "git@-oProxyCommand=touch:me/repo.git",
            "ssh://git@-Fconfig/me/repo.git",
            "git@-Fconfig:me/repo.git",
            "ssh://git@.hidden/me/repo.git",
            "ssh://git@[-oProxyCommand=touch]/me/repo.git",
        ] {
            // gix reads each as an SSH URL with that host, so only the filter keeps it from ssh.
            let parsed = gix::url::parse(url.as_bytes().as_bstr()).expect(url);
            assert_eq!(parsed.scheme, gix::url::Scheme::Ssh, "{url}");
            assert!(parsed.host().is_some(), "{url}");
            aliases.resolve(url.into(), &env);
        }
        assert_eq!(recorder.0.lock().clone(), Vec::<String>::new());
        // The same resolver is asked about a plain alias, so the empty list above is no accident.
        aliases.resolve("git@github-work:me/repo.git".into(), &env);
        assert_eq!(recorder.0.lock().clone(), ["github-work"]);
    }

    #[test]
    fn only_a_plain_host_name_is_taken_from_ssh_output() {
        let cases: [(&str, Option<&str>); 9] = [
            (
                "user git\nhostname github.com\nport 22\n",
                Some("github.com"),
            ),
            ("hostname GitHub.COM.\n", Some("github.com")),
            ("hostname 10.0.0.7\n", Some("10.0.0.7")),
            ("hostname github.com -oProxyCommand=x\n", None),
            ("hostname -oProxyCommand=x\n", None),
            ("hostname gh_work.example\n", None),
            ("hostname %h.example.com\n", None),
            ("hostnames github.com\n", None),
            ("user git\n", None),
        ];
        for (output, expected) in cases {
            assert_eq!(hostname_line(output).as_deref(), expected, "{output:?}");
        }
    }
}
