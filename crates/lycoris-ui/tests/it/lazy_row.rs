//! [`LazyRow`]: a column of them draws what the same column of ordinary rows draws, at any
//! scroll position, and builds only the rows in view.

use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    AnyElement, App, ClickEvent, Context, InteractiveElement as _, IntoElement, Modifiers,
    ParentElement as _, Pixels, Point, Render, ScrollHandle, StatefulInteractiveElement as _,
    Styled as _, TestAppContext, VisualTestContext, Window, div, point, px, size,
};
use lycoris_theme::ActiveTheme as _;
use lycoris_ui::{LazyRow, ListHeader, ListRow, RowSelection};

use crate::support::init;

/// A scrolled column of `count` rows. Every seventh is a header, and row `tall` is a block of
/// another height: both are ordinary children between the others.
pub(crate) struct Column {
    pub(crate) lazy: bool,
    pub(crate) count: usize,
    pub(crate) tall: usize,
    pub(crate) scroll: ScrollHandle,
    built: Rc<Cell<usize>>,
    clicked: Rc<Cell<Option<usize>>>,
}

impl Column {
    pub(crate) fn new(lazy: bool, count: usize, tall: usize) -> Self {
        Column {
            lazy,
            count,
            tall,
            scroll: ScrollHandle::new(),
            built: Rc::default(),
            clicked: Rc::default(),
        }
    }

    fn row(&self, index: usize, cx: &Context<'_, Self>) -> AnyElement {
        if index.is_multiple_of(7) {
            return ListHeader::new(format!("Group {index}")).into_any_element();
        }
        let (built, clicked) = (self.built.clone(), self.clicked.clone());
        let selected = index.is_multiple_of(5);
        let (height, fill) = (cx.theme().list_row_height(), cx.theme().colors.bg_raised);
        let build = move || {
            built.set(built.get() + 1);
            let click = move |_: &ClickEvent, _: &mut Window, _: &mut App| clicked.set(Some(index));
            if index.is_multiple_of(3) {
                // A flex row without a width fills the column too.
                return div()
                    .id(index)
                    .debug_selector(move || format!("row-{index}"))
                    .flex()
                    .flex_none()
                    .justify_between()
                    .h(height)
                    .bg(fill)
                    .on_click(click)
                    .child(format!("left {index}"))
                    .child("right")
                    .into_any_element();
            }
            ListRow::new(("row", index))
                .debug_selector(move || format!("row-{index}"))
                .label(format!("file-{index}.rs"))
                .secondary(format!("crates/number/{index}/src"))
                .selection(if selected {
                    RowSelection::Focused
                } else {
                    RowSelection::None
                })
                .on_click(click)
                .into_any_element()
        };
        if index == self.tall {
            div().pb_8().child(build()).into_any_element()
        } else if self.lazy {
            LazyRow::new(height, move |_, _| Some(build())).into_any_element()
        } else {
            build()
        }
    }
}

impl Render for Column {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let colors = cx.theme().colors;
        div().size_full().bg(colors.bg_panel).child(
            div()
                .id("column")
                .w(px(300.))
                .h(px(200.))
                .p_2()
                .flex()
                .flex_col()
                .gap_px()
                .text_color(colors.text_primary)
                .overflow_y_scroll()
                .track_scroll(&self.scroll)
                .children((0..self.count).map(|index| self.row(index, cx))),
        )
    }
}

/// What a column shows at `offset`: the bounds of each row in view, and the place the scroll
/// handle has for every row.
fn shown(
    column: Column,
    offset: Pixels,
    cx: &mut TestAppContext,
) -> (Vec<String>, Vec<String>, usize, VisualTestContext) {
    let (count, scroll, built) = (column.count, column.scroll.clone(), column.built.clone());
    let window = cx.add_window(|_, _| column);
    let mut cx = VisualTestContext::from_window(*window, cx);
    cx.simulate_resize(size(px(400.), px(300.)));
    cx.run_until_parked();
    scroll.set_offset(point(px(0.), offset));
    built.set(0);
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let built = built.get();
    let view = scroll.bounds();
    let rows = (0..count)
        .filter_map(|index| {
            let bounds = cx.debug_bounds(Box::leak(format!("row-{index}").into_boxed_str()))?;
            (bounds.intersects(&view)).then(|| format!("{index}: {bounds:?}"))
        })
        .collect();
    let places = (0..count)
        .map(|index| format!("{:?}", scroll.bounds_for_item(index)))
        .collect();
    (rows, places, built, cx)
}

#[gpui::test]
fn a_column_of_lazy_rows_shows_what_ordinary_rows_show(cx: &mut TestAppContext) {
    init(cx);
    for (count, tall, offset) in [
        (1, 0, 0.),
        (4, 2, 0.),
        (60, 1, 0.),
        (60, 1, -13.),
        (60, 20, -540.),
        (60, 33, -731.5),
        (60, 59, -100_000.),
        (200, 9, -2_000.),
    ] {
        let case = format!("{count} rows, row {tall} taller, scrolled to {offset}");
        let (plain, places, _, _) = shown(Column::new(false, count, tall), px(offset), cx);
        let (lazy, lazy_places, _, _) = shown(Column::new(true, count, tall), px(offset), cx);
        assert_eq!(lazy, plain, "{case}: the rows in view");
        assert_eq!(lazy_places, places, "{case}: every row's place");
    }
}

#[gpui::test]
fn a_frame_builds_only_the_rows_in_view(cx: &mut TestAppContext) {
    init(cx);
    for count in [500, 2_000] {
        let (rows, _, built, _) = shown(Column::new(true, count, 3), px(-4_000.), cx);
        assert!(rows.len() > 4, "the rows in view are drawn: {rows:?}");
        assert!(
            built <= rows.len() + 1,
            "{count} rows: {built} built for {} in view",
            rows.len()
        );
    }
}

#[gpui::test]
fn a_click_reaches_the_row_under_it(cx: &mut TestAppContext) {
    init(cx);
    let column = Column::new(true, 100, 3);
    let clicked = column.clicked.clone();
    let (_, _, _, mut cx) = shown(column, px(-1_000.), cx);
    let at: Point<Pixels> = point(px(100.), px(100.));
    let under = (0..100).find(|index| {
        let row = Box::leak(format!("row-{index}").into_boxed_str());
        cx.debug_bounds(row).is_some_and(|row| row.contains(&at))
    });
    assert!(under.is_some(), "a row is under the pointer");
    cx.simulate_click(at, Modifiers::none());
    assert_eq!(clicked.get(), under);
}
