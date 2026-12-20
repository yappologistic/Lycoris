//! Create a repository from a template: choose one of your template repositories,
//! name the new repository, and it is created on GitHub and cloned.
//!
//! # What it asks GitHub
//!
//! The templates and the possible owners are one read
//! ([`Client::template_repositories`](lycoris_github::Client::template_repositories)) when
//! the dialog first opens for an account, kept for the rest of the run; "Create" is one
//! mutation. Nothing else is requested, and typing asks nothing.
//!
//! # After creating
//!
//! GitHub fills the new repository in the background, and how long that takes depends on
//! the template: a clone made before the first commit arrived would check out nothing and
//! say nothing. So the clone does not start on a timer. The dialog asks the new repository
//! for its branches (`git ls-remote --heads` with the account's credentials, which costs no
//! API rate limit) after each of [`READY_WAITS`] (0.5 s, 1 s, 2 s, doubling, about 30 s in
//! all) and clones as soon as one is listed. A repository that still lists none after the
//! last wait is cloned anyway, with a notice that says it was empty.
//!
//! The clone goes through the same path as every clone ([`Clones`]): into the clone folder
//! (the dialog names it), with progress in the clone dialog and the task centre, and the
//! repository added to the list when it ends.
//!
//! # Threading
//!
//! Both requests are the session client's futures; the dialog keeps each task in a field.
//! Creating finishes even when the dialog closes meanwhile (half of it would leave a
//! repository on GitHub that nothing cloned); the clone then starts all the same.

use std::collections::HashMap;
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable, Global, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, Styled as _, Subscription, Task, Window,
    div,
};
use lycoris_git::{Interrupt, remote_has_branches};
use lycoris_github::{
    Client, CreatedFromTemplate, NewFromTemplate, TemplateOwner, TemplateRepositories,
    TemplateRepository, TemplateVisibility,
};
use lycoris_state::NewNotice;
use lycoris_store::AccountKey;
use lycoris_theme::ActiveTheme as _;
use lycoris_ui::{
    Button, CheckState, Checkbox, Dialog, DialogWidth, Segmented, Select, StyledExt as _, Surface,
    TextInput, TextInputEvent,
};

use super::clone_dialog::{self, field_label};
use super::cloning::{self, CloneRequest, Clones};
use super::{clone_folder, home_dir, is_showing, shown_path};
use crate::navigation::in_main_window;
use crate::notices::post;
use crate::shell::close_dialog;
use crate::{AppState, Shell};

/// The host templates are read from and repositories created on.
const GITHUB: &str = "github.com";

/// The waits before each look at a repository GitHub just created, to see whether its first
/// commit has arrived: half a second, then doubling, 30 s in all. The clone starts after the
/// first look that finds a branch, or after the last one whatever it finds.
pub const READY_WAITS: [Duration; 6] = [
    Duration::from_millis(500),
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(8),
    Duration::from_millis(14_500),
];

/// What the notice says when the new repository never listed a branch.
pub const STILL_EMPTY: &str = "is still empty on GitHub";

/// Each account's templates and owners, read once per run.
#[derive(Default)]
struct Cache(HashMap<AccountKey, TemplateRepositories>);

impl Global for Cache {}

/// Opens the dialog, or says that it needs a signed-in account.
pub(crate) fn open(cx: &mut App) {
    if AppState::global(cx)
        .session
        .read(cx)
        .client_for(GITHUB)
        .is_none()
    {
        post(
            NewNotice::info("Sign in to GitHub to create a repository from a template"),
            cx,
        );
        return;
    }
    in_main_window(cx, |window, cx| {
        Shell::open_dialog(window, cx, TemplateDialog::new);
    });
}

/// The "New repository from template" dialog.
pub struct TemplateDialog {
    focus_handle: FocusHandle,
    client: Option<Client>,
    account: Option<AccountKey>,
    /// `None` until the list is read.
    available: Option<TemplateRepositories>,
    template: usize,
    owner: usize,
    name: Entity<TextInput>,
    description: Entity<TextInput>,
    private: bool,
    all_branches: bool,
    error: Option<SharedString>,
    creating: bool,
    loading: Option<Task<()>>,
    _subscription: Subscription,
}

impl std::fmt::Debug for TemplateDialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TemplateDialog")
            .field("template", &self.template)
            .field("owner", &self.owner)
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

