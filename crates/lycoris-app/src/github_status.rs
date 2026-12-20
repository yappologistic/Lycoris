//! What the GitHub screens show besides their content: the body of a
//! list or a detail (rows, loading skeleton, empty, signed out, no access, or a problem with
//! nothing cached), and the words and buttons a [`ScopeProblem`] gets, in one place, so the
//! Pull requests, Issues, Actions and Inbox screens, the checks view and the pull request
//! detail all say the same thing.
//!
//! Cached content stays visible through every problem, under a banner ([`banner`]); a
//! full-height message ([`problem_state`]) replaces it only when nothing is cached.
//!
//! Ages and times of day come from [`crate::clock`].

use std::time::Instant;

use chrono::{DateTime, Utc};
use gpui::{
    AnyElement, App, Context, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, Styled as _, Task, Window, div, relative,
};
use lycoris_github::ApiError;
use lycoris_state::ScopeProblem;
use lycoris_theme::{ActiveTheme as _, metrics, motion};
use lycoris_ui::{Banner, Button, ButtonSize, EmptyState, Placeholder, Tone};

use crate::clock::clock_time;

/// The button that asks GitHub again after a failure, in every banner and body.
pub(crate) const RETRY: &str = "Retry";

/// The button that opens GitHub's single sign-on page for an organization's data.
pub(crate) const AUTHORIZE: &str = "Authorize";

/// Opens `url` in the browser when it is a web page (`http` or `https`), and does nothing
/// otherwise. Links in GitHub's data can be set by anyone with a token on the repository (a
/// check's details URL, a commit status's target), so a `file:`, `javascript:` or custom app
/// scheme is refused rather than handed to the desktop. Every link the app opens goes
/// through here (`clippy.toml` bans `App::open_url` everywhere else).
pub(crate) fn open_web(url: &str, cx: &mut App) {
    if is_web(url) {
        #[expect(
            clippy::disallowed_methods,
            reason = "the one sanctioned call: `url` was checked to be a web page just above"
        )]
        cx.open_url(url);
    } else {
        tracing::warn!(url, "refused to open a link that is not a web page");
    }
}

/// Whether `url` is an `http` or `https` address with a host, and no whitespace or control
/// characters anywhere (which a desktop handler could read as a second argument).
pub(crate) fn is_web(url: &str) -> bool {
    if url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    url.split_once("://").is_some_and(|(scheme, rest)| {
        let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
        (scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http"))
            && !host.is_empty()
    })
}

/// How many skeleton rows the loading state draws.
const SKELETON_ROWS: usize = 6;

/// What a list's or a detail's body shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Body {
    /// The content (possibly under a banner).
    Rows,
    /// Nothing yet, something on its way (after the loading gate's 300 ms).
    Loading,
    /// GitHub answered with nothing.
    Empty,
    /// Nobody is signed in to the host, or the account was signed out.
    SignedOut,
    /// The token cannot see this.
    NoAccess,
    /// Nothing cached and a problem in the way: the problem's words fill the body.
    Problem(ScopeProblem),
}

/// The body for content with `rows` rows, a cached or fetched value or not, still loading or
/// not, and `problem`.
pub(crate) fn body(
    rows: usize,
    has_value: bool,
    loading: bool,
    problem: Option<&ScopeProblem>,
) -> Body {
    match problem {
        Some(ScopeProblem::NoAccount | ScopeProblem::SignedOut) if rows == 0 => Body::SignedOut,
        Some(ScopeProblem::NoAccess) => Body::NoAccess,
        _ if rows > 0 => Body::Rows,
        Some(problem) if !has_value => Body::Problem(problem.clone()),
        _ if loading || !has_value => Body::Loading,
        _ => Body::Empty,
    }
}

/// The button a problem offers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ProblemAction {
    /// Ask GitHub again ([`RETRY`]).
    Retry,
    /// Open GitHub's single sign-on page at this URL ([`AUTHORIZE`]). The URL expires, so it
    /// is read from the problem each time and never kept.
    Authorize(String),
}

/// What a problem says: its tone, its words and the button it offers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProblemWords {
    /// The banner's tone.
    pub(crate) tone: Tone,
    /// One sentence or two: "Offline. Showing data from 14:02."
    pub(crate) text: String,
    /// The button, if the user can do something.
    pub(crate) action: Option<ProblemAction>,
}

