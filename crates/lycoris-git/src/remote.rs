//! Remotes: listing, adding, renaming, re-pointing and removing them, checking that a URL
//! answers (and whether it has a branch yet), and recognising which hosted repository a
//! remote URL names.

use std::hash::{Hash, Hasher};

use bstr::{BStr, BString, ByteSlice};
use gix::remote::Direction;

use crate::{GitCommand, GitEnv, GitError, Interrupt, Repository};

/// A configured remote (`remote.<name>.*`).
///
/// URLs are the effective ones git connects to: `url.<base>.insteadOf` and `pushInsteadOf`
/// rewrites are applied, as `git remote get-url [--push]` reports them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Remote {
    /// The remote's name (`origin`).
    pub name: BString,
    /// Where fetches go; empty when only a push URL is configured.
    pub fetch_url: BString,
    /// Where pushes go: `remote.<name>.pushUrl`, or the fetch URL when none is set.
    pub push_url: BString,
}

/// The hosted repository a remote URL points at: `host/owner/name`. Two that differ only in
/// the case of the owner or the name are equal: they are the same repository.
#[derive(Clone, Debug)]
pub struct RemoteRepo {
    /// The host name in lower case, without a port or user (`github.com`, `ghe.example.com`).
    /// GitHub's SSH-over-HTTPS endpoint `ssh.github.com` and the web name `www.github.com` are
    /// reported as `github.com`: all three are the one site, with one set of accounts.
    pub host: String,
    /// The owning user or organisation.
    pub owner: String,
    /// The repository name, without a `.git` suffix.
    pub name: String,
}

/// GitHub's names ignore ASCII case: `git clone` of `Ada/Widgets` works for `ada/widgets`, and
/// GitHub's answers spell the name its own way.
impl PartialEq for RemoteRepo {
    fn eq(&self, other: &RemoteRepo) -> bool {
        self.host == other.host
            && self.owner.eq_ignore_ascii_case(&other.owner)
            && self.name.eq_ignore_ascii_case(&other.name)
    }
}

impl Eq for RemoteRepo {}

impl Hash for RemoteRepo {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.host.hash(state);
        for part in [&self.owner, &self.name] {
            for byte in part.bytes() {
                state.write_u8(byte.to_ascii_lowercase());
            }
            // No name holds this byte, so where one ends counts too.
            state.write_u8(0xff);
        }
    }
}

impl Repository {
    /// The configured remotes, sorted by name. A remote whose configuration gix cannot read
    /// (a malformed URL) is skipped with a warning rather than failing the whole list.
    ///
    /// The configuration is read afresh on every call (the repository handle otherwise keeps
    /// the configuration it was opened with), so a remote added since, by Lycoris or in a
    /// terminal, is listed.
    ///
    /// It also resolves the SSH host aliases the URLs use ([`SshAliases::resolve`]), so
    /// [`parse_remote_url`] then reports `git@github-work:me/repo.git` as github.com when
    /// `~/.ssh/config` says so. The first read naming a new alias may run `ssh -G` once, for at
    /// most [`RESOLVE_DEADLINE`](crate::RESOLVE_DEADLINE).
    ///
    /// [`SshAliases::resolve`]: crate::SshAliases::resolve
    pub fn remotes(&self) -> Result<Vec<Remote>, GitError> {
        let repo = self
            .fresh_gix()
            .map_err(|error| GitError::gix("cannot read the repository configuration", error))?;
        let mut remotes = Vec::new();
        for name in repo.remote_names() {
            let remote = match repo.find_remote(name.as_bstr()) {
                Ok(remote) => remote,
                Err(error) => {
                    tracing::warn!(remote = %name, %error, "skipping a remote that cannot be read");
                    continue;
                }
            };
            let url = |direction: Direction| {
                remote
                    .url(direction)
                    .map_or_else(BString::default, gix::Url::to_bstring)
            };
            remotes.push(Remote {
                name: name.clone(),
                fetch_url: url(Direction::Fetch),
                push_url: url(Direction::Push),
            });
        }
        let aliases = crate::ssh_aliases();
        for remote in &remotes {
            aliases.resolve(remote.fetch_url.as_bstr(), self.env());
            aliases.resolve(remote.push_url.as_bstr(), self.env());
        }
        Ok(remotes)
    }

