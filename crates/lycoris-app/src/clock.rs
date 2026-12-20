//! The clock ages are measured from: "12m" in History, "3d" in Branches and Stashes, "today
//! at 14:32" in a commit's detail, and the compact words every list uses for them
//! (`short_age`, `clock_time`). Every relative age is drawn as an `Age`, which shows the
//! full local date and time on hover (`full_time`).
//!
//! How a time is written is the user's choice (Settings → Appearance → Dates, the
//! [`DateStyle`] global): as an age, as a date, or both. `Age` reads it while it draws and
//! `column_time` applies it to a list's own relative words, so every time in the app
//! follows the setting and a change redraws them in one frame without reading anything
//! again. Views never call `short_age` or the conversation's `format::age` themselves
//! (`cargo xtask tidy` rejects it): they build an `Age`.
//!
//! The views read [`now`] and show dates in the local time zone. Golden renders [`pin`] the
//! clock to a fixed moment and the zone to UTC, so the same scene draws the same text on any
//! day and on any machine. The pin belongs to the calling thread: GPUI draws on the thread
//! that owns the app, so pinning in one test never moves another test's clock.

use std::cell::Cell;

use chrono::{DateTime, Datelike as _, Local, TimeZone, Utc};
use gpui::{
    App, ElementId, Global, InteractiveElement as _, IntoElement, ParentElement as _, RenderOnce,
    SharedString, StatefulInteractiveElement as _, Window, div,
};
use lycoris_ui::Tooltip;

thread_local! {
    static PINNED: Cell<Option<i64>> = const { Cell::new(None) };
}

/// The current time in Unix seconds, or the pinned moment.
pub fn now() -> i64 {
    PINNED
        .with(Cell::get)
        .unwrap_or_else(|| Utc::now().timestamp())
}

/// Whether the clock is pinned; dates are then shown in UTC instead of the local zone.
pub fn pinned() -> bool {
    PINNED.with(Cell::get).is_some()
}

/// Pins this thread's clock at `seconds` (Unix time), or lets it run again with `None`.
pub fn pin(seconds: Option<i64>) {
    PINNED.with(|pinned| pinned.set(seconds));
}

/// A short age for a list column: "now", "5m", "3h", "2d", "4w", "5mo", "2y".
pub(crate) fn short_age(seconds: i64) -> String {
    let minutes = seconds.max(0) / 60;
    match minutes {
        0 => "now".to_owned(),
        1..60 => format!("{minutes}m"),
        60..1440 => format!("{}h", minutes / 60),
        1440..10_080 => format!("{}d", minutes / 1440),
        10_080..43_200 => format!("{}w", minutes / 10_080),
        43_200..525_600 => format!("{}mo", minutes / 43_200),
        _ => format!("{}y", minutes / 525_600),
    }
}

/// A time of day as status words show it: "14:02" in the local zone (UTC while the clock is
/// pinned).
pub(crate) fn clock_time(at: DateTime<Utc>) -> String {
    if pinned() {
        at.format("%H:%M").to_string()
    } else {
        at.with_timezone(&Local).format("%H:%M").to_string()
    }
}

/// A moment in full, as the tooltip of a relative age shows it: "Fri, Dec 4, 2026 at 14:32" in
/// the local zone, or in UTC with "UTC" after it while the clock is pinned.
pub(crate) fn full_time(seconds: i64) -> String {
    const FORMAT: &str = "%a, %b %-d, %Y at %H:%M";
    let Some(at) = DateTime::<Utc>::from_timestamp(seconds, 0) else {
        return String::new();
    };
    if pinned() {
        format!("{} UTC", at.format(FORMAT))
    } else {
        at.with_timezone(&Local).format(FORMAT).to_string()
    }
}

/// How a time is written wherever the app shows one: Settings → Appearance → Dates. A GPUI
/// global installed by the settings applier; without one, times are relative.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DateStyle {
    /// As an age: "3h", "3 hours ago". The exact time is in the tooltip.
    #[default]
    Relative,
    /// As a date: "Dec 1", "on Dec 1 at 14:03".
    Absolute,
    /// The date, then the age: "Dec 1 · 3d", "on Dec 1 at 14:03 (3 days ago)".
    Both,
}

impl Global for DateStyle {}

/// The date style in force.
pub(crate) fn date_style(cx: &App) -> DateStyle {
    cx.try_global::<DateStyle>().copied().unwrap_or_default()
}

/// A moment as a list column shows a date: the time of day for today ("14:03"), "Dec 1"
/// this year and "Dec 1, 2025" otherwise, in the local zone (UTC while the clock is pinned).
pub(crate) fn short_date(seconds: i64) -> String {
    if pinned() {
        short_date_in(seconds, now(), &Utc)
    } else {
        short_date_in(seconds, now(), &Local)
    }
}

