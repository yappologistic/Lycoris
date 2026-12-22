//! [`DeviceSignIn`]: one run of the OAuth device flow, as an entity the sign-in
//! dialog observes.
//!
//! It asks GitHub for a code, shows it ([`DeviceSignInState::Waiting`]), polls on the
//! executor's timer at the interval GitHub sets (longer after `slow_down`), and once the
//! user approves, finishes like any sign-in: `GET /user`, then the token and its refresh data
//! go to the secret store. A poll that gets no answer (no network for a moment, a
//! timeout, a 5xx) does not end it: it polls again at the interval while the code is valid.
//! Dropping the entity or calling [`DeviceSignIn::cancel`] stops the
//! polling.

use std::sync::Arc;

use gpui::{Context, EventEmitter, Task, WeakEntity};
use lycoris_github::auth::{DEFAULT_SCOPES, DeviceFlow, DeviceFlowError, DevicePoll};
use lycoris_github::{ApiError, Host, TransportError};

use super::{Session, SignInError, SignedIn, renewed_credential};
use crate::accounts::Credential;

/// Where a device sign-in stands.
#[derive(Debug, Clone)]
pub enum DeviceSignInState {
    /// Asking GitHub for a code.
    Requesting,
    /// Show `user_code` large and selectable, with "Copy code and open browser" for
    /// `verification_uri`.
    Waiting {
        /// The code to type (`WDJB-MJHT`).
        user_code: String,
        /// Where to type it.
        verification_uri: String,
    },
    /// The user approved; checking the token and storing it.
    Finishing,
    /// Signed in.
    SignedIn(SignedIn),
    /// It ended without a sign-in: expired, denied, disabled for the app, or a request
    /// failed.
    Failed(Arc<SignInError>),
    /// The user cancelled in Lycoris.
    Cancelled,
}

/// One run of the device flow.
pub struct DeviceSignIn {
    state: DeviceSignInState,
    task: Option<Task<()>>,
}

impl EventEmitter<DeviceSignInState> for DeviceSignIn {}

impl std::fmt::Debug for DeviceSignIn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeviceSignIn")
            .field("state", &self.state)
            .finish_non_exhaustive()
    }
}

impl DeviceSignIn {
    pub(super) fn start(
        flow: DeviceFlow,
        host: Host,
        client_id: String,
        session: WeakEntity<Session>,
        cx: &mut Context<'_, Self>,
    ) -> DeviceSignIn {
        let task = cx.spawn(async move |this, cx| {
            let outcome = run(&flow, &this, cx).await;
            let finished = match outcome {
                Ok(token) => {
                    let _ = this.update(cx, |sign_in, cx| {
                        sign_in.set_state(DeviceSignInState::Finishing, cx);
                    });
                    finish(token, host, client_id, &session, cx).await
                }
                Err(error) => Err(error),
            };
            let _ = this.update(cx, |sign_in, cx| {
                sign_in.task = None;
                let state = match finished {
                    Ok(signed_in) => DeviceSignInState::SignedIn(signed_in),
                    Err(error) => DeviceSignInState::Failed(Arc::new(error)),
                };
                sign_in.set_state(state, cx);
            });
        });
        DeviceSignIn {
            state: DeviceSignInState::Requesting,
            task: Some(task),
        }
    }

    /// Where the sign-in stands.
    pub fn state(&self) -> &DeviceSignInState {
        &self.state
    }

    /// Stops polling. Nothing is stored.
    pub fn cancel(&mut self, cx: &mut Context<'_, Self>) {
        if self.task.take().is_some() {
            self.set_state(DeviceSignInState::Cancelled, cx);
        }
    }

    fn set_state(&mut self, state: DeviceSignInState, cx: &mut Context<'_, Self>) {
        self.state = state.clone();
        cx.emit(state);
        cx.notify();
    }
}

/// Gets the code, shows it, and polls until GitHub hands out a token or the flow fails.
async fn run(
    flow: &DeviceFlow,
    this: &WeakEntity<DeviceSignIn>,
    cx: &mut gpui::AsyncApp,
) -> Result<lycoris_github::auth::DeviceToken, SignInError> {
    let mut authorization = flow.start(DEFAULT_SCOPES).await?;
    let waiting = DeviceSignInState::Waiting {
        user_code: authorization.user_code.clone(),
        verification_uri: authorization.verification_uri.clone(),
    };
    this.update(cx, |sign_in, cx| sign_in.set_state(waiting, cx))
        .map_err(|_| SignInError::Api(super::gone()))?;
    // The code runs out on the clock, whether the time went to waiting or to slow polls.
    let shown_at = cx.background_executor().now();
    loop {
        cx.background_executor()
            .timer(authorization.interval())
            .await;
        match flow.poll(&mut authorization).await {
            Ok(DevicePoll::Pending) => {}
            Ok(DevicePoll::Authorized(token)) => return Ok(token),
            // A poll that got no answer says nothing about the code, which the user may be
            // typing on GitHub right now: poll again at the interval while it is valid.
            Err(DeviceFlowError::Api(error))
                if got_no_answer(&error)
                    && cx.background_executor().now() - shown_at < authorization.expires_in =>
            {
                tracing::info!(%error, "a device sign-in poll got no answer; polling again");
            }
            Err(error) => return Err(error.into()),
        }
    }
}

/// Whether a request failed without an answer about it: no network for a moment, a timeout,
/// or a status that says nothing about the code ([`is_no_verdict`](super::is_no_verdict)).
fn got_no_answer(error: &ApiError) -> bool {
    match error {
        ApiError::Transport(TransportError::Connect(_) | TransportError::Timeout(_)) => true,
        ApiError::Http { status, .. } => super::is_no_verdict(*status),
        _ => false,
    }
}

/// Signs in with the token through the session (profile check, storage, account).
async fn finish(
    token: lycoris_github::auth::DeviceToken,
    host: Host,
    client_id: String,
    session: &WeakEntity<Session>,
    cx: &mut gpui::AsyncApp,
) -> Result<SignedIn, SignInError> {
    let Some(Credential::Token { token, refresh }) = renewed_credential(token, client_id) else {
        return Err(SignInError::Rejected);
    };
    let task = session
        .update(cx, |session, cx| {
            session.finish_device_sign_in(host, token, refresh, cx)
        })
        .map_err(|_| SignInError::Api(super::gone()))?;
    task.await
}
