//! [`AvatarClient`]: GPUI's `HttpClient` for avatar images, over `lycoris-github`'s transport
//! (the only crate that talks to the network) with a disk cache.
//!
//! The app installs it with `App::set_http_client` at start (GPUI's own client fetches
//! nothing), so `img("https://avatars…")` elements load through it. Each image is kept in the
//! GitHub cache's avatar directory (`CacheDb::avatar_dir`, `cache/avatars/`) with its ETag and
//! revalidated at most once per [`AVATAR_MAX_AGE`]; a 304 keeps the file, and when GitHub
//! cannot be reached the cached copy is served however old it is. Only `https` URLs are
//! fetched, without a token, and an answer over [`lycoris_github::MAX_IMAGE_BYTES`] is
//! refused. The directory's size is capped by `CacheDb::evict` (`AVATAR_BUDGET`, those
//! fetched longest ago go first) once per start, and "Clear cache" empties it.
//!
//! # Which hosts
//!
//! Avatars load only from GitHub's avatar host, [`GITHUB_AVATAR_HOST`], and from the
//! Enterprise Servers the user has added an account for (their own host and its subdomains,
//! [`lycoris_github::is_github_image_host`]): [`AvatarHosts`], which follows the session's
//! accounts. Any other URL is refused before a request goes out, so a picture URL that came
//! from elsewhere never tells a third party the reader's address, and a redirect is followed
//! only to GitHub's image hosts ([`lycoris_github::Request::image`]).
//!
//! # File names
//!
//! A cache file is named by a 128-bit FNV-1a hash of its URL in hex (`<32 hex>.img`), so the
//! directory never holds an email address from the look-up below, and a name cannot reach
//! outside the directory. FNV-1a is fixed by its definition, so the names stay the same
//! across builds and toolchains (std's hasher promises no such thing); it guards against
//! accidental collisions, which is all a cache of public pictures needs.
//!
//! GitHub's look-up by email (`/u/e?email=…`) answers an address it does not know with a
//! generated geometric picture, 420 pixels square whatever size was asked for, where a real
//! avatar comes back at the asked size. Such an answer (a PNG more than twice the `s=` width)
//! counts as "no avatar": the request fails, so the initials stay, and the verdict is kept as an
//! empty cache file for [`AVATAR_MAX_AGE`], so the address is not asked again every start.
//!
//! The futures it returns read and write small files: GPUI polls them on its background
//! executor, never on the UI thread.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use futures::FutureExt as _;
use futures::future::BoxFuture;
use gpui::http_client::http::{HeaderValue, StatusCode, header};
use gpui::http_client::{AsyncBody, HttpClient, Response, Url};
use gpui::{App, Entity, Subscription};
use lycoris_github::{Request, Transport};
use parking_lot::RwLock;

use crate::Session;

/// How long a cached avatar is used before it is revalidated.
pub const AVATAR_MAX_AGE: Duration = Duration::from_hours(24);

/// GitHub's avatar host for `github.com` accounts (also behind the email look-up).
pub const GITHUB_AVATAR_HOST: &str = "avatars.githubusercontent.com";

/// FNV-1a's 128-bit offset basis and prime (the FNV reference, `draft-eastlake-fnv`).
const FNV_OFFSET: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
const FNV_PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;

/// The path of GitHub's avatar look-up by commit email (`/u/e?email=…&s=…`).
const EMAIL_LOOKUP_PATH: &str = "/u/e";

/// Fetches avatar images through the GitHub transport and caches them on disk.
pub struct AvatarClient {
    transport: Arc<dyn Transport>,
    dir: PathBuf,
    hosts: AvatarHosts,
    user_agent: HeaderValue,
}

/// The Enterprise Servers avatars may also load from (module docs: "Which hosts"). Cheap to
/// clone: every clone shares one list, which [`AvatarHosts::follow`] keeps up to date.
#[derive(Clone, Debug, Default)]
pub struct AvatarHosts(Arc<RwLock<Vec<String>>>);

