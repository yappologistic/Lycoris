//! [`BoundedImageCache`]: an image cache for remote pictures (avatars) that keeps decoded images
//! within a byte budget and lets failed loads try again after a while.
//!
//! GPUI keeps every image an `img(url)` loads for the whole session unless the element names an
//! image cache. A list that scrolls through thousands of authors would hold every picture it
//! ever showed, decoded (four bytes a pixel) and again in the GPU atlas. Images drawn through
//! this cache instead stay within [`BoundedImageCache::new`]'s budget: when a newly loaded image
//! takes the total over it, those drawn longest ago are dropped from the cache and from every
//! window's atlas, and load again if they come back into view.
//!
//! GPUI also keeps a failed load (offline at start, a server error) as failed for good. Here a
//! failure is forgotten once `retry_after` has passed, so the next draw asks again; a source
//! that keeps failing is asked at most once per `retry_after`. Each new failure also drops the
//! failures whose wait is over (the next draw would ask again anyway), so sources that fail
//! once and scroll away are not kept for the whole session.
//!
//! # The avatar cache
//!
//! [`BoundedImageCache::share_with_avatars`] names the one cache every [`crate::Avatar`] draws
//! through unless it is given another. A cache provided to a window's element tree (GPUI's
//! `image_cache` element) reaches the elements drawn inside it, but not the layers GPUI draws
//! deferred (menus, pickers, popovers), which is where long lists of people appear; the shared
//! cache is found by the avatar itself, so it holds wherever the avatar is drawn.
//!
//! Time comes from GPUI's executor clock, so tests move it with `advance_clock`.
//!
//! # Threading
//!
//! UI thread only: the cache is an entity that `img` elements consult while drawing. Loading
//! and decoding run on GPUI's background executor, as for any `img`.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    App, AppContext as _, Entity, Global, ImageCache, ImageCacheError, ImageCacheItem, RenderImage,
};
use gpui::{Resource, Window};

/// One source's load and what the cache knows about it.
struct Entry {
    item: ImageCacheItem,
    /// The draw count when it was last drawn (higher is more recent).
    drawn: u64,
    /// The decoded size, once loaded.
    bytes: Option<usize>,
    /// When the load was first seen to have failed.
    failed_at: Option<Instant>,
}

/// A GPUI [`ImageCache`] holding at most `budget` bytes of decoded images, the least recently
/// drawn dropped first, and retrying failed loads after `retry_after` (see the module docs).
///
/// Use it with `img(url).image_cache(&cache)`, or [`crate::Avatar::image_cache`].
pub struct BoundedImageCache {
    entries: HashMap<u64, Entry>,
    budget: usize,
    retry_after: Duration,
    /// Total decoded bytes held by loaded entries, kept in sync for O(1) checks.
    cached_bytes: usize,
    /// Number of entries currently holding a failure record (`failed_at.is_some()`).
    failed_count: usize,
    /// Earliest failure timestamp currently in `entries`, so expired failures are pruned
    /// lazily on subsequent loads (not only when another failure occurs).
    earliest_failure: Option<Instant>,
    /// Counts draws, to order entries by recency.
    draws: u64,
}

/// The cache [`crate::Avatar`]s draw through when they name none.
struct AvatarImages(Entity<BoundedImageCache>);

impl Global for AvatarImages {}

impl std::fmt::Debug for BoundedImageCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BoundedImageCache")
            .field("entries", &self.entries.len())
            .field("bytes", &self.bytes())
            .field("budget", &self.budget)
            .finish_non_exhaustive()
    }
}

impl BoundedImageCache {
    /// Maximum number of failed-load records kept within `retry_after`, bounding memory
    /// when scrolling long lists while offline or against an unreachable image host.
    pub const MAX_FAILED_ENTRIES: usize = 512;

    /// A cache keeping at most `budget` bytes of decoded images and asking a failed source again
    /// after `retry_after`. Its images leave every window's atlas when the cache is released.
    pub fn new(budget: usize, retry_after: Duration, cx: &mut App) -> Entity<BoundedImageCache> {
        let cache = cx.new(|_| BoundedImageCache {
            entries: HashMap::new(),
            budget,
            retry_after,
            cached_bytes: 0,
            failed_count: 0,
            earliest_failure: None,
            draws: 0,
        });
        cx.observe_release(&cache, |cache, cx| {
            for (_, entry) in cache.entries.drain() {
                if let Some(Ok(image)) = entry.item.get() {
                    cx.drop_image(image, None);
                }
            }
        })
        .detach();
        cache
    }

    /// Makes `cache` the one every [`crate::Avatar`] without a cache of its own draws
    /// through, wherever it is drawn (see the module docs). The app sets it once, at start.
    pub fn share_with_avatars(cache: &Entity<BoundedImageCache>, cx: &mut App) {
        cx.set_global(AvatarImages(cache.clone()));
    }

