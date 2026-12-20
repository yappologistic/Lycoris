//! [`ForkDialog`]: "Fork it to your account and push there?", the remotes as they will be,
//! and the fork's progress.

use bstr::ByteSlice as _;
use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, Styled as _, Subscription, Task, Window,
    div,
};
use lycoris_git::{GitError, PushOutcome, PushRequest};
use lycoris_github::Repo;
use lycoris_state::{ForkState, Forking, NewNotice, RepositoryModel};
use lycoris_theme::ActiveTheme as _;
use lycoris_ui::{Button, CheckState, Checkbox, Dialog, StyledExt as _};

use super::Denied;
use crate::shell::close_dialog;
use crate::sync::controller::network_access;
use crate::sync::rejection;
use crate::{AppState, git_jobs, notices};

/// How the remotes are arranged once the fork exists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layout {
    /// `origin` becomes the fork and the repository forked from becomes `upstream`.
    ForkAsOrigin,
    /// `origin` stays and the fork is added as a remote named after the account.
    KeepOrigin,
}

/// Where the dialog stands.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Phase {
    /// Nothing started.
    Asking,
    /// The fork is being created on GitHub.
    Forking,
    /// The remotes are being changed and the branch pushed.
    Pushing,
    /// It stopped; the sentence to show. Confirming starts over.
    Stopped(SharedString),
}

/// "Fork and push": the question, the remote layout, and the progress.
pub struct ForkDialog {
    model: Entity<RepositoryModel>,
    denied: Denied,
    layout: Layout,
    /// `origin` cannot become the fork: the refused remote has another name, or `upstream`
    /// is taken.
    keep_only: bool,
    phase: Phase,
    /// The fork being created; dropping it (with the dialog) stops its requests.
    forking: Option<Entity<Forking>>,
    watch: Option<Subscription>,
    task: Option<Task<()>>,
    focus: FocusHandle,
}

impl std::fmt::Debug for ForkDialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ForkDialog")
            .field("layout", &self.layout)
            .field("phase", &self.phase)
            .finish_non_exhaustive()
    }
}

impl ForkDialog {
    pub(super) fn new(
        model: Entity<RepositoryModel>,
        denied: Denied,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let upstream_taken = model.read(cx).snapshot().is_some_and(|snapshot| {
            snapshot
                .remotes
                .iter()
                .any(|remote| remote.name == "upstream")
        });
        let keep_only = denied.remote != "origin" || upstream_taken;
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        ForkDialog {
            model,
            denied,
            layout: if keep_only {
                Layout::KeepOrigin
            } else {
                Layout::ForkAsOrigin
            },
            keep_only,
            phase: Phase::Asking,
            forking: None,
            watch: None,
            task: None,
            focus,
        }
    }

    /// The account's login: the owner of the fork and, with [`Layout::KeepOrigin`], the
    /// name of its remote.
    fn login(&self) -> &str {
        &self.denied.account.login
    }

    /// The question the dialog asks.
    pub fn question(&self) -> String {
        format!(
            "You don't have permission to push to {}. Fork it to your account and push there?",
            self.denied.parent.full_name
        )
    }

    /// The remotes as they will be, one per line: `origin → ada/widgets (your fork)`.
    pub fn layout_lines(&self) -> Vec<String> {
        let parent = &self.denied.parent.full_name;
        let fork = format!("{}/{}", self.login(), parent.name);
        match self.layout {
            Layout::ForkAsOrigin => vec![
                format!("origin → {fork} (your fork)"),
                format!("upstream → {parent}"),
            ],
            Layout::KeepOrigin => vec![
                format!("{} → {parent}", self.denied.remote),
                format!("{} → {fork} (your fork)", self.login()),
            ],
        }
    }

    /// The chosen layout.
    pub fn layout(&self) -> Layout {
        self.layout
    }

    /// Chooses the layout; ignored once the fork started, and when `origin` cannot become
    /// the fork.
    pub fn set_layout(&mut self, layout: Layout, cx: &mut Context<'_, Self>) {
        if self.phase == Phase::Asking && !(self.keep_only && layout == Layout::ForkAsOrigin) {
            self.layout = layout;
            cx.notify();
        }
    }

    /// The progress or the reason it stopped, while there is one.
    pub fn status(&self) -> Option<SharedString> {
        match &self.phase {
            Phase::Asking => None,
            Phase::Forking => Some("Creating the fork on GitHub…".into()),
            Phase::Pushing => Some(format!("Pushing {} to the fork…", self.denied.branch).into()),
            Phase::Stopped(why) => Some(why.clone()),
        }
    }

