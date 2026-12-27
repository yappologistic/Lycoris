//! The create dialog's Changes tab: the commits and files the pull request would
//! contain, and the selected file's diff from the merge base to the head.

use bstr::ByteSlice as _;
use gpui::{
    AppContext as _, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
};
use lycoris_git::{CommitSummary, Oid};
use lycoris_state::RepositoryModel;
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::{LazyRow, ListHeader, ListRow, RowSelection, StatusLetter};

use super::load::Comparison;
use crate::diff_pane::{DiffFile, DiffPane, DiffSource};

/// The commits, files and diff of a comparison.
pub(crate) struct ChangesView {
    model: Entity<RepositoryModel>,
    head: Oid,
    comparison: Comparison,
    selected: Option<usize>,
    diff: Entity<DiffPane>,
}

impl std::fmt::Debug for ChangesView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChangesView")
            .field("commits", &self.comparison.commits.len())
            .field("files", &self.comparison.files.len())
            .field("selected", &self.selected)
            .finish_non_exhaustive()
    }
}

impl ChangesView {
    /// A view of `comparison` up to `head`, showing its first file.
    pub(crate) fn new(
        model: Entity<RepositoryModel>,
        head: Oid,
        comparison: Comparison,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let diff = cx.new(|cx| DiffPane::new(window, cx));
        let mut view = ChangesView {
            model,
            head,
            comparison,
            selected: None,
            diff,
        };
        if !view.comparison.files.is_empty() {
            view.select(0, cx);
        }
        view
    }

    /// The comparison shown.
    pub(crate) fn comparison(&self) -> &Comparison {
        &self.comparison
    }

    /// Shows file `index` in the diff.
    pub(crate) fn select(&mut self, index: usize, cx: &mut Context<'_, Self>) {
        let (Some(file), Some(from)) = (self.comparison.files.get(index), self.comparison.from)
        else {
            return;
        };
        let source = DiffSource::Range {
            from,
            to: self.head,
        };
        let file = DiffFile::new(source, file.path.as_bytes().as_bstr());
        let model = self.model.clone();
        self.diff.update(cx, |pane, cx| pane.show(&model, file, cx));
        self.selected = Some(index);
        cx.notify();
    }

    /// The row of file `index`.
    fn file_row(&self, index: usize, cx: &mut Context<'_, Self>) -> Option<ListRow> {
        let file = self.comparison.files.get(index)?;
        let (directory, name) = match file.path.rsplit_once('/') {
            Some((directory, name)) => (directory.to_owned(), name.to_owned()),
            None => (String::new(), file.path.clone()),
        };
        let row = ListRow::new(SharedString::from(format!("pr-file-{index}")))
            .debug_selector(|| format!("pr-file-{index}"))
            .label(name)
            .secondary(directory)
            .trailing(StatusLetter::new(file.change))
            .selection(if self.selected == Some(index) {
                RowSelection::Focused
            } else {
                RowSelection::None
            })
            .on_click(cx.listener(move |this, _, _, cx| this.select(index, cx)));
        Some(row)
    }
}

/// The row of one of the commits.
fn commit_row(commit: &CommitSummary) -> ListRow {
    ListRow::new(SharedString::from(format!("pr-commit-{}", commit.oid)))
        .label(commit.summary.to_str_lossy().into_owned())
}

impl Render for ChangesView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let colors = cx.theme().colors;
        let row_height = cx.theme().list_row_height();
        let commit_count = self.comparison.commits.len();
        let file_count = self.comparison.files.len();
        let view = cx.entity();
        let commits = (0..commit_count).map(move |index| {
            let view = view.clone();
            LazyRow::new(row_height, move |_, cx| {
                view.read(cx).comparison.commits.get(index).map(commit_row)
            })
        });
        let view = cx.entity();
        let files = (0..file_count).map(move |index| {
            let view = view.clone();
            LazyRow::new(row_height, move |_, cx| {
                view.update(cx, |this, cx| this.file_row(index, cx))
            })
        });
        div()
            .flex()
            .size_full()
            .border_1()
            .border_color(colors.border_subtle)
            .rounded(metrics::RADIUS_MD)
            .overflow_hidden()
            .child(
                div()
                    .id("pr-changes-list")
                    .flex()
                    .flex_col()
                    .flex_none()
                    .w(metrics::CREATE_PULL_LIST_WIDTH)
                    .h_full()
                    .overflow_y_scroll()
                    .border_r_1()
                    .border_color(colors.border_subtle)
                    .child(ListHeader::new(count(commit_count, "commit")).compact())
                    .children(commits)
                    .child(ListHeader::new(count(file_count, "file")).compact())
                    .children(files),
            )
            .child(div().flex_1().min_w_0().h_full().child(self.diff.clone()))
    }
}

/// "1 commit", "3 files".
fn count(count: usize, noun: &str) -> String {
    if count == 1 {
        format!("1 {noun}")
    } else {
        format!("{count} {noun}s")
    }
}
