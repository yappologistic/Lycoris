//! [`Session`]: the GitHub accounts of this run, their API clients, and whether GitHub is
//! reachable.
//!
//! - **Discovery.** [`Session::discover`] lists the accounts in the secret store at start,
//!   reads each one's credential (asking `gh` for GitHub CLI accounts), and checks each token
//!   with `GET /user` in the background.
//! - **Sign-in.** With a pasted token ([`Session::sign_in_with_token`]), the GitHub CLI's
//!   session ([`Session::sign_in_with_gh`]), or the OAuth device flow
//!   ([`Session::start_device_sign_in`], offered only when the host has a client ID). Each
//!   checks the token with `GET /user` first, then keeps it in the Secret Service; with no
//!   Secret Service the token lives in memory until the app quits, and a notice says so.
//! - **Accounts and repositories.** A host may have several accounts. The first
//!   signed in to a host is its default: [`Session::client_for`] and
//!   [`Session::account_for_host`] mean it, for work that belongs to no repository. Each
//!   repository may be bound to one account ([`Session::set_repository_bindings`], fed by the
//!   app from the app database's `repositories.account_*`); [`Session::client_for_repo`]
//!   hands out the bound account's client (the host's default for an unbound repository) and
//!   git network jobs in that repository answer with the bound account's token
//!   ([`GitAccess::for_repository`], [`Session::git_access_for`]). `None` means nobody is
//!   signed in there or the account was signed out.
//! - **Failures.** Callers report API errors with [`Session::report_error`]. A 401 first tries
//!   to recover (ask `gh` again, or renew an expiring device-flow token); if that fails the
//!   account is signed out with exactly one "Signed out" banner, and its client disappears so
//!   nothing polls with it. A renewal that gets no answer from GitHub's OAuth endpoint (no
//!   network, a timeout, a 5xx, a rate limit) signs nobody out: the refresh token may well be
//!   good, so the account stays signed in and the renewal is tried again after
//!   [`OFFLINE_FIRST_RETRY`], doubling up to [`OFFLINE_MAX_RETRY`]; only GitHub refusing it
//!   (an OAuth error or a 4xx) signs out. A connection failure puts the session offline
//!   until a request succeeds again ([`Session::report_success`]). A rate limit is remembered
//!   with GitHub's reset time ([`Session::rate_limited_until`]) until a request succeeds
//!   again, so the status bar can say when GitHub will answer. A failure on GitHub's side (a
//!   5xx) is noted
//!   too ([`Session::github_failing`]) until a request succeeds or the caller gives up
//!   ([`Session::report_gave_up`]), so the status bar can say "Retrying…" while something
//!   retries, and only then.
//! - **Enterprise Server.** A GitHub Enterprise Server host is asked
//!   `GET /api/v3/meta` once per run: before the first sign-in to it (an address that does not
//!   answer it is not a GitHub server, [`SignInError::NotAServer`]) or, for an account restored
//!   at start, in the background while its client already works with the API version every
//!   release accepts. Its `installed_version` then picks the newest version the release
//!   accepts ([`Host::with_installed_version`]) for every client of that host. A probe that
//!   fails is not repeated in the run; the clients keep the version every release accepts.
//!   Every client the session builds shares one [`ServerSchemas`], so a server whose schema
//!   refuses a full document is asked for it once per run, not once per account.
//! - **Single sign-on.** A request refused because an organisation's SAML single
//!   sign-on has not authorised the token (`ApiError::SsoRequired`) posts one banner per
//!   account and organisation, its primary action [`AUTHORIZE_SSO`] (the app opens
//!   [`Session::sso_authorization_url`]); the next successful request for that organisation
//!   ([`Session::report_success_for`]) dismisses it.
//! - **git credentials.** [`Session::git_access`] gives network jobs the tokens of the active
//!   accounts and a channel for SSH and password prompts, which the UI answers with
//!   [`Session::answer_prompt`] (see [`GitAccess`]).
//!
//! # Invariants
//!
//! - Tokens live only in the secret store, in [`Secret`]s inside clients and credentials in
//!   memory, or with `gh`. They are never logged, written to files or put in argv or the
//!   environment.
//! - Accounts are keyed by host and login: signing in again as the same login replaces that
//!   account's credential in place; another login on the same host is added after the ones
//!   already there, so the host's default never changes by adding an account.
//! - A repository bound to an account the session knows always resolves to that account,
//!   active or not: its requests and git operations never fall back to another account's
//!   token. A binding to an account no longer known (signed out and removed) falls back to
//!   the host's default.
//! - Refresh tokens are single-use, so a renewed pair is stored before it is used, and at most
//!   one recovery runs per account.
//!
//! # Threading
//!
//! A GPUI entity on the UI thread. Secret-store calls and `gh` run on the background executor;
//! API calls are runtime-agnostic futures awaited from foreground tasks.

mod credentials;
mod device;

use std::collections::HashMap;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use gpui::http_client::StatusCode;
use gpui::{AppContext as _, AsyncApp, Context, Entity, EventEmitter, Task};
use lycoris_git::RemoteRepo;
use lycoris_github::auth::{DeviceFlow, DeviceFlowError, ServerMeta};
use lycoris_github::{
    ApiError, Client, Host, RepoRef, Secret, ServerSchemas, Transport, TransportError, Viewer,
};
use lycoris_store::{AccountKey, CacheDb, RepoId, SecretError, SecretStore};

pub use credentials::{CredentialPrompt, GitAccess, NetworkEnv, PromptId};
pub use device::{DeviceSignIn, DeviceSignInState};

use crate::accounts::{Account, AccountStatus, Credential, GhCli, Refresh, TokenSource};
use crate::notices::{NewNotice, NoticeAction, NoticeCenter, NoticeId, Placement};
use crate::sync::{OFFLINE_FIRST_RETRY, OFFLINE_MAX_RETRY};

/// The scopes the app needs from a classic token, and what breaks without each.
pub const NEEDED_SCOPES: &[(&str, &str)] = &[
    (
        "repo",
        "private repositories, pull requests and checks are unavailable",
    ),
    ("read:org", "teams cannot be requested as reviewers"),
    ("workflow", "pushing changes to .github/workflows will fail"),
];

/// What the session needs from the outside world. Tests pass a `MemoryStore`, a
/// `ReplayTransport` and a fake `gh`.
#[derive(Clone)]
pub struct SessionServices {
    /// Where tokens are kept (the Secret Service in the app).
    pub secrets: Arc<dyn SecretStore>,
    /// How requests reach GitHub.
    pub transport: Arc<dyn Transport>,
    /// How to ask the GitHub CLI for its token.
    pub gh: Arc<dyn GhCli>,
}

impl std::fmt::Debug for SessionServices {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionServices")
            .field("secrets", &self.secrets)
            .field("gh", &self.gh)
            .finish_non_exhaustive()
    }
}

