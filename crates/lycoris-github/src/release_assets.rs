//! The files uploaded to a release, over REST: listing them ([`Client::release_assets`]),
//! uploading one ([`Client::upload_release_asset`]), downloading one
//! ([`Client::download_release_asset`]) and deleting one ([`Client::delete_release_asset`]).
//!
//! The endpoints are those of the "release assets" page of GitHub's REST reference.
//!
//! - **Upload.** `POST <uploads host>/repos/{owner}/{repo}/releases/{id}/assets?name=<name>`
//!   with the file as the body. The uploads host is worked out from the [`Host`](crate::Host)
//!   (`uploads.github.com`, or `/api/uploads` on an Enterprise Server), never read from an
//!   answer, and a redirect is not followed, so the token and the file go nowhere else.
//! - **Rules, checked before anything is sent** ([`AssetFile::new`]): a file has a name, is
//!   not empty and is under [`MAX_ASSET_BYTES`] (2 GiB). GitHub refuses a second file of the
//!   same name ([`AssetError::NameTaken`]), and may rename a file: the answer's
//!   [`StoredAsset::name`] is the name it kept.
//! - **Unfinished uploads.** An upload that breaks off may leave an entry with no content,
//!   whose state is not `uploaded` and whose name is taken. [`Client::settle_asset`] removes
//!   it, and finds the file whose upload arrived although its answer did not.
//! - **Download.** `GET …/releases/assets/{id}` with `Accept: application/octet-stream`, which
//!   works for private repositories and drafts; the storage host it redirects to never sees
//!   the token (`redirected_download` module docs).
//! - **Names.** An asset's name is what somebody typed. [`safe_file_name`] makes a file name
//!   of it that stays in the folder it is saved in and is not hidden.

use http::{Method, StatusCode};
use serde::Deserialize;

use crate::client::{Client, Fetched, FromBody, decode};
use crate::error::{self, ApiError};
use crate::redirected_download::Routes;
use crate::releases::ReleaseId;
use crate::repos::{PER_PAGE, RepoRef};
use crate::transport::{DownloadProgressFn, DownloadSink, UploadProgressFn, UploadSource};

/// "Each file included in a release must be under 2 GiB" (GitHub's "About releases" page):
/// the first size that is refused.
pub const MAX_ASSET_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// Pages of 100 assets read at most: GitHub keeps up to 1,000 on one release.
const MAX_ASSET_PAGES: usize = 10;

/// The longest file name [`safe_file_name`] gives, in bytes: room for ` (12)` and a part
/// file's additions under the usual limit of 255.
const MAX_FILE_NAME_BYTES: usize = 200;

const LIST_ROUTE: &str = "GET /repos/{owner}/{repo}/releases/{release_id}/assets";
const UPLOAD_ROUTE: &str = "POST /repos/{owner}/{repo}/releases/{release_id}/assets";
const DELETE_ROUTE: &str = "DELETE /repos/{owner}/{repo}/releases/assets/{asset_id}";
const DOWNLOAD: Routes = Routes {
    api: "GET /repos/{owner}/{repo}/releases/assets/{asset_id}",
    storage: "GET <release file>",
    accept: Some("application/octet-stream"),
};

/// An asset's REST id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[serde(transparent)]
pub struct AssetId(pub u64);

/// A file as GitHub keeps it on a release.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct StoredAsset {
    /// Its id.
    pub id: AssetId,
    /// Its name; GitHub replaces characters it does not take, so it may differ from the name
    /// uploaded.
    pub name: String,
    /// Its size in bytes.
    pub size: u64,
    /// `uploaded` once whole.
    state: String,
}

impl StoredAsset {
    /// Whether the file arrived whole (rather than being the empty entry a broken upload
    /// leaves).
    pub fn is_whole(&self) -> bool {
        self.state == "uploaded"
    }
}

/// The pages of the list as [`Client::paged_fetched`] gathers them.
struct AssetPages(Vec<StoredAsset>);

impl FromBody for AssetPages {
    fn from_body(body: &[u8]) -> Result<AssetPages, ApiError> {
        let pages: Vec<Vec<StoredAsset>> = decode(LIST_ROUTE, body)?;
        Ok(AssetPages(pages.into_iter().flatten().collect()))
    }
}

/// A file ready to upload: its name, media type and size, checked against GitHub's rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetFile {
    name: String,
    content_type: &'static str,
    size: u64,
}

impl AssetFile {
    /// The file `name` of `size` bytes, or which of GitHub's rules it breaks.
    pub fn new(name: &str, size: u64) -> Result<AssetFile, AssetError> {
        let name = name.rsplit('/').next().unwrap_or(name).to_owned();
        if name.trim().is_empty() {
            return Err(AssetError::NoName);
        }
        if size == 0 {
            return Err(AssetError::Empty { name });
        }
        if size >= MAX_ASSET_BYTES {
            return Err(AssetError::TooLarge { name });
        }
        Ok(AssetFile {
            content_type: content_type(&name),
            name,
            size,
        })
    }

