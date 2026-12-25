//! Publishing a local repository to GitHub: the dialog behind
//! [`PublishRepository`](super::PublishRepository), and the step the create dialog ends with.
//!
//! The dialog asks for the owner (you or one of your organisations), the name (the folder's
//! by default), a description and the visibility, under the signed-in account. Publishing
//! goes through `lycoris_state::publish`: the name is checked on GitHub before anything
//! changes (a taken name shows on the name field), then the repository is created, `origin`
//! added and the current branch pushed with its upstream. Success closes the dialog with a
//! toast that opens the new repository; a push that fails closes it too, with a notice that the
//! repository exists. Closing the dialog while it publishes does not stop it (half a publish is
//! worse than none); the outcome then arrives as a notice.

use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, Styled as _, Subscription, Task, Window,
    div,
};
use lycoris_git::{Head, PushOutcome, RejectReason};
use lycoris_github::{Client, NewRepo, Owner};
use lycoris_state::{
    NewNotice, NoticeAction, PublishError, PublishRequest, Published, RepoState, RepositoryModel,
    github_remote, publish,
};
use lycoris_store::RepoId;
use lycoris_theme::ActiveTheme as _;
use lycoris_ui::{
    Button, Dialog, DialogWidth, Segmented, Select, StyledExt as _, Surface, TextInput,
    TextInputEvent,
};

use super::clone_dialog::field_label;
use super::{close_if_showing, is_showing};
use crate::navigation::in_main_window;
use crate::notices::post;
use crate::shell::close_dialog;
use crate::{AppState, Shell};

/// The host repositories are published to.
const GITHUB: &str = "github.com";

/// The remote publishing adds.
const REMOTE: &str = "origin";

/// Whether the active repository can be published: it is open, on a branch with a commit,
/// has no GitHub remote yet, and an account is signed in to github.com.
pub(crate) fn can_publish(cx: &App) -> bool {
    let state = AppState::global(cx);
    if state.session.read(cx).client_for(GITHUB).is_none() {
        return false;
    }
    let Some(model) = state.workspace.read(cx).active(cx) else {
        return false;
    };
    let model = model.read(cx);
    let Some(snapshot) = model.snapshot() else {
        return false;
    };
    matches!(model.state(), RepoState::Open)
        && matches!(snapshot.head, Head::Branch { .. })
        && github_remote(&snapshot.remotes).is_none()
}

/// Opens the publish dialog for the active repository, or says why it can't be published.
pub(crate) fn open(cx: &mut App) {
    let state = AppState::global(cx);
    let Some(model) = state.workspace.read(cx).active(cx).cloned() else {
        return;
    };
    if state.session.read(cx).client_for(GITHUB).is_none() {
        crate::accounts::open_sign_in(cx);
        return;
    }
    if !can_publish(cx) {
        post(
            NewNotice::info("This repository can't be published")
                .detail("It needs a commit on a branch, and no GitHub remote yet."),
            cx,
        );
        return;
    }
    in_main_window(cx, move |window, cx| {
        Shell::open_dialog(window, cx, |window, cx| {
            PublishDialog::new(model, window, cx)
        });
    });
}

/// Publishes the just-created repository `id` under `owner`, once it is open, and reports
/// the outcome with notices (the create dialog has closed by then).
pub(crate) fn publish_new(id: RepoId, owner: Owner, repo: NewRepo, branch: String, cx: &mut App) {
    let state = AppState::global(cx);
    let Some(model) = state.workspace.read(cx).repository(id, cx).cloned() else {
        return;
    };
    let session = state.session.clone();
    let runtime_dir = runtime_dir(cx);
    let opened = super::opened(&model, cx);
    cx.spawn(async move |cx| {
        if !opened.await {
            cx.update(|cx| {
                post(
                    NewNotice::error(format!("Couldn't publish {}", repo.name))
                        .detail("The new repository didn't open."),
                    cx,
                );
            });
            return;
        }
        let request = PublishRequest {
            host: GITHUB.to_owned(),
            owner,
            repo,
            remote: REMOTE.to_owned(),
            branch,
            runtime_dir,
        };
        let name = request.repo.name.clone();
        let task = cx.update(|cx| publish(&session, &model, request, cx));
        let result = task.await;
        cx.update(|cx| match result {
            Ok(published) => report_published(&published, cx),
            Err(error) => report_failed(&name, &error, cx),
        });
    })
    .detach();
}

