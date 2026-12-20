//! Where each side of a binary file comes from, and reading it off the UI thread.
//!
//! A side is a [`Origin`]: a version of the file in the clone (the working tree, the index,
//! `HEAD`, a commit or a commit's first parent) or a commit of a GitHub repository. Reading
//! one has two steps, both on the background executor:
//!
//! 1. [`locate`]: its size and the key its image is kept under in the media pipeline. In the
//!    clone that is a header lookup (the blob's object header, the file's metadata), never the
//!    contents; on GitHub the key is the commit and path, known without a request.
//! 2. [`read_bytes`]: its contents, at most [`MAX_IMAGE_BYTES`], only for an image the
//!    pipeline does not hold yet. A file over the cap is never read past it.
//!
//! What was located is remembered ([`Facts`]) for sides that cannot change (a commit's
//! file), so showing a file again reads nothing at all.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use bstr::{BStr, BString, ByteSlice as _};
use gpui::{App, Global};
use lycoris_git::{FileSource, GitError, Oid, RemoteRepo, Repository};
use lycoris_github::{ApiError, Client, MAX_IMAGE_BYTES, RawFile, RepoRef};

/// How many located sides are remembered; past that they are forgotten together.
const MAX_FACTS: usize = 512;

/// A version of the file in the clone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum GitVersion {
    /// The file on disk.
    Worktree,
    /// The staged file.
    Index,
    /// The file at `HEAD` (the old side of staged changes).
    Head,
    /// The file in a commit.
    Commit(Oid),
    /// The file in a commit's first parent (the old side of a commit's or a stash's diff).
    ParentOf(Oid),
}

/// Where one side's bytes are.
#[derive(Clone, Debug)]
pub(crate) enum Origin {
    /// A version of `path` in the clone.
    Git {
        repository: Arc<Repository>,
        version: GitVersion,
        path: BString,
    },
    /// `path` at commit `oid` of a GitHub repository, read through the contents API.
    GitHub {
        repo: RemoteRepo,
        oid: String,
        path: String,
    },
}

impl PartialEq for Origin {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (
                Origin::Git {
                    repository: a,
                    version: av,
                    path: ap,
                },
                Origin::Git {
                    repository: b,
                    version: bv,
                    path: bp,
                },
            ) => a.work_dir() == b.work_dir() && av == bv && ap == bp,
            (
                Origin::GitHub {
                    repo: a,
                    oid: ao,
                    path: ap,
                },
                Origin::GitHub {
                    repo: b,
                    oid: bo,
                    path: bp,
                },
            ) => a == b && ao == bo && ap == bp,
            _ => false,
        }
    }
}

impl Origin {
    /// The key a side that cannot change is remembered under before it is located: a
    /// commit's file in the clone, any file on GitHub. `None` for the working tree, the index
    /// and `HEAD`, which move.
    pub(crate) fn fixed_key(&self) -> Option<String> {
        match self {
            Origin::Git {
                repository,
                version: GitVersion::Commit(oid),
                path,
            } => Some(format!(
                "diff-media:git:{}:{oid}:{path}",
                repository.work_dir().display()
            )),
            Origin::Git {
                repository,
                version: GitVersion::ParentOf(oid),
                path,
            } => Some(format!(
                "diff-media:git:{}:{oid}^:{path}",
                repository.work_dir().display()
            )),
            Origin::Git { .. } => None,
            Origin::GitHub { repo, oid, path } => Some(format!(
                "diff-media:github:{}/{}/{}:{oid}:{path}",
                repo.host, repo.owner, repo.name
            )),
        }
    }

    /// Where the file of this side opens outside the app: the file on disk for the working
    /// tree; a commit's version on GitHub when the clone has a GitHub remote (`github`), else
    /// the working tree's copy, as the pane's own Open menu does. Called for the new side
    /// first, so a deleted file (old side only, the parent's version) opens nowhere locally.
    pub(crate) fn open_target(&self, github: Option<&RemoteRepo>) -> Option<OpenTarget> {
        match self {
            Origin::Git {
                version: GitVersion::Commit(oid),
                path,
                ..
            } if github.is_some() => github.map(|remote| {
                OpenTarget::Web(super::super::links::blob_url(
                    remote,
                    *oid,
                    path.as_bstr(),
                    1,
                ))
            }),
            Origin::Git {
                repository,
                version:
                    GitVersion::Worktree | GitVersion::Index | GitVersion::Head | GitVersion::Commit(_),
                path,
            } => Some(OpenTarget::Disk(
                repository.work_dir().join(&*path.to_str_lossy()),
            )),
            Origin::Git {
                version: GitVersion::ParentOf(_),
                ..
            } => None,
            Origin::GitHub { repo, oid, path } => oid.parse::<Oid>().ok().map(|oid| {
                OpenTarget::Web(super::super::links::blob_url(
                    repo,
                    oid,
                    BStr::new(path.as_bytes()),
                    1,
                ))
            }),
        }
    }
}

/// Where "Open file" goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum OpenTarget {
    /// The file on disk, opened with the desktop's default application.
    Disk(PathBuf),
    /// A page in the browser.
    Web(String),
}

/// A located side: how large it is and the key its image is kept under.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Located {
    /// The file's size in bytes, when known.
    pub(crate) size: Option<u64>,
    /// The media pipeline's key for its image.
    pub(crate) key: String,
}

/// Why a side has nothing to show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Missing {
    /// The version does not have the file (or the commit is not in the clone).
    NotFound,
    /// Reading it failed; the words say why.
    Failed(String),
}

