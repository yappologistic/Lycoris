//! File paths and the diff header ("path (dir tertiary, file
//! `type.md.medium`)").

use bstr::ByteSlice as _;
use gpui::{
    AnyElement, App, InteractiveElement as _, IntoElement, ParentElement, RenderOnce, SharedString,
    Styled as _, Window, div, prelude::FluentBuilder as _,
};
use lycoris_diff::FileDiff;
use lycoris_theme::{ActiveTheme as _, Typography, metrics};

use crate::{StyledExt as _, diff_view::has_line_counts, numbers::count};

/// A path shown as its directory in `text.tertiary` followed by the file name. When space
/// runs out the directory shrinks first, losing characters from its middle so both its root
/// and the folder next to the file stay readable; the file name is cut (at its middle) only
/// when nothing of the directory is left.
#[derive(Clone, Debug, IntoElement)]
pub struct PathLabel {
    path: SharedString,
    medium: bool,
}

impl PathLabel {
    /// A label for `path` (with `/` separators).
    pub fn new(path: impl Into<SharedString>) -> Self {
        Self {
            path: path.into(),
            medium: false,
        }
    }

    /// Sets the file name in the medium weight, as a header does.
    #[must_use]
    pub fn medium(mut self) -> Self {
        self.medium = true;
        self
    }

    /// The directory part including its trailing `/` (empty for a top-level file) and the
    /// file name.
    pub fn split(path: &str) -> (&str, &str) {
        match path.rfind('/') {
            Some(slash) => (
                path.get(..=slash).unwrap_or_default(),
                path.get(slash + 1..).unwrap_or_default(),
            ),
            None => ("", path),
        }
    }
}

impl RenderOnce for PathLabel {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let style = if self.medium {
            theme.typography.md_medium()
        } else {
            theme.typography.md()
        };
        let (dir, name) = Self::split(&self.path);
        div()
            .flex()
            .min_w_0()
            .overflow_hidden()
            .whitespace_nowrap()
            .type_style(theme.typography.md())
            .child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis_middle()
                    .text_color(colors.text_tertiary)
                    .child(SharedString::from(dir.to_owned())),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .max_w_full()
                    .overflow_hidden()
                    .text_ellipsis_middle()
                    .type_style(style)
                    .text_color(colors.text_primary)
                    .child(SharedString::from(name.to_owned())),
            )
    }
}

/// The 44 px header above a diff: the path, the `+N −N` counts, and whatever controls the
/// screen puts at the right (layout toggle, open in editor, more menu).
#[derive(IntoElement)]
pub struct DiffHeader {
    path: SharedString,
    /// `(added, removed)`, or `None` when the counts would say nothing.
    counts: Option<(usize, usize)>,
    trailing: Vec<AnyElement>,
}

impl DiffHeader {
    /// A header for `path` with `added` and `removed` line counts.
    pub fn new(path: impl Into<SharedString>, added: usize, removed: usize) -> Self {
        Self {
            path: path.into(),
            counts: Some((added, removed)),
            trailing: Vec::new(),
        }
    }

    /// The header for `file`: its path, and its line counts unless the diff view shows a
    /// summary in place of the lines (binary, LFS pointer, submodule, no content change),
    /// where `+0 −0` or the pointer's line counts would mislead.
    ///
    /// Counting walks every line of the diff; in a render, prefer
    /// [`DiffView::header`](crate::DiffView::header), which counts once per file.
    pub fn for_file(file: &FileDiff) -> Self {
        let path = file.path().map_or_else(SharedString::default, |path| {
            SharedString::from(path.to_str_lossy().into_owned())
        });
        let stats = file.stats();
        Self::with_counts(
            path,
            has_line_counts(file).then_some((stats.added, stats.removed)),
        )
    }

    /// A header for `path` with optional `(added, removed)` counts.
    pub(crate) fn with_counts(path: SharedString, counts: Option<(usize, usize)>) -> Self {
        Self {
            path,
            counts,
            trailing: Vec::new(),
        }
    }

