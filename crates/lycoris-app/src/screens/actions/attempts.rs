//! Earlier attempts of a run: which attempt the detail shows.
//!
//! A run that was re-run has several attempts; GitHub's run and jobs are the latest one's.
//! The header of such a run has an attempt picker. Choosing an earlier attempt reads that
//! attempt and its jobs (two requests, and only then) and shows them in place of the latest:
//! its state, its jobs and their logs, which are kept by job and attempt like any other.
//! Run controls act on the latest attempt, so they hide while an earlier one is shown.

use std::sync::Arc;

use gpui::{App, Task, Window};
use lycoris_state::{ActionsReadError, RunDetail, RunWithJobs};
use lycoris_theme::metrics;
use lycoris_ui::{Select, Surface};

/// The picker's label of attempt `number` of `latest`.
pub(crate) fn attempt_label(number: u32, latest: u32) -> String {
    if number == latest {
        format!("Attempt {number} (latest)")
    } else {
        format!("Attempt {number}")
    }
}

/// An earlier attempt chosen in the picker.
struct Earlier {
    number: u32,
    /// The attempt and its jobs once read, shaped as the detail the view draws (an earlier
    /// attempt has no artifacts, annotations or pending reviews of its own here).
    detail: Option<Arc<RunDetail>>,
    _load: Task<()>,
}

/// Which attempt a run's detail shows: the latest, or an earlier one.
#[derive(Default)]
pub(crate) struct Attempts {
    earlier: Option<Earlier>,
}

impl Attempts {
    /// The earlier attempt chosen, if one is: shown once read, loading until then.
    pub(crate) fn earlier(&self) -> Option<u32> {
        self.earlier.as_ref().map(|earlier| earlier.number)
    }

    /// The earlier attempt's detail once it is read. `None` while the latest shows, and
    /// while the chosen attempt loads.
    pub(crate) fn detail(&self) -> Option<&Arc<RunDetail>> {
        self.earlier.as_ref()?.detail.as_ref()
    }

    /// Back to the latest attempt.
    pub(crate) fn show_latest(&mut self) {
        self.earlier = None;
    }

    /// Attempt `number` was chosen and `load` reads it.
    pub(crate) fn show_earlier(&mut self, number: u32, load: Task<()>) {
        self.earlier = Some(Earlier {
            number,
            detail: None,
            _load: load,
        });
    }

    /// The read of attempt `number` ended. Ignored when another attempt was chosen since;
    /// an attempt that could not be read gives the latest back.
    pub(crate) fn loaded(&mut self, number: u32, result: Result<RunWithJobs, ActionsReadError>) {
        let Some(earlier) = self.earlier.as_mut().filter(|e| e.number == number) else {
            return;
        };
        match result {
            Ok(attempt) => {
                earlier.detail = Some(Arc::new(RunDetail {
                    run: attempt.run,
                    jobs: attempt.jobs,
                    artifacts: Vec::new(),
                    annotations: Vec::new(),
                    pending_deployments: Vec::new(),
                }));
            }
            Err(_) => self.earlier = None,
        }
    }
}

/// The attempt picker of a run on attempt `latest`, showing `shown`. `on_pick` hears the
/// attempt chosen.
pub(crate) fn attempt_picker(
    latest: u32,
    shown: u32,
    on_pick: impl Fn(u32, &mut Window, &mut App) + 'static,
) -> Select {
    // Newest first, as GitHub lists them.
    let attempts: Vec<u32> = (1..=latest).rev().collect();
    let selected = attempts.iter().position(|number| *number == shown);
    attempts
        .iter()
        .fold(Select::new("actions-attempt"), |select, number| {
            select.option(attempt_label(*number, latest))
        })
        .selected(selected)
        .surface(Surface::Panel)
        .width(metrics::RUN_TITLE_MIN_WIDTH)
        .on_select(move |index, window, cx| {
            if let Some(number) = attempts.get(index) {
                on_pick(*number, window, cx);
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_latest_attempt_says_so() {
        assert_eq!(attempt_label(3, 3), "Attempt 3 (latest)");
        assert_eq!(attempt_label(1, 3), "Attempt 1");
    }

    #[test]
    fn a_read_that_lands_after_another_choice_is_dropped() {
        let failed = || Err(ActionsReadError::NoAccount("github.com".to_owned()));
        let mut attempts = Attempts::default();
        attempts.show_earlier(2, Task::ready(()));
        attempts.loaded(1, failed());
        assert_eq!(attempts.earlier(), Some(2), "attempt 1 is no longer wanted");
        assert!(attempts.detail().is_none(), "attempt 2 still loads");
        attempts.loaded(2, failed());
        assert_eq!(attempts.earlier(), None, "back to the latest");
    }
}