    /// Forks, waits for the fork, then changes the remotes and pushes.
    pub fn fork(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if matches!(self.phase, Phase::Forking | Phase::Pushing) {
            return;
        }
        let state = AppState::global(cx);
        let (session, writes) = (state.session.clone(), state.github.writes.clone());
        let (account, parent) = (
            self.denied.account.clone(),
            self.denied.parent.full_name.clone(),
        );
        let repo = self.model.read(cx).id;
        let forking =
            cx.new(|cx| Forking::start(session, &writes, account, &parent, Some(repo), cx));
        self.watch = Some(
            cx.observe_in(&forking, window, |this, forking, window, cx| {
                let state = forking.read(cx).state().clone();
                this.fork_changed(state, window, cx);
            }),
        );
        self.forking = Some(forking);
        self.phase = Phase::Forking;
        cx.notify();
    }

    fn fork_changed(&mut self, state: ForkState, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.phase != Phase::Forking {
            return;
        }
        match state {
            ForkState::Requesting | ForkState::Creating { .. } => {}
            ForkState::Ready(fork) => self.push_to(&fork, window, cx),
            ForkState::Refused(why) => self.stop(why, cx),
            ForkState::TimedOut(_) => self.stop(
                "GitHub is still creating the fork. Try again in a moment.".to_owned(),
                cx,
            ),
            ForkState::Cancelled => self.stop("Stopped.".to_owned(), cx),
        }
    }

    fn stop(&mut self, why: String, cx: &mut Context<'_, Self>) {
        self.phase = Phase::Stopped(why.into());
        self.forking = None;
        self.watch = None;
        cx.notify();
    }

    /// The fork exists: arranges the remotes as chosen and pushes the branch with its
    /// upstream set, as one network job.
    fn push_to(&mut self, fork: &Repo, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.forking = None;
        self.watch = None;
        self.phase = Phase::Pushing;
        // The fork is reached the way the refused remote is: over HTTPS or over SSH.
        let over_http = self.model.read(cx).snapshot().is_some_and(|snapshot| {
            snapshot
                .remotes
                .iter()
                .find(|remote| remote.name == self.denied.remote.as_str())
                .is_some_and(|remote| remote.fetch_url.starts_with_str("http"))
        });
        let url = if over_http {
            fork.clone_url.clone()
        } else {
            fork.ssh_url.clone()
        };
        let (layout, refused, branch, login) = (
            self.layout,
            self.denied.remote.clone(),
            self.denied.branch.clone(),
            self.login().to_owned(),
        );
        let (access, runtime) = network_access(cx);
        let label = format!("Pushing {branch} to {}", fork.full_name);
        let job = git_jobs::network_job(label, access, runtime, move |job, net| {
            let repository = job.repository();
            // A retry after a push that failed finds the remotes already arranged: they are
            // left as they are, never renamed or added twice.
            let remotes = repository.remotes()?;
            let at_fork = |name: &str| {
                let fork = lycoris_git::parse_remote_url(url.as_bytes().as_bstr());
                remotes.iter().any(|remote| {
                    remote.name == name
                        && fork.is_some()
                        && lycoris_git::parse_remote_url(remote.fetch_url.as_bstr()) == fork
                })
            };
            let (push_remote, changes) = match layout {
                Layout::ForkAsOrigin if at_fork(&refused) => (
                    refused.clone(),
                    format!("Renamed remote {refused} to upstream\nAdded remote {refused}: {url}"),
                ),
                Layout::ForkAsOrigin => {
                    repository.rename_remote(&refused, "upstream")?;
                    repository.add_remote(&refused, &url)?;
                    (
                        refused.clone(),
                        format!(
                            "Renamed remote {refused} to upstream\nAdded remote {refused}: {url}"
                        ),
                    )
                }
                Layout::KeepOrigin => {
                    if !at_fork(&login) {
                        repository.add_remote(&login, &url)?;
                    }
                    (login.clone(), format!("Added remote {login}: {url}"))
                }
            };
            let request = PushRequest {
                remote: push_remote.clone(),
                branch: Some(branch.clone()),
                set_upstream: true,
                ..PushRequest::default()
            };
            let outcome = repository.push(
                &request,
                net,
                |progress| job.report(progress),
                job.interrupt(),
            )?;
            Ok::<_, GitError>((outcome, push_remote, changes))
        });
        let task = self.model.update(cx, |model, cx| model.enqueue(job, cx));
        let repo = self.model.read(cx).id;
        let (account, fork_name, branch) = (
            self.denied.account.clone(),
            fork.full_name.to_string(),
            self.denied.branch.clone(),
        );
        let window_handle = window.window_handle();
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            cx.update_window(window_handle, |_, window, cx| {
                this.update(cx, |this, cx| {
                    this.task = None;
                    match result {
                        Ok(outcome) => {
                            let (pushed, remote, changes) = outcome.value;
                            // Only this dialog: a prompt sheet covering it stays.
                            crate::file_history::close_if_shown(cx.entity_id(), window, cx);
                            let center = AppState::global(cx).notices.clone();
                            match pushed {
                                PushOutcome::Pushed { .. } => {
                                    center.update(cx, |center, cx| {
                                        // The denied push is settled: its banner goes.
                                        center.dismiss_where(
                                            |notice| {
                                                notice.scope == Some(repo)
                                                    && notice
                                                        .title
                                                        .starts_with("You don't have permission")
                                            },
                                            cx,
                                        );
                                    });
                                    notices::post(
                                        NewNotice::success(format!(
                                            "Forked to {fork_name} and pushed {branch}"
                                        ))
                                        .detail(changes)
                                        .scope(repo),
                                        cx,
                                    );
                                }
                                PushOutcome::Rejected { reason, .. } => {
                                    let context = rejection::Context {
                                        remote,
                                        account: Some(account.clone()),
                                        forced: false,
                                    };
                                    center.update(cx, |center, cx| {
                                        rejection::post(center, repo, &reason, &context, cx);
                                    });
                                }
                            }
                        }
                        Err(error) => {
                            this.phase = Phase::Stopped(
                                format!("The fork exists, but the push didn't finish: {error}")
                                    .into(),
                            );
                        }
                    }
                    cx.notify();
                })
                .ok();
            })
            .ok();
        }));
        cx.notify();
    }

    /// Closes the dialog; a fork that is still being waited for is no longer asked about.
    fn cancel(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if let Some(forking) = self.forking.take() {
            forking.update(cx, Forking::cancel);
        }
        close_dialog(window, cx);
    }
}

