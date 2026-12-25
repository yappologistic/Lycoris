//! [`DraftStore`]: unsent composer text, kept across item switches, restarts and crashes:
//! comments, replies, review summaries, new issues and pull requests, and each
//! repository's commit message.
//!
//! # Memory first
//!
//! Composers read and write drafts in memory only, so a keystroke never touches SQLite and a
//! composer that opens with a draft shows it in its first frame. The store writes the rows that
//! changed to the app database ([`DataDb::write_drafts`]) in one batch, off the UI thread:
//!
//! - after the user stops typing for [`DRAFT_SAVE_DELAY`] (one timer while something is unsaved,
//!   none while idle);
//! - at once when a composer loses focus ([`DraftStore::save_now`]) or a draft is sent or
//!   discarded ([`DraftStore::clear`]);
//! - when the app quits (an `on_app_quit` handler).
//!
//! Batches go to one background writer in order, so a save never lands after the delete that
//! followed it. A batch that fails stays unsaved and is tried again on its own (after
//! [`DRAFT_SAVE_DELAY`], doubling up to [`MAX_RETRY_DELAY`]), or sooner with the next change.
//!
//! # Loading
//!
//! [`DraftStore::new`] reads every stored draft in the background at start, before the main
//! window shows a composer; [`DraftStoreEvent::Loaded`] tells a composer created earlier to
//! look again. A draft typed or cleared before the read lands is kept as typed or cleared,
//! also over a stored one that a clock set back makes look newer.
//!
//! # Never lost silently
//!
//! A draft disappears only when it is sent, discarded or emptied by the user. Two instances on
//! one database never lose each other's drafts: each change names one row, the text typed last
//! wins per key, and a delete leaves a row that was changed after it (see `lycoris-store`'s
//! `drafts` module). A clock set back does not change that order: a change is never recorded as
//! older than the one it replaces.
//!
//! # Threading
//!
//! A GPUI entity; every method runs on the UI thread and returns at once.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use futures::StreamExt as _;
use futures::channel::{mpsc, oneshot};
use gpui::{AppContext as _, Context, EventEmitter, Subscription, Task};
use lycoris_git::RemoteRepo;
use lycoris_store::{
    AccountKey, DataDb, DraftChange, DraftRow, DraftRowKey, ItemDraftKey, RepoId, StoreError,
};
use serde::{Deserialize, Serialize};

/// How long the user must stop typing before the drafts that changed are written.
pub const DRAFT_SAVE_DELAY: Duration = Duration::from_millis(500);

/// The longest wait before a failed write is tried again (it doubles from [`DRAFT_SAVE_DELAY`]).
const MAX_RETRY_DELAY: Duration = Duration::from_secs(30);

/// Which composer a draft belongs to.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum DraftKey {
    /// A composer on GitHub.
    GitHub(GitHubDraftKey),
    /// The commit message of a repository in the list.
    Commit(RepoId),
}

/// A GitHub composer: which account sends it, where, and which box.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct GitHubDraftKey {
    /// The account that will send it.
    pub account: AccountKey,
    /// The repository.
    pub repo: RemoteRepo,
    /// The pull request or issue, or a new one.
    pub item: DraftItem,
    /// The box within the item.
    pub slot: DraftSlot,
}

/// What a GitHub draft is about.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum DraftItem {
    /// An existing pull request.
    Pull(u64),
    /// An existing issue.
    Issue(u64),
    /// The new-issue form of the repository.
    NewIssue,
    /// The new pull request form for the local branch `head`. The base is not part of the
    /// key: it can change while the form is open, and the draft follows the branch.
    NewPull {
        /// The local branch with the changes.
        head: String,
    },
    /// The new-release form of the repository.
    NewRelease,
    /// The form of the existing release with this id.
    Release(u64),
}

