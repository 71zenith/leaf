use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use crate::buffer::{BufferId, DocFormat, ReloadEpoch};
use crate::pane::{PaneId, SplitSlot};
use crate::render::TileId;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum RenderPriority {
    Visible = 0,
    AdjacentPrefetch = 1,
    Background = 2,
}

#[derive(Debug, Clone)]
pub struct RenderPageJob {
    pub pane_id: PaneId,
    pub tile_id: TileId,
    pub path: PathBuf,
    pub format: DocFormat,
    pub mupdf_page_idx: usize,
    pub target_w: u32,
    pub target_h: u32,
}

#[derive(Debug, Clone)]
pub struct MeasurePageJob {
    pub buffer_id: BufferId,
    pub generation: u32,
    pub reload_epoch: ReloadEpoch,
    pub path: PathBuf,
    pub format: DocFormat,
    pub logical_page: usize,
    pub mupdf_page_idx: usize,
}

#[derive(Debug, Clone)]
pub struct SearchDocumentJob {
    pub buffer_id: BufferId,
    pub generation: u32,
    pub reload_epoch: ReloadEpoch,
    pub search_gen: u64,
    pub active_search_gen: Arc<AtomicU64>,
    pub path: PathBuf,
    pub format: DocFormat,
    pub query: String,
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub max_hits: usize,
    pub total_pages: usize,
    /// Page to scan first (typically the active pane's current page), wrapping
    /// around `0..start_page` so on-screen hits appear immediately.
    pub start_page: usize,
    pub cbz_remap: Option<Vec<usize>>,
}

#[derive(Debug, Clone)]
pub struct VerifyReloadJob {
    pub buffer_id: BufferId,
    pub generation: u32,
    pub expected_epoch: ReloadEpoch,
    /// Monotonic enqueue sequence: distinguishes in-flight verifies even for
    /// same buffer+epoch races.
    pub seq: u64,
    pub path: PathBuf,
    pub format: DocFormat,
}

#[derive(Debug, Clone)]
pub struct RenderCoverJob {
    pub generation: u64,
    pub item_key: String,
    pub calibre_cover: Option<PathBuf>,
    pub doc_fallback: Option<(DocFormat, PathBuf)>,
    pub covers_dir: PathBuf,
}

#[derive(Debug, Clone)]
pub struct OpenDocumentJob {
    pub slot: SplitSlot,
    pub pane_id: PaneId,
    pub path: PathBuf,
    pub format: DocFormat,
    pub request_seq: u64,
}

#[derive(Debug, Clone)]
pub enum WorkerJob {
    RenderPage {
        priority: RenderPriority,
        job: RenderPageJob,
    },
    MeasurePage(MeasurePageJob),
    SearchDocument(SearchDocumentJob),
    VerifyReload(VerifyReloadJob),
    OpenDocument(OpenDocumentJob),
    RenderCover(RenderCoverJob),
}

#[derive(Debug, Default)]
struct MailboxState {
    shutdown: bool,
    buffer_epoch: HashMap<BufferId, ReloadEpoch>,
    wanted_by_pane: HashMap<PaneId, HashSet<TileId>>,
    visible_by_pane: HashMap<PaneId, VecDeque<RenderPageJob>>,
    prefetch_by_pane: HashMap<PaneId, VecDeque<RenderPageJob>>,
    pane_order: VecDeque<PaneId>,
    background_measure: VecDeque<MeasurePageJob>,
    background_search: VecDeque<SearchDocumentJob>,
    background_reload: VecDeque<VerifyReloadJob>,
    background_open: VecDeque<OpenDocumentJob>,
    background_covers: VecDeque<RenderCoverJob>,
    in_flight_tiles: HashSet<TileId>,
    /// Live MuPDF cookie pointers (as `usize`) for in-flight renders, registered
    /// by the owning worker so any thread can abort an unwanted render mid-run.
    cookie_ptrs: HashMap<TileId, usize>,
    /// Tiles aborted mid-run: MuPDF abort breaks the loop without setting
    /// `incomplete`, so partial results are detected via this mark.
    cookie_aborted: HashSet<TileId>,
    cancel_requeues: HashMap<TileId, u32>,
    /// Verify-reload jobs popped by workers but not yet applied by the engine,
    /// in pop order: `(buffer_id, expected_epoch, seq)`.
    reload_in_flight: Vec<(BufferId, ReloadEpoch, u64)>,
    next_reload_seq: u64,
    removed_seq: u64,
    removed_buffers: VecDeque<(u64, BufferId)>,
}

/// Non-blocking, coalescing priority mailbox (`Visible` > `AdjacentPrefetch` >
/// `Background`); idle workers park on a `Condvar` instead of spinning.
#[derive(Debug)]
pub struct RenderMailbox {
    inner: Mutex<MailboxState>,
    condvar: Condvar,
}

impl Default for RenderMailbox {
    fn default() -> Self {
        Self::new()
    }
}

