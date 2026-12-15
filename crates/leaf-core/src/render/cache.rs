use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::buffer::BufferId;
use crate::pane::PaneId;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TileId {
    pub buffer_id: BufferId,
    pub generation: u32,
    pub reload_epoch: u64,
    pub page_idx: u32,
    pub zoom_bucket: u16,
}

#[derive(Debug, Clone)]
pub struct CachedTile {
    pub tile_id: TileId,
    pub width: u32,
    pub height: u32,
    pub rgba: Arc<[u8]>,
    pub byte_len: usize,
    // `Cell` so readonly display reads (`get_readonly` /
    // `best_available*_readonly`) can bump LRU recency through `&self`.
    last_used_seq: Cell<u64>,
}

/// Small LRU map shared by the engine page-text/link caches and
/// the worker text cache (formerly three hand-rolled copies).
#[derive(Debug)]
pub struct LruCache<K, V>
where
    K: Eq + std::hash::Hash + Clone,
{
    map: HashMap<K, V>,
    order: std::collections::VecDeque<K>,
    cap: usize,
}

impl<K, V> LruCache<K, V>
where
    K: Eq + std::hash::Hash + Clone,
{
    pub fn new(cap: usize) -> Self {
        Self {
            map: HashMap::new(),
            order: std::collections::VecDeque::new(),
            cap,
        }
    }

    pub fn get(&mut self, key: &K) -> Option<&V> {
        if self.map.contains_key(key) {
            self.order.retain(|k| k != key);
            self.order.push_back(key.clone());
        }
        self.map.get(key)
    }

    pub fn peek(&self, key: &K) -> Option<&V> {
        self.map.get(key)
    }

    pub fn contains_key(&self, key: &K) -> bool {
        self.map.contains_key(key)
    }

    pub fn insert(&mut self, key: K, value: V) {
        // Existing key: replace value and promote to MRU (a fresh
        // write must not keep its old, possibly LRU-end, position).
        self.map.insert(key.clone(), value);
        self.order.retain(|k| k != &key);
        self.order.push_back(key);
        while self.order.len() > self.cap {
            let Some(old) = self.order.pop_front() else {
                break;
            };
            self.map.remove(&old);
        }
    }

    pub fn retain(&mut self, keep: impl FnMut(&K, &mut V) -> bool) {
        self.map.retain(keep);
        let map = &self.map;
        self.order.retain(|k| map.contains_key(k));
    }
}

/// CPU-side LRU tile cache whose evictions emit `TileId`s so the GPU `wgpu`
/// texture/bind-group cache drops VRAM in strict lockstep (`TileEvicted`).
#[derive(Debug)]
pub struct TileCache {
    entries: HashMap<TileId, CachedTile>,
    total_bytes: usize,
    budget_bytes: usize,
    seq: Cell<u64>,
    pending_evictions: Vec<TileId>,
    protected_by_pane: RefCell<HashMap<PaneId, HashSet<TileId>>>,
}

impl TileCache {
    pub fn new(vram_budget_mb: usize, ram_budget_mb: usize) -> Self {
        let effective_mb = vram_budget_mb.min(ram_budget_mb).clamp(32, 8192);
        Self {
            entries: HashMap::new(),
            total_bytes: 0,
            budget_bytes: effective_mb.saturating_mul(1024 * 1024),
            seq: Cell::new(0),
            pending_evictions: Vec::new(),
            protected_by_pane: RefCell::new(HashMap::new()),
        }
    }

    pub fn set_pane_protected(&self, pane_id: PaneId, tiles: HashSet<TileId>) {
        let mut map = self.protected_by_pane.borrow_mut();
        if tiles.is_empty() {
            map.remove(&pane_id);
        } else {
            map.insert(pane_id, tiles);
        }
    }

    pub fn clear_pane_protected(&self, pane_id: PaneId) {
        self.protected_by_pane.borrow_mut().remove(&pane_id);
    }