/// Which box of an item a draft belongs to.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum DraftSlot {
    /// The comment box at the end of the conversation, or the body of a new item.
    Comment,
    /// The reply box of the review thread with this node id.
    Reply(String),
    /// The summary of the pending review.
    ReviewSummary,
    /// A comment on lines of the diff that is not part of the pending review yet.
    NewThread {
        /// The file.
        path: String,
        /// The last line of the range.
        line: u32,
        /// The first line when the comment spans several.
        start_line: Option<u32>,
        /// On the new side of the diff (else the old).
        right: bool,
        /// Which of the pull request's commits the lines are of, as the caller names them
        /// (no `/`); `None` for all of them. The same line of two such views is two drafts.
        commits: Option<String>,
    },
}

/// A composer's unsent content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Draft {
    /// A comment, a reply or a review summary.
    Text {
        /// The Markdown typed.
        body: String,
    },
    /// A new issue or pull request.
    Titled {
        /// Its title.
        title: String,
        /// Its description.
        body: String,
    },
    /// A commit message with its choices.
    Commit(CommitDraft),
    /// A release's form.
    Release(ReleaseDraft),
}

/// The release form's content.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseDraft {
    /// The tag typed.
    pub tag: String,
    /// The branch or commit typed for a new tag.
    pub target: String,
    /// The title.
    pub title: String,
    /// The notes.
    pub notes: String,
    /// "Save as draft" is on.
    pub draft: bool,
    /// "Pre-release" is on.
    pub prerelease: bool,
    /// What the form of an existing release showed before anything was typed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opened: Option<Box<ReleaseDraft>>,
}

impl ReleaseDraft {
    /// This draft of an existing release for a form that shows `now`, and whether the release
    /// got another text since in a field the user changed too.
    ///
    /// Only what the user changed is taken over; every other field is as it is `now`, so
    /// saving sends back no old value. A published release never becomes a draft this way.
    #[must_use]
    pub fn brought_up_to(self, now: &ReleaseDraft) -> (ReleaseDraft, bool) {
        let Some(opened) = self.opened else {
            // Nothing says what was typed.
            return (now.clone(), false);
        };
        let mut conflict = false;
        // The field for the form, and what it counts as changed from.
        let mut text = |typed: String, opened: String, now: &String| {
            if typed == opened || typed == *now {
                return (now.clone(), now.clone());
            }
            conflict |= opened != *now;
            (typed, opened)
        };
        let (tag, opened_tag) = text(self.tag, opened.tag, &now.tag);
        let (target, opened_target) = text(self.target, opened.target, &now.target);
        let (title, opened_title) = text(self.title, opened.title, &now.title);
        let (notes, opened_notes) = text(self.notes, opened.notes, &now.notes);
        let switch = |on: bool, opened: bool, now: bool| if on == opened { now } else { on };
        let draft = ReleaseDraft {
            tag,
            target,
            title,
            notes,
            draft: now.draft && switch(self.draft, opened.draft, now.draft),
            prerelease: switch(self.prerelease, opened.prerelease, now.prerelease),
            opened: Some(Box::new(ReleaseDraft {
                tag: opened_tag,
                target: opened_target,
                title: opened_title,
                notes: opened_notes,
                draft: now.draft,
                prerelease: now.prerelease,
                opened: None,
            })),
        };
        (draft, conflict)
    }
}

/// The commit composer's content (summary, description, Amend and co-authors).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitDraft {
    /// The first line.
    pub summary: String,
    /// The rest of the message.
    pub description: String,
    /// Amend was checked.
    #[serde(default)]
    pub amend: bool,
    /// The commit whose message Amend loaded, as hex: the only one the amend may replace.
    /// `None` without Amend, and in a draft an older version kept.
    #[serde(default)]
    pub amend_of: Option<String>,
    /// Co-authors as `Name <email>`.
    #[serde(default)]
    pub co_authors: Vec<String>,
    /// Messages that made room for this one (Amend and "Undo last commit" load another); the
    /// last one comes back first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub set_aside: Vec<CommitMessage>,
}

