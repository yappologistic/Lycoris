//! Buttons.
//!
//! Every enabled button is a Tab stop that shows the focus ring only after keyboard input and
//! runs its click handler on Enter and Space as well as on a mouse click. A disabled button
//! is skipped by Tab and ignores clicks. A mouse click never moves keyboard focus onto a
//! button (only Tab does), so focus stays in the list or field the user was working in.
//!
//! Each button sets the [`KEY_CONTEXT`] key context, so Enter on a focused button activates
//! that button rather than a binding further up (the dialog's Confirm), and records its id
//! as a debug selector, so tests find and click it by id.
//!
//! A ghost button that starts a column of text (a back link over a page title, "Show more"
//! under a commit message) is [`Button::flush`]: it hangs its padding into the margin, so
//! its visible label lines up with the text while its hit area and hover fill keep their
//! size.

use std::fmt;

use gpui::{
    App, ClickEvent, ElementId, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    Pixels, RenderOnce, SharedString, StatefulInteractiveElement as _, StyleRefinement,
    Styled as _, Window, div, prelude::FluentBuilder as _, svg, transparent_black,
};
use lycoris_assets::IconName;
use lycoris_theme::{ActiveTheme as _, Colors, metrics};

use crate::{
    HoverFill as _, Icon, Interaction, Spinner, StyledExt as _, Surface, Tooltip, TooltipExt as _,
    interaction::{component_focus, focus_ring, is_focus_visible, keep_focus_on_press},
};

/// The key context of every button. A focused button handles Enter and Space itself, so
/// bindings for those keys in an enclosing context exclude it (`"Dialog && !Button"`).
pub(crate) const KEY_CONTEXT: &str = "Button";

type ClickHandler = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;

/// The group name icon buttons use so their icon brightens while the button is hovered.
const ICON_BUTTON_GROUP: &str = "lycoris-icon-button";

/// What a [`Button`] is for, which decides its colours.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ButtonVariant {
    /// The one main action of a view or dialog: a neutral high-contrast fill, never the
    /// accent.
    Primary,
    /// Everything else: a field-coloured box with a border.
    #[default]
    Secondary,
    /// Low-emphasis actions in toolbars, toasts and banners: no box until hovered.
    Ghost,
    /// The confirm button of a destructive confirmation dialog, and nowhere else.
    Danger,
}

/// The height of a [`Button`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ButtonSize {
    /// 24 px, for dense headers and inline actions.
    Sm,
    /// 28 px, the default.
    #[default]
    Md,
    /// 32 px, for the composer's commit button and first-run screens.
    Lg,
}

/// The fill, border and text of a button in one state.
#[derive(Clone, Copy)]
struct Look {
    fill: Option<Hsla>,
    border: Option<Hsla>,
    text: Hsla,
}

impl Look {
    fn new(fill: Option<Hsla>, border: Option<Hsla>, text: Hsla) -> Self {
        Self { fill, border, text }
    }

    /// Applies this look to an active style refinement.
    fn apply(self, style: StyleRefinement) -> StyleRefinement {
        let style = style.text_color(self.text);
        let style = match self.fill {
            Some(fill) => style.bg(fill),
            None => style,
        };
        match self.border {
            Some(border) => style.border_color(border),
            None => style,
        }
    }
}

/// The rest, hover and pressed looks of a button.
struct Looks {
    rest: Look,
    hover: Look,
    pressed: Look,
}

impl Looks {
    fn of(variant: ButtonVariant, surface: Surface, disabled: bool, colors: &Colors) -> Self {
        if disabled {
            let look = match variant {
                ButtonVariant::Primary | ButtonVariant::Danger => {
                    Look::new(Some(colors.pressed), None, colors.text_disabled)
                }
                ButtonVariant::Secondary => {
                    Look::new(Some(surface.field(colors)), None, colors.text_disabled)
                }
                ButtonVariant::Ghost => Look::new(None, None, colors.text_disabled),
            };
            return Self {
                rest: look,
                hover: look,
                pressed: look,
            };
        }
        let hover = surface.hover(colors);
        match variant {
            ButtonVariant::Primary => Self {
                rest: Look::new(Some(colors.primary_bg), None, colors.primary_text),
                hover: Look::new(Some(colors.primary_hover), None, colors.primary_text),
                pressed: Look::new(Some(colors.primary_pressed), None, colors.primary_text),
            },
            // A filled box a step off its surface, brighter on hover: no outline.
            ButtonVariant::Secondary => Self {
                rest: Look::new(Some(surface.field(colors)), None, colors.text_primary),
                hover: Look::new(Some(surface.field_hover(colors)), None, colors.text_primary),
                pressed: Look::new(Some(colors.pressed), None, colors.text_primary),
            },
            ButtonVariant::Ghost => Self {
                rest: Look::new(None, None, colors.text_secondary),
                hover: Look::new(Some(hover), None, colors.text_primary),
                pressed: Look::new(Some(colors.pressed), None, colors.text_primary),
            },
            // The danger label shares the primary label's colours (#111 on dark, #fff on
            // light), which keep 6.6:1 and 5.8:1 on the danger fills.
            ButtonVariant::Danger => Self {
                rest: Look::new(Some(colors.danger), None, colors.primary_text),
                hover: Look::new(Some(colors.danger_hover), None, colors.primary_text),
                pressed: Look::new(Some(colors.danger_pressed), None, colors.primary_text),
            },
        }
    }
}