    /// The cache [`Self::share_with_avatars`] named, if any.
    pub fn of_avatars(cx: &App) -> Option<Entity<BoundedImageCache>> {
        cx.try_global::<AvatarImages>()
            .map(|images| images.0.clone())
    }

    /// The decoded bytes the cache holds now.
    pub fn bytes(&self) -> usize {
        self.cached_bytes
    }

    /// How many sources the cache holds (loading, loaded or failed).
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the cache holds nothing.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Drops the least recently drawn loaded images, never `keep`, until the total fits the
    /// budget.
    fn shrink(&mut self, keep: u64, window: &mut Window, cx: &mut App) {
        while self.cached_bytes > self.budget {
            let oldest = self
                .entries
                .iter()
                .filter(|(key, entry)| **key != keep && entry.bytes.is_some())
                .min_by_key(|(_, entry)| entry.drawn)
                .map(|(key, _)| *key);
            let Some(entry) = oldest.and_then(|key| self.entries.remove(&key)) else {
                return;
            };
            if let Some(bytes) = entry.bytes {
                self.cached_bytes = self.cached_bytes.saturating_sub(bytes);
            }
            if let Some(Ok(image)) = entry.item.get() {
                cx.drop_image(image, Some(window));
            }
        }
    }

    /// Drops the failed loads whose wait is over: they hold no image, and the next draw of
    /// their source starts a new load anyway.
    fn forget_expired_failures(&mut self, now: Instant) {
        let retry_after = self.retry_after;
        let mut earliest: Option<Instant> = None;
        let mut failed_count = 0usize;
        self.entries.retain(|_, entry| match entry.failed_at {
            None => true,
            Some(failed) if now.saturating_duration_since(failed) < retry_after => {
                failed_count += 1;
                earliest = Some(match earliest {
                    Some(cur) => cur.min(failed),
                    None => failed,
                });
                true
            }
            Some(_) => false,
        });
        self.failed_count = failed_count;
        self.earliest_failure = earliest;
    }

    /// Drops the oldest failed entries (never `keep`) until at most
    /// [`BoundedImageCache::MAX_FAILED_ENTRIES`] failure records remain.
    fn cap_failures(&mut self, keep: u64) {
        while self.failed_count > Self::MAX_FAILED_ENTRIES {
            let oldest = self
                .entries
                .iter()
                .filter(|(key, entry)| **key != keep && entry.failed_at.is_some())
                .min_by_key(|(_, entry)| entry.drawn)
                .map(|(key, _)| *key);
            let Some(key) = oldest else {
                return;
            };
            self.entries.remove(&key);
            self.failed_count = self.failed_count.saturating_sub(1);
        }
        self.earliest_failure = self
            .entries
            .values()
            .filter_map(|entry| entry.failed_at)
            .min();
    }
}

/// The decoded size of every frame of `image`.
fn decoded_bytes(image: &RenderImage) -> usize {
    (0..image.frame_count())
        .filter_map(|frame| image.as_bytes(frame))
        .map(<[u8]>::len)
        .sum()
}

impl ImageCache for BoundedImageCache {
    fn load(
        &mut self,
        resource: &Resource,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Result<Arc<RenderImage>, ImageCacheError>> {
        let key = gpui::hash(resource);
        let now = cx.background_executor().now();
        let retry_after = self.retry_after;
        if self
            .earliest_failure
            .is_some_and(|earliest| now.saturating_duration_since(earliest) >= retry_after)
        {
            self.forget_expired_failures(now);
        }
        self.draws += 1;
        let draws = self.draws;
        let entry = self.entries.entry(key).or_insert_with(|| Entry {
            item: ImageCacheItem::new(resource, cx),
            drawn: draws,
            bytes: None,
            failed_at: None,
        });
        entry.drawn = draws;
        let result = entry.item.use_image(window);
        let mut newly_loaded = false;
        let mut newly_failed = false;
        match &result {
            Some(Ok(image)) if entry.bytes.is_none() => {
                let bytes = decoded_bytes(image);
                entry.bytes = Some(bytes);
                self.cached_bytes = self.cached_bytes.saturating_add(bytes);
                newly_loaded = true;
            }
            Some(Err(_)) if entry.failed_at.is_none() => {
                entry.failed_at = Some(now);
                self.failed_count += 1;
                self.earliest_failure = Some(match self.earliest_failure {
                    Some(cur) => cur.min(now),
                    None => now,
                });
                newly_failed = true;
            }
            _ => {}
        }
        if newly_loaded {
            self.shrink(key, window, cx);
        } else if newly_failed {
            self.forget_expired_failures(now);
            if self.failed_count > Self::MAX_FAILED_ENTRIES {
                self.cap_failures(key);
            }
        }
        result
    }
}
