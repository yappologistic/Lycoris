//! Choice controls: checkbox, radio, toggle and segmented control.
//!
//! The label is part of the hit target, Space (or Enter) activates a focused control, and
//! changes apply at once: there are no Apply buttons. Each control reports the value it
//! wants to have; the owner stores it and renders the control again.

use std::{fmt, rc::Rc};

use gpui::{
    Animation, AnimationExt as _, App, ClickEvent, ElementId, Hsla, InteractiveElement as _,
    IntoElement, KeyDownEvent, ParentElement as _, Pixels, RenderOnce, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _, svg,
};
use lycoris_assets::IconName;
use lycoris_theme::{ActiveTheme as _, Colors, metrics, motion, selected_segment_shadow};

use crate::{
    Interaction, StyledExt as _, Surface, Tooltip, TooltipExt as _,
    interaction::{component_focus, focus_ring, is_focus_visible},
};

type ChangeHandler<T> = Rc<dyn Fn(T, &mut Window, &mut App) + 'static>;
type Action = Rc<dyn Fn(&mut Window, &mut App) + 'static>;

/// The state of a [`Checkbox`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CheckState {
    /// Off.
    #[default]
    Unchecked,
    /// On.
    Checked,
    /// Some of what it stands for is on (a partially staged file).
    Mixed,
}

impl CheckState {
    /// The state a click moves to: mixed and unchecked become checked, checked becomes
    /// unchecked.
    #[must_use]
    pub fn toggled(self) -> Self {
        match self {
            Self::Checked => Self::Unchecked,
            Self::Unchecked | Self::Mixed => Self::Checked,
        }
    }
}

impl From<bool> for CheckState {
    fn from(checked: bool) -> Self {
        if checked {
            Self::Checked
        } else {
            Self::Unchecked
        }
    }
}

/// Wraps a control's box and optional label in one focusable, clickable row.
struct ControlRow {
    id: ElementId,
    label: Option<SharedString>,
    /// Draws the label in `type.sm` and `text.secondary`, for a control among small ghost
    /// buttons (the commit composer's "Amend last commit").
    small: bool,
    disabled: bool,
    interaction: Option<Interaction>,
    /// Why the control is the way it is, shown on hover (a disabled control included).
    tooltip: Option<Tooltip>,
    on_click: Option<Action>,
}

impl ControlRow {
    /// Lays out `control` (whose corner radius is `radius` and border `border` wide) followed
    /// by the label.
    fn render(
        self,
        control: gpui::Div,
        radius: Pixels,
        border: Pixels,
        window: &mut Window,
        cx: &mut App,
    ) -> impl IntoElement + use<> {
        let focus = component_focus(&self.id, window, cx);
        let theme = cx.theme();
        let colors = theme.colors;
        let ring = !self.disabled
            && (self.interaction == Some(Interaction::FocusVisible)
                || is_focus_visible(&focus, window));
        div()
            .id(self.id)
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            // The row is at least 24 px high so the target is easy to hit.
            .min_h(metrics::CONTROL_HEIGHT_SM)
            .type_style(if self.small {
                theme.typography.sm()
            } else {
                theme.typography.md()
            })
            .text_color(if self.disabled {
                colors.text_disabled
            } else if self.small {
                colors.text_secondary
            } else {
                colors.text_primary
            })
            .when(!self.disabled, |row| row.track_focus(&focus))
            .child(
                control
                    .relative()
                    .flex_none()
                    .when(ring, |control| control.child(focus_ring(radius, border, &colors))),
            )
            .children(self.label)
            .when_some(self.tooltip, |row, tooltip| {
                row.hint(tooltip, cx)
            })
            .when_some(
                self.on_click.filter(|_| !self.disabled),
                |row, handler| row.on_click(move |_: &ClickEvent, window, cx| handler(window, cx)),
            )
    }
}

/// A 14 px checkbox with an optional label to its right.
#[derive(IntoElement)]
pub struct Checkbox {
    id: ElementId,
    state: CheckState,
    label: Option<SharedString>,
    small: bool,
    disabled: bool,
    interaction: Option<Interaction>,
    tooltip: Option<Tooltip>,
    on_change: Option<ChangeHandler<CheckState>>,
}

impl Checkbox {
    /// A checkbox showing `state`.
    pub fn new(id: impl Into<ElementId>, state: impl Into<CheckState>) -> Self {
        Self {
            id: id.into(),
            state: state.into(),
            label: None,
            small: false,
            disabled: false,
            interaction: None,
            tooltip: None,
            on_change: None,
        }
    }

    /// Sets the label.
    #[must_use]
    pub fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// Shows `text` on hover, also while disabled: the place to say why a checkbox cannot
    /// be ticked right now.
    #[must_use]
    pub fn tooltip(mut self, text: impl Into<SharedString>) -> Self {
        self.tooltip = Some(Tooltip::new(text, None));
        self
    }