/// A text button: label, optional leading icon, four variants and three sizes.
///
/// Labels are a verb plus a noun ("Create branch"). Widths hug the label unless
/// [`Button::full_width`] is set. While [`Button::loading`] the label gains "…", a spinner
/// appears after a short delay and the button is disabled; keep it loading for at least
/// [`LoadingGate::linger`](crate::LoadingGate::linger) so it never flashes.
#[derive(IntoElement)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent builder switches: disabled, loading, full width, flush, picture"
)]
pub struct Button {
    id: ElementId,
    label: SharedString,
    variant: ButtonVariant,
    size: ButtonSize,
    icon: Option<IconName>,
    disabled: bool,
    loading: bool,
    full_width: bool,
    flush: bool,
    /// Drawn as it rests, for the eye alone.
    picture: bool,
    tooltip: Option<Tooltip>,
    interaction: Option<Interaction>,
    surface: Surface,
    on_click: Option<ClickHandler>,
}

impl Button {
    /// A medium secondary button labelled `label`, on a panel.
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            variant: ButtonVariant::Secondary,
            size: ButtonSize::Md,
            icon: None,
            disabled: false,
            loading: false,
            full_width: false,
            flush: false,
            picture: false,
            tooltip: None,
            interaction: None,
            surface: Surface::Panel,
            on_click: None,
        }
    }

    /// Makes this the primary button.
    #[must_use]
    pub fn primary(self) -> Self {
        self.variant(ButtonVariant::Primary)
    }

    /// Makes this a ghost button.
    #[must_use]
    pub fn ghost(self) -> Self {
        self.variant(ButtonVariant::Ghost)
    }

    /// Makes this a danger button (destructive confirmations only).
    #[must_use]
    pub fn danger(self) -> Self {
        self.variant(ButtonVariant::Danger)
    }

    /// Sets the variant.
    #[must_use]
    pub fn variant(mut self, variant: ButtonVariant) -> Self {
        self.variant = variant;
        self
    }

    /// Sets the size.
    #[must_use]
    pub fn size(mut self, size: ButtonSize) -> Self {
        self.size = size;
        self
    }

    /// Shows a 14 px `icon` before the label.
    #[must_use]
    pub fn icon(mut self, icon: IconName) -> Self {
        self.icon = Some(icon);
        self
    }

    /// Disables the button.
    #[must_use]
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Shows the button as working: "…" after the label, a spinner, and disabled.
    #[must_use]
    pub fn loading(mut self, loading: bool) -> Self {
        self.loading = loading;
        self
    }

    /// Stretches the button to its container's width (the composer's commit button).
    #[must_use]
    pub fn full_width(mut self) -> Self {
        self.full_width = true;
        self
    }

    /// Lines the button's visible content up with the text column it starts: the box hangs
    /// left by its padding and border (a leading chevron also by the blank space Lucide
    /// leaves left of its ink, [`metrics::CHEVRON_INK_INSET`]), so the icon or the label's
    /// first letter sits on the column's edge while the hit area and the hover fill keep
    /// their size. For ghost buttons at the start of a column of text (a back link over a
    /// page title, "Show more" under a body); the container must leave the overhang
    /// unclipped, as page padding does.
    #[must_use]
    pub fn flush(mut self) -> Self {
        self.flush = true;
        self
    }

    /// Draws the button as it rests and nothing more: no click, no hover, no focus. For one on
    /// its way out.
    #[must_use]
    pub(crate) fn picture(mut self, picture: bool) -> Self {
        self.picture = picture;
        self
    }

    /// Shows a tooltip, for when the label alone does not say enough.
    #[must_use]
    pub fn tooltip(
        mut self,
        text: impl Into<SharedString>,
        shortcut: Option<SharedString>,
    ) -> Self {
        self.tooltip = Some(Tooltip::new(text, shortcut));
        self
    }

    /// Forces an interaction look regardless of the pointer and focus.
    #[must_use]
    pub fn interaction(mut self, interaction: Option<Interaction>) -> Self {
        self.interaction = interaction;
        self
    }

    /// Sets the surface the button sits on, which decides its hover fill.
    #[must_use]
    pub fn surface(mut self, surface: Surface) -> Self {
        self.surface = surface;
        self
    }

    /// Runs `handler` when the button is clicked or activated from the keyboard.
    #[must_use]
    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Box::new(handler));
        self
    }

    /// Runs `handler` as [`Button::on_click`] does, but not for the second click of a double
    /// click. For a button that acts on the selected item: the first click may have taken that
    /// item away, and the second would act on the one that took its place.
    #[must_use]
    pub fn on_first_click(
        self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click(move |event, window, cx| {
            if event.click_count() < 2 {
                handler(event, window, cx);
            }
        })
    }
}

