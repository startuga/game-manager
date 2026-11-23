//! Generation-guarded async request caches shared across `app/` subsystems.
//!
//! - [`AsyncMap`]: per-key cached values with per-key in-flight generation tracking, so `clear()`,
//!   `remove()`, or `retain()` automatically invalidates any slower background reply.
//! - [`AsyncSlot`]: single-value cached state with in-flight generation tracking.

use std::borrow::Borrow;
use std::collections::HashMap;
use std::hash::Hash;

/// A keyed cache whose in-flight background requests carry monotonic generation tokens so replies
/// from before a `clear()`, `remove()`, or `retain()` are dropped automatically.
pub(crate) struct AsyncMap<K, V> {
    values: HashMap<K, V>,
    pending: HashMap<K, u64>,
    generation: u64,
}

impl<K, V> Default for AsyncMap<K, V> {
    fn default() -> Self {
        Self {
            values: HashMap::new(),
            pending: HashMap::new(),
            generation: 0,
        }
    }
}

impl<K, V> AsyncMap<K, V>
where
    K: Eq + Hash,
{
    pub fn get<Q>(&self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.values.get(key)
    }

    pub fn get_mut<Q>(&mut self, key: &Q) -> Option<&mut V>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.values.get_mut(key)
    }

    pub fn contains_key<Q>(&self, key: &Q) -> bool
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.values.contains_key(key)
    }

    /// Whether `key` is neither cached nor already in flight, so a caller can check before cloning
    /// inputs for a background task.
    pub fn needs_fetch<Q>(&self, key: &Q) -> bool
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        !self.values.contains_key(key) && !self.pending.contains_key(key)
    }

    #[cfg(test)]
    pub fn is_pending<Q>(&self, key: &Q) -> bool
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.pending.contains_key(key)
    }

    #[cfg(test)]
    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    /// Starts a background fetch for `key` if it is neither cached nor already in flight,
    /// returning the generation token to pass back to `finish`.
    pub fn begin(&mut self, key: K) -> Option<u64> {
        if self.values.contains_key(&key) || self.pending.contains_key(&key) {
            return None;
        }
        self.generation += 1;
        let generation = self.generation;
        self.pending.insert(key, generation);
        Some(generation)
    }

    /// Stores `value` for `key` only if `generation` matches the active in-flight request.
    /// Returns `true` when accepted, or `false` if stale.
    pub fn finish(&mut self, key: K, generation: u64, value: V) -> bool {
        if self.pending.get(&key).copied() != Some(generation) {
            return false;
        }
        self.pending.remove(&key);
        self.values.insert(key, value);
        true
    }

    /// Removes any cached value and invalidates any in-flight request for `key`.
    pub fn remove<Q>(&mut self, key: &Q)
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.generation += 1;
        self.values.remove(key);
        self.pending.remove(key);
    }

    /// Removes the cached value for `key` only when no fetch is currently pending.
    pub fn remove_if_idle<Q>(&mut self, key: &Q)
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        if !self.pending.contains_key(key) {
            self.values.remove(key);
        }
    }

    /// Drops all cached values and invalidates every in-flight request.
    pub fn clear(&mut self) {
        self.generation += 1;
        self.values.clear();
        self.pending.clear();
    }

    /// Keeps only entries whose key satisfies `keep`, invalidating pruned in-flight requests.
    pub fn retain(&mut self, mut keep: impl FnMut(&K) -> bool) {
        self.values.retain(|key, _| keep(key));
        self.pending.retain(|key, _| keep(key));
    }

    #[cfg(test)]
    pub fn insert_ready(&mut self, key: K, value: V) {
        self.pending.remove(&key);
        self.values.insert(key, value);
    }
}

/// A single-value async cache with monotonic generation tokens so replies from before a `clear()`
/// are dropped automatically.
pub(crate) struct AsyncSlot<T> {
    value: Option<T>,
    pending: Option<u64>,
    generation: u64,
}

impl<T> Default for AsyncSlot<T> {
    fn default() -> Self {
        Self {
            value: None,
            pending: None,
            generation: 0,
        }
    }
}

impl<T> AsyncSlot<T> {
    pub fn get(&self) -> Option<&T> {
        self.value.as_ref()
    }

    /// Starts a background fetch when empty and idle, returning its generation token.
    pub fn begin(&mut self) -> Option<u64> {
        if self.value.is_some() || self.pending.is_some() {
            return None;
        }
        self.generation += 1;
        let generation = self.generation;
        self.pending = Some(generation);
        Some(generation)
    }

    /// Stores `value` only if `generation` matches the active in-flight request. Returns `true`
    /// when accepted.
    pub fn finish(&mut self, generation: u64, value: T) -> bool {
        if self.pending != Some(generation) {
            return false;
        }
        self.pending = None;
        self.value = Some(value);
        true
    }

    /// Clears the cached value and invalidates any in-flight request.
    pub fn clear(&mut self) {
        self.generation += 1;
        self.value = None;
        self.pending = None;
    }

    #[cfg(test)]
    pub fn set_ready(&mut self, value: T) {
        self.generation += 1;
        self.pending = None;
        self.value = Some(value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn async_map_drops_stale_replies_after_clear_remove_and_retain() {
        let mut map = AsyncMap::<String, u32>::default();
        let g1 = map.begin("steam:10".into()).unwrap();
        assert_eq!(map.begin("steam:10".into()), None);
        assert!(map.is_pending("steam:10"));

        // Clearing invalidates g1 and allows a fresh request g2.
        map.clear();
        assert!(!map.has_pending());
        assert!(!map.finish("steam:10".into(), g1, 1));
        assert!(!map.contains_key("steam:10"));

        let g2 = map.begin("steam:10".into()).unwrap();
        assert!(g2 > g1);
        assert!(map.finish("steam:10".into(), g2, 2));
        assert_eq!(map.get("steam:10"), Some(&2));

        // Retain prunes both cached and pending entries for missing keys.
        let g3 = map.begin("steam:20".into()).unwrap();
        map.retain(|id| id == "steam:10");
        assert!(map.contains_key("steam:10"));
        assert!(!map.is_pending("steam:20"));
        assert!(!map.finish("steam:20".into(), g3, 3));
    }

    #[test]
    fn async_slot_drops_stale_replies_after_clear() {
        let mut slot = AsyncSlot::<u32>::default();
        let g1 = slot.begin().unwrap();
        assert_eq!(slot.begin(), None);

        slot.clear();
        assert!(!slot.finish(g1, 10));
        assert_eq!(slot.get(), None);

        let g2 = slot.begin().unwrap();
        assert!(g2 > g1);
        assert!(slot.finish(g2, 20));
        assert_eq!(slot.get(), Some(&20));
        assert_eq!(slot.begin(), None);
    }
}
