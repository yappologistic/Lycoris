//! The sign-in dialog: the GitHub CLI's session, a pasted token, or the
//! OAuth device flow.
//!
//! The dialog lists the ways to sign in to github.com, or to the GitHub Enterprise Server
//! typed in its "Server" field (an address such as `https://github.example.com`,
//! normalised to `https://<host>`; the session asks the server `GET /api/v3/meta` first, so an
//! address that is not a GitHub server says so). "Use the GitHub CLI session" asks `gh`
//! for its token (it stays with `gh` and is asked for again when needed). A pasted token is
//! checked with `GET /user` and kept in the Secret Service; it works on every host, and
//! "Create a token" opens the host's page that makes one, with the scopes Lycoris needs
//! already chosen. "Sign in with browser" runs the device flow. It appears for github.com,
//! with Lycoris's own OAuth App unless `settings.toml` names another client ID, and for a
//! server only when `settings.toml` configures a client ID for it.
//!
//! On success the dialog closes, unless there is something to read first: the account was
//! already signed in (nothing was added: the browser, `gh` or the token was that account),
//! classic scopes the token lacks (with what breaks without each), a fine-grained token's
//! limits, or no Secret Service (the sign-in then lasts until Lycoris quits). Failures show
//! under the method that failed, in plain words.

use gpui::{
    AnyElement, App, AppContext as _, ClipboardItem, Context, Entity, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString, Styled as _,
    Subscription, Task, Window, div, prelude::FluentBuilder as _,
};
use lycoris_assets::IconName;
use lycoris_github::auth::{DEFAULT_SCOPES, DeviceFlowError};
use lycoris_github::{ApiError, GITHUB_COM, Host, Secret, TransportError};
use lycoris_state::{DeviceSignIn, DeviceSignInState, SignInError, SignedIn};
use lycoris_theme::{ActiveTheme as _, TypeStyle};
use lycoris_ui::{
    Button, Dialog, Icon, IconButton, IconButtonSize, Spinner, StyledExt as _, Surface, TextInput,
    TextInputEvent,
};

use crate::AppState;
use crate::shell::{close_dialog, close_if_shown, dialog_handler};

/// A way to sign in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Method {
    GhCli,
    Token,
    /// Not a way to sign in: an address in the "Server" field that cannot be a host.
    Server,
}

/// Where the dialog stands.
#[derive(Debug)]
enum Stage {
    /// Showing the methods; `failed` is the last failure, under the method it belongs to.
    Choose {
        working: Option<Method>,
        failed: Option<(Method, SharedString)>,
    },
    /// The device flow runs; its entity holds the code and the outcome.
    Device(Entity<DeviceSignIn>),
    /// Signed in, with notes the user should read before the dialog closes.
    Done(SignedIn),
}

/// The sign-in dialog's view. Its root element is the [`Dialog`].
pub struct SignInDialog {
    focus_handle: FocusHandle,
    /// The host to sign in to; empty means github.com.
    server: Entity<TextInput>,
    token: Entity<TextInput>,
    /// The device flow's client ID for the host typed, when it has one.
    client_id: Option<String>,
    stage: Stage,
    /// The sign-in in flight (latest wins).
    task: Option<Task<()>>,
    /// Follows the running device flow.
    device_events: Option<Subscription>,
    _token_events: Subscription,
    _server_events: Subscription,
}

impl std::fmt::Debug for SignInDialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SignInDialog")
            .field("stage", &self.stage)
            .field("device_flow", &self.client_id.is_some())
            .finish_non_exhaustive()
    }
}

/// The OAuth client ID the browser sign-in (the device flow) uses for `host`, as the settings
/// resolve it (`GitHubSettings::device_flow_client_id`: the configured one, else the built-in
/// one for github.com); `None` when there is none, and only the GitHub CLI and a token are
/// offered.
fn device_flow_client_id(host: &str, cx: &App) -> Option<String> {
    AppState::global(cx)
        .settings
        .read(cx)
        .settings()
        .github
        .device_flow_client_id(host)
        .map(str::to_owned)
}

/// What the token made on the page "Create a token" opens is called there, so its owner can
/// tell it apart in GitHub's token list.
const TOKEN_DESCRIPTION: &str = "Lycoris";

