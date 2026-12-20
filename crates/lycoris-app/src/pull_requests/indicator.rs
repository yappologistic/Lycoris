//! The title-bar pull request indicator: the current branch's pull request as
//! "#418" in its state's colour with its icon, and its checks as their state's icon and a
//! count. Below the sidebar's rail breakpoint the create button and the checks keep only
//! their icons and numbers, so the title bar's slots leave room for the palette trigger.
//!
//! - Hovering shows the title, the review decision and the checks summary; clicking the
//!   number opens the pull request's detail ([`OpenPullRequest`]); clicking the checks opens
//!   the checks popover.
//! - A published branch without a pull request shows "Create pull request…" (Ctrl+R).
//! - An unpublished or detached branch, a repository without a GitHub remote, or no account
//!   for its host shows nothing, and nothing is sent to GitHub.
//!
//! The indicator also tells the sync service what to follow: the active repository's current
//! branch ([`branch_target`]) and its GitHub repository's open pull requests, whenever the
//! branch, its upstream or the accounts change.

use gpui::{
    AnyElement, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    MouseButton, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, Window, div, prelude::FluentBuilder as _,
};
use lycoris_assets::IconName;
use lycoris_github::{CheckRollup, PullState, PullSummary, ReviewDecision, RollupState};
use lycoris_state::{RefreshScope, SyncService};
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::{Icon, PopoverAnchor, StateTone, StyledExt as _, Tooltip};

use super::actions::{Create, OpenPullRequest};
use super::checks::{ChecksPopover, rollup_icon, summary};
use super::context::{branch_target, github_repo};
use super::urls::parse_pull;
use crate::AppState;
use crate::active_repository::ActiveRepository;
use crate::diff_pane::shortcut_text;

/// The indicator's view.
pub(crate) struct PullRequestIndicator {
    repository: ActiveRepository,
    sync: Entity<SyncService>,
    popover: Option<Entity<ChecksPopover>>,
    _subscriptions: Vec<Subscription>,
}

impl std::fmt::Debug for PullRequestIndicator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PullRequestIndicator")
            .field("popover", &self.popover.is_some())
            .finish_non_exhaustive()
    }
}

impl PullRequestIndicator {
    /// Creates the indicator for the main window and starts following the current branch.
    pub(crate) fn new(window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let scope = RefreshScope::HEAD | RefreshScope::BRANCHES | RefreshScope::REMOTES;
        let repository = ActiveRepository::new(scope, window, cx, |this: &mut Self, _, cx| {
            this.follow(cx);
        });
        let state = AppState::global(cx);
        let (sync, session) = (state.sync.clone(), state.session.clone());
        let subscriptions = vec![
            cx.observe(&sync, |_, _, cx| cx.notify()),
            cx.observe(&session, |this, _, cx| this.follow(cx)),
        ];
        let mut indicator = PullRequestIndicator {
            repository,
            sync,
            popover: None,
            _subscriptions: subscriptions,
        };
        indicator.follow(cx);
        indicator
    }

    /// Points the sync service at the current branch and the repository's open pull
    /// requests, when either changed.
    fn follow(&mut self, cx: &mut Context<'_, Self>) {
        let snapshot = self.repository.snapshot(cx);
        let target = snapshot
            .as_ref()
            .and_then(|snapshot| branch_target(snapshot, cx));
        let repository = snapshot
            .as_ref()
            .and_then(|snapshot| github_repo(snapshot))
            .filter(|github| github.has_account(cx))
            .map(|github| (github.host, github.repo));
        if self.sync.read(cx).target() != target.as_ref() {
            self.popover = None;
        }
        self.sync.update(cx, |sync, cx| {
            sync.set_repository(repository, cx);
            sync.set_target(target, cx);
        });
        cx.notify();
    }

    /// Opens the checks popover, or closes it.
    pub(crate) fn toggle_checks(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.popover.take().is_some() {
            cx.notify();
            return;
        }
        let sync = self.sync.clone();
        let popover = cx.new(|cx| ChecksPopover::new(sync, window, cx));
        cx.subscribe(&popover, |this, _, _: &gpui::DismissEvent, cx| {
            this.popover = None;
            cx.notify();
        })
        .detach();
        self.popover = Some(popover);
        cx.notify();
    }
}

