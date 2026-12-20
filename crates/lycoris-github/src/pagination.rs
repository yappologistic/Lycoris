//! REST pagination: the `Link` header, [`PageCursor`] and [`Page`], and the listings read
//! whole ([`Client::paged_fetched`]).
//!
//! GitHub returns the next page as an absolute URL in `Link: <…>; rel="next"`. It is followed
//! verbatim, because some endpoints switch to another path for later pages
//! (`/repositories/<id>/…`) or use cursors instead of page numbers. Links are followed only on
//! the client's own API host ([`Client::next_cursor`], [`Client::page_url`]).
//!
//! # Revalidating a listing of several pages
//!
//! A listing read whole (a run's jobs, its artifacts, a commit's check runs) keeps one ETag per
//! page with the page's URL, so a poll sends every page conditionally: an unchanged listing
//! costs one 304 per page, and 304s are free against the primary rate limit. The pages are
//! revalidated in order; at the first page that changed, the pages before it (whose bodies a
//! 304 does not carry) are read again and the rest are followed from the changed page's links.
//!
//! This is sound only when any change shows on every page. The Actions and Checks listings
//! carry the listing's `total_count` in each page, so an added or removed item changes every
//! page's ETag; an item that changed in place changes its own page. A listing whose pages lack
//! a `total_count` (a plain JSON array, such as check annotations) keeps no validator once it
//! spans several pages, since a page added after a full last page would go unnoticed.

use http::Method;
use serde::{Deserialize, Serialize};
use url::Url;

use crate::client::{Conditional, FromBody, etag_of};
use crate::error::ApiError;
use crate::transport::Response;
use crate::{Client, Fetched};

/// One page of a paginated list, plus where the next one starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page<T> {
    /// The items on this page, in GitHub's order.
    pub items: Vec<T>,
    /// The cursor of the following page; `None` on the last page.
    pub next: Option<PageCursor>,
}

/// Where a page starts: the first page, or a `next` link from a previous page. Opaque to
/// callers; links are only ever followed on the host that produced them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageCursor(pub(crate) Cursor);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Cursor {
    First,
    Next(Url),
}

impl PageCursor {
    /// The first page.
    pub fn first() -> PageCursor {
        PageCursor(Cursor::First)
    }
}

/// One page's validator in a multi-page listing's ETag.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct PageValidator {
    /// The page's URL, as GitHub linked it (the first page's is the listing's own URL).
    url: String,
    /// The page's ETag, verbatim.
    etag: String,
}

/// The validators an ETag passed to [`Client::paged_fetched`] stands for: a plain ETag is the
/// first page's (a listing that fit one page), a JSON array is one per page. No ETag starts
/// with `[` (they are quoted, optionally behind `W/`), so the two cannot be confused.
fn page_validators(first: &Url, etag: Option<&str>) -> Vec<PageValidator> {
    let Some(etag) = etag else {
        return Vec::new();
    };
    if !etag.starts_with('[') {
        return vec![PageValidator {
            url: first.as_str().to_owned(),
            etag: etag.to_owned(),
        }];
    }
    let pages: Vec<PageValidator> = serde_json::from_str(etag).unwrap_or_default();
    // Validators recorded for another first page (the query changed) vouch for nothing here.
    if pages.first().is_some_and(|page| page.url == first.as_str()) {
        pages
    } else {
        Vec::new()
    }
}

