//! The dialog that adds, edits and deletes a saved query of the dashboard
//! (`[[github.saved_queries]]` in `settings.toml`).

use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable, IntoElement, ParentElement as _,
    Render, Styled as _, Window, div,
};
use lycoris_store::SavedQuery;
use lycoris_theme::ActiveTheme as _;
use lycoris_ui::{Button, Dialog, StyledExt as _, Surface, TextInput};

use crate::AppState;
use crate::shell::{Shell, close_dialog, dialog_handler};

/// Adds a saved query, or edits or deletes the one at an index of the settings list.
#[derive(Debug)]
pub struct SavedQueryDialog {
    /// The query being edited, by its index in the settings list; `None` for a new one.
    editing: Option<usize>,
    name: Entity<TextInput>,
    query: Entity<TextInput>,
}

impl SavedQueryDialog {
    /// Opens the dialog for a new query, or for the saved query at `editing`.
    pub(crate) fn open(editing: Option<usize>, window: &mut Window, cx: &mut App) {
        Shell::open_dialog(window, cx, |window, cx| Self::new(editing, window, cx));
    }

    /// The dialog, its fields filled from the saved query at `editing`.
    pub fn new(editing: Option<usize>, window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let existing = editing.and_then(|index| {
            AppState::global(cx)
                .settings
                .read(cx)
                .settings()
                .github
                .saved_queries
                .get(index)
                .cloned()
        });
        let existing = existing.unwrap_or_default();
        let name = cx.new(|cx| {
            TextInput::new(window, cx)
                .surface(Surface::Raised)
                .placeholder("Name, such as Team reviews")
                .max_chars(SavedQuery::MAX_NAME_CHARS)
                .with_text(&existing.name)
        });
        let query = cx.new(|cx| {
            TextInput::new(window, cx)
                .surface(Surface::Raised)
                .placeholder("is:open review-requested:@me org:octo-org")
                .max_chars(SavedQuery::MAX_QUERY_CHARS)
                .with_text(&existing.query)
        });
        name.focus_handle(cx).focus(window, cx);
        SavedQueryDialog {
            editing,
            name,
            query,
        }
    }

    /// The name field.
    pub fn name_field(&self) -> &Entity<TextInput> {
        &self.name
    }

    /// The search field.
    pub fn query_field(&self) -> &Entity<TextInput> {
        &self.query
    }

    /// Stores the query and closes; an empty search is refused in place.
    pub fn save(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let name = self.name.read(cx).text().trim().to_owned();
        let query = self.query.read(cx).text().trim().to_owned();
        if query.is_empty() {
            self.query.update(cx, |field, cx| {
                field.set_error(Some("Type a search, such as label:bug".into()), cx);
            });
            return;
        }
        let editing = self.editing;
        AppState::global(cx)
            .settings
            .clone()
            .update(cx, |model, cx| {
                model.update(
                    |settings| {
                        let queries = &mut settings.github.saved_queries;
                        match editing.and_then(|index| queries.get_mut(index)) {
                            Some(saved) => {
                                saved.name = name;
                                saved.query = query;
                            }
                            None => queries.push(SavedQuery::new(name, query)),
                        }
                    },
                    cx,
                );
            });
        close_dialog(window, cx);
    }

    /// Deletes the edited query and closes.
    pub fn delete(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if let Some(index) = self.editing {
            AppState::global(cx)
                .settings
                .clone()
                .update(cx, |model, cx| {
                    model.update(
                        |settings| {
                            if index < settings.github.saved_queries.len() {
                                settings.github.saved_queries.remove(index);
                            }
                        },
                        cx,
                    );
                });
        }
        close_dialog(window, cx);
    }
}

impl Focusable for SavedQueryDialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.name.focus_handle(cx)
    }
}

impl Render for SavedQueryDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let label = |text: &'static str| {
            div()
                .type_style(theme.typography.sm())
                .text_color(theme.colors.text_secondary)
                .child(text)
        };
        let title = if self.editing.is_some() {
            "Edit saved query"
        } else {
            "Save a query"
        };
        let mut dialog = Dialog::new("saved-query", title)
            .on_confirm(dialog_handler(cx, Self::save))
            .on_cancel(close_dialog)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(label("Name"))
                    .child(self.name.clone())
                    .child(label("Search"))
                    .child(self.query.clone()),
            );
        if self.editing.is_some() {
            dialog = dialog.footer(
                Button::new("saved-query-delete", "Delete")
                    .ghost()
                    .danger()
                    .on_click(cx.listener(|this, _, window, cx| this.delete(window, cx))),
            );
        }
        dialog
            .footer(
                Button::new("saved-query-cancel", "Cancel")
                    .ghost()
                    .on_click(|_, window, cx| close_dialog(window, cx)),
            )
            .footer(
                Button::new("saved-query-save", "Save")
                    .primary()
                    .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
            )
    }
}
