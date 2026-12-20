//! List rows and group headers.
//!
//! A [`ListRow`] is one fixed-height row, so long lists can render only the visible rows with
//! GPUI's `uniform_list`. The list that owns the rows keeps the selection and the keyboard
//! cursor; each row only draws the state it is given.

use std::fmt;

use gpui::{
    AnyElement, App, ClickEvent, ElementId, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, RenderOnce, SharedString, StatefulInteractiveElement as _,
    Styled as _, Window, div, prelude::FluentBuilder as _,
};
use lycoris_assets::IconName;
use lycoris_theme::{ActiveTheme as _, Colors, Density, metrics};

use crate::{Icon, StyledExt as _, Surface};

type ClickHandler = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;

/// How much faster the secondary text gives up width than the label. Flex shrinking is
/// proportional to this factor, so the secondary text (a directory) shrinks to nothing before
/// the label (the file name) loses a character (the file name stays intact).
const SECONDARY_SHRINK: f32 = 1000.;

/// What sits before a row's label.
enum Leading {
    /// A bundled icon, tinted by the row's state.
    Icon(IconName),
    /// Any element (a checkbox, an avatar), drawn as given.
    Element(AnyElement),
}

/// The height of a [`ListRow`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RowHeight {
    /// The density's list row (28 px by default): files, branches, settings navigation,
    /// menus.
    #[default]
    Standard,
    /// 36 px: command palette results.
    Palette,
}

impl RowHeight {
    /// The row height in pixels at `density`; palette rows are the same at every density.
    pub fn pixels(self, density: Density) -> Pixels {
        match self {
            Self::Standard => density.list_row_height(),
            Self::Palette => metrics::PALETTE_ROW_HEIGHT,
        }
    }
}

/// Whether a row is selected, and whether its list has focus.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RowSelection {
    /// Not selected.
    #[default]
    None,
    /// Selected in the focused list (`accent.subtle`; `accent.subtle.raised` on raised
    /// surfaces, where it is the keyboard highlight).
    Focused,
    /// Selected in a list that does not have focus (`sel.panel`).
    Unfocused,
}

/// Which of a row's texts are code (names from the repository) and take the code font.
#[derive(Clone, Copy, Debug, Default)]
struct CodeText {
    label: bool,
    secondary: bool,
}

/// Which of a row's texts lose their middle, not their end, when they are shortened.
#[derive(Clone, Copy, Debug, Default)]
struct MiddleEllipsis {
    label: bool,
    secondary: bool,
}

/// One row of a list: a leading icon or element, a label, secondary text on the same line and
/// a trailing element such as a status letter, a count or shortcut keycaps.
///
/// When space runs out the secondary text shrinks first, then the label truncates with an
/// ellipsis (at its end, or in its middle with [`ListRow::label_middle`]); the trailing
/// element keeps its width. Clicks are ignored while the row is
/// disabled.
#[derive(IntoElement)]
pub struct ListRow {
    id: ElementId,
    height: RowHeight,
    surface: Surface,
    leading: Option<Leading>,
    label: SharedString,
    secondary: Option<SharedString>,
    /// Which texts lose their middle, not their end, when they are shortened.
    middle: MiddleEllipsis,
    /// A name tests find the row's bounds by; recorded in debug builds only.
    debug_selector: Option<String>,
    code: CodeText,
    trailing: Option<AnyElement>,
    selection: RowSelection,
    cursor: bool,
    disabled: bool,
    on_click: Option<ClickHandler>,
}

impl ListRow {
    /// An empty standard row on a panel; set its label with [`ListRow::label`].
    pub fn new(id: impl Into<ElementId>) -> Self {
        Self {
            id: id.into(),
            height: RowHeight::Standard,
            surface: Surface::Panel,
            leading: None,
            label: SharedString::default(),
            secondary: None,
            middle: MiddleEllipsis::default(),
            debug_selector: None,
            code: CodeText::default(),
            trailing: None,
            selection: RowSelection::None,
            cursor: false,
            disabled: false,
            on_click: None,
        }
    }

    /// Shortens the secondary text in the middle rather than at its end, keeping its most
    /// specific part in view: a file's directory (`crates/…/src`) beside its name.
    #[must_use]
    pub fn secondary_middle(mut self) -> Self {
        self.middle.secondary = true;
        self
    }

    /// Shortens the label in the middle rather than at its end, once the secondary text has
    /// given up its room: a file name keeps its start and its extension (`sched…ler.rs`).
    #[must_use]
    pub fn label_middle(mut self) -> Self {
        self.middle.label = true;
        self
    }

    /// Names the row for tests (`debug_bounds`). `name` is only called in debug builds,
    /// so a release build formats nothing per row.
    #[must_use]
    pub fn debug_selector(mut self, name: impl FnOnce() -> String) -> Self {
        if cfg!(debug_assertions) {
            self.debug_selector = Some(name());
        }
        self
    }

