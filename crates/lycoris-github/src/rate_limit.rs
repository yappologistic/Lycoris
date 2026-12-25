//! Rate-limit headers: [`RateLimit`] parsed from every response, and when to call a refusal
//! "rate limited".
//!
//! GitHub sends `x-ratelimit-{limit,remaining,used,reset,resource}` on every authenticated
//! response. The docs call the headers authoritative and warn against exact-count logic, so
//! they are recorded as the latest word per resource and nothing is counted locally.

use chrono::{DateTime, TimeDelta, Utc};
use http::header::DATE;
use http::{HeaderMap, HeaderValue, StatusCode};
use serde::Deserialize;
use serde::de::IgnoredAny;

/// The primary rate limit of one resource, as of the latest response that reported it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RateLimit {
    /// Which budget this is.
    pub resource: RateResource,
    /// Requests (or GraphQL points) allowed per window.
    pub limit: u32,
    /// What is left in the current window.
    pub remaining: u32,
    /// When the window resets.
    pub reset_at: DateTime<Utc>,
}

/// The budgets GitHub tracks separately (`x-ratelimit-resource`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum RateResource {
    /// REST requests (5,000 per hour for a user).
    Core,
    /// GraphQL points (a separate 5,000 per hour).
    Graphql,
    /// The search endpoints.
    Search,
    /// Any budget this client does not track by name.
    Unknown,
}

impl RateResource {
    fn parse(name: &str) -> RateResource {
        match name {
            "core" => RateResource::Core,
            "graphql" => RateResource::Graphql,
            "search" => RateResource::Search,
            _ => RateResource::Unknown,
        }
    }
}

impl RateLimit {
    /// Reads the rate-limit headers, if the response has them (unauthenticated OAuth endpoints
    /// and some Enterprise servers send none).
    pub fn from_headers(headers: &HeaderMap) -> Option<RateLimit> {
        let reset = header_u64(headers, "x-ratelimit-reset")?;
        Some(RateLimit {
            resource: RateResource::parse(header_str(headers, "x-ratelimit-resource")?),
            limit: header_u64(headers, "x-ratelimit-limit")?.try_into().ok()?,
            remaining: header_u64(headers, "x-ratelimit-remaining")?
                .try_into()
                .ok()?,
            reset_at: DateTime::from_timestamp(i64::try_from(reset).ok()?, 0)?,
        })
    }
}

/// When a refused request (403 or 429) may be retried, if the refusal is a rate limit:
///
/// - `retry-after` (secondary limits): that many seconds after the response's `Date`, or the
///   date it names, when that is a wait at all;
/// - `x-ratelimit-remaining: 0` (primary limit): at `x-ratelimit-reset`;
/// - a body mentioning a rate limit, `x-ratelimit-remaining: 0` without a reset time, or a
///   `retry-after` that is no wait: one minute after `Date`, the wait GitHub's best-practices
///   page recommends.
///
/// `None` means the refusal is not about rate limits (a permission problem, for instance).
/// `Date` anchors the relative cases so the result does not depend on the local clock.
pub(crate) fn retry_at(headers: &HeaderMap, body: &[u8]) -> Option<DateTime<Utc>> {
    let wait = retry_after(headers);
    if let Some(wait) = wait.filter(is_a_wait) {
        let retry = sent_at(headers).checked_add_signed(wait);
        return Some(retry.unwrap_or(DateTime::<Utc>::MAX_UTC));
    }
    let exhausted = header_u64(headers, "x-ratelimit-remaining") == Some(0);
    if exhausted
        && let Some(reset) = header_u64(headers, "x-ratelimit-reset")
            .and_then(|reset| i64::try_from(reset).ok())
            .and_then(|reset| DateTime::from_timestamp(reset, 0))
    {
        // Read directly: the other rate-limit headers (`x-ratelimit-resource` in particular)
        // need not be present for the reset time to be known.
        return Some(reset);
    }
    (exhausted || wait.is_some() || names_rate_limit(&String::from_utf8_lossy(body)))
        .then(|| sent_at(headers) + TimeDelta::minutes(1))
}