/// [`short_date`] of `seconds` seen at `now` in `zone`.
fn short_date_in<Tz: TimeZone<Offset: std::fmt::Display>>(
    seconds: i64,
    now: i64,
    zone: &Tz,
) -> String {
    let (Some(at), Some(today)) = (
        zone.timestamp_opt(seconds, 0).single(),
        zone.timestamp_opt(now, 0).single(),
    ) else {
        return String::new();
    };
    if at.date_naive() == today.date_naive() {
        at.format("%H:%M").to_string()
    } else if at.year() == today.year() {
        at.format("%b %-d").to_string()
    } else {
        at.format("%b %-d, %Y").to_string()
    }
}

/// A list column's time in `style`, given the column's own relative words for it ("3h",
/// History's "Mar 4"): the words, [`short_date`], or the date and the words ("Dec 1 · 3d").
/// A relative form that already is the date is not written twice.
pub(crate) fn column_time(seconds: i64, relative: String, style: DateStyle) -> String {
    match style {
        DateStyle::Relative => relative,
        DateStyle::Absolute => short_date(seconds),
        DateStyle::Both => {
            let date = short_date(seconds);
            if date == relative || relative.is_empty() {
                date
            } else {
                format!("{date} · {relative}")
            }
        }
    }
}

/// Which words an [`Age`] writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AgeForm {
    /// A list column's compact age: "3h" ([`short_age`]).
    Short,
    /// The conversation's words: "3 hours ago", "on Mar 3".
    Sentence,
}

/// A time ("3h", "2 days ago", "on Mar 3") written in the user's [`DateStyle`], which shows
/// the full local date and time on hover. It draws only its text, in the text
/// style of where it sits; the words are made while it draws, so a change of the date style
/// shows in the next frame, and the tooltip's text is written only when the tooltip opens,
/// so a list of ages costs nothing extra per frame.
#[derive(IntoElement)]
pub(crate) struct Age {
    id: ElementId,
    form: AgeForm,
    at: i64,
    /// The moment the age is measured from, when the caller fixed one for its whole list.
    seen_at: Option<i64>,
    prefix: &'static str,
    ago: bool,
}

impl Age {
    /// The compact age of `at` (Unix seconds) for a list column: "3h", or the date when the
    /// date style asks for it. `id` must be unique among the element's siblings.
    pub(crate) fn short(id: impl Into<ElementId>, at: i64) -> Self {
        Self::with_form(id, AgeForm::Short, at)
    }

    /// The age of `at` in the conversation's words ("5 minutes ago", "on Mar 3").
    pub(crate) fn sentence(id: impl Into<ElementId>, at: DateTime<Utc>) -> Self {
        Self::with_form(id, AgeForm::Sentence, at.timestamp())
    }

    /// Measures the age from `now` (Unix seconds) instead of reading the clock: a list reads
    /// the clock once per frame and passes it to every row, so its rows agree.
    pub(crate) fn seen_at(mut self, now: i64) -> Self {
        self.seen_at = Some(now);
        self
    }

    /// Writes `prefix` before the time: "updated 3h".
    pub(crate) fn prefix(mut self, prefix: &'static str) -> Self {
        self.prefix = prefix;
        self
    }

    /// Follows a compact age with "ago" ("12m ago"; "now" stays "now"), as run lists write
    /// it. A date takes none.
    pub(crate) fn ago(mut self) -> Self {
        self.ago = true;
        self
    }

    fn with_form(id: impl Into<ElementId>, form: AgeForm, at: i64) -> Self {
        Self {
            id: id.into(),
            form,
            at,
            seen_at: None,
            prefix: "",
            ago: false,
        }
    }

    /// The words drawn in `style`.
    fn text(&self, style: DateStyle) -> SharedString {
        let time = match self.form {
            AgeForm::Short => {
                let mut age = short_age(self.seen_at.unwrap_or_else(now) - self.at);
                if self.ago && age != "now" {
                    age.push_str(" ago");
                }
                column_time(self.at, age, style)
            }
            AgeForm::Sentence => match DateTime::<Utc>::from_timestamp(self.at, 0) {
                Some(at) => crate::conversation::format::age_in(at, style),
                None => String::new(),
            },
        };
        format!("{}{time}", self.prefix).into()
    }
}

