//! The checks popover under the title-bar indicator: every check
//! of the followed commit with its state and duration, Open on GitHub per check, and
//! "Re-run failed" for the workflow runs that failed.
//!
//! Re-running sends one `rerun-failed-jobs` request per failed run, says how many runs were
//! re-run, and asks the sync service to poll the checks again (they were settled, so it had
//! stopped).

use chrono::{DateTime, Utc};
use gpui::{
    App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _,
};
use lycoris_assets::IconName;
use lycoris_github::{ApiError, Check, CheckOutcome, CheckRollup, RollupState};
use lycoris_state::{NewNotice, SyncService};
use lycoris_theme::{ActiveTheme as _, Colors, metrics};
use lycoris_ui::{
    Button, EmptyState, Icon, IconButton, IconButtonSize, PopoverPadding, PopoverSurface, Spinner,
    StyledExt as _, menu_actions,
};

use crate::{AppState, github_status, notices};

/// The popover listing the followed commit's checks. Emits [`DismissEvent`] when done.
pub(crate) struct ChecksPopover {
    sync: Entity<SyncService>,
    focus: FocusHandle,
    rerunning: bool,
    /// Dismissed: nobody reads `note` any more.
    closed: bool,
    /// What the last re-run did.
    note: Option<SharedString>,
}

impl std::fmt::Debug for ChecksPopover {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChecksPopover")
            .field("note", &self.note)
            .finish_non_exhaustive()
    }
}

impl EventEmitter<DismissEvent> for ChecksPopover {}

impl ChecksPopover {
    /// A popover over `sync`'s checks, focused so Esc closes it.
    pub(crate) fn new(
        sync: Entity<SyncService>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        cx.observe(&sync, |_, _, cx| cx.notify()).detach();
        cx.subscribe_self(|this, _: &DismissEvent, _| this.closed = true)
            .detach();
        ChecksPopover {
            sync,
            focus,
            rerunning: false,
            closed: false,
            note: None,
        }
    }

    /// Re-runs the failed jobs of every failed workflow run.
    pub(crate) fn rerun_failed(&mut self, cx: &mut Context<'_, Self>) {
        let sync = self.sync.read(cx);
        let (Some(target), Some(checks)) = (sync.target().cloned(), sync.branch().checks.clone())
        else {
            return;
        };
        let runs = checks.failed_runs();
        let client = AppState::global(cx)
            .session
            .read(cx)
            .client_for_repo(&target.remote());
        let (Some(client), false) = (client, runs.is_empty()) else {
            return;
        };
        self.note = None;
        // Every run is asked for, also when the popover closes after the first one.
        let popover = cx.entity().downgrade();
        let sync = self.sync.clone();
        self.rerunning = true;
        cx.spawn(async move |_, cx| {
            let mut started = 0;
            let mut failure = None;
            for run in &runs {
                match client.rerun_failed(&target.repo, *run).await {
                    Ok(()) => started += 1,
                    Err(error) => failure = Some(error),
                }
            }
            let note = rerun_note(started, failure.as_ref());
            let shown = popover.update(cx, |this, cx| {
                this.rerunning = false;
                this.note = Some(note.clone().into());
                cx.notify();
                !this.closed
            });
            cx.update(|cx| {
                if !shown.unwrap_or(false) {
                    let notice = if failure.is_some() {
                        NewNotice::warning(note)
                    } else {
                        NewNotice::success(note)
                    };
                    notices::post(notice, cx);
                }
                sync.update(cx, SyncService::refresh_checks);
            });
        })
        .detach();
        cx.notify();
    }
}

/// What a re-run says: how many runs started, and why the others did not
/// ([`github_status::failure_note`]: an outage reads calmly).
fn rerun_note(started: usize, failure: Option<&ApiError>) -> String {
    let runs = if started == 1 {
        "1 workflow run".to_owned()
    } else {
        format!("{started} workflow runs")
    };
    match (started, failure) {
        (_, None) => format!("Re-running {runs}"),
        (0, Some(error)) => github_status::failure_note("the re-run", error),
        (_, Some(error)) => format!(
            "Re-running {runs}; {}",
            github_status::failure_note("the rest", error)
        ),
    }
}

