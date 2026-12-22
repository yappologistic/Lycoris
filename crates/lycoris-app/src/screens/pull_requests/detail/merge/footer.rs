//! [`PullFooter`]: what follows the last item of a pull request's conversation, inside the
//! timeline's own scroll: the stack it belongs to, the merge box, then the comment composer, as on github.com.

use gpui::{Context, Entity, IntoElement, ParentElement as _, Render, Styled as _, Window, div};

use super::super::stack::StackMap;
use super::MergeBox;
use crate::conversation::Composer;

/// The conversation's footer: the stack map (empty for a pull request in no stack) and the
/// merge box above the composer.
pub(crate) struct PullFooter {
    stack_map: Entity<StackMap>,
    merge_box: Entity<MergeBox>,
    composer: Entity<Composer>,
}

impl PullFooter {
    /// The footer over the detail's stack map, merge box and composer.
    pub(in super::super) fn new(
        stack_map: Entity<StackMap>,
        merge_box: Entity<MergeBox>,
        composer: Entity<Composer>,
    ) -> PullFooter {
        PullFooter {
            stack_map,
            merge_box,
            composer,
        }
    }
}

impl Render for PullFooter {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .child(self.stack_map.clone())
            .child(self.merge_box.clone())
            .child(self.composer.clone())
    }
}
