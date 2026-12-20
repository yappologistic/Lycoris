//! The conflict blocks of a conflicted file's diff, marked in the gutter.
//!
//! A conflicted file's diff (`DiffSource::Conflict`) is the file with its markers against
//! git's "ours" side: the marker lines and the incoming lines are added, the current side's
//! lines inside a block are context. Each block gets a [`MarkerTone::Danger`] gutter marker
//! over its lines, from its `<<<<<<<` line to its `>>>>>>>` line (`DiffView` annotations), so
//! the blocks stand out from the clean lines around them in both layouts.
//!
//! Blocks are found the way the conflict editor's parser finds them
//! ([`lycoris_git::marker_blocks`] over the added lines, which hold every marker line), so a
//! setext heading or a stray `=======` outside a block is not marked.
//!
//! # Wiring
//!
//! `init` watches every [`DiffPane`] as it is created and decorates its diff whenever the
//! diff shown changes: the Changes screen needs no code of its own. A pane that leaves a
//! conflicted file drops the markers it was given. The work is linear in the diff's lines
//! and runs once per loaded diff: the diff is shared behind an `Arc`, and the pane keeps a
//! `Weak` to the one it decorated, which tells a new diff from a redraw (the `Weak` keeps
//! the old allocation, so a reloaded diff can never reuse its address).

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Weak};

use gpui::{App, Context, Entity};
use lycoris_diff::{FileDiff, LineKind};
use lycoris_ui::{Annotation, AnnotationId, DiffView, LineRef, MarkerTone};

use crate::DiffSource;
use crate::diff_pane::DiffPane;

/// Annotation ids of the conflict markers start here, clear of small ids another caller
/// may pick for the same view.
const FIRST_ID: AnnotationId = 0xC0F1_1C70_0000_0000;

/// One gutter marker per conflict block of `diff`, over the block's lines on the new side.
pub fn marker_annotations(diff: &FileDiff) -> Vec<Annotation> {
    let added: Vec<(u32, &[u8])> = diff
        .hunks()
        .iter()
        .flat_map(|hunk| &hunk.lines)
        .filter(|line| line.kind == LineKind::Added)
        .filter_map(|line| Some((line.new_line?, line.text.as_slice())))
        .collect();
    let line_of = |index: usize| added.get(index).map(|&(line, _)| line);
    lycoris_git::marker_blocks(added.iter().map(|&(_, text)| text))
        .into_iter()
        .zip(FIRST_ID..)
        .filter_map(|(block, id)| {
            let (start, end) = (line_of(*block.start())?, line_of(*block.end())?);
            Some(
                Annotation::marker(id, LineRef::new(end), MarkerTone::Danger)
                    .starting_at(LineRef::new(start)),
            )
        })
        .collect()
}

/// Decorates the diff of every [`DiffPane`] that shows a conflicted file (module docs).
pub(crate) fn init(cx: &mut App) {
    cx.observe_new(|pane: &mut DiffPane, _, cx: &mut Context<'_, DiffPane>| {
        let view = pane.view().clone();
        // The diff last decorated; none when the view carries no markers of ours.
        let decorated = Rc::new(RefCell::new(Weak::new()));
        cx.observe(&view, move |pane, view, cx| {
            decorate(pane, &view, &decorated, cx);
        })
        .detach();
    })
    .detach();
}

/// Puts the markers on `view` when its pane shows a newly loaded conflicted file, and takes
/// them off when it moves to another kind of diff.
fn decorate(
    pane: &DiffPane,
    view: &Entity<DiffView>,
    decorated: &RefCell<Weak<FileDiff>>,
    cx: &mut App,
) {
    let conflict = matches!(
        pane.file().map(|file| &file.source),
        Some(DiffSource::Conflict(_))
    );
    let diff = view.read(cx).file().filter(|_| conflict).cloned();
    if !take_if_new(&mut decorated.borrow_mut(), diff.as_ref()) {
        return;
    }
    let annotations = diff.as_deref().map_or_else(Vec::new, marker_annotations);
    view.update(cx, |view, cx| {
        view.set_conflict_markers(diff.is_some(), cx);
        view.set_annotations(annotations, cx);
    });
}

/// Whether `now` is another value than the one `last` points at (none counts as a value);
/// if so `last` points at `now` from here on.
fn take_if_new<T>(last: &mut Weak<T>, now: Option<&Arc<T>>) -> bool {
    let now = now.map_or_else(Weak::new, Arc::downgrade);
    if Weak::ptr_eq(last, &now) {
        return false;
    }
    *last = now;
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_value_put_where_a_dropped_one_was_still_counts_as_new() {
        let mut last = Weak::new();
        assert!(!take_if_new::<[u64; 8]>(&mut last, None), "none, then none");
        let first = Arc::new([1_u64; 8]);
        assert!(take_if_new(&mut last, Some(&first)));
        assert!(
            !take_if_new(&mut last, Some(&first)),
            "the same diff is a redraw"
        );
        drop(first);
        // The allocator would hand this one the dropped diff's address if nothing held it.
        for round in 0..64_u64 {
            let next = Arc::new([round; 8]);
            assert!(take_if_new(&mut last, Some(&next)), "round {round}");
        }
        assert!(take_if_new(&mut last, None), "leaving a conflicted file");
    }
}