/// The icon and colour of a check's state.
pub(crate) fn outcome_icon(outcome: CheckOutcome, colors: &Colors) -> (IconName, gpui::Hsla) {
    match outcome {
        CheckOutcome::Pending => (IconName::LoaderCircle, colors.warning),
        CheckOutcome::Success => (IconName::CircleCheck, colors.success),
        CheckOutcome::Failure => (IconName::CircleX, colors.danger),
        CheckOutcome::Cancelled => (IconName::CircleSlash, colors.danger),
        CheckOutcome::Neutral | CheckOutcome::Skipped => {
            (IconName::CircleSlash, colors.state_neutral)
        }
    }
}

/// The icon and colour of a pull request's combined checks: those of the check outcome they
/// add up to, so the title bar, the branch switcher and the checks popover agree.
pub(crate) fn rollup_icon(state: RollupState, colors: &Colors) -> (IconName, gpui::Hsla) {
    let outcome = match state {
        RollupState::Success => CheckOutcome::Success,
        RollupState::Failure => CheckOutcome::Failure,
        RollupState::Pending => CheckOutcome::Pending,
    };
    outcome_icon(outcome, colors)
}

/// How long a check ran ("1m 12s"), "Running" while it runs, "Queued" before it starts.
pub(crate) fn duration(check: &Check, now: DateTime<Utc>) -> String {
    match (check.outcome, check.started_at, check.completed_at) {
        (_, Some(started), Some(completed)) => short_duration(completed - started),
        (CheckOutcome::Pending, Some(started), None) => {
            format!("Running {}", short_duration(now - started))
        }
        (CheckOutcome::Pending, None, _) => "Queued".to_owned(),
        _ => String::new(),
    }
}

fn short_duration(elapsed: chrono::TimeDelta) -> String {
    let seconds = elapsed.num_seconds().max(0);
    match (seconds / 3600, seconds % 3600 / 60, seconds % 60) {
        (0, 0, s) => format!("{s}s"),
        (0, m, s) => format!("{m}m {s}s"),
        (h, m, _) => format!("{h}h {m}m"),
    }
}

/// The summary line: "3 of 4 checks passed", "1 failing", "2 running".
pub(crate) fn summary(rollup: &CheckRollup) -> String {
    let counts = rollup.counts();
    let total = rollup.checks.len();
    if counts.failure > 0 {
        format!("{} of {total} checks failed", counts.failure)
    } else if counts.pending > 0 {
        format!("{} of {total} checks running", counts.pending)
    } else {
        format!(
            "{} of {total} checks passed",
            counts.success + counts.neutral
        )
    }
}

