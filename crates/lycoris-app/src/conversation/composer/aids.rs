//! The composer's key handlers for the Markdown writing aids. What each key does to
//! the text is decided by [`writing_aids`]; here the result is applied to the editor as one
//! undo step.

use std::ops::Range;

use gpui::{Context, Window};

use super::Composer;
use crate::conversation::writing_aids::{self, Aid};
use crate::conversation::{
    Bold, Code, ContinueList, IndentListItem, InsertLink, Italic, OutdentListItem,
};

impl Composer {
    pub(super) fn on_bold(&mut self, _: &Bold, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.aid(window, cx, |text, selection| {
            Some(writing_aids::wrap(text, selection, writing_aids::BOLD))
        });
    }

    pub(super) fn on_italic(
        &mut self,
        _: &Italic,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.aid(window, cx, |text, selection| {
            Some(writing_aids::wrap(text, selection, writing_aids::ITALIC))
        });
    }

    pub(super) fn on_link(
        &mut self,
        _: &InsertLink,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.aid(window, cx, |text, selection| {
            Some(writing_aids::link(text, selection))
        });
    }

    pub(super) fn on_code(&mut self, _: &Code, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.aid(window, cx, |text, selection| {
            Some(writing_aids::code(text, selection))
        });
    }

    pub(super) fn on_continue_list(
        &mut self,
        _: &ContinueList,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.aid(window, cx, writing_aids::continue_list);
    }

    pub(super) fn on_indent(
        &mut self,
        _: &IndentListItem,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.aid(window, cx, |text, selection| {
            writing_aids::indent(text, selection, false)
        });
    }

    pub(super) fn on_outdent(
        &mut self,
        _: &OutdentListItem,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.aid(window, cx, |text, selection| {
            writing_aids::indent(text, selection, true)
        });
    }

    /// Applies what `aid` makes of the text and the selection, as one undo step. When it
    /// has nothing to do (`None`: the caret is not in a list item) the key goes on to its
    /// next binding, so Enter is still a line break.
    fn aid(
        &mut self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
        aid: impl FnOnce(&str, &Range<usize>) -> Option<Aid>,
    ) {
        let editor = self.editor.read(cx);
        let Some(aid) = aid(editor.text(), &editor.selection()) else {
            cx.propagate();
            return;
        };
        self.editor.update(cx, |editor, cx| {
            editor.replace_range(aid.range, &aid.text, aid.selection, window, cx);
        });
    }
}
