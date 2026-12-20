//! Menus and context menus.

use std::{
    fmt,
    rc::Rc,
    time::{Duration, Instant},
};

use gpui::{
    App, AppContext as _, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton, ParentElement as _, Render,
    SharedString, Styled as _, Window, div, prelude::FluentBuilder as _,
};
use lycoris_assets::IconName;
use lycoris_theme::{ActiveTheme as _, metrics};

use crate::{Icon, PopoverSurface, StyledExt as _, menu_actions};

/// Letters typed within this long of each other extend the type-ahead search.
const TYPEAHEAD_RESET: Duration = Duration::from_secs(1);

type Handler = Rc<dyn Fn(&mut Window, &mut App) + 'static>;

/// One command in a [`Menu`].
#[derive(Clone)]
pub struct MenuEntry {
    label: SharedString,
    shortcut: Option<SharedString>,
    disabled: bool,
    destructive: bool,
    checked: Option<bool>,
    handler: Handler,
}

impl MenuEntry {
    /// A command labelled `label` that runs `handler` after the menu closes.
    pub fn new(
        label: impl Into<SharedString>,
        handler: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            label: label.into(),
            shortcut: None,
            disabled: false,
            destructive: false,
            checked: None,
            handler: Rc::new(handler),
        }
    }

    /// Shows the command's shortcut on the right, written like "Ctrl+Shift+P".
    #[must_use]
    pub fn shortcut(mut self, shortcut: impl Into<SharedString>) -> Self {
        self.shortcut = Some(shortcut.into());
        self
    }

    /// Greys the command out; it cannot be highlighted from the keyboard or run.
    #[must_use]
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Draws the command in `danger`. Destructive commands go in the menu's last section.
    #[must_use]
    pub fn destructive(mut self) -> Self {
        self.destructive = true;
        self
    }

    /// Makes the command a toggle, with a check mark while `checked`.
    #[must_use]
    pub fn checked(mut self, checked: bool) -> Self {
        self.checked = Some(checked);
        self
    }

    /// The command's label.
    pub fn label(&self) -> &SharedString {
        &self.label
    }

    /// Whether the command can run: it is not greyed out.
    pub fn is_enabled(&self) -> bool {
        !self.disabled
    }

    /// Whether the command is drawn as destructive, and so belongs in the last section.
    pub fn is_destructive(&self) -> bool {
        self.destructive
    }

    fn label_matches(&self, prefix: &str) -> bool {
        self.label.to_lowercase().starts_with(prefix)
    }
}

impl fmt::Debug for MenuEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MenuEntry")
            .field("label", &self.label)
            .field("shortcut", &self.shortcut)
            .field("disabled", &self.disabled)
            .field("destructive", &self.destructive)
            .field("checked", &self.checked)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug)]
enum MenuItem {
    Entry(MenuEntry),
    Separator,
}

impl MenuItem {
    fn enabled_entry(&self) -> Option<&MenuEntry> {
        match self {
            Self::Entry(entry) if !entry.disabled => Some(entry),
            _ => None,
        }
    }
}

/// A menu of commands: 28 px items with right-aligned shortcuts, separators, an optional
/// check column for toggles, and a highlight that follows both the pointer and the keyboard.
///
/// Create it with [`Menu::build`], show it in a `PopoverAnchor` or with `popover_at`, and
/// drop it when it emits [`DismissEvent`]. It closes on Esc, on a click outside, and after
/// running a command; closing returns focus to whatever had it before the menu opened.
///
/// Keyboard: ↑/↓, Home/End, Page Up/Down, Enter, Esc, and type-ahead on item labels.
/// Items run on mouse-up, so a press on the trigger can be dragged onto an item.
pub struct Menu {
    focus_handle: FocusHandle,
    items: Vec<MenuItem>,
    highlighted: Option<usize>,
    typeahead: String,
    typed_at: Option<Instant>,
    restore_focus: Option<FocusHandle>,
    dismissed: bool,
    highlight_checked: bool,
}

impl Menu {
    /// Creates a menu filled by `build`, focuses it and remembers what had focus. A menu
    /// opened from the keyboard starts with its first command highlighted; one built with
    /// [`Menu::highlight_checked`] starts on its checked entry.
    pub fn build(
        window: &mut Window,
        cx: &mut App,
        build: impl FnOnce(Self) -> Self,
    ) -> Entity<Self> {
        let restore_focus = window.focused(cx);
        let from_keyboard = window.last_input_was_keyboard();
        let menu = cx.new(|cx| {
            let mut menu = build(Self {
                focus_handle: cx.focus_handle(),
                items: Vec::new(),
                highlighted: None,
                typeahead: String::new(),
                typed_at: None,
                restore_focus,
                dismissed: false,
                highlight_checked: false,
            });
            let checked = menu
                .highlight_checked
                .then(|| {
                    menu.items.iter().position(|item| {
                        item.enabled_entry()
                            .is_some_and(|entry| entry.checked == Some(true))
                    })
                })
                .flatten();
            if checked.is_some() {
                menu.highlighted = checked;
            } else if from_keyboard {
                menu.highlighted = menu.step(None, true);
            }
            menu
        });
        let focus = menu.read(cx).focus_handle.clone();
        window.focus(&focus, cx);
        menu
    }

