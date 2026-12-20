//! Getting a token: the OAuth device flow ([`DeviceFlow`]), refreshing an expiring token, and
//! reading the token the GitHub CLI prints ([`token_from_gh`]).
//!
//! The device flow needs only a public client ID, no secret. It is a small state machine the
//! caller drives: [`DeviceFlow::start`] returns the code to show, then the caller calls
//! [`DeviceFlow::poll`] every [`DeviceAuthorization::interval`] on its own timer (this crate
//! never sleeps) until it gets a token or an error. `slow_down` answers lengthen the interval
//! inside the authorization, so the caller just keeps waiting for `interval()`.
//!
//! Signing in to a GitHub Enterprise Server starts with [`Client::server_meta`]
//! (`GET /api/v3/meta`): it confirms the address is a GitHub server and says which release it
//! runs, which picks the API version sent to it ([`Host::with_installed_version`]).

use std::sync::Arc;
use std::time::Duration;

use http::HeaderValue;
use http::Method;
use http::header::{ACCEPT, USER_AGENT};
use serde::Deserialize;

use crate::client::{Client, USER_AGENT_VALUE};
use crate::error::{self, ApiError};
use crate::transport::{Request, Response, Transport};
use crate::users::Scopes;
use crate::{Host, Secret};

/// The scopes Lycoris asks for: private repositories, pull requests, issues and notifications
/// (`repo`), organisation membership for team reviewers (`read:org`), pushing workflow files
/// (`workflow`), the user's email addresses for commit identities (`user:email`), and expiring
/// tokens with a refresh token (`offline_access`, ignored by servers that do not support it).
pub const DEFAULT_SCOPES: &[&str] = &[
    "repo",
    "read:org",
    "workflow",
    "user:email",
    "offline_access",
];

const GRANT_DEVICE_CODE: &str = "urn:ietf:params:oauth:grant-type:device_code";
const CODE_ROUTE: &str = "POST /login/device/code";
const TOKEN_ROUTE: &str = "POST /login/oauth/access_token";

/// Extra wait GitHub adds on `slow_down` when the response does not state the new interval.
const SLOW_DOWN_STEP: Duration = Duration::from_secs(5);

/// The poll interval is kept within these bounds whatever the host says (GitHub sends 5 s,
/// plus 5 s per `slow_down`): a host the user typed must not make the app poll it in a tight
/// loop, nor hand it a wait so long that adding to it overflows.
const MIN_INTERVAL: Duration = Duration::from_secs(1);
const MAX_INTERVAL: Duration = Duration::from_mins(5);

/// The longest a code is taken to stay valid (GitHub: 15 minutes), so a caller's deadline
/// (`now + expires_in`) never overflows.
const MAX_EXPIRES_IN: Duration = Duration::from_hours(1);

/// The OAuth device flow against one host's OAuth App.
pub struct DeviceFlow {
    host: Host,
    client_id: String,
    transport: Arc<dyn Transport>,
}

impl std::fmt::Debug for DeviceFlow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeviceFlow")
            .field("host", &self.host.name())
            .field("client_id", &self.client_id)
            .finish_non_exhaustive()
    }
}

/// A started device authorization: the code the user types at `verification_uri`.
pub struct DeviceAuthorization {
    device_code: Secret,
    /// The code to show, large and selectable (`WDJB-MJHT`).
    pub user_code: String,
    /// Where the user enters the code.
    pub verification_uri: String,
    /// How long the codes stay valid (15 minutes by default).
    pub expires_in: Duration,
    interval: Duration,
}

impl std::fmt::Debug for DeviceAuthorization {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeviceAuthorization")
            .field("device_code", &self.device_code)
            .field("user_code", &self.user_code)
            .field("verification_uri", &self.verification_uri)
            .field("expires_in", &self.expires_in)
            .field("interval", &self.interval)
            .finish()
    }
}

impl DeviceAuthorization {
    /// How long to wait before the next [`DeviceFlow::poll`]. Grows after `slow_down`.
    pub fn interval(&self) -> Duration {
        self.interval
    }
}

