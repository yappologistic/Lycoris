//! The branch switcher's title-bar button: `git-branch`, the current branch (or
//! the short commit id when detached), a chevron; it opens the popover.

use bstr::BString;
use gpui::{
    AppContext as _, Context, Entity, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Task,
    Window, div, prelude::FluentBuilder as _,
};
use lycoris_assets::IconName;
use lycoris_git::Head;
use lycoris_state::{RefreshScope, RepoSnapshot};
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::{Icon, PopoverAnchor, StyledExt as _, Tooltip};

use super::popover::SwitcherPopover;
use super::recent;
use crate::active_repository::ActiveRepository;
use crate::diff_pane::shortcut_text;
use crate::screens::branches::actions::Switch;
use crate::sync::verb::{MissingUpstream, current_branch};

/// The button, and the popover while it is open.
pub(crate) struct SwitcherButton {
    repository: ActiveRepository,
    popover: Option<Entity<SwitcherPopover>>,
    /// Keeps the popover's recent branches current while it is closed (latest wins).
    recent: Option<Task<Vec<BString>>>,
}

impl SwitcherButton {
    /// Creates the button for the main window.
    pub(crate) fn new(window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let scope = RefreshScope::HEAD | RefreshScope::BRANCHES;
        let repository = ActiveRepository::new(scope, window, cx, |this: &mut Self, _, cx| {
            this.refresh_recent(cx);
            cx.notify();
        });
        let mut button = SwitcherButton {
            repository,
            popover: None,
            recent: None,
        };
        button.refresh_recent(cx);
        button
    }

    /// Reads the active repository's recent branches into the switcher's cache.
    fn refresh_recent(&mut self, cx: &mut Context<'_, Self>) {
        self.recent = self
            .repository
            .model(cx)
            .cloned()
            .map(|model| recent::refresh(&model, cx));
    }

    /// Opens the popover, or closes it when it is open (Ctrl+B).
    pub(crate) fn toggle(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.popover.take().is_some() {
            cx.notify();
            return;
        }
        if self.repository.snapshot(cx).is_none() {
            return;
        }
        let popover = cx.new(|cx| SwitcherPopover::new(window, cx));
        cx.subscribe(&popover, |this, _, _: &gpui::DismissEvent, cx| {
            this.popover = None;
            cx.notify();
        })
        .detach();
        self.popover = Some(popover);
        cx.notify();
    }
}

/// The button text: the branch, or the short commit id when detached.
pub(crate) fn head_label(head: &Head) -> SharedString {
    match head {
        Head::Branch { name, .. } | Head::Unborn { name } => name.to_string().into(),
        Head::Detached { oid } => oid.to_string().chars().take(7).collect::<String>().into(),
    }
}

/// The tooltip: the switch shortcut, and the upstream when the branch has none, was never
/// published or lost it ([`MissingUpstream`]).
fn tooltip(snapshot: &RepoSnapshot) -> SharedString {
    let upstream = snapshot
        .head
        .branch_name()
        .and_then(|name| current_branch(&snapshot.branches, name))
        .map_or("", |branch| {
            let missing = branch.upstream.as_ref().map(|upstream| {
                MissingUpstream::of(upstream, &snapshot.branches, &snapshot.remotes)
            });
            match missing {
                None => " (no upstream)",
                Some(Some(MissingUpstream::NotPublished)) => " (not published yet)",
                Some(Some(MissingUpstream::Gone)) => " (upstream gone)",
                Some(None) => "",
            }
        });
    match &snapshot.head {
        Head::Detached { .. } => "Switch branch (not on a branch)".into(),
        _ => format!("Switch branch{upstream}").into(),
    }
}

impl Render for SwitcherButton {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let Some(snapshot) = self.repository.snapshot(cx) else {
            return div().into_any_element();
        };
        let shortcut = window
            .focused(cx)
            .and_then(|focus| shortcut_text(&Switch, &focus, window, cx));
        let theme = cx.theme();
        let colors = theme.colors;
        let button = div()
            .id("branch-switcher-button")
            .debug_selector(|| "branch-switcher-button".into())
            .flex()
            .items_center()
            .gap_1p5()
            .h(metrics::CONTROL_HEIGHT)
            // The title bar's sides never shrink below their content: a long branch name
            // ends in an ellipsis here instead of pushing the controls out of the window.
            .max_w(metrics::BRANCH_BUTTON_MAX_WIDTH)
            .px_2()
            .rounded(metrics::RADIUS_MD)
            .type_style(theme.typography.md_medium())
            .text_color(colors.text_primary)
            .cursor_pointer()
            .hover(move |style| style.bg(colors.hover_app))
            .tooltip(Tooltip::builder(tooltip(&snapshot), shortcut))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &gpui::MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.toggle(window, cx);
                }),
            )
            .child(
                Icon::new(IconName::GitBranch)
                    .size(metrics::ICON_MD)
                    .color(colors.icon_default),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    // A detached HEAD is named by its SHA, which is code.
                    .when(matches!(snapshot.head, Head::Detached { .. }), |label| {
                        label
                            .font_family(theme.typography.code_family.clone())
                            .type_style(theme.typography.code_sm())
                    })
                    .child(head_label(&snapshot.head)),
            )
            .child(
                Icon::new(IconName::ChevronDown)
                    .size(metrics::ICON_SM)
                    .color(colors.icon_default),
            );
        PopoverAnchor::new(button)
            .popover(self.popover.clone())
            .into_any_element()
    }
}