impl AvatarHosts {
    /// Replaces the list with the hosts of `sites` other than `github.com` (whose avatars come
    /// from [`GITHUB_AVATAR_HOST`] alone).
    pub fn set<'a>(&self, sites: impl IntoIterator<Item = &'a str>) {
        let enterprise = sites
            .into_iter()
            .filter(|site| *site != lycoris_github::GITHUB_COM)
            .map(str::to_owned)
            .collect();
        *self.0.write() = enterprise;
    }

    /// Keeps the list equal to the hosts of `session`'s accounts, from now on. Dropping the
    /// subscription stops following.
    pub fn follow(&self, session: &Entity<Session>, cx: &mut App) -> Subscription {
        let update = |hosts: &AvatarHosts, session: &Session| {
            hosts.set(
                session
                    .accounts()
                    .iter()
                    .map(|account| account.key.host.as_str()),
            );
        };
        update(self, session.read(cx));
        let hosts = self.clone();
        cx.observe(session, move |session, cx| update(&hosts, session.read(cx)))
    }

    /// Whether an avatar may be fetched from `url`.
    fn allows(&self, url: &Url) -> bool {
        lycoris_github::is_github_image_host(url, GITHUB_AVATAR_HOST)
            || self
                .0
                .read()
                .iter()
                .any(|site| lycoris_github::is_github_image_host(url, site))
    }
}

impl std::fmt::Debug for AvatarClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AvatarClient")
            .field("dir", &self.dir)
            .finish_non_exhaustive()
    }
}

