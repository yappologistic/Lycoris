//! The title-bar sync button: the git verb it will run with the
//! ahead/behind counts ("↑ 2 Push"), a spinner and "Pushing…" while it works, Cancel on hover,
//! a right-click menu of every sync command, and the question a diverged pull asks.

use gpui::{
    AnyElement, App, Context, Entity, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Window, div, prelude::FluentBuilder as _,
};
use lycoris_assets::IconName;
use lycoris_git::{Progress, PullMode};
use lycoris_state::{RefreshScope, RepoSnapshot, RepositoryModel};
use lycoris_theme::{ActiveTheme as _, Typography, metrics};
use lycoris_ui::{
    Button, CheckState, Checkbox, Icon, Menu, MenuEntry, PopoverAnchor, PopoverPadding,
    PopoverSurface, Spinner, StyledExt as _, Tooltip, popover_at,
};

use super::controller::{RunningState, SyncController};
use super::push_guard::destination_label;
use super::verb::SyncVerb;
use super::{Fetch, ForcePush, Pull, Push};
use crate::active_repository::ActiveRepository;
use crate::diff_pane::shortcut_text;

/// The sync button's view.
pub(crate) struct SyncButton {
    controller: Entity<SyncController>,
    repository: ActiveRepository,
    hovered: bool,
    /// The open right-click menu and where it opened.
    menu: Option<(gpui::Point<gpui::Pixels>, Entity<Menu>)>,
    /// "Remember for this repository" in the diverged-pull question.
    remember: bool,
    _subscriptions: Vec<Subscription>,
}

