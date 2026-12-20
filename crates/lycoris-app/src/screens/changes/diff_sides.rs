//! The "Unstaged | Staged" switch in the diff header for a partially staged file (simple
//! mode): the index → working tree diff stages lines, the `HEAD` → index diff unstages them.

use gpui::{Context, IntoElement, Render, WeakEntity, Window};
use lycoris_ui::Segmented;

use super::Changes;

/// The switch view, put into the diff pane's toolbar while a partially staged file shows.
#[derive(Debug)]
pub(super) struct DiffSides {
    changes: WeakEntity<Changes>,
    staged: bool,
}

impl DiffSides {
    pub(super) fn new(changes: WeakEntity<Changes>) -> Self {
        DiffSides {
            changes,
            staged: false,
        }
    }

    /// Shows which side is current.
    pub(super) fn set_staged(&mut self, staged: bool, cx: &mut Context<'_, Self>) {
        if self.staged != staged {
            self.staged = staged;
            cx.notify();
        }
    }
}

impl Render for DiffSides {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        let changes = self.changes.clone();
        Segmented::new("diff-sides")
            .segment("Unstaged")
            .segment("Staged")
            .selected(usize::from(self.staged))
            .on_select(move |index, _, cx| {
                changes
                    .update(cx, |changes, cx| changes.show_staged_side(index == 1, cx))
                    .ok();
            })
    }
}
