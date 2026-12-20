//! [`WatchDialog`]: the three repository subscription levels (Participating, All activity,
//! Ignore) plus an "Open on GitHub" link for the custom levels.
//!
//! # What the rows show
//!
//! The level GitHub has is the row with the check, and only that. The keyboard cursor is the
//! one filled row (`accent.subtle.raised`, as in every menu), and the pointer's row takes the
//! raised hover fill; no fill stands for "chosen", so two filled rows never compete.
//!
//! # The line under the rows
//!
//! Room for it is always laid out under the rows, so nothing below moves when it fills:
//! "Loading…" once a read has run for [`motion::LOADING_DELAY`](lycoris_theme::motion), or the
//! last failure with what to do about it ([`Remedy`]): Retry reads again, Sign in opens the
//! sign-in dialog.

use gpui::{
    AnyElement, App, AppContext as _, Context, FocusHandle, Focusable, Hsla,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Task, Window, div, prelude::FluentBuilder as _,
};
use lycoris_assets::IconName;
use lycoris_git::RemoteRepo;
use lycoris_github::{
    ApiError, RepoRef, RepositorySubscription, Subscription, TransportError, WriteRequest,
};
use lycoris_state::{NewWrite, ScopeProblem, WriteError};
use lycoris_store::AccountKey;
use lycoris_theme::{ActiveTheme as _, Colors, metrics};
use lycoris_ui::{Button, ButtonSize, Dialog, Icon, StyledExt as _, Surface, menu_actions};

use super::{cache_put, cached_for};
use crate::accounts::SignIn;
use crate::github_status::SkeletonDelay;
use crate::shell::close_dialog;
use crate::{AppState, github_status};

/// One choice in the Watch dialog.
struct OptionRow {
    id: &'static str,
    state: Subscription,
    title: &'static str,
    description: &'static str,
}

/// The three levels the GitHub public API supports, in GitHub's order.
const OPTIONS: [OptionRow; 3] = [
    OptionRow {
        id: "watch-option-participating",
        state: Subscription::Unsubscribed,
        title: "Participating and @mentions",
        description: "Only when you take part or are @mentioned.",
    },
    OptionRow {
        id: "watch-option-all",
        state: Subscription::Subscribed,
        title: "All activity",
        description: "Everything in this repository.",
    },
    OptionRow {
        id: "watch-option-ignore",
        state: Subscription::Ignored,
        title: "Ignore",
        description: "Nothing.",
    },
];

/// What the line under the rows offers after a failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Remedy {
    /// Read the watch setting again.
    Retry,
    /// Open the sign-in dialog: nobody is signed in for the repository's host.
    SignIn,
}

/// The last failure: its words, and what the user can do about it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Problem {
    text: SharedString,
    remedy: Option<Remedy>,
}

impl Problem {
    /// Nobody is signed in for `host`.
    fn signed_out(host: &str) -> Problem {
        Problem {
            text: format!("Sign in to {host} to watch this repository.").into(),
            remedy: Some(Remedy::SignIn),
        }
    }

    /// Why the watch setting could not be read. A lost connection and an outage read calmly
    /// and never show the transport's words; a refusal keeps GitHub's.
    fn read_failed(host: &str, error: &ApiError) -> Problem {
        let retry = Some(Remedy::Retry);
        match error {
            ApiError::Unauthorized => Problem::signed_out(host),
            ApiError::Transport(TransportError::Connect(_) | TransportError::Timeout(_)) => {
                Problem {
                    text: "You're offline. Try again once you're back online.".into(),
                    remedy: retry,
                }
            }
            ApiError::Http { status, .. } if status.is_server_error() => Problem {
                text: "GitHub is having trouble right now. Try again in a moment.".into(),
                remedy: retry,
            },
            ApiError::RateLimited { reset_at } => Problem {
                text: github_status::message(&ScopeProblem::RateLimited { until: *reset_at })
                    .into(),
                remedy: retry,
            },
            ApiError::NotFound => Problem {
                text: "This account can't see this repository.".into(),
                remedy: None,
            },
            other => Problem {
                text: format!("Couldn't load the watch setting: {other}").into(),
                remedy: retry,
            },
        }
    }

