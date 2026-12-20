//! Settings → Accounts: the GitHub accounts grouped by host (github.com first as signed in,
//! then each GitHub Enterprise Server), each with its scopes, where its token lives, the
//! repositories bound to it and "Sign out"; "Add account" (the sign-in dialog).
//!
//! An account held only for this session (no Secret Service to store the token in) says so,
//! with what to install to make sign-ins last. Where a host has several accounts, the
//! default one (used by repositories bound to none) says so.
//!
//! Under the github.com accounts sits the switch for uploading pasted and dropped images and
//! videos (`[uploads] enabled`, off by default), with a note that it uses GitHub's
//! unofficial attachment service; an Enterprise Server's group says it is not available
//! there and has no switch.

use gpui::{
    AnyElement, App, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, Styled as _, div, prelude::FluentBuilder as _,
};
use lycoris_github::GITHUB_COM;
use lycoris_state::{Account, AccountStatus, Session, TokenSource};
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::{Avatar, AvatarSize, Button, EmptyState, Placeholder, StyledExt as _, Toggle};

use super::SettingsScreen;
use super::pages::update;
use super::rows::{Item, Row};
use crate::AppState;
use crate::pull_requests::SavedQueryDialog;

/// The page's items. Signing out goes through `screen`, which keeps the task.
pub(crate) fn items(
    screen: &Entity<SettingsScreen>,
    session: &Entity<Session>,
    cx: &App,
) -> Vec<Item> {
    let accounts: Vec<Account> = session.read(cx).accounts().into_iter().cloned().collect();
    let add = Button::new("accounts-add", "Add account")
        .on_click(|_, _, cx| crate::accounts::open_sign_in(cx));
    if accounts.is_empty() {
        return vec![Item::Block {
            keywords: "accounts github sign in login token",
            element: Placeholder::new(
                "accounts-empty",
                EmptyState::new("No accounts")
                    .description(
                        "Sign in to see pull requests, checks and your repositories on GitHub.",
                    )
                    .action(
                        Button::new("accounts-sign-in", "Sign in to GitHub")
                            .primary()
                            .on_click(|_, _, cx| crate::accounts::open_sign_in(cx)),
                    ),
            )
            .into_any_element(),
        }];
    }
    let mut hosts: Vec<&str> = Vec::new();
    for account in &accounts {
        if !hosts.contains(&account.key.host.as_str()) {
            hosts.push(&account.key.host);
        }
    }
    // github.com first, then each Enterprise Server by name.
    hosts.sort_by_key(|host| (*host != GITHUB_COM, *host));
    let mut items = Vec::new();
    let mut position = 0;
    for (group, host) in hosts.iter().enumerate() {
        let on_host: Vec<&Account> = accounts
            .iter()
            .filter(|account| account.key.host == *host)
            .collect();
        let github_com = *host == GITHUB_COM;
        if github_com {
            items.push(Item::Section("GitHub"));
        } else {
            items.push(Item::Section("GitHub Enterprise Server"));
        }
        for (index, account) in on_host.iter().enumerate() {
            let default = on_host.len() > 1 && index == 0;
            items.push(Item::Block {
                keywords: "accounts github enterprise server sign out login token scopes repositories",
                element: account_row(position, index, account, default, screen, cx),
            });
            position += 1;
        }
        if github_com {
            items.push(upload_toggle(cx));
        } else {
            items.push(Item::Block {
                keywords: "uploads attach images videos paste drop enterprise",
                element: uploads_unavailable(group, cx),
            });
        }
    }
    items.push(Item::Block {
        keywords: "accounts add sign in",
        // A row, so the button keeps its own width.
        element: div().flex().pt_3().child(add).into_any_element(),
    });
    items.extend(saved_query_items(cx));
    items
}

