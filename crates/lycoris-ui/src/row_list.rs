//! Keeping a long `gpui::list` of code rows scrollable end to end: the diff view and the
//! code view share it.
//!
//! The list measures only the rows it draws and treats every other row as zero height
//! unless it has a height hint. Zero-height rows break everything that works in pixels: the
//! scrollbar thumb spans only the measured rows, a scroll can go no further than them, and
//! revealing a far row (End, Page Down, a find match) stops short. Code rows are almost all
//! one line tall, so a hint of one line height is close to exact.
//!
//! The list drops every hint on its first layout and whenever its width changes (row heights
//! may depend on the width), so [`RowHints`] watches the width and puts the hints back on the
//! next frame.
//!
//! The line height itself changes with the code size and the row density. Every height the
//! list measured or was hinted is then stale, and GPUI keeps a row's last height as its hint
//! when asked to measure again, so [`RowHints`] also watches the line height and replaces
//! every row (`ListState::splice`, which forgets heights and hints alike), hints them at the
//! new line height and puts the scroll position back on the same row. The rows on screen are
//! laid out at the new height in the same frame; the scrollbar spans the new total at once.
//!
//! A list may also hold rows drawn in the interface font (the diff view's review-thread
//! blocks), whose heights follow the interface font and size rather than the line height.
//! [`RowHints::sync_with`] takes a key of those too and lets every height go when it changes,
//! as for a new line height.
//!
//! Rows taller than the hint (a diff's hunk headers, review threads) make a reveal of a far
//! row stop short: GPUI places it from the heights it knows, and the taller rows between are
//! measured only once laid out. [`Reveal`] checks the row once the list has laid it out and
//! reveals it again, from measured heights, on the next frame when it is not in view.

use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    App, Bounds, EntityId, IntoElement, ListOffset, ListState, Pixels, Styled as _, Window, canvas,
};

/// Re-applies one-line height hints to a list's rows after the list dropped them. Keep one
/// per list; call [`RowHints::sync`] at the start of `render` and mount
/// [`RowHints::watcher`] after the list element.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct RowHints {
    /// The list width the hints were last applied at.
    width: Option<Pixels>,
    /// The line height the list's rows were last measured with.
    line_height: Option<Pixels>,
    /// The key of the other row metrics the rows were last measured with
    /// ([`RowHints::sync_with`]).
    other: u64,
}

impl RowHints {
    /// Gives every row of `list` that has neither a measured height nor a hint a height of
    /// `line_height`, when the list's width changed since the hints were last applied (its
    /// layout then dropped them). Linear in the number of rows, and only after a width
    /// change.
    ///
    /// When `line_height` differs from the last call's (a new code size or density), every
    /// measured height is let go first, so no row keeps the height of the old line.
    pub(crate) fn sync(&mut self, list: &ListState, line_height: Pixels) {
        self.sync_with(list, line_height, 0);
    }

    /// [`RowHints::sync`] for a list whose rows also depend on other metrics (the interface
    /// font and size, for rows drawn in it): `other` is any key of them, and when it differs
    /// from the last call's every measured height is let go as for a new line height.
    pub(crate) fn sync_with(&mut self, list: &ListState, line_height: Pixels, other: u64) {
        let other_changed = self.line_height.is_some() && self.other != other;
        self.other = other;
        if let Some(measured) = self.line_height
            && (measured != line_height || other_changed)
        {
            let top = list.logical_scroll_top();
            let count = list.item_count();
            list.splice(0..count, count);
            // The same row stays at the top, as far into it as before in proportion.
            let scale = if measured > Pixels::ZERO {
                line_height / measured
            } else {
                1.
            };
            list.scroll_to(ListOffset {
                item_ix: top.item_ix,
                offset_in_item: top.offset_in_item * scale,
            });
            self.width = None;
        }
        self.line_height = Some(line_height);
        let width = list.viewport_bounds().size.width;
        if width > Pixels::ZERO && self.width != Some(width) {
            // Applying the hint keeps measured heights and fills in the rest.
            let _hinted = list.clone().with_uniform_item_height(line_height);
            self.width = Some(width);
        }
    }

    /// An empty element that, once the list has been laid out in this frame, asks `view`
    /// to render again on the next frame if the list's width no longer matches the hints.
    /// Mount it after the list so it is laid out after it.
    pub(crate) fn watcher(&self, list: &ListState, view: EntityId) -> impl IntoElement {
        let list = list.clone();
        let hinted = self.width;
        canvas(
            move |_: Bounds<Pixels>, window: &mut Window, _: &mut App| {
                let width = list.viewport_bounds().size.width;
                if width > Pixels::ZERO && hinted != Some(width) {
                    window.on_next_frame(move |_, cx| cx.notify(view));
                }
            },
            |_, (), _, _| {},
        )
        .absolute()
        .size_0()
    }
}

