//! How the conversation writes times: "just now", "5 minutes ago", "3 days ago", then the
//! date ("on Mar 3", with the year when it is not this one). Measured from the app clock,
//! so golden renders draw the same words on any day.
//!
//! With the dates setting on absolute or both ([`DateStyle`]), [`age_in`] writes the date
//! and time instead of, or before, the age. Views reach these words through `clock::Age`.

use chrono::{DateTime, Datelike as _, Local, TimeZone, Utc};

use crate::clock::{self, DateStyle};

/// `at` as the timeline writes it in `style`: its age ("3 days ago", [`age`]), its date and
/// time ("on Dec 1 at 14:03", with the year when it is not this one), or the date followed
/// by the age in brackets. An age that already is a date ("on Mar 3") is not written twice.
pub(crate) fn age_in(at: DateTime<Utc>, style: DateStyle) -> String {
    match style {
        DateStyle::Relative => age(at),
        DateStyle::Absolute => date(at),
        DateStyle::Both => {
            let relative = age(at);
            if relative.starts_with("on ") {
                date(at)
            } else {
                format!("{} ({relative})", date(at))
            }
        }
    }
}

/// `at` as a date and time in a sentence: "on Dec 1 at 14:03", "on Mar 3, 2025 at 09:00",
/// in the local zone (UTC while the clock is pinned).
fn date(at: DateTime<Utc>) -> String {
    let now = DateTime::from_timestamp(clock::now(), 0).unwrap_or(at);
    if clock::pinned() {
        date_in(&at, &now)
    } else {
        date_in(&at.with_timezone(&Local), &now.with_timezone(&Local))
    }
}

/// [`date`] of `at` seen at `now`, both in the zone to show.
fn date_in<Tz: TimeZone<Offset: std::fmt::Display>>(
    at: &DateTime<Tz>,
    now: &DateTime<Tz>,
) -> String {
    if at.year() == now.year() {
        at.format("on %b %-d at %H:%M").to_string()
    } else {
        at.format("on %b %-d, %Y at %H:%M").to_string()
    }
}

/// `at` as the timeline writes it when times are relative.
pub(crate) fn age(at: DateTime<Utc>) -> String {
    let now = DateTime::from_timestamp(clock::now(), 0).unwrap_or(at);
    let minutes = (now - at).num_minutes().max(0);
    let (count, unit) = match minutes {
        0 => return "just now".to_owned(),
        1..60 => (minutes, "minute"),
        60..1440 => (minutes / 60, "hour"),
        1440..43_200 => (minutes / 1440, "day"),
        _ if at.year() == now.year() => return at.format("on %b %-d").to_string(),
        _ => return at.format("on %b %-d, %Y").to_string(),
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
    fn ages_read_naturally_and_old_ones_show_the_date() {
        let now = Utc.with_ymd_and_hms(2026, 12, 4, 12, 0, 0).unwrap();
        clock::pin(Some(now.timestamp()));
        let ago = |minutes: i64| age(now - chrono::Duration::minutes(minutes));
        assert_eq!(ago(0), "just now");
        assert_eq!(ago(-5), "just now", "a clock slightly behind GitHub's");
        assert_eq!(ago(1), "1 minute ago");
        assert_eq!(ago(59), "59 minutes ago");
        assert_eq!(ago(60 * 5), "5 hours ago");
        assert_eq!(ago(1440 * 3), "3 days ago");
        assert_eq!(ago(1440 * 40), "on Oct 25");
        assert_eq!(
            age(Utc.with_ymd_and_hms(2025, 3, 3, 0, 0, 0).unwrap()),
            "on Mar 3, 2025"
        );
        clock::pin(None);
    }

    #[test]
    fn the_date_style_picks_the_age_the_date_or_both() {
        let now = Utc.with_ymd_and_hms(2026, 12, 4, 12, 0, 0).unwrap();
        clock::pin(Some(now.timestamp()));
        let at = now - chrono::Duration::minutes(1440 * 3 + 125);
        assert_eq!(age_in(at, DateStyle::Relative), "3 days ago");
        assert_eq!(age_in(at, DateStyle::Absolute), "on Dec 1 at 09:55");
        assert_eq!(
            age_in(at, DateStyle::Both),
            "on Dec 1 at 09:55 (3 days ago)"
        );
        let old = Utc.with_ymd_and_hms(2025, 3, 3, 7, 5, 0).unwrap();
        assert_eq!(age_in(old, DateStyle::Relative), "on Mar 3, 2025");
        assert_eq!(age_in(old, DateStyle::Absolute), "on Mar 3, 2025 at 07:05");
        assert_eq!(
            age_in(old, DateStyle::Both),
            "on Mar 3, 2025 at 07:05",
            "an age that is a date is not repeated"
        );
        clock::pin(None);
    }
}
