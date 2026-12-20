//! The first-run screen: what the sheet holds while no repository is
//! added. A top-left column, 72 px from the sheet's edges, with three numbered steps:
//!
//! 1. **Sign in to GitHub**: "Sign in with browser" ([`SignIn`]; github.com always offers it,
//!    with Lycoris's own OAuth App unless `settings.toml` names another) or "Use local
//!    repositories only". Once signed in (or skipped) the step collapses to one line with
//!    "Change".
//! 2. **Check your commit identity**: name and email from `git config --global`, written
//!    back when a field loses focus ([`identity`]).
//! 3. **Add a repository**: clone, add a local folder or create one, each under the name the
//!    palette and menus use ([`repositories::names`]) and with its keycaps, enabled once the
//!    identity is complete. Signed in, "Your repositories" lists the six most recently
//!    pushed, each cloned with one click into the clone folder.
//!
//! A folder dropped anywhere on the window is added like "Add local repository…" (the shell
//! handles it). When git is missing or older than Lycoris supports, the column explains that
//! instead of showing the steps. The shell draws the app-wide banners (a database that could
//! not be opened, no keyring) above it. The status bar shows who is signed in and which git runs ([`status`]).

mod identity;

use chrono::Utc;
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, div,
    prelude::FluentBuilder as _,
};
use lycoris_assets::IconName;
use lycoris_state::{AccountStatus, RepoList};
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::{Button, Icon, StyledExt as _};

use crate::accounts::SignIn;
use crate::repositories::cloning::{CloneRequest, Clones};
use crate::repositories::git_check::{GitCheck, GitFound, blocking_message};
use crate::repositories::{self, AddLocal, Clone, Create, repo_list_view};
use crate::shell::ScreenStatus;
use crate::{AppState, keymap};
use identity::{Identity, IdentityChanged, IdentityState};

/// How many of your repositories step 3 lists.
const YOUR_REPOSITORIES: usize = 6;

/// The host whose repositories step 3 lists.
const GITHUB: &str = "github.com";

/// A row of step 3: its element id, the command's name, where the repository comes from,
/// its icon and the action it dispatches.
type AddRow = (
    &'static str,
    &'static str,
    &'static str,
    IconName,
    Box<dyn gpui::Action>,
);

/// The line under the title.
const INTRO: &str = "Three steps. Everything here can be changed later in Settings.";

/// Step 2's hint while the global configuration is read.
const READING: &str = "Reading your git configuration…";

/// Step 2's hint when the global configuration has no identity.
const NOT_FOUND: &str =
    "Commits need a name and an email. They are saved in your global git configuration.";

/// The first-run sheet.
pub struct FirstRun {
    focus_handle: FocusHandle,
    identity: Entity<Identity>,
    /// "Use local repositories only" was chosen.
    local_only: bool,
    /// The signed-in account's repositories, once signed in.
    your_repositories: Option<Entity<RepoList>>,
    subscriptions: Vec<Subscription>,
}

impl FirstRun {
    /// Creates the screen.
    pub fn new(window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let identity = cx.new(|cx| Identity::new(window, cx));
        let session = AppState::global(cx).session.clone();
        let check = GitCheck::global(cx);
        let subscriptions = vec![
            cx.observe(&session, |first_run, _, cx| first_run.session_changed(cx)),
            cx.observe(&check, |_, _, cx| cx.notify()),
            cx.observe(&identity, |_, _, cx| cx.notify()),
            cx.subscribe(&identity, |_, _, _: &IdentityChanged, cx| cx.notify()),
        ];
        let mut first_run = Self {
            focus_handle: cx.focus_handle(),
            identity,
            local_only: false,
            your_repositories: None,
            subscriptions,
        };
        first_run.session_changed(cx);
        first_run
    }

    /// The login of the first signed-in account.
    fn signed_in_as(cx: &App) -> Option<SharedString> {
        AppState::global(cx)
            .session
            .read(cx)
            .accounts()
            .into_iter()
            .find(|account| account.status == AccountStatus::Active)
            .map(|account| account.key.login.clone().into())
    }

    /// Forgets the repository list when the account signs out.
    fn session_changed(&mut self, cx: &mut Context<'_, Self>) {
        if !Self::signed_in_to_github(cx) {
            self.your_repositories = None;
        }
        cx.notify();
    }

    fn signed_in_to_github(cx: &App) -> bool {
        AppState::global(cx)
            .session
            .read(cx)
            .client_for(GITHUB)
            .is_some()
    }

