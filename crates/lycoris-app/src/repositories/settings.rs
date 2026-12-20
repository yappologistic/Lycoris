//! Repository settings: a sheet for one repository, from the repository switcher's
//! context menu and the palette ("Repository settings…").
//!
//! # Tabs
//!
//! - **Remotes** ([`RemotesTab`]): list, add, rename, change the URL, remove. A URL is
//!   checked with `git ls-remote --heads` before it is saved, inside the job that saves it.
//! - **Identity** ([`IdentityTab`]): the name and email commits here get and which
//!   configuration file each comes from; an override for this repository only; and "Use
//!   @login's identity", which writes the bound account's name and noreply
//!   address as this repository's own and does nothing until it is clicked.
//! - **Account and editor** ([`GeneralTab`]): the GitHub account the repository uses, and
//!   the editor "Open in editor" starts for it instead of the app-wide one.
//! - **Submodules** ([`SubmodulesTab`]): each submodule's recorded and checked-out
//!   commit, with the one action its state calls for and the rest in a menu.
//!
//! The ignored-files editor is not built (the package's cut line).
//!
//! # Keyboard
//!
//! Enter saves the tab shown, as its primary button does ([`RepositorySettings::confirm`]):
//! the remote form, the identity, or the editor. The Submodules tab has nothing to save.
//!
//! # Speed
//!
//! The sheet opens from memory: the remotes and the account are in the snapshot and the
//! workspace. What needs git or the database (config origins, submodules, the editor
//! override) is read in the background and fills in, and every write is a job; nothing here
//! waits on the UI thread.

mod general;
mod identity;
mod remotes;
mod submodules;

use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, Styled as _, WeakEntity, Window, div,
};
use lycoris_state::RepositoryModel;
use lycoris_store::RepoId;
use lycoris_theme::ActiveTheme as _;
use lycoris_ui::{Button, Dialog, DialogWidth, StyledExt as _, Tabs};

use crate::navigation::in_main_window;
use crate::shell::{close_dialog, dialog_handler};
use crate::{AppState, Shell};

pub use general::GeneralTab;
pub use identity::{IdentityTab, origin_line};
pub use remotes::RemotesTab;
pub use submodules::{SubmoduleCommand, SubmoduleRow, SubmodulesTab};

/// Opens the settings of repository `id`, if it is listed.
pub fn open(id: RepoId, cx: &mut App) {
    let workspace = AppState::global(cx).workspace.read(cx);
    let Some(model) = workspace.repository(id, cx).cloned() else {
        return;
    };
    let name = workspace.display_name(model.read(cx));
    in_main_window(cx, move |window, cx| {
        Shell::open_dialog(window, cx, |window, cx| {
            RepositorySettings::new(model, name, window, cx)
        });
    });
}

/// The sheet's tabs, in the order shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsTab {
    /// Remotes.
    Remotes,
    /// Commit identity.
    Identity,
    /// The GitHub account and the editor override.
    General,
    /// Submodules.
    Submodules,
}

impl SettingsTab {
    const ALL: [SettingsTab; 4] = [
        SettingsTab::Remotes,
        SettingsTab::Identity,
        SettingsTab::General,
        SettingsTab::Submodules,
    ];

    fn label(self) -> &'static str {
        match self {
            SettingsTab::Remotes => "Remotes",
            SettingsTab::Identity => "Identity",
            SettingsTab::General => "Account and editor",
            SettingsTab::Submodules => "Submodules",
        }
    }
}

/// The repository settings sheet.
pub struct RepositorySettings {
    focus_handle: FocusHandle,
    name: SharedString,
    tab: SettingsTab,
    remotes: Entity<RemotesTab>,
    identity: Entity<IdentityTab>,
    general: Entity<GeneralTab>,
    submodules: Entity<SubmodulesTab>,
}

impl std::fmt::Debug for RepositorySettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RepositorySettings")
            .field("name", &self.name)
            .field("tab", &self.tab)
            .finish_non_exhaustive()
    }
}