impl fmt::Debug for Button {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Button")
            .field("id", &self.id)
            .field("label", &self.label)
            .field("variant", &self.variant)
            .field("disabled", &self.disabled)
            .field("loading", &self.loading)
            .finish_non_exhaustive()
    }
}

impl RenderOnce for Button {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let focus = component_focus(&self.id, window, cx);
        let theme = cx.theme();
        let colors = theme.colors;
        let inert = self.disabled || self.loading;
        let acts = !inert && !self.picture;
        let looks = Looks::of(self.variant, self.surface, inert, &colors);
        let look = match self.interaction {
            Some(Interaction::Hovered) => looks.hover,
            Some(Interaction::Pressed) => looks.pressed,
            Some(Interaction::FocusVisible) | None => looks.rest,
        };
        let ring = acts
            && (self.interaction == Some(Interaction::FocusVisible)
                || is_focus_visible(&focus, window));
        let (height, type_style) = match self.size {
            ButtonSize::Sm => (metrics::CONTROL_HEIGHT_SM, theme.typography.sm_medium()),
            ButtonSize::Md => (metrics::CONTROL_HEIGHT, theme.typography.md_medium()),
            ButtonSize::Lg => (metrics::CONTROL_HEIGHT_LG, theme.typography.md_medium()),
        };
        let label = if self.loading {
            SharedString::from(format!("{}…", self.label))
        } else {
            self.label
        };
        let (hover, pressed) = (looks.hover, looks.pressed);
        // Padding 8/10/14 and icon gap 6/8/8 for the 24/28/32 px heights.
        let padding = match self.size {
            ButtonSize::Sm => metrics::BUTTON_PADDING_SM,
            ButtonSize::Md => metrics::BUTTON_PADDING_MD,
            ButtonSize::Lg => metrics::BUTTON_PADDING_LG,
        };
        let overhang = self.flush.then(|| {
            padding + metrics::HAIRLINE + self.icon.map_or(Pixels::ZERO, leading_ink_inset)
        });

        div()
            .debug_selector(|| self.id.to_string())
            .id(self.id.clone())
            .key_context(KEY_CONTEXT)
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .h(height)
            .px(padding)
            .map(|button| match self.size {
                ButtonSize::Sm => button.gap_1p5(),
                ButtonSize::Md | ButtonSize::Lg => button.gap_2(),
            })
            .when_some(overhang, |button, overhang| button.ml(-overhang))
            .when(self.full_width, gpui::Styled::w_full)
            .rounded(metrics::RADIUS_MD)
            .border(metrics::HAIRLINE)
            .border_color(look.border.unwrap_or_else(transparent_black))
            .when_some(look.fill, gpui::Styled::bg)
            .text_color(look.text)
            .type_style(type_style)
            .whitespace_nowrap()
            .when(acts, |button| {
                keep_focus_on_press(button)
                    .track_focus(&focus)
                    .active(move |style| pressed.apply(style))
            })
            .hover_fill_with(hover.fill.filter(|_| acts), move |style| {
                style.text_color(hover.text)
            })
            .when_some(self.icon, |button, icon| {
                button.child(Icon::new(icon).size(metrics::ICON_SM).color(look.text))
            })
            .child(label)
            .when(self.loading, |button| {
                button.child(Spinner::new((self.id, "spinner")).color(look.text))
            })
            .when(ring, |button| {
                button.child(focus_ring(metrics::RADIUS_MD, metrics::HAIRLINE, &colors))
            })
            .when_some(self.tooltip, |button, tooltip| button.hint(tooltip, cx))
            .when_some(self.on_click.filter(|_| acts), |button, handler| {
                button.on_click(handler)
            })
    }
}