    /// The account's repositories, fetched the first time step 3 shows them (the screen is
    /// built with every window, but only fetches once someone sees it).
    fn your_repositories(&mut self, cx: &mut Context<'_, Self>) -> Option<Entity<RepoList>> {
        if self.your_repositories.is_none() && Self::signed_in_to_github(cx) {
            let list = repo_list_view::repo_list(GITHUB, cx);
            self.subscriptions
                .push(cx.observe(&list, |_, _, cx| cx.notify()));
            self.your_repositories = Some(list);
        }
        self.your_repositories.clone()
    }

    fn render_step(
        number: &'static str,
        title: &'static str,
        body: AnyElement,
        cx: &App,
    ) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let colors = theme.colors;
        div()
            .flex()
            .py_5()
            .border_t_1()
            .border_color(colors.border_subtle)
            .child(
                div()
                    .w(metrics::FIRST_RUN_STEP_GUTTER)
                    .flex_none()
                    .type_style(theme.typography.md())
                    .text_color(colors.text_tertiary)
                    .child(number),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .type_style(theme.typography.md_medium())
                            .text_color(colors.text_primary)
                            .child(title),
                    )
                    .child(body),
            )
    }

    fn render_sign_in(&self, cx: &mut Context<'_, Self>) -> AnyElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = &theme.typography;
        let done: Option<SharedString> = Self::signed_in_as(cx)
            .map(|login| format!("Signed in as {login}").into())
            .or_else(|| {
                self.local_only
                    .then(|| "Using local repositories only".into())
            });
        if let Some(done) = done {
            let signed_in = !self.local_only || Self::signed_in_as(cx).is_some();
            return div()
                .debug_selector(|| "first-run-signed-in".into())
                .flex()
                .items_center()
                .gap_2()
                .child(
                    Icon::new(IconName::Check)
                        .size(metrics::ICON_MD)
                        .color(colors.success),
                )
                .child(
                    div()
                        .type_style(typography.md())
                        .text_color(colors.text_secondary)
                        .child(done),
                )
                .child(
                    Button::new(
                        "first-run-change-account",
                        if signed_in { "Change" } else { "Sign in" },
                    )
                    .ghost()
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(SignIn), cx)),
                )
                .into_any_element();
        }
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .debug_selector(|| "first-run-sign-in-browser".into())
                    .max_w(metrics::HELP_TEXT_WIDTH)
                    .type_style(typography.md())
                    .text_color(colors.text_secondary)
                    .child(
                        "Needed for pull requests, issues, checks and notifications. You sign in \
                         on github.com in your browser; Lycoris never sees your password.",
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        // github.com always has a client ID (Lycoris's own by default), so
                        // the dialog this opens always offers the browser.
                        Button::new("first-run-sign-in", "Sign in with browser")
                            .primary()
                            .icon(IconName::LogIn)
                            .on_click(|_, window, cx| window.dispatch_action(Box::new(SignIn), cx)),
                    )
                    .child(
                        Button::new("first-run-local-only", "Use local repositories only")
                            .ghost()
                            .on_click(cx.listener(|first_run, _, _, cx| {
                                first_run.local_only = true;
                                cx.notify();
                            })),
                    ),
            )
            .into_any_element()
    }

    fn render_identity(&self, cx: &mut Context<'_, Self>) -> AnyElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = &theme.typography;
        let identity = self.identity.read(cx);
        let hint: AnyElement = match identity.state() {
            IdentityState::Loading => div().child(READING).into_any_element(),
            IdentityState::Loaded { found: true } => div()
                .flex()
                .flex_wrap()
                .items_baseline()
                .child("Found in\u{a0}")
                .child(
                    div()
                        .font_family(typography.code_family.clone())
                        .type_style(typography.code_sm())
                        .child("~/.gitconfig"),
                )
                .child(". Commits you make here use this name and email.")
                .into_any_element(),
            IdentityState::Loaded { found: false } => div().child(NOT_FOUND).into_any_element(),
        };
        let field =
            |label: &'static str, selector: &'static str, input: Entity<lycoris_ui::TextInput>| {
                div()
                    .flex()
                    .items_center()
                    .child(
                        div()
                            .w(metrics::FIRST_RUN_LABEL_WIDTH)
                            .flex_none()
                            .type_style(typography.md())
                            .text_color(colors.text_secondary)
                            .child(label),
                    )
                    .child(
                        div()
                            .debug_selector(move || selector.into())
                            .w(metrics::FIRST_RUN_FIELD_WIDTH)
                            .child(input),
                    )
            };
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .type_style(typography.md())
                    .text_color(colors.text_secondary)
                    .child(hint),
            )
            .child(
                div()
                    .debug_selector(|| "first-run-identity".into())
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(field("Name", "first-run-name", identity.name.clone()))
                    .child(field("Email", "first-run-email", identity.email.clone())),
            )
            .into_any_element()
    }

    fn render_add(&mut self, window: &Window, cx: &mut Context<'_, Self>) -> AnyElement {
        let enabled = self.identity.read(cx).is_complete();
        let keys = |action: &dyn gpui::Action, cx: &App| {
            keymap::shown_binding(action, None, window, cx)
                .map(|binding| keymap::keycaps(&binding).disabled(!enabled))
        };
        let your_repositories = if enabled {
            self.render_your_repositories(cx)
        } else {
            None
        };
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = &theme.typography;
        // Each command under its one name (as in the palette and menus), with a word on
        // where the repository comes from for someone who has never added one.
        let rows: [AddRow; 3] = [
            (
                "first-run-clone",
                repositories::names::CLONE,
                "From GitHub or a URL",
                IconName::Download,
                Box::new(Clone),
            ),
            (
                "first-run-add",
                repositories::names::ADD_LOCAL,
                "A folder on this computer",
                IconName::FolderOpen,
                Box::new(AddLocal),
            ),
            (
                "first-run-create",
                repositories::names::CREATE,
                "Start from an empty folder",
                IconName::FolderPlus,
                Box::new(Create),
            ),
        ];
        let action_rows = rows.into_iter().map(|(id, label, detail, icon, action)| {
            let keycaps = keys(action.as_ref(), cx);
            let text_color = if enabled {
                colors.text_primary
            } else {
                colors.text_disabled
            };
            let hover = colors.hover_panel;
            div()
                .id(id)
                .debug_selector(move || id.into())
                .flex()
                .items_center()
                .gap_2()
                .h(metrics::CONTROL_HEIGHT_LG)
                .px_2()
                .ml_neg_2()
                .rounded(metrics::RADIUS_MD)
                .type_style(typography.md())
                .text_color(text_color)
                .child(Icon::new(icon).size(metrics::ICON_MD).color(if enabled {
                    colors.icon_default
                } else {
                    colors.text_disabled
                }))
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .min_w_0()
                        .items_baseline()
                        .gap_2()
                        .child(label)
                        .child(
                            div()
                                .type_style(typography.sm())
                                .text_color(if enabled {
                                    colors.text_tertiary
                                } else {
                                    colors.text_disabled
                                })
                                .child(detail),
                        ),
                )
                .children(keycaps)
                .when(enabled, |row| {
                    row.cursor_pointer()
                        .hover(move |style| style.bg(hover))
                        .on_click(move |_, window, cx| {
                            window.dispatch_action(action.boxed_clone(), cx);
                        })
                })
        });
        let note = if enabled {
            "You can also drop a folder anywhere in this window."
        } else {
            "Fill in your name and email first: git needs them for every commit."
        };
        div()
            .flex()
            .flex_col()
            .pt_2()
            .children(action_rows)
            .child(
                div()
                    .pt_2()
                    .type_style(typography.sm())
                    .text_color(colors.text_tertiary)
                    .child(note),
            )
            .children(your_repositories)
            .into_any_element()
    }

    /// "Your repositories": the six most recently pushed, each cloned with one click.
    fn render_your_repositories(&mut self, cx: &mut Context<'_, Self>) -> Option<AnyElement> {
        let list = self.your_repositories(cx)?;
        let mut repos = list.read(cx).repos().to_vec();
        repos.sort_by_key(|repo| std::cmp::Reverse(repo.pushed_at));
        repos.truncate(YOUR_REPOSITORIES);
        let message = repo_list_view::list_message(list.read(cx).state(), repos.len(), false);
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = &theme.typography;
        let now = Utc::now();
        let rows: Vec<_> = repos
            .iter()
            .enumerate()
            .map(|(index, repo)| {
                let chosen = repo.clone();
                repo_list_view::repo_row(("first-run-repo", index), repo, false, now, cx)
                    .on_click(move |_, _, cx| clone_now(&chosen, cx))
            })
            .collect();
        Some(
            div()
                .debug_selector(|| "first-run-your-repositories".into())
                .flex()
                .flex_col()
                .gap_1()
                .pt_4()
                .child(
                    div()
                        .type_style(typography.sm())
                        .text_color(colors.text_tertiary)
                        .child("Your repositories"),
                )
                .children(rows)
                .children(message.map(|message| {
                    div()
                        .type_style(typography.sm())
                        .text_color(colors.text_tertiary)
                        .child(message)
                }))
                .into_any_element(),
        )
    }

    fn render_blocked(message: String, cx: &App) -> AnyElement {
        let theme = cx.theme();
        div()
            .debug_selector(|| "first-run-git-missing".into())
            .pt_6()
            .max_w(metrics::HELP_TEXT_WIDTH)
            .type_style(theme.typography.md())
            .text_color(theme.colors.text_secondary)
            .child(message)
            .into_any_element()
    }
}

