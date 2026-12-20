//! Which git the app runs, checked once per run in the background: the first-run screen
//! blocks on a missing or too old git, and its status bar shows the version.

use gpui::{App, AppContext as _, Context, Entity, Global, Task};
use lycoris_git::{GitError, GitVersion, MIN_GIT, git_version};

use crate::AppState;

/// What the check found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum GitFound {
    /// Still checking.
    Checking,
    /// A supported git.
    Supported(GitVersion),
    /// No git on `PATH`.
    Missing,
    /// A git older than [`MIN_GIT`].
    TooOld(GitVersion),
    /// `git version` failed in another way; its message.
    Failed(String),
}

/// The check, shared by its views. Get it with [`GitCheck::global`].
#[derive(Debug)]
pub(crate) struct GitCheck {
    found: GitFound,
    _task: Option<Task<()>>,
}

struct GlobalGitCheck(Entity<GitCheck>);

impl Global for GlobalGitCheck {}

impl GitCheck {
    /// The app's check, started on first use.
    pub(crate) fn global(cx: &mut App) -> Entity<GitCheck> {
        if let Some(check) = cx.try_global::<GlobalGitCheck>() {
            return check.0.clone();
        }
        let env = AppState::global(cx)
            .workspace
            .read(cx)
            .services()
            .options
            .env
            .clone();
        let check = cx.new(|cx: &mut Context<'_, GitCheck>| {
            let run = cx.background_spawn(async move { git_version(&env) });
            let task = cx.spawn(async move |this, cx| {
                let found = found(run.await);
                let _ = this.update(cx, |check, cx| {
                    check.found = found;
                    cx.notify();
                });
            });
            GitCheck {
                found: GitFound::Checking,
                _task: Some(task),
            }
        });
        cx.set_global(GlobalGitCheck(check.clone()));
        check
    }

    /// What was found.
    pub(crate) fn found(&self) -> &GitFound {
        &self.found
    }
}

/// The outcome of `git version` as the views show it.
fn found(result: Result<GitVersion, GitError>) -> GitFound {
    match result {
        Ok(version) => GitFound::Supported(version),
        Err(GitError::GitNotFound) => GitFound::Missing,
        Err(GitError::GitTooOld { found, .. }) => GitFound::TooOld(found),
        Err(error) => GitFound::Failed(error.to_string()),
    }
}

/// The sentence the first-run screen blocks with, when git can't be used.
pub(crate) fn blocking_message(found: &GitFound) -> Option<String> {
    match found {
        GitFound::Checking | GitFound::Supported(_) => None,
        GitFound::Missing => Some(format!(
            "Lycoris needs git {MIN_GIT} or newer, and none was found. Install git with your \
             distribution's package manager, then restart Lycoris."
        )),
        GitFound::TooOld(version) => Some(format!(
            "Lycoris needs git {MIN_GIT} or newer; this system has git {version}. Update git \
             with your distribution's package manager, then restart Lycoris."
        )),
        GitFound::Failed(message) => Some(format!("Couldn't run git: {message}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_supported_git_lets_the_steps_run() {
        assert_eq!(blocking_message(&GitFound::Checking), None);
        assert_eq!(
            blocking_message(&GitFound::Supported(GitVersion::new(2, 56, 1))),
            None
        );
        let old = blocking_message(&GitFound::TooOld(GitVersion::new(2, 30, 0)));
        assert!(old.is_some_and(|message| message.contains("git 2.30.0")));
        assert!(blocking_message(&GitFound::Missing).is_some());
        assert_eq!(found(Err(GitError::GitNotFound)), GitFound::Missing);
    }
}