impl SyncButton {
    /// Creates the button for the main window.
    pub(crate) fn new(
        controller: Entity<SyncController>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> SyncButton {
        // CONFIG: the label names a destination the configuration decides.
        let scope = RefreshScope::HEAD
            | RefreshScope::BRANCHES
            | RefreshScope::REMOTES
            | RefreshScope::CONFIG;
        let repository = ActiveRepository::new(scope, window, cx, |_, _, cx| cx.notify());
        let tasks = crate::AppState::global(cx).tasks.clone();
        let subscriptions = vec![
            cx.observe(&controller, |_, _, cx| cx.notify()),
            // git's progress arrives through the task centre, which also reports work the
            // button does not show, such as a command that prints for hours.
            cx.observe(&tasks, |button, _, cx| {
                if button.controller.read(cx).running(cx).is_some() {
                    cx.notify();
                }
            }),
        ];
        SyncButton {
            controller,
            repository,
            hovered: false,
            menu: None,
            remember: false,
            _subscriptions: subscriptions,
        }
    }

    fn open_menu(
        &mut self,
        position: gpui::Point<gpui::Pixels>,
        snapshot: &RepoSnapshot,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let verb = SyncVerb::of(snapshot);
        let has_remote = !snapshot.remotes.is_empty();
        let on_branch = snapshot.head.branch_name().is_some() && snapshot.head.oid().is_some();
        let tracking = matches!(
            verb,
            SyncVerb::Push { .. } | SyncVerb::Pull { .. } | SyncVerb::Fetch
        ) && on_branch
            && has_remote
            && tracks_upstream(snapshot);
        // A force push replaces the branch a push goes to, when it is known here.
        let replaces = self
            .controller
            .read(cx)
            .active_model(cx)
            .is_some_and(|model| super::force_push::Plan::for_model(&model, cx).is_some());
        let focus = window.focused(cx);
        let shortcut = |action: &dyn gpui::Action, window: &Window, cx: &App| {
            focus
                .as_ref()
                .and_then(|focus| shortcut_text(action, focus, window, cx))
        };
        let fetch_key = shortcut(&Fetch, window, cx);
        let pull_key = shortcut(&Pull, window, cx);
        let push_key = shortcut(&Push, window, cx);
        let controller = self.controller.clone();
        let run = move |f: fn(&mut SyncController, &mut Context<'_, SyncController>)| {
            let controller = controller.clone();
            move |_: &mut Window, cx: &mut App| controller.update(cx, f)
        };
        let menu = Menu::build(window, cx, |menu| {
            let with_key = |entry: MenuEntry, key: Option<SharedString>| match key {
                Some(key) => entry.shortcut(key),
                None => entry,
            };
            menu.entry(with_key(
                MenuEntry::new("Fetch", run(|c, cx| c.fetch(false, cx))).disabled(!has_remote),
                fetch_key,
            ))
            .separator()
            .entry(with_key(
                MenuEntry::new("Pull", run(|c, cx| c.pull(PullMode::Configured, cx)))
                    .disabled(!tracking),
                pull_key,
            ))
            .entry(
                MenuEntry::new("Pull (merge)", run(|c, cx| c.pull(PullMode::Merge, cx)))
                    .disabled(!tracking),
            )
            .entry(
                MenuEntry::new("Pull (rebase)", run(|c, cx| c.pull(PullMode::Rebase, cx)))
                    .disabled(!tracking),
            )
            .separator()
            .entry(with_key(
                MenuEntry::new("Push", run(SyncController::push))
                    .disabled(!(on_branch && has_remote)),
                push_key,
            ))
            .entry(
                MenuEntry::new("Publish branch", run(SyncController::publish_branch))
                    .disabled(!(on_branch && has_remote) || tracks_upstream(snapshot)),
            )
            .entry(
                MenuEntry::new(super::push_to::PUSH_TO, |window, cx| {
                    window.dispatch_action(Box::new(super::PushTo), cx);
                })
                .disabled(!(on_branch && has_remote)),
            )
            .entry(
                MenuEntry::new("Force push…", |window, cx| {
                    window.dispatch_action(Box::new(ForcePush), cx);
                })
                .disabled(!replaces)
                .destructive(),
            )
        });
        cx.subscribe(&menu, |this, _, _: &gpui::DismissEvent, cx| {
            this.menu = None;
            cx.notify();
        })
        .detach();
        self.menu = Some((position, menu));
        cx.notify();
    }

    /// The click handler of the question's `mode` button: pulls that way, remembering the
    /// choice when the box is ticked.
    fn answer(
        &self,
        mode: PullMode,
        cx: &mut Context<'_, Self>,
    ) -> impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static {
        let controller = self.controller.clone();
        cx.listener(move |this, _: &gpui::ClickEvent, _, cx| {
            let remember = std::mem::take(&mut this.remember);
            controller.update(cx, |controller, cx| {
                controller.resolve_divergence(mode, remember, cx);
            });
        })
    }

    /// The question a pull asks when the branch and its upstream both have new commits.
    fn render_divergence(&self, snapshot: &RepoSnapshot, cx: &mut Context<'_, Self>) -> AnyElement {
        let upstream = snapshot
            .head
            .branch_name()
            .and_then(|name| super::verb::current_branch(&snapshot.branches, name))
            .and_then(|branch| branch.upstream.as_ref())
            .map_or_else(|| "its upstream".to_owned(), |up| up.name.to_string());
        let remember = self.remember;
        let merge = self.answer(PullMode::Merge, cx);
        let rebase = self.answer(PullMode::Rebase, cx);
        let view = cx.entity().downgrade();
        let theme = cx.theme();
        let colors = theme.colors;
        let controller = self.controller.clone();
        PopoverSurface::new()
            .padding(PopoverPadding::Form)
            .child(
                div()
                    .w(metrics::SYNC_QUESTION_WIDTH)
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .type_style(theme.typography.md_medium())
                            .text_color(colors.text_primary)
                            .child("Both sides have new commits"),
                    )
                    .child(
                        div()
                            .type_style(theme.typography.md())
                            .text_color(colors.text_secondary)
                            .child(format!(
                                "Your branch and {upstream} have diverged. Merge keeps both \
                                 histories; rebase replays your commits on top."
                            )),
                    )
                    .child(
                        div().debug_selector(|| "sync-remember".into()).child(
                            Checkbox::new("sync-remember", CheckState::from(remember))
                                .label("Remember for this repository")
                                .on_change(move |state, _, cx| {
                                    view.update(cx, |this, cx| {
                                        this.remember = state == CheckState::Checked;
                                        cx.notify();
                                    })
                                    .ok();
                                }),
                        ),
                    )
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(div().debug_selector(|| "sync-ask-cancel".into()).child(
                                Button::new("sync-ask-cancel", "Cancel").ghost().on_click(
                                    move |_, _, cx| {
                                        controller.update(cx, SyncController::dismiss_divergence);
                                    },
                                ),
                            ))
                            .child(
                                div().debug_selector(|| "sync-ask-rebase".into()).child(
                                    Button::new("sync-ask-rebase", "Rebase").on_click(rebase),
                                ),
                            )
                            .child(
                                div().debug_selector(|| "sync-ask-merge".into()).child(
                                    Button::new("sync-ask-merge", "Merge")
                                        .primary()
                                        .on_click(merge),
                                ),
                            ),
                    ),
            )
            .into_any_element()
    }
}

