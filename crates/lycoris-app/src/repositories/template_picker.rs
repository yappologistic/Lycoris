//! A select that filters as you type: the create dialog's `.gitignore` template and
//! license pickers, whose lists run to over a hundred entries.
//!
//! It looks like a select: a field-shaped trigger with the choice and
//! `chevrons-up-down`. Pressing it opens a popover with a search field above the options;
//! typing keeps the options whose name matches (fuzzy, in list order), ↑/↓ move the
//! highlight, Enter or a click chooses, Escape or a press outside closes. The first option is
//! always the "nothing" choice ("None").

use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, Focusable as _,
    InteractiveElement as _, IntoElement, MouseButton, ParentElement as _, Render, ScrollHandle,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Window, div,
    prelude::FluentBuilder as _,
};
use lycoris_assets::IconName;
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::{
    Icon, PopoverAnchor, PopoverPadding, PopoverSurface, StyledExt as _, Surface, TextInput,
    TextInputEvent, menu_actions,
};

use crate::fuzzy::Pattern;

/// What the picker tells its owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TemplatePickerEvent {
    /// The option at this index of the full list was chosen.
    Chose(usize),
}

/// The picker.
pub struct TemplatePicker {
    id: &'static str,
    options: Vec<SharedString>,
    selected: usize,
    disabled: bool,
    open: bool,
    /// The highlighted row among the shown options.
    highlighted: usize,
    /// Keeps the highlighted row in view.
    scroll: ScrollHandle,
    query: Entity<TextInput>,
    _query_events: Subscription,
}

impl EventEmitter<TemplatePickerEvent> for TemplatePicker {}

impl std::fmt::Debug for TemplatePicker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TemplatePicker")
            .field("id", &self.id)
            .field("selected", &self.selected)
            .field("open", &self.open)
            .finish_non_exhaustive()
    }
}

impl TemplatePicker {
    /// A closed picker with only `none` to choose, drawn with element id `id`.
    pub fn new(
        id: &'static str,
        none: &'static str,
        placeholder: &'static str,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let query = cx.new(|cx| {
            TextInput::new(window, cx)
                .surface(Surface::Raised)
                .placeholder(placeholder)
                .search()
                .borderless()
        });
        // Enter and Escape pass through the field to the list's `Menu` actions, which stop
        // there: the dialog around the picker must not confirm or close.
        let query_events = cx.subscribe(&query, |this, _, event, cx| {
            if *event == TextInputEvent::Changed {
                this.highlighted = 0;
                this.scroll.scroll_to_item(0);
                cx.notify();
            }
        });
        TemplatePicker {
            id,
            options: vec![none.into()],
            selected: 0,
            disabled: false,
            open: false,
            highlighted: 0,
            scroll: ScrollHandle::new(),
            query,
            _query_events: query_events,
        }
    }

    /// Replaces the options after the "nothing" choice; the choice goes back to it.
    pub fn set_options(&mut self, options: Vec<SharedString>, cx: &mut Context<'_, Self>) {
        self.options.truncate(1);
        self.options.extend(options);
        self.selected = 0;
        cx.notify();
    }

    /// Greys the trigger out and keeps the picker closed.
    pub fn set_disabled(&mut self, disabled: bool, cx: &mut Context<'_, Self>) {
        self.disabled = disabled;
        if disabled {
            self.open = false;
        }
        cx.notify();
    }

    /// Shows the option at `index` of the full list as chosen.
    pub fn set_selected(&mut self, index: usize, cx: &mut Context<'_, Self>) {
        if index < self.options.len() {
            self.selected = index;
            cx.notify();
        }
    }

    /// Whether the list is open.
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// The search field.
    pub fn query_input(&self) -> &Entity<TextInput> {
        &self.query
    }

    /// The options the search keeps, as (index in the full list, name), in list order.
    pub fn shown(&self, cx: &App) -> Vec<(usize, SharedString)> {
        let pattern = Pattern::new(self.query.read(cx).text().trim());
        self.options
            .iter()
            .enumerate()
            .filter(|(_, name)| pattern.is_empty() || pattern.score(name).is_some())
            .map(|(index, name)| (index, name.clone()))
            .collect()
    }

    /// Opens the list with an empty search, the current choice highlighted and focus in the
    /// search field.
    pub fn open(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.open || self.disabled {
            return;
        }
        self.open = true;
        self.query.update(cx, |query, cx| query.set_text("", cx));
        self.highlighted = self.selected;
        self.scroll.scroll_to_item(self.highlighted);
        self.query.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    /// Closes the list.
    pub fn close(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) {
        if self.open {
            self.open = false;
            cx.notify();
        }
    }

    fn choose(&mut self, index: usize, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.selected = index;
        self.close(window, cx);
        cx.emit(TemplatePickerEvent::Chose(index));
    }

    fn choose_highlighted(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if let Some((index, _)) = self.shown(cx).get(self.highlighted) {
            self.choose(*index, window, cx);
        }
    }

    fn move_highlight(&mut self, step: isize, cx: &mut Context<'_, Self>) {
        let count = self.shown(cx).len();
        if let Some(next) = self
            .highlighted
            .checked_add_signed(step)
            .filter(|next| *next < count)
        {
            self.highlighted = next;
            self.scroll.scroll_to_item(next);
            cx.notify();
        }
    }

    fn render_rows(&self, cx: &mut Context<'_, Self>) -> Vec<AnyElement> {
        let shown = self.shown(cx);
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let id = self.id;
        shown
            .into_iter()
            .enumerate()
            .map(|(row, (index, name))| {
                div()
                    .id((id, row))
                    .debug_selector({
                        let name = name.clone();
                        move || format!("{id}-option-{name}")
                    })
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_2()
                    .w_full()
                    .h(cx.theme().list_row_height())
                    .px_2()
                    .rounded(metrics::RADIUS_MD)
                    .cursor_pointer()
                    .when(row == self.highlighted, |line| {
                        line.bg(colors.accent_subtle_raised)
                    })
                    .hover(move |style| style.bg(colors.hover_raised))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.choose(index, window, cx);
                    }))
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .w(metrics::ICON_MD)
                            .when(index == self.selected, |slot| {
                                slot.child(Icon::new(IconName::Check).size(metrics::ICON_MD))
                            }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .type_style(typography.md())
                            .text_color(colors.text_primary)
                            .child(name),
                    )
                    .into_any_element()
            })
            .collect()
    }
}

