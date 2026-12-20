//! "Set alias…": the name a repository shows in the title bar and the switcher
//! instead of its folder name.
//!
//! The field starts with the current alias, its placeholder the folder name. Saving trims the
//! text and cuts it to `lycoris_store::MAX_ALIAS_CHARS`; empty text clears the alias, so the
//! folder name shows again. The workspace shows the change at once and saves it in the
//! background (`Workspace::set_alias`), so saving never waits on the disk.

use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable, IntoElement, ParentElement as _,
    Render, SharedString, Styled as _, Window, div,
};
use lycoris_store::RepoId;
use lycoris_theme::ActiveTheme as _;
use lycoris_ui::{Button, Dialog, StyledExt as _, Surface, TextInput};

use crate::AppState;
use crate::Shell;
use crate::shell::{close_dialog, dialog_handler};

/// Opens "Set alias…" for the repository `id`, if it is listed.
pub(crate) fn open(id: RepoId, window: &mut Window, cx: &mut App) {
    let workspace = AppState::global(cx).workspace.read(cx);
    let Some(model) = workspace.repository(id, cx) else {
        return;
    };
    let name = model.read(cx).name().clone();
    let alias = workspace.alias(id).cloned();
    Shell::open_dialog(window, cx, move |window, cx| {
        AliasDialog::new(id, name, alias.as_deref(), window, cx)
    });
}

/// The dialog.
pub struct AliasDialog {
    id: RepoId,
    /// The folder name, shown when there is no alias.
    name: SharedString,
    field: Entity<TextInput>,
}

impl std::fmt::Debug for AliasDialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AliasDialog")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

impl AliasDialog {
    fn new(
        id: RepoId,
        name: SharedString,
        alias: Option<&str>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let field = cx.new(|cx| {
            TextInput::new(window, cx)
                .surface(Surface::Raised)
                .placeholder(name.clone())
                .with_text(alias.unwrap_or_default())
        });
        field.update(cx, TextInput::select_all);
        field.focus_handle(cx).focus(window, cx);
        AliasDialog { id, name, field }
    }

    /// The alias field.
    pub fn field(&self) -> &Entity<TextInput> {
        &self.field
    }

    /// Saves what the field holds (empty clears the alias) and closes.
    pub fn save(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let text = self.field.read(cx).text().to_owned();
        let id = self.id;
        AppState::global(cx)
            .workspace
            .clone()
            .update(cx, |workspace, cx| workspace.set_alias(id, &text, cx))
            .detach();
        close_dialog(window, cx);
    }
}

impl Focusable for AliasDialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.field.focus_handle(cx)
    }
}

impl Render for AliasDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let note = div()
            .type_style(theme.typography.sm())
            .text_color(theme.colors.text_tertiary)
            .child(format!(
                "Shown instead of \u{201c}{}\u{201d} in the title bar and the repository list. \
                 Leave it empty to show the folder name.",
                self.name
            ));
        Dialog::new("repository-alias", "Set alias")
            .on_confirm(dialog_handler(cx, Self::save))
            .on_cancel(close_dialog)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(self.field.clone())
                    .child(note),
            )
            .footer(
                Button::new("repository-alias-cancel", "Cancel")
                    .ghost()
                    .on_click(|_, window, cx| close_dialog(window, cx)),
            )
            .footer(
                Button::new("repository-alias-save", "Save")
                    .primary()
                    .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
            )
    }
}
