//! The create dialog (Ctrl+N): `git init` with starter files, optionally
//! published to GitHub in the same step.
//!
//! The location starts as the clone folder plus the name and follows the name until the
//! user edits it; "Browse…" chooses another folder for it to go into. The default branch comes
//! from the `git.default_branch` setting. `.gitignore` templates and licenses come from GitHub,
//! so they are offered only while an account is signed in (the lists are fetched once per run),
//! in pickers that filter as you type ([`TemplatePicker`]); otherwise the pickers say "None"
//! with a one-line note. "Publish to GitHub" is on when an account is signed in.
//!
//! Creating checks everything it can before touching the disk: a free repository name on
//! GitHub when publishing (shown on the name field), then the starter texts are fetched,
//! then `Repository::init` writes the files and makes the first commit on the default
//! branch, the folder is added (it becomes active) and the clone folder remembers its
//! parent. Publishing runs last, through the same path as the publish dialog.

use std::path::PathBuf;
use std::sync::Arc;

use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, Styled as _, Subscription, Task, Window,
    div, prelude::FluentBuilder as _,
};
use lycoris_git::{InitError, InitRequest, Repository};
use lycoris_github::{ApiError, Client, NewRepo, Owner};
use lycoris_state::NewNotice;
use lycoris_theme::ActiveTheme as _;
use lycoris_ui::{
    Button, CheckState, Checkbox, Dialog, DialogWidth, Segmented, Select, StyledExt as _, Surface,
    TextInput, TextInputEvent, Toggle,
};

use super::clone_dialog::field_label;
use super::folders;
use super::template_picker::{TemplatePicker, TemplatePickerEvent};
use super::templates::{self, StarterChoice, StarterLists};
use super::{close_if_showing, is_showing, publish_dialog};
use crate::navigation::in_main_window;
use crate::notices::post;
use crate::shell::close_dialog;
use crate::{AppState, Shell};

/// The host new repositories are published to.
const GITHUB: &str = "github.com";

/// The first commit's message.
const FIRST_COMMIT: &str = "Initial commit";

/// Opens the create dialog in the clone folder.
pub(crate) fn open(cx: &mut App) {
    open_with(None, cx);
}

/// Opens the create dialog for the existing folder `path` ("Create a repository here").
pub(crate) fn open_in(path: PathBuf, cx: &mut App) {
    open_with(Some(path), cx);
}

fn open_with(path: Option<PathBuf>, cx: &mut App) {
    in_main_window(cx, move |window, cx| {
        Shell::open_dialog(window, cx, |window, cx| CreateDialog::new(path, window, cx));
    });
}

/// Where the starter lists stand.
#[derive(Clone, Debug)]
enum Starters {
    /// Nobody is signed in: only "None".
    SignedOut,
    /// Being fetched.
    Loading,
    /// Fetched.
    Ready(Arc<StarterLists>),
    /// Fetching failed; only "None", with the reason.
    Failed(SharedString),
}

/// The create dialog.
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent form state: the README box, publishing, visibility, a typed path"
)]
pub struct CreateDialog {
    name: Entity<TextInput>,
    description: Entity<TextInput>,
    path: Entity<TextInput>,
    branch: Entity<TextInput>,
    /// The user typed a location: stop deriving it from the name.
    path_edited: bool,
    /// The folder "Browse…" chose to create in, instead of the clone folder.
    parent: Option<PathBuf>,
    readme: bool,
    /// Index into the gitignore list (0 is "None").
    gitignore: usize,
    /// Index into the license list (0 is "None").
    license: usize,
    /// The `.gitignore` template picker, filtered as you type.
    gitignore_picker: Entity<TemplatePicker>,
    /// The license picker, filtered as you type.
    license_picker: Entity<TemplatePicker>,
    client: Option<Client>,
    starters: Starters,
    publish: bool,
    owners: Vec<Owner>,
    owner: usize,
    private: bool,
    creating: bool,
    error: Option<SharedString>,
    lists_task: Option<Task<()>>,
    owners_task: Option<Task<()>>,
    browse: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl std::fmt::Debug for CreateDialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreateDialog")
            .field("readme", &self.readme)
            .field("publish", &self.publish)
            .field("creating", &self.creating)
            .finish_non_exhaustive()
    }
}

