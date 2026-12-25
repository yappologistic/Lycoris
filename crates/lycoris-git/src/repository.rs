//! `Repository`: an open repository, its layout, and how reads reach gix and git.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use bstr::{BStr, ByteSlice as _};

use crate::history::CommitCache;
use crate::process::GixConfigFiles;
use crate::{GitCommand, GitEnv, GitError, Interrupt, OpenError};

/// Size of the per-thread gix object cache: history walks and diffs look commits and trees up
/// more than once.
const OBJECT_CACHE_BYTES: usize = 32 * 1024 * 1024;

/// An open, non-bare repository.
///
/// Holds a thread-safe gix handle and the [`GitEnv`] every git subprocess for this repository
/// runs with. Reads are synchronous and blocking; call them from a background executor. All
/// methods take `&self` and may run concurrently from several threads: each call works on its
/// own thread-local gix handle.
#[derive(Debug)]
pub struct Repository {
    gix: gix::ThreadSafeRepository,
    layout: RepoLayout,
    env: GitEnv,
    hidden_refs: HiddenRefs,
    /// The commits the history walks read, shared with the handles made from this one.
    commits: Arc<CommitCache>,
}

/// Where a repository's files live. Paths are absolute.
#[derive(Clone, Debug, PartialEq, Eq)]
#[expect(
    clippy::struct_field_names,
    reason = "work dir, git dir and common dir are git's own names for these paths"
)]
pub struct RepoLayout {
    /// The working directory.
    pub work_dir: PathBuf,
    /// The per-worktree git directory (`.git`, or `.git/worktrees/<name>` for a linked
    /// worktree): `HEAD`, `index` and in-progress operation state live here.
    pub git_dir: PathBuf,
    /// The directory shared by all worktrees: refs, objects, config. Equal to `git_dir` outside
    /// linked worktrees.
    pub common_dir: PathBuf,
}

/// Options for [`Repository::discover_with`].
#[derive(Clone, Debug)]
pub struct RepositoryOptions {
    /// The environment for git subprocesses. With [`GitEnv::hermetic`], gix too reads only
    /// the repository's own configuration, never the system or global files.
    pub env: GitEnv,
    /// Ref namespaces kept out of branch lists, history and decorations.
    pub hidden_refs: HiddenRefs,
}

impl Default for RepositoryOptions {
    fn default() -> RepositoryOptions {
        RepositoryOptions {
            env: GitEnv::user(),
            hidden_refs: HiddenRefs::default(),
        }
    }
}

/// Ref namespaces that tools use for their own bookkeeping, hidden from branch lists, history
/// and decorations. Each entry is a full-name prefix ending in `/`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HiddenRefs(Vec<String>);

impl HiddenRefs {
    /// The namespaces hidden by default: other tools' bookkeeping and Lycoris's own oplog refs.
    pub const DEFAULT: [&'static str; 5] = [
        "refs/t3/",
        "refs/claude/",
        "refs/jj/",
        "refs/wip/",
        "refs/lycoris/",
    ];

    /// Hides refs under each of `prefixes` (a missing trailing `/` is added).
    pub fn new(prefixes: impl IntoIterator<Item = impl Into<String>>) -> HiddenRefs {
        HiddenRefs(
            prefixes
                .into_iter()
                .map(|prefix| {
                    let mut prefix = prefix.into();
                    if !prefix.ends_with('/') {
                        prefix.push('/');
                    }
                    prefix
                })
                .collect(),
        )
    }

    /// The hidden namespaces, each ending in `/`, in the order given.
    pub fn prefixes(&self) -> &[String] {
        &self.0
    }

    /// Whether the full ref name lies in a hidden namespace.
    pub fn is_hidden(&self, full_name: &BStr) -> bool {
        self.0
            .iter()
            .any(|prefix| full_name.starts_with(prefix.as_bytes()))
    }
}

impl Default for HiddenRefs {
    fn default() -> HiddenRefs {
        HiddenRefs::new(HiddenRefs::DEFAULT)
    }
}

impl Repository {
    /// Opens the repository containing `path` (searching upwards), with the user's environment
    /// and the default hidden ref namespaces.
    pub fn discover(path: &Path) -> Result<Repository, OpenError> {
        Repository::discover_with(path, RepositoryOptions::default())
    }

