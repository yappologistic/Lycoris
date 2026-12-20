//! The status bar's screen summary while Changes is shown: "2 of 12 files staged". The
//! screen declares it in its status ([`ScreenStatus`](crate::shell::ScreenStatus)); the shell
//! shows it while Changes is the current screen.

use gpui::{
    Context, InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    Window, div,
};

/// The text of the summary for `staged` of `files` changed files, with `conflicts`
/// conflicted files besides them (the conflicts panel lists those).
pub(crate) fn text(staged: usize, files: usize, conflicts: usize) -> SharedString {
    match (files, conflicts) {
        (0, 0) => "No local changes".into(),
        (0, 1) => "1 conflicted file".into(),
        (0, conflicts) => format!("{conflicts} conflicted files").into(),
        (files, _) => staged_text(staged, files),
    }
}

fn staged_text(staged: usize, files: usize) -> SharedString {
    match files {
        1 => format!("{staged} of 1 file staged").into(),
        files => format!("{staged} of {files} files staged").into(),
    }
}

/// The summary view; the screen updates its text.
#[derive(Debug, Default)]
pub(crate) struct ScreenSummary {
    text: SharedString,
}

impl ScreenSummary {
    /// Replaces the text.
    pub(crate) fn set_text(&mut self, text: SharedString, cx: &mut Context<'_, Self>) {
        if self.text != text {
            self.text = text;
            cx.notify();
        }
    }
}

impl Render for ScreenSummary {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        div()
            .debug_selector(|| "changes-summary".into())
            .child(self.text.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_like_the_design() {
        assert_eq!(text(2, 12, 0), "2 of 12 files staged");
        assert_eq!(text(0, 1, 0), "0 of 1 file staged");
        assert_eq!(text(0, 0, 0), "No local changes");
        assert_eq!(
            text(0, 0, 2),
            "2 conflicted files",
            "not \"No local changes\""
        );
        assert_eq!(text(1, 3, 2), "1 of 3 files staged");
    }
}
