//! Collecting what the palette lists when it opens: the commands with their availability for
//! the element that had focus, the repositories, and the active repository's branches, tags,
//! open pull requests and (in the background) index paths.
//!
//! Everything but the index paths is taken from in-memory state on the UI thread (snapshots
//! and caches, no git call): the commands and repositories are copied, the refs shared with
//! the repository's snapshot ([`Refs`]), so opening costs the same with 6,000 branches as
//! with ten. Background searches read what was taken.

use std::sync::Arc;

use bstr::ByteSlice as _;
use gpui::{App, AppContext as _, FocusHandle, SharedString, Task, Window};
use lycoris_git::Interrupt;

use super::GoToLine;
use super::search::{CommandEntry, FileIndex, PullEntry, Refs, RepositoryEntry, Sources};
use crate::AppState;
use crate::commands::CommandRegistry;

/// What the empty command list leads with (after recent commands) while no repository is
/// listed: the ways to add one, then signing in. Otherwise the registration order puts
/// app-wide commands such as Toggle sidebar first, which mean nothing yet.
fn leading_actions() -> [Box<dyn gpui::Action>; 4] {
    [
        Box::new(crate::repositories::Clone),
        Box::new(crate::repositories::AddLocal),
        Box::new(crate::repositories::Create),
        Box::new(crate::accounts::SignIn),
    ]
}

/// Why "go to line" is unavailable while focus is not in a diff.
pub(crate) const LINE_NEEDS_DIFF: &str = "Focus a diff to go to a line";

/// Copies the palette's sources. `origin` is the element focused before the palette opened.
pub(crate) fn collect(origin: Option<&FocusHandle>, window: &Window, cx: &App) -> Sources {
    let state = AppState::global(cx);
    let workspace = state.workspace.read(cx);
    let active = workspace.active(cx).cloned();
    let leading = if workspace.repositories().is_empty() {
        Vec::from(leading_actions())
    } else {
        Vec::new()
    };
    let commands = cx
        .try_global::<CommandRegistry>()
        .map_or_default(|registry| {
            registry
                .commands()
                .iter()
                .enumerate()
                .filter(|(_, command)| !command.is_retired())
                .map(|(index, command)| CommandEntry {
                    index,
                    title: command.title.clone(),
                    synonyms: command.synonyms.clone(),
                    recent: registry.recency(command.action.as_ref()),
                    leading: leading
                        .iter()
                        .position(|action| action.partial_eq(command.action.as_ref())),
                    unavailable: command.unavailable(origin, window, cx),
                })
                .collect()
        });
    let repositories = workspace
        .repositories()
        .iter()
        .map(|model| {
            let model = model.read(cx);
            let name = workspace.display_name(model);
            RepositoryEntry {
                id: model.id,
                folder: (name != *model.name()).then(|| model.name().clone()),
                name,
                path: model.path().to_owned(),
            }
        })
        .collect();

    let mut sources = Sources {
        commands,
        repositories,
        line_unavailable: line_unavailable(origin, window),
        ..Sources::default()
    };
    let Some(model) = active else {
        return sources;
    };
    let model = model.read(cx);
    sources.repository = model.repository().cloned();
    if let Some(snapshot) = model.snapshot() {
        sources.refs = Refs {
            branches: Arc::clone(&snapshot.branches),
            remotes: Arc::clone(&snapshot.remotes),
            tags: Arc::clone(&snapshot.tags),
        };
        sources.github = lycoris_state::github_remote(&snapshot.remotes);
    }
    let sync = state.sync.read(cx);
    let follows_active =
        sync.target()
            .zip(sources.github.as_ref())
            .is_some_and(|(target, github)| {
                target.host == github.host
                    && target.repo.owner.eq_ignore_ascii_case(&github.owner)
                    && target.repo.name.eq_ignore_ascii_case(&github.name)
            });
    if follows_active {
        sources.pulls = sync
            .open_pulls()
            .pulls
            .iter()
            .map(|pull| PullEntry {
                number: pull.number,
                title: pull.title.clone().into(),
                url: pull.url.clone().into(),
                author: pull.author.clone().map(SharedString::from),
            })
            .collect();
    }
    sources
}

/// Starts reading the active repository's index paths on the background executor; `None`
/// without an active repository. Dropping the task stops the read.
pub(crate) fn load_files(cx: &mut App) -> Option<Task<Option<FileIndex>>> {
    let model = AppState::global(cx)
        .workspace
        .read(cx)
        .active(cx)
        .cloned()?;
    let repository = model.read(cx).repository().cloned()?;
    Some(cx.background_spawn(async move {
        let interrupt = Interrupt::new();
        // Stops the read if the palette closes first: the task is dropped, then the guard.
        let _stop = interrupt.on_drop();
        match repository.files(&interrupt) {
            Ok(paths) => Some(FileIndex::new(
                paths
                    .into_iter()
                    .map(|path| path.to_str_lossy().into_owned())
                    .collect(),
            )),
            Err(error) => {
                tracing::warn!(%error, "couldn't list the index for go to anything");
                None
            }
        }
    }))
}

/// Whether `origin` sits in something that handles [`GoToLine`] (a diff); the reason when not.
fn line_unavailable(origin: Option<&FocusHandle>, window: &Window) -> Option<SharedString> {
    let handled =
        origin.is_some_and(|origin| window.is_action_available_in(&GoToLine { line: 1 }, origin));
    (!handled).then(|| LINE_NEEDS_DIFF.into())
}

/// Splits a remote-tracking branch's short name (`origin/feature/x`) into its remote and
/// the branch name there, matching the longest remote name (remotes may contain slashes).
pub(super) fn split_remote(name: &str, remotes: &[String]) -> Option<(SharedString, SharedString)> {
    remotes
        .iter()
        .filter_map(|remote| {
            let branch = name.strip_prefix(remote.as_str())?.strip_prefix('/')?;
            Some((remote, branch))
        })
        .max_by_key(|(remote, _)| remote.len())
        .map(|(remote, branch)| (remote.clone().into(), branch.to_owned().into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_branches_split_at_the_longest_remote() {
        let remotes = ["origin".to_owned(), "origin/mirror".to_owned()];
        assert_eq!(
            split_remote("origin/feature/x", &remotes),
            Some(("origin".into(), "feature/x".into()))
        );
        assert_eq!(
            split_remote("origin/mirror/main", &remotes),
            Some(("origin/mirror".into(), "main".into()))
        );
        assert_eq!(split_remote("upstream/main", &remotes), None);
    }
}