/// How the [`Scheduler`](crate::Scheduler) should hold a host back after a response, per
/// GitHub's "Rate limits for the REST API" and "Rate limits and query limits for the GraphQL
/// API" pages (checked 2026-12-04).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// `retry-after` on a 403 or 429: send nothing to the host until then.
    RetryAfter(DateTime<Utc>),
    /// `x-ratelimit-remaining: 0`: this budget is spent until `reset_at`. REST answers 403 or
    /// 429; the GraphQL primary limit answers 200 with an error. Also the last successful
    /// request of a window, after which the next one would be refused.
    Exhausted {
        /// The spent budget, when the response named it.
        resource: Option<RateResource>,
        /// When it refills.
        reset_at: DateTime<Utc>,
    },
    /// A 403 or 429 about a secondary limit with no wait given (or one of no time at all, such
    /// as a date a proxy keeps repeating after it has passed): wait a minute, then
    /// exponentially longer while refusals continue.
    Secondary,
}

/// Classifies a response for the scheduler; `None` when it is not about rate limits. `now`
/// anchors `retry-after` (the scheduler's clock, not the response's `Date`). Bodies are read
/// only for 403 and 429, so a 200 body that happens to mention rate limits counts for nothing.
pub(crate) fn refusal(
    status: StatusCode,
    headers: &HeaderMap,
    body: &[u8],
    now: DateTime<Utc>,
) -> Option<Refusal> {
    let refused = matches!(
        status,
        StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS
    );
    let wait = retry_after(headers);
    if refused && let Some(wait) = wait.filter(is_a_wait) {
        let until = now
            .checked_add_signed(wait)
            .unwrap_or(DateTime::<Utc>::MAX_UTC);
        return Some(Refusal::RetryAfter(until));
    }
    let exhausted = header_u64(headers, "x-ratelimit-remaining") == Some(0);
    if exhausted
        && let Some(reset_at) = header_u64(headers, "x-ratelimit-reset")
            .and_then(|reset| i64::try_from(reset).ok())
            .and_then(|reset| DateTime::from_timestamp(reset, 0))
    {
        return Some(Refusal::Exhausted {
            resource: header_str(headers, "x-ratelimit-resource").map(RateResource::parse),
            reset_at,
        });
    }
    let mentions_limit = || names_rate_limit(&String::from_utf8_lossy(body));
    (refused && (exhausted || wait.is_some() || mentions_limit())).then_some(Refusal::Secondary)
}

/// Whether an error of a GraphQL answer is a rate limit, by its `type` and message: the primary
/// limit comes with either type, a secondary one with only its message. An error of any other
/// type is not one, whatever it quotes (a check may be named "rate limit tests").
pub(crate) fn graphql_limit(kind: Option<&str>, message: &str) -> bool {
    match kind {
        Some(kind) => matches!(kind, "RATE_LIMITED" | "RATE_LIMIT"),
        None => names_rate_limit(message),
    }
}

/// Whether the 200 answer to a GraphQL request is a rate-limit refusal: no data, and a first
/// error (the one the caller is told) that is a rate limit ([`graphql_limit`]).
pub(crate) fn graphql_refused(body: &[u8]) -> bool {
    #[derive(Deserialize)]
    struct Answer {
        data: Option<IgnoredAny>,
        #[serde(default)]
        errors: Vec<Error>,
    }
    #[derive(Deserialize)]
    struct Error {
        #[serde(rename = "type")]
        kind: Option<String>,
        #[serde(default)]
        message: String,
    }
    /// A refusal is one short error; a longer body is an answer, not worth reading twice.
    const LONGEST_REFUSAL: usize = 4 * 1024;
    body.len() <= LONGEST_REFUSAL
        && serde_json::from_slice::<Answer>(body).is_ok_and(|answer| {
            answer.data.is_none()
                && answer
                    .errors
                    .first()
                    .is_some_and(|error| graphql_limit(error.kind.as_deref(), &error.message))
        })
}

/// Whether GitHub's `text` is about a rate limit, primary or secondary.
fn names_rate_limit(text: &str) -> bool {
    text.to_ascii_lowercase().contains("rate limit")
}

/// The clock difference below which a server's times are taken as they are: `Date` has whole
/// seconds, and no clock is exact.
const CLOCK_TOLERANCE: TimeDelta = TimeDelta::minutes(1);

