//! "Restore from commit…": pick one of the commits that changed a file, and the file goes
//! back to how that commit left it ([`super::restore_file`], one undoable Job).
//!
//! The commits are the file's history at `HEAD` under its current name
//! (`Repository::file_log`, without following renames: a commit from before a rename has no
//! file at this path to restore), read once in the background when the dialog opens. The
//! field narrows them by subject or short id with the palette's fuzzy matcher; the dialog
//! lists the [`SHOWN`] best (the newest while the field is empty). Up and Down move the
//! highlight, Enter restores, Esc closes.

use std::sync::Arc;

use bstr::{BString, ByteSlice as _};
use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _,
    Subscription, Task, Window, div, prelude::FluentBuilder as _,
};
use lycoris_git::{Interrupt, Oid};
use lycoris_state::RepositoryModel;
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::{Dialog, DialogWidth, StyledExt as _, Surface, TextInput, TextInputEvent};

use crate::Shell;
use crate::file_history::actions::{PickNext, PickPrevious};
use crate::fuzzy::{Pattern, Prepared};
use crate::navigation::in_main_window;
use crate::shell::{close_dialog, dialog_handler};

/// The key context: the file picker's, so its Up and Down bindings move the highlight.
const CONTEXT: &str = "FilePicker";

/// How many commits the dialog lists.
pub(crate) const SHOWN: usize = 12;

/// One commit that changed the file.
struct Version {
    oid: Oid,
    /// `subject · a1b2c3d`, what the row shows and the field matches.
    text: String,
}

/// The file's commits, newest first, and the same prepared for matching.
struct Versions {
    list: Vec<Version>,
    prepared: Prepared,
}

/// Opens the picker for `path` in `model`'s repository.
pub(crate) fn open(model: Entity<RepositoryModel>, path: BString, cx: &mut App) {
    let Some((repository, head)) = crate::file_history::resolve(&model, None, cx) else {
        return;
    };
    in_main_window(cx, move |window, cx| {
        Shell::open_dialog(window, cx, |window, cx| {
            let reading = cx.background_spawn({
                let path = path.clone();
                async move {
                    let mut list = Vec::new();
                    repository.file_log(
                        path.as_bstr(),
                        head,
                        false,
                        |commit| {
                            let text = format!(
                                "{} · {}",
                                commit.summary.to_str_lossy(),
                                commit.oid.short(7)
                            );
                            list.push(Version {
                                oid: commit.oid,
                                text,
                            });
                        },
                        &Interrupt::new(),
                    )?;
                    let prepared = Prepared::new(list.iter().map(|version| version.text.as_str()));
                    Ok::<_, lycoris_git::GitError>(Versions { list, prepared })
                }
            });
            RestorePicker::new(model, path, reading, window, cx)
        });
    });
}

/// The dialog (module docs).
pub(crate) struct RestorePicker {
    model: Entity<RepositoryModel>,
    path: BString,
    field: Entity<TextInput>,
    versions: Option<Arc<Versions>>,
    /// Indices into the versions, best match first.
    matches: Vec<usize>,
    highlighted: usize,
    failed: Option<String>,
    read: Option<Task<()>>,
    rank: Option<Task<()>>,
    _events: Subscription,
}

impl std::fmt::Debug for RestorePicker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RestorePicker")
            .field("path", &self.path)
            .field("matches", &self.matches.len())
            .finish_non_exhaustive()
    }
}

impl RestorePicker {
    fn new(
        model: Entity<RepositoryModel>,
        path: BString,
        reading: Task<Result<Versions, lycoris_git::GitError>>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let field = cx.new(|cx| {
            TextInput::new(window, cx)
                .surface(Surface::Raised)
                .placeholder("Type a commit message or id")
                .search()
        });
        field.focus_handle(cx).focus(window, cx);
        let events = cx.subscribe(&field, |this: &mut Self, _, event, cx| {
            if *event == TextInputEvent::Changed {
                this.rank(cx);
            }
        });
        let read = cx.spawn(async move |this, cx| {
            let versions = reading.await;
            this.update(cx, |this, cx| {
                this.read = None;
                match versions {
                    Ok(versions) => {
                        this.versions = Some(Arc::new(versions));
                        this.rank(cx);
                    }
                    Err(error) => {
                        this.failed = Some(format!("Couldn't read the file's history: {error}"));
                    }
                }
                cx.notify();
            })
            .ok();
        });
        RestorePicker {
            model,
            path,
            field,
            versions: None,
            matches: Vec::new(),
            highlighted: 0,
            failed: None,
            read: Some(read),
            rank: None,
            _events: events,
        }
    }

