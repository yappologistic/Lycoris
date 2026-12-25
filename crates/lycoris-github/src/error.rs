//! [`ApiError`]: every way a GitHub call can fail, sorted into what callers branch on.

use chrono::{DateTime, Utc};
use http::StatusCode;
use serde::{Deserialize, Deserializer};
use serde_json::Value;

use crate::rate_limit;
use crate::transport::{Response, TransportError};

/// A failed GitHub call.
///
/// The variants are the cases the app treats differently: sign in again, authorise SSO, wait,
/// hide the feature, show the field errors, link to the existing pull request. Everything else
/// is [`ApiError::Http`] with GitHub's message for the details view.
#[derive(Debug, thiserror::Error)]
pub enum ApiError {
    /// 401: the token is missing, expired or revoked. The account is signed out.
    #[error("GitHub rejected the token")]
    Unauthorized,
    /// 403 with `X-GitHub-SSO: required`: an organisation enforces SAML single sign-on and this
    /// token has not been authorised for it. `url` starts the authorisation in the browser.
    #[error("single sign-on is required for this organization")]
    SsoRequired {
        /// GitHub's authorisation URL from the header.
        url: String,
    },
    /// 403 or 429 caused by a primary or secondary rate limit. Retry after `reset_at`.
    #[error("rate limited by GitHub until {reset_at}")]
    RateLimited {
        /// When requests may resume.
        reset_at: DateTime<Utc>,
    },
    /// 404, or a GraphQL `NOT_FOUND`: the resource does not exist or the token cannot see it.
    #[error("not found on GitHub")]
    NotFound,
    /// 422: GitHub refused the input. `messages` are GitHub's own words, one per problem.
    #[error("GitHub refused the request: {}", messages.join("; "))]
    Validation {
        /// One line per problem, in GitHub's order.
        messages: Vec<String>,
    },
    /// Creating a pull request failed because one is already open for the branch. `url` is
    /// that pull request's page, when it could be looked up.
    #[error("a pull request already exists for this branch")]
    AlreadyExists {
        /// The open pull request's web URL.
        url: Option<String>,
    },
    /// Any other unsuccessful status.
    #[error("GitHub answered {status}")]
    Http {
        /// The status code.
        status: StatusCode,
        /// GitHub's `message`, when the body had one.
        message: Option<String>,
    },
    /// A GraphQL schema error (`undefinedField`, `undefinedType`, `argumentNotAccepted`,
    /// `argumentLiteralsIncompatible`): this server's schema lacks something the document
    /// uses, as on an Enterprise server older than the feature. Hide the feature's control for the host (`Capabilities` in lycoris-state)
    /// rather than show it broken; asking again gives the same answer.
    #[error("this GitHub server does not support the request: {message}")]
    Unsupported {
        /// GitHub's message for the first schema error.
        message: String,
    },
    /// A GraphQL query came back with errors this client does not map to another variant.
    #[error("GitHub could not run the query: {}", messages.join("; "))]
    GraphQl {
        /// The `message` of each error, in order.
        messages: Vec<String>,
    },
    /// No response arrived (offline, timeout, TLS).
    #[error("could not reach GitHub")]
    Transport(#[from] TransportError),
    /// The response did not have the expected shape.
    #[error("unexpected response from `{route}`")]
    Decode {
        /// The endpoint template, such as `GET /repos/{owner}/{repo}`.
        route: &'static str,
        /// What serde could not read.
        #[source]
        source: serde_json::Error,
    },
}

/// The JSON body GitHub sends with REST errors.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct ErrorBody {
    pub(crate) message: Option<String>,
    #[serde(deserialize_with = "problems")]
    pub(crate) errors: Vec<FieldError>,
}

/// Reads `errors` whatever its shape: usually a list of objects, but a refused review sends a
/// list of plain strings, and other endpoints one string or null. An entry of another shape is
/// left out, so it cannot hide the rest of the body.
fn problems<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<FieldError>, D::Error> {
    let entries = match Value::deserialize(deserializer)? {
        Value::Array(entries) => entries,
        single => vec![single],
    };
    Ok(entries
        .into_iter()
        .filter_map(|entry| match entry {
            Value::String(message) => Some(FieldError {
                message: Some(message),
                ..FieldError::default()
            }),
            Value::Object(_) => serde_json::from_value(entry).ok(),
            _ => None,
        })
        .collect())
}