/// A commit message of [`CommitDraft::set_aside`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitMessage {
    /// The first line.
    pub summary: String,
    /// The rest of the message.
    pub description: String,
    /// Co-authors as `Name <email>`.
    #[serde(default)]
    pub co_authors: Vec<String>,
}

impl CommitMessage {
    /// Whether there is nothing worth keeping.
    pub fn is_empty(&self) -> bool {
        self.summary.trim().is_empty()
            && self.description.trim().is_empty()
            && self.co_authors.is_empty()
    }
}

impl Draft {
    /// A comment draft.
    pub fn text(body: impl Into<String>) -> Draft {
        Draft::Text { body: body.into() }
    }

    /// Whether there is nothing worth keeping: blank text, and for a commit no Amend, no
    /// co-authors and no message set aside.
    pub fn is_empty(&self) -> bool {
        match self {
            Draft::Text { body } => body.trim().is_empty(),
            Draft::Titled { title, body } => title.trim().is_empty() && body.trim().is_empty(),
            Draft::Commit(commit) => {
                commit.summary.trim().is_empty()
                    && commit.description.trim().is_empty()
                    && !commit.amend
                    && commit.co_authors.is_empty()
                    && commit.set_aside.iter().all(CommitMessage::is_empty)
            }
            Draft::Release(release) => [
                &release.tag,
                &release.target,
                &release.title,
                &release.notes,
            ]
            .iter()
            .all(|field| field.trim().is_empty()),
        }
    }

    /// The body of a text draft; `None` for the other kinds.
    pub fn body(&self) -> Option<&str> {
        match self {
            Draft::Text { body } => Some(body),
            Draft::Titled { .. } | Draft::Commit(_) | Draft::Release(_) => None,
        }
    }
}

/// What a [`DraftStore`] announces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DraftStoreEvent {
    /// The stored drafts were read; composers created before can look again.
    Loaded,
}

/// A draft with when the user last changed it.
#[derive(Debug, Clone)]
struct Kept {
    draft: Draft,
    updated_at: DateTime<Utc>,
}

/// Rows to write in one transaction, and where to report how it went.
struct Batch {
    saves: Vec<(DraftRowKey, Vec<u8>, DateTime<Utc>)>,
    deletes: Vec<(DraftRowKey, DateTime<Utc>)>,
    done: oneshot::Sender<Result<(), StoreError>>,
}

/// Where the writer reports how a batch went.
type WriteResult = oneshot::Receiver<Result<(), StoreError>>;

/// Changes handed to the writer, each with when the user made it.
type Sent = Vec<(DraftKey, DateTime<Utc>)>;

/// Unsent composer text (module docs).
pub struct DraftStore {
    drafts: HashMap<DraftKey, Kept>,
    /// Keys changed since the last write, with when: saved if in `drafts`, else deleted.
    unsaved: HashMap<DraftKey, DateTime<Utc>>,
    /// Keys cleared before the stored drafts were read, with when: the read must not bring
    /// them back.
    cleared_before_load: HashMap<DraftKey, DateTime<Utc>>,
    loaded: bool,
    /// The last change on the executor's clock; the save timer waits for this to be old enough.
    last_change: Option<Instant>,
    save_timer: Option<Task<()>>,
    /// Writes that failed in a row; the retry waits longer after each.
    failed_writes: u32,
    writer: mpsc::UnboundedSender<Batch>,
    writes: Arc<AtomicUsize>,
    _writer: Task<()>,
    _load: Task<()>,
    _quit: Subscription,
}

impl EventEmitter<DraftStoreEvent> for DraftStore {}

impl std::fmt::Debug for DraftStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DraftStore")
            .field("drafts", &self.drafts.len())
            .field("unsaved", &self.unsaved.len())
            .field("loaded", &self.loaded)
            .finish_non_exhaustive()
    }
}

