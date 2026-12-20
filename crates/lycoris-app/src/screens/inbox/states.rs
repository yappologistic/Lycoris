//! What the Inbox shows besides rows: signed out, the classic-token explanation, loading,
//! empty, problems with nothing cached, and the banner over cached rows.
//!
//! Cached threads stay visible whatever goes wrong; a full-height state replaces the list
//! only when there is nothing to show. The words match the other GitHub screens'.

use chrono::{DateTime, Utc};
use lycoris_state::{InboxProblem, InboxView, ScopeProblem};
use lycoris_ui::Tone;

use crate::clock::clock_time;
use crate::github_status::{self, ProblemWords};

/// What fills the list area.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Body {
    /// The rows, possibly under a banner.
    Rows,
    /// Nothing listed yet, a listing on its way.
    Loading,
    /// A full-height message, with a Sign in or Retry button when one helps.
    Message {
        selector: &'static str,
        title: String,
        description: String,
        button: Option<Button>,
    },
}

/// The button under a full-height message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Button {
    SignIn,
    Retry,
    ClearFilters,
    /// Open GitHub's single sign-on page at this URL.
    Authorize(String),
}

/// The body for the inbox with `listed` threads in total and `shown` after the filter, the
/// filter narrowed beyond its view or not, the listing loading or not, and `problem`.
pub(crate) fn body(
    listed: usize,
    shown: usize,
    narrowed: bool,
    view: InboxView,
    loading: bool,
    problem: Option<&InboxProblem>,
) -> Body {
    let message = |selector, title: &str, description: &str, button| Body::Message {
        selector,
        title: title.to_owned(),
        description: description.to_owned(),
        button,
    };
    match problem {
        Some(InboxProblem::NoAccount) => {
            return message(
                "inbox-signed-out",
                "Sign in to see notifications",
                "Review requests and mentions appear here.",
                Some(Button::SignIn),
            );
        }
        Some(InboxProblem::ClassicTokenNeeded { .. }) => {
            return message(
                "inbox-classic-token",
                "The inbox needs a classic token or GitHub sign-in",
                "GitHub's notifications API doesn't accept fine-grained tokens. Sign in with \
                 the GitHub CLI, or paste a classic token with the notifications or repo scope.",
                Some(Button::SignIn),
            );
        }
        _ => {}
    }
    if listed == 0 {
        if loading {
            return Body::Loading;
        }
        if let Some(InboxProblem::Scope(problem)) = problem {
            return problem_body(problem);
        }
        return message(
            "inbox-empty",
            "No notifications.",
            "Review requests and mentions appear here.",
            None,
        );
    }
    if shown > 0 {
        return Body::Rows;
    }
    if narrowed {
        return message(
            "inbox-no-match",
            "No notifications match these filters.",
            "Clear the reason or repository to see more.",
            Some(Button::ClearFilters),
        );
    }
    match view {
        InboxView::Unread => message(
            "inbox-no-unread",
            "No unread notifications.",
            "Review requests and mentions appear here.",
            None,
        ),
        InboxView::Saved => message(
            "inbox-no-saved",
            "No saved notifications.",
            "Press S on a notification to keep it here.",
            None,
        ),
        InboxView::All | InboxView::Participating => message(
            "inbox-empty",
            "No notifications.",
            "Review requests and mentions appear here.",
            None,
        ),
    }
}

/// The full-height message for a problem with nothing cached.
fn problem_body(problem: &ScopeProblem) -> Body {
    let (selector, title, description, button) = match problem {
        ScopeProblem::Offline => (
            "inbox-offline",
            "Offline.".to_owned(),
            "Notifications load when you're back online.".to_owned(),
            Some(Button::Retry),
        ),
        ScopeProblem::RateLimited { until } => (
            "inbox-rate-limited",
            "GitHub is rate-limiting Lycoris.".to_owned(),
            format!(
                "Notifications load after it resets at {}.",
                clock_time(*until)
            ),
            None,
        ),
        ScopeProblem::NoAccess => (
            "inbox-no-access",
            "This account can't read notifications.".to_owned(),
            "Sign in with an account whose token has the notifications or repo scope.".to_owned(),
            Some(Button::SignIn),
        ),
        ScopeProblem::SsoRequired { url } => (
            "inbox-sso-required",
            "This organization requires single sign-on.".to_owned(),
            "Authorize Lycoris to see its notifications.".to_owned(),
            Some(Button::Authorize(url.clone())),
        ),
        ScopeProblem::SignedOut | ScopeProblem::NoAccount => (
            "inbox-signed-out",
            "Signed out.".to_owned(),
            "Sign in again to see notifications.".to_owned(),
            Some(Button::SignIn),
        ),
        ScopeProblem::Unavailable => (
            "inbox-unavailable",
            "GitHub is having trouble right now.".to_owned(),
            "Notifications load once it recovers; Lycoris keeps trying.".to_owned(),
            Some(Button::Retry),
        ),
        ScopeProblem::Failed(message) => (
            "inbox-failed",
            "Couldn't load notifications.".to_owned(),
            message.clone(),
            Some(Button::Retry),
        ),
    };
    Body::Message {
        selector,
        title,
        description,
        button,
    }
}