/// One saved query: its name over its search (in the code font), Edit at the right.
fn saved_query_row(
    index: usize,
    label: String,
    query: String,
    edit: Button,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    div()
        .id(("saved-query", index))
        .flex()
        .items_center()
        .justify_between()
        .gap_4()
        .py_2()
        .child(
            div()
                .flex()
                .flex_col()
                .min_w_0()
                .gap_0p5()
                .child(div().type_style(theme.typography.md()).child(label))
                .child(
                    div()
                        .truncate()
                        .font_family(theme.typography.code_family.clone())
                        .type_style(theme.typography.code_sm())
                        .text_color(theme.colors.text_tertiary)
                        .child(query),
                ),
        )
        .child(edit)
        .into_any_element()
}

/// The pull request dashboard's saved queries (`[[github.saved_queries]]`): one row
/// per query with Edit, then "Add query". Both open the dashboard's dialog.
fn saved_query_items(cx: &App) -> Vec<Item> {
    let queries = &AppState::global(cx)
        .settings
        .read(cx)
        .settings()
        .github
        .saved_queries;
    let mut items = vec![Item::Section("Saved pull request queries")];
    items.extend(queries.iter().enumerate().map(|(index, query)| {
        let label = if query.name.trim().is_empty() {
            query.query.clone()
        } else {
            query.name.clone()
        };
        let edit =
            Button::new(("saved-query-edit", index), "Edit").on_click(move |_, window, cx| {
                SavedQueryDialog::open(Some(index), window, cx);
            });
        Item::Block {
            keywords: "saved queries dashboard pull requests search",
            element: saved_query_row(index, label, query.query.clone(), edit, cx),
        }
    }));
    items.push(Item::Block {
        keywords: "saved queries dashboard pull requests search add",
        element: div()
            .flex()
            .pt_3()
            .child(
                Button::new("saved-query-add", "Add query")
                    .on_click(|_, window, cx| SavedQueryDialog::open(None, window, cx)),
            )
            .into_any_element(),
    });
    items
}

/// The upload switch's label and note.
pub(crate) const UPLOADS_LABEL: &str = "Upload images and videos";

/// The note under [`UPLOADS_LABEL`].
pub(crate) const UPLOADS_NOTE: &str = "Pasting or dropping a file into a comment uploads it to GitHub, the same way github.com attaches files. This uses GitHub's attachment service, which is not part of its public API and may stop working. Not available on GitHub Enterprise Server.";

/// What an Enterprise Server's group says instead of the switch.
pub(crate) const UPLOADS_UNAVAILABLE: &str = "Not available on GitHub Enterprise Server";

/// The upload switch, under the github.com accounts.
fn upload_toggle(cx: &App) -> Item {
    let enabled = AppState::global(cx)
        .settings
        .read(cx)
        .settings()
        .uploads
        .enabled;
    Row::new(
        "accounts-uploads",
        UPLOADS_LABEL,
        Toggle::new("accounts-uploads-toggle", enabled).on_change(|on, _, cx| {
            update(cx, |settings| settings.uploads.enabled = on);
        }),
    )
    .hint(UPLOADS_NOTE)
    .keywords("uploads attach attachments images videos paste drop")
    .into()
}

/// An Enterprise Server group's line about uploads: no switch.
fn uploads_unavailable(group: usize, cx: &App) -> AnyElement {
    let theme = cx.theme();
    div()
        .id(("accounts-uploads-unavailable", group))
        .debug_selector(|| "accounts-uploads-unavailable".into())
        .flex()
        .flex_col()
        .gap_0p5()
        .py_3()
        .child(div().type_style(theme.typography.md()).child(UPLOADS_LABEL))
        .child(
            div()
                .type_style(theme.typography.sm())
                .text_color(theme.colors.text_tertiary)
                .child(UPLOADS_UNAVAILABLE),
        )
        .into_any_element()
}

/// The display names of the repositories bound to `account`, sorted.
fn bound_repositories(account: &Account, cx: &App) -> Vec<SharedString> {
    let workspace = AppState::global(cx).workspace.read(cx);
    let mut names: Vec<SharedString> = workspace
        .account_bindings()
        .filter(|(_, key)| **key == account.key)
        .filter_map(|(id, _)| workspace.repository(id, cx))
        .map(|model| workspace.display_name(model.read(cx)))
        .collect();
    names.sort();
    names
}

