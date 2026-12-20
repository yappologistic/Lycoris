//! The editing actions both text fields share, written once against [`TextEditing`].

use gpui::{ClipboardItem, Context, Div, InteractiveElement as _, Stateful, Window};

use crate::{
    edit_buffer::EditBuffer,
    text_actions::{
        Backspace, Cancel, Confirm, Copy, Cut, Delete, DeleteWordLeft, DeleteWordRight,
        DocumentEnd, DocumentStart, End, Home, Left, Paste, Redo, Right, SelectAll, SelectLeft,
        SelectRight, SelectToDocumentEnd, SelectToDocumentStart, SelectToEnd, SelectToHome,
        SelectWordLeft, SelectWordRight, Undo, WordLeft, WordRight,
    },
};

/// A view that edits an [`EditBuffer`]: `TextInput` and `TextArea`.
pub(crate) trait TextEditing: Sized + 'static {
    /// The buffer being edited.
    fn buffer(&self) -> &EditBuffer;

    /// Whether the selection may leave the field (false for masked fields).
    fn can_copy(&self) -> bool;

    /// Whether the field accepts edits (false while disabled).
    fn is_editable(&self) -> bool;

    /// Runs an editing operation and reports a change if the text changed.
    fn edit<R>(
        &mut self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
        op: impl FnOnce(&mut EditBuffer) -> R,
    );

    /// Runs a caret or selection movement.
    fn navigate(
        &mut self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
        op: impl FnOnce(&mut EditBuffer),
    );

    /// Where Home moves the caret from `offset`.
    fn home(&self, offset: usize) -> usize;

    /// Where End moves the caret from `offset`.
    fn end(&self, offset: usize) -> usize;

    /// Reports the submit key and lets it reach surrounding bindings.
    fn confirm(&mut self, cx: &mut Context<'_, Self>);

    /// Reports Esc and lets it reach surrounding bindings.
    fn cancel(&mut self, cx: &mut Context<'_, Self>);
}

/// Registers every shared editing action on the field's root element.
pub(crate) fn editing_actions<V: TextEditing>(
    element: Stateful<Div>,
    cx: &mut Context<'_, V>,
) -> Stateful<Div> {
    element
        .on_action(
            cx.listener(|v: &mut V, _: &Backspace, w, cx| v.edit(w, cx, EditBuffer::backspace)),
        )
        .on_action(cx.listener(|v: &mut V, _: &Delete, w, cx| v.edit(w, cx, EditBuffer::delete)))
        .on_action(cx.listener(|v: &mut V, _: &DeleteWordLeft, w, cx| {
            v.edit(w, cx, EditBuffer::delete_word_left);
        }))
        .on_action(cx.listener(|v: &mut V, _: &DeleteWordRight, w, cx| {
            v.edit(w, cx, EditBuffer::delete_word_right);
        }))
        .on_action(
            cx.listener(|v: &mut V, _: &Left, w, cx| v.navigate(w, cx, EditBuffer::move_left)),
        )
        .on_action(cx.listener(|v: &mut V, _: &Right, w, cx| {
            v.navigate(w, cx, EditBuffer::move_right);
        }))
        .on_action(cx.listener(|v: &mut V, _: &WordLeft, w, cx| {
            v.navigate(w, cx, |b| b.move_to(b.previous_word(b.cursor())));
        }))
        .on_action(cx.listener(|v: &mut V, _: &WordRight, w, cx| {
            v.navigate(w, cx, |b| b.move_to(b.next_word(b.cursor())));
        }))
        .on_action(cx.listener(|v: &mut V, _: &SelectLeft, w, cx| {
            v.navigate(w, cx, |b| b.select_to(b.previous_grapheme(b.cursor())));
        }))
        .on_action(cx.listener(|v: &mut V, _: &SelectRight, w, cx| {
            v.navigate(w, cx, |b| b.select_to(b.next_grapheme(b.cursor())));
        }))
        .on_action(cx.listener(|v: &mut V, _: &SelectWordLeft, w, cx| {
            v.navigate(w, cx, |b| b.select_to(b.previous_word(b.cursor())));
        }))
        .on_action(cx.listener(|v: &mut V, _: &SelectWordRight, w, cx| {
            v.navigate(w, cx, |b| b.select_to(b.next_word(b.cursor())));
        }))
        .on_action(cx.listener(|v: &mut V, _: &Home, w, cx| {
            let target = v.home(v.buffer().cursor());
            v.navigate(w, cx, |b| b.move_to(target));
        }))
        .on_action(cx.listener(|v: &mut V, _: &End, w, cx| {
            let target = v.end(v.buffer().cursor());
            v.navigate(w, cx, |b| b.move_to(target));
        }))
        .on_action(cx.listener(|v: &mut V, _: &SelectToHome, w, cx| {
            let target = v.home(v.buffer().cursor());
            v.navigate(w, cx, |b| b.select_to(target));
        }))
        .on_action(cx.listener(|v: &mut V, _: &SelectToEnd, w, cx| {
            let target = v.end(v.buffer().cursor());
            v.navigate(w, cx, |b| b.select_to(target));
        }))
        .on_action(cx.listener(|v: &mut V, _: &DocumentStart, w, cx| {
            v.navigate(w, cx, |b| b.move_to(0));
        }))
        .on_action(cx.listener(|v: &mut V, _: &DocumentEnd, w, cx| {
            v.navigate(w, cx, |b| b.move_to(b.text().len()));
        }))
        .on_action(cx.listener(|v: &mut V, _: &SelectToDocumentStart, w, cx| {
            v.navigate(w, cx, |b| b.select_to(0));
        }))
        .on_action(cx.listener(|v: &mut V, _: &SelectToDocumentEnd, w, cx| {
            v.navigate(w, cx, |b| b.select_to(b.text().len()));
        }))
        .on_action(cx.listener(|v: &mut V, _: &SelectAll, w, cx| {
            v.navigate(w, cx, EditBuffer::select_all);
        }))
        .on_action(cx.listener(|v: &mut V, _: &Copy, _, cx| {
            if v.can_copy() && !v.buffer().selection().is_empty() {
                cx.write_to_clipboard(ClipboardItem::new_string(
                    v.buffer().selected_text().to_owned(),
                ));
            }
        }))
        .on_action(cx.listener(|v: &mut V, _: &Cut, w, cx| {
            if !v.can_copy() || !v.is_editable() || v.buffer().selection().is_empty() {
                return;
            }
            cx.write_to_clipboard(ClipboardItem::new_string(
                v.buffer().selected_text().to_owned(),
            ));
            v.edit(w, cx, EditBuffer::cut);
        }))
        .on_action(cx.listener(|v: &mut V, _: &Paste, w, cx| {
            if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                v.edit(w, cx, |b| {
                    b.paste(&text);
                });
            }
        }))
        .on_action(cx.listener(|v: &mut V, _: &Undo, w, cx| v.edit(w, cx, EditBuffer::undo)))
        .on_action(cx.listener(|v: &mut V, _: &Redo, w, cx| v.edit(w, cx, EditBuffer::redo)))
        .on_action(cx.listener(|v: &mut V, _: &Confirm, _, cx| v.confirm(cx)))
        .on_action(cx.listener(|v: &mut V, _: &Cancel, _, cx| v.cancel(cx)))
}