    /// Draws the label small and quiet (`type.sm`, `text.secondary`), to sit in a row of
    /// small ghost buttons such as the commit composer's options.
    #[must_use]
    pub fn small(mut self) -> Self {
        self.small = true;
        self
    }

    /// Disables the checkbox.
    #[must_use]
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Forces an interaction look (the gallery shows the focus ring this way).
    #[must_use]
    pub fn interaction(mut self, interaction: Option<Interaction>) -> Self {
        self.interaction = interaction;
        self
    }

    /// Runs `handler` with the state a click asks for (see [`CheckState::toggled`]).
    #[must_use]
    pub fn on_change(
        mut self,
        handler: impl Fn(CheckState, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_change = Some(Rc::new(handler));
        self
    }
}

impl fmt::Debug for Checkbox {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Checkbox")
            .field("id", &self.id)
            .field("state", &self.state)
            .field("label", &self.label)
            .field("disabled", &self.disabled)
            .finish_non_exhaustive()
    }
}

impl RenderOnce for Checkbox {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.theme().colors;
        let control = checkbox_box(self.state, self.disabled, &colors);
        let state = self.state;
        let on_change = self.on_change;
        ControlRow {
            id: self.id,
            label: self.label,
            small: self.small,
            disabled: self.disabled,
            interaction: self.interaction,
            tooltip: self.tooltip,
            on_click: on_change.map(|handler| {
                Rc::new(move |window: &mut Window, cx: &mut App| {
                    handler(state.toggled(), window, cx);
                }) as Action
            }),
        }
        .render(control, metrics::RADIUS_SM, metrics::HAIRLINE, window, cx)
    }
}

/// The 14 px box of a checkbox in `state`, without focus or a hit target: the diff view's
/// gutter draws it inside its own clickable cell.
pub(crate) fn checkbox_box(state: CheckState, disabled: bool, colors: &Colors) -> gpui::Div {
    let on = state != CheckState::Unchecked;
    let (fill, border, mark) = match (on, disabled) {
        (true, false) => (
            colors.accent_solid,
            colors.accent_solid,
            colors.control_knob,
        ),
        (true, true) => (colors.pressed, colors.pressed, colors.text_disabled),
        // Unchecked boxes keep their outline: it is the control's only edge, and it holds
        // 3:1 against the sheet (WCAG 1.4.11), where a fill that strong would shout.
        (false, false) => (
            gpui::transparent_black(),
            colors.control_border,
            colors.control_knob,
        ),
        (false, true) => (
            gpui::transparent_black(),
            colors.border_subtle,
            colors.text_disabled,
        ),
    };
    div()
        .flex()
        .items_center()
        .justify_center()
        .size(metrics::CHECKBOX_SIZE)
        .rounded(metrics::RADIUS_SM)
        .bg(fill)
        .border(metrics::HAIRLINE)
        .border_color(border)
        .map(|control| match state {
            CheckState::Unchecked => control,
            CheckState::Checked => control.child(
                svg()
                    .path(IconName::CheckGlyph.path())
                    .size(metrics::CHECK_GLYPH_SIZE)
                    .text_color(mark),
            ),
            CheckState::Mixed => control.child(
                div()
                    .w(metrics::MIXED_BAR_WIDTH)
                    .h(metrics::MIXED_BAR_HEIGHT)
                    .rounded(metrics::RADIUS_XS)
                    .bg(mark),
            ),
        })
}

/// A 14 px radio button with an optional label. Group several and select one at a time.
#[derive(IntoElement)]
pub struct Radio {
    id: ElementId,
    selected: bool,
    label: Option<SharedString>,
    disabled: bool,
    interaction: Option<Interaction>,
    on_select: Option<Action>,
}

impl Radio {
    /// A radio button, selected or not.
    pub fn new(id: impl Into<ElementId>, selected: bool) -> Self {
        Self {
            id: id.into(),
            selected,
            label: None,
            disabled: false,
            interaction: None,
            on_select: None,
        }
    }

    /// Sets the label.
    #[must_use]
    pub fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// Disables the radio button.
    #[must_use]
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Forces an interaction look.
    #[must_use]
    pub fn interaction(mut self, interaction: Option<Interaction>) -> Self {
        self.interaction = interaction;
        self
    }

    /// Runs `handler` when the radio button is chosen. Choosing a selected one does nothing.
    #[must_use]
    pub fn on_select(mut self, handler: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_select = Some(Rc::new(handler));
        self
    }
}

impl fmt::Debug for Radio {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Radio")
            .field("id", &self.id)
            .field("selected", &self.selected)
            .field("label", &self.label)
            .finish_non_exhaustive()
    }
}