impl Focusable for ForkDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for ForkDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let busy = matches!(self.phase, Phase::Forking | Phase::Pushing);
        let stopped = matches!(self.phase, Phase::Stopped(_));
        let view = cx.entity().downgrade();
        let keep = Checkbox::new(
            "fork-keep-origin",
            CheckState::from(self.layout == Layout::KeepOrigin),
        )
        .label(format!(
            "Keep {} and add the fork as “{}”",
            self.denied.remote,
            self.login()
        ))
        .disabled(self.keep_only || self.phase != Phase::Asking)
        .on_change(move |state, _, cx| {
            let layout = if state == CheckState::Checked {
                Layout::KeepOrigin
            } else {
                Layout::ForkAsOrigin
            };
            view.update(cx, |this, cx| this.set_layout(layout, cx)).ok();
        });
        // No Enter default: forking changes the account on GitHub, so it is confirmed on
        // its button.
        Dialog::new("fork-and-push", "Fork and push")
            .on_cancel(close_dialog)
            .child(
                div()
                    .id("fork-body")
                    .track_focus(&self.focus)
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .type_style(theme.typography.md())
                            .text_color(colors.text_secondary)
                            .child(self.question()),
                    )
                    .child(
                        div()
                            .debug_selector(|| "fork-layout".into())
                            .flex()
                            .flex_col()
                            .gap_1()
                            .font_family(theme.typography.code_family.clone())
                            .type_style(theme.typography.code_sm())
                            .children(self.layout_lines()),
                    )
                    .child(keep)
                    .children(self.status().map(|status| {
                        div()
                            .debug_selector(|| "fork-status".into())
                            .type_style(theme.typography.sm())
                            .text_color(if stopped {
                                colors.danger
                            } else {
                                colors.text_secondary
                            })
                            .child(status)
                    })),
            )
            .footer(
                Button::new("fork-cancel", "Cancel")
                    .ghost()
                    .on_click(cx.listener(|this, _, window, cx| this.cancel(window, cx))),
            )
            .footer(
                Button::new("fork-confirm", "Fork and push")
                    .primary()
                    .disabled(busy)
                    .on_click(cx.listener(|this, _, window, cx| this.fork(window, cx))),
            )
    }
}
