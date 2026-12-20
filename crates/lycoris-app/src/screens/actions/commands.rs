//! The Actions screen's actions. [`OpenRun`] is a tier-1 item: the Inbox, the pull request
//! checks tab and the checks view dispatch it with data to show a run (and a job's log) in
//! the Actions screen.

use gpui::{Action, actions};
use lycoris_git::RemoteRepo;

actions!(
    screens,
    [
        /// Shows the Actions screen (Ctrl+5).
        Actions,
    ]
);

actions!(
    actions,
    [
        /// Opens the selected run in the runs list (Enter in `RunList`).
        Open,
        /// Moves the focus to the runs list's Branch filter (`/` and Ctrl+F in `RunList`).
        Filter,
        /// Shows every run instead of the newest run of each workflow, or back.
        ToggleAllRuns,
        /// Re-runs the shown run's failed and cancelled jobs, asking about debug logging.
        RerunFailed,
        /// Re-runs every job of the shown run, asking about debug logging.
        RerunAll,
        /// Cancels the shown run while it runs.
        CancelRun,
        /// Approves the shown run of a first-time contributor's fork.
        ApproveRun,
        /// Opens the shown run on GitHub.
        OpenOnGitHub,
        /// Copies the shown run's page on GitHub.
        CopyRunLink,
        /// Opens the "Run workflow" form for the active repository's workflows.
        RunWorkflow,
        /// Asks before force-cancelling the shown run, once a cancel has gone unanswered.
        ForceCancelRun,
    ]
);

/// Shows workflow run `run_id` of `repo` in the Actions screen's run detail, with job
/// `job_id`'s log open when given (a check run's id is its job's id). The run may belong to
/// any repository on a host an account is signed in to: the detail then names the
/// repository. It opens on GitHub instead when nobody is signed in to that host, or while no
/// GitHub repository is active (the Actions screen exists only then).
///
/// Dispatched in code only (it carries data), so it cannot be built from a keymap file; Enter
/// in the runs list is [`Open`].
#[derive(Clone, Debug, PartialEq, Eq, Hash, Action)]
#[action(namespace = actions, no_json)]
pub struct OpenRun {
    /// The hosted repository: host, owner and name.
    pub repo: RemoteRepo,
    /// The workflow run.
    pub run_id: u64,
    /// The job whose log to open.
    pub job_id: Option<u64>,
}

impl OpenRun {
    /// The run's (or the job's) page on GitHub.
    pub fn url(&self) -> String {
        let run = format!(
            "https://{}/{}/{}/actions/runs/{}",
            self.repo.host, self.repo.owner, self.repo.name, self.run_id
        );
        match self.job_id {
            Some(job) => format!("{run}/job/{job}"),
            None => run,
        }
    }
}
