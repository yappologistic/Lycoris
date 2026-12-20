//! [`ItemSearch`]: the results of the search screen: issues and pull
//! requests across repositories matching a query in GitHub's search syntax.
//!
//! # Requests
//!
//! GitHub's search has a budget of its own (30 requests a minute), and typing produces a
//! query per keystroke, so the model spends requests carefully:
//!
//! - **Debounce.** A changed query is asked [`SEARCH_DEBOUNCE`] after the last change; a
//!   newer change drops the older one, also while its request is in flight (latest wins).
//! - **Pace.** Requests start at least [`SEARCH_MIN_INTERVAL`] apart, whatever asks for
//!   them: typing, Enter, the screen showing again or the refresh timer.
//! - **Memory first.** The last [`SEARCH_CAPACITY`] queries keep their results (in memory,
//!   this run): a query seen before shows its results in the same update, and is asked
//!   again only once they are older than [`SEARCH_MIN_INTERVAL`].
//! - **Only while shown.** A shown model refreshes its query every [`SEARCH_REFRESH`] and
//!   when it is shown again; a hidden model asks nothing, and drops what was waiting.
//!
//! # Threading
//!
//! The model lives on the UI thread; requests run on the background executor through the
//! host's default account.

use std::time::{Duration, Instant};

use gpui::{AppContext as _, Context, Entity, Task};
use lycoris_github::{SearchItem, SearchItemsPage};

use super::hovercards::Recent;
use crate::session::Session;

/// How long a changed query waits for the next keystroke before it is asked.
pub const SEARCH_DEBOUNCE: Duration = Duration::from_millis(300);

/// The least time between the starts of two search requests.
pub const SEARCH_MIN_INTERVAL: Duration = Duration::from_secs(2);

/// How often a shown search is asked again.
pub const SEARCH_REFRESH: Duration = Duration::from_mins(5);

/// How many queries keep their results.
pub const SEARCH_CAPACITY: usize = 32;

/// What a query found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchResults {
    /// How many items match in all (GitHub reaches the first 1,000).
    pub total: u64,
    /// The results read so far, in GitHub's order.
    pub items: Vec<SearchItem>,
    /// The cursor of the next page, when there is one.
    next: Option<String>,
    /// When the first page was read.
    read_at: Instant,
}

impl SearchResults {
    /// Whether GitHub has more results than were read.
    pub fn has_more(&self) -> bool {
        self.next.is_some()
    }
}

/// A host and a query on it.
type Key = (String, String);

/// The search screen's query and its results.
pub struct ItemSearch {
    session: Entity<Session>,
    /// The host searched: one with an account.
    host: Option<String>,
    /// The query, trimmed; empty searches nothing.
    query: String,
    results: Recent<Key, SearchResults>,
    /// Whether a request for the current query is waiting or in flight.
    loading: bool,
    /// Why the last request for the current query failed.
    error: Option<String>,
    shown: bool,
    /// When the last request started.
    last_request: Option<Instant>,
    /// The wait and the request for the current query; replacing it drops the older one.
    pending: Option<Task<()>>,
    /// The next page being read.
    more: Option<Task<()>>,
    /// The refresh timer, while shown.
    refresh: Option<Task<()>>,
    /// Requests started, for the request budget's tests.
    requests: u64,
}

impl std::fmt::Debug for ItemSearch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ItemSearch")
            .field("host", &self.host)
            .field("query", &self.query)
            .field("shown", &self.shown)
            .field("loading", &self.loading)
            .finish_non_exhaustive()
    }
}

impl ItemSearch {
    /// A hidden search with no query; requests go through `session`'s accounts.
    pub fn new(session: Entity<Session>) -> ItemSearch {
        ItemSearch {
            session,
            host: None,
            query: String::new(),
            results: Recent::new(SEARCH_CAPACITY),
            loading: false,
            error: None,
            shown: false,
            last_request: None,
            pending: None,
            more: None,
            refresh: None,
            requests: 0,
        }
    }

    /// The query searched for.
    pub fn query(&self) -> &str {
        &self.query
    }

    /// The host searched.
    pub fn host(&self) -> Option<&str> {
        self.host.as_deref()
    }

    /// What the current query found, as far as it is known.
    pub fn results(&self) -> Option<&SearchResults> {
        self.results.peek(&self.key()?)
    }

    /// Whether a request for the current query is waiting or in flight.
    pub fn is_loading(&self) -> bool {
        self.loading
    }

    /// Why the last request for the current query failed, in GitHub's words.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// How many search requests were started.
    pub fn requests(&self) -> u64 {
        self.requests
    }

    /// Searches `host` from now on (the first account's host, unless the user picks).
    pub fn set_host(&mut self, host: Option<String>, cx: &mut Context<'_, Self>) {
        if self.host == host {
            return;
        }
        self.host = host;
        self.changed(SEARCH_DEBOUNCE, cx);
    }

    /// Searches for `query` from now on: its remembered results show at once, and GitHub is
    /// asked after the debounce.
    pub fn set_query(&mut self, query: &str, cx: &mut Context<'_, Self>) {
        let query = query.trim();
        if query == self.query {
            return;
        }
        query.clone_into(&mut self.query);
        self.changed(SEARCH_DEBOUNCE, cx);
    }

    /// Asks for the current query without the debounce (Enter). Still paced.
    pub fn submit(&mut self, cx: &mut Context<'_, Self>) {
        self.ask_after(Duration::ZERO, cx);
    }