    /// Opens the repository containing `path` with explicit options.
    ///
    /// Refuses, as git does, a repository whose files belong to another user unless it is
    /// listed in `safe.directory` ([`OpenError::DubiousOwnership`]), and refuses bare
    /// repositories ([`OpenError::Bare`]) and those with SHA-256 object names
    /// ([`OpenError::Sha256`]). A path that is not a folder (a file, even one inside
    /// a work tree) is [`OpenError::NotARepository`].
    #[tracing::instrument(skip_all, fields(path = %path.display()))]
    pub fn discover_with(path: &Path, options: RepositoryOptions) -> Result<Repository, OpenError> {
        let metadata = std::fs::metadata(path).map_err(|source| OpenError::Io {
            path: path.to_owned(),
            source,
        })?;
        // A repository is a folder; gix would report a file as an I/O failure.
        if !metadata.is_dir() {
            return Err(OpenError::NotARepository {
                path: path.to_owned(),
            });
        }
        let scope = options.env.gix_config_files();
        let gix = gix::ThreadSafeRepository::discover_opts(
            path,
            gix::discover::upwards::Options::default(),
            |open, _trust| match scope {
                GixConfigFiles::User => open,
                GixConfigFiles::RepositoryOnly => {
                    open.permissions(gix::open::Permissions::isolated())
                }
            },
        )
        .map_err(|source| open_error(path, source))?;

        let local = gix.to_thread_local();
        let Some(work_dir) = local.workdir().map(Path::to_owned) else {
            return Err(OpenError::Bare {
                path: local.git_dir().to_owned(),
            });
        };
        let layout = RepoLayout {
            work_dir: canonical(&work_dir),
            git_dir: canonical(local.git_dir()),
            common_dir: canonical(local.common_dir()),
        };
        let repository = Repository {
            gix,
            layout,
            env: options.env,
            hidden_refs: options.hidden_refs,
            commits: Arc::default(),
        };
        repository.check_ownership()?;
        tracing::debug!(work_dir = %repository.layout.work_dir.display(), "opened repository");
        Ok(repository)
    }

    /// This repository opened again, with its configuration read afresh.
    ///
    /// A `Repository` reads git's configuration once, when it is opened, and the reads that
    /// use it ([`branches`](Self::branches) and [`head`](Self::head) for upstreams, `HEAD`'s
    /// `core.*` settings, ...) keep those values. When the configuration changes on disk
    /// ([`Invalidation::Config`](crate::Invalidation::Config), or after a write such as
    /// [`set_upstream`](Self::set_upstream) or [`add_remote`](Self::add_remote)), swap the
    /// shared handle for the result of this call before the next read. The layout,
    /// environment and hidden refs are kept and the ownership check is not repeated: one gix
    /// open, no subprocess. Blocks.
    pub fn reopen(&self) -> Result<Repository, OpenError> {
        let gix = self
            .fresh_gix()
            .map_err(|source| OpenError::Gix {
                path: self.layout.work_dir.clone(),
                source,
            })?
            .into_sync();
        Ok(Repository {
            gix,
            layout: self.layout.clone(),
            env: self.env.clone(),
            hidden_refs: self.hidden_refs.clone(),
            commits: Arc::clone(&self.commits),
        })
    }

    /// This repository hiding `hidden_refs` instead of its own namespaces (when the
    /// list is edited in Settings). The handle, its configuration, the layout and the
    /// environment are shared as they are: no file is opened and nothing is read, so it may
    /// be called on the UI thread. Reads already running keep the namespaces they started
    /// with.
    #[must_use]
    pub fn with_hidden_refs(&self, hidden_refs: HiddenRefs) -> Repository {
        Repository {
            gix: self.gix.clone(),
            layout: self.layout.clone(),
            env: self.env.clone(),
            hidden_refs,
            commits: Arc::clone(&self.commits),
        }
    }

    /// The working directory.
    pub fn work_dir(&self) -> &Path {
        &self.layout.work_dir
    }

    /// Where the repository's files live, for the watcher and [`classify`](crate::classify).
    pub fn layout(&self) -> &RepoLayout {
        &self.layout
    }

    /// The environment git subprocesses for this repository run with.
    pub fn env(&self) -> &GitEnv {
        &self.env
    }

    /// The hidden ref namespaces.
    pub fn hidden_refs(&self) -> &HiddenRefs {
        &self.hidden_refs
    }