    /// Adds remote `name` at `url` with git's default fetch refspec (`git remote add`). Fails
    /// when a remote of that name already exists or the name is not a valid remote name.
    ///
    /// Not destructive: no oplog entry. Used when publishing a repository.
    pub fn add_remote(&self, name: &str, url: &str) -> Result<(), GitError> {
        self.git()
            .args(["remote", "add", "--end-of-options", name, url])
            .run(&Interrupt::new())?
            .ensure_success()
            .map(drop)
    }

    /// Renames remote `from` to `to` (`git remote rename`): its settings, its
    /// remote-tracking branches (`refs/remotes/<to>/*`) and every branch's upstream setting
    /// follow. Fails when `from` does not exist, `to` already does, or `to` is not a valid
    /// remote name; nothing changes then.
    ///
    /// Not destructive (no object or branch is lost) and not in the oplog: the caller reports
    /// the rename as a configuration change.
    pub fn rename_remote(&self, from: &str, to: &str) -> Result<(), GitError> {
        self.git()
            .args(["remote", "rename", "--end-of-options", from, to])
            .run(&Interrupt::new())?
            .ensure_success()
            .map(drop)
    }
}

/// Whether a URL answers as a git remote ([`Repository::check_remote_url`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteCheck {
    /// git listed its branches: the URL names a repository this user can read.
    Reachable,
    /// git could not read it; `message` is what it said was wrong (not a repository, no
    /// access, unknown host, ...), without the `fatal:` prefix.
    Unreachable {
        /// git's explanation.
        message: BString,
    },
}

impl Repository {
    /// Points remote `name` at `url` for fetching (`git remote set-url`); a separate push URL
    /// (`remote.<name>.pushUrl`), when one is set, is left as it is. Fails when the remote
    /// does not exist.
    ///
    /// Not destructive and not in the oplog (a configuration change; the settings sheet shows
    /// the value it replaces). The state layer reopens the repository afterwards. Blocks.
    pub fn set_remote_url(&self, name: &str, url: &str) -> Result<(), GitError> {
        self.git()
            .args(["remote", "set-url", "--end-of-options", name, url])
            .run(&Interrupt::new())?
            .ensure_success()
            .map(drop)
    }

    /// Removes remote `name` (`git remote remove`): its settings, its remote-tracking
    /// branches and every branch's upstream setting that pointed at it. Local branches and
    /// their commits stay. Fails when the remote does not exist.
    ///
    /// Not in the oplog: nothing local is lost and adding the remote again and fetching
    /// brings the tracking branches back; the caller confirms first and names the URL so it
    /// can be added again. Blocks.
    pub fn remove_remote(&self, name: &str) -> Result<(), GitError> {
        self.git()
            .args(["remote", "remove", "--end-of-options", name])
            .run(&Interrupt::new())?
            .ensure_success()
            .map(drop)
    }

    /// Asks the remote at `url` for its branches (`git ls-remote --heads`), to validate a
    /// URL before it is saved. Runs in this repository so its URL rewrites apply, with the
    /// network environment `net` (the app's credential helper, as a fetch has; the
    /// repository's own [`env`](Self::env) where no credentials are needed); nothing is
    /// fetched or written.
    ///
    /// A network read: `interrupt` cancels it ([`GitError::Cancelled`]). A URL git cannot
    /// read is an outcome, not an error. Blocks.
    pub fn check_remote_url(
        &self,
        url: &str,
        net: &GitEnv,
        interrupt: &Interrupt,
    ) -> Result<RemoteCheck, GitError> {
        let output = self
            .network(net)
            .args(["ls-remote", "--heads", "--end-of-options", url])
            .background_read()
            .run(interrupt)?;
        if output.success() {
            return Ok(RemoteCheck::Reachable);
        }
        // git's first `fatal:` line says what is wrong ("... does not appear to be a git
        // repository"); what follows is general advice.
        let mut lines = output.stderr.lines().map(ByteSlice::trim);
        let message = lines
            .clone()
            .find_map(|line| line.strip_prefix(b"fatal: "))
            .or_else(|| lines.rfind(|line| !line.is_empty()))
            .map_or_else(BString::default, BString::from);
        Ok(RemoteCheck::Unreachable { message })
    }
}

