//! [`IssueBranchDialog`]: "Create branch for this issue".
//!
//! The name starts as `<number>-<slug of the title>` ([`branch_name_for_issue`]) and can be
//! edited. Creating it ([`create_issue_branch`], one queued job) starts the branch at the
//! repository's default branch as last fetched (the local branch of that name when the
//! remote's is missing), records the issue in `branch.<name>.lycorisIssue` so a later pull
//! request's body starts with `Closes #n`, and switches to it, carrying local changes.
//!
//! The default branch comes from the issue's detail when it has loaded, else from GitHub's
//! repository answer, read when the dialog opens.
//!
//! When the viewer can push and is online, and the detail has said the issue's id and the
//! default branch's head, GitHub makes the branch first (`createLinkedBranch`, one
//! write), so the issue lists it under Development; the branch is then fetched and checked out
//! tracking `<remote>/<name>` ([`check_out_linked_branch`]). Otherwise, or when GitHub refuses
//! (403 and the like), the branch is made locally as above and the notice says
//! "Created locally; GitHub won't show it on the issue".
//!
//! GitHub's branch is one write that cannot be taken back from here, so nothing is asked of
//! GitHub that this clone could not finish: a name a local branch already has is refused
//! before the write, and when GitHub made the branch but fetching it failed, creating again
//! with the same name fetches again instead of asking GitHub for a second branch.
//!
//! Closing the dialog while it works does not stop it: GitHub may already have made the branch.
//! The outcome then arrives as a notice. Only when GitHub refuses after the dialog closed is
//! nothing made here instead: nothing exists yet, and the user has left.

use bstr::ByteSlice as _;
use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, Styled as _, Subscription, Task, Window,
    div, prelude::FluentBuilder as _,
};
use lycoris_git::{BranchKind, CaptureScope, CheckoutOutcome, OpKind, RefError, RemoteRepo};
use lycoris_github::{Fetched, LinkedBranch, NewLinkedBranch};
use lycoris_state::{
    Connectivity, JobError, JobOutcome, NewNotice, NewWrite, RepositoryModel,
    branch_name_for_issue, check_out_linked_branch, create_issue_branch,
};
use lycoris_theme::ActiveTheme as _;
use lycoris_ui::{Button, Dialog, StyledExt as _, Surface, TextInput, TextInputEvent};

use crate::notices::post;
use crate::repositories::is_showing;
use crate::sync::controller::network_access;
use crate::{AppState, git_jobs};

/// The notice's detail for a branch only this clone has.
pub(crate) const LOCAL_NOTE: &str = "Created locally; GitHub won't show it on the issue";
use crate::shell::{close_dialog, dialog_handler};

/// Where the default branch stands.
#[derive(Debug, Clone, PartialEq, Eq)]
enum DefaultBranch {
    Reading,
    Known(String),
    Unknown(SharedString),
}

/// The issue a branch is made for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BranchTarget {
    /// The issue's repository, which must be the active repository's.
    pub(crate) repo: RemoteRepo,
    /// The issue number.
    pub(crate) number: u64,
    /// The issue title, for the proposed name.
    pub(crate) title: String,
    /// The repository's default branch, when the issue's detail has said.
    pub(crate) default_branch: Option<String>,
    /// What GitHub needs to make the branch itself, when the viewer can push.
    pub(crate) linked: Option<LinkTarget>,
}

/// The issue's node id and the default branch's head: `createLinkedBranch`'s input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LinkTarget {
    /// The issue's GraphQL node id.
    pub(crate) issue_id: String,
    /// The commit the branch starts at.
    pub(crate) oid: String,
}

/// Where the branch a job checks out was made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Made {
    /// In this clone only, from the default branch as last fetched.
    Locally,
    /// By GitHub, linked to the issue; the job fetches it.
    OnGitHub,
}

/// The dialog creating a branch for an issue in the active repository.
pub struct IssueBranchDialog {
    model: Entity<RepositoryModel>,
    target: BranchTarget,
    name: Entity<TextInput>,
    default_branch: DefaultBranch,
    error: Option<SharedString>,
    /// The name typed and the branch GitHub made for it in this dialog, kept when fetching
    /// it failed: creating that name again fetches again (module docs).
    made_on_github: Option<(String, String)>,
    task: Option<Task<()>>,
    read: Option<Task<()>>,
    _name_events: Subscription,
}