    /// Adds a command.
    #[must_use]
    pub fn entry(mut self, entry: MenuEntry) -> Self {
        self.items.push(MenuItem::Entry(entry));
        self
    }

    /// Starts with the checked entry highlighted, as a select's list does, so Enter keeps the
    /// current choice and the arrows move from it.
    #[must_use]
    pub fn highlight_checked(mut self) -> Self {
        self.highlight_checked = true;
        self
    }

    /// Adds a separator between sections.
    #[must_use]
    pub fn separator(mut self) -> Self {
        self.items.push(MenuItem::Separator);
        self
    }

    /// The menu's commands in order, separators left out.
    pub fn entries(&self) -> impl Iterator<Item = &MenuEntry> {
        self.items.iter().filter_map(|item| match item {
            MenuItem::Entry(entry) => Some(entry),
            MenuItem::Separator => None,
        })
    }

    /// The label of the highlighted command, if any.
    pub fn highlighted_label(&self) -> Option<SharedString> {
        match self.items.get(self.highlighted?)? {
            MenuItem::Entry(entry) => Some(entry.label.clone()),
            MenuItem::Separator => None,
        }
    }

    /// Closes the menu: returns focus and emits [`DismissEvent`]. Closing twice does nothing.
    pub fn dismiss(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.dismissed {
            return;
        }
        self.dismissed = true;
        if let Some(focus) = self.restore_focus.take() {
            window.focus(&focus, cx);
        }
        cx.emit(DismissEvent);
    }

    /// The next enabled command after `from` (or before it when `forward` is false),
    /// wrapping around; the first (or last) enabled command when nothing is highlighted.
    fn step(&self, from: Option<usize>, forward: bool) -> Option<usize> {
        let count = self.items.len();
        if count == 0 {
            return None;
        }
        let start = match (from, forward) {
            (Some(index), true) => index + 1,
            (Some(index), false) => index + count - 1,
            (None, true) => 0,
            (None, false) => count - 1,
        };
        (0..count)
            .map(|offset| {
                if forward {
                    (start + offset) % count
                } else {
                    (start + count - offset) % count
                }
            })
            .find(|&index| {
                self.items
                    .get(index)
                    .and_then(MenuItem::enabled_entry)
                    .is_some()
            })
    }

    /// Highlights `index` after an arrow key or the pointer, which ends any type-ahead.
    fn navigate(&mut self, index: Option<usize>, cx: &mut Context<'_, Self>) {
        self.typeahead.clear();
        self.highlight(index, cx);
    }

    fn highlight(&mut self, index: Option<usize>, cx: &mut Context<'_, Self>) {
        if self.highlighted != index {
            self.highlighted = index;
            cx.notify();
        }
    }

    fn select_next(
        &mut self,
        _: &menu_actions::SelectNext,
        _: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let next = self.step(self.highlighted, true);
        self.navigate(next, cx);
    }

    fn select_previous(
        &mut self,
        _: &menu_actions::SelectPrevious,
        _: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let previous = self.step(self.highlighted, false);
        self.navigate(previous, cx);
    }

    fn select_first(
        &mut self,
        _: &menu_actions::SelectFirst,
        _: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let first = self.step(None, true);
        self.navigate(first, cx);
    }

    fn select_last(
        &mut self,
        _: &menu_actions::SelectLast,
        _: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let last = self.step(None, false);
        self.navigate(last, cx);
    }

    fn confirm(
        &mut self,
        _: &menu_actions::Confirm,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if let Some(index) = self.highlighted {
            self.activate(index, window, cx);
        }
    }

    fn cancel(
        &mut self,
        _: &menu_actions::Cancel,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.dismiss(window, cx);
    }

    /// Runs the command at `index` after closing the menu, so a command that opens a dialog
    /// or moves focus is not undone by the menu returning focus afterwards.
    fn activate(&mut self, index: usize, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(entry) = self.items.get(index).and_then(MenuItem::enabled_entry) else {
            return;
        };
        let handler = entry.handler.clone();
        self.dismiss(window, cx);
        handler(window, cx);
    }

