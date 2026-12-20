//! Hover cards and what the app knows about the items a text refers to.
//!
//! - [`known_item`] answers from what is in memory: the [`Hovercards`] model's recent
//!   answers, else the rows and details the screens hold (`sources`), which it then
//!   remembers. It never requests anything, so a hover or a click on a reference to an item
//!   that a list shows costs GitHub nothing.
//! - [`load_item`] and [`load_user`] ask GitHub for what is not known: one read per item or
//!   user per run, shared by everyone asking meanwhile.
//! - `card` is the card itself: the 300 ms wait over a reference and its drawing; `anchor`
//!   tells it which reference of a text the pointer is on.
//!
//! Memory is one set of accounts' view of GitHub: when the session's accounts change, or a
//! repository is bound to another account, everything remembered is forgotten, so nothing
//! read with one account's token shows under another.
//!
//! # Threading
//!
//! Lookups in memory run on the UI thread and read only entities; the reads GitHub answers
//! run on the background executor inside the model.

mod anchor;
mod card;
mod sources;

use gpui::{App, AppContext as _, Entity, Global, Task};
use lycoris_git::RemoteRepo;
use lycoris_github::{ItemCard, UserCard};
use lycoris_state::{Hovercards, Known, Session, SessionEvent};
use lycoris_store::AccountKey;

pub(crate) use self::anchor::anchored;
pub use self::card::{HOVER_DELAY, HoverCard, shown};
pub(crate) use self::card::{has_card, item_state, overlay};
use self::card::{leave, point_at};
use crate::AppState;

/// The app's one [`Hovercards`] model, and the accounts whose answers it remembers.
struct Model {
    cards: Entity<Hovercards>,
    /// The session's accounts when `cards` was made. A card is one account's view of
    /// GitHub (a private repository's item, a person's private details), so when these
    /// change `cards` is replaced by an empty model: see [`forget_on_account_change`].
    accounts: Vec<AccountKey>,
}

impl Global for Model {}

/// Creates the model over the session's accounts, and replaces it whenever another account
/// may answer for a host or a repository from then on.
pub(crate) fn init(cx: &mut App) {
    let session = AppState::global(cx).session.clone();
    let cards = cx.new(|_| Hovercards::new(session.clone()));
    let accounts = account_keys(&session, cx);
    cx.set_global(Model { cards, accounts });
    cx.observe(&session, |session, cx| {
        forget_on_account_change(&session, cx);
    })
    .detach();
    cx.subscribe(&session, |session, event: &SessionEvent, cx| {
        // A repository bound to another account is answered by that account from now on.
        if matches!(event, SessionEvent::BindingsChanged(_)) {
            forget(&session, cx);
        }
    })
    .detach();
    card::init(cx);
}

fn account_keys(session: &Entity<Session>, cx: &App) -> Vec<AccountKey> {
    let accounts = session.read(cx).accounts();
    accounts
        .into_iter()
        .map(|account| account.key.clone())
        .collect()
}

/// Forgets every remembered card when the session's accounts are no longer the ones the
/// cards were read with (an account added, removed or signed out): what one account's token
/// fetched is never shown under another. The model is keyed by host alone, so replacing it
/// is how the app keeps it to the accounts in use; a card asked for again costs one read.
fn forget_on_account_change(session: &Entity<Session>, cx: &mut App) {
    let known = cx.try_global::<Model>().map(|model| &model.accounts);
    if known.is_some_and(|known| *known != account_keys(session, cx)) {
        forget(session, cx);
    }
}

/// Replaces the model by one that knows nothing. A read still running ends for whoever
/// waits for it and is not remembered.
fn forget(session: &Entity<Session>, cx: &mut App) {
    let cards = cx.new(|_| Hovercards::new(session.clone()));
    let accounts = account_keys(session, cx);
    cx.set_global(Model { cards, accounts });
}

/// The model, once `init` ran. Tests read what it remembers.
pub fn model(cx: &App) -> Option<Entity<Hovercards>> {
    cx.try_global::<Model>().map(|model| model.cards.clone())
}

/// What memory knows of item `number` of `repo`, without asking GitHub: its card, that
/// GitHub said this run that there is none, or `None` when nothing is known. An item found
/// in a screen's rows or open detail is remembered.
pub(crate) fn known_item(repo: &RemoteRepo, number: u64, cx: &mut App) -> Option<Known<ItemCard>> {
    let model = model(cx)?;
    if let Some(known) = model.read(cx).item(repo, number) {
        return Some(known.cloned());
    }
    let card = sources::item(repo, number, cx)?;
    model.update(cx, |model, _| model.remember_item(repo, card.clone()));
    Some(Known::Card(card))
}

/// Item `number` of `repo`: from memory when [`known_item`] has it, else from GitHub.
/// `None` when there is none, no account for the host, or the request failed.
pub(crate) fn load_item(repo: &RemoteRepo, number: u64, cx: &mut App) -> Task<Option<ItemCard>> {
    if let Some(known) = known_item(repo, number, cx) {
        return Task::ready(known.card());
    }
    match model(cx) {
        Some(model) => model.update(cx, |model, cx| model.load_item(repo, number, cx)),
        None => Task::ready(None),
    }
}

/// The user `login` on `host`: from memory, else from GitHub.
pub(crate) fn load_user(host: &str, login: &str, cx: &mut App) -> Task<Option<UserCard>> {
    match model(cx) {
        Some(model) => model.update(cx, |model, cx| model.load_user(host, login, cx)),
        None => Task::ready(None),
    }
}
