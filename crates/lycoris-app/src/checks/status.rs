//! How a run, job, step or check run's state is drawn: a Lucide status icon in a
//! semantic colour, spinning while it runs, and the durations and ages beside it. Shared by
//! the checks view and the Actions screen.

use chrono::{DateTime, TimeDelta, Utc};
use lycoris_assets::IconName;
use lycoris_github::{CheckOutcome, RunState};
use lycoris_ui::StateTone;

/// A status icon: which glyph, its colour, and whether it spins.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Status {
    /// The glyph.
    pub(crate) icon: IconName,
    /// Its colour.
    pub(crate) tone: StateTone,
    /// Drawn as a spinner (running).
    pub(crate) spinning: bool,
}

impl Status {
    const fn new(icon: IconName, tone: StateTone, spinning: bool) -> Status {
        Status {
            icon,
            tone,
            spinning,
        }
    }

    /// circle-check success, circle-x danger, loader-circle spinning warning, circle-dashed
    /// queued, circle-slash neutral (cancelled, skipped); a run awaiting approval or an
    /// environment warns without spinning.
    pub(crate) fn of_run(state: RunState) -> Status {
        match state {
            RunState::Success => Status::new(IconName::CircleCheck, StateTone::Success, false),
            RunState::Failure => Status::new(IconName::CircleX, StateTone::Danger, false),
            RunState::InProgress => Status::new(IconName::LoaderCircle, StateTone::Warning, true),
            RunState::Queued => Status::new(IconName::CircleDashed, StateTone::Neutral, false),
            RunState::Waiting | RunState::ActionRequired => {
                Status::new(IconName::CircleDashed, StateTone::Warning, false)
            }
            RunState::Cancelled | RunState::Skipped | RunState::Neutral => {
                Status::new(IconName::CircleSlash, StateTone::Neutral, false)
            }
        }
    }

    /// The same glyphs for another app's check run.
    pub(crate) fn of_check(outcome: CheckOutcome) -> Status {
        match outcome {
            CheckOutcome::Success => Status::of_run(RunState::Success),
            CheckOutcome::Failure => Status::of_run(RunState::Failure),
            CheckOutcome::Pending => Status::of_run(RunState::InProgress),
            CheckOutcome::Cancelled => Status::of_run(RunState::Cancelled),
            CheckOutcome::Neutral | CheckOutcome::Skipped => Status::of_run(RunState::Neutral),
        }
    }
}

/// A duration as rows show it: "45s", "3m 12s", "1h 4m". Empty for `None`.
pub(crate) fn duration_text(duration: Option<TimeDelta>) -> String {
    let Some(duration) = duration else {
        return String::new();
    };
    let seconds = duration.num_seconds().max(0);
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3600 => format!("{}m {}s", seconds / 60, seconds % 60),
        _ => format!("{}h {}m", seconds / 3600, (seconds % 3600) / 60),
    }
}

/// The clock's now as a date, for running durations (pinned in goldens).
pub(crate) fn now() -> DateTime<Utc> {
    DateTime::from_timestamp(crate::clock::now(), 0).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_read_like_the_design() {
        let text = |seconds| duration_text(Some(TimeDelta::seconds(seconds)));
        assert_eq!(text(45), "45s");
        assert_eq!(text(192), "3m 12s");
        assert_eq!(text(3840), "1h 4m");
        assert_eq!(text(-5), "0s");
        assert_eq!(duration_text(None), "");
    }

    #[test]
    fn running_spins_and_failures_are_danger() {
        assert!(Status::of_run(RunState::InProgress).spinning);
        assert_eq!(Status::of_run(RunState::Failure).tone, StateTone::Danger);
        assert_eq!(
            Status::of_check(CheckOutcome::Pending),
            Status::of_run(RunState::InProgress)
        );
        assert_eq!(
            Status::of_run(RunState::Skipped).icon,
            IconName::CircleSlash
        );
    }
}
