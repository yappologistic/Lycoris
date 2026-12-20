//! Conflicted files and their resolution.
//!
//! [`ConflictPanel`] lists the active repository's conflicted files. For the selected file it
//! offers each side by name ("Use main", "Use feature"; during a rebase the names follow what
//! the user sees, not git's ours and theirs), keeping or deleting a file one side deleted,
//! Mark resolved (refused while conflict markers remain) and Open in editor. A file whose
//! markers were removed outside the app shows "No conflict markers left" on the next refresh.
//! Its header carries the operation's Abort, Skip and Continue; Continue is enabled once no
//! conflict remains.
//!
//! Resolving runs `Repository::resolve` as a job. Using a side or deleting the file replaces
//! the working-tree file, hand edits included; Mark resolved stages the file as it is. Every
//! resolution is recorded first (`OpKind::Resolve`: the file's content and index stages) and
//! its toast offers Undo, during a merge, rebase, cherry-pick or revert too: Undo puts the
//! conflicted file back without touching the operation, so nothing is asked first. Those
//! records belong to the operation (or its step) and are dropped once it ends: Continue
//! makes the resolutions part of the operation's own entry, Abort takes them back.
//!
//! "Resolve…" (Enter on a row) opens the [`ConflictEditor`]: both sides and the result,
//! block by block, saved and staged in one step. With a merge tool set in Settings
//! (`[merge] tool`), the row's menu also offers "Open in `<tool>`": `git mergetool` as a job,
//! recorded like any resolution, whose toast says whether the tool resolved the file.
//!
//! # Keyboard
//!
//! F6 reaches the panel (it is the screen's first pane while it shows), and it takes the
//! focus by itself when conflicts are all that is left. ↑/↓ pick a file; Alt+1 and Alt+2 use
//! a side, Alt+3 marks the file resolved and Shift+Delete deletes it ([`actions`]);
//! Shift+F10 opens the same choices as a menu. The file rows scroll within half the column.
//!
//! A conflicted file's diff (`DiffSource::Conflict`: the file with its markers against
//! git's "ours" side) carries a [`ConflictLegend`] naming both sides; a conflict without
//! merged content (a deleted side) shows its [`summary`] instead of a diff. Staging keys on
//! a conflicted file are answered by [`ConflictPanel::explain_resolve_first`]. Its conflict
//! blocks are marked in the gutter ([`markers`]).
//!
//! # Threading
//!
//! The markers and the sides' names are read in the background after each status refresh.

pub mod actions;
mod describe;
pub mod editor;
mod legend;
pub mod markers;
mod panel;

use gpui::App;

use crate::commands::{Availability, Category, Command, CommandRegistry};

pub use describe::{ResolveChoice, choices, has_content, kind_text, summary};
pub use editor::ConflictEditor;
pub use legend::ConflictLegend;
pub use panel::{ConflictPanel, ConflictPanelEvent, ConflictedFile};

/// Registers the panel's actions as palette commands, offered while the panel has focus,
/// and starts marking conflict blocks in conflicted files' diffs ([`markers`]).
pub(crate) fn init(cx: &mut App) {
    markers::init(cx);
    for command in [
        Command::new(
            actions::UseOurs,
            "Resolve with the current side",
            Category::Operations,
        )
        .synonyms(&["use ours", "keep mine"]),
        Command::new(
            actions::UseTheirs,
            "Resolve with the incoming side",
            Category::Operations,
        )
        .synonyms(&["use theirs", "take theirs"]),
        Command::new(
            actions::MarkResolved,
            "Mark conflict resolved",
            Category::Operations,
        )
        .synonyms(&["resolve file", "stage resolved"]),
        Command::new(
            actions::DeleteFile,
            "Resolve by deleting the file",
            Category::Operations,
        )
        .synonyms(&["remove conflicted file"]),
        Command::new(
            actions::OpenEditor,
            "Resolve in the conflict editor",
            Category::Operations,
        )
        .synonyms(&["merge editor", "three-way merge", "resolve conflict"]),
        Command::new(
            actions::OpenMergeTool,
            "Resolve in the external merge tool",
            Category::Operations,
        )
        .synonyms(&["mergetool", "meld", "kdiff3"]),
        Command::new(editor::NextConflict, "Next conflict", Category::Operations),
        Command::new(
            editor::PreviousConflict,
            "Previous conflict",
            Category::Operations,
        ),
        Command::new(
            editor::TakeOurs,
            "Use the current side for this conflict",
            Category::Operations,
        )
        .synonyms(&["take mine", "keep current"]),
        Command::new(
            editor::TakeTheirs,
            "Use the incoming side for this conflict",
            Category::Operations,
        )
        .synonyms(&["take theirs", "keep incoming"]),
        Command::new(
            editor::TakeBoth,
            "Use both sides for this conflict",
            Category::Operations,
        )
        .synonyms(&["take both", "keep both"]),
        Command::new(
            editor::TakeBothTheirsFirst,
            "Use both sides, incoming first",
            Category::Operations,
        ),
        Command::new(
            editor::EditBlock,
            "Edit this conflict by hand",
            Category::Operations,
        ),
        Command::new(
            editor::ToggleBase,
            "Show or hide the base",
            Category::Operations,
        )
        .synonyms(&["common ancestor", "diff3"]),
        Command::new(
            editor::UndoChoice,
            "Undo the last conflict choice",
            Category::Operations,
        ),
        Command::new(
            editor::RedoChoice,
            "Redo the last conflict choice",
            Category::Operations,
        ),
        Command::new(
            editor::SaveResolution,
            "Save and mark resolved",
            Category::Operations,
        ),
        Command::new(
            editor::CloseEditor,
            "Close the conflict editor",
            Category::Operations,
        ),
    ] {
        CommandRegistry::register(command.available(Availability::InFocus), cx);
    }
}