/// Clones `repo` into the clone folder and shows the clone dialog with its progress.
fn clone_now(repo: &lycoris_github::RepoSummary, cx: &mut App) {
    let dest = repositories::clone_folder(cx).join(&repo.full_name.name);
    let request = CloneRequest {
        name: repo.full_name.to_string().into(),
        url: repo.clone_url.clone(),
        dest,
        options: repositories::cloning::default_options(),
    };
    let clones = Clones::global(cx);
    clones.update(cx, |clones, cx| clones.start(request, cx));
    repositories::clone_dialog::open(cx);
}

impl std::fmt::Debug for FirstRun {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FirstRun")
            .field("local_only", &self.local_only)
            .finish_non_exhaustive()
    }
}

impl Focusable for FirstRun {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for FirstRun {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let blocked = blocking_message(GitCheck::global(cx).read(cx).found());
        let content = if let Some(message) = blocked {
            Self::render_blocked(message, cx)
        } else {
            let sign_in = self.render_sign_in(cx);
            let identity = self.render_identity(cx);
            let add = self.render_add(window, cx);
            div()
                .flex()
                .flex_col()
                .child(Self::render_step("1", "Sign in to GitHub", sign_in, cx))
                .child(Self::render_step(
                    "2",
                    "Check your commit identity",
                    identity,
                    cx,
                ))
                .child(Self::render_step("3", "Add a repository", add, cx))
                .into_any_element()
        };
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = &theme.typography;
        div()
            .id("first-run")
            .debug_selector(|| "first-run".into())
            .track_focus(&self.focus_handle)
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .id("first-run-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .pt(metrics::FIRST_RUN_INSET)
                    .pl(metrics::FIRST_RUN_INSET)
                    .pr_8()
                    .pb_8()
                    .child(
                        div()
                            .w(metrics::FIRST_RUN_COLUMN_WIDTH)
                            .max_w_full()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .type_style(typography.xxl())
                                    .text_color(colors.text_primary)
                                    .child("Set up Lycoris"),
                            )
                            .child(
                                div()
                                    .pt_1()
                                    .pb_8()
                                    .type_style(typography.md())
                                    .text_color(colors.text_secondary)
                                    .child(INTRO),
                            )
                            .child(content),
                    ),
            )
    }
}