    /// The listed commits, best match first.
    pub(crate) fn listed(&self) -> Vec<Oid> {
        let Some(versions) = &self.versions else {
            return Vec::new();
        };
        self.matches
            .iter()
            .filter_map(|&index| versions.list.get(index).map(|version| version.oid))
            .collect()
    }

    /// Ranks the commits against the field's text in the background; the latest query wins.
    fn rank(&mut self, cx: &mut Context<'_, Self>) {
        let Some(versions) = self.versions.clone() else {
            return;
        };
        let query = self.field.read(cx).text().to_owned();
        let ranking = cx.background_spawn(async move { best_matches(&versions, &query) });
        self.rank = Some(cx.spawn(async move |this, cx| {
            let matches = ranking.await;
            this.update(cx, |this, cx| {
                this.matches = matches;
                this.highlighted = 0;
                this.rank = None;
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

    /// Restores the highlighted version and closes the dialog.
    fn confirm(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(&commit) = self.listed().get(self.highlighted) else {
            return;
        };
        close_dialog(window, cx);
        super::restore_file(&self.model, commit, self.path.clone(), cx);
    }

    fn pick(&mut self, row: usize, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.highlighted = row;
        self.confirm(window, cx);
    }
}

/// The [`SHOWN`] commits matching `query` best; ties keep history's order (newest first).
fn best_matches(versions: &Versions, query: &str) -> Vec<usize> {
    let pattern = Pattern::new(query);
    if pattern.is_empty() {
        return (0..versions.list.len().min(SHOWN)).collect();
    }
    let mut scored: Vec<(u32, usize)> = versions
        .list
        .iter()
        .enumerate()
        .filter_map(|(index, version)| {
            pattern
                .score_prepared(versions.prepared.get(index), &version.text)
                .map(|score| (score, index))
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    scored.truncate(SHOWN);
    scored.into_iter().map(|(_, index)| index).collect()
}

impl Focusable for RestorePicker {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.field.focus_handle(cx)
    }
}

impl Render for RestorePicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let note = match (&self.failed, &self.versions) {
            (Some(failed), _) => Some(failed.clone()),
            (None, None) => Some("Reading the file's history…".to_owned()),
            (None, Some(versions)) if versions.list.is_empty() => {
                Some("No commit has changed this file yet".to_owned())
            }
            (None, Some(_)) if self.matches.is_empty() => Some("No commit matches".to_owned()),
            (None, Some(_)) => None,
        };
        let rows = self.matches.iter().enumerate().filter_map(|(row, &index)| {
            let text = self.versions.as_ref()?.list.get(index)?.text.clone();
            let highlighted = row == self.highlighted;
            Some(
                div()
                    .id(("restore-picker-row", row))
                    .debug_selector(move || format!("restore-picker-row-{row}"))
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
                    .debug_selector(|| "restore-picker-note".into())
                    .py_2()
                    .type_style(typography.sm())
                    .text_color(colors.text_tertiary)
                    .child(note)
            }));
        let title = format!(
            "Restore {} from a commit",
            super::file_name(self.path.as_bstr())
        );
        Dialog::new("restore-picker", title)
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

    fn versions(texts: &[&str]) -> Versions {
        let list: Vec<Version> = texts
            .iter()
            .enumerate()
            .map(|(index, text)| Version {
                oid: format!("{index:02}").repeat(20).parse().unwrap(),
                text: (*text).to_owned(),
            })
            .collect();
        let prepared = Prepared::new(list.iter().map(|version| version.text.as_str()));
        Versions { list, prepared }
    }

    #[test]
    fn the_newest_commits_show_until_something_is_typed() {
        let texts: Vec<String> = (0..20).map(|n| format!("change {n} · {n:07}")).collect();
        let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
        let all = versions(&refs);
        assert_eq!(best_matches(&all, ""), (0..SHOWN).collect::<Vec<_>>());
        assert_eq!(best_matches(&all, "change 13"), [13]);
    }

    #[test]
    fn a_short_id_finds_its_commit() {
        let list = versions(&["Fix the parser · a1b2c3d", "Add tests · 9f8e7d6"]);
        assert_eq!(best_matches(&list, "9f8e"), [1]);
    }
}