/// The page of `host` that creates a classic personal access token, with the scopes the app
/// needs chosen and a description filled in: `/settings/tokens/new`, the same path on
/// github.com and on a GitHub Enterprise Server. The scopes are the ones the browser sign-in
/// asks for ([`DEFAULT_SCOPES`]) without `offline_access`, which only an OAuth app can
/// request. A host name holds no character that needs escaping in a URL (`Host::new`), and
/// neither does a scope.
fn new_token_url(host: &Host) -> String {
    let scopes: Vec<&str> = DEFAULT_SCOPES
        .iter()
        .copied()
        .filter(|scope| *scope != "offline_access")
        .collect();
    format!(
        "https://{}/settings/tokens/new?scopes={}&description={TOKEN_DESCRIPTION}",
        host.name(),
        scopes.join(",")
    )
}

/// The host an address in the "Server" field names: github.com when it is empty.
fn host_for(address: &str) -> Option<Host> {
    if address.trim().is_empty() {
        return Host::new(GITHUB_COM).ok();
    }
    Host::from_address(address).ok()
}

impl SignInDialog {
    /// The dialog with the token field focused.
    pub fn new(window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let token = cx.new(|cx| {
            TextInput::new(window, cx)
                .surface(Surface::Raised)
                .placeholder("Personal access token")
                .masked()
        });
        let server = cx.new(|cx| {
            TextInput::new(window, cx)
                .surface(Surface::Raised)
                .placeholder(GITHUB_COM)
        });
        let server_events = cx.subscribe(&server, |this, _, event, cx| {
            if *event == TextInputEvent::Changed {
                this.server_changed(cx);
            }
        });
        let client_id = device_flow_client_id(GITHUB_COM, cx);
        let token_events = cx.subscribe(&token, |this, _, event, cx| {
            // Editing the token clears its old error.
            if *event == TextInputEvent::Changed
                && let Stage::Choose { failed, .. } = &mut this.stage
                && failed
                    .as_ref()
                    .is_some_and(|(method, _)| *method == Method::Token)
            {
                *failed = None;
                cx.notify();
            }
        });
        token.focus_handle(cx).focus(window, cx);
        Self {
            focus_handle: cx.focus_handle(),
            server,
            token,
            client_id,
            stage: Stage::Choose {
                working: None,
                failed: None,
            },
            task: None,
            device_events: None,
            _token_events: token_events,
            _server_events: server_events,
        }
    }

    /// The "Server" field: empty for github.com, else a GitHub Enterprise Server's address.
    pub fn server_field(&self) -> &Entity<TextInput> {
        &self.server
    }

    /// The host the dialog signs in to, or `None` while the "Server" field holds something
    /// that cannot be a host.
    pub fn host(&self, cx: &App) -> Option<Host> {
        host_for(self.server.read(cx).text())
    }

    /// A new address: the browser sign-in follows the host's client ID, and an error about
    /// the old address goes.
    fn server_changed(&mut self, cx: &mut Context<'_, Self>) {
        self.client_id = self
            .host(cx)
            .and_then(|host| device_flow_client_id(host.name(), cx));
        if let Stage::Choose { failed, .. } = &mut self.stage
            && failed.is_some()
        {
            *failed = None;
        }
        cx.notify();
    }

    /// The host to sign in to; shows the error under the "Server" field when there is none.
    fn host_or_complain(&mut self, cx: &mut Context<'_, Self>) -> Option<Host> {
        let host = self.host(cx);
        if host.is_none() {
            self.set_failed(
                Method::Server,
                "Enter a server address such as github.example.com.".into(),
                cx,
            );
        }
        host
    }

    /// Whether the device flow is offered (the host typed has a client ID).
    pub fn offers_device_flow(&self) -> bool {
        self.client_id.is_some()
    }

    /// The token field.
    pub fn token_field(&self) -> &Entity<TextInput> {
        &self.token
    }

    /// The message under the method that failed last, if any.
    pub fn error(&self) -> Option<&SharedString> {
        match &self.stage {
            Stage::Choose { failed, .. } => failed.as_ref().map(|(_, message)| message),
            Stage::Device(_) | Stage::Done(_) => None,
        }
    }

