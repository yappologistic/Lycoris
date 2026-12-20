//! Where a Markdown image is fetched from, so that reading a comment never tells an image
//! host the reader's address, and what GitHub made of the files attached to a comment.
//!
//! GitHub serves the images of rendered Markdown through its Camo proxy: in a body rendered
//! to HTML (GraphQL `bodyHTML`, REST `body_html`) an image on another host appears as
//! `<img src="https://camo.githubusercontent.com/<digest>/<hex of the URL>"
//! data-canonical-src="<the URL>">` (and a `<picture>`'s `<source srcset>` the same way),
//! while the Markdown `body` keeps the URL as written. The digest is signed with GitHub's own
//! key, so the proxied URL can only be read from the rendered HTML, never computed. (Verified
//! against `bodyHTML` from the GraphQL API, December 2026; GitHub's docs say only that images
//! are proxied through Camo, "About anonymized URLs".)
//!
//! [`ImageSources`] holds that mapping. An image is fetched from its proxied URL when the
//! mapping has one, directly when it is on one of GitHub's own hosts, and otherwise not at
//! all: it stays its alt text linking to the source. GitHub's own hosts, each fetched
//! directly because GitHub's servers already know the reader:
//!
//! - the text's host itself and its subdomains: `github.com/user-attachments/assets/<id>`
//!   (files attached to comments; it redirects to a presigned S3 URL on
//!   `github-production-user-asset-*.s3.amazonaws.com`, which the transport follows) and
//!   `github.com/<owner>/<repo>/raw/…` (redirects to `raw.githubusercontent.com`);
//! - for `github.com`, any `*.githubusercontent.com`: `camo.` (the proxy), `avatars.`,
//!   `raw.` (files in repositories), `user-images.` (attachments before 2023),
//!   `private-user-images.` (attachments behind a short-lived signed URL) and `gist.`.
//!
//! # Attachments
//!
//! A file attached to a comment is written in the Markdown as its stable address,
//! `https://<host>/user-attachments/assets/<id>`. GitHub's HTML shows the same file at a
//! signed `https://private-user-images.githubusercontent.com/<user>/<n>-<id>.<ext>?jwt=…`
//! URL that expires five minutes after the body was fetched (the token's `exp` is `nbf` +
//! 300), with no `data-canonical-src`; the two share the `<id>`. A video is a paragraph
//! holding only the stable link, which GitHub replaces with a `<video>` in a box titled
//! with the file name. [`ImageSources::attachment`] tells what the HTML made of an
//! attachment: an image, or a video and its name.
//!
//! The stable address is what the app fetches: it never expires, and for a private
//! repository the client sends its token there (`Client::comment_image`). When that fails,
//! [`ImageSources::signed_url`] gives the signed URL from the HTML, which works without the
//! token until it expires; a body fetched again brings fresh ones (the conversation parses a
//! body again whenever its HTML changes).

use std::collections::HashMap;
use std::sync::Arc;

use gpui::http_client::Url;

/// What GitHub's HTML shows for a file attached to a comment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AttachmentMedia {
    /// Drawn as an image.
    Image,
    /// Played as a video; the name of the uploaded file (`screen-recording.mp4`), when the
    /// HTML gives it.
    Video { name: Option<String> },
}

/// One attachment as the HTML shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Attachment {
    media: AttachmentMedia,
    /// Its signed `private-user-images` URL, valid for a few minutes after the fetch.
    signed: String,
}

/// Proxied image URLs by the URL written in the Markdown, and the attachments GitHub's HTML
/// shows, read from the body rendered to HTML. Cheap to clone; the default knows none.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImageSources {
    proxied: Arc<HashMap<String, String>>,
    /// Attachments by their id (the UUID in both of their URLs).
    attachments: Arc<HashMap<String, Attachment>>,
    /// Whether the sources came from HTML at all (a text typed in the app has none).
    rendered: bool,
}

