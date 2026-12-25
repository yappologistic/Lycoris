//! `cache/github.sqlite3`: everything fetched from GitHub, always safe to delete.
//!
//! Response bodies are stored raw (zlib-compressed) with their validators and parsed on load
//! by `lycoris-github`, so its models can change without cache migrations. The normalized
//! tables hold only what lists sort and filter by, plus the raw JSON of each row.
//!
//! Schema version 2 adds `issues`, `notifications`, `details` (one compressed JSON body
//! per detail scope), `workflow_runs`, `jobs` and `job_logs` (the index of finished job logs,
//! kept as files under `<cache>/logs/<host>/<owner>/<repo>/<job>-<attempt>.log`), and a
//! `last_modified` validator on `sync_state`. Avatar images are files too, under
//! [`CacheDb::avatar_dir`] (written by `lycoris-state`'s `AvatarClient`); the cache only
//! measures, trims and clears them.
//!
//! Schema version 3 adds `recent_pushes`: the branches pushed from Lycoris and when
//! ([`RecentPush`]), which is what makes a finished workflow run worth a desktop notification
//! for a day. It is the one table that is not fetched from GitHub; losing it only silences
//! those notifications, so it lives here, where everything may be deleted. "Clear cache"
//! leaves it alone (it is not cached GitHub data); signing out of a host removes that host's
//! rows.
//!
//! # Eviction
//!
//! [`CacheDb::evict`] applies these rules: responses not
//! fetched or revalidated for [`RESPONSE_MAX_AGE`], details (and pull request detail JSON) of
//! closed items not updated for [`DETAIL_MAX_AGE`], and the least recently used job logs beyond
//! [`JOB_LOG_BUDGET`], the avatars fetched longest ago beyond [`AVATAR_BUDGET`], workflow runs (with
//! their jobs) not updated for [`DETAIL_MAX_AGE`] beyond each repository's newest [`RUNS_KEPT`]
//! (the rows a runs list is read back from), and the sync state of scopes not synced for
//! as long (such a scope then starts over with a full read). The app evicts at start and once a
//! day while it runs. Rows of `repos`, `pulls` and `issues` stay until "Clear cache" or sign-out;
//! `check_runs` has no writer in the app today, so it cannot grow.
//! [`CacheDb::clear`] empties everything ("Clear cache"); [`CacheDb::size`] is what Settings
//! shows. Everything for one host goes with [`CacheDb::clear_host`] when its
//! last account signs out.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use flate2::Compression;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use parking_lot::Mutex;
use rusqlite::{Connection, OptionalExtension as _, Row, params};

use crate::sqlite::{Database, from_millis, to_millis};
use crate::{Paths, StoreError};

/// Schema steps; `PRAGMA user_version` counts how many have run. Append only.
const MIGRATIONS: &[&str] = &[
    r"
    CREATE TABLE http_cache (
        url           TEXT    PRIMARY KEY,
        etag          TEXT,
        last_modified TEXT,
        fetched_at    INTEGER NOT NULL,  -- ms since the Unix epoch, like every time
        status        INTEGER NOT NULL,
        body          BLOB               -- zlib; NULL when only the validators matter
    );
    CREATE INDEX http_cache_by_age ON http_cache (fetched_at);
    CREATE TABLE sync_state (
        scope     TEXT    PRIMARY KEY,   -- such as 'pulls:open:<repo id>'
        cursor    TEXT,
        etag      TEXT,
        synced_at INTEGER NOT NULL
    );
    CREATE TABLE repos (
        id        INTEGER PRIMARY KEY,
        host      TEXT    NOT NULL,
        owner     TEXT    NOT NULL,
        name      TEXT    NOT NULL,
        node_id   TEXT,
        json      TEXT    NOT NULL,
        synced_at INTEGER NOT NULL,
        UNIQUE (host, owner, name)
    );
    CREATE TABLE pulls (
        repo_id          INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
        number           INTEGER NOT NULL,
        node_id          TEXT,
        state            TEXT    NOT NULL,
        is_draft         INTEGER NOT NULL,
        title            TEXT    NOT NULL,
        author           TEXT,
        head_ref         TEXT,
        head_oid         TEXT,
        updated_at       INTEGER NOT NULL,
        review_decision  TEXT,
        checks_state     TEXT,
        list_json        TEXT    NOT NULL,
        detail_json      TEXT,
        detail_synced_at INTEGER,
        PRIMARY KEY (repo_id, number)
    );
    CREATE INDEX pulls_by_updated ON pulls (repo_id, state, updated_at DESC);
    CREATE INDEX pulls_by_head ON pulls (repo_id, head_ref);
    CREATE TABLE check_runs (
        repo_id  INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
        head_oid TEXT    NOT NULL,
        id       INTEGER NOT NULL,
        json     TEXT    NOT NULL,
        PRIMARY KEY (repo_id, id)
    );
    CREATE INDEX check_runs_by_head ON check_runs (repo_id, head_oid);
    CREATE VIRTUAL TABLE search_fts USING fts5 (
        host UNINDEXED, kind UNINDEXED, repo, number UNINDEXED, title, body,
        tokenize = 'unicode61'
    );
",
    r"
    ALTER TABLE sync_state ADD COLUMN last_modified TEXT;
    CREATE TABLE issues (
        repo_id      INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
        number       INTEGER NOT NULL,
        node_id      TEXT,
        state        TEXT    NOT NULL,   -- 'open' or 'closed'
        state_reason TEXT,               -- 'completed', 'not_planned', 'duplicate', ...
        title        TEXT    NOT NULL,
        author       TEXT,
        updated_at   INTEGER NOT NULL,
        list_json    TEXT    NOT NULL,
        PRIMARY KEY (repo_id, number)
    );
    CREATE INDEX issues_by_updated ON issues (repo_id, state, updated_at DESC);
    CREATE TABLE notifications (
        host         TEXT    NOT NULL,
        id           TEXT    NOT NULL,   -- the thread id
        repo         TEXT    NOT NULL,   -- 'owner/name'
        subject_type TEXT    NOT NULL,
        subject_url  TEXT,
        reason       TEXT    NOT NULL,
        unread       INTEGER NOT NULL,
        updated_at   INTEGER NOT NULL,
        json         TEXT    NOT NULL,
        PRIMARY KEY (host, id)
    );
    CREATE INDEX notifications_by_updated ON notifications (host, updated_at DESC);
    CREATE TABLE details (
        scope      TEXT    PRIMARY KEY,  -- such as 'pull:github.com/owner/name#7'
        host       TEXT    NOT NULL,
        closed     INTEGER NOT NULL,     -- the item is closed or merged (eviction)
        updated_at INTEGER NOT NULL,     -- when the item last changed on GitHub
        synced_at  INTEGER NOT NULL,
        body       BLOB    NOT NULL      -- zlib-compressed JSON
    );
    CREATE INDEX details_by_host ON details (host);
    CREATE TABLE workflow_runs (
        repo_id     INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
        id          INTEGER NOT NULL,
        workflow_id INTEGER NOT NULL,
        head_branch TEXT,
        event       TEXT    NOT NULL,
        status      TEXT    NOT NULL,
        conclusion  TEXT,
        actor       TEXT,
        updated_at  INTEGER NOT NULL,
        json        TEXT    NOT NULL,
        PRIMARY KEY (repo_id, id)
    );
    CREATE INDEX workflow_runs_by_updated ON workflow_runs (repo_id, updated_at DESC);
    CREATE TABLE jobs (
        repo_id    INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
        run_id     INTEGER NOT NULL,
        id         INTEGER NOT NULL,
        attempt    INTEGER NOT NULL,
        status     TEXT    NOT NULL,
        conclusion TEXT,
        json       TEXT    NOT NULL,
        PRIMARY KEY (repo_id, id)
    );
    CREATE INDEX jobs_by_run ON jobs (repo_id, run_id);
    CREATE TABLE job_logs (
        host    TEXT    NOT NULL,
        owner   TEXT    NOT NULL,
        name    TEXT    NOT NULL,
        job_id  INTEGER NOT NULL,
        attempt INTEGER NOT NULL,
        bytes   INTEGER NOT NULL,
        used_at INTEGER NOT NULL,
        PRIMARY KEY (host, owner, name, job_id, attempt)
    );
    CREATE INDEX job_logs_by_use ON job_logs (used_at);
",
    // Step 3: branches pushed from Lycoris, so a workflow run that finishes within
    // a day of the push still notifies after a restart.
    r"
    CREATE TABLE recent_pushes (
        host      TEXT    NOT NULL,
        owner     TEXT    NOT NULL,
        name      TEXT    NOT NULL,
        branch    TEXT    NOT NULL,
        pushed_at INTEGER NOT NULL,
        PRIMARY KEY (host, owner, name, branch)
    );
",
];