/// Whether GitHub answered the last request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Connectivity {
    /// Requests get answers.
    Online,
    /// A request could not connect. GitHub views show cached data; polling backs off until a
    /// request succeeds.
    Offline {
        /// When the session went offline.
        since: DateTime<Utc>,
    },
}

/// What changed in the session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionEvent {
    /// An account was added, removed, or changed status or profile.
    AccountsChanged,
    /// This account's token stopped working; its client is gone.
    SignedOut(AccountKey),
    /// The session went offline or came back online.
    ConnectivityChanged(Connectivity),
    /// git or ssh asked a question only the user can answer; show it and call
    /// [`Session::answer_prompt`].
    PromptAdded(PromptId),
    /// These questions left [`Session::prompts`] unanswered: the git operation that asked them
    /// ended (exited or was cancelled). Stop showing them; answering one now does nothing.
    PromptsWithdrawn(Vec<PromptId>),
    /// These GitHub repositories now resolve to another account
    /// ([`Session::set_repository_bindings`]): their data should revalidate with the new
    /// account's client, keeping what is shown until it answers.
    BindingsChanged(Vec<RemoteRepo>),
    /// The user signed this account out ([`Session::sign_out`]); an
    /// [`SessionEvent::AccountsChanged`] follows. What the cache keeps of its host is deleted,
    /// and what is shown of it goes too: the cache is kept per host, so what another account
    /// is shown may have been read by this one.
    AccountRemoved(AccountKey),
}

/// One repository's account binding, as the app database keeps it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepositoryBinding {
    /// The repository in the app's list (its git operations use `account`).
    pub repo: RepoId,
    /// The GitHub repository it belongs to, once its remotes are known (its API requests
    /// use `account`).
    pub remote: Option<RemoteRepo>,
    /// The account it is bound to.
    pub account: AccountKey,
}

/// A GitHub repository as a lookup key: host, owner and name, the last two case-folded
/// (GitHub treats them case-insensitively).
/// `repo` on `host` as the session names repositories.
fn hosted(host: &str, repo: &RepoRef) -> RemoteRepo {
    RemoteRepo {
        host: host.to_owned(),
        owner: repo.owner.clone(),
        name: repo.name.clone(),
    }
}

fn remote_key(remote: &RemoteRepo) -> (String, String, String) {
    (
        remote.host.to_ascii_lowercase(),
        remote.owner.to_lowercase(),
        remote.name.to_lowercase(),
    )
}

/// A finished sign-in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedIn {
    /// The account the token belongs to.
    pub account: AccountKey,
    /// Its profile.
    pub viewer: Viewer,
    /// Classic scopes the token lacks, each with what breaks without it.
    pub missing_scopes: Vec<(&'static str, &'static str)>,
    /// A fine-grained token or app token (no classic scopes): works for repositories and
    /// pull requests, not for notifications.
    pub fine_grained: bool,
    /// Whether the sign-in survives a restart (false when no Secret Service is available).
    pub remembered: bool,
    /// The account was signed in already, so nothing was added: the token (from a browser
    /// still signed in to GitHub as that account, `gh`, or a pasted token) only replaced its
    /// credential. Not after a "Signed out", and never for another login.
    pub existing_account: bool,
}

/// Why a sign-in failed.
#[derive(Debug, thiserror::Error)]
pub enum SignInError {
    /// GitHub rejected the token.
    #[error("GitHub rejected the token")]
    Rejected,
    /// The GitHub CLI is not installed or not signed in to the host.
    #[error("the GitHub CLI is not signed in to {host}")]
    NoGhSession {
        /// The host asked for.
        host: String,
    },
    /// The device flow ended without a token.
    #[error(transparent)]
    Device(#[from] DeviceFlowError),
    /// The address answered, but not as a GitHub Enterprise Server (`GET /api/v3/meta` was
    /// not found or was not GitHub's answer).
    #[error("{host} is not a GitHub Enterprise Server")]
    NotAServer {
        /// The host asked for.
        host: String,
    },
    /// The request failed (offline, rate limited, unexpected answer).
    #[error(transparent)]
    Api(ApiError),
}

impl From<ApiError> for SignInError {
    fn from(error: ApiError) -> SignInError {
        match error {
            ApiError::Unauthorized => SignInError::Rejected,
            other => SignInError::Api(other),
        }
    }
}

/// An account as the session tracks it.
struct Entry {
    account: Account,
    credential: Credential,
    /// The token in use and its client, while the account is active.
    token: Option<Secret>,
    client: Option<Client>,
}

/// The GitHub accounts of this run.
pub struct Session {
    services: SessionServices,
    notices: Entity<NoticeCenter>,
    entries: Vec<Entry>,
    connectivity: Connectivity,
    /// When GitHub's rate limit resets, after a request was refused for it and none has
    /// succeeded since.
    rate_limited_until: Option<DateTime<Utc>>,
    /// Whether the last failed request failed on GitHub's side (a 5xx) and none has
    /// succeeded since.
    github_failing: bool,
    git_credentials: credentials::GitCredentials,
    /// The repository bindings, as last set ([`Session::set_repository_bindings`]).
    bindings: Vec<RepositoryBinding>,
    discovery: Option<Task<()>>,
    /// The 401 recovery running per account (at most one each).
    recoveries: HashMap<AccountKey, Task<()>>,
    /// Profile checks running per account (latest wins).
    checks: HashMap<AccountKey, Task<()>>,
    /// Timers that renew expiring device-flow tokens five minutes before they expire, or
    /// try again a renewal that could not reach GitHub.
    renewals: HashMap<AccountKey, Task<()>>,
    /// The wait before the next try of a renewal that could not reach GitHub, per account:
    /// [`OFFLINE_FIRST_RETRY`], doubling up to [`OFFLINE_MAX_RETRY`]. Cleared when a renewal
    /// succeeds.
    renewal_backoff: HashMap<AccountKey, std::time::Duration>,
    /// Each Enterprise Server host's meta probe: asked once per run (module docs).
    servers: HashMap<String, ServerProbe>,
    /// Which hosts' schemas refused which full documents, shared by every client this
    /// session builds, so an older Enterprise Server is refused once per run whichever
    /// account or renewed token asks ([`ServerSchemas`]).
    schemas: ServerSchemas,
    /// The single sign-on banners shown, by account and organisation (lowercase): the
    /// notice and GitHub's authorisation URL.
    sso: HashMap<(AccountKey, String), (NoticeId, String)>,
    prompts: credentials::Prompts,
}

/// An Enterprise Server host's `GET /api/v3/meta`, asked once per run.
enum ServerProbe {
    /// In flight, for an account restored at start (held so it keeps running).
    Asking { _task: Task<()> },
    /// Answered (or failed): the host every client of it is built with.
    /// Boxed: a host with what its server said is far larger than a task handle.
    Known(Box<Host>),
}

impl EventEmitter<SessionEvent> for Session {}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("accounts", &self.accounts())
            .field("connectivity", &self.connectivity)
            .finish_non_exhaustive()
    }
}