impl ImageSources {
    /// Reads `html`, GitHub's rendering of a body from `host`: the proxied URL of every
    /// `<img>` and `<source>` that has both a `src` (or `srcset`) and a `data-canonical-src`
    /// (the URL as written), when the proxy is on one of `host`'s own image hosts; and every
    /// attachment shown as an image or a video. Anything else in the HTML is ignored.
    pub fn from_html(html: &str, host: &str) -> Self {
        let mut proxied = HashMap::new();
        let mut attachments = HashMap::new();
        for tag in tags(html, "img")
            .chain(tags(html, "source"))
            .chain(tags(html, "video"))
        {
            let source = attribute(tag.attributes, "src").or_else(|| {
                attribute(tag.attributes, "srcset")
                    .and_then(|srcset| first_candidate(&srcset).map(str::to_owned))
            });
            let Some(source) = source else {
                continue;
            };
            if tag.name != "video"
                && let Some(canonical) = attribute(tag.attributes, "data-canonical-src")
                && canonical != source
                && is_github_image_host(&source, host)
            {
                proxied.insert(canonical, source.clone());
            }
            if tag.name == "source" || !is_signed_attachment(&source, host) {
                continue;
            }
            let Some(id) = attachment_id(&source) else {
                continue;
            };
            let media = if tag.name == "video" {
                AttachmentMedia::Video {
                    name: video_name(&html[..tag.at]),
                }
            } else {
                AttachmentMedia::Image
            };
            attachments.insert(
                id,
                Attachment {
                    media,
                    signed: source,
                },
            );
        }
        Self {
            proxied: Arc::new(proxied),
            attachments: Arc::new(attachments),
            rendered: !html.trim().is_empty(),
        }
    }

    /// Where to fetch the image written as `url` in a text from `host`: its proxied URL,
    /// else `url` itself when it is on one of GitHub's own hosts, else nowhere. A file
    /// page on `host` (`https://github.com/<owner>/<repo>/blob/<ref>/<path>`, a common way
    /// to write a README image) is fetched as the file itself, at `…/raw/…`, as github.com
    /// draws it: the page is HTML, which no image decoder reads.
    pub(crate) fn fetch_url(&self, url: &str, host: &str) -> Option<String> {
        if let Some(proxied) = self.proxied.get(url) {
            return Some(proxied.clone());
        }
        if !is_github_image_host(url, host) {
            return None;
        }
        Some(blob_as_raw(url, host).unwrap_or_else(|| url.to_owned()))
    }

    /// The signed URL GitHub's HTML gave the attachment written as `url`, to try when its
    /// stable address could not be loaded. It expires a few minutes after the body was
    /// fetched (module docs).
    pub(crate) fn signed_url(&self, url: &str, host: &str) -> Option<String> {
        let id = attachment_address(url, host)?;
        Some(self.attachments.get(&id)?.signed.clone())
    }

    /// What GitHub's HTML made of the attachment linked as `url`, or `None` when the HTML
    /// does not show it (or there was no HTML).
    pub(crate) fn attachment(&self, url: &str, host: &str) -> Option<AttachmentMedia> {
        let id = attachment_address(url, host)?;
        Some(self.attachments.get(&id)?.media.clone())
    }

    /// Whether these sources were read from GitHub's HTML.
    pub(crate) fn is_rendered(&self) -> bool {
        self.rendered
    }
}

/// The raw file of a file page on `host` (`/<owner>/<repo>/blob/<ref>/<path>` becomes
/// `/<owner>/<repo>/raw/<ref>/<path>`, its query kept), or `None` for any other URL.
fn blob_as_raw(url: &str, host: &str) -> Option<String> {
    let mut parsed = Url::parse(url).ok()?;
    if parsed.scheme() != "https" || parsed.host_str() != Some(host) {
        return None;
    }
    let segments: Vec<&str> = parsed.path_segments()?.collect();
    let [owner, repo, "blob", rest @ ..] = segments.as_slice() else {
        return None;
    };
    if owner.is_empty() || repo.is_empty() || rest.len() < 2 {
        return None;
    }
    let path = format!("/{owner}/{repo}/raw/{}", rest.join("/"));
    parsed.set_path(&path);
    Some(parsed.into())
}

/// The id of an attachment's stable address, `https://<host>/user-attachments/assets/<id>`.
pub(crate) fn attachment_address(url: &str, host: &str) -> Option<String> {
    let parsed = Url::parse(url).ok()?;
    if parsed.scheme() != "https" || parsed.host_str() != Some(host) {
        return None;
    }
    let id = parsed.path().strip_prefix("/user-attachments/assets/")?;
    is_uuid(id).then(|| id.to_ascii_lowercase())
}

