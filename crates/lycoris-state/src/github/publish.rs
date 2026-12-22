//! Publishing a local repository to GitHub: create the repository, add it as a
//! remote, push the current branch with its upstream.
//!
//! The order keeps failures cheap and local state untouched until GitHub said yes:
//!
//! 1. The remote name must be free in the local repository (read off the queue).
//! 2. The name is checked with `GET /repos/{owner}/{name}`: an existing repository is
//!    [`PublishError::NameTaken`], a field error for the dialog, before anything changes.
//! 3. `POST` creates it; GitHub's own "name already exists" answer is the same field error.
//! 4. One network job on the repository's write queue adds the remote (unless a previous
//!    attempt already did, so the task centre's Retry works) and pushes the branch with
//!    `--set-upstream`, authenticating through the session's credential listener. When it
//!    fails the repository exists, which [`PublishError::Push`] says.

use std::path::PathBuf;

use gpui::{App, AppContext as _, AsyncApp, Entity, Task};
use lycoris_git::{GitError, PushOutcome, PushRequest, Repository};
use lycoris_github::{ApiError, Client, NewRepo, Owner, Repo};

use crate::jobs::{Job, JobError};
use crate::repository::RepositoryModel;
use crate::session::{GitAccess, Session};

/// What to publish, and where.
#[derive(Debug, Clone)]
pub struct PublishRequest {
    /// The GitHub host (an account must be signed in there).
    pub host: String,
    /// The user or organisation to create the repository under.
    pub owner: Owner,
    /// Name, description and visibility.
    pub repo: NewRepo,
    /// The remote to add (`origin`).
    pub remote: String,
    /// The local branch to push (the current branch).
    pub branch: String,
    /// Where the credential listener puts its socket (`Paths::runtime`).
    pub runtime_dir: PathBuf,
}

/// A published repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Published {
    /// The repository GitHub created.
    pub repo: Repo,
    /// What the push did; a rejection (a hook, a protected branch) is reported here.
    pub push: PushOutcome,
}

/// Why publishing stopped.
#[derive(Debug, thiserror::Error)]
pub enum PublishError {
    /// Nobody is signed in to the host.
    #[error("sign in to {host} to publish")]
    NoAccount {
        /// The host asked for.
        host: String,
    },
    /// The owner already has a repository with this name. Shown on the name field.
    #[error("{owner} already has a repository named {name}")]
    NameTaken {
        /// The owner's login.
        owner: String,
        /// The name asked for.
        name: String,
    },
    /// The local repository already has a remote with this name.
    #[error("this repository already has a remote named {remote}")]
    RemoteExists {
        /// The remote name.
        remote: String,
    },
    /// GitHub refused the repository (an invalid name, an organisation policy); its messages.
    #[error("GitHub refused the repository: {}", messages.join("; "))]
    Refused {
        /// GitHub's messages.
        messages: Vec<String>,
    },
    /// A request failed.
    #[error(transparent)]
    Api(ApiError),
    /// Reading the remotes failed.
    #[error(transparent)]
    Git(GitError),
    /// The local repository cannot run jobs (it is not open); nothing was created.
    #[error(transparent)]
    Job(JobError),
    /// GitHub created the repository, but the job adding the remote and pushing failed. The
    /// task centre offers a retry; publishing again would only find the name taken.
    #[error("created {} on GitHub, but the push failed", repo.full_name)]
    Push {
        /// The repository GitHub created.
        repo: Box<Repo>,
        /// Why the job failed.
        #[source]
        error: JobError,
    },
}