impl DraftStore {
    /// The store over `db`, reading the stored drafts in the background and writing what is
    /// unsaved when the app quits.
    pub fn new(db: Arc<DataDb>, cx: &mut Context<'_, Self>) -> DraftStore {
        let writes = Arc::new(AtomicUsize::new(0));
        let (writer, mut batches) = mpsc::unbounded::<Batch>();
        let worker_db = db.clone();
        let worker_writes = writes.clone();
        let worker = cx.background_spawn(async move {
            while let Some(batch) = batches.next().await {
                let mut changes: Vec<DraftChange<'_>> = Vec::new();
                for (key, record, updated_at) in &batch.saves {
                    changes.push(DraftChange::Save {
                        key,
                        record,
                        updated_at: *updated_at,
                    });
                }
                for (key, up_to) in &batch.deletes {
                    changes.push(DraftChange::Delete { key, up_to: *up_to });
                }
                let result = worker_db.write_drafts(&changes);
                worker_writes.fetch_add(1, Ordering::SeqCst);
                let _ = batch.done.send(result);
            }
        });
        let read = cx.background_spawn(async move { db.drafts() });
        let load = cx.spawn(async move |this, cx| {
            let rows = read.await;
            this.update(cx, |this, cx| this.loaded(rows, cx)).ok();
        });
        let quit = cx.on_app_quit(|this, _| {
            let sent = this.send_unsaved();
            async move {
                if let Some((_, result)) = sent
                    && let Ok(Err(error)) = result.await
                {
                    tracing::warn!(%error, "could not save drafts at quit");
                }
            }
        });
        DraftStore {
            drafts: HashMap::new(),
            unsaved: HashMap::new(),
            cleared_before_load: HashMap::new(),
            loaded: false,
            last_change: None,
            save_timer: None,
            failed_writes: 0,
            writer,
            writes,
            _writer: worker,
            _load: load,
            _quit: quit,
        }
    }

    /// The draft of `key`, if there is one.
    pub fn get(&self, key: &DraftKey) -> Option<&Draft> {
        self.drafts.get(key).map(|kept| &kept.draft)
    }

    /// Whether the stored drafts have been read.
    pub fn is_loaded(&self) -> bool {
        self.loaded
    }

    /// Keeps `draft` for `key` in memory and schedules the write (module docs). An empty draft
    /// removes the key: the user deleted the text. Call it on every change; it does no I/O.
    pub fn set(&mut self, key: DraftKey, draft: Draft, cx: &mut Context<'_, Self>) {
        let updated_at = self.stamp(&key);
        if draft.is_empty() {
            if self.drafts.remove(&key).is_some() {
                self.changed(key, updated_at, cx);
            }
            return;
        }
        if self
            .drafts
            .get(&key)
            .is_some_and(|kept| kept.draft == draft)
        {
            return;
        }
        self.drafts.insert(key.clone(), Kept { draft, updated_at });
        self.unsaved.insert(key, updated_at);
        self.last_change = Some(cx.background_executor().now());
        self.arm_save_timer(cx);
    }

    /// Forgets the draft of `key` because it was sent or discarded, and writes that at once.
    pub fn clear(&mut self, key: &DraftKey, cx: &mut Context<'_, Self>) {
        let cleared_at = self.stamp(key);
        self.drafts.remove(key);
        if !self.loaded {
            self.cleared_before_load.insert(key.clone(), cleared_at);
        }
        self.unsaved.insert(key.clone(), cleared_at);
        self.save_now(cx);
    }

    /// Writes every unsaved change now (a composer lost focus), without waiting for the user
    /// to stop typing.
    pub fn save_now(&mut self, cx: &mut Context<'_, Self>) {
        self.save_timer = None;
        let Some((sent, result)) = self.send_unsaved() else {
            return;
        };
        cx.spawn(async move |this, cx| match result.await {
            Ok(Err(error)) => {
                tracing::warn!(%error, drafts = sent.len(), "could not save drafts; keeping them unsaved");
                this.update(cx, |this, cx| this.unsaved_again(sent, cx)).ok();
            }
            Ok(Ok(())) => {
                this.update(cx, |this, _| this.failed_writes = 0).ok();
            }
            // The writer stopped: the store is going away.
            Err(_) => {}
        })
        .detach();
    }

