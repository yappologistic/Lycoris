//! The credential prompt sheet: what git or ssh asks during a network operation.
//!
//! git and ssh run Lycoris as their askpass program, and the session queues each question
//! (`Session::prompts`). The sheet shows the oldest one as a dialog: a masked field for a key
//! passphrase or a password, a plain field for a user name, and for an unknown SSH host the
//! host and its key fingerprint with an explicit "Trust host" button (Enter does not trust a
//! host). Answering or cancelling goes through `Session::answer_prompt`; the next question
//! then shows, and when none is left the sheet closes, bringing back the dialog it covered.
//!
//! git waits for the answer, and the repository's writes wait behind git, so nothing may hide
//! a waiting question: a dialog opened while the sheet asks (Ctrl+/, a background result)
//! does not replace it. The shell hands that dialog to the sheet ([`PromptSheet::cover`]),
//! which shows it once the last question is answered. A sheet left with nothing to ask (its
//! questions were withdrawn because git exited) closes on Escape like any dialog, asks the
//! next question itself if one comes while it is still on screen, and never closes a dialog
//! other than itself.

use gpui::{
    AnyView, AppContext as _, Context, Entity, EntityId, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString, Styled as _,
    Subscription, Window, div, prelude::FluentBuilder as _,
};
use lycoris_git::credential::{Prompt, SecretString};
use lycoris_git::display_safe;
use lycoris_state::{CredentialPrompt, PromptId, Session};
use lycoris_theme::ActiveTheme as _;
use lycoris_ui::{Button, Dialog, StyledExt as _, Surface, TextInput};

use crate::AppState;
use crate::shell::dialog_handler;

/// The prompt sheet's view. Its root element is the [`Dialog`].
pub struct PromptSheet {
    /// This sheet's entity, to tell whether it is the open dialog.
    id: EntityId,
    session: Entity<Session>,
    focus_handle: FocusHandle,
    /// The prompt on screen and the field its answer is typed in (`None` for a host key,
    /// which is answered by a button). A new field is made for each prompt, so an answer
    /// never stays in memory after it was sent.
    current: Option<(PromptId, Option<Entity<TextInput>>)>,
    /// The dialog that was open when the first prompt arrived (or the one opened over the
    /// sheet since, [`PromptSheet::cover`]) and the element in it that had focus; both come
    /// back afterwards.
    covered: Option<(AnyView, Option<FocusHandle>)>,
    /// Set once the sheet has closed; later queue changes must not close the dialog that came
    /// back in its place. Cleared again only while the closed sheet is still the open dialog
    /// and a new question arrives.
    closed: bool,
    _session_events: Subscription,
}

impl std::fmt::Debug for PromptSheet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PromptSheet")
            .field("current", &self.current.as_ref().map(|(id, _)| id))
            .field("covers_a_dialog", &self.covered.is_some())
            .finish_non_exhaustive()
    }
}

impl PromptSheet {
    /// A sheet for `session`'s waiting prompts, covering `covered` (the open dialog, kept
    /// alive until the sheet closes).
    pub fn new(
        session: Entity<Session>,
        covered: Option<AnyView>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let session_events = cx.observe_in(&session, window, |this, _, window, cx| {
            this.follow_queue(window, cx);
        });
        let mut sheet = Self {
            id: cx.entity_id(),
            session,
            focus_handle: cx.focus_handle(),
            current: None,
            covered: covered.map(|view| (view, window.focused(cx))),
            closed: false,
            _session_events: session_events,
        };
        sheet.follow_queue(window, cx);
        sheet
    }

    /// The prompt on screen.
    pub fn prompt(&self, cx: &gpui::App) -> Option<CredentialPrompt> {
        let id = self.current.as_ref()?.0;
        self.session
            .read(cx)
            .prompts()
            .into_iter()
            .find(|prompt| prompt.id == id)
    }

    /// The field the answer is typed in; `None` for a host key.
    pub fn field(&self) -> Option<&Entity<TextInput>> {
        self.current.as_ref().and_then(|(_, field)| field.as_ref())
    }

    /// Whether the sheet is still asking: a dialog opened now must wait behind it.
    pub fn is_asking(&self) -> bool {
        !self.closed && self.current.is_some()
    }

    /// Keeps `view`, a dialog opened while the sheet asks, to show when the sheet closes, with
    /// focus going back to `focus` (the element its build focused). It takes the place of any
    /// dialog the sheet covered, as it would have replaced that dialog on screen. The sheet
    /// keeps the focus.
    pub fn cover(
        &mut self,
        view: AnyView,
        focus: Option<FocusHandle>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.covered = Some((view, focus));
        match self.field() {
            Some(field) => field.focus_handle(cx).focus(window, cx),
            None => self.focus_handle.focus(window, cx),
        }
    }

