//! Signing in (GitHub CLI, pasted token, the device flow with the built-in or a configured
//! client ID), signing out, the signed-out notice reopening the dialog, the session-only
//! explanation when no Secret Service is available, and the credential prompt sheet. GitHub
//! is a replay transport, secrets live in memory, and `gh` is a fake.

use std::sync::Arc;
use std::time::Duration;

use gpui::{Entity, TestAppContext, VisualTestContext};
use lycoris_app::accounts::{PromptSheet, SignIn, SignInDialog};
use lycoris_app::{AppServices, AppState, Shell};
use lycoris_git::credential::{Prompt, Reply, SecretString};
use lycoris_github::{ReplayTransport, Secret};
use lycoris_state::{DeviceSignInState, GhCli, NewNotice, NoticeAction, TokenSource};
use lycoris_store::{
    AccountKey, GITHUB_COM_CLIENT_ID, MemoryStore, SecretError, SecretStore, StoredToken,
};

use crate::repositories::{quiet_inbox, sign_in};
use crate::support::{Dirs, test_services};

/// A client ID `settings.toml` configures for github.com, in place of the built-in one.
const CLIENT_ID: &str = "Iv1.0123456789abcdef";

/// `settings.toml` configuring [`CLIENT_ID`] for github.com.
fn configured_client_id() -> String {
    format!("[[github.hosts]]\nhost = \"github.com\"\nclient_id = \"{CLIENT_ID}\"\n")
}

/// A `gh` that holds `token` for every host, or nothing.
#[derive(Debug, Default)]
struct FakeGh(Option<&'static str>);

impl GhCli for FakeGh {
    fn token(&self, _host: &str) -> Option<Secret> {
        self.0.map(|token| Secret::new(token.to_owned()))
    }
}

/// A secret store with no Secret Service behind it: every call fails as unavailable.
#[derive(Debug)]
struct NoSecretService;

impl SecretStore for NoSecretService {
    fn get(&self, _: &AccountKey) -> Result<Option<StoredToken>, SecretError> {
        Err(SecretError::Unavailable(
            "no org.freedesktop.secrets".into(),
        ))
    }
    fn set(&self, _: &AccountKey, _: &StoredToken) -> Result<(), SecretError> {
        Err(SecretError::Unavailable(
            "no org.freedesktop.secrets".into(),
        ))
    }
    fn delete(&self, _: &AccountKey) -> Result<bool, SecretError> {
        Err(SecretError::Unavailable(
            "no org.freedesktop.secrets".into(),
        ))
    }
    fn accounts(&self) -> Result<Vec<AccountKey>, SecretError> {
        Err(SecretError::Unavailable(
            "no org.freedesktop.secrets".into(),
        ))
    }
}

/// The app over test services changed by `configure`, with `settings` as `settings.toml`.
fn open<'a>(
    cx: &'a mut TestAppContext,
    settings: Option<&str>,
    configure: impl FnOnce(&mut AppServices),
) -> (Dirs, Entity<Shell>, &'a mut VisualTestContext) {
    let dirs = Dirs::new();
    if let Some(settings) = settings {
        dirs.write_settings(settings);
    }
    let home = dirs.home();
    cx.update(|cx| {
        let mut services = test_services(Some(dirs.paths.clone()), Some(&home), cx);
        configure(&mut services);
        lycoris_app::init(services, cx);
    });
    let (shell, cx) = cx.add_window_view(Shell::new);
    cx.run_until_parked();
    (dirs, shell, cx)
}

/// The `viewer` fixture (`GET /user` with classic scopes), then the quiet inbox the
/// notifications poll asks for as soon as such an account signs in, whatever screen shows
/// (`lycoris-state` `github/notifications.rs`).
fn viewer_and_quiet_inbox() -> ReplayTransport {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../lycoris-github/tests/fixtures/viewer.json"
    );
    let mut fixture: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let inbox: serde_json::Value = serde_json::from_str(&quiet_inbox()).unwrap();
    fixture["exchanges"].as_array_mut().unwrap().push(inbox);
    ReplayTransport::from_json(&fixture.to_string()).unwrap()
}