impl Render for TemplatePicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let id = self.id;
        let label = self.options.get(self.selected).cloned().unwrap_or_default();
        let trigger = div()
            .id(id)
            .debug_selector(move || id.into())
            .flex()
            .items_center()
            .gap_2()
            .w_full()
            .h(metrics::CONTROL_HEIGHT)
            .px_2()
            .rounded(metrics::RADIUS_MD)
            .bg(if self.open {
                colors.pressed
            } else {
                // In the create dialog: the raised surface's filled control.
                colors.bg_field_raised
            })
            .when(!self.disabled && !self.open, |trigger| {
                trigger
                    .cursor_pointer()
                    .hover(move |style| style.bg(colors.field_hover_raised))
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    if this.open {
                        this.close(window, cx);
                    } else {
                        this.open(window, cx);
                    }
                }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .type_style(typography.md())
                    .text_color(if self.disabled {
                        colors.text_disabled
                    } else {
                        colors.text_primary
                    })
                    .child(label),
            )
            .child(Icon::new(IconName::ChevronsUpDown).size(metrics::ICON_SM));
        let popover = self.open.then(|| {
            let rows = self.render_rows(cx);
            let empty = rows.is_empty().then(|| {
                div()
                    .p_2()
                    .type_style(typography.sm())
                    .text_color(colors.text_tertiary)
                    .child("No match")
            });
            PopoverSurface::new()
                .padding(PopoverPadding::List)
                .w(metrics::MENU_MAX_WIDTH)
                .child(
                    div()
                        .id(SharedString::from(format!("{id}-list")))
                        .debug_selector(move || format!("{id}-list"))
                        .key_context("Menu")
                        .on_action(cx.listener(|this, _: &menu_actions::SelectNext, _, cx| {
                            this.move_highlight(1, cx);
                        }))
                        .on_action(
                            cx.listener(|this, _: &menu_actions::SelectPrevious, _, cx| {
                                this.move_highlight(-1, cx);
                            }),
                        )
                        .on_action(cx.listener(|this, _: &menu_actions::Confirm, window, cx| {
                            this.choose_highlighted(window, cx);
                        }))
                        .on_action(cx.listener(|this, _: &menu_actions::Cancel, window, cx| {
                            this.close(window, cx);
                        }))
                        .on_mouse_down_out(cx.listener(|_, _, window, cx| {
                            // Deferred, so a press on the trigger toggles it closed first
                            // instead of closing here and opening again there.
                            cx.defer_in(window, Self::close);
                        }))
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .px_2()
                                .h(metrics::CONTROL_HEIGHT)
                                .flex()
                                .items_center()
                                .border_b(metrics::HAIRLINE)
                                .border_color(colors.border_subtle)
                                .child(self.query.clone()),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("{id}-options")))
                                .mt_1()
                                .max_h(metrics::TEMPLATE_LIST_HEIGHT)
                                .overflow_y_scroll()
                                .track_scroll(&self.scroll)
                                .flex()
                                .flex_col()
                                .children(rows)
                                .children(empty),
                        ),
                )
        });
        PopoverAnchor::new(trigger)
            .match_trigger_width()
            .popover(popover)
    }
}
