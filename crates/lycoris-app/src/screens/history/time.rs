//! How History writes commit times: compact relative times in the list
//! ("12m", "3h", "2d", "1w", "Mar 4", "Mar 4, 2025"), short sentences in the detail
//! ("today at 14:32", "yesterday at 09:10") and an ISO-like stamp in tooltips
//! ("2026-12-03 14:32:08 +01:00").
//!
//! Every function takes the moment to compare with and the time zone to show dates in, so
//! the rules are tested without a clock; the views call [`list_time`] and [`detail_time`],
//! which pass the current time and the local zone (UTC while the clock is pinned, see
//! [`crate::clock`]).

use chrono::{DateTime, Datelike as _, Duration, FixedOffset, TimeZone, Utc};

/// Seconds in a minute, an hour, a day and a week.
const MINUTE: i64 = 60;
const HOUR: i64 = 60 * MINUTE;
const DAY: i64 = 24 * HOUR;
const WEEK: i64 = 7 * DAY;

/// Up to this many weeks a list shows "3w"; older times show their date.
const MAX_WEEKS: i64 = 4;

/// The list form of `time` (Unix seconds) seen at `now`: "now", "12m", "3h", "2d", "1w",
/// then the date in `zone`: "Mar 4" this year, "Mar 4, 2025" before. A time in the future
/// (a skewed clock) reads "now".
pub(crate) fn relative<Tz: TimeZone<Offset: std::fmt::Display>>(
    time: i64,
    now: i64,
    zone: &Tz,
) -> String {
    let age = now.saturating_sub(time).max(0);
    if age < MINUTE {
        "now".to_owned()
    } else if age < HOUR {
        format!("{}m", age / MINUTE)
    } else if age < DAY {
        format!("{}h", age / HOUR)
    } else if age < WEEK {
        format!("{}d", age / DAY)
    } else if age <= MAX_WEEKS * WEEK {
        format!("{}w", age / WEEK)
    } else {
        match (local(time, zone), local(now, zone)) {
            (Some(date), Some(today)) if date.year() == today.year() => {
                date.format("%b %-d").to_string()
            }
            (Some(date), _) => date.format("%b %-d, %Y").to_string(),
            (None, _) => String::new(),
        }
    }
}

/// The detail form of `time` seen at `now`, in `zone`: "today at 14:32", "yesterday at
/// 09:10", "Mar 4 at 14:32" this year and "Mar 4, 2025 at 14:32" before.
pub(crate) fn sentence<Tz: TimeZone<Offset: std::fmt::Display>>(
    time: i64,
    now: i64,
    zone: &Tz,
) -> String {
    let (Some(date), Some(today)) = (local(time, zone), local(now, zone)) else {
        return String::new();
    };
    let clock = date.format("%H:%M");
    let day = date.date_naive();
    if day == today.date_naive() {
        format!("today at {clock}")
    } else if Some(day) == today.date_naive().checked_sub_signed(Duration::days(1)) {
        format!("yesterday at {clock}")
    } else if day.year() == today.year() {
        format!("{} at {clock}", date.format("%b %-d"))
    } else {
        format!("{} at {clock}", date.format("%b %-d, %Y"))
    }
}

/// The tooltip form: the time in the zone it was recorded in, with that offset:
/// "2026-12-03 14:32:08 +01:00".
pub(crate) fn stamp(time: i64, offset_seconds: i32) -> String {
    let zone = FixedOffset::east_opt(offset_seconds)
        .or_else(|| FixedOffset::east_opt(0))
        .map(|zone| (zone, local(time, &zone)));
    match zone {
        Some((_, Some(date))) => date.format("%Y-%m-%d %H:%M:%S %:z").to_string(),
        _ => String::new(),
    }
}

/// The current time in Unix seconds.
pub(crate) fn now() -> i64 {
    crate::clock::now()
}

