use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::buffer::{BufferId, ReloadEpoch};
use crate::pane::PaneId;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TileId {
    // No generation field: BufferId's slotmap generation already
    // distinguishes stale occupants of a reused slot.
    pub buffer_id: BufferId,
    pub reload_epoch: ReloadEpoch,
    pub page_idx: u32,
    pub zoom_bucket: u16,
}

impl TileId {
    pub(crate) fn new(
        buffer_id: BufferId,
        reload_epoch: ReloadEpoch,
        page_idx: u32,
        zoom_bucket: u16,
    ) -> Self {
        Self {
            buffer_id,
            reload_epoch,
            page_idx,
            zoom_bucket,
        }
    }
}

#[derive(Debug, Clone)]
pub struct CachedTile {
    pub tile_id: TileId,
    pub width: u32,
    pub height: u32,
    pub rgba: Arc<[u8]>,
    pub byte_len: usize,
    // `Cell` so shared-cache reads (`get_cached` /
    // `best_available*_cached`) can bump LRU recency through `&self`.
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
    capacity: usize,
}

impl<K, V> LruCache<K, V>
where
    K: Eq + std::hash::Hash + Clone,
{
    pub fn new(capacity: usize) -> Self {
        Self {
            map: HashMap::new(),
            order: std::collections::VecDeque::new(),
            capacity,
        }
    }

    fn promote(&mut self, key: &K) {
        self.order.retain(|candidate| candidate != key);
        self.order.push_back(key.clone());
    }

    pub fn get(&mut self, key: &K) -> Option<&V> {
        if self.map.contains_key(key) {
            self.promote(key);
        }
        self.map.get(key)
    }

    /// Promote an existing key to most-recently-used; false when absent.
    pub(crate) fn touch(&mut self, key: &K) -> bool {
        if !self.map.contains_key(key) {
            return false;
        }
        self.promote(key);
        true
    }

    pub fn peek(&self, key: &K) -> Option<&V> {
        self.map.get(key)
    }

    pub fn contains_key(&self, key: &K) -> bool {
        self.map.contains_key(key)
    }

    pub fn insert(&mut self, key: K, value: V) {
        let _ = self.insert_evicting(key, value);
    }

    /// Insert like `insert`, returning keys evicted to honour capacity.
    pub(crate) fn insert_evicting(&mut self, key: K, value: V) -> Vec<K> {
        // Existing key: replace value and promote to MRU (a fresh
        // write must not keep its old, possibly LRU-end, position).
        self.map.insert(key.clone(), value);
        self.promote(&key);
        let mut evicted = Vec::new();
        while self.order.len() > self.capacity {
            let Some(old) = self.order.pop_front() else {
                break;
            };
            self.map.remove(&old);
            evicted.push(old);
        }
        evicted
    }

    pub fn retain(&mut self, keep: impl FnMut(&K, &mut V) -> bool) {
        self.map.retain(keep);
        let map = &self.map;
        self.order.retain(|k| map.contains_key(k));
    }

    pub fn remove(&mut self, key: &K) -> Option<V> {
        let removed = self.map.remove(key);
        if removed.is_some() {
            self.order.retain(|k| k != key);
        }
        removed
    }

    pub fn iter(&self) -> impl Iterator<Item = (&K, &V)> {
        self.map.iter()
    }

    pub fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
    }
}

/// Outcome of `TileCache::accept`: only an accepted raster should be
/// uploaded to the GPU.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TileAcceptance {
    Accepted,
    Rejected,
}

/// CPU-side LRU tile cache whose evictions emit `TileId`s so the GPU `wgpu`
/// texture/bind-group cache drops VRAM in strict lockstep (`TileEvicted`).
#[derive(Debug)]
pub struct TileCache {
    entries: HashMap<TileId, CachedTile>,
    by_page: HashMap<(BufferId, u32), Vec<TileId>>,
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
            by_page: HashMap::new(),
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

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn bump_recency(&self, id: &TileId) {
        if let Some(entry) = self.entries.get(id) {
            entry.last_used_seq.set(self.next_seq());
        }
    }

    fn drop_entry(&mut self, victim: TileId) {
        if let Some(removed) = self.entries.remove(&victim) {
            self.total_bytes = self.total_bytes.saturating_sub(removed.byte_len);
            self.pending_evictions.push(victim);
            let page_key = (victim.buffer_id, victim.page_idx);
            if let Some(ids) = self.by_page.get_mut(&page_key) {
                ids.retain(|id| *id != victim);
                if ids.is_empty() {
                    self.by_page.remove(&page_key);
                }
            }
        }
    }

    pub fn contains(&self, id: &TileId) -> bool {
        self.entries.contains_key(id)
    }

    pub fn get_cached(&self, id: &TileId) -> Option<&CachedTile> {
        let entry = self.entries.get(id)?;
        entry.last_used_seq.set(self.next_seq());
        Some(entry)
    }