    /// The running device flow, while the dialog shows its code.
    pub fn device_sign_in(&self) -> Option<&Entity<DeviceSignIn>> {
        match &self.stage {
            Stage::Device(device) => Some(device),
            Stage::Choose { .. } | Stage::Done(_) => None,
        }
    }

    /// The sign-in the dialog reports, when it stayed open to show notes about it.
    pub fn signed_in(&self) -> Option<&SignedIn> {
        match &self.stage {
            Stage::Done(signed_in) => Some(signed_in),
            Stage::Choose { .. } | Stage::Device(_) => None,
        }
    }

    /// What the Done stage tells the user about the sign-in, one line each; empty on the
    /// other stages.
    pub fn notes(&self) -> Vec<SharedString> {
        self.signed_in().map_or_else(Vec::new, notes)
    }

    /// Signs in with the GitHub CLI's session.
    pub fn sign_in_with_gh(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(host) = self.host_or_complain(cx) else {
            return;
        };
        let session = AppState::global(cx).session.clone();
        let task = session.update(cx, |session, cx| session.sign_in_with_gh(host, cx));
        self.wait_for(Method::GhCli, task, window, cx);
    }

    /// Signs in with the pasted token.
    pub fn sign_in_with_token(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let text = self.token.read(cx).text().trim().to_owned();
        if text.is_empty() {
            self.set_failed(Method::Token, "Paste a token first.".into(), cx);
            return;
        }
        let Some(host) = self.host_or_complain(cx) else {
            return;
        };
        let session = AppState::global(cx).session.clone();
        let task = session.update(cx, |session, cx| {
            session.sign_in_with_token(host, Secret::new(text), cx)
        });
        self.wait_for(Method::Token, task, window, cx);
    }

    /// Opens the page that creates a token on the host typed, in the browser; an address
    /// that cannot be a host is said under the "Server" field instead.
    pub fn open_token_page(&mut self, cx: &mut Context<'_, Self>) {
        if let Some(host) = self.host_or_complain(cx) {
            crate::github_status::open_web(&new_token_url(&host), cx);
        }
    }

