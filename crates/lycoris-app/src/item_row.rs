//! [`ItemRow`]: the two-line, 56 px row of the pull request and issue lists,
//! so sibling lists measure and align identically:
//!
//! ```text
//! [•] (icon) Title of the item  [label] [label]          +46 −15   (A)(B)(C)
//!            #418 by grace   updated 2h   2/2   3         topic → main
//! ```
//!
//! - an optional unread column: a 6 px dot centred on the title line, reserved on
//!   every row of a list that can have one, so icons stay in one column;
//! - the 16 px state icon on the title line; the meta line starts under the title, not under
//!   the icon, so both lines share a left edge;
//! - an optional right column of two right-aligned lines matching the title and meta lines
//!   (numbers in it share a right edge);
//! - the people slot ([`metrics::ITEM_ROW_PEOPLE_WIDTH`]), avatars centred on the row's
//!   middle line, kept empty rather than dropped so every row's columns line up; a hover
//!   names the people and what they are to the item ("Reviewers: alice, bob").
//!
//! The fill follows `RowSelection`: hover at rest, the surface's selection while the list
//! has focus, `sel.panel` otherwise.

use gpui::{
    AnyElement, App, ClickEvent, Div, ElementId, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, RenderOnce, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _,
};
use lycoris_theme::{ActiveTheme as _, Colors, metrics};
use lycoris_ui::github::{AvatarStack, ItemState, Person, StateIcon};
use lycoris_ui::{RowSelection, Surface, Tooltip};

type ClickHandler = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;

/// One band of a pull request or issue list (its header, toolbar, rows): as wide as the
/// screen up to [`metrics::CONVERSATION_PAGE_MAX_WIDTH`], centred beyond that. On a very wide
/// window a row's right column then stays near the title it belongs to,
/// and the list lines up with the pages it opens.
pub(crate) fn list_band() -> Div {
    div()
        .w_full()
        .max_w(metrics::CONVERSATION_PAGE_MAX_WIDTH)
        .mx_auto()
}

/// The quiet text colour of a row's meta line and right column on its fill: tertiary
/// at rest, secondary on a selection fill where tertiary falls below 4.5:1.
pub(crate) fn meta_color(selection: RowSelection, surface: Surface, colors: &Colors) -> Hsla {
    match selection {
        RowSelection::None => {
            colors.meta_text_on(&[surface.background(colors), surface.hover(colors)])
        }
        RowSelection::Focused | RowSelection::Unfocused => colors.text_secondary,
    }
}

/// The fill behind a row, if any.
pub(crate) fn row_fill(selection: RowSelection, surface: Surface, colors: &Colors) -> Option<Hsla> {
    match selection {
        RowSelection::None => None,
        RowSelection::Focused => Some(surface.selection(colors)),
        RowSelection::Unfocused => Some(colors.sel_panel),
    }
}

/// One two-line list row. The caller builds the title and meta lines; the row lays them out.
#[derive(IntoElement)]
pub(crate) struct ItemRow {
    id: ElementId,
    state: ItemState,
    title: AnyElement,
    meta: AnyElement,
    unread: Option<(bool, Option<String>)>,
    side: Option<(AnyElement, AnyElement)>,
    people: Vec<Person>,
    /// What the people are to the item ("Reviewers"), for the slot's tooltip.
    role: &'static str,
    selection: RowSelection,
    surface: Surface,
    on_click: Option<ClickHandler>,
}

impl ItemRow {
    /// A row with the `state` icon, the `title` line and the `meta` line.
    pub(crate) fn new(
        id: impl Into<ElementId>,
        state: ItemState,
        title: impl IntoElement,
        meta: impl IntoElement,
    ) -> Self {
        Self {
            id: id.into(),
            state,
            title: title.into_any_element(),
            meta: meta.into_any_element(),
            unread: None,
            side: None,
            people: Vec::new(),
            role: "",
            selection: RowSelection::None,
            surface: Surface::Panel,
            on_click: None,
        }
    }

    /// Reserves the unread column and fills its dot when `unread`; the dot carries
    /// `selector` as its debug selector.
    #[must_use]
    pub(crate) fn unread(mut self, unread: bool, selector: Option<String>) -> Self {
        self.unread = Some((unread, selector));
        self
    }

