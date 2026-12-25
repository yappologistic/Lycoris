//! The sidebar's account row and its popover ("account row (16 px avatar, login, host
//! in `text.tertiary`)").
//!
//! The row shows the account the active repository uses: the one it is bound to, else its
//! host's default (the first signed in there), else the first account. With no account there
//! is no row (the first-run screen, Settings and the palette offer the sign-in). A press, or [`ToggleAccountMenu`](super::ToggleAccountMenu)
//! (`Ctrl+Alt+U`), opens a menu:
//!
//! - every account, login with its host, the shown one checked: choosing one binds the active
//!   repository to it (`binding::bind_active_repository`); disabled without an active
//!   repository, and for a signed-out account;
//! - "Add account…": the sign-in dialog (github.com or a GitHub Enterprise Server host);
//! - "Sign out of `<login>`" for the shown account, last and in `danger`.
//!
//! # Speed
//!
//! The menu is built from the session in memory in the press handler, so it draws in the
//! frame after the press; avatars come from the image loader's disk cache (`AvatarClient`).
//! The row asks for a frame only when what it shows changes (the account, its avatar or its
//! status): the session's account events, the workspace and the active repository's snapshots
//! are checked against the account last shown, so an idle refresh, a file-watcher event or a
//! poll draws nothing ([`AccountRow::frames_drawn`] counts its frames).
//!
//! # Threading
//!
//! UI thread only; no I/O.

use std::cell::Cell;

use gpui::{
    App, AppContext as _, Context, DismissEvent, Entity, Global, InteractiveElement as _,
    IntoElement, MouseButton, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, div,
    prelude::FluentBuilder as _,
};
use lycoris_state::{Account, AccountStatus, RepositoryEvent, SessionEvent, github_remote};
use lycoris_store::AccountKey;
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::{
    Avatar, AvatarSize, HoverFill as _, Menu, MenuEntry, PopoverAnchor, StyledExt as _, Tooltip,
};

use crate::navigation::in_main_window;
use crate::{AppState, SidebarMode};

/// The user-visible name of [`ToggleAccountMenu`], in the palette and the row's tooltip.
pub(crate) const SWITCH_ACCOUNT: &str = "Switch account";

/// Keeps the row alive for the app's lifetime.
struct MainAccountRow(Entity<AccountRow>);

impl Global for MainAccountRow {}

/// Creates the row. Call once, after the app state exists.
pub(crate) fn init(cx: &mut App) {
    let row = cx.new(AccountRow::new);
    cx.set_global(MainAccountRow(row));
}

/// The row, for the sidebar's account slot: `None` while no account is known (first run,
/// Settings and the palette offer the sign-in then).
pub fn account_row(cx: &App) -> Option<Entity<AccountRow>> {
    if AppState::global(cx).session.read(cx).accounts().is_empty() {
        return None;
    }
    cx.try_global::<MainAccountRow>().map(|row| row.0.clone())
}

/// Opens or closes the account menu in the main window
/// ([`ToggleAccountMenu`](super::ToggleAccountMenu)).
pub(crate) fn toggle(cx: &mut App) {
    let Some(row) = account_row(cx) else {
        return;
    };
    in_main_window(cx, move |window, cx| {
        row.update(cx, |row, cx| row.toggle(window, cx));
    });
}

/// The sidebar's account row and its menu.
pub struct AccountRow {
    menu: Option<Entity<Menu>>,
    /// What the row last showed: it notifies only when this changes.
    shown: Option<Account>,
    /// Frames drawn, for the idle guard.
    frames: Cell<usize>,
    /// The active repository's snapshot events (its remote decides the shown account).
    active: Option<Subscription>,
    _subscriptions: Vec<Subscription>,
}

impl std::fmt::Debug for AccountRow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AccountRow")
            .field("open", &self.menu.is_some())
            .finish_non_exhaustive()
    }
}

impl AccountRow {
    fn new(cx: &mut Context<'_, Self>) -> AccountRow {
        let state = AppState::global(cx);
        let (session, workspace) = (state.session.clone(), state.workspace.clone());
        let subscriptions = vec![
            cx.subscribe(&session, |row, _, event, cx| {
                if matches!(
                    event,
                    SessionEvent::AccountsChanged
                        | SessionEvent::SignedOut(_)
                        | SessionEvent::BindingsChanged(_)
                ) {
                    row.refresh_shown(cx);
                }
            }),
            cx.observe(&workspace, |row, _, cx| {
                row.watch_active(cx);
                row.refresh_shown(cx);
            }),
        ];
        let mut row = AccountRow {
            menu: None,
            shown: AccountRow::shown_account(cx),
            frames: Cell::new(0),
            active: None,
            _subscriptions: subscriptions,
        };
        row.watch_active(cx);
        row
    }

    /// How many frames the row has drawn.
    pub fn frames_drawn(&self) -> usize {
        self.frames.get()
    }

    /// The open menu.
    pub fn menu(&self) -> Option<&Entity<Menu>> {
        self.menu.as_ref()
    }

    /// The account the row shows (see the module docs).
    pub fn shown_account(cx: &App) -> Option<Account> {
        let state = AppState::global(cx);
        let session = state.session.read(cx);
        let workspace = state.workspace.read(cx);
        let active = workspace.active(cx).map(|model| model.read(cx));
        let bound = active
            .and_then(|model| workspace.account_binding(model.id))
            .and_then(|key| session.account(key));
        let by_remote = || {
            active
                .and_then(|model| model.snapshot())
                .and_then(|snapshot| github_remote(&snapshot.remotes))
                .and_then(|remote| session.account_for_repo(&remote))
        };
        bound
            .or_else(by_remote)
            .or_else(|| session.accounts().first().copied())
            .cloned()
    }