/// The file name of a file attached to a comment that GitHub shows as a link rather than
/// media (`https://<host>/user-attachments/files/<n>/<name>`: a PDF, a log, an archive).
pub(crate) fn attached_file(url: &str, host: &str) -> Option<String> {
    let parsed = Url::parse(url).ok()?;
    if parsed.scheme() != "https" || parsed.host_str() != Some(host) {
        return None;
    }
    let rest = parsed.path().strip_prefix("/user-attachments/files/")?;
    let (number, name) = rest.split_once('/')?;
    let named =
        !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit()) && !name.is_empty();
    named.then(|| percent_decoded(name))
}

/// Whether `url` is an attachment's signed URL for a text from `host`.
fn is_signed_attachment(url: &str, host: &str) -> bool {
    host == "github.com"
        && Url::parse(url).is_ok_and(|parsed| {
            parsed.scheme() == "https"
                && parsed.host_str() == Some("private-user-images.githubusercontent.com")
        })
}

/// The UUID at the end of the last path segment of an attachment URL, before its extension
/// (`…/730457650-19dca6e7-5cfa-46ba-852f-9652c7fd653a.png` → `19dca6e7-…`).
fn attachment_id(url: &str) -> Option<String> {
    let parsed = Url::parse(url).ok()?;
    let segment = parsed.path_segments()?.next_back()?;
    let stem = segment.split('.').next()?;
    let candidate = stem.get(stem.len().checked_sub(36)?..)?;
    is_uuid(candidate).then(|| candidate.to_ascii_lowercase())
}