    /// Why a change was not made. The queue's words already say what happened to the change
    /// ("Nothing was sent", "try again in a moment").
    fn write_failed(error: &WriteError) -> Problem {
        Problem {
            text: format!("Couldn't update the watch setting. {error}").into(),
            remedy: matches!(error, WriteError::SignedOut { .. }).then_some(Remedy::SignIn),
        }
    }
}

/// The fill of a row: the keyboard cursor's row is the only one filled. The chosen level has
/// no fill of its own (its check says it), and rows that cannot be chosen yet show no cursor.
fn row_fill(cursor: bool, disabled: bool, colors: &Colors) -> Option<Hsla> {
    (cursor && !disabled).then(|| Surface::Raised.selection(colors))
}

/// Modal dialog for viewing and changing a repository's GitHub notification subscription.
pub struct WatchDialog {
    focus_handle: FocusHandle,
    repo: RemoteRepo,
    /// Whose setting this is: the account that answered for the repository at the last read.
    /// `None` while nobody is signed in for it.
    account: Option<AccountKey>,
    /// The subscription shown once known: GitHub's last answer, or a choice GitHub has not
    /// answered yet.
    subscription: Option<RepositorySubscription>,
    /// How many changes this dialog has sent: only the latest one's answer is shown.
    choices: u64,
    /// Highlighted row index for keyboard navigation.
    cursor: usize,
    /// Whether the `viewerSubscription` read is in flight.
    loading: bool,
    /// Holds "Loading…" back until the read has run for a moment.
    skeleton: SkeletonDelay,
    /// The last read's or change's failure, cleared on the next attempt.
    problem: Option<Problem>,
    /// The read while it runs; closing the dialog stops it.
    task: Option<Task<()>>,
}

impl std::fmt::Debug for WatchDialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WatchDialog")
            .field("repo", &self.repo)
            .field("subscription", &self.subscription)
            .field("loading", &self.loading)
            .finish_non_exhaustive()
    }
}