impl CreateDialog {
    /// A dialog for a new repository in the clone folder, or in `folder` when given.
    pub fn new(folder: Option<PathBuf>, window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let state = AppState::global(cx);
        let default_branch = state
            .settings
            .read(cx)
            .settings()
            .git
            .default_branch
            .clone();
        let client = state.session.read(cx).client_for(GITHUB);
        let name_text = folder
            .as_deref()
            .and_then(|folder| folder.file_name())
            .map_or_default(|name| name.to_string_lossy().into_owned());
        let name = cx.new(|cx| {
            TextInput::new(window, cx)
                .surface(Surface::Raised)
                .placeholder("my-project")
                .with_text(&name_text)
        });
        let description = cx.new(|cx| {
            TextInput::new(window, cx)
                .surface(Surface::Raised)
                .placeholder("Optional")
        });
        let path = cx.new(|cx| TextInput::new(window, cx).surface(Surface::Raised));
        let branch = cx.new(|cx| {
            TextInput::new(window, cx)
                .surface(Surface::Raised)
                .with_text(&default_branch)
        });
        let gitignore_picker = cx.new(|cx| {
            TemplatePicker::new("create-gitignore", "None", "Filter templates", window, cx)
        });
        let license_picker = cx
            .new(|cx| TemplatePicker::new("create-license", "None", "Filter licenses", window, cx));
        let subscriptions = vec![
            cx.subscribe(&gitignore_picker, |dialog, _, event, cx| match event {
                TemplatePickerEvent::Chose(index) => dialog.set_gitignore(*index, cx),
            }),
            cx.subscribe(&license_picker, |dialog, _, event, cx| match event {
                TemplatePickerEvent::Chose(index) => dialog.set_license(*index, cx),
            }),
            cx.subscribe_in(&name, window, Self::on_name_event),
            cx.subscribe_in(&path, window, Self::on_path_event),
            cx.subscribe_in(&description, window, Self::on_other_event),
            cx.subscribe_in(&branch, window, Self::on_other_event),
        ];
        let mut dialog = CreateDialog {
            name,
            description,
            path,
            branch,
            path_edited: folder.is_some(),
            parent: None,
            readme: true,
            gitignore: 0,
            license: 0,
            gitignore_picker,
            license_picker,
            publish: client.is_some(),
            starters: if client.is_some() {
                Starters::Loading
            } else {
                Starters::SignedOut
            },
            client,
            owners: Vec::new(),
            owner: 0,
            private: true,
            creating: false,
            error: None,
            lists_task: None,
            owners_task: None,
            browse: None,
            _subscriptions: subscriptions,
        };
        if let Some(folder) = folder {
            dialog.set_path_text(&folder, cx);
        } else {
            dialog.suggest_path(cx);
        }
        dialog.update_pickers(cx);
        dialog.load_lists(cx);
        dialog
    }

    /// The name field.
    pub fn name_input(&self) -> &Entity<TextInput> {
        &self.name
    }

    /// The location field (the new repository's folder).
    pub fn path_input(&self) -> &Entity<TextInput> {
        &self.path
    }

    /// The default branch field.
    pub fn branch_input(&self) -> &Entity<TextInput> {
        &self.branch
    }

    /// Whether publishing is on.
    pub fn publishes(&self) -> bool {
        self.publish
    }

    /// The `.gitignore` templates and licenses offered (each list starts with "None" in the
    /// select); empty while signed out or loading.
    pub fn starter_options(&self) -> (Vec<String>, Vec<String>) {
        match &self.starters {
            Starters::Ready(lists) => (
                lists.gitignore.clone(),
                lists
                    .licenses
                    .iter()
                    .map(|license| license.key.clone())
                    .collect(),
            ),
            Starters::SignedOut | Starters::Loading | Starters::Failed(_) => {
                (Vec::new(), Vec::new())
            }
        }
    }

    /// Whether Create can run: a name, a location and a branch, and nothing running.
    pub fn can_create(&self, cx: &App) -> bool {
        !self.creating
            && !self.name.read(cx).text().trim().is_empty()
            && !self.path.read(cx).text().trim().is_empty()
            && !self.branch.read(cx).text().trim().is_empty()
            && (!self.publish || !self.owners.is_empty())
    }

    /// Turns the README on or off.
    pub fn set_readme(&mut self, readme: bool, cx: &mut Context<'_, Self>) {
        self.readme = readme;
        cx.notify();
    }

    /// Turns publishing on or off.
    pub fn set_publish(&mut self, publish: bool, cx: &mut Context<'_, Self>) {
        self.publish = publish && self.client.is_some();
        cx.notify();
    }