impl Session {
    /// A session with no accounts yet; call [`Session::discover`] to load the stored ones.
    pub fn new(
        services: SessionServices,
        notices: Entity<NoticeCenter>,
        cx: &mut Context<'_, Self>,
    ) -> Session {
        Session {
            services,
            notices,
            entries: Vec::new(),
            connectivity: Connectivity::Online,
            github_failing: false,
            rate_limited_until: None,
            git_credentials: credentials::GitCredentials::default(),
            bindings: Vec::new(),
            discovery: None,
            recoveries: HashMap::new(),
            checks: HashMap::new(),
            renewals: HashMap::new(),
            renewal_backoff: HashMap::new(),
            servers: HashMap::new(),
            schemas: ServerSchemas::new(),
            sso: HashMap::new(),
            prompts: credentials::Prompts::new(cx),
        }
    }

    /// Every known account, in the order they were added.
    pub fn accounts(&self) -> Vec<&Account> {
        self.entries.iter().map(|entry| &entry.account).collect()
    }

    /// The account with this key.
    pub fn account(&self, key: &AccountKey) -> Option<&Account> {
        self.entry(key).map(|entry| &entry.account)
    }

    /// The host's default account (the first signed in there), signed in or not. Only for
    /// work that belongs to no repository, or to ask whether anyone is signed in to the
    /// host: a repository's requests, drafts and "is this mine" checks use
    /// [`Session::account_for_repo`].
    pub fn account_for_host(&self, host: &str) -> Option<&Account> {
        self.entries
            .iter()
            .find(|entry| entry.account.key.host == host)
            .map(|entry| &entry.account)
    }

    /// The API client of the host's default account, while it is active. Only for work that
    /// belongs to no repository (the repository list, notifications, search, clone, publish);
    /// a repository's requests, reads and writes alike, use [`Session::client_for_repo`].
    pub fn client_for(&self, host: &str) -> Option<Client> {
        self.account_for_host(host)
            .and_then(|account| self.client_for_account(&account.key))
    }

    /// The account a GitHub repository's requests use: the account a local repository with
    /// that remote is bound to, while the session knows it, else the host's default. Signed
    /// in or not (see the module invariants).
    pub fn account_for_repo(&self, repo: &RemoteRepo) -> Option<&Account> {
        let key = remote_key(repo);
        self.bindings
            .iter()
            .filter(|binding| binding.remote.as_ref().map(remote_key).as_ref() == Some(&key))
            .find_map(|binding| self.account(&binding.account))
            .or_else(|| self.account_for_host(&repo.host))
    }

    /// The API client for a GitHub repository: its account's ([`Session::account_for_repo`]),
    /// while that account is active.
    pub fn client_for_repo(&self, repo: &RemoteRepo) -> Option<Client> {
        self.account_for_repo(repo)
            .and_then(|account| self.client_for_account(&account.key))
    }

    /// [`Session::account_for_repo`] for `repo` on `host`, as the GitHub client names
    /// repositories.
    pub fn account_for_hosted(&self, host: &str, repo: &RepoRef) -> Option<&Account> {
        self.account_for_repo(&hosted(host, repo))
    }

    /// [`Session::client_for_repo`] for `repo` on `host`, as the GitHub client names
    /// repositories.
    pub fn client_for_hosted(&self, host: &str, repo: &RepoRef) -> Option<Client> {
        self.client_for_repo(&hosted(host, repo))
    }

    /// The account the app database binds local repository `repo` to, if any.
    pub fn repository_binding(&self, repo: RepoId) -> Option<&AccountKey> {
        self.bindings
            .iter()
            .find(|binding| binding.repo == repo)
            .map(|binding| &binding.account)
    }

    /// Replaces the repository bindings (the app keeps them in step with the app database
    /// and the repositories' remotes). git operations in a bound repository use its account
    /// from their next run; GitHub repositories whose account changed are announced with
    /// [`SessionEvent::BindingsChanged`] so their data revalidates. No I/O.
    pub fn set_repository_bindings(
        &mut self,
        bindings: Vec<RepositoryBinding>,
        cx: &mut Context<'_, Self>,
    ) {
        if bindings == self.bindings {
            return;
        }
        let remotes = |bindings: &[RepositoryBinding]| -> Vec<RemoteRepo> {
            bindings
                .iter()
                .filter_map(|binding| binding.remote.clone())
                .collect()
        };
        let mut touched = remotes(&self.bindings);
        touched.extend(remotes(&bindings));
        let before: Vec<Option<AccountKey>> = touched
            .iter()
            .map(|remote| {
                self.account_for_repo(remote)
                    .map(|account| account.key.clone())
            })
            .collect();
        self.git_credentials.set_bindings(
            bindings
                .iter()
                .map(|binding| (binding.repo, binding.account.clone()))
                .collect(),
        );
        self.bindings = bindings;
        let mut changed: Vec<RemoteRepo> = Vec::new();
        for (remote, before) in touched.into_iter().zip(before) {
            let after = self
                .account_for_repo(&remote)
                .map(|account| account.key.clone());
            let seen = changed
                .iter()
                .any(|known| remote_key(known) == remote_key(&remote));
            if after != before && !seen {
                changed.push(remote);
            }
        }
        if !changed.is_empty() {
            cx.emit(SessionEvent::BindingsChanged(changed));
        }
    }

    /// The API client of this account, while it is active.
    pub fn client_for_account(&self, key: &AccountKey) -> Option<Client> {
        self.entry(key).and_then(|entry| entry.client.clone())
    }

    /// Whether GitHub answered the last request.
    pub fn connectivity(&self) -> Connectivity {
        self.connectivity
    }

    /// When GitHub's rate limit resets, while the last refusal for it has not been followed
    /// by a successful request. The time may already have passed; views compare it with the
    /// clock.
    pub fn rate_limited_until(&self) -> Option<DateTime<Utc>> {
        self.rate_limited_until
    }

    /// Whether GitHub failed on its side (a 5xx) and no request has succeeded since: the
    /// scopes are retrying (quietly for the first tries, then under a banner).
    pub fn github_failing(&self) -> bool {
        self.github_failing
    }

    /// Loads the accounts kept in the secret store and checks each token in the background.
    /// Accounts appear as soon as their credentials are read; a token that fails its check
    /// is handled like any 401.
    pub fn discover(&mut self, cx: &mut Context<'_, Self>) {
        let secrets = self.services.secrets.clone();
        let gh = self.services.gh.clone();
        let read = cx.background_spawn(async move { read_stored_accounts(&*secrets, &*gh) });
        self.discovery = Some(cx.spawn(async move |this, cx| {
            let found = read.await;
            let _ = this.update(cx, |session, cx| {
                for (key, credential, token) in found {
                    session.install(&key, credential, TokenSource::Keyring, token, None, cx);
                }
                session.discovery = None;
                cx.emit(SessionEvent::AccountsChanged);
                cx.notify();
            });
        }));
    }