fn dialog<V: 'static>(shell: &Entity<Shell>, cx: &mut VisualTestContext) -> Option<Entity<V>> {
    shell
        .read_with(cx, |shell, _| shell.dialog().cloned())
        .and_then(|view| view.downcast::<V>().ok())
}

fn open_sign_in(shell: &Entity<Shell>, cx: &mut VisualTestContext) -> Entity<SignInDialog> {
    cx.dispatch_action(SignIn);
    cx.run_until_parked();
    dialog::<SignInDialog>(shell, cx).expect("the sign-in dialog is open")
}

fn octocat() -> AccountKey {
    AccountKey::new("github.com", "octocat")
}

fn token_source(cx: &mut VisualTestContext) -> Option<TokenSource> {
    cx.update(|_, cx| {
        AppState::global(cx)
            .session
            .read(cx)
            .account(&octocat())
            .map(|account| account.token_source)
    })
}

#[gpui::test]
fn the_github_cli_session_signs_in_from_the_dialog(cx: &mut TestAppContext) {
    let (_dirs, shell, cx) = open(cx, None, |services| {
        services.gh = Arc::new(FakeGh(Some("gho_FAKEghclitoken")));
        services.transport = Arc::new(viewer_and_quiet_inbox());
    });
    let sign_in = open_sign_in(&shell, cx);
    assert!(
        sign_in.read_with(cx, |dialog, _| dialog.offers_device_flow()),
        "github.com offers the browser sign-in with the built-in client ID"
    );
    sign_in.update_in(cx, SignInDialog::sign_in_with_gh);
    cx.run_until_parked();
    assert_eq!(token_source(cx), Some(TokenSource::GhCli));
    // The viewer fixture lacks `user:email`, which the dialog explains before closing.
    let open = dialog::<SignInDialog>(&shell, cx);
    if let Some(open) = open {
        let signed_in = open.read_with(cx, |dialog, _| dialog.signed_in().cloned());
        assert_eq!(
            signed_in.map(|signed_in| signed_in.account),
            Some(octocat())
        );
    }
}

#[gpui::test]
fn a_pasted_token_is_kept_in_the_secret_store(cx: &mut TestAppContext) {
    let secrets = Arc::new(MemoryStore::new());
    let store = secrets.clone();
    let (_dirs, shell, cx) = open(cx, None, move |services| {
        services.secrets = store;
        services.transport = Arc::new(viewer_and_quiet_inbox());
    });
    let sign_in = open_sign_in(&shell, cx);
    // An empty field says what to do instead of asking GitHub.
    sign_in.update_in(cx, SignInDialog::sign_in_with_token);
    assert_eq!(
        sign_in.read_with(cx, |dialog, _| dialog.error().map(ToString::to_string)),
        Some("Paste a token first.".to_owned())
    );
    let field = sign_in.read_with(cx, |dialog, _| dialog.token_field().clone());
    // Typed, as a paste arrives.
    field.update_in(cx, |field, window, cx| {
        gpui::Focusable::focus_handle(field, cx).focus(window, cx);
    });
    cx.simulate_input("ghp_FAKEpastedtoken");
    assert_eq!(
        sign_in.read_with(cx, |dialog, _| dialog.error().cloned()),
        None,
        "editing the token clears its error"
    );
    sign_in.update_in(cx, SignInDialog::sign_in_with_token);
    cx.run_until_parked();
    assert_eq!(token_source(cx), Some(TokenSource::Keyring));
    let stored = secrets
        .get(&octocat())
        .unwrap()
        .expect("the token is stored");
    assert!(stored.expose().contains("ghp_FAKEpastedtoken"));
}

