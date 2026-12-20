//! The Branches screen and the branch operations the branch
//! switcher and the tags feature share.
//!
//! - [`screen::BranchesScreen`]: the list of `sections` with Tags and a detail pane with the
//!   selected branch's actions.
//! - `ops`: branch writes as write-queue jobs, recorded for Undo where git allows.
//! - `dialogs`: create, rename, delete and set upstream, with errors shown in place.
//! - `switch`: switching with uncommitted changes, by the setting or by asking.
//! - `rebase`: "Rebase current branch onto…" with its preview.
//! - `cleanup`: "Clean up branches…", deleting merged and orphaned branches together.
//!
//! - `delete_current`: "Delete current branch…", which switches to the default branch and
//!   deletes in one undoable step.
//!
//! The Workspace keys (Ctrl+Shift+N, R, E, D) act on the current branch from anywhere; in
//! the Branches list, Enter, F2 and Delete act on the selected row (Delete on the checked-out
//! row explains instead: Ctrl+Shift+D is the way to delete that one). The switcher's row menu
//! offers the same writes for the branch under the pointer.

pub(crate) mod actions;
pub(crate) mod arrange;
pub(crate) mod auto_stash;
pub(crate) mod badges;
pub(crate) mod cleanup;
pub(crate) mod delete_current;
pub(crate) mod dialogs;
pub(crate) mod ops;
pub(crate) mod rebase;
pub(crate) mod row;
pub(crate) mod same_name;
mod screen;
pub(crate) mod sections;
pub(crate) mod switch;

use std::rc::Rc;

use gpui::{App, ClipboardItem, Entity};
use lycoris_state::RepositoryModel;

pub use actions::{
    CheckoutSelected, CleanUp, CompareOnGitHub, CopyCurrentName, CreateBranch, DeleteCurrent,
    DeleteSelected, New, OpenBranchOnGitHub, RebaseCurrent, Rename, RenameSelected, Show, Switch,
};
pub use auto_stash::RESTORE_STASH;
pub use badges::Badge;
pub use cleanup::CleanupDialog;
pub use dialogs::{
    CreateBranchDialog, DeleteBranchDialog, DeleteRemoteBranchDialog, RenameBranchDialog,
};
pub use rebase::RebaseDialog;
pub use same_name::SameNameDialog;
pub use screen::BranchesScreen;
pub(crate) use screen::{
    COPY_LINK, COPY_NAME, COPY_TAG_NAME, OPEN_ON_GITHUB, branch_page, copy_tag_name, delete_branch,
    open_rename,
};
pub use switch::{SwitchDialog, switch as switch_to};

use crate::commands::{Availability, Category, Command, CommandRegistry};
use crate::{AppState, Screen, pull_requests};

/// Registers the branch actions, their commands and handlers.
pub(crate) fn init(cx: &mut App) {
    auto_stash::init(cx);
    cx.on_action(|_: &Show, cx| {
        crate::navigate(Screen::Branches, cx);
    });
    cx.on_action(|_: &New, cx| {
        if let Some(model) = active_model(cx) {
            screen::open_create(&model, "", cx);
        }
    });
    cx.on_action(|action: &CreateBranch, cx| {
        if let Some(model) = active_model(cx) {
            screen::open_create_at(&model, action.start, "", cx);
        }
    });
    cx.on_action(|_: &Rename, cx| {
        if let Some((model, name)) = current_branch(cx) {
            open_rename(&model, name, cx);
        }
    });
    cx.on_action(|_: &DeleteCurrent, cx| {
        if let Some((model, _)) = current_branch(cx) {
            delete_current::open(&model, cx);
        }
    });
    cx.on_action(|_: &CopyCurrentName, cx| {
        if let Some((_, name)) = current_branch(cx) {
            cx.write_to_clipboard(ClipboardItem::new_string(name));
        }
    });
    cx.on_action(|_: &RebaseCurrent, cx| {
        if let Some(model) = active_model(cx) {
            RebaseDialog::open(model, None, cx);
        }
    });
    cx.on_action(|_: &CompareOnGitHub, cx| {
        if let Some(url) = pull_requests::compare_page(cx) {
            crate::github_status::open_web(&url, cx);
        }
    });
    cx.on_action(|_: &CleanUp, cx| {
        if let Some(model) = active_model(cx) {
            cleanup::open(&model, cx);
        }
    });
    cx.on_action(|_: &OpenBranchOnGitHub, cx| {
        if let Some(url) = pull_requests::branch_page(cx) {
            crate::github_status::open_web(&url, cx);
        }
    });
    register_commands(cx);
}