    /// Forgets the covered dialog when it is `dialog`: its work ended while the sheet asked, so
    /// it does not come back.
    pub(crate) fn uncover(&mut self, dialog: EntityId) {
        if self.covers(dialog) {
            self.covered = None;
        }
    }

    /// Whether `dialog` waits behind this sheet and comes back after it.
    pub(crate) fn covers(&self, dialog: EntityId) -> bool {
        self.covered
            .as_ref()
            .is_some_and(|(view, _)| view.entity_id() == dialog)
    }

    /// Shows the oldest waiting prompt, or closes when none is left (all answered, or
    /// cancelled because git exited). A closed sheet still on screen (made after its
    /// questions were withdrawn) asks a new one itself: the shell leaves new questions to the
    /// sheet it shows.
    fn follow_queue(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let oldest = self.session.read(cx).prompts().into_iter().next();
        if self.closed {
            if oldest.is_none() || !self.is_shown(cx) {
                return;
            }
            self.closed = false;
        }
        match oldest {
            Some(prompt) if self.current.as_ref().map(|(id, _)| *id) == Some(prompt.id) => {}
            Some(prompt) => {
                let field = field_for(&prompt.prompt).map(|(placeholder, masked)| {
                    let field = cx.new(|cx| {
                        let field = TextInput::new(window, cx)
                            .surface(Surface::Raised)
                            .placeholder(placeholder);
                        if masked { field.masked() } else { field }
                    });
                    field.focus_handle(cx).focus(window, cx);
                    field
                });
                if field.is_none() {
                    self.focus_handle.focus(window, cx);
                }
                self.current = Some((prompt.id, field));
                cx.notify();
            }
            None => self.close(window, cx),
        }
    }

    /// Sends the typed answer (or `yes` for a host key).
    pub fn answer(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some((id, field)) = &self.current else {
            return;
        };
        let answer = match field {
            Some(field) => SecretString::new(field.read(cx).text()),
            None => SecretString::new("yes"),
        };
        let id = *id;
        self.session.update(cx, |session, cx| {
            session.answer_prompt(id, Some(answer), cx)
        });
        self.follow_queue(window, cx);
    }

    /// Cancels the prompt on screen: git or ssh gets no answer and the operation fails. A sheet
    /// with nothing left to ask just closes.
    pub fn cancel(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.closed {
            self.close(window, cx);
            return;
        }
        if let Some((id, _)) = &self.current {
            let id = *id;
            self.session
                .update(cx, |session, cx| session.answer_prompt(id, None, cx));
        }
        self.follow_queue(window, cx);
    }

    /// Whether this sheet is the shell's open dialog.
    fn is_shown(&self, cx: &gpui::App) -> bool {
        AppState::global(cx).shell().is_some_and(|shell| {
            shell
                .read(cx)
                .dialog()
                .is_some_and(|open| open.entity_id() == self.id)
        })
    }

    /// Closes the sheet, bringing back the dialog it covered. Only while the sheet is the open
    /// dialog: one made with nothing to ask (or no longer on screen) only marks itself closed,
    /// so it never closes another dialog, and Escape closes it once it shows.
    fn close(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.closed = true;
        self.current = None;
        let Some(shell) = AppState::global(cx).shell() else {
            return;
        };
        if !self.is_shown(cx) {
            return;
        }
        let covered = self.covered.take();
        let me = cx.entity().downgrade();
        // After this update: the shell looks at the open dialog (this sheet) when it shows the
        // covered one. By then a dialog opened after the last answer may have replaced the
        // sheet, or a new question re-armed it: then the sheet leaves things as they are.
        window.defer(cx, move |window, cx| {
            let still_closing = me
                .upgrade()
                .is_some_and(|sheet| sheet.read(cx).closed && sheet.read(cx).is_shown(cx));
            if !still_closing {
                return;
            }
            shell.update(cx, |shell, cx| match covered {
                Some((view, focus)) => {
                    shell.show_dialog_view(view, window, cx);
                    if let Some(focus) = focus {
                        focus.focus(window, cx);
                    }
                }
                None => shell.close_dialog(window, cx),
            });
        });
    }
}

/// The answer field a prompt needs: its placeholder and whether it is masked. `None` for a
/// host key, which is accepted with a button.
fn field_for(prompt: &Prompt) -> Option<(&'static str, bool)> {
    match prompt {
        Prompt::Passphrase { .. } => Some(("Passphrase", true)),
        Prompt::Password { .. } => Some(("Password", true)),
        Prompt::Username { .. } => Some(("Username", false)),
        Prompt::Other { .. } => Some(("Answer", true)),
        Prompt::HostKey { .. } => None,
    }
}