impl RenderMailbox {
    fn lock_state(&self) -> std::sync::MutexGuard<'_, MailboxState> {
        self.inner.lock().expect("mailbox lock poisoned")
    }

    pub fn new() -> Self {
        Self {
            inner: Mutex::new(MailboxState::default()),
            condvar: Condvar::new(),
        }
    }

    pub fn set_buffer_epoch(&self, buffer_id: BufferId, epoch: ReloadEpoch) {
        let mut state = self.lock_state();
        state.buffer_epoch.insert(buffer_id, epoch);
    }

    pub fn remove_buffer(&self, buffer_id: BufferId) {
        let mut state = self.lock_state();
        // Abort this buffer's in-flight renders, then purge registry state so nothing leaks.
        let doomed: Vec<TileId> = state
            .cookie_ptrs
            .keys()
            .copied()
            .filter(|t| t.buffer_id == buffer_id)
            .collect();
        let aborted = doomed.len();
        for tile_id in doomed {
            abort_cookie_ptr(&mut state, tile_id);
        }
        state.cookie_ptrs.retain(|t, _| t.buffer_id != buffer_id);
        state.cookie_aborted.retain(|t| t.buffer_id != buffer_id);
        state
            .cancel_requeues
            .retain(|t, _| t.buffer_id != buffer_id);
        state.buffer_epoch.remove(&buffer_id);
        state
            .background_measure
            .retain(|job| job.buffer_id != buffer_id);
        // Drop queued search/reload work too: workers would scan a document that no longer exists.
        state
            .background_search
            .retain(|job| job.buffer_id != buffer_id);
        state
            .background_reload
            .retain(|job| job.buffer_id != buffer_id);
        state.reload_in_flight.retain(|(b, _, _)| *b != buffer_id);
        for set in state.wanted_by_pane.values_mut() {
            set.retain(|t| t.buffer_id != buffer_id);
        }
        for queue in state.visible_by_pane.values_mut() {
            queue.retain(|j| j.tile_id.buffer_id != buffer_id);
        }
        for queue in state.prefetch_by_pane.values_mut() {
            queue.retain(|j| j.tile_id.buffer_id != buffer_id);
        }
        state.removed_seq += 1;
        let seq = state.removed_seq;
        state.removed_buffers.push_back((seq, buffer_id));
        if state.removed_buffers.len() > 256 {
            state.removed_buffers.pop_front();
        }
        tracing::debug!(buffer_id = ?buffer_id, aborted_cookies = aborted, removed_seq = seq, "removed buffer from mailbox");
        self.condvar.notify_all();
    }

    /// Returns `Some(ids)` for newly removed buffers since `*seen_seq`, or `None`
    /// if the ring buffer wrapped (>256 removals) and callers should clear all caches.
    pub fn removed_buffers_since(&self, seen_seq: &mut u64) -> Option<Vec<BufferId>> {
        let state = self.lock_state();
        if state.removed_seq == *seen_seq {
            return Some(Vec::new());
        }
        let overflowed = state
            .removed_buffers
            .front()
            .is_some_and(|(oldest_seq, _)| *oldest_seq > seen_seq.saturating_add(1));
        if overflowed {
            *seen_seq = state.removed_seq;
            return None;
        }
        let ids: Vec<BufferId> = state
            .removed_buffers
            .iter()
            .filter(|(seq, _)| *seq > *seen_seq)
            .map(|(_, buffer_id)| *buffer_id)
            .collect();
        *seen_seq = state.removed_seq;
        Some(ids)
    }

    /// Replace this pane's queued `Visible`/`AdjacentPrefetch` jobs with the latest
    /// viewport slice, recording `wanted_by_pane` so still-needed tiles are never aborted.
    pub fn set_pane_requests(
        &self,
        pane_id: PaneId,
        mut visible: Vec<RenderPageJob>,
        mut prefetch: Vec<RenderPageJob>,
    ) {
        let mut state = self.lock_state();
        if state.shutdown {
            tracing::trace!(pane_id = ?pane_id, "ignoring set_pane_requests after shutdown");
            return;
        }
        let mut wanted = HashSet::with_capacity(visible.len() + prefetch.len());
        for job in &visible {
            wanted.insert(job.tile_id);
        }
        for job in &prefetch {
            wanted.insert(job.tile_id);
        }
        // Only wake workers when the wanted/queued sets actually changed.
        let wanted_changed = match state.wanted_by_pane.get(&pane_id) {
            Some(old) => *old != wanted,
            None => !wanted.is_empty(),
        };
        if wanted.is_empty() {
            state.wanted_by_pane.remove(&pane_id);
        } else {
            state.wanted_by_pane.insert(pane_id, wanted);
        }
        // Abort in-flight renders nobody wants anymore, mid-run.
        abort_unwanted_cookies(&mut state);

        visible.retain(|j| !state.in_flight_tiles.contains(&j.tile_id));
        prefetch.retain(|j| !state.in_flight_tiles.contains(&j.tile_id));

        let visible_changed = !queue_tile_ids_eq(state.visible_by_pane.get(&pane_id), &visible);
        let prefetch_changed = !queue_tile_ids_eq(state.prefetch_by_pane.get(&pane_id), &prefetch);

        if visible.is_empty() {
            state.visible_by_pane.remove(&pane_id);
        } else {
            state
                .visible_by_pane
                .insert(pane_id, VecDeque::from(visible));
        }

        if prefetch.is_empty() {
            state.prefetch_by_pane.remove(&pane_id);
        } else {
            state
                .prefetch_by_pane
                .insert(pane_id, VecDeque::from(prefetch));
        }

        state.pane_order.retain(|&p| p != pane_id);
        state.pane_order.push_front(pane_id);

        if wanted_changed || visible_changed || prefetch_changed {
            self.condvar.notify_all();
        }
    }

    pub fn clear_pane(&self, pane_id: PaneId) {
        let mut state = self.lock_state();
        state.wanted_by_pane.remove(&pane_id);
        state.visible_by_pane.remove(&pane_id);
        state.prefetch_by_pane.remove(&pane_id);
        state.pane_order.retain(|&p| p != pane_id);
        abort_unwanted_cookies(&mut state);
    }

    pub fn enqueue_single_visible(&self, job: RenderPageJob) {
        let mut state = self.lock_state();
        if state.shutdown {
            tracing::trace!(tile = ?job.tile_id, "ignoring enqueue_single_visible after shutdown");
            return;
        }
        state
            .wanted_by_pane
            .entry(job.pane_id)
            .or_default()
            .insert(job.tile_id);
        if state.in_flight_tiles.contains(&job.tile_id) {
            return;
        }
        let queue = state.visible_by_pane.entry(job.pane_id).or_default();
        if !queue.iter().any(|existing| existing.tile_id == job.tile_id) {
            tracing::trace!(pane_id = ?job.pane_id, tile = ?job.tile_id, "enqueued single visible render job");
            queue.push_back(job);
            self.condvar.notify_all();
        }
    }

    pub fn enqueue_measure_jobs(&self, jobs: Vec<MeasurePageJob>) {
        if jobs.is_empty() {
            return;
        }
        let mut state = self.lock_state();
        if state.shutdown {
            tracing::trace!(
                count = jobs.len(),
                "ignoring enqueue_measure_jobs after shutdown"
            );
            return;
        }
        // Build the queued-key set once (O(N)) instead of scanning the queue per job
        // (O(N^2) under the lock); inserting accepted keys also dedupes within the batch.
        let mut queued: HashSet<(BufferId, u32, ReloadEpoch, usize)> = state
            .background_measure
            .iter()
            .map(|existing| {
                (
                    existing.buffer_id,
                    existing.generation,
                    existing.reload_epoch,
                    existing.logical_page,
                )
            })
            .collect();
        let mut added = 0usize;
        for job in jobs {
            let key = (
                job.buffer_id,
                job.generation,
                job.reload_epoch,
                job.logical_page,
            );
            if queued.insert(key) {
                state.background_measure.push_back(job);
                added += 1;
            }
        }
        if added > 0 {
            tracing::trace!(added, "enqueued measure jobs");
            self.condvar.notify_all();
        }
    }

    pub fn enqueue_search_job(&self, job: SearchDocumentJob) {
        let mut state = self.lock_state();
        if state.shutdown {
            tracing::trace!(buffer_id = ?job.buffer_id, "ignoring enqueue_search_job after shutdown");
            return;
        }
        tracing::trace!(buffer_id = ?job.buffer_id, search_gen = job.search_gen, total_pages = job.total_pages, "enqueued search job");
        state.background_search.clear();
        state.background_search.push_back(job);
        self.condvar.notify_all();
    }

    pub fn enqueue_verify_reload(&self, mut job: VerifyReloadJob) {
        let mut state = self.lock_state();
        if state.shutdown {
            tracing::trace!(buffer_id = ?job.buffer_id, "ignoring enqueue_verify_reload after shutdown");
            return;
        }
        state.next_reload_seq += 1;
        job.seq = state.next_reload_seq;
        tracing::trace!(buffer_id = ?job.buffer_id, seq = job.seq, path = %job.path.display(), "enqueued verify reload job");
        state
            .background_reload
            .retain(|existing| existing.buffer_id != job.buffer_id);
        state.background_reload.push_back(job);
        self.condvar.notify_all();
    }

    pub fn enqueue_open_document(&self, job: OpenDocumentJob) {
        let mut state = self.lock_state();
        if state.shutdown {
            tracing::trace!(path = %job.path.display(), "ignoring enqueue_open_document after shutdown");
            return;
        }
        tracing::trace!(pane_id = ?job.pane_id, path = %job.path.display(), format = job.format.as_str(), request_seq = job.request_seq, "enqueued open document job");
        state
            .background_open
            .retain(|existing| existing.pane_id != job.pane_id);
        state.background_open.push_back(job);
        self.condvar.notify_all();
    }

    /// Prune queued cover jobs not in `keep_keys` (returning dropped keys so the caller
    /// can unmark them in `CoverCache`), then enqueue `new_jobs` deduplicated.
    pub fn replace_cover_jobs(
        &self,
        keep_keys: &HashSet<String>,
        new_jobs: Vec<RenderCoverJob>,
    ) -> Vec<String> {
        let mut state = self.lock_state();
        if state.shutdown {
            return Vec::new();
        }
        let prev_len = state.background_covers.len();
        let mut dropped = Vec::new();
        let mut retained = VecDeque::with_capacity(prev_len);
        let mut seen = HashSet::with_capacity(prev_len + new_jobs.len());
        while let Some(job) = state.background_covers.pop_front() {
            if keep_keys.contains(&job.item_key) && seen.insert(job.item_key.clone()) {
                retained.push_back(job);
            } else {
                dropped.push(job.item_key);
            }
        }
        state.background_covers = retained;
        let mut added = false;
        for job in new_jobs {
            if seen.insert(job.item_key.clone()) {
                state.background_covers.push_back(job);
                added = true;
            }
        }
        if added {
            self.condvar.notify_all();
        }
        dropped
    }

    /// Pop the highest-priority job eligible for `worker_idx`, parking on the
    /// `Condvar` when none is eligible.
    ///
    /// With >1 workers, Worker 0 owns interactive EPUB work so a preopened
    /// handle is reused without a second layout, and Workers 1.. absorb
    /// background-heavy `SearchDocument`/`RenderCover` so searches never
    /// starve visible renders.
    pub fn pop_blocking_for(&self, worker_idx: usize, worker_count: usize) -> Option<WorkerJob> {
        let epub_owner = worker_idx == 0;
        let allow_background_heavy = worker_count <= 1 || worker_idx != 0;
        let allow_render = |job: &RenderPageJob| epub_owner || job.format != DocFormat::Epub;

        let mut guard = self.lock_state();
        loop {
            let state = &mut *guard;
            if state.shutdown {
                tracing::trace!(
                    worker = worker_idx,
                    "worker exiting mailbox pop on shutdown"
                );
                return None;
            }

            if let Some(job) = pop_from_pane_queues(
                &mut state.visible_by_pane,
                &state.pane_order,
                &state.in_flight_tiles,
                &state.wanted_by_pane,
                &allow_render,
            ) {
                state.in_flight_tiles.insert(job.tile_id);
                tracing::trace!(worker = worker_idx, tile = ?job.tile_id, priority = "visible", "dispatched render job");
                return Some(WorkerJob::RenderPage {
                    priority: RenderPriority::Visible,
                    job,
                });
            }

            if let Some(pos) = state
                .background_open
                .iter()
                .position(|j| epub_owner || j.format != DocFormat::Epub)
                && let Some(job) = state.background_open.remove(pos)
            {
                tracing::trace!(worker = worker_idx, path = %job.path.display(), "dispatched open document job");
                return Some(WorkerJob::OpenDocument(job));
            }

            if let Some(pos) = state
                .background_reload
                .iter()
                .position(|j| epub_owner || j.format != DocFormat::Epub)
                && let Some(job) = state.background_reload.remove(pos)
            {
                state
                    .reload_in_flight
                    .push((job.buffer_id, job.expected_epoch, job.seq));
                tracing::trace!(worker = worker_idx, buffer_id = ?job.buffer_id, seq = job.seq, "dispatched verify reload job");
                return Some(WorkerJob::VerifyReload(job));
            }

            if allow_background_heavy {
                state
                    .background_search
                    .retain(|job| job.active_search_gen.load(Ordering::Relaxed) == job.search_gen);
                if let Some(job) = state.background_search.pop_front() {
                    tracing::trace!(worker = worker_idx, buffer_id = ?job.buffer_id, search_gen = job.search_gen, "dispatched search job");
                    return Some(WorkerJob::SearchDocument(job));
                }
            }

            if let Some(job) = pop_from_pane_queues(
                &mut state.prefetch_by_pane,
                &state.pane_order,
                &state.in_flight_tiles,
                &state.wanted_by_pane,
                &allow_render,
            ) {
                state.in_flight_tiles.insert(job.tile_id);
                tracing::trace!(worker = worker_idx, tile = ?job.tile_id, priority = "prefetch", "dispatched render job");
                return Some(WorkerJob::RenderPage {
                    priority: RenderPriority::AdjacentPrefetch,
                    job,
                });
            }

            if let Some(pos) = state
                .background_measure
                .iter()
                .position(|job| epub_owner || job.format != DocFormat::Epub)
                && let Some(job) = state.background_measure.remove(pos)
            {
                tracing::trace!(worker = worker_idx, buffer_id = ?job.buffer_id, page = job.logical_page, "dispatched measure job");
                return Some(WorkerJob::MeasurePage(job));
            }

            if allow_background_heavy && let Some(job) = state.background_covers.pop_front() {
                tracing::trace!(worker = worker_idx, item_key = %job.item_key, "dispatched cover job");
                return Some(WorkerJob::RenderCover(job));
            }

            guard = self
                .condvar
                .wait(guard)
                .expect("mailbox condvar wait failed");
        }
    }

    pub fn pop_blocking(&self) -> Option<WorkerJob> {
        self.pop_blocking_for(0, 1)
    }

    pub fn register_cookie(&self, tile_id: TileId, ptr: usize) {
        let mut state = self.lock_state();
        state.cookie_ptrs.insert(tile_id, ptr);
        let stale_epoch = state
            .buffer_epoch
            .get(&tile_id.buffer_id)
            .is_some_and(|&epoch| epoch != tile_id.reload_epoch);
        let unwanted = !state.wanted_by_pane.values().any(|w| w.contains(&tile_id));
        if state.shutdown || stale_epoch || unwanted {
            abort_cookie_ptr(&mut state, tile_id);
        } else {
            state.cookie_aborted.remove(&tile_id);
        }
    }

    pub fn cookie_was_aborted(&self, tile_id: TileId) -> bool {
        let state = self.lock_state();
        state.cookie_aborted.contains(&tile_id)
    }

    pub fn unregister_cookie(&self, tile_id: TileId) {
        let mut state = self.lock_state();
        state.cookie_ptrs.remove(&tile_id);
    }

    pub fn finish_in_flight(&self, tile_id: &TileId) {
        let mut state = self.lock_state();
        state.in_flight_tiles.remove(tile_id);
        state.cancel_requeues.remove(tile_id);
        // Belt-and-braces cleanup: the panic path never reaches the worker's unregister hook.
        state.cookie_ptrs.remove(tile_id);
        state.cookie_aborted.remove(tile_id);
    }

    pub fn finish_in_flight_cancelled(&self, job: RenderPageJob) {
        let mut state = self.lock_state();
        state.in_flight_tiles.remove(&job.tile_id);
        state.cookie_ptrs.remove(&job.tile_id);
        // Epoch-stale jobs must never requeue (the busy-spin loop).
        if let Some(&min_epoch) = state.buffer_epoch.get(&job.tile_id.buffer_id)
            && job.tile_id.reload_epoch < min_epoch
        {
            tracing::trace!(tile = ?job.tile_id, min_epoch = min_epoch.0, "dropped cancelled render job: epoch stale");
            state.cancel_requeues.remove(&job.tile_id);
            state.cookie_aborted.remove(&job.tile_id);
            return;
        }
        // Only aborts that requeue count: scroll-away cancellations must not burn the budget.
        if state.shutdown
            || !state
                .wanted_by_pane
                .values()
                .any(|wanted| wanted.contains(&job.tile_id))
        {
            tracing::trace!(tile = ?job.tile_id, shutdown = state.shutdown, "dropped cancelled render job: no longer wanted");
            // Nobody wants it: don't leak the abort mark / attempts.
            state.cancel_requeues.remove(&job.tile_id);
            state.cookie_aborted.remove(&job.tile_id);
            return;
        }
        let already_queued = state
            .visible_by_pane
            .get(&job.pane_id)
            .is_some_and(|queue| queue.iter().any(|existing| existing.tile_id == job.tile_id));
        if already_queued {
            tracing::trace!(tile = ?job.tile_id, "cancelled render job already requeued");
            // The queued run must not inherit this abort mark: the worker checks
            // should_abort (including the mark) before registering a fresh cookie.
            state.cookie_aborted.remove(&job.tile_id);
            return;
        }
        const MAX_CANCEL_REQUEUES: u32 = 8;
        let attempts = state.cancel_requeues.entry(job.tile_id).or_insert(0);
        if *attempts >= MAX_CANCEL_REQUEUES {
            tracing::warn!(tile = ?job.tile_id, attempts = *attempts, "dropped cancelled render job after max requeue attempts");
            state.cancel_requeues.remove(&job.tile_id);
            state.cookie_aborted.remove(&job.tile_id);
            return;
        }
        *attempts += 1;
        tracing::debug!(tile = ?job.tile_id, attempt = *attempts, "requeueing cancelled render job");
        // Fresh run, fresh mark (see already_queued above).
        state.cookie_aborted.remove(&job.tile_id);
        // Back of the queue: a cancelled job must not jump ahead of never-started work.
        state
            .visible_by_pane
            .entry(job.pane_id)
            .or_default()
            .push_back(job);
        self.condvar.notify_all();
    }

    pub fn is_render_stale(&self, job: &RenderPageJob) -> bool {
        let state = self.lock_state();
        if state.shutdown {
            return true;
        }
        if let Some(&min_epoch) = state.buffer_epoch.get(&job.tile_id.buffer_id)
            && job.tile_id.reload_epoch < min_epoch
        {
            return true;
        }
        // Abort only when no active pane wants the tile: sibling-pane scrolling or
        // rapid viewport sync must not cancel shared visible renders.
        !state
            .wanted_by_pane
            .values()
            .any(|wanted| wanted.contains(&job.tile_id))
    }

    /// True when a newer verify for this buffer is queued or in flight: the older
    /// snapshot must be dropped or the buffer sticks on older content forever.
    pub fn has_newer_reload(&self, buffer_id: BufferId, my_seq: u64) -> bool {
        let state = self.lock_state();
        let queued_newer = state
            .background_reload
            .iter()
            .any(|j| j.buffer_id == buffer_id && j.seq > my_seq);
        queued_newer
            || state
                .reload_in_flight
                .iter()
                .any(|&(b, _, seq)| b == buffer_id && seq > my_seq)
    }

    pub fn finish_reload(&self, buffer_id: BufferId, seq: u64) {
        let mut state = self.lock_state();
        if let Some(pos) = state
            .reload_in_flight
            .iter()
            .position(|&(b, _, s)| b == buffer_id && s == seq)
        {
            state.reload_in_flight.remove(pos);
        }
    }

    pub fn is_shutdown(&self) -> bool {
        self.lock_state().shutdown
    }

    pub fn shutdown(&self) {
        let mut state = self.lock_state();
        // Abort live renders so worker joins in Drop are prompt.
        let live: Vec<TileId> = state.cookie_ptrs.keys().copied().collect();
        let aborted = live.len();
        for tile_id in live {
            abort_cookie_ptr(&mut state, tile_id);
        }
        tracing::debug!(aborted_cookies = aborted, "shutting down render mailbox");
        state.shutdown = true;
        state.wanted_by_pane.clear();
        state.visible_by_pane.clear();
        state.prefetch_by_pane.clear();
        state.background_measure.clear();
        state.background_search.clear();
        state.background_covers.clear();
        state.background_reload.clear();
        state.background_open.clear();
        self.condvar.notify_all();
    }
}

