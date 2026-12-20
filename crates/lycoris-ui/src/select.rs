//! The select: a field-shaped trigger that opens a list of choices.

use std::{fmt, rc::Rc};

use gpui::{
    App, DismissEvent, ElementId, Entity, InteractiveElement as _, IntoElement, KeyDownEvent,
    MouseButton, ParentElement as _, Pixels, RenderOnce, SharedString, Styled as _, Subscription,
    Window, div, prelude::FluentBuilder as _,
};
use lycoris_assets::IconName;
use lycoris_theme::{ActiveTheme as _, metrics};

use crate::{
    Icon, Interaction, Menu, MenuEntry, PopoverAnchor, StyledExt as _, Surface,
    interaction::{component_focus, focus_ring, is_focus_visible},
};

type SelectHandler = Rc<dyn Fn(usize, &mut Window, &mut App) + 'static>;

/// The key context of a select's trigger. A focused trigger opens its list on Enter, so
/// Enter bindings in an enclosing context exclude it (`"Dialog && !Select"`).
pub(crate) const KEY_CONTEXT: &str = "Select";

/// The open list of a select, kept between frames under the select's id.
#[derive(Default)]
struct OpenList {
    menu: Option<(Entity<Menu>, Subscription)>,
}

/// A dropdown: the box of a text field showing the current choice, with chevrons-up-down
/// on the right. It opens on mouse-down (or Enter, Space, ↓ or ↑ while focused) as a
/// level-2 list under the trigger, at least as wide as the trigger, with the current choice
/// checked and highlighted. The list has the menu's keyboard and type-ahead; the open
/// trigger uses the `pressed` fill.
#[derive(IntoElement)]
pub struct Select {
    id: ElementId,
    options: Vec<SharedString>,
    selected: Option<usize>,
    placeholder: SharedString,
    width: Option<Pixels>,
    disabled: bool,
    interaction: Option<Interaction>,
    surface: Surface,
    handler: Option<SelectHandler>,
}

impl Select {
    /// A select with no options yet; add them with [`Select::option`].
    pub fn new(id: impl Into<ElementId>) -> Self {
        Self {
            id: id.into(),
            options: Vec::new(),
            selected: None,
            placeholder: SharedString::default(),
            width: None,
            disabled: false,
            interaction: None,
            surface: Surface::Panel,
            handler: None,
        }
    }

    /// Adds a choice.
    #[must_use]
    pub fn option(mut self, label: impl Into<SharedString>) -> Self {
        self.options.push(label.into());
        self
    }

    /// Shows the choice at `index` as current, or the placeholder for `None`.
    #[must_use]
    pub fn selected(mut self, index: Option<usize>) -> Self {
        self.selected = index;
        self
    }

    /// The text shown, in `text.tertiary`, while nothing is chosen.
    #[must_use]
    pub fn placeholder(mut self, placeholder: impl Into<SharedString>) -> Self {
        self.placeholder = placeholder.into();
        self
    }

    /// Fixes the trigger's width; by default it fills its container.
    #[must_use]
    pub fn width(mut self, width: Pixels) -> Self {
        self.width = Some(width);
        self
    }

    /// Sets the surface the select sits on, which picks its fill (the sheet by default).
    #[must_use]
    pub fn surface(mut self, surface: Surface) -> Self {
        self.surface = surface;
        self
    }

    /// Disables the select.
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

    /// Runs `handler` with the index of the choice picked from the list.
    #[must_use]
    pub fn on_select(mut self, handler: impl Fn(usize, &mut Window, &mut App) + 'static) -> Self {
        self.handler = Some(Rc::new(handler));
        self
    }
}

impl fmt::Debug for Select {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Select")
            .field("id", &self.id)
            .field("options", &self.options)
            .field("selected", &self.selected)
            .field("disabled", &self.disabled)
            .finish_non_exhaustive()
    }
}