/// Whether `text` is a UUID in its hyphenated form (8-4-4-4-12 hex digits).
fn is_uuid(text: &str) -> bool {
    let groups: Vec<&str> = text.split('-').collect();
    groups.len() == 5
        && groups.iter().zip([8, 4, 4, 4, 12]).all(|(group, length)| {
            group.len() == length && group.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
}

/// How far before a `<video>` its box's file name is looked for: GitHub's summary row
/// (an icon, the name, a caret) is well within it. Bounding the search keeps a body of many
/// videos linear in its length rather than quadratic.
const VIDEO_NAME_WINDOW: usize = 4096;

/// The file name in the box GitHub draws around a video: the last
/// `<span class="m-1">…</span>` within [`VIDEO_NAME_WINDOW`] bytes before the `<video>` in
/// `before`, when no other video or box ends between them.
fn video_name(before: &str) -> Option<String> {
    const OPEN: &str = "<span class=\"m-1\">";
    let near =
        &before[before.floor_char_boundary(before.len().saturating_sub(VIDEO_NAME_WINDOW))..];
    let start = near.rfind(OPEN)? + OPEN.len();
    let rest = &near[start..];
    if rest.contains("</details>") || rest.contains("<video") {
        return None;
    }
    let name = decode_entities(rest.get(..rest.find("</span>")?)?.trim());
    (!name.is_empty()).then_some(name)
}

/// Whether `url` is an `https` URL on `host` itself or one of its subdomains, or, for
/// `github.com`, on `githubusercontent.com` (the hosts the module docs list). These are
/// GitHub's servers, which already know the reader. The same allow-list as the avatar cache
/// and the redirects an image request follows ([`lycoris_github::is_github_image_host`]).
fn is_github_image_host(url: &str, host: &str) -> bool {
    Url::parse(url).is_ok_and(|parsed| lycoris_github::is_github_image_host(&parsed, host))
}

/// A start tag found in HTML: its name, where it starts and its text up to the `>`.
struct FoundTag<'h> {
    name: &'static str,
    at: usize,
    attributes: &'h str,
}

/// Every `<name …>` start tag in `html`.
fn tags<'h>(html: &'h str, name: &'static str) -> impl Iterator<Item = FoundTag<'h>> {
    let open = format!("<{name}");
    let mut from = 0;
    std::iter::from_fn(move || {
        loop {
            let at = from + html.get(from..)?.find(&open)?;
            let after = at + open.len();
            let tag = &html[after..];
            let end = tag.find('>').unwrap_or(tag.len());
            from = after + end;
            // `<img` but not `<imgx`: the name ends at whitespace, `/` or `>`.
            if tag
                .chars()
                .next()
                .is_some_and(|next| next.is_whitespace() || next == '/' || next == '>')
            {
                return Some(FoundTag {
                    name,
                    at,
                    attributes: &html[at..after + end],
                });
            }
        }
    })
}

/// The first URL of a `srcset` (its candidates are separated by commas, each a URL and an
/// optional density or width).
fn first_candidate(srcset: &str) -> Option<&str> {
    srcset.split(',').next()?.split_whitespace().next()
}

/// The value of attribute `name` in the attribute text of a tag, entities decoded.
fn attribute(attributes: &str, name: &str) -> Option<String> {
    let mut rest = attributes;
    loop {
        let at = rest.find(name)?;
        let before = rest[..at].chars().next_back();
        let after = &rest[at + name.len()..];
        rest = after;
        // A whole attribute name (`src`, not the end of `data-canonical-src`).
        if !before.is_some_and(char::is_whitespace) {
            continue;
        }
        let Some(value) = after.strip_prefix("=\"") else {
            continue;
        };
        let end = value.find('"')?;
        return Some(decode_entities(&value[..end]));
    }
}

/// Decodes the entities GitHub's HTML uses inside attribute values and text.
fn decode_entities(value: &str) -> String {
    value
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

/// `text` with its `%XX` escapes decoded, when they decode to UTF-8 (a file name in a URL).
pub(super) fn percent_decoded(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while let Some(&byte) = bytes.get(index) {
        let escaped = (byte == b'%')
            .then(|| bytes.get(index + 1..index + 3))
            .flatten()
            .and_then(|hex| std::str::from_utf8(hex).ok())
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        if let Some(decoded) = escaped {
            out.push(decoded);
            index += 3;
        } else {
            out.push(byte);
            index += 1;
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| text.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An `<img>` as GitHub renders an external image (taken from a real `bodyHTML`).
    const RENDERED: &str = r#"<p dir="auto"><a target="_blank" rel="noopener noreferrer nofollow" href="https://camo.githubusercontent.com/306a68c6/68747470733a2f2f692e696d6775722e636f6d2f495242775436392e706e67"><img src="https://camo.githubusercontent.com/306a68c6/68747470733a2f2f692e696d6775722e636f6d2f495242775436392e706e67" alt="shot" data-canonical-src="https://i.imgur.com/IRBwT69.png?a=1&amp;b=2" style="max-width: 100%;"></a></p>"#;

    /// A pasted screenshot and an uploaded video as GitHub renders them (shape taken from a
    /// real `bodyHTML`; the signatures are shortened).
    const ATTACHMENTS: &str = r#"<p dir="auto"><a target="_blank" rel="noopener noreferrer" href="https://private-user-images.githubusercontent.com/7352075/730457650-19dca6e7-5cfa-46ba-852f-9652c7fd653a.png?jwt=eyJ.a.b"><img src="https://private-user-images.githubusercontent.com/7352075/730457650-19dca6e7-5cfa-46ba-852f-9652c7fd653a.png?jwt=eyJ.a.b" alt="Before" style="max-width: 100%;"></a></p>
<details open="" class="details-reset border rounded-2">
  <summary class="tmp-px-3 py-2">
    <svg aria-hidden="true" height="16" viewBox="0 0 16 16" width="16" class="octicon octicon-device-camera-video"><path d="M16 3.75"></path></svg>
    <span class="m-1">paperkit-cli &amp; view.mov</span>
    <span class="dropdown-caret"></span>
  </summary>

  <video src="https://private-user-images.githubusercontent.com/152839/685192097-31cf9b71-7bbb-488f-9039-7b15ee682d56.mov?jwt=eyJ.c.d" data-canonical-src="https://private-user-images.githubusercontent.com/152839/685192097-31cf9b71-7bbb-488f-9039-7b15ee682d56.mov?jwt=eyJ.c.d" controls="controls" muted="muted" class="d-block rounded-bottom-2 border-top width-fit" style="max-height:640px; min-height: 200px">

  </video>
</details>"#;

    const SHOT: &str =
        "https://github.com/user-attachments/assets/19dca6e7-5cfa-46ba-852f-9652c7fd653a";
    const VIDEO: &str =
        "https://github.com/user-attachments/assets/31cf9b71-7bbb-488f-9039-7b15ee682d56";

    #[test]
    fn rendered_html_maps_an_external_image_to_its_proxy() {
        let sources = ImageSources::from_html(RENDERED, "github.com");
        assert_eq!(
            sources
                .fetch_url("https://i.imgur.com/IRBwT69.png?a=1&b=2", "github.com")
                .as_deref(),
            Some(
                "https://camo.githubusercontent.com/306a68c6/68747470733a2f2f692e696d6775722e636f6d2f495242775436392e706e67"
            )
        );
        assert!(sources.is_rendered());
        assert!(!ImageSources::from_html("", "github.com").is_rendered());
    }

    /// A `<picture>`'s theme sources are proxied like its `<img>` (review bots' icons).
    #[test]
    fn picture_sources_map_to_their_proxies_too() {
        let html = r#"<picture><source media="(prefers-color-scheme: dark)" srcset="https://camo.githubusercontent.com/aa/dark" data-canonical-src="https://storage.example/dark.svg"><img src="https://camo.githubusercontent.com/bb/light" data-canonical-src="https://storage.example/light.svg"></picture>"#;
        let sources = ImageSources::from_html(html, "github.com");
        assert_eq!(
            sources
                .fetch_url("https://storage.example/dark.svg", "github.com")
                .as_deref(),
            Some("https://camo.githubusercontent.com/aa/dark")
        );
        assert_eq!(
            sources
                .fetch_url("https://storage.example/light.svg", "github.com")
                .as_deref(),
            Some("https://camo.githubusercontent.com/bb/light")
        );
    }

    #[test]
    fn attachments_are_known_by_their_id_with_their_signed_urls() {
        let sources = ImageSources::from_html(ATTACHMENTS, "github.com");
        assert_eq!(
            sources.attachment(SHOT, "github.com"),
            Some(AttachmentMedia::Image)
        );
        assert_eq!(
            sources.signed_url(SHOT, "github.com").as_deref(),
            Some(
                "https://private-user-images.githubusercontent.com/7352075/730457650-19dca6e7-5cfa-46ba-852f-9652c7fd653a.png?jwt=eyJ.a.b"
            )
        );
        assert_eq!(
            sources.attachment(VIDEO, "github.com"),
            Some(AttachmentMedia::Video {
                name: Some("paperkit-cli & view.mov".to_owned())
            })
        );
        // The stable address is still what is fetched first.
        assert_eq!(sources.fetch_url(SHOT, "github.com").as_deref(), Some(SHOT));
        // Unknown attachments are not matched, and an enterprise host's text does not
        // trust github.com's signed URLs.
        let other =
            "https://github.com/user-attachments/assets/00000000-0000-0000-0000-000000000000";
        assert_eq!(sources.attachment(other, "github.com"), None);
        let enterprise = SHOT.replace("github.com", "ghe.example");
        assert_eq!(
            ImageSources::from_html(ATTACHMENTS, "ghe.example")
                .attachment(&enterprise, "ghe.example"),
            None
        );
        assert_eq!(ImageSources::default().attachment(SHOT, "github.com"), None);
    }

    #[test]
    fn attachment_addresses_and_files_are_recognised() {
        assert_eq!(
            attachment_address(
                "https://github.com/user-attachments/assets/19DCA6E7-5CFA-46BA-852F-9652C7FD653A",
                "github.com"
            )
            .as_deref(),
            Some("19dca6e7-5cfa-46ba-852f-9652c7fd653a")
        );
        assert_eq!(
            attachment_address("https://github.com/user-attachments/assets/1", "github.com"),
            None
        );
        assert_eq!(
            attachment_address(&SHOT.replace("https:", "http:"), "github.com"),
            None
        );
        assert_eq!(
            attached_file(
                "https://github.com/user-attachments/files/23456/crash%20log.txt",
                "github.com"
            )
            .as_deref(),
            Some("crash log.txt")
        );
        assert_eq!(
            attached_file(
                "https://github.com/user-attachments/files/x/a.txt",
                "github.com"
            ),
            None
        );
    }

    #[test]
    fn an_external_image_without_a_proxy_is_not_fetched() {
        let sources = ImageSources::default();
        assert_eq!(
            sources.fetch_url("https://tracker.example/pixel.png", "github.com"),
            None
        );
        assert_eq!(
            sources.fetch_url("http://github.com/user-attachments/assets/1", "github.com"),
            None,
            "plain http never"
        );
        // A proxy on a host that is not GitHub's is not trusted either.
        let forged =
            r#"<img src="https://evil.example/x" data-canonical-src="https://a.example/y.png">"#;
        assert_eq!(
            ImageSources::from_html(forged, "github.com")
                .fetch_url("https://a.example/y.png", "github.com"),
            None
        );
        // Nor is a signed attachment URL on another host.
        let forged =
            r#"<img src="https://evil.example/1/2-19dca6e7-5cfa-46ba-852f-9652c7fd653a.png">"#;
        assert_eq!(
            ImageSources::from_html(forged, "github.com").signed_url(SHOT, "github.com"),
            None
        );
    }

    #[test]
    fn github_hosts_are_fetched_directly() {
        let sources = ImageSources::default();
        for url in [
            "https://github.com/user-attachments/assets/0d1e",
            "https://private-user-images.githubusercontent.com/1/2.png?jwt=x",
            "https://avatars.githubusercontent.com/u/1?s=64",
            "https://camo.githubusercontent.com/ab/cd",
            "https://raw.githubusercontent.com/o/r/main/a.png",
            "https://user-images.githubusercontent.com/1/2.png",
            "https://github.com/o/r/raw/main/a.png",
        ] {
            assert_eq!(sources.fetch_url(url, "github.com").as_deref(), Some(url));
        }
        assert_eq!(
            sources.fetch_url("https://notgithub.com/x.png", "github.com"),
            None
        );
        assert_eq!(
            sources.fetch_url(
                "https://githubusercontent.com.evil.example/x.png",
                "github.com"
            ),
            None
        );
        // An enterprise host serves its own images.
        assert!(
            sources
                .fetch_url("https://media.ghe.example/x.png", "ghe.example")
                .is_some()
        );
        assert_eq!(
            sources.fetch_url("https://avatars.githubusercontent.com/u/1", "ghe.example"),
            None
        );
    }

    #[test]
    fn a_file_page_on_the_host_is_fetched_as_its_raw_file() {
        let sources = ImageSources::default();
        for (written, fetched) in [
            (
                "https://github.com/o/r/blob/main/docs/shot.png",
                "https://github.com/o/r/raw/main/docs/shot.png",
            ),
            (
                "https://github.com/o/r/blob/main/logo.svg?raw=true",
                "https://github.com/o/r/raw/main/logo.svg?raw=true",
            ),
            (
                "https://ghe.example/team/app/blob/v1.2/a.png",
                "https://ghe.example/team/app/raw/v1.2/a.png",
            ),
        ] {
            let host = Url::parse(written).unwrap().host_str().unwrap().to_owned();
            assert_eq!(sources.fetch_url(written, &host).as_deref(), Some(fetched));
        }
        for kept in [
            "https://github.com/o/r/blob/main",
            "https://github.com/o/blob/main/a.png",
            "https://raw.githubusercontent.com/o/r/blob/a.png",
        ] {
            assert_eq!(sources.fetch_url(kept, "github.com").as_deref(), Some(kept));
        }
    }

    /// Each video's name is looked for just before it, not back to the start
    /// of the body.
    #[test]
    fn a_video_name_is_looked_for_only_near_its_video() {
        let span = r#"<span class="m-1">clip.mp4</span>"#;
        assert_eq!(video_name(span), Some("clip.mp4".to_owned()));
        let far = format!("{span}{}", " ".repeat(VIDEO_NAME_WINDOW));
        assert_eq!(
            video_name(&far),
            None,
            "too far before the video to be its box"
        );
        // A window starting inside a multi-byte character starts before it.
        let edge = format!("é{}", "x".repeat(VIDEO_NAME_WINDOW - 1));
        assert_eq!(video_name(&edge), None);
    }
}