/// Where publishing puts its credential socket.
fn runtime_dir(cx: &App) -> std::path::PathBuf {
    AppState::global(cx)
        .runtime_dir()
        .map_or_else(std::env::temp_dir, std::path::Path::to_path_buf)
}

/// Says that `published` is on GitHub, or why its push was refused.
fn report_published(published: &Published, cx: &mut App) {
    let url: SharedString = published.repo.html_url.clone().into();
    match &published.push {
        PushOutcome::Pushed { .. } => {
            post(
                NewNotice::success(format!("Published {}", published.repo.full_name))
                    .action(NoticeAction::Open(url)),
                cx,
            );
        }
        PushOutcome::Rejected { reason, .. } => {
            post(
                NewNotice::error(format!(
                    "Created {} on GitHub, but the push was refused",
                    published.repo.full_name
                ))
                .detail(rejection(reason))
                .action(NoticeAction::Open(url)),
                cx,
            );
        }
    }
}

/// Says why publishing `name` failed; when GitHub already made the repository, that it is
/// there without the push, with a link to it.
fn report_failed(name: &str, error: &PublishError, cx: &mut App) {
    let notice = match error {
        PublishError::Push { repo, error } => NewNotice::error(format!(
            "Created {} on GitHub, but the push failed",
            repo.full_name
        ))
        .caused_by(error)
        .action(NoticeAction::Open(repo.html_url.clone().into())),
        error => NewNotice::error(format!("Couldn't publish {name}")).caused_by(error),
    };
    post(notice, cx);
}

/// Why a push was refused, in a sentence.
fn rejection(reason: &RejectReason) -> String {
    match reason {
        // Publishing never forces, so `Unintegrated` cannot happen; it means the same.
        RejectReason::NonFastForward | RejectReason::Unintegrated { .. } => {
            "The repository on GitHub already has commits this branch doesn't have.".to_owned()
        }
        RejectReason::Protected { message }
        | RejectReason::PushProtection { message }
        | RejectReason::PrivateEmail { message } => message.clone(),
        RejectReason::WorkflowScope => {
            "Your sign-in may not change workflow files. Sign in again to allow it.".to_owned()
        }
        RejectReason::Hook { output, .. } | RejectReason::Other { output } => output.clone(),
    }
}

/// The publish dialog.
pub struct PublishDialog {
    model: Entity<RepositoryModel>,
    client: Option<Client>,
    login: SharedString,
    owners: Vec<Owner>,
    owner: usize,
    name: Entity<TextInput>,
    description: Entity<TextInput>,
    private: bool,
    publishing: bool,
    error: Option<SharedString>,
    /// What the name field shows as its error.
    name_error: Option<SharedString>,
    owners_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl std::fmt::Debug for PublishDialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PublishDialog")
            .field("login", &self.login)
            .field("owners", &self.owners.len())
            .field("private", &self.private)
            .field("publishing", &self.publishing)
            .finish_non_exhaustive()
    }
}

impl PublishDialog {
    /// A dialog publishing `model`'s repository, named after its folder.
    pub fn new(
        model: Entity<RepositoryModel>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let state = AppState::global(cx);
        let session = state.session.read(cx);
        let client = session.client_for(GITHUB);
        let login: SharedString = session
            .account_for_host(GITHUB)
            .map_or_default(|account| account.key.login.clone())
            .into();
        let folder = model.read(cx).name().to_string();
        let name = cx.new(|cx| {
            TextInput::new(window, cx)
                .surface(Surface::Raised)
                .with_text(&folder)
        });
        let description = cx.new(|cx| {
            TextInput::new(window, cx)
                .surface(Surface::Raised)
                .placeholder("Optional")
        });
        let subscriptions = vec![
            cx.subscribe_in(&name, window, Self::on_field_event),
            cx.subscribe_in(&description, window, Self::on_field_event),
        ];
        let mut dialog = PublishDialog {
            model,
            client,
            login,
            owners: Vec::new(),
            owner: 0,
            name,
            description,
            private: true,
            publishing: false,
            error: None,
            name_error: None,
            owners_task: None,
            _subscriptions: subscriptions,
        };
        dialog.load_owners(cx);
        dialog
    }