impl TemplateDialog {
    fn new(window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let session = AppState::global(cx).session.read(cx);
        let client = session.client_for(GITHUB);
        let account = session
            .account_for_host(GITHUB)
            .map(|account| account.key.clone());
        let field = |placeholder: &'static str, window: &mut Window, cx: &mut Context<'_, Self>| {
            cx.new(|cx| {
                TextInput::new(window, cx)
                    .surface(Surface::Raised)
                    .placeholder(placeholder)
            })
        };
        let name = field("Repository name", window, cx);
        let description = field("Description (optional)", window, cx);
        let subscription = cx.subscribe(&name, |this, _, event: &TextInputEvent, cx| {
            if *event == TextInputEvent::Changed && this.error.take().is_some() {
                cx.notify();
            }
        });
        let cached = account
            .as_ref()
            .and_then(|account| cx.try_global::<Cache>()?.0.get(account).cloned());
        let mut dialog = TemplateDialog {
            focus_handle: cx.focus_handle(),
            client,
            account,
            available: cached,
            template: 0,
            owner: 0,
            name,
            description,
            private: true,
            all_branches: false,
            error: None,
            creating: false,
            loading: None,
            _subscription: subscription,
        };
        if dialog.available.is_none() {
            dialog.load(cx);
        }
        dialog
    }

    /// Reads the templates and owners once; the answer is kept for the run.
    fn load(&mut self, cx: &mut Context<'_, Self>) {
        let (Some(client), Some(account)) = (self.client.clone(), self.account.clone()) else {
            return;
        };
        self.loading = Some(cx.spawn(async move |this, cx| {
            let read = client.template_repositories().await;
            cx.update(|cx| {
                if let Ok(available) = &read {
                    cx.default_global::<Cache>()
                        .0
                        .insert(account, available.clone());
                }
            });
            this.update(cx, |this, cx| {
                this.loading = None;
                match read {
                    Ok(available) => this.available = Some(available),
                    Err(error) => {
                        this.error = Some(format!("Couldn't list your templates: {error}").into());
                    }
                }
                cx.notify();
            })
            .ok();
        }));
    }

    /// The templates, once read.
    pub fn templates(&self) -> &[TemplateRepository] {
        self.available
            .as_ref()
            .map_or(&[], |available| available.templates.as_slice())
    }

    /// Who may own the new repository, once read.
    pub fn owners(&self) -> &[TemplateOwner] {
        self.available
            .as_ref()
            .map_or(&[], |available| available.owners.as_slice())
    }

    /// Whether the list is still being read.
    pub fn is_loading(&self) -> bool {
        self.loading.is_some()
    }

    /// What went wrong, if anything.
    pub fn error(&self) -> Option<&SharedString> {
        self.error.as_ref()
    }

    /// The name field.
    pub fn name_field(&self) -> &Entity<TextInput> {
        &self.name
    }

    /// The description field.
    pub fn description_field(&self) -> &Entity<TextInput> {
        &self.description
    }

    /// Chooses the template at `index` of [`Self::templates`].
    pub fn set_template(&mut self, index: usize, cx: &mut Context<'_, Self>) {
        self.template = index;
        cx.notify();
    }

    /// Chooses the owner at `index` of [`Self::owners`].
    pub fn set_owner(&mut self, index: usize, cx: &mut Context<'_, Self>) {
        self.owner = index;
        cx.notify();
    }

    /// Makes the new repository private or public.
    pub fn set_private(&mut self, private: bool, cx: &mut Context<'_, Self>) {
        self.private = private;
        cx.notify();
    }

    /// Copies every branch of the template, or only its default branch.
    pub fn set_all_branches(&mut self, all: bool, cx: &mut Context<'_, Self>) {
        self.all_branches = all;
        cx.notify();
    }

    /// Whether "Create" can run: a template, an owner and a name, and nothing running.
    pub fn can_create(&self, cx: &App) -> bool {
        !self.creating
            && self.templates().get(self.template).is_some()
            && self.owners().get(self.owner).is_some()
            && !self.name.read(cx).text().trim().is_empty()
    }

