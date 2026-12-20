//! [`Uploads`]: the queue of files pasted or dropped into comments, uploaded one at a time to
//! GitHub's attachment service (the request is
//! [`Client::upload_attachment`](lycoris_github::Client::upload_attachment)).
//!
//! - **Off by default.** [`Uploads::start`] refuses while `[uploads] enabled` is false
//!   ([`UploadRefused::Disabled`]), before anything is read or sent: the service is not part
//!   of GitHub's public API.
//! - **github.com only.** A repository on a GitHub Enterprise Server is refused
//!   ([`UploadRefused::File`] with [`UploadError::Unsupported`]) without a request; so are a
//!   file type, size or empty file the service would refuse.
//! - **Account.** Each upload runs with the client of the account the repository is bound to
//!   (`Session::client_for_repo`), resolved when it starts sending.
//! - **Repository id.** The service names the repository by its numeric id, read with
//!   `GET /repos/{owner}/{repo}` once per (account, repository) and kept for the run.
//! - **Queue.** Files upload one after another, in the order started. [`Uploads::cancel`]
//!   drops a queued file, or stops the one sending (its request is abandoned). Nothing is
//!   retried: a failure finishes that file with its [`UploadError`], which reads "… Open on
//!   GitHub to attach.", and the comment keeps its text.
//! - **Events.** [`UploadsEvent::Finished`] reports each file as it ends, so the comment box
//!   can put the Markdown in or say what failed.
//!
//! # Speed
//!
//! The file's bytes arrive as a [`Bytes`] (read off the UI thread by the caller) and are
//! shared, never copied, on their way to the transport. Progress ([`Uploads::progress`]: files
//! and bytes finished of the current batch; the transport takes a body whole, so there is no
//! progress inside one file) asks for a frame at most every [`PROGRESS_INTERVAL`] (4×/s),
//! the last within that interval of the queue's end, and none after it.
//!
//! # Threading
//!
//! A GPUI entity on the UI thread; requests are runtime-agnostic futures.

use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use gpui::{Context, Entity, EventEmitter, Task};
use lycoris_git::RemoteRepo;
use lycoris_github::{ApiError, Attachment, AttachmentFile, Fetched, UploadError};
use lycoris_store::AccountKey;

use super::hovercards::Recent;
use crate::session::Session;
use crate::settings::SettingsModel;

/// How many repository numeric ids are kept in memory for attachment uploads.
const UPLOAD_REPO_ID_CAPACITY: usize = 128;

/// The shortest time between two progress frames: 4 per second.
pub const PROGRESS_INTERVAL: Duration = Duration::from_millis(250);

/// One upload in [`Uploads`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct UploadId(u64);

/// Where an upload stands.
#[derive(Debug, Clone)]
pub enum UploadState {
    /// Waiting for the uploads before it.
    Queued,
    /// Reading the repository's id or sending the file.
    Sending,
    /// Uploaded: [`Attachment::markdown`] goes into the comment.
    Attached(Attachment),
    /// Not uploaded, and not retried; the comment keeps its text.
    Failed(Arc<UploadError>),
    /// Cancelled before it finished.
    Cancelled,
}

impl UploadState {
    /// Whether the upload ended (attached, failed or cancelled).
    pub fn is_finished(&self) -> bool {
        !matches!(self, UploadState::Queued | UploadState::Sending)
    }
}

/// An upload: what it is for and where it stands.
#[derive(Debug, Clone)]
pub struct Upload {
    /// Its id.
    pub id: UploadId,
    /// The repository whose comment it is for.
    pub repo: RemoteRepo,
    /// The file name sent.
    pub name: String,
    /// Its size in bytes.
    pub len: u64,
    /// Where it stands.
    pub state: UploadState,
}

/// The current batch (the uploads since the queue was last idle), for a progress bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UploadProgress {
    /// Files that ended (attached or failed; cancelled ones are left out of both counts).
    pub done_files: usize,
    /// Files in the batch.
    pub total_files: usize,
    /// Bytes of the files that ended.
    pub done_bytes: u64,
    /// Bytes of the batch.
    pub total_bytes: u64,
}

/// Why [`Uploads::start`] did not queue a file.
#[derive(Debug, thiserror::Error)]
pub enum UploadRefused {
    /// `[uploads] enabled` is off.
    #[error("Uploads are off. Turn them on in Settings → Accounts, or open on GitHub to attach.")]
    Disabled,
    /// No account can reach the repository's host.
    #[error("Sign in to {host} to attach files, or open on GitHub to attach.")]
    SignedOut {
        /// The repository's host.
        host: String,
    },
    /// The host or the file is one the service refuses ([`UploadError::Unsupported`], a
    /// type, size or empty file).
    #[error(transparent)]
    File(UploadError),
}

/// What [`Uploads`] reports.
#[derive(Debug, Clone)]
pub enum UploadsEvent {
    /// An upload attached or failed (cancelling reports nothing: the caller asked for it).
    Finished(UploadId),
}

