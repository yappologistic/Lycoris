//! Asking before a push lands on another branch's name: the guard for branches that track
//! a branch of another name, such as one made with `git switch -c feature origin/main`.
//!
//! git's default (`push.default = simple`) refuses such a push. The app keeps pushing to a
//! differently named upstream, because branches it creates under another local name rely
//! on it (`screens::branches::same_name`'s `x-2` tracking `origin/x`): the sync button
//! names the destination ("Push to origin/main"), and [`asks`] decides when a push stops
//! for a question first: when the destination is the remote's default branch or a branch
//! GitHub protects, and the user has not confirmed it for this branch before.
//!
//! The dialog names both branches and offers "Push as new branch" (primary: the same
//! remote, the branch's own name, tracked from then on), "Push to origin/main" (which is
//! remembered for the branch, [`lycoris_git::Repository::remember_push_destination`]), and
//! Cancel. Nothing is pushed until one is chosen. The title and the explanation give the
//! names whole; the buttons keep a long destination short ([`shortened`]), so the footer
//! fits the dialog at any window size.

use gpui::{
    App, Context, Entity, FocusHandle, Focusable, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, Styled as _, Window, div,
};
use lycoris_git::PushPlan;
use lycoris_state::RepositoryModel;
use lycoris_theme::ActiveTheme as _;
use lycoris_ui::{Button, Dialog, StyledExt as _};

use super::controller::SyncController;
use crate::Shell;
use crate::navigation::in_main_window;
use crate::shell::{close_dialog, dialog_handler};

/// Whether a push as `plan` says stops for the question first. `protected`: GitHub's
/// rules keep direct pushes off the destination.
///
/// Only a destination named differently from the local branch is ever asked about, and not
/// again once the user confirmed that destination for the branch.
pub(crate) fn asks(plan: &PushPlan, protected: bool) -> bool {
    plan.route.renamed() && !plan.confirmed && (plan.renames_onto_default() || protected)
}

/// "origin/main": the destination as the button and the dialog say it.
pub(crate) fn destination_label(remote: &str, destination: &str) -> String {
    format!("{remote}/{destination}")
}

/// The most characters a name keeps in a footer button.
const BUTTON_NAME_CHARS: usize = 24;

/// `name` for a button: whole when short, else its start and end around "…", so a long
/// branch name cannot push the dialog's footer past its edges.
pub(crate) fn shortened(name: &str) -> String {
    let count = name.chars().count();
    if count <= BUTTON_NAME_CHARS {
        return name.to_owned();
    }
    let tail = 8;
    let head = BUTTON_NAME_CHARS - tail - 1;
    let start: String = name.chars().take(head).collect();
    let end: String = name.chars().skip(count - tail).collect();
    format!("{start}…{end}")
}

/// Opens the question for `plan`, a push of `model`'s repository.
pub(super) fn open(model: &Entity<RepositoryModel>, plan: PushPlan, cx: &mut App) {
    let model = model.clone();
    in_main_window(cx, move |window, cx| {
        Shell::open_dialog(window, cx, |window, cx| {
            PushGuardDialog::new(model, plan, window, cx)
        });
    });
}

/// The question before a push onto a default or protected branch of another name.
pub struct PushGuardDialog {
    model: Entity<RepositoryModel>,
    plan: PushPlan,
    focus: FocusHandle,
}

impl std::fmt::Debug for PushGuardDialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PushGuardDialog")
            .field("plan", &self.plan)
            .finish_non_exhaustive()
    }
}

impl PushGuardDialog {
    fn new(
        model: Entity<RepositoryModel>,
        plan: PushPlan,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        PushGuardDialog { model, plan, focus }
    }

    /// The push the question is about.
    pub fn plan(&self) -> &PushPlan {
        &self.plan
    }

    /// "Push as new branch": publishes under the branch's own name and closes.
    pub fn push_as_new_branch(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        close_dialog(window, cx);
        let (model, plan) = (self.model.clone(), self.plan.clone());
        with_controller(cx, |controller, cx| {
            controller.push_as_new_branch(&model, &plan, cx);
        });
    }