    /// Why "Create and clone" is disabled, for its tooltip; `None` when it can be pressed or
    /// is busy creating.
    pub fn create_refusal(&self, cx: &App) -> Option<&'static str> {
        if self.creating {
            None
        } else if self.templates().get(self.template).is_none() {
            Some("Choose a template")
        } else if self.owners().get(self.owner).is_none() {
            Some("Choose an owner")
        } else if self.name.read(cx).text().trim().is_empty() {
            Some("Enter a repository name")
        } else {
            None
        }
    }

    /// "Clones into `<folder>`": where the new repository will be cloned, as the dialog says
    /// it under the name field (the clone folder, plus the name once one is typed).
    pub fn destination(&self, cx: &App) -> SharedString {
        let name = self.name.read(cx).text().trim().to_owned();
        let folder = clone_folder(cx).join(name);
        let shown = match home_dir(cx) {
            Some(home) => shown_path(&folder, &home),
            None => folder.display().to_string(),
        };
        format!("Clones into {shown}").into()
    }

    /// Creates the repository on GitHub and starts cloning it.
    pub fn create(&mut self, cx: &mut Context<'_, Self>) {
        if !self.can_create(cx) {
            return;
        }
        let (Some(client), Some(template), Some(owner)) = (
            self.client.clone(),
            self.templates().get(self.template).cloned(),
            self.owners().get(self.owner).cloned(),
        ) else {
            return;
        };
        let name = self.name.read(cx).text().trim().to_owned();
        if name.contains(char::is_whitespace) || name.contains('/') {
            self.error = Some("A repository name has no spaces or slashes".into());
            cx.notify();
            return;
        }
        let description = self.description.read(cx).text().trim().to_owned();
        let new = NewFromTemplate {
            template_id: template.id,
            owner_id: owner.id,
            name,
            description: (!description.is_empty()).then_some(description),
            visibility: if self.private {
                TemplateVisibility::Private
            } else {
                TemplateVisibility::Public
            },
            include_all_branches: self.all_branches,
        };
        self.creating = true;
        self.error = None;
        cx.notify();
        let dialog = cx.entity().downgrade();
        let dialog_id = cx.entity_id();
        // Detached on purpose: see the module documentation.
        cx.spawn(async move |_, cx| {
            let created = client.create_from_template(&new).await;
            match created {
                Ok(created) => {
                    let ready = wait_for_first_branch(clone_url(&created), cx).await;
                    cx.update(|cx| {
                        let showing = is_showing(dialog_id, cx);
                        if !ready {
                            post(
                                NewNotice::warning(format!(
                                    "{}/{} {STILL_EMPTY}",
                                    created.owner, created.name
                                ))
                                .detail(
                                    "GitHub hasn't finished copying the template. The clone \
                                     started anyway; pull once the files have arrived.",
                                ),
                                cx,
                            );
                        }
                        start_clone(&created, showing, cx);
                    });
                }
                Err(error) => {
                    let message = format!("Couldn't create the repository: {error}");
                    cx.update(|cx| {
                        let shown = dialog
                            .update(cx, |this, cx| {
                                this.creating = false;
                                this.error = Some(message.clone().into());
                                cx.notify();
                            })
                            .is_ok()
                            && is_showing(dialog_id, cx);
                        if !shown {
                            post(NewNotice::error(message), cx);
                        }
                    });
                }
            }
        })
        .detach();
    }
}

/// The URL git clones `created` from.
fn clone_url(created: &CreatedFromTemplate) -> String {
    format!("{}.git", created.url)
}

/// Waits until the repository at `url` lists a branch, looking after each of
/// [`READY_WAITS`]. `true` once it does, or when git cannot be asked at all (the clone then
/// reports why); `false` when it listed none to the end.
async fn wait_for_first_branch(url: String, cx: &mut gpui::AsyncApp) -> bool {
    for wait in READY_WAITS {
        cx.background_executor().timer(wait).await;
        let (access, runtime_dir, env) = cx.update(|cx| {
            let state = AppState::global(cx);
            (
                state.session.read(cx).git_access(),
                state
                    .runtime_dir()
                    .map_or_else(std::env::temp_dir, std::path::Path::to_path_buf),
                state.workspace.read(cx).services().options.env.clone(),
            )
        });
        let url = url.clone();
        let listed = cx
            .background_spawn(async move {
                // Kept alive until git exits: it answers git's credential questions.
                let net = access.network_env(&runtime_dir, &env)?;
                remote_has_branches(&url, &net.env, &Interrupt::new())
            })
            .await;
        match listed {
            Ok(true) => return true,
            Ok(false) => {}
            Err(error) => {
                tracing::debug!(%error, "couldn't ask the new repository for its branches");
                return true;
            }
        }
    }
    false
}

