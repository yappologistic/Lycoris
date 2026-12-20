//! [`Hovercards`]: what is known about the issues, pull requests and users a text refers to
//! (`#123`, `owner/repo#9`, `@login`), for hover cards and for opening a
//! reference in the right screen (a number alone does not say whether it is an issue or a
//! pull request).
//!
//! # Where an answer comes from
//!
//! 1. What a view already holds. A list row or an open detail knows the item: the view
//!    hands it over with [`Hovercards::remember_item`], and nothing is requested.
//! 2. Memory: the last [`HOVERCARD_CAPACITY`] items and as many users, least recently used
//!    dropped first. Nothing is written to disk.
//! 3. GitHub: one GraphQL read (cost 1) per item or user per run. Callers asking for the
//!    same one while its read is in flight share that read. "Not there" is an answer and is
//!    kept like any other; a failed request (offline, rate limit) is not kept, so a later
//!    hover asks again.
//!
//! # Threading
//!
//! The model lives on the UI thread; requests run on the background executor through the
//! account's `Client`. One per app.

use std::collections::HashMap;
use std::hash::Hash;

use futures::channel::oneshot;
use gpui::{AppContext as _, Context, Entity, Task};
use lycoris_git::RemoteRepo;
use lycoris_github::{ApiError, ItemCard, RepoRef, UserCard};

use crate::session::Session;

/// How many items, and how many users, are remembered.
pub const HOVERCARD_CAPACITY: usize = 256;

/// The `capacity` most recently used entries of a map.
pub(super) struct Recent<K, V> {
    entries: HashMap<K, (V, u64)>,
    /// Counts uses; an entry's stamp is the count at its last use.
    clock: u64,
    capacity: usize,
}

impl<K: Hash + Eq + Clone, V> Recent<K, V> {
    pub(super) fn new(capacity: usize) -> Self {
        Recent {
            entries: HashMap::new(),
            clock: 0,
            capacity,
        }
    }

    /// The value of `key`, without counting as a use (drawing a card must not need `&mut`).
    pub(super) fn peek(&self, key: &K) -> Option<&V> {
        self.entries.get(key).map(|(value, _)| value)
    }

    /// Marks `key` as just used.
    pub(super) fn touch(&mut self, key: &K) {
        self.clock += 1;
        if let Some((_, stamp)) = self.entries.get_mut(key) {
            *stamp = self.clock;
        }
    }

    /// Keeps `value` as the most recently used, dropping the least recently used entry
    /// beyond the capacity.
    pub(super) fn insert(&mut self, key: K, value: V) {
        self.clock += 1;
        self.entries.insert(key, (value, self.clock));
        if self.entries.len() > self.capacity {
            let oldest = self
                .entries
                .iter()
                .min_by_key(|(_, (_, stamp))| *stamp)
                .map(|(key, _)| key.clone());
            if let Some(oldest) = oldest {
                self.entries.remove(&oldest);
            }
        }
    }

    /// Drops entries that do not satisfy `keep`.
    pub(super) fn retain(&mut self, mut keep: impl FnMut(&K, &V) -> bool) {
        self.entries.retain(|key, (value, _)| keep(key, value));
    }

    /// How many entries are currently kept.
    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }
}

/// An item's address: host, repository, number.
type ItemKey = (String, RepoRef, u64);
/// A user's address: host and login in lower case (logins are case-insensitive).
type UserKey = (String, String);

/// A read in flight and who waits for it.
struct Loading<T> {
    waiters: Vec<oneshot::Sender<Option<T>>>,
    _task: Task<()>,
}

/// What memory holds of an item or a user GitHub was asked about this run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Known<T> {
    /// It exists, and this is its card.
    Card(T),
    /// GitHub said there is none.
    Missing,
}

impl<T> Known<T> {
    /// The card, when there is one.
    pub fn card(self) -> Option<T> {
        match self {
            Known::Card(card) => Some(card),
            Known::Missing => None,
        }
    }
}