/// Whether the current branch tracks an upstream that still exists.
pub(super) fn tracks_upstream(snapshot: &RepoSnapshot) -> bool {
    snapshot
        .head
        .branch_name()
        .and_then(|name| super::verb::current_branch(&snapshot.branches, name))
        .and_then(|branch| branch.upstream.as_ref())
        .is_some_and(|upstream| matches!(upstream.state, lycoris_git::UpstreamState::Tracking(_)))
}

/// Where a push of the current branch goes, as "origin/main", when that branch is named
/// differently from the local one (a branch made with `git switch -c feature origin/main`).
/// Read from the configuration the repository holds since it was opened: no disk access.
fn renamed_destination(
    model: Option<&Entity<RepositoryModel>>,
    snapshot: &RepoSnapshot,
    cx: &App,
) -> Option<String> {
    let branch = snapshot.head.branch_name()?.to_string();
    let route = model?.read(cx).repository()?.push_route(&branch)?;
    route
        .renamed()
        .then(|| destination_label(&route.remote, &route.destination))
}

/// The word on the idle button: the verb's, or "Push to origin/main" when the push goes to a
/// branch of another name.
fn idle_label(verb: SyncVerb, destination: Option<&str>) -> SharedString {
    match (verb, destination) {
        (SyncVerb::Push { .. }, Some(destination)) => format!("Push to {destination}").into(),
        _ => verb.label().into(),
    }
}

/// The tooltip of the idle button: what clicking does. `destination` as
/// [`renamed_destination`] gives it.
fn idle_tooltip(
    verb: SyncVerb,
    destination: Option<&str>,
    failure: Option<&SharedString>,
) -> SharedString {
    let what = match verb {
        SyncVerb::PublishRepository => "Publish this repository to GitHub".to_owned(),
        SyncVerb::PublishBranch => "Push this branch and track it".to_owned(),
        SyncVerb::Push { ahead } => format!(
            "Push {} to {}",
            commits(ahead),
            destination.unwrap_or("the remote")
        ),
        SyncVerb::Pull { behind, ahead: 0 } => format!("Pull {}", commits(behind)),
        SyncVerb::Pull { behind, ahead } => format!(
            "Pull {} first; {} to push after",
            commits(behind),
            commits(ahead)
        ),
        SyncVerb::Fetch => "Look for new commits".to_owned(),
    };
    match failure {
        Some(reason) => format!("{what}. The last fetch failed: {reason}").into(),
        None => what.into(),
    }
}

/// "1 commit", "3 commits".
fn commits(count: usize) -> String {
    if count == 1 {
        "1 commit".to_owned()
    } else {
        format!("{count} commits")
    }
}

/// The working label with git's progress ("Pushing… 42%").
fn working_text(running: &RunningState) -> String {
    let label = running.op.working_label();
    match running.progress.as_ref().and_then(percent) {
        Some(percent) => format!("{label} {percent}%"),
        None => label.to_owned(),
    }
}

/// How far git's current phase is, in whole percent, when git knows the total.
fn percent(progress: &Progress) -> Option<u64> {
    let total = progress.total.filter(|total| *total > 0)?;
    Some(progress.done.min(total) * 100 / total)
}

impl Render for SyncButton {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let Some(snapshot) = self.repository.snapshot(cx) else {
            return div().into_any_element();
        };
        let controller = self.controller.read(cx);
        let running = controller.running(cx);
        let failure = controller.failure(cx);
        let asking = controller.is_asking_how_to_pull(cx);
        let verb = SyncVerb::of(&snapshot);
        let theme = cx.theme();
        let colors = theme.colors;
        let count = |icon: IconName, value: usize| {
            div()
                .flex()
                .items_center()
                .gap_0p5()
                .child(
                    Icon::new(icon)
                        .size(metrics::ICON_MD)
                        .color(colors.icon_default),
                )
                .child(
                    div()
                        .font_features(Typography::tabular_features())
                        .text_color(colors.text_primary)
                        .child(value.to_string()),
                )
        };

