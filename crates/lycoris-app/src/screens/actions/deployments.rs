//! Deployment review in the run detail: what a waiting run waits on, and approving or
//! rejecting it.
//!
//! A run whose job targets a protected environment stops as "Waiting". The block under the
//! header then says "Waiting for review: production, staging", with each environment's rule
//! (who can approve, how long its timer is). When the signed-in account is a required
//! reviewer it also offers a checkbox per environment it can review, a comment field, and
//! "Approve" and "Reject".
//!
//! A review is one request through the write queue. In the click's frame the reviewed
//! environments leave the list and a line says what is being sent; if GitHub refuses, they
//! come back with its words. GitHub can take a moment to move the run on after it accepted a
//! review, so the environments it accepted stay hidden until the run stops waiting.

use std::collections::HashSet;

use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, Styled as _, Subscription, Task, Window, div,
    prelude::FluentBuilder as _,
};
use lycoris_assets::IconName;
use lycoris_git::RemoteRepo;
use lycoris_github::{DeploymentReview, PendingDeployment, ReviewVerdict, RunState};
use lycoris_state::{RunDetailScope, ScopeSync, submit_deployment_review};
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::{
    Button, ButtonSize, CheckState, Checkbox, Icon, Spinner, StyledExt as _, Surface, TextInput,
};

use crate::AppState;

/// `a`, `a or b`, `a, b or c`.
fn any_of(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [only] => only.clone(),
        [first @ .., last] => format!("{} or {last}", first.join(", ")),
    }
}

/// One environment's rule: "production: @octocat or Justice League can approve · 30-minute
/// wait timer".
pub(crate) fn rule_line(pending: &PendingDeployment) -> String {
    let reviewers: Vec<String> = pending
        .reviewers
        .iter()
        .map(lycoris_github::DeploymentReviewer::label)
        .collect();
    let mut rules = Vec::new();
    if !reviewers.is_empty() {
        rules.push(format!("{} can approve", any_of(&reviewers)));
    }
    if pending.wait_timer_minutes > 0 {
        rules.push(format!("{}-minute wait timer", pending.wait_timer_minutes));
    }
    if rules.is_empty() {
        rules.push("protected by a deployment rule".to_owned());
    }
    format!("{}: {}", pending.environment, rules.join(" · "))
}

/// A review on its way to GitHub.
struct Sending {
    verdict: ReviewVerdict,
    /// The environments it names, as the line shows them.
    environments: String,
    _task: Task<()>,
}

/// The deployment review block of one run. See the module docs.
pub(crate) struct DeploymentsPanel {
    repo: RemoteRepo,
    sync: Entity<ScopeSync<RunDetailScope>>,
    /// The scopes a confirmed review refreshes besides the run (the runs list).
    also_refresh: Vec<String>,
    comment: Entity<TextInput>,
    /// Environments the account can review but left unticked.
    unticked: HashSet<u64>,
    /// Environments whose review GitHub accepted, hidden until the run stops waiting.
    reviewed: HashSet<u64>,
    sending: Option<Sending>,
    error: Option<SharedString>,
    _changes: Subscription,
}

impl DeploymentsPanel {
    /// The review block of the run `sync` reads in `repo`.
    pub(crate) fn new(
        repo: RemoteRepo,
        sync: Entity<ScopeSync<RunDetailScope>>,
        also_refresh: Vec<String>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let comment = cx.new(|cx| {
            TextInput::new(window, cx)
                .surface(Surface::Panel)
                .placeholder("Comment (optional)")
        });
        let changes = cx.observe(&sync, |this, sync, cx| {
            let waiting = sync
                .read(cx)
                .latest()
                .is_some_and(|detail| detail.run.state == RunState::Waiting);
            if !waiting {
                // Nothing is left to review: a refusal about it has nothing to say either.
                this.reviewed.clear();
                this.unticked.clear();
                if this.error.take().is_some() {
                    cx.notify();
                }
            }
        });
        Self {
            repo,
            sync,
            also_refresh,
            comment,
            unticked: HashSet::new(),
            reviewed: HashSet::new(),
            sending: None,
            error: None,
            _changes: changes,
        }
    }