impl std::fmt::Debug for IssueBranchDialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IssueBranchDialog")
            .field("target", &self.target)
            .field("default_branch", &self.default_branch)
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

/// The sentence for a name a local branch already has.
fn taken(name: &str) -> SharedString {
    format!("A branch named “{name}” already exists.").into()
}

/// The sentence for when GitHub made `name` and linked it to the issue but this clone could
/// not fetch or check it out: it says the branch exists there, and how to get it. While the
/// dialog is `open`, creating again only fetches; a new dialog would ask GitHub for a second
/// branch.
pub(crate) fn linked_error(error: &JobError<RefError>, name: &str, open: bool) -> SharedString {
    let next = if open {
        "Create branch again to fetch it."
    } else {
        "Fetch, then switch to it."
    };
    match error {
        JobError::Failed(RefError::InvalidName { .. }) => format!(
            "GitHub made “{name}” and linked it to the issue, but git can't use that name here."
        )
        .into(),
        JobError::Failed(RefError::Exists { name }) => taken(name),
        JobError::Failed(RefError::NotFound { .. }) => format!(
            "GitHub made “{name}” and linked it to the issue, but fetching didn't bring it. \
             {next}"
        )
        .into(),
        other => format!(
            "GitHub made “{name}” and linked it to the issue, but it couldn't be fetched: \
             {other}. {next}"
        )
        .into(),
    }
}

/// The sentence the dialog shows for a failed branch.
pub(crate) fn branch_error(error: &JobError<RefError>, default_branch: &str) -> SharedString {
    match error {
        JobError::Failed(RefError::InvalidName { .. }) => "That isn't a valid branch name.".into(),
        JobError::Failed(RefError::Exists { name }) => taken(name),
        JobError::Failed(RefError::NotFound { .. }) => format!(
            "There is no “{default_branch}” to start from. Fetch the repository, then try again."
        )
        .into(),
        other => format!("Couldn't create the branch: {other}").into(),
    }
}

impl IssueBranchDialog {
    /// The dialog for `target` in `model`'s repository, with the proposed name selected.
    pub(crate) fn new(
        model: Entity<RepositoryModel>,
        target: BranchTarget,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let proposed = branch_name_for_issue(target.number, &target.title);
        let name = cx.new(|cx| {
            TextInput::new(window, cx)
                .surface(Surface::Raised)
                .placeholder("Branch name")
                .with_text(&proposed)
        });
        name.update(cx, TextInput::select_all);
        name.focus_handle(cx).focus(window, cx);
        let name_events = cx.subscribe(&name, |this, _, event, cx| {
            if matches!(event, TextInputEvent::Changed) && this.error.take().is_some() {
                cx.notify();
            }
        });
        let default_branch = match &target.default_branch {
            Some(branch) => DefaultBranch::Known(branch.clone()),
            None => DefaultBranch::Reading,
        };
        let mut dialog = Self {
            model,
            target,
            name,
            default_branch,
            error: None,
            made_on_github: None,
            task: None,
            read: None,
            _name_events: name_events,
        };
        if dialog.default_branch == DefaultBranch::Reading {
            dialog.read_default_branch(cx);
        }
        dialog
    }

    /// The branch name field.
    pub fn name_field(&self) -> &Entity<TextInput> {
        &self.name
    }

    /// The message under the field after a failed attempt.
    pub fn error(&self) -> Option<&SharedString> {
        self.error.as_ref()
    }

