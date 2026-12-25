//! The file picker behind the palette's "Blame…" and "File history…": a dialog with one
//! field that narrows the repository's files as the user types.
//!
//! The files are the index's paths (`Repository::files`, read once in the background when
//! the dialog opens). Every keystroke ranks them off the UI thread with the palette's fuzzy
//! matcher, latest query wins, and the dialog shows the [`SHOWN`] best. Up and Down move the
//! highlight, Enter opens the highlighted file's blame or history at `HEAD`, Esc closes.

use std::sync::Arc;

use bstr::{BString, ByteSlice as _};
use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, Task, Window, div, prelude::FluentBuilder as _,
};
use lycoris_git::{Interrupt, Repository};
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::{Dialog, DialogWidth, StyledExt as _, Surface, TextInput, TextInputEvent};

use super::actions::{PickNext, PickPrevious};
use crate::fuzzy::{Pattern, Prepared};
use crate::navigation::in_main_window;
use crate::operations::active_model;
use crate::shell::{close_dialog, dialog_handler};
use crate::{Shell, blame};

/// The picker's key context.
const CONTEXT: &str = "FilePicker";

/// How many files the dialog lists: the best matches.
pub const SHOWN: usize = 12;

/// What the picked file is opened in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
    /// The blame sheet.
    Blame,
    /// The file history sheet.
    FileHistory,
}

impl Purpose {
    fn title(self) -> &'static str {
        match self {
            Purpose::Blame => "Blame a file",
            Purpose::FileHistory => "History of a file",
        }
    }
}

/// The repository's files, and the same prepared for matching.
struct Files {
    paths: Vec<BString>,
    /// Each path as text (lossy), in `paths`' order.
    texts: Vec<String>,
    prepared: Prepared,
}

/// Opens the picker for the active repository. Nothing happens without one.
pub(crate) fn open(purpose: Purpose, cx: &mut App) {
    let Some(model) = active_model(cx) else {
        return;
    };
    let Some(repository) = model.read(cx).repository().cloned() else {
        return;
    };
    in_main_window(cx, move |window, cx| {
        Shell::open_dialog(window, cx, |window, cx| {
            FilePicker::new(purpose, repository, window, cx)
        });
    });
}

/// The dialog (module docs).
pub struct FilePicker {
    purpose: Purpose,
    field: Entity<TextInput>,
    files: Option<Arc<Files>>,
    /// Indices into the files, best match first.
    matches: Vec<usize>,
    highlighted: usize,
    /// Why there is nothing to pick from, when reading the files failed.
    failed: Option<SharedString>,
    read: Option<Task<()>>,
    rank: Option<Task<()>>,
    /// Enter came while the files were being read or the latest text ranked: the pick waits
    /// for that ranking instead of taking a row of the text before it.
    confirm_waiting: bool,
    _events: Subscription,
}

impl std::fmt::Debug for FilePicker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FilePicker")
            .field("purpose", &self.purpose)
            .field("matches", &self.matches.len())
            .finish_non_exhaustive()
    }
}

impl FilePicker {
    fn new(
        purpose: Purpose,
        repository: Arc<Repository>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let field = cx.new(|cx| {
            TextInput::new(window, cx)
                .surface(Surface::Raised)
                .placeholder("Type a file name")
                .search()
        });
        field.focus_handle(cx).focus(window, cx);
        let events = cx.subscribe_in(&field, window, |this: &mut Self, _, event, window, cx| {
            if *event == TextInputEvent::Changed {
                // Typing after Enter means the text it waited on is no longer wanted.
                this.confirm_waiting = false;
                this.rank(window, cx);
            }
        });
        let reading = cx.background_spawn(async move {
            let paths = repository.files(&Interrupt::new())?;
            let texts: Vec<String> = paths
                .iter()
                .map(|path| path.to_str_lossy().into_owned())
                .collect();
            let prepared = Prepared::new(texts.iter().map(String::as_str));
            Ok::<_, lycoris_git::GitError>(Files {
                paths,
                texts,
                prepared,
            })
        });
        let read = cx.spawn_in(window, async move |this, cx| {
            let files = reading.await;
            this.update_in(cx, |this, window, cx| {
                this.read = None;
                match files {
                    Ok(files) => {
                        this.files = Some(Arc::new(files));
                        this.rank(window, cx);
                    }
                    Err(error) => {
                        this.failed = Some(format!("Couldn't list the files: {error}").into());
                        this.confirm_waiting = false;
                    }
                }
                cx.notify();
            })
            .ok();
        });
        FilePicker {
            purpose,
            field,
            files: None,
            matches: Vec::new(),
            highlighted: 0,
            failed: None,
            read: Some(read),
            rank: None,
            confirm_waiting: false,
            _events: events,
        }
    }

    /// The field the file name is typed in.
    pub fn field(&self) -> &Entity<TextInput> {
        &self.field
    }

    /// The listed files, best match first.
    pub fn listed(&self) -> Vec<BString> {
        let Some(files) = &self.files else {
            return Vec::new();
        };
        self.matches
            .iter()
            .filter_map(|&index| files.paths.get(index).cloned())
            .collect()
    }

    /// The highlighted row.
    pub fn highlighted(&self) -> usize {
        self.highlighted
    }

    /// Ranks the files against the field's text in the background; the latest query wins.
    /// An Enter that waited for this ranking picks once it is in.
    fn rank(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(files) = self.files.clone() else {
            return;
        };
        let query = self.field.read(cx).text().to_owned();
        let ranking = cx.background_spawn(async move { best_matches(&files, &query) });
        self.rank = Some(cx.spawn_in(window, async move |this, cx| {
            let matches = ranking.await;
            this.update_in(cx, |this, window, cx| {
                this.matches = matches;
                this.highlighted = 0;
                this.rank = None;
                if std::mem::take(&mut this.confirm_waiting) {
                    this.confirm(window, cx);
                }
                cx.notify();
            })
            .ok();
        }));
    }