    /// Type-ahead: printable keys extend a prefix and highlight the next matching command.
    fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<'_, Self>) {
        let keystroke = &event.keystroke;
        if keystroke.modifiers.control || keystroke.modifiers.alt || keystroke.modifiers.platform {
            return;
        }
        let Some(typed) = keystroke.key_char.as_deref().filter(|typed| {
            !typed.is_empty()
                && typed
                    .chars()
                    .all(|ch| !ch.is_control() && !ch.is_whitespace())
        }) else {
            return;
        };
        let now = Instant::now();
        if self
            .typed_at
            .is_none_or(|at| now.saturating_duration_since(at) > TYPEAHEAD_RESET)
        {
            self.typeahead.clear();
        }
        self.typed_at = Some(now);
        self.typeahead.push_str(&typed.to_lowercase());

        // Repeating one letter ("r", "r") cycles through the commands starting with it; a
        // longer prefix ("re") may still match the current command, so it searches from there.
        let mut letters = self.typeahead.chars();
        let first = letters.next();
        let query = match first {
            Some(letter) if letters.all(|other| other == letter) => letter.to_string(),
            _ => self.typeahead.clone(),
        };
        let count = self.items.len();
        let start = match self.highlighted {
            Some(index) if query.chars().count() > 1 => index,
            Some(index) => index + 1,
            None => 0,
        };
        let found = (0..count)
            .map(|offset| (start + offset) % count)
            .find(|&index| {
                self.items
                    .get(index)
                    .and_then(MenuItem::enabled_entry)
                    .is_some_and(|entry| entry.label_matches(&query))
            });
        if found.is_some() {
            self.highlight(found, cx);
        }
        cx.stop_propagation();
    }
}

impl fmt::Debug for Menu {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Menu")
            .field("items", &self.items)
            .field("highlighted", &self.highlighted)
            .finish_non_exhaustive()
    }
}

impl EventEmitter<DismissEvent> for Menu {}

impl Focusable for Menu {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for Menu {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let type_md = theme.typography.md();
        let type_sm = theme.typography.sm();
        let has_checks = self.items.iter().any(|item| {
            matches!(
                item,
                MenuItem::Entry(MenuEntry {
                    checked: Some(_),
                    ..
                })
            )
        });

        let items = self
            .items
            .iter()
            .enumerate()
            .map(|(index, item)| match item {
                MenuItem::Separator => div()
                    .flex_none()
                    .my_1()
                    .mx_neg_1()
                    .h(metrics::HAIRLINE)
                    .bg(colors.border_subtle)
                    .into_any_element(),
                MenuItem::Entry(entry) => {
                    let text = if entry.disabled {
                        colors.text_disabled
                    } else if entry.destructive {
                        colors.danger
                    } else {
                        colors.text_primary
                    };
                    div()
                        .id(index)
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap_2()
                        .h(cx.theme().list_row_height())
                        .px_2()
                        .rounded(metrics::RADIUS_SM)
                        .type_style(type_md)
                        .text_color(text)
                        .when(self.highlighted == Some(index), |row| {
                            row.bg(colors.accent_subtle_raised)
                        })
                        .when(!entry.disabled, |row| {
                            row.on_mouse_move(cx.listener(move |menu, _, _, cx| {
                                menu.navigate(Some(index), cx);
                            }))
                            .on_mouse_up(
                                MouseButton::Left,
                                cx.listener(move |menu, _, window, cx| {
                                    menu.activate(index, window, cx);
                                }),
                            )
                        })
                        .when(has_checks, |row| {
                            row.child(div().flex_none().size(metrics::ICON_MD).when(
                                entry.checked == Some(true),
                                |column| {
                                    column
                                        .child(Icon::new(IconName::Check).color(colors.icon_strong))
                                },
                            ))
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .child(entry.label.clone()),
                        )
                        .children(entry.shortcut.clone().map(|shortcut| {
                            div()
                                .flex_none()
                                .pl_4()
                                .type_style(type_sm)
                                .text_color(if entry.disabled {
                                    colors.text_disabled
                                } else {
                                    colors.text_secondary
                                })
                                .child(shortcut)
                        }))
                        .into_any_element()
                }
            });

        div()
            .key_context("Menu")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::select_previous))
            .on_action(cx.listener(Self::select_first))
            .on_action(cx.listener(Self::select_last))
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::cancel))
            .on_key_down(cx.listener(Self::on_key_down))
            .on_mouse_down_out(cx.listener(|menu, _, window, cx| menu.dismiss(window, cx)))
            .child(
                PopoverSurface::new()
                    .min_w(metrics::MENU_MIN_WIDTH)
                    .max_w(metrics::MENU_MAX_WIDTH)
                    .children(items),
            )
    }
}