/// Why an avatar could not be loaded.
#[derive(Debug, thiserror::Error)]
enum AvatarError {
    #[error("only https images are loaded: {0}")]
    NotHttps(String),
    /// Names the host only: the URL may hold an email address.
    #[error("avatars are not loaded from {0}")]
    NotAvatarHost(String),
    #[error("the image request failed")]
    Transport(#[source] lycoris_github::TransportError),
    #[error("the image server answered {0}")]
    Status(StatusCode),
    #[error("the image is {0} bytes, over the limit")]
    TooLarge(usize),
    #[error("could not build the image response")]
    Response(#[source] gpui::http_client::http::Error),
}

impl AvatarClient {
    /// A client caching under `dir` (`Paths::cache` joined with `avatars`), loading only from
    /// [`GITHUB_AVATAR_HOST`] until [`AvatarClient::hosts`] adds Enterprise Servers.
    pub fn new(transport: Arc<dyn Transport>, dir: PathBuf) -> AvatarClient {
        AvatarClient {
            transport,
            dir,
            hosts: AvatarHosts::default(),
            user_agent: HeaderValue::from_static(concat!("Lycoris/", env!("CARGO_PKG_VERSION"))),
        }
    }
}

impl AvatarClient {
    /// Also loads avatars from the Enterprise Servers in `hosts`, a list shared with whoever
    /// keeps it up to date ([`AvatarHosts::follow`]).
    #[must_use]
    pub fn hosts(mut self, hosts: AvatarHosts) -> AvatarClient {
        self.hosts = hosts;
        self
    }
}

impl HttpClient for AvatarClient {
    fn user_agent(&self) -> Option<&HeaderValue> {
        Some(&self.user_agent)
    }

    fn proxy(&self) -> Option<&Url> {
        None
    }

    fn send(
        &self,
        request: gpui::http_client::Request<AsyncBody>,
    ) -> BoxFuture<'static, gpui::Result<Response<AsyncBody>>> {
        let transport = self.transport.clone();
        let hosts = self.hosts.clone();
        let dir = self.dir.clone();
        let uri = request.uri().to_string();
        async move {
            fetch(&*transport, &hosts, &dir, &uri)
                .await
                .map_err(Into::into)
        }
        .boxed()
    }
}

/// Serves `uri` from the cache when fresh, else revalidates or fetches it.
async fn fetch(
    transport: &dyn Transport,
    hosts: &AvatarHosts,
    dir: &Path,
    uri: &str,
) -> Result<Response<AsyncBody>, AvatarError> {
    let url = Url::parse(uri)
        .ok()
        .filter(|url| url.scheme() == "https")
        .ok_or_else(|| AvatarError::NotHttps(uri.to_owned()))?;
    if !hosts.allows(&url) {
        return Err(AvatarError::NotAvatarHost(
            url.host_str().unwrap_or_default().to_owned(),
        ));
    }
    let file = dir.join(file_name(&url));
    let etag_file = file.with_extension("etag");
    let cached = std::fs::read(&file).ok();
    if let Some(body) = &cached
        && is_fresh(&file)
    {
        return cached_response(body.clone());
    }

    // One byte past the cap is enough to refuse it; the transport stops reading there.
    let mut request = Request::new(gpui::http_client::Method::GET, url.clone(), "GET avatar")
        .max_bytes(lycoris_github::MAX_IMAGE_BYTES + 1)
        .image();
    let etag = std::fs::read_to_string(&etag_file).ok();
    if cached.is_some()
        && let Some(value) = etag.and_then(|etag| HeaderValue::from_str(etag.trim()).ok())
    {
        request = request.header(header::IF_NONE_MATCH, value);
    }
    let response = match transport.send(request).await {
        Ok(response) => response,
        Err(error) => {
            return match cached {
                Some(body) => cached_response(body),
                None => Err(AvatarError::Transport(error)),
            };
        }
    };
    match (response.status, cached) {
        (StatusCode::NOT_MODIFIED, Some(body)) => {
            touch(&file);
            cached_response(body)
        }
        (status, _) if status.is_success() => {
            let bytes = response.body.len();
            if u64::try_from(bytes).map_or(true, |bytes| bytes > lycoris_github::MAX_IMAGE_BYTES) {
                return Err(AvatarError::TooLarge(bytes));
            }
            if is_generated_picture(&url, &response.body) {
                // Kept as an empty file: "no avatar" until it is next revalidated.
                store(dir, &file, &[]);
                let _ = std::fs::remove_file(&etag_file);
                return Err(AvatarError::Status(StatusCode::NOT_FOUND));
            }
            store(dir, &file, &response.body);
            match response
                .headers
                .get(header::ETAG)
                .and_then(|etag| etag.to_str().ok())
            {
                Some(etag) => write_quietly(&etag_file, etag.as_bytes()),
                None => {
                    let _ = std::fs::remove_file(&etag_file);
                }
            }
            image_response(response.body.to_vec())
        }
        (_, Some(body)) => cached_response(body),
        (status, None) => Err(AvatarError::Status(status)),
    }
}

/// A cached copy as an answer: an empty file is the kept verdict "GitHub has no avatar here".
fn cached_response(body: Vec<u8>) -> Result<Response<AsyncBody>, AvatarError> {
    if body.is_empty() {
        return Err(AvatarError::Status(StatusCode::NOT_FOUND));
    }
    image_response(body)
}

/// Whether `body`, answering the email look-up `url`, is GitHub's generated picture for an
/// address it does not know: a PNG wider than twice the asked size (a real avatar comes back at
/// the asked size, and GitHub's photos are JPEG).
fn is_generated_picture(url: &Url, body: &[u8]) -> bool {
    url.path() == EMAIL_LOOKUP_PATH
        && matches!(
            (png_width(body), asked_size(url)),
            (Some(width), Some(asked)) if width > asked.saturating_mul(2)
        )
}

/// The width in a PNG's IHDR, or `None` for anything else (GitHub's photos are JPEG).
fn png_width(body: &[u8]) -> Option<u32> {
    (body.get(..8)? == b"\x89PNG\r\n\x1a\n").then_some(())?;
    Some(u32::from_be_bytes(body.get(16..20)?.try_into().ok()?))
}

/// The `s=` a URL asks for.
fn asked_size(url: &Url) -> Option<u32> {
    url.query_pairs()
        .find(|(key, _)| key == "s")
        .and_then(|(_, value)| value.parse().ok())
}

fn image_response(body: Vec<u8>) -> Result<Response<AsyncBody>, AvatarError> {
    Response::builder()
        .status(StatusCode::OK)
        .body(AsyncBody::from(body))
        .map_err(AvatarError::Response)
}

/// The cache file of a URL: the 128-bit FNV-1a hash of the whole URL, in hex (module docs:
/// "File names").
fn file_name(url: &Url) -> String {
    let hash = url.as_str().bytes().fold(FNV_OFFSET, |hash, byte| {
        (hash ^ u128::from(byte)).wrapping_mul(FNV_PRIME)
    });
    format!("{hash:032x}.img")
}

fn is_fresh(file: &Path) -> bool {
    std::fs::metadata(file)
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|modified| SystemTime::now().duration_since(modified).ok())
        .is_some_and(|age| age < AVATAR_MAX_AGE)
}