#[gpui::test]
fn without_a_secret_service_the_sign_in_lasts_for_the_session_and_says_so(cx: &mut TestAppContext) {
    let (_dirs, shell, cx) = open(cx, None, |services| {
        services.secrets = Arc::new(NoSecretService);
        services.transport = Arc::new(viewer_and_quiet_inbox());
    });
    let sign_in = open_sign_in(&shell, cx);
    let field = sign_in.read_with(cx, |dialog, _| dialog.token_field().clone());
    field.update(cx, |field, cx| field.set_text("ghp_FAKEpastedtoken", cx));
    sign_in.update_in(cx, SignInDialog::sign_in_with_token);
    cx.run_until_parked();
    assert_eq!(token_source(cx), Some(TokenSource::Session));
    // The dialog stays open to explain that the sign-in will not be remembered.
    let open = dialog::<SignInDialog>(&shell, cx).expect("the dialog explains the session");
    let signed_in = open
        .read_with(cx, |dialog, _| dialog.signed_in().cloned())
        .expect("signed in");
    assert!(!signed_in.remembered);
    assert_eq!(
        field.read_with(cx, |field, _| field.text().to_owned()),
        "",
        "the token left the field once the session held it"
    );
}

#[gpui::test]
fn adding_an_account_that_is_already_signed_in_says_none_was_added(cx: &mut TestAppContext) {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../lycoris-github/tests/fixtures/viewer.json"
    );
    let mut fixture: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let viewer = fixture["exchanges"][0].clone();
    let inbox: serde_json::Value = serde_json::from_str(&quiet_inbox()).unwrap();
    // Both sign-ins ask who the token belongs to; the second may or may not poll the inbox
    // again, so its unused exchanges are checked by hand below.
    let exchanges = fixture["exchanges"].as_array_mut().unwrap();
    exchanges.extend([viewer, inbox.clone(), inbox]);
    let transport = Arc::new(ReplayTransport::from_json(&fixture.to_string()).unwrap());
    transport.allow_unused("the second sign-in may not poll the inbox again");
    let serving = transport.clone();
    let (_dirs, shell, cx) = open(cx, None, move |services| {
        services.secrets = Arc::new(MemoryStore::new());
        services.transport = serving;
    });
    let sign_in_with_the_token = |cx: &mut VisualTestContext| {
        let sign_in = open_sign_in(&shell, cx);
        let field = sign_in.read_with(cx, |dialog, _| dialog.token_field().clone());
        field.update(cx, |field, cx| field.set_text("ghp_FAKEpastedtoken", cx));
        sign_in.update_in(cx, SignInDialog::sign_in_with_token);
        cx.run_until_parked();
        dialog::<SignInDialog>(&shell, cx).map_or_else(Vec::new, |done| {
            done.read_with(cx, |dialog, _| dialog.notes())
        })
    };
    let first = sign_in_with_the_token(cx);
    assert!(
        first.iter().all(|note| !note.contains("already signed in")),
        "the first sign-in added the account: {first:?}"
    );
    if dialog::<SignInDialog>(&shell, cx).is_some() {
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
    }
    // The browser (here, the same token) is still signed in as octocat.
    let second = sign_in_with_the_token(cx);
    assert!(
        second.first().is_some_and(
            |note| note.starts_with("octocat was already signed in, so no account was added.")
        ),
        "the dialog stays open to say no account was added: {second:?}"
    );
    assert_eq!(token_source(cx), Some(TokenSource::Keyring));
    assert!(
        transport
            .unused()
            .iter()
            .all(|line| !line.contains("/user")),
        "both sign-ins asked GitHub: {:?}",
        transport.unused()
    );
}

/// Signs in with a pasted token from the keyboard (the field has focus when the dialog
/// opens, Enter signs in); without a secret service the dialog stays on its Done stage to
/// say the sign-in lasts only for the session.
fn at_the_done_stage(cx: &mut TestAppContext) -> (Dirs, Entity<Shell>, &mut VisualTestContext) {
    let (dirs, shell, cx) = open(cx, None, |services| {
        services.secrets = Arc::new(NoSecretService);
        services.transport = Arc::new(viewer_and_quiet_inbox());
    });
    open_sign_in(&shell, cx);
    cx.simulate_input("ghp_FAKEpastedtoken");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    let done = dialog::<SignInDialog>(&shell, cx).expect("the session-only sign-in is explained");
    assert!(done.read_with(cx, |dialog, _| dialog.signed_in().is_some()));
    (dirs, shell, cx)
}

