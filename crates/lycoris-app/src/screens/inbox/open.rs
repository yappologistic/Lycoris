//! Opening a thread's subject: pull requests, issues and workflow runs in
//! Lycoris, in any repository, through their screens' open actions; everything else on
//! GitHub.
//!
//! A workflow-run notification names the workflow, the outcome and the branch but not the
//! run, so its run is looked up: of that workflow's runs on that branch, the one that ended as
//! the notification says by the time it was sent ([`notified_run`]). When none
//! matches (or the lookup fails) the repository's Actions page opens on GitHub instead.

use chrono::{DateTime, TimeDelta, Utc};
use gpui::{Action as _, App, Window};
use lycoris_git::RemoteRepo;
use lycoris_github::{
    Host, RunFilter, RunOutcome, RunState, SubjectTarget, WorkflowRun, WorkflowRunSubject,
};
use lycoris_state::InboxThread;

use crate::AppState;
use crate::navigation::in_main_window;
use crate::pull_requests::OpenPullRequest;
use crate::screens::actions::OpenRun;
use crate::screens::issues::OpenIssue;

/// What opening a thread does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum OpenPlan {
    /// Show the pull request in the Pull requests screen.
    PullRequest(OpenPullRequest),
    /// Show the issue in the Issues screen.
    Issue(OpenIssue),
    /// Find the run `subject` is about, notified at `at`, then show it in the Actions screen;
    /// `fallback` opens if there is none.
    Run {
        repo: RemoteRepo,
        subject: WorkflowRunSubject,
        at: DateTime<Utc>,
        fallback: String,
    },
    /// Open this page on GitHub.
    Browser(String),
}

/// The hosted repository a thread belongs to.
pub(crate) fn remote_repo(thread: &InboxThread) -> RemoteRepo {
    RemoteRepo {
        host: thread.host.clone(),
        owner: thread.thread.repository.owner.clone(),
        name: thread.thread.repository.name.clone(),
    }
}

/// The thread's page on GitHub, at its newest comment when it has one.
pub(crate) fn web_url(thread: &InboxThread) -> Option<String> {
    let host = Host::new(&thread.host).ok()?;
    Some(thread.thread.web_url(&host).to_string())
}

/// What opening `thread` does; `None` when its host cannot be named (never for a host an
/// account signed in to).
pub(crate) fn plan(thread: &InboxThread) -> Option<OpenPlan> {
    let repo = remote_repo(thread);
    Some(match thread.thread.subject.target() {
        SubjectTarget::PullRequest { number } => {
            OpenPlan::PullRequest(OpenPullRequest { repo, number })
        }
        SubjectTarget::Issue { number } => OpenPlan::Issue(OpenIssue { repo, number }),
        SubjectTarget::WorkflowRun(run) => OpenPlan::Run {
            repo,
            subject: run,
            at: thread.thread.updated_at,
            fallback: web_url(thread)?,
        },
        _ => OpenPlan::Browser(web_url(thread)?),
    })
}

/// Carries out `plan` in `window`.
pub(crate) fn open(plan: OpenPlan, window: &mut Window, cx: &mut App) {
    match plan {
        OpenPlan::PullRequest(action) => window.dispatch_action(action.boxed_clone(), cx),
        OpenPlan::Issue(action) => window.dispatch_action(action.boxed_clone(), cx),
        OpenPlan::Browser(url) => crate::github_status::open_web(&url, cx),
        OpenPlan::Run {
            repo,
            subject,
            at,
            fallback,
        } => find_run(repo, subject, at, fallback, cx),
    }
}

/// How long after a run ended its notification may be dated and still be about it, and the
/// other way round: the two times come from different services of GitHub.
const NOTIFIED_WITHIN: TimeDelta = TimeDelta::minutes(5);

