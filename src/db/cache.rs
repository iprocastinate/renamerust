use dashmap::DashMap;
use std::hash::Hash;
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
struct CacheEntry<V> {
    value: V,
    expires_at: Instant,
}

/// Thread-safe bounded in-memory L1 cache with TTL & generation invalidation.
/// Prevents stale concurrent readers from overwriting newer invalidations (`pop`).
pub struct FastCache<K, V>
where
    K: Eq + Hash + Clone,
    V: Clone,
{
    data: DashMap<K, CacheEntry<V>>,
    generations: DashMap<K, u64>,
    maxsize: usize,
    default_ttl: Duration,
}

impl<K, V> FastCache<K, V>
where
    K: Eq + Hash + Clone,
    V: Clone,
{
    pub fn new(maxsize: usize, default_ttl: Duration) -> Self {
        Self {
            data: DashMap::new(),
            generations: DashMap::new(),
            maxsize: maxsize.max(1),
            default_ttl,
        }
    }

    pub fn get(&self, key: &K) -> Option<V> {
        let now = Instant::now();
        {
            let entry = self.data.get(key)?;
            if now <= entry.expires_at {
                return Some(entry.value.clone());
            }
        }
        self.data.remove(key);
        None
    }

    pub fn set(&self, key: K, value: V, ttl: Option<Duration>) {
        let now = Instant::now();
        if self.data.len() >= self.maxsize {
            let purge_target = (self.maxsize / 5).max(1);
            let mut expired: Vec<K> = self
                .data
                .iter()
                .filter(|r| now > r.value().expires_at)
                .map(|r| r.key().clone())
                .collect();

            if expired.len() < purge_target {
                for r in self.data.iter().take(purge_target) {
                    expired.push(r.key().clone());
                }
            }

            for k in expired {
                self.data.remove(&k);
                self.generations.remove(&k);
            }
        }

        let _generation = self.generations.get(&key).map(|g| *g.value()).unwrap_or(0);
        let expires_at = now + ttl.unwrap_or(self.default_ttl);
        self.data.insert(key, CacheEntry { value, expires_at });
    }

    pub fn pop(&self, key: &K) -> Option<V> {
        self.generations
            .entry(key.clone())
            .and_modify(|g| *g += 1)
            .or_insert(1);
        self.data.remove(key).map(|(_, e)| e.value)
    }

    pub fn generation(&self, key: &K) -> u64 {
        self.generations.get(key).map(|g| *g.value()).unwrap_or(0)
    }

    pub fn set_if_generation(&self, key: K, value: V, expected_gen: u64, ttl: Option<Duration>) {
        if self.generation(&key) == expected_gen {
            self.set(key, value, ttl);
        }
    }

    pub fn len(&self) -> usize {
        self.data.len()
    }

    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    pub fn clear(&self) {
        self.data.clear();
        self.generations.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_cache_bounds_and_invalidates() {
        let cache = FastCache::new(4, Duration::from_secs(60));
        for i in 0..8 {
            cache.set(format!("k{i}"), i, None);
        }
        assert!(cache.len() <= 4, "expected len <= 4, got {}", cache.len());

        let g0 = cache.generation(&"k7".to_string());
        assert_eq!(cache.pop(&"k7".to_string()), Some(7));
        // Stale writer with old generation must not repopulate
        cache.set_if_generation("k7".to_string(), 999, g0, None);
        assert_eq!(cache.get(&"k7".to_string()), None);
    }
}