    /// The environments the run still waits on, as far as this view knows.
    pub(crate) fn waiting(&self, cx: &App) -> Vec<PendingDeployment> {
        let Some(detail) = self.sync.read(cx).latest() else {
            return Vec::new();
        };
        if detail.run.state != RunState::Waiting {
            return Vec::new();
        }
        detail
            .pending_deployments
            .iter()
            .filter(|pending| !self.reviewed.contains(&pending.environment_id))
            .cloned()
            .collect()
    }

    /// Whether the block has anything to show.
    pub(crate) fn is_shown(&self, cx: &App) -> bool {
        self.sending.is_some() || self.error.is_some() || !self.waiting(cx).is_empty()
    }

    fn toggle(&mut self, environment_id: u64, cx: &mut Context<'_, Self>) {
        if !self.unticked.remove(&environment_id) {
            self.unticked.insert(environment_id);
        }
        cx.notify();
    }

    /// Sends `verdict` for the ticked environments the account can review.
    pub(crate) fn review(&mut self, verdict: ReviewVerdict, cx: &mut Context<'_, Self>) {
        if self.sending.is_some() {
            return;
        }
        let chosen: Vec<PendingDeployment> = self
            .waiting(cx)
            .into_iter()
            .filter(|pending| {
                pending.current_user_can_approve && !self.unticked.contains(&pending.environment_id)
            })
            .collect();
        if chosen.is_empty() {
            self.error = Some("Choose at least one environment.".into());
            cx.notify();
            return;
        }
        let session = AppState::global(cx).session.clone();
        let Some(account) = session
            .read(cx)
            .account_for_repo(&self.repo)
            .map(|account| account.key.clone())
        else {
            self.error = Some(format!("Sign in to {} to do this.", self.repo.host).into());
            cx.notify();
            return;
        };
        self.error = None;
        let ids: Vec<u64> = chosen
            .iter()
            .map(|pending| pending.environment_id)
            .collect();
        let names: Vec<String> = chosen
            .iter()
            .map(|pending| pending.environment.clone())
            .collect();
        let review = DeploymentReview {
            run_id: self.sync.read(cx).scope().run_id,
            environment_ids: ids.clone(),
            verdict,
            comment: self.comment.read(cx).text().trim().to_owned(),
        };
        let also = self.also_refresh.clone();
        let sent = self.sync.update(cx, |sync, cx| {
            submit_deployment_review(sync, account, review, &also, cx)
        });
        let task = cx.spawn(async move |this, cx| {
            let result = sent.await;
            this.update(cx, |this, cx| {
                this.sending = None;
                match result {
                    Ok(_) => {
                        this.reviewed.extend(ids);
                        this.comment.update(cx, |field, cx| field.set_text("", cx));
                    }
                    Err(error) => this.error = Some(error.to_string().into()),
                }
                cx.notify();
            })
            .ok();
        });
        self.sending = Some(Sending {
            verdict,
            environments: names.join(", "),
            _task: task,
        });
        cx.notify();
    }

    /// The checkboxes, the comment field and the two buttons, for a required reviewer.
    fn render_form(
        &self,
        reviewable: &[&PendingDeployment],
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let busy = self.sending.is_some();
        let boxes = reviewable.iter().enumerate().map(|(index, pending)| {
            let id = pending.environment_id;
            div()
                .debug_selector(move || format!("actions-deploy-env-{index}"))
                .child(
                    Checkbox::new(
                        ("actions-deploy-env", index),
                        CheckState::from(!self.unticked.contains(&id)),
                    )
                    .label(pending.environment.clone())
                    .disabled(busy)
                    .on_change({
                        let view = cx.entity().downgrade();
                        move |_, _, cx| {
                            view.update(cx, |this, cx| this.toggle(id, cx)).ok();
                        }
                    }),
                )
        });
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_x_4()
                    .gap_y_1()
                    .children(boxes),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .debug_selector(|| "actions-deploy-comment".into())
                            .flex_1()
                            .flex_basis(metrics::RUN_TITLE_MIN_WIDTH)
                            .min_w_0()
                            .child(self.comment.clone()),
                    )
                    .child(
                        Button::new("actions-deploy-approve", "Approve")
                            .primary()
                            .size(ButtonSize::Sm)
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.review(ReviewVerdict::Approved, cx);
                            })),
                    )
                    .child(
                        Button::new("actions-deploy-reject", "Reject")
                            .size(ButtonSize::Sm)
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.review(ReviewVerdict::Rejected, cx);
                            })),
                    ),
            )
            .into_any_element()
    }
}