/// The result of one poll that did not fail.
#[derive(Debug)]
pub enum DevicePoll {
    /// The user has not finished yet; poll again after [`DeviceAuthorization::interval`].
    Pending,
    /// The user approved; here is the token.
    Authorized(DeviceToken),
}

/// A token issued by the device flow or a refresh.
pub struct DeviceToken {
    /// The access token.
    pub access_token: Secret,
    /// The scopes actually granted, which can be fewer than requested.
    pub scopes: Scopes,
    /// Lifetime of an expiring token; `None` for tokens that do not expire.
    pub expires_in: Option<Duration>,
    /// The single-use refresh token of an expiring token.
    pub refresh_token: Option<Secret>,
    /// Lifetime of the refresh token.
    pub refresh_token_expires_in: Option<Duration>,
}

impl std::fmt::Debug for DeviceToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeviceToken")
            .field("access_token", &self.access_token)
            .field("scopes", &self.scopes)
            .field("expires_in", &self.expires_in)
            .field("refresh_token", &self.refresh_token)
            .field("refresh_token_expires_in", &self.refresh_token_expires_in)
            .finish()
    }
}

/// Why the device flow (or a refresh) ended without a token.
#[derive(Debug, thiserror::Error)]
pub enum DeviceFlowError {
    /// The codes expired before the user finished; start again.
    #[error("the sign-in code expired")]
    Expired,
    /// The user cancelled on GitHub.
    #[error("sign-in was cancelled on GitHub")]
    Denied,
    /// The OAuth App does not have the device flow enabled (a configuration error).
    #[error("the OAuth app does not allow device sign-in")]
    Disabled,
    /// The refresh token is invalid, expired or already used; sign in again.
    #[error("the saved sign-in is no longer valid")]
    BadRefreshToken,
    /// GitHub rejected the request itself (wrong client ID, bad grant): a bug or a
    /// misconfiguration, with GitHub's error code.
    #[error("GitHub rejected the sign-in request: {code}")]
    Rejected {
        /// The OAuth error code, such as `incorrect_client_credentials`.
        code: String,
        /// GitHub's explanation.
        description: Option<String>,
    },
    /// The request failed before the OAuth layer (network, unexpected response).
    #[error(transparent)]
    Api(#[from] ApiError),
}

/// The JSON of both OAuth endpoints, success or error. Not `Debug`: it can hold a token.
#[derive(Deserialize)]
struct WireOAuth {
    device_code: Option<String>,
    user_code: Option<String>,
    verification_uri: Option<String>,
    expires_in: Option<u64>,
    interval: Option<u64>,
    access_token: Option<String>,
    scope: Option<String>,
    refresh_token: Option<String>,
    refresh_token_expires_in: Option<u64>,
    error: Option<String>,
    error_description: Option<String>,
}

impl DeviceFlow {
    /// A device flow for the OAuth App with `client_id` on `host`.
    pub fn new(
        host: Host,
        client_id: impl Into<String>,
        transport: Arc<dyn Transport>,
    ) -> DeviceFlow {
        DeviceFlow {
            host,
            client_id: client_id.into(),
            transport,
        }
    }

    /// Requests a device and user code for `scopes` (usually [`DEFAULT_SCOPES`]).
    pub async fn start(&self, scopes: &[&str]) -> Result<DeviceAuthorization, DeviceFlowError> {
        let form = form(&[("client_id", &self.client_id), ("scope", &scopes.join(" "))]);
        let wire = self
            .post(&["login", "device", "code"], CODE_ROUTE, form)
            .await?;
        if let Some(code) = wire.error {
            return Err(oauth_error(&code, wire.error_description));
        }
        let missing = |field| DeviceFlowError::Api(missing_field(CODE_ROUTE, field));
        Ok(DeviceAuthorization {
            device_code: Secret::new(wire.device_code.ok_or_else(|| missing("device_code"))?),
            user_code: wire.user_code.ok_or_else(|| missing("user_code"))?,
            verification_uri: wire
                .verification_uri
                .ok_or_else(|| missing("verification_uri"))?,
            expires_in: Duration::from_secs(wire.expires_in.ok_or_else(|| missing("expires_in"))?)
                .min(MAX_EXPIRES_IN),
            interval: Duration::from_secs(wire.interval.unwrap_or(5))
                .clamp(MIN_INTERVAL, MAX_INTERVAL),
        })
    }