    /// The name sent.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Whether `stored` is a name GitHub would keep this file under: its own, or the one it
    /// makes of a name with spaces or other special characters.
    pub fn is_kept_as(&self, stored: &str) -> bool {
        stored == self.name || stored == kept_name(&self.name)
    }

    /// The size in bytes, which is exactly what is sent.
    pub fn size(&self) -> u64 {
        self.size
    }

    /// The media type sent, from the extension; `application/octet-stream` when unknown.
    pub fn content_type(&self) -> &'static str {
        self.content_type
    }
}

/// The name GitHub gives a file called `name`: each run of characters other than letters,
/// digits, `-`, `_`, `+` and `@` is one dot, with none at the ends ("My App (1).zip" is
/// `My.App.1.zip`), and `default` stands for a missing stem. GitHub turns accented letters
/// into plain ones, which this does not follow.
fn kept_name(name: &str) -> String {
    let special = |c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '+' | '@'));
    let parts: Vec<&str> = name
        .split(special)
        .filter(|part| !part.is_empty())
        .collect();
    let kept = parts.join(".");
    if name.starts_with('.') || (kept != name && !kept.contains('.')) {
        format!("default.{kept}")
    } else {
        kept
    }
}

/// The media type of a file by its extension: the kinds people attach to releases.
fn content_type(name: &str) -> &'static str {
    let extension = name
        .rsplit_once('.')
        .map_or_else(String::new, |(_, extension)| extension.to_ascii_lowercase());
    match extension.as_str() {
        "zip" => "application/zip",
        "gz" | "tgz" => "application/gzip",
        "xz" | "txz" => "application/x-xz",
        "zst" => "application/zstd",
        "bz2" => "application/x-bzip2",
        "tar" => "application/x-tar",
        "7z" => "application/x-7z-compressed",
        "deb" => "application/vnd.debian.binary-package",
        "rpm" => "application/x-rpm",
        "jar" => "application/java-archive",
        "json" => "application/json",
        "pdf" => "application/pdf",
        "asc" => "application/pgp-signature",
        "txt" | "sha256" | "sha512" => "text/plain",
        "md" => "text/markdown",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "svg" => "image/svg+xml",
        _ => "application/octet-stream",
    }
}

/// Why a file is not on the release, each as one sentence.
#[derive(Debug, thiserror::Error)]
pub enum AssetError {
    /// The file has no name to upload it under.
    #[error("This file has no name to upload it under.")]
    NoName,
    /// GitHub takes no empty file.
    #[error("{name} is empty, and GitHub takes no empty files.")]
    Empty {
        /// The file name.
        name: String,
    },
    /// [`MAX_ASSET_BYTES`] or more.
    #[error("{name} is too large: a release file must be smaller than 2 GiB.")]
    TooLarge {
        /// The file name.
        name: String,
    },
    /// The release has a file of this name.
    #[error(
        "This release already has a file named {name}. Remove that one first, or rename this file."
    )]
    NameTaken {
        /// The file name.
        name: String,
    },
    /// The token may not write to the repository, or the release is gone.
    #[error(
        "GitHub didn't take the file: uploading needs write access, and the release must still exist."
    )]
    NoWriteAccess,
    /// The upload address answered with a redirect, which is not followed.
    #[error(
        "The repository seems to have moved on GitHub. Update the remote's address, then try again."
    )]
    Moved,
    /// The local file could not be read to its end as it was when the upload began.
    #[error("{0}")]
    Unreadable(String),
    /// Anything else.
    #[error("{}", failed(.0))]
    Failed(#[source] ApiError),
}

/// A failure that is not about the file itself, in plain words.
fn failed(error: &ApiError) -> String {
    match error {
        ApiError::Unauthorized => "Your sign-in is no longer valid. Sign in again.".to_owned(),
        ApiError::SsoRequired { .. } => {
            "Single sign-on is required for this organization.".to_owned()
        }
        ApiError::RateLimited { .. } => {
            "GitHub is limiting requests right now. Try again later.".to_owned()
        }
        ApiError::Validation { messages } if !messages.is_empty() => {
            format!("GitHub refused the file: {}", messages.join("; "))
        }
        ApiError::Http { status, .. } if status.is_server_error() => {
            "GitHub had a problem taking the file. Try again.".to_owned()
        }
        ApiError::Transport(_) => "The connection was lost.".to_owned(),
        other => format!("The upload failed: {other}."),
    }
}

