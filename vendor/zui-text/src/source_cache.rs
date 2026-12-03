//! Budgeted warm cache for externally managed font sources. Active layouts and
//! scenes own their sources independently; eviction must never invalidate them.
use std::collections::BTreeMap;
use zui_paint::{FontSource, WeakFontSource};

/// Soft retention limits, not an admission limit on fonts needed by a layout.
#[derive(Clone, Copy, Debug)]
pub struct SystemFontCacheLimits {
    pub max_bytes: usize,
    pub max_sources: usize,
}
impl Default for SystemFontCacheLimits {
    fn default() -> Self {
        Self {
            max_bytes: 64 * 1024 * 1024,
            max_sources: 32,
        }
    }
}

/// Distinct exported OS sources, not allocator/OS resident memory. Cached and
/// active bytes may overlap; `tracked_bytes` counts their union only once.
/// Excludes registered fonts, Parley internals and backend glyph/image caches.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SystemFontCacheStats {
    pub tracked_bytes: usize,
    pub active_bytes: usize,
    pub cached_bytes: usize,
    pub tracked_sources: usize,
    pub cached_sources: usize,
}
struct Entry {
    source: WeakFontSource,
    cached: Option<FontSource>,
    accessed: u64,
}
#[derive(Default)]
pub(crate) struct SystemFontCache {
    entries: BTreeMap<u64, Entry>,
    limits: SystemFontCacheLimits,
    clock: u64,
}
impl SystemFontCache {
    pub fn get(&self, blob: u64) -> Option<FontSource> {
        self.entries.get(&blob)?.source.upgrade()
    }
    pub fn remember(&mut self, blob: u64, source: &FontSource) {
        self.clock = self.clock.saturating_add(1);
        self.entries.insert(
            blob,
            Entry {
                source: source.downgrade(),
                cached: (source.bytes().len() <= self.limits.max_bytes
                    && self.limits.max_sources > 0)
                    .then(|| source.clone()),
                accessed: self.clock,
            },
        );
        self.trim();
    }
    pub fn set_limits(&mut self, limits: SystemFontCacheLimits) {
        self.limits = limits;
        self.trim();
    }
    pub fn clear(&mut self) {
        for entry in self.entries.values_mut() {
            entry.cached = None;
        }
        self.trim();
    }
    pub fn trim(&mut self) {
        loop {
            let stats = self.stats();
            if stats.cached_bytes <= self.limits.max_bytes
                && stats.cached_sources <= self.limits.max_sources
            {
                break;
            }
            let Some(oldest) = self
                .entries
                .iter()
                .filter(|(_, e)| e.cached.is_some())
                .min_by_key(|(_, e)| e.accessed)
                .map(|(id, _)| *id)
            else {
                break;
            };
            self.entries.get_mut(&oldest).unwrap().cached = None;
        }
        self.entries.retain(|_, e| e.source.strong_count() != 0);
    }
    pub fn stats(&self) -> SystemFontCacheStats {
        let mut stats = SystemFontCacheStats::default();
        for entry in self.entries.values() {
            let active = entry.source.strong_count() > usize::from(entry.cached.is_some());
            let Some(source) = entry.source.upgrade() else {
                continue;
            };
            let len = source.bytes().len();
            stats.tracked_bytes = stats.tracked_bytes.saturating_add(len);
            stats.tracked_sources += 1;
            if active {
                stats.active_bytes = stats.active_bytes.saturating_add(len);
            }
            if entry.cached.is_some() {
                stats.cached_bytes = stats.cached_bytes.saturating_add(len);
                stats.cached_sources += 1;
            }
        }
        stats
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    fn source(bytes: usize) -> FontSource {
        FontSource::external(Arc::new(vec![0; bytes])).unwrap()
    }
    #[test]
    fn eviction_respects_budget_without_rejecting_or_invalidating_active_sources() {
        let mut cache = SystemFontCache::default();
        cache.set_limits(SystemFontCacheLimits {
            max_bytes: 10,
            max_sources: 2,
        });
        let a = source(6);
        let b = source(7);
        let big = source(100);
        cache.remember(1, &a);
        cache.remember(2, &b);
        cache.remember(3, &big);
        let stats = cache.stats();
        assert_eq!(stats.cached_bytes, 7);
        assert_eq!(stats.active_bytes, 113);
        assert_eq!(stats.tracked_bytes, 113);
        assert_eq!(cache.get(1).unwrap().id(), a.id());
        drop(a);
        drop(big);
        cache.trim();
        assert_eq!(cache.stats().tracked_bytes, 7);
        drop(b);
        assert_eq!(cache.stats().active_bytes, 0);
        cache.clear();
        assert_eq!(cache.stats(), SystemFontCacheStats::default());
    }
    #[test]
    fn access_order_and_source_count_are_independent_of_active_ownership() {
        let mut cache = SystemFontCache::default();
        cache.set_limits(SystemFontCacheLimits {
            max_bytes: 100,
            max_sources: 2,
        });
        let a = source(1);
        let b = source(2);
        let c = source(3);
        cache.remember(1, &a);
        cache.remember(2, &b);
        cache.remember(1, &a);
        cache.remember(3, &c);
        drop(a);
        drop(b);
        drop(c);
        cache.trim();
        assert!(cache.get(1).is_some());
        assert!(cache.get(2).is_none());
        assert!(cache.get(3).is_some());
        cache.set_limits(SystemFontCacheLimits {
            max_bytes: 0,
            max_sources: 0,
        });
        assert_eq!(cache.stats().tracked_bytes, 0);
    }
}
