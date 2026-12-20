//! The single sign-on banner's "Authorize" button.
//!
//! The session posts one banner per account and organisation when GitHub answers that the
//! organisation's SAML single sign-on has not authorised the token
//! (`Session::report_error` with `ApiError::SsoRequired`), and dismisses it after the next
//! successful request for that organisation. Its primary action is
//! `NoticeAction::Custom("Authorize")`; this module opens the authorisation URL GitHub sent
//! (`X-GitHub-SSO`) in the browser. The banner stays until a request succeeds, since
//! authorising happens in the browser.

use gpui::{App, Window};
use lycoris_state::{AUTHORIZE_SSO, Notice};

use crate::AppState;
use crate::github_status::{is_web, open_web};
use crate::notices::{self, HandlerKind};

/// Registers the handler of the banner's "Authorize" button.
pub(crate) fn init(cx: &mut App) {
    notices::register(
        HandlerKind::Custom(AUTHORIZE_SSO.into()),
        |notice: &Notice, _, _: &mut Window, cx: &mut App| authorize(notice, cx),
        cx,
    );
}

/// Opens the authorisation URL behind `notice`, when it is a web address.
fn authorize(notice: &Notice, cx: &mut App) {
    let url = AppState::global(cx)
        .session
        .read(cx)
        .sso_authorization_url(notice.id)
        .map(str::to_owned);
    match url {
        Some(url) if is_web(&url) => open_web(&url, cx),
        Some(url) => tracing::warn!(%url, "refusing to open a link that is not http or https"),
        None => tracing::warn!("the single sign-on banner has no URL"),
    }
}