/// One entry of a 422's `errors` array.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct FieldError {
    message: Option<String>,
    resource: Option<String>,
    field: Option<String>,
    code: Option<String>,
}

impl FieldError {
    /// GitHub's message, or `Resource.field code` when it sent only codes.
    pub(crate) fn describe(&self) -> String {
        if let Some(message) = &self.message {
            return message.clone();
        }
        let subject = match (&self.resource, &self.field) {
            (Some(resource), Some(field)) => format!("{resource}.{field}"),
            (Some(only), None) | (None, Some(only)) => only.clone(),
            (None, None) => "request".to_owned(),
        };
        format!("{subject} {}", self.code.as_deref().unwrap_or("invalid"))
    }
}

impl ErrorBody {
    pub(crate) fn parse(body: &[u8]) -> ErrorBody {
        serde_json::from_slice(body).unwrap_or_default()
    }

    /// One line per problem: the field errors, or the top-level message when there are none.
    pub(crate) fn messages(&self) -> Vec<String> {
        if self.errors.is_empty() {
            self.message.iter().cloned().collect()
        } else {
            self.errors.iter().map(FieldError::describe).collect()
        }
    }
}

/// Maps an unsuccessful response (not 2xx, and not a 304 the caller asked for) to an error.
pub(crate) fn from_response(response: &Response) -> ApiError {
    let status = response.status;
    match status {
        StatusCode::UNAUTHORIZED => ApiError::Unauthorized,
        StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS => {
            if status == StatusCode::FORBIDDEN
                && let Some(url) = sso_url(response)
            {
                return ApiError::SsoRequired { url };
            }
            if let Some(reset_at) = rate_limit::retry_at(&response.headers, &response.body) {
                return ApiError::RateLimited { reset_at };
            }
            http_error(response)
        }
        StatusCode::NOT_FOUND => ApiError::NotFound,
        StatusCode::UNPROCESSABLE_ENTITY => ApiError::Validation {
            messages: ErrorBody::parse(&response.body).messages(),
        },
        _ => http_error(response),
    }
}

fn http_error(response: &Response) -> ApiError {
    ApiError::Http {
        status: response.status,
        message: ErrorBody::parse(&response.body).message,
    }
}