    /// Starts the device flow and follows it until it signs in. Does nothing unless
    /// [`Self::offers_device_flow`].
    pub fn start_device_flow(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let (Some(client_id), Some(host)) = (self.client_id.clone(), self.host(cx)) else {
            return;
        };
        let session = AppState::global(cx).session.clone();
        let device = session.update(cx, |session, cx| {
            session.start_device_sign_in(host, client_id, cx)
        });
        self.device_events =
            Some(
                cx.subscribe_in(&device, window, |this, _, state, window, cx| match state {
                    DeviceSignInState::SignedIn(signed_in) => {
                        this.finish(signed_in.clone(), window, cx);
                    }
                    _ => cx.notify(),
                }),
            );
        self.stage = Stage::Device(device);
        // The token field is no longer drawn: the dialog keeps focus for Esc.
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    /// Waits for a sign-in started with `method`.
    fn wait_for(
        &mut self,
        method: Method,
        task: Task<Result<SignedIn, SignInError>>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.stage = Stage::Choose {
            working: Some(method),
            failed: None,
        };
        cx.notify();
        self.task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.task = None;
                match result {
                    Ok(signed_in) => this.finish(signed_in, window, cx),
                    // An address that is not a GitHub server is the "Server" field's error.
                    Err(error @ SignInError::NotAServer { .. }) => {
                        this.set_failed(Method::Server, error_message(&error), cx);
                    }
                    Err(error) => this.set_failed(method, error_message(&error), cx),
                }
            });
        }));
    }

    /// A sign-in succeeded: close, or first show what the user should know about it. The
    /// pasted token leaves the field either way: the session holds it now.
    fn finish(&mut self, signed_in: SignedIn, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.token.update(cx, |field, cx| field.set_text("", cx));
        if notes(&signed_in).is_empty() {
            close_if_shown(cx.entity_id(), window, cx);
        } else {
            self.stage = Stage::Done(signed_in);
            // The token field is no longer drawn: the dialog takes focus, so Enter and Esc
            // close it.
            self.focus_handle.focus(window, cx);
            cx.notify();
        }
    }

    fn set_failed(&mut self, method: Method, message: SharedString, cx: &mut Context<'_, Self>) {
        self.stage = Stage::Choose {
            working: None,
            failed: Some((method, message)),
        };
        cx.notify();
    }

    /// Back to the methods, after a device flow that failed.
    fn back_to_methods(&mut self, cx: &mut Context<'_, Self>) {
        self.device_events = None;
        self.stage = Stage::Choose {
            working: None,
            failed: None,
        };
        cx.notify();
    }

    /// The dialog's primary action, also run by Enter.
    fn confirm(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        match &self.stage {
            Stage::Choose { working: None, .. } => self.sign_in_with_token(window, cx),
            Stage::Choose { .. } | Stage::Device(_) => {}
            Stage::Done(_) => close_dialog(window, cx),
        }
    }

    /// Closes the dialog; a running device flow stops polling.
    fn cancel(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if let Stage::Device(device) = &self.stage {
            device.update(cx, DeviceSignIn::cancel);
        }
        self.task = None;
        close_dialog(window, cx);
    }

    fn render_methods(
        &self,
        working: Option<Method>,
        failed: Option<&(Method, SharedString)>,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors;
        let busy = working.is_some();
        let error_for = |method: Method| {
            failed
                .filter(|(failed, _)| *failed == method)
                .map(|(_, message)| field_error(message.clone(), cx))
        };
        let host_name = self
            .host(cx)
            .map_or_else(|| GITHUB_COM.to_owned(), |host| host.name().to_owned());
        let server = method_section(
            "Server",
            "github.com, or your GitHub Enterprise Server's address.",
            cx,
        )
        .child(self.server.clone())
        .children(error_for(Method::Server));
        let device = self.client_id.is_some().then(|| {
            method_section(
                "Sign in with your browser",
                format!("Approve Lycoris on {host_name} with a one-time code."),
                cx,
            )
            .child(
                // A flex row, so the button hugs its label.
                div().flex().child(
                    Button::new("sign-in-browser", "Sign in with browser")
                        .primary()
                        .disabled(busy)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.start_device_flow(window, cx);
                        })),
                ),
            )
        });
        let gh = method_section(
            "Use the GitHub CLI session",
            "Lycoris asks gh for its token whenever it needs one and never copies it.",
            cx,
        )
        .child(
            div().flex().child(
                Button::new("sign-in-gh", "Use GitHub CLI session")
                    .loading(working == Some(Method::GhCli))
                    .disabled(busy)
                    .on_click(cx.listener(|this, _, window, cx| this.sign_in_with_gh(window, cx))),
            ),
        )
        .children(error_for(Method::GhCli));
        let token = method_section(
            "Paste a personal access token",
            "A classic token with repo, read:org, workflow and user:email, or a fine-grained token.",
            cx,
        )
        .child(self.token.clone())
        .child(
            // A flex row, so the button hugs its label.
            div().flex().child(
                Button::new("create-token", format!("Create a token on {host_name}"))
                    .ghost()
                    .icon(IconName::ExternalLink)
                    .on_click(cx.listener(|this, _, _, cx| this.open_token_page(cx))),
            ),
        )
        .children(error_for(Method::Token));
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(server)
            .children(device)
            .child(gh)
            .child(
                div()
                    .h(lycoris_theme::metrics::HAIRLINE)
                    .bg(colors.border_subtle),
            )
            .child(token)
            .into_any_element()
    }

    fn render_device(device: &Entity<DeviceSignIn>, cx: &mut Context<'_, Self>) -> AnyElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let state = device.read(cx).state().clone();
        let status = |icon: Option<IconName>, text: SharedString| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .text_color(colors.text_secondary)
                .map(|row| match icon {
                    Some(icon) => row.child(Icon::new(icon).color(colors.text_secondary)),
                    None => row.child(Spinner::new("device-wait")),
                })
                .child(text)
        };
        match state {
            DeviceSignInState::Requesting => {
                status(None, "Asking GitHub for a code…".into()).into_any_element()
            }
            DeviceSignInState::Finishing => {
                status(None, "Finishing sign-in…".into()).into_any_element()
            }
            DeviceSignInState::Waiting {
                user_code,
                verification_uri,
            } => {
                let code_style = TypeStyle {
                    weight: typography.md_medium().weight,
                    ..typography.xxl()
                };
                let copy_code = user_code.clone();
                let open_code = user_code.clone();
                div()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(div().text_color(colors.text_secondary).child(format!(
                        "Enter this code on {}",
                        display_url(&verification_uri)
                    )))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .debug_selector(|| "device-code".into())
                                    .font_family(typography.code_family)
                                    .type_style(code_style)
                                    .text_color(colors.text_primary)
                                    .child(user_code),
                            )
                            .child(
                                IconButton::new("copy-device-code", IconName::Copy)
                                    .size(IconButtonSize::Sm)
                                    .tooltip("Copy code", None)
                                    .on_click(move |_, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            copy_code.clone(),
                                        ));
                                    }),
                            ),
                    )
                    .child(div().child(
                        Button::new("open-device-page", "Copy code and open browser").on_click(
                            move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(open_code.clone()));
                                // The address comes from the host the user signs in to, which
                                // may be any GitHub Enterprise server: only a web page opens.
                                crate::github_status::open_web(&verification_uri, cx);
                            },
                        ),
                    ))
                    .child(status(
                        None,
                        "Waiting for you to finish in the browser…".into(),
                    ))
                    .into_any_element()
            }
            DeviceSignInState::Failed(error) => div()
                .flex()
                .flex_col()
                .gap_4()
                .child(field_error(error_message(&error), cx))
                .child(div().child(
                    Button::new("device-retry", device_retry_label(&error)).on_click(cx.listener(
                        |this, _, window, cx| {
                            if matches!(this.stage, Stage::Device(_)) {
                                this.back_to_methods(cx);
                                this.start_device_flow(window, cx);
                            }
                        },
                    )),
                ))
                .into_any_element(),
            DeviceSignInState::Cancelled | DeviceSignInState::SignedIn(_) => {
                status(Some(IconName::Check), "Done".into()).into_any_element()
            }
        }
    }

    fn render_done(signed_in: &SignedIn, cx: &mut Context<'_, Self>) -> AnyElement {
        let colors = cx.theme().colors;
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(Icon::new(IconName::CircleCheck).color(colors.success))
                    .child(format!("Signed in as {}", signed_in.account.login)),
            )
            .children(notes(signed_in).into_iter().map(|note| {
                div()
                    .flex()
                    .gap_2()
                    .text_color(colors.text_secondary)
                    .child(Icon::new(IconName::TriangleAlert).color(colors.warning))
                    .child(div().flex_1().child(note))
            }))
            .into_any_element()
    }
}