    /// Sets the row height.
    #[must_use]
    pub fn height(mut self, height: RowHeight) -> Self {
        self.height = height;
        self
    }

    /// Sets the surface the row sits on, which decides its hover and selection fills.
    #[must_use]
    pub fn surface(mut self, surface: Surface) -> Self {
        self.surface = surface;
        self
    }

    /// Shows a 16 px `icon` before the label: `icon.default` at rest, `icon.strong` while
    /// selected, `text.disabled` while disabled.
    #[must_use]
    pub fn icon(mut self, icon: IconName) -> Self {
        self.leading = Some(Leading::Icon(icon));
        self
    }

    /// Shows `element` (a checkbox, an avatar) before the label.
    #[must_use]
    pub fn leading(mut self, element: impl IntoElement) -> Self {
        self.leading = Some(Leading::Element(element.into_any_element()));
        self
    }

    /// Sets the label.
    #[must_use]
    pub fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = label.into();
        self
    }

    /// Draws the label in the code font (`code.sm`), for names that are code: branches,
    /// tags, refs.
    #[must_use]
    pub fn code_label(mut self) -> Self {
        self.code.label = true;
        self
    }

    /// Shows `text` (a directory, a date) after the label in a quieter colour.
    #[must_use]
    pub fn secondary(mut self, text: impl Into<SharedString>) -> Self {
        self.secondary = Some(text.into());
        self
    }

    /// Draws the secondary text in the code font (`code.sm`), for context that is code: the
    /// branch a pull request comes from.
    #[must_use]
    pub fn code_secondary(mut self) -> Self {
        self.code.secondary = true;
        self
    }

    /// Shows `element` at the right end of the row.
    #[must_use]
    pub fn trailing(mut self, element: impl IntoElement) -> Self {
        self.trailing = Some(element.into_any_element());
        self
    }

    /// Sets the selection state.
    #[must_use]
    pub fn selection(mut self, selection: RowSelection) -> Self {
        self.selection = selection;
        self
    }

    /// Marks the row as the keyboard cursor of a list with no selection on it (a 2 px inset
    /// `accent.focus` ring).
    #[must_use]
    pub fn cursor(mut self, cursor: bool) -> Self {
        self.cursor = cursor;
        self
    }

    /// Disables the row: dimmed text, no hover, clicks ignored.
    #[must_use]
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Runs `handler` when the row is clicked.
    #[must_use]
    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Box::new(handler));
        self
    }
}

impl fmt::Debug for ListRow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ListRow")
            .field("id", &self.id)
            .field("label", &self.label)
            .field("selection", &self.selection)
            .field("disabled", &self.disabled)
            .finish_non_exhaustive()
    }
}

/// The label and secondary-text colours of a row.
///
/// Secondary text is `text.tertiary` on panels, but on a selection fill tertiary falls below
/// 4.5:1 (4.1 on `accent.subtle` in dark, 4.4 on `sel.panel` in light), so a selected row
/// steps it up to `text.secondary`, as raised surfaces always do.
fn text_colors(colors: &Colors, disabled: bool, surface: Surface, filled: bool) -> (Hsla, Hsla) {
    if disabled {
        (colors.text_disabled, colors.text_disabled)
    } else if surface == Surface::Raised || filled {
        (colors.text_primary, colors.text_secondary)
    } else {
        (colors.text_primary, colors.text_tertiary)
    }
}

impl RenderOnce for ListRow {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let fill = match self.selection {
            RowSelection::None => None,
            RowSelection::Focused => Some(self.surface.selection(&colors)),
            RowSelection::Unfocused => Some(colors.sel_panel),
        };
        let hover = self.surface.hover(&colors);
        let (label_color, secondary_color) =
            text_colors(&colors, self.disabled, self.surface, fill.is_some());
        let icon_color = if self.disabled {
            colors.text_disabled
        } else if fill.is_some() {
            colors.icon_strong
        } else {
            colors.icon_default
        };
        let palette = self.height == RowHeight::Palette;
        let middle = self.middle.secondary;
        let label_middle = self.middle.label;
        // Palette results carry their context (a repository, a branch) in `type.sm`;
        // file rows keep the directory at the label's size.
        let secondary_style = if palette {
            theme.typography.sm()
        } else {
            theme.typography.md()
        };
        let leading = self.leading.map(|leading| match leading {
            Leading::Icon(icon) => Icon::new(icon).color(icon_color).into_any_element(),
            Leading::Element(element) => element,
        });

