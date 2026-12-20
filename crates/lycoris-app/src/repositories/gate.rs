//! [`RepositoryGate`]: what a repository screen shows instead of its content while the
//! active repository cannot be read.
//!
//! | `RepoState` | Shown |
//! |---|---|
//! | `Open` | the screen's content |
//! | `Idle`, `Opening` | the content when a snapshot exists (a parked repository coming back), else a quiet "Opening `<name>`…" line that appears after 150 ms |
//! | `Missing` | "Can't find `<name>`" with the old path, Locate…, Clone again (when a remote is known) and Remove from list |
//! | `Untrusted` | why git refuses the folder, the exact `safe.directory` line, and "Trust this folder" |
//! | `Failed` | git's message, Try again and Remove from list |
//!
//! A repository is `Open` as soon as its branch and refs are read, before its working tree
//! is (`RepositoryModel`, "Opening in two stages"): the gate then shows the content at once,
//! and the one screen that lists the working tree, Changes, shows its own pending state in
//! its file column. So the gate never covers a screen while a cold working tree is read, and
//! its opening state lasts only until `HEAD` is known: no spinner over the whole screen, only
//! a line, centred where every other gate state is (`lycoris_ui::Placeholder`), and nothing at
//! all when the repository opens within the delay.
//!
//! The gate reads the active repository while rendering. A screen that embeds
//! `ActiveRepository` already redraws on every `RepoState` change, so the gate follows without
//! a subscription of its own.
//!
//! # Focus
//!
//! The shell focuses a screen's focus handle, which its content usually tracks. While the
//! gate shows a state instead, nothing would track it and the screen's keys (and the
//! Workspace keys around it) would silently stop working, so a screen hands that handle to
//! [`RepositoryGate::keep_focus`] and the gate tracks it on the state.

use std::path::PathBuf;

use gpui::{
    Animation, AnimationExt as _, AnyElement, App, Entity, FocusHandle, InteractiveElement as _,
    IntoElement, ParentElement as _, RenderOnce, SharedString, Styled as _, Window, div,
};
use lycoris_git::Remote;
use lycoris_state::{NewNotice, RefreshScope, RepoState, RepositoryModel};
use lycoris_store::RepoId;
use lycoris_theme::{ActiveTheme as _, motion};
use lycoris_ui::{Button, EmptyState, Placeholder, Spinner, StyledExt as _};

use super::{add, remove};
use crate::AppState;

/// Wraps a repository screen's content: the content while the active repository is readable,
/// otherwise the state that explains why not and offers the way out.
///
/// Put it at the root of the screen's sheet content:
/// `RepositoryGate::new(content).keep_focus(&focus)`.
#[derive(IntoElement)]
pub struct RepositoryGate {
    content: AnyElement,
    focus: Option<FocusHandle>,
}

impl RepositoryGate {
    /// Gates `content` on the active repository's state.
    pub fn new(content: impl IntoElement) -> RepositoryGate {
        RepositoryGate {
            content: content.into_any_element(),
            focus: None,
        }
    }

    /// Tracks `focus`, the handle the content would track (the one the shell focuses), on
    /// the state shown instead of the content, so the screen's keys keep dispatching.
    #[must_use]
    pub fn keep_focus(mut self, focus: &FocusHandle) -> RepositoryGate {
        self.focus = Some(focus.clone());
        self
    }
}

impl std::fmt::Debug for RepositoryGate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RepositoryGate").finish_non_exhaustive()
    }
}

/// What the gate shows for one repository state.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Gate {
    /// The screen's own content.
    Content,
    /// Opening for the first time, `HEAD` not read yet: a delayed, quiet line.
    Opening { name: SharedString },
    /// The folder is gone.
    Missing {
        name: SharedString,
        path: PathBuf,
        clone_url: Option<String>,
    },
    /// git refuses a folder owned by another user.
    Untrusted { name: SharedString, path: PathBuf },
    /// Opening failed.
    Failed {
        name: SharedString,
        message: SharedString,
    },
}

impl Gate {
    fn of(model: &RepositoryModel) -> Gate {
        let name = model.name().clone();
        match model.state() {
            RepoState::Open => Gate::Content,
            RepoState::Idle | RepoState::Opening if model.snapshot().is_some() => Gate::Content,
            RepoState::Idle | RepoState::Opening => Gate::Opening { name },
            RepoState::Missing => Gate::Missing {
                name,
                path: model.path().to_owned(),
                clone_url: model
                    .snapshot()
                    .and_then(|snapshot| clone_url(&snapshot.remotes)),
            },
            RepoState::Untrusted { path } => Gate::Untrusted {
                name,
                path: path.clone(),
            },
            RepoState::Failed { message } => Gate::Failed {
                name,
                message: message.clone(),
            },
        }
    }
}

/// The URL to clone a missing repository again from: `origin`, else the first remote.
fn clone_url(remotes: &[Remote]) -> Option<String> {
    remotes
        .iter()
        .find(|remote| remote.name == "origin")
        .or_else(|| remotes.first())
        .map(|remote| remote.fetch_url.to_string())
        .filter(|url| !url.is_empty())
}