/// Rewrites the times in an answer's headers (`Date`, `x-ratelimit-reset`) from the server's
/// clock to this computer's, when the two are more than [`CLOCK_TOLERANCE`] apart. Everything
/// after compares those times with the local clock: on a computer two hours ahead the reset
/// would look long gone, so nothing would wait for it, and on one two hours behind everything
/// would wait two hours too long.
///
/// By this computer's clock the request left at `sent` and its answer was whole at `now`, so
/// the server wrote `Date` in between: one within that span shows no difference, however long
/// the answer took, and one outside it shows at least the difference to the nearer end.
pub(crate) fn to_local_clock(headers: &mut HeaderMap, sent: DateTime<Utc>, now: DateTime<Utc>) {
    let Some(date) = header_date(headers, "date") else {
        return;
    };
    let ahead = date.clamp(sent.min(now), now) - date;
    if ahead.abs() < CLOCK_TOLERANCE {
        return;
    }
    if let Some(reset) = header_u64(headers, "x-ratelimit-reset")
        .and_then(|reset| i64::try_from(reset).ok())
        .and_then(|reset| reset.checked_add(ahead.num_seconds()))
        .filter(|reset| *reset >= 0)
    {
        headers.insert("x-ratelimit-reset", HeaderValue::from(reset));
    }
    if let Some(retry) = header_date(headers, "retry-after")
        && let Some(retry) = retry.checked_add_signed(ahead).and_then(http_date)
    {
        headers.insert("retry-after", retry);
    }
    if let Some(date) = date.checked_add_signed(ahead).and_then(http_date) {
        headers.insert(DATE, date);
    }
}

/// `at` as an HTTP date (`Fri, 04 Dec 2026 06:27:34 GMT`).
fn http_date(at: DateTime<Utc>) -> Option<HeaderValue> {
    HeaderValue::from_str(&at.format("%a, %d %b %Y %H:%M:%S GMT").to_string()).ok()
}

/// When the server sent the answer, by its own clock (this computer's without a `Date`).
fn sent_at(headers: &HeaderMap) -> DateTime<Utc> {
    header_date(headers, "date").unwrap_or_else(Utc::now)
}

/// Whether `retry-after` asks for any wait. Taken at its word, "0" or a date already past on
/// every refusal would have the same request asked again at once, for as long as it is refused.
fn is_a_wait(wait: &TimeDelta) -> bool {
    *wait > TimeDelta::zero()
}

/// How long `retry-after` asks to wait from the answer on: seconds, or a date (RFC 9110,
/// section 10.2.3). Not always a wait ([`is_a_wait`]).
fn retry_after(headers: &HeaderMap) -> Option<TimeDelta> {
    if let Some(seconds) = header_u64(headers, "retry-after") {
        let wait = i64::try_from(seconds).ok().and_then(TimeDelta::try_seconds);
        return Some(wait.unwrap_or(TimeDelta::MAX));
    }
    let until = header_date(headers, "retry-after")?;
    Some(until - sent_at(headers))
}

fn header_date(headers: &HeaderMap, name: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc2822(header_str(headers, name)?)
        .ok()
        .map(|date| date.with_timezone(&Utc))
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name)?.to_str().ok().map(str::trim)
}

