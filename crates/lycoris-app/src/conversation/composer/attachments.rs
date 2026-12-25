//! Attaching files in the composer: an image pasted from the clipboard or files
//! dropped on the box go to the app's upload queue
//! ([`Uploads`](lycoris_state::Uploads)), and the text gets the Markdown for them.
//!
//! - **Only when it can work.** With `[uploads] enabled` off nothing is read or sent and a
//!   hint under the text says where to turn it on; a repository on a GitHub Enterprise
//!   Server gets the hint that uploads are not available there. Pasted text is never
//!   touched: the text area pastes it as before.
//! - **Placeholder first.** `![Uploading name…]()` goes in at the caret in the frame of
//!   the paste or drop. When the upload ends it becomes the image's Markdown, `![name](url)`
//!   with the name without its extension (a video: its bare address), or it is taken out
//!   again and a notice says "Couldn't upload name. Open on GitHub to attach." with an
//!   "Open on GitHub" button. Whatever was typed meanwhile stays. A placeholder the user
//!   deleted is left deleted.
//! - **Off the UI thread.** A dropped file is checked (type, size) and read on a background
//!   thread; a file GitHub would refuse is never read. The upload itself is the queue's.
//! - **Sending waits.** "Comment" is disabled while a file of this composer is uploading,
//!   so a placeholder is never posted.
//!
//! # The drop target
//!
//! GPUI's own `on_drop` asks whether the element is hovered, and GPUI counts nothing as
//! hovered after a key press until the pointer moves inside the window. A file drag coming
//! from another window is not such a move, so a drop straight after typing (the usual
//! case here: write, switch to the file manager with the keyboard or with the pointer
//! already there, drag) would be ignored. The composer therefore takes the drop itself:
//! its `can_drop` remembers the files of the drag in progress
//! ([`Attachments::remember_drag`]) and [`Composer::drop_target`], an element over the
//! whole box, takes them when the button is released inside it, asking where the pointer
//! is rather than what GPUI counts as hovered.

use std::any::Any;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use bytes::Bytes;
use gpui::{
    App, AppContext as _, ClipboardEntry, Context, DispatchPhase, ExternalPaths, Global,
    HitboxBehavior, ImageFormat, IntoElement, MouseUpEvent, SharedString, Styled as _,
    Subscription, Window, canvas,
};
use lycoris_github::{ATTACHMENT_TYPES, AttachmentKind, GITHUB_COM, UploadError};
use lycoris_state::{
    DraftItem, DraftKey, NewNotice, NoticeAction, NoticeId, UploadId, UploadState, UploadsEvent,
};
use lycoris_ui::text_actions;

use super::Composer;
use crate::notices::{self, HandlerKind};
use crate::{AppState, accounts, github_status};

/// The hint while `[uploads] enabled` is off.
const UPLOADS_OFF: &str = "Turn on uploads in Settings → Accounts";

/// The button on the notice of a failed upload.
const OPEN_ON_GITHUB: &str = "Open on GitHub";

/// How many failed-upload notices keep their page to open; older ones only dismiss.
const MAX_LINKS: usize = 16;

/// The page each failed-upload notice opens.
#[derive(Default)]
struct Links(Vec<(NoticeId, String)>);

impl Global for Links {}

/// Which upload a placeholder stands for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Key {
    /// A dropped file still being read.
    Reading(u64),
    /// A file in the upload queue.
    Upload(UploadId),
}

struct Pending {
    key: Key,
    name: String,
    placeholder: String,
}

/// What the composer keeps for its attachments.
#[derive(Default)]
pub(super) struct Attachments {
    /// The files on their way, each with its placeholder in the text.
    pending: Vec<Pending>,
    /// Why the last paste or drop did nothing; cleared by the next edit.
    hint: Option<SharedString>,
    /// The queue's events, once this composer attached something.
    watching: Option<Subscription>,
    next_read: u64,
    /// The files of the drag over the window right now (module docs, "The drop target").
    dragged: Rc<RefCell<Option<ExternalPaths>>>,
}

impl Attachments {
    /// Whether a file of this composer is still being read or uploaded.
    pub(super) fn busy(&self) -> bool {
        !self.pending.is_empty()
    }

    /// The hint to draw under the text.
    pub(super) fn hint(&self) -> Option<SharedString> {
        self.hint.clone()
    }

    /// Forgets the hint: the user went on writing.
    pub(super) fn clear_hint(&mut self) {
        self.hint = None;
    }