    pub fn best_available_cached(
        &self,
        buffer_id: BufferId,
        reload_epoch: ReloadEpoch,
        page_idx: u32,
        target_bucket: u16,
    ) -> Option<TileId> {
        let exact = TileId::new(buffer_id, reload_epoch, page_idx, target_bucket);
        if self.entries.contains_key(&exact) {
            self.bump_recency(&exact);
            return Some(exact);
        }
        let ids = self.by_page.get(&(buffer_id, page_idx))?;
        let mut best: Option<(u16, TileId)> = None;
        for &id in ids {
            if id.reload_epoch == reload_epoch {
                let dist = id.zoom_bucket.abs_diff(target_bucket);
                if best.is_none_or(|(best_dist, _)| dist < best_dist) {
                    best = Some((dist, id));
                }
            }
        }
        best.map(|(_, id)| {
            self.bump_recency(&id);
            id
        })
    }

    /// Prefer the best tile at `reload_epoch`; if none exists yet (during a zero-flicker
    /// disk reload or EPUB reflow), fall back to the highest previous epoch tile for this page.
    pub fn best_available_with_epoch_fallback_cached(
        &self,
        buffer_id: BufferId,
        reload_epoch: ReloadEpoch,
        page_idx: u32,
        target_bucket: u16,
    ) -> Option<TileId> {
        if let Some(exact_epoch) =
            self.best_available_cached(buffer_id, reload_epoch, page_idx, target_bucket)
        {
            return Some(exact_epoch);
        }
        let ids = self.by_page.get(&(buffer_id, page_idx))?;
        let mut best: Option<(ReloadEpoch, u16, TileId)> = None;
        for &id in ids {
            if id.reload_epoch < reload_epoch {
                let dist = id.zoom_bucket.abs_diff(target_bucket);
                if best.is_none_or(|(be, bd, _)| {
                    id.reload_epoch > be || (id.reload_epoch == be && dist < bd)
                }) {
                    best = Some((id.reload_epoch, dist, id));
                }
            }
        }
        best.map(|(_, _, id)| {
            self.bump_recency(&id);
            id
        })
    }