/// The run of `runs` (newest first, all of one branch) that a notification sent at `at` about
/// `subject` means: of those that ended as it says, the one that ended closest to then, within
/// [`NOTIFIED_WITHIN`]. Without such a run the best guess is the newest that had ended so by
/// then, then the newest with that outcome, then the newest of the workflow.
fn notified_run<'a>(
    runs: &'a [WorkflowRun],
    subject: &WorkflowRunSubject,
    at: DateTime<Utc>,
) -> Option<&'a WorkflowRun> {
    let ended_so = |run: &&WorkflowRun| match subject.outcome {
        RunOutcome::Succeeded => run.state == RunState::Success,
        RunOutcome::Failed => run.state == RunState::Failure,
        RunOutcome::Cancelled => run.state == RunState::Cancelled,
        RunOutcome::Other => run.state.is_terminal(),
    };
    let of_workflow = || {
        runs.iter()
            .filter(|run| run.workflow_name == subject.workflow)
    };
    let away = |run: &&WorkflowRun| (run.updated_at - at).abs();
    of_workflow()
        .filter(ended_so)
        .filter(|run| away(run) <= NOTIFIED_WITHIN)
        .min_by_key(away)
        .or_else(|| {
            of_workflow()
                .filter(ended_so)
                .find(|run| run.updated_at <= at)
        })
        .or_else(|| of_workflow().find(ended_so))
        .or_else(|| of_workflow().next())
}