impl<'a, T> Known<&'a T> {
    /// What a remembered answer says.
    fn of(answer: Option<&'a T>) -> Self {
        answer.map_or(Known::Missing, Known::Card)
    }

    /// The same with a card of its own.
    #[must_use]
    pub fn cloned(self) -> Known<T>
    where
        T: Clone,
    {
        match self {
            Known::Card(card) => Known::Card(card.clone()),
            Known::Missing => Known::Missing,
        }
    }
}

/// What is known about referenced items and users this run.
pub struct Hovercards {
    session: Entity<Session>,
    /// `None` is "not there": asked, and GitHub has no such item.
    items: Recent<ItemKey, Option<ItemCard>>,
    users: Recent<UserKey, Option<UserCard>>,
    loading_items: HashMap<ItemKey, Loading<ItemCard>>,
    loading_users: HashMap<UserKey, Loading<UserCard>>,
}

impl std::fmt::Debug for Hovercards {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hovercards")
            .field("items", &self.items.entries.len())
            .field("users", &self.users.entries.len())
            .finish_non_exhaustive()
    }
}

fn item_key(repo: &RemoteRepo, number: u64) -> ItemKey {
    (
        repo.host.clone(),
        RepoRef::new(
            repo.owner.to_ascii_lowercase(),
            repo.name.to_ascii_lowercase(),
        ),
        number,
    )
}

fn user_key(host: &str, login: &str) -> UserKey {
    (host.to_owned(), login.to_ascii_lowercase())
}

impl Hovercards {
    /// Nothing known yet; reads go through `session`'s accounts.
    pub fn new(session: Entity<Session>) -> Hovercards {
        Hovercards {
            session,
            items: Recent::new(HOVERCARD_CAPACITY),
            users: Recent::new(HOVERCARD_CAPACITY),
            loading_items: HashMap::new(),
            loading_users: HashMap::new(),
        }
    }

    /// Item `number` of `repo` as far as memory knows it; `None` when it was never asked
    /// about.
    pub fn item(&self, repo: &RemoteRepo, number: u64) -> Option<Known<&ItemCard>> {
        self.items
            .peek(&item_key(repo, number))
            .map(|answer| Known::of(answer.as_ref()))
    }

    /// The user `login` on `host` as far as memory knows them (as [`Hovercards::item`]).
    pub fn user(&self, host: &str, login: &str) -> Option<Known<&UserCard>> {
        self.users
            .peek(&user_key(host, login))
            .map(|answer| Known::of(answer.as_ref()))
    }

    /// Keeps what a view already holds about an item (a list row, an open detail), so a
    /// hover or a click on a reference to it asks GitHub nothing.
    pub fn remember_item(&mut self, repo: &RemoteRepo, card: ItemCard) {
        self.items.insert(item_key(repo, card.number), Some(card));
    }

    /// Item `number` of `repo`: at once from memory, else from GitHub (one read, shared by
    /// everyone asking meanwhile). `None` when there is no such item, no account for the
    /// host, or the request failed. The entity notifies when a read ends.
    pub fn load_item(
        &mut self,
        repo: &RemoteRepo,
        number: u64,
        cx: &mut Context<'_, Self>,
    ) -> Task<Option<ItemCard>> {
        let key = item_key(repo, number);
        if let Some(known) = self.items.peek(&key).cloned() {
            self.items.touch(&key);
            return Task::ready(known);
        }
        let (sender, receiver) = oneshot::channel();
        if let Some(loading) = self.loading_items.get_mut(&key) {
            loading.waiters.push(sender);
        } else {
            let Some(client) = self.session.read(cx).client_for_repo(repo) else {
                return Task::ready(None);
            };
            let asked = RepoRef::new(repo.owner.clone(), repo.name.clone());
            let read =
                cx.background_spawn(async move { client.hovercard_item(&asked, number).await });
            let done = key.clone();
            let task = cx.spawn(async move |this, cx| {
                let answer = read.await;
                this.update(cx, |this, cx| {
                    let loading = this.loading_items.remove(&done);
                    let card = kept(answer, |card| this.items.insert(done, card));
                    for waiter in loading.into_iter().flat_map(|loading| loading.waiters) {
                        // A waiter that stopped waiting (the pointer left) is fine.
                        let _ = waiter.send(card.clone());
                    }
                    cx.notify();
                })
                .ok();
            });
            self.loading_items.insert(
                key,
                Loading {
                    waiters: vec![sender],
                    _task: task,
                },
            );
        }
        cx.background_spawn(async move { receiver.await.ok().flatten() })
    }

