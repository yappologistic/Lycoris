//! Attaching an image or video to a comment: [`Client::upload_attachment`].
//!
//! github.com stores a file pasted into a comment on its attachment service and the comment
//! links to it. The service is not part of GitHub's public REST API: this follows the GitHub
//! CLI, which uses it for `--attach` (`cli/cli` `internal/attachments/client.go` and
//! `userasset.go` at commit `a2e5290fb623f189fd78b631d755e295a454ee42`, 2026-12-04), and it may
//! stop working at any time, which is why the app keeps uploads off until turned on and keeps
//! the typed text on any failure.
//!
//! - **Request.** `POST https://uploads.github.com/user-attachments/assets?name=<file name>
//!   &content_type=<type>&repository_id=<id>`, the file's bytes as the body with
//!   `Content-Type: application/octet-stream`, `Accept: application/vnd.github+json` and the
//!   token. The answer is `{"url": "<asset URL>"}`; an empty URL is a failure.
//! - **Repository.** `repository_id` is the numeric id of `GET /repos/{owner}/{repo}`
//!   ([`Repo::id`](crate::Repo)); the caller reads it once and keeps it.
//! - **Limits, checked before anything is sent** (as gh checks them): the types in
//!   [`ATTACHMENT_TYPES`] by file extension, images at most [`MAX_UPLOAD_IMAGE_BYTES`] (10 MiB),
//!   videos at most [`MAX_UPLOAD_VIDEO_BYTES`] (100 MiB), no empty file.
//! - **Hosts.** github.com only: an Enterprise Server is refused with
//!   [`UploadError::Unsupported`] before any request (gh: "attaching files is not supported
//!   on GitHub Enterprise Server").
//! - **Answers** (gh's `uploadError`): 404 means no write access to the repository, 422 carries
//!   GitHub's message, 429 may carry `Retry-After`. Every server or network failure reads
//!   "… Open on GitHub to attach." ([`UploadError`]), and nothing is retried here.
//!
//! The body is a [`Bytes`], shared rather than copied on its way to the transport.

use std::time::Duration;

use bytes::Bytes;
use http::{Method, StatusCode};
use serde::Deserialize;

use crate::client::Client;
use crate::error::ApiError;

/// The largest image gh uploads: 10 MiB.
pub const MAX_UPLOAD_IMAGE_BYTES: u64 = 10 * 1024 * 1024;

/// The largest video gh uploads: 100 MiB.
pub const MAX_UPLOAD_VIDEO_BYTES: u64 = 100 * 1024 * 1024;

/// The file types the attachment service takes, by lowercase extension, with the
/// `content_type` sent for each (gh's `contentTypes`).
pub const ATTACHMENT_TYPES: [(&str, &str); 9] = [
    ("png", "image/png"),
    ("jpg", "image/jpeg"),
    ("jpeg", "image/jpeg"),
    ("gif", "image/gif"),
    ("webp", "image/webp"),
    ("svg", "image/svg+xml"),
    ("mp4", "video/mp4"),
    ("mov", "video/quicktime"),
    ("webm", "video/webm"),
];

const ROUTE: &str = "POST /user-attachments/assets";

/// What a file attaches as: an image (`![alt](url)`) or a video (the bare URL, which GitHub
/// renders as a player).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttachmentKind {
    /// PNG, JPEG, GIF, `WebP` or SVG.
    Image,
    /// MP4, MOV or `WebM`.
    Video,
}

impl AttachmentKind {
    /// The largest file of this kind.
    pub fn max_bytes(self) -> u64 {
        match self {
            AttachmentKind::Image => MAX_UPLOAD_IMAGE_BYTES,
            AttachmentKind::Video => MAX_UPLOAD_VIDEO_BYTES,
        }
    }
}

/// A file ready to upload: its name, the type sent for it and its bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachmentFile {
    name: String,
    content_type: &'static str,
    kind: AttachmentKind,
    bytes: Bytes,
}

impl AttachmentFile {
    /// Checks `name` (only its last path component is kept, as gh sends `filepath.Base`) and
    /// `bytes` against the service's limits; the type comes from the extension.
    pub fn new(name: &str, bytes: Bytes) -> Result<AttachmentFile, UploadError> {
        let name = name.rsplit(['/', '\\']).next().unwrap_or(name).to_owned();
        let extension = name
            .rsplit_once('.')
            .map_or_else(String::new, |(_, extension)| extension.to_ascii_lowercase());
        let Some(&(_, content_type)) = ATTACHMENT_TYPES
            .iter()
            .find(|(known, _)| *known == extension)
        else {
            return Err(UploadError::UnsupportedType { name });
        };
        let kind = if content_type.starts_with("video/") {
            AttachmentKind::Video
        } else {
            AttachmentKind::Image
        };
        if bytes.is_empty() {
            return Err(UploadError::Empty { name });
        }
        let len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        if len > kind.max_bytes() {
            return Err(UploadError::TooLarge { name, kind });
        }
        Ok(AttachmentFile {
            name,
            content_type,
            kind,
            bytes,
        })
    }

