//! Settings → Notifications: which inbox events raise a desktop notification
//! (`[notifications]` in `settings.toml`), and how often the inbox refreshes.
//!
//! The "Background" section holds `[background]`: keep running after the window closes and
//! start at login, both off by default.
//!
//! Review requests and mentions notify by default; activity on the user's own pull requests
//! and finished workflow runs are opt-in. Notifications appear only while Lycoris is in the
//! background and never play a sound, so there is no sound setting.

use gpui::{App, IntoElement, ParentElement as _, Styled as _, div};
use lycoris_store::NotificationSettings;
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::{StyledExt as _, Toggle};

use super::pages::update;
use super::rows::{Item, Row};
use crate::AppState;

/// One event toggle: `id`, its label and hint, and the field it switches.
struct EventRow {
    id: &'static str,
    label: &'static str,
    hint: &'static str,
    keywords: &'static str,
    field: fn(&mut NotificationSettings) -> &mut bool,
}

const EVENTS: [EventRow; 4] = [
    EventRow {
        id: "notifications-review-requests",
        label: "Review requests",
        hint: "Someone asks you or one of your teams for a review",
        keywords: "review requested pull request",
        field: |settings| &mut settings.review_requests,
    },
    EventRow {
        id: "notifications-mentions",
        label: "Mentions",
        hint: "Someone mentions you or one of your teams",
        keywords: "mention @ team",
        field: |settings| &mut settings.mentions,
    },
    EventRow {
        id: "notifications-my-pull-requests",
        label: "Your pull requests",
        hint: "Approved, changes requested, commented on or merged",
        keywords: "approved merged review comment author",
        field: |settings| &mut settings.my_pull_requests,
    },
    EventRow {
        id: "notifications-workflow-runs",
        label: "Workflow runs",
        hint: "A run finishes on a branch you pushed from Lycoris in the last day",
        keywords: "ci actions checks build failed",
        field: |settings| &mut settings.workflow_runs,
    },
];

/// The Notifications page.
pub(crate) fn items(cx: &App) -> Vec<Item> {
    let current = AppState::global(cx)
        .settings
        .read(cx)
        .settings()
        .notifications
        .clone();
    let mut items = vec![
        Item::Section("Desktop notifications"),
        Row::new(
            "notifications-desktop",
            "Show desktop notifications",
            Toggle::new("notifications-desktop-toggle", current.desktop).on_change(|on, _, cx| {
                update(cx, |settings| settings.notifications.desktop = on);
            }),
        )
        .hint("Only while Lycoris is in the background, and never with a sound")
        .keywords("notify popup alert sound inbox")
        .into(),
    ];
    for event in EVENTS {
        let mut on = current.clone();
        let value = *(event.field)(&mut on);
        let field = event.field;
        items.push(
            Row::new(
                event.id,
                event.label,
                Toggle::new(event.id, value)
                    .disabled(!current.desktop)
                    .on_change(move |on, _, cx| {
                        update(cx, |settings| *field(&mut settings.notifications) = on);
                    }),
            )
            .nested()
            // A disabled control says why.
            .hint(if current.desktop {
                event.hint
            } else {
                "Turn on desktop notifications first"
            })
            .keywords(event.keywords)
            .into(),
        );
    }
    items.push(Item::Section("Inbox"));
    items.push(
        Row::new(
            "notifications-refresh",
            "Refresh",
            // Right-aligned like the toggles above it, so every value ends on the
            // control column's edge.
            div()
                .flex()
                .justify_end()
                .w(metrics::SETTINGS_CONTROL_WIDTH)
                .type_style(cx.theme().typography.md())
                .text_color(cx.theme().colors.text_secondary)
                .child("As often as GitHub allows")
                .into_any_element(),
        )
        .hint("GitHub sets the interval, usually a minute; unchanged checks are free")
        .keywords("poll interval refresh minutes")
        .into(),
    );
    items.extend(background(cx));
    items
}

/// What "Keep running after the window closes" says under its label.
pub(crate) const KEEP_RUNNING_NOTE: &str = "Inbox notifications keep arriving. While the window \
    is closed Lycoris only checks the inbox, about once a minute. Quit from the app menu or \
    with Ctrl+Q.";

/// What "Start in the background at login" says under its label.
pub(crate) const START_AT_LOGIN_NOTE: &str =
    "Adds Lycoris to your desktop's autostart list. Turning this off removes it.";

/// The "Background" section (`[background]`): keep running without a window, and
/// start that way at login. Both are off by default; the second needs the first, because a
/// Lycoris started at login without a window and without keep-running would have nothing
/// to do.
fn background(cx: &App) -> Vec<Item> {
    let current = AppState::global(cx)
        .settings
        .read(cx)
        .settings()
        .background
        .clone();
    vec![
        Item::Section("Background"),
        Row::new(
            "background-keep-running",
            "Keep running after the window closes",
            Toggle::new("background-keep-running-toggle", current.keep_running).on_change(
                |on, _, cx| update(cx, |settings| settings.background.keep_running = on),
            ),
        )
        .hint(KEEP_RUNNING_NOTE)
        .keywords("background tray close window quit notifications inbox")
        .into(),
        Row::new(
            "background-start-at-login",
            "Start in the background at login",
            Toggle::new("background-start-at-login-toggle", current.starts_at_login())
                .disabled(!current.keep_running)
                .on_change(|on, _, cx| {
                    update(cx, |settings| settings.background.start_at_login = on);
                }),
        )
        .nested()
        // A disabled control says why.
        .hint(if current.keep_running {
            START_AT_LOGIN_NOTE
        } else {
            "Turn on keep running first"
        })
        .keywords("autostart login boot startup session")
        .into(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_event_row_switches_its_own_field() {
        for (index, event) in EVENTS.iter().enumerate() {
            let mut settings = NotificationSettings::default();
            settings.desktop = true;
            settings.review_requests = false;
            settings.mentions = false;
            settings.my_pull_requests = false;
            settings.workflow_runs = false;
            *(event.field)(&mut settings) = true;
            let on = [
                settings.review_requests,
                settings.mentions,
                settings.my_pull_requests,
                settings.workflow_runs,
            ];
            let expected: Vec<bool> = (0..4).map(|other| other == index).collect();
            assert_eq!(on.to_vec(), expected, "{}", event.id);
        }
    }
}