    /// "Push to origin/main": pushes there, remembers it for the branch, and closes.
    pub fn push_to_destination(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        close_dialog(window, cx);
        let (model, plan) = (self.model.clone(), self.plan.clone());
        with_controller(cx, |controller, cx| {
            controller.push_confirmed(&model, &plan, cx);
        });
    }

    /// The sentence under the title.
    fn explanation(&self) -> String {
        let route = &self.plan.route;
        let target = destination_label(&route.remote, &route.destination);
        let kind = if self.plan.renames_onto_default() {
            "the default branch"
        } else {
            "a protected branch"
        };
        format!(
            "{branch} tracks {target}, {kind}, so a push would put its commits straight \
             onto {destination}. As a new branch they wait for a pull request. Pushing to \
             {target} is remembered for {branch}.",
            branch = route.branch,
            destination = route.destination,
        )
    }
}

fn with_controller(
    cx: &mut App,
    f: impl FnOnce(&mut SyncController, &mut Context<'_, SyncController>),
) {
    if let Some(controller) = SyncController::global(cx) {
        controller.update(cx, f);
    }
}

impl Focusable for PushGuardDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for PushGuardDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let route = &self.plan.route;
        let target = destination_label(&route.remote, &route.destination);
        Dialog::new("push-guard", format!("Push {} to {target}?", route.branch))
            .on_confirm(dialog_handler(cx, Self::push_as_new_branch))
            .on_cancel(close_dialog)
            .child(
                div()
                    .id("push-guard-body")
                    .debug_selector(|| "push-guard-body".into())
                    .track_focus(&self.focus)
                    .type_style(theme.typography.md())
                    .text_color(colors.text_secondary)
                    .child(self.explanation()),
            )
            .footer(
                Button::new("push-guard-cancel", "Cancel")
                    .ghost()
                    .on_click(|_, window, cx| close_dialog(window, cx)),
            )
            .footer(
                Button::new(
                    "push-guard-destination",
                    format!("Push to {}", shortened(&target)),
                )
                .on_click(cx.listener(|this, _, window, cx| this.push_to_destination(window, cx))),
            )
            .footer(
                Button::new("push-guard-new-branch", "Push as new branch")
                    .primary()
                    .on_click(
                        cx.listener(|this, _, window, cx| this.push_as_new_branch(window, cx)),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lycoris_git::PushRoute;

    fn plan(destination: &str, default_branch: Option<&str>, confirmed: bool) -> PushPlan {
        PushPlan {
            route: PushRoute {
                branch: "feature".to_owned(),
                remote: "origin".to_owned(),
                destination: destination.to_owned(),
            },
            default_branch: default_branch.map(str::to_owned),
            confirmed,
        }
    }

    #[test]
    fn a_long_name_is_shortened_around_an_ellipsis_and_a_short_one_kept() {
        assert_eq!(shortened("origin/main"), "origin/main");
        let long = "origin/release/2026-winter-maintenance-line";
        let short = shortened(long);
        assert_eq!(short.chars().count(), BUTTON_NAME_CHARS);
        assert_eq!(short, "origin/release/…nce-line");
        assert!(long.starts_with(short.split('…').next().unwrap()));
        assert!(long.ends_with(short.split('…').nth(1).unwrap()));
        assert_eq!(
            shortened("ünïcödé-ünïcödé-ünïcödé-ünïcödé").chars().count(),
            24
        );
    }

    #[test]
    fn only_a_renamed_push_onto_a_default_or_protected_branch_asks() {
        assert!(asks(&plan("main", Some("main"), false), false), "the repro");
        assert!(
            !asks(&plan("main", Some("main"), true), false),
            "confirmed for the branch before"
        );
        assert!(
            !asks(&plan("release", Some("main"), false), false),
            "another name, not the default: the button says it, no question"
        );
        assert!(
            asks(&plan("release", Some("main"), false), true),
            "a protected destination asks"
        );
        assert!(
            !asks(&plan("feature", Some("feature"), false), true),
            "a branch pushed under its own name never asks"
        );
        assert!(!asks(&plan("main", None, false), false), "no default known");
    }
}