/// Starts cloning the repository GitHub just created into the clone folder. With
/// `show_progress` the clone dialog replaces the template dialog and shows it; otherwise it
/// runs in the background, where the task centre shows it.
fn start_clone(created: &CreatedFromTemplate, show_progress: bool, cx: &mut App) {
    let request = CloneRequest {
        name: format!("{}/{}", created.owner, created.name).into(),
        url: clone_url(created),
        dest: clone_folder(cx).join(&created.name),
        options: cloning::default_options(),
    };
    let clones = Clones::global(cx);
    if clones.read(cx).is_running() {
        post(
            NewNotice::info(format!("Created {} on GitHub", request.name))
                .detail("Another clone is running; clone the new repository when it ends."),
            cx,
        );
        return;
    }
    clones.update(cx, |clones, cx| {
        clones.start(request, cx);
        if !show_progress {
            clones.send_to_background(cx);
        }
    });
    if show_progress {
        clone_dialog::open(cx);
    }
}

impl Focusable for TemplateDialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.name.focus_handle(cx)
    }
}

impl Render for TemplateDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (colors, typography) = (theme.colors, theme.typography.clone());
        let entity = cx.entity().downgrade();
        let loaded = self.available.is_some();
        let templates = {
            let entity = entity.clone();
            self.templates()
                .iter()
                .map(|template| format!("{}/{}", template.owner, template.name))
                .fold(
                    Select::new("template-repository").surface(Surface::Raised),
                    Select::option,
                )
                .selected((!self.templates().is_empty()).then_some(self.template))
                .placeholder(if loaded {
                    "You have no template repositories"
                } else {
                    "Loading\u{2026}"
                })
                .disabled(self.templates().is_empty())
                .on_select(move |index, _, cx| {
                    entity
                        .update(cx, |dialog, cx| dialog.set_template(index, cx))
                        .ok();
                })
        };
        let owners = {
            let entity = entity.clone();
            self.owners()
                .iter()
                .map(|owner| owner.login.clone())
                .fold(
                    Select::new("template-owner").surface(Surface::Raised),
                    Select::option,
                )
                .selected((!self.owners().is_empty()).then_some(self.owner))
                .placeholder("Loading\u{2026}")
                .on_select(move |index, _, cx| {
                    entity
                        .update(cx, |dialog, cx| dialog.set_owner(index, cx))
                        .ok();
                })
        };
        let description = self
            .templates()
            .get(self.template)
            .and_then(|template| template.description.clone());
        let (on_private, on_branches, on_confirm) = (entity.clone(), entity.clone(), entity);
        let destination = self.destination(cx);
        let labelled = |label: &'static str, cx: &App| {
            div()
                .flex()
                .flex_col()
                .gap_1p5()
                .child(field_label(label, cx))
        };
        Dialog::new("template-dialog", "New repository from template")
            .width(DialogWidth::Sm)
            .on_confirm(move |_, cx| {
                on_confirm.update(cx, TemplateDialog::create).ok();
            })
            .on_cancel(close_dialog)
            .child(
                labelled("Template", cx)
                    .track_focus(&self.focus_handle)
                    .child(templates)
                    .children(description.map(|description| {
                        div()
                            .type_style(typography.sm())
                            .text_color(colors.text_tertiary)
                            .child(description)
                    })),
            )
            .child(
                div()
                    .flex()
                    .items_end()
                    .gap_3()
                    .child(labelled("Owner", cx).flex_1().child(owners))
                    .child(
                        Segmented::new("template-visibility")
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
                labelled("Name", cx).child(self.name.clone()).child(
                    div()
                        .debug_selector(|| "template-destination".into())
                        .type_style(typography.sm())
                        .text_color(colors.text_tertiary)
                        .child(destination),
                ),
            )
            .child(labelled("Description", cx).child(self.description.clone()))
            .child(
                Checkbox::new(
                    "template-all-branches",
                    if self.all_branches {
                        CheckState::Checked
                    } else {
                        CheckState::Unchecked
                    },
                )
                .label("Include all branches, not only the default one")
                .on_change(move |state, _, cx| {
                    on_branches
                        .update(cx, |dialog, cx| {
                            dialog.set_all_branches(state == CheckState::Checked, cx);
                        })
                        .ok();
                }),
            )
            .children(self.error.clone().map(|error| {
                div()
                    .debug_selector(|| "template-error".into())
                    .type_style(typography.sm())
                    .text_color(colors.danger)
                    .child(error)
            }))
            .footer(
                Button::new("template-cancel", "Cancel")
                    .ghost()
                    .on_click(|_, window, cx| close_dialog(window, cx)),
            )
            .footer(
                Button::new("template-create", "Create and clone")
                    .primary()
                    .loading(self.creating)
                    .disabled(!self.can_create(cx))
                    .when_some(self.create_refusal(cx), |button, reason| {
                        button.tooltip(reason, None)
                    })
                    .on_click(cx.listener(|dialog, _, _, cx| dialog.create(cx))),
            )
    }
}