/// A file name for an asset called `name` by whoever uploaded it: only its last path part,
/// without control or text-direction characters (which can make a name read as another), not
/// hidden, and at most 200 bytes with its extension kept. `download` when nothing is left.
pub fn safe_file_name(name: &str) -> String {
    let last = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let clean: String = last
        .chars()
        .filter(|c| !c.is_control() && !is_text_direction(*c))
        .collect();
    let clean = clean
        .trim_start_matches(|c: char| c == '.' || c.is_whitespace())
        .trim_end_matches(|c: char| c == '.' || c.is_whitespace());
    if clean.is_empty() {
        return "download".to_owned();
    }
    if clean.len() <= MAX_FILE_NAME_BYTES {
        return clean.to_owned();
    }
    let (stem, extension) = match clean.rsplit_once('.') {
        Some((stem, extension)) if extension.len() <= 16 => (stem, format!(".{extension}")),
        _ => (clean, String::new()),
    };
    let stem = &stem[..stem.floor_char_boundary(MAX_FILE_NAME_BYTES - extension.len())];
    format!("{stem}{extension}")
}

/// Marks that change the direction text is drawn in, or draw nothing at all.
fn is_text_direction(c: char) -> bool {
    matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}')
}

/// What [`Client::settle_asset`] found under a name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Settled {
    /// Nothing holds the name now.
    Free,
    /// A whole file of the size asked about is there: the upload had arrived.
    Arrived(StoredAsset),
    /// A whole file of another size has the name.
    Taken,
}

impl Client {
    /// Every file of release `release`, unfinished ones included ([`StoredAsset::is_whole`]).
    #[tracing::instrument(skip_all)]
    pub async fn release_assets(
        &self,
        repo: &RepoRef,
        release: ReleaseId,
    ) -> Result<Vec<StoredAsset>, ApiError> {
        let id = release.0.to_string();
        let mut url = self.rest_url(&["repos", &repo.owner, &repo.name, "releases", &id, "assets"]);
        url.query_pairs_mut().append_pair("per_page", PER_PAGE);
        match self
            .paged_fetched::<AssetPages>(url, LIST_ROUTE, None, MAX_ASSET_PAGES)
            .await?
        {
            Fetched::Fresh { value, .. } => Ok(value.0),
            // Asked without a validator, so there is nothing to be unmodified against.
            Fetched::NotModified => Ok(Vec::new()),
        }
    }

    /// Uploads `file`, read from `source`, to release `release` (module docs). `progress`
    /// hears the bytes handed over. Not retried: call [`Client::settle_asset`] before trying
    /// a file again.
    #[tracing::instrument(skip_all)]
    pub async fn upload_release_asset(
        &self,
        repo: &RepoRef,
        release: ReleaseId,
        file: &AssetFile,
        source: Box<dyn UploadSource>,
        progress: UploadProgressFn,
    ) -> Result<StoredAsset, AssetError> {
        // As `Client::rest_url` refuses them: the URL builder would drop such a segment.
        if [&repo.owner, &repo.name]
            .iter()
            .any(|part| matches!(part.as_str(), "." | ".."))
        {
            return Err(AssetError::NoWriteAccess);
        }
        let id = release.0.to_string();
        let mut url = self.host().release_uploads(&[
            "repos",
            &repo.owner,
            &repo.name,
            "releases",
            &id,
            "assets",
        ]);
        url.query_pairs_mut().append_pair("name", &file.name);
        let request = self
            .request(Method::POST, url, UPLOAD_ROUTE)
            .map_err(AssetError::Failed)?
            .body(file.content_type, bytes::Bytes::new());
        let response = match self.upload(request, source, file.size, progress).await {
            Ok(response) => response,
            Err(error) => {
                if let ApiError::Transport(transport) = &error
                    && let Some(cause) = transport.source_failure()
                {
                    return Err(AssetError::Unreadable(cause.to_string()));
                }
                return Err(AssetError::Failed(error));
            }
        };
        if response.status.is_redirection() {
            return Err(AssetError::Moved);
        }
        if !response.status.is_success() {
            return Err(match error::from_response(&response) {
                ApiError::Validation { messages }
                    if messages.iter().any(|text| text.contains("already_exists")) =>
                {
                    AssetError::NameTaken {
                        name: file.name.clone(),
                    }
                }
                ApiError::NotFound => AssetError::NoWriteAccess,
                ApiError::Http { status, .. } if status == StatusCode::FORBIDDEN => {
                    AssetError::NoWriteAccess
                }
                other => AssetError::Failed(other),
            });
        }
        let stored: StoredAsset =
            decode(UPLOAD_ROUTE, &response.body).map_err(AssetError::Failed)?;
        if !stored.is_whole() || stored.size != file.size {
            return Err(AssetError::Failed(ApiError::Http {
                status: response.status,
                message: Some("the file did not arrive whole".to_owned()),
            }));
        }
        Ok(stored)
    }