    /// The name field.
    pub fn name_input(&self) -> &Entity<TextInput> {
        &self.name
    }

    /// The description field.
    pub fn description_input(&self) -> &Entity<TextInput> {
        &self.description
    }

    /// The error shown on the name field (a name the owner already uses).
    pub fn name_error(&self) -> Option<&SharedString> {
        self.name_error.as_ref()
    }

    /// The message under the form, when publishing failed or can't start.
    pub fn error(&self) -> Option<&SharedString> {
        self.error.as_ref()
    }

    /// The owners offered, once loaded: the user first, then their organisations.
    pub fn owners(&self) -> &[Owner] {
        &self.owners
    }

    /// Chooses the owner at `index`.
    pub fn set_owner(&mut self, index: usize, cx: &mut Context<'_, Self>) {
        self.owner = index;
        cx.notify();
    }

    /// Makes the repository private or public.
    pub fn set_private(&mut self, private: bool, cx: &mut Context<'_, Self>) {
        self.private = private;
        cx.notify();
    }

    /// Whether Publish can run.
    pub fn can_publish(&self, cx: &App) -> bool {
        !self.publishing && !self.owners.is_empty() && !self.name.read(cx).text().trim().is_empty()
    }

    fn load_owners(&mut self, cx: &mut Context<'_, Self>) {
        let Some(client) = self.client.clone() else {
            self.error = Some("Sign in to GitHub to publish.".into());
            return;
        };
        self.owners_task = Some(cx.spawn(async move |this, cx| {
            let owners = client.repo_owners().await;
            let _ = this.update(cx, |dialog, cx| {
                match owners {
                    Ok(owners) => dialog.owners = owners,
                    Err(error) => {
                        dialog.error =
                            Some(format!("Couldn't list where you can publish: {error}").into());
                    }
                }
                cx.notify();
            });
        }));
    }

    /// Publishes with the form's values. Publishing finishes even when the dialog closes
    /// meanwhile; the outcome then comes as a notice.
    pub fn publish(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) {
        if !self.can_publish(cx) {
            return;
        }
        let Some(owner) = self.owners.get(self.owner).cloned() else {
            return;
        };
        let Some(Head::Branch { name: branch, .. }) = self
            .model
            .read(cx)
            .snapshot()
            .map(|snapshot| snapshot.head.clone())
        else {
            self.error = Some("Make a commit on a branch before publishing.".into());
            cx.notify();
            return;
        };
        let description = self.description.read(cx).text().trim().to_owned();
        let request = PublishRequest {
            host: GITHUB.to_owned(),
            owner,
            repo: NewRepo {
                name: self.name.read(cx).text().trim().to_owned(),
                description: Some(description).filter(|text| !text.is_empty()),
                private: self.private,
            },
            remote: REMOTE.to_owned(),
            branch: branch.to_string(),
            runtime_dir: runtime_dir(cx),
        };
        let name = request.repo.name.clone();
        let session = AppState::global(cx).session.clone();
        let task = publish(&session, &self.model, request, cx);
        self.publishing = true;
        self.error = None;
        self.name_error = None;
        self.name.update(cx, |name, cx| name.set_error(None, cx));
        cx.notify();
        // Publishing goes on when the dialog closes: stopping between creating the
        // repository on GitHub and adding `origin` would leave the two unconnected.
        let dialog = cx.entity_id();
        cx.spawn(async move |this, cx| {
            let result = task.await;
            cx.update(|cx| match result {
                Ok(published) => {
                    close_if_showing(dialog, cx);
                    report_published(&published, cx);
                }
                // The repository exists: nothing in the form can be tried again.
                Err(error @ PublishError::Push { .. }) => {
                    close_if_showing(dialog, cx);
                    report_failed(&name, &error, cx);
                }
                Err(error) if is_showing(dialog, cx) => {
                    this.update(cx, |dialog, cx| dialog.failed(&error, cx)).ok();
                }
                Err(error) => report_failed(&name, &error, cx),
            });
        })
        .detach();
    }