    /// The right column: `top` beside the title line, `bottom` beside the meta line.
    #[must_use]
    pub(crate) fn side(mut self, top: impl IntoElement, bottom: impl IntoElement) -> Self {
        self.side = Some((top.into_any_element(), bottom.into_any_element()));
        self
    }

    /// The avatars in the people slot; `role` names what they are to the item ("Reviewers"),
    /// in the tooltip with their logins.
    #[must_use]
    pub(crate) fn people(mut self, role: &'static str, people: Vec<Person>) -> Self {
        self.people = people;
        self.role = role;
        self
    }

    /// Sets the selection state.
    #[must_use]
    pub(crate) fn selection(mut self, selection: RowSelection) -> Self {
        self.selection = selection;
        self
    }

    /// Sets the surface the row sits on, which decides its fills.
    #[must_use]
    pub(crate) fn surface(mut self, surface: Surface) -> Self {
        self.surface = surface;
        self
    }

    /// Runs `handler` when the row is clicked.
    #[must_use]
    pub(crate) fn on_click(mut self, handler: Option<ClickHandler>) -> Self {
        self.on_click = handler;
        self
    }
}

impl RenderOnce for ItemRow {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let title_height = theme.typography.md().line_height;
        let fill = row_fill(self.selection, self.surface, &colors);
        let hover = self.surface.hover(&colors);
        let ring = fill.unwrap_or_else(|| self.surface.background(&colors));

        // The meta line starts where the title does: after the unread column and the icon.
        let dot_column = metrics::STATUS_DOT + metrics::ROW_ICON_GAP;
        let indent = metrics::ICON_MD
            + metrics::ROW_ICON_GAP
            + if self.unread.is_some() {
                dot_column
            } else {
                gpui::Pixels::ZERO
            };
        let dot = self.unread.map(|(unread, selector)| {
            div()
                .flex_none()
                .size(metrics::STATUS_DOT)
                .rounded_full()
                .when(unread, |dot| {
                    dot.bg(colors.accent_solid)
                        .when_some(selector, |dot, selector| {
                            dot.debug_selector(move || selector)
                        })
                })
        });
        let title_line = div()
            .flex()
            .items_center()
            .gap(metrics::ROW_ICON_GAP)
            .h(title_height)
            .min_w_0()
            .children(dot)
            .child(div().flex().flex_none().child(StateIcon::new(self.state)))
            .child(div().flex().flex_1().min_w_0().child(self.title));
        let side = self.side.map(|(top, bottom)| {
            div()
                .flex()
                .flex_col()
                .flex_none()
                .items_end()
                .gap_1()
                .w(metrics::PULL_ROW_SIDE_WIDTH)
                .child(div().flex().items_center().h(title_height).child(top))
                .child(div().flex().max_w_full().child(bottom))
        });
        let people_id = self.id.clone();
        let names = (!self.people.is_empty()).then(|| {
            let logins: Vec<&str> = self
                .people
                .iter()
                .map(|person| person.login.as_ref())
                .collect();
            format!("{}: {}", self.role, logins.join(", "))
        });
        let people = div()
            .id("people")
            .debug_selector(move || format!("{people_id}-people"))
            .flex()
            .flex_none()
            .items_center()
            .justify_end()
            .w(metrics::ITEM_ROW_PEOPLE_WIDTH)
            .when_some(names, |slot, names| {
                slot.tooltip(Tooltip::builder(names, None))
                    .child(AvatarStack::new(self.people).max(3).ring(ring))
            });

        div()
            .id(self.id)
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics::ROW_ICON_GAP)
            .w_full()
            .h(cx.theme().two_line_row_height())
            .px(cx.theme().row_padding())
            .rounded(metrics::RADIUS_MD)
            .overflow_hidden()
            .when_some(fill, gpui::Styled::bg)
            .when(fill.is_none(), |row| {
                row.hover(move |style| style.bg(hover))
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .child(title_line)
                    .child(div().flex().min_w_0().pl(indent).child(self.meta)),
            )
            .children(side)
            .child(people)
            .when_some(self.on_click, |row, handler| row.on_click(handler))
    }
}
