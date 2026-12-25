use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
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

/// Bounded LRU map shared by engine page-text/link, layout, and cover caches.
/// A monotonic sequence index in a `BTreeMap` keeps promote, remove, and
/// eviction O(log N) instead of linear scans.
#[derive(Debug)]
pub struct LruCache<K, V>
where
    K: Eq + std::hash::Hash + Clone,
{
    map: HashMap<K, (V, u64)>,
    by_seq: BTreeMap<u64, K>,
    next_seq: u64,
    capacity: usize,
}

impl<K, V> LruCache<K, V>
where
    K: Eq + std::hash::Hash + Clone,
{
    pub fn new(capacity: usize) -> Self {
        Self {
            map: HashMap::new(),
            by_seq: BTreeMap::new(),
            next_seq: 0,
            capacity,
        }
    }

    fn alloc_seq(&mut self) -> u64 {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1);
        seq
    }

    fn promote_existing(&mut self, key: &K) {
        let new_seq = self.alloc_seq();
        if let Some((_, seq_slot)) = self.map.get_mut(key) {
            let old_seq = *seq_slot;
            *seq_slot = new_seq;
            self.by_seq.remove(&old_seq);
            self.by_seq.insert(new_seq, key.clone());
        }
    }

    pub fn get(&mut self, key: &K) -> Option<&V> {
        if self.map.contains_key(key) {
            self.promote_existing(key);
        }
        self.map.get(key).map(|(v, _)| v)
    }

    /// Promote an existing key to most-recently-used; false when absent.
    pub(crate) fn touch(&mut self, key: &K) -> bool {
        if !self.map.contains_key(key) {
            return false;
        }
        self.promote_existing(key);
        true
    }

    pub fn peek(&self, key: &K) -> Option<&V> {
        self.map.get(key).map(|(v, _)| v)
    }

    pub fn contains_key(&self, key: &K) -> bool {
        self.map.contains_key(key)
    }

    pub fn insert(&mut self, key: K, value: V) {
        let _ = self.insert_evicting(key, value);
    }

    /// Insert like `insert`, returning keys evicted to honour capacity.
    pub(crate) fn insert_evicting(&mut self, key: K, value: V) -> Vec<K> {
        if self.capacity == 0 {
            return vec![key];
        }
        let new_seq = self.alloc_seq();
        // Existing key: replace value and promote to MRU (a fresh
        // write must not keep its old, possibly LRU-end, position).
        if let Some((_, old_seq)) = self.map.insert(key.clone(), (value, new_seq)) {
            self.by_seq.remove(&old_seq);
        }
        self.by_seq.insert(new_seq, key);
        let mut evicted = Vec::new();
        while self.by_seq.len() > self.capacity {
            let Some((_, old)) = self.by_seq.pop_first() else {
                break;
            };
            self.map.remove(&old);
            evicted.push(old);
        }
        evicted
    }

    pub fn retain(&mut self, mut keep: impl FnMut(&K, &mut V) -> bool) {
        self.map.retain(|k, (v, _)| keep(k, v));
        let map = &self.map;
        self.by_seq.retain(|_, k| map.contains_key(k));
    }

    pub fn remove(&mut self, key: &K) -> Option<V> {
        let (value, seq) = self.map.remove(key)?;
        self.by_seq.remove(&seq);
        Some(value)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&K, &V)> {
        self.map.iter().map(|(k, (v, _))| (k, v))
    }

    pub fn clear(&mut self) {
        self.map.clear();
        self.by_seq.clear();
    }
}

/// Outcome of `TileCache::accept`: only `Accepted` rasters may be uploaded to the GPU.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TileAcceptance {
    Accepted,
    Rejected,
}