    fn failed(&mut self, error: &PublishError, cx: &mut Context<'_, Self>) {
        self.publishing = false;
        match error {
            PublishError::NameTaken { owner, name } => {
                let message: SharedString =
                    format!("{owner} already has a repository named {name}").into();
                self.name_error = Some(message.clone());
                self.name
                    .update(cx, |field, cx| field.set_error(Some(message), cx));
            }
            PublishError::Refused { messages } => {
                self.error = Some(format!("GitHub refused it: {}", messages.join("; ")).into());
            }
            PublishError::NoAccount { .. } => {
                self.error = Some("Sign in to GitHub to publish.".into());
            }
            PublishError::RemoteExists { remote } => {
                self.error =
                    Some(format!("This repository already has a remote named {remote}.").into());
            }
            PublishError::Api(_)
            | PublishError::Git(_)
            | PublishError::Job(_)
            | PublishError::Push { .. } => {
                self.error = Some(format!("Couldn't publish: {error}").into());
            }
        }
        cx.notify();
    }

    fn on_field_event(
        &mut self,
        input: &Entity<TextInput>,
        event: &TextInputEvent,
        _: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        // Enter and Esc in a field reach the `Dialog`, which publishes or closes.
        if let TextInputEvent::Changed = event {
            if *input == self.name {
                self.name_error = None;
            }
            input.update(cx, |input, cx| input.set_error(None, cx));
            cx.notify();
        }
    }
}

impl Focusable for PublishDialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.name.focus_handle(cx)
    }
}

impl Render for PublishDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = &theme.typography;
        let entity = cx.entity().downgrade();
        let (on_owner, on_private) = (entity.clone(), entity.clone());
        let owners = self
            .owners
            .iter()
            .map(|owner| owner.login.clone())
            .fold(
                Select::new("publish-owner").surface(Surface::Raised),
                Select::option,
            )
            .selected((!self.owners.is_empty()).then_some(self.owner))
            .placeholder("Loading…")
            .on_select(move |index, _, cx| {
                on_owner
                    .update(cx, |dialog, cx| dialog.set_owner(index, cx))
                    .ok();
            });
        let can_publish = self.can_publish(cx);
        let error = self.error.clone();
        Dialog::new("publish-dialog", "Publish to GitHub")
            .width(DialogWidth::Sm)
            .on_confirm(move |window, cx| {
                entity
                    .update(cx, |dialog, cx| dialog.publish(window, cx))
                    .ok();
            })
            .on_cancel(close_dialog)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(field_label("Account", cx))
                    .child(
                        div()
                            .type_style(typography.md())
                            .text_color(colors.text_primary)
                            .child(format!("{} on {GITHUB}", self.login)),
                    ),
            )
            .child(
                // Owner and visibility side by side, as when creating a repository.
                div()
                    .flex()
                    .items_end()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .gap_1p5()
                            .child(field_label("Owner", cx))
                            .child(owners),
                    )
                    .child(
                        Segmented::new("publish-visibility")
                            .surface(Surface::Raised)
                            .segment("Private")
                            .segment("Public")
                            .selected(usize::from(!self.private))
                            .on_select(move |index, _, cx| {
                                on_private
                                    .update(cx, |dialog, cx| dialog.set_private(index == 0, cx))
                                    .ok();
                            }),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(field_label("Name", cx))
                    .child(self.name.clone()),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(field_label("Description", cx))
                    .child(self.description.clone()),
            )
            .children(error.map(|error| {
                div()
                    .debug_selector(|| "publish-error".into())
                    .type_style(typography.sm())
                    .text_color(colors.danger)
                    .child(error)
            }))
            .footer(
                Button::new("publish-cancel", "Cancel")
                    .ghost()
                    .on_click(|_, window, cx| {
                        close_dialog(window, cx);
                    }),
            )
            .footer(
                Button::new("publish-confirm", "Publish repository")
                    .primary()
                    .loading(self.publishing)
                    .disabled(!can_publish)
                    .on_click(cx.listener(|dialog, _, window, cx| dialog.publish(window, cx))),
            )
    }
}