/// Marks a revalidated file as fresh again.
fn touch(file: &Path) {
    let touched = std::fs::File::options()
        .write(true)
        .open(file)
        .and_then(|handle| handle.set_modified(SystemTime::now()));
    if let Err(error) = touched {
        tracing::debug!(%error, "could not mark a cached avatar fresh");
    }
}

fn store(dir: &Path, file: &Path, body: &[u8]) {
    if let Err(error) = lycoris_store::create_private_dir(dir) {
        tracing::debug!(%error, "could not create the avatar cache");
        return;
    }
    write_quietly(file, body);
}

/// Caching is best effort: a failed write only means fetching again next time. Atomic, so a
/// crash or a concurrent reader never sees half an image (which would be served as fresh).
fn write_quietly(path: &Path, contents: &[u8]) {
    if let Err(error) = lycoris_store::write_atomic(path, contents) {
        tracing::debug!(%error, "could not write to the avatar cache");
    }
}

#[cfg(test)]
mod tests {
    use std::fs::File;

    use futures::executor::block_on;
    use lycoris_github::ReplayTransport;

    use super::*;

    const AVATAR: &str = "https://avatars.githubusercontent.com/u/583231?v=4";

    fn transport(exchanges: &serde_json::Value) -> ReplayTransport {
        let scenario = serde_json::json!({ "exchanges": exchanges });
        ReplayTransport::from_json(&scenario.to_string()).unwrap()
    }

    fn image(etag_in: Option<&str>, status: u16, body: Option<&str>) -> serde_json::Value {
        let mut request = serde_json::json!({ "method": "GET", "url": AVATAR });
        if let Some(etag) = etag_in {
            request["headers"] = serde_json::json!({ "if-none-match": etag });
        }
        let mut response = serde_json::json!({ "status": status, "headers": { "etag": "\"a1\"" } });
        if let Some(body) = body {
            response["body_text"] = serde_json::json!(body);
        }
        serde_json::json!({ "request": request, "response": response })
    }

    fn body_of(response: Response<AsyncBody>) -> Vec<u8> {
        use futures::AsyncReadExt as _;
        let mut bytes = Vec::new();
        block_on(response.into_body().read_to_end(&mut bytes)).unwrap();
        bytes
    }

    fn age(dir: &Path, by: Duration) {
        let file = dir.join(file_name(&Url::parse(AVATAR).unwrap()));
        File::options()
            .write(true)
            .open(file)
            .unwrap()
            .set_modified(SystemTime::now() - by)
            .unwrap();
    }