    /// The composer's `can_drop`: remembers the files of the drag in progress for
    /// [`Composer::drop_target`], and forgets them when something else is dragged. GPUI
    /// asks it on every frame of a drag, so it copies the paths only when they changed.
    pub(super) fn remember_drag(&self) -> impl Fn(&dyn Any, &mut Window, &mut App) -> bool + use<> {
        let dragged = self.dragged.clone();
        move |value, _, _| {
            let mut dragged = dragged.borrow_mut();
            match value.downcast_ref::<ExternalPaths>() {
                Some(paths) => {
                    if dragged.as_ref().map(ExternalPaths::paths) != Some(paths.paths()) {
                        *dragged = Some(paths.clone());
                    }
                }
                None => *dragged = None,
            }
            true
        }
    }
}

/// A file to attach.
enum Source {
    /// Bytes already in memory (a pasted image).
    Bytes(Bytes),
    /// A file on disk (dropped, or copied in a file manager).
    Path(PathBuf),
}

impl Composer {
    /// Ctrl+V, seen before the text area: a clipboard holding an image or files (and no
    /// text) is attached; anything else is left for the text area to paste.
    pub fn on_paste(
        &mut self,
        _: &text_actions::Paste,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(item) = cx.read_from_clipboard() else {
            return;
        };
        let mut files = Vec::new();
        for entry in item.entries() {
            match entry {
                ClipboardEntry::String(_) => return,
                ClipboardEntry::Image(image) => files.push((
                    format!("image.{}", extension(image.format)),
                    Source::Bytes(Bytes::from(image.bytes.clone())),
                )),
                ClipboardEntry::ExternalPaths(paths) => files.extend(named(paths)),
            }
        }
        if files.is_empty() {
            return;
        }
        cx.stop_propagation();
        self.attach(files, window, cx);
    }

    /// Files dropped on the composer.
    fn on_drop_files(
        &mut self,
        paths: &ExternalPaths,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.attach(named(paths), window, cx);
    }

