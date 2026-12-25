//! Switching branches with uncommitted changes: bring them along or stash them, as
//! `behaviour.on_switch_with_changes` says, or ask.
//!
//! The branch switcher asks inline in its popover; every other entry point (Enter in the
//! Branches screen, checking out a tag, "Switch to the new branch") asks with
//! [`SwitchDialog`]. Checking out a remote branch whose name a local branch has asks first
//! ([`same_name`]). When git refuses to bring the changes because the target changes the
//! same files, the operations feature's banner lists those files and offers "Stash and
//! retry".

use std::rc::Rc;

use bstr::ByteSlice as _;

use gpui::{
    App, Context, Entity, FocusHandle, Focusable, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, Styled as _, Window, div,
};
use lycoris_git::{CarryChanges, CheckoutOutcome, CheckoutTarget, IntegrationOutcome};
use lycoris_state::{JobOutcome, RepositoryModel};
use lycoris_theme::ActiveTheme as _;
use lycoris_ui::{Button, Dialog, StyledExt as _};

use super::ops::{self, SwitchPlan};
use super::same_name;
use crate::Shell;
use crate::navigation::in_main_window;
use crate::shell::{close_dialog, dialog_handler};

/// Switches `model`'s repository to `target`, following the setting for uncommitted changes
/// and asking in a dialog when it must.
pub fn switch(model: &Entity<RepositoryModel>, target: CheckoutTarget, cx: &mut App) {
    let Some(snapshot) = model.read(cx).snapshot().cloned() else {
        return;
    };
    if let CheckoutTarget::RemoteBranch { remote, branch } = &target
        && let Some(same) =
            same_name::collision(&snapshot, &remote.to_str_lossy(), &branch.to_str_lossy())
    {
        same_name::ask(model, same, cx);
        return;
    }
    match SwitchPlan::current(&snapshot, cx) {
        SwitchPlan::Go(carry) => run(model, target, carry, cx),
        SwitchPlan::Ask => ask(model, target, cx),
    }
}

/// Opens [`SwitchDialog`] for a switch to `target`: there are changes and the setting says
/// to ask.
pub(crate) fn ask(model: &Entity<RepositoryModel>, target: CheckoutTarget, cx: &mut App) {
    let model = model.clone();
    in_main_window(cx, move |window, cx| {
        Shell::open_dialog(window, cx, |window, cx| {
            SwitchDialog::new(model, target, window, cx)
        });
    });
}

/// Switches with `carry`; when git refuses to bring the changes, reports the files in the way
/// with "Stash and retry".
pub(crate) fn run(
    model: &Entity<RepositoryModel>,
    target: CheckoutTarget,
    carry: CarryChanges,
    cx: &mut App,
) {
    let task = ops::checkout(model, target.clone(), carry, cx);
    let model = model.clone();
    cx.spawn(async move |cx| {
        let Some(outcome) = task.await else {
            return;
        };
        if let CheckoutOutcome::WouldOverwrite { paths } = &outcome.value {
            let paths = paths.clone();
            cx.update(|cx| report_overwrite(&model, target, paths, &outcome, cx));
        }
    })
    .detach();
}

/// Hands a refused switch to the operations feature's report, which lists the files and
/// re-runs the switch after stashing.
pub(crate) fn report_overwrite(
    model: &Entity<RepositoryModel>,
    target: CheckoutTarget,
    paths: Vec<bstr::BString>,
    outcome: &JobOutcome<CheckoutOutcome>,
    cx: &mut App,
) {
    let label = format!("Switched to {}", ops::target_label(&target));
    let report = JobOutcome {
        value: IntegrationOutcome::WouldOverwrite { paths },
        head: outcome.head.clone(),
        oplog: outcome.oplog,
        task: outcome.task,
    };
    let rerun: crate::operations::Rerun = {
        let model = model.clone();
        Rc::new(move |_, cx| run(&model, target.clone(), CarryChanges::Carry, cx))
    };
    let model = model.clone();
    in_main_window(cx, move |window, cx| {
        crate::operations::report_integration(&model, label, &report, Some(rerun), window, cx);
    });
}

/// "Switch to X with uncommitted changes?": Bring / Stash / Cancel.
pub struct SwitchDialog {
    model: Entity<RepositoryModel>,
    target: CheckoutTarget,
    focus: FocusHandle,
}

impl std::fmt::Debug for SwitchDialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SwitchDialog")
            .field("target", &self.target)
            .finish_non_exhaustive()
    }
}

impl SwitchDialog {
    fn new(
        model: Entity<RepositoryModel>,
        target: CheckoutTarget,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        SwitchDialog {
            model,
            target,
            focus,
        }
    }

    /// Switches, bringing or stashing the changes as `carry` says, and closes.
    pub fn go(&mut self, carry: CarryChanges, window: &mut Window, cx: &mut Context<'_, Self>) {
        close_dialog(window, cx);
        run(&self.model, self.target.clone(), carry, cx);
    }

    fn bring(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.go(CarryChanges::Carry, window, cx);
    }
}

impl Focusable for SwitchDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for SwitchDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let name = ops::target_label(&self.target);
        Dialog::new(
            "switch-with-changes",
            format!("Switch to {name} with uncommitted changes?"),
        )
        .on_confirm(dialog_handler(cx, Self::bring))
        .on_cancel(close_dialog)
        .child(
            div()
                .id("switch-with-changes-body")
                .track_focus(&self.focus)
                .type_style(theme.typography.md())
                .text_color(theme.colors.text_secondary)
                .child(
                    "Bring them to the other branch, or stash them on this one and switch with \
                     a clean working tree.",
                ),
        )
        .footer(
            Button::new("switch-cancel", "Cancel")
                .ghost()
                .on_click(|_, window, cx| close_dialog(window, cx)),
        )
        .footer(
            Button::new("switch-stash", "Stash changes").on_click(
                cx.listener(|this, _, window, cx| this.go(CarryChanges::Stash, window, cx)),
            ),
        )
        .footer(
            Button::new("switch-bring", format!("Bring changes to {name}"))
                .primary()
                .on_click(cx.listener(|this, _, window, cx| this.bring(window, cx))),
        )
    }
}