    /// Signs in to `host` with a pasted personal access token: checks it with `GET /user`,
    /// then keeps it.
    pub fn sign_in_with_token(
        &mut self,
        host: Host,
        token: Secret,
        cx: &mut Context<'_, Self>,
    ) -> Task<Result<SignedIn, SignInError>> {
        let credential = Credential::Token {
            token: token.clone(),
            refresh: None,
        };
        self.sign_in(host, credential, token, cx)
    }

    /// Signs in to `host` with the GitHub CLI's session. The token stays with `gh`; the
    /// session asks for it again whenever it needs it.
    pub fn sign_in_with_gh(
        &mut self,
        host: Host,
        cx: &mut Context<'_, Self>,
    ) -> Task<Result<SignedIn, SignInError>> {
        let gh = self.services.gh.clone();
        let name = host.name().to_owned();
        let read = cx.background_spawn(async move { gh.token(&name) });
        cx.spawn(async move |this, cx| {
            let Some(token) = read.await else {
                return Err(SignInError::NoGhSession {
                    host: host.name().to_owned(),
                });
            };
            let task = this
                .update(cx, |session, cx| {
                    session.sign_in(host, Credential::GhCli, token, cx)
                })
                .map_err(|_| SignInError::Api(gone()))?;
            task.await
        })
    }

    /// Starts the OAuth device flow for `host` with the OAuth App `client_id`, as
    /// [`lycoris_store::GitHubSettings::device_flow_client_id`] chooses it (offer this only
    /// when it gives one). The returned entity shows the code to type and finishes the
    /// sign-in by itself; the client ID is kept with the token, for renewing it.
    pub fn start_device_sign_in(
        &mut self,
        host: Host,
        client_id: String,
        cx: &mut Context<'_, Self>,
    ) -> Entity<DeviceSignIn> {
        let flow = DeviceFlow::new(
            host.clone(),
            client_id.clone(),
            self.services.transport.clone(),
        );
        let session = cx.weak_entity();
        cx.new(|cx| DeviceSignIn::start(flow, host, client_id, session, cx))
    }

    /// Removes an account: deletes its stored credential, forgets its client, dismisses its
    /// notices, forgets the host's GitHub data kept in memory
    /// ([`clear_github_memory`](crate::clear_github_memory)) and, given the cache, deletes
    /// everything cached for its host.
    pub fn sign_out(
        &mut self,
        key: &AccountKey,
        cache: Option<Arc<CacheDb>>,
        cx: &mut Context<'_, Self>,
    ) -> Task<()> {
        self.entries.retain(|entry| &entry.account.key != key);
        self.recoveries.remove(key);
        self.checks.remove(key);
        self.renewals.remove(key);
        self.renewal_backoff.remove(key);
        self.git_credentials.remove(key);
        self.dismiss_sign_in_notices(key, cx);
        // What the cache deletes below must not come back from memory.
        crate::github::clear_github_memory(Some(&key.host), cx);
        if let Some(cache) = &cache {
            cache.withhold_logs(&key.host);
        }
        cx.emit(SessionEvent::AccountRemoved(key.clone()));
        cx.emit(SessionEvent::AccountsChanged);
        cx.notify();

        let secrets = self.services.secrets.clone();
        let key = key.clone();
        cx.background_spawn(async move {
            // The secret store may be gone; then there is nothing left in it to delete.
            if let Err(error) = secrets.delete(&key) {
                tracing::warn!(account = %key, %error, "could not delete the stored credential");
            }
            if let Some(cache) = cache
                && let Err(error) = cache.clear_host(&key.host)
            {
                tracing::warn!(host = key.host, %error, "could not clear the cache");
            }
        })
    }

    /// Reacts to a failed API call made with `key`'s client: a 401 signs the account out
    /// unless the token can be recovered, a connection failure puts the session offline, and
    /// a rate limit is remembered with its reset time (the latest one, when several limits
    /// were hit). `key` names the account that asked: when it signed out meanwhile, its 401,
    /// limits and single sign-on concern nobody, least of all the host's next account.
    pub fn report_error(&mut self, key: &AccountKey, error: &ApiError, cx: &mut Context<'_, Self>) {
        match error {
            ApiError::Unauthorized
            | ApiError::RateLimited { .. }
            | ApiError::SsoRequired { .. }
                if self.entry(key).is_none() => {}
            ApiError::Unauthorized => self.recover_or_sign_out(key, cx),
            ApiError::Transport(TransportError::Connect(_) | TransportError::Timeout(_)) => {
                self.set_connectivity(Connectivity::Offline { since: Utc::now() }, cx);
            }
            ApiError::RateLimited { reset_at } => self.note_rate_limit(*reset_at, cx),
            ApiError::SsoRequired { url } => self.note_sso_required(key, url, cx),
            ApiError::Http { status, .. } if status.is_server_error() && !self.github_failing => {
                self.github_failing = true;
                cx.notify();
            }
            _ => {}
        }
    }

    /// Notes that a request got an answer: the session is online, and no longer rate limited.
    pub fn report_success(&mut self, cx: &mut Context<'_, Self>) {
        self.set_connectivity(Connectivity::Online, cx);
        let was_limited = self.rate_limited_until.take().is_some();
        let was_failing = std::mem::take(&mut self.github_failing);
        if was_limited || was_failing {
            cx.notify();
        }
    }

    /// Notes that a caller gave up after failures on GitHub's side: it retries nothing more
    /// until it is asked again, so [`Session::github_failing`] (the status bar's "Retrying…")
    /// stops saying so. A caller that still retries notes its next failure with
    /// [`Session::report_error`], which says it again.
    pub fn report_gave_up(&mut self, cx: &mut Context<'_, Self>) {
        if std::mem::take(&mut self.github_failing) {
            cx.notify();
        }
    }

    /// [`Session::report_success`] for a request `key` made about a repository of `owner`:
    /// also dismisses the single sign-on banner of that account and organisation.
    pub fn report_success_for(
        &mut self,
        key: &AccountKey,
        owner: &str,
        cx: &mut Context<'_, Self>,
    ) {
        self.report_success(cx);
        if let Some((notice, _)) = self.sso.remove(&(key.clone(), owner.to_lowercase())) {
            self.notices.update(cx, |notices, cx| {
                notices.dismiss(notice, cx);
            });
        }
    }

    /// GitHub's single sign-on authorisation URL behind the banner `notice`, for its
    /// [`AUTHORIZE_SSO`] button.
    pub fn sso_authorization_url(&self, notice: NoticeId) -> Option<&str> {
        self.sso
            .values()
            .find(|(id, _)| *id == notice)
            .map(|(_, url)| url.as_str())
    }

