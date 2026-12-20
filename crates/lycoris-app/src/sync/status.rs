//! The sync items of the status bar: when the active repository was last fetched
//! ("Fetched 4 minutes ago"), the offline state (`wifi-off` + "Offline", or a quiet
//! "Retrying…" while GitHub fails on its side) and GitHub's rate limit (`clock` + "GitHub
//! limit · resets 14:02", architecture "Specific states").

use std::time::Duration;

use chrono::{DateTime, Utc};
use gpui::{
    App, AsyncApp, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, StatefulInteractiveElement as _, Styled as _, Subscription, Task, WeakEntity, Window,
    div, prelude::FluentBuilder as _,
};
use lycoris_assets::IconName;
use lycoris_state::{Connectivity, SessionEvent};
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::{Icon, Tooltip};

use super::controller::SyncController;
use crate::AppState;

/// How often the relative time is written again.
const TICK: Duration = Duration::from_secs(30);

/// "Fetched 4 minutes ago", for the active repository.
///
/// The words change at most once a minute, so the half-minute tick redraws only when they
/// changed: an idle window draws no frame for an unchanged status bar.
pub(crate) struct LastFetch {
    controller: Entity<SyncController>,
    /// The label as last drawn (`None`: never fetched, nothing shown).
    shown: Option<String>,
    _tick: Task<()>,
    _subscription: Subscription,
}

impl LastFetch {
    /// Creates the item; it re-renders as the controller changes, and when the half-minute
    /// tick finds the words changed.
    pub(crate) fn new(controller: Entity<SyncController>, cx: &mut Context<'_, Self>) -> Self {
        let subscription = cx.observe(&controller, |_, _, cx| cx.notify());
        let tick = cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            loop {
                cx.background_executor().timer(TICK).await;
                let ticked = this.update(cx, |item, cx| {
                    if item.label(cx) != item.shown {
                        cx.notify();
                    }
                });
                if ticked.is_err() {
                    break;
                }
            }
        });
        LastFetch {
            controller,
            shown: None,
            _tick: tick,
            _subscription: subscription,
        }
    }

    /// "Fetched 4 minutes ago" for the last fetch and its age, or `None` before any fetch.
    fn label(&self, cx: &App) -> Option<String> {
        let last = self.controller.read(cx).last_fetch(cx)?;
        let age = cx
            .background_executor()
            .now()
            .saturating_duration_since(last);
        Some(format!("Fetched {}", ago(age)))
    }
}

/// What the status bar says while the desktop's power saver holds background fetching.
pub(crate) const AUTO_FETCH_PAUSED: &str = "Auto-fetch paused (power saver)";

impl Render for LastFetch {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let paused = self.controller.read(cx).auto_fetch_pause(cx)
            == Some(super::controller::AutoFetchPause::PowerSaver);
        div()
            .flex()
            .items_center()
            .gap_3()
            .child(self.render_fetched(window, cx))
            .when(paused, |items| {
                items.child(
                    div()
                        .id("auto-fetch-paused")
                        .debug_selector(|| "auto-fetch-paused".into())
                        .child(AUTO_FETCH_PAUSED)
                        .tooltip(Tooltip::builder(
                            "Fetching by hand still works. Change this in Settings → General.",
                            None,
                        )),
                )
            })
    }
}

impl LastFetch {
    /// "Fetched 4 minutes ago" with its tooltip, or nothing before any fetch.
    fn render_fetched(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> gpui::Div {
        self.shown = self.label(cx);
        let controller = self.controller.read(cx);
        let (Some(text), Some(last)) = (self.shown.clone(), controller.last_fetch(cx)) else {
            return div();
        };
        let failure = controller.failure(cx);
        let age = cx
            .background_executor()
            .now()
            .saturating_duration_since(last);
        let selector = format!("last-fetch {text}");
        let item = div().debug_selector(move || selector).child(text);
        if let Some(reason) = failure {
            div().child(item.id("last-fetch").tooltip(Tooltip::builder(
                format!("The last fetch failed: {reason}"),
                None,
            )))
        } else {
            // The full time of the fetch on hover, as for every relative age.
            let at = crate::clock::now() - i64::try_from(age.as_secs()).unwrap_or(i64::MAX).max(0);
            div().child(item.id("last-fetch").tooltip(move |window, cx| {
                Tooltip::builder(crate::clock::full_time(at), None)(window, cx)
            }))
        }
    }
}

/// What the status bar says while GitHub fails on its side and the screens retry.
const RETRYING: &str = "Retrying…";

/// `wifi-off` + "Offline" while GitHub cannot be reached; "Retrying…" (no icon, no spinner)
/// from GitHub's first failure on its side (a 5xx) until a request works, while the screens
/// keep what they show and retry quietly before any banner; nothing otherwise.
pub(crate) struct Offline {
    unreachable: bool,
    retrying: bool,
    _subscriptions: [Subscription; 2],
}

impl Offline {
    /// Creates the item, following the session's connectivity.
    pub(crate) fn new(cx: &mut Context<'_, Self>) -> Self {
        let session = AppState::global(cx).session.clone();
        let unreachable = matches!(
            session.read(cx).connectivity(),
            Connectivity::Offline { .. }
        );
        let retrying = session.read(cx).github_failing();
        let connectivity = cx.subscribe(&session, |this, _, event, cx| {
            if let SessionEvent::ConnectivityChanged(connectivity) = event {
                this.unreachable = matches!(connectivity, Connectivity::Offline { .. });
                cx.notify();
            }
        });
        let failing = cx.observe(&session, |this, session, cx| {
            let retrying = session.read(cx).github_failing();
            if this.retrying != retrying {
                this.retrying = retrying;
                cx.notify();
            }
        });
        Offline {
            unreachable,
            retrying,
            _subscriptions: [connectivity, failing],
        }
    }
}

impl Render for Offline {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        if !self.unreachable {
            return div().when(self.retrying, |item| {
                item.debug_selector(|| "github-retrying".into())
                    .child(RETRYING)
            });
        }
        let colors = cx.theme().colors;
        div()
            .debug_selector(|| "offline".into())
            .flex()
            .items_center()
            .gap_1()
            .child(
                Icon::new(IconName::WifiOff)
                    .size(metrics::ICON_SM)
                    .color(colors.icon_default),
            )
            .child("Offline")
    }
}