/// The ETag that revalidates `pages` next time: the plain ETag of a single page, or one
/// validator per page when every page carries the listing's `total_count` (see the module
/// docs). `None` when a page has no ETag.
fn listing_etag(pages: &[(Url, Response)]) -> Option<String> {
    if let [(_, only)] = pages {
        return etag_of(only);
    }
    let counted = pages.iter().all(|(_, page)| {
        /// Only the field's presence is checked.
        #[derive(Deserialize)]
        struct Counted {
            #[serde(rename = "total_count")]
            _total_count: serde::de::IgnoredAny,
        }
        // serde would also read a struct from a JSON array, so only an object counts.
        page.body.trim_ascii_start().starts_with(b"{")
            && serde_json::from_slice::<Counted>(&page.body).is_ok()
    });
    if !counted {
        return None;
    }
    let validators = pages
        .iter()
        .map(|(url, page)| {
            etag_of(page).map(|etag| PageValidator {
                url: url.as_str().to_owned(),
                etag,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    serde_json::to_string(&validators).ok()
}

/// The cached body of a listing read whole: the JSON array of its pages' bodies, which the
/// model's [`FromBody`] reads.
pub(crate) fn pages_body<'a>(pages: impl IntoIterator<Item = &'a Response>) -> Vec<u8> {
    let mut body = vec![b'['];
    for (index, page) in pages.into_iter().enumerate() {
        if index > 0 {
            body.push(b',');
        }
        body.extend_from_slice(&page.body);
    }
    body.push(b']');
    body
}

impl Client {
    /// Reads a listing whole: its first page at `url` and every page GitHub links after it, up
    /// to `max_pages` (a longer listing is cut there, with a warning). `etag` is what an
    /// earlier [`Fetched::Fresh`] returned; every page it vouches for
    /// is revalidated (see the module docs), and when none changed the answer is
    /// [`Fetched::NotModified`]. The returned ETag is opaque.
    pub(crate) async fn paged_fetched<T: FromBody>(
        &self,
        url: Url,
        route: &'static str,
        etag: Option<&str>,
        max_pages: usize,
    ) -> Result<Fetched<T>, ApiError> {
        let validators = page_validators(&url, etag);
        let mut pages: Vec<(Url, Response)> = Vec::new();
        if validators.is_empty() {
            let first = self
                .send_ok(self.request(Method::GET, url.clone(), route)?)
                .await?;
            pages.push((url.clone(), first));
        } else {
            // Revalidate page by page until one changed; the unchanged ones before it are read
            // again, since a 304 brings no body.
            let mut unchanged = Vec::new();
            for validator in &validators {
                let page_url = self.validated_page_url(&validator.url, &url)?;
                match self
                    .get_conditional(page_url.clone(), route, Some(&validator.etag))
                    .await?
                {
                    Conditional::NotModified => unchanged.push(page_url),
                    Conditional::Fresh(changed) => {
                        for page_url in unchanged.drain(..) {
                            let page = self
                                .send_ok(self.request(Method::GET, page_url.clone(), route)?)
                                .await?;
                            pages.push((page_url, page));
                        }
                        pages.push((page_url, changed));
                        break;
                    }
                }
            }
            if pages.is_empty() {
                return Ok(Fetched::NotModified);
            }
        }
        // A truncated listing is what the caller asked for (`max_pages`); it is logged.
        self.follow_pages(&mut pages, &url, route, max_pages)
            .await?;
        let etag = listing_etag(&pages);
        let body = pages_body(pages.iter().map(|(_, page)| page));
        Ok(Fetched::Fresh {
            value: T::from_body(&body)?,
            etag,
            body: body.into(),
        })
    }

    /// Appends the pages linked after the last of `pages` (whose first page is `first`), until
    /// GitHub links no more or `max_pages` are read. Returns whether pages were left unread:
    /// the listing is truncated, so what is not in it may still exist.
    pub(crate) async fn follow_pages(
        &self,
        pages: &mut Vec<(Url, Response)>,
        first: &Url,
        route: &'static str,
        max_pages: usize,
    ) -> Result<bool, ApiError> {
        let mut next = pages.last().and_then(|(_, page)| self.next_cursor(page));
        while let Some(cursor) = next.take() {
            if pages.len() >= max_pages {
                tracing::warn!(route, "listing truncated after {max_pages} pages");
                return Ok(true);
            }
            let page_url = self.page_url(cursor, first.clone())?;
            let page = self
                .send_ok(self.request(Method::GET, page_url.clone(), route)?)
                .await?;
            next = self.next_cursor(&page);
            pages.push((page_url, page));
        }
        Ok(false)
    }

    /// A stored page URL, accepted only on this host's API (the token goes with it).
    fn validated_page_url(&self, stored: &str, first: &Url) -> Result<Url, ApiError> {
        if stored == first.as_str() {
            return Ok(first.clone());
        }
        Url::parse(stored)
            .ok()
            .filter(|url| self.is_api_url(url))
            .ok_or_else(|| ApiError::Validation {
                messages: vec!["a stored page link is not on this host's API".to_owned()],
            })
    }
}

/// The `rel="next"` target of a `Link` header value, if there is one and it parses.
pub(crate) fn next_link(link: &str) -> Option<Url> {
    let mut rest = link;
    while let Some(open) = rest.find('<') {
        let after_open = rest.get(open + 1..)?;
        let close = after_open.find('>')?;
        let target = after_open.get(..close)?;
        let after_close = after_open.get(close + 1..)?;
        // Parameters run until the next link (`, <`) or the end.
        let params_end = after_close.find('<').unwrap_or(after_close.len());
        let params = after_close.get(..params_end)?;
        if params.split(';').any(is_rel_next) {
            return Url::parse(target).ok();
        }
        rest = after_close.get(params_end..)?;
    }
    None
}

fn is_rel_next(param: &str) -> bool {
    let Some((name, value)) = param.split_once('=') else {
        return false;
    };
    name.trim().eq_ignore_ascii_case("rel")
        && value
            .trim()
            .trim_end_matches(',')
            .trim()
            .trim_matches('"')
            .split_ascii_whitespace()
            .any(|rel| rel.eq_ignore_ascii_case("next"))
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;
    use http::{HeaderMap, HeaderValue, StatusCode};

    use super::{PageValidator, listing_etag, next_link, page_validators};
    use crate::transport::Response;

    fn page(url: &str, etag: &str, body: &str) -> (url::Url, Response) {
        let mut headers = HeaderMap::new();
        headers.insert("etag", HeaderValue::from_str(etag).unwrap());
        let response = Response {
            status: StatusCode::OK,
            headers,
            body: Bytes::from(body.to_owned()),
        };
        (url::Url::parse(url).unwrap(), response)
    }

    #[test]
    fn counted_pages_keep_one_validator_each_and_read_back() {
        let first = "https://api.github.com/x?per_page=100";
        let second = "https://api.github.com/x?per_page=100&page=2";
        let pages = [
            page(first, "\"a\"", r#"{"total_count":101,"jobs":[]}"#),
            page(second, "\"b\"", r#"{"total_count":101,"jobs":[]}"#),
        ];
        let etag = listing_etag(&pages).unwrap();
        let read = page_validators(&url::Url::parse(first).unwrap(), Some(&etag));
        assert_eq!(
            read,
            [
                PageValidator {
                    url: first.to_owned(),
                    etag: "\"a\"".to_owned()
                },
                PageValidator {
                    url: second.to_owned(),
                    etag: "\"b\"".to_owned()
                },
            ]
        );
        // Recorded for another query, they vouch for nothing.
        let other = url::Url::parse("https://api.github.com/x?per_page=50").unwrap();
        assert_eq!(page_validators(&other, Some(&etag)), Vec::new());
    }

    #[test]
    fn uncounted_pages_keep_no_validator() {
        // A plain array has no total: a page added after a full last page would go unseen.
        let pages = [
            page("https://api.github.com/a?page=1", "\"a\"", "[1]"),
            page("https://api.github.com/a?page=2", "\"b\"", "[2]"),
        ];
        assert_eq!(listing_etag(&pages), None);
        // One page keeps its plain ETag either way.
        assert_eq!(listing_etag(&pages[..1]).as_deref(), Some("\"a\""));
    }

    fn check(link: &str, expected: Option<&str>) {
        assert_eq!(
            next_link(link).as_ref().map(url::Url::as_str),
            expected,
            "{link}"
        );
    }

    #[test]
    fn finds_next_among_other_relations() {
        // Recorded from `GET /user/repos` and `GET …/check-runs` (2026-12-04).
        check(
            r#"<https://api.github.com/user/repos?per_page=1&sort=pushed&page=2>; rel="next", <https://api.github.com/user/repos?per_page=1&sort=pushed&page=39>; rel="last""#,
            Some("https://api.github.com/user/repos?per_page=1&sort=pushed&page=2"),
        );
        check(
            r#"<https://api.github.com/repositories/1/check-runs?page=1>; rel="prev", <https://api.github.com/repositories/1/check-runs?page=1>; rel="first""#,
            None,
        );
        check(
            r#"<https://api.github.com/x?page=1>; rel="first", <https://api.github.com/x?q=a,b&page=3>; rel="next""#,
            Some("https://api.github.com/x?q=a,b&page=3"),
        );
    }

    #[test]
    fn accepts_relation_lists_and_odd_spacing() {
        check(
            r#"<https://api.github.com/x?page=2>;rel="next last""#,
            Some("https://api.github.com/x?page=2"),
        );
        check(
            r"<https://api.github.com/x?page=2> ; REL=next",
            Some("https://api.github.com/x?page=2"),
        );
    }

    #[test]
    fn ignores_garbage() {
        check("", None);
        check("not a link header", None);
        check(r#"<https://api.github.com/x; rel="next""#, None);
        check(r#"<not a url>; rel="next""#, None);
        check(r#"<https://api.github.com/x>; rel="nextpage""#, None);
    }
}
