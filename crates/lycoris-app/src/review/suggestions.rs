//! Suggested changes: writing one from selected diff lines, and applying one as a
//! commit on the pull request's head branch.
//!
//! - **Insert**: the lines selected in a diff (`DiffViewEvent::LinesSelected`) become a
//!   ```` ```suggestion ```` block holding their current text, ready to edit
//!   ([`suggestion_text`]).
//! - **Apply locally** when the head branch is checked out at the head the suggestion was made
//!   on: [`Repository::apply_suggestion`](lycoris_git::Repository::apply_suggestion) commits
//!   only that file with the reviewers as `Co-authored-by`, on the repository's queue
//!   (recorded for undo); the user pushes as usual.
//! - **Apply on GitHub** otherwise: the file at the head is read, the lines replaced, and
//!   `createCommitOnBranch` sent with `expectedHeadOid`, through
//!   [`GitHubWrites`](lycoris_state::GitHubWrites).
//! - A head that moved, locally or on GitHub, reads "This changed on GitHub; refresh and try
//!   again." Nothing is committed then.

use gpui::{App, AppContext as _, Entity, SharedString, Task};
use lycoris_git::{
    CaptureScope, OpKind, RemoteRepo, Suggestion, SuggestionCommit, SuggestionOutcome,
    apply_to_text, suggestion_block,
};
use lycoris_github::{BranchCommit, RepoRef, WriteRequest, committed_oid, is_stale_head};
use lycoris_state::{Job, NewWrite, RepositoryModel, WriteError};

use crate::AppState;

/// The message GitHub gives an applied suggestion by default.
pub const DEFAULT_MESSAGE: &str = "Apply suggestions from code review";

/// A suggestion block for the selected `lines` (their text as it reads now).
pub fn suggestion_text(lines: &[&str]) -> String {
    suggestion_block(&lines.join("\n"))
}

/// One suggestion to apply to a pull request's head.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApplyRequest {
    /// The repository the head branch lives in, on GitHub.
    pub repo: RemoteRepo,
    /// The head branch.
    pub branch: String,
    /// The head commit the suggestion was made on.
    pub head: lycoris_git::Oid,
    /// The lines and their new text.
    pub suggestion: Suggestion,
    /// The message and the reviewers.
    pub commit: SuggestionCommit,
}

/// Where the suggestion was committed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Applied {
    /// In the local repository, to be pushed.
    Locally(lycoris_git::Oid),
    /// On GitHub; the new commit's oid.
    OnGitHub(String),
}

/// The copy for a head that moved since the suggestion was shown.
pub fn moved_text() -> SharedString {
    WriteError::Changed.to_string().into()
}

/// `model`'s repository when it has `request`'s branch checked out at its head: the
/// suggestion then applies locally.
pub fn local_target(
    model: Option<&Entity<RepositoryModel>>,
    request: &ApplyRequest,
    cx: &App,
) -> Option<Entity<RepositoryModel>> {
    let model = model?;
    let snapshot = model.read(cx).snapshot()?;
    let on_branch = snapshot
        .head
        .branch_name()
        .is_some_and(|name| name == request.branch.as_bytes());
    (on_branch && snapshot.head.oid() == Some(request.head)).then(|| model.clone())
}

/// Applies `request`: locally in `local` when given, else on GitHub. The words for a refusal
/// are ready to show.
pub fn apply(
    request: ApplyRequest,
    local: Option<Entity<RepositoryModel>>,
    cx: &mut App,
) -> Task<Result<Applied, SharedString>> {
    match local {
        Some(model) => apply_locally(request, &model, cx),
        None => apply_on_github(request, cx),
    }
}

fn apply_locally(
    request: ApplyRequest,
    model: &Entity<RepositoryModel>,
    cx: &mut App,
) -> Task<Result<Applied, SharedString>> {
    let path = request.suggestion.path.clone();
    let job = Job::local("Applying the suggestion", move |job| {
        job.repository().apply_suggestion(
            request.head,
            &request.suggestion,
            &request.commit,
            job.interrupt(),
        )
    })
    .destructive(OpKind::Commit, CaptureScope::new());
    let task = model.update(cx, |model, cx| model.enqueue(job, cx));
    cx.spawn(async move |_| match task.await {
        Ok(outcome) => local_outcome(outcome.value, &path),
        // The queue posted the failure where failed jobs show.
        Err(error) => Err(error.to_string().into()),
    })
}

/// The result of a local apply as the user reads it.
pub fn local_outcome(outcome: SuggestionOutcome, path: &str) -> Result<Applied, SharedString> {
    match outcome {
        SuggestionOutcome::Committed { oid } => Ok(Applied::Locally(oid)),
        SuggestionOutcome::HeadMoved { .. } => Err(moved_text()),
        SuggestionOutcome::LocalChanges => {
            Err(format!("Commit or stash your changes to {path} first.").into())
        }
        SuggestionOutcome::LinesGone => Err("These lines changed; refresh and try again.".into()),
        SuggestionOutcome::HookRejected { output } => {
            Err(format!("A hook rejected the commit: {output}").into())
        }
        SuggestionOutcome::SigningFailed { output } => {
            Err(format!("Couldn't sign the commit: {output}").into())
        }
    }
}

