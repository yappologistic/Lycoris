//! The wall clock GitHub listings are stamped with ([`now`]), which a test can pin
//! ([`pin`]) to tell "when the listing was read" from "when a held write was sent". The
//! executor's clock moves with `advance_clock`; the wall clock does not, so without a pin the
//! two moments are the same instant to a test.
//!
//! The pin is per thread: GPUI tests run the app on the test's thread.

use std::cell::Cell;

use chrono::{DateTime, Utc};

thread_local! {
    static PINNED: Cell<Option<DateTime<Utc>>> = const { Cell::new(None) };
}

/// The current time, or the pinned moment.
pub fn now() -> DateTime<Utc> {
    PINNED.with(Cell::get).unwrap_or_else(Utc::now)
}

/// Pins this thread's wall clock at `at`, or lets it run again with `None`.
pub fn pin(at: Option<DateTime<Utc>>) {
    PINNED.with(|pinned| pinned.set(at));
}