impl RenderOnce for Radio {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.theme().colors;
        let (fill, border, width) = match (self.selected, self.disabled) {
            (true, false) => (
                colors.control_knob,
                colors.accent_solid,
                metrics::RADIO_ON_BORDER,
            ),
            (true, true) => (
                colors.text_disabled,
                colors.pressed,
                metrics::RADIO_ON_BORDER,
            ),
            (false, false) => (
                gpui::transparent_black(),
                colors.control_border,
                metrics::HAIRLINE,
            ),
            (false, true) => (
                gpui::transparent_black(),
                colors.border_subtle,
                metrics::HAIRLINE,
            ),
        };
        let control = div()
            .size(metrics::CHECKBOX_SIZE)
            .rounded_full()
            .bg(fill)
            .border(width)
            .border_color(border);
        let selected = self.selected;
        ControlRow {
            id: self.id,
            label: self.label,
            small: false,
            disabled: self.disabled,
            interaction: self.interaction,
            tooltip: None,
            on_click: self.on_select.filter(|_| !selected),
        }
        .render(control, metrics::CHECKBOX_SIZE, width, window, cx)
    }
}

/// A 28 × 16 switch for settings that apply immediately, with an optional label.
#[derive(IntoElement)]
pub struct Toggle {
    id: ElementId,
    on: bool,
    label: Option<SharedString>,
    disabled: bool,
    interaction: Option<Interaction>,
    on_change: Option<ChangeHandler<bool>>,
}

impl Toggle {
    /// A switch, on or off.
    pub fn new(id: impl Into<ElementId>, on: bool) -> Self {
        Self {
            id: id.into(),
            on,
            label: None,
            disabled: false,
            interaction: None,
            on_change: None,
        }
    }

    /// Sets the label.
    #[must_use]
    pub fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// Disables the switch.
    #[must_use]
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Forces an interaction look.
    #[must_use]
    pub fn interaction(mut self, interaction: Option<Interaction>) -> Self {
        self.interaction = interaction;
        self
    }

    /// Runs `handler` with the value a click asks for (the opposite of the current one).
    #[must_use]
    pub fn on_change(mut self, handler: impl Fn(bool, &mut Window, &mut App) + 'static) -> Self {
        self.on_change = Some(Rc::new(handler));
        self
    }
}

impl fmt::Debug for Toggle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Toggle")
            .field("id", &self.id)
            .field("on", &self.on)
            .field("label", &self.label)
            .finish_non_exhaustive()
    }
}

/// What a toggle remembers between frames, so its knob slides only when the value changes.
struct KnobState {
    on: bool,
    changes: usize,
}

impl RenderOnce for Toggle {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.theme().colors;
        let knob_state = window.use_keyed_state((self.id.clone(), "knob"), cx, |_, _| KnobState {
            on: self.on,
            changes: 0,
        });
        let changes = knob_state.update(cx, |state, _| {
            if state.on != self.on {
                state.on = self.on;
                state.changes += 1;
            }
            state.changes
        });
        let track = match (self.on, self.disabled) {
            (true, false) => colors.accent_solid,
            (false, false) => colors.control_border,
            (_, true) => colors.pressed,
        };
        let knob_color = if self.disabled {
            colors.text_disabled
        } else {
            colors.control_knob
        };
        let off_left = metrics::TOGGLE_KNOB_INSET;
        let on_left = metrics::TOGGLE_WIDTH - metrics::TOGGLE_KNOB - metrics::TOGGLE_KNOB_INSET;
        let (from, to) = if self.on {
            (off_left, on_left)
        } else {
            (on_left, off_left)
        };
        let knob = div()
            .absolute()
            .top(metrics::TOGGLE_KNOB_INSET)
            .size(metrics::TOGGLE_KNOB)
            .rounded_full()
            .bg(knob_color);
        // The first frame draws the knob in place; later value changes slide it.
        let knob = if changes == 0 {
            knob.left(to).into_any_element()
        } else {
            knob.with_animation(
                (self.id.clone(), format!("slide-{changes}")),
                Animation::new(motion::KNOB_SLIDE).with_easing(motion::ease_out),
                move |knob, delta| knob.left(from + (to - from) * delta),
            )
            .into_any_element()
        };
        let control = div()
            .w(metrics::TOGGLE_WIDTH)
            .h(metrics::TOGGLE_HEIGHT)
            .rounded_full()
            .bg(track)
            .child(knob);
        let on = self.on;
        let on_change = self.on_change;
        ControlRow {
            id: self.id,
            label: self.label,
            small: false,
            disabled: self.disabled,
            interaction: self.interaction,
            tooltip: None,
            on_click: on_change.map(|handler| {
                Rc::new(move |window: &mut Window, cx: &mut App| handler(!on, window, cx)) as Action
            }),
        }
        .render(control, metrics::TOGGLE_HEIGHT, Pixels::ZERO, window, cx)
    }
}

