//! Renders of the Settings screen: the Appearance page with the interface font
//! picker open in both themes, the Accounts page with a signed-in account, and the sign-in
//! dialog. The desktop fonts are fixed answers, so the render never asks the machine.

use gpui::{Context, Window};
use lycoris_app::settings_screen::{DesktopFonts, FontQueries, FontRole, Page, SettingsScreen};
use lycoris_app::{AppState, Screen, Shell};
use lycoris_github::{GITHUB_COM, Host, Secret};
use lycoris_store::ThemeSetting;

use super::{
    HEIGHT, WIDTH, assert_color, assert_golden, can_render, matches, pixel, render_app,
    render_app_with, save,
};

/// GitHub's answer to `GET /user` for the mascot account.
const VIEWER: &str = r#"{
    "request": { "method": "GET", "url": "https://api.github.com/user" },
    "response": { "status": 200,
        "headers": { "x-oauth-scopes": "read:org, repo, user:email, workflow" },
        "body": { "login": "octocat", "id": 1, "name": "The Octocat",
                  "avatar_url": "https://avatars.githubusercontent.com/u/1" } }
}"#;

/// Fixed desktop fonts, then Settings on `page`.
fn show_settings(
    page: Page,
    shell: &mut Shell,
    window: &mut Window,
    cx: &mut Context<'_, Shell>,
) -> gpui::Entity<SettingsScreen> {
    cx.set_global(FontQueries::fixed(
        DesktopFonts {
            interface: Some("Cantarell".to_owned()),
            monospace: Some("Adwaita Mono".to_owned()),
        },
        Vec::new(),
    ));
    shell.navigate(Screen::Settings, window, cx);
    let screen = shell
        .screen_view(Screen::Settings)
        .and_then(|view| view.downcast::<SettingsScreen>().ok())
        .expect("the settings screen is shown");
    screen.update(cx, |screen, cx| screen.show_page(page, window, cx));
    screen
}

#[test]
fn appearance_with_the_font_picker_open_in_both_themes() {
    if !can_render() {
        return;
    }
    for (theme, name) in [
        (ThemeSetting::Dark, "settings-dark"),
        (ThemeSetting::Light, "settings-light"),
    ] {
        // Tall enough that the font rows sit below the two colour theme pickers on screen,
        // so the open list is drawn under its own field.
        let (image, _) = super::at_size((1440, 1320), || {
            render_app(theme, None, |shell, window, cx| {
                let screen = show_settings(Page::Appearance, shell, window, cx);
                let picker = screen.read(cx).font_picker(FontRole::Interface).clone();
                picker.update(cx, |picker, cx| picker.open(window, cx));
            })
        });
        save(name, &image);
        assert_golden(name, &image);
    }
}

#[test]
fn accounts_with_a_signed_in_account() {
    if !can_render() {
        return;
    }
    let notifications = crate::pull_requests::get(
        "https://api.github.com/notifications?all=true&is_done=false&per_page=50",
        serde_json::json!([]),
    );
    let (image, colors) = render_app_with(
        ThemeSetting::Dark,
        None,
        &[VIEWER.to_owned(), notifications],
        |shell, window, cx| {
            let session = AppState::global(cx).session.clone();
            let host = Host::new(GITHUB_COM).unwrap();
            session
                .update(cx, |session, cx| {
                    session.sign_in_with_token(host, Secret::new("ghp_FAKE".to_owned()), cx)
                })
                .detach();
            show_settings(Page::Accounts, shell, window, cx);
        },
    );
    let name = "settings-accounts-dark";
    save(name, &image);
    // Accounts is the selected page, and it lists the account: its avatar's placeholder
    // circle (the test transport serves no image) leads the row.
    assert_color(
        name,
        "Accounts page",
        &image,
        (380, 147),
        colors.accent_subtle,
    );
    assert_color(name, "avatar", &image, (476, 178), colors.avatar_bg);
}

#[test]
fn the_sign_in_dialog() {
    if !can_render() {
        return;
    }
    let (image, colors) = render_app(ThemeSetting::Light, None, |shell, window, cx| {
        show_settings(Page::Accounts, shell, window, cx);
        window.dispatch_action(Box::new(lycoris_app::accounts::SignIn), cx);
    });
    let name = "sign-in-light";
    save(name, &image);
    // The dialog is raised over the scrim. The token field has focus but no ring: the dialog
    // opened from a command, not from the keyboard moving focus (rings mark
    // keyboard focus only; the caret shows where typing goes).
    assert_color(name, "dialog", &image, (WIDTH / 2, 430), colors.bg_raised);
    let corner = pixel(&image, WIDTH - 60, HEIGHT - 60);
    assert!(
        !matches(corner, colors.bg_panel),
        "{name}: the scrim does not cover the sheet ({corner:?})"
    );
    let ring = super::rows_matching(&image, WIDTH / 2, 470..530, colors.accent_focus);
    assert!(ring.is_empty(), "{name}: a focus ring at rows {ring:?}");
}