#[gpui::test]
fn enter_closes_the_done_stage(cx: &mut TestAppContext) {
    let (_dirs, shell, cx) = at_the_done_stage(cx);
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(dialog::<SignInDialog>(&shell, cx).is_none());
}

#[gpui::test]
fn escape_closes_the_done_stage(cx: &mut TestAppContext) {
    let (_dirs, shell, cx) = at_the_done_stage(cx);
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(dialog::<SignInDialog>(&shell, cx).is_none());
}

/// The device flow's exchanges for the OAuth App `client_id`, each asserting that ID in its
/// form: the code with `verification_uri`, then, when the test waits for the sign-in to finish
/// (`signs_in`), an expiring token with its refresh token, the account and the quiet inbox
/// the notifications poll asks for once an account with classic scopes signs in.
fn device_flow(client_id: &str, verification_uri: &str, signs_in: bool) -> Arc<ReplayTransport> {
    let code = format!(
        r#"{{
            "request": {{ "method": "POST", "url": "https://github.com/login/device/code",
                          "form": {{ "client_id": "{client_id}" }} }},
            "response": {{ "status": 200, "body": {{
                "device_code": "3584d83530557fdd1f46af8289938c8ef79f9dc5",
                "user_code": "WDJB-MJHT",
                "verification_uri": "{verification_uri}",
                "expires_in": 900,
                "interval": 5 }} }}
        }}"#
    );
    let mut exchanges = vec![code];
    if signs_in {
        exchanges.push(format!(
            r#"{{
                "request": {{ "method": "POST", "url": "https://github.com/login/oauth/access_token",
                              "form": {{ "client_id": "{client_id}" }} }},
                "response": {{ "status": 200, "body": {{
                    "access_token": "gho_FAKEdevicetoken",
                    "expires_in": 28800,
                    "refresh_token": "ghr_FAKEdevicerefreshtoken",
                    "refresh_token_expires_in": 15811200,
                    "token_type": "bearer",
                    "scope": "read:org,repo,user:email,workflow" }} }}
            }}"#
        ));
        exchanges.push(
            r#"{
                "request": { "method": "GET", "url": "https://api.github.com/user" },
                "response": { "status": 200,
                    "headers": { "x-oauth-scopes": "read:org, repo, user:email, workflow" },
                    "body": { "login": "octocat", "id": 1, "name": "The Octocat",
                              "avatar_url": "https://avatars.githubusercontent.com/u/1" } }
            }"#
            .to_owned(),
        );
        exchanges.push(quiet_inbox());
    }
    Arc::new(
        ReplayTransport::from_json(&format!(r#"{{ "exchanges": [{}] }}"#, exchanges.join(",")))
            .unwrap(),
    )
}

/// The app with `settings` as `settings.toml` (none: the defaults), its secrets in `secrets`
/// and its sign-in dialog showing the device code from `transport`'s first exchange.
fn device_code_shown<'a>(
    settings: Option<&str>,
    transport: &Arc<ReplayTransport>,
    secrets: &Arc<MemoryStore>,
    cx: &'a mut TestAppContext,
) -> (
    Dirs,
    Entity<Shell>,
    Entity<SignInDialog>,
    &'a mut VisualTestContext,
) {
    let transport = transport.clone();
    let secrets = secrets.clone();
    let (dirs, shell, cx) = open(cx, settings, move |services| {
        services.transport = transport;
        services.secrets = secrets;
    });
    let sign_in = open_sign_in(&shell, cx);
    assert!(sign_in.read_with(cx, |dialog, _| dialog.offers_device_flow()));
    sign_in.update_in(cx, SignInDialog::start_device_flow);
    cx.run_until_parked();
    (dirs, shell, sign_in, cx)
}

fn click_open_device_page(cx: &mut VisualTestContext) {
    let button = cx
        .debug_bounds("open-device-page")
        .expect("the button that opens the device page is drawn");
    cx.simulate_click(button.center(), gpui::Modifiers::none());
    cx.run_until_parked();
}