impl Focusable for ChecksPopover {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for ChecksPopover {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (colors, typography) = (theme.colors, theme.typography.clone());
        let checks = self.sync.read(cx).branch().checks.clone();
        let now = Utc::now();
        let failed_runs = checks
            .as_ref()
            .map_or(0, |checks| checks.failed_runs().len());
        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .px_3()
            .h(cx.theme().panel_header_height())
            .child(
                div()
                    .type_style(typography.sm_medium())
                    .text_color(colors.text_primary)
                    .child(checks.as_ref().map_or("Checks".to_owned(), summary)),
            )
            .when(failed_runs > 0, |header| {
                header.child(
                    div().debug_selector(|| "checks-rerun-failed".into()).child(
                        Button::new("checks-rerun-failed", "Re-run failed")
                            .icon(IconName::RefreshCw)
                            .loading(self.rerunning)
                            .on_click(cx.listener(|this, _, _, cx| this.rerun_failed(cx))),
                    ),
                )
            });
        let body = match &checks {
            None => div()
                .flex()
                .justify_center()
                .p_4()
                .child(Spinner::new("checks-loading"))
                .into_any_element(),
            Some(rollup) if rollup.checks.is_empty() => div()
                .p_3()
                .child(
                    EmptyState::new("No checks")
                        .description("Nothing reported checks for this commit."),
                )
                .into_any_element(),
            Some(rollup) => div()
                .id("checks-list")
                .flex()
                .flex_col()
                .max_h(metrics::CHECKS_LIST_HEIGHT)
                .overflow_y_scroll()
                .pb_1()
                .children(rollup.checks.iter().enumerate().map(|(index, check)| {
                    let (icon, color) = outcome_icon(check.outcome, &colors);
                    let url = check.details_url.clone();
                    div()
                        .id(("check", index))
                        .flex()
                        .items_center()
                        .gap_2()
                        .h(cx.theme().list_row_height())
                        .px_3()
                        .child(Icon::new(icon).size(metrics::ICON_SM).color(color))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .type_style(typography.sm())
                                .text_color(colors.text_primary)
                                .child(check.name.clone()),
                        )
                        .child(
                            div()
                                .type_style(typography.sm())
                                .text_color(colors.text_tertiary)
                                .child(duration(check, now)),
                        )
                        .when_some(url, |row, url| {
                            row.child(
                                IconButton::new(("check-open", index), IconName::ExternalLink)
                                    .size(IconButtonSize::Sm)
                                    // The details page is the check provider's, not GitHub's.
                                    .tooltip("Open details", None)
                                    .on_click(move |_, _, cx| github_status::open_web(&url, cx)),
                            )
                        })
                }))
                .into_any_element(),
        };
        div()
            .track_focus(&self.focus)
            .key_context("ChecksPopover")
            .on_action(cx.listener(|_, _: &menu_actions::Cancel, _, cx| cx.emit(DismissEvent)))
            .on_mouse_down_out(cx.listener(|_, _, _, cx| cx.emit(DismissEvent)))
            .child(
                PopoverSurface::new().padding(PopoverPadding::List).child(
                    div()
                        .w(metrics::CHECKS_POPOVER_WIDTH)
                        .flex()
                        .flex_col()
                        .child(header)
                        .child(body)
                        .when_some(self.note.clone(), |column, note| {
                            column.child(
                                div()
                                    .px_3()
                                    .py_2()
                                    .border_t_1()
                                    .border_color(colors.border_subtle)
                                    .type_style(typography.sm())
                                    .text_color(colors.text_secondary)
                                    .child(note),
                            )
                        }),
                ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone as _;

    fn check(outcome: CheckOutcome, started: Option<i64>, completed: Option<i64>) -> Check {
        let at = |seconds| Utc.timestamp_opt(seconds, 0).single();
        Check {
            name: "build".to_owned(),
            outcome,
            started_at: started.and_then(at),
            completed_at: completed.and_then(at),
            details_url: None,
            workflow_run_id: Some(1),
        }
    }

    #[test]
    fn durations_read_as_people_say_them() {
        let now = Utc.timestamp_opt(10_000, 0).single().unwrap_or_default();
        assert_eq!(
            duration(&check(CheckOutcome::Success, Some(0), Some(72)), now),
            "1m 12s"
        );
        assert_eq!(
            duration(&check(CheckOutcome::Success, Some(0), Some(9)), now),
            "9s"
        );
        assert_eq!(
            duration(&check(CheckOutcome::Failure, Some(0), Some(3_700)), now),
            "1h 1m"
        );
        assert_eq!(
            duration(&check(CheckOutcome::Pending, Some(9_990), None), now),
            "Running 10s"
        );
        assert_eq!(
            duration(&check(CheckOutcome::Pending, None, None), now),
            "Queued"
        );
    }

    #[test]
    fn the_summary_leads_with_failures_then_running_checks() {
        use CheckOutcome::{Failure, Pending, Skipped, Success};
        let rollup = |outcomes: &[CheckOutcome]| CheckRollup {
            checks: outcomes.iter().map(|o| check(*o, None, None)).collect(),
        };
        assert_eq!(
            summary(&rollup(&[Success, Failure, Pending])),
            "1 of 3 checks failed"
        );
        assert_eq!(
            summary(&rollup(&[Success, Pending])),
            "1 of 2 checks running"
        );
        assert_eq!(
            summary(&rollup(&[Success, Skipped])),
            "2 of 2 checks passed"
        );
    }

    #[test]
    fn rerun_notes_count_runs_and_quote_refusals() {
        let forbidden = ApiError::Http {
            status: gpui::http_client::http::StatusCode::FORBIDDEN,
            message: None,
        };
        let outage = ApiError::Http {
            status: gpui::http_client::http::StatusCode::SERVICE_UNAVAILABLE,
            message: None,
        };
        assert_eq!(rerun_note(1, None), "Re-running 1 workflow run");
        assert_eq!(rerun_note(2, None), "Re-running 2 workflow runs");
        assert_eq!(
            rerun_note(0, Some(&forbidden)),
            "GitHub refused the re-run: GitHub answered 403 Forbidden"
        );
        assert_eq!(
            rerun_note(1, Some(&outage)),
            "Re-running 1 workflow run; GitHub is having trouble right now; try the rest again in \
             a moment."
        );
    }
}