impl WatchDialog {
    /// Builds the dialog for `repo`: draws immediately from the run cache when the account's
    /// setting was already read this run, otherwise starts one `viewerSubscription` read off
    /// the UI thread.
    pub fn new(repo: RemoteRepo, window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);
        let mut dialog = WatchDialog {
            focus_handle,
            repo,
            account: None,
            subscription: None,
            choices: 0,
            cursor: 0,
            loading: false,
            skeleton: SkeletonDelay::default(),
            problem: None,
            task: None,
        };
        dialog.load(cx);
        dialog
    }

    /// The subscription currently shown (including optimistic edits).
    pub fn current_state(&self) -> Option<Subscription> {
        self.subscription.as_ref().map(|sub| sub.state)
    }

    /// The last error shown, if any.
    pub fn error(&self) -> Option<&SharedString> {
        self.problem.as_ref().map(|problem| &problem.text)
    }

    /// What the error line offers, if anything.
    pub fn remedy(&self) -> Option<Remedy> {
        self.problem.as_ref().and_then(|problem| problem.remedy)
    }

    /// Whether the read is still running.
    pub fn is_loading(&self) -> bool {
        self.loading
    }

    /// Shows the setting of the account that answers for the repository now: from the run
    /// cache when it was read already, otherwise with one `viewerSubscription` read. Also what
    /// Retry runs.
    pub fn load(&mut self, cx: &mut Context<'_, Self>) {
        self.task = None;
        self.loading = false;
        self.problem = None;
        cx.notify();
        let session = AppState::global(cx).session.clone();
        let signed_in = {
            let session = session.read(cx);
            session.account_for_repo(&self.repo).and_then(|account| {
                let key = account.key.clone();
                session.client_for_account(&key).map(|client| (key, client))
            })
        };
        let Some((account, client)) = signed_in else {
            self.account = None;
            self.subscription = None;
            self.problem = Some(Problem::signed_out(&self.repo.host));
            return;
        };
        self.subscription = cached_for(&account, &self.repo, cx);
        self.account = Some(account.clone());
        if let Some(known) = &self.subscription {
            self.cursor = option_index(known.state).unwrap_or(0);
            return;
        }
        self.loading = true;
        let repo_ref = RepoRef::new(&self.repo.owner, &self.repo.name);
        let read =
            cx.background_spawn(async move { client.repository_subscription(&repo_ref).await });
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = read.await;
            this.update(cx, |this, cx| {
                this.loading = false;
                this.task = None;
                match result {
                    Ok(subscription) => {
                        session.update(cx, lycoris_state::Session::report_success);
                        this.cursor = option_index(subscription.state).unwrap_or(0);
                        cache_put(&account, &this.repo, subscription.clone(), cx);
                        this.subscription = Some(subscription);
                    }
                    Err(error) => {
                        session.update(cx, |session, cx| {
                            session.report_error(&account, &error, cx);
                        });
                        this.problem = Some(Problem::read_failed(&this.repo.host, &error));
                    }
                }
                cx.notify();
            })
            .ok();
        }));
    }

    /// Selects `next` in the current frame and queues `updateSubscription` with the app's
    /// GitHub writes.
    ///
    /// The write belongs to the app, not to this dialog: it is sent, and its answer recorded
    /// in the run cache, even when the dialog closes first. Until GitHub answers, the choice
    /// lives in this dialog alone (the run cache keeps GitHub's last answer), so a refusal puts
    /// back what GitHub has, with an inline error while the dialog is still open. Of two
    /// choices made in a row the later one is the one shown. The change is made as the
    /// account whose setting is shown, whoever answers for the repository by then.
    pub fn choose(&mut self, next: Subscription, cx: &mut Context<'_, Self>) {
        let (Some(current), Some(account)) = (self.subscription.clone(), self.account.clone())
        else {
            return;
        };
        if let Some(index) = option_index(next) {
            self.cursor = index;
        }
        self.problem = None;
        cx.notify();
        if current.state == next {
            return;
        }
        self.subscription = Some(RepositorySubscription {
            id: current.id.clone(),
            state: next,
        });
        self.choices += 1;
        let choice = self.choices;

        let repo = self.repo.clone();
        let write = NewWrite::new(
            account.clone(),
            format!("Watch setting for {}/{}", repo.owner, repo.name),
            WriteRequest::set_subscription(&current.id, next),
        );
        let writes = AppState::global(cx).github.writes.clone();
        let sent = writes.update(cx, |writes, cx| writes.submit(write, cx));
        cx.spawn(async move |this, cx| {
            let result = sent.result.await;
            cx.update(|cx| {
                // GitHub's acceptance is the confirmation: `updateSubscription` sets the level
                // it was given.
                if result.is_ok() {
                    let confirmed = RepositorySubscription {
                        id: current.id.clone(),
                        state: next,
                    };
                    cache_put(&account, &repo, confirmed, cx);
                }
                let known = cached_for(&account, &repo, cx).unwrap_or(current);
                this.update(cx, |this, cx| {
                    if this.choices != choice || this.account.as_ref() != Some(&account) {
                        return;
                    }
                    this.subscription = Some(known);
                    if let Err(error) = &result {
                        this.problem = Some(Problem::write_failed(error));
                    }
                    cx.notify();
                })
                .ok();
            });
        })
        .detach();
    }

    fn move_cursor(&mut self, delta: isize, cx: &mut Context<'_, Self>) {
        let len = OPTIONS.len();
        let next = self.cursor.saturating_add_signed(delta).min(len - 1);
        if next != self.cursor {
            self.cursor = next;
            cx.notify();
        }
    }

    fn confirm_cursor(&mut self, cx: &mut Context<'_, Self>) {
        if let Some(option) = OPTIONS.get(self.cursor) {
            self.choose(option.state, cx);
        }
    }

    fn render_option(
        &self,
        index: usize,
        option: &OptionRow,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let active = self
            .subscription
            .as_ref()
            .is_some_and(|sub| sub.state == option.state);
        let cursor = self.cursor == index;
        let disabled = self.subscription.is_none();
        let fill = row_fill(cursor, disabled, &colors);
        let (title_color, description_color) = if disabled {
            (colors.text_disabled, colors.text_disabled)
        } else {
            (colors.text_primary, colors.text_secondary)
        };
        let state = option.state;
        div()
            .id(option.id)
            .debug_selector(move || option.id.to_owned())
            .flex()
            .items_start()
            .gap_3()
            .px_3()
            .py_2()
            .rounded(metrics::RADIUS_MD)
            .when_some(fill, gpui::Styled::bg)
            .when(!disabled, |row| {
                row.cursor_pointer()
                    .when(fill.is_none(), |row| {
                        row.hover(|style| style.bg(Surface::Raised.hover(&colors)))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| this.choose(state, cx)))
            })
            .child(
                div()
                    .w(metrics::ICON_SM)
                    .h(metrics::ICON_SM)
                    .mt_0p5()
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .when(active, |slot| {
                        slot.child(
                            div()
                                .debug_selector(move || format!("{}-check", option.id))
                                .child(
                                    Icon::new(IconName::Check)
                                        .size(metrics::ICON_SM)
                                        .color(colors.accent_text),
                                ),
                        )
                    }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(
                        div()
                            .type_style(typography.md_medium())
                            .text_color(title_color)
                            .child(option.title),
                    )
                    .child(
                        div()
                            .type_style(typography.sm())
                            .text_color(description_color)
                            .child(option.description),
                    ),
            )
            .into_any_element()
    }

    /// The line under the rows: the last failure with its button, "Loading…" once the read
    /// has run for a moment, or nothing. Always laid out two small lines high (a failure
    /// beside its button wraps once), so the footer stays where it is when the line fills
    /// or empties.
    fn render_status(&mut self, cx: &mut Context<'_, Self>) -> AnyElement {
        let loading = self.skeleton.visible(self.loading, cx);
        let theme = cx.theme();
        let colors = theme.colors;
        let small = theme.typography.sm();
        let line = div()
            .debug_selector(|| "watch-status".into())
            .flex()
            .items_center()
            .gap_2()
            .px_3()
            .min_h(small.line_height * 2.)
            .type_style(small);
        let Some(problem) = self.problem.clone() else {
            return line
                .when(loading, |line| {
                    line.child(
                        div()
                            .debug_selector(|| "watch-loading".into())
                            .text_color(colors.text_tertiary)
                            .child("Loading…"),
                    )
                })
                .into_any_element();
        };
        let remedy = problem.remedy.map(|remedy| match remedy {
            Remedy::Retry => Button::new("watch-retry", github_status::RETRY)
                .ghost()
                .size(ButtonSize::Sm)
                .on_click(cx.listener(|this, _, _, cx| this.load(cx))),
            Remedy::SignIn => Button::new("watch-sign-in", "Sign in")
                .ghost()
                .size(ButtonSize::Sm)
                .on_click(|_, window, cx| window.dispatch_action(Box::new(SignIn), cx)),
        });
        line.child(
            div()
                .debug_selector(|| "watch-error".into())
                .flex_1()
                .min_w_0()
                .text_color(colors.danger)
                .child(problem.text),
        )
        .children(remedy)
        .into_any_element()
    }
}