/// The words for `problem` over content synced at `synced_at` (or never). `None` for
/// [`ScopeProblem::NoAccess`], which hides the content and has a body of its own.
pub(crate) fn words(
    problem: &ScopeProblem,
    synced_at: Option<DateTime<Utc>>,
) -> Option<ProblemWords> {
    let (tone, text, action) = match problem {
        ScopeProblem::Offline => (
            Tone::Info,
            match synced_at {
                Some(at) => format!("Offline. Showing data from {}.", clock_time(at)),
                None => "Offline. This loads when you're back online.".to_owned(),
            },
            None,
        ),
        ScopeProblem::RateLimited { until } => (
            Tone::Warning,
            format!(
                "GitHub is rate-limiting Lycoris. Resets at {}.",
                clock_time(*until)
            ),
            None,
        ),
        ScopeProblem::SsoRequired { url } => (
            Tone::Warning,
            "This organization requires single sign-on. Authorize Lycoris to see its data."
                .to_owned(),
            Some(ProblemAction::Authorize(url.clone())),
        ),
        // An outage on GitHub's side the scope keeps retrying: calm words, and Retry to ask
        // now instead of waiting.
        ScopeProblem::Unavailable => (
            Tone::Warning,
            match synced_at {
                Some(at) => format!(
                    "GitHub is having trouble. Showing data from {}; trying again.",
                    clock_time(at)
                ),
                None => {
                    "GitHub is having trouble right now. Trying again automatically.".to_owned()
                }
            },
            Some(ProblemAction::Retry),
        ),
        ScopeProblem::Failed(message) => {
            (Tone::Danger, message.clone(), Some(ProblemAction::Retry))
        }
        ScopeProblem::SignedOut | ScopeProblem::NoAccount => (
            Tone::Warning,
            "Signed out. Showing data from before.".to_owned(),
            None,
        ),
        ScopeProblem::NoAccess => return None,
    };
    Some(ProblemWords { tone, text, action })
}

/// The words for `problem` when nothing is cached: [`words`] without a sync time, or "This
/// account can't see this." for [`ScopeProblem::NoAccess`].
pub(crate) fn message(problem: &ScopeProblem) -> String {
    words(problem, None).map_or_else(|| "This account can't see this.".to_owned(), |w| w.text)
}

/// The banner `id` over cached content for `problem`, or `None` when it needs none. Retry
/// runs `on_retry`; Authorize opens the sign-on page.
pub(crate) fn banner(
    id: &'static str,
    problem: &ScopeProblem,
    synced_at: Option<DateTime<Utc>>,
    on_retry: impl Fn(&mut Window, &mut App) + 'static,
) -> Option<Banner> {
    let words = words(problem, synced_at)?;
    let banner = Banner::new(id, words.tone, words.text);
    Some(match words.action {
        Some(ProblemAction::Retry) => {
            banner.action(RETRY, move |_, window, cx| on_retry(window, cx))
        }
        Some(ProblemAction::Authorize(url)) => {
            banner.primary_action(AUTHORIZE, move |_, _, cx| open_web(&url, cx))
        }
        None => banner,
    })
}

/// The full-height message `selector` for `problem` when nothing is cached ([`message`]),
/// with its button (`button_id`).
pub(crate) fn problem_state(
    selector: &'static str,
    button_id: &'static str,
    problem: &ScopeProblem,
    on_retry: impl Fn(&mut Window, &mut App) + 'static,
) -> AnyElement {
    problem_state_with(selector, button_id, problem, message(problem), on_retry)
}

/// [`problem_state`] reading `text`, for a screen that words a problem its own way ("Sign in
/// to github.com to see this issue."). The button (`button_id`) is Authorize for single
/// sign-on, which opens the sign-on page, and Retry otherwise, which runs `on_retry`: with
/// nothing to show, asking again is always worth offering.
pub(crate) fn problem_state_with(
    selector: &'static str,
    button_id: &'static str,
    problem: &ScopeProblem,
    text: String,
    on_retry: impl Fn(&mut Window, &mut App) + 'static,
) -> AnyElement {
    let button = match problem {
        ScopeProblem::SsoRequired { url } => {
            let url = url.clone();
            Button::new(button_id, AUTHORIZE)
                .size(ButtonSize::Sm)
                .primary()
                .on_click(move |_, _, cx| open_web(&url, cx))
        }
        _ => Button::new(button_id, RETRY)
            .size(ButtonSize::Sm)
            .on_click(move |_, window, cx| on_retry(window, cx)),
    };
    empty(selector, text, None, Some(button.into_any_element()))
}

