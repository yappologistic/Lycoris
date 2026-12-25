//! [`FilterMenuButton`]: a filter as one compact button ("Branch", "Branch: main") whose
//! popover holds a text field and, optionally, a list of choices the text narrows. It folds a
//! row of filter fields and selects into one row of buttons (the Actions runs list, the review
//! threads' "by reviewer").
//!
//! - **Free text** ([`FilterMenuButton::free_text`]): Enter applies what was typed (a branch
//!   name, a login); an empty field clears the filter. Every edit is also reported as
//!   [`FilterMenuEvent::Typed`], so an owner can apply the text once typing pauses, before
//!   Enter.
//! - **Choices** ([`FilterMenuButton::choices`]): the field narrows the list as one types, ↑/↓
//!   move the highlight, Enter or a click picks one. The first row, "Any …", clears the filter.
//!   With free text too, a highlighted choice wins over the typed text.
//! - **Keys.** The popover owns Enter and Esc, as every picker does: it handles the field's
//!   `Confirm` and `Cancel` actions on a wrapper and stops them, so a dialog or screen binding
//!   for the same key never also runs. Esc closes without changing the filter. Closing returns
//!   focus to where it was before the popover opened.
//! - **Opening from a key.** [`FilterMenuButton::open`] opens it with the field focused (a
//!   screen's `/` or Ctrl+F).
//!
//! The button is filled like a field and never outlined: `bg.field` at rest, its
//! hover fill on hover, the pressed fill while open. A set filter shows its value in place
//! of the label, in `text.primary` (rows of filters are narrow: "main" reads at a glance
//! where "Branch: main" would not fit), and its tooltip names both ("Branch: main"). In a
//! row too narrow for every button, only the buttons showing a value shrink, their values
//! ending in an ellipsis; labels and chevrons stay whole.

use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton, ParentElement as _, Render,
    ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Window,
    div, prelude::FluentBuilder as _,
};
use lycoris_assets::IconName;
use lycoris_theme::{ActiveTheme as _, metrics};

use crate::{
    Icon, PopoverAnchor, PopoverSurface, StyledExt as _, TextInput, TextInputEvent, Tooltip,
    text_actions,
};

/// What a filter is set to.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum FilterValue {
    /// Nothing: the filter does not narrow anything.
    #[default]
    Any,
    /// Typed text (free-text filters only).
    Text(SharedString),
    /// The choice at this index of [`FilterMenuButton::choices`].
    Choice(usize),
}

/// What a [`FilterMenuButton`] tells its owner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FilterMenuEvent {
    /// The user set the filter to this value (only sent when it changed).
    Changed(FilterValue),
    /// The user edited the open popover's field of a free-text filter; the text as it is
    /// now. The value changes only on Enter, or when the owner calls
    /// [`FilterMenuButton::set_value`].
    Typed(SharedString),
}

/// A filter as a menu button. See the module docs.
pub struct FilterMenuButton {
    id: SharedString,
    label: SharedString,
    any_label: SharedString,
    choices: Vec<SharedString>,
    free_text: bool,
    value: FilterValue,
    open: bool,
    field: Entity<TextInput>,
    /// The highlighted row among the shown rows (row 0 is "Any …").
    highlighted: Option<usize>,
    /// Keeps the highlighted row in view.
    scroll: ScrollHandle,
    /// What had focus before the popover opened.
    restore_focus: Option<FocusHandle>,
    focus: FocusHandle,
    _field_events: Subscription,
}

impl EventEmitter<FilterMenuEvent> for FilterMenuButton {}

impl std::fmt::Debug for FilterMenuButton {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FilterMenuButton")
            .field("id", &self.id)
            .field("value", &self.value)
            .field("open", &self.open)
            .finish_non_exhaustive()
    }
}