/// What the banner over cached rows says for `problem`: the shared words
/// ([`github_status::words`]), and for a token that lost access, that it can't read
/// notifications any more.
pub(crate) fn banner(
    problem: &InboxProblem,
    synced_at: Option<DateTime<Utc>>,
) -> Option<ProblemWords> {
    let InboxProblem::Scope(problem) = problem else {
        return None;
    };
    match problem {
        ScopeProblem::NoAccess => Some(ProblemWords {
            tone: Tone::Warning,
            text: "This account can't read notifications any more.".to_owned(),
            action: None,
        }),
        other => github_status::words(other, synced_at),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn selector(body: &Body) -> &'static str {
        match body {
            Body::Message { selector, .. } => selector,
            Body::Rows => "rows",
            Body::Loading => "loading",
        }
    }

    #[test]
    fn account_problems_come_before_everything() {
        let classic = InboxProblem::ClassicTokenNeeded {
            host: "github.com".to_owned(),
        };
        let body = body(0, 0, false, InboxView::Unread, false, Some(&classic));
        let Body::Message {
            title,
            button,
            description,
            ..
        } = &body
        else {
            panic!("a message, got {body:?}");
        };
        assert_eq!(title, "The inbox needs a classic token or GitHub sign-in");
        assert!(description.contains("fine-grained"));
        assert_eq!(*button, Some(Button::SignIn));
        assert_eq!(
            selector(&super::body(
                3,
                3,
                false,
                InboxView::All,
                false,
                Some(&InboxProblem::NoAccount)
            )),
            "inbox-signed-out"
        );
    }

    #[test]
    fn cached_rows_stay_through_problems() {
        let offline = InboxProblem::Scope(ScopeProblem::Offline);
        assert_eq!(
            body(4, 2, false, InboxView::Unread, false, Some(&offline)),
            Body::Rows
        );
        assert_eq!(
            selector(&body(0, 0, false, InboxView::Unread, false, Some(&offline))),
            "inbox-offline"
        );
        assert_eq!(
            body(0, 0, false, InboxView::Unread, true, Some(&offline)),
            Body::Loading,
            "a listing on its way wins over the problem"
        );
    }

    #[test]
    fn empty_states_say_what_is_empty() {
        let empty = body(0, 0, false, InboxView::Unread, false, None);
        assert_eq!(
            empty,
            Body::Message {
                selector: "inbox-empty",
                title: "No notifications.".to_owned(),
                description: "Review requests and mentions appear here.".to_owned(),
                button: None,
            }
        );
        assert_eq!(
            selector(&body(3, 0, true, InboxView::All, false, None)),
            "inbox-no-match"
        );
        assert_eq!(
            selector(&body(3, 0, false, InboxView::Unread, false, None)),
            "inbox-no-unread"
        );
        assert_eq!(
            selector(&body(3, 0, false, InboxView::Saved, false, None)),
            "inbox-no-saved"
        );
    }

    #[test]
    fn banners_name_the_problem() {
        crate::clock::pin(Some(0));
        let at = DateTime::parse_from_rfc3339("2026-12-04T14:02:00Z")
            .unwrap()
            .to_utc();
        assert_eq!(
            banner(&InboxProblem::Scope(ScopeProblem::Offline), Some(at)),
            github_status::words(&ScopeProblem::Offline, Some(at)),
            "the words every GitHub screen uses"
        );
        assert_eq!(
            banner(&InboxProblem::Scope(ScopeProblem::NoAccess), None).map(|words| words.text),
            Some("This account can't read notifications any more.".to_owned()),
            "rows stay, so a lost access is a banner here, not a body"
        );
        assert_eq!(banner(&InboxProblem::NoAccount, None), None);
        crate::clock::pin(None);
    }
}