    /// The questions from git or ssh waiting for the user, oldest first.
    pub fn prompts(&self) -> Vec<CredentialPrompt> {
        self.prompts.pending()
    }

    /// Answers a prompt (`None` cancels it). Returns whether it was still waiting.
    pub fn answer_prompt(
        &mut self,
        id: PromptId,
        answer: Option<lycoris_git::credential::SecretString>,
        cx: &mut Context<'_, Self>,
    ) -> bool {
        let answered = self.prompts.answer(id, answer);
        if answered {
            cx.notify();
        }
        answered
    }

    fn entry(&self, key: &AccountKey) -> Option<&Entry> {
        self.entries.iter().find(|entry| &entry.account.key == key)
    }

    fn entry_mut(&mut self, key: &AccountKey) -> Option<&mut Entry> {
        self.entries
            .iter_mut()
            .find(|entry| &entry.account.key == key)
    }

    /// Checks `token` with `GET /user`, then stores the credential and installs the account.
    fn sign_in(
        &mut self,
        host: Host,
        credential: Credential,
        token: Secret,
        cx: &mut Context<'_, Self>,
    ) -> Task<Result<SignedIn, SignInError>> {
        let known = match self.servers.get(host.name()) {
            Some(ServerProbe::Known(known)) => Some(Host::clone(known)),
            _ => None,
        };
        let probe = !host.is_github_com() && known.is_none();
        let host = known.unwrap_or(host);
        let transport = self.services.transport.clone();
        let secrets = self.services.secrets.clone();
        let schemas = self.schemas.clone();
        cx.spawn(async move |this, cx| {
            let host = if probe {
                let probing = Client::new(host.clone(), token.clone(), transport.clone());
                let meta = match probing.server_meta().await {
                    Ok(meta) => meta,
                    Err(error) => {
                        let _ =
                            this.update(cx, |session, cx| session.note_reachability(&error, cx));
                        return Err(match error {
                            ApiError::NotFound | ApiError::Decode { .. } => {
                                SignInError::NotAServer {
                                    host: host.name().to_owned(),
                                }
                            }
                            other => other.into(),
                        });
                    }
                };
                let host = server_host(host, &meta);
                let known = host.clone();
                let _ = this.update(cx, |session, _| {
                    session
                        .servers
                        .insert(known.name().to_owned(), ServerProbe::Known(Box::new(known)));
                });
                host
            } else {
                host
            };
            let client = Client::new(host.clone(), token.clone(), transport).with_schemas(schemas);
            let viewer = match client.viewer().await {
                Ok(viewer) => viewer,
                Err(error) => {
                    let _ = this.update(cx, |session, cx| session.note_reachability(&error, cx));
                    return Err(error.into());
                }
            };
            let key = AccountKey::new(host.name(), viewer.login.clone());
            let stored = credential.encode();
            let store_key = key.clone();
            // Without a secret store the token still lives in the account's entry for this run
            // (`TokenSource::Session`), and a banner says why it will not survive a restart.
            let remembered = cx
                .background_spawn(async move { secrets.set(&store_key, &stored) })
                .await;
            let mut signed_in = SignedIn {
                missing_scopes: missing_scopes(&viewer),
                fine_grained: viewer.scopes.is_none(),
                remembered: remembered.is_ok(),
                existing_account: false,
                account: key.clone(),
                viewer: viewer.clone(),
            };
            this.update(cx, |session, cx| {
                // Read before `install` replaces the entry.
                signed_in.existing_account = session
                    .account(&key)
                    .is_some_and(|account| account.status == AccountStatus::Active);
                let source = match (&credential, &remembered) {
                    (Credential::GhCli, _) => TokenSource::GhCli,
                    (Credential::Token { .. }, Ok(())) => TokenSource::Keyring,
                    (Credential::Token { .. }, Err(_)) => TokenSource::Session,
                };
                if let Err(error) = &remembered {
                    session.post_not_remembered(error, cx);
                }
                // Signing in as an account already known replaces its credential in place;
                // another login on the host is added after the others (module invariants).
                session.install(&key, credential, source, Some(token), Some(viewer), cx);
                session.report_success(cx);
                cx.emit(SessionEvent::AccountsChanged);
                cx.notify();
            })
            .map_err(|_| SignInError::Api(gone()))?;
            Ok(signed_in)
        })
    }

    /// Adds or replaces an account. With a token it is active and its client is built;
    /// without one (a GitHub CLI account whose `gh` is logged out) it starts signed out.
    /// The token's profile is checked in the background unless the caller just fetched it
    /// (`viewer`).
    fn install(
        &mut self,
        key: &AccountKey,
        credential: Credential,
        source: TokenSource,
        token: Option<Secret>,
        viewer: Option<Viewer>,
        cx: &mut Context<'_, Self>,
    ) {
        let source = match credential {
            Credential::GhCli => TokenSource::GhCli,
            Credential::Token { .. } => source,
        };
        let check_profile = viewer.is_none();
        let client = token
            .as_ref()
            .and_then(|token| self.build_client(key, token));
        let status = if client.is_some() {
            AccountStatus::Active
        } else {
            AccountStatus::SignedOut
        };
        let git_token = token.clone().filter(|_| status == AccountStatus::Active);
        self.git_credentials
            .set(key, git_token, expiry(&credential));
        let account = Account {
            key: key.clone(),
            token_source: source,
            status,
            viewer,
        };
        let entry = Entry {
            account,
            credential,
            token: token.filter(|_| status == AccountStatus::Active),
            client,
        };
        match self.entry_mut(key) {
            Some(existing) => *existing = entry,
            None => self.entries.push(entry),
        }
        // An account's host is a real host: never ask ssh whether it is an alias.
        lycoris_git::ssh_aliases().add_known_host(&key.host);
        if status == AccountStatus::Active {
            self.probe_server(key, cx);
            self.recoveries.remove(key);
            self.dismiss_sign_in_notices(key, cx);
            self.schedule_renewal(key, cx);
            if check_profile {
                self.check_profile(key, cx);
            }
        } else if source == TokenSource::GhCli {
            // `gh` had no token for the host at start: nothing was rejected, the session gh
            // keeps is missing (logged out, or its config is not where gh looks).
            self.post_gh_session_missing(key, cx);
        } else {
            self.post_signed_out(key, cx);
        }
    }

    fn build_client(&self, key: &AccountKey, token: &Secret) -> Option<Client> {
        let client = |host| {
            Client::new(host, token.clone(), self.services.transport.clone())
                .with_schemas(self.schemas.clone())
        };
        if let Some(ServerProbe::Known(host)) = self.servers.get(&key.host) {
            return Some(client(Host::clone(host)));
        }
        match Host::new(&key.host) {
            Ok(host) => Some(client(host)),
            Err(error) => {
                tracing::warn!(host = key.host, %error, "stored account has an invalid host");
                None
            }
        }
    }

