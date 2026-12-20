//! The Identity tab: who commits made here are by, where git takes that from, and an
//! override for this repository alone.
//!
//! git's effective `user.name` and `user.email` are shown with their origin (`git config
//! --show-origin --show-scope`), read in the background when the sheet opens and after each
//! save. The two fields hold the repository's own values (`git config --local`); saving an
//! empty field removes the local value, so the global one applies again. Nothing is saved
//! before the first read has filled the fields: empty fields would remove the repository's
//! own values.
//!
//! A read that fails says so in the tab, with git's reason and a "Retry"
//! ([`IdentityTab::read_error`]); it never leaves "Reading…" standing.
//!
//! "Use @login's identity" fills in the name and noreply address of the GitHub
//! account the repository uses and saves them as this repository's own. It is the only
//! thing here that writes an account's identity, and only when clicked.

use std::path::Path;

use gpui::{
    App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, Styled as _, Task, Window, div,
};
use lycoris_git::{ConfigOrigin, ConfigOriginScope, ConfigScope, GitError};
use lycoris_state::{Job, RefreshScope, RepositoryModel, github_remote};
use lycoris_ui::{Button, Surface, TextInput};

use super::{caption, note, problem};
use crate::AppState;
use crate::sync::private_email::noreply_address;

/// What the background read found: the effective name and email with their origins, and
/// the repository's own values.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Read {
    name: Option<ConfigOrigin>,
    email: Option<ConfigOrigin>,
    local_name: Option<String>,
    local_email: Option<String>,
}

/// The Identity tab.
pub struct IdentityTab {
    model: Entity<RepositoryModel>,
    /// `None` until the first read that succeeds.
    read: Option<Read>,
    /// Why the last read failed; cleared when the next one starts.
    read_error: Option<SharedString>,
    name: Entity<TextInput>,
    email: Entity<TextInput>,
    reading: Option<Task<()>>,
    saving: Option<Task<()>>,
}

impl std::fmt::Debug for IdentityTab {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IdentityTab")
            .field("read", &self.read)
            .finish_non_exhaustive()
    }
}

/// One effective value as the tab says it: the value and the configuration it comes from,
/// or that nothing sets it. `home` shortens the file to `~/…`.
pub fn origin_line(origin: Option<&ConfigOrigin>, home: Option<&Path>) -> String {
    let Some(origin) = origin else {
        return "Not set".to_owned();
    };
    let scope = match origin.scope {
        ConfigOriginScope::Local => "this repository's config",
        ConfigOriginScope::Worktree => "this worktree's config",
        ConfigOriginScope::Global => "your global config",
        ConfigOriginScope::System => "the system config",
        ConfigOriginScope::Command => "the environment git runs in",
    };
    let file = origin.file.as_deref().map(|file| match home {
        Some(home) => crate::repositories::shown_path(file, home),
        None => file.display().to_string(),
    });
    match file {
        Some(file) => format!("{} \u{2014} from {scope} ({file})", origin.value),
        None => format!("{} \u{2014} from {scope}", origin.value),
    }
}

/// `text`, or `None` when it is empty: an empty field removes the repository's value.
fn non_empty(text: &str) -> Option<&str> {
    (!text.is_empty()).then_some(text)
}

impl IdentityTab {
    pub(super) fn new(
        model: Entity<RepositoryModel>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let field = |placeholder: &'static str, window: &mut Window, cx: &mut Context<'_, Self>| {
            cx.new(|cx| {
                TextInput::new(window, cx)
                    .surface(Surface::Raised)
                    .placeholder(placeholder)
            })
        };
        let mut tab = IdentityTab {
            model,
            read: None,
            read_error: None,
            name: field("Name for this repository", window, cx),
            email: field("Email for this repository", window, cx),
            reading: None,
            saving: None,
        };
        tab.reload(true, cx);
        tab
    }

    /// The effective name and where it comes from, once read.
    pub fn name_line(&self, cx: &App) -> Option<String> {
        let home = crate::repositories::home_dir(cx);
        self.read
            .as_ref()
            .map(|read| origin_line(read.name.as_ref(), home.as_deref()))
    }

    /// The effective email and where it comes from, once read.
    pub fn email_line(&self, cx: &App) -> Option<String> {
        let home = crate::repositories::home_dir(cx);
        self.read
            .as_ref()
            .map(|read| origin_line(read.email.as_ref(), home.as_deref()))
    }

    /// What the tab says when the last read failed, with git's reason; `None` while a read
    /// runs and after one that succeeded.
    pub fn read_error(&self) -> Option<&SharedString> {
        self.read_error.as_ref()
    }

    /// Reads again after a failed read, filling the fields as the first read does.
    pub fn retry(&mut self, cx: &mut Context<'_, Self>) {
        self.reload(true, cx);
    }

    /// The field with the repository's own name.
    pub fn name_field(&self) -> &Entity<TextInput> {
        &self.name
    }

    /// The field with the repository's own email.
    pub fn email_field(&self) -> &Entity<TextInput> {
        &self.email
    }

    /// The login of the GitHub account this repository uses, when one is signed in: the
    /// account "Use @login's identity" would write.
    pub fn account_login(&self, cx: &App) -> Option<String> {
        self.account(cx).map(|(login, _, _)| login)
    }