fn apply_on_github(request: ApplyRequest, cx: &mut App) -> Task<Result<Applied, SharedString>> {
    let state = AppState::global(cx);
    let session = state.session.read(cx);
    let (Some(client), Some(account)) = (
        session.client_for_repo(&request.repo),
        session
            .account_for_repo(&request.repo)
            .map(|account| account.key.clone()),
    ) else {
        let signed_out = WriteError::SignedOut {
            host: request.repo.host,
        };
        return Task::ready(Err(signed_out.to_string().into()));
    };
    let writes = state.github.writes.clone();
    let repo = RepoRef::new(request.repo.owner.clone(), request.repo.name.clone());
    let head = request.head.to_string();
    let read = {
        let (repo, head, path) = (repo.clone(), head.clone(), request.suggestion.path.clone());
        cx.background_spawn(async move { client.file_at(&repo, &head, &path).await })
    };
    cx.spawn(async move |cx| {
        let file = read
            .await
            .map_err(|error| SharedString::from(WriteError::from_api(&error).to_string()))?;
        let contents = apply_to_text(&file, &request.suggestion)
            .ok_or_else(|| SharedString::from("These lines changed; refresh and try again."))?;
        let (headline, body) = split_message(&request.commit);
        let write = WriteRequest::commit_on_branch(&BranchCommit {
            repo,
            branch: request.branch.clone(),
            expected_head: head,
            path: request.suggestion.path.clone(),
            contents,
            headline,
            body,
        });
        let submitted = cx.update(|cx| {
            writes.update(cx, |writes, cx| {
                writes.submit(NewWrite::new(account, "Apply suggestion", write), cx)
            })
        });
        let result = submitted.result.await;
        github_outcome(result.map(|body| committed_oid(&body)))
    })
}

/// The result of a GitHub apply as the user reads it: a refused stale head is
/// [`WriteError::Changed`].
pub fn github_outcome(
    result: Result<Result<String, lycoris_github::ApiError>, WriteError>,
) -> Result<Applied, SharedString> {
    match result {
        Ok(Ok(oid)) => Ok(Applied::OnGitHub(oid)),
        Ok(Err(error)) => Err(error.to_string().into()),
        Err(WriteError::Refused(message)) if is_stale_head(&message) => Err(moved_text()),
        Err(error) => Err(error.to_string().into()),
    }
}

/// The commit message's first line, and the rest with the reviewers as `Co-authored-by`
/// trailers (as `git commit --trailer` writes them).
pub fn split_message(commit: &SuggestionCommit) -> (String, String) {
    let message = commit.message.trim();
    let (headline, rest) = message.split_once('\n').unwrap_or((message, ""));
    let mut body = rest.trim().to_owned();
    let trailers: Vec<String> = commit
        .co_authors
        .iter()
        .map(|author| format!("Co-authored-by: {} <{}>", author.name, author.email))
        .collect();
    if !trailers.is_empty() {
        if !body.is_empty() {
            body.push_str("\n\n");
        }
        body.push_str(&trailers.join("\n"));
    }
    (headline.trim().to_owned(), body)
}

#[cfg(test)]
mod tests {
    use lycoris_git::CoAuthor;

    use super::*;

    #[test]
    fn selected_lines_become_a_suggestion_block() {
        assert_eq!(
            suggestion_text(&["let a = 1;", "let b = 2;"]),
            "```suggestion\nlet a = 1;\nlet b = 2;\n```"
        );
    }

    #[test]
    fn the_message_carries_the_reviewers_as_trailers() {
        let commit = SuggestionCommit {
            message: DEFAULT_MESSAGE.to_owned(),
            co_authors: vec![CoAuthor {
                name: "Mona".to_owned(),
                email: "mona@localhost".to_owned(),
            }],
        };
        assert_eq!(
            split_message(&commit),
            (
                DEFAULT_MESSAGE.to_owned(),
                "Co-authored-by: Mona <mona@localhost>".to_owned()
            )
        );
    }

    #[test]
    fn a_moved_head_reads_the_same_wherever_it_moved() {
        let stale = WriteError::Refused(
            "Expected branch to point to \"abc\" but it did not. Pull and try again.".to_owned(),
        );
        assert_eq!(
            github_outcome(Err(stale)),
            Err("This changed on GitHub; refresh and try again.".into())
        );
        assert_eq!(
            local_outcome(SuggestionOutcome::HeadMoved { head: None }, "a.rs"),
            Err("This changed on GitHub; refresh and try again.".into())
        );
        assert_eq!(
            github_outcome(Err(WriteError::Refused("Other".to_owned()))),
            Err("GitHub refused this: Other".into())
        );
    }
}