/// The dialog shows the device code the first exchange returned.
fn assert_code_shown(sign_in: &Entity<SignInDialog>, cx: &mut VisualTestContext) {
    let device = sign_in
        .read_with(cx, |dialog, _| dialog.device_sign_in().cloned())
        .expect("the dialog shows the device code");
    device.read_with(cx, |device, _| {
        assert!(
            matches!(device.state(), DeviceSignInState::Waiting { user_code, .. } if user_code == "WDJB-MJHT"),
            "{:?}",
            device.state()
        );
    });
}

/// GitHub approves the code at the first poll; the account is signed in, the dialog closes,
/// and every exchange was used.
fn finish_sign_in(shell: &Entity<Shell>, transport: &ReplayTransport, cx: &mut VisualTestContext) {
    cx.executor().advance_clock(Duration::from_secs(5));
    cx.run_until_parked();
    assert_eq!(token_source(cx), Some(TokenSource::Keyring));
    assert!(
        dialog::<SignInDialog>(shell, cx).is_none(),
        "a sign-in with every scope closes the dialog"
    );
    assert_eq!(transport.unmatched(), Vec::<String>::new());
    assert_eq!(transport.unused(), Vec::<String>::new());
}

/// The client ID kept with octocat's token, which renewing the token uses.
fn stored_client_id(secrets: &MemoryStore) -> serde_json::Value {
    let stored = secrets
        .get(&octocat())
        .unwrap()
        .expect("the token is stored");
    let stored: serde_json::Value = serde_json::from_str(stored.expose()).unwrap();
    stored["client_id"].clone()
}

/// With the default settings, github.com signs in through the browser with Lycoris's own
/// OAuth App, and the token remembers that app's client ID for its renewal.
#[gpui::test]
fn the_built_in_client_id_signs_in_to_github_com_by_default(cx: &mut TestAppContext) {
    let transport = device_flow(
        GITHUB_COM_CLIENT_ID,
        "https://github.com/login/device",
        true,
    );
    let secrets = Arc::new(MemoryStore::new());
    let (_dirs, shell, sign_in, cx) = device_code_shown(None, &transport, &secrets, cx);
    assert_code_shown(&sign_in, cx);
    finish_sign_in(&shell, &transport, cx);
    assert_eq!(stored_client_id(&secrets), GITHUB_COM_CLIENT_ID);
}

/// A client ID configured for github.com replaces the built-in one, for the sign-in and for
/// the token's renewal.
#[gpui::test]
fn a_configured_client_id_overrides_the_built_in_one(cx: &mut TestAppContext) {
    let transport = device_flow(CLIENT_ID, "https://github.com/login/device", true);
    let secrets = Arc::new(MemoryStore::new());
    let (_dirs, shell, sign_in, cx) =
        device_code_shown(Some(&configured_client_id()), &transport, &secrets, cx);
    click_open_device_page(cx);
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://github.com/login/device")
    );
    assert_code_shown(&sign_in, cx);
    finish_sign_in(&shell, &transport, cx);
    assert_eq!(stored_client_id(&secrets), CLIENT_ID);
}

/// Earlier versions wrote `client_id = ""` for github.com; such a file signs in with the
/// built-in client ID.
#[gpui::test]
fn an_empty_client_id_from_an_earlier_version_uses_the_built_in_one(cx: &mut TestAppContext) {
    let transport = device_flow(
        GITHUB_COM_CLIENT_ID,
        "https://github.com/login/device",
        false,
    );
    let secrets = Arc::new(MemoryStore::new());
    let settings = "[[github.hosts]]\nhost = \"github.com\"\nclient_id = \"\"\n";
    let (_dirs, _shell, sign_in, cx) = device_code_shown(Some(settings), &transport, &secrets, cx);
    assert_code_shown(&sign_in, cx);
    assert_eq!(transport.unmatched(), Vec::<String>::new());
    assert_eq!(transport.unused(), Vec::<String>::new());
}