    /// Asks an Enterprise Server host its release with `key`'s client, unless it was asked
    /// already this run; on an answer, rebuilds the host's clients with the API version it
    /// accepts. github.com is never asked.
    fn probe_server(&mut self, key: &AccountKey, cx: &mut Context<'_, Self>) {
        if self.servers.contains_key(&key.host) {
            return;
        }
        let Some(client) = self
            .client_for_account(key)
            .filter(|client| !client.host().is_github_com())
        else {
            return;
        };
        let name = key.host.clone();
        let task = cx.spawn(async move |this, cx| {
            let answer = client.background().server_meta().await;
            let _ = this.update(cx, |session, cx| {
                let host = match answer {
                    Ok(meta) => server_host(client.host().clone(), &meta),
                    Err(error) => {
                        tracing::info!(host = name, %error, "the server's release is unknown");
                        session.note_reachability(&error, cx);
                        client.host().clone()
                    }
                };
                let changed = host.api_version() != client.host().api_version();
                session
                    .servers
                    .insert(name.clone(), ServerProbe::Known(Box::new(host)));
                if changed {
                    session.rebuild_clients(&name);
                }
            });
        });
        self.servers
            .insert(key.host.clone(), ServerProbe::Asking { _task: task });
    }

    /// Rebuilds the clients of `host`'s active accounts (after its probe picked another API
    /// version). Clients already handed out keep working with the old version.
    fn rebuild_clients(&mut self, host: &str) {
        let keys: Vec<(AccountKey, Secret)> = self
            .entries
            .iter()
            .filter(|entry| entry.account.key.host == host && entry.client.is_some())
            .filter_map(|entry| Some((entry.account.key.clone(), entry.token.clone()?)))
            .collect();
        for (key, token) in keys {
            let client = self.build_client(&key, &token);
            if let Some(entry) = self.entry_mut(&key) {
                entry.client = client;
            }
        }
    }

    /// For an expiring token, renews it five minutes before it expires (at once when that
    /// time has passed), so requests never go out with a dead token.
    fn schedule_renewal(&mut self, key: &AccountKey, cx: &mut Context<'_, Self>) {
        self.renewals.remove(key);
        let Some(entry) = self.entry(key) else {
            return;
        };
        let Credential::Token {
            refresh: Some(refresh),
            ..
        } = &entry.credential
        else {
            return;
        };
        let now = Utc::now();
        let delay = if entry.credential.needs_refresh(now) {
            std::time::Duration::ZERO
        } else {
            (refresh.expires_at - now - chrono::TimeDelta::minutes(5))
                .to_std()
                .unwrap_or_default()
        };
        let timer = cx.background_executor().timer(delay);
        let key_for_task = key.clone();
        let task = cx.spawn(async move |this, cx| {
            timer.await;
            let _ = this.update(cx, |session, cx| {
                session.renewals.remove(&key_for_task);
                session.recover_or_sign_out(&key_for_task, cx);
            });
        });
        self.renewals.insert(key.clone(), task);
    }

    /// Tries again a renewal that could not reach GitHub, after the account's backoff
    /// ([`OFFLINE_FIRST_RETRY`], doubling up to [`OFFLINE_MAX_RETRY`]). The account stays
    /// signed in meanwhile; a 401 from any request also tries at once.
    fn retry_renewal(&mut self, key: &AccountKey, cx: &mut Context<'_, Self>) {
        let delay = self
            .renewal_backoff
            .get(key)
            .copied()
            .unwrap_or(OFFLINE_FIRST_RETRY);
        self.renewal_backoff
            .insert(key.clone(), (delay * 2).min(OFFLINE_MAX_RETRY));
        let timer = cx.background_executor().timer(delay);
        let key_for_task = key.clone();
        let task = cx.spawn(async move |this, cx| {
            timer.await;
            let _ = this.update(cx, |session, cx| {
                session.renewals.remove(&key_for_task);
                session.recover_or_sign_out(&key_for_task, cx);
            });
        });
        self.renewals.insert(key.clone(), task);
    }

    /// Fetches the account's profile in the background (start-up check of a stored token).
    fn check_profile(&mut self, key: &AccountKey, cx: &mut Context<'_, Self>) {
        let Some(client) = self.client_for_account(key) else {
            return;
        };
        let key_for_task = key.clone();
        let task = cx.spawn(async move |this, cx| {
            let result = client.viewer().await;
            let _ = this.update(cx, |session, cx| {
                session.checks.remove(&key_for_task);
                match result {
                    Ok(viewer) => {
                        session.report_success(cx);
                        if let Some(entry) = session.entry_mut(&key_for_task) {
                            entry.account.viewer = Some(viewer);
                            cx.emit(SessionEvent::AccountsChanged);
                            cx.notify();
                        }
                    }
                    Err(error) => session.report_error(&key_for_task, &error, cx),
                }
            });
        });
        self.checks.insert(key.clone(), task);
    }

    /// A 401 for `key` (or a token about to expire): ask `gh` again or renew the token; sign
    /// out when neither works.
    fn recover_or_sign_out(&mut self, key: &AccountKey, cx: &mut Context<'_, Self>) {
        let Some(entry) = self.entry(key) else {
            return;
        };
        if entry.account.status != AccountStatus::Active || self.recoveries.contains_key(key) {
            return;
        }
        let credential = entry.credential.clone();
        let rejected = entry.token.clone();
        let services = self.services.clone();
        let key_for_task = key.clone();
        let task = cx.spawn(async move |this, cx| {
            let recovered =
                recover(&services, &key_for_task, credential, rejected.as_ref(), cx).await;
            let _ = this.update(cx, |session, cx| {
                session.recoveries.remove(&key_for_task);
                let Some(entry) = session.entry(&key_for_task) else {
                    return;
                };
                // The account signed in again while this ran; the new token stands.
                if !same_token(entry.token.as_ref(), rejected.as_ref()) {
                    return;
                }
                let source = entry.account.token_source;
                match recovered {
                    Recovery::Recovered(credential, token, not_stored) => {
                        session.renewal_backoff.remove(&key_for_task);
                        // The keyring holds a spent refresh token now: this run goes on with
                        // the renewed pair, and the user hears at once that the next start
                        // will ask them to sign in (an account already kept only for this
                        // run was told so when it signed in).
                        let source = match not_stored {
                            Some(error) if source == TokenSource::Keyring => {
                                session.post_not_remembered(&error, cx);
                                TokenSource::Session
                            }
                            _ => source,
                        };
                        session.install(&key_for_task, credential, source, Some(token), None, cx);
                    }
                    Recovery::Unreachable(error) => {
                        session.report_error(&key_for_task, &error, cx);
                        session.retry_renewal(&key_for_task, cx);
                        // Nothing changed about the account: announcing it would send every
                        // view that stopped at a 401 back to GitHub, whose next 401 would
                        // renew again at once instead of after the backoff.
                        return;
                    }
                    Recovery::Refused => session.mark_signed_out(&key_for_task, cx),
                }
                cx.emit(SessionEvent::AccountsChanged);
                cx.notify();
            });
        });
        self.recoveries.insert(key.clone(), task);
    }

