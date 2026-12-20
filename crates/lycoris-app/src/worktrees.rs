//! Worktrees: the worktree switcher, "New worktree", and moving,
//! removing and pruning worktrees.
//!
//! # Model
//!
//! A worktree is a repository entry like any other: switching to one makes it the active
//! repository (it is added to the list the first time), and the repository switcher shows
//! it under its main repository. The list of a repository's worktrees is held in memory by
//! [`lycoris_state::WorktreeLists`] ([`lists`]), read when the repository opens and when the
//! watcher reports a change under `.git/worktrees/`, so the switcher draws it in the frame
//! it opens and never reads git itself.
//!
//! # Pieces
//!
//! - [`WorktreeSwitcher`] (Ctrl+Alt+W): the main worktree first, then the linked ones, each
//!   with its branch, its folder (`~` for the home directory), a dot when it has uncommitted
//!   changes, and "locked" or "missing" where git says so. Enter switches; the buttons move
//!   or remove the highlighted worktree and open "New worktree".
//! - [`NewWorktreeDialog`] (Ctrl+Shift+W): a new branch from a starting point, or an
//!   existing branch. A branch checked out in another worktree is disabled and says where:
//!   git would refuse it, so it is never asked.
//! - Removing refuses a worktree with uncommitted changes until "Remove and stash changes"
//!   is confirmed; the forced removal stashes them first (untracked files included), so
//!   nothing is lost. A worktree with ignored files or submodules is confirmed
//!   too, and one whose submodules hold unpushed work is never removed. The branch is kept
//!   either way.
//! - "Prune worktrees" (palette) forgets worktrees whose folder is gone.
//!
//! # Threading
//!
//! Every git call is a job on the active repository's queue; views read memory only.

mod move_dialog;
mod new_dialog;
mod ops;
mod switcher;

use std::path::Path;

use gpui::{App, AppContext as _, Entity, Global, Window, actions};
use lycoris_state::{RepositoryModel, WorktreeLists};

use crate::AppState;
use crate::commands::{Availability, Category, Command, CommandRegistry};

pub use move_dialog::MoveWorktreeDialog;
pub use new_dialog::{BranchMode, BranchOption, NewWorktreeDialog};
pub use ops::{FORCE_REMOVE, REMOVE_WORKTREE, STASHED_NOTE, SUBMODULES_QUESTION, switch_to};
pub use switcher::{DIRTY_WORD, PRUNE_MISSING, WorktreeRow, WorktreeSwitcher};

pub(crate) use ops::{add_and_switch, add_refusal};

/// "Check out in new worktree" for a pull request of the repository's GitHub remote:
/// the pull request's head is fetched and checked out in a worktree of its own, and the
/// working tree the user is in stays as it is.
pub use crate::pull_requests::checkout::check_out_in_new_worktree as check_out_pull_request;

actions!(
    worktrees,
    [
        /// Opens the worktree switcher of the active repository (Ctrl+Alt+W).
        Switch,
        /// Opens "New worktree" for the active repository (Ctrl+Shift+W).
        New,
        /// Forgets the active repository's worktrees whose folder is gone
        /// (`git worktree prune`).
        Prune,
    ]
);

/// The app's worktree lists.
struct Lists(Entity<WorktreeLists>);

impl Global for Lists {}

/// Creates the worktree lists and registers the actions and their palette commands.
pub(crate) fn init(cx: &mut App) {
    let workspace = AppState::global(cx).workspace.clone();
    let lists = cx.new(|cx| WorktreeLists::new(workspace, cx));
    cx.set_global(Lists(lists));

    cx.on_action(|_: &Switch, cx| switcher::open(cx));
    cx.on_action(|_: &New, cx| new_dialog::open(cx));
    cx.on_action(|_: &Prune, cx| ops::prune(cx));

    let with_repository = || {
        Availability::When(std::rc::Rc::new(|_: &Window, cx: &App| {
            active(cx).is_some()
        }))
    };
    for command in [
        Command::new(Switch, "Switch worktree", Category::Repository)
            .synonyms(&["worktrees", "working tree"])
            .available(with_repository()),
        Command::new(New, "New worktree…", Category::Repository)
            .synonyms(&["add worktree", "create worktree"])
            .available(with_repository()),
        Command::new(Prune, "Prune worktrees", Category::Repository)
            .synonyms(&["clean up worktrees", "forget missing worktrees"])
            .available(with_repository()),
    ] {
        CommandRegistry::register(command, cx);
    }
}

/// The worktree lists, once the app has started.
pub fn lists(cx: &App) -> Option<Entity<WorktreeLists>> {
    cx.try_global::<Lists>().map(|global| global.0.clone())
}

/// The active repository, when it is open.
fn active(cx: &App) -> Option<Entity<RepositoryModel>> {
    let workspace = AppState::global(cx).workspace.read(cx);
    workspace
        .active(cx)
        .filter(|model| model.read(cx).repository().is_some())
        .cloned()
}

/// The folder offered for a new worktree of `model`'s repository on `branch`: the
/// `[worktrees] folder` setting applied to the repository's main worktree (so worktrees made
/// from a linked worktree land beside the others), read from memory.
pub(crate) fn default_path(model: &RepositoryModel, branch: &str, cx: &App) -> std::path::PathBuf {
    let main = lists(cx).and_then(|lists| {
        let worktrees = lists.read(cx).worktrees(model.id)?;
        Some(worktrees.first()?.path.clone())
    });
    let repository = main.as_deref().unwrap_or(model.path());
    let settings = AppState::global(cx).settings.read(cx).settings();
    let home = crate::repositories::home_dir(cx).unwrap_or_default();
    settings.worktrees.default_path(repository, branch, &home)
}

/// `path` as the user reads it: `~/…` inside the home directory.
fn shown_path(path: &Path, cx: &App) -> String {
    match crate::repositories::home_dir(cx) {
        Some(home) => crate::repositories::shown_path(path, &home),
        None => path.display().to_string(),
    }
}