    fn read_default_branch(&mut self, cx: &mut Context<'_, Self>) {
        let repo = self.target.repo.clone();
        let Some(client) = AppState::global(cx).session.read(cx).client_for_repo(&repo) else {
            self.default_branch = DefaultBranch::Unknown(
                format!("Sign in to {} to read the default branch.", repo.host).into(),
            );
            return;
        };
        self.read = Some(cx.spawn(async move |this, cx| {
            let answer = client.repo(&repo.owner, &repo.name, None).await;
            let _ = this.update(cx, |this, cx| {
                this.default_branch = match answer {
                    Ok(Fetched::Fresh { value, .. }) => DefaultBranch::Known(value.default_branch),
                    Ok(Fetched::NotModified) => DefaultBranch::Unknown(
                        "GitHub didn't say which branch is the default.".into(),
                    ),
                    Err(error) => DefaultBranch::Unknown(
                        format!("Couldn't read the default branch: {error}").into(),
                    ),
                };
                cx.notify();
            });
        }));
    }

    /// Creates the branch with the typed name and switches to it; a failure shows under the
    /// field. GitHub makes it when it can (module docs).
    pub fn create(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.task.is_some() {
            return;
        }
        let DefaultBranch::Known(_) = &self.default_branch else {
            return;
        };
        let name = self.name.read(cx).text().trim().to_owned();
        if name.is_empty() {
            self.error = Some("Enter a name for the branch.".into());
            cx.notify();
            return;
        }
        // GitHub already made this name's branch and only the fetch failed: fetch again.
        if let Some((typed, made)) = &self.made_on_github
            && *typed == name
        {
            let made = made.clone();
            self.error = None;
            self.check_out_linked(made, window, cx);
            return;
        }
        match self.linked_write(&name, cx) {
            // GitHub's branch could not be checked out under a name this clone already
            // has, and would stay on the issue with nothing here tracking it.
            Some(_) if self.has_local_branch(&name, cx) => {
                self.error = Some(taken(&name));
                cx.notify();
            }
            Some(write) => self.create_linked(write, window, cx),
            None => self.create_local(name, window, cx),
        }
    }

    /// Whether the clone has a local branch `name`, as its last snapshot says (no git here).
    fn has_local_branch(&self, name: &str, cx: &App) -> bool {
        self.model.read(cx).snapshot().is_some_and(|snapshot| {
            snapshot
                .branches
                .iter()
                .any(|branch| branch.kind == BranchKind::Local && branch.name == name)
        })
    }

    /// The `createLinkedBranch` write, when the viewer can push, is online and signed in.
    fn linked_write(&self, name: &str, cx: &App) -> Option<NewWrite> {
        let link = self.target.linked.as_ref()?;
        let session = AppState::global(cx).session.read(cx);
        if matches!(session.connectivity(), Connectivity::Offline { .. }) {
            return None;
        }
        let account = session.account_for_repo(&self.target.repo)?.key.clone();
        let request = NewLinkedBranch {
            issue_id: link.issue_id.clone(),
            oid: link.oid.clone(),
            name: name.to_owned(),
        }
        .write();
        let label = format!("Create branch {name} for #{}", self.target.number);
        Some(NewWrite::new(account, label, request))
    }

    /// Asks GitHub for the branch, then fetches and checks it out; a refusal makes it locally.
    fn create_linked(&mut self, write: NewWrite, window: &mut Window, cx: &mut Context<'_, Self>) {
        let fallback = self.name.read(cx).text().trim().to_owned();
        let writes = AppState::global(cx).github.writes.clone();
        let submitted = writes.update(cx, |writes, cx| writes.submit(write, cx));
        // Held until the work ends, so closing the dialog stops none of it (module docs).
        let dialog = cx.entity();
        self.task = Some(cx.spawn_in(window, async move |_, cx| {
            let answer = submitted.result.await;
            let _ = dialog.update_in(cx, |this, window, cx| {
                this.task = None;
                match answer.map(|body| LinkedBranch::from_created(&body)) {
                    Ok(Ok(branch)) => {
                        this.made_on_github = Some((fallback, branch.name.clone()));
                        this.check_out_linked(branch.name, window, cx);
                    }
                    // Refused with the dialog closed: switching branches now would surprise.
                    Ok(Err(_)) | Err(_) if !is_showing(cx.entity_id(), cx) => {
                        let title =
                            format!("Couldn't create the branch for #{}", this.target.number);
                        let notice = NewNotice::error(title)
                            .detail("GitHub refused it or didn't answer. Nothing changed here.")
                            .scope(this.model.read(cx).id);
                        post(notice, cx);
                    }
                    // GitHub refused (no push access, a 403 or 422) or didn't answer: the
                    // branch is made here only.
                    Ok(Err(_)) | Err(_) => this.create_local(fallback, window, cx),
                }
            });
        }));
        cx.notify();
    }