impl RepositorySettings {
    fn new(
        model: Entity<RepositoryModel>,
        name: SharedString,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        RepositorySettings {
            focus_handle: cx.focus_handle(),
            name,
            tab: SettingsTab::Remotes,
            remotes: cx.new(|cx| RemotesTab::new(model.clone(), window, cx)),
            identity: cx.new(|cx| IdentityTab::new(model.clone(), window, cx)),
            general: cx.new(|cx| GeneralTab::new(model.clone(), window, cx)),
            submodules: cx.new(|cx| SubmodulesTab::new(model, cx)),
        }
    }

    /// The tab shown.
    pub fn tab(&self) -> SettingsTab {
        self.tab
    }

    /// Shows `tab`.
    pub fn show(&mut self, tab: SettingsTab, cx: &mut Context<'_, Self>) {
        self.tab = tab;
        cx.notify();
    }

    /// Saves the tab shown, as its primary button does. This is what Enter runs.
    pub fn confirm(&mut self, cx: &mut Context<'_, Self>) {
        match self.tab {
            SettingsTab::Remotes => self.remotes.update(cx, |tab, cx| tab.save(false, cx)),
            SettingsTab::Identity => self.identity.update(cx, IdentityTab::save),
            SettingsTab::General => self.general.update(cx, GeneralTab::save_editor),
            SettingsTab::Submodules => {}
        }
    }

    /// The Remotes tab.
    pub fn remotes(&self) -> &Entity<RemotesTab> {
        &self.remotes
    }

    /// The Identity tab.
    pub fn identity(&self) -> &Entity<IdentityTab> {
        &self.identity
    }

    /// The "Account and editor" tab.
    pub fn general(&self) -> &Entity<GeneralTab> {
        &self.general
    }

    /// The Submodules tab.
    pub fn submodules(&self) -> &Entity<SubmodulesTab> {
        &self.submodules
    }
}

impl Focusable for RepositorySettings {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for RepositorySettings {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let this: WeakEntity<Self> = cx.entity().downgrade();
        let selected = SettingsTab::ALL
            .iter()
            .position(|tab| *tab == self.tab)
            .unwrap_or(0);
        let mut tabs = Tabs::new("repository-settings-tabs").selected(selected);
        for tab in SettingsTab::ALL {
            tabs = tabs.tab(tab.label(), None);
        }
        let tabs = tabs.on_select(move |index, _, cx| {
            let Some(tab) = SettingsTab::ALL.get(index).copied() else {
                return;
            };
            // A sheet that is gone has no tab to show.
            let _ = this.update(cx, |this, cx| this.show(tab, cx));
        });
        let body = match self.tab {
            SettingsTab::Remotes => self.remotes.clone().into_any_element(),
            SettingsTab::Identity => self.identity.clone().into_any_element(),
            SettingsTab::General => self.general.clone().into_any_element(),
            SettingsTab::Submodules => self.submodules.clone().into_any_element(),
        };
        Dialog::new("repository-settings", format!("Settings for {}", self.name))
            .width(DialogWidth::Lg)
            .on_confirm(dialog_handler(cx, |this, _, cx| this.confirm(cx)))
            .on_cancel(close_dialog)
            .child(
                div()
                    .track_focus(&self.focus_handle)
                    .debug_selector(|| "repository-settings".into())
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(tabs)
                    .child(body),
            )
            .footer(
                Button::new("repository-settings-close", "Close")
                    .ghost()
                    .on_click(|_, window, cx| close_dialog(window, cx)),
            )
    }
}

/// A field's caption.
fn caption(text: impl Into<SharedString>, cx: &App) -> gpui::Div {
    let theme = cx.theme();
    div()
        .type_style(theme.typography.sm())
        .text_color(theme.colors.text_secondary)
        .child(text.into())
}

/// A line of quiet explanatory text.
fn note(text: impl Into<SharedString>, cx: &App) -> gpui::Div {
    let theme = cx.theme();
    div()
        .type_style(theme.typography.sm())
        .text_color(theme.colors.text_tertiary)
        .child(text.into())
}

/// A line saying what went wrong.
fn problem(text: impl Into<SharedString>, cx: &App) -> gpui::Div {
    let theme = cx.theme();
    div()
        .type_style(theme.typography.sm())
        .text_color(theme.colors.danger)
        .child(text.into())
}