impl RenderOnce for Age {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let at = self.at;
        let text = self.text(date_style(cx));
        let drawn = text.clone();
        div()
            .id(self.id)
            // The selector carries the words as drawn, for tests of the date style.
            .debug_selector(move || format!("age {drawn}"))
            .tooltip(move |window, cx| Tooltip::builder(full_time(at), None)(window, cx))
            .child(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ages_are_compact() {
        assert_eq!(short_age(-5), "now", "a clock skew is not negative time");
        assert_eq!(short_age(59), "now");
        assert_eq!(short_age(5 * 60), "5m");
        assert_eq!(short_age(3 * 3600), "3h");
        assert_eq!(short_age(2 * 86400), "2d");
        assert_eq!(short_age(15 * 86400), "2w");
        assert_eq!(short_age(70 * 86400), "2mo");
        assert_eq!(short_age(800 * 86400), "2y");
    }

    /// 2026-12-04 12:00:00 UTC, a Friday.
    const NOON: i64 = 1_796_385_600;

    #[test]
    fn a_short_date_is_the_time_today_the_day_this_year_and_the_year_before() {
        let utc = chrono::FixedOffset::east_opt(0).unwrap();
        let date = |seconds| short_date_in(seconds, NOON, &utc);
        assert_eq!(date(NOON - 3 * 3600), "09:00");
        assert_eq!(date(NOON - 3 * 86400), "Dec 1");
        assert_eq!(date(NOON - 400 * 86400), "Oct 30, 2025");
        assert_eq!(date(i64::MAX), "", "an impossible moment shows nothing");
        // The day is the zone's: 23:30 UTC on the 3rd is already the 4th at +02:00.
        let plus_two = chrono::FixedOffset::east_opt(2 * 3600).unwrap();
        assert_eq!(
            short_date_in(NOON - 12 * 3600 - 1800, NOON, &plus_two),
            "01:30"
        );
    }

    #[test]
    fn a_column_time_follows_the_date_style() {
        pin(Some(NOON));
        let at = NOON - 3 * 86400;
        let column = |style| column_time(at, "3d".to_owned(), style);
        assert_eq!(column(DateStyle::Relative), "3d");
        assert_eq!(column(DateStyle::Absolute), "Dec 1");
        assert_eq!(column(DateStyle::Both), "Dec 1 · 3d");
        assert_eq!(
            column_time(at, "Dec 1".to_owned(), DateStyle::Both),
            "Dec 1",
            "a relative form that is the date is written once"
        );
        pin(None);
    }

    #[test]
    fn an_age_writes_its_words_in_the_date_style() {
        pin(Some(NOON));
        let at = NOON - 3 * 3600;
        let short = |style| Age::short("age", at).text(style).to_string();
        assert_eq!(short(DateStyle::Relative), "3h");
        assert_eq!(short(DateStyle::Absolute), "09:00");
        assert_eq!(short(DateStyle::Both), "09:00 · 3h");
        assert_eq!(
            Age::short("age", at)
                .seen_at(at + 120)
                .text(DateStyle::Relative),
            "2m",
            "measured from the list's moment"
        );
        let updated = Age::short("age", at - 86400).prefix("updated ");
        assert_eq!(updated.text(DateStyle::Relative), "updated 1d");
        assert_eq!(updated.text(DateStyle::Absolute), "updated Dec 3");
        let run = |at, style| Age::short("age", at).ago().text(style).to_string();
        assert_eq!(run(at, DateStyle::Relative), "3h ago");
        assert_eq!(run(NOON, DateStyle::Relative), "now", "never \"now ago\"");
        assert_eq!(run(at, DateStyle::Both), "09:00 · 3h ago");
        let said = |style| {
            Age::sentence("age", DateTime::from_timestamp(at - 2 * 86400, 0).unwrap())
                .text(style)
                .to_string()
        };
        assert_eq!(said(DateStyle::Relative), "2 days ago");
        assert_eq!(said(DateStyle::Absolute), "on Dec 2 at 09:00");
        assert_eq!(said(DateStyle::Both), "on Dec 2 at 09:00 (2 days ago)");
        pin(None);
    }

    #[test]
    fn the_full_time_names_the_day_and_says_which_zone_while_pinned() {
        pin(Some(1_764_858_720));
        assert_eq!(full_time(1_764_858_720), "Thu, Dec 4, 2025 at 14:32 UTC");
        pin(None);
        assert!(
            !full_time(1_764_858_720).ends_with("UTC"),
            "the local zone when running"
        );
        assert_eq!(
            full_time(i64::MAX),
            "",
            "an impossible moment shows nothing"
        );
    }

    #[test]
    fn a_pinned_clock_stands_still_until_released() {
        pin(Some(1_700_000_000));
        assert_eq!(now(), 1_700_000_000);
        assert!(pinned());
        pin(None);
        assert!(!pinned());
        assert!(now() > 1_700_000_000, "the real clock is later");
    }
}