    /// The screen shows or hides. Showing asks again for results that are no longer fresh
    /// and starts the refresh timer; hiding stops every request and timer.
    pub fn set_shown(&mut self, shown: bool, cx: &mut Context<'_, Self>) {
        if self.shown == shown {
            return;
        }
        self.shown = shown;
        if shown {
            self.changed(Duration::ZERO, cx);
            self.refresh = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(SEARCH_REFRESH).await;
                    let alive = this.update(cx, |this, cx| this.ask_after(Duration::ZERO, cx));
                    if alive.is_err() {
                        return;
                    }
                }
            }));
        } else {
            self.pending = None;
            self.more = None;
            self.refresh = None;
            self.loading = false;
            cx.notify();
        }
    }

    /// Reads the next page of the current query's results, if there is one.
    pub fn load_more(&mut self, cx: &mut Context<'_, Self>) {
        if self.more.is_some() || !self.shown {
            return;
        }
        let Some(key) = self.key() else {
            return;
        };
        let Some(cursor) = self
            .results
            .peek(&key)
            .and_then(|results| results.next.clone())
        else {
            return;
        };
        let Some(client) = self.session.read(cx).client_for(&key.0) else {
            return;
        };
        let wait = self.wait_for_pace(Duration::ZERO, cx);
        let query = key.1.clone();
        self.more = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let started = this.update(cx, |this, cx| this.note_request(cx));
            if started.is_err() {
                return;
            }
            let asked = cursor.clone();
            let read =
                cx.background_spawn(async move { client.search_items(&query, Some(&asked)).await });
            let page = read.await;
            this.update(cx, |this, cx| {
                this.more = None;
                match page {
                    Ok(page) => this.append(&key, &cursor, page),
                    Err(error) => tracing::debug!(%error, "a search's next page failed"),
                }
                cx.notify();
            })
            .ok();
        }));
    }

    /// The key of the current query; `None` without a host or a query.
    fn key(&self) -> Option<Key> {
        let host = self.host.clone()?;
        (!self.query.is_empty()).then(|| (host, self.query.clone()))
    }

    /// The query or the host changed, or the screen shows again: remembered results show
    /// now; GitHub is asked after `delay` unless they are fresh.
    fn changed(&mut self, delay: Duration, cx: &mut Context<'_, Self>) {
        self.error = None;
        self.more = None;
        let now = cx.background_executor().now();
        let fresh = self.results().is_some_and(|results| {
            now.saturating_duration_since(results.read_at) < SEARCH_MIN_INTERVAL
        });
        if fresh {
            self.pending = None;
            self.loading = false;
        } else {
            self.ask_after(delay, cx);
        }
        cx.notify();
    }

    /// How long a request wanted in `delay` must wait so requests stay
    /// [`SEARCH_MIN_INTERVAL`] apart.
    fn wait_for_pace(&self, delay: Duration, cx: &Context<'_, Self>) -> Duration {
        let now = cx.background_executor().now();
        let paced = self.last_request.map_or(Duration::ZERO, |last| {
            (last + SEARCH_MIN_INTERVAL).saturating_duration_since(now)
        });
        delay.max(paced)
    }

    /// Counts a request that starts now.
    fn note_request(&mut self, cx: &Context<'_, Self>) {
        self.last_request = Some(cx.background_executor().now());
        self.requests += 1;
    }

    /// Asks GitHub for the current query after `delay` (and the pace), replacing whatever
    /// was waiting or in flight, a next page's read included: that page continues the listing
    /// being replaced and would repeat rows that moved. Nothing while hidden,
    /// without a query or without an account.
    fn ask_after(&mut self, delay: Duration, cx: &mut Context<'_, Self>) {
        self.pending = None;
        self.more = None;
        self.loading = false;
        if !self.shown {
            return;
        }
        let Some(key) = self.key() else {
            cx.notify();
            return;
        };
        let wait = self.wait_for_pace(delay, cx);
        self.loading = true;
        self.pending = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            // The client is read when the request starts: the account may have changed.
            let client = this.update(cx, |this, cx| {
                let client = this.session.read(cx).client_for(&key.0);
                if client.is_some() {
                    this.note_request(cx);
                }
                client
            });
            let Ok(client) = client else {
                return;
            };
            let page = match client {
                Some(client) => {
                    let query = key.1.clone();
                    let read =
                        cx.background_spawn(async move { client.search_items(&query, None).await });
                    read.await.map_err(|error| error.to_string())
                }
                None => Err("Sign in to GitHub to search.".to_owned()),
            };
            this.update(cx, |this, cx| {
                this.loading = false;
                match page {
                    Ok(page) => {
                        let results = SearchResults {
                            total: page.total,
                            items: page.items,
                            next: page.next,
                            read_at: cx.background_executor().now(),
                        };
                        this.results.insert(key, results);
                        this.error = None;
                    }
                    Err(error) => this.error = Some(error),
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// Adds `page`, read after `cursor`, to the results of `key`, unless those results moved
    /// on meanwhile: a refresh that replaced the first page (with another next cursor) makes
    /// the page belong to an older listing, which would repeat rows and continue the old
    /// chain, so it is dropped.
    fn append(&mut self, key: &Key, cursor: &str, page: SearchItemsPage) {
        let Some(mut results) = self.results.peek(key).cloned() else {
            return;
        };
        if results.next.as_deref() != Some(cursor) {
            return;
        }
        results.total = page.total;
        results.items.extend(page.items);
        results.next = page.next;
        self.results.insert(key.clone(), results);
    }
}