    /// The element that takes files dropped anywhere on the composer (module docs, "The
    /// drop target"). It lies over the whole box and blocks nothing under it.
    pub(super) fn drop_target(&self, cx: &mut Context<'_, Self>) -> impl IntoElement + use<> {
        let composer = cx.weak_entity();
        let dragged = self.attachments.dragged.clone();
        canvas(
            |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
            move |_, hitbox, window, _| {
                window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                    if phase != DispatchPhase::Bubble
                        || !cx.has_active_drag()
                        || !hitbox.is_hovered_at(event.position, window)
                    {
                        return;
                    }
                    let Some(paths) = dragged.borrow_mut().take() else {
                        return;
                    };
                    // The drop is this composer's: nothing behind it adds the files as
                    // repositories.
                    cx.stop_active_drag(window);
                    cx.stop_propagation();
                    let _ = composer.update(cx, |composer, cx| {
                        composer.on_drop_files(&paths, window, cx);
                    });
                });
            },
        )
        .absolute()
        .inset_0()
    }

    /// Puts a placeholder in for each file and starts it, or says why not (module docs).
    fn attach(
        &mut self,
        files: Vec<(String, Source)>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.locked.is_some() {
            return;
        }
        let Some(uploads) = accounts::uploads(cx) else {
            return;
        };
        if !uploads.read(cx).enabled(cx) {
            self.attachments.hint = Some(UPLOADS_OFF.into());
            cx.notify();
            return;
        }
        if self.repo.host != GITHUB_COM {
            self.attachments.hint = Some(UploadError::Unsupported.to_string().into());
            cx.notify();
            return;
        }
        self.attachments.hint = None;
        if self.attachments.watching.is_none() {
            self.attachments.watching = Some(cx.subscribe_in(
                &uploads,
                window,
                |this, _, UploadsEvent::Finished(id), window, cx| {
                    this.upload_finished(*id, window, cx);
                },
            ));
        }
        let count = files.len();
        for (index, (name, source)) in files.into_iter().enumerate() {
            let placeholder = format!("![Uploading {name}…]()");
            // Several files stand on lines of their own.
            let separator = if index + 1 < count { "\n" } else { "" };
            self.insert_at_caret(&format!("{placeholder}{separator}"), window, cx);
            match source {
                Source::Bytes(bytes) => self.start_upload(name, placeholder, bytes, window, cx),
                Source::Path(path) => self.read_then_upload(name, placeholder, path, window, cx),
            }
        }
    }

    /// Checks and reads a dropped file on a background thread, then queues it.
    fn read_then_upload(
        &mut self,
        name: String,
        placeholder: String,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let token = self.attachments.next_read;
        self.attachments.next_read += 1;
        self.attachments.pending.push(Pending {
            key: Key::Reading(token),
            name: name.clone(),
            placeholder,
        });
        let read = cx.background_spawn(async move { read_file(&name, &path) });
        cx.spawn_in(window, async move |this, cx| {
            let read = read.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let Some(at) = this
                    .attachments
                    .pending
                    .iter()
                    .position(|pending| pending.key == Key::Reading(token))
                else {
                    return;
                };
                let Pending {
                    name, placeholder, ..
                } = this.attachments.pending.remove(at);
                match read {
                    Ok(bytes) => this.start_upload(name, placeholder, bytes, window, cx),
                    Err(reason) => this.upload_failed(&name, &placeholder, &reason, window, cx),
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// Hands `bytes` to the upload queue; a refusal ends the file at once.
    fn start_upload(
        &mut self,
        name: String,
        placeholder: String,
        bytes: Bytes,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(uploads) = accounts::uploads(cx) else {
            return;
        };
        let repo = self.repo.clone();
        let started = uploads.update(cx, |uploads, cx| uploads.start(repo, &name, bytes, cx));
        match started {
            Ok(id) => self.attachments.pending.push(Pending {
                key: Key::Upload(id),
                name,
                placeholder,
            }),
            Err(refused) => {
                self.upload_failed(&name, &placeholder, &refused.to_string(), window, cx);
            }
        }
        cx.notify();
    }

    /// An upload of the queue ended: when it is one of this composer's, its placeholder
    /// becomes the Markdown, or goes.
    fn upload_finished(&mut self, id: UploadId, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(at) = self
            .attachments
            .pending
            .iter()
            .position(|pending| pending.key == Key::Upload(id))
        else {
            return;
        };
        let Pending {
            name, placeholder, ..
        } = self.attachments.pending.remove(at);
        let state = accounts::uploads(cx).and_then(|uploads| {
            uploads
                .read(cx)
                .upload(id)
                .map(|upload| upload.state.clone())
        });
        match state {
            Some(UploadState::Attached(attachment)) => {
                self.replace_placeholder(&placeholder, &attachment.markdown(), window, cx);
            }
            Some(UploadState::Failed(error)) => {
                self.upload_failed(&name, &placeholder, &error.to_string(), window, cx);
            }
            _ => {
                self.replace_placeholder(&placeholder, "", window, cx);
            }
        }
        cx.notify();
    }

    /// Takes the placeholder out and posts the notice with "Open on GitHub"; `reason` is
    /// its detail.
    fn upload_failed(
        &mut self,
        name: &str,
        placeholder: &str,
        reason: &str,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.replace_placeholder(placeholder, "", window, cx);
        if cx.try_global::<AppState>().is_none() {
            return;
        }
        notices::register(
            HandlerKind::Custom(OPEN_ON_GITHUB.into()),
            |notice, _, _, cx| {
                let url = cx.try_global::<Links>().and_then(|links| {
                    links
                        .0
                        .iter()
                        .find(|(id, _)| *id == notice.id)
                        .map(|(_, url)| url.clone())
                });
                if let Some(url) = url {
                    github_status::open_web(&url, cx);
                }
                let notices = AppState::global(cx).notices.clone();
                notices.update(cx, |notices, cx| notices.dismiss(notice.id, cx));
            },
            cx,
        );
        let id = notices::post(
            NewNotice::error(format!("Couldn't upload {name}. Open on GitHub to attach."))
                .detail(reason.to_owned())
                .action(NoticeAction::Custom(OPEN_ON_GITHUB.into())),
            cx,
        );
        let url = self.web_url();
        let links = cx.default_global::<Links>();
        links.0.retain(|(known, _)| *known != id);
        links.0.push((id, url));
        if links.0.len() > MAX_LINKS {
            links.0.remove(0);
        }
    }

    /// Replaces the first `placeholder` in the text with `with` as one undo step, keeping
    /// the caret where the user has it. Does nothing when the placeholder is gone.
    fn replace_placeholder(
        &mut self,
        placeholder: &str,
        with: &str,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.editor.update(cx, |editor, cx| {
            let Some(start) = editor.text().find(placeholder) else {
                return;
            };
            let range = start..start + placeholder.len();
            let selection = editor.selection();
            let moved = |offset: usize| {
                if offset >= range.end {
                    offset - placeholder.len() + with.len()
                } else if offset > range.start {
                    range.start + with.len()
                } else {
                    offset
                }
            };
            let selection = moved(selection.start)..moved(selection.end);
            editor.replace_range(range, with, selection, window, cx);
        });
    }

    /// The conversation's page on GitHub, where a file can be attached by hand: the pull
    /// request or issue when the composer knows it, else the repository.
    fn web_url(&self) -> String {
        let repo = format!(
            "https://{}/{}/{}",
            self.repo.host, self.repo.owner, self.repo.name
        );
        match &self.draft {
            Some(DraftKey::GitHub(key)) => match &key.item {
                DraftItem::Pull(number) => format!("{repo}/pull/{number}"),
                DraftItem::Issue(number) => format!("{repo}/issues/{number}"),
                DraftItem::NewIssue => format!("{repo}/issues/new"),
                DraftItem::NewPull { .. } => format!("{repo}/compare"),
                DraftItem::NewRelease | DraftItem::Release(_) => format!("{repo}/releases"),
            },
            _ => repo,
        }
    }
}

/// The dropped paths with the names their files are sent under.
fn named(paths: &ExternalPaths) -> Vec<(String, Source)> {
    paths
        .paths()
        .iter()
        .map(|path| {
            let name = path.file_name().map_or_else(
                || path.to_string_lossy().into_owned(),
                |name| name.to_string_lossy().into_owned(),
            );
            (name, Source::Path(path.clone()))
        })
        .collect()
}

/// The file extension GitHub knows a pasted image of `format` by. Formats it does not take
/// keep their own extension and are refused by the queue with its own sentence.
fn extension(format: ImageFormat) -> &'static str {
    match format {
        ImageFormat::Png => "png",
        ImageFormat::Jpeg => "jpg",
        ImageFormat::Webp => "webp",
        ImageFormat::Gif => "gif",
        ImageFormat::Svg => "svg",
        ImageFormat::Bmp => "bmp",
        ImageFormat::Tiff => "tiff",
        ImageFormat::Ico => "ico",
        ImageFormat::Pnm => "pnm",
    }
}

/// Reads `path` for uploading as `name`, after checking what can be checked without
/// reading it: that it is a file of a type and size GitHub takes. The error is the
/// sentence shown to the user. Runs on a background thread.
fn read_file(name: &str, path: &Path) -> Result<Bytes, String> {
    let unreadable = |error: std::io::Error| {
        tracing::debug!(%error, "a dropped file could not be read");
        format!("{name} couldn't be read.")
    };
    let metadata = std::fs::metadata(path).map_err(unreadable)?;
    if !metadata.is_file() {
        return Err(format!("{name} isn't a file."));
    }
    check(name, metadata.len()).map_err(|error| error.to_string())?;
    std::fs::read(path).map(Bytes::from).map_err(unreadable)
}

/// What the upload service would say to a file named `name` of `len` bytes, from its name
/// and size alone (the same rules as `AttachmentFile::new`).
fn check(name: &str, len: u64) -> Result<(), UploadError> {
    let extension = name
        .rsplit_once('.')
        .map_or_else(String::new, |(_, extension)| extension.to_ascii_lowercase());
    let Some(&(_, content_type)) = ATTACHMENT_TYPES
        .iter()
        .find(|(known, _)| *known == extension)
    else {
        return Err(UploadError::UnsupportedType {
            name: name.to_owned(),
        });
    };
    let kind = if content_type.starts_with("video/") {
        AttachmentKind::Video
    } else {
        AttachmentKind::Image
    };
    if len == 0 {
        return Err(UploadError::Empty {
            name: name.to_owned(),
        });
    }
    if len > kind.max_bytes() {
        return Err(UploadError::TooLarge {
            name: name.to_owned(),
            kind,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use lycoris_github::{MAX_UPLOAD_IMAGE_BYTES, MAX_UPLOAD_VIDEO_BYTES};

    use super::*;

    #[test]
    fn a_file_github_would_refuse_is_known_from_its_name_and_size() {
        assert!(check("shot.PNG", 10).is_ok());
        assert!(check("clip.mp4", MAX_UPLOAD_VIDEO_BYTES).is_ok());
        assert!(matches!(
            check("notes.txt", 10),
            Err(UploadError::UnsupportedType { .. })
        ));
        assert!(matches!(
            check("no-extension", 10),
            Err(UploadError::UnsupportedType { .. })
        ));
        assert!(matches!(
            check("shot.png", 0),
            Err(UploadError::Empty { .. })
        ));
        assert!(matches!(
            check("shot.png", MAX_UPLOAD_IMAGE_BYTES + 1),
            Err(UploadError::TooLarge {
                kind: AttachmentKind::Image,
                ..
            })
        ));
        assert!(matches!(
            check("clip.mov", MAX_UPLOAD_VIDEO_BYTES + 1),
            Err(UploadError::TooLarge {
                kind: AttachmentKind::Video,
                ..
            })
        ));
    }

    #[test]
    fn a_folder_or_a_missing_file_is_refused_without_a_panic() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            read_file("shots", dir.path()).unwrap_err(),
            "shots isn't a file."
        );
        assert_eq!(
            read_file("gone.png", &dir.path().join("gone.png")).unwrap_err(),
            "gone.png couldn't be read."
        );
        let file = dir.path().join("shot.png");
        std::fs::write(&file, b"\x89PNG").unwrap();
        assert_eq!(read_file("shot.png", &file).unwrap().as_ref(), b"\x89PNG");
    }
}