/// An upload waiting or sending, with the bytes it still needs.
struct Pending {
    id: UploadId,
    file: AttachmentFile,
}

/// The queue of attachment uploads (module docs).
pub struct Uploads {
    session: Entity<Session>,
    settings: Entity<SettingsModel>,
    /// Every upload of the current batch, in the order started.
    batch: Vec<Upload>,
    /// The files still to send, first in line first.
    pending: Vec<Pending>,
    /// The upload sending now.
    sending: Option<(UploadId, Task<()>)>,
    /// Repository ids read this run, by account and repository (case-folded), bounded to
    /// [`UPLOAD_REPO_ID_CAPACITY`].
    repository_ids: Recent<(AccountKey, String), u64>,
    next_id: u64,
    /// When the last progress frame was asked for.
    notified_at: Option<Instant>,
    /// The frame owed for changes inside the last [`PROGRESS_INTERVAL`].
    notify_timer: Option<Task<()>>,
}

impl std::fmt::Debug for Uploads {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Uploads")
            .field("batch", &self.batch)
            .field("sending", &self.sending.as_ref().map(|(id, _)| id))
            .finish_non_exhaustive()
    }
}

impl EventEmitter<UploadsEvent> for Uploads {}

impl Uploads {
    /// An empty queue over the session's clients and the settings' `[uploads]` switch.
    pub fn new(session: Entity<Session>, settings: Entity<SettingsModel>) -> Uploads {
        Uploads {
            session,
            settings,
            batch: Vec::new(),
            pending: Vec::new(),
            sending: None,
            repository_ids: Recent::new(UPLOAD_REPO_ID_CAPACITY),
            next_id: 0,
            notified_at: None,
            notify_timer: None,
        }
    }

    /// Whether uploads are turned on (`[uploads] enabled`).
    pub fn enabled(&self, cx: &gpui::App) -> bool {
        self.settings.read(cx).settings().uploads.enabled
    }

    /// Queues `bytes`, named `name`, for a comment in `repo`. Refuses, without reading or
    /// sending anything, while uploads are off, for a GitHub Enterprise Server, without an
    /// account for the host, and for a file the service would refuse (module docs).
    pub fn start(
        &mut self,
        repo: RemoteRepo,
        name: &str,
        bytes: Bytes,
        cx: &mut Context<'_, Self>,
    ) -> Result<UploadId, UploadRefused> {
        if !self.enabled(cx) {
            return Err(UploadRefused::Disabled);
        }
        if repo.host != lycoris_github::GITHUB_COM {
            return Err(UploadRefused::File(UploadError::Unsupported));
        }
        if self.session.read(cx).account_for_repo(&repo).is_none() {
            return Err(UploadRefused::SignedOut { host: repo.host });
        }
        let file = AttachmentFile::new(name, bytes).map_err(UploadRefused::File)?;
        if self.is_idle() {
            // A new batch: what ended before is no longer shown.
            self.batch.clear();
        }
        let id = UploadId(self.next_id);
        self.next_id += 1;
        self.batch.push(Upload {
            id,
            repo,
            name: file.name().to_owned(),
            len: file.len(),
            state: UploadState::Queued,
        });
        self.pending.push(Pending { id, file });
        self.send_next(cx);
        self.changed(cx);
        Ok(id)
    }

    /// Cancels `id`: a queued file is dropped, the one sending is abandoned. Does nothing for
    /// an upload that ended.
    pub fn cancel(&mut self, id: UploadId, cx: &mut Context<'_, Self>) {
        let Some(upload) = self.batch.iter_mut().find(|upload| upload.id == id) else {
            return;
        };
        if upload.state.is_finished() {
            return;
        }
        upload.state = UploadState::Cancelled;
        self.pending.retain(|pending| pending.id != id);
        if self
            .sending
            .as_ref()
            .is_some_and(|(sending, _)| *sending == id)
        {
            self.sending = None;
            self.send_next(cx);
        }
        self.changed(cx);
    }

    /// The uploads of the current batch, in the order started.
    pub fn uploads(&self) -> &[Upload] {
        &self.batch
    }

    /// One upload of the current batch.
    pub fn upload(&self, id: UploadId) -> Option<&Upload> {
        self.batch.iter().find(|upload| upload.id == id)
    }

    /// The current batch's progress, while files are queued or sending.
    pub fn progress(&self) -> Option<UploadProgress> {
        if self.is_idle() {
            return None;
        }
        let counted = self
            .batch
            .iter()
            .filter(|upload| !matches!(upload.state, UploadState::Cancelled));
        let mut progress = UploadProgress {
            done_files: 0,
            total_files: 0,
            done_bytes: 0,
            total_bytes: 0,
        };
        for upload in counted {
            progress.total_files += 1;
            progress.total_bytes += upload.len;
            if upload.state.is_finished() {
                progress.done_files += 1;
                progress.done_bytes += upload.len;
            }
        }
        Some(progress)
    }

