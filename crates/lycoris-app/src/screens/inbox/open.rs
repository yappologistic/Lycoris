//! Opening a thread's subject: pull requests, issues and workflow runs in
//! Lycoris, in any repository, through their screens' open actions; everything else on
//! GitHub.
//!
//! A workflow-run notification names the workflow, the outcome and the branch but not the
//! run, so its run is looked up: the newest run of that workflow on that branch. When none
//! matches (or the lookup fails) the repository's Actions page opens on GitHub instead.

use gpui::{Action as _, App, Window};
use lycoris_git::RemoteRepo;
use lycoris_github::{Host, RunFilter, SubjectTarget};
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
    /// Find the newest run of `workflow` on `branch`, then show it in the Actions screen;
    /// `fallback` opens if there is none.
    Run {
        repo: RemoteRepo,
        workflow: String,
        branch: String,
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
            workflow: run.workflow,
            branch: run.branch,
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
            workflow,
            branch,
            fallback,
        } => find_run(repo, workflow, branch, fallback, cx),
    }
}

/// Looks up the newest run of `workflow` on `branch` and shows it, or opens `fallback`.
fn find_run(repo: RemoteRepo, workflow: String, branch: String, fallback: String, cx: &mut App) {
    let Some(client) = AppState::global(cx).session.read(cx).client_for_repo(&repo) else {
        crate::github_status::open_web(&fallback, cx);
        return;
    };
    let repo_ref = lycoris_github::RepoRef::new(repo.owner.clone(), repo.name.clone());
    let filter = RunFilter {
        branch: Some(branch),
        ..RunFilter::default()
    };
    cx.spawn(async move |cx| {
        let found = match client.workflow_runs(&repo_ref, &filter, 1, None).await {
            Ok(lycoris_github::Fetched::Fresh { value, .. }) => value
                .runs
                .into_iter()
                .find(|run| run.workflow_name == workflow)
                .map(|run| run.id),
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
                workflow: "Docs site".to_owned(),
                branch: "main".to_owned(),
                fallback: "https://github.com/octo-org/scheduler/actions".to_owned(),
            })
        );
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