    /// The file name sent (no directories).
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The `content_type` sent.
    pub fn content_type(&self) -> &'static str {
        self.content_type
    }

    /// Image or video.
    pub fn kind(&self) -> AttachmentKind {
        self.kind
    }

    /// The file's size in bytes.
    pub fn len(&self) -> u64 {
        u64::try_from(self.bytes.len()).unwrap_or(u64::MAX)
    }

    /// Never true: an empty file is refused by [`AttachmentFile::new`].
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }
}

/// An uploaded file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attachment {
    /// The asset URL the comment links to.
    pub url: String,
    /// Image or video.
    pub kind: AttachmentKind,
    /// The file name it was uploaded as.
    pub name: String,
}

impl Attachment {
    /// The Markdown that shows it in a comment: an image with its file name (without the
    /// extension, dots as spaces) as the alt text, escaped so it stays one image; a video as
    /// its bare URL (gh's `markdown`).
    pub fn markdown(&self) -> String {
        match self.kind {
            AttachmentKind::Video => self.url.clone(),
            AttachmentKind::Image => {
                let stem = self
                    .name
                    .rsplit_once('.')
                    .map_or(self.name.as_str(), |(stem, _)| stem);
                let mut alt = String::with_capacity(stem.len());
                for c in stem.chars() {
                    match c {
                        '\\' | '[' | ']' => {
                            alt.push('\\');
                            alt.push(c);
                        }
                        '.' | '\n' | '\r' => alt.push(' '),
                        _ => alt.push(c),
                    }
                }
                format!("![{alt}]({})", self.url)
            }
        }
    }
}

/// Why a file was not attached. Each reads as one sentence for the comment box; the ones the
/// server or network caused end in "Open on GitHub to attach." so the user can finish there.
#[derive(Debug, thiserror::Error)]
pub enum UploadError {
    /// The host is a GitHub Enterprise Server, which has no attachment service Lycoris uses.
    #[error("Uploads aren't available on GitHub Enterprise Server. Open on GitHub to attach.")]
    Unsupported,
    /// Not one of [`ATTACHMENT_TYPES`].
    #[error(
        "{name} isn't an image or video GitHub takes (PNG, JPEG, GIF, WebP, SVG, MP4, MOV, WebM)."
    )]
    UnsupportedType {
        /// The file name.
        name: String,
    },
    /// An empty file.
    #[error("{name} is empty.")]
    Empty {
        /// The file name.
        name: String,
    },
    /// Larger than [`AttachmentKind::max_bytes`].
    #[error("{name} is too large: {} can be at most {} MB.", kind_plural(*.kind), .kind.max_bytes() / (1024 * 1024))]
    TooLarge {
        /// The file name.
        name: String,
        /// Image or video.
        kind: AttachmentKind,
    },
    /// 404: the token cannot write to the repository.
    #[error("Attaching files needs write access to the repository. Open on GitHub to attach.")]
    NoWriteAccess,
    /// 422: GitHub refused the file, in its words.
    #[error("GitHub refused the file{}. Open on GitHub to attach.", message.as_deref().map_or_else(String::new, |message| format!(": {message}")))]
    Refused {
        /// GitHub's message, when it sent one.
        message: Option<String>,
    },
    /// 429, or a rate limit the scheduler is waiting out.
    #[error("GitHub is limiting uploads right now. Open on GitHub to attach.")]
    RateLimited {
        /// `Retry-After`, when GitHub sent one.
        retry_after: Option<Duration>,
    },
    /// Any other failure: another status, a timeout, no connection, an answer without a URL.
    #[error("Couldn't upload the file. Open on GitHub to attach.")]
    Failed(#[source] ApiError),
}

fn kind_plural(kind: AttachmentKind) -> &'static str {
    match kind {
        AttachmentKind::Image => "images",
        AttachmentKind::Video => "videos",
    }
}

#[derive(Deserialize)]
struct UploadedAsset {
    #[serde(default)]
    url: String,
}