/// The device page's address comes from the host signed in to: anything but a web page is
/// refused, never handed to the desktop.
#[gpui::test]
fn a_device_page_that_is_not_a_web_page_is_not_opened(cx: &mut TestAppContext) {
    let transport = device_flow(CLIENT_ID, "file:///etc/passwd", false);
    let secrets = Arc::new(MemoryStore::new());
    let (_dirs, _shell, _sign_in, cx) =
        device_code_shown(Some(&configured_client_id()), &transport, &secrets, cx);
    click_open_device_page(cx);
    assert_eq!(cx.opened_url(), None);
}

#[gpui::test]
fn the_signed_out_notice_reopens_the_sign_in_dialog(cx: &mut TestAppContext) {
    let (_dirs, shell, cx) = open(cx, None, |_| {});
    let notices = cx.update(|_, cx| AppState::global(cx).notices.clone());
    let id = notices.update(cx, |notices, cx| {
        notices.post(
            NewNotice::warning("Signed out of github.com").action(NoticeAction::SignIn(octocat())),
            cx,
        )
    });
    let notice = notices.read_with(cx, |notices, _| notices.get(id).cloned().unwrap());
    cx.update(|window, cx| {
        lycoris_app::notices::perform(&notice, &NoticeAction::SignIn(octocat()), window, cx);
    });
    cx.run_until_parked();
    assert!(dialog::<SignInDialog>(&shell, cx).is_some());
}

#[gpui::test]
fn signing_out_removes_the_account_and_its_stored_token(cx: &mut TestAppContext) {
    let secrets = Arc::new(MemoryStore::new());
    let store = secrets.clone();
    let (_dirs, shell, cx) = open(cx, None, move |services| {
        services.secrets = store;
        services.transport = Arc::new(viewer_and_quiet_inbox());
    });
    let sign_in = open_sign_in(&shell, cx);
    let field = sign_in.read_with(cx, |dialog, _| dialog.token_field().clone());
    field.update(cx, |field, cx| field.set_text("ghp_FAKEpastedtoken", cx));
    sign_in.update_in(cx, SignInDialog::sign_in_with_token);
    cx.run_until_parked();
    assert!(secrets.get(&octocat()).unwrap().is_some());

    let screen = cx.update(|window, cx| {
        gpui::AppContext::new(cx, |cx| {
            lycoris_app::settings_screen::SettingsScreen::new(window, cx)
        })
    });
    screen.update(cx, |screen, cx| screen.sign_out(&octocat(), cx));
    cx.run_until_parked();
    assert_eq!(token_source(cx), None);
    assert!(secrets.get(&octocat()).unwrap().is_none());
}

#[gpui::test]
fn the_prompt_sheet_answers_and_cancels_what_git_asks(cx: &mut TestAppContext) {
    let (_dirs, shell, cx) = open(cx, None, |_| {});
    let access = cx.update(|_, cx| AppState::global(cx).session.read(cx).git_access());

    let reply = cx.executor().spawn(access.ask(Prompt::Passphrase {
        key: "/home/user/.ssh/id_ed25519".to_owned(),
    }));
    cx.run_until_parked();
    let sheet = dialog::<PromptSheet>(&shell, cx).expect("the prompt sheet is open");
    let field = sheet
        .read_with(cx, |sheet, _| sheet.field().cloned())
        .expect("a passphrase has a field");
    field.update(cx, |field, cx| field.set_text("correct horse", cx));
    sheet.update_in(cx, PromptSheet::answer);
    cx.run_until_parked();
    assert_eq!(
        cx.foreground_executor().block_test(reply),
        Reply::Text(SecretString::new("correct horse"))
    );
    assert!(
        dialog::<PromptSheet>(&shell, cx).is_none(),
        "nothing left to ask"
    );

    // A host key has no field, and cancelling refuses it.
    let reply = cx.executor().spawn(access.ask(Prompt::HostKey {
        host: "github.com".to_owned(),
        fingerprint: "SHA256:+DiY3wvvV6TuJJhbpZisF/zLDA0zPMSvHdkr4UvCOqU".to_owned(),
        message: "The authenticity of host 'github.com' can't be established.".to_owned(),
    }));
    cx.run_until_parked();
    let sheet = dialog::<PromptSheet>(&shell, cx).expect("the prompt sheet is open");
    assert!(sheet.read_with(cx, |sheet, _| sheet.field().is_none()));
    sheet.update_in(cx, PromptSheet::cancel);
    cx.run_until_parked();
    assert_eq!(cx.foreground_executor().block_test(reply), Reply::Cancel);
    assert!(dialog::<PromptSheet>(&shell, cx).is_none());
}

