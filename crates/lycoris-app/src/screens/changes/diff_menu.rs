//! What the diff's context menu offers in Changes: staging, unstaging and discarding the
//! line or the hunk that was right-clicked.
//!
//! The entries follow the diff shown, as the keys do ([`Changes::line_action`]): an unstaged
//! or untracked diff stages and discards, a staged one unstages, and a conflicted file's diff
//! offers nothing (it is resolved, not staged). A line entry acts on the lines checked in the
//! selection gutter when the line clicked is one of them, else on that line alone; a hunk
//! entry always takes the whole hunk. While the pane is reading a file the menu has none of
//! these entries: the view then still shows the diff it had, which may be another file's or
//! the other side's (`DiffContext::patches`).
//!
//! Staging is undone by unstaging, so it runs at once. Discarding from the menu asks first:
//! the entry sits beside harmless ones, where a slip of the pointer is easy. The discard
//! itself is the one `Delete` makes, undoable from its toast.

use std::sync::Arc;

use bstr::ByteSlice as _;
use gpui::{App, Context, WeakEntity, Window};
use lycoris_diff::{Content, FileDiff, LineId, LineSelection, PatchMode};
use lycoris_ui::{MenuEntry, diff_actions};

use super::staging::{self, LineAction};
use super::{Changes, DiffSource};
use crate::diff_pane::{DiffContext, shortcut_text};
use crate::operations::dialog::ConfirmDialog;

/// The lines a line entry acts on for a click on `line`: the checked lines when `line` is one
/// of them, else `line` alone; with the lines git needs beside them at the end of a file
/// without a final newline. `None` when `line` is not a change.
fn clicked_lines(context: &DiffContext, line: LineId, mode: PatchMode) -> Option<LineSelection> {
    let changed = context
        .diff
        .hunks()
        .get(line.hunk)
        .and_then(|hunk| hunk.lines.get(line.line))
        .is_some_and(|line| line.kind.is_change());
    if !changed {
        return None;
    }
    let picked = if context.selection.contains(line) {
        context.selection.clone()
    } else {
        let mut alone = LineSelection::new();
        alone.insert(line);
        alone
    };
    Some(picked.with_eof_partners(&context.diff, mode))
}

/// "line" or "3 selected lines", for the lines the user picked (`picked`, counted without
/// the ones git needs beside them).
fn lines_label(context: &DiffContext, line: LineId) -> String {
    match context.selection.len() {
        count if count > 1 && context.selection.contains(line) => {
            format!("{count} selected lines")
        }
        _ => "line".to_owned(),
    }
}

impl Changes {
    /// The entries the diff's context menu gets for `context` (see the module docs). Built
    /// while the pane is being updated: everything about the diff comes from `context`.
    pub(super) fn diff_context_entries(
        &self,
        changes: &WeakEntity<Self>,
        context: &DiffContext,
        window: &Window,
        cx: &App,
    ) -> Vec<MenuEntry> {
        let action = match context.source {
            Some(DiffSource::Unstaged | DiffSource::Untracked(_)) => LineAction::Stage,
            Some(DiffSource::Staged) => LineAction::Unstage,
            Some(
                DiffSource::Conflict(_)
                | DiffSource::Commit(_)
                | DiffSource::Range { .. }
                | DiffSource::Stash(_)
                | DiffSource::StashUntracked(_),
            )
            | None => return Vec::new(),
        };
        // The same conditions as the keys: a file row is shown, the diff makes patches
        // (whitespace is not hidden, and no read is in flight that would leave the view on
        // another file's diff) and it is text.
        if self.cursor_row().is_none()
            || !context.patches
            || !matches!(context.diff.content, Content::Text(_))
        {
            return Vec::new();
        }
        let (verb, mode) = match action {
            LineAction::Stage => ("Stage", PatchMode::Stage),
            LineAction::Unstage => ("Unstage", PatchMode::Unstage),
        };
        let mut entries = Vec::new();
        let line = context
            .line
            .and_then(|line| Some((line, clicked_lines(context, line, mode)?)));
        if let Some((line, lines)) = &line {
            entries.push(apply_entry(
                format!("{verb} {}", lines_label(context, *line)),
                changes,
                &context.diff,
                lines.clone(),
                action,
            ));
        }
        if let Some(hunk) = context.hunk {
            let whole = LineSelection::hunk(&context.diff, hunk);
            let mut entry = apply_entry(
                format!("{verb} hunk"),
                changes,
                &context.diff,
                whole,
                action,
            );
            // Enter does the same while no line of the hunk is checked.
            let checked = context.selection.iter().any(|id| id.hunk == hunk);
            if let Some(key) = (!checked)
                .then(|| shortcut_text(&diff_actions::HunkAction, &context.focus, window, cx))
                .flatten()
            {
                entry = entry.shortcut(key);
            }
            entries.push(entry);
        }
        if action == LineAction::Stage {
            if let Some((line, _)) = &line
                && let Some(lines) = clicked_lines(context, *line, PatchMode::Discard)
            {
                let what = lines_label(context, *line);
                entries.push(discard_entry(&what, changes, &context.diff, lines));
            }
            if let Some(hunk) = context.hunk {
                let whole = LineSelection::hunk(&context.diff, hunk);
                entries.push(discard_entry("hunk", changes, &context.diff, whole));
            }
        }
        entries
    }

    /// Stages or unstages `lines` of `file`, as the hunk button does for a hunk.
    fn apply_lines(
        &mut self,
        file: &FileDiff,
        lines: &LineSelection,
        action: LineAction,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(model) = self.model(cx) else {
            return;
        };
        if let Some(task) = staging::apply_lines(&model, file, lines, action, cx) {
            self.staging_task = Some(task);
        }
    }
}

/// An entry that stages or unstages `lines` of `file` at once.
fn apply_entry(
    label: String,
    changes: &WeakEntity<Changes>,
    file: &Arc<FileDiff>,
    lines: LineSelection,
    action: LineAction,
) -> MenuEntry {
    let (changes, file) = (changes.clone(), file.clone());
    MenuEntry::new(label, move |_, cx| {
        changes
            .update(cx, |changes, cx| {
                changes.apply_lines(&file, &lines, action, cx);
            })
            .ok();
    })
}

/// A destructive entry "Discard `what`…" that asks, then discards `lines` of `file` from the
/// working tree (undoable, like `Delete` in the diff).
fn discard_entry(
    what: &str,
    changes: &WeakEntity<Changes>,
    file: &Arc<FileDiff>,
    lines: LineSelection,
) -> MenuEntry {
    let (changes, file) = (changes.clone(), file.clone());
    let name = file
        .path()
        .map_or_else(String::new, |path| path.to_str_lossy().into_owned());
    let what = what.to_owned();
    MenuEntry::new(format!("Discard {what}\u{2026}"), move |window, cx| {
        let (changes, file, lines) = (changes.clone(), file.clone(), lines.clone());
        ConfirmDialog::open(
            format!("Discard {what}?"),
            format!("This removes the change from {name} in your working tree. You can undo this."),
            "Discard",
            move |_, cx| {
                changes
                    .update(cx, |changes, cx| {
                        changes.discard_lines(&file, &lines, cx);
                    })
                    .ok();
            },
            window,
            cx,
        );
    })
    .destructive()
}