    /// Fetches the branch GitHub made and switches to it, tracking the remote's.
    fn check_out_linked(&mut self, name: String, window: &mut Window, cx: &mut Context<'_, Self>) {
        let repo = self.target.repo.clone();
        let number = self.target.number;
        let job_name = name.clone();
        let (access, runtime) = network_access(cx);
        let scope = CaptureScope::new().with_branch(name.as_str());
        let job = git_jobs::network_job(
            format!("Fetching branch {name}"),
            access,
            runtime,
            move |job, net| {
                check_out_linked_branch(
                    job.repository(),
                    &repo,
                    &job_name,
                    number,
                    net,
                    |progress| job.report(progress),
                    job.interrupt(),
                )
            },
        )
        .destructive(OpKind::Checkout, scope)
        .quiet();
        let task = self.model.update(cx, |model, cx| model.enqueue(job, cx));
        self.finish(task, name, Made::OnGitHub, window, cx);
    }

    /// Makes the branch in this clone only, from the default branch as last fetched.
    fn create_local(&mut self, name: String, window: &mut Window, cx: &mut Context<'_, Self>) {
        let DefaultBranch::Known(default_branch) = self.default_branch.clone() else {
            return;
        };
        let repo = self.target.repo.clone();
        let number = self.target.number;
        let job_name = name.clone();
        // Recorded like a checkout that creates its branch: Undo switches back and deletes the
        // branch with its `branch.<name>.*` settings (the issue link).
        let scope = CaptureScope::new().with_branch(name.as_str());
        let job = lycoris_state::Job::local(format!("Creating branch {name}"), move |job| {
            create_issue_branch(job.repository(), &repo, &default_branch, &job_name, number)
        })
        .destructive(OpKind::Checkout, scope)
        // The dialog shows why it failed, next to the name.
        .quiet();
        let task = self.model.update(cx, |model, cx| model.enqueue(job, cx));
        self.finish(task, name, Made::Locally, window, cx);
    }

