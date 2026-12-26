use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use super::version_survives_reload;
use crate::buffer::{BufferId, PageKey, ReloadEpoch};
use crate::render::TileId;

const FAILURE_BACKOFF: Duration = Duration::from_secs(5);
const MAX_FAILED_ENTRIES: usize = 8192;

/// Tracks in-flight page measurements and negative-cache failure backoff
/// for tiles and measures so corrupt pages do not churn worker threads.
pub(super) struct RenderTracker {
    failed_tiles: HashMap<TileId, Instant>,
    measure_requested: Mutex<HashSet<PageKey>>,
    failed_measures: HashMap<PageKey, Instant>,
}

impl RenderTracker {
    pub(super) fn new() -> Self {
        Self {
            failed_tiles: HashMap::new(),
            measure_requested: Mutex::new(HashSet::new()),
            failed_measures: HashMap::new(),
        }
    }

    fn requested_set(&self) -> MutexGuard<'_, HashSet<PageKey>> {
        self.measure_requested
            .lock()
            .expect("measure_requested lock poisoned")
    }

    fn is_backed_off<K: Eq + std::hash::Hash>(
        map: &HashMap<K, Instant>,
        key: &K,
        now: Instant,
    ) -> bool {
        map.get(key)
            .is_some_and(|t| now.saturating_duration_since(*t) < FAILURE_BACKOFF)
    }

    pub(super) fn mark_measures_requested(&self, keys: impl IntoIterator<Item = PageKey>) {
        let mut requested = self.requested_set();
        requested.extend(keys);
    }

    pub(super) fn try_request_measure(&self, key: PageKey, now: Instant) -> bool {
        if Self::is_backed_off(&self.failed_measures, &key, now) {
            tracing::debug!(?key, "measure request skipped: in failure backoff");
            return false;
        }
        self.requested_set().insert(key)
    }

    pub(super) fn finish_measure(&mut self, key: PageKey, measured: bool, now: Instant) {
        self.requested_set().remove(&key);
        if !measured {
            if self.failed_measures.len() > MAX_FAILED_ENTRIES {
                tracing::warn!(
                    limit = MAX_FAILED_ENTRIES,
                    "failed_measures cache exceeded limit; clearing"
                );
                self.failed_measures.clear();
            }
            tracing::debug!(?key, "activating measure failure backoff");
            self.failed_measures.insert(key, now);
            return;
        }
        self.failed_measures.remove(&key);
        let buffer_id = key.version.buffer_id;
        let page_idx = key.page;
        self.failed_tiles
            .retain(|t, _| !(t.buffer_id == buffer_id && t.page_idx == page_idx));
    }

    pub(super) fn is_tile_backed_off(&self, tile_id: &TileId, now: Instant) -> bool {
        Self::is_backed_off(&self.failed_tiles, tile_id, now)
    }

    pub(super) fn record_tile_failure(&mut self, tile_id: TileId, now: Instant) {
        if self.failed_tiles.len() > MAX_FAILED_ENTRIES {
            tracing::warn!(
                limit = MAX_FAILED_ENTRIES,
                "failed_tiles cache exceeded limit; clearing"
            );
            self.failed_tiles.clear();
        }
        tracing::debug!(?tile_id, "activating tile failure backoff");
        self.failed_tiles.insert(tile_id, now);
    }

    pub(super) fn clear_tile_failure(&mut self, tile_id: &TileId) {
        self.failed_tiles.remove(tile_id);
    }

    pub(super) fn prune_buffer(&mut self, buffer_id: BufferId) {
        self.failed_tiles.retain(|t, _| t.buffer_id != buffer_id);
        self.failed_measures
            .retain(|key, _| key.version.buffer_id != buffer_id);
        self.requested_set()
            .retain(|key| key.version.buffer_id != buffer_id);
    }

    pub(super) fn prune_reload(&mut self, buffer_id: BufferId, new_epoch: ReloadEpoch) {
        self.requested_set()
            .retain(|key| version_survives_reload(&key.version, buffer_id, new_epoch));
        self.failed_measures
            .retain(|key, _| version_survives_reload(&key.version, buffer_id, new_epoch));
        self.failed_tiles
            .retain(|tid, _| tid.buffer_id != buffer_id || tid.reload_epoch == new_epoch);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::buffer::BufferVersion;
    use crate::clock::{Clock, TestClock};
    use slotmap::SlotMap;

    fn test_buffer_id() -> BufferId {
        let mut map: SlotMap<BufferId, ()> = SlotMap::with_key();
        map.insert(())
    }

    #[test]
    fn measure_dedup_and_backoff_expire_with_clock() {
        let clock = TestClock::new();
        let mut tracker = RenderTracker::new();
        let bid = test_buffer_id();
        let key = PageKey::new(BufferVersion::new(bid, ReloadEpoch(1)), 0);

        assert!(tracker.try_request_measure(key, clock.now()));
        assert!(!tracker.try_request_measure(key, clock.now()));

        tracker.finish_measure(key, false, clock.now());
        assert!(!tracker.try_request_measure(key, clock.now()));

        clock.advance(Duration::from_secs(6));
        assert!(tracker.try_request_measure(key, clock.now()));
    }

    #[test]
    fn successful_measure_clears_matching_tile_failures() {
        let clock = TestClock::new();
        let mut tracker = RenderTracker::new();
        let bid = test_buffer_id();
        let key = PageKey::new(BufferVersion::new(bid, ReloadEpoch(1)), 2);
        let tile = TileId::new(bid, ReloadEpoch(1), 2, 100);
        let other_tile = TileId::new(bid, ReloadEpoch(1), 3, 100);

        tracker.record_tile_failure(tile, clock.now());
        tracker.record_tile_failure(other_tile, clock.now());
        assert!(tracker.is_tile_backed_off(&tile, clock.now()));

        tracker.finish_measure(key, true, clock.now());
        assert!(!tracker.is_tile_backed_off(&tile, clock.now()));
        assert!(tracker.is_tile_backed_off(&other_tile, clock.now()));
    }

    #[test]
    fn reload_and_buffer_pruning_drop_stale_entries() {
        let clock = TestClock::new();
        let mut tracker = RenderTracker::new();
        let bid = test_buffer_id();
        let old_key = PageKey::new(BufferVersion::new(bid, ReloadEpoch(1)), 0);
        let new_key = PageKey::new(BufferVersion::new(bid, ReloadEpoch(2)), 0);
        let tile = TileId::new(bid, ReloadEpoch(1), 0, 100);

        tracker.finish_measure(old_key, false, clock.now());
        tracker.finish_measure(new_key, false, clock.now());
        tracker.record_tile_failure(tile, clock.now());

        tracker.prune_reload(bid, ReloadEpoch(2));
        assert!(tracker.try_request_measure(old_key, clock.now()));
        assert!(!tracker.try_request_measure(new_key, clock.now()));

        tracker.prune_buffer(bid);
        assert!(!tracker.is_tile_backed_off(&tile, clock.now()));
        assert!(tracker.try_request_measure(new_key, clock.now()));
    }

    #[test]
    fn tile_failure_cap_clears_when_exceeded() {
        let clock = TestClock::new();
        let mut tracker = RenderTracker::new();
        let bid = test_buffer_id();
        let first = TileId::new(bid, ReloadEpoch(1), 0, 100);
        for page in 0..=(MAX_FAILED_ENTRIES as u32) {
            tracker.record_tile_failure(TileId::new(bid, ReloadEpoch(1), page, 100), clock.now());
        }
        assert!(tracker.is_tile_backed_off(&first, clock.now()));
        let overflow = TileId::new(bid, ReloadEpoch(1), MAX_FAILED_ENTRIES as u32 + 1, 100);
        tracker.record_tile_failure(overflow, clock.now());
        assert!(!tracker.is_tile_backed_off(&first, clock.now()));
        assert!(tracker.is_tile_backed_off(&overflow, clock.now()));
    }
}