    /// Chooses the `.gitignore` template at `index` of the list (0 is "None").
    pub fn set_gitignore(&mut self, index: usize, cx: &mut Context<'_, Self>) {
        self.gitignore = index;
        self.gitignore_picker
            .update(cx, |picker, cx| picker.set_selected(index, cx));
        cx.notify();
    }

    /// Chooses the license at `index` of the list (0 is "None").
    pub fn set_license(&mut self, index: usize, cx: &mut Context<'_, Self>) {
        self.license = index;
        self.license_picker
            .update(cx, |picker, cx| picker.set_selected(index, cx));
        cx.notify();
    }

    /// The `.gitignore` template picker.
    pub fn gitignore_picker(&self) -> &Entity<TemplatePicker> {
        &self.gitignore_picker
    }

    /// The license picker.
    pub fn license_picker(&self) -> &Entity<TemplatePicker> {
        &self.license_picker
    }

    /// Gives the pickers the lists as they now stand; they stay disabled until the lists are
    /// ready.
    fn update_pickers(&mut self, cx: &mut Context<'_, Self>) {
        let (gitignore, licenses): (Vec<SharedString>, Vec<SharedString>) = match &self.starters {
            Starters::Ready(lists) => (
                lists
                    .gitignore
                    .iter()
                    .cloned()
                    .map(SharedString::from)
                    .collect(),
                lists
                    .licenses
                    .iter()
                    .map(|license| SharedString::from(license.name.clone()))
                    .collect(),
            ),
            Starters::SignedOut | Starters::Loading | Starters::Failed(_) => {
                (Vec::new(), Vec::new())
            }
        };
        let ready = matches!(self.starters, Starters::Ready(_));
        self.gitignore = 0;
        self.license = 0;
        for (picker, options) in [
            (self.gitignore_picker.clone(), gitignore),
            (self.license_picker.clone(), licenses),
        ] {
            picker.update(cx, |picker, cx| {
                picker.set_options(options, cx);
                picker.set_disabled(!ready, cx);
            });
        }
    }