/// When a page that is loading may show its skeleton: [`motion::LOADING_DELAY`] after it
/// started loading, so a page whose cache answers within a frame or two never
/// flashes one. Keep one per page and ask [`SkeletonDelay::visible`] while drawing.
#[derive(Debug, Default)]
pub(crate) struct SkeletonDelay {
    since: Option<Instant>,
    /// Redraws the page once the delay is over.
    timer: Option<Task<()>>,
}

impl SkeletonDelay {
    /// Whether the skeleton shows now. `loading` is the page's loading state; the delay
    /// starts with its first `true` and is forgotten with the next `false`. Schedules one
    /// redraw of `cx`'s view for when the delay ends.
    pub(crate) fn visible<V: 'static>(&mut self, loading: bool, cx: &mut Context<'_, V>) -> bool {
        if !loading {
            self.since = None;
            self.timer = None;
            return false;
        }
        let now = cx.background_executor().now();
        let since = *self.since.get_or_insert(now);
        let waited = now.saturating_duration_since(since);
        if waited >= motion::LOADING_DELAY {
            self.timer = None;
            return true;
        }
        if self.timer.is_none() {
            let rest = motion::LOADING_DELAY.saturating_sub(waited);
            self.timer = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(rest).await;
                this.update(cx, |_, cx| cx.notify()).ok();
            }));
        }
        false
    }
}

/// The column a skeleton stands in, so the rows that replace it start where it did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SkeletonColumn {
    /// The column the skeleton is drawn in is already the content's (a list body inside
    /// `item_row::list_band`, a pane): the skeleton fills it.
    Parent,
    /// A pull request's or issue's page: the skeleton sits in `conversation::page_column`, as
    /// the header above it and the timeline after it do, centred on a wide window.
    Page,
}

/// Skeleton rows of the final height, findable as `selector`, in `column`: quiet bars at
/// 60 % width, no shimmer.
pub(crate) fn skeleton(selector: &'static str, column: SkeletonColumn, cx: &App) -> AnyElement {
    let colors = cx.theme().colors;
    let rows = div()
        .debug_selector(move || selector.into())
        .flex()
        .flex_col()
        .w_full()
        // On a short window the rows stop at the region's edge instead of running under
        // the status bar.
        .max_h_full()
        .overflow_hidden()
        .px_2()
        .py_1()
        .children((0..SKELETON_ROWS).map(|_| {
            div()
                // Each keeps its row height; the last ones are clipped, never squeezed.
                .flex_none()
                .flex()
                .flex_col()
                .justify_center()
                .gap_2()
                .h(cx.theme().two_line_row_height())
                .px_2()
                .child(
                    div()
                        .h(metrics::SKELETON_BAR_HEIGHT)
                        .w(relative(0.6))
                        .rounded(metrics::RADIUS_SM)
                        .bg(colors.hover_panel),
                )
                .child(
                    div()
                        .h(metrics::SKELETON_BAR_HEIGHT)
                        .w(relative(0.3))
                        .rounded(metrics::RADIUS_SM)
                        .bg(colors.hover_panel),
                )
        }));
    match column {
        SkeletonColumn::Parent => rows.into_any_element(),
        SkeletonColumn::Page => crate::conversation::page_column()
            .flex_1()
            .min_h_0()
            .child(rows)
            .into_any_element(),
    }
}

/// An empty state, findable as `selector`, with an optional description and button, centred
/// in the region it stands in for ([`Placeholder`]).
pub(crate) fn empty(
    selector: &'static str,
    title: impl Into<SharedString>,
    description: Option<String>,
    action: Option<AnyElement>,
) -> AnyElement {
    let mut state = EmptyState::new(title);
    if let Some(description) = description {
        state = state.description(description);
    }
    if let Some(action) = action {
        state = state.action(action);
    }
    Placeholder::new(selector, state).into_any_element()
}

