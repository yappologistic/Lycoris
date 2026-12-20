//! The "Account and editor" tab: which GitHub account the repository uses (its
//! binding), and the editor "Open in editor" starts for this repository.
//!
//! The account comes from the workspace and the session, in memory. The editor override is
//! one database read in the background when the sheet opens; saving writes it in the
//! background (`DataDb::set_repository_editor`), and an empty field goes back to the
//! app-wide editor (`integrations.editor`). Nothing is saved before that read has filled the
//! field (an empty field would clear the override), and a read that fails says so in the tab.

use gpui::{
    App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, Styled as _, Task, WeakEntity, Window, div,
};
use lycoris_state::{NewNotice, RepositoryModel, github_remote};
use lycoris_store::AccountKey;
use lycoris_ui::{Button, Select, Surface, TextInput};

use super::{caption, note, problem};
use crate::{AppState, notices};

/// The "Account and editor" tab.
pub struct GeneralTab {
    model: Entity<RepositoryModel>,
    editor: Entity<TextInput>,
    /// The override as saved; meaningful once `editor_read` is set.
    saved_editor: Option<String>,
    /// The override has been read from the database.
    editor_read: bool,
    /// Why the read failed, when it did.
    read_error: Option<SharedString>,
    reading: Option<Task<()>>,
    saving: Option<Task<()>>,
}

impl std::fmt::Debug for GeneralTab {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GeneralTab")
            .field("saved_editor", &self.saved_editor)
            .finish_non_exhaustive()
    }
}

impl GeneralTab {
    pub(super) fn new(
        model: Entity<RepositoryModel>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let state = AppState::global(cx);
        let app_wide = state
            .settings
            .read(cx)
            .settings()
            .integrations
            .editor
            .clone();
        let (db, id) = (
            state.workspace.read(cx).services().db.clone(),
            model.read(cx).id,
        );
        let placeholder = if app_wide.is_empty() {
            "The app-wide editor".to_owned()
        } else {
            format!("The app-wide editor ({app_wide})")
        };
        let editor = cx.new(|cx| {
            TextInput::new(window, cx)
                .surface(Surface::Raised)
                .placeholder(placeholder)
        });
        let reading = cx.spawn(async move |this, cx| {
            let read = cx
                .background_spawn(async move { db.repository_editor(id) })
                .await;
            this.update(cx, |this: &mut Self, cx| {
                this.reading = None;
                match read {
                    Ok(saved) => {
                        let text = saved.clone().unwrap_or_default();
                        this.editor
                            .update(cx, |field, cx| field.set_text(&text, cx));
                        this.saved_editor = saved;
                        this.editor_read = true;
                    }
                    Err(error) => {
                        tracing::warn!(%error, "couldn't read the editor override");
                        this.read_error =
                            Some(format!("Couldn't read this repository's editor: {error}").into());
                    }
                }
                cx.notify();
            })
            .ok();
        });
        GeneralTab {
            model,
            editor,
            saved_editor: None,
            editor_read: false,
            read_error: None,
            reading: Some(reading),
            saving: None,
        }
    }

    /// The editor field.
    pub fn editor_field(&self) -> &Entity<TextInput> {
        &self.editor
    }

    /// The override as saved; `None` when the repository uses the app-wide editor, and
    /// until the override is read ([`Self::is_editor_read`]).
    pub fn saved_editor(&self) -> Option<&str> {
        self.saved_editor.as_deref()
    }

    /// Whether the override has been read from the database.
    pub fn is_editor_read(&self) -> bool {
        self.editor_read
    }

    /// The accounts signed in on the repository's GitHub host, and which of them it is bound
    /// to (`None`: the host's default).
    pub fn accounts(&self, cx: &App) -> (Vec<AccountKey>, Option<AccountKey>) {
        let state = AppState::global(cx);
        let model = self.model.read(cx);
        let host = model
            .snapshot()
            .and_then(|snapshot| github_remote(&snapshot.remotes))
            .map(|remote| remote.host);
        let accounts = state
            .session
            .read(cx)
            .accounts()
            .into_iter()
            .filter(|account| Some(&account.key.host) == host.as_ref())
            .map(|account| account.key.clone())
            .collect();
        let bound = state.workspace.read(cx).account_binding(model.id).cloned();
        (accounts, bound)
    }

