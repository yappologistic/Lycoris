//! Signing in to a GitHub Enterprise Server from the sign-in dialog: the "Server"
//! field takes an address and normalises it, a token signs in on any host, the browser
//! sign-in follows the host's client ID (github.com's built-in one, a server's only when
//! configured), and an address that is not a GitHub server is refused under the field.
//! GitHub is a replay of `lycoris-github`'s `ghes_sign_in` fixture (from
//! docs.github.com, GHES 3.21) with the server's inbox, or an inline 404; tokens are fake.

use std::sync::Arc;

use gpui::{Entity, TestAppContext, VisualTestContext};
use lycoris_app::accounts::{SignIn, SignInDialog};
use lycoris_app::{AppState, Shell};
use lycoris_github::ReplayTransport;
use lycoris_store::AccountKey;

use crate::support::{Dirs, test_services};

const TOKEN: &str = "ghp_FAKEenterprisetoken";

/// The app with `settings.toml` configuring a device-flow client ID for one server only
/// (github.com keeps the built-in one), answering from `transport`, with the sign-in dialog
/// open.
fn sign_in_dialog(
    transport: Arc<ReplayTransport>,
    cx: &mut TestAppContext,
) -> (Dirs, Entity<SignInDialog>, &mut VisualTestContext) {
    let dirs = Dirs::new();
    dirs.write_settings(
        "[[github.hosts]]\nhost = \"ghe.example.com\"\nclient_id = \"Iv1.0123456789abcdef\"\n",
    );
    let home = dirs.home();
    cx.update(|cx| {
        let mut services = test_services(Some(dirs.paths.clone()), Some(&home), cx);
        services.transport = transport;
        lycoris_app::init(services, cx);
    });
    let (shell, cx) = cx.add_window_view(Shell::new);
    cx.run_until_parked();
    cx.dispatch_action(SignIn);
    cx.run_until_parked();
    let dialog = shell
        .read_with(cx, |shell, _| shell.dialog().cloned())
        .and_then(|view| view.downcast::<SignInDialog>().ok())
        .expect("the sign-in dialog is open");
    (dirs, dialog, cx)
}

fn type_into(dialog: &Entity<SignInDialog>, server: &str, cx: &mut VisualTestContext) {
    let (field, token) = dialog.read_with(cx, |dialog, _| {
        (dialog.server_field().clone(), dialog.token_field().clone())
    });
    token.update(cx, |field, cx| field.set_text(TOKEN, cx));
    // Typed, the way an address arrives (only typing tells the dialog it changed).
    field.update_in(cx, |field, window, cx| {
        field.set_text("", cx);
        gpui::Focusable::focus_handle(field, cx).focus(window, cx);
    });
    cx.simulate_input(server);
    cx.run_until_parked();
}

/// The `ghes_sign_in` fixture's probe and profile check (its last exchange, a `GhesViewer`
/// query, is the client crate's own test of the GraphQL endpoint; the app never sends it),
/// then the server's quiet inbox: the inbox polls as soon as an account with classic scopes
/// signs in (`lycoris-state` `github/notifications.rs`), its next poll a day away.
fn enterprise_sign_in() -> ReplayTransport {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../lycoris-github/tests/fixtures/ghes_sign_in.json"
    );
    let fixture: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let mut exchanges = fixture["exchanges"].as_array().unwrap()[..2].to_vec();
    exchanges.push(serde_json::json!({
        "request": {
            "method": "GET",
            "url": "https://ghe.example.com/api/v3/notifications?all=true&is_done=false&per_page=50",
            "headers": { "authorization": format!("Bearer {TOKEN}") }
        },
        "response": {
            "status": 200,
            "headers": { "etag": "W/\"quiet\"", "x-poll-interval": "86400" },
            "body": []
        }
    }));
    ReplayTransport::from_json(&serde_json::json!({ "exchanges": exchanges }).to_string()).unwrap()
}

#[gpui::test]
fn a_token_signs_in_to_the_enterprise_server_the_address_names(cx: &mut TestAppContext) {
    let transport = Arc::new(enterprise_sign_in());
    let (_dirs, dialog, cx) = sign_in_dialog(transport.clone(), cx);
    assert!(
        dialog.read_with(cx, |dialog, _| dialog.offers_device_flow()),
        "github.com has the built-in client ID"
    );
    type_into(&dialog, " https://GHE.example.com/api/v3/ ", cx);
    dialog.read_with(cx, |dialog, cx| {
        assert_eq!(dialog.host(cx).unwrap().name(), "ghe.example.com");
        assert!(dialog.offers_device_flow(), "the server has a client ID");
    });
    dialog.update_in(cx, SignInDialog::sign_in_with_token);
    cx.run_until_parked();

    let mona = AccountKey::new("ghe.example.com", "mona");
    cx.update(|_, cx| {
        let session = AppState::global(cx).session.read(cx);
        assert!(session.account(&mona).is_some(), "{:?}", session.accounts());
        let client = session.client_for("ghe.example.com").unwrap();
        assert_eq!(client.host().api_version(), "2026-03-10");
    });
    let sent: Vec<String> = transport
        .requests()
        .iter()
        .map(|request| request.url().to_string())
        .collect();
    assert_eq!(
        sent.get(..2),
        Some(
            &[
                "https://ghe.example.com/api/v3/meta".to_owned(),
                "https://ghe.example.com/api/v3/user".to_owned(),
            ][..]
        ),
        "{sent:?}"
    );
}

