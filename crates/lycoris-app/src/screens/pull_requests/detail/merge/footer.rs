//! [`PullFooter`]: what follows the last item of a pull request's conversation, inside the
//! timeline's own scroll: the merge box, then the comment composer, as on github.com.

use gpui::{Context, Entity, IntoElement, ParentElement as _, Render, Styled as _, Window, div};

use super::MergeBox;
use crate::conversation::Composer;

/// The conversation's footer: the merge box above the composer.
pub(crate) struct PullFooter {
    merge_box: Entity<MergeBox>,
    composer: Entity<Composer>,
}

impl PullFooter {
    /// The footer over the detail's merge box and composer.
    pub(crate) fn new(merge_box: Entity<MergeBox>, composer: Entity<Composer>) -> PullFooter {
        PullFooter {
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
            .child(self.merge_box.clone())
            .child(self.composer.clone())
    }
}