/// Publishes the repository of `model` as described by `request`.
pub fn publish(
    session: &Entity<Session>,
    model: &Entity<RepositoryModel>,
    request: PublishRequest,
    cx: &mut App,
) -> Task<Result<Published, PublishError>> {
    let session_state = session.read(cx);
    let Some(client) = session_state.client_for(&request.host) else {
        return Task::ready(Err(PublishError::NoAccount { host: request.host }));
    };
    // The push goes out as the account that creates the repository, and no other.
    let Some(account) = session_state.account_for_host(&request.host) else {
        return Task::ready(Err(PublishError::NoAccount { host: request.host }));
    };
    let access = session_state.git_access_for(&account.key);
    let Some(repository) = model.read(cx).repository().cloned() else {
        return Task::ready(Err(PublishError::Job(JobError::NotOpen)));
    };
    let session = session.clone();
    let model = model.clone();
    cx.spawn(async move |cx| {
        let remote = request.remote.clone();
        let remote_taken = cx
            .background_spawn(async move { has_remote(&repository, &remote) })
            .await
            .map_err(PublishError::Git)?;
        if remote_taken {
            return Err(PublishError::RemoteExists {
                remote: request.remote,
            });
        }
        let repo = create(&client, &request, &session, cx).await?;
        let job = push_job(&request, &repo, access);
        match model.update(cx, |model, cx| model.enqueue(job, cx)).await {
            Ok(pushed) => Ok(Published {
                repo,
                push: pushed.value,
            }),
            Err(error) => Err(PublishError::Push {
                repo: Box::new(repo),
                error,
            }),
        }
    })
}

/// Checks the name, then creates the repository.
async fn create(
    client: &Client,
    request: &PublishRequest,
    session: &Entity<Session>,
    cx: &mut AsyncApp,
) -> Result<Repo, PublishError> {
    let taken = || PublishError::NameTaken {
        owner: request.owner.login.clone(),
        name: request.repo.name.clone(),
    };
    match client
        .repo(&request.owner.login, &request.repo.name, None)
        .await
    {
        // GitHub answers for a renamed repository's old name too; that name is free again.
        Ok(lycoris_github::Fetched::Fresh { value, .. })
            if value
                .full_name
                .name
                .eq_ignore_ascii_case(&request.repo.name) =>
        {
            return Err(taken());
        }
        Ok(_) | Err(ApiError::NotFound) => {}
        Err(error) => return Err(report(session, &request.host, error, cx)),
    }
    match client.create_repo(&request.owner, &request.repo).await {
        Ok(repo) => Ok(repo),
        Err(ApiError::Validation { messages })
            if messages
                .iter()
                .any(|message| message.to_lowercase().contains("already exists")) =>
        {
            Err(taken())
        }
        Err(ApiError::Validation { messages }) => Err(PublishError::Refused { messages }),
        Err(error) => Err(report(session, &request.host, error, cx)),
    }
}

/// Tells the session about a failed request (a 401 signs the account out) and wraps it.
fn report(
    session: &Entity<Session>,
    host: &str,
    error: ApiError,
    cx: &mut AsyncApp,
) -> PublishError {
    session.update(cx, |session, cx| {
        if let Some(key) = session
            .account_for_host(host)
            .map(|account| account.key.clone())
        {
            session.report_error(&key, &error, cx);
        }
    });
    PublishError::Api(error)
}

/// The queue job: add the remote (once), push the branch with its upstream.
fn push_job(request: &PublishRequest, repo: &Repo, access: GitAccess) -> Job<PushOutcome> {
    let remote = request.remote.clone();
    let branch = request.branch.clone();
    let url = repo.clone_url.clone();
    let runtime_dir = request.runtime_dir.clone();
    Job::network(format!("Publishing {}", repo.full_name), move |job| {
        let repository = job.repository();
        if !has_remote(repository, &remote)? {
            repository.add_remote(&remote, &url)?;
        }
        let net = access.network_env(&runtime_dir, repository.env())?;
        let push = PushRequest {
            remote: remote.clone(),
            branch: Some(branch.clone()),
            set_upstream: true,
            ..PushRequest::default()
        };
        repository.push(
            &push,
            &net.env,
            |progress| job.report(progress),
            job.interrupt(),
        )
    })
}

fn has_remote(repository: &Repository, name: &str) -> Result<bool, GitError> {
    Ok(repository
        .remotes()?
        .iter()
        .any(|remote| remote.name == name))
}