    /// Opens the menu, or closes it when open.
    pub fn toggle(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if let Some(menu) = self.menu.take() {
            menu.update(cx, |menu, cx| menu.dismiss(window, cx));
            cx.notify();
            return;
        }
        let menu = build_menu(window, cx);
        cx.subscribe(&menu, |row, _, _: &DismissEvent, cx| {
            row.menu = None;
            cx.notify();
        })
        .detach();
        self.menu = Some(menu);
        cx.notify();
    }

    /// Follows the active repository's snapshots: a remote added or changed may change the
    /// shown account.
    fn watch_active(&mut self, cx: &mut Context<'_, Self>) {
        let active = AppState::global(cx).workspace.read(cx).active(cx).cloned();
        self.active = active.map(|model| {
            cx.subscribe(&model, |row, _, event, cx| {
                if let RepositoryEvent::SnapshotChanged(_) = event {
                    row.refresh_shown(cx);
                }
            })
        });
    }

    /// Redraws when the account to show (or its avatar or status) changed since the last
    /// check; otherwise asks for no frame.
    fn refresh_shown(&mut self, cx: &mut Context<'_, Self>) {
        let shown = AccountRow::shown_account(cx);
        if shown != self.shown {
            self.shown = shown;
            cx.notify();
        }
    }
}

/// The menu for the current state of the session and workspace.
fn build_menu(window: &mut Window, cx: &mut App) -> Entity<Menu> {
    let state = AppState::global(cx);
    let accounts: Vec<Account> = state
        .session
        .read(cx)
        .accounts()
        .into_iter()
        .cloned()
        .collect();
    let has_active = state.workspace.read(cx).active(cx).is_some();
    let shown = AccountRow::shown_account(cx).map(|account| account.key);
    Menu::build(window, cx, move |mut menu| {
        for account in &accounts {
            let key = account.key.clone();
            let signed_out = account.status == AccountStatus::SignedOut;
            let detail = if signed_out {
                "Signed out".to_owned()
            } else {
                key.host.clone()
            };
            let choose = key.clone();
            menu = menu.entry(
                MenuEntry::new(key.login.clone(), move |_, cx| {
                    super::binding::bind_active_repository(choose.clone(), cx);
                })
                .shortcut(detail)
                .checked(shown.as_ref() == Some(&key))
                .disabled(!has_active || signed_out),
            );
        }
        if !accounts.is_empty() {
            menu = menu.separator();
        }
        menu = menu.entry(MenuEntry::new("Add account…", |_, cx| {
            super::open_sign_in(cx);
        }));
        if let Some(key) = shown {
            menu = menu.separator().entry(
                MenuEntry::new(format!("Sign out of {}", key.login), move |_, cx| {
                    sign_out(&key, cx);
                })
                .destructive(),
            );
        }
        menu.highlight_checked()
    })
}

/// Signs `key` out: its stored credential and the host's cached data go (like Settings →
/// Accounts → Sign out).
fn sign_out(key: &AccountKey, cx: &mut App) {
    let state = AppState::global(cx);
    let (session, cache) = (state.session.clone(), state.cache.clone());
    session
        .update(cx, |session, cx| session.sign_out(key, Some(cache), cx))
        .detach();
}

impl Render for AccountRow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        self.frames.set(self.frames.get() + 1);
        // The sidebar draws the row only while there is an account; this covers the frame
        // in which the last one was removed.
        let Some(account) = AccountRow::shown_account(cx) else {
            return div().into_any_element();
        };
        let rail = AppState::global(cx)
            .shell()
            .is_some_and(|shell| shell.read(cx).sidebar_mode() == SidebarMode::Rail);
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = &theme.typography;
        let open = self.menu.is_some();
        let on_press = cx.listener(|row, _: &gpui::MouseDownEvent, window, cx| {
            cx.stop_propagation();
            row.toggle(window, cx);
        });
        let login: SharedString = account.key.login.clone().into();
        let avatar = Avatar::new(login.clone()).size(AvatarSize::Xs);
        let avatar = match account.viewer.as_ref() {
            Some(viewer) if !viewer.avatar_url.is_empty() => {
                avatar.image(SharedString::from(viewer.avatar_url.clone()))
            }
            _ => avatar,
        };
        let row = div()
            .id("account-row")
            .debug_selector(|| "account-row".into())
            .flex()
            .flex_none()
            .items_center()
            .h(cx.theme().list_row_height())
            .rounded(metrics::RADIUS_MD)
            .when(open, |row| row.bg(colors.pressed))
            .hover_fill(colors.hover_app)
            .child(div().flex_none().child(avatar))
            .map(|row| {
                if rail {
                    row.justify_center()
                        .w(cx.theme().list_row_height())
                        .tooltip(Tooltip::builder(login.clone(), None))
                } else {
                    row.gap_2()
                        .px_2()
                        .type_style(typography.md())
                        .child(
                            div()
                                .min_w_0()
                                .flex_shrink(1.)
                                .truncate()
                                .text_color(colors.text_secondary)
                                .child(login.clone()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .type_style(typography.sm())
                                .text_color(colors.text_tertiary)
                                .child(account.key.host.clone()),
                        )
                }
            })
            // Toggles on press: the open menu closes itself on a press outside it only after
            // this handler, so a click handler would reopen it.
            .on_mouse_down(MouseButton::Left, on_press);
        PopoverAnchor::new(row)
            .popover(
                self.menu
                    .clone()
                    .map(|menu| div().debug_selector(|| "account-menu".into()).child(menu)),
            )
            .into_any_element()
    }
}
