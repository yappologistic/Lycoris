//! The commit context menu and the floating action bar's commands.
//!
//! Sections, top to bottom: the rewrite verbs (reword, squash, fixup, move, edit history,
//! amend with the staged changes, move to a new branch, split, and amend and undo on `HEAD`), the
//! commands that apply a commit elsewhere (revert, cherry-pick onto the current or another
//! branch, reset, checkout), the create-here commands, the copy commands and "View on
//! GitHub" (with "Copy tag name" for a tagged commit), and last the destructive ones: drop,
//! and "Delete tag" (undoable) for a tagged commit. A commit with several tags names each. Every entry dispatches the History action of the same name once the menu has given
//! focus back to the list, so a menu item, its key and its palette command run the same
//! code. Entries the selection does not allow are greyed out rather than hidden, so the
//! menu keeps its shape.
//!
//! # A commit's files
//!
//! [`file_menu`] is the menu of a row in the detail's file list (right click, Shift+F10),
//! shaped like the Changes list's file menu: copy the path (absolute and relative), open
//! the file in the editor or show it in the file manager, its history and blame as of the
//! commit, "Restore file from this commit", and "Open on GitHub". Entries that cannot
//! apply are left out: a file the commit deletes has no version to open, blame or restore;
//! a file no longer in the working tree has nothing to open in the editor or show in the
//! file manager (the caller looks for it off the UI thread, [`FileMenuFacts::on_disk`]);
//! a repository without a GitHub remote has no page. Building it reads nothing from disk.

use bstr::{BString, ByteSlice as _};
use gpui::{Action, App, ClipboardItem, Entity, FocusHandle, SharedString, Window};
use lycoris_git::{Oid, RemoteRepo};
use lycoris_state::RepositoryModel;
use lycoris_ui::{Menu, MenuEntry};

use super::abilities::Abilities;
use super::actions::{
    AmendWithStaged, CheckoutCommit, CherryPick, CherryPickOnto, CopyMessage, CopySha,
    CopyShortSha, CreateBranchHere, CreateTagHere, Drop as DropCommits, EditHistoryFromHere,
    FixupIntoParent, MoveDown, MoveToNewBranch, MoveUp, ResetToHere, RevertCommit, Reword,
    SplitCommit, SquashIntoParent, ViewOnGitHub,
};
use crate::keymap;
use crate::screens::changes::{AmendLastCommit, UndoLastCommit};

/// One menu line: label, action, enabled, destructive; `None` is a separator.
type Entry = Option<(SharedString, Box<dyn Action>, bool, bool)>;

/// What the menu needs to know besides the abilities.
#[derive(Clone, Debug)]
pub(crate) struct MenuFacts {
    /// What the selection allows.
    pub(crate) abilities: Abilities,
    /// How many commits are selected.
    pub(crate) count: usize,
    /// The current branch, named in "Cherry-pick onto …" and "Reset … to here…".
    pub(crate) branch: Option<SharedString>,
    /// Whether the repository has a GitHub remote. Without one "View on GitHub" is left out
    /// rather than disabled, since a disabled entry reads as "not now".
    pub(crate) github: bool,
    /// The tags on the selected commit (one commit selected), in display order.
    pub(crate) tags: Vec<String>,
}

/// One tag entry's label: `label` alone for a commit's only tag, else with the tag's name.
fn tag_label(label: &str, name: &str, tags: usize) -> SharedString {
    if tags == 1 {
        label.to_owned().into()
    } else {
        format!("{label} {name}").into()
    }
}

/// The labels of the commands whose wording depends on the selection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Labels {
    pub(crate) squash: SharedString,
    pub(crate) fixup: SharedString,
    pub(crate) drop: SharedString,
    pub(crate) revert: SharedString,
    pub(crate) cherry_pick: SharedString,
    pub(crate) reset: SharedString,
}

