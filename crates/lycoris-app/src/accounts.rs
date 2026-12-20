//! GitHub accounts in the interface: the sign-in dialog and the credential prompts git asks
//! the user.
//!
//! - [`SignIn`] opens the [`SignInDialog`] from anywhere: the palette, the first-run screen,
//!   Settings → Accounts, and the "Signed out" banner's Sign in button (this module registers
//!   the notice handler for `NoticeAction::SignIn`). The dialog signs in with the GitHub CLI's
//!   session, a pasted token, or the OAuth device flow when the host has a client ID:
//!   github.com always has one (Lycoris's own, or `[[github.hosts]] client_id`), a server
//!   only when its `client_id` is set; without one that path is not shown.
//! - [`AccountRow`] is the sidebar's account row and its menu ([`ToggleAccountMenu`]): switch
//!   the active repository's account, add an account, sign out. `binding` keeps the
//!   session's repository bindings in step with the workspace.
//! - `sso` handles the single sign-on banner's "Authorize": one banner per account
//!   and organisation, opening GitHub's authorisation page; it goes after the next success.
//! - [`PromptSheet`] answers what git or ssh asks during a network operation (a key
//!   passphrase, an unknown host key, a user name or password for another server). It opens
//!   on `SessionEvent::PromptAdded`, shows the oldest waiting prompt, and answers or cancels it
//!   through `Session::answer_prompt`. A dialog that was open when a prompt arrived (a clone
//!   in progress) is kept alive and comes back once every prompt is answered.
//!
//! # Invariants
//!
//! - Tokens and passphrases go straight from the field to the session; the views keep them
//!   only inside their masked text fields and never log them.
//! - A host key is trusted only by clicking "Trust host": Enter does not accept it.
//!
//! # Threading
//!
//! Everything here runs on the UI thread; sign-in network calls and secret-store writes run
//! inside `Session`'s own tasks.

mod actions;
mod binding;
mod popover;
mod prompt_sheet;
mod sign_in;
mod sso;

use gpui::{App, AppContext as _, Entity, Global, Window};
use lycoris_state::{Session, SessionEvent, Uploads};

use crate::commands::{Availability, Category, Command, CommandRegistry};
use crate::navigation::in_main_window;
use crate::notices::{self, HandlerKind};
use crate::{AppState, Shell};

pub use actions::{SignIn, ToggleAccountMenu};
pub use popover::{AccountRow, account_row};
pub use prompt_sheet::PromptSheet;
pub use sign_in::SignInDialog;

/// The app's one attachment upload queue.
struct UploadQueue(Entity<Uploads>);

impl Global for UploadQueue {}

/// The attachment upload queue the comment composers hand pasted and dropped files
/// to: refuses while `[uploads] enabled` is off, uploads with the repository's bound account.
pub fn uploads(cx: &App) -> Option<Entity<Uploads>> {
    cx.try_global::<UploadQueue>().map(|queue| queue.0.clone())
}

/// Registers the sign-in action, its palette command, the "Signed out" banner's Sign in
/// handler, and the prompt sheet that opens when git asks a question.
pub(crate) fn init(cx: &mut App) {
    cx.on_action(|_: &SignIn, cx| open_sign_in(cx));
    cx.on_action(|_: &ToggleAccountMenu, cx| popover::toggle(cx));
    CommandRegistry::register(
        Command::new(
            ToggleAccountMenu,
            popover::SWITCH_ACCOUNT,
            Category::Accounts,
        )
        .synonyms(&["account", "sign out", "add account", "user"])
        .available(Availability::Always),
        cx,
    );
    CommandRegistry::register(
        Command::new(SignIn, "Sign in to GitHub", Category::Accounts)
            .synonyms(&["log in", "login", "account", "token", "authenticate"])
            .available(Availability::Always),
        cx,
    );
    notices::register(
        HandlerKind::SignIn,
        |_, _, _: &mut Window, cx: &mut App| open_sign_in(cx),
        cx,
    );
    binding::init(cx);
    popover::init(cx);
    sso::init(cx);
    let state = AppState::global(cx);
    let (session, settings) = (state.session.clone(), state.settings.clone());
    let queue = cx.new(|_| Uploads::new(session, settings));
    cx.set_global(UploadQueue(queue));
    let session = AppState::global(cx).session.clone();
    cx.subscribe(&session, |session, event, cx| {
        if let SessionEvent::PromptAdded(_) = event {
            show_prompts(session, cx);
        }
    })
    .detach();
}

/// Opens the sign-in dialog in the main window, replacing any open dialog. Does nothing while
/// the main window is not open.
pub(crate) fn open_sign_in(cx: &mut App) {
    in_main_window(cx, |window, cx| {
        Shell::open_dialog(window, cx, SignInDialog::new);
    });
}

/// Shows the prompt sheet for the waiting prompts, unless it is already showing them or none
/// waits any more (git exited before the deferred open ran).
fn show_prompts(session: Entity<Session>, cx: &mut App) {
    in_main_window(cx, move |window, cx| {
        if session.read(cx).prompts().is_empty() {
            return;
        }
        let open = AppState::global(cx)
            .shell()
            .and_then(|shell| shell.read(cx).dialog().cloned());
        if open
            .as_ref()
            .is_some_and(|view| view.clone().downcast::<PromptSheet>().is_ok())
        {
            // The open sheet reads the queue while rendering; the new prompt waits its turn.
            return;
        }
        Shell::open_dialog(window, cx, |window, cx| {
            PromptSheet::new(session, open, window, cx)
        });
    });
}