/// Finds `origin`'s size and key (module docs, step 1). `wants_size` asks GitHub for the
/// size of a side whose bytes will not be read (a video, any other binary file); an image's
/// size on GitHub comes with its bytes. Reading the clone blocks: await it on the background
/// executor.
pub(crate) async fn locate(
    origin: &Origin,
    client: Option<&Client>,
    wants_size: bool,
) -> Result<Located, Missing> {
    match origin {
        Origin::Git {
            repository,
            version,
            path,
        } => {
            let source = file_source(repository, *version)?;
            let file = repository
                .read_file_within(source, path.as_bstr(), 0)
                .map_err(from_git)?;
            let key = match (origin.fixed_key(), file.blob) {
                (Some(key), _) => key,
                (None, Some(blob)) => format!("diff-media:blob:{blob}"),
                (None, None) => format!(
                    "diff-media:file:{}:{path}:{}:{}",
                    repository.work_dir().display(),
                    file.size,
                    modified_nanos(repository, path.as_bstr()),
                ),
            };
            Ok(Located {
                size: Some(file.size),
                key,
            })
        }
        Origin::GitHub { repo, oid, path } => {
            let key = origin.fixed_key().unwrap_or_default();
            let size = match (wants_size, client) {
                (true, Some(client)) => {
                    let repo = RepoRef::new(repo.owner.clone(), repo.name.clone());
                    Some(client.file_size(&repo, oid, path).await.map_err(from_api)?)
                }
                (true, None) => return Err(Missing::Failed("No account for this host".into())),
                (false, _) => None,
            };
            Ok(Located { size, key })
        }
    }
}

/// `origin`'s contents when they are at most [`MAX_IMAGE_BYTES`] (module docs, step 2), with
/// the size learned on the way; `Ok((size, None))` for a larger file. Reading the clone
/// blocks: await it on the background executor.
pub(crate) async fn read_bytes(
    origin: &Origin,
    client: Option<&Client>,
) -> Result<(Option<u64>, Option<Vec<u8>>), Missing> {
    match origin {
        Origin::Git {
            repository,
            version,
            path,
        } => {
            let source = file_source(repository, *version)?;
            let file = repository
                .read_file_within(source, path.as_bstr(), MAX_IMAGE_BYTES)
                .map_err(from_git)?;
            Ok((Some(file.size), file.bytes))
        }
        Origin::GitHub { repo, oid, path } => {
            let Some(client) = client else {
                return Err(Missing::Failed("No account for this host".into()));
            };
            let repo = RepoRef::new(repo.owner.clone(), repo.name.clone());
            let raw = client
                .raw_file(&repo, oid, path, MAX_IMAGE_BYTES)
                .await
                .map_err(from_api)?;
            match raw {
                RawFile::Bytes(bytes) => {
                    Ok((u64::try_from(bytes.len()).ok(), Some(bytes.to_vec())))
                }
                RawFile::TooLarge => {
                    let size = client.file_size(&repo, oid, path).await.map_err(from_api)?;
                    Ok((Some(size), None))
                }
            }
        }
    }
}

/// The client a GitHub side is read with: the account of the repository, as every other
/// call to it (`None` for a side in the clone, or without an account).
pub(crate) fn client_for(origin: &Origin, cx: &App) -> Option<Client> {
    let Origin::GitHub { repo, .. } = origin else {
        return None;
    };
    crate::AppState::global(cx)
        .session
        .read(cx)
        .client_for_repo(repo)
}

fn file_source(repository: &Repository, version: GitVersion) -> Result<FileSource, Missing> {
    Ok(match version {
        GitVersion::Worktree => FileSource::Worktree,
        GitVersion::Index => FileSource::Index,
        GitVersion::Commit(oid) => FileSource::Commit(oid),
        GitVersion::Head => match repository.head().map_err(from_git)? {
            lycoris_git::Head::Branch { oid, .. } | lycoris_git::Head::Detached { oid } => {
                FileSource::Commit(oid)
            }
            lycoris_git::Head::Unborn { .. } => return Err(Missing::NotFound),
        },
        GitVersion::ParentOf(oid) => match repository.first_parent(oid).map_err(from_git)? {
            Some(parent) => FileSource::Commit(parent),
            None => return Err(Missing::NotFound),
        },
    })
}

/// When the working-tree file last changed, in nanoseconds since the epoch (0 when unknown):
/// part of its key, so an edited image is read again.
fn modified_nanos(repository: &Repository, path: &BStr) -> u128 {
    std::fs::metadata(repository.work_dir().join(&*path.to_str_lossy()))
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |since| since.as_nanos())
}

fn from_git(error: GitError) -> Missing {
    match error {
        GitError::NotFound { .. } => Missing::NotFound,
        error => Missing::Failed(error.to_string()),
    }
}

fn from_api(error: ApiError) -> Missing {
    match error {
        ApiError::NotFound => Missing::NotFound,
        error => Missing::Failed(error.to_string()),
    }
}

/// Sides located before, by key, for sides that cannot change ([`Origin::fixed_key`]).
#[derive(Default)]
pub(crate) struct Facts {
    sizes: HashMap<String, Option<u64>>,
}

impl Global for Facts {}

impl Facts {
    /// What was located for `key`, if anything.
    pub(crate) fn get(key: &str, cx: &App) -> Option<Located> {
        let size = *cx.try_global::<Facts>()?.sizes.get(key)?;
        Some(Located {
            size,
            key: key.to_owned(),
        })
    }

    /// Remembers what was located for a side that cannot change.
    pub(crate) fn remember(located: &Located, cx: &mut App) {
        let facts = cx.default_global::<Facts>();
        if facts.sizes.len() >= MAX_FACTS {
            facts.sizes.clear();
        }
        facts.sizes.insert(located.key.clone(), located.size);
    }
}