/// One account: `position` counts every account on the page (for ids), `index` the ones on
/// its host (the first in a group has no rule above it); `default` marks the host's default
/// where it has several.
fn account_row(
    position: usize,
    index: usize,
    account: &Account,
    default: bool,
    screen: &Entity<SettingsScreen>,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let colors = theme.colors;
    let typography = theme.typography.clone();
    let key = account.key.clone();
    let mut details: Vec<String> = vec![account.key.host.clone()];
    if default {
        details.push("default".to_owned());
    }
    match account.token_source {
        TokenSource::GhCli => details.push("via GitHub CLI".to_owned()),
        TokenSource::Keyring => details.push("token in the keyring".to_owned()),
        TokenSource::Session => details.push("this session only".to_owned()),
    }
    if let Some(scopes) = account
        .viewer
        .as_ref()
        .and_then(|viewer| viewer.scopes.as_ref())
    {
        if scopes.as_slice().is_empty() {
            details.push("no scopes".to_owned());
        } else {
            details.push(scopes.as_slice().join(", "));
        }
    }
    let note: Option<SharedString> = match (account.status, account.token_source) {
        (AccountStatus::SignedOut, _) => Some(
            "GitHub no longer accepts this sign-in. Sign in again to keep it up to date.".into(),
        ),
        (_, TokenSource::Session) => Some(
            "No keyring (Secret Service) is running, so Lycoris can't remember this sign-in \
             after it quits. Install and start one, such as GNOME Keyring or KWallet, then \
             sign in again."
                .into(),
        ),
        _ => None,
    };
    let bound = bound_repositories(account, cx);
    let avatar = Avatar::new(account.key.login.clone()).size(AvatarSize::Md);
    let avatar = match account.viewer.as_ref() {
        Some(viewer) if !viewer.avatar_url.is_empty() => {
            avatar.image(SharedString::from(viewer.avatar_url.clone()))
        }
        _ => avatar,
    };
    let screen = screen.clone();
    div()
        .id(("account", position))
        .debug_selector({
            let login = account.key.login.clone();
            move || format!("account-{login}")
        })
        .flex()
        .flex_col()
        .gap_2()
        .py_3()
        .when(index > 0, |row| {
            row.border_t(metrics::HAIRLINE)
                .border_color(colors.border_subtle)
        })
        .child(
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(avatar)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .type_style(typography.md_medium())
                                .text_color(colors.text_primary)
                                .child(account.key.login.clone()),
                        )
                        .child(
                            div()
                                .flex()
                                .gap_3()
                                .min_w_0()
                                .whitespace_nowrap()
                                .type_style(typography.sm())
                                .text_color(colors.text_tertiary)
                                .children(details.into_iter().map(|detail| {
                                    div().flex_shrink(1.).min_w_0().truncate().child(detail)
                                })),
                        ),
                )
                .when(account.status == AccountStatus::SignedOut, |row| {
                    row.child(
                        Button::new(("account-sign-in", position), "Sign in again")
                            .on_click(|_, _, cx| crate::accounts::open_sign_in(cx)),
                    )
                })
                .child(
                    Button::new(("account-sign-out", position), "Sign out")
                        .ghost()
                        .on_click(move |_, _, cx| {
                            let key = key.clone();
                            screen.update(cx, |screen, cx| screen.sign_out(&key, cx));
                        }),
                ),
        )
        .when(!bound.is_empty(), |row| {
            let list = bound.join(", ");
            row.child(
                div()
                    .debug_selector(|| "account-repositories".into())
                    .type_style(typography.sm())
                    .text_color(colors.text_secondary)
                    .child(format!("Used by {list}")),
            )
        })
        .when_some(note, |row, note| {
            row.child(
                div()
                    .debug_selector(|| "account-note".into())
                    .type_style(typography.sm())
                    .text_color(colors.warning)
                    .child(note),
            )
        })
        .into_any_element()
}