/// Why GitHub didn't do `what` ("the re-run"), for a notice. An outage (a 5xx answer) or a
/// lost connection passes, so it reads calmly and says to try again; anything else is
/// GitHub's refusal, in its words.
pub(crate) fn failure_note(what: &str, error: &ApiError) -> String {
    match error {
        ApiError::Http { status, .. } if status.is_server_error() => {
            format!("GitHub is having trouble right now; try {what} again in a moment.")
        }
        ApiError::Transport(_) => format!("Couldn't reach GitHub; try {what} again once online."),
        other => format!("GitHub refused {what}: {other}"),
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone as _;

    use super::*;

    #[test]
    fn an_outage_reads_calmly_and_a_refusal_keeps_githubs_words() {
        let outage = ApiError::Http {
            status: gpui::http_client::http::StatusCode::BAD_GATEWAY,
            message: None,
        };
        assert_eq!(
            failure_note("the re-run", &outage),
            "GitHub is having trouble right now; try the re-run again in a moment."
        );
        let refused = ApiError::Http {
            status: gpui::http_client::http::StatusCode::FORBIDDEN,
            message: None,
        };
        assert_eq!(
            failure_note("the re-run", &refused),
            "GitHub refused the re-run: GitHub answered 403 Forbidden"
        );
    }

    #[test]
    fn content_stays_visible_through_problems_and_fills_the_body_only_when_empty() {
        let offline = ScopeProblem::Offline;
        assert_eq!(body(3, true, false, Some(&offline)), Body::Rows);
        assert_eq!(
            body(0, false, false, Some(&offline)),
            Body::Problem(offline.clone())
        );
        assert_eq!(
            body(0, true, false, Some(&offline)),
            Body::Empty,
            "an empty answer, cached"
        );
        assert_eq!(body(0, false, true, None), Body::Loading);
        assert_eq!(body(0, true, false, None), Body::Empty);
        assert_eq!(
            body(0, false, false, Some(&ScopeProblem::SignedOut)),
            Body::SignedOut
        );
        assert_eq!(
            body(4, true, false, Some(&ScopeProblem::SignedOut)),
            Body::Rows
        );
        assert_eq!(
            body(4, true, false, Some(&ScopeProblem::NoAccess)),
            Body::NoAccess
        );
        let sso = ScopeProblem::SsoRequired {
            url: "https://github.com/orgs/acme/sso".to_owned(),
        };
        assert_eq!(
            body(0, false, false, Some(&sso)),
            Body::Problem(sso.clone()),
            "single sign-on is not \"no access\": the account can see it once authorized"
        );
        assert_eq!(body(2, true, false, Some(&sso)), Body::Rows);
    }

    #[test]
    fn problems_say_when_the_data_is_from_when_the_limit_resets_and_what_to_do() {
        crate::clock::pin(Some(0));
        let at = Utc.with_ymd_and_hms(2026, 12, 4, 14, 2, 0).unwrap();
        let said = |problem: ScopeProblem, synced: Option<DateTime<Utc>>| {
            words(&problem, synced).map(|words| (words.text, words.action))
        };
        assert_eq!(
            said(ScopeProblem::Offline, Some(at)),
            Some(("Offline. Showing data from 14:02.".to_owned(), None))
        );
        assert_eq!(
            said(ScopeProblem::Offline, None),
            Some((
                "Offline. This loads when you're back online.".to_owned(),
                None
            )),
            "never a bare \"Offline.\""
        );
        assert_eq!(
            said(ScopeProblem::RateLimited { until: at }, None),
            Some((
                "GitHub is rate-limiting Lycoris. Resets at 14:02.".to_owned(),
                None
            ))
        );
        // An outage: calm words, what is shown, and that it keeps trying.
        assert_eq!(
            said(ScopeProblem::Unavailable, Some(at)),
            Some((
                "GitHub is having trouble. Showing data from 14:02; trying again.".to_owned(),
                Some(ProblemAction::Retry)
            ))
        );
        assert_eq!(
            said(ScopeProblem::Unavailable, None),
            Some((
                "GitHub is having trouble right now. Trying again automatically.".to_owned(),
                Some(ProblemAction::Retry)
            ))
        );
        assert_eq!(
            words(&ScopeProblem::Unavailable, None).map(|words| words.tone),
            Some(Tone::Warning),
            "not an error the user caused"
        );
        assert_eq!(
            said(
                ScopeProblem::Failed("GitHub returned an error (502).".to_owned()),
                None
            ),
            Some((
                "GitHub returned an error (502).".to_owned(),
                Some(ProblemAction::Retry)
            ))
        );
        let url = "https://github.com/orgs/acme/sso?authorization_request=abc".to_owned();
        assert_eq!(
            said(ScopeProblem::SsoRequired { url: url.clone() }, Some(at)),
            Some((
                "This organization requires single sign-on. Authorize Lycoris to see its data."
                    .to_owned(),
                Some(ProblemAction::Authorize(url))
            ))
        );
        assert_eq!(said(ScopeProblem::NoAccess, Some(at)), None);
        assert_eq!(
            message(&ScopeProblem::NoAccess),
            "This account can't see this."
        );
        crate::clock::pin(None);
    }
}