/// Responses not fetched or revalidated for this long are evicted.
pub const RESPONSE_MAX_AGE: Duration = Duration::from_hours(30 * 24);
/// Details of closed or merged items not updated on GitHub for this long are evicted.
pub const DETAIL_MAX_AGE: Duration = Duration::from_hours(90 * 24);
/// Job logs beyond this many bytes are evicted, least recently used first.
pub const JOB_LOG_BUDGET: u64 = 256 * 1024 * 1024;
/// A repository's most recently updated workflow runs that eviction never takes, however old:
/// the most [`CacheDb::runs`] is asked for, so what a runs list is read back from stays whole.
pub const RUNS_KEPT: usize = 500;
/// The directory under the cache directory that holds job logs.
const JOB_LOG_DIR: &str = "logs";
/// Avatar images beyond this many bytes are evicted, those fetched longest ago first. At the
/// 64-pixel size the app asks for, an avatar is a few kilobytes, so this holds thousands.
pub const AVATAR_BUDGET: u64 = 32 * 1024 * 1024;
/// The directory under the cache directory that holds avatar images.
const AVATAR_DIR: &str = "avatars";

/// A cached HTTP response: the validators for conditional requests and the raw body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedResponse {
    /// `ETag` header, sent back as `If-None-Match`.
    pub etag: Option<String>,
    /// `Last-Modified` header, sent back as `If-Modified-Since`.
    pub last_modified: Option<String>,
    /// When the response was fetched or last revalidated.
    pub fetched_at: DateTime<Utc>,
    /// HTTP status of the stored response.
    pub status: u16,
    /// The body as received (stored compressed), or `None` when only validators matter.
    pub body: Option<Vec<u8>>,
}

/// A branch pushed from Lycoris: the GitHub repository it went to and when.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecentPush {
    /// The GitHub host, such as `github.com`.
    pub host: String,
    /// The repository's owner.
    pub owner: String,
    /// The repository's name.
    pub name: String,
    /// The branch's name on the remote.
    pub branch: String,
    /// When the push went through.
    pub pushed_at: DateTime<Utc>,
}

/// Progress of one sync scope (a PR list, a PR's detail, the repository list, ...).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SyncState {
    /// Pagination or GraphQL cursor to resume from (or any short scope-defined text).
    pub cursor: Option<String>,
    /// Validator of the scope's probe request.
    pub etag: Option<String>,
    /// `Last-Modified` of the scope's probe request, for endpoints that send one.
    pub last_modified: Option<String>,
    /// When the scope last synced.
    pub synced_at: DateTime<Utc>,
}

/// A GitHub repository's row id in [`CacheDb`] (not GitHub's id; not a [`RepoId`](crate::RepoId)).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CachedRepoId(i64);

impl CachedRepoId {
    /// The row id as a number.
    pub fn get(self) -> i64 {
        self.0
    }
}

/// A GitHub repository as cached.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedRepo {
    /// Host name, such as `github.com`.
    pub host: String,
    /// Owner login.
    pub owner: String,
    /// Repository name.
    pub name: String,
    /// GraphQL node id.
    pub node_id: Option<String>,
    /// The API's JSON for the repository.
    pub json: String,
    /// When it was fetched.
    pub synced_at: DateTime<Utc>,
}

/// A pull request's list row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedPull {
    /// The repository it belongs to.
    pub repo: CachedRepoId,
    /// PR number.
    pub number: u32,
    /// GraphQL node id.
    pub node_id: Option<String>,
    /// `open`, `closed` or `merged`, as the sync layer writes it.
    pub state: String,
    /// Draft PR.
    pub is_draft: bool,
    /// Title, for the list and search.
    pub title: String,
    /// Author login.
    pub author: Option<String>,
    /// Head branch name, to find the current branch's PR.
    pub head_ref: Option<String>,
    /// Head commit.
    pub head_oid: Option<String>,
    /// Last update on GitHub, the list's sort key.
    pub updated_at: DateTime<Utc>,
    /// Review decision as the API reports it.
    pub review_decision: Option<String>,
    /// Check rollup state as the API reports it.
    pub checks_state: Option<String>,
    /// The list query's JSON for this PR.
    pub list_json: String,
}

/// One entry of the offline search index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchEntry {
    /// Host the item lives on.
    pub host: String,
    /// What it is, such as `pull` or `issue`.
    pub kind: String,
    /// `owner/name`.
    pub repo: String,
    /// Item number.
    pub number: u32,
    /// Title.
    pub title: String,
    /// Body text.
    pub body: String,
}

impl SearchEntry {
    /// The item the entry is about.
    fn item(&self) -> (&str, &str, &str, u32) {
        (&self.host, &self.kind, &self.repo, self.number)
    }
}

/// An issue's list row (pull requests live in their own table).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedIssue {
    /// The repository it belongs to.
    pub repo: CachedRepoId,
    /// Issue number.
    pub number: u32,
    /// GraphQL node id.
    pub node_id: Option<String>,
    /// `open` or `closed`, as the sync layer writes it.
    pub state: String,
    /// Why it was closed (`completed`, `not_planned`, `duplicate`), as the API reports it.
    pub state_reason: Option<String>,
    /// Title, for the list and search.
    pub title: String,
    /// Author login.
    pub author: Option<String>,
    /// Last update on GitHub, the list's sort key.
    pub updated_at: DateTime<Utc>,
    /// The list query's JSON for this issue.
    pub list_json: String,
}

/// A cached pull request or issue as `#` completion names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedReference {
    /// Its number.
    pub number: u32,
    /// Its title.
    pub title: String,
    /// A pull request, not an issue.
    pub is_pull: bool,
}

/// A notification thread as cached.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedNotification {
    /// Host of the account it belongs to.
    pub host: String,
    /// The thread id.
    pub id: String,
    /// `owner/name` of its repository.
    pub repo: String,
    /// `PullRequest`, `Issue`, `CheckSuite`, ... as the API reports it.
    pub subject_type: String,
    /// The subject's API URL, when it has one.
    pub subject_url: Option<String>,
    /// Why the user got it (`review_requested`, `mention`, ...).
    pub reason: String,
    /// Not read yet.
    pub unread: bool,
    /// Last update, the inbox's sort key.
    pub updated_at: DateTime<Utc>,
    /// The API's JSON for the thread.
    pub json: String,
}

/// The cached body of one detail scope (a pull request, an issue, a workflow run).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedDetail {
    /// The scope key, such as `pull:github.com/owner/name#7`.
    pub scope: String,
    /// The host it was fetched from (cleared with the host).
    pub host: String,
    /// The item is closed or merged, so its detail is evicted after [`DETAIL_MAX_AGE`]. Also
    /// set for what belongs to no item or does not know its state (a search, review threads),
    /// which then goes that long after it was last fetched.
    pub closed: bool,
    /// When the item last changed on GitHub; when it was fetched for what has no such time.
    pub updated_at: DateTime<Utc>,
    /// When it was fetched.
    pub synced_at: DateTime<Utc>,
    /// The detail JSON (stored compressed).
    pub body: Vec<u8>,
}

/// A workflow run's list row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedRun {
    /// The repository it belongs to.
    pub repo: CachedRepoId,
    /// GitHub's run id.
    pub id: i64,
    /// GitHub's workflow id.
    pub workflow_id: i64,
    /// The branch it ran on.
    pub head_branch: Option<String>,
    /// The event that triggered it (`push`, `pull_request`, ...).
    pub event: String,
    /// `queued`, `in_progress`, `completed`, ...
    pub status: String,
    /// `success`, `failure`, ... once completed.
    pub conclusion: Option<String>,
    /// Who triggered it.
    pub actor: Option<String>,
    /// Last update, the list's sort key.
    pub updated_at: DateTime<Utc>,
    /// The API's JSON for the run.
    pub json: String,
}

/// Which job log: one attempt of one job in one repository.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct JobLogKey {
    /// Host, such as `github.com`.
    pub host: String,
    /// Owner login.
    pub owner: String,
    /// Repository name.
    pub name: String,
    /// GitHub's job id.
    pub job_id: i64,
    /// The run attempt.
    pub attempt: u32,
}

/// What [`CacheDb::evict`] removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Evicted {
    /// HTTP responses.
    pub responses: usize,
    /// Detail bodies (the `details` table and pull request detail JSON).
    pub details: usize,
    /// Job log files.
    pub job_logs: usize,
    /// Avatar images.
    pub avatars: usize,
    /// Workflow runs not updated for [`DETAIL_MAX_AGE`] and beyond their repository's newest
    /// [`RUNS_KEPT`], each with its stored jobs.
    pub runs: usize,
    /// Sync states of scopes not synced for [`DETAIL_MAX_AGE`].
    pub sync_states: usize,
}