    /// Clears the way for uploading `file` again after an attempt whose end is not known:
    /// deletes the unfinished entry a broken upload left under its name, and tells a file
    /// that did arrive from one that is somebody else's.
    pub async fn settle_asset(
        &self,
        repo: &RepoRef,
        release: ReleaseId,
        file: &AssetFile,
    ) -> Result<Settled, ApiError> {
        let assets = self.release_assets(repo, release).await?;
        let Some(asset) = assets
            .into_iter()
            .find(|asset| file.is_kept_as(&asset.name))
        else {
            return Ok(Settled::Free);
        };
        if !asset.is_whole() {
            self.delete_release_asset(repo, asset.id).await?;
            return Ok(Settled::Free);
        }
        Ok(if asset.size == file.size {
            Settled::Arrived(asset)
        } else {
            Settled::Taken
        })
    }

    /// Deletes the file `asset` from its release. One that is already gone counts as deleted.
    #[tracing::instrument(skip_all)]
    pub async fn delete_release_asset(
        &self,
        repo: &RepoRef,
        asset: AssetId,
    ) -> Result<(), ApiError> {
        let id = asset.0.to_string();
        let url = self.rest_url(&["repos", &repo.owner, &repo.name, "releases", "assets", &id]);
        match self
            .send_ok(self.request(Method::DELETE, url, DELETE_ROUTE)?)
            .await
        {
            Ok(_) | Err(ApiError::NotFound) => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// Streams the file `asset` into `sink` and returns its length (module docs).
    /// [`ApiError::NotFound`] when it was deleted or the token cannot see it. A failure after
    /// the first byte leaves what the sink already took: the caller discards it.
    #[tracing::instrument(skip_all)]
    pub async fn download_release_asset(
        &self,
        repo: &RepoRef,
        asset: AssetId,
        sink: Box<dyn DownloadSink>,
        progress: DownloadProgressFn,
    ) -> Result<u64, ApiError> {
        let id = asset.0.to_string();
        let url = self.rest_url(&["repos", &repo.owner, &repo.name, "releases", "assets", &id]);
        self.download_redirected(url, DOWNLOAD, sink, progress)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hostile_name_stays_a_plain_visible_file_in_the_folder() {
        for (given, expected) in [
            ("app-1.0.tar.gz", "app-1.0.tar.gz"),
            ("Résumé 1.pdf", "Résumé 1.pdf"),
            ("../../.config/autostart/x.desktop", "x.desktop"),
            ("/etc/passwd", "passwd"),
            ("..\\..\\run.exe", "run.exe"),
            (".bashrc", "bashrc"),
            ("...", "download"),
            ("..", "download"),
            ("a/", "download"),
            ("", "download"),
            (" . .profile", "profile"),
            ("a\nb\0c\u{1b}[31m.txt", "abc[31m.txt"),
            ("invoice\u{202e}fdp.exe", "invoicefdp.exe"),
            ("name. ", "name"),
        ] {
            assert_eq!(safe_file_name(given), expected, "{given:?}");
        }
        let long = format!("{}.tar.gz", "é".repeat(300));
        let short = safe_file_name(&long);
        assert!(short.len() <= MAX_FILE_NAME_BYTES, "{}", short.len());
        assert_eq!(short.rsplit('.').next(), Some("gz"), "{short}");
    }

    #[test]
    fn a_file_is_known_by_the_name_github_gives_it() {
        for (given, kept) in [
            ("app-1.0_x+y@z.tar.gz", "app-1.0_x+y@z.tar.gz"),
            ("My App (1).zip", "My.App.1.zip"),
            ("a..b.zip.", "a.b.zip"),
            (".env", "default.env"),
        ] {
            assert_eq!(kept_name(given), kept, "{given:?}");
            let file = AssetFile::new(given, 1).unwrap();
            assert!(file.is_kept_as(kept) && file.is_kept_as(given));
            assert!(!file.is_kept_as("other.zip"));
        }
    }

    #[test]
    fn a_file_github_would_refuse_is_refused_before_it_is_sent() {
        let refused = |name: &str, size: u64| AssetFile::new(name, size).unwrap_err().to_string();
        assert_eq!(
            refused("empty.zip", 0),
            "empty.zip is empty, and GitHub takes no empty files."
        );
        assert_eq!(
            refused("disk.img", MAX_ASSET_BYTES),
            "disk.img is too large: a release file must be smaller than 2 GiB."
        );
        assert!(matches!(AssetFile::new("", 1), Err(AssetError::NoName)));
        let largest = AssetFile::new("disk.img", MAX_ASSET_BYTES - 1).unwrap();
        assert_eq!(largest.content_type(), "application/octet-stream");
        assert_eq!(
            AssetFile::new("app.TAR.GZ", 1).unwrap().content_type(),
            "application/gzip"
        );
    }
}