/// How far left of its box `icon` starts its ink beyond Lucide's usual one-unit margin:
/// only the chevrons, which Lucide draws in the middle of the grid, leave enough to look
/// indented at the start of a flush button.
fn leading_ink_inset(icon: IconName) -> Pixels {
    match icon {
        IconName::ChevronLeft | IconName::ChevronRight => metrics::CHEVRON_INK_INSET,
        _ => Pixels::ZERO,
    }
}

/// The size of an [`IconButton`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum IconButtonSize {
    /// 24 px square with a 14 px icon, for dense headers and gutters.
    Sm,
    /// 28 px square with a 16 px icon, for headers and the title bar.
    #[default]
    Md,
}

/// A square button holding one icon. Used for window controls and panel headers.
///
/// Give every icon button a tooltip with its name and shortcut ("Show graph  G"); window
/// controls are the exception. A toggled icon button (graph shown, tree view) shows its
/// state with a neutral fill, never the accent.
#[derive(IntoElement)]
pub struct IconButton {
    id: ElementId,
    icon: IconName,
    size: IconButtonSize,
    icon_size: Option<Pixels>,
    surface: Surface,
    toggled: bool,
    disabled: bool,
    tooltip: Option<Tooltip>,
    interaction: Option<Interaction>,
    on_click: Option<ClickHandler>,
}

impl IconButton {
    /// A 28 px button showing `icon` at 16 px, on the desk surface.
    pub fn new(id: impl Into<ElementId>, icon: IconName) -> Self {
        Self {
            id: id.into(),
            icon,
            size: IconButtonSize::Md,
            icon_size: None,
            surface: Surface::Desk,
            toggled: false,
            disabled: false,
            tooltip: None,
            interaction: None,
            on_click: None,
        }
    }

    /// Sets the button size (and with it the icon size).
    #[must_use]
    pub fn size(mut self, size: IconButtonSize) -> Self {
        self.size = size;
        self
    }

    /// Overrides the icon size; use one of the `metrics::ICON_*` sizes.
    #[must_use]
    pub fn icon_size(mut self, size: Pixels) -> Self {
        self.icon_size = Some(size);
        self
    }

    /// Sets the surface the button sits on.
    #[must_use]
    pub fn surface(mut self, surface: Surface) -> Self {
        self.surface = surface;
        self
    }

    /// Shows the button as switched on.
    #[must_use]
    pub fn toggled(mut self, toggled: bool) -> Self {
        self.toggled = toggled;
        self
    }

    /// Disables the button.
    #[must_use]
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Sets the tooltip: the button's name and its shortcut, if any.
    #[must_use]
    pub fn tooltip(
        mut self,
        text: impl Into<SharedString>,
        shortcut: Option<SharedString>,
    ) -> Self {
        self.tooltip = Some(Tooltip::new(text, shortcut));
        self
    }

    /// Forces an interaction look; use [`Interaction::Pressed`] while the button's popover
    /// is open.
    #[must_use]
    pub fn interaction(mut self, interaction: Option<Interaction>) -> Self {
        self.interaction = interaction;
        self
    }

    /// Runs `handler` when the button is clicked or activated from the keyboard.
    #[must_use]
    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Box::new(handler));
        self
    }
}

impl fmt::Debug for IconButton {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IconButton")
            .field("id", &self.id)
            .field("icon", &self.icon)
            .field("toggled", &self.toggled)
            .finish_non_exhaustive()
    }
}

impl RenderOnce for IconButton {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let focus = component_focus(&self.id, window, cx);
        let colors = cx.theme().colors;
        let (side, default_icon) = match self.size {
            IconButtonSize::Sm => (metrics::CONTROL_HEIGHT_SM, metrics::ICON_SM),
            IconButtonSize::Md => (metrics::CONTROL_HEIGHT, metrics::ICON_MD),
        };
        let hover = self.surface.hover(&colors);
        let fill = match self.interaction {
            Some(Interaction::Pressed) => Some(colors.pressed),
            Some(Interaction::Hovered) => Some(hover),
            _ if self.toggled => Some(colors.sel_panel),
            _ => None,
        };
        let icon_color = if self.disabled {
            colors.text_disabled
        } else if fill.is_some() {
            colors.icon_strong
        } else {
            colors.icon_default
        };
        let ring = !self.disabled
            && (self.interaction == Some(Interaction::FocusVisible)
                || is_focus_visible(&focus, window));

