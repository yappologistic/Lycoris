//! Helpers for queuing git jobs from screens.
//!
//! Network operations (fetch, pull, push, deleting remote branches) authenticate through
//! Lycoris: each run binds a private credential socket, and git runs with an environment that
//! points its askpass and credential helper at it. [`network_job`] does that binding inside
//! the job, on the background thread, and narrows the credentials to the GitHub account the
//! repository is bound to (`GitAccess::for_repository`: a bound repository pushes and fetches
//! with its account's token and never another's), so a screen only writes the engine call:
//!
//! ```text
//! let access = AppState::global(cx).session.read(cx).git_access();
//! let runtime = AppState::global(cx).runtime_dir().map(Path::to_path_buf);
//! let job = git_jobs::network_job("Fetching origin", access, runtime, move |job, net| {
//!     job.repository().fetch(&request, net, |p| job.report(p), job.interrupt())
//! });
//! self.fetch_task = Some(model.update(cx, |model, cx| model.enqueue(job, cx)));
//! ```

use std::path::PathBuf;

use lycoris_git::{GitEnv, GitError};
use lycoris_state::{GitAccess, Job, JobContext};

use crate::app_state::scratch_dir;

/// A network job labelled `label` that runs `run` with an environment through which git
/// asks Lycoris for credentials and passphrases.
///
/// `access` comes from `Session::git_access` (narrowed here to the repository's bound
/// account, read when the job runs, so a rebind applies to the next job) and `runtime_dir` from
/// [`AppState::runtime_dir`](crate::AppState::runtime_dir), both taken on the UI thread.
/// Without a runtime directory the socket goes to the repository's git directory. The
/// listener lives until `run` returns, which is when git has exited. Pass
/// [`JobContext::interrupt`] to the engine so the task centre can cancel the job.
pub fn network_job<T, E>(
    label: impl Into<gpui::SharedString>,
    access: GitAccess,
    runtime_dir: Option<PathBuf>,
    run: impl Fn(&JobContext<'_>, &GitEnv) -> Result<T, E> + Send + Sync + 'static,
) -> Job<T, E>
where
    E: From<GitError>,
{
    Job::network(label, move |job| {
        let dir = scratch_dir(runtime_dir.as_deref(), job.repository());
        let access = access.for_repository(job.repo_id());
        let net = access.network_env(&dir, job.repository().env())?;
        run(job, &net.env)
    })
}