    /// The file name alone, without its directory or the counts, for a header too narrow
    /// for more: there, a directory squeezed to a few pixels draws a stray fragment of its
    /// ellipsis and the counts take the room the name needs.
    #[must_use]
    pub fn narrow(mut self) -> Self {
        self.path = PathLabel::split(&self.path).1.to_owned().into();
        self.counts = None;
        self
    }

    /// The path and counts, for a view that caches them.
    pub(crate) fn parts(&self) -> (SharedString, Option<(usize, usize)>) {
        (self.path.clone(), self.counts)
    }
}

impl std::fmt::Debug for DiffHeader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DiffHeader")
            .field("path", &self.path)
            .field("counts", &self.counts)
            .finish_non_exhaustive()
    }
}

impl ParentElement for DiffHeader {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.trailing.extend(elements);
    }
}

impl RenderOnce for DiffHeader {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let counts = self.counts.map(|(added, removed)| {
            div()
                .debug_selector(|| "diff-header-counts".into())
                .flex()
                .flex_none()
                .gap_2()
                .type_style(theme.typography.md())
                .font_features(Typography::tabular_features())
                .when_some(added_text(added, cx), |counts, text| {
                    let drawn = text.clone();
                    counts.child(
                        div()
                            .debug_selector(move || format!("diff-header-added {drawn}"))
                            .text_color(colors.success)
                            .child(text),
                    )
                })
                .when_some(removed_text(removed, cx), |counts, text| {
                    counts.child(div().text_color(colors.danger).child(text))
                })
        });
        div()
            .flex()
            .items_center()
            .gap_3()
            .w_full()
            .h(cx.theme().panel_header_height())
            .px(metrics::DIFF_HUNK_INSET)
            .border_b(metrics::HAIRLINE)
            .border_color(colors.border_subtle)
            .font_family(theme.typography.ui_family.clone())
            .child(PathLabel::new(self.path).medium())
            .when_some(counts, ParentElement::child)
            .child(div().flex_1())
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_1()
                    .children(self.trailing),
            )
    }
}

/// The added-lines count as diff headers show it ("+38"; "+1204" or "+1,204" as the user's
/// number format has it), or `None` when nothing was added: a side with nothing to count is
/// left out ("+12", not "+12 −0").
pub fn added_text(added: usize, cx: &App) -> Option<SharedString> {
    (added > 0).then(|| format!("+{}", count(added as u64, cx)).into())
}

/// The removed-lines count as diff headers show it, with a real minus sign ("−38"), or
/// `None` when nothing was removed.
pub fn removed_text(removed: usize, cx: &App) -> Option<SharedString> {
    (removed > 0).then(|| format!("\u{2212}{}", count(removed as u64, cx)).into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn counts_leave_out_an_empty_side(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            assert_eq!(added_text(12, cx).as_deref(), Some("+12"));
            assert_eq!(added_text(1204, cx).as_deref(), Some("+1204"));
            assert_eq!(added_text(0, cx), None);
            assert_eq!(removed_text(38, cx).as_deref(), Some("\u{2212}38"));
            assert_eq!(removed_text(0, cx), None);
            cx.set_global(crate::DigitGrouping(true));
            assert_eq!(added_text(1204, cx).as_deref(), Some("+1,204"));
            assert_eq!(removed_text(24_000, cx).as_deref(), Some("\u{2212}24,000"));
        });
    }

    #[test]
    fn paths_split_into_directory_and_name() {
        assert_eq!(
            PathLabel::split("crates/sync/src/fetch.rs"),
            ("crates/sync/src/", "fetch.rs")
        );
        assert_eq!(PathLabel::split("Cargo.lock"), ("", "Cargo.lock"));
        assert_eq!(PathLabel::split("dir/"), ("dir/", ""));
    }
}