        let mut content = div().flex().items_center().gap_1p5();
        let destination = matches!(verb, SyncVerb::Push { .. })
            .then(|| renamed_destination(self.repository.model(cx), &snapshot, cx))
            .flatten();
        let mut tooltip = idle_tooltip(verb, destination.as_deref(), failure.as_ref());
        if let Some(running) = &running {
            let cancel = self.hovered && running.cancellable;
            tooltip = if running.cancellable {
                "Click to cancel".into()
            } else {
                running.op.working_label().into()
            };
            content = content
                .child(
                    Spinner::new("sync-spinner")
                        .immediate()
                        .size(metrics::ICON_MD),
                )
                .child(div().text_color(colors.text_secondary).child(if cancel {
                    "Cancel".to_owned()
                } else {
                    working_text(running)
                }));
        } else {
            content = match verb {
                SyncVerb::Push { ahead } => content.child(count(IconName::ArrowUp, ahead)),
                SyncVerb::Pull { behind, ahead } => content
                    .child(count(IconName::ArrowDown, behind))
                    .when(ahead > 0, |row| row.child(count(IconName::ArrowUp, ahead))),
                SyncVerb::PublishRepository | SyncVerb::PublishBranch => content.child(
                    Icon::new(IconName::CloudUpload)
                        .size(metrics::ICON_MD)
                        .color(colors.icon_default),
                ),
                SyncVerb::Fetch => content.child(
                    Icon::new(IconName::RefreshCw)
                        .size(metrics::ICON_MD)
                        .color(colors.icon_default),
                ),
            };
            content = content
                .child(
                    div()
                        .max_w(metrics::SYNC_DESTINATION_MAX_WIDTH)
                        .truncate()
                        .text_color(colors.text_secondary)
                        .child(idle_label(verb, destination.as_deref())),
                )
                .when(failure.is_some(), |row| {
                    row.child(
                        div()
                            .size(metrics::STATUS_DOT)
                            .rounded_full()
                            .bg(colors.warning),
                    )
                });
        }

        let is_running = running.is_some();
        let controller = self.controller.clone();
        let menu_snapshot = snapshot.clone();
        let button = div()
            .id("sync-button")
            .debug_selector(|| "sync-button".into())
            .flex()
            .items_center()
            .h(metrics::CONTROL_HEIGHT)
            .px_2()
            .rounded(metrics::RADIUS_MD)
            .type_style(theme.typography.md_medium())
            .text_color(colors.text_primary)
            .cursor_pointer()
            .hover(move |style| style.bg(colors.hover_app))
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                this.hovered = *hovered;
                cx.notify();
            }))
            .tooltip(Tooltip::builder(tooltip, None))
            .on_click(move |_, _, cx| {
                controller.update(cx, |controller, cx| {
                    if is_running {
                        controller.cancel(cx);
                    } else {
                        controller.run_primary(cx);
                    }
                });
            })
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.open_menu(event.position, &menu_snapshot, window, cx);
                }),
            )
            .child(content);

        let question = asking.then(|| self.render_divergence(&snapshot, cx));
        div()
            .child(PopoverAnchor::new(button).popover(question))
            .children(
                self.menu
                    .as_ref()
                    .map(|(position, menu)| popover_at(*position, menu.clone())),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tooltip_says_what_a_click_does() {
        assert_eq!(
            idle_tooltip(SyncVerb::Push { ahead: 1 }, None, None).as_ref(),
            "Push 1 commit to the remote"
        );
        assert_eq!(
            idle_tooltip(
                SyncVerb::Pull {
                    behind: 3,
                    ahead: 2
                },
                None,
                None
            )
            .as_ref(),
            "Pull 3 commits first; 2 commits to push after"
        );
        assert_eq!(
            idle_tooltip(SyncVerb::Fetch, None, Some(&"no network".into())).as_ref(),
            "Look for new commits. The last fetch failed: no network"
        );
        assert_eq!(
            idle_tooltip(SyncVerb::Push { ahead: 2 }, Some("origin/main"), None).as_ref(),
            "Push 2 commits to origin/main",
            "a destination of another name is named"
        );
        assert_eq!(
            idle_label(SyncVerb::Push { ahead: 1 }, Some("origin/main")).as_ref(),
            "Push to origin/main"
        );
        assert_eq!(
            idle_label(SyncVerb::Push { ahead: 1 }, None).as_ref(),
            "Push"
        );
        assert_eq!(
            idle_label(SyncVerb::Fetch, Some("origin/main")).as_ref(),
            "Fetch",
            "only a push says where it goes"
        );
    }

    #[test]
    fn the_working_label_shows_git_progress_when_git_knows_the_total() {
        let running = |done, total| RunningState {
            op: super::super::SyncOp::Push,
            progress: Some(Progress {
                phase: "Writing objects".into(),
                done,
                total,
                bytes: None,
                finished: false,
            }),
            cancellable: true,
        };
        assert_eq!(working_text(&running(21, Some(50))), "Pushing… 42%");
        assert_eq!(
            working_text(&running(80, Some(50))),
            "Pushing… 100%",
            "capped"
        );
        assert_eq!(
            working_text(&running(7, None)),
            "Pushing…",
            "a counting phase"
        );
        assert_eq!(working_text(&running(0, Some(0))), "Pushing…");
    }
}