/// What the status bar shows while the first-run screen is current: who is signed in and
/// which git runs.
pub(super) fn status(cx: &mut App) -> ScreenStatus {
    ScreenStatus::new().summary(cx.new(FirstRunStatus::new))
}

/// The first-run status: who is signed in and which git runs.
struct FirstRunStatus {
    _subscriptions: Vec<Subscription>,
}

impl std::fmt::Debug for FirstRunStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FirstRunStatus").finish_non_exhaustive()
    }
}

impl FirstRunStatus {
    fn new(cx: &mut Context<'_, Self>) -> Self {
        let session = AppState::global(cx).session.clone();
        let check = GitCheck::global(cx);
        FirstRunStatus {
            _subscriptions: vec![
                cx.observe(&session, |_, _, cx| cx.notify()),
                cx.observe(&check, |_, _, cx| cx.notify()),
            ],
        }
    }
}

/// "Signed in as ada" or "Not signed in", for the first active account.
fn account_line(cx: &App) -> SharedString {
    AppState::global(cx)
        .session
        .read(cx)
        .accounts()
        .into_iter()
        .find(|account| account.status == AccountStatus::Active)
        .map_or_else(
            || "Not signed in".into(),
            |account| format!("Signed in as {}", account.key.login).into(),
        )
}

impl Render for FirstRunStatus {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let git = match GitCheck::global(cx).read(cx).found() {
            GitFound::Supported(version) | GitFound::TooOld(version) => {
                Some(format!("Git {version}"))
            }
            GitFound::Missing => Some("Git not found".to_owned()),
            GitFound::Checking | GitFound::Failed(_) => None,
        };
        let account = account_line(cx);
        let theme = cx.theme();
        div()
            .debug_selector(|| "first-run-status".into())
            .flex()
            .items_center()
            .gap_4()
            .type_style(theme.typography.sm())
            .text_color(theme.colors.text_secondary)
            .child(account)
            .children(git)
    }
}