        let debug_selector = self.debug_selector;
        div()
            .id(self.id)
            .when_some(debug_selector, |row, name| row.debug_selector(|| name))
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .w_full()
            .h(self.height.pixels(theme.density()))
            .map(|row| {
                if palette {
                    row.px_3()
                } else {
                    row.px(theme.row_padding())
                }
            })
            .rounded(metrics::RADIUS_MD)
            .overflow_hidden()
            .type_style(theme.typography.md())
            .when_some(fill, gpui::Styled::bg)
            .when(fill.is_none() && !self.disabled, |row| {
                row.hover(move |style| style.bg(hover))
            })
            .children(leading)
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_baseline()
                    .gap_2()
                    .child(
                        div()
                            .flex_shrink(1.)
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .map(|text| {
                                if label_middle {
                                    text.text_ellipsis_middle()
                                } else {
                                    text.text_ellipsis()
                                }
                            })
                            .text_color(label_color)
                            .when(self.code.label, |label| {
                                label
                                    .font_family(theme.typography.code_family.clone())
                                    .type_style(theme.typography.code_sm())
                            })
                            .child(self.label),
                    )
                    .children(self.secondary.map(|secondary| {
                        div()
                            .flex_shrink(SECONDARY_SHRINK)
                            .min_w_0()
                            .type_style(secondary_style)
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .map(|text| {
                                if middle {
                                    text.text_ellipsis_middle()
                                } else {
                                    text.text_ellipsis()
                                }
                            })
                            .text_color(secondary_color)
                            .when(self.code.secondary, |secondary| {
                                secondary
                                    .font_family(theme.typography.code_family.clone())
                                    .type_style(theme.typography.code_sm())
                            })
                            .child(secondary)
                    })),
            )
            .children(
                self.trailing
                    .map(|trailing| div().flex().flex_none().items_center().child(trailing)),
            )
            .when(self.cursor && fill.is_none(), |row| {
                row.child(
                    div()
                        .absolute()
                        .inset_0()
                        .rounded(metrics::RADIUS_MD)
                        .border(metrics::FOCUS_RING_WIDTH)
                        .border_color(colors.accent_focus),
                )
            })
            .when_some(self.on_click.filter(|_| !self.disabled), |row, handler| {
                row.on_click(handler)
            })
    }
}

/// A group header inside a list ("Recent", "Local branches"): `type.sm.medium` in
/// `text.tertiary`, sentence case.
#[derive(Clone, Debug, IntoElement)]
pub struct ListHeader {
    label: SharedString,
    compact: bool,
}

impl ListHeader {
    /// A 28 px header reading `label`.
    pub fn new(label: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
            compact: false,
        }
    }

    /// Makes the header 24 px high, for the command palette's groups.
    #[must_use]
    pub fn compact(mut self) -> Self {
        self.compact = true;
        self
    }
}

impl RenderOnce for ListHeader {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let height = if self.compact {
            metrics::PALETTE_GROUP_HEIGHT
        } else {
            theme.list_row_height()
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .h(height)
            .map(|header| {
                if self.compact {
                    header.px_3()
                } else {
                    header.px(theme.row_padding())
                }
            })
            .whitespace_nowrap()
            .type_style(theme.typography.sm_medium())
            .text_color(theme.colors.text_tertiary)
            .child(self.label)
    }
}

/// Where a menu opened from the keyboard (Shift+F10, Menu) for row `index` of the
/// `uniform_list` tracking `scroll` should appear, in window coordinates: below the row, at
/// its left edge plus `inset`, as if the row had been right-clicked there. A row scrolled out
/// of view anchors at the nearest edge of the list. `None` before the list's first layout.
pub fn row_menu_anchor(
    scroll: &gpui::UniformListScrollHandle,
    index: usize,
    inset: Pixels,
) -> Option<gpui::Point<Pixels>> {
    let state = scroll.0.borrow();
    let row_height = state.last_item_size?.item.height;
    let bounds = state.base_handle.bounds();
    let offset = state.base_handle.offset().y;
    #[expect(
        clippy::cast_precision_loss,
        reason = "row indices of a list are far below f32's exact integer range"
    )]
    let row_bottom = bounds.top() + offset + row_height * (index as f32 + 1.);
    let y = row_bottom.clamp(bounds.top(), bounds.bottom());
    Some(gpui::point(bounds.left() + inset, y))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selected_panel_rows_raise_their_secondary_text() {
        for colors in [Colors::dark(), Colors::light()] {
            let (_, resting) = text_colors(&colors, false, Surface::Panel, false);
            let (_, selected) = text_colors(&colors, false, Surface::Panel, true);
            let (_, raised) = text_colors(&colors, false, Surface::Raised, false);
            let (label, disabled) = text_colors(&colors, true, Surface::Panel, true);
            assert_eq!(resting, colors.text_tertiary);
            assert_eq!(selected, colors.text_secondary);
            assert_eq!(raised, colors.text_secondary);
            assert_eq!(
                (label, disabled),
                (colors.text_disabled, colors.text_disabled)
            );
        }
    }
}