    #[test]
    fn an_avatar_is_fetched_once_and_then_served_from_disk_for_a_day() {
        let dir = tempfile::tempdir().unwrap();
        let replay = transport(&serde_json::json!([image(None, 200, Some("PNG one"))]));
        let first = block_on(fetch(&replay, &AvatarHosts::default(), dir.path(), AVATAR)).unwrap();
        assert_eq!(body_of(first), b"PNG one");
        let second = block_on(fetch(&replay, &AvatarHosts::default(), dir.path(), AVATAR)).unwrap();
        assert_eq!(body_of(second), b"PNG one");
        assert_eq!(replay.requests().len(), 1);
    }

    #[test]
    fn a_day_old_avatar_is_revalidated_and_a_304_keeps_it() {
        let dir = tempfile::tempdir().unwrap();
        let replay = transport(&serde_json::json!([
            image(None, 200, Some("PNG one")),
            image(Some("\"a1\""), 304, None),
            image(Some("\"a1\""), 200, Some("PNG two")),
        ]));
        block_on(fetch(&replay, &AvatarHosts::default(), dir.path(), AVATAR)).unwrap();
        age(dir.path(), AVATAR_MAX_AGE + Duration::from_secs(1));
        let kept = block_on(fetch(&replay, &AvatarHosts::default(), dir.path(), AVATAR)).unwrap();
        assert_eq!(body_of(kept), b"PNG one");
        // The 304 made it fresh again: no request now.
        block_on(fetch(&replay, &AvatarHosts::default(), dir.path(), AVATAR)).unwrap();
        assert_eq!(replay.requests().len(), 2);
        age(dir.path(), AVATAR_MAX_AGE + Duration::from_secs(1));
        let replaced =
            block_on(fetch(&replay, &AvatarHosts::default(), dir.path(), AVATAR)).unwrap();
        assert_eq!(body_of(replaced), b"PNG two");
        assert_eq!(replay.unused(), Vec::<String>::new());
    }

    #[test]
    fn a_new_picture_replaces_the_cached_file_instead_of_rewriting_it() {
        // A reader of the old file (another instance, a crash mid-write)
        // sees the whole old picture or the whole new one, never a mix.
        use std::io::Read as _;
        use std::os::unix::fs::MetadataExt as _;
        let dir = tempfile::tempdir().unwrap();
        let replay = transport(&serde_json::json!([
            image(None, 200, Some("PNG one")),
            image(Some("\"a1\""), 200, Some("PNG two")),
        ]));
        block_on(fetch(&replay, &AvatarHosts::default(), dir.path(), AVATAR)).unwrap();
        let path = dir.path().join(file_name(&Url::parse(AVATAR).unwrap()));
        let mut reader = File::open(&path).unwrap();
        let before = std::fs::metadata(&path).unwrap().ino();
        age(dir.path(), AVATAR_MAX_AGE + Duration::from_secs(1));
        block_on(fetch(&replay, &AvatarHosts::default(), dir.path(), AVATAR)).unwrap();
        assert_ne!(
            std::fs::metadata(&path).unwrap().ino(),
            before,
            "a new file took its place"
        );
        let mut old = String::new();
        reader.read_to_string(&mut old).unwrap();
        assert_eq!(
            old, "PNG one",
            "the open reader still has the whole old picture"
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"PNG two");
    }

    #[test]
    fn an_unreachable_server_serves_the_cached_copy_however_old() {
        let dir = tempfile::tempdir().unwrap();
        let replay = transport(&serde_json::json!([image(None, 200, Some("PNG one"))]));
        // Intentional: exhausted replay simulates an unreachable server after the first fetch.
        replay.allow_unmatched("exhausted replay simulates an unreachable server");
        block_on(fetch(&replay, &AvatarHosts::default(), dir.path(), AVATAR)).unwrap();
        age(dir.path(), Duration::from_hours(30 * 24));
        // No exchange left: the request fails like a dropped connection.
        let stale = block_on(fetch(&replay, &AvatarHosts::default(), dir.path(), AVATAR)).unwrap();
        assert_eq!(body_of(stale), b"PNG one");

        let empty = tempfile::tempdir().unwrap();
        assert!(
            block_on(fetch(
                &replay,
                &AvatarHosts::default(),
                empty.path(),
                AVATAR
            ))
            .is_err()
        );
    }