/// A row of mutually exclusive options in a track (Unified / Split, Open / Closed).
///
/// The selected segment is a raised chip, never the accent. ← and → change the selection
/// while the control has focus.
#[derive(IntoElement)]
pub struct Segmented {
    id: ElementId,
    segments: Vec<SharedString>,
    selected: usize,
    interaction: Option<Interaction>,
    surface: Surface,
    on_select: Option<ChangeHandler<usize>>,
}

impl Segmented {
    /// An empty control; add options with [`Segmented::segment`].
    pub fn new(id: impl Into<ElementId>) -> Self {
        Self {
            id: id.into(),
            segments: Vec::new(),
            selected: 0,
            interaction: None,
            surface: Surface::Panel,
            on_select: None,
        }
    }

    /// Sets the surface the control sits on, which picks its track's fill (the sheet by
    /// default; a dialog passes [`Surface::Raised`]).
    #[must_use]
    pub fn surface(mut self, surface: Surface) -> Self {
        self.surface = surface;
        self
    }

    /// Adds an option.
    #[must_use]
    pub fn segment(mut self, label: impl Into<SharedString>) -> Self {
        self.segments.push(label.into());
        self
    }

    /// Selects the option at `index`.
    #[must_use]
    pub fn selected(mut self, index: usize) -> Self {
        self.selected = index;
        self
    }

    /// Forces an interaction look.
    #[must_use]
    pub fn interaction(mut self, interaction: Option<Interaction>) -> Self {
        self.interaction = interaction;
        self
    }

    /// Runs `handler` with the index of the option chosen by a click or an arrow key.
    #[must_use]
    pub fn on_select(mut self, handler: impl Fn(usize, &mut Window, &mut App) + 'static) -> Self {
        self.on_select = Some(Rc::new(handler));
        self
    }
}

impl fmt::Debug for Segmented {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Segmented")
            .field("id", &self.id)
            .field("segments", &self.segments)
            .field("selected", &self.selected)
            .finish_non_exhaustive()
    }
}

fn segment_text(selected: bool, colors: &Colors) -> Hsla {
    if selected {
        colors.text_primary
    } else {
        colors.text_secondary
    }
}

impl RenderOnce for Segmented {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let focus = component_focus(&self.id, window, cx);
        let theme = cx.theme();
        let colors = theme.colors;
        let ring =
            self.interaction == Some(Interaction::FocusVisible) || is_focus_visible(&focus, window);
        let count = self.segments.len();
        let selected = self.selected;
        let keys = self.on_select.clone();
        let segment_shadow = selected_segment_shadow(theme.appearance);

        div()
            .id(self.id.clone())
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .gap_0p5()
            .h(metrics::CONTROL_HEIGHT)
            .p_0p5()
            .rounded(metrics::RADIUS_LG)
            // A filled track with a brighter filled segment, no outline on either.
            .bg(self.surface.field(&colors))
            .track_focus(&focus)
            .when_some(keys, |track, handler| {
                track.on_key_down(move |event: &KeyDownEvent, window, cx| {
                    let next = match event.keystroke.key.as_str() {
                        "left" => selected.checked_sub(1),
                        "right" => Some(selected + 1).filter(|&next| next < count),
                        _ => return,
                    };
                    cx.stop_propagation();
                    if let Some(next) = next {
                        handler(next, window, cx);
                    }
                })
            })
            .children(self.segments.into_iter().enumerate().map(|(index, label)| {
                let is_selected = index == selected;
                let handler = self.on_select.clone();
                let id = self.id.clone();
                div()
                    // Tests find a segment as `<id> segment-<index>`.
                    .debug_selector(move || format!("{id} segment-{index}"))
                    .id((self.id.clone(), format!("segment-{index}")))
                    .flex()
                    .items_center()
                    .h(metrics::SEGMENT_HEIGHT)
                    .px_2p5()
                    .rounded(metrics::RADIUS_MD)
                    .type_style(theme.typography.sm_medium())
                    .text_color(segment_text(is_selected, &colors))
                    .whitespace_nowrap()
                    .map(|segment| {
                        if is_selected {
                            segment
                                .bg(colors.control_selected)
                                .shadow(segment_shadow.clone())
                        } else {
                            segment.hover(move |style| style.text_color(colors.text_primary))
                        }
                    })
                    .child(label)
                    .when_some(handler.filter(|_| !is_selected), |segment, handler| {
                        segment.on_click(move |_, window, cx| handler(index, window, cx))
                    })
            }))
            .when(ring, |track| {
                track.child(focus_ring(metrics::RADIUS_LG, metrics::HAIRLINE, &colors))
            })
    }
}
