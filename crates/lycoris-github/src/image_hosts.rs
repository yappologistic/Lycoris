//! Which hosts GitHub's images come from: the one allow-list behind the avatar cache, the
//! Markdown image fetch and the redirects an image request may follow.
//!
//! An image is loaded without asking only from GitHub's own servers, which already know the
//! reader (module docs of the app's `markdown::sources`):
//!
//! - the account's host itself and its subdomains (`github.com/user-attachments/…`, an
//!   Enterprise Server's `ghe.example/avatars/…`, or `avatars.ghe.example` when it isolates
//!   subdomains);
//! - for `github.com`, any `*.githubusercontent.com`: `camo.` (the proxy for every other
//!   host), `avatars.`, `raw.`, `user-images.`, `private-user-images.` and `gist.`.
//!
//! `api.github.com` is not an image host: it serves no images a comment shows, and an
//! anonymous request there would spend the address's API budget.
//!
//! # Redirects
//!
//! An image request ([`Request::image`](crate::Request::image)) follows a redirect only to
//! the same set, judged from where the chain started, plus the one hop GitHub makes off its
//! own hosts: `github.com/user-attachments/assets/<id>` answers with a presigned URL on the
//! S3 bucket `github-production-user-asset-<id>.s3.amazonaws.com`. Anything else stops the
//! request with an error, so a Camo or signed URL that redirects elsewhere never tells a third
//! party the reader's address. The token is dropped on any redirect to another host either
//! way (reqwest's rule, kept for every request).

use url::Url;

/// GitHub's own host; its images also come from [`USER_CONTENT`].
const GITHUB_COM: &str = "github.com";

/// GitHub's REST and GraphQL host, the one subdomain of `github.com` that serves no images.
const GITHUB_API: &str = "api.github.com";

/// The domain of GitHub's image hosts for `github.com`.
const USER_CONTENT: &str = "githubusercontent.com";

/// Subdomains an Enterprise Server with subdomain isolation serves images from; a chain that
/// starts on one may continue on the server's own host.
const ENTERPRISE_IMAGE_SUBDOMAINS: [&str; 3] = ["avatars", "media", "raw"];

/// The start and end of the S3 bucket `github.com/user-attachments` redirects to
/// (`github-production-user-asset-6210df.s3.amazonaws.com`).
const ATTACHMENT_BUCKET: (&str, &str) = ("github-production-user-asset-", ".s3.amazonaws.com");

/// Whether `url` is an `https` URL on one of the image hosts of `site`, the host an account
/// signs in to (`github.com` or an Enterprise Server's `ghe.example`, with its port when it
/// has one): `site` itself or a subdomain of it, and for `github.com` any
/// `*.githubusercontent.com` but not `api.github.com` (module docs).
pub fn is_github_image_host(url: &Url, site: &str) -> bool {
    let Some(authority) = https_authority(url) else {
        return false;
    };
    let site = site.to_ascii_lowercase();
    if site == GITHUB_COM && authority == GITHUB_API {
        return false;
    }
    within(&authority, &site) || (site == GITHUB_COM && within(&authority, USER_CONTENT))
}

/// Whether an image request that started at `previous[0]` may be redirected to `next`
/// (module docs: "Redirects").
pub(crate) fn may_follow_image_redirect(next: &Url, previous: &[Url]) -> bool {
    let Some(start) = previous.first().and_then(https_authority) else {
        return false;
    };
    let site = site_of(&start);
    is_github_image_host(next, &site)
        || (site == GITHUB_COM
            && https_authority(next).is_some_and(|host| is_attachment_bucket(&host)))
}

/// The site whose image hosts a chain starting on `authority` may visit.
fn site_of(authority: &str) -> String {
    if within(authority, GITHUB_COM) || within(authority, USER_CONTENT) {
        return GITHUB_COM.to_owned();
    }
    match authority.split_once('.') {
        Some((label, rest)) if ENTERPRISE_IMAGE_SUBDOMAINS.contains(&label) => rest.to_owned(),
        _ => authority.to_owned(),
    }
}

fn is_attachment_bucket(authority: &str) -> bool {
    let (start, end) = ATTACHMENT_BUCKET;
    authority
        .strip_prefix(start)
        .and_then(|rest| rest.strip_suffix(end))
        .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric()))
}