/// The GitHub cache: HTTP responses with validators, sync progress, normalized rows for
/// lists, and an FTS5 index for offline search.
///
/// `Send + Sync`; share it behind an `Arc`. Every method blocks on SQLite: call from
/// background tasks. Writes are serialized; reads run concurrently on pooled connections.
#[derive(Debug)]
pub struct CacheDb {
    db: Database,
    logs: PathBuf,
    avatars: PathBuf,
    /// Hosts whose rows are about to be deleted ([`CacheDb::withhold`]), with how often that
    /// was asked for: a deletion ends only what was asked before it began.
    withheld: Mutex<HashMap<String, u64>>,
}

impl CacheDb {
    /// Opens `paths.cache_db_file()`, creating and migrating it as needed. Job logs go under
    /// `paths.cache/logs`, avatars under `paths.cache/avatars`.
    pub fn open(paths: &Paths) -> Result<CacheDb, StoreError> {
        Ok(CacheDb {
            db: Database::open(&paths.cache_db_file(), MIGRATIONS)?,
            logs: paths.cache.join(JOB_LOG_DIR),
            avatars: paths.cache.join(AVATAR_DIR),
            withheld: Mutex::default(),
        })
    }

    /// [`CacheDb::open`], except that a file SQLite reads as damaged or as no database at all
    /// is moved aside (with its `-wal` and `-shm` files) to `github.sqlite3.bad-<UTC time>`
    /// and a new, empty cache is started in its place, as
    /// [`crate::DataDb::open_or_set_aside`] does: the cache is disposable, so a damaged one
    /// costs only refetching, while keeping it would leave every launch on a session-only
    /// cache. Returns where the damaged file went. Every other failure is returned as it is
    /// and leaves the file alone.
    pub fn open_or_set_aside(paths: &Paths) -> Result<(CacheDb, Option<PathBuf>), StoreError> {
        match CacheDb::open(paths) {
            Ok(cache) => Ok((cache, None)),
            Err(error) if error.is_damaged_database() => {
                let Some(aside) = crate::data_db::set_aside(&paths.cache_db_file()) else {
                    return Err(error);
                };
                tracing::warn!(%error, aside = %aside.display(), "set the damaged GitHub cache aside");
                Ok((CacheDb::open(paths)?, Some(aside)))
            }
            Err(error) => Err(error),
        }
    }

    /// The database file.
    pub fn path(&self) -> &Path {
        self.db.path()
    }

    /// The directory avatar images are cached in, one `.img` file per URL with an optional
    /// `.etag` beside it. It is not created here; whoever writes the first avatar creates it.
    pub fn avatar_dir(&self) -> &Path {
        &self.avatars
    }