impl Render for DeploymentsPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let waiting = self.waiting(cx);
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let names: Vec<&str> = waiting
            .iter()
            .map(|pending| pending.environment.as_str())
            .collect();
        let reviewable: Vec<&PendingDeployment> = waiting
            .iter()
            .filter(|pending| pending.current_user_can_approve)
            .collect();
        let sending = self.sending.as_ref().map(|sending| {
            let verb = match sending.verdict {
                ReviewVerdict::Approved => "Approving",
                ReviewVerdict::Rejected => "Rejecting",
            };
            div()
                .debug_selector(|| "actions-deploy-sending".into())
                .flex()
                .items_center()
                .gap_2()
                .type_style(typography.sm())
                .text_color(colors.text_secondary)
                .child(Spinner::new("actions-deploy-spinner").size(metrics::ICON_SM))
                .child(format!("{verb}: {}…", sending.environments))
        });
        div()
            .debug_selector(|| "actions-deployments".into())
            .flex()
            .flex_col()
            .flex_none()
            .gap_2()
            .px_4()
            .py_3()
            .border_b(metrics::HAIRLINE)
            .border_color(colors.border_subtle)
            .when(!waiting.is_empty(), |block| {
                block
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .min_w_0()
                            .child(
                                Icon::new(IconName::Clock)
                                    .size(metrics::ICON_SM)
                                    .color(colors.warning),
                            )
                            .child(
                                div()
                                    .debug_selector(|| "actions-deployments-heading".into())
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .type_style(typography.md_medium())
                                    .text_color(colors.text_primary)
                                    .child(format!("Waiting for review: {}", names.join(", "))),
                            ),
                    )
                    .children(waiting.iter().enumerate().map(|(index, pending)| {
                        div()
                            .debug_selector(move || format!("actions-deploy-rule-{index}"))
                            .min_w_0()
                            .truncate()
                            .type_style(typography.sm())
                            .text_color(colors.text_secondary)
                            .child(rule_line(pending))
                    }))
            })
            .when(!reviewable.is_empty(), |block| {
                block.child(self.render_form(&reviewable, cx))
            })
            .children(sending)
            .when_some(self.error.clone(), |block, error| {
                block.child(
                    div()
                        .debug_selector(|| "actions-deploy-error".into())
                        .type_style(typography.sm())
                        .text_color(colors.danger)
                        .child(error),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use lycoris_github::DeploymentReviewer;

    use super::*;

    fn pending(reviewers: Vec<DeploymentReviewer>, timer: u32) -> PendingDeployment {
        PendingDeployment {
            environment_id: 1,
            environment: "production".to_owned(),
            html_url: None,
            wait_timer_minutes: timer,
            wait_timer_started_at: None,
            current_user_can_approve: false,
            reviewers,
        }
    }

    #[test]
    fn a_rule_names_who_can_approve_and_the_timer() {
        let user = DeploymentReviewer::User("octocat".to_owned());
        let team = DeploymentReviewer::Team("Justice League".to_owned());
        assert_eq!(
            rule_line(&pending(vec![user.clone(), team], 30)),
            "production: @octocat or Justice League can approve · 30-minute wait timer"
        );
        assert_eq!(
            rule_line(&pending(vec![user], 0)),
            "production: @octocat can approve"
        );
        assert_eq!(
            rule_line(&pending(Vec::new(), 10)),
            "production: 10-minute wait timer"
        );
        assert_eq!(
            rule_line(&pending(Vec::new(), 0)),
            "production: protected by a deployment rule"
        );
    }

    #[test]
    fn names_join_as_a_sentence_reads() {
        let names =
            |names: &[&str]| any_of(&names.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>());
        assert_eq!(names(&["a"]), "a");
        assert_eq!(names(&["a", "b"]), "a or b");
        assert_eq!(names(&["a", "b", "c"]), "a, b or c");
    }
}