impl Client {
    /// Uploads `file` to the attachment service for the repository with the numeric id
    /// `repository_id` (module docs). github.com only: any other host is
    /// [`UploadError::Unsupported`] without a request. Not retried.
    pub async fn upload_attachment(
        &self,
        repository_id: u64,
        file: &AttachmentFile,
    ) -> Result<Attachment, UploadError> {
        if !self.host().is_github_com() {
            return Err(UploadError::Unsupported);
        }
        let Some(mut url) = self.host().uploads(&["user-attachments", "assets"]) else {
            return Err(UploadError::Unsupported);
        };
        url.query_pairs_mut()
            .append_pair("name", &file.name)
            .append_pair("content_type", file.content_type)
            .append_pair("repository_id", &repository_id.to_string());
        let request = self
            .request(Method::POST, url, ROUTE)
            .map_err(UploadError::Failed)?
            .body("application/octet-stream", file.bytes.clone());
        let response = self.send(request).await.map_err(|error| match error {
            ApiError::RateLimited { .. } => UploadError::RateLimited { retry_after: None },
            other => UploadError::Failed(other),
        })?;
        match response.status {
            status if status.is_success() => {}
            StatusCode::NOT_FOUND => return Err(UploadError::NoWriteAccess),
            StatusCode::UNPROCESSABLE_ENTITY => {
                let message = match crate::error::from_response(&response) {
                    ApiError::Validation { messages } if !messages.is_empty() => {
                        Some(messages.join("; "))
                    }
                    ApiError::Http { message, .. } => message,
                    _ => None,
                };
                return Err(UploadError::Refused { message });
            }
            StatusCode::TOO_MANY_REQUESTS => {
                let retry_after = response
                    .headers
                    .get("retry-after")
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| value.trim().parse().ok())
                    .map(Duration::from_secs);
                return Err(UploadError::RateLimited { retry_after });
            }
            _ => {
                return Err(UploadError::Failed(crate::error::from_response(&response)));
            }
        }
        let asset: UploadedAsset = serde_json::from_slice(&response.body).map_err(|error| {
            UploadError::Failed(ApiError::Decode {
                route: ROUTE,
                source: error,
            })
        })?;
        if asset.url.is_empty() {
            return Err(UploadError::Failed(ApiError::Http {
                status: response.status,
                message: Some("the server returned no asset URL".to_owned()),
            }));
        }
        Ok(Attachment {
            url: asset.url,
            kind: file.kind,
            name: file.name.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;

    use super::{
        Attachment, AttachmentFile, AttachmentKind, MAX_UPLOAD_IMAGE_BYTES, MAX_UPLOAD_VIDEO_BYTES,
        UploadError,
    };

    fn bytes(len: u64) -> Bytes {
        Bytes::from(vec![1_u8; usize::try_from(len).unwrap()])
    }

    #[test]
    fn the_type_comes_from_the_extension_and_only_the_file_name_is_kept() {
        let file = AttachmentFile::new("/home/someone/shots/Screen Shot.PNG", bytes(3)).unwrap();
        assert_eq!(file.name(), "Screen Shot.PNG");
        assert_eq!(file.content_type(), "image/png");
        assert_eq!(file.kind(), AttachmentKind::Image);
        for (name, content_type) in [
            ("a.jpg", "image/jpeg"),
            ("a.jpeg", "image/jpeg"),
            ("a.gif", "image/gif"),
            ("a.webp", "image/webp"),
            ("a.svg", "image/svg+xml"),
            ("a.mp4", "video/mp4"),
            ("a.mov", "video/quicktime"),
            ("a.webm", "video/webm"),
        ] {
            assert_eq!(
                AttachmentFile::new(name, bytes(1)).unwrap().content_type(),
                content_type
            );
        }
        for name in ["notes.txt", "archive.zip", "no-extension", "image.png.exe"] {
            assert!(
                matches!(
                    AttachmentFile::new(name, bytes(1)),
                    Err(UploadError::UnsupportedType { .. })
                ),
                "{name}"
            );
        }
    }

    #[test]
    fn sizes_are_checked_as_gh_checks_them() {
        assert!(AttachmentFile::new("a.png", bytes(MAX_UPLOAD_IMAGE_BYTES)).is_ok());
        let error = AttachmentFile::new("a.png", bytes(MAX_UPLOAD_IMAGE_BYTES + 1)).unwrap_err();
        assert_eq!(
            error.to_string(),
            "a.png is too large: images can be at most 10 MB."
        );
        assert!(AttachmentFile::new("a.mp4", bytes(MAX_UPLOAD_IMAGE_BYTES + 1)).is_ok());
        assert!(matches!(
            AttachmentFile::new("a.webm", bytes(MAX_UPLOAD_VIDEO_BYTES + 1)),
            Err(UploadError::TooLarge {
                kind: AttachmentKind::Video,
                ..
            })
        ));
        assert!(matches!(
            AttachmentFile::new("a.gif", Bytes::new()),
            Err(UploadError::Empty { .. })
        ));
    }

    #[test]
    fn markdown_keeps_an_image_one_image_and_a_video_a_bare_link() {
        let image = Attachment {
            url: "https://github.com/user-attachments/assets/1".to_owned(),
            kind: AttachmentKind::Image,
            name: "build [log].v2.png".to_owned(),
        };
        assert_eq!(
            image.markdown(),
            r"![build \[log\] v2](https://github.com/user-attachments/assets/1)"
        );
        let video = Attachment {
            url: "https://github.com/user-attachments/assets/2".to_owned(),
            kind: AttachmentKind::Video,
            name: "demo.mp4".to_owned(),
        };
        assert_eq!(
            video.markdown(),
            "https://github.com/user-attachments/assets/2"
        );
    }
}