#[gpui::test]
fn the_prompt_sheet_brings_back_the_dialog_it_covered(cx: &mut TestAppContext) {
    let (_dirs, shell, cx) = open(cx, None, |_| {});
    let sign_in = open_sign_in(&shell, cx);
    let access = cx.update(|_, cx| AppState::global(cx).session.read(cx).git_access());
    let reply = cx.executor().spawn(access.ask(Prompt::Username {
        url: "https://git.example.com".to_owned(),
    }));
    cx.run_until_parked();
    assert!(
        dialog::<PromptSheet>(&shell, cx).is_some(),
        "the prompt sheet covers the dialog"
    );
    // Escape cancels the prompt.
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(cx.foreground_executor().block_test(reply), Reply::Cancel);
    assert_eq!(
        dialog::<SignInDialog>(&shell, cx).map(|dialog| dialog.entity_id()),
        Some(sign_in.entity_id()),
        "the sign-in dialog is back"
    );
    // It has its focus back too: the next Escape closes it.
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(shell.read_with(cx, |shell, _| shell.dialog().is_none()));
}

// The single sign-on banner's button.

/// An organisation's SAML single sign-on refuses octocat's token (403 with `X-GitHub-SSO`,
/// docs.github.com "Authenticating with single sign-on"): one banner however often it is
/// refused, and its "Authorize" button opens the authorisation page GitHub named; a link that
/// is not a web page is never opened.
#[gpui::test]
fn the_single_sign_on_banner_opens_the_page_github_named(cx: &mut TestAppContext) {
    let (_dirs, _shell, cx) = open(cx, None, |services| {
        services.transport = Arc::new(viewer_and_quiet_inbox());
    });
    sign_in(cx);
    assert!(token_source(cx).is_some(), "octocat is signed in");
    let refuse = |url: &str, cx: &mut VisualTestContext| {
        let error = lycoris_github::ApiError::SsoRequired {
            url: url.to_owned(),
        };
        cx.update(|_, cx| {
            let session = AppState::global(cx).session.clone();
            session.update(cx, |session, cx| {
                session.report_error(&octocat(), &error, cx);
            });
        });
        cx.run_until_parked();
    };
    let authorize = "https://github.com/orgs/octo/sso?authorization_request=FAKE0001";
    refuse(authorize, cx);
    refuse(authorize, cx);
    let notices = cx.update(|_, cx| AppState::global(cx).notices.clone());
    let shown = notices.read_with(cx, |notices, _| notices.notices().to_vec());
    assert_eq!(shown.len(), 1, "one banner however often it is refused");
    let action = NoticeAction::Custom(lycoris_state::AUTHORIZE_SSO.into());
    assert_eq!(shown[0].title.as_ref(), "octo requires single sign-on");
    assert_eq!(shown[0].actions, vec![action.clone()]);
    cx.update(|window, cx| lycoris_app::notices::perform(&shown[0], &action, window, cx));
    cx.run_until_parked();
    assert_eq!(cx.opened_url().as_deref(), Some(authorize));

    refuse("file:///orgs/elsewhere/sso", cx);
    let elsewhere = notices.read_with(cx, |notices, _| {
        notices
            .notices()
            .iter()
            .find(|notice| notice.title.as_ref() == "elsewhere requires single sign-on")
            .cloned()
            .expect("another organisation gets its own banner")
    });
    cx.update(|window, cx| lycoris_app::notices::perform(&elsewhere, &action, window, cx));
    cx.run_until_parked();
    assert_eq!(
        cx.opened_url().as_deref(),
        Some(authorize),
        "a file link is not opened"
    );
}