    /// Fetches the starter lists and the owners when an account is signed in.
    fn load_lists(&mut self, cx: &mut Context<'_, Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let lists = templates::lists(client.clone(), cx);
        self.lists_task = Some(cx.spawn(async move |this, cx| {
            let result = lists.await;
            let _ = this.update(cx, |dialog, cx| {
                dialog.starters = match result {
                    Ok(lists) => Starters::Ready(lists),
                    Err(error) => {
                        Starters::Failed(format!("Couldn't load the templates: {error}").into())
                    }
                };
                dialog.update_pickers(cx);
                cx.notify();
            });
        }));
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

    /// What the user chose to start with.
    fn choice(&self, cx: &App) -> StarterChoice {
        let lists = match &self.starters {
            Starters::Ready(lists) => Some(lists),
            _ => None,
        };
        let gitignore = lists.and_then(|lists| {
            self.gitignore
                .checked_sub(1)
                .and_then(|index| lists.gitignore.get(index).cloned())
        });
        let license = lists.and_then(|lists| {
            self.license
                .checked_sub(1)
                .and_then(|index| lists.licenses.get(index).map(|license| license.key.clone()))
        });
        StarterChoice {
            name: self.name.read(cx).text().trim().to_owned(),
            description: self.description.read(cx).text().trim().to_owned(),
            readme: self.readme,
            gitignore,
            license,
            holder: None,
        }
    }

    /// Creates the repository, then publishes it when asked.
    ///
    /// Closing the dialog before anything is written stops it. Once `git init` runs, the rest
    /// (listing the repository, publishing it) finishes even if the dialog closes, and what
    /// goes wrong then arrives as a notice.
    pub fn create(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) {
        if !self.can_create(cx) {
            return;
        }
        let mut choice = self.choice(cx);
        let dest = folders::destination(self.path.read(cx).text(), cx);
        let branch = self.branch.read(cx).text().trim().to_owned();
        let publish = self
            .publish
            .then(|| self.owners.get(self.owner).cloned())
            .flatten();
        let private = self.private;
        let client = self.client.clone();
        let state = AppState::global(cx);
        let workspace = state.workspace.clone();
        let env = state.workspace.read(cx).services().options.env.clone();
        let holder_env = env.clone();
        self.creating = true;
        self.error = None;
        self.name.update(cx, |name, cx| name.set_error(None, cx));
        self.path.update(cx, |path, cx| path.set_error(None, cx));
        cx.notify();
        let dialog = cx.entity_id();
        cx.spawn(async move |this, cx| {
            // The name must be free on GitHub before anything is written.
            if let (Some(owner), Some(client)) = (&publish, &client) {
                match client.repo(&owner.login, &choice.name, None).await {
                    Ok(lycoris_github::Fetched::Fresh { value, .. })
                        if value.full_name.name.eq_ignore_ascii_case(&choice.name) =>
                    {
                        let message = format!(
                            "{} already has a repository named {}",
                            owner.login, choice.name
                        );
                        this.update(cx, |dialog, cx| dialog.failed_on_name(message, cx))
                            .ok();
                        return;
                    }
                    Ok(_) | Err(ApiError::NotFound) => {}
                    Err(error) => {
                        let message = format!("Couldn't check the name on GitHub: {error}");
                        this.update(cx, |dialog, cx| dialog.failed(message, cx))
                            .ok();
                        return;
                    }
                }
            }
            // The license names the commit identity as its holder.
            if choice.license.is_some() {
                choice.holder = cx
                    .background_spawn(async move {
                        lycoris_git::config_get_global("user.name", &holder_env)
                            .ok()
                            .flatten()
                    })
                    .await;
            }
            let files = match templates::files(&choice, client.as_ref()).await {
                Ok(files) => files,
                Err(error) => {
                    let message = format!("Couldn't fetch the starter files: {error}");
                    this.update(cx, |dialog, cx| dialog.failed(message, cx))
                        .ok();
                    return;
                }
            };
            // Nothing is written yet: a dialog closed by now means the user changed their mind.
            if !cx.update(|cx| is_showing(dialog, cx)) {
                return;
            }
            let first_commit =
                (!files.is_empty() || publish.is_some()).then(|| FIRST_COMMIT.to_owned());
            let request = InitRequest {
                default_branch: branch.clone(),
                files,
                first_commit,
            };
            let init_dest = dest.clone();
            let init = cx
                .background_spawn(
                    async move { Repository::init(&init_dest, &request, &env).map(drop) },
                )
                .await;
            match init {
                Ok(()) => {}
                Err(InitError::FirstCommit { .. }) => {
                    // The repository exists with its files staged: list it and say so.
                    cx.update(|cx| {
                        close_if_showing(dialog, cx);
                        super::add_path(dest, cx);
                        post(
                            NewNotice::error(
                                "Created the repository, but the first commit was not made",
                            )
                            .detail(
                                "The files are staged. A commit hook or signing may have \
                                 refused it.",
                            ),
                            cx,
                        );
                    });
                    return;
                }
                Err(error) => {
                    cx.update(|cx| {
                        if is_showing(dialog, cx) {
                            this.update(cx, |dialog, cx| dialog.init_failed(&error, cx))
                                .ok();
                        } else {
                            post(
                                NewNotice::error("Couldn't create the repository")
                                    .caused_by(&error),
                                cx,
                            );
                        }
                    });
                    return;
                }
            }
            let added = workspace
                .update(cx, |workspace, cx| workspace.add(dest.clone(), cx))
                .await;
            let added = match added {
                Ok(added) => added,
                Err(error) => {
                    cx.update(|cx| {
                        close_if_showing(dialog, cx);
                        post(
                            NewNotice::error("Created the repository, but couldn't open it")
                                .caused_by(&error),
                            cx,
                        );
                    });
                    return;
                }
            };
            cx.update(|cx| {
                if let Some(parent) = dest.parent() {
                    folders::remember_clone_folder(parent, cx);
                }
                close_if_showing(dialog, cx);
            });
            let Some(owner) = publish else {
                return;
            };
            let repo = NewRepo {
                name: choice.name.clone(),
                description: Some(choice.description.clone()).filter(|text| !text.is_empty()),
                private,
            };
            cx.update(|cx| publish_dialog::publish_new(added.id, owner, repo, branch, cx));
        })
        .detach();
    }

    fn failed(&mut self, message: String, cx: &mut Context<'_, Self>) {
        self.creating = false;
        self.error = Some(message.into());
        cx.notify();
    }

    fn failed_on_name(&mut self, message: String, cx: &mut Context<'_, Self>) {
        self.creating = false;
        self.name
            .update(cx, |name, cx| name.set_error(Some(message.into()), cx));
        cx.notify();
    }

    /// Shows why `git init` refused, on the field it concerns.
    fn init_failed(&mut self, error: &InitError, cx: &mut Context<'_, Self>) {
        self.creating = false;
        let message: SharedString = capitalised(&error.to_string()).into();
        match error {
            InitError::AlreadyARepository { .. }
            | InitError::FileExists { .. }
            | InitError::Io { .. } => {
                self.path
                    .update(cx, |path, cx| path.set_error(Some(message), cx));
            }
            InitError::InvalidBranchName { .. } => {
                self.branch
                    .update(cx, |branch, cx| branch.set_error(Some(message), cx));
            }
            InitError::FirstCommit { .. }
            | InitError::InvalidFilePath { .. }
            | InitError::Open(_)
            | InitError::Git(_) => self.error = Some(message),
        }
        cx.notify();
    }

    /// Fills the location from the name unless the user edited it.
    fn suggest_path(&mut self, cx: &mut Context<'_, Self>) {
        if self.path_edited {
            return;
        }
        let name = self.name.read(cx).text().trim().to_owned();
        let folder = self
            .parent
            .clone()
            .unwrap_or_else(|| folders::clone_folder(cx));
        let dest = if name.is_empty() {
            folder
        } else {
            folder.join(name)
        };
        self.set_path_text(&dest, cx);
    }

    fn set_path_text(&mut self, dest: &std::path::Path, cx: &mut Context<'_, Self>) {
        let shown = folders::home_dir(cx).map_or_else(
            || dest.display().to_string(),
            |home| folders::shown_path(dest, &home),
        );
        self.path.update(cx, |path, cx| path.set_text(&shown, cx));
    }

    fn browse(&mut self, cx: &mut Context<'_, Self>) {
        let answer = cx.prompt_for_paths(super::add::folder_prompt("Choose where to create it"));
        self.browse = Some(cx.spawn(async move |this, cx| {
            let Some(parent) = super::add::chosen_folder(answer.await, cx) else {
                return;
            };
            let _ = this.update(cx, |dialog, cx| {
                // Named now or later, the repository goes below the chosen folder.
                dialog.parent = Some(parent);
                dialog.path_edited = false;
                dialog.suggest_path(cx);
                dialog.path.update(cx, |path, cx| path.set_error(None, cx));
                cx.notify();
            });
        }));
    }

    // The field handlers below only follow edits: Enter and Esc in a field reach the
    // `Dialog`, which creates or closes.

    fn on_name_event(
        &mut self,
        _: &Entity<TextInput>,
        event: &TextInputEvent,
        _: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if let TextInputEvent::Changed = event {
            self.name.update(cx, |name, cx| name.set_error(None, cx));
            self.suggest_path(cx);
            cx.notify();
        }
    }

    fn on_path_event(
        &mut self,
        _: &Entity<TextInput>,
        event: &TextInputEvent,
        _: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if let TextInputEvent::Changed = event {
            self.path_edited = true;
            self.path.update(cx, |path, cx| path.set_error(None, cx));
            cx.notify();
        }
    }

    /// Clears the error of an optional field once it is edited. (A subscription handler, so
    /// it takes the dialog without using it.)
    fn on_other_event(
        _: &mut Self,
        input: &Entity<TextInput>,
        event: &TextInputEvent,
        _: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if let TextInputEvent::Changed = event {
            input.update(cx, |input, cx| input.set_error(None, cx));
            cx.notify();
        }
    }

    fn render_starters(&self, cx: &mut Context<'_, Self>) -> gpui::AnyElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = &theme.typography;
        let note: Option<SharedString> = match &self.starters {
            Starters::Ready(_) => None,
            Starters::Loading => Some("Loading templates…".into()),
            Starters::SignedOut => {
                Some("Sign in to GitHub to choose a .gitignore template and a license.".into())
            }
            Starters::Failed(message) => Some(message.clone()),
        };
        let gitignore = self.gitignore_picker.clone();
        let license = self.license_picker.clone();
        div()
            .flex()
            .flex_col()
            .gap_1p5()
            .child(
                div()
                    .flex()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .gap_1p5()
                            .child(field_label(".gitignore", cx))
                            .child(gitignore),
                    )
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .gap_1p5()
                            .child(field_label("License", cx))
                            .child(license),
                    ),
            )
            .children(note.map(|note| {
                div()
                    .debug_selector(|| "create-starters-note".into())
                    .type_style(typography.sm())
                    .text_color(colors.text_tertiary)
                    .child(note)
            }))
            .into_any_element()
    }

    fn render_publish(&self, cx: &mut Context<'_, Self>) -> gpui::AnyElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = &theme.typography;
        let signed_in = self.client.is_some();
        let entity = cx.entity().downgrade();
        let toggle = {
            let entity = entity.clone();
            Toggle::new("create-publish", self.publish)
                .label("Publish to GitHub")
                .disabled(!signed_in)
                .on_change(move |on, _, cx| {
                    entity
                        .update(cx, |dialog, cx| dialog.set_publish(on, cx))
                        .ok();
                })
        };
        let owners = {
            let entity = entity.clone();
            self.owners
                .iter()
                .map(|owner| owner.login.clone())
                .fold(
                    Select::new("create-owner").surface(Surface::Raised),
                    Select::option,
                )
                .selected((!self.owners.is_empty()).then_some(self.owner))
                .placeholder("Loading…")
                .on_select(move |index, _, cx| {
                    entity
                        .update(cx, |dialog, cx| {
                            dialog.owner = index;
                            cx.notify();
                        })
                        .ok();
                })
        };
        let visibility = Segmented::new("create-visibility")
            .surface(Surface::Raised)
            .segment("Private")
            .segment("Public")
            .selected(usize::from(!self.private))
            .on_select(move |index, _, cx| {
                entity
                    .update(cx, |dialog, cx| {
                        dialog.private = index == 0;
                        cx.notify();
                    })
                    .ok();
            });
        div()
            .flex()
            .flex_col()
            .gap_2()
            .pt_2()
            .border_t_1()
            .border_color(colors.border_subtle)
            .child(toggle)
            .when(!signed_in, |section| {
                section.child(
                    div()
                        .type_style(typography.sm())
                        .text_color(colors.text_tertiary)
                        .child("Sign in to GitHub to publish it now, or publish it later."),
                )
            })
            .when(self.publish, |section| {
                section.child(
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
                        .child(visibility),
                )
            })
            .into_any_element()
    }
}