fn header_u64(headers: &HeaderMap, name: &str) -> Option<u64> {
    header_str(headers, name)?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.insert(*name, value.parse().unwrap());
        }
        map
    }

    fn at(timestamp: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(timestamp, 0).unwrap()
    }

    #[test]
    fn parses_the_primary_limit() {
        let parsed = RateLimit::from_headers(&headers(&[
            ("x-ratelimit-limit", "5000"),
            ("x-ratelimit-remaining", "4998"),
            ("x-ratelimit-reset", "1796369248"),
            ("x-ratelimit-resource", "graphql"),
            ("x-ratelimit-used", "2"),
        ]));
        assert_eq!(
            parsed,
            Some(RateLimit {
                resource: RateResource::Graphql,
                limit: 5000,
                remaining: 4998,
                reset_at: at(1_796_369_248),
            })
        );
        assert_eq!(RateLimit::from_headers(&headers(&[])), None);
    }

    #[test]
    fn retry_after_counts_from_the_date_header() {
        let refused = headers(&[
            ("date", "Fri, 04 Dec 2026 06:27:34 GMT"),
            ("retry-after", "30"),
            ("x-ratelimit-remaining", "4000"),
        ]);
        let expected = DateTime::parse_from_rfc3339("2026-12-04T06:28:04Z").unwrap();
        assert_eq!(retry_at(&refused, b""), Some(expected.with_timezone(&Utc)));
    }

    /// RFC 9110 lets `Retry-After` be a date, which proxies in front of a server send.
    #[test]
    fn retry_after_may_be_a_date() {
        let refused = headers(&[
            ("date", "Fri, 04 Dec 2026 01:00:00 GMT"),
            ("retry-after", "Fri, 04 Dec 2026 01:02:00 GMT"),
        ]);
        let expected = DateTime::parse_from_rfc3339("2026-12-04T01:02:00Z").unwrap();
        assert_eq!(retry_at(&refused, b""), Some(expected.with_timezone(&Utc)));
        // The scheduler waits as long as the server said, counted on its own clock.
        assert_eq!(
            refusal(StatusCode::FORBIDDEN, &refused, b"", now()),
            Some(Refusal::RetryAfter(now() + TimeDelta::seconds(120)))
        );
    }

    #[test]
    fn exhausted_primary_limit_waits_for_the_reset() {
        let refused = headers(&[
            ("x-ratelimit-limit", "5000"),
            ("x-ratelimit-remaining", "0"),
            ("x-ratelimit-reset", "1796369248"),
            ("x-ratelimit-resource", "core"),
        ]);
        assert_eq!(retry_at(&refused, b"{}"), Some(at(1_796_369_248)));
    }

    /// Enterprise servers and proxies may drop headers: the reset alone is enough, and an
    /// exhausted limit without one is still a rate limit.
    #[test]
    fn exhausted_primary_limit_needs_only_the_reset_header() {
        let refused = headers(&[
            ("x-ratelimit-remaining", "0"),
            ("x-ratelimit-reset", "1796369248"),
        ]);
        assert_eq!(retry_at(&refused, b"{}"), Some(at(1_796_369_248)));

        let no_reset = headers(&[
            ("date", "Fri, 04 Dec 2026 06:27:34 GMT"),
            ("x-ratelimit-remaining", "0"),
        ]);
        let expected = DateTime::parse_from_rfc3339("2026-12-04T06:28:34Z").unwrap();
        assert_eq!(
            retry_at(&no_reset, b"{}"),
            Some(expected.with_timezone(&Utc))
        );
    }

    #[test]
    fn secondary_limit_without_headers_waits_a_minute() {
        let refused = headers(&[("date", "Fri, 04 Dec 2026 06:27:34 GMT")]);
        let body = br#"{"message":"You have exceeded a secondary rate limit."}"#;
        let expected = DateTime::parse_from_rfc3339("2026-12-04T06:28:34Z").unwrap();
        assert_eq!(retry_at(&refused, body), Some(expected.with_timezone(&Utc)));
    }

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-12-04T06:30:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    #[test]
    fn refusal_reads_retry_after_from_the_scheduler_clock() {
        let refused = headers(&[
            ("date", "Fri, 04 Dec 2026 01:00:00 GMT"),
            ("retry-after", "30"),
        ]);
        assert_eq!(
            refusal(StatusCode::TOO_MANY_REQUESTS, &refused, b"", now()),
            Some(Refusal::RetryAfter(now() + TimeDelta::seconds(30)))
        );
        // `retry-after` on a success is not a refusal.
        assert_eq!(refusal(StatusCode::OK, &refused, b"", now()), None);
    }

    #[test]
    fn refusal_spots_a_spent_budget_even_on_a_200() {
        let spent = headers(&[
            ("x-ratelimit-remaining", "0"),
            ("x-ratelimit-reset", "1796369248"),
            ("x-ratelimit-resource", "graphql"),
        ]);
        let expected = Some(Refusal::Exhausted {
            resource: Some(RateResource::Graphql),
            reset_at: at(1_796_369_248),
        });
        assert_eq!(refusal(StatusCode::OK, &spent, b"{}", now()), expected);
        assert_eq!(
            refusal(StatusCode::FORBIDDEN, &spent, b"{}", now()),
            expected
        );
    }

    #[test]
    fn refusal_without_a_wait_is_secondary_and_other_403s_are_nothing() {
        let body = br#"{"message":"You have exceeded a secondary rate limit."}"#;
        assert_eq!(
            refusal(StatusCode::FORBIDDEN, &headers(&[]), body, now()),
            Some(Refusal::Secondary)
        );
        assert_eq!(refusal(StatusCode::OK, &headers(&[]), body, now()), None);
        let permission = br#"{"message":"Must have admin rights to Repository."}"#;
        assert_eq!(
            refusal(StatusCode::FORBIDDEN, &headers(&[]), permission, now()),
            None
        );
    }

    #[test]
    fn a_permission_refusal_is_not_a_rate_limit() {
        let refused = headers(&[("x-ratelimit-remaining", "4999")]);
        let body = br#"{"message":"Resource not accessible by integration"}"#;
        assert_eq!(retry_at(&refused, body), None);
    }
}