/// The active repository's model, once it has been read.
pub(crate) fn active_model(cx: &App) -> Option<Entity<RepositoryModel>> {
    AppState::global(cx)
        .workspace
        .read(cx)
        .active(cx)
        .filter(|model| model.read(cx).snapshot().is_some())
        .cloned()
}

/// The active repository and its current branch's name, when `HEAD` is on a branch with a
/// commit.
fn current_branch(cx: &App) -> Option<(Entity<RepositoryModel>, String)> {
    let model = active_model(cx)?;
    let snapshot = model.read(cx).snapshot()?;
    snapshot.head.oid()?;
    let name = snapshot.head.branch_name()?.to_string();
    Some((model, name))
}

fn register_commands(cx: &mut App) {
    let has_repository = Availability::When(Rc::new(|_, cx| active_model(cx).is_some()));
    let on_branch = Availability::When(Rc::new(|_, cx| current_branch(cx).is_some()));
    let has_commit = Availability::When(Rc::new(|_, cx| {
        active_model(cx).is_some_and(|model| {
            model
                .read(cx)
                .snapshot()
                .is_some_and(|snapshot| snapshot.head.oid().is_some())
        })
    }));
    let commands = [
        Command::new(Show, "Show branches", Category::Branches)
            .synonyms(&["branch list", "branches"])
            .available(has_repository.clone()),
        Command::new(Switch, "Switch branch…", Category::Branches)
            .synonyms(&["checkout", "change branch", "tags"])
            .available(has_repository),
        Command::new(New, "Create branch…", Category::Branches)
            .synonyms(&["new branch", "branch off"])
            .available(has_commit.clone()),
        Command::new(Rename, "Rename branch…", Category::Branches)
            .synonyms(&["move branch"])
            .available(on_branch.clone()),
        Command::new(
            DeleteCurrent,
            delete_current::DELETE_CURRENT,
            Category::Branches,
        )
        .synonyms(&["remove branch", "delete this branch"])
        .available(on_branch.clone()),
        Command::new(CopyCurrentName, "Copy branch name", Category::Branches)
            .synonyms(&["copy current branch", "branch name to clipboard"])
            .available(on_branch),
        Command::new(
            RebaseCurrent,
            "Rebase current branch onto…",
            Category::Branches,
        )
        .synonyms(&["rebase", "update from main"])
        .available(has_commit.clone()),
        Command::new(
            CheckoutSelected,
            "Check out selected branch",
            Category::Branches,
        )
        .available(Availability::InFocus),
        Command::new(
            RenameSelected,
            "Rename selected branch…",
            Category::Branches,
        )
        .available(Availability::InFocus),
        Command::new(
            DeleteSelected,
            "Delete selected branch…",
            Category::Branches,
        )
        .synonyms(&["remove branch"])
        .available(Availability::InFocus),
        Command::new(CleanUp, cleanup::CLEAN_UP, Category::Branches)
            .synonyms(&[
                "delete merged branches",
                "prune branches",
                "remove old branches",
            ])
            .available(has_commit),
        Command::new(CompareOnGitHub, "Compare on GitHub", Category::Branches)
            .synonyms(&["open comparison", "diff on github"])
            .available(Availability::When(Rc::new(|_, cx| {
                pull_requests::compare_page(cx).is_some()
            }))),
        Command::new(
            OpenBranchOnGitHub,
            "Open branch on GitHub",
            Category::Branches,
        )
        .synonyms(&["view branch on github", "branch in browser"])
        .available(Availability::When(Rc::new(|_, cx| {
            pull_requests::branch_page(cx).is_some()
        }))),
    ];
    for command in commands {
        CommandRegistry::register(command, cx);
    }
}