    /// A git command in the working directory with this repository's environment.
    ///
    /// When the repository's own configuration names a program as its `core.fsmonitor`, the
    /// command starts no monitor: that `.git/config` may come with a downloaded
    /// archive or a folder the user only looks at, and every status, diff or `ls-files` would
    /// run the program. A boolean is git's built-in daemon, which runs no configured program;
    /// it is kept, as is a program the user's own configuration names.
    pub fn git(&self) -> GitCommand<'static> {
        let command = GitCommand::new(&self.layout.work_dir).env(&self.env);
        if self.names_its_own_fsmonitor() {
            command.without_fsmonitor()
        } else {
            command
        }
    }

    /// Whether the repository's own configuration (`.git/config`, `config.worktree`) sets
    /// `core.fsmonitor` to something other than a boolean, that is a program to run.
    fn names_its_own_fsmonitor(&self) -> bool {
        let repo = self.gix();
        let config = repo.config_snapshot();
        config
            .plumbing()
            .string_filter("core.fsmonitor", |meta| {
                matches!(
                    meta.source,
                    gix::config::Source::Local | gix::config::Source::Worktree
                )
            })
            .is_some_and(|value| !is_git_boolean(value.as_ref()))
    }

    /// Asks git whether it will work in this repository. git's ownership rules decide
    /// (`safe.directory`, the owner of the git dir and of the directory holding it), not
    /// gix's, which differ in edge cases; every write goes through git, so its verdict is the
    /// one that matters.
    fn check_ownership(&self) -> Result<(), OpenError> {
        let output = self
            .git()
            .args(["rev-parse", "--git-dir"])
            .background_read()
            .run(&Interrupt::new())
            .map_err(|source| OpenError::Git {
                path: self.layout.work_dir.clone(),
                source,
            })?;
        if output.success() {
            return Ok(());
        }
        if String::from_utf8_lossy(&output.stderr).contains("detected dubious ownership") {
            return Err(OpenError::DubiousOwnership {
                path: self.layout.work_dir.clone(),
            });
        }
        Err(OpenError::Git {
            path: self.layout.work_dir.clone(),
            source: output.into_failure(),
        })
    }

    /// A boolean configuration value as git reads it: `yes`, `on`, any number but 0 and a key
    /// without a value are true, and `GIT_CONFIG_COUNT` entries count. False when unset; an
    /// error for a value git does not take as a boolean. Blocks.
    pub fn config_flag(&self, key: &str) -> Result<bool, GitError> {
        let output = self
            .git()
            .args(["config", "--type=bool", "--get", key])
            .background_read()
            .run(&Interrupt::new())?;
        match output.code() {
            Some(0) => Ok(output.stdout.trim() == b"true"),
            Some(1) => Ok(false),
            _ => Err(output.into_failure()),
        }
    }

    /// The commits kept for the history walks of a repository without a commit-graph.
    pub(crate) fn commits(&self) -> &CommitCache {
        &self.commits
    }

    /// A gix handle for the current thread.
    pub(crate) fn gix(&self) -> gix::Repository {
        let mut repo = self.gix.to_thread_local();
        repo.object_cache_size_if_unset(OBJECT_CACHE_BYTES);
        repo
    }

    /// A gix handle with the configuration re-read from disk, for the few reads that must not
    /// see a value older than the last write (remote URLs, a branch's push destination).
    pub(crate) fn fresh_gix(&self) -> Result<gix::Repository, gix::Error> {
        let mut repo = self.gix();
        repo.reload()?;
        Ok(repo)
    }
}

/// The canonical form of `path` (symlinks and `..` resolved), or `path` itself if it cannot be
/// resolved.
fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned())
}

fn open_error(path: &Path, source: gix::Error) -> OpenError {
    use gix::discover::upwards::Error as Upwards;
    match source.downcast_any_ref::<Upwards>() {
        Some(
            Upwards::NoGitRepository { .. }
            | Upwards::NoGitRepositoryWithinCeiling { .. }
            | Upwards::NoGitRepositoryWithinFs { .. },
        ) => OpenError::NotARepository {
            path: path.to_owned(),
        },
        Some(Upwards::NoTrustedGitRepository { candidate, .. }) => OpenError::DubiousOwnership {
            path: candidate.clone(),
        },
        _ if names_an_object_format(&source) => OpenError::Sha256 {
            path: path.to_owned(),
        },
        _ => OpenError::Gix {
            path: path.to_owned(),
            source,
        },
    }
}

/// Whether opening failed on `extensions.objectFormat`: SHA-256, the one format git has besides
/// the SHA-1 this build reads.
fn names_an_object_format(error: &gix::Error) -> bool {
    error.metadata().any(|values| {
        matches!(
            values.get("key"),
            Some(gix::error::MetadataValue::String(key))
                if key.eq_ignore_ascii_case("extensions.objectFormat")
        )
    })
}

/// Whether git reads `value` as a boolean (`git_parse_maybe_bool`): the words, empty, or an
/// integer.
fn is_git_boolean(value: &BStr) -> bool {
    let value = value.to_str_lossy().trim().to_ascii_lowercase();
    matches!(
        value.as_str(),
        "" | "true" | "false" | "yes" | "no" | "on" | "off"
    ) || value.parse::<i64>().is_ok()
}
