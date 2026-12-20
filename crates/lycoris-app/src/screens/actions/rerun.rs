//! The re-run dialog: what a re-run touches and whether to enable debug logging.
//! Confirming hands the write to the run detail, which sends it and shows its progress.

use gpui::{
    App, Context, FocusHandle, Focusable, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, Styled as _, WeakEntity, Window, div,
};
use lycoris_github::RunWrite;
use lycoris_theme::ActiveTheme as _;
use lycoris_ui::{Button, CheckState, Checkbox, Dialog, StyledExt as _};

use super::detail::RunDetailView;
use crate::shell::{close_dialog, dialog_handler};

/// What a re-run covers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RerunTarget {
    /// The run's failed and cancelled jobs (and the jobs depending on them).
    Failed(u64),
    /// Every job of the run.
    All(u64),
    /// One job (and the jobs depending on it).
    Job(u64),
}

impl RerunTarget {
    fn title(self) -> &'static str {
        match self {
            RerunTarget::Failed(_) => "Re-run failed jobs?",
            RerunTarget::All(_) => "Re-run all jobs?",
            RerunTarget::Job(_) => "Re-run this job?",
        }
    }

    fn explanation(self) -> &'static str {
        match self {
            RerunTarget::Failed(_) => {
                "The failed and cancelled jobs run again, with the jobs that depend on them. \
                 The run gets a new attempt; the earlier attempt's logs stay on GitHub."
            }
            RerunTarget::All(_) => {
                "Every job runs again with the same commit and inputs. The run gets a new \
                 attempt; the earlier attempt's logs stay on GitHub."
            }
            RerunTarget::Job(_) => {
                "This job runs again, with the jobs that depend on it. The run gets a new \
                 attempt; the earlier attempt's logs stay on GitHub."
            }
        }
    }

    /// The request for this re-run.
    pub(crate) fn write(self, debug_logging: bool) -> RunWrite {
        match self {
            RerunTarget::Failed(run_id) => RunWrite::RerunFailed {
                run_id,
                debug_logging,
            },
            RerunTarget::All(run_id) => RunWrite::RerunAll {
                run_id,
                debug_logging,
            },
            RerunTarget::Job(job_id) => RunWrite::RerunJob {
                job_id,
                debug_logging,
            },
        }
    }
}

/// See the module docs.
pub struct RerunDialog {
    target: RerunTarget,
    detail: WeakEntity<RunDetailView>,
    debug_logging: bool,
    focus: FocusHandle,
}

impl std::fmt::Debug for RerunDialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RerunDialog")
            .field("target", &self.target)
            .field("debug_logging", &self.debug_logging)
            .finish_non_exhaustive()
    }
}

impl RerunDialog {
    /// Asks about re-running `target` of the run shown by `detail`.
    pub(crate) fn new(
        target: RerunTarget,
        detail: WeakEntity<RunDetailView>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        Self {
            target,
            detail,
            debug_logging: false,
            focus,
        }
    }

    /// Whether debug logging is chosen.
    pub fn debug_logging(&self) -> bool {
        self.debug_logging
    }

    fn confirm(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let write = self.target.write(self.debug_logging);
        // A detail that is gone (the screen moved on) has nothing to re-run.
        let _ = self
            .detail
            .update(cx, |detail, cx| detail.submit(write, cx));
        close_dialog(window, cx);
    }
}

impl Focusable for RerunDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for RerunDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let view = cx.entity().downgrade();
        Dialog::new("actions-rerun", self.target.title())
            .on_confirm(dialog_handler(cx, Self::confirm))
            .on_cancel(close_dialog)
            .child(
                div()
                    .id("actions-rerun-body")
                    .track_focus(&self.focus)
                    .flex()
                    .flex_col()
                    .gap_3()
                    .type_style(theme.typography.md())
                    .text_color(colors.text_secondary)
                    .child(self.target.explanation())
                    .child(
                        // A row, so the selector's box is the checkbox's own width.
                        div().flex().child(
                            div().debug_selector(|| "actions-rerun-debug".into()).child(
                                Checkbox::new(
                                    "actions-rerun-debug",
                                    CheckState::from(self.debug_logging),
                                )
                                .label("Enable debug logging")
                                .on_change(move |state, _, cx| {
                                    view.update(cx, |this, cx| {
                                        this.debug_logging = state == CheckState::Checked;
                                        cx.notify();
                                    })
                                    .ok();
                                }),
                            ),
                        ),
                    ),
            )
            .footer(
                Button::new("actions-rerun-cancel", "Cancel")
                    .ghost()
                    .on_click(|_, window, cx| close_dialog(window, cx)),
            )
            .footer(
                Button::new("actions-rerun-confirm", "Re-run")
                    .primary()
                    .on_click(cx.listener(|this, _, window, cx| this.confirm(window, cx))),
            )
    }
}