/// Opens the list, or closes it when it is open.
fn toggle(
    state: &Entity<OpenList>,
    options: &[SharedString],
    selected: Option<usize>,
    on_select: Option<&SelectHandler>,
    window: &mut Window,
    cx: &mut App,
) {
    if let Some((menu, _)) = state.update(cx, |state, _| state.menu.take()) {
        menu.update(cx, |menu, cx| menu.dismiss(window, cx));
        return;
    }
    let menu = Menu::build(window, cx, |menu| {
        options
            .iter()
            .enumerate()
            .fold(menu.highlight_checked(), |menu, (index, label)| {
                let handler = on_select.cloned();
                menu.entry(
                    MenuEntry::new(label.clone(), move |window, cx| {
                        if let Some(handler) = handler.as_ref() {
                            handler(index, window, cx);
                        }
                    })
                    .checked(selected == Some(index)),
                )
            })
    });
    // The list is forgotten one step after it closes, so a press on the trigger that closed
    // it (a press outside the list) does not open it again in the same event.
    let weak = state.downgrade();
    let subscription = window.subscribe(&menu, cx, move |_, _: &DismissEvent, _, cx| {
        let weak = weak.clone();
        cx.defer(move |cx| {
            if let Some(state) = weak.upgrade() {
                state.update(cx, |state, cx| {
                    state.menu = None;
                    cx.notify();
                });
            }
        });
    });
    state.update(cx, |state, cx| {
        state.menu = Some((menu, subscription));
        cx.notify();
    });
}

impl RenderOnce for Select {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let focus = component_focus(&self.id, window, cx);
        let state =
            window.use_keyed_state(ElementId::from((self.id.clone(), "list")), cx, |_, _| {
                OpenList::default()
            });
        let menu = state.read(cx).menu.as_ref().map(|(menu, _)| menu.clone());
        let theme = cx.theme();
        let colors = theme.colors;
        let open = menu.is_some() || self.interaction == Some(Interaction::Pressed);
        let ring = !self.disabled
            && (self.interaction == Some(Interaction::FocusVisible)
                || is_focus_visible(&focus, window));
        let hovered = self.interaction == Some(Interaction::Hovered);
        let current = self
            .selected
            .and_then(|index| self.options.get(index).cloned());
        let (label, label_color) = match current {
            Some(label) if self.disabled => (label, colors.text_disabled),
            Some(label) => (label, colors.text_primary),
            None => (
                self.placeholder.clone(),
                if self.disabled {
                    colors.text_disabled
                } else {
                    colors.text_tertiary
                },
            ),
        };
        // Filled, brighter on hover, pressed while the list is open: no outline.
        let rest = self.surface.field(&colors);
        let hover = self.surface.field_hover(&colors);
        let fill = if open {
            colors.pressed
        } else if hovered && !self.disabled {
            hover
        } else {
            rest
        };

        let options: Rc<[SharedString]> = self.options.into();
        let selected = self.selected;
        let on_select = self.handler;
        let opener = Rc::new(move |window: &mut Window, cx: &mut App| {
            toggle(&state, &options, selected, on_select.as_ref(), window, cx);
        });

        let trigger = div()
            .id(self.id.clone())
            .key_context(KEY_CONTEXT)
            .relative()
            .flex()
            .items_center()
            .gap_2()
            .h(metrics::CONTROL_HEIGHT)
            .map(|trigger| match self.width {
                Some(width) => trigger.w(width),
                None => trigger.w_full(),
            })
            .pl_2()
            .pr_1p5()
            .rounded(metrics::RADIUS_MD)
            .bg(fill)
            .type_style(theme.typography.md())
            .when(!self.disabled, |trigger| {
                let on_mouse = opener.clone();
                let on_key = opener.clone();
                let trigger_focus = focus.clone();
                trigger
                    .track_focus(&focus)
                    .when(!open, |trigger| trigger.hover(move |style| style.bg(hover)))
                    .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                        cx.stop_propagation();
                        // Focus the trigger first so closing the list returns focus to it.
                        window.focus(&trigger_focus, cx);
                        on_mouse(window, cx);
                    })
                    .on_key_down(move |event: &KeyDownEvent, window, cx| {
                        if matches!(
                            event.keystroke.key.as_str(),
                            "enter" | "space" | "down" | "up"
                        ) && !event.keystroke.modifiers.modified()
                        {
                            cx.stop_propagation();
                            on_key(window, cx);
                        }
                    })
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_color(label_color)
                    .child(label),
            )
            .child(
                Icon::new(IconName::ChevronsUpDown)
                    .size(metrics::ICON_SM)
                    .color(if self.disabled {
                        colors.text_disabled
                    } else {
                        colors.icon_default
                    }),
            )
            .when(ring, |trigger| {
                trigger.child(focus_ring(metrics::RADIUS_MD, Pixels::ZERO, &colors))
            });

        PopoverAnchor::new(trigger)
            .match_trigger_width()
            .popover(menu)
    }
}