    fn mark_signed_out(&mut self, key: &AccountKey, cx: &mut Context<'_, Self>) {
        let Some(entry) = self.entry_mut(key) else {
            return;
        };
        if entry.account.status == AccountStatus::SignedOut {
            return;
        }
        entry.account.status = AccountStatus::SignedOut;
        entry.client = None;
        entry.token = None;
        self.git_credentials.set(key, None, None);
        self.checks.remove(key);
        self.renewals.remove(key);
        self.renewal_backoff.remove(key);
        self.post_signed_out(key, cx);
        cx.emit(SessionEvent::SignedOut(key.clone()));
    }

    fn post_signed_out(&mut self, key: &AccountKey, cx: &mut Context<'_, Self>) {
        let notice = NewNotice::warning(format!("Signed out of {}", key.login))
            .detail(format!(
                "GitHub no longer accepts the token for {key}. Sign in again to refresh pull requests and checks."
            ))
            .action(NoticeAction::SignIn(key.clone()))
            .placement(Placement::Banner);
        self.notices.update(cx, |notices, cx| {
            notices.post(notice, cx);
        });
    }

    /// The banner for a GitHub CLI account whose `gh` has no token for its host: says what to
    /// run. Its Sign in action, like "Signed out", goes away when the account signs in.
    fn post_gh_session_missing(&mut self, key: &AccountKey, cx: &mut Context<'_, Self>) {
        let notice = NewNotice::warning("GitHub CLI session not found")
            .detail(format!(
                "Lycoris signs {login} in through the GitHub CLI, which has no session for {host}. Run gh auth login --hostname {host} in a terminal, then choose Sign in.",
                login = key.login,
                host = key.host
            ))
            .action(NoticeAction::SignIn(key.clone()))
            .placement(Placement::Banner);
        self.notices.update(cx, |notices, cx| {
            notices.post(notice, cx);
        });
    }

    /// Posts the single sign-on banner for `key` and the organisation `url` names, unless it
    /// is shown already.
    fn note_sso_required(&mut self, key: &AccountKey, url: &str, cx: &mut Context<'_, Self>) {
        let organization = sso_organization(url);
        let banner = (key.clone(), organization.to_lowercase());
        if self.sso.contains_key(&banner) {
            return;
        }
        let notice = NewNotice::warning(format!("{organization} requires single sign-on"))
            .detail(format!(
                "Authorize the token of {login} for {organization} on GitHub to see its repositories, pull requests and checks.",
                login = key.login
            ))
            .primary(NoticeAction::Custom(AUTHORIZE_SSO.into()))
            .placement(Placement::Banner);
        let id = self
            .notices
            .update(cx, |notices, cx| notices.post(notice, cx));
        self.sso.insert(banner, (id, url.to_owned()));
    }

    fn dismiss_sign_in_notices(&mut self, key: &AccountKey, cx: &mut Context<'_, Self>) {
        let action = NoticeAction::SignIn(key.clone());
        self.notices.update(cx, |notices, cx| {
            notices.dismiss_where(|notice| notice.actions.contains(&action), cx);
        });
    }

    fn post_not_remembered(&mut self, error: &SecretError, cx: &mut Context<'_, Self>) {
        let title = match error {
            SecretError::Unavailable(_) => {
                "No keyring found. You'll need to sign in again next time"
            }
            SecretError::Dismissed => {
                "The keyring stayed locked. You'll need to sign in again next time"
            }
            SecretError::NotText { .. } | SecretError::Backend(_) => {
                "Couldn't save the sign-in to the keyring. You'll need to sign in again next time"
            }
        };
        let notice = NewNotice::warning(title)
            .caused_by(error)
            .action(NoticeAction::CopyDetails)
            .placement(Placement::Banner);
        self.notices.update(cx, |notices, cx| {
            notices.post(notice, cx);
        });
    }

    /// Offline after a connection failure, online after any answer; a rate limit is an
    /// answer that is remembered too.
    fn note_reachability(&mut self, error: &ApiError, cx: &mut Context<'_, Self>) {
        match error {
            ApiError::Transport(TransportError::Connect(_) | TransportError::Timeout(_)) => {
                self.set_connectivity(Connectivity::Offline { since: Utc::now() }, cx);
            }
            ApiError::Transport(TransportError::Other(_)) => {}
            ApiError::RateLimited { reset_at } => {
                self.set_connectivity(Connectivity::Online, cx);
                self.note_rate_limit(*reset_at, cx);
            }
            _ => self.report_success(cx),
        }
    }

    /// Remembers that GitHub refused a request until `reset_at`, keeping the later reset
    /// when one is already known.
    fn note_rate_limit(&mut self, reset_at: DateTime<Utc>, cx: &mut Context<'_, Self>) {
        let until = self
            .rate_limited_until
            .map_or(reset_at, |known| known.max(reset_at));
        if self.rate_limited_until != Some(until) {
            self.rate_limited_until = Some(until);
            cx.notify();
        }
    }

    fn set_connectivity(&mut self, connectivity: Connectivity, cx: &mut Context<'_, Self>) {
        let changed = !matches!(
            (self.connectivity, connectivity),
            (Connectivity::Online, Connectivity::Online)
                | (Connectivity::Offline { .. }, Connectivity::Offline { .. })
        );
        if changed {
            self.connectivity = connectivity;
            cx.emit(SessionEvent::ConnectivityChanged(connectivity));
            cx.notify();
        }
    }

    /// Installs the result of a device-flow sign-in (called by [`DeviceSignIn`]).
    fn finish_device_sign_in(
        &mut self,
        host: Host,
        token: Secret,
        refresh: Option<Refresh>,
        cx: &mut Context<'_, Self>,
    ) -> Task<Result<SignedIn, SignInError>> {
        let credential = Credential::Token {
            token: token.clone(),
            refresh,
        };
        self.sign_in(host, credential, token, cx)
    }
}

/// The single sign-on banner's primary action: open GitHub's authorisation page.
pub const AUTHORIZE_SSO: &str = "Authorize";

/// The organisation an `X-GitHub-SSO` URL names (`https://github.com/orgs/<org>/sso?…`), or
/// "An organization" when it names none.
fn sso_organization(url: &str) -> String {
    url.split_once("/orgs/")
        .map(|(_, rest)| rest.split(['/', '?', '#']).next().unwrap_or_default())
        .filter(|organization| !organization.is_empty())
        .map_or_else(|| "An organization".to_owned(), str::to_owned)
}

/// `host` with the API version its meta answer's release accepts.
fn server_host(host: Host, meta: &ServerMeta) -> Host {
    match meta.installed_version.as_deref() {
        Some(version) => host.with_installed_version(version),
        None => host,
    }
}

