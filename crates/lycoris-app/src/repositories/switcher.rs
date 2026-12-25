//! The title bar's repository control in
//! [`TitlebarSlot::RepositorySwitcher`]: the switcher once a repository is listed, "Add
//! repository" before that.
//!
//! The switcher shows `owner /` in tertiary text, the name, and `chevrons-up-down`, 208 wide
//! so it lines up with the sidebar; it opens the [`SwitcherPopover`]. "Add repository" opens
//! a menu with the three ways to add one ([`names`](super::names)).

use gpui::{
    App, AppContext as _, Context, DismissEvent, Entity, Focusable as _, Global,
    InteractiveElement as _, IntoElement, MouseButton, ParentElement as _, Render, SharedString,
    Styled as _, Subscription, WeakEntity, Window, div, prelude::FluentBuilder as _,
};
use lycoris_assets::IconName;
use lycoris_state::{WorkspaceEvent, github_remote};
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::{
    HoverFill as _, Icon, Interaction, Menu, MenuEntry, PopoverAnchor, StyledExt as _,
    ToolbarButton,
};

use super::switcher_popover::SwitcherPopover;
use super::{add, clone_dialog, create_dialog, names};
use crate::navigation::in_main_window;
use crate::{AppState, Shell, TitlebarSlot, keymap};

/// The switcher of the main window, for [`toggle`].
struct MainSwitcher(WeakEntity<RepositorySwitcher>);

impl Global for MainSwitcher {}

/// Puts the switcher into `shell`'s title bar.
pub(crate) fn install(shell: &mut Shell, window: &mut Window, cx: &mut Context<'_, Shell>) {
    let switcher = cx.new(|cx| RepositorySwitcher::new(window, cx));
    cx.set_global(MainSwitcher(switcher.downgrade()));
    shell.set_titlebar_slot(TitlebarSlot::RepositorySwitcher, Some(switcher.into()), cx);
}

/// The main window's title-bar switcher, once the window is open.
pub fn main_switcher(cx: &App) -> Option<Entity<RepositorySwitcher>> {
    cx.try_global::<MainSwitcher>()
        .and_then(|switcher| switcher.0.upgrade())
}

/// Opens or closes the switcher's popover (Ctrl+T); with no repository listed, opens the
/// "Add repository" menu.
pub(crate) fn toggle(cx: &mut App) {
    let Some(switcher) = cx
        .try_global::<MainSwitcher>()
        .and_then(|switcher| switcher.0.upgrade())
    else {
        return;
    };
    in_main_window(cx, move |window, cx| {
        switcher.update(cx, |switcher, cx| switcher.toggle(window, cx));
    });
}

/// The title-bar control.
pub struct RepositorySwitcher {
    popover: Option<Entity<SwitcherPopover>>,
    menu: Option<Entity<Menu>>,
    _subscriptions: Vec<Subscription>,
}

impl std::fmt::Debug for RepositorySwitcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RepositorySwitcher")
            .field("open", &self.popover.is_some())
            .field("menu", &self.menu.is_some())
            .finish_non_exhaustive()
    }
}

impl RepositorySwitcher {
    fn new(window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let workspace = AppState::global(cx).workspace.clone();
        let subscriptions = vec![
            cx.subscribe_in(&workspace, window, |switcher, workspace, event, _, cx| {
                if matches!(event, WorkspaceEvent::RepositoriesChanged)
                    && !workspace.read(cx).repositories().is_empty()
                {
                    switcher.menu = None;
                }
                cx.notify();
            }),
            // The button follows the active repository's name and remote.
            cx.observe(&workspace, |_, _, cx| cx.notify()),
        ];
        RepositorySwitcher {
            popover: None,
            menu: None,
            _subscriptions: subscriptions,
        }
    }

    /// Whether the popover is open.
    pub fn is_open(&self) -> bool {
        self.popover.is_some()
    }

    /// The open popover.
    pub fn popover(&self) -> Option<&Entity<SwitcherPopover>> {
        self.popover.as_ref()
    }