    /// Asks once whether the user has approved. Call it no sooner than
    /// [`DeviceAuthorization::interval`] after the previous call.
    pub async fn poll(
        &self,
        authorization: &mut DeviceAuthorization,
    ) -> Result<DevicePoll, DeviceFlowError> {
        let form = form(&[
            ("client_id", &self.client_id),
            ("device_code", authorization.device_code.expose()),
            ("grant_type", GRANT_DEVICE_CODE),
        ]);
        match self.request_token(form).await {
            Ok(token) => Ok(DevicePoll::Authorized(token)),
            Err(OAuthOutcome::Pending) => Ok(DevicePoll::Pending),
            Err(OAuthOutcome::SlowDown { interval }) => {
                authorization.interval = interval
                    .map_or(
                        authorization.interval.saturating_add(SLOW_DOWN_STEP),
                        Duration::from_secs,
                    )
                    .clamp(MIN_INTERVAL, MAX_INTERVAL);
                Ok(DevicePoll::Pending)
            }
            Err(OAuthOutcome::Failed(error)) => Err(error),
        }
    }

    /// Trades a refresh token for a new token pair. Refresh tokens are single-use: the caller
    /// must store the new pair before using it, and never refresh twice in parallel.
    pub async fn refresh(&self, refresh_token: &Secret) -> Result<DeviceToken, DeviceFlowError> {
        let form = form(&[
            ("client_id", &self.client_id),
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token.expose()),
        ]);
        self.request_token(form)
            .await
            .map_err(|outcome| match outcome {
                OAuthOutcome::Failed(error) => error,
                // Only polling answers these; for a refresh they mean GitHub misbehaved.
                OAuthOutcome::Pending | OAuthOutcome::SlowDown { .. } => {
                    DeviceFlowError::Rejected {
                        code: "unexpected_pending".to_owned(),
                        description: None,
                    }
                }
            })
    }

    async fn request_token(&self, form: String) -> Result<DeviceToken, OAuthOutcome> {
        let wire = self
            .post(&["login", "oauth", "access_token"], TOKEN_ROUTE, form)
            .await
            .map_err(|error| OAuthOutcome::Failed(error.into()))?;
        match wire.error.as_deref() {
            None => {}
            Some("authorization_pending") => return Err(OAuthOutcome::Pending),
            Some("slow_down") => {
                return Err(OAuthOutcome::SlowDown {
                    interval: wire.interval,
                });
            }
            Some(code) => {
                return Err(OAuthOutcome::Failed(oauth_error(
                    code,
                    wire.error_description,
                )));
            }
        }
        let access_token = wire
            .access_token
            .ok_or(OAuthOutcome::Failed(DeviceFlowError::Api(missing_field(
                TOKEN_ROUTE,
                "access_token",
            ))))?;
        Ok(DeviceToken {
            access_token: Secret::new(access_token),
            scopes: Scopes::parse(wire.scope.as_deref().unwrap_or_default()),
            expires_in: wire.expires_in.map(Duration::from_secs),
            refresh_token: wire.refresh_token.map(Secret::new),
            refresh_token_expires_in: wire.refresh_token_expires_in.map(Duration::from_secs),
        })
    }