fn option_index(state: Subscription) -> Option<usize> {
    OPTIONS.iter().position(|option| option.state == state)
}

impl Focusable for WatchDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for WatchDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let title = format!("Watch {}/{}", self.repo.owner, self.repo.name);
        let web_url = format!(
            "https://{}/{}/{}",
            self.repo.host, self.repo.owner, self.repo.name
        );
        let options: Vec<AnyElement> = OPTIONS
            .iter()
            .enumerate()
            .map(|(index, option)| self.render_option(index, option, cx))
            .collect();
        let status = self.render_status(cx);

        Dialog::new("watch-repository", title)
            .on_cancel(close_dialog)
            .child(
                div()
                    .id("watch-options")
                    .key_context("Menu")
                    .track_focus(&self.focus_handle)
                    .on_action(cx.listener(|this, _: &menu_actions::SelectNext, _, cx| {
                        this.move_cursor(1, cx);
                    }))
                    .on_action(
                        cx.listener(|this, _: &menu_actions::SelectPrevious, _, cx| {
                            this.move_cursor(-1, cx);
                        }),
                    )
                    .on_action(cx.listener(|this, _: &menu_actions::Confirm, _, cx| {
                        this.confirm_cursor(cx);
                    }))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .children(options)
                    .child(status)
                    .child(
                        div()
                            .px_3()
                            .type_style(typography.sm())
                            .text_color(colors.text_tertiary)
                            .child(
                                "Custom levels (releases, issues, pull requests) are only \
                                 available on GitHub.",
                            ),
                    ),
            )
            .footer(
                Button::new("watch-open-github", "Open on GitHub")
                    .ghost()
                    .size(ButtonSize::Md)
                    .icon(IconName::ExternalLink)
                    .on_click(move |_, _, cx| github_status::open_web(&web_url, cx)),
            )
            .footer(
                Button::new("watch-close", "Close")
                    .ghost()
                    .on_click(|_, window, cx| close_dialog(window, cx)),
            )
    }
}