    /// The user `login` on `host`: at once from memory, else from GitHub (as
    /// [`Hovercards::load_item`]). `None` for a login that is not a user.
    pub fn load_user(
        &mut self,
        host: &str,
        login: &str,
        cx: &mut Context<'_, Self>,
    ) -> Task<Option<UserCard>> {
        let key = user_key(host, login);
        if let Some(known) = self.users.peek(&key).cloned() {
            self.users.touch(&key);
            return Task::ready(known);
        }
        let (sender, receiver) = oneshot::channel();
        if let Some(loading) = self.loading_users.get_mut(&key) {
            loading.waiters.push(sender);
        } else {
            let Some(client) = self.session.read(cx).client_for(host) else {
                return Task::ready(None);
            };
            let asked = login.to_owned();
            let read = cx.background_spawn(async move { client.hovercard_user(&asked).await });
            let done = key.clone();
            let task = cx.spawn(async move |this, cx| {
                let answer = read.await;
                this.update(cx, |this, cx| {
                    let loading = this.loading_users.remove(&done);
                    let card = kept(answer, |card| this.users.insert(done, card));
                    for waiter in loading.into_iter().flat_map(|loading| loading.waiters) {
                        let _ = waiter.send(card.clone());
                    }
                    cx.notify();
                })
                .ok();
            });
            self.loading_users.insert(
                key,
                Loading {
                    waiters: vec![sender],
                    _task: task,
                },
            );
        }
        cx.background_spawn(async move { receiver.await.ok().flatten() })
    }
}

/// What a read's `answer` means for its callers, after `keep` stored what is worth keeping:
/// the card, "not there" (kept: asking again would get the same answer), or a failure (not
/// kept).
fn kept<T: Clone>(answer: Result<T, ApiError>, keep: impl FnOnce(Option<T>)) -> Option<T> {
    match answer {
        Ok(card) => {
            keep(Some(card.clone()));
            Some(card)
        }
        Err(ApiError::NotFound) => {
            keep(None);
            None
        }
        Err(error) => {
            tracing::debug!(%error, "a hover card's read failed");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Recent;

    #[test]
    fn the_least_recently_used_entry_goes_first() {
        let mut recent = Recent::new(3);
        for key in 1..=3 {
            recent.insert(key, key * 10);
        }
        recent.touch(&1);
        recent.insert(4, 40);
        assert_eq!(recent.peek(&2), None, "2 was used longest ago");
        assert_eq!(recent.peek(&1), Some(&10), "1 was touched");
        assert_eq!(recent.peek(&3), Some(&30));
        assert_eq!(recent.peek(&4), Some(&40));
        assert_eq!(recent.entries.len(), 3);
    }

    #[test]
    fn inserting_a_key_again_replaces_its_value_without_growing() {
        let mut recent = Recent::new(2);
        recent.insert("a", 1);
        recent.insert("b", 2);
        recent.insert("a", 3);
        assert_eq!(recent.peek(&"a"), Some(&3));
        assert_eq!(recent.peek(&"b"), Some(&2));
        assert_eq!(recent.entries.len(), 2);
    }
}