    /// Binds the repository to `account`, or to its host's default with `None`.
    pub fn bind(&mut self, account: Option<AccountKey>, cx: &mut Context<'_, Self>) {
        let id = self.model.read(cx).id;
        let workspace = AppState::global(cx).workspace.clone();
        let save = workspace.update(cx, |workspace, cx| workspace.bind_account(id, account, cx));
        cx.spawn(async move |_, cx| {
            if let Err(error) = save.await {
                cx.update(|cx| {
                    notices::post(
                        NewNotice::error("Couldn't save the repository's account")
                            .caused_by(&error),
                        cx,
                    );
                });
            }
        })
        .detach();
        cx.notify();
    }

    /// Saves the editor field as this repository's editor; empty clears the override. Does
    /// nothing until the override has been read: the field is empty until then.
    pub fn save_editor(&mut self, cx: &mut Context<'_, Self>) {
        if !self.editor_read {
            return;
        }
        let text = self.editor.read(cx).text().trim().to_owned();
        let (db, id) = (
            AppState::global(cx)
                .workspace
                .read(cx)
                .services()
                .db
                .clone(),
            self.model.read(cx).id,
        );
        self.saving = Some(cx.spawn(async move |this, cx| {
            let value = (!text.is_empty()).then_some(text);
            let stored = value.clone();
            let saved = cx
                .background_spawn(async move { db.set_repository_editor(id, stored.as_deref()) })
                .await;
            this.update(cx, |this, cx| {
                this.saving = None;
                match saved {
                    Ok(_) => this.saved_editor = value,
                    Err(error) => {
                        notices::post(
                            NewNotice::error("Couldn't save the repository's editor")
                                .caused_by(&error),
                            cx,
                        );
                    }
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }
}

impl Render for GeneralTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let (accounts, bound) = self.accounts(cx);
        let this: WeakEntity<Self> = cx.entity().downgrade();
        let account = if accounts.is_empty() {
            note(
                "Nobody is signed in on this repository's host, or it has no GitHub remote.",
                cx,
            )
            .into_any_element()
        } else {
            let mut select = Select::new("repository-account")
                .surface(Surface::Raised)
                .option("The host's default account");
            for key in &accounts {
                select = select.option(SharedString::from(format!("@{}", key.login)));
            }
            let selected = bound
                .as_ref()
                .and_then(|bound| accounts.iter().position(|key| key == bound))
                .map_or(0, |index| index + 1);
            select
                .selected(Some(selected))
                .on_select(move |index, _, cx| {
                    let account = index
                        .checked_sub(1)
                        .and_then(|index| accounts.get(index))
                        .cloned();
                    // A sheet that is gone has nothing to bind.
                    let _ = this.update(cx, |this, cx| this.bind(account, cx));
                })
                .into_any_element()
        };
        div()
            .debug_selector(|| "repository-general".into())
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(caption("GitHub account", cx))
                    .child(account)
                    .child(note(
                        "Fetches, pushes and everything read from GitHub for this repository \
                         use this account.",
                        cx,
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(caption("Editor for this repository", cx))
                    // The button sits on the field it saves: the account above applies as
                    // soon as it is chosen and has nothing to save.
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(div().flex_1().min_w_0().child(self.editor.clone()))
                            .child(
                                Button::new("repository-editor-save", "Save editor")
                                    .loading(self.saving.is_some())
                                    .disabled(!self.editor_read)
                                    .on_click(cx.listener(|this, _, _, cx| this.save_editor(cx))),
                            ),
                    )
                    .children(self.read_error.clone().map(|error| problem(error, cx)))
                    .child(note(
                        "A command such as code or zed. Leave it empty to use the app-wide \
                         editor from Settings.",
                        cx,
                    )),
            )
    }
}