    #[test]
    fn an_oversized_answer_is_refused_and_not_cached() {
        let dir = tempfile::tempdir().unwrap();
        let huge = "x".repeat(usize::try_from(lycoris_github::MAX_IMAGE_BYTES).unwrap() + 1);
        let replay = transport(&serde_json::json!([image(None, 200, Some(&huge))]));
        let refused = block_on(fetch(&replay, &AvatarHosts::default(), dir.path(), AVATAR));
        assert!(matches!(refused, Err(AvatarError::TooLarge(_))));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn only_https_images_are_requested() {
        let dir = tempfile::tempdir().unwrap();
        let replay = transport(&serde_json::json!([]));
        let refused = block_on(fetch(
            &replay,
            &AvatarHosts::default(),
            dir.path(),
            "http://example.com/a.png",
        ));
        assert!(matches!(refused, Err(AvatarError::NotHttps(_))));
        assert!(
            block_on(fetch(
                &replay,
                &AvatarHosts::default(),
                dir.path(),
                "file:///etc/passwd"
            ))
            .is_err()
        );
        assert!(replay.requests().is_empty());
    }

    /// GitHub's answer to `/u/e?email=nobody%40example.com&s=32`, fetched once: 420×420.
    const GENERATED: &[u8] = include_bytes!("../tests/fixtures/avatars/generated-420.png");
    /// A 32×32 PNG, the size of a real avatar asked for at `s=32`.
    const PHOTO: &[u8] = include_bytes!("../tests/fixtures/avatars/photo-32.png");
    const LOOKUP: &str = "https://avatars.githubusercontent.com/u/e?email=ada%40example.com&s=32";

    fn answer(url: &str, body: &[u8]) -> serde_json::Value {
        serde_json::json!({
            "request": { "method": "GET", "url": url },
            "response": { "status": 200, "headers": { "etag": "\"g1\"" }, "body_bytes": body },
        })
    }

    #[test]
    fn a_generated_picture_for_an_unknown_email_reads_as_no_avatar_and_is_not_asked_again() {
        let dir = tempfile::tempdir().unwrap();
        let replay = transport(&serde_json::json!([answer(LOOKUP, GENERATED)]));
        let refused = block_on(fetch(&replay, &AvatarHosts::default(), dir.path(), LOOKUP));
        assert!(matches!(
            refused,
            Err(AvatarError::Status(StatusCode::NOT_FOUND))
        ));
        // The verdict is kept: no second request, still no picture, no ETag left behind.
        let again = block_on(fetch(&replay, &AvatarHosts::default(), dir.path(), LOOKUP));
        assert!(matches!(
            again,
            Err(AvatarError::Status(StatusCode::NOT_FOUND))
        ));
        assert_eq!(replay.requests().len(), 1);
        let file = dir.path().join(file_name(&Url::parse(LOOKUP).unwrap()));
        assert_eq!(std::fs::read(&file).unwrap(), Vec::<u8>::new());
        assert!(!file.with_extension("etag").exists());
    }

    #[test]
    fn a_real_avatar_at_the_asked_size_loads_from_the_email_look_up() {
        let dir = tempfile::tempdir().unwrap();
        let replay = transport(&serde_json::json!([answer(LOOKUP, PHOTO)]));
        let loaded = block_on(fetch(&replay, &AvatarHosts::default(), dir.path(), LOOKUP)).unwrap();
        assert_eq!(body_of(loaded), PHOTO);
    }

    #[test]
    fn a_large_picture_by_account_is_still_an_avatar() {
        // Only the email look-up answers with a generated picture; an account's own picture
        // may be any size.
        let url = "https://avatars.githubusercontent.com/u/1?s=32";
        let dir = tempfile::tempdir().unwrap();
        let replay = transport(&serde_json::json!([answer(url, GENERATED)]));
        let loaded = block_on(fetch(&replay, &AvatarHosts::default(), dir.path(), url)).unwrap();
        assert_eq!(body_of(loaded), GENERATED);
    }

    #[test]
    fn a_kept_no_avatar_verdict_is_asked_again_after_a_day() {
        let dir = tempfile::tempdir().unwrap();
        let replay = transport(&serde_json::json!([
            answer(LOOKUP, GENERATED),
            answer(LOOKUP, PHOTO),
        ]));
        assert!(block_on(fetch(&replay, &AvatarHosts::default(), dir.path(), LOOKUP)).is_err());
        let file = dir.path().join(file_name(&Url::parse(LOOKUP).unwrap()));
        File::options()
            .write(true)
            .open(file)
            .unwrap()
            .set_modified(SystemTime::now() - AVATAR_MAX_AGE - Duration::from_secs(1))
            .unwrap();
        // The address now has an account with a picture.
        let loaded = block_on(fetch(&replay, &AvatarHosts::default(), dir.path(), LOOKUP)).unwrap();
        assert_eq!(body_of(loaded), PHOTO);
        assert_eq!(replay.unused(), Vec::<String>::new());
    }

    #[test]
    fn cache_file_names_are_a_stable_hash_that_never_shows_the_url() {
        let name = file_name(&Url::parse("https://example.com/../../a/b?x=/../y").unwrap());
        assert!(!name.contains('/'));
        assert_eq!(Path::new(&name).extension(), Some("img".as_ref()));
        let lookup = file_name(&Url::parse(LOOKUP).unwrap());
        assert!(
            !lookup.contains("ada"),
            "no email address in the cache: {lookup}"
        );
        // FNV-1a 128 of the empty input is its offset basis, and the names are fixed by the
        // definition: the same on every build, so a new release keeps the cache.
        assert_eq!(
            format!("{FNV_OFFSET:032x}"),
            "6c62272e07bb014262b821756295c58d"
        );
        assert_eq!(lookup, "6197dc2e1b3f13b5d324610b0a55e639.img");
        assert_ne!(lookup, file_name(&Url::parse(AVATAR).unwrap()));
    }

    #[test]
    fn avatars_load_only_from_githubs_avatar_host_and_added_enterprise_servers() {
        let dir = tempfile::tempdir().unwrap();
        let replay = transport(&serde_json::json!([
            answer("https://ghe.example/avatars/u/3?s=32", PHOTO),
            answer("https://avatars.ghe.example/u/3?s=32", PHOTO),
        ]));
        let hosts = AvatarHosts::default();
        for refused in [
            "https://tracker.example/p.png",
            "https://camo.githubusercontent.com/ab/cd",
            "https://github.com/identicons/a.png",
            "https://ghe.example/avatars/u/3?s=32",
        ] {
            let answer = block_on(fetch(&replay, &hosts, dir.path(), refused));
            assert!(
                matches!(answer, Err(AvatarError::NotAvatarHost(_))),
                "{refused}"
            );
        }
        assert!(replay.requests().is_empty(), "nothing went out");

        hosts.set(["github.com", "ghe.example"]);
        block_on(fetch(
            &replay,
            &hosts,
            dir.path(),
            "https://ghe.example/avatars/u/3?s=32",
        ))
        .unwrap();
        block_on(fetch(
            &replay,
            &hosts,
            dir.path(),
            "https://avatars.ghe.example/u/3?s=32",
        ))
        .unwrap();
        assert!(matches!(
            block_on(fetch(
                &replay,
                &hosts,
                dir.path(),
                "https://github.com/identicons/a.png"
            )),
            Err(AvatarError::NotAvatarHost(_))
        ));
        assert_eq!(replay.unused(), Vec::<String>::new());
        assert!(replay.requests().iter().all(Request::is_image));
    }
}
