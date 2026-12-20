//! The branch switcher: the title-bar button and its
//! popover, opened with Ctrl+B (`branches::Switch`).
//!
//! The popover lists branches in the sections of [`crate::screens::branches::sections`], the
//! repository's open pull requests (Enter opens one, Ctrl+Enter checks it out) and tags in
//! further tabs; typing filters, Enter switches, and a name that matches nothing
//! offers "Create branch “x” from main". Checking out a remote branch creates the local
//! branch that tracks it. With uncommitted changes the popover asks in place (bring, stash
//! or cancel) unless `behaviour.on_switch_with_changes` decides, and lists the files when git
//! refuses to bring them.

mod actions;
mod button;
mod popover;
mod recent;

use gpui::{App, AppContext as _, Entity, Global, WeakEntity, Window};

pub(crate) use actions::{Checkout, CheckoutPullRequest, NextTab};

use crate::navigation::in_main_window;
use crate::screens::branches::actions::Switch;
use crate::shell::{Shell, TitlebarSlot};
use button::SwitcherButton;

/// The main window's switcher button, for Ctrl+B.
struct Installed(WeakEntity<SwitcherButton>);

impl Global for Installed {}

/// Puts the button into every main window's title bar and registers Ctrl+B.
pub(crate) fn init(cx: &mut App) {
    cx.on_action(|_: &Switch, cx| {
        let Some(button) = cx
            .try_global::<Installed>()
            .and_then(|installed| installed.0.upgrade())
        else {
            return;
        };
        in_main_window(cx, move |window, cx| {
            button.update(cx, |button, cx| button.toggle(window, cx));
        });
    });
    cx.observe_new(|shell: &mut Shell, window: Option<&mut Window>, cx| {
        let Some(window) = window else {
            return;
        };
        let button: Entity<SwitcherButton> = cx.new(|cx| SwitcherButton::new(window, cx));
        cx.set_global(Installed(button.downgrade()));
        shell.set_titlebar_slot(TitlebarSlot::BranchSwitcher, Some(button.into()), cx);
    })
    .detach();
}