/// The dialog title, the explanation and the primary button's label for a prompt.
///
/// The key, host and URL come from the remote (a submodule's `.gitmodules` picks its URL,
/// user name included), so they are drawn through [`display_safe`]: a bidirectional override
/// in a user name could otherwise make "Sign in to" name another host than the one that
/// receives the answer.
fn wording(prompt: &Prompt) -> (SharedString, SharedString, &'static str) {
    match prompt {
        Prompt::Passphrase { key } => (
            "Unlock SSH key".into(),
            format!("ssh needs the passphrase for {}.", display_safe(key)).into(),
            "Unlock",
        ),
        Prompt::HostKey { host, .. } => (
            "Trust this host?".into(),
            format!(
                "{} is not a known host yet. Trust it only if this fingerprint matches the one the server publishes.",
                display_safe(host)
            )
            .into(),
            "Trust host",
        ),
        Prompt::Username { url } => (
            format!("Sign in to {}", display_safe(url)).into(),
            "git needs your user name for this server.".into(),
            "Sign in",
        ),
        Prompt::Password { url } => (
            format!("Sign in to {}", display_safe(url)).into(),
            "git needs your password for this server.".into(),
            "Sign in",
        ),
        Prompt::Other { text } => (
            "git is asking for input".into(),
            text.trim().to_owned().into(),
            "Send",
        ),
    }
}

impl Focusable for PromptSheet {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for PromptSheet {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let prompt = self.prompt(cx);
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let field = self.current.as_ref().and_then(|(_, field)| field.clone());
        let (title, body, confirm) = prompt.as_ref().map_or_else(
            || (SharedString::default(), SharedString::default(), "Send"),
            |prompt| wording(&prompt.prompt),
        );
        let fingerprint = prompt.as_ref().and_then(|prompt| match &prompt.prompt {
            Prompt::HostKey { fingerprint, .. } => Some(fingerprint.clone()),
            _ => None,
        });
        let is_host_key = fingerprint.is_some();
        Dialog::new("credential-prompt", title)
            // A host key is trusted only by clicking: Enter does nothing there.
            .when(!is_host_key, |dialog| {
                dialog.on_confirm(dialog_handler(cx, Self::answer))
            })
            .on_cancel(dialog_handler(cx, Self::cancel))
            .child(
                div()
                    .id("credential-prompt-body")
                    .track_focus(&self.focus_handle)
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(div().text_color(colors.text_secondary).child(body))
                    .when_some(fingerprint, |body, fingerprint| {
                        body.child(
                            div()
                                .debug_selector(|| "host-key-fingerprint".into())
                                .px_2()
                                .py_1()
                                .rounded(lycoris_theme::metrics::RADIUS_SM)
                                .bg(colors.chip_fill)
                                .font_family(typography.code_family.clone())
                                .type_style(typography.code_sm())
                                .child(fingerprint),
                        )
                    })
                    .children(field),
            )
            .footer(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        Button::new("prompt-cancel", "Cancel")
                            .ghost()
                            .on_click(cx.listener(|this, _, window, cx| this.cancel(window, cx))),
                    )
                    .child(
                        Button::new("prompt-confirm", confirm)
                            .primary()
                            .on_click(cx.listener(|this, _, window, cx| this.answer(window, cx))),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A user name in a submodule's URL may carry a right-to-left override; drawn
    /// as is, the title would name a host the answer never goes to.
    #[test]
    fn a_prompt_names_its_host_without_characters_that_reorder_it() {
        let spoof = "https://moc.buhtig\u{202E}@evil.example";
        for prompt in [
            Prompt::Username { url: spoof.into() },
            Prompt::Password { url: spoof.into() },
            Prompt::Passphrase { key: spoof.into() },
            Prompt::HostKey {
                host: spoof.into(),
                fingerprint: "SHA256:abc".into(),
                message: String::new(),
            },
        ] {
            let (title, text, _) = wording(&prompt);
            for shown in [&title, &text] {
                assert!(!shown.contains('\u{202E}'), "{shown}");
            }
            assert!(
                title.contains("\u{FFFD}@evil.example") || text.contains("\u{FFFD}@evil.example"),
                "the hidden character is marked where it was: {title} / {text}"
            );
        }
        let (title, ..) = wording(&Prompt::Username {
            url: "https://github.com".into(),
        });
        assert_eq!(title.as_ref(), "Sign in to https://github.com");
    }
}