impl Labels {
    /// The labels for `count` selected commits on `branch`.
    pub(crate) fn new(count: usize, branch: Option<&str>) -> Self {
        let onto = branch.map_or_else(
            || "Cherry-pick".to_owned(),
            |b| format!("Cherry-pick onto {b}"),
        );
        Self {
            squash: if count > 1 {
                format!("Squash {count} commits").into()
            } else {
                "Squash into parent".into()
            },
            fixup: if count > 1 {
                "Fixup into oldest".into()
            } else {
                "Fixup into parent".into()
            },
            drop: if count > 1 {
                format!("Drop {count} commits").into()
            } else {
                "Drop commit".into()
            },
            revert: if count > 1 {
                format!("Revert {count} commits").into()
            } else {
                "Revert…".into()
            },
            cherry_pick: if count > 1 {
                format!("{onto} ({count} commits)").into()
            } else {
                onto.into()
            },
            reset: branch
                .map_or_else(
                    || "Reset to here…".to_owned(),
                    |b| format!("Reset {b} to here…"),
                )
                .into(),
        }
    }
}

/// What the menu of one file of a commit acts on.
#[derive(Clone, Debug)]
pub(crate) struct FileMenuFacts {
    /// The repository the commit is in.
    pub(crate) model: Entity<RepositoryModel>,
    /// The file's path in the commit, relative to the working directory.
    pub(crate) path: BString,
    /// The commit whose version of the file the entries mean: the shown commit, or the new
    /// side of a range.
    pub(crate) commit: Oid,
    /// Whether the commit deletes the file, so it has no version there.
    pub(crate) deleted: bool,
    /// Whether the file is in the working tree now (a later commit or an edit may have
    /// removed it), looked for off the UI thread before the menu opens.
    pub(crate) on_disk: bool,
}

/// Where a file of a commit stands in the repository's working tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InWorkTree {
    /// The repository has no working tree (it is bare).
    NoWorkTree,
    /// The working tree no longer holds the file ([`FileMenuFacts::on_disk`]).
    Missing,
    /// The file is there.
    Present,
}

/// The labels [`file_menu`] would show for a file, in order (`None` is a separator), given
/// where the file stands in the working tree and whether the repository has a GitHub
/// remote. "Open in editor" and "Reveal in file manager" need the file on disk.
pub(crate) fn file_menu_labels(
    deleted: bool,
    work_tree: InWorkTree,
    github: bool,
) -> Vec<Option<&'static str>> {
    let mut labels = Vec::new();
    if work_tree != InWorkTree::NoWorkTree {
        labels.push(Some(crate::diff_pane::COPY_PATH));
    }
    labels.push(Some(crate::diff_pane::COPY_RELATIVE_PATH));
    if work_tree == InWorkTree::Present && !deleted {
        labels.extend([None, Some(OPEN_IN_EDITOR), Some(REVEAL)]);
    }
    labels.extend([None, Some(FILE_HISTORY)]);
    if !deleted {
        labels.extend([Some(BLAME), None, Some(crate::patches::RESTORE_SHOWN_FILE)]);
        if github {
            labels.extend([None, Some(OPEN_ON_GITHUB)]);
        }
    }
    labels
}

const OPEN_IN_EDITOR: &str = "Open in editor";
const REVEAL: &str = "Reveal in file manager";
const FILE_HISTORY: &str = "File history";
const BLAME: &str = "Blame";
const OPEN_ON_GITHUB: &str = "Open on GitHub";