#[cfg(test)]
mod tests {
    use chrono::{TimeZone as _, Utc};
    use gpui::http_client::http::StatusCode;

    use super::*;

    #[test]
    fn the_cursor_row_is_the_only_filled_row_and_differs_from_hover() {
        for colors in [Colors::dark(), Colors::light()] {
            let cursor = row_fill(true, false, &colors);
            assert_eq!(cursor, Some(colors.accent_subtle_raised));
            assert_ne!(cursor, Some(colors.hover_raised), "cursor and hover differ");
            assert_eq!(
                row_fill(false, false, &colors),
                None,
                "no fill for 'chosen'"
            );
            assert_eq!(
                row_fill(true, true, &colors),
                None,
                "no cursor while loading"
            );
        }
    }

    #[test]
    fn a_failed_read_says_what_to_do_and_never_shows_the_transports_words() {
        let offline = Problem::read_failed(
            "github.com",
            &ApiError::Transport(TransportError::Connect("dns error: -2".into())),
        );
        assert_eq!(
            offline.text.as_ref(),
            "You're offline. Try again once you're back online."
        );
        assert_eq!(offline.remedy, Some(Remedy::Retry));

        let outage = Problem::read_failed(
            "github.com",
            &ApiError::Http {
                status: StatusCode::BAD_GATEWAY,
                message: None,
            },
        );
        assert!(outage.text.contains("having trouble"), "{}", outage.text);
        assert_eq!(outage.remedy, Some(Remedy::Retry));

        let limited = Problem::read_failed(
            "github.com",
            &ApiError::RateLimited {
                reset_at: Utc.with_ymd_and_hms(2026, 12, 12, 13, 0, 0).unwrap(),
            },
        );
        assert!(limited.text.contains("rate-limiting"), "{}", limited.text);

        let signed_out = Problem::read_failed("github.example", &ApiError::Unauthorized);
        assert_eq!(
            signed_out.text.as_ref(),
            "Sign in to github.example to watch this repository."
        );
        assert_eq!(signed_out.remedy, Some(Remedy::SignIn));

        let hidden = Problem::read_failed("github.com", &ApiError::NotFound);
        assert_eq!(hidden.remedy, None, "asking again changes nothing");
    }

    #[test]
    fn a_refused_change_keeps_the_queues_words_and_offers_sign_in_when_signed_out() {
        let offline = Problem::write_failed(&WriteError::Offline);
        assert_eq!(
            offline.text.as_ref(),
            "Couldn't update the watch setting. Couldn't reach GitHub. Nothing was sent."
        );
        assert_eq!(offline.remedy, None);
        let signed_out = Problem::write_failed(&WriteError::SignedOut {
            host: "github.com".to_owned(),
        });
        assert_eq!(signed_out.remedy, Some(Remedy::SignIn));
    }
}