impl FilterMenuButton {
    /// A filter labelled `label` (the button's word and the field's placeholder), with no
    /// choices and no free text yet. Tests find the button by `id` and the field by
    /// `<id>-field`.
    pub fn new(
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let label = label.into();
        let field = cx.new(|cx| {
            TextInput::new(window, cx)
                .placeholder(format!("Filter {}", label.to_lowercase()))
                .search()
        });
        let field_events = cx.subscribe(&field, |this, _, event: &TextInputEvent, cx| {
            if matches!(event, TextInputEvent::Changed) {
                this.set_highlight(this.default_highlight(cx));
                if this.free_text && this.open {
                    let text = this.field.read(cx).text().to_owned();
                    cx.emit(FilterMenuEvent::Typed(text.into()));
                }
                cx.notify();
            }
        });
        Self {
            id: id.into(),
            any_label: format!("Any {}", label.to_lowercase()).into(),
            label,
            choices: Vec::new(),
            free_text: false,
            value: FilterValue::Any,
            open: false,
            field,
            highlighted: None,
            scroll: ScrollHandle::new(),
            restore_focus: None,
            focus: cx.focus_handle(),
            _field_events: field_events,
        }
    }

    /// Lets typed text be the value; Enter applies it.
    #[must_use]
    pub fn free_text(mut self) -> Self {
        self.free_text = true;
        self
    }

    /// The words of the first row, which clears the filter ("All workflows").
    #[must_use]
    pub fn any_label(mut self, label: impl Into<SharedString>) -> Self {
        self.any_label = label.into();
        self
    }

    /// Replaces the choices (a later read of the workflows, the reviewers). A chosen value
    /// past the new end is cleared without an event: the owner replaced the list.
    pub fn set_choices(&mut self, choices: Vec<SharedString>, cx: &mut Context<'_, Self>) {
        if self.choices == choices {
            return;
        }
        // The highlighted row, by what it says: the choices around it may be others now.
        let row = self
            .highlighted
            .and_then(|row| self.shown(cx).get(row).copied());
        let kept = row.map(|row| row.and_then(|index| self.choices.get(index).cloned()));
        self.choices = choices;
        if matches!(self.value, FilterValue::Choice(index) if index >= self.choices.len()) {
            self.value = FilterValue::Any;
        }
        let highlight = match kept {
            // One that is gone leaves nothing highlighted, so Enter takes no other one.
            Some(kept) => self.shown(cx).iter().position(|row| {
                let text = row.and_then(|index| self.choices.get(index));
                text == kept.as_ref()
            }),
            None => self.default_highlight(cx),
        };
        if highlight != self.highlighted {
            self.set_highlight(highlight);
        }
        cx.notify();
    }

    /// The choices, in order.
    pub fn choices(&self) -> &[SharedString] {
        &self.choices
    }

    /// The current value.
    pub fn value(&self) -> &FilterValue {
        &self.value
    }

    /// Sets the value without an event (the owner restoring its state).
    pub fn set_value(&mut self, value: FilterValue, cx: &mut Context<'_, Self>) {
        self.value = value;
        cx.notify();
    }