impl Focusable for SignInDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for SignInDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let (body, footer): (AnyElement, Vec<AnyElement>) = match &self.stage {
            Stage::Choose { working, failed } => {
                let working = *working;
                let failed = failed.clone();
                let body = self.render_methods(working, failed.as_ref(), cx);
                let sign_in = Button::new("sign-in-token", "Sign in with token")
                    .loading(working == Some(Method::Token))
                    .disabled(working.is_some())
                    // The browser button is the primary when it exists (one primary per dialog).
                    .when(self.client_id.is_none(), Button::primary)
                    .on_click(cx.listener(|this, _, window, cx| this.sign_in_with_token(window, cx)));
                (body, vec![cancel_button(cx), sign_in.into_any_element()])
            }
            Stage::Device(device) => {
                let device = device.clone();
                (Self::render_device(&device, cx), vec![cancel_button(cx)])
            }
            Stage::Done(signed_in) => {
                let done = Button::new("sign-in-done", "Done")
                    .primary()
                    .on_click(cx.listener(|_, _, window, cx| close_dialog(window, cx)));
                (
                    Self::render_done(signed_in, cx),
                    vec![done.into_any_element()],
                )
            }
        };
        Dialog::new("sign-in", "Sign in to GitHub")
            .on_confirm(dialog_handler(cx, Self::confirm))
            .on_cancel(dialog_handler(cx, Self::cancel))
            .child(
                div()
                    .id("sign-in-body")
                    .track_focus(&self.focus_handle)
                    .child(body),
            )
            .footer(div().flex().gap_2().children(footer))
    }
}