    /// The repository's account: its login, the name to commit with, and its noreply address.
    fn account(&self, cx: &App) -> Option<(String, String, String)> {
        let snapshot = self.model.read(cx).snapshot()?;
        let remote = github_remote(&snapshot.remotes)?;
        let session = AppState::global(cx).session.read(cx);
        let account = session.account_for_repo(&remote)?;
        let viewer = account.viewer.as_ref()?;
        let name = viewer
            .name
            .clone()
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| viewer.login.clone());
        let email = noreply_address(&account.key.host, viewer.id, &viewer.login);
        Some((viewer.login.clone(), name, email))
    }

    /// Reads the effective values, their origins and the repository's own values in the
    /// background. With `fill`, the fields then take the repository's own values.
    fn reload(&mut self, fill: bool, cx: &mut Context<'_, Self>) {
        let Some(repository) = self.model.read(cx).repository().cloned() else {
            // Nothing will ever fill the lines: say so instead of "Reading…".
            self.read_error =
                Some("Couldn't read the commit identity: the repository isn't open.".into());
            cx.notify();
            return;
        };
        self.read_error = None;
        cx.notify();
        self.reading = Some(cx.spawn(async move |this, cx| {
            let read = cx
                .background_spawn(async move {
                    Ok::<_, GitError>(Read {
                        name: repository.config_origin("user.name")?,
                        email: repository.config_origin("user.email")?,
                        local_name: repository.config_get("user.name", ConfigScope::Local)?,
                        local_email: repository.config_get("user.email", ConfigScope::Local)?,
                    })
                })
                .await;
            this.update(cx, |this, cx| {
                this.reading = None;
                match read {
                    Ok(read) => {
                        if fill {
                            let (name, email) = (
                                read.local_name.clone().unwrap_or_default(),
                                read.local_email.clone().unwrap_or_default(),
                            );
                            this.name.update(cx, |field, cx| field.set_text(&name, cx));
                            this.email
                                .update(cx, |field, cx| field.set_text(&email, cx));
                        }
                        this.read = Some(read);
                    }
                    Err(error) => {
                        tracing::warn!(%error, "couldn't read the commit identity");
                        this.read_error =
                            Some(format!("Couldn't read the commit identity: {error}").into());
                    }
                }
                cx.notify();
            })
            .ok();
        }));
    }

    /// Saves the fields as the repository's own name and email; an empty field removes the
    /// repository's value. Does nothing until the first read has filled the fields.
    pub fn save(&mut self, cx: &mut Context<'_, Self>) {
        if self.read.is_none() {
            return;
        }
        let name = self.name.read(cx).text().trim().to_owned();
        let email = self.email.read(cx).text().trim().to_owned();
        let job = Job::local("Saving the commit identity", move |job| {
            let repository = job.repository();
            repository.config_set("user.name", non_empty(&name), ConfigScope::Local)?;
            repository.config_set("user.email", non_empty(&email), ConfigScope::Local)
        });
        let run = self.model.update(cx, |model, cx| model.enqueue(job, cx));
        self.saving = Some(cx.spawn(async move |this, cx| {
            let saved = run.await.is_ok();
            this.update(cx, |this, cx| {
                this.saving = None;
                if saved {
                    // The open repository read its configuration before this write.
                    this.model
                        .update(cx, |model, cx| model.refresh(RefreshScope::CONFIG, cx));
                    this.reload(true, cx);
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// Writes the repository's account's name and noreply address as the repository's own
    /// identity. Nothing happens without a signed-in account for its remote, or
    /// before the first read (the read would then overwrite the fields).
    pub fn use_account_identity(&mut self, cx: &mut Context<'_, Self>) {
        if self.read.is_none() {
            return;
        }
        let Some((_, name, email)) = self.account(cx) else {
            return;
        };
        self.name.update(cx, |field, cx| field.set_text(&name, cx));
        self.email
            .update(cx, |field, cx| field.set_text(&email, cx));
        self.save(cx);
    }
}

impl Render for IdentityTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let line = |label: &'static str, value: Option<String>, cx: &App| {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(caption(label, cx))
                .child(div().child(value.unwrap_or_else(|| "Reading\u{2026}".to_owned())))
        };
        // "Reading…" stands only while a read can still fill it: after a failed first read
        // the error takes the two lines' place.
        let lines = (self.read.is_some() || self.read_error.is_none()).then(|| {
            [
                line("Name on commits here", self.name_line(cx), cx),
                line("Email on commits here", self.email_line(cx), cx),
            ]
        });
        let read_error = self.read_error.clone().map(|error| {
            div()
                .debug_selector(|| "repository-identity-error".into())
                .flex()
                .items_center()
                .gap_2()
                .child(problem(error, cx).flex_1().min_w_0())
                .child(
                    Button::new("repository-identity-retry", "Retry")
                        .ghost()
                        .on_click(cx.listener(|this, _, _, cx| this.retry(cx))),
                )
        });
        let saving = self.saving.is_some();
        // Before the first read the fields are empty, not the repository's values.
        let idle = !saving && self.read.is_some();
        let account = self.account_login(cx).map(|login| {
            Button::new(
                "repository-identity-account",
                format!("Use @{login}'s identity"),
            )
            .disabled(!idle)
            .on_click(cx.listener(|this, _, _, cx| this.use_account_identity(cx)))
        });
        div()
            .debug_selector(|| "repository-identity".into())
            .flex()
            .flex_col()
            .gap_3()
            .children(lines.into_iter().flatten())
            .children(read_error)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(caption("Only for this repository", cx))
                    .child(self.name.clone())
                    .child(self.email.clone())
                    .child(note(
                        "Leave a field empty to use the value from your global configuration.",
                        cx,
                    )),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap_2()
                    .children(account)
                    .child(
                        Button::new("repository-identity-save", "Save for this repository")
                            .primary()
                            .loading(saving)
                            .disabled(!idle)
                            .on_click(cx.listener(|this, _, _, cx| this.save(cx))),
                    ),
            )
    }
}