    /// Whether the popover is open.
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Opens the popover with the field focused and holding the current text.
    pub fn open(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.open {
            return;
        }
        self.restore_focus = window.focused(cx);
        let text = match &self.value {
            FilterValue::Text(text) => text.to_string(),
            FilterValue::Any | FilterValue::Choice(_) => String::new(),
        };
        self.field.update(cx, |field, cx| {
            field.set_text(&text, cx);
            field.select_all(cx);
        });
        self.open = true;
        self.set_highlight(self.default_highlight(cx));
        self.field.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    /// Closes the popover, leaving the value as it is.
    pub fn close(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if !self.open {
            return;
        }
        self.open = false;
        if let Some(focus) = self.restore_focus.take() {
            window.focus(&focus, cx);
        }
        cx.notify();
    }

    /// The value's words on the button ("main", "CI"), or `None` while nothing is set.
    pub fn value_text(&self) -> Option<SharedString> {
        match &self.value {
            FilterValue::Any => None,
            FilterValue::Text(text) => Some(text.clone()),
            FilterValue::Choice(index) => self.choices.get(*index).cloned(),
        }
    }

    /// The rows shown under the field: "Any …" first, then the choices the text matches
    /// (case-insensitive substring), as indices into the choices.
    fn shown(&self, cx: &App) -> Vec<Option<usize>> {
        let query = self.field.read(cx).text().trim().to_lowercase();
        std::iter::once(None)
            .chain(
                self.choices
                    .iter()
                    .enumerate()
                    .filter(|(_, choice)| {
                        query.is_empty() || choice.to_lowercase().contains(&query)
                    })
                    .map(|(index, _)| Some(index)),
            )
            .collect()
    }

    /// Highlights `row` and scrolls the list to it.
    fn set_highlight(&mut self, row: Option<usize>) {
        self.highlighted = row;
        if let Some(row) = row {
            self.scroll.scroll_to_item(row);
        }
    }

    /// Where the highlight starts: on the current choice when the field is empty; on the
    /// first match once something is typed (choices only; with free text nothing is
    /// highlighted, so Enter applies the text).
    fn default_highlight(&self, cx: &App) -> Option<usize> {
        if self.choices.is_empty() {
            return None;
        }
        let shown = self.shown(cx);
        let typed = !self.field.read(cx).text().trim().is_empty();
        if typed {
            return (!self.free_text && shown.len() > 1).then_some(1);
        }
        match self.value {
            FilterValue::Choice(index) => shown.iter().position(|row| *row == Some(index)),
            FilterValue::Any | FilterValue::Text(_) if self.free_text => None,
            FilterValue::Any | FilterValue::Text(_) => Some(0),
        }
    }

    /// Sets the value, closes, and tells the owner when it changed.
    fn choose(&mut self, value: FilterValue, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.close(window, cx);
        if self.value != value {
            self.value = value.clone();
            cx.emit(FilterMenuEvent::Changed(value));
        }
        cx.notify();
    }

    /// Enter in the field: picks the highlighted row, or applies the typed text. Handling the
    /// action here ends its dispatch (GPUI stops an action at its first handler unless it
    /// propagates), so no host binding for Enter also runs.
    fn on_confirm(
        &mut self,
        _: &text_actions::Confirm,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let shown = self.shown(cx);
        if let Some(row) = self.highlighted.and_then(|index| shown.get(index).copied()) {
            let value = row.map_or(FilterValue::Any, FilterValue::Choice);
            self.choose(value, window, cx);
            return;
        }
        if self.free_text {
            let text = self.field.read(cx).text().trim().to_owned();
            let value = if text.is_empty() {
                FilterValue::Any
            } else {
                FilterValue::Text(text.into())
            };
            self.choose(value, window, cx);
        }
    }

    /// Esc in the field: closes without a change, and like Enter goes no further.
    fn on_cancel(
        &mut self,
        _: &text_actions::Cancel,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.close(window, cx);
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<'_, Self>) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        let count = self.shown(cx).len();
        let next = match (event.keystroke.key.as_str(), self.highlighted) {
            ("down", None) | ("up", None | Some(0)) => 0,
            ("down", Some(index)) => (index + 1).min(count.saturating_sub(1)),
            ("up", Some(index)) => index - 1,
            _ => return,
        };
        cx.stop_propagation();
        self.set_highlight(Some(next));
        cx.notify();
    }

    fn render_popover(&self, cx: &mut Context<'_, Self>) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let colors = theme.colors;
        let type_md = theme.typography.md();
        let current = match self.value {
            FilterValue::Choice(index) => Some(Some(index)),
            FilterValue::Any => Some(None),
            FilterValue::Text(_) => None,
        };
        let rows = (!self.choices.is_empty()).then(|| {
            self.shown(cx)
                .into_iter()
                .enumerate()
                .map(|(position, row)| {
                    let label = match row {
                        Some(index) => self.choices.get(index).cloned().unwrap_or_default(),
                        None => self.any_label.clone(),
                    };
                    let selector = format!("{}-choice-{position}", self.id);
                    div()
                        .id(position)
                        .debug_selector(move || selector)
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap_2()
                        .h(cx.theme().list_row_height())
                        .px_2()
                        .rounded(metrics::RADIUS_SM)
                        .type_style(type_md)
                        .text_color(colors.text_primary)
                        .when(self.highlighted == Some(position), |row| {
                            row.bg(colors.accent_subtle_raised)
                        })
                        .on_mouse_move(cx.listener(move |this, _, _, cx| {
                            if this.highlighted != Some(position) {
                                this.highlighted = Some(position);
                                cx.notify();
                            }
                        }))
                        .on_mouse_up(
                            MouseButton::Left,
                            cx.listener(move |this, _, window, cx| {
                                let value = row.map_or(FilterValue::Any, FilterValue::Choice);
                                this.choose(value, window, cx);
                            }),
                        )
                        .child(div().flex_none().size(metrics::ICON_MD).when(
                            current == Some(row),
                            |column| {
                                column.child(Icon::new(IconName::Check).color(colors.icon_strong))
                            },
                        ))
                        .child(div().flex_1().min_w_0().truncate().child(label))
                })
                .collect::<Vec<_>>()
        });
        let field_selector = format!("{}-field", self.id);
        div()
            .key_context("FilterMenu")
            .on_action(cx.listener(Self::on_confirm))
            .on_action(cx.listener(Self::on_cancel))
            .on_key_down(cx.listener(Self::on_key_down))
            .on_mouse_down_out(cx.listener(|this, _, window, cx| this.close(window, cx)))
            .child(
                PopoverSurface::new()
                    .w(metrics::FILTER_MENU_WIDTH)
                    .gap_1()
                    .child(
                        div()
                            .debug_selector(move || field_selector)
                            .child(self.field.clone()),
                    )
                    .when_some(rows, |surface, rows| {
                        surface.child(
                            div()
                                .id("filter-menu-choices")
                                .debug_selector(|| "filter-menu-choices".into())
                                .flex()
                                .flex_col()
                                .max_h(metrics::FILTER_MENU_LIST_HEIGHT)
                                .overflow_y_scroll()
                                .track_scroll(&self.scroll)
                                .children(rows),
                        )
                    }),
            )
    }
}

impl Focusable for FilterMenuButton {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for FilterMenuButton {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let popover = self.open.then(|| self.render_popover(cx));
        let theme = cx.theme();
        let colors = theme.colors;
        let fill = if self.open {
            colors.pressed
        } else {
            colors.bg_field
        };
        let hover = colors.field_hover;
        let value = self.value_text();
        let tooltip = value
            .as_ref()
            .map(|value| SharedString::from(format!("{}: {value}", self.label)));
        let id = self.id.clone();
        // In a full row only a button showing a value gives up width: the value ends in an
        // ellipsis; labels and chevrons stay whole.
        let shrink = if value.is_some() { 1. } else { 0. };
        let trigger = div()
            .id(id.clone())
            .debug_selector(move || id.to_string())
            .track_focus(&self.focus)
            .flex()
            .flex_shrink(shrink)
            .overflow_hidden()
            .items_center()
            .gap_1()
            .max_w(metrics::FILTER_MENU_WIDTH)
            .h(metrics::CONTROL_HEIGHT)
            .pl_2()
            .pr_1p5()
            .rounded(metrics::RADIUS_MD)
            .bg(fill)
            .when(!self.open, |trigger| {
                trigger.hover(move |style| style.bg(hover))
            })
            .cursor_pointer()
            .type_style(theme.typography.md())
            .text_color(colors.text_secondary)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    cx.stop_propagation();
                    if this.open {
                        this.close(window, cx);
                    } else {
                        this.open(window, cx);
                    }
                }),
            )
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if matches!(event.keystroke.key.as_str(), "enter" | "space" | "down")
                    && !event.keystroke.modifiers.modified()
                    && !this.open
                {
                    cx.stop_propagation();
                    this.open(window, cx);
                }
            }))
            .map(|trigger| match value {
                Some(value) => trigger.child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(colors.text_primary)
                        .child(value),
                ),
                None => trigger.child(div().flex_none().child(self.label.clone())),
            })
            .when_some(tooltip, |trigger, tooltip| {
                trigger.tooltip(Tooltip::builder(tooltip, None))
            })
            .child(
                div().flex_none().child(
                    // The compact chevron of a filter chip: five fit a narrow list's row.
                    Icon::new(IconName::ChevronDown)
                        .size(metrics::ICON_XS)
                        .color(colors.icon_default),
                ),
            );
        PopoverAnchor::new(trigger).popover(popover)
    }
}