/// Builds the menu of one file of a commit (module docs). Every entry runs the code its
/// namesake runs elsewhere: the Changes list's path and open entries, the file history and
/// blame sheets at `commit`, [`crate::patches::restore_file`] (one undoable job).
pub(crate) fn file_menu(facts: FileMenuFacts, window: &mut Window, cx: &mut App) -> Entity<Menu> {
    let FileMenuFacts {
        model,
        path,
        commit,
        deleted,
        on_disk,
    } = facts;
    let (work_dir, github) = {
        let model = model.read(cx);
        (
            model.repository().map(|r| r.work_dir().to_owned()),
            model
                .snapshot()
                .and_then(|snapshot| lycoris_state::github_remote(&snapshot.remotes)),
        )
    };
    let relative = path.to_str_lossy().into_owned();
    let absolute = work_dir.map(|dir| dir.join(&relative));
    let work_tree = match (&absolute, on_disk) {
        (None, _) => InWorkTree::NoWorkTree,
        (Some(_), false) => InWorkTree::Missing,
        (Some(_), true) => InWorkTree::Present,
    };
    let labels = file_menu_labels(deleted, work_tree, github.is_some());
    Menu::build(window, cx, move |mut menu| {
        for label in labels {
            let Some(label) = label else {
                menu = menu.separator();
                continue;
            };
            menu = menu.entry(file_entry(
                label,
                &model,
                &path,
                commit,
                absolute.as_deref(),
                github.as_ref(),
            ));
        }
        menu
    })
}