/// `text` with its first letter in upper case, for engine errors shown as sentences.
fn capitalised(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

impl Focusable for CreateDialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.name.focus_handle(cx)
    }
}

impl Render for CreateDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let starters = self.render_starters(cx);
        let publish = self.render_publish(cx);
        let (colors, small) = {
            let theme = cx.theme();
            (theme.colors, theme.typography.sm())
        };
        let can_create = self.can_create(cx);
        let readme = self.readme;
        let entity = cx.entity().downgrade();
        let on_readme = entity.clone();
        let error = self.error.clone();
        let label = if self.publish {
            "Create and publish"
        } else {
            "Create repository"
        };
        Dialog::new("create-dialog", "Create a new repository")
            .width(DialogWidth::Md)
            .on_confirm(move |window, cx| {
                entity
                    .update(cx, |dialog, cx| dialog.create(window, cx))
                    .ok();
            })
            .on_cancel(close_dialog)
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
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(field_label("Local path", cx))
                    .child(
                        div()
                            .flex()
                            .items_start()
                            .gap_2()
                            .child(div().flex_1().child(self.path.clone()))
                            .child(
                                Button::new("create-browse", "Browse…")
                                    .on_click(cx.listener(|dialog, _, _, cx| dialog.browse(cx))),
                            ),
                    ),
            )
            .child(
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
                            .child(field_label("Default branch", cx))
                            .child(self.branch.clone()),
                    )
                    .child(
                        div().flex_1().pb_1p5().child(
                            Checkbox::new("create-readme", CheckState::from(readme))
                                .label("Initialise with a README")
                                .on_change(move |state, _, cx| {
                                    on_readme
                                        .update(cx, |dialog, cx| {
                                            dialog.set_readme(state == CheckState::Checked, cx);
                                        })
                                        .ok();
                                }),
                        ),
                    ),
            )
            .child(starters)
            .child(publish)
            .children(error.map(|error| {
                div()
                    .debug_selector(|| "create-error".into())
                    .type_style(small)
                    .text_color(colors.danger)
                    .child(error)
            }))
            .footer(
                Button::new("create-cancel", "Cancel")
                    .ghost()
                    .on_click(|_, window, cx| {
                        close_dialog(window, cx);
                    }),
            )
            .footer(
                Button::new("create-confirm", label)
                    .primary()
                    .loading(self.creating)
                    .disabled(!can_create)
                    .on_click(cx.listener(|dialog, _, window, cx| dialog.create(window, cx))),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_errors_read_as_sentences() {
        assert_eq!(capitalised("cannot write /x"), "Cannot write /x");
        assert_eq!(capitalised(""), "");
    }
}