    /// POSTs a form to an OAuth endpoint and returns its JSON, `error` field included: the
    /// callers decide which OAuth errors are outcomes and which are failures.
    async fn post(
        &self,
        segments: &[&str],
        route: &'static str,
        form: String,
    ) -> Result<WireOAuth, ApiError> {
        let request = Request::new(Method::POST, self.host.web(segments), route)
            .header(ACCEPT, HeaderValue::from_static("application/json"))
            .header(USER_AGENT, HeaderValue::from_static(USER_AGENT_VALUE))
            .body("application/x-www-form-urlencoded", form);
        let response = self.transport.send(request).await?;
        tracing::debug!(
            route,
            status = response.status.as_u16(),
            "github oauth request"
        );
        parse_oauth(route, &response)
    }
}

/// Why a token request returned no token: still waiting (with the new interval GitHub may
/// state on `slow_down`), or failed.
enum OAuthOutcome {
    Pending,
    SlowDown { interval: Option<u64> },
    Failed(DeviceFlowError),
}

/// Maps an OAuth error code that ends the flow.
fn oauth_error(code: &str, description: Option<String>) -> DeviceFlowError {
    match code {
        // GitHub's docs name the code `expired_token` in the table and `token_expired` in its
        // description; both mean the same.
        "expired_token" | "token_expired" => DeviceFlowError::Expired,
        "access_denied" => DeviceFlowError::Denied,
        "device_flow_disabled" => DeviceFlowError::Disabled,
        "bad_refresh_token" => DeviceFlowError::BadRefreshToken,
        _ => DeviceFlowError::Rejected {
            code: code.to_owned(),
            description,
        },
    }
}

/// The OAuth JSON of a response. OAuth errors come back as 200 (or 4xx) with an `error`
/// field; a non-2xx response without one is an ordinary API error.
fn parse_oauth(route: &'static str, response: &Response) -> Result<WireOAuth, ApiError> {
    match serde_json::from_slice::<WireOAuth>(&response.body) {
        Ok(wire) if response.status.is_success() || wire.error.is_some() => Ok(wire),
        Err(source) if response.status.is_success() => Err(ApiError::Decode { route, source }),
        Ok(_) | Err(_) => Err(error::from_response(response)),
    }
}

fn missing_field(route: &'static str, field: &'static str) -> ApiError {
    ApiError::Decode {
        route,
        source: serde::de::Error::missing_field(field),
    }
}

fn form(pairs: &[(&str, &str)]) -> String {
    url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(pairs)
        .finish()
}

/// Reads the token printed by `gh auth token --hostname <host>`: one line, no spaces. Anything
/// else (an error message, nothing at all) is `None`. The token stays with `gh`, which owns its
/// storage and refresh; Lycoris asks again when it needs one.
pub fn token_from_gh(output: &str) -> Option<Secret> {
    let token = output.trim();
    let plausible = !token.is_empty() && token.chars().all(|c| c.is_ascii_graphic());
    plausible.then(|| Secret::new(token.to_owned()))
}

/// What a server says about itself (`GET /meta`): only the fields Lycoris reads.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct ServerMeta {
    /// The Enterprise Server release, such as `"3.21.0"`; github.com sends none.
    #[serde(default)]
    pub installed_version: Option<String>,
}

impl Client {
    /// `GET /meta`: the server's release ([`ServerMeta`]). Asked once per Enterprise Server
    /// host and run, before the first sign-in to it or when its first account is restored.
    pub async fn server_meta(&self) -> Result<ServerMeta, ApiError> {
        const ROUTE: &str = "GET /meta";
        let (meta, _) = self
            .get_json::<ServerMeta>(self.rest_url(&["meta"]), ROUTE)
            .await?;
        Ok(meta)
    }
}

#[cfg(test)]
mod tests {
    use super::token_from_gh;

    #[test]
    fn gh_output_is_one_token_line() {
        let token = token_from_gh("gho_ABCdef123\n").unwrap();
        assert_eq!(token.expose(), "gho_ABCdef123");
        assert!(token_from_gh("").is_none());
        assert!(token_from_gh("  \n").is_none());
        assert!(token_from_gh("no oauth token found for github.com\n").is_none());
        assert!(token_from_gh("gho_one\ngho_two\n").is_none());
    }
}