/// Whether the remote at `url` lists at least one branch (`git ls-remote --heads`), asked
/// outside any repository with the network environment `net` (the app's credential helper,
/// as a clone has).
///
/// For waiting until a repository that was just created on a server has received its first
/// commit: a clone made before that checks out nothing. A URL git cannot read yet, or one
/// that answers with no branch, is `false`, not an error; nothing is fetched or written.
///
/// A network read: `interrupt` cancels it ([`GitError::Cancelled`]). Blocks.
pub fn remote_has_branches(
    url: &str,
    net: &GitEnv,
    interrupt: &Interrupt,
) -> Result<bool, GitError> {
    // A typed local path may start at the home folder, as in a shell.
    let url = crate::clone::expand_home(url, net);
    // Outside every repository: the answer does not depend on one.
    let output = GitCommand::new(std::path::Path::new("/"))
        .env(net)
        .args(["ls-remote", "--heads", "--end-of-options", url.as_ref()])
        .background_read()
        .run(interrupt)?;
    Ok(output.success() && !output.stdout.trim().is_empty())
}

/// Other names github.com answers to in a remote URL: SSH over the HTTPS port, and the web
/// address with `www`.
const GITHUB_COM_ALIASES: [&str; 2] = ["ssh.github.com", "www.github.com"];

/// Recognises `host/owner/name` in a remote URL: `https://` (with or without `.git`, a user or
/// a port), `ssh://` (with or without a port) and scp-like `[user@]host:owner/name` forms.
///
/// An SSH URL whose host is an alias that [`Repository::remotes`] has resolved (see
/// [`SshAliases`](crate::SshAliases)) reports the host the alias stands for. This function
/// never runs ssh itself, so it is cheap on any thread.
///
/// Returns `None` for anything else: local paths and `file://` URLs, URLs whose path is not
/// exactly `owner/name` (nested groups of other forges), and text that is not a URL.
///
/// ```
/// use lycoris_git::{RemoteRepo, parse_remote_url};
///
/// let repo = parse_remote_url("git@github.com:octocat/Hello-World.git".into());
/// assert_eq!(
///     repo,
///     Some(RemoteRepo {
///         host: "github.com".into(),
///         owner: "octocat".into(),
///         name: "Hello-World".into(),
///     })
/// );
/// ```
pub fn parse_remote_url(url: &BStr) -> Option<RemoteRepo> {
    use gix::url::Scheme;

    let url = url.trim().as_bstr();
    let parsed = gix::url::parse(url).ok()?;
    if !matches!(
        parsed.scheme,
        Scheme::Https | Scheme::Http | Scheme::Ssh | Scheme::Git
    ) {
        return None;
    }
    let host = parsed.host()?.to_ascii_lowercase();
    if host.is_empty() {
        return None;
    }
    // An SSH host alias already resolved in the background stands for its real host.
    let host = match parsed.scheme {
        Scheme::Ssh => crate::ssh_aliases().resolved(&host).unwrap_or(host),
        _ => host,
    };
    let host = if GITHUB_COM_ALIASES.contains(&host.as_str()) {
        "github.com".to_owned()
    } else {
        host
    };

    let path = parsed.path.to_str().ok()?;
    let path = path.trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let (owner, name) = path.split_once('/')?;
    let valid = |segment: &str| {
        !segment.is_empty()
            && segment != "."
            && segment != ".."
            && !segment.contains(['/', '\\', ' ', '~', ':'])
    };
    if !valid(owner) || !valid(name) {
        return None;
    }
    Some(RemoteRepo {
        host,
        owner: owner.to_owned(),
        name: name.to_owned(),
    })
}