    /// Stores (or replaces) the response for `url`, compressing its body.
    pub fn put_response(&self, url: &str, response: &CachedResponse) -> Result<(), StoreError> {
        let body = response
            .body
            .as_deref()
            .map(|body| compress(url, body))
            .transpose()?;
        self.db.write(|tx| {
            tx.execute(
                "INSERT OR REPLACE INTO http_cache (url, etag, last_modified, fetched_at, status, body)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    url,
                    response.etag,
                    response.last_modified,
                    to_millis(response.fetched_at),
                    response.status,
                    body,
                ],
            )
            .map(drop)
        })
    }

    /// The stored response for `url`, body decompressed; `None` while its host is withheld
    /// ([`CacheDb::withhold`]).
    pub fn get_response(&self, url: &str) -> Result<Option<CachedResponse>, StoreError> {
        if self.is_withheld(url) {
            return Ok(None);
        }
        let row = self.db.read(|conn| {
            conn.query_row(
                "SELECT etag, last_modified, fetched_at, status, body FROM http_cache WHERE url = ?1",
                [url],
                |row| {
                    Ok((
                        row.get::<_, Option<String>>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, u16>(3)?,
                        row.get::<_, Option<Vec<u8>>>(4)?,
                    ))
                },
            )
            .optional()
        })?;
        let Some((etag, last_modified, fetched_at, status, body)) = row else {
            return Ok(None);
        };
        let body = body.map(|body| decompress(url, &body)).transpose()?;
        Ok(Some(CachedResponse {
            etag,
            last_modified,
            fetched_at: from_millis(fetched_at),
            status,
            body,
        }))
    }

    /// Records a `304 Not Modified` for `url`: the stored body is still current as of `at`.
    /// Returns whether a response was stored.
    pub fn mark_revalidated(&self, url: &str, at: DateTime<Utc>) -> Result<bool, StoreError> {
        self.db.write(|tx| {
            tx.execute(
                "UPDATE http_cache SET fetched_at = ?2 WHERE url = ?1",
                params![url, to_millis(at)],
            )
            .map(|changed| changed > 0)
        })
    }

    /// Drops responses fetched or revalidated before `cutoff`; returns how many.
    pub fn evict_responses(&self, cutoff: DateTime<Utc>) -> Result<usize, StoreError> {
        self.db.write(|tx| {
            tx.execute(
                "DELETE FROM http_cache WHERE fetched_at < ?1",
                [to_millis(cutoff)],
            )
        })
    }

    /// The progress of `scope`, if it ever synced.
    ///
    /// `None` while its host is withheld ([`CacheDb::withhold`]): an `ETag` whose rows are not
    /// found would make GitHub answer that nothing changed.
    pub fn sync_state(&self, scope: &str) -> Result<Option<SyncState>, StoreError> {
        if self.is_withheld(scope) {
            return Ok(None);
        }
        self.db.read(|conn| {
            conn.query_row(
                "SELECT cursor, etag, last_modified, synced_at FROM sync_state WHERE scope = ?1",
                [scope],
                |row| {
                    Ok(SyncState {
                        cursor: row.get(0)?,
                        etag: row.get(1)?,
                        last_modified: row.get(2)?,
                        synced_at: from_millis(row.get(3)?),
                    })
                },
            )
            .optional()
        })
    }

    /// Stores the progress of `scope`.
    pub fn set_sync_state(&self, scope: &str, state: &SyncState) -> Result<(), StoreError> {
        self.db.write(|tx| {
            tx.execute(
                "INSERT OR REPLACE INTO sync_state (scope, cursor, etag, last_modified, synced_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    scope,
                    state.cursor,
                    state.etag,
                    state.last_modified,
                    to_millis(state.synced_at)
                ],
            )
            .map(drop)
        })
    }

    /// Forgets the ETag of `scope`, so the next read asks for the whole value. A scope that
    /// never synced, or was cleared, stays without a state.
    pub fn forget_etag(&self, scope: &str) -> Result<(), StoreError> {
        self.db.write(|tx| {
            tx.execute(
                "UPDATE sync_state SET etag = NULL WHERE scope = ?1 AND etag IS NOT NULL",
                [scope],
            )
            .map(drop)
        })
    }

    /// Inserts or updates a repository by `(host, owner, name)`; its id stays stable.
    pub fn upsert_repo(&self, repo: &CachedRepo) -> Result<CachedRepoId, StoreError> {
        self.db.write(|tx| {
            tx.query_row(
                "INSERT INTO repos (host, owner, name, node_id, json, synced_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT (host, owner, name) DO UPDATE SET
                     node_id = excluded.node_id, json = excluded.json, synced_at = excluded.synced_at
                 RETURNING id",
                params![
                    repo.host,
                    repo.owner,
                    repo.name,
                    repo.node_id,
                    repo.json,
                    to_millis(repo.synced_at)
                ],
                |row| row.get(0).map(CachedRepoId),
            )
        })
    }

    /// The id of a cached repository.
    pub fn repo_id(
        &self,
        host: &str,
        owner: &str,
        name: &str,
    ) -> Result<Option<CachedRepoId>, StoreError> {
        self.db.read(|conn| {
            conn.query_row(
                "SELECT id FROM repos WHERE host = ?1 AND owner = ?2 AND name = ?3",
                [host, owner, name],
                |row| row.get(0).map(CachedRepoId),
            )
            .optional()
        })
    }

    /// Every cached repository on `host`, by owner then name.
    pub fn repos(&self, host: &str) -> Result<Vec<(CachedRepoId, CachedRepo)>, StoreError> {
        self.db.read(|conn| {
            let mut statement = conn.prepare(
                "SELECT id, host, owner, name, node_id, json, synced_at FROM repos
                 WHERE host = ?1 ORDER BY owner COLLATE NOCASE, name COLLATE NOCASE",
            )?;
            statement
                .query_map([host], |row| {
                    Ok((
                        CachedRepoId(row.get(0)?),
                        CachedRepo {
                            host: row.get(1)?,
                            owner: row.get(2)?,
                            name: row.get(3)?,
                            node_id: row.get(4)?,
                            json: row.get(5)?,
                            synced_at: from_millis(row.get(6)?),
                        },
                    ))
                })?
                .collect()
        })
    }

    /// Inserts or updates a PR's list row, keeping any stored detail.
    pub fn upsert_pull(&self, pull: &CachedPull) -> Result<(), StoreError> {
        self.upsert_pulls(std::slice::from_ref(pull))
    }

    /// Inserts or updates many PR list rows in one transaction, keeping any stored details. A
    /// row that is already stored as it is costs no write, as in every `upsert_*` of a list:
    /// most rows of a list read again did not change.
    pub fn upsert_pulls(&self, pulls: &[CachedPull]) -> Result<(), StoreError> {
        if pulls.is_empty() {
            return Ok(());
        }
        self.db.write(|tx| {
            let mut upsert = tx.prepare(
                "INSERT INTO pulls (repo_id, number, node_id, state, is_draft, title, author,
                                    head_ref, head_oid, updated_at, review_decision, checks_state,
                                    list_json)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
                 ON CONFLICT (repo_id, number) DO UPDATE SET
                     node_id = excluded.node_id, state = excluded.state,
                     is_draft = excluded.is_draft, title = excluded.title,
                     author = excluded.author, head_ref = excluded.head_ref,
                     head_oid = excluded.head_oid, updated_at = excluded.updated_at,
                     review_decision = excluded.review_decision,
                     checks_state = excluded.checks_state, list_json = excluded.list_json
                 WHERE (pulls.node_id, pulls.state, pulls.is_draft, pulls.title, pulls.author,
                        pulls.head_ref, pulls.head_oid, pulls.updated_at,
                        pulls.review_decision, pulls.checks_state, pulls.list_json)
                    IS NOT (excluded.node_id, excluded.state, excluded.is_draft,
                            excluded.title, excluded.author, excluded.head_ref,
                            excluded.head_oid, excluded.updated_at,
                            excluded.review_decision, excluded.checks_state,
                            excluded.list_json)",
            )?;
            for pull in pulls {
                upsert.execute(params![
                    pull.repo.0,
                    pull.number,
                    pull.node_id,
                    pull.state,
                    pull.is_draft,
                    pull.title,
                    pull.author,
                    pull.head_ref,
                    pull.head_oid,
                    to_millis(pull.updated_at),
                    pull.review_decision,
                    pull.checks_state,
                    pull.list_json,
                ])?;
            }
            Ok(())
        })
    }

    /// A repository's PRs in `state` (all states with `None`), most recently updated first.
    pub fn pulls(
        &self,
        repo: CachedRepoId,
        state: Option<&str>,
    ) -> Result<Vec<CachedPull>, StoreError> {
        self.db.read(|conn| {
            let mut statement = conn.prepare(&format!(
                "SELECT {PULL_COLUMNS} FROM pulls
                 WHERE repo_id = ?1 AND (?2 IS NULL OR state = ?2)
                 ORDER BY updated_at DESC, number DESC"
            ))?;
            statement
                .query_map(params![repo.0, state], cached_pull)?
                .collect()
        })
    }

    /// The `limit` most recently updated PRs of a repository among those in `states`, most
    /// recently updated first: the first rows of [`CacheDb::pulls`], without reading the rest
    /// (closed PRs stay cached, so a busy repository has thousands).
    pub fn newest_pulls(
        &self,
        repo: CachedRepoId,
        states: &[&str],
        limit: usize,
    ) -> Result<Vec<CachedPull>, StoreError> {
        let mut pulls = self.db.read(|conn| {
            // One state at a time, so each is a walk of `pulls_by_updated` that ends at `limit`.
            let sql = format!(
                "SELECT {PULL_COLUMNS} FROM pulls WHERE repo_id = ?1 AND state = ?2
                 ORDER BY updated_at DESC, number DESC LIMIT ?3"
            );
            newest_of_states(conn, &sql, repo, states, limit, cached_pull)
        })?;
        pulls.sort_by_key(|pull| std::cmp::Reverse((pull.updated_at, pull.number)));
        pulls.truncate(limit);
        Ok(pulls)
    }

    /// Deletes `repo`'s PR list rows that a fresh first page of one list no longer contains:
    /// rows in one of `states` whose number is not in `kept`, and, when the list has more
    /// pages (`since` is the oldest `updated_at` on the page), only those updated after it.
    /// Such a row left the list on GitHub (an open PR that closed, a closed one reopened):
    /// lists are ordered by `updated_at`, newest first, so a row still in the list and newer
    /// than the page's oldest would be on the page. Returns how many rows went.
    pub fn prune_pulls(
        &self,
        repo: CachedRepoId,
        states: &[&str],
        kept: &[u32],
        since: Option<DateTime<Utc>>,
    ) -> Result<usize, StoreError> {
        self.db
            .write(|tx| prune_list_rows(tx, "pulls", repo, states, kept, since))
    }

    /// PRs whose head branch is `head_ref`, most recently updated first (the current
    /// branch's PR is the first open one).
    pub fn pulls_for_head(
        &self,
        repo: CachedRepoId,
        head_ref: &str,
    ) -> Result<Vec<CachedPull>, StoreError> {
        self.db.read(|conn| {
            let mut statement = conn.prepare(&format!(
                "SELECT {PULL_COLUMNS} FROM pulls WHERE repo_id = ?1 AND head_ref = ?2
                 ORDER BY updated_at DESC, number DESC"
            ))?;
            statement
                .query_map(params![repo.0, head_ref], cached_pull)?
                .collect()
        })
    }

    /// Drops the detail of closed or merged PRs not updated since `cutoff`, keeping their
    /// list rows for search; returns how many.
    pub fn evict_pull_details(&self, cutoff: DateTime<Utc>) -> Result<usize, StoreError> {
        self.db.write(|tx| {
            tx.execute(
                "UPDATE pulls SET detail_json = NULL, detail_synced_at = NULL
                 WHERE state <> 'open' AND updated_at < ?1 AND detail_json IS NOT NULL",
                [to_millis(cutoff)],
            )
        })
    }

    /// Adds or replaces an item in the search index (keyed by host, kind, repo and number).
    pub fn index_search(&self, entry: &SearchEntry) -> Result<(), StoreError> {
        self.index_search_batch(std::slice::from_ref(entry))
    }

    /// Adds or replaces many items in the search index in one transaction. Items indexed as
    /// they are already cost no write.
    ///
    /// An FTS5 table has no index on the columns that name an item, so finding one walks the
    /// whole table: it is walked once for all `entries`, not once for each.
    pub fn index_search_batch(&self, entries: &[SearchEntry]) -> Result<(), StoreError> {
        if entries.is_empty() {
            return Ok(());
        }
        // The last entry given for an item is the one that stays.
        let mut wanted: HashMap<(&str, &str, &str, u32), &SearchEntry> =
            entries.iter().map(|entry| (entry.item(), entry)).collect();
        self.db.write(|tx| {
            let mut replaced = Vec::new();
            let mut indexed = tx
                .prepare("SELECT rowid, host, kind, repo, number, title, body FROM search_fts")?;
            let mut rows = indexed.query([])?;
            while let Some(row) = rows.next()? {
                let text = |column| Ok::<_, rusqlite::Error>(row.get_ref(column)?.as_str()?);
                let item = (text(1)?, text(2)?, text(3)?, row.get(4)?);
                let Some(entry) = wanted.get(&item).copied() else {
                    continue;
                };
                if entry.title == text(5)? && entry.body == text(6)? {
                    wanted.remove(&entry.item());
                } else {
                    replaced.push(row.get::<_, i64>(0)?);
                }
            }
            let mut delete = tx.prepare("DELETE FROM search_fts WHERE rowid = ?1")?;
            for rowid in replaced {
                delete.execute([rowid])?;
            }
            let mut insert = tx.prepare(
                "INSERT INTO search_fts (host, kind, repo, number, title, body) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            for entry in entries {
                if !wanted
                    .get(&entry.item())
                    .is_some_and(|last| std::ptr::eq(*last, entry))
                {
                    continue;
                }
                insert.execute(params![
                    entry.host,
                    entry.kind,
                    entry.repo,
                    entry.number,
                    entry.title,
                    entry.body
                ])?;
            }
            Ok(())
        })
    }

    /// Searches titles, bodies and repository names, best match first, at most `limit`.
    ///
    /// Each whitespace-separated word of `query` must match as a prefix (so typing narrows
    /// the results); FTS5 operators in the input are treated as plain text.
    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<SearchEntry>, StoreError> {
        let Some(expression) = fts_prefix_query(query) else {
            return Ok(Vec::new());
        };
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        self.db.read(|conn| {
            let mut statement = conn.prepare(
                "SELECT host, kind, repo, number, title, body FROM search_fts
                 WHERE search_fts MATCH ?1 ORDER BY rank LIMIT ?2",
            )?;
            statement
                .query_map(params![expression, limit], |row| {
                    Ok(SearchEntry {
                        host: row.get(0)?,
                        kind: row.get(1)?,
                        repo: row.get(2)?,
                        number: row.get(3)?,
                        title: row.get(4)?,
                        body: row.get(5)?,
                    })
                })?
                .collect()
        })
    }

    /// Inserts or updates issues' list rows; unchanged ones cost no write.
    pub fn upsert_issues(&self, issues: &[CachedIssue]) -> Result<(), StoreError> {
        self.db.write(|tx| {
            let mut upsert = tx.prepare(
                "INSERT INTO issues (repo_id, number, node_id, state, state_reason, title, author,
                                     updated_at, list_json)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT (repo_id, number) DO UPDATE SET
                     node_id = excluded.node_id, state = excluded.state,
                     state_reason = excluded.state_reason, title = excluded.title,
                     author = excluded.author, updated_at = excluded.updated_at,
                     list_json = excluded.list_json
                 WHERE (issues.node_id, issues.state, issues.state_reason, issues.title,
                        issues.author, issues.updated_at, issues.list_json)
                    IS NOT (excluded.node_id, excluded.state, excluded.state_reason,
                            excluded.title, excluded.author, excluded.updated_at,
                            excluded.list_json)",
            )?;
            for issue in issues {
                upsert.execute(params![
                    issue.repo.0,
                    issue.number,
                    issue.node_id,
                    issue.state,
                    issue.state_reason,
                    issue.title,
                    issue.author,
                    to_millis(issue.updated_at),
                    issue.list_json,
                ])?;
            }
            Ok(())
        })
    }

    /// A repository's issues in `state` (all states with `None`), most recently updated first.
    pub fn issues(
        &self,
        repo: CachedRepoId,
        state: Option<&str>,
    ) -> Result<Vec<CachedIssue>, StoreError> {
        self.db.read(|conn| {
            let mut statement = conn.prepare(&format!(
                "SELECT {ISSUE_COLUMNS} FROM issues
                 WHERE repo_id = ?1 AND (?2 IS NULL OR state = ?2)
                 ORDER BY updated_at DESC, number DESC"
            ))?;
            statement
                .query_map(params![repo.0, state], cached_issue)?
                .collect()
        })
    }

    /// The `limit` most recently updated issues of a repository among those in `states`, as
    /// [`CacheDb::newest_pulls`] does for PRs.
    pub fn newest_issues(
        &self,
        repo: CachedRepoId,
        states: &[&str],
        limit: usize,
    ) -> Result<Vec<CachedIssue>, StoreError> {
        let mut issues = self.db.read(|conn| {
            let sql = format!(
                "SELECT {ISSUE_COLUMNS} FROM issues WHERE repo_id = ?1 AND state = ?2
                 ORDER BY updated_at DESC, number DESC LIMIT ?3"
            );
            newest_of_states(conn, &sql, repo, states, limit, cached_issue)
        })?;
        issues.sort_by_key(|issue| std::cmp::Reverse((issue.updated_at, issue.number)));
        issues.truncate(limit);
        Ok(issues)
    }

    /// The number and title of every cached PR and issue of a repository, most recently
    /// updated first: what `#` completion offers. Reads none of the rows' JSON.
    pub fn references(&self, repo: CachedRepoId) -> Result<Vec<CachedReference>, StoreError> {
        self.db.read(|conn| {
            let mut statement = conn.prepare(
                "SELECT number, title, 1 AS is_pull, updated_at FROM pulls WHERE repo_id = ?1
                 UNION ALL
                 SELECT number, title, 0, updated_at FROM issues WHERE repo_id = ?1
                 ORDER BY updated_at DESC, is_pull DESC, number DESC",
            )?;
            statement
                .query_map([repo.0], |row| {
                    Ok(CachedReference {
                        number: row.get(0)?,
                        title: row.get(1)?,
                        is_pull: row.get(2)?,
                    })
                })?
                .collect()
        })
    }

    /// Deletes `repo`'s issue list rows that a fresh first page of one list no longer
    /// contains, by the rule of [`CacheDb::prune_pulls`]. Returns how many rows went.
    pub fn prune_issues(
        &self,
        repo: CachedRepoId,
        states: &[&str],
        kept: &[u32],
        since: Option<DateTime<Utc>>,
    ) -> Result<usize, StoreError> {
        self.db
            .write(|tx| prune_list_rows(tx, "issues", repo, states, kept, since))
    }

    /// Inserts or updates notification threads (keyed by host and thread id); unchanged ones
    /// cost no write.
    pub fn upsert_notifications(&self, threads: &[CachedNotification]) -> Result<(), StoreError> {
        self.db.write(|tx| {
            let mut upsert = tx.prepare(
                "INSERT INTO notifications AS old
                     (host, id, repo, subject_type, subject_url, reason, unread, updated_at, json)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT (host, id) DO UPDATE SET
                     repo = excluded.repo, subject_type = excluded.subject_type,
                     subject_url = excluded.subject_url, reason = excluded.reason,
                     unread = excluded.unread, updated_at = excluded.updated_at,
                     json = excluded.json
                 WHERE (old.repo, old.subject_type, old.subject_url, old.reason, old.unread,
                        old.updated_at, old.json)
                    IS NOT (excluded.repo, excluded.subject_type, excluded.subject_url,
                            excluded.reason, excluded.unread, excluded.updated_at,
                            excluded.json)",
            )?;
            for thread in threads {
                upsert.execute(params![
                    thread.host,
                    thread.id,
                    thread.repo,
                    thread.subject_type,
                    thread.subject_url,
                    thread.reason,
                    thread.unread,
                    to_millis(thread.updated_at),
                    thread.json,
                ])?;
            }
            Ok(())
        })
    }

    /// Removes one notification thread; returns whether it was cached.
    pub fn delete_notification(&self, host: &str, id: &str) -> Result<bool, StoreError> {
        self.delete_notifications(host, &[id]).map(|n| n > 0)
    }

    /// Removes many notification threads of `host` in one transaction; returns how many went.
    pub fn delete_notifications(&self, host: &str, ids: &[&str]) -> Result<usize, StoreError> {
        if ids.is_empty() {
            return Ok(0);
        }
        self.db.write(|tx| {
            let mut delete = tx.prepare("DELETE FROM notifications WHERE host = ?1 AND id = ?2")?;
            let mut deleted = 0usize;
            for id in ids {
                deleted += delete.execute([host, *id])?;
            }
            Ok(deleted)
        })
    }

    /// Every cached notification thread of `host`, most recently updated first.
    pub fn notifications(&self, host: &str) -> Result<Vec<CachedNotification>, StoreError> {
        self.db.read(|conn| {
            let mut statement = conn.prepare(
                "SELECT host, id, repo, subject_type, subject_url, reason, unread, updated_at, json
                 FROM notifications WHERE host = ?1 ORDER BY updated_at DESC, id DESC",
            )?;
            statement
                .query_map([host], |row| {
                    Ok(CachedNotification {
                        host: row.get(0)?,
                        id: row.get(1)?,
                        repo: row.get(2)?,
                        subject_type: row.get(3)?,
                        subject_url: row.get(4)?,
                        reason: row.get(5)?,
                        unread: row.get(6)?,
                        updated_at: from_millis(row.get(7)?),
                        json: row.get(8)?,
                    })
                })?
                .collect()
        })
    }

    /// Remembers that a branch was pushed (one row per branch; a later push replaces the
    /// time, an earlier one is ignored).
    pub fn record_push(&self, push: &RecentPush) -> Result<(), StoreError> {
        self.db.write(|tx| {
            tx.execute(
                "INSERT INTO recent_pushes (host, owner, name, branch, pushed_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT (host, owner, name, branch) DO UPDATE
                 SET pushed_at = excluded.pushed_at
                 WHERE excluded.pushed_at > recent_pushes.pushed_at",
                params![
                    push.host,
                    push.owner,
                    push.name,
                    push.branch,
                    to_millis(push.pushed_at),
                ],
            )
            .map(drop)
        })
    }

    /// Deletes the pushes made before `cutoff` and returns the ones that remain, oldest
    /// first: what the app reads once at start, with `cutoff` a day ago.
    pub fn recent_pushes(&self, cutoff: DateTime<Utc>) -> Result<Vec<RecentPush>, StoreError> {
        self.db.write(|tx| {
            tx.execute(
                "DELETE FROM recent_pushes WHERE pushed_at < ?1",
                [to_millis(cutoff)],
            )?;
            let mut statement = tx.prepare(
                "SELECT host, owner, name, branch, pushed_at FROM recent_pushes
                 ORDER BY pushed_at, host, owner, name, branch",
            )?;
            statement
                .query_map([], |row| {
                    Ok(RecentPush {
                        host: row.get(0)?,
                        owner: row.get(1)?,
                        name: row.get(2)?,
                        branch: row.get(3)?,
                        pushed_at: from_millis(row.get(4)?),
                    })
                })?
                .collect()
        })
    }

    /// Stores (or replaces) the body of a detail scope, compressed.
    pub fn put_detail(&self, detail: &CachedDetail) -> Result<(), StoreError> {
        let body = compress(&detail.scope, &detail.body)?;
        self.db.write(|tx| {
            tx.execute(
                "INSERT OR REPLACE INTO details (scope, host, closed, updated_at, synced_at, body)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    detail.scope,
                    detail.host,
                    detail.closed,
                    to_millis(detail.updated_at),
                    to_millis(detail.synced_at),
                    body
                ],
            )
            .map(drop)
        })
    }

    /// The stored body of a detail scope, decompressed; `None` while its host is withheld
    /// ([`CacheDb::withhold`]).
    pub fn detail(&self, scope: &str) -> Result<Option<CachedDetail>, StoreError> {
        let row = self.db.read(|conn| {
            conn.query_row(
                "SELECT host, closed, updated_at, synced_at, body FROM details WHERE scope = ?1",
                [scope],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, bool>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, i64>(3)?,
                        row.get::<_, Vec<u8>>(4)?,
                    ))
                },
            )
            .optional()
        })?;
        let Some((host, closed, updated_at, synced_at, body)) = row else {
            return Ok(None);
        };
        if self.withheld.lock().contains_key(&host) {
            return Ok(None);
        }
        Ok(Some(CachedDetail {
            scope: scope.to_owned(),
            host,
            closed,
            updated_at: from_millis(updated_at),
            synced_at: from_millis(synced_at),
            body: decompress(scope, &body)?,
        }))
    }

    /// Inserts or updates workflow runs' list rows; unchanged ones cost no write.
    pub fn upsert_runs(&self, runs: &[CachedRun]) -> Result<(), StoreError> {
        self.db.write(|tx| {
            let mut upsert = tx.prepare(
                "INSERT INTO workflow_runs AS old
                     (repo_id, id, workflow_id, head_branch, event, status, conclusion, actor,
                      updated_at, json)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 ON CONFLICT (repo_id, id) DO UPDATE SET
                     workflow_id = excluded.workflow_id, head_branch = excluded.head_branch,
                     event = excluded.event, status = excluded.status,
                     conclusion = excluded.conclusion, actor = excluded.actor,
                     updated_at = excluded.updated_at, json = excluded.json
                 WHERE (old.workflow_id, old.head_branch, old.event, old.status,
                        old.conclusion, old.actor, old.updated_at, old.json)
                    IS NOT (excluded.workflow_id, excluded.head_branch, excluded.event,
                            excluded.status, excluded.conclusion, excluded.actor,
                            excluded.updated_at, excluded.json)",
            )?;
            for run in runs {
                upsert.execute(params![
                    run.repo.0,
                    run.id,
                    run.workflow_id,
                    run.head_branch,
                    run.event,
                    run.status,
                    run.conclusion,
                    run.actor,
                    to_millis(run.updated_at),
                    run.json,
                ])?;
            }
            Ok(())
        })
    }

    /// A repository's most recently updated workflow runs, at most `limit`.
    pub fn runs(&self, repo: CachedRepoId, limit: usize) -> Result<Vec<CachedRun>, StoreError> {
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        self.db.read(|conn| {
            let mut statement = conn.prepare(
                "SELECT repo_id, id, workflow_id, head_branch, event, status, conclusion, actor,
                        updated_at, json
                 FROM workflow_runs WHERE repo_id = ?1
                 ORDER BY updated_at DESC, id DESC LIMIT ?2",
            )?;
            statement
                .query_map(params![repo.0, limit], |row| {
                    Ok(CachedRun {
                        repo: CachedRepoId(row.get(0)?),
                        id: row.get(1)?,
                        workflow_id: row.get(2)?,
                        head_branch: row.get(3)?,
                        event: row.get(4)?,
                        status: row.get(5)?,
                        conclusion: row.get(6)?,
                        actor: row.get(7)?,
                        updated_at: from_millis(row.get(8)?),
                        json: row.get(9)?,
                    })
                })?
                .collect()
        })
    }

    /// Where the log of `key` lives (whether or not it is stored):
    /// `<cache>/logs/<host>/<owner>/<repo>/<job>-<attempt>.log`. Fails for names that are not
    /// one plain path component each (empty, `.`, `..`, or containing `/` or NUL), which no
    /// GitHub host, owner or repository has, so a hostile name can never point elsewhere.
    pub fn job_log_path(&self, key: &JobLogKey) -> Result<PathBuf, StoreError> {
        for part in [&key.host, &key.owner, &key.name] {
            let plain = !part.is_empty()
                && part != "."
                && part != ".."
                && !part.contains(['/', '\\', '\0']);
            if !plain {
                return Err(StoreError::io("store a job log under", &self.logs)(
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        format!("`{part}` is not a plain path component"),
                    ),
                ));
            }
        }
        Ok(self
            .logs
            .join(&key.host)
            .join(&key.owner)
            .join(&key.name)
            .join(format!("{}-{}.log", key.job_id, key.attempt)))
    }

    /// Stores a finished job's log (written to a temporary file and renamed into place) and
    /// indexes it as used at `at`; returns its path. Logs of finished attempts never change, so
    /// storing one again replaces it with identical text.
    pub fn store_job_log(
        &self,
        key: &JobLogKey,
        text: &[u8],
        at: DateTime<Utc>,
    ) -> Result<PathBuf, StoreError> {
        let path = self.job_log_path(key)?;
        let dir = path.parent().unwrap_or(&self.logs);
        crate::atomic::create_private_dir(dir).map_err(StoreError::io("create directory", dir))?;
        let mut file = tempfile::NamedTempFile::new_in(dir)
            .map_err(StoreError::io("create a file in", dir))?;
        file.write_all(text)
            .map_err(StoreError::io("write", file.path().to_owned()))?;
        file.persist(&path)
            .map_err(|error| StoreError::io("rename into", &path)(error.error))?;
        let bytes = i64::try_from(text.len()).unwrap_or(i64::MAX);
        self.db.write(|tx| {
            tx.execute(
                "INSERT OR REPLACE INTO job_logs (host, owner, name, job_id, attempt, bytes, used_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    key.host,
                    key.owner,
                    key.name,
                    key.job_id,
                    key.attempt,
                    bytes,
                    to_millis(at)
                ],
            )
            .map(drop)
        })?;
        Ok(path)
    }

    /// The stored log of `key`, marking it used at `at` (so it is evicted last). `None` when it
    /// was never stored, its file has gone (then its index row goes too), or the host is
    /// withheld ([`CacheDb::withhold`]).
    pub fn job_log(
        &self,
        key: &JobLogKey,
        at: DateTime<Utc>,
    ) -> Result<Option<PathBuf>, StoreError> {
        let path = self.job_log_path(key)?;
        if self.withheld.lock().contains_key(&key.host) {
            return Ok(None);
        }
        let exists = path.is_file();
        let indexed = self.db.write(|tx| {
            if exists {
                tx.execute(
                    "UPDATE job_logs SET used_at = ?6
                     WHERE host = ?1 AND owner = ?2 AND name = ?3 AND job_id = ?4 AND attempt = ?5",
                    params![
                        key.host,
                        key.owner,
                        key.name,
                        key.job_id,
                        key.attempt,
                        to_millis(at)
                    ],
                )
            } else {
                tx.execute(
                    "DELETE FROM job_logs
                     WHERE host = ?1 AND owner = ?2 AND name = ?3 AND job_id = ?4 AND attempt = ?5",
                    params![key.host, key.owner, key.name, key.job_id, key.attempt],
                )
                .map(|_| 0)
            }
        })?;
        Ok((exists && indexed > 0).then_some(path))
    }

    /// Applies the eviction rules (module docs) as of `now`.
    pub fn evict(&self, now: DateTime<Utc>) -> Result<Evicted, StoreError> {
        let age = |max: Duration| now - TimeDelta::from_std(max).unwrap_or(TimeDelta::MAX);
        let responses = self.evict_responses(age(RESPONSE_MAX_AGE))?;
        let detail_cutoff = to_millis(age(DETAIL_MAX_AGE));
        let details = self.db.write(|tx| {
            tx.execute(
                "DELETE FROM details WHERE closed <> 0 AND updated_at < ?1",
                [detail_cutoff],
            )
        })?;
        let pull_details = self.evict_pull_details(age(DETAIL_MAX_AGE))?;
        let job_logs = self.evict_job_logs(JOB_LOG_BUDGET)?;
        let avatars = self.evict_avatars(AVATAR_BUDGET)?;
        let runs = self.evict_runs(age(DETAIL_MAX_AGE))?;
        let sync_states = self.db.write(|tx| {
            tx.execute(
                "DELETE FROM sync_state WHERE synced_at < ?1",
                [detail_cutoff],
            )
        })?;
        Ok(Evicted {
            responses,
            details: details + pull_details,
            job_logs,
            avatars,
            runs,
            sync_states,
        })
    }

    /// Drops the workflow runs not updated since `cutoff` that are not among their
    /// repository's [`RUNS_KEPT`] most recently updated, and the jobs stored for them; returns
    /// how many runs went.
    ///
    /// The newest [`RUNS_KEPT`] of a repository stay whatever their age, in the order
    /// [`CacheDb::runs`] reads them: a runs list is read back from these rows while its stored
    /// ETag still vouches for it, so a repository whose last runs are old would otherwise come
    /// back with a shorter list that GitHub then confirms with a 304.
    pub fn evict_runs(&self, cutoff: DateTime<Utc>) -> Result<usize, StoreError> {
        let cutoff = to_millis(cutoff);
        let kept = i64::try_from(RUNS_KEPT).unwrap_or(i64::MAX);
        // The runs that go: old, and past the rows any reader asks for. Read whole before
        // either delete, so the jobs and the runs name the same set.
        let doomed = "SELECT repo_id, id FROM (
                          SELECT repo_id, id, updated_at,
                                 ROW_NUMBER() OVER (
                                     PARTITION BY repo_id ORDER BY updated_at DESC, id DESC
                                 ) AS place
                          FROM workflow_runs)
                      WHERE updated_at < ?1 AND place > ?2";
        self.db.write(|tx| {
            tx.execute(
                &format!("DELETE FROM jobs WHERE (repo_id, run_id) IN ({doomed})"),
                [cutoff, kept],
            )?;
            tx.execute(
                &format!("DELETE FROM workflow_runs WHERE (repo_id, id) IN ({doomed})"),
                [cutoff, kept],
            )
        })
    }

    /// Deletes the avatars fetched (or revalidated) longest ago until the rest fit in `budget`
    /// bytes; returns how many went. An avatar's `.etag` goes with its image and counts
    /// toward its size. Each file's modification time is when it was last fetched or
    /// revalidated (the writer keeps it so).
    pub fn evict_avatars(&self, budget: u64) -> Result<usize, StoreError> {
        let entries = match fs::read_dir(&self.avatars) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
            Err(error) => return Err(StoreError::io("read", &self.avatars)(error)),
        };
        // (image, its etag, bytes of both, last fetched)
        let mut avatars: Vec<(PathBuf, PathBuf, u64, std::time::SystemTime)> = entries
            .flatten()
            .filter_map(|entry| {
                let image = entry.path();
                if image.extension()? != "img" {
                    return None;
                }
                let metadata = entry.metadata().ok().filter(fs::Metadata::is_file)?;
                let etag = image.with_extension("etag");
                let etag_bytes = fs::metadata(&etag).map_or(0, |metadata| metadata.len());
                let fetched = metadata.modified().ok()?;
                Some((image, etag, metadata.len() + etag_bytes, fetched))
            })
            .collect();
        avatars.sort_by_key(|(.., fetched)| std::cmp::Reverse(*fetched));
        let mut kept = 0u64;
        let mut evicted = 0;
        for (image, etag, bytes, _) in avatars {
            kept = kept.saturating_add(bytes);
            if kept <= budget {
                continue;
            }
            for file in [&image, &etag] {
                match fs::remove_file(file) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => return Err(StoreError::io("delete", file)(error)),
                }
            }
            evicted += 1;
        }
        Ok(evicted)
    }

    /// Deletes the least recently used job logs until the rest fit in `budget` bytes; returns
    /// how many went.
    pub fn evict_job_logs(&self, budget: u64) -> Result<usize, StoreError> {
        let logs: Vec<(JobLogKey, u64)> = self.db.read(|conn| {
            let mut statement = conn.prepare(
                "SELECT host, owner, name, job_id, attempt, bytes FROM job_logs
                 ORDER BY used_at DESC, job_id DESC",
            )?;
            statement
                .query_map([], |row| {
                    Ok((
                        JobLogKey {
                            host: row.get(0)?,
                            owner: row.get(1)?,
                            name: row.get(2)?,
                            job_id: row.get(3)?,
                            attempt: row.get(4)?,
                        },
                        row.get::<_, i64>(5)
                            .map(|bytes| u64::try_from(bytes).unwrap_or(0))?,
                    ))
                })?
                .collect()
        })?;
        let mut kept = 0u64;
        let mut evicted = 0;
        for (key, bytes) in logs {
            kept = kept.saturating_add(bytes);
            if kept > budget {
                self.delete_job_log(&key)?;
                evicted += 1;
            }
        }
        Ok(evicted)
    }

    fn delete_job_log(&self, key: &JobLogKey) -> Result<(), StoreError> {
        if let Ok(path) = self.job_log_path(key) {
            match fs::remove_file(&path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(StoreError::io("delete", path)(error)),
            }
        }
        self.db.write(|tx| {
            tx.execute(
                "DELETE FROM job_logs
                 WHERE host = ?1 AND owner = ?2 AND name = ?3 AND job_id = ?4 AND attempt = ?5",
                params![key.host, key.owner, key.name, key.job_id, key.attempt],
            )
            .map(drop)
        })
    }

    /// Bytes the cache takes on disk: the database with its write-ahead log, the job logs and
    /// the avatars. Files that cannot be read count as empty.
    pub fn size(&self) -> u64 {
        let db = self.db.path();
        let mut total = 0u64;
        for suffix in ["", "-wal", "-shm"] {
            let mut file = db.as_os_str().to_owned();
            file.push(suffix);
            total += fs::metadata(&file).map_or(0, |metadata| metadata.len());
        }
        total + dir_size(&self.logs) + dir_size(&self.avatars)
    }

    /// "Clear cache": deletes every row of every table, every job log and every avatar, then
    /// compacts the file. The screens refill from GitHub as they are shown. What was
    /// withheld since a sign-out whose deletion failed is gone with the rest, so new data is
    /// served.
    pub fn clear(&self) -> Result<(), StoreError> {
        let withheld = self.withheld.lock().clone();
        self.db.write(|tx| {
            tx.execute_batch(
                "DELETE FROM http_cache; DELETE FROM sync_state; DELETE FROM search_fts;
                 DELETE FROM notifications; DELETE FROM details; DELETE FROM job_logs;
                 DELETE FROM repos;",
            )
        })?;
        for dir in [&self.logs, &self.avatars] {
            match fs::remove_dir_all(dir) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(StoreError::io("delete", dir)(error)),
            }
        }
        self.withheld
            .lock()
            .retain(|host, asked| withheld.get(host) != Some(asked));
        self.db.vacuum()
    }

    /// From now on [`CacheDb::job_log`], [`CacheDb::get_response`], [`CacheDb::detail`]
    /// and [`CacheDb::sync_state`] find nothing of `host`, until [`CacheDb::clear_host`] has deleted it. Signing out calls
    /// it at once: the deletion comes later, and until then the host's next account would be
    /// shown what it may have no access to. Never blocks.
    pub fn withhold(&self, host: &str) {
        *self.withheld.lock().entry(host.to_owned()).or_default() += 1;
    }

    /// Whether `url` is on a withheld host.
    fn is_withheld(&self, url: &str) -> bool {
        self.withheld.lock().keys().any(|host| {
            api_url_prefixes(host)
                .iter()
                .any(|prefix| url.starts_with(prefix))
        })
    }

    /// Deletes everything cached for `host` (on sign-out): responses whose URL is on the
    /// host, repositories with their pull requests, issues, runs, jobs and checks, its
    /// notifications, details, sync progress keyed by its API URLs, job logs and search
    /// entries.
    pub fn clear_host(&self, host: &str) -> Result<(), StoreError> {
        let withheld = self.withheld.lock().get(host).copied();
        let api_hosts = api_url_prefixes(host);
        self.db.write(|tx| {
            for prefix in &api_hosts {
                tx.execute(
                    "DELETE FROM http_cache WHERE substr(url, 1, length(?1)) = ?1",
                    [prefix],
                )?;
                // Scopes are keyed under the host's API URL like responses, so a stale ETag
                // can never vouch for rows that were just deleted.
                tx.execute(
                    "DELETE FROM sync_state WHERE substr(scope, 1, length(?1)) = ?1",
                    [prefix],
                )?;
            }
            for table in [
                "repos",
                "search_fts",
                "notifications",
                "details",
                "job_logs",
                "recent_pushes",
            ] {
                tx.execute(&format!("DELETE FROM {table} WHERE host = ?1"), [host])?;
            }
            Ok(())
        })?;
        if host_is_plain(host) {
            let dir = self.logs.join(host);
            match fs::remove_dir_all(&dir) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(StoreError::io("delete", dir)(error)),
            }
        }
        let mut current = self.withheld.lock();
        if current.get(host).copied() == withheld {
            current.remove(host);
        }
        Ok(())
    }
}