    /// Whether a write is scheduled: true only while something is unsaved.
    pub fn is_save_scheduled(&self) -> bool {
        self.save_timer.is_some()
    }

    /// How many batches this store has written to the database (each one transaction).
    pub fn writes(&self) -> usize {
        self.writes.load(Ordering::SeqCst)
    }

    /// The time to record a change of `key` made now: the current time, but never before the
    /// change it follows. The database keeps the newest change of a key, so with a clock that
    /// was set back since the last one, what was typed after it would lose to what it replaced.
    fn stamp(&self, key: &DraftKey) -> DateTime<Utc> {
        let kept = self.drafts.get(key).map(|kept| kept.updated_at);
        let known = kept.max(self.unsaved.get(key).copied());
        known.map_or_else(Utc::now, |known| known.max(Utc::now()))
    }

    /// Records that `key` was removed by the user's typing at `at` and schedules the write.
    fn changed(&mut self, key: DraftKey, at: DateTime<Utc>, cx: &mut Context<'_, Self>) {
        self.unsaved.insert(key, at);
        self.last_change = Some(cx.background_executor().now());
        self.arm_save_timer(cx);
    }

    /// Starts the save timer unless it runs. It wakes [`DRAFT_SAVE_DELAY`] after the last
    /// change, sleeping again for the rest when the user typed meanwhile, so typing costs no
    /// timer per keystroke.
    fn arm_save_timer(&mut self, cx: &mut Context<'_, Self>) {
        if self.save_timer.is_some() {
            return;
        }
        self.save_timer = Some(cx.spawn(async move |this, cx| {
            let mut wait = DRAFT_SAVE_DELAY;
            loop {
                cx.background_executor().timer(wait).await;
                let rest = this.update(cx, |this, cx| {
                    let now = cx.background_executor().now();
                    let idle = this
                        .last_change
                        .map_or(DRAFT_SAVE_DELAY, |at| now.saturating_duration_since(at));
                    if let Some(rest) = DRAFT_SAVE_DELAY
                        .checked_sub(idle)
                        .filter(|rest| !rest.is_zero())
                    {
                        return Some(rest);
                    }
                    this.save_now(cx);
                    None
                });
                match rest {
                    Ok(Some(rest)) => wait = rest,
                    Ok(None) | Err(_) => return,
                }
            }
        }));
    }

    /// Hands every unsaved change to the writer. Returns the changes sent, with when each was
    /// made, and where the write's result arrives; `None` when nothing was unsaved.
    fn send_unsaved(&mut self) -> Option<(Sent, WriteResult)> {
        if self.unsaved.is_empty() {
            return None;
        }
        let mut saves = Vec::new();
        let mut deletes = Vec::new();
        let mut sent = Vec::new();
        for (key, at) in self.unsaved.drain() {
            let row = row_key(&key);
            match self.drafts.get(&key) {
                Some(kept) => match serde_json::to_vec(&kept.draft) {
                    Ok(record) => saves.push((row, record, kept.updated_at)),
                    Err(error) => {
                        debug_assert!(false, "a draft did not encode: {error}");
                        continue;
                    }
                },
                None => deletes.push((row, at)),
            }
            sent.push((key, at));
        }
        let (done, result) = oneshot::channel();
        let batch = Batch {
            saves,
            deletes,
            done,
        };
        if self.writer.unbounded_send(batch).is_err() {
            debug_assert!(false, "the draft writer stopped before its store");
            return None;
        }
        Some((sent, result))
    }

