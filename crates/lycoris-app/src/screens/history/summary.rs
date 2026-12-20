//! The History screen's status-bar summary ("23 commits · 2 not pushed"), declared in the
//! screen's status ([`ScreenStatus`](crate::shell::ScreenStatus)) and shown while History is
//! the current screen.

use gpui::{
    Context, InteractiveElement as _, IntoElement, ParentElement as _, Render, Styled as _, Window,
    div,
};
use lycoris_theme::{ActiveTheme as _, Typography};
use lycoris_ui::StyledExt as _;

/// What the summary counts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    /// Commits loaded.
    pub(crate) commits: usize,
    /// Whether more commits follow the loaded ones.
    pub(crate) more: bool,
    /// Commits of the current branch its upstream does not have.
    pub(crate) unpushed: usize,
}

impl Counts {
    /// The summary's words: "23 commits", "500+ commits", then "2 not pushed" when any are.
    pub(crate) fn words(self) -> Vec<String> {
        let plus = if self.more { "+" } else { "" };
        let noun = if self.commits == 1 && !self.more {
            "commit"
        } else {
            "commits"
        };
        let mut words = vec![format!("{}{plus} {noun}", self.commits)];
        if self.unpushed > 0 {
            words.push(format!("{} not pushed", self.unpushed));
        }
        words
    }
}

/// The status-bar view.
#[derive(Debug, Default)]
pub(crate) struct HistorySummary {
    counts: Counts,
}

impl HistorySummary {
    /// Shows `counts`.
    pub(crate) fn set(&mut self, counts: Counts, cx: &mut Context<'_, Self>) {
        if self.counts != counts {
            self.counts = counts;
            cx.notify();
        }
    }
}

impl Render for HistorySummary {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        div()
            .debug_selector(|| "history-summary".into())
            .flex()
            .items_center()
            .gap_4()
            .type_style(theme.typography.sm())
            .font_features(Typography::tabular_features())
            .text_color(theme.colors.text_secondary)
            .children(self.counts.words())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_read_as_the_status_bar_shows_them() {
        let counts = |commits, more, unpushed| Counts {
            commits,
            more,
            unpushed,
        };
        assert_eq!(counts(23, false, 2).words(), ["23 commits", "2 not pushed"]);
        assert_eq!(counts(1, false, 0).words(), ["1 commit"]);
        assert_eq!(counts(500, true, 0).words(), ["500+ commits"]);
    }
}