/// [`relative`] for `time` now, in the zone dates are shown in.
pub(crate) fn list_time(time: i64) -> String {
    let now = now();
    if crate::clock::pinned() {
        relative(time, now, &Utc)
    } else {
        relative(time, now, &chrono::Local)
    }
}

/// How far east of UTC, in seconds, the zone dates are shown in is at `time`: where a day
/// named in a search (`before:2024-05-01`) begins.
pub(crate) fn utc_offset_at(time: i64) -> i32 {
    if crate::clock::pinned() {
        return 0;
    }
    chrono::Local
        .timestamp_opt(time, 0)
        .single()
        .map_or(0, |moment| moment.offset().local_minus_utc())
}

/// [`sentence`] for `time` now, in the zone dates are shown in.
pub(crate) fn detail_time(time: i64) -> String {
    let now = now();
    if crate::clock::pinned() {
        sentence(time, now, &Utc)
    } else {
        sentence(time, now, &chrono::Local)
    }
}

/// `time` (Unix seconds) in `zone`, if it is a representable moment.
fn local<Tz: TimeZone>(time: i64, zone: &Tz) -> Option<DateTime<Tz>> {
    zone.timestamp_opt(time, 0).single()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2026-12-03 14:32:08 UTC, a Thursday.
    const NOW: i64 = 1_796_308_328;

    fn utc() -> FixedOffset {
        FixedOffset::east_opt(0).unwrap()
    }

    #[test]
    fn list_times_grow_from_minutes_to_dates() {
        let zone = utc();
        let check = |age: i64, want: &str| assert_eq!(relative(NOW - age, NOW, &zone), want);
        check(0, "now");
        check(59, "now");
        check(MINUTE, "1m");
        check(12 * MINUTE + 30, "12m");
        check(HOUR, "1h");
        check(23 * HOUR + 59 * MINUTE, "23h");
        check(DAY, "1d");
        check(6 * DAY, "6d");
        check(WEEK, "1w");
        check(4 * WEEK, "4w");
        // Older than four weeks: the date, with the year only when it differs.
        assert_eq!(relative(NOW - 30 * DAY, NOW, &zone), "Nov 3");
        assert_eq!(relative(NOW - 400 * DAY, NOW, &zone), "Oct 29, 2025");
        assert_eq!(relative(NOW + HOUR, NOW, &zone), "now", "a future time");
    }

    #[test]
    fn list_dates_use_the_given_zone() {
        // 2026-01-01 00:30 in UTC+2 is still 2025 in UTC.
        let new_year = 1_767_220_200;
        let plus_two = FixedOffset::east_opt(2 * 3600).unwrap();
        assert_eq!(relative(new_year, NOW, &plus_two), "Jan 1");
        assert_eq!(relative(new_year, NOW, &utc()), "Dec 31, 2025");
    }

    #[test]
    fn detail_times_name_the_day() {
        let zone = utc();
        assert_eq!(sentence(NOW, NOW, &zone), "today at 14:32");
        assert_eq!(sentence(NOW - DAY, NOW, &zone), "yesterday at 14:32");
        assert_eq!(sentence(NOW - 2 * DAY, NOW, &zone), "Dec 1 at 14:32");
        assert_eq!(
            sentence(NOW - 400 * DAY, NOW, &zone),
            "Oct 29, 2025 at 14:32"
        );
        // 00:10 today is "today" even though it is less than a day after yesterday's 23:00.
        let midnight = NOW - 14 * HOUR - 22 * MINUTE;
        assert_eq!(sentence(midnight, NOW, &zone), "today at 00:10");
        assert_eq!(
            sentence(midnight - 70 * MINUTE, NOW, &zone),
            "yesterday at 23:00"
        );
    }

    #[test]
    fn stamps_keep_the_recorded_offset() {
        assert_eq!(stamp(NOW, 3600), "2026-12-03 15:32:08 +01:00");
        assert_eq!(stamp(NOW, -5 * 3600), "2026-12-03 09:32:08 -05:00");
        assert_eq!(stamp(NOW, 0), "2026-12-03 14:32:08 +00:00");
    }
}