    /// Waits for the branch job: closes with a notice (a branch made only here carries
    /// [`LOCAL_NOTE`]) or shows the failure in `made`'s words.
    fn finish(
        &mut self,
        task: Task<Result<JobOutcome<CheckoutOutcome>, JobError<RefError>>>,
        name: String,
        made: Made,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let note = match made {
            Made::Locally => Some(LOCAL_NOTE),
            Made::OnGitHub => None,
        };
        let number = self.target.number;
        let default_branch = match &self.default_branch {
            DefaultBranch::Known(branch) => branch.clone(),
            DefaultBranch::Reading | DefaultBranch::Unknown(_) => String::new(),
        };
        let scope = self.model.read(cx).id;
        // Held until the work ends, so closing the dialog stops none of it (module docs).
        let dialog = cx.entity();
        self.task = Some(cx.spawn_in(window, async move |_, cx| {
            let result = task.await;
            let _ = dialog.update_in(cx, |this, window, cx| {
                this.task = None;
                let showing = is_showing(cx.entity_id(), cx);
                let close = |window: &mut Window, cx: &mut App| {
                    if showing {
                        close_dialog(window, cx);
                    }
                };
                let entry = result.as_ref().ok().and_then(|outcome| outcome.oplog);
                let finish = |notice: NewNotice| {
                    let notice = match entry {
                        Some(entry) => notice.undo(entry),
                        None => notice,
                    };
                    match note {
                        Some(note) => notice.detail(note),
                        None => notice,
                    }
                    .scope(scope)
                };
                match result.map(|outcome| outcome.value) {
                    Ok(CheckoutOutcome::Switched) => {
                        post(
                            finish(NewNotice::success(format!(
                                "Switched to {name}, for #{number}"
                            ))),
                            cx,
                        );
                        close(window, cx);
                    }
                    Ok(CheckoutOutcome::WouldOverwrite { paths }) => {
                        let files: Vec<String> = paths
                            .iter()
                            .take(3)
                            .map(|path| path.to_str_lossy().into_owned())
                            .collect();
                        post(
                            finish(NewNotice::warning(format!(
                                "Created {name}, but didn't switch: local changes to {} are in the way.",
                                files.join(", ")
                            ))),
                            cx,
                        );
                        close(window, cx);
                    }
                    Err(error) => {
                        let reason = match made {
                            Made::Locally => branch_error(&error, &default_branch),
                            Made::OnGitHub => linked_error(&error, &name, showing),
                        };
                        if showing {
                            this.error = Some(reason);
                        } else {
                            let title = format!("Couldn't create the branch for #{number}");
                            post(NewNotice::error(title).detail(reason).scope(scope), cx);
                        }
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    #[expect(
        clippy::unused_self,
        reason = "the dialog's cancel handler takes the view"
    )]
    fn cancel(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        close_dialog(window, cx);
    }
}

impl Focusable for IssueBranchDialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.name.focus_handle(cx)
    }
}

impl Render for IssueBranchDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let colors = cx.theme().colors;
        let typography = cx.theme().typography.clone();
        let working = self.task.is_some();
        let (start, ready) = match &self.default_branch {
            DefaultBranch::Reading => ("Reading the default branch…".to_owned(), false),
            DefaultBranch::Known(branch) => (
                format!("Starts from {branch}, as last fetched, and switches to the new branch."),
                true,
            ),
            DefaultBranch::Unknown(reason) => (reason.to_string(), false),
        };
        Dialog::new(
            "issue-branch",
            format!("Create branch for #{}", self.target.number),
        )
        .on_confirm(dialog_handler(cx, Self::create))
        .on_cancel(dialog_handler(cx, Self::cancel))
        .child(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .debug_selector(|| "issue-branch-start".into())
                        .text_color(colors.text_secondary)
                        .child(start),
                )
                .child(self.name.clone())
                .when_some(self.error.clone(), |body, error| {
                    body.child(
                        div()
                            .debug_selector(|| "issue-branch-error".into())
                            .type_style(typography.sm())
                            .text_color(colors.danger)
                            .child(error),
                    )
                }),
        )
        .footer(
            Button::new("issue-branch-cancel", "Cancel")
                .ghost()
                .on_click(cx.listener(|this, _, window, cx| this.cancel(window, cx))),
        )
        .footer(
            Button::new("issue-branch-confirm", "Create branch")
                .primary()
                .loading(working)
                .disabled(!ready)
                .on_click(cx.listener(|this, _, window, cx| this.create(window, cx))),
        )
    }
}

#[cfg(test)]
mod tests {
    use lycoris_git::RefError;
    use lycoris_state::JobError;

    use super::{branch_error, linked_error};

    #[test]
    fn failures_say_what_to_do() {
        let missing = JobError::Failed(RefError::NotFound {
            name: "main".to_owned(),
        });
        assert_eq!(
            branch_error(&missing, "main"),
            "There is no “main” to start from. Fetch the repository, then try again."
        );
        let taken = JobError::Failed(RefError::Exists {
            name: "7-x".to_owned(),
        });
        assert_eq!(
            branch_error(&taken, "main"),
            "A branch named “7-x” already exists."
        );
    }

    #[test]
    fn a_failed_fetch_of_githubs_branch_says_it_exists_there() {
        // Not "There is no “main” to start from": GitHub made the branch, only the fetch
        // didn't bring it, and creating again fetches without a second branch on GitHub.
        let missing = JobError::Failed(RefError::NotFound {
            name: "origin/7-x".to_owned(),
        });
        assert_eq!(
            linked_error(&missing, "7-x", true),
            "GitHub made “7-x” and linked it to the issue, but fetching didn't bring it. \
             Create branch again to fetch it."
        );
        // Closed, the dialog no longer knows that GitHub made it.
        assert_eq!(
            linked_error(&missing, "7-x", false),
            "GitHub made “7-x” and linked it to the issue, but fetching didn't bring it. \
             Fetch, then switch to it."
        );
    }
}