/// The URL in `X-GitHub-SSO: required; url=<url>`. The other form of the header,
/// `partial-results; organizations=…`, only marks a list as filtered and is not an error.
///
/// The URL ends up behind an "Authorize" button that opens it, so only an `https://` address
/// with a host is kept. Every configured host, Enterprise Servers included, is reached over
/// HTTPS ([`Host`](crate::Host) builds only `https` URLs and the transport refuses plain HTTP),
/// so a header naming any other scheme (`http:`, `file:`, `javascript:`, a custom handler)
/// is broken or tampered with: it gives no URL, and the response is then an ordinary 403.
pub(crate) fn sso_url(response: &Response) -> Option<String> {
    let value = response.headers.get("x-github-sso")?.to_str().ok()?;
    let mut parts = value.split(';').map(str::trim);
    if !parts.next()?.eq_ignore_ascii_case("required") {
        return None;
    }
    let url = parts.find_map(|part| part.strip_prefix("url="))?;
    let parsed = url::Url::parse(url).ok()?;
    let web = parsed.scheme() == "https" && parsed.host().is_some();
    web.then(|| url.to_owned())
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;
    use http::HeaderMap;

    use super::*;

    fn response(status: u16, headers: &[(&'static str, &str)], body: &str) -> Response {
        let mut map = HeaderMap::new();
        for (name, value) in headers {
            map.insert(*name, value.parse().unwrap());
        }
        Response {
            status: StatusCode::from_u16(status).unwrap(),
            headers: map,
            body: Bytes::from(body.to_owned()),
        }
    }

    #[test]
    fn sso_required_carries_the_authorisation_url() {
        let refused = response(
            403,
            &[(
                "x-github-sso",
                "required; url=https://github.com/orgs/octo-org/sso?authorization_request=abc",
            )],
            r#"{"message":"Resource protected by organization SAML enforcement."}"#,
        );
        assert!(matches!(
            from_response(&refused),
            ApiError::SsoRequired { url } if url == "https://github.com/orgs/octo-org/sso?authorization_request=abc"
        ));
    }

    /// The URL is opened by a button, so only a web address survives.
    #[test]
    fn an_sso_url_that_is_not_a_web_address_gives_no_url() {
        for url in [
            "http://ghe.example.com/orgs/o/sso",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "x-scheme-handler://run",
            "not a url",
        ] {
            let refused = response(
                403,
                &[("x-github-sso", &format!("required; url={url}"))],
                r#"{"message":"Resource protected by organization SAML enforcement."}"#,
            );
            assert!(
                matches!(
                    from_response(&refused),
                    ApiError::Http {
                        status: StatusCode::FORBIDDEN,
                        ..
                    }
                ),
                "{url}"
            );
        }
        let enterprise = response(
            403,
            &[(
                "x-github-sso",
                "required; url=https://ghe.example.com/orgs/o/sso",
            )],
            "{}",
        );
        assert!(matches!(
            from_response(&enterprise),
            ApiError::SsoRequired { url } if url == "https://ghe.example.com/orgs/o/sso"
        ));
    }

    #[test]
    fn partial_sso_results_are_not_an_sso_error() {
        let refused = response(
            403,
            &[("x-github-sso", "partial-results; organizations=21955855")],
            r#"{"message":"Must have admin rights to Repository."}"#,
        );
        assert!(matches!(
            from_response(&refused),
            ApiError::Http { status: StatusCode::FORBIDDEN, message: Some(m) } if m == "Must have admin rights to Repository."
        ));
    }

    #[test]
    fn rate_limits_on_403_and_429() {
        for status in [403, 429] {
            let refused = response(
                status,
                &[
                    ("x-ratelimit-limit", "5000"),
                    ("x-ratelimit-remaining", "0"),
                    ("x-ratelimit-reset", "1796369248"),
                    ("x-ratelimit-resource", "core"),
                ],
                r#"{"message":"API rate limit exceeded"}"#,
            );
            assert!(matches!(
                from_response(&refused),
                ApiError::RateLimited { reset_at } if reset_at.timestamp() == 1_796_369_248
            ));
        }
    }

    #[test]
    fn validation_lists_each_problem() {
        let refused = response(
            422,
            &[],
            r#"{"message":"Validation Failed","errors":[
                {"resource":"PullRequest","code":"custom","message":"No commits between main and topic"},
                {"resource":"PullRequest","field":"base","code":"invalid"}]}"#,
        );
        assert!(matches!(
            from_response(&refused),
            ApiError::Validation { messages } if messages == ["No commits between main and topic", "PullRequest.base invalid"]
        ));
        let top_level = response(422, &[], r#"{"message":"No commit found for SHA: 0001"}"#);
        assert!(matches!(
            from_response(&top_level),
            ApiError::Validation { messages } if messages == ["No commit found for SHA: 0001"]
        ));
    }

    /// `errors` is not always a list of objects: refusing a review names the reason as a plain
    /// string, other endpoints send one string or null. The reason must reach the user.
    #[test]
    fn validation_reads_errors_sent_as_plain_strings() {
        let messages = |body: &str| match from_response(&response(422, &[], body)) {
            ApiError::Validation { messages } => messages,
            other => panic!("{other:?}"),
        };
        assert_eq!(
            messages(
                r#"{"message":"Unprocessable Entity",
                    "errors":["Can not approve your own pull request"]}"#
            ),
            ["Can not approve your own pull request"]
        );
        assert_eq!(
            messages(r#"{"message":"Validation Failed","errors":"Name is reserved"}"#),
            ["Name is reserved"]
        );
        assert_eq!(
            messages(r#"{"message":"Validation Failed","errors":null}"#),
            ["Validation Failed"]
        );
        // One entry this client cannot read does not hide the others.
        assert_eq!(
            messages(
                r#"{"message":"Validation Failed","errors":[7,
                    {"resource":"Label","field":"name","code":"already_exists"}]}"#
            ),
            ["Label.name already_exists"]
        );
    }

    #[test]
    fn other_statuses_keep_the_message() {
        assert!(matches!(
            from_response(&response(401, &[], "{}")),
            ApiError::Unauthorized
        ));
        assert!(matches!(
            from_response(&response(404, &[], "{}")),
            ApiError::NotFound
        ));
        assert!(matches!(
            from_response(&response(502, &[], "<html>bad gateway</html>")),
            ApiError::Http {
                status: StatusCode::BAD_GATEWAY,
                message: None
            }
        ));
    }
}