/// `host[:port]` of an `https` URL without credentials, lowercase.
fn https_authority(url: &Url) -> Option<String> {
    if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    let host = url.host_str()?.to_ascii_lowercase();
    Some(match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host,
    })
}

/// Whether `authority` is `domain` or one of its subdomains.
fn within(authority: &str, domain: &str) -> bool {
    authority == domain
        || authority
            .strip_suffix(domain)
            .is_some_and(|prefix| prefix.ends_with('.'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(text: &str) -> Url {
        Url::parse(text).unwrap()
    }

    #[test]
    fn github_images_come_from_github_and_its_user_content_hosts() {
        for allowed in [
            "https://avatars.githubusercontent.com/u/1?v=4",
            "https://camo.githubusercontent.com/ab/cd",
            "https://private-user-images.githubusercontent.com/1/2.png?jwt=x",
            "https://github.com/user-attachments/assets/1",
            "https://AVATARS.githubusercontent.com/u/1",
        ] {
            assert!(
                is_github_image_host(&url(allowed), "github.com"),
                "{allowed}"
            );
        }
        for refused in [
            "http://avatars.githubusercontent.com/u/1",
            "https://evilgithubusercontent.com/a.png",
            "https://githubusercontent.com.evil.example/a.png",
            "https://example.com/a.png",
            "https://user:pass@avatars.githubusercontent.com/u/1",
            "https://ghe.example/avatars/u/1",
            "https://api.github.com/user-attachments/assets/1",
            "https://API.github.com/x.png",
        ] {
            assert!(
                !is_github_image_host(&url(refused), "github.com"),
                "{refused}"
            );
        }
    }

    #[test]
    fn an_enterprise_server_serves_its_own_images_only() {
        assert!(is_github_image_host(
            &url("https://ghe.example/avatars/u/1"),
            "ghe.example"
        ));
        assert!(is_github_image_host(
            &url("https://avatars.ghe.example/u/1"),
            "ghe.example"
        ));
        assert!(is_github_image_host(
            &url("https://ghe.example:8443/a"),
            "ghe.example:8443"
        ));
        assert!(!is_github_image_host(
            &url("https://ghe.example/a"),
            "ghe.example:8443"
        ));
        assert!(!is_github_image_host(
            &url("https://avatars.githubusercontent.com/u/1"),
            "ghe.example"
        ));
    }

    #[test]
    fn an_image_redirect_stays_on_githubs_image_hosts() {
        let follows = |from: &str, to: &str| may_follow_image_redirect(&url(to), &[url(from)]);
        // The hops GitHub makes.
        assert!(follows(
            "https://github.com/user-attachments/assets/1",
            "https://github-production-user-asset-6210df.s3.amazonaws.com/1.png?X-Amz-Signature=s"
        ));
        assert!(follows(
            "https://github.com/o/r/raw/main/a.png",
            "https://raw.githubusercontent.com/o/r/main/a.png"
        ));
        assert!(follows(
            "https://avatars.ghe.example/u/1",
            "https://ghe.example/avatars/u/1"
        ));
        // A Camo or signed URL never leads off GitHub.
        assert!(!follows(
            "https://camo.githubusercontent.com/ab/cd",
            "https://tracker.example/p.png"
        ));
        assert!(!follows(
            "https://private-user-images.githubusercontent.com/1/2.png?jwt=x",
            "https://evil.s3.amazonaws.com/a.png"
        ));
        assert!(!follows(
            "https://camo.githubusercontent.com/ab/cd",
            "http://raw.githubusercontent.com/o/r/main/a.png"
        ));
        // The S3 hop is github.com's; an Enterprise chain does not get it.
        assert!(!follows(
            "https://ghe.example/user-attachments/assets/1",
            "https://github-production-user-asset-6210df.s3.amazonaws.com/1.png"
        ));
        assert!(!follows(
            "https://github.com/user-attachments/assets/1",
            "https://github-production-user-asset-.s3.amazonaws.com/1.png"
        ));
        assert!(!may_follow_image_redirect(
            &url("https://github.com/a"),
            &[]
        ));
    }
}