/// A method's heading and hint, with room below for its control.
fn method_section(
    title: &'static str,
    hint: impl Into<SharedString>,
    cx: &Context<'_, SignInDialog>,
) -> gpui::Div {
    let theme = cx.theme();
    div().flex().flex_col().gap_2().child(
        div()
            .flex()
            .flex_col()
            .child(div().type_style(theme.typography.md_medium()).child(title))
            .child(
                div()
                    .type_style(theme.typography.sm())
                    .text_color(theme.colors.text_tertiary)
                    .child(hint.into()),
            ),
    )
}

/// An error message under a control.
fn field_error(message: SharedString, cx: &Context<'_, SignInDialog>) -> gpui::Div {
    let theme = cx.theme();
    div()
        .debug_selector(|| "sign-in-error".into())
        .type_style(theme.typography.sm())
        .text_color(theme.colors.danger)
        .child(message)
}

fn cancel_button(cx: &mut Context<'_, SignInDialog>) -> AnyElement {
    Button::new("sign-in-cancel", "Cancel")
        .ghost()
        .on_click(cx.listener(|this, _, window, cx| this.cancel(window, cx)))
        .into_any_element()
}

/// `https://github.com/login/device` shown as `github.com/login/device`.
fn display_url(url: &str) -> &str {
    url.strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url)
}

/// What the user should know about a sign-in before the dialog closes.
fn notes(signed_in: &SignedIn) -> Vec<SharedString> {
    let mut notes: Vec<SharedString> = Vec::new();
    if signed_in.existing_account {
        let (host, login) = (&signed_in.account.host, &signed_in.account.login);
        notes.push(
            format!(
                "{login} was already signed in, so no account was added. To add another, switch \
                 accounts on {host} in your browser (or sign out there) and sign in again."
            )
            .into(),
        );
    }
    notes.extend(
        signed_in
            .missing_scopes
            .iter()
            .map(|(scope, breaks)| format!("The token lacks {scope}: {breaks}.").into()),
    );
    if signed_in.fine_grained {
        notes.push(
            "This is a fine-grained token: repositories and pull requests work, notifications don't."
                .into(),
        );
    }
    if !signed_in.remembered {
        notes.push("No keyring is available, so this sign-in lasts until Lycoris quits.".into());
    }
    notes
}

/// A sign-in failure in plain words, with the next step.
fn error_message(error: &SignInError) -> SharedString {
    match error {
        SignInError::Rejected => {
            "GitHub rejected this token. Check that it is copied in full and has not expired."
                .into()
        }
        SignInError::NotAServer { host } => format!(
            "{host} didn't answer as a GitHub Enterprise Server. Check the address."
        )
        .into(),
        SignInError::NoGhSession { host } => format!(
            "The GitHub CLI isn't signed in to {host}. Run gh auth login --hostname {host} in a terminal, or paste a token."
        )
        .into(),
        SignInError::Device(DeviceFlowError::Expired) => "The code expired.".into(),
        SignInError::Device(DeviceFlowError::Denied) => {
            "Authorization was cancelled on GitHub.".into()
        }
        SignInError::Device(DeviceFlowError::Disabled) => {
            "This app doesn't allow browser sign-in. Paste a token instead.".into()
        }
        SignInError::Device(DeviceFlowError::Api(error)) | SignInError::Api(error) => {
            api_message(error)
        }
        SignInError::Device(other) => format!("Sign-in failed: {other}.").into(),
    }
}

fn api_message(error: &ApiError) -> SharedString {
    match error {
        ApiError::Transport(TransportError::Connect(_) | TransportError::Timeout(_)) => {
            "Can't reach GitHub. Check your connection and try again.".into()
        }
        other => format!("GitHub returned an error: {other}.").into(),
    }
}

/// The button that starts the device flow again after `error`.
fn device_retry_label(error: &SignInError) -> &'static str {
    match error {
        SignInError::Device(DeviceFlowError::Expired) => "Get a new code",
        _ => "Try again",
    }
}