/// [`reveal_row`] with a check once the list has laid the row out (module docs). Keep one per
/// list; mount [`Reveal::watcher`] after the list element. Clones share the row waiting for
/// its check.
#[derive(Clone, Debug, Default)]
pub(crate) struct Reveal {
    /// The row revealed last, until the frame after the reveal has checked it.
    pending: Rc<Cell<Option<usize>>>,
}

impl Reveal {
    /// Scrolls `list` so row `row` is visible ([`reveal_row`]), and checks it once laid out.
    pub(crate) fn row(&self, list: &ListState, row: usize) {
        reveal_row(list, row);
        self.pending.set(Some(row));
    }

    /// An empty element that, once the list has been laid out in this frame, checks the row
    /// revealed last: when it is not wholly in view, it reveals it again (now from the heights
    /// this layout measured) and asks `view` to render on the next frame. One check per
    /// reveal, so scrolling away afterwards is never undone. Mount it after the list.
    pub(crate) fn watcher(&self, list: &ListState, view: EntityId) -> impl IntoElement {
        let (list, pending) = (list.clone(), self.pending.clone());
        canvas(
            move |_: Bounds<Pixels>, window: &mut Window, _: &mut App| {
                let Some(row) = pending.take() else {
                    return;
                };
                let viewport = list.viewport_bounds();
                if viewport.size.height <= Pixels::ZERO {
                    return;
                }
                let shown = list.bounds_for_item(row).is_some_and(|bounds| {
                    bounds.top() >= viewport.top() && bounds.bottom() <= viewport.bottom()
                });
                if !shown {
                    list.scroll_to_reveal_item(row);
                    window.on_next_frame(move |_, cx| cx.notify(view));
                }
            },
            |_, (), _, _| {},
        )
        .absolute()
        .size_0()
    }
}

/// Scrolls `list` so row `row` is visible. Before the list's first layout its viewport has
/// no height, and revealing would place the row just above it, so the row goes to the top.
pub(crate) fn reveal_row(list: &ListState, row: usize) {
    if list.viewport_bounds().size.height > Pixels::ZERO {
        list.scroll_to_reveal_item(row);
    } else {
        list.scroll_to(ListOffset {
            item_ix: row,
            offset_in_item: Pixels::ZERO,
        });
    }
}

#[cfg(test)]
mod tests {
    use gpui::{
        Context, Entity, IntoElement, ListAlignment, ParentElement as _, Render, TestAppContext,
        VisualTestContext, Window, div, list, px, size,
    };

    use super::*;

    /// A list of `ROWS` one-line rows of `line_height`, hinted by [`RowHints`].
    struct Lines {
        list: ListState,
        hints: RowHints,
        line_height: Pixels,
    }

    const ROWS: usize = 200;

    impl Render for Lines {
        fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
            self.hints.sync(&self.list, self.line_height);
            let line_height = self.line_height;
            div()
                .size_full()
                .child(
                    list(self.list.clone(), move |_, _, _| {
                        div().h(line_height).w_full().into_any_element()
                    })
                    .size_full(),
                )
                .child(self.hints.watcher(&self.list, cx.entity_id()))
        }
    }

    /// Draws frames until the hints the list dropped on a layout are back (the watcher asks
    /// for one more frame after such a layout).
    fn draw(view: &Entity<Lines>, cx: &mut VisualTestContext) {
        for _ in 0..3 {
            view.update(cx, |_, cx| cx.notify());
            cx.run_until_parked();
        }
    }

    /// The pixels the list scrolls in all plus its viewport: the height of all its rows.
    fn content_height(list: &ListState) -> Pixels {
        list.max_offset_for_scrollbar().y + list.viewport_bounds().size.height
    }

    /// A new line height (a density or code size change) leaves no row at the old height:
    /// rows measured while scrolling and rows only hinted all count at the new height, and
    /// the row at the top stays at the top.
    #[gpui::test]
    fn a_new_line_height_replaces_every_measured_and_hinted_height(cx: &mut TestAppContext) {
        let (view, cx) = cx.add_window_view(|_, _| Lines {
            list: ListState::new(ROWS, ListAlignment::Top, px(0.)),
            hints: RowHints::default(),
            line_height: px(20.),
        });
        cx.simulate_resize(size(px(400.), px(300.)));
        draw(&view, cx);
        let list = view.read_with(cx, |view, _| view.list.clone());
        assert_eq!(content_height(&list), px(20.) * 200., "every row is hinted");

        // Measure rows 60 to 75 for real, then stand on row 60.
        list.scroll_to(ListOffset {
            item_ix: 60,
            offset_in_item: px(10.),
        });
        draw(&view, cx);
        assert_eq!(content_height(&list), px(20.) * 200.);

        view.update(cx, |view, _| view.line_height = px(18.));
        draw(&view, cx);

        assert_eq!(
            content_height(&list),
            px(18.) * 200.,
            "no row keeps the old line's height"
        );
        let top = list.logical_scroll_top();
        assert_eq!(top.item_ix, 60, "the same row is at the top");
        assert_eq!(top.offset_in_item, px(9.), "as far into it, in proportion");
    }
}