/// A pull request's icon and tone (04 rule 59: the shape alone tells the states apart).
pub(crate) fn pull_look(pull: &PullSummary) -> (IconName, StateTone) {
    match pull.state {
        PullState::Open if pull.draft => (IconName::GitPullRequestDraft, StateTone::Neutral),
        PullState::Open => (IconName::GitPullRequest, StateTone::Success),
        PullState::Merged => (IconName::GitMerge, StateTone::Merged),
        PullState::Closed => (IconName::GitPullRequestClosed, StateTone::Danger),
    }
}

/// The checks' combined state and count ("4/4", "1 failing"; `compact` drops the word, keeping
/// "1"), `None` without checks.
pub(crate) fn checks_look(rollup: &CheckRollup, compact: bool) -> Option<(RollupState, String)> {
    let counts = rollup.counts();
    let total = rollup.checks.len();
    let state = rollup.state()?;
    let text = match state {
        RollupState::Failure if compact => counts.failure.to_string(),
        RollupState::Failure => format!("{} failing", counts.failure),
        RollupState::Pending => format!("{}/{total}", total - counts.pending),
        RollupState::Success => format!("{total}/{total}"),
    };
    Some((state, text))
}

/// The hover text: the title, the state and review decision, and the checks.
pub(crate) fn hover_text(pull: &PullSummary, checks: Option<&CheckRollup>) -> String {
    let state = match pull.state {
        PullState::Open if pull.draft => "Draft",
        PullState::Open => "Open",
        PullState::Merged => "Merged",
        PullState::Closed => "Closed",
    };
    let review = match pull.review_decision {
        Some(ReviewDecision::Approved) => Some("Approved"),
        Some(ReviewDecision::ChangesRequested) => Some("Changes requested"),
        Some(ReviewDecision::ReviewRequired) => Some("Review required"),
        _ => None,
    };
    let checks = checks
        .filter(|rollup| !rollup.checks.is_empty())
        .map(summary);
    [
        Some(format!("#{} {}", pull.number, pull.title)),
        Some(state.to_owned()),
    ]
    .into_iter()
    .chain([review.map(str::to_owned), checks])
    .flatten()
    .collect::<Vec<_>>()
    .join(" · ")
}

