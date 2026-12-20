//! Branch pins and branch order for the branch lists, shared by the Branches screen
//! and the branch switcher: what [`sections::rows`](super::sections::rows) needs from the
//! workspace, and the menu entries and button that change it.
//!
//! The workspace keeps both per repository in memory and saves each change in the
//! background (`Workspace::set_branch_pinned`, `Workspace::set_branch_sort`); the lists
//! observe the workspace and rebuild, so a pin shows in the frame after the click.

use bstr::ByteSlice as _;
use gpui::{App, Entity};
use lycoris_git::Branch;
use lycoris_state::{BranchSort, RepositoryModel};

use crate::AppState;

/// The pinned branches (full ref names, oldest pin first) and the branch order of `model`'s
/// repository, from memory. None and by name without a repository.
pub(crate) fn arrangement(
    model: Option<&Entity<RepositoryModel>>,
    cx: &App,
) -> (Vec<String>, BranchSort) {
    let Some(id) = model.map(|model| model.read(cx).id) else {
        return (Vec::new(), BranchSort::default());
    };
    let workspace = AppState::global(cx).workspace.read(cx);
    (
        workspace.branch_pins(id).to_vec(),
        workspace.branch_sort(id),
    )
}

/// Whether `branch` is pinned in `model`'s repository.
pub(crate) fn is_pinned(model: &Entity<RepositoryModel>, branch: &Branch, cx: &App) -> bool {
    let id = model.read(cx).id;
    AppState::global(cx)
        .workspace
        .read(cx)
        .is_branch_pinned(id, &branch.full_name.to_str_lossy())
}

/// The menu entry's label for pinning or unpinning `branch`.
pub(crate) fn pin_label(
    model: &Entity<RepositoryModel>,
    branch: &Branch,
    cx: &App,
) -> &'static str {
    if is_pinned(model, branch, cx) {
        "Unpin"
    } else {
        "Pin to top"
    }
}

/// Pins `branch` (to the end of the Pinned section) or unpins it.
pub(crate) fn toggle_pin(model: &Entity<RepositoryModel>, branch: &Branch, cx: &mut App) {
    let pinned = is_pinned(model, branch, cx);
    let id = model.read(cx).id;
    let name = branch.full_name.to_str_lossy().into_owned();
    let workspace = AppState::global(cx).workspace.clone();
    workspace.update(cx, |workspace, cx| {
        workspace.set_branch_pinned(id, &name, !pinned, cx).detach();
    });
}

/// The order `model`'s repository sorts its branches in.
pub(crate) fn sort_of(model: &Entity<RepositoryModel>, cx: &App) -> BranchSort {
    let id = model.read(cx).id;
    AppState::global(cx).workspace.read(cx).branch_sort(id)
}

/// The menu entry's label that switches to the other order.
pub(crate) fn sort_label(model: &Entity<RepositoryModel>, cx: &App) -> &'static str {
    match sort_of(model, cx) {
        BranchSort::Name => "Sort branches by date",
        BranchSort::Date => "Sort branches by name",
    }
}

/// The short name of the order, for the Branches screen's sort button: "Name" or "Date".
pub(crate) fn sort_name(sort: BranchSort) -> &'static str {
    match sort {
        BranchSort::Name => "Name",
        BranchSort::Date => "Date",
    }
}

/// Switches `model`'s repository to the other branch order.
pub(crate) fn toggle_sort(model: &Entity<RepositoryModel>, cx: &mut App) {
    let id = model.read(cx).id;
    let next = match sort_of(model, cx) {
        BranchSort::Name => BranchSort::Date,
        BranchSort::Date => BranchSort::Name,
    };
    let workspace = AppState::global(cx).workspace.clone();
    workspace.update(cx, |workspace, cx| {
        workspace.set_branch_sort(id, next, cx).detach();
    });
}
