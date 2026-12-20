//! A small most-recently-used cache for history pages, diffs and commit file lists.
//!
//! Keys hold the snapshot generation the value was read at, so a refresh makes old entries
//! unreachable without walking the cache; they fall off the end as new ones arrive.
//!
//! A cache can also be bounded by size: each value is weighed (an estimate of its heap bytes)
//! when it is stored, the least recently used values leave until the total fits the budget,
//! and a value heavier than the whole budget is not kept at all. Diffs need this: one commit
//! touching tens of thousands of files weighs hundreds of megabytes, so a count alone would let
//! a handful of them stay resident.

use std::collections::VecDeque;
use std::sync::Arc;

/// At most `capacity` values and `budget` weighed bytes, most recently used first. Lookups
/// compare keys with `==`: keys (`LogQuery`, `DiffRequest`) are not hashable, and the cache is
/// a handful of entries.
#[derive(Debug)]
pub(crate) struct ReadCache<K, V> {
    entries: VecDeque<Entry<K, V>>,
    capacity: usize,
    budget: usize,
    weight: usize,
    weigh: fn(&V) -> usize,
}

#[derive(Debug)]
struct Entry<K, V> {
    key: K,
    value: Arc<V>,
    weight: usize,
}

impl<K: PartialEq, V> ReadCache<K, V> {
    /// A cache bounded by count only.
    pub(crate) fn new(capacity: usize) -> ReadCache<K, V> {
        ReadCache::weighed(capacity, usize::MAX, |_| 0)
    }

    /// A cache bounded by count and by `budget` bytes as `weigh` estimates them.
    pub(crate) fn weighed(
        capacity: usize,
        budget: usize,
        weigh: fn(&V) -> usize,
    ) -> ReadCache<K, V> {
        ReadCache {
            entries: VecDeque::with_capacity(capacity),
            capacity,
            budget,
            weight: 0,
            weigh,
        }
    }

    /// The value for `key`, which becomes the most recently used.
    pub(crate) fn get(&mut self, key: &K) -> Option<Arc<V>> {
        let index = self.entries.iter().position(|entry| entry.key == *key)?;
        let entry = self.entries.remove(index)?;
        let value = Arc::clone(&entry.value);
        self.entries.push_front(entry);
        Some(value)
    }

    /// Stores `value` for `key`, evicting the least recently used entries until the count and
    /// the budget hold. A value heavier than the whole budget is not stored (and evicts
    /// nothing); an older value for `key` goes either way.
    pub(crate) fn insert(&mut self, key: K, value: Arc<V>) {
        if let Some(index) = self.entries.iter().position(|entry| entry.key == key)
            && let Some(old) = self.entries.remove(index)
        {
            self.weight -= old.weight;
        }
        let weight = (self.weigh)(&value);
        if weight > self.budget {
            return;
        }
        self.weight += weight;
        self.entries.push_front(Entry { key, value, weight });
        while self.entries.len() > self.capacity || self.weight > self.budget {
            let Some(old) = self.entries.pop_back() else {
                break;
            };
            self.weight -= old.weight;
        }
    }

    /// The weighed bytes of the stored values.
    #[cfg(test)]
    pub(crate) fn weight(&self) -> usize {
        self.weight
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_least_recently_used_entry_is_evicted() {
        let mut cache = ReadCache::new(2);
        cache.insert(1, Arc::new("one"));
        cache.insert(2, Arc::new("two"));
        assert_eq!(cache.get(&1).as_deref(), Some(&"one"));
        cache.insert(3, Arc::new("three"));
        assert_eq!(cache.get(&2), None);
        assert_eq!(cache.get(&1).as_deref(), Some(&"one"));
        assert_eq!(cache.get(&3).as_deref(), Some(&"three"));
    }

    #[test]
    fn inserting_a_key_again_replaces_its_value() {
        let mut cache = ReadCache::new(2);
        cache.insert(1, Arc::new("old"));
        cache.insert(1, Arc::new("new"));
        cache.insert(2, Arc::new("two"));
        assert_eq!(cache.get(&1).as_deref(), Some(&"new"));
    }

    fn bytes(budget: usize) -> ReadCache<u8, Vec<u8>> {
        ReadCache::weighed(8, budget, Vec::len)
    }

    #[test]
    fn heavy_values_push_out_the_least_recently_used_until_the_budget_holds() {
        let mut cache = bytes(100);
        cache.insert(1, Arc::new(vec![0; 40]));
        cache.insert(2, Arc::new(vec![0; 40]));
        assert!(cache.get(&1).is_some(), "1 is now the most recent");
        cache.insert(3, Arc::new(vec![0; 40]));
        assert_eq!(cache.get(&2), None, "120 > 100: the least recent went");
        assert!(cache.get(&1).is_some() && cache.get(&3).is_some());
        assert_eq!(cache.weight(), 80);
        cache.insert(4, Arc::new(vec![0; 90]));
        assert_eq!(cache.weight(), 90, "both older values had to go");
        assert!(cache.get(&4).is_some());
    }

    #[test]
    fn a_value_heavier_than_the_budget_is_not_kept_and_keeps_the_rest() {
        let mut cache = bytes(100);
        cache.insert(1, Arc::new(vec![0; 30]));
        cache.insert(2, Arc::new(vec![0; 101]));
        assert_eq!(cache.get(&2), None);
        assert!(cache.get(&1).is_some());
        assert_eq!(cache.weight(), 30);
        // Replacing a value with one too heavy drops the old one too: it is stale.
        cache.insert(1, Arc::new(vec![0; 101]));
        assert_eq!(cache.get(&1), None);
        assert_eq!(cache.weight(), 0);
    }

    #[test]
    fn replacing_a_value_counts_only_the_new_weight() {
        let mut cache = bytes(100);
        cache.insert(1, Arc::new(vec![0; 60]));
        cache.insert(1, Arc::new(vec![0; 70]));
        assert_eq!(cache.weight(), 70);
        cache.insert(2, Arc::new(vec![0; 30]));
        assert!(cache.get(&1).is_some(), "70 + 30 fits");
    }
}