    /// Opens or closes the popover, or the "Add repository" menu while none is listed.
    pub fn toggle(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if AppState::global(cx)
            .workspace
            .read(cx)
            .repositories()
            .is_empty()
        {
            if self.menu.take().is_none() {
                self.open_add_menu(window, cx);
            }
            cx.notify();
            return;
        }
        if let Some(popover) = self.popover.take() {
            popover.update(cx, |popover, cx| popover.dismiss(window, cx));
            cx.notify();
            return;
        }
        let popover = cx.new(|cx| SwitcherPopover::new(window, cx));
        cx.subscribe(&popover, |switcher, _, _: &DismissEvent, cx| {
            switcher.popover = None;
            cx.notify();
        })
        .detach();
        let filter = popover.focus_handle(cx);
        filter.focus(window, cx);
        self.popover = Some(popover);
        cx.notify();
    }

    fn open_add_menu(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let shortcut = |action: &dyn gpui::Action, window: &Window, cx: &App| {
            keymap::shown_binding(action, None, window, cx)
                .map(|binding| SharedString::from(keymap::keycap_labels(&binding).join("+")))
        };
        let shortcuts = [
            shortcut(&super::Clone, window, cx),
            shortcut(&super::AddLocal, window, cx),
            shortcut(&super::Create, window, cx),
        ];
        let menu = Menu::build(window, cx, move |menu| {
            let [clone, add_local, create] = shortcuts;
            let with = |entry: MenuEntry, shortcut: Option<SharedString>| match shortcut {
                Some(shortcut) => entry.shortcut(shortcut),
                None => entry,
            };
            menu.entry(with(
                MenuEntry::new(names::CLONE, |_, cx| clone_dialog::open(cx)),
                clone,
            ))
            .entry(with(
                MenuEntry::new(names::ADD_LOCAL, |_, cx| add::add_local(cx)),
                add_local,
            ))
            .entry(with(
                MenuEntry::new(names::CREATE, |_, cx| create_dialog::open(cx)),
                create,
            ))
        });
        cx.subscribe(&menu, |switcher, _, _: &DismissEvent, cx| {
            switcher.menu = None;
            cx.notify();
        })
        .detach();
        self.menu = Some(menu);
    }

    fn render_add(&self, cx: &mut Context<'_, Self>) -> gpui::AnyElement {
        let button = ToolbarButton::new("add-repository", "Add repository")
            .icon(IconName::Plus)
            .interaction(self.menu.is_some().then_some(Interaction::Pressed))
            .on_click(cx.listener(|switcher, _, window, cx| switcher.toggle(window, cx)));
        div()
            .debug_selector(|| "add-repository".into())
            .child(PopoverAnchor::new(button).popover(self.menu.clone()))
            .into_any_element()
    }
}

impl Render for RepositorySwitcher {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let workspace = AppState::global(cx).workspace.read(cx);
        if workspace.repositories().is_empty() {
            return self.render_add(cx);
        }
        let active = workspace.active(cx).map(|model| {
            let model = model.read(cx);
            let owner = model
                .snapshot()
                .and_then(|snapshot| github_remote(&snapshot.remotes))
                .map(|remote| SharedString::from(remote.owner));
            (owner, workspace.display_name(model))
        });
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = &theme.typography;
        let open = self.popover.is_some();
        let (owner, name) = active.unwrap_or((None, "Choose a repository".into()));
        let on_press = cx.listener(|switcher, _: &gpui::MouseDownEvent, window, cx| {
            cx.stop_propagation();
            switcher.toggle(window, cx);
        });
        let trigger = div()
            .id("repository-switcher")
            .debug_selector(|| "repository-switcher".into())
            .flex()
            .items_center()
            .gap_1()
            .w(metrics::REPO_SWITCHER_WIDTH)
            .h(metrics::CONTROL_HEIGHT)
            .px_2()
            .rounded(metrics::RADIUS_MD)
            .when(open, |trigger| trigger.bg(colors.pressed))
            .hover_fill(colors.hover_app)
            .children(owner.map(|owner| {
                div()
                    .flex_none()
                    .type_style(typography.md())
                    .text_color(colors.text_tertiary)
                    .child(format!("{owner} /"))
            }))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .type_style(typography.md_medium())
                    .text_color(colors.text_primary)
                    .child(name),
            )
            .child(
                Icon::new(IconName::ChevronsUpDown)
                    .size(metrics::ICON_SM)
                    .color(colors.text_tertiary),
            )
            // Toggles on press: the open popover closes itself on a press outside it only
            // after this handler, so a click handler would reopen it.
            .on_mouse_down(MouseButton::Left, on_press);
        PopoverAnchor::new(trigger)
            .popover(self.popover.clone())
            .into_any_element()
    }
}