impl RenderOnce for RepositoryGate {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let Some(model) = AppState::global(cx).workspace.read(cx).active(cx).cloned() else {
            // Without an active repository the shell shows the first-run screen instead.
            return self.content;
        };
        let gate = Gate::of(model.read(cx));
        let id = model.read(cx).id;
        let theme = cx.theme();
        let state = match gate {
            Gate::Content => return self.content,
            Gate::Opening { name } => div()
                .flex()
                .items_center()
                .gap_2()
                .child(Spinner::new("repository-opening").immediate())
                .child(
                    div()
                        .debug_selector(|| "repository-opening".into())
                        .type_style(theme.typography.md())
                        .text_color(theme.colors.text_secondary)
                        .child(format!("Opening {name}…")),
                )
                // Invisible until the delay is over: a repository that opens in time shows
                // nothing in between.
                .with_animation(
                    "repository-opening-delay",
                    Animation::new(motion::LOADING_DELAY),
                    |line, delta| line.opacity(if delta < 1.0 { 0.0 } else { 1.0 }),
                )
                .into_any_element(),
            Gate::Missing {
                name,
                path,
                clone_url,
            } => div()
                .flex()
                .flex_col()
                .items_center()
                .text_center()
                .gap_3()
                .child(EmptyState::new(format!("Can't find {name}")).description(
                    "It may have been moved, renamed or deleted, or its drive isn't mounted. \
                     It comes back by itself when the folder returns. It was at:",
                ))
                .child(
                    div()
                        .type_style(theme.typography.code_sm())
                        .font_family(theme.typography.code_family.clone())
                        .text_color(theme.colors.text_primary)
                        .child(path.display().to_string()),
                )
                .child(div().pt_1().child(missing_actions(id, clone_url)))
                .into_any_element(),
            Gate::Untrusted { name, path } => div()
                .flex()
                .flex_col()
                .items_center()
                .text_center()
                .gap_3()
                .child(
                    EmptyState::new(format!("{name} belongs to another user")).description(
                        "git refuses to work in a folder owned by someone else until you trust \
                         it. Trusting adds this line to your global git configuration:",
                    ),
                )
                .child(
                    div()
                        .type_style(theme.typography.code_sm())
                        .font_family(theme.typography.code_family.clone())
                        .text_color(theme.colors.text_primary)
                        .child(format!("safe.directory = {}", path.display())),
                )
                .child(
                    div()
                        .debug_selector(|| "gate-trust".into())
                        .pt_1()
                        .child(trust_button(&model)),
                )
                .into_any_element(),
            Gate::Failed { name, message } => EmptyState::new(format!("Couldn't open {name}"))
                .description(message)
                .action(failed_actions(&model, id))
                .into_any_element(),
        };
        let placeholder = Placeholder::new("repository-gate", state);
        match self.focus {
            Some(focus) => placeholder.track_focus(&focus),
            None => placeholder,
        }
        .into_any_element()
    }
}

/// Locate…, Clone again (when a remote is known) and Remove from list.
fn missing_actions(id: RepoId, clone_url: Option<String>) -> impl IntoElement {
    div()
        .flex()
        .gap_2()
        .child(div().debug_selector(|| "gate-locate".into()).child(
            Button::new("gate-locate", "Locate…").on_click(move |_, _, cx| add::locate(id, cx)),
        ))
        .children(clone_url.map(|url| {
            Button::new("gate-clone-again", "Clone again")
                .ghost()
                .on_click(move |_, _, cx| super::clone_dialog::open_with_url(url.clone(), cx))
        }))
        .child(remove_button(id))
}

/// Try again and Remove from list.
fn failed_actions(model: &Entity<RepositoryModel>, id: RepoId) -> impl IntoElement + use<> {
    let retry = model.downgrade();
    div()
        .flex()
        .gap_2()
        .child(
            Button::new("gate-retry", "Try again").on_click(move |_, _, cx| {
                if let Some(model) = retry.upgrade() {
                    model.update(cx, |model, cx| model.refresh(RefreshScope::ALL, cx));
                }
            }),
        )
        .child(remove_button(id))
}

fn remove_button(id: RepoId) -> Button {
    Button::new("gate-remove", "Remove from list")
        .ghost()
        .on_click(move |_, _, cx| remove::remove(id, cx))
}

/// "Trust this folder": runs `git config --global --add safe.directory` only on this click.
fn trust_button(model: &Entity<RepositoryModel>) -> Button {
    let model = model.downgrade();
    Button::new("gate-trust", "Trust this folder")
        .primary()
        .on_click(move |_, _, cx| {
            let Some(model) = model.upgrade() else {
                return;
            };
            let trust = model.update(cx, RepositoryModel::trust_folder);
            let notices = AppState::global(cx).notices.clone();
            cx.spawn(async move |cx| {
                if let Err(error) = trust.await {
                    notices.update(cx, |notices, cx| {
                        notices.post(
                            NewNotice::error("Couldn't trust the folder").caused_by(&error),
                            cx,
                        );
                    });
                }
            })
            .detach();
        })
}