/// The entry named `label` of [`file_menu`].
fn file_entry(
    label: &'static str,
    model: &Entity<RepositoryModel>,
    path: &BString,
    commit: Oid,
    absolute: Option<&std::path::Path>,
    github: Option<&RemoteRepo>,
) -> MenuEntry {
    let on_disk = absolute.map_or_default(std::path::Path::to_owned);
    let (model, path) = (model.clone(), path.clone());
    let url = github.map(|remote| crate::diff_pane::file_url(remote, commit, path.as_bstr()));
    MenuEntry::new(label, move |_, cx| match label {
        crate::diff_pane::COPY_PATH => {
            let text = on_disk.to_string_lossy().into_owned();
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
        crate::diff_pane::COPY_RELATIVE_PATH => {
            let text = path.to_str_lossy().into_owned();
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
        OPEN_IN_EDITOR => crate::integrations::open_in_editor(&on_disk, None, cx).detach(),
        REVEAL => crate::integrations::reveal_in_file_manager(&on_disk, cx).detach(),
        FILE_HISTORY => {
            crate::file_history::open(path.clone(), Some(commit), cx);
        }
        BLAME => {
            crate::blame::open(path.clone(), Some(commit), None, cx);
        }
        crate::patches::RESTORE_SHOWN_FILE => {
            crate::patches::restore_file(&model, commit, path.clone(), cx);
        }
        OPEN_ON_GITHUB => {
            if let Some(url) = &url {
                crate::github_status::open_web(url, cx);
            }
        }
        _ => debug_assert!(false, "a file menu label without a command: {label}"),
    })
}

/// Builds the context menu for the selection; `focus` is the list, where the actions are
/// dispatched and whose bindings the shortcuts show.
pub(crate) fn commit_menu(
    facts: &MenuFacts,
    focus: &FocusHandle,
    window: &mut Window,
    cx: &mut App,
) -> Entity<Menu> {
    let entries = entries(facts);
    let shortcuts: Vec<Option<SharedString>> = entries
        .iter()
        .map(|entry| {
            entry
                .as_ref()
                .and_then(|(_, action, _, _)| shortcut(action.as_ref(), focus, window, cx))
        })
        .collect();
    Menu::build(window, cx, move |mut menu| {
        for (entry, shortcut) in entries.into_iter().zip(shortcuts) {
            let Some((label, action, enabled, destructive)) = entry else {
                menu = menu.separator();
                continue;
            };
            let mut item = MenuEntry::new(label, move |window, cx| {
                window.dispatch_action(action.boxed_clone(), cx);
            })
            .disabled(!enabled);
            if destructive {
                item = item.destructive();
            }
            if let Some(shortcut) = shortcut {
                item = item.shortcut(shortcut);
            }
            menu = menu.entry(item);
        }
        menu
    })
}

/// The menu's entries for `facts`, top to bottom; `None` is a separator.
fn entries(facts: &MenuFacts) -> Vec<Entry> {
    let can = facts.abilities;
    let labels = Labels::new(facts.count, facts.branch.as_deref());
    let mut entries: Vec<Entry> = vec![
        Some(("Reword…".into(), Box::new(Reword), can.reword, false)),
        Some((labels.squash, Box::new(SquashIntoParent), can.squash, false)),
        Some((labels.fixup, Box::new(FixupIntoParent), can.fixup, false)),
        Some(("Move up".into(), Box::new(MoveUp), can.move_up, false)),
        Some(("Move down".into(), Box::new(MoveDown), can.move_down, false)),
        Some((
            "Edit history from here…".into(),
            Box::new(EditHistoryFromHere),
            can.edit_from_here,
            false,
        )),
        Some((
            "Amend with staged changes".into(),
            Box::new(AmendWithStaged),
            can.amend_older,
            false,
        )),
        Some((
            "Move to new branch…".into(),
            Box::new(MoveToNewBranch),
            can.move_to_branch,
            false,
        )),
        Some((
            super::split::SPLIT_COMMIT.into(),
            Box::new(SplitCommit),
            can.split,
            false,
        )),
    ];
    if can.amend_head {
        entries.push(Some((
            "Amend last commit".into(),
            Box::new(AmendLastCommit),
            true,
            false,
        )));
        entries.push(Some((
            "Undo last commit".into(),
            Box::new(UndoLastCommit),
            can.undo_head,
            false,
        )));
    }
    let rest: Vec<Entry> = vec![
        None,
        Some((labels.revert, Box::new(RevertCommit), can.revert, false)),
        Some((
            labels.cherry_pick,
            Box::new(CherryPick),
            can.cherry_pick,
            false,
        )),
        Some((
            "Cherry-pick onto…".into(),
            Box::new(CherryPickOnto),
            can.pick_onto,
            false,
        )),
        Some((labels.reset, Box::new(ResetToHere), can.reset, false)),
        Some((
            "Check out commit".into(),
            Box::new(CheckoutCommit),
            can.checkout,
            false,
        )),
        // The commit's files in the Code screen.
        Some((
            crate::browse::BROWSE_COMMIT.into(),
            Box::new(crate::browse::actions::BrowseCommit),
            facts.count == 1,
            false,
        )),
        // The shown file as this commit has it; the commits as a patch.
        Some((
            crate::patches::RESTORE_SHOWN_FILE.into(),
            Box::new(crate::patches::RestoreShownFile),
            facts.count == 1,
            false,
        )),
        Some((
            crate::patches::SAVE_AS_PATCH.into(),
            Box::new(crate::patches::SaveAsPatch),
            facts.count > 0,
            false,
        )),
        Some((
            crate::patches::COPY_AS_PATCH.into(),
            Box::new(crate::patches::CopyAsPatch),
            facts.count > 0,
            false,
        )),
        None,
        Some((
            "Create branch here…".into(),
            Box::new(CreateBranchHere),
            can.create_ref,
            false,
        )),
        Some((
            "Create tag…".into(),
            Box::new(CreateTagHere),
            can.create_ref,
            false,
        )),
        None,
        Some(("Copy SHA".into(), Box::new(CopySha), can.copy, false)),
        Some((
            "Copy short SHA".into(),
            Box::new(CopyShortSha),
            can.copy,
            false,
        )),
        Some((
            "Copy message".into(),
            Box::new(CopyMessage),
            can.copy,
            false,
        )),
    ];
    entries.extend(rest);
    for name in &facts.tags {
        entries.push(Some((
            tag_label("Copy tag name", name, facts.tags.len()),
            Box::new(crate::tags::CopyTagName { name: name.clone() }),
            true,
            false,
        )));
    }
    if facts.github {
        entries.push(Some((
            "View on GitHub".into(),
            Box::new(ViewOnGitHub),
            can.view_on_github,
            false,
        )));
    }
    entries.push(None);
    entries.push(Some((labels.drop, Box::new(DropCommits), can.drop, true)));
    for name in &facts.tags {
        entries.push(Some((
            tag_label("Delete tag", name, facts.tags.len()),
            Box::new(crate::tags::DeleteTag { name: name.clone() }),
            true,
            true,
        )));
    }
    entries
}

/// `action`'s binding as the menu writes it ("Alt+Up"), resolved for `focus`.
pub(crate) fn shortcut(
    action: &dyn Action,
    focus: &FocusHandle,
    window: &Window,
    cx: &App,
) -> Option<SharedString> {
    let binding = keymap::shown_binding(action, Some(focus), window, cx)?;
    let keys: Vec<String> = keymap::keycap_labels(&binding)
        .iter()
        .map(|label| match label.as_ref() {
            "↑" => "Up".to_owned(),
            "↓" => "Down".to_owned(),
            other => other.to_owned(),
        })
        .collect();
    Some(keys.join("+").into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_files_menu_leaves_out_what_cannot_apply() {
        let labels = |deleted, work_tree: bool, github| -> Vec<&str> {
            let work_tree = if work_tree {
                InWorkTree::Present
            } else {
                InWorkTree::NoWorkTree
            };
            file_menu_labels(deleted, work_tree, github)
                .into_iter()
                .map(|label| label.unwrap_or("-"))
                .collect()
        };
        assert_eq!(
            labels(false, true, true),
            [
                "Copy path",
                "Copy relative path",
                "-",
                "Open in editor",
                "Reveal in file manager",
                "-",
                "File history",
                "Blame",
                "-",
                "Restore file from this commit",
                "-",
                "Open on GitHub",
            ]
        );
        // A file the commit deletes has a past, but no version to open, blame or restore.
        assert_eq!(
            labels(true, true, true),
            ["Copy path", "Copy relative path", "-", "File history"]
        );
        // A bare repository has no path on disk; no GitHub remote, no page.
        assert_eq!(
            labels(false, false, false),
            [
                "Copy relative path",
                "-",
                "File history",
                "Blame",
                "-",
                "Restore file from this commit",
            ]
        );
        // A file gone from the working tree since has nothing to open or reveal there.
        assert_eq!(
            file_menu_labels(false, InWorkTree::Missing, false)
                .into_iter()
                .map(|label| label.unwrap_or("-"))
                .collect::<Vec<_>>(),
            [
                "Copy path",
                "Copy relative path",
                "-",
                "File history",
                "Blame",
                "-",
                "Restore file from this commit",
            ]
        );
    }

    #[test]
    fn labels_name_the_count_and_the_branch() {
        let one = Labels::new(1, Some("main"));
        assert_eq!(one.squash, "Squash into parent");
        assert_eq!(one.cherry_pick, "Cherry-pick onto main");
        assert_eq!(one.reset, "Reset main to here…");
        assert_eq!(one.revert, "Revert…");
        let three = Labels::new(3, None);
        assert_eq!(three.squash, "Squash 3 commits");
        assert_eq!(three.fixup, "Fixup into oldest");
        assert_eq!(three.drop, "Drop 3 commits");
        assert_eq!(three.revert, "Revert 3 commits");
        assert_eq!(three.cherry_pick, "Cherry-pick (3 commits)");
        assert_eq!(three.reset, "Reset to here…");
    }

    #[test]
    fn view_on_github_shows_only_with_a_github_remote() {
        let labels = |github: bool| -> Vec<String> {
            let facts = MenuFacts {
                abilities: Abilities::default(),
                count: 1,
                branch: None,
                github,
                tags: Vec::new(),
            };
            entries(&facts)
                .into_iter()
                .flatten()
                .map(|(label, ..)| label.to_string())
                .collect()
        };
        assert!(labels(true).iter().any(|label| label == "View on GitHub"));
        assert!(
            !labels(false).iter().any(|label| label == "View on GitHub"),
            "left out, not disabled, without a GitHub remote"
        );
    }
}