fn queue_tile_ids_eq(queue: Option<&VecDeque<RenderPageJob>>, jobs: &[RenderPageJob]) -> bool {
    match queue {
        None => jobs.is_empty(),
        Some(queue) => {
            queue.len() == jobs.len()
                && queue
                    .iter()
                    .zip(jobs.iter())
                    .all(|(existing, new)| existing.tile_id == new.tile_id)
        }
    }
}

fn pop_from_pane_queues(
    map: &mut HashMap<PaneId, VecDeque<RenderPageJob>>,
    order: &VecDeque<PaneId>,
    in_flight: &HashSet<TileId>,
    wanted_by_pane: &HashMap<PaneId, HashSet<TileId>>,
    allow: &impl Fn(&RenderPageJob) -> bool,
) -> Option<RenderPageJob> {
    let pop_valid = |queue: &mut VecDeque<RenderPageJob>| -> Option<RenderPageJob> {
        let mut idx = 0;
        while idx < queue.len() {
            let tile_id = queue[idx].tile_id;
            if in_flight.contains(&tile_id)
                || !wanted_by_pane.values().any(|s| s.contains(&tile_id))
            {
                queue.remove(idx);
                continue;
            }
            if allow(&queue[idx]) {
                return queue.remove(idx);
            }
            idx += 1;
        }
        None
    };

    fn pop_valid_from(
        map: &mut HashMap<PaneId, VecDeque<RenderPageJob>>,
        pane_id: PaneId,
        pop_valid: &impl Fn(&mut VecDeque<RenderPageJob>) -> Option<RenderPageJob>,
    ) -> Option<RenderPageJob> {
        let found = {
            let queue = map.get_mut(&pane_id)?;
            pop_valid(queue)
        };
        if map.get(&pane_id).is_some_and(|queue| queue.is_empty()) {
            map.remove(&pane_id);
        }
        found
    }

    for &pane_id in order {
        if let Some(found) = pop_valid_from(map, pane_id, &pop_valid) {
            return Some(found);
        }
    }
    let keys: Vec<PaneId> = map.keys().copied().collect();
    for pane_id in keys {
        if let Some(found) = pop_valid_from(map, pane_id, &pop_valid) {
            return Some(found);
        }
    }
    None
}

