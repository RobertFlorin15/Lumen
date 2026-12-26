use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use parking_lot::Mutex;

use crate::traits::ImageCache;
use crate::types::{CacheStats, DecodedAsset, ImageKey};

/// Default RAM budget for decoded assets: 384 MiB.
pub const DEFAULT_CACHE_BUDGET_BYTES: usize = 384 * 1024 * 1024;

struct CacheEntry {
    asset: Arc<DecodedAsset>,
    bytes: usize,
    last_used: u64,
    ephemeral: bool,
}

struct Inner {
    budget_bytes: usize,
    used_bytes: usize,
    tick: u64,
    entries: HashMap<ImageKey, CacheEntry>,
    pinned: HashSet<ImageKey>,
    hits: u64,
    misses: u64,
    evictions: u64,
}

impl Inner {
    fn touch(&mut self, key: &ImageKey) {
        self.tick += 1;
        let t = self.tick;
        if let Some(entry) = self.entries.get_mut(key) {
            entry.last_used = t;
        }
    }

    fn evict_over_budget(&mut self) {
        while self.used_bytes > self.budget_bytes {
            let victim = self
                .entries
                .iter()
                .filter(|(k, _)| !self.pinned.contains(*k))
                .min_by_key(|(_, e)| e.last_used)
                .map(|(k, _)| k.clone());
            match victim {
                Some(k) => {
                    if let Some(removed) = self.entries.remove(&k) {
                        self.used_bytes = self.used_bytes.saturating_sub(removed.bytes);
                        self.evictions += 1;
                    }
                }
                None => break,
            }
        }
    }

    fn evict_ephemeral_unpinned(&mut self) {
        let ephemeral_keys: Vec<ImageKey> = self
            .entries
            .iter()
            .filter(|(k, e)| e.ephemeral && !self.pinned.contains(*k))
            .map(|(k, _)| k.clone())
            .collect();
        for k in ephemeral_keys {
            if let Some(removed) = self.entries.remove(&k) {
                self.used_bytes = self.used_bytes.saturating_sub(removed.bytes);
                self.evictions += 1;
            }
        }
    }
}

/// Thread-safe byte-bounded LRU decoded image cache with pinning and ephemeral >192 MiB guard.
pub struct LruImageCache {
    inner: Mutex<Inner>,
}

impl LruImageCache {
    pub fn new(budget_bytes: usize) -> Self {
        Self {
            inner: Mutex::new(Inner {
                budget_bytes,
                used_bytes: 0,
                tick: 0,
                entries: HashMap::new(),
                pinned: HashSet::new(),
                hits: 0,
                misses: 0,
                evictions: 0,
            }),
        }
    }

    pub fn with_default_budget() -> Self {
        Self::new(DEFAULT_CACHE_BUDGET_BYTES)
    }

    /// Replaces the entire pinned set (useful when switching the active image).
    pub fn set_pinned(&self, keys: impl IntoIterator<Item = ImageKey>) {
        let mut inner = self.inner.lock();
        inner.pinned.clear();
        for key in keys {
            inner.touch(&key);
            inner.pinned.insert(key);
        }
        inner.evict_ephemeral_unpinned();
        inner.evict_over_budget();
    }

    /// Recomputes cached byte accounting for `key` when a lazy source grows in memory.
    pub fn refresh_usage(&self, key: &ImageKey) {
        let mut inner = self.inner.lock();
        let Some(new_bytes) = inner
            .entries
            .get(key)
            .map(|e| e.asset.source.estimated_bytes())
        else {
            return;
        };
        let budget = inner.budget_bytes;
        let old_bytes = if let Some(entry) = inner.entries.get_mut(key) {
            if entry.bytes == new_bytes {
                return;
            }
            let prev = entry.bytes;
            entry.bytes = new_bytes;
            entry.ephemeral = new_bytes > budget / 2;
            prev
        } else {
            return;
        };
        inner.used_bytes = inner
            .used_bytes
            .saturating_sub(old_bytes)
            .saturating_add(new_bytes);
        inner.evict_ephemeral_unpinned();
        inner.evict_over_budget();
    }
}

impl ImageCache for LruImageCache {
    fn get(&self, key: &ImageKey) -> Option<Arc<DecodedAsset>> {
        let mut inner = self.inner.lock();
        inner.tick += 1;
        let t = inner.tick;
        if let Some(entry) = inner.entries.get_mut(key) {
            entry.last_used = t;
            let asset = Arc::clone(&entry.asset);
            inner.hits += 1;
            Some(asset)
        } else {
            inner.misses += 1;
            None
        }
    }

    fn insert(&self, key: ImageKey, asset: Arc<DecodedAsset>) {
        let bytes = asset.source.estimated_bytes();
        let mut inner = self.inner.lock();
        let ephemeral = bytes > inner.budget_bytes / 2;

        if let Some(prev) = inner.entries.remove(&key) {
            inner.used_bytes = inner.used_bytes.saturating_sub(prev.bytes);
        }

        inner.tick += 1;
        let last_used = inner.tick;
        inner.used_bytes = inner.used_bytes.saturating_add(bytes);
        inner.entries.insert(
            key,
            CacheEntry {
                asset,
                bytes,
                last_used,
                ephemeral,
            },
        );
        inner.evict_ephemeral_unpinned();
        inner.evict_over_budget();
    }

    fn pin(&self, key: &ImageKey) {
        let mut inner = self.inner.lock();
        inner.touch(key);
        inner.pinned.insert(key.clone());
    }

    fn unpin(&self, key: &ImageKey) {
        let mut inner = self.inner.lock();
        inner.pinned.remove(key);
        inner.evict_ephemeral_unpinned();
        inner.evict_over_budget();
    }