/// Whether `host` is one plain path component (so `logs/<host>` stays under `logs`).
fn host_is_plain(host: &str) -> bool {
    !host.is_empty() && host != "." && host != ".." && !host.contains(['/', '\\', '\0'])
}

/// The total size of the files under `dir` (0 when it does not exist).
fn dir_size(dir: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .map(|entry| match entry.file_type() {
            Ok(kind) if kind.is_dir() => dir_size(&entry.path()),
            Ok(kind) if kind.is_file() => entry.metadata().map_or(0, |metadata| metadata.len()),
            _ => 0,
        })
        .sum()
}

/// URL prefixes under which `host`'s API responses are cached: `api.github.com` for
/// github.com, `<host>/api/` for GitHub Enterprise Server.
fn api_url_prefixes(host: &str) -> Vec<String> {
    if host == "github.com" {
        vec![
            "https://api.github.com/".to_owned(),
            "https://github.com/".to_owned(),
        ]
    } else {
        vec![format!("https://{host}/")]
    }
}

const PULL_COLUMNS: &str = "repo_id, number, node_id, state, is_draft, title, author, head_ref, \
                            head_oid, updated_at, review_decision, checks_state, list_json";

const ISSUE_COLUMNS: &str = "repo_id, number, node_id, state, state_reason, title, author, \
                             updated_at, list_json";

