//! Locking and unlocking a conversation, shared by issues and pull requests.
//!
//! "Lock conversation…" in a detail's more menu opens [`LockDialog`]: the reason GitHub shows
//! publicly (off-topic, too heated, resolved, spam, or none) as radio buttons, then "Lock
//! conversation". "Unlock conversation" needs no dialog. The screen sends the write
//! (`WriteRequest::lock_conversation` / `unlock_conversation`) through its scope with the
//! change applied at once, so the header's "Locked" chip and the composer follow in the
//! click's frame and roll back if GitHub refuses (the scope's write error shows inline).
//!
//! Who may lock: people with write access, as GitHub's REST page says (the Moderate role may
//! lock issues too, but GraphQL reports it like Read, so it is not offered). On a locked
//! conversation they keep commenting; everyone else's composer is disabled with GitHub's
//! reason ([`crate::screens::issues`]' and the pull request's lock texts).

use gpui::{
    App, Context, FocusHandle, Focusable, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, SharedString, Styled as _, Window, div,
};
use lycoris_github::{LockReason, RepoPermission};
use lycoris_theme::ActiveTheme as _;
use lycoris_ui::{Button, Dialog, Radio, StyledExt as _};

use crate::Shell;
use crate::shell::{close_dialog, dialog_handler};

/// The more-menu entry that opens [`LockDialog`].
pub(crate) const LOCK_ENTRY: &str = "Lock conversation…";
/// The more-menu entry that unlocks at once.
pub(crate) const UNLOCK_ENTRY: &str = "Unlock conversation";

/// Whether a viewer with `permission` is offered Lock and Unlock.
pub(crate) fn can_lock(permission: RepoPermission) -> bool {
    permission.can_write()
}

/// The quiet words beside the header's state: "Locked", or "Locked as too heated".
pub(crate) fn locked_words(reason: LockReason) -> SharedString {
    match reason.words() {
        Some(words) => format!("Locked as {words}").into(),
        None => "Locked".into(),
    }
}

/// What the dialog does with the chosen reason (`None`: no reason).
type OnLock = Box<dyn Fn(Option<LockReason>, &mut Window, &mut App)>;

/// "Lock conversation on #n": the optional reason, then Lock.
pub(crate) struct LockDialog {
    focus: FocusHandle,
    number: u64,
    /// The reason picked; `None` for no reason (the first choice).
    reason: Option<LockReason>,
    on_lock: OnLock,
}

impl std::fmt::Debug for LockDialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LockDialog")
            .field("number", &self.number)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl LockDialog {
    /// Opens the dialog for conversation `number`; `on_lock` sends the lock with the reason
    /// picked.
    pub(crate) fn open(
        number: u64,
        on_lock: impl Fn(Option<LockReason>, &mut Window, &mut App) + 'static,
        window: &mut Window,
        cx: &mut App,
    ) {
        Shell::open_dialog(window, cx, |_, cx| LockDialog {
            focus: cx.focus_handle(),
            number,
            reason: None,
            on_lock: Box::new(on_lock),
        });
    }

    fn confirm(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        (self.on_lock)(self.reason, window, cx);
        close_dialog(window, cx);
    }

    #[expect(
        clippy::unused_self,
        reason = "the dialog's cancel handler takes the view"
    )]
    fn cancel(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        close_dialog(window, cx);
    }
}

impl Focusable for LockDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for LockDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let view = cx.entity().downgrade();
        let choices = std::iter::once((None, "No reason"))
            .chain(
                LockReason::CHOICES
                    .into_iter()
                    .map(|reason| (Some(reason), reason.label().unwrap_or_default())),
            )
            .enumerate()
            .map(|(index, (reason, label))| {
                let view = view.clone();
                div()
                    .debug_selector(move || format!("lock-reason-{index}"))
                    .child(
                        Radio::new(("lock-reason", index), self.reason == reason)
                            .label(label)
                            .on_select(move |_, cx| {
                                let _ = view.update(cx, |this, cx| {
                                    this.reason = reason;
                                    cx.notify();
                                });
                            }),
                    )
            });
        Dialog::new(
            "lock-dialog",
            format!("Lock conversation on #{}", self.number),
        )
        .on_confirm(dialog_handler(cx, Self::confirm))
        .on_cancel(dialog_handler(cx, Self::cancel))
        .child(
            div()
                .track_focus(&self.focus)
                .debug_selector(|| "lock-dialog".into())
                .flex()
                .flex_col()
                .gap_3()
                .child(
                    div()
                        .type_style(typography.sm())
                        .text_color(colors.text_secondary)
                        .child(
                            "Only collaborators will be able to comment. The reason is \
                                 shown publicly.",
                        ),
                )
                .children(choices),
        )
        .footer(
            Button::new("lock-cancel", "Cancel")
                .ghost()
                .on_click(cx.listener(|this, _, window, cx| this.cancel(window, cx))),
        )
        .footer(
            Button::new("lock-confirm", "Lock conversation")
                .primary()
                .on_click(cx.listener(|this, _, window, cx| this.confirm(window, cx))),
        )
    }
}

#[cfg(test)]
mod tests {
    use lycoris_github::{LockReason, RepoPermission};

    use super::{can_lock, locked_words};

    #[test]
    fn only_write_access_locks_and_the_words_name_the_reason() {
        assert!(can_lock(RepoPermission::Write));
        assert!(!can_lock(RepoPermission::Triage));
        assert!(!can_lock(RepoPermission::Read));
        assert_eq!(
            locked_words(LockReason::TooHeated).as_ref(),
            "Locked as too heated"
        );
        assert_eq!(locked_words(LockReason::Unknown).as_ref(), "Locked");
    }
}
