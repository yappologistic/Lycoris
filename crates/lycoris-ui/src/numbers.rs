//! How counts are written: tab counts, sidebar badges and diffstats.
//!
//! By default a count is its plain digits (`12480`), as git and GitHub give it. With the
//! [`DigitGrouping`] global on (the app's "Thousands separator" setting), [`count`] groups
//! the digits in threes with a comma (`12,480`), which is easier to read at a glance. The
//! components that draw counts ([`Tabs`](crate::Tabs), [`NavRow`](crate::NavRow),
//! [`DiffStat`](crate::DiffStat), the diff header) call [`count`] while they draw, so a
//! change of the setting shows in the next frame and nothing is read again.
//!
//! Identifiers are never counts: issue and pull request numbers, line numbers, years and
//! commit hashes are written as they are.

use gpui::{App, Global};

/// Whether counts group their digits in threes. A GPUI global the app installs from its
/// settings; without one, counts are plain.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DigitGrouping(pub bool);

impl Global for DigitGrouping {}

/// `n` as a count in the user's number format: `12480`, or `12,480` with digit grouping on.
pub fn count(n: u64, cx: &App) -> String {
    if cx.try_global::<DigitGrouping>().is_some_and(|on| on.0) {
        grouped(n)
    } else {
        n.to_string()
    }
}

/// `n` with a comma between every three digits, from the right: `1,234,567`.
pub fn grouped(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digits_group_in_threes_from_the_right() {
        assert_eq!(grouped(0), "0");
        assert_eq!(grouped(999), "999");
        assert_eq!(grouped(1_000), "1,000");
        assert_eq!(grouped(12_480), "12,480");
        assert_eq!(grouped(123_456), "123,456");
        assert_eq!(grouped(1_234_567), "1,234,567");
        assert_eq!(grouped(u64::MAX), "18,446,744,073,709,551,615");
    }

    #[gpui::test]
    fn a_count_is_plain_until_grouping_is_on(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            assert_eq!(count(12_480, cx), "12480", "no global: plain");
            cx.set_global(DigitGrouping(false));
            assert_eq!(count(12_480, cx), "12480");
            cx.set_global(DigitGrouping(true));
            assert_eq!(count(12_480, cx), "12,480");
            assert_eq!(count(999, cx), "999");
        });
    }
}