/// The rows `sql` (repository, state, limit) finds for each of `states`, one state after the
/// other. All see the database as it was at the first read: a row whose state changes
/// meanwhile is found once.
fn newest_of_states<T>(
    conn: &Connection,
    sql: &str,
    repo: CachedRepoId,
    states: &[&str],
    limit: usize,
    read: fn(&Row<'_>) -> rusqlite::Result<T>,
) -> rusqlite::Result<Vec<T>> {
    let limit = i64::try_from(limit).unwrap_or(i64::MAX);
    let snapshot = conn.unchecked_transaction()?;
    let mut statement = snapshot.prepare(sql)?;
    let mut found = Vec::new();
    for state in states {
        for row in statement.query_map(params![repo.0, state, limit], read)? {
            found.push(row?);
        }
    }
    Ok(found)
}

/// The rule of [`CacheDb::prune_pulls`] over `table` (`pulls` or `issues`, which share the
/// `repo_id`, `number`, `state` and `updated_at` columns), inside the caller's transaction.
fn prune_list_rows(
    tx: &rusqlite::Transaction<'_>,
    table: &str,
    repo: CachedRepoId,
    states: &[&str],
    kept: &[u32],
    since: Option<DateTime<Utc>>,
) -> rusqlite::Result<usize> {
    let kept: HashSet<u32> = kept.iter().copied().collect();
    let mut gone = Vec::new();
    {
        let mut candidates = tx.prepare(&format!(
            "SELECT number, state FROM {table} WHERE repo_id = ?1 AND updated_at > ?2"
        ))?;
        let since = since.map_or(i64::MIN, to_millis);
        let rows = candidates.query_map(params![repo.0, since], |row| {
            Ok((row.get::<_, u32>(0)?, row.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (number, state) = row?;
            if states.contains(&state.as_str()) && !kept.contains(&number) {
                gone.push(number);
            }
        }
    }
    let mut delete = tx.prepare(&format!(
        "DELETE FROM {table} WHERE repo_id = ?1 AND number = ?2"
    ))?;
    for number in &gone {
        delete.execute(params![repo.0, number])?;
    }
    Ok(gone.len())
}

fn cached_issue(row: &Row<'_>) -> rusqlite::Result<CachedIssue> {
    Ok(CachedIssue {
        repo: CachedRepoId(row.get(0)?),
        number: row.get(1)?,
        node_id: row.get(2)?,
        state: row.get(3)?,
        state_reason: row.get(4)?,
        title: row.get(5)?,
        author: row.get(6)?,
        updated_at: from_millis(row.get(7)?),
        list_json: row.get(8)?,
    })
}

fn cached_pull(row: &Row<'_>) -> rusqlite::Result<CachedPull> {
    Ok(CachedPull {
        repo: CachedRepoId(row.get(0)?),
        number: row.get(1)?,
        node_id: row.get(2)?,
        state: row.get(3)?,
        is_draft: row.get(4)?,
        title: row.get(5)?,
        author: row.get(6)?,
        head_ref: row.get(7)?,
        head_oid: row.get(8)?,
        updated_at: from_millis(row.get(9)?),
        review_decision: row.get(10)?,
        checks_state: row.get(11)?,
        list_json: row.get(12)?,
    })
}

/// Turns free text into an FTS5 expression where every word is a quoted prefix term, so
/// characters like `"`, `*`, `:` or `-` cannot form operators. `None` for blank input.
fn fts_prefix_query(query: &str) -> Option<String> {
    let terms: Vec<String> = query
        .split_whitespace()
        .map(|word| format!("\"{}\"*", word.replace('"', "\"\"")))
        .collect();
    (!terms.is_empty()).then(|| terms.join(" "))
}

fn compress(url: &str, body: &[u8]) -> Result<Vec<u8>, StoreError> {
    let mut encoder = ZlibEncoder::new(Vec::with_capacity(body.len() / 4), Compression::default());
    encoder
        .write_all(body)
        .and_then(|()| encoder.finish())
        .map_err(|source| StoreError::Compression {
            action: "compress",
            url: url.to_owned(),
            source,
        })
}

fn decompress(url: &str, compressed: &[u8]) -> Result<Vec<u8>, StoreError> {
    let mut body = Vec::with_capacity(compressed.len() * 4);
    ZlibDecoder::new(compressed)
        .read_to_end(&mut body)
        .map_err(|source| StoreError::Compression {
            action: "decompress",
            url: url.to_owned(),
            source,
        })?;
    Ok(body)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    thread_local! {
        /// The same cache through another connection, until it closed a pull request.
        static OTHER: RefCell<Option<CacheDb>> = const { RefCell::new(None) };
    }

    /// The row's number; the first row read has pull request 1 closed before the next read.
    fn number_then_close(row: &Row<'_>) -> rusqlite::Result<u32> {
        if let Some(other) = OTHER.take() {
            let closed = other
                .db
                .write(|tx| tx.execute("UPDATE pulls SET state = 'closed' WHERE number = 1", []));
            assert_eq!(closed.unwrap(), 1);
        }
        row.get(0)
    }

    /// A list of several states reads one after the other; a pull request that changes its
    /// state in between is neither listed twice nor left out.
    #[test]
    fn a_pull_request_closed_while_a_list_is_read_is_listed_once() {
        for states in [["open", "closed"], ["closed", "open"]] {
            let root = tempfile::tempdir().unwrap();
            let paths = Paths::under(root.path());
            let cache = CacheDb::open(&paths).unwrap();
            let at = DateTime::UNIX_EPOCH;
            let repo = CachedRepo {
                host: "github.com".to_owned(),
                owner: "octo".to_owned(),
                name: "a".to_owned(),
                node_id: None,
                json: "{}".to_owned(),
                synced_at: at,
            };
            let repo = cache.upsert_repo(&repo).unwrap();
            let pulls = [(1, "open"), (2, "closed")].map(|(number, state)| CachedPull {
                repo,
                number,
                node_id: None,
                state: state.to_owned(),
                is_draft: false,
                title: String::new(),
                author: None,
                head_ref: None,
                head_oid: None,
                updated_at: at,
                review_decision: None,
                checks_state: None,
                list_json: String::new(),
            });
            cache.upsert_pulls(&pulls).unwrap();
            OTHER.set(Some(CacheDb::open(&paths).unwrap()));

            let sql = "SELECT number FROM pulls WHERE repo_id = ?1 AND state = ?2 LIMIT ?3";
            let mut listed = cache
                .db
                .read(|conn| newest_of_states(conn, sql, repo, &states, 10, number_then_close))
                .unwrap();
            listed.sort_unstable();
            assert_eq!(listed, [1, 2], "{states:?}");
        }
    }
}