    fn invalidate(&self, key: &ImageKey) {
        let mut inner = self.inner.lock();
        inner.pinned.remove(key);
        if let Some(removed) = inner.entries.remove(key) {
            inner.used_bytes = inner.used_bytes.saturating_sub(removed.bytes);
        }
    }

    fn stats(&self) -> CacheStats {
        let inner = self.inner.lock();
        CacheStats {
            entries: inner.entries.len(),
            pinned_entries: inner.pinned.len(),
            used_bytes: inner.used_bytes,
            budget_bytes: inner.budget_bytes,
            hits: inner.hits,
            misses: inner.misses,
            evictions: inner.evictions,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::LumenError;
    use crate::traits::TileSource;
    use crate::types::{
        ColorSpaceInfo, DecodedFrame, ExifOrientation, ImageFormat, ProbeInfo, TileCoord,
        TransformState,
    };
    use std::path::PathBuf;

    struct DummySource(usize);
    impl TileSource for DummySource {
        fn native_size(&self) -> (u32, u32) {
            (1, 1)
        }
        fn render_viewport_frame(
            &self,
            _w: u32,
            _h: u32,
            _t: TransformState,
            _hq: bool,
        ) -> Result<DecodedFrame, LumenError> {
            Err(LumenError::Decode("dummy".into()))
        }
        fn render_tile(&self, _coord: TileCoord) -> Result<DecodedFrame, LumenError> {
            Err(LumenError::Decode("dummy".into()))
        }
        fn sample_region(&self, _x: u32, _y: u32, _w: u32, _h: u32) -> Option<Vec<[u8; 4]>> {
            None
        }
        fn estimated_bytes(&self) -> usize {
            self.0
        }
    }

    fn make_asset(name: &str, bytes: usize) -> (ImageKey, Arc<DecodedAsset>) {
        let key = ImageKey::from_path_only(PathBuf::from(name));
        let asset = Arc::new(DecodedAsset {
            key: key.clone(),
            info: ProbeInfo {
                format: ImageFormat::Jpeg,
                native_width: 1,
                native_height: 1,
                orientation: ExifOrientation::Normal,
                has_alpha: false,
                is_animated: false,
                color_space: ColorSpaceInfo::SRgb,
                is_raw_preview_available: false,
            },
            source: Arc::new(DummySource(bytes)),
            initial_frame: None,
        });
        (key, asset)
    }

    #[test]
    fn lru_evicts_oldest_unpinned_and_protects_pinned() {
        let cache = LruImageCache::new(100);
        let (k1, a1) = make_asset("1.jpg", 40);
        let (k2, a2) = make_asset("2.jpg", 40);
        let (k3, a3) = make_asset("3.jpg", 40);

        cache.insert(k1.clone(), a1);
        cache.pin(&k1);
        cache.insert(k2.clone(), a2);
        cache.insert(k3.clone(), a3);

        // k1 is pinned so k2 must be evicted instead.
        assert!(cache.get(&k1).is_some());
        assert!(cache.get(&k2).is_none());
        assert!(cache.get(&k3).is_some());
    }

    #[test]
    fn ephemeral_large_image_evicts_immediately_on_unpin() {
        let cache = LruImageCache::new(100);
        let (big_k, big_a) = make_asset("huge_100mp.png", 80); // > 50% budget
        cache.pin(&big_k);
        cache.insert(big_k.clone(), big_a);
        assert!(cache.get(&big_k).is_some());

        cache.unpin(&big_k);
        assert!(cache.get(&big_k).is_none());
        assert_eq!(cache.stats().used_bytes, 0);
    }

    #[test]
    fn refresh_usage_accounts_for_lazy_source_growth() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct GrowingSource(Arc<AtomicUsize>);
        impl TileSource for GrowingSource {
            fn native_size(&self) -> (u32, u32) {
                (1, 1)
            }
            fn render_viewport_frame(
                &self,
                _w: u32,
                _h: u32,
                _t: TransformState,
                _hq: bool,
            ) -> Result<DecodedFrame, LumenError> {
                Err(LumenError::Decode("dummy".into()))
            }
            fn render_tile(&self, _coord: TileCoord) -> Result<DecodedFrame, LumenError> {
                Err(LumenError::Decode("dummy".into()))
            }
            fn sample_region(&self, _x: u32, _y: u32, _w: u32, _h: u32) -> Option<Vec<[u8; 4]>> {
                None
            }
            fn estimated_bytes(&self) -> usize {
                self.0.load(Ordering::Relaxed)
            }
        }

        let cache = LruImageCache::new(100);
        let (k1, a1) = make_asset("old.jpg", 45);
        cache.insert(k1.clone(), a1);

        let size_k2 = Arc::new(AtomicUsize::new(20));
        let k2 = ImageKey::from_path_only(PathBuf::from("lazy.jpg"));
        let a2 = Arc::new(DecodedAsset {
            key: k2.clone(),
            info: ProbeInfo {
                format: ImageFormat::Jpeg,
                native_width: 1,
                native_height: 1,
                orientation: ExifOrientation::Normal,
                has_alpha: false,
                is_animated: false,
                color_space: ColorSpaceInfo::SRgb,
                is_raw_preview_available: false,
            },
            source: Arc::new(GrowingSource(Arc::clone(&size_k2))),
            initial_frame: None,
        });
        cache.pin(&k2);
        cache.insert(k2.clone(), a2);
        assert_eq!(cache.stats().used_bytes, 65);

        // Lazy upgrade grows k2 beyond budget when combined with k1 (45 + 75 = 120 > 100).
        size_k2.store(75, Ordering::Relaxed);
        cache.refresh_usage(&k2);
        assert!(cache.get(&k1).is_none());
        assert!(cache.get(&k2).is_some());
        assert_eq!(cache.stats().used_bytes, 75);
    }
}