#[gpui::test]
fn an_address_that_is_not_a_server_is_refused_under_the_server_field(cx: &mut TestAppContext) {
    let transport = Arc::new(
        ReplayTransport::from_json(
            r#"{"exchanges": [{
                "request": { "method": "GET", "url": "https://ghe.example.com/api/v3/meta" },
                "response": { "status": 404, "body": { "message": "Not Found" } }
            }]}"#,
        )
        .unwrap(),
    );
    let (_dirs, dialog, cx) = sign_in_dialog(transport.clone(), cx);

    // Not an address at all: said at once, nothing is sent.
    type_into(&dialog, "https://ghe.example.com/cli/cli", cx);
    dialog.update_in(cx, SignInDialog::sign_in_with_token);
    cx.run_until_parked();
    assert_eq!(
        dialog.read_with(cx, |dialog, _| dialog.error().map(ToString::to_string)),
        Some("Enter a server address such as github.example.com.".to_owned())
    );
    assert!(transport.requests().is_empty());

    // An address whose server does not answer as GitHub: refused before `GET /user`.
    type_into(&dialog, "ghe.example.com", cx);
    assert_eq!(
        dialog.read_with(cx, |dialog, _| dialog.error().cloned()),
        None
    );
    dialog.update_in(cx, SignInDialog::sign_in_with_token);
    cx.run_until_parked();
    assert_eq!(
        dialog.read_with(cx, |dialog, _| dialog.error().map(ToString::to_string)),
        Some(
            "ghe.example.com didn't answer as a GitHub Enterprise Server. Check the address."
                .to_owned()
        )
    );
    cx.update(|_, cx| {
        assert_eq!(
            AppState::global(cx).session.read(cx).accounts(),
            [] as [&lycoris_state::Account; 0]
        );
    });
    assert_eq!(transport.unmatched(), Vec::<String>::new());
    assert_eq!(transport.unused(), Vec::<String>::new());
}

fn click_create_token(cx: &mut VisualTestContext) {
    let button = cx
        .debug_bounds("create-token")
        .expect("the button that opens the token page is drawn");
    cx.simulate_click(button.center(), gpui::Modifiers::none());
    cx.run_until_parked();
}

/// "Create a token" opens the page that makes a classic token on the host the dialog signs in
/// to, with the scopes the app needs chosen: github.com while "Server" is empty, the server
/// once one is typed. An address that cannot be a host opens nothing and says so.
#[gpui::test]
fn create_a_token_opens_the_token_page_of_the_host_typed(cx: &mut TestAppContext) {
    let transport = Arc::new(ReplayTransport::from_json(r#"{"exchanges": []}"#).unwrap());
    let (_dirs, dialog, cx) = sign_in_dialog(transport.clone(), cx);

    type_into(&dialog, "https://ghe.example.com/cli/cli", cx);
    click_create_token(cx);
    assert_eq!(
        cx.opened_url(),
        None,
        "no page for an address that names no host"
    );
    assert_eq!(
        dialog.read_with(cx, |dialog, _| dialog.error().map(ToString::to_string)),
        Some("Enter a server address such as github.example.com.".to_owned())
    );

    type_into(&dialog, "", cx);
    click_create_token(cx);
    assert_eq!(
        cx.opened_url().as_deref(),
        Some(
            "https://github.com/settings/tokens/new?scopes=repo,read:org,workflow,user:email&description=Lycoris"
        )
    );

    type_into(&dialog, "https://GHE.example.com/", cx);
    click_create_token(cx);
    assert_eq!(
        cx.opened_url().as_deref(),
        Some(
            "https://ghe.example.com/settings/tokens/new?scopes=repo,read:org,workflow,user:email&description=Lycoris"
        )
    );
    assert!(
        transport.requests().is_empty(),
        "opening the page asks GitHub nothing"
    );
}

/// Only github.com has a built-in client ID: a server whose entry sets none offers the GitHub
/// CLI and a token, never the browser, and clearing the address brings the browser back.
#[gpui::test]
fn a_server_without_a_client_id_offers_only_the_cli_and_a_token(cx: &mut TestAppContext) {
    let transport = Arc::new(ReplayTransport::from_json(r#"{"exchanges": []}"#).unwrap());
    let (_dirs, dialog, cx) = sign_in_dialog(transport.clone(), cx);
    let offers = |dialog: &Entity<SignInDialog>, cx: &mut VisualTestContext| {
        dialog.read_with(cx, |dialog, _| dialog.offers_device_flow())
    };
    assert!(offers(&dialog, cx), "github.com has the built-in client ID");
    assert!(cx.debug_bounds("sign-in-browser").is_some());

    type_into(&dialog, "github.example.org", cx);
    assert!(!offers(&dialog, cx), "this server has no client ID");
    assert!(cx.debug_bounds("sign-in-browser").is_none());
    assert!(cx.debug_bounds("sign-in-gh").is_some());
    assert!(cx.debug_bounds("sign-in-token").is_some());

    type_into(&dialog, "ghe.example.com", cx);
    assert!(offers(&dialog, cx), "this server's entry sets a client ID");

    type_into(&dialog, "", cx);
    assert!(offers(&dialog, cx), "github.com again");
    assert!(cx.debug_bounds("sign-in-browser").is_some());
    assert!(
        transport.requests().is_empty(),
        "choosing a host asks GitHub nothing"
    );
}