/// `clock` + "GitHub limit · resets 14:02" while GitHub refuses requests for its rate limit
/// ([`Session::rate_limited_until`](lycoris_state::Session::rate_limited_until)) and the reset
/// time is still ahead; nothing otherwise. A request that succeeds clears it; the reset time
/// passing hides it too.
pub(crate) struct RateLimit {
    /// When the limit resets, while it is ahead.
    until: Option<DateTime<Utc>>,
    /// Hides the item when the reset time passes (latest wins).
    expiry: Option<Task<()>>,
    _subscription: Subscription,
}

impl RateLimit {
    /// Creates the item, following the session.
    pub(crate) fn new(cx: &mut Context<'_, Self>) -> Self {
        let session = AppState::global(cx).session.clone();
        let subscription = cx.observe(&session, |this, session, cx| {
            let until = session.read(cx).rate_limited_until();
            this.follow(until, cx);
        });
        let mut item = RateLimit {
            until: None,
            expiry: None,
            _subscription: subscription,
        };
        let until = session.read(cx).rate_limited_until();
        item.follow(until, cx);
        item
    }

    /// Shows `until` while it is ahead of the clock and arms the timer that hides it.
    fn follow(&mut self, until: Option<DateTime<Utc>>, cx: &mut Context<'_, Self>) {
        let now = crate::clock::now();
        let ahead = until.filter(|until| until.timestamp() > now);
        if ahead == self.until {
            return;
        }
        self.until = ahead;
        self.expiry = ahead.map(|until| {
            let wait = Duration::from_secs(u64::try_from(until.timestamp() - now).unwrap_or(0));
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                cx.background_executor().timer(wait).await;
                let _ = this.update(cx, |this, cx| {
                    this.until = None;
                    this.expiry = None;
                    cx.notify();
                });
            })
        });
        cx.notify();
    }
}

impl Render for RateLimit {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let Some(until) = self.until else {
            return div();
        };
        let colors = cx.theme().colors;
        div()
            .debug_selector(|| "rate-limit".into())
            .flex()
            .items_center()
            .gap_1()
            .child(
                Icon::new(IconName::Clock)
                    .size(metrics::ICON_SM)
                    .color(colors.icon_default),
            )
            .child(rate_limit_text(until))
    }
}

/// "GitHub limit · resets 14:02", the reset in the local time of day.
pub(crate) fn rate_limit_text(until: DateTime<Utc>) -> String {
    format!("GitHub limit · resets {}", crate::clock::clock_time(until))
}

/// A short relative age: "just now", "1 minute ago", "3 hours ago", "2 days ago".
pub(crate) fn ago(age: Duration) -> String {
    let minutes = age.as_secs() / 60;
    let (count, unit) = match minutes {
        0 => return "just now".to_owned(),
        1..60 => (minutes, "minute"),
        60..1440 => (minutes / 60, "hour"),
        _ => (minutes / 1440, "day"),
    };
    if count == 1 {
        format!("1 {unit} ago")
    } else {
        format!("{count} {unit}s ago")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rate_limit_note_names_the_reset_time() {
        crate::clock::pin(Some(1_796_308_328));
        let reset = DateTime::from_timestamp(1_796_308_328 + 120, 0).unwrap_or_default();
        let text = rate_limit_text(reset);
        crate::clock::pin(None);
        assert_eq!(
            text,
            format!("GitHub limit · resets {}", reset.format("%H:%M"))
        );
        assert_eq!(text, "GitHub limit · resets 14:34");
    }

    #[test]
    fn ages_read_naturally() {
        let minutes = |m: u64| Duration::from_secs(m * 60);
        assert_eq!(ago(Duration::from_secs(59)), "just now");
        assert_eq!(ago(minutes(1)), "1 minute ago");
        assert_eq!(ago(minutes(4)), "4 minutes ago");
        assert_eq!(ago(minutes(60)), "1 hour ago");
        assert_eq!(ago(minutes(150)), "2 hours ago");
        assert_eq!(ago(minutes(1440 * 3)), "3 days ago");
    }
}