    fn next_seq(&self) -> u64 {
        let next = self.seq.get() + 1;
        self.seq.set(next);
        next
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    pub fn budget_bytes(&self) -> usize {
        self.budget_bytes
    }

    pub fn contains(&self, id: &TileId) -> bool {
        self.entries.contains_key(id)
    }

    pub fn get_readonly(&self, id: &TileId) -> Option<&CachedTile> {
        let entry = self.entries.get(id)?;
        entry.last_used_seq.set(self.next_seq());
        Some(entry)
    }

    pub fn best_available_readonly(
        &self,
        buffer_id: BufferId,
        generation: u32,
        reload_epoch: u64,
        page_idx: u32,
        target_bucket: u16,
    ) -> Option<TileId> {
        let exact = TileId {
            buffer_id,
            generation,
            reload_epoch,
            page_idx,
            zoom_bucket: target_bucket,
        };
        if let Some(entry) = self.entries.get(&exact) {
            entry.last_used_seq.set(self.next_seq());
            return Some(exact);
        }
        let mut best: Option<(u16, TileId)> = None;
        for &id in self.entries.keys() {
            if id.buffer_id == buffer_id
                && id.generation == generation
                && id.reload_epoch == reload_epoch
                && id.page_idx == page_idx
            {
                let dist = id.zoom_bucket.abs_diff(target_bucket);
                if best.is_none_or(|(best_dist, _)| dist < best_dist) {
                    best = Some((dist, id));
                }
            }
        }
        best.map(|(_, id)| {
            if let Some(entry) = self.entries.get(&id) {
                entry.last_used_seq.set(self.next_seq());
            }
            id
        })
    }

    /// Prefer the best tile at `reload_epoch`; if none exists yet (during a zero-flicker
    /// disk reload or EPUB reflow), fall back to the highest previous epoch tile for this page.
    pub fn best_available_with_epoch_fallback_readonly(
        &self,
        buffer_id: BufferId,
        generation: u32,
        reload_epoch: u64,
        page_idx: u32,
        target_bucket: u16,
    ) -> Option<TileId> {
        if let Some(exact_epoch) = self.best_available_readonly(
            buffer_id,
            generation,
            reload_epoch,
            page_idx,
            target_bucket,
        ) {
            return Some(exact_epoch);
        }
        let mut best: Option<(u64, u16, TileId)> = None;
        for &id in self.entries.keys() {
            if id.buffer_id == buffer_id
                && id.generation == generation
                && id.reload_epoch < reload_epoch
                && id.page_idx == page_idx
            {
                let dist = id.zoom_bucket.abs_diff(target_bucket);
                if best.is_none_or(|(be, bd, _)| {
                    id.reload_epoch > be || (id.reload_epoch == be && dist < bd)
                }) {
                    best = Some((id.reload_epoch, dist, id));
                }
            }
        }
        best.map(|(_, _, id)| {
            if let Some(entry) = self.entries.get(&id) {
                entry.last_used_seq.set(self.next_seq());
            }
            id
        })
    }

    pub fn insert(&mut self, tile_id: TileId, width: u32, height: u32, rgba: Arc<[u8]>) {
        let byte_len = rgba.len();
        if let Some(prev) = self.entries.remove(&tile_id) {
            self.total_bytes = self.total_bytes.saturating_sub(prev.byte_len);
        }
        let seq = self.next_seq();
        self.total_bytes = self.total_bytes.saturating_add(byte_len);
        self.entries.insert(
            tile_id,
            CachedTile {
                tile_id,
                width,
                height,
                rgba,
                byte_len,
                last_used_seq: Cell::new(seq),
            },
        );
        self.evict_over_budget(Some(tile_id));
    }

    fn evict_over_budget(&mut self, protect: Option<TileId>) {
        let protected = self.protected_by_pane.borrow();
        let is_protected = |id: &TileId| protected.values().any(|set| set.contains(id));
        while self.total_bytes > self.budget_bytes && self.entries.len() > 1 {
            // Prefer evicting tiles not visible in any active pane before falling back
            // to visible tiles so memory budgets remain hard limits.
            let oldest_unprotected = self
                .entries
                .iter()
                .filter(|&(id, _)| Some(*id) != protect && !is_protected(id))
                .min_by_key(|(_, entry)| entry.last_used_seq.get())
                .map(|(id, _)| *id);
            let victim = oldest_unprotected.or_else(|| {
                self.entries
                    .iter()
                    .filter(|&(id, _)| Some(*id) != protect)
                    .min_by_key(|(_, entry)| entry.last_used_seq.get())
                    .map(|(id, _)| *id)
            });
            let Some(victim) = victim else {
                break;
            };
            if let Some(removed) = self.entries.remove(&victim) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.byte_len);
                self.pending_evictions.push(victim);
            }
        }
    }

    pub fn evict_buffer(&mut self, buffer_id: BufferId) {
        let victims: Vec<TileId> = self
            .entries
            .keys()
            .copied()
            .filter(|id| id.buffer_id == buffer_id)
            .collect();
        for victim in victims {
            if let Some(removed) = self.entries.remove(&victim) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.byte_len);
                self.pending_evictions.push(victim);
            }
        }
    }

    /// Drop every cached raster of one page (any bucket/epoch): used
    /// when a late measurement changes the page aspect, making the
    /// anisotropically-resampled texture permanently distorted.
    pub fn evict_page(&mut self, buffer_id: BufferId, page_idx: u32) {
        let victims: Vec<TileId> = self
            .entries
            .keys()
            .copied()
            .filter(|id| id.buffer_id == buffer_id && id.page_idx == page_idx)
            .collect();
        for victim in victims {
            if let Some(removed) = self.entries.remove(&victim) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.byte_len);
                self.pending_evictions.push(victim);
            }
        }
    }

    pub fn evict_older_epochs_for_page(
        &mut self,
        buffer_id: BufferId,
        page_idx: u32,
        keep_epoch: u64,
    ) {
        let victims: Vec<TileId> = self
            .entries
            .keys()
            .copied()
            .filter(|id| {
                id.buffer_id == buffer_id && id.page_idx == page_idx && id.reload_epoch < keep_epoch
            })
            .collect();
        for victim in victims {
            if let Some(removed) = self.entries.remove(&victim) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.byte_len);
                self.pending_evictions.push(victim);
            }
        }
    }

    pub fn evict_older_epochs(&mut self, buffer_id: BufferId, keep_epoch: u64) {
        let victims: Vec<TileId> = self
            .entries
            .keys()
            .copied()
            .filter(|id| id.buffer_id == buffer_id && id.reload_epoch < keep_epoch)
            .collect();
        for victim in victims {
            if let Some(removed) = self.entries.remove(&victim) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.byte_len);
                self.pending_evictions.push(victim);
            }
        }
    }

    pub fn evict_all(&mut self) {
        for id in self.entries.keys().copied() {
            self.pending_evictions.push(id);
        }
        self.entries.clear();
        self.total_bytes = 0;
    }

    pub fn take_evictions(&mut self) -> Vec<TileId> {
        std::mem::take(&mut self.pending_evictions)
    }

    /// Queue a GPU eviction for a tile that was never inserted into
    /// this cache (e.g. an aspect-stale raster the app already
    /// uploaded): without this its texture leaks in VRAM forever.
    pub fn note_external_upload(&mut self, id: TileId) {
        self.pending_evictions.push(id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use slotmap::SlotMap;

    fn test_bid() -> BufferId {
        let mut map: SlotMap<BufferId, ()> = SlotMap::with_key();
        map.insert(())
    }

    fn tile(buffer_id: BufferId, page_idx: u32, reload_epoch: u64, zoom_bucket: u16) -> TileId {
        TileId {
            buffer_id,
            generation: 1,
            reload_epoch,
            page_idx,
            zoom_bucket,
        }
    }

    #[test]
    fn readonly_get_bumps_recency_so_t2_evicts_before_t1() {
        // 32 MiB is the budget floor; three shared 11 MiB tiles exceed it.
        let mut cache = TileCache::new(32, 32);
        let chunk: Arc<[u8]> = Arc::from(vec![0u8; 11 * 1024 * 1024]);
        let bid = test_bid();
        let (t1, t2, t3) = (
            tile(bid, 0, 1, 100),
            tile(bid, 1, 1, 100),
            tile(bid, 2, 1, 100),
        );
        cache.insert(t1, 10, 10, Arc::clone(&chunk));
        cache.insert(t2, 10, 10, Arc::clone(&chunk));

        // Display read of t1 must make t2 the LRU victim, not t1 (FIFO bug).
        assert!(cache.get_readonly(&t1).is_some());

        cache.insert(t3, 10, 10, Arc::clone(&chunk));
        assert_eq!(cache.take_evictions(), vec![t2]);
        assert!(cache.contains(&t1));
        assert!(cache.contains(&t3));
    }

    #[test]
    fn best_available_readonly_bumps_recency() {
        let mut cache = TileCache::new(32, 32);
        let chunk: Arc<[u8]> = Arc::from(vec![0u8; 11 * 1024 * 1024]);
        let bid = test_bid();
        let (t1, t2, t3) = (
            tile(bid, 0, 1, 90),
            tile(bid, 1, 1, 100),
            tile(bid, 2, 1, 100),
        );
        cache.insert(t1, 10, 10, Arc::clone(&chunk));
        cache.insert(t2, 10, 10, Arc::clone(&chunk));

        // Closest-bucket hit on t1 counts as a use.
        assert_eq!(cache.best_available_readonly(bid, 1, 1, 0, 100), Some(t1));

        cache.insert(t3, 10, 10, Arc::clone(&chunk));
        assert_eq!(cache.take_evictions(), vec![t2]);
        assert!(cache.contains(&t1));
    }

    #[test]
    fn epoch_fallback_readonly_bumps_recency() {
        let mut cache = TileCache::new(32, 32);
        let chunk: Arc<[u8]> = Arc::from(vec![0u8; 11 * 1024 * 1024]);
        let bid = test_bid();
        let (t1, t2, t3) = (
            tile(bid, 0, 1, 100),
            tile(bid, 1, 1, 100),
            tile(bid, 2, 2, 100),
        );
        cache.insert(t1, 10, 10, Arc::clone(&chunk));
        cache.insert(t2, 10, 10, Arc::clone(&chunk));

        // Zero-flicker fallback to the previous epoch also counts as a use.
        assert_eq!(
            cache.best_available_with_epoch_fallback_readonly(bid, 1, 2, 0, 100),
            Some(t1)
        );

        cache.insert(t3, 10, 10, Arc::clone(&chunk));
        assert_eq!(cache.take_evictions(), vec![t2]);
        assert!(cache.contains(&t1));
    }

    #[test]
    fn evict_older_epochs_bulk_evicts_stale_epoch_only() {
        let mut cache = TileCache::new(32, 32);
        let chunk: Arc<[u8]> = Arc::from(vec![0u8; 1024 * 1024]);
        let bid = test_bid();
        let (t1, t2, t3) = (
            tile(bid, 0, 1, 100),
            tile(bid, 1, 1, 100),
            tile(bid, 0, 2, 100),
        );
        cache.insert(t1, 10, 10, Arc::clone(&chunk));
        cache.insert(t2, 10, 10, Arc::clone(&chunk));
        cache.insert(t3, 10, 10, Arc::clone(&chunk));

        cache.evict_older_epochs(bid, 2);
        let mut evicted = cache.take_evictions();
        evicted.sort_by_key(|id| id.page_idx);
        assert_eq!(evicted, vec![t1, t2]);
        assert!(cache.contains(&t3));
        assert_eq!(cache.total_bytes(), chunk.len());
    }

    #[test]
    fn lru_insert_existing_key_promotes() {
        let mut c: LruCache<u32, u32> = LruCache::new(2);
        c.insert(1, 10);
        c.insert(2, 20);
        c.insert(1, 11); // refresh 1 -> MRU
        c.insert(3, 30); // evicts 2
        assert!(c.contains_key(&1));
        assert!(!c.contains_key(&2));
        assert!(c.contains_key(&3));
        assert_eq!(c.peek(&1), Some(&11));
    }
}