impl Render for PullRequestIndicator {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let sync = self.sync.read(cx);
        if sync.target().is_none() {
            return div().into_any_element();
        }
        let branch = sync.branch().clone();
        // Narrow windows keep only the shapes and numbers, so the title bar's slots leave
        // room for the palette trigger (the words are in the tooltips).
        let compact = window.viewport_size().width < metrics::SIDEBAR_RAIL_BREAKPOINT;
        let theme = cx.theme();
        let (colors, typography) = (theme.colors, theme.typography.clone());
        let segment = |id: &'static str| {
            div()
                .id(id)
                .flex()
                .items_center()
                .gap_1p5()
                .h(metrics::CONTROL_HEIGHT)
                .px_2()
                .rounded(metrics::RADIUS_MD)
                .type_style(typography.md_medium())
                .whitespace_nowrap()
                .cursor_pointer()
                .hover(move |style| style.bg(colors.hover_app))
        };
        let checks = branch
            .checks
            .as_ref()
            .and_then(|rollup| checks_look(rollup, compact))
            .map(|(state, count)| {
                segment("pull-request-checks")
                    .debug_selector(|| "pull-request-checks".into())
                    .tooltip(Tooltip::builder("Checks", None))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _: &gpui::MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            this.toggle_checks(window, cx);
                        }),
                    )
                    // A shape per state, not only a colour.
                    .child({
                        let (icon, color) = rollup_icon(state, &colors);
                        Icon::new(icon).size(metrics::ICON_SM).color(color)
                    })
                    .child(
                        div()
                            .type_style(typography.sm())
                            .text_color(colors.text_secondary)
                            .child(count),
                    )
            });
        let main: AnyElement = if let Some(pull) = &branch.pull {
            let (icon, tone) = pull_look(pull);
            let color = tone.color(&colors);
            let url = pull.url.clone();
            let open = parse_pull(&url).map(|(repo, number)| OpenPullRequest { repo, number });
            segment("pull-request-number")
                .debug_selector(|| "pull-request-number".into())
                .tooltip(Tooltip::builder(
                    hover_text(pull, branch.checks.as_ref()),
                    None,
                ))
                // The detail when the page names a pull request, else the page itself.
                .on_click(move |_, window, cx| match &open {
                    Some(open) => window.dispatch_action(Box::new(open.clone()), cx),
                    None => crate::github_status::open_web(&url, cx),
                })
                .child(Icon::new(icon).size(metrics::ICON_MD).color(color))
                .child(
                    div()
                        .text_color(color)
                        .child(SharedString::from(format!("#{}", pull.number))),
                )
                .into_any_element()
        } else {
            let shortcut = window
                .focused(cx)
                .and_then(|focus| shortcut_text(&Create, &focus, window, cx));
            segment("pull-request-create")
                .debug_selector(|| "pull-request-create".into())
                .text_color(colors.text_primary)
                .tooltip(Tooltip::builder(super::CREATE_NAME, shortcut))
                .on_click(|_, window, cx| window.dispatch_action(Box::new(Create), cx))
                .child(
                    Icon::new(IconName::GitPullRequest)
                        .size(metrics::ICON_MD)
                        .color(colors.icon_default),
                )
                .when(!compact, |segment| segment.child(super::CREATE_NAME))
                .into_any_element()
        };
        let row = div().flex().items_center().child(main).children(checks);
        PopoverAnchor::new(row)
            .popover(self.popover.clone())
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lycoris_github::{Check, CheckOutcome, PullHead};

    fn pull(state: PullState, draft: bool) -> PullSummary {
        PullSummary {
            number: 418,
            title: "Back off fetches".to_owned(),
            state,
            draft,
            url: String::new(),
            author: None,
            base: "main".to_owned(),
            head: PullHead {
                branch: "fetch".to_owned(),
                sha: String::new(),
                repo: None,
            },
            updated_at: chrono::DateTime::default(),
            maintainer_can_modify: None,
            review_decision: Some(ReviewDecision::Approved),
            checks: None,
        }
    }

    fn rollup(outcomes: &[CheckOutcome]) -> CheckRollup {
        CheckRollup {
            checks: outcomes
                .iter()
                .map(|outcome| Check {
                    name: "build".to_owned(),
                    outcome: *outcome,
                    started_at: None,
                    completed_at: None,
                    details_url: None,
                    workflow_run_id: None,
                })
                .collect(),
        }
    }

    #[test]
    fn each_state_has_its_own_shape_and_tone() {
        let looks = [
            pull_look(&pull(PullState::Open, false)),
            pull_look(&pull(PullState::Open, true)),
            pull_look(&pull(PullState::Merged, false)),
            pull_look(&pull(PullState::Closed, false)),
        ];
        assert_eq!(
            looks,
            [
                (IconName::GitPullRequest, StateTone::Success),
                (IconName::GitPullRequestDraft, StateTone::Neutral),
                (IconName::GitMerge, StateTone::Merged),
                (IconName::GitPullRequestClosed, StateTone::Danger),
            ]
        );
    }

    #[test]
    fn checks_show_failures_first_then_progress() {
        use CheckOutcome::{Failure, Pending, Success};
        assert_eq!(
            checks_look(&rollup(&[Success, Failure, Pending]), false),
            Some((RollupState::Failure, "1 failing".to_owned()))
        );
        assert_eq!(
            checks_look(&rollup(&[Success, Failure, Pending]), true),
            Some((RollupState::Failure, "1".to_owned())),
            "a narrow title bar keeps the number beside the failure icon"
        );
        assert_eq!(
            checks_look(&rollup(&[Success, Pending]), true),
            Some((RollupState::Pending, "1/2".to_owned()))
        );
        assert_eq!(
            checks_look(&rollup(&[Success, Success]), false),
            Some((RollupState::Success, "2/2".to_owned()))
        );
        assert_eq!(checks_look(&rollup(&[]), false), None);
    }

    #[test]
    fn the_hover_text_names_title_state_review_and_checks() {
        let checks = rollup(&[CheckOutcome::Success]);
        assert_eq!(
            hover_text(&pull(PullState::Open, false), Some(&checks)),
            "#418 Back off fetches · Open · Approved · 1 of 1 checks passed"
        );
        assert_eq!(
            hover_text(&pull(PullState::Merged, false), None),
            "#418 Back off fetches · Merged · Approved"
        );
    }
}