    /// Marks changes whose write failed as unsaved again, except keys changed since, and tries
    /// them again on its own: without more typing nothing else would write them before a crash.
    /// The wait doubles with each failure in a row, up to [`MAX_RETRY_DELAY`].
    fn unsaved_again(&mut self, sent: Vec<(DraftKey, DateTime<Utc>)>, cx: &mut Context<'_, Self>) {
        for (key, at) in sent {
            self.unsaved.entry(key).or_insert(at);
        }
        self.failed_writes = self.failed_writes.saturating_add(1);
        if self.unsaved.is_empty() || self.save_timer.is_some() {
            return;
        }
        let wait = DRAFT_SAVE_DELAY
            .saturating_mul(1 << self.failed_writes.min(6))
            .min(MAX_RETRY_DELAY);
        self.save_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            this.update(cx, Self::save_now).ok();
        }));
    }

    /// Takes in the stored drafts, keeping what was typed or cleared since start.
    fn loaded(&mut self, rows: Result<Vec<DraftRow>, StoreError>, cx: &mut Context<'_, Self>) {
        let rows = rows.unwrap_or_else(|error| {
            tracing::warn!(%error, "could not read the saved drafts");
            Vec::new()
        });
        let now = Utc::now();
        for row in rows {
            let Some(key) = draft_key(&row.key) else {
                tracing::debug!(key = ?row.key, "skipping a draft of a kind this build does not know");
                continue;
            };
            let draft = match serde_json::from_slice::<Draft>(&row.record) {
                Ok(draft) => draft,
                Err(error) => {
                    tracing::debug!(%error, "skipping a draft that no longer decodes");
                    continue;
                }
            };
            // Before the read, memory holds only what was typed since start. A row dated later
            // than now was written before the clock was set back, and would win in the
            // database over that change: the change is written again, as old as the row. A row
            // that is only later than the change is another window's, and wins there.
            let typed = self.drafts.get_mut(&key).map(|kept| &mut kept.updated_at);
            if let Some(changed_at) = typed.or_else(|| self.cleared_before_load.get_mut(&key)) {
                if row.updated_at > now {
                    *changed_at = row.updated_at;
                    self.unsaved.insert(key, row.updated_at);
                }
                continue;
            }
            self.drafts.insert(
                key,
                Kept {
                    draft,
                    updated_at: row.updated_at,
                },
            );
        }
        self.cleared_before_load.clear();
        self.loaded = true;
        if !self.unsaved.is_empty() {
            self.arm_save_timer(cx);
        }
        cx.emit(DraftStoreEvent::Loaded);
        cx.notify();
    }
}

/// The row a key is stored in.
fn row_key(key: &DraftKey) -> DraftRowKey {
    match key {
        DraftKey::Commit(repo) => DraftRowKey::Commit(*repo),
        DraftKey::GitHub(key) => DraftRowKey::Item(ItemDraftKey {
            account: key.account.clone(),
            host: key.repo.host.clone(),
            owner: key.repo.owner.clone(),
            name: key.repo.name.clone(),
            item: match &key.item {
                DraftItem::Pull(number) => format!("pull/{number}"),
                DraftItem::Issue(number) => format!("issue/{number}"),
                DraftItem::NewIssue => "new-issue".to_owned(),
                DraftItem::NewPull { head } => format!("new-pull/{head}"),
                DraftItem::NewRelease => "new-release".to_owned(),
                DraftItem::Release(id) => format!("release/{id}"),
            },
            thread: match &key.slot {
                DraftSlot::Comment => String::new(),
                DraftSlot::Reply(thread) => format!("reply/{thread}"),
                DraftSlot::ReviewSummary => "review".to_owned(),
                DraftSlot::NewThread {
                    path,
                    line,
                    start_line,
                    right,
                    commits,
                } => {
                    let side = if *right { 'R' } else { 'L' };
                    let start = start_line.unwrap_or(*line);
                    let lines = format!("line/{side}/{start}-{line}/{path}");
                    match commits {
                        Some(commits) => format!("in/{commits}/{lines}"),
                        None => lines,
                    }
                }
            },
        }),
    }
}