/// CPU tile LRU whose evictions emit `TileId`s so the GPU cache frees VRAM in
/// strict lockstep.
#[derive(Debug)]
pub struct TileCache {
    entries: HashMap<TileId, CachedTile>,
    by_page: HashMap<(BufferId, u32), Vec<TileId>>,
    /// Recency index (`last_used_seq -> TileId`) kept in lockstep with
    /// `CachedTile::last_used_seq` so `evict_over_budget` finds the oldest
    /// unprotected victim without scanning every tile.
    by_seq: RefCell<BTreeMap<u64, TileId>>,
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
            by_seq: RefCell::new(BTreeMap::new()),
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
            let old_seq = entry.last_used_seq.get();
            let new_seq = self.next_seq();
            entry.last_used_seq.set(new_seq);
            let mut by_seq = self.by_seq.borrow_mut();
            by_seq.remove(&old_seq);
            by_seq.insert(new_seq, *id);
        }
    }

    fn drop_entry(&mut self, victim: TileId) {
        if let Some(removed) = self.entries.remove(&victim) {
            self.by_seq.get_mut().remove(&removed.last_used_seq.get());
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
        let Some(entry) = self.entries.get(id) else {
            tracing::trace!(tile = ?id, "tile cache miss");
            return None;
        };
        tracing::trace!(tile = ?id, "tile cache hit");
        self.bump_recency(id);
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
            tracing::trace!(tile = ?exact, "tile cache exact hit");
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
        match best {
            Some((dist, id)) => {
                tracing::trace!(
                    tile = ?id,
                    target_bucket,
                    bucket_dist = dist,
                    "tile cache nearest-bucket hit"
                );
                self.bump_recency(&id);
                Some(id)
            }
            None => {
                tracing::trace!(
                    buffer_id = ?buffer_id,
                    reload_epoch = reload_epoch.0,
                    page = page_idx,
                    target_bucket,
                    "tile cache miss for current epoch"
                );
                None
            }
        }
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
        best.map(|(fallback_epoch, dist, id)| {
            tracing::trace!(
                tile = ?id,
                requested_epoch = reload_epoch.0,
                fallback_epoch = fallback_epoch.0,
                bucket_dist = dist,
                "tile cache epoch-fallback hit"
            );
            self.bump_recency(&id);
            id
        })
    }

    fn insert(&mut self, tile_id: TileId, width: u32, height: u32, rgba: Arc<[u8]>) {
        let byte_len = rgba.len();
        if let Some(prev) = self.entries.remove(&tile_id) {
            self.by_seq.get_mut().remove(&prev.last_used_seq.get());
            self.total_bytes = self.total_bytes.saturating_sub(prev.byte_len);
        } else {
            self.by_page
                .entry((tile_id.buffer_id, tile_id.page_idx))
                .or_default()
                .push(tile_id);
        }
        let seq = self.next_seq();
        self.total_bytes = self.total_bytes.saturating_add(byte_len);
        self.by_seq.get_mut().insert(seq, tile_id);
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

    /// Decide residency for a worker raster: `current_epoch` is the buffer's live
    /// reload epoch (`None` when gone), and any other epoch is rejected untouched.
    /// The cache is the sole decider of what may become a GPU resident.
    pub fn accept(
        &mut self,
        tile_id: TileId,
        width: u32,
        height: u32,
        rgba: Arc<[u8]>,
        current_epoch: Option<ReloadEpoch>,
    ) -> TileAcceptance {
        if current_epoch != Some(tile_id.reload_epoch) {
            tracing::debug!(
                tile = ?tile_id,
                current_epoch = ?current_epoch.map(|e| e.0),
                "rejected stale tile raster"
            );
            return TileAcceptance::Rejected;
        }
        tracing::trace!(
            tile = ?tile_id,
            width,
            height,
            byte_len = rgba.len(),
            total_bytes = self.total_bytes,
            "accepted tile raster"
        );
        self.insert(tile_id, width, height, rgba);
        TileAcceptance::Accepted
    }

    fn evict_over_budget(&mut self, protect: Option<TileId>) {
        if self.total_bytes <= self.budget_bytes {
            return;
        }
        let before_bytes = self.total_bytes;
        let mut evicted_count = 0usize;
        let protected_tiles: HashSet<TileId> = self
            .protected_by_pane
            .borrow()
            .values()
            .flatten()
            .copied()
            .collect();
        let is_protected = |id: &TileId| protected_tiles.contains(id);
        while self.total_bytes > self.budget_bytes && self.entries.len() > 1 {
            // Oldest-first: prefer tiles no active pane shows, but fall back to
            // visible ones so the byte budget stays a hard limit.
            let oldest_unprotected = self
                .by_seq
                .get_mut()
                .values()
                .copied()
                .find(|id| Some(*id) != protect && !is_protected(id));
            let victim = oldest_unprotected.or_else(|| {
                self.by_seq
                    .get_mut()
                    .values()
                    .copied()
                    .find(|id| Some(*id) != protect)
            });
            let Some(victim) = victim else {
                break;
            };
            self.drop_entry(victim);
            evicted_count += 1;
        }
        if evicted_count > 0 {
            tracing::debug!(
                evicted_count,
                before_bytes,
                after_bytes = self.total_bytes,
                budget_bytes = self.budget_bytes,
                remaining_tiles = self.entries.len(),
                "evicted tiles under budget pressure"
            );
        }
    }

    /// Remove every entry failing `keep` and queue each as a pending GPU
    /// eviction; all bulk evictions funnel here so byte accounting can't drift.
    fn evict_where(&mut self, mut drop: impl FnMut(&TileId) -> bool) {
        let victims: Vec<TileId> = self.entries.keys().copied().filter(|id| drop(id)).collect();
        for victim in victims {
            self.drop_entry(victim);
        }
    }

    pub fn evict_buffer(&mut self, buffer_id: BufferId) {
        let before = self.entries.len();
        self.evict_where(|id| id.buffer_id == buffer_id);
        let evicted = before.saturating_sub(self.entries.len());
        if evicted > 0 {
            tracing::debug!(buffer_id = ?buffer_id, evicted, "evicted buffer tiles");
        }
    }

    /// Drop every cached raster of one page (any bucket/epoch): a late measurement
    /// can change the page aspect, permanently distorting the resampled texture.
    pub fn evict_page(&mut self, buffer_id: BufferId, page_idx: u32) {
        let Some(victims) = self.by_page.get(&(buffer_id, page_idx)).cloned() else {
            return;
        };
        tracing::trace!(buffer_id = ?buffer_id, page = page_idx, count = victims.len(), "evicted page tiles");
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
        if !victims.is_empty() {
            tracing::trace!(
                buffer_id = ?buffer_id,
                page = page_idx,
                keep_epoch = keep_epoch.0,
                count = victims.len(),
                "evicted older-epoch tiles for page"
            );
        }
        for victim in victims {
            self.drop_entry(victim);
        }
    }

    pub fn evict_all(&mut self) {
        let evicted = self.entries.len();
        self.evict_where(|_| true);
        if evicted > 0 {
            tracing::debug!(evicted, "evicted all tiles from cache");
        }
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

        // A display read of t1 must make t2 the LRU victim, not t1.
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
