//! How the app writes counts: tab counts, badges and diffstats.
//!
//! The rule and the setting's global live in `lycoris_ui::numbers`, because the components
//! that draw most counts (tabs, the sidebar's rows, diffstats, diff headers) are there and
//! format them while they draw. This module is the app's door to the same rule for the
//! counts it writes itself ("1,204 changed files"): `count_of`. The settings applier
//! installs [`DigitGrouping`] from `appearance.thousands_separator` (off by default: plain
//! digits) and redraws the windows when it changes, so the setting applies in one frame and
//! reads nothing again.

use gpui::App;
pub use lycoris_ui::DigitGrouping;

/// `n` (a list's length) as a count in the user's number format: `12480`, or `12,480` with
/// the thousands separator on.
pub(crate) fn count_of(n: usize, cx: &App) -> String {
    lycoris_ui::count(u64::try_from(n).unwrap_or(u64::MAX), cx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn counts_follow_the_grouping_global(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            assert_eq!(count_of(56_021, cx), "56021");
            cx.set_global(DigitGrouping(true));
            assert_eq!(count_of(56_021, cx), "56,021");
            assert_eq!(count_of(999, cx), "999");
        });
    }
}