/// The key a stored row belongs to; `None` for a kind a newer build wrote.
fn draft_key(row: &DraftRowKey) -> Option<DraftKey> {
    let key = match row {
        DraftRowKey::Commit(repo) => return Some(DraftKey::Commit(*repo)),
        DraftRowKey::Item(key) => key,
    };
    let item = if key.item == "new-issue" {
        DraftItem::NewIssue
    } else if key.item == "new-release" {
        DraftItem::NewRelease
    } else if let Some(id) = key.item.strip_prefix("release/") {
        DraftItem::Release(id.parse().ok()?)
    } else if let Some(number) = key.item.strip_prefix("pull/") {
        DraftItem::Pull(number.parse().ok()?)
    } else if let Some(number) = key.item.strip_prefix("issue/") {
        DraftItem::Issue(number.parse().ok()?)
    } else {
        DraftItem::NewPull {
            head: key.item.strip_prefix("new-pull/")?.to_owned(),
        }
    };
    let slot = if key.thread.is_empty() {
        DraftSlot::Comment
    } else if key.thread == "review" {
        DraftSlot::ReviewSummary
    } else if let Some(thread) = key.thread.strip_prefix("reply/") {
        DraftSlot::Reply(thread.to_owned())
    } else {
        let (commits, lines) = match key.thread.strip_prefix("in/") {
            Some(rest) => {
                let (commits, lines) = rest.split_once('/')?;
                (Some(commits.to_owned()), lines)
            }
            None => (None, key.thread.as_str()),
        };
        let mut parts = lines.strip_prefix("line/")?.splitn(3, '/');
        let right = match parts.next()? {
            "R" => true,
            "L" => false,
            _ => return None,
        };
        let (start, line) = parts.next()?.split_once('-')?;
        let (start, line): (u32, u32) = (start.parse().ok()?, line.parse().ok()?);
        DraftSlot::NewThread {
            path: parts.next()?.to_owned(),
            line,
            start_line: (start != line).then_some(start),
            right,
            commits,
        }
    };
    Some(DraftKey::GitHub(GitHubDraftKey {
        account: key.account.clone(),
        repo: RemoteRepo {
            host: key.host.clone(),
            owner: key.owner.clone(),
            name: key.name.clone(),
        },
        item,
        slot,
    }))
}

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;
    use lycoris_store::Paths;

    use super::*;

    /// A write that failed is tried again without the user typing again, so the
    /// draft reaches the database before a crash could lose it.
    #[gpui::test]
    fn a_failed_write_is_tried_again_on_its_own(cx: &mut TestAppContext) {
        let root = tempfile::tempdir().unwrap();
        let db = Arc::new(DataDb::open(&Paths::under(root.path())).unwrap());
        let store = cx.new(|cx| DraftStore::new(db.clone(), cx));
        cx.run_until_parked();
        let key = DraftKey::GitHub(GitHubDraftKey {
            account: AccountKey::new("github.com", "octocat"),
            repo: RemoteRepo {
                host: "github.com".into(),
                owner: "octocat".into(),
                name: "Hello-World".into(),
            },
            item: DraftItem::Pull(1347),
            slot: DraftSlot::Comment,
        });
        store.update(cx, |store, cx| {
            store.set(key.clone(), Draft::text("half a thought"), cx);
        });
        // The write the timer made failed (as SQLITE_BUSY under a second instance would): its
        // change is handed back.
        store.update(cx, |store, cx| {
            store.save_timer = None;
            store.unsaved.clear();
            store.unsaved_again(vec![(key.clone(), Utc::now())], cx);
        });
        assert!(
            store.read_with(cx, |store, _| store.is_save_scheduled()),
            "a retry is scheduled"
        );
        assert_eq!(db.drafts().unwrap().len(), 0, "nothing written yet");

        cx.executor().advance_clock(MAX_RETRY_DELAY);
        cx.run_until_parked();

        assert_eq!(db.drafts().unwrap().len(), 1, "written by the retry");
        assert!(!store.read_with(cx, |store, _| store.is_save_scheduled()));
    }
}