    fn step(&mut self, forward: bool, cx: &mut Context<'_, Self>) {
        let count = self.matches.len();
        if count == 0 {
            return;
        }
        self.highlighted = if forward {
            (self.highlighted + 1) % count
        } else {
            (self.highlighted + count - 1) % count
        };
        cx.notify();
    }

    /// Opens the highlighted file; the sheet takes this dialog's place. While the files are
    /// read or ranked for the text typed last, the rows are those of the text before it: the
    /// pick waits. With nothing typed there is nothing to wait for.
    fn confirm(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.rank.is_some() || self.read.is_some() {
            self.confirm_waiting = !self.field.read(cx).text().trim().is_empty();
            return;
        }
        self.open_highlighted(window, cx);
    }

    fn open_highlighted(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let picked = self.files.as_ref().and_then(|files| {
            let index = *self.matches.get(self.highlighted)?;
            files.paths.get(index).cloned()
        });
        let Some(path) = picked else {
            return;
        };
        let opened = match self.purpose {
            Purpose::Blame => blame::open(path, None, None, cx),
            Purpose::FileHistory => super::open(path, None, cx),
        };
        if !opened {
            close_dialog(window, cx);
        }
    }

    fn pick(&mut self, row: usize, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.highlighted = row;
        self.confirm_waiting = false;
        self.open_highlighted(window, cx);
    }
}

/// The [`SHOWN`] files matching `query` best; ties keep the files' own (sorted) order.
fn best_matches(files: &Files, query: &str) -> Vec<usize> {
    let pattern = Pattern::new(query);
    if pattern.is_empty() {
        return (0..files.paths.len().min(SHOWN)).collect();
    }
    let mut scored: Vec<(u32, usize)> = files
        .texts
        .iter()
        .enumerate()
        .filter_map(|(index, text)| {
            pattern
                .score_prepared(files.prepared.get(index), text)
                .map(|score| (score, index))
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    scored.truncate(SHOWN);
    scored.into_iter().map(|(_, index)| index).collect()
}

impl Focusable for FilePicker {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.field.focus_handle(cx)
    }
}

impl Render for FilePicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let note = match (&self.failed, &self.files) {
            (Some(failed), _) => Some(failed.clone()),
            (None, None) => Some("Reading the files…".into()),
            (None, Some(_)) if self.matches.is_empty() => Some("No file matches".into()),
            (None, Some(_)) => None,
        };
        let rows = self.matches.iter().enumerate().filter_map(|(row, &index)| {
            let text = self.files.as_ref()?.texts.get(index)?.clone();
            let highlighted = row == self.highlighted;
            Some(
                div()
                    .id(("file-picker-row", row))
                    .debug_selector(move || format!("file-picker-row-{row}"))
                    .flex()
                    .items_center()
                    .h(theme.list_row_height())
                    .px(theme.row_padding())
                    .rounded(metrics::RADIUS_SM)
                    .truncate()
                    .type_style(typography.md())
                    .text_color(colors.text_primary)
                    .when(highlighted, |row| row.bg(colors.accent_subtle_raised))
                    .when(!highlighted, |row| {
                        row.hover(|row| row.bg(colors.hover_raised))
                    })
                    .on_click(cx.listener(move |this, _, window, cx| this.pick(row, window, cx)))
                    .child(text),
            )
        });
        let list = div()
            .flex()
            .flex_col()
            .children(rows)
            .children(note.map(|note| {
                div()
                    .debug_selector(|| "file-picker-note".into())
                    .py_2()
                    .type_style(typography.sm())
                    .text_color(colors.text_tertiary)
                    .child(note)
            }));
        Dialog::new("file-picker", self.purpose.title())
            .width(DialogWidth::Md)
            .on_confirm(dialog_handler(cx, Self::confirm))
            .on_cancel(close_dialog)
            .child(
                div()
                    .key_context(CONTEXT)
                    .on_action(cx.listener(|this, _: &PickNext, _, cx| this.step(true, cx)))
                    .on_action(cx.listener(|this, _: &PickPrevious, _, cx| this.step(false, cx)))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(self.field.clone())
                    .child(list),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(paths: &[&str]) -> Files {
        let texts: Vec<String> = paths.iter().map(|&path| path.to_owned()).collect();
        Files {
            paths: paths.iter().map(|&path| BString::from(path)).collect(),
            prepared: Prepared::new(texts.iter().map(String::as_str)),
            texts,
        }
    }

    #[test]
    fn an_empty_query_lists_the_first_files_in_order() {
        let names: Vec<String> = (0..40).map(|n| format!("src/file{n:02}.rs")).collect();
        let files = files(&names.iter().map(String::as_str).collect::<Vec<_>>());
        assert_eq!(best_matches(&files, ""), (0..SHOWN).collect::<Vec<_>>());
    }

    #[test]
    fn the_best_match_comes_first_and_non_matches_are_left_out() {
        let files = files(&[
            "docs/readme.md",
            "src/blame.rs",
            "src/table/lame.rs",
            "Cargo.toml",
        ]);
        let matches = best_matches(&files, "blame");
        assert_eq!(
            matches.first(),
            Some(&1),
            "the word start outranks the scattered match"
        );
        assert!(!matches.contains(&3));
    }
}