        div()
            .debug_selector(|| self.id.to_string())
            .id(self.id)
            .key_context(KEY_CONTEXT)
            .group(ICON_BUTTON_GROUP)
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(side)
            .rounded(metrics::RADIUS_MD)
            .when_some(fill, gpui::Styled::bg)
            .when(!self.disabled, |button| {
                keep_focus_on_press(button)
                    .track_focus(&focus)
                    .active(move |style| style.bg(colors.pressed))
            })
            .hover_fill((!self.disabled).then_some(hover))
            .child(
                svg()
                    .path(self.icon.path())
                    .size(self.icon_size.unwrap_or(default_icon))
                    .flex_none()
                    .text_color(icon_color)
                    .when(!self.disabled, |icon| {
                        icon.group_hover(ICON_BUTTON_GROUP, move |style| {
                            style.text_color(colors.icon_strong)
                        })
                    }),
            )
            .when(ring, |button| {
                button.child(focus_ring(metrics::RADIUS_MD, Pixels::ZERO, &colors))
            })
            .when_some(self.tooltip, |button, tooltip| button.hint(tooltip, cx))
            .when_some(
                self.on_click.filter(|_| !self.disabled),
                |button, handler| button.on_click(handler),
            )
    }
}

/// A 28 px title-bar button (repository, branch, sync): an optional 16 px icon, a
/// medium-weight label and an optional 14 px chevron when it opens a menu.
#[derive(IntoElement)]
pub struct ToolbarButton {
    id: ElementId,
    icon: Option<IconName>,
    label: SharedString,
    chevron: bool,
    tooltip: Option<Tooltip>,
    interaction: Option<Interaction>,
    on_click: Option<ClickHandler>,
}

impl ToolbarButton {
    /// A button labelled `label`.
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            icon: None,
            label: label.into(),
            chevron: false,
            tooltip: None,
            interaction: None,
            on_click: None,
        }
    }

    /// Shows `icon` before the label.
    #[must_use]
    pub fn icon(mut self, icon: IconName) -> Self {
        self.icon = Some(icon);
        self
    }

    /// Shows a chevron after the label: the button opens a menu.
    #[must_use]
    pub fn chevron(mut self) -> Self {
        self.chevron = true;
        self
    }

    /// Sets a tooltip.
    #[must_use]
    pub fn tooltip(
        mut self,
        text: impl Into<SharedString>,
        shortcut: Option<SharedString>,
    ) -> Self {
        self.tooltip = Some(Tooltip::new(text, shortcut));
        self
    }

    /// Forces an interaction look; use [`Interaction::Pressed`] while its menu is open.
    #[must_use]
    pub fn interaction(mut self, interaction: Option<Interaction>) -> Self {
        self.interaction = interaction;
        self
    }

    /// Runs `handler` when the button is clicked or activated from the keyboard.
    #[must_use]
    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Box::new(handler));
        self
    }
}

impl fmt::Debug for ToolbarButton {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ToolbarButton")
            .field("id", &self.id)
            .field("label", &self.label)
            .finish_non_exhaustive()
    }
}

impl RenderOnce for ToolbarButton {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let focus = component_focus(&self.id, window, cx);
        let theme = cx.theme();
        let colors = theme.colors;
        let fill = match self.interaction {
            Some(Interaction::Pressed) => Some(colors.pressed),
            Some(Interaction::Hovered) => Some(colors.hover_app),
            _ => None,
        };
        let ring =
            self.interaction == Some(Interaction::FocusVisible) || is_focus_visible(&focus, window);
        let button = div()
            .debug_selector(|| self.id.to_string())
            .id(self.id)
            .key_context(KEY_CONTEXT);
        keep_focus_on_press(button)
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .gap_1p5()
            .h(metrics::CONTROL_HEIGHT)
            .px_2()
            .rounded(metrics::RADIUS_MD)
            .type_style(theme.typography.md_medium())
            .text_color(colors.text_primary)
            .whitespace_nowrap()
            .when_some(fill, gpui::Styled::bg)
            .track_focus(&focus)
            .hover_fill(colors.hover_app)
            .active(move |style| style.bg(colors.pressed))
            .when_some(self.icon, |button, icon| button.child(Icon::new(icon)))
            .child(self.label)
            .when(self.chevron, |button| {
                button.child(Icon::new(IconName::ChevronDown).size(metrics::ICON_SM))
            })
            .when(ring, |button| {
                button.child(focus_ring(metrics::RADIUS_MD, Pixels::ZERO, &colors))
            })
            .when_some(self.tooltip, |button, tooltip| button.hint(tooltip, cx))
            .when_some(self.on_click, |button, handler| button.on_click(handler))
    }
}