    /// Whether nothing is queued or sending.
    pub fn is_idle(&self) -> bool {
        self.sending.is_none() && self.pending.is_empty()
    }

    /// Starts the first queued file unless one is sending.
    fn send_next(&mut self, cx: &mut Context<'_, Self>) {
        if self.sending.is_some() || self.pending.is_empty() {
            return;
        }
        let Pending { id, file } = self.pending.remove(0);
        let Some(upload) = self.batch.iter_mut().find(|upload| upload.id == id) else {
            return;
        };
        upload.state = UploadState::Sending;
        let repo = upload.repo.clone();
        let session = self.session.read(cx);
        let account = session
            .account_for_repo(&repo)
            .map(|account| account.key.clone());
        let client = session.client_for_repo(&repo);
        let (Some(account), Some(client)) = (account, client) else {
            self.finish(id, Err(UploadError::Failed(ApiError::Unauthorized)), cx);
            return;
        };
        let id_key = (account.clone(), repository_key(&repo));
        let known_id = self.repository_ids.peek(&id_key).copied();
        if known_id.is_some() {
            self.repository_ids.touch(&id_key);
        }
        let task = cx.spawn(async move |this, cx| {
            let repository_id = match known_id {
                Some(known) => Ok(known),
                None => match client.repo(&repo.owner, &repo.name, None).await {
                    Ok(Fetched::Fresh { value, .. }) => Ok(value.id),
                    Ok(Fetched::NotModified) => Err(UploadError::Failed(ApiError::NotFound)),
                    Err(error) => Err(UploadError::Failed(error)),
                },
            };
            let result = match repository_id {
                Ok(repository_id) => {
                    let _ = this.update(cx, |this, _| {
                        this.repository_ids.insert(id_key, repository_id);
                    });
                    client.upload_attachment(repository_id, &file).await
                }
                Err(error) => Err(error),
            };
            let _ = this.update(cx, |this, cx| {
                if let Err(UploadError::Failed(error)) = &result {
                    this.session
                        .update(cx, |session, cx| session.report_error(&account, error, cx));
                }
                this.sending = None;
                this.finish(id, result, cx);
            });
        });
        self.sending = Some((id, task));
    }

    /// Ends `id` with `result`, reports it and starts the next file.
    fn finish(
        &mut self,
        id: UploadId,
        result: Result<Attachment, UploadError>,
        cx: &mut Context<'_, Self>,
    ) {
        if let Some(upload) = self.batch.iter_mut().find(|upload| upload.id == id) {
            upload.state = match result {
                Ok(attachment) => UploadState::Attached(attachment),
                Err(error) => UploadState::Failed(Arc::new(error)),
            };
        }
        cx.emit(UploadsEvent::Finished(id));
        self.send_next(cx);
        self.changed(cx);
    }

    /// Asks for a frame for a change: at once when the last was [`PROGRESS_INTERVAL`] ago,
    /// else one frame when the interval is up for every change inside it. The queue's last
    /// change gets its frame the same way, and nothing asks for one after it.
    fn changed(&mut self, cx: &mut Context<'_, Self>) {
        if self.notify_timer.is_some() {
            return;
        }
        let now = cx.background_executor().now();
        let rest = self.notified_at.map_or(Duration::ZERO, |at| {
            PROGRESS_INTERVAL.saturating_sub(now.saturating_duration_since(at))
        });
        if rest.is_zero() {
            self.notified_at = Some(now);
            cx.notify();
            return;
        }
        self.notify_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(rest).await;
            let _ = this.update(cx, |this, cx| {
                this.notify_timer = None;
                this.notified_at = Some(cx.background_executor().now());
                cx.notify();
            });
        }));
    }
}

/// `host/owner/name`, case-folded: the repository's key in the id cache.
fn repository_key(repo: &RemoteRepo) -> String {
    format!("{}/{}/{}", repo.host, repo.owner, repo.name).to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repository_id_cache_evicts_oldest_beyond_capacity() {
        let mut cache: Recent<(AccountKey, String), u64> = Recent::new(UPLOAD_REPO_ID_CAPACITY);
        let account = AccountKey {
            host: "github.com".into(),
            login: "alice".into(),
        };
        for idx in 0..(UPLOAD_REPO_ID_CAPACITY + 25) {
            cache.insert(
                (account.clone(), format!("github.com/o/r-{idx}")),
                idx as u64,
            );
        }
        assert_eq!(cache.len(), UPLOAD_REPO_ID_CAPACITY);
        assert_eq!(
            cache.peek(&(account.clone(), "github.com/o/r-0".to_owned())),
            None
        );
        let last = UPLOAD_REPO_ID_CAPACITY + 24;
        assert_eq!(
            cache.peek(&(account, format!("github.com/o/r-{last}"))),
            Some(&(last as u64))
        );
    }
}