/// Looks up the run `subject` is about and shows it, or opens `fallback`.
fn find_run(
    repo: RemoteRepo,
    subject: WorkflowRunSubject,
    at: DateTime<Utc>,
    fallback: String,
    cx: &mut App,
) {
    let Some(client) = AppState::global(cx).session.read(cx).client_for_repo(&repo) else {
        crate::github_status::open_web(&fallback, cx);
        return;
    };
    let repo_ref = lycoris_github::RepoRef::new(repo.owner.clone(), repo.name.clone());
    let filter = RunFilter {
        branch: Some(subject.branch.clone()),
        ..RunFilter::default()
    };
    cx.spawn(async move |cx| {
        let found = match client.workflow_runs(&repo_ref, &filter, 1, None).await {
            Ok(lycoris_github::Fetched::Fresh { value, .. }) => {
                notified_run(&value.runs, &subject, at).map(|run| run.id)
            }
            Ok(lycoris_github::Fetched::NotModified) => None,
            Err(error) => {
                tracing::warn!(%error, "could not look up the notification's workflow run");
                None
            }
        };
        cx.update(|cx| match found {
            Some(run_id) => {
                in_main_window(cx, move |window, cx| {
                    let action = OpenRun {
                        repo,
                        run_id,
                        job_id: None,
                    };
                    window.dispatch_action(action.boxed_clone(), cx);
                });
            }
            None => crate::github_status::open_web(&fallback, cx),
        });
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use lycoris_github::{FromBody as _, NotificationThread};

    use super::*;

    fn thread(kind: &str, url: Option<&str>, title: &str) -> InboxThread {
        let body = serde_json::json!({
            "id": "1",
            "repository": { "full_name": "octo-org/scheduler" },
            "subject": { "title": title, "url": url, "latest_comment_url": null, "type": kind },
            "reason": "subscribed",
            "unread": true,
            "updated_at": "2026-12-04T15:20:00Z",
            "last_read_at": null
        });
        let thread = NotificationThread::from_body(&serde_json::to_vec(&body).unwrap()).unwrap();
        InboxThread::new("github.com", thread)
    }

    fn repo() -> RemoteRepo {
        RemoteRepo {
            host: "github.com".to_owned(),
            owner: "octo-org".to_owned(),
            name: "scheduler".to_owned(),
        }
    }

    #[test]
    fn pull_requests_issues_and_runs_open_in_lycoris() {
        let pull = thread(
            "PullRequest",
            Some("https://api.github.com/repos/octo-org/scheduler/pulls/418"),
            "t",
        );
        assert_eq!(
            plan(&pull),
            Some(OpenPlan::PullRequest(OpenPullRequest {
                repo: repo(),
                number: 418
            }))
        );
        let issue = thread(
            "Issue",
            Some("https://api.github.com/repos/octo-org/scheduler/issues/77"),
            "t",
        );
        assert_eq!(
            plan(&issue),
            Some(OpenPlan::Issue(OpenIssue {
                repo: repo(),
                number: 77
            }))
        );
        let run = thread(
            "CheckSuite",
            None,
            "Docs site workflow run failed for main branch",
        );
        assert_eq!(
            plan(&run),
            Some(OpenPlan::Run {
                repo: repo(),
                subject: WorkflowRunSubject {
                    workflow: "Docs site".to_owned(),
                    outcome: RunOutcome::Failed,
                    branch: "main".to_owned(),
                },
                at: "2026-12-04T15:20:00Z".parse().unwrap(),
                fallback: "https://github.com/octo-org/scheduler/actions".to_owned(),
            })
        );
    }

    /// The notification of a failed run opens that run, not the green one a later push made.
    #[test]
    fn a_run_notification_finds_the_run_that_ended_as_it_says() {
        let run = |id: u64, workflow: &str, state, ended: &str| WorkflowRun {
            id,
            workflow_id: 1,
            workflow_name: workflow.to_owned(),
            workflow_path: String::new(),
            title: "Fix it".to_owned(),
            run_number: id,
            attempt: 1,
            event: "push".to_owned(),
            state,
            branch: Some("main".to_owned()),
            head_sha: String::new(),
            actor: None,
            created_at: "2026-12-04T10:00:00Z".parse().unwrap(),
            started_at: None,
            updated_at: format!("2026-12-04T{ended}:00Z").parse().unwrap(),
            html_url: String::new(),
            pull_requests: Vec::new(),
            head_repository: None,
        };
        let runs = [
            run(9, "CI", RunState::InProgress, "18:00"),
            run(8, "CI", RunState::Failure, "17:00"),
            run(7, "CI", RunState::Success, "16:00"),
            run(6, "Docs", RunState::Failure, "15:20"),
            run(5, "CI", RunState::Failure, "15:19"),
            run(4, "CI", RunState::Failure, "14:00"),
        ];
        let found_in = |runs: &[WorkflowRun], outcome, at: &str| {
            let subject = WorkflowRunSubject {
                workflow: "CI".to_owned(),
                outcome,
                branch: "main".to_owned(),
            };
            let at = format!("2026-12-04T{at}:00Z").parse().unwrap();
            notified_run(runs, &subject, at).map(|run| run.id)
        };
        let found = |outcome, at| found_in(&runs, outcome, at);
        assert_eq!(found(RunOutcome::Failed, "15:20"), Some(5));
        assert_eq!(found(RunOutcome::Succeeded, "16:01"), Some(7));
        // Run again since: the time says nothing, the outcome still does.
        assert_eq!(found(RunOutcome::Failed, "12:00"), Some(8));
        // No such run on the first page: the newest of the workflow, as good as any.
        assert_eq!(found(RunOutcome::Cancelled, "15:20"), Some(9));

        // Two quick pushes that both failed: each notification has its own run.
        let quick = [
            run(2, "CI", RunState::Failure, "15:23"),
            run(1, "CI", RunState::Failure, "15:20"),
        ];
        assert_eq!(found_in(&quick, RunOutcome::Failed, "15:20"), Some(1));
        assert_eq!(found_in(&quick, RunOutcome::Failed, "15:23"), Some(2));
        // The older run took longer than the newer one.
        let slow = [
            run(2, "CI", RunState::Failure, "15:10"),
            run(1, "CI", RunState::Failure, "15:20"),
        ];
        assert_eq!(found_in(&slow, RunOutcome::Failed, "15:20"), Some(1));
    }

    #[test]
    fn other_subjects_open_on_github() {
        let release = thread(
            "Release",
            Some("https://api.github.com/repos/octo-org/scheduler/releases/12"),
            "v1.0",
        );
        assert_eq!(
            plan(&release),
            Some(OpenPlan::Browser(
                "https://github.com/octo-org/scheduler/releases".to_owned()
            ))
        );
    }
}