    fn insert(&mut self, tile_id: TileId, width: u32, height: u32, rgba: Arc<[u8]>) {
        let byte_len = rgba.len();
        if let Some(prev) = self.entries.remove(&tile_id) {
            self.total_bytes = self.total_bytes.saturating_sub(prev.byte_len);
        } else {
            self.by_page
                .entry((tile_id.buffer_id, tile_id.page_idx))
                .or_default()
                .push(tile_id);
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

    /// Decide residency for a raster delivered by a worker.
    ///
    /// `current_epoch` is the buffer's live reload epoch (`None` when
    /// the buffer no longer exists). A raster from any other epoch is
    /// rejected without touching the cache, and the caller must not
    /// upload it: the cache is the one place that decides which tiles
    /// may become GPU residents.
    pub fn accept(
        &mut self,
        tile_id: TileId,
        width: u32,
        height: u32,
        rgba: Arc<[u8]>,
        current_epoch: Option<ReloadEpoch>,
    ) -> TileAcceptance {
        if current_epoch != Some(tile_id.reload_epoch) {
            return TileAcceptance::Rejected;
        }
        self.insert(tile_id, width, height, rgba);
        TileAcceptance::Accepted
    }

    fn evict_over_budget(&mut self, protect: Option<TileId>) {
        if self.total_bytes <= self.budget_bytes {
            return;
        }
        let protected_tiles: HashSet<TileId> = self
            .protected_by_pane
            .borrow()
            .values()
            .flatten()
            .copied()
            .collect();
        let is_protected = |id: &TileId| protected_tiles.contains(id);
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
            self.drop_entry(victim);
        }
    }

    /// Remove every entry matching `keep`'s negation and queue each
    /// as a pending GPU eviction. All bulk-eviction entry points
    /// funnel through here so byte accounting can't drift.
    fn evict_where(&mut self, mut drop: impl FnMut(&TileId) -> bool) {
        let victims: Vec<TileId> = self.entries.keys().copied().filter(|id| drop(id)).collect();
        for victim in victims {
            self.drop_entry(victim);
        }
    }

    pub fn evict_buffer(&mut self, buffer_id: BufferId) {
        self.evict_where(|id| id.buffer_id == buffer_id);
    }

    /// Drop every cached raster of one page (any bucket/epoch): used
    /// when a late measurement changes the page aspect, making the
    /// anisotropically-resampled texture permanently distorted.
    pub fn evict_page(&mut self, buffer_id: BufferId, page_idx: u32) {
        let Some(victims) = self.by_page.get(&(buffer_id, page_idx)).cloned() else {
            return;
        };
        for victim in victims {
            self.drop_entry(victim);
        }
    }

    pub fn evict_older_epochs_for_page(
        &mut self,
        buffer_id: BufferId,
        page_idx: u32,
        keep_epoch: ReloadEpoch,
    ) {
        let Some(victims) = self.by_page.get(&(buffer_id, page_idx)).map(|ids| {
            ids.iter()
                .copied()
                .filter(|id| id.reload_epoch < keep_epoch)
                .collect::<Vec<_>>()
        }) else {
            return;
        };
        for victim in victims {
            self.drop_entry(victim);
        }
    }

    pub fn evict_all(&mut self) {
        self.evict_where(|_| true);
    }

    pub(crate) fn take_evictions(&mut self) -> Vec<TileId> {
        std::mem::take(&mut self.pending_evictions)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use slotmap::SlotMap;

    fn test_buffer_id() -> BufferId {
        let mut map: SlotMap<BufferId, ()> = SlotMap::with_key();
        map.insert(())
    }

    fn tile(
        buffer_id: BufferId,
        page_idx: u32,
        reload_epoch: ReloadEpoch,
        zoom_bucket: u16,
    ) -> TileId {
        TileId::new(buffer_id, reload_epoch, page_idx, zoom_bucket)
    }

    #[test]
    fn readonly_get_bumps_recency_so_t2_evicts_before_t1() {
        // 32 MiB is the budget floor; three shared 11 MiB tiles exceed it.
        let mut cache = TileCache::new(32, 32);
        let chunk: Arc<[u8]> = Arc::from(vec![0u8; 11 * 1024 * 1024]);
        let buffer_id = test_buffer_id();
        let (t1, t2, t3) = (
            tile(buffer_id, 0, ReloadEpoch(1), 100),
            tile(buffer_id, 1, ReloadEpoch(1), 100),
            tile(buffer_id, 2, ReloadEpoch(1), 100),
        );
        cache.insert(t1, 10, 10, Arc::clone(&chunk));
        cache.insert(t2, 10, 10, Arc::clone(&chunk));

        // Display read of t1 must make t2 the LRU victim, not t1 (FIFO bug).
        assert!(cache.get_cached(&t1).is_some());

        cache.insert(t3, 10, 10, Arc::clone(&chunk));
        assert_eq!(cache.take_evictions(), vec![t2]);
        assert!(cache.contains(&t1));
        assert!(cache.contains(&t3));
    }

    #[test]
    fn best_available_cached_bumps_recency() {
        let mut cache = TileCache::new(32, 32);
        let chunk: Arc<[u8]> = Arc::from(vec![0u8; 11 * 1024 * 1024]);
        let buffer_id = test_buffer_id();
        let (t1, t2, t3) = (
            tile(buffer_id, 0, ReloadEpoch(1), 90),
            tile(buffer_id, 1, ReloadEpoch(1), 100),
            tile(buffer_id, 2, ReloadEpoch(1), 100),
        );
        cache.insert(t1, 10, 10, Arc::clone(&chunk));
        cache.insert(t2, 10, 10, Arc::clone(&chunk));

        // Closest-bucket hit on t1 counts as a use.
        assert_eq!(
            cache.best_available_cached(buffer_id, ReloadEpoch(1), 0, 100),
            Some(t1)
        );

        cache.insert(t3, 10, 10, Arc::clone(&chunk));
        assert_eq!(cache.take_evictions(), vec![t2]);
        assert!(cache.contains(&t1));
    }

    #[test]
    fn epoch_fallback_cached_bumps_recency() {
        let mut cache = TileCache::new(32, 32);
        let chunk: Arc<[u8]> = Arc::from(vec![0u8; 11 * 1024 * 1024]);
        let buffer_id = test_buffer_id();
        let (t1, t2, t3) = (
            tile(buffer_id, 0, ReloadEpoch(1), 100),
            tile(buffer_id, 1, ReloadEpoch(1), 100),
            tile(buffer_id, 2, ReloadEpoch(2), 100),
        );
        cache.insert(t1, 10, 10, Arc::clone(&chunk));
        cache.insert(t2, 10, 10, Arc::clone(&chunk));

        // Zero-flicker fallback to the previous epoch also counts as a use.
        assert_eq!(
            cache.best_available_with_epoch_fallback_cached(buffer_id, ReloadEpoch(2), 0, 100),
            Some(t1)
        );

        cache.insert(t3, 10, 10, Arc::clone(&chunk));
        assert_eq!(cache.take_evictions(), vec![t2]);
        assert!(cache.contains(&t1));
    }

    #[test]
    fn accept_rejects_a_stale_epoch_without_touching_the_cache() {
        let mut cache = TileCache::new(32, 32);
        let buffer_id = test_buffer_id();
        let live = tile(buffer_id, 0, ReloadEpoch(2), 100);
        let stale = tile(buffer_id, 0, ReloadEpoch(1), 100);
        let rgba: Arc<[u8]> = Arc::from(vec![0u8; 4]);

        assert_eq!(
            cache.accept(stale, 2, 2, Arc::clone(&rgba), Some(ReloadEpoch(2))),
            TileAcceptance::Rejected
        );
        assert!(!cache.contains(&stale));
        assert!(cache.take_evictions().is_empty());

        assert_eq!(
            cache.accept(stale, 2, 2, Arc::clone(&rgba), None),
            TileAcceptance::Rejected
        );
        assert!(!cache.contains(&stale));

        assert_eq!(
            cache.accept(live, 2, 2, rgba, Some(ReloadEpoch(2))),
            TileAcceptance::Accepted
        );
        assert!(cache.contains(&live));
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