/// The error for an entity that disappeared while a task ran (the app is closing).
fn gone() -> ApiError {
    ApiError::Transport(TransportError::Other("the session was closed".into()))
}

/// Whether two optional tokens are the same token.
fn same_token(a: Option<&Secret>, b: Option<&Secret>) -> bool {
    a.map(Secret::expose) == b.map(Secret::expose)
}

/// When the credential's token stops working, in seconds since the epoch, for git.
fn expiry(credential: &Credential) -> Option<i64> {
    match credential {
        Credential::Token {
            refresh: Some(refresh),
            ..
        } => Some(refresh.expires_at.timestamp()),
        _ => None,
    }
}

/// The needed scopes a classic token lacks; nothing for fine-grained tokens, whose
/// permissions GitHub does not report.
fn missing_scopes(viewer: &Viewer) -> Vec<(&'static str, &'static str)> {
    let Some(scopes) = &viewer.scopes else {
        return Vec::new();
    };
    NEEDED_SCOPES
        .iter()
        .filter(|(scope, _)| !scopes.grants(scope))
        .copied()
        .collect()
}

/// Every account in the secret store with its credential and, when one can be had, its
/// token. Blocking: runs on the background executor.
fn read_stored_accounts(
    secrets: &dyn SecretStore,
    gh: &dyn GhCli,
) -> Vec<(AccountKey, Credential, Option<Secret>)> {
    let keys = match secrets.accounts() {
        Ok(keys) => keys,
        Err(error) => {
            tracing::info!(%error, "no stored GitHub accounts could be read");
            return Vec::new();
        }
    };
    let mut found = Vec::new();
    for key in keys {
        let stored = match secrets.get(&key) {
            Ok(Some(stored)) => stored,
            Ok(None) => continue,
            Err(error) => {
                tracing::warn!(account = %key, %error, "could not read a stored credential");
                continue;
            }
        };
        let Some(credential) = Credential::decode(&stored) else {
            tracing::warn!(account = %key, "ignoring a stored credential Lycoris cannot read");
            continue;
        };
        let token = match &credential {
            Credential::GhCli => gh.token(&key.host),
            Credential::Token { token, .. } => Some(token.clone()),
        };
        found.push((key, credential, token));
    }
    found
}

/// Whether a status says nothing about the token or code that was sent: a failure on GitHub's
/// side (5xx), a proxy that wants its own sign-in (407), a request that took too long (408), or
/// too many requests (429). The same request can succeed later.
fn is_no_verdict(status: StatusCode) -> bool {
    status.is_server_error()
        || matches!(
            status,
            StatusCode::PROXY_AUTHENTICATION_REQUIRED
                | StatusCode::REQUEST_TIMEOUT
                | StatusCode::TOO_MANY_REQUESTS
        )
}

/// Whether GitHub answered a renewal with a client error that is a verdict on it (a 4xx other
/// than those of [`is_no_verdict`]): the refresh token cannot be used, unlike after no answer
/// or a failure on GitHub's side.
fn is_refusal(error: &ApiError) -> bool {
    match error {
        ApiError::Unauthorized
        | ApiError::SsoRequired { .. }
        | ApiError::NotFound
        | ApiError::Validation { .. }
        | ApiError::AlreadyExists { .. } => true,
        ApiError::Http { status, .. } => status.is_client_error() && !is_no_verdict(*status),
        _ => false,
    }
}

/// How a recovery ended.
enum Recovery {
    /// A working token, with the credential to keep and, when the secret store would not
    /// take a renewed pair, why: the pair it holds is spent, so the next start cannot renew.
    Recovered(Credential, Secret, Option<SecretError>),
    /// GitHub's OAuth endpoint gave no OAuth answer (no network, a timeout, a 5xx, a rate
    /// limit, a page that is not its JSON): nothing is known about the refresh token, so the
    /// account stays and the renewal is retried.
    Unreachable(ApiError),
    /// No token can be had: the account must sign in again.
    Refused,
}

/// Tries to get a working token after a 401: a new one from `gh`, or a renewed device-flow
/// token (stored before it is returned).
async fn recover(
    services: &SessionServices,
    key: &AccountKey,
    credential: Credential,
    rejected: Option<&Secret>,
    cx: &mut AsyncApp,
) -> Recovery {
    match credential {
        Credential::GhCli => {
            // `gh` may have refreshed or replaced its token; the rejected one is no use.
            let gh = services.gh.clone();
            let host = key.host.clone();
            match cx.background_spawn(async move { gh.token(&host) }).await {
                Some(token) if !same_token(Some(&token), rejected) => {
                    Recovery::Recovered(Credential::GhCli, token, None)
                }
                _ => Recovery::Refused,
            }
        }
        Credential::Token {
            refresh: Some(refresh),
            ..
        } => {
            let Ok(host) = Host::new(&key.host) else {
                return Recovery::Refused;
            };
            let flow = DeviceFlow::new(host, refresh.client_id.clone(), services.transport.clone());
            let renewed = match flow.refresh(&refresh.token).await {
                Ok(renewed) => renewed,
                // No answer, a 5xx, a rate limit, a proxy's or a timeout's status, or a page
                // that is not OAuth JSON (a captive portal) says nothing about the refresh
                // token; any other 4xx is GitHub refusing.
                Err(DeviceFlowError::Api(error)) if !is_refusal(&error) => {
                    tracing::info!(account = %key, %error, "could not reach GitHub to renew the token");
                    return Recovery::Unreachable(error);
                }
                Err(error) => {
                    tracing::info!(account = %key, %error, "could not renew the token");
                    return Recovery::Refused;
                }
            };
            let Some(credential) = renewed_credential(renewed, refresh.client_id) else {
                return Recovery::Refused;
            };
            let stored = credential.encode();
            let secrets = services.secrets.clone();
            let store_key = key.clone();
            // Single-use refresh tokens: the new pair must be stored before it is used.
            let saved = cx
                .background_spawn(async move { secrets.set(&store_key, &stored) })
                .await;
            if let Err(error) = &saved {
                tracing::warn!(account = %key, %error, "could not store the renewed token");
            }
            let Credential::Token { token, .. } = &credential else {
                return Recovery::Refused;
            };
            let token = token.clone();
            Recovery::Recovered(credential, token, saved.err())
        }
        Credential::Token { refresh: None, .. } => Recovery::Refused,
    }
}

/// The credential for a token from the device flow or a refresh.
pub(crate) fn renewed_credential(
    token: lycoris_github::auth::DeviceToken,
    client_id: String,
) -> Option<Credential> {
    let refresh = match (token.refresh_token, token.expires_in) {
        (Some(refresh_token), Some(expires_in)) => Some(Refresh {
            client_id,
            token: refresh_token,
            expires_at: Utc::now() + chrono::TimeDelta::from_std(expires_in).ok()?,
        }),
        _ => None,
    };
    Some(Credential::Token {
        token: token.access_token,
        refresh,
    })
}