/// Abort a worker-owned MuPDF cookie and mark the tile aborted. `fz_cookie.abort`
/// is field 0, written volatile through the raw pointer to avoid `&mut Cookie`
/// across threads; the owner unregisters it under this lock before dropping it.
#[allow(unsafe_code)] // SAFETY argument on the block below
fn abort_cookie_ptr(state: &mut MailboxState, tile_id: TileId) {
    if let Some(&ptr) = state.cookie_ptrs.get(&tile_id)
        && ptr != 0
    {
        tracing::trace!(tile = ?tile_id, "aborting in-flight MuPDF cookie");
        state.cookie_aborted.insert(tile_id);
        // SAFETY: `ptr` is `&mupdf::Cookie` (one field at offset 0: `*mut fz_cookie`);
        // the C struct's offset 0 is `int abort`.
        unsafe {
            let inner = *(ptr as *const *mut i32);
            if !inner.is_null() {
                std::sync::atomic::AtomicI32::from_ptr(inner)
                    .store(1, std::sync::atomic::Ordering::Relaxed);
            }
        }
    }
}

/// Abort every registered cookie whose tile no pane wants anymore.
fn abort_unwanted_cookies(state: &mut MailboxState) {
    let unwanted: Vec<TileId> = state
        .cookie_ptrs
        .keys()
        .copied()
        .filter(|tile_id| !state.wanted_by_pane.values().any(|w| w.contains(tile_id)))
        .collect();
    for tile_id in unwanted {
        abort_cookie_ptr(state, tile_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use slotmap::SlotMap;
    use std::sync::mpsc;
    use std::time::Duration;

    fn test_buffer_id() -> BufferId {
        thread_local! {
            static MAP: std::cell::RefCell<SlotMap<BufferId, ()>> =
                std::cell::RefCell::new(SlotMap::with_key());
        }
        MAP.with(|m| m.borrow_mut().insert(()))
    }

    fn test_pane_id() -> PaneId {
        thread_local! {
            static MAP: std::cell::RefCell<SlotMap<PaneId, ()>> =
                std::cell::RefCell::new(SlotMap::with_key());
        }
        MAP.with(|m| m.borrow_mut().insert(()))
    }

    fn render_job(
        pane_id: PaneId,
        buffer_id: BufferId,
        epoch: u64,
        page: u32,
        format: DocFormat,
    ) -> RenderPageJob {
        RenderPageJob {
            pane_id,
            tile_id: TileId::new(buffer_id, ReloadEpoch(epoch), page, 100),
            path: PathBuf::from(format!("/tmp/doc-{page}.pdf")),
            format,
            mupdf_page_idx: page as usize,
            target_w: 100,
            target_h: 100,
        }
    }

    fn measure_job(buffer_id: BufferId, epoch: u64, logical_page: usize) -> MeasurePageJob {
        MeasurePageJob {
            buffer_id,
            generation: 0,
            reload_epoch: ReloadEpoch(epoch),
            path: PathBuf::from("/tmp/doc.pdf"),
            format: DocFormat::Pdf,
            logical_page,
            mupdf_page_idx: logical_page,
        }
    }

    fn search_job(
        buffer_id: BufferId,
        search_gen: u64,
        active_search_gen: Arc<AtomicU64>,
    ) -> SearchDocumentJob {
        SearchDocumentJob {
            buffer_id,
            generation: 0,
            reload_epoch: ReloadEpoch(1),
            search_gen,
            active_search_gen,
            path: PathBuf::from("/tmp/doc.pdf"),
            format: DocFormat::Pdf,
            query: "leaf".to_owned(),
            case_sensitive: false,
            whole_word: false,
            max_hits: 10,
            total_pages: 5,
            start_page: 0,
            cbz_remap: None,
        }
    }

    fn reload_job(buffer_id: BufferId, expected_epoch: u64) -> VerifyReloadJob {
        VerifyReloadJob {
            buffer_id,
            generation: 0,
            expected_epoch: ReloadEpoch(expected_epoch),
            seq: 0,
            path: PathBuf::from("/tmp/doc.pdf"),
            format: DocFormat::Pdf,
        }
    }

    #[test]
    fn set_pane_requests_replaces_older_jobs_and_orders_visible_before_prefetch() {
        let mb = RenderMailbox::new();
        let pane = test_pane_id();
        let buf = test_buffer_id();

        mb.set_pane_requests(
            pane,
            vec![render_job(pane, buf, 1, 0, DocFormat::Pdf)],
            vec![render_job(pane, buf, 1, 1, DocFormat::Pdf)],
        );
        mb.set_pane_requests(
            pane,
            vec![render_job(pane, buf, 1, 2, DocFormat::Pdf)],
            vec![render_job(pane, buf, 1, 3, DocFormat::Pdf)],
        );

        let Some(WorkerJob::RenderPage { priority, job }) = mb.pop_blocking() else {
            panic!("expected visible render job");
        };
        assert_eq!(priority, RenderPriority::Visible);
        assert_eq!(job.tile_id.page_idx, 2);

        // Re-requesting an in-flight tile must not enqueue a duplicate copy.
        mb.set_pane_requests(
            pane,
            vec![render_job(pane, buf, 1, 2, DocFormat::Pdf)],
            vec![render_job(pane, buf, 1, 3, DocFormat::Pdf)],
        );

        let Some(WorkerJob::RenderPage { priority, job }) = mb.pop_blocking() else {
            panic!("expected prefetch render job");
        };
        assert_eq!(priority, RenderPriority::AdjacentPrefetch);
        assert_eq!(job.tile_id.page_idx, 3);
    }

    #[test]
    fn priority_ordering_dispatches_visible_before_prefetch_and_measure() {
        let mb = RenderMailbox::new();
        let pane = test_pane_id();
        let buf = test_buffer_id();

        mb.enqueue_measure_jobs(vec![measure_job(buf, 1, 9)]);
        mb.set_pane_requests(
            pane,
            vec![render_job(pane, buf, 1, 0, DocFormat::Pdf)],
            vec![render_job(pane, buf, 1, 1, DocFormat::Pdf)],
        );

        let Some(WorkerJob::RenderPage { priority, job }) = mb.pop_blocking() else {
            panic!("expected visible job first");
        };
        assert_eq!(priority, RenderPriority::Visible);
        assert_eq!(job.tile_id.page_idx, 0);

        let Some(WorkerJob::RenderPage { priority, job }) = mb.pop_blocking() else {
            panic!("expected prefetch job second");
        };
        assert_eq!(priority, RenderPriority::AdjacentPrefetch);
        assert_eq!(job.tile_id.page_idx, 1);

        let Some(WorkerJob::MeasurePage(mjob)) = mb.pop_blocking() else {
            panic!("expected measure job last");
        };
        assert_eq!(mjob.logical_page, 9);
    }

    #[test]
    fn clear_pane_drops_queued_jobs_and_marks_in_flight_stale() {
        let mb = RenderMailbox::new();
        let pane_a = test_pane_id();
        let pane_b = test_pane_id();
        let buf = test_buffer_id();

        let job_a0 = render_job(pane_a, buf, 1, 0, DocFormat::Pdf);
        let job_a1 = render_job(pane_a, buf, 1, 1, DocFormat::Pdf);
        let job_b = render_job(pane_b, buf, 1, 5, DocFormat::Pdf);

        mb.set_pane_requests(pane_b, vec![job_b.clone()], vec![]);
        mb.set_pane_requests(pane_a, vec![job_a0.clone(), job_a1], vec![]);

        let Some(WorkerJob::RenderPage { job: popped, .. }) = mb.pop_blocking() else {
            panic!("expected pane_a job");
        };
        assert_eq!(popped.tile_id, job_a0.tile_id);
        assert!(!mb.is_render_stale(&popped));

        mb.clear_pane(pane_a);
        assert!(mb.is_render_stale(&popped));

        let Some(WorkerJob::RenderPage { job: next, .. }) = mb.pop_blocking() else {
            panic!("expected pane_b job after clearing pane_a");
        };
        assert_eq!(next.tile_id, job_b.tile_id);
    }

    #[test]
    fn remove_buffer_purges_all_buffer_jobs_and_tracks_removed_seq() {
        let mb = RenderMailbox::new();
        let pane = test_pane_id();
        let buf_a = test_buffer_id();
        let buf_b = test_buffer_id();
        let active_gen = Arc::new(AtomicU64::new(1));

        mb.set_pane_requests(
            pane,
            vec![
                render_job(pane, buf_a, 1, 0, DocFormat::Pdf),
                render_job(pane, buf_b, 1, 2, DocFormat::Pdf),
            ],
            vec![render_job(pane, buf_a, 1, 1, DocFormat::Pdf)],
        );
        mb.enqueue_measure_jobs(vec![measure_job(buf_a, 1, 0), measure_job(buf_b, 1, 1)]);
        mb.enqueue_search_job(search_job(buf_a, 1, Arc::clone(&active_gen)));
        mb.enqueue_verify_reload(reload_job(buf_a, 1));

        let mut seen_seq = 0;
        assert_eq!(mb.removed_buffers_since(&mut seen_seq), Some(Vec::new()));

        mb.remove_buffer(buf_a);
        assert_eq!(mb.removed_buffers_since(&mut seen_seq), Some(vec![buf_a]));
        assert_eq!(mb.removed_buffers_since(&mut seen_seq), Some(Vec::new()));

        for _ in 0..260 {
            mb.remove_buffer(buf_a);
        }
        assert_eq!(mb.removed_buffers_since(&mut seen_seq), None);

        let Some(WorkerJob::RenderPage { job, .. }) = mb.pop_blocking() else {
            panic!("expected surviving buf_b render job");
        };
        assert_eq!(job.tile_id.buffer_id, buf_b);

        let Some(WorkerJob::MeasurePage(mjob)) = mb.pop_blocking() else {
            panic!("expected surviving buf_b measure job");
        };
        assert_eq!(mjob.buffer_id, buf_b);
    }

    #[test]
    fn enqueue_single_visible_dedupes_and_skips_in_flight() {
        let mb = RenderMailbox::new();
        let pane = test_pane_id();
        let buf = test_buffer_id();
        let job_0 = render_job(pane, buf, 1, 0, DocFormat::Pdf);
        let job_1 = render_job(pane, buf, 1, 1, DocFormat::Pdf);

        mb.enqueue_single_visible(job_0.clone());
        mb.enqueue_single_visible(job_0.clone());
        mb.enqueue_single_visible(job_1.clone());

        let Some(WorkerJob::RenderPage { job: popped, .. }) = mb.pop_blocking() else {
            panic!("expected job_0");
        };
        assert_eq!(popped.tile_id, job_0.tile_id);

        // Already in-flight: must not be re-queued.
        mb.enqueue_single_visible(job_0);

        let Some(WorkerJob::RenderPage { job: next, .. }) = mb.pop_blocking() else {
            panic!("expected job_1 (no duplicate job_0)");
        };
        assert_eq!(next.tile_id, job_1.tile_id);
    }

    #[test]
    fn enqueue_measure_jobs_dedupes_within_batch_and_across_calls() {
        let mb = RenderMailbox::new();
        let buf = test_buffer_id();

        mb.enqueue_measure_jobs(vec![]);
        mb.enqueue_measure_jobs(vec![
            measure_job(buf, 1, 0),
            measure_job(buf, 1, 0),
            measure_job(buf, 1, 1),
        ]);
        mb.enqueue_measure_jobs(vec![measure_job(buf, 1, 1), measure_job(buf, 1, 2)]);

        let mut pages = Vec::new();
        for _ in 0..3 {
            let Some(WorkerJob::MeasurePage(job)) = mb.pop_blocking() else {
                panic!("expected measure job");
            };
            pages.push(job.logical_page);
        }
        assert_eq!(pages, vec![0, 1, 2]);
    }

    #[test]
    fn enqueue_search_job_supersedes_older_search_gen() {
        let mb = RenderMailbox::new();
        let buf = test_buffer_id();
        let active_gen = Arc::new(AtomicU64::new(1));

        mb.enqueue_search_job(search_job(buf, 1, Arc::clone(&active_gen)));
        active_gen.store(2, Ordering::Relaxed);
        mb.enqueue_search_job(search_job(buf, 2, Arc::clone(&active_gen)));

        let Some(WorkerJob::SearchDocument(job)) = mb.pop_blocking() else {
            panic!("expected search job");
        };
        assert_eq!(job.search_gen, 2);

        // A queued job whose gen falls behind active_search_gen before pop is skipped.
        mb.enqueue_search_job(search_job(buf, 2, Arc::clone(&active_gen)));
        active_gen.store(3, Ordering::Relaxed);
        mb.enqueue_measure_jobs(vec![measure_job(buf, 1, 0)]);

        let Some(WorkerJob::MeasurePage(_)) = mb.pop_blocking() else {
            panic!("stale search job should have been discarded before measure");
        };
    }

    #[test]
    fn finish_in_flight_cancelled_requeues_until_max_attempts() {
        let mb = RenderMailbox::new();
        let pane = test_pane_id();
        let buf = test_buffer_id();
        let job = render_job(pane, buf, 1, 0, DocFormat::Pdf);

        mb.set_buffer_epoch(buf, ReloadEpoch(1));
        mb.set_pane_requests(pane, vec![job.clone()], vec![]);

        // Initial pop + 8 requeues all succeed.
        for attempt in 0..8 {
            let Some(WorkerJob::RenderPage { job: popped, .. }) = mb.pop_blocking() else {
                panic!("expected job on attempt {attempt}");
            };
            assert_eq!(popped.tile_id, job.tile_id);
            mb.finish_in_flight_cancelled(popped);
        }

        // 9th pop succeeds, 9th cancel hits the max-attempt cap and drops the job.
        let Some(WorkerJob::RenderPage { job: popped, .. }) = mb.pop_blocking() else {
            panic!("expected job on final attempt");
        };
        mb.finish_in_flight_cancelled(popped);

        mb.enqueue_measure_jobs(vec![measure_job(buf, 1, 7)]);
        let Some(WorkerJob::MeasurePage(mjob)) = mb.pop_blocking() else {
            panic!("cancelled job should have been dropped after max attempts");
        };
        assert_eq!(mjob.logical_page, 7);
    }

    #[test]
    fn finish_in_flight_cancelled_drops_stale_epoch_and_unwanted() {
        let mb = RenderMailbox::new();
        let pane = test_pane_id();
        let buf = test_buffer_id();
        let stale_job = render_job(pane, buf, 1, 0, DocFormat::Pdf);

        mb.set_buffer_epoch(buf, ReloadEpoch(1));
        mb.set_pane_requests(pane, vec![stale_job.clone()], vec![]);
        let Some(WorkerJob::RenderPage { job: popped, .. }) = mb.pop_blocking() else {
            panic!("expected stale_job");
        };

        // Epoch bump invalidates requeue even though the pane still wanted it.
        mb.set_buffer_epoch(buf, ReloadEpoch(2));
        assert!(mb.is_render_stale(&popped));
        mb.finish_in_flight_cancelled(popped);

        let unwanted_job = render_job(pane, buf, 2, 1, DocFormat::Pdf);
        mb.set_pane_requests(pane, vec![unwanted_job.clone()], vec![]);
        let Some(WorkerJob::RenderPage { job: popped, .. }) = mb.pop_blocking() else {
            panic!("expected unwanted_job");
        };
        mb.clear_pane(pane);
        mb.finish_in_flight_cancelled(popped);

        mb.enqueue_measure_jobs(vec![measure_job(buf, 2, 3)]);
        let Some(WorkerJob::MeasurePage(mjob)) = mb.pop_blocking() else {
            panic!("neither stale-epoch nor unwanted job should requeue");
        };
        assert_eq!(mjob.logical_page, 3);
    }

    #[test]
    fn shutdown_unblocks_waiters_and_ignores_new_enqueues() {
        let mb = Arc::new(RenderMailbox::new());
        let mb_worker = Arc::clone(&mb);
        let (started_tx, started_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();

        let handle = std::thread::spawn(move || {
            let _ = started_tx.send(());
            let res = mb_worker.pop_blocking();
            let _ = done_tx.send(res.is_none());
        });

        started_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("worker started");
        mb.shutdown();
        assert!(mb.is_shutdown());

        let returned_none = done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("shutdown should unblock waiting worker");
        assert!(returned_none);
        handle.join().expect("worker thread joined");

        let pane = test_pane_id();
        let buf = test_buffer_id();
        mb.set_pane_requests(
            pane,
            vec![render_job(pane, buf, 1, 0, DocFormat::Pdf)],
            vec![],
        );
        mb.enqueue_single_visible(render_job(pane, buf, 1, 1, DocFormat::Pdf));
        mb.enqueue_measure_jobs(vec![measure_job(buf, 1, 0)]);
        mb.enqueue_search_job(search_job(buf, 1, Arc::new(AtomicU64::new(1))));
        assert!(mb.pop_blocking().is_none());
    }
}
