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
    /// Monotonic enqueue sequence assigned by the mailbox: in-flight
    /// entries are distinguishable even for same buffer+epoch races.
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
    /// Live MuPDF cookie pointers (as usize) for in-flight renders,
    /// registered by the owning worker so unwanted renders can be
    /// aborted mid-run from any thread.
    cookie_ptrs: HashMap<TileId, usize>,
    /// Tiles whose cookie was aborted mid-run: MuPDF abort breaks the
    /// run loop WITHOUT setting `incomplete`, so partial results must
    /// be detected via this mark (cleared on register/finish).
    cookie_aborted: HashSet<TileId>,
    cancel_requeues: HashMap<TileId, u32>,
    /// Verify-reload jobs popped by workers but not yet applied by the
    /// engine, in pop order: (buffer_id, expected_epoch).
    reload_in_flight: Vec<(BufferId, ReloadEpoch, u64)>,
    next_reload_seq: u64,
    removed_seq: u64,
    removed_buffers: VecDeque<(u64, BufferId)>,
}

/// Non-blocking, latest-state coalescing priority mailbox (`Visible` > `AdjacentPrefetch` > `Background`).
/// Worker threads park on `Condvar` when idle (0% idle CPU).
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
        // Abort this buffer's in-flight renders, then purge registry
        // state so closed buffers cannot leak entries.
        let doomed: Vec<TileId> = state
            .cookie_ptrs
            .keys()
            .copied()
            .filter(|t| t.buffer_id == buffer_id)
            .collect();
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
        // closed buffers must not leave search/reload work queued
        // (workers would scan/verify a document that no longer exists).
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
        self.condvar.notify_all();
    }

    pub fn removed_buffers_since(&self, seen_seq: &mut u64) -> Vec<BufferId> {
        let state = self.lock_state();
        if state.removed_seq == *seen_seq {
            return Vec::new();
        }
        let ids: Vec<BufferId> = state
            .removed_buffers
            .iter()
            .filter(|(seq, _)| *seq > *seen_seq)
            .map(|(_, buffer_id)| *buffer_id)
            .collect();
        *seen_seq = state.removed_seq;
        ids
    }

    /// Atomically replace all queued-but-unstarted `Visible` and `AdjacentPrefetch`
    /// jobs for `pane_id` with the latest viewport slice, recording `wanted_by_pane`
    /// so shared/in-flight tiles still needed by this or any sibling pane are never aborted.
    pub fn set_pane_requests(
        &self,
        pane_id: PaneId,
        mut visible: Vec<RenderPageJob>,
        mut prefetch: Vec<RenderPageJob>,
    ) {
        let mut state = self.lock_state();
        if state.shutdown {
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
            return;
        }
        // P-L4: build the queued-key set once (O(N)) instead of scanning the
        // whole queue per job (O(N^2) under the mailbox lock). Accepted jobs
        // are inserted into the set too, deduping within the batch itself.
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
        let mut added = false;
        for job in jobs {
            let key = (
                job.buffer_id,
                job.generation,
                job.reload_epoch,
                job.logical_page,
            );
            if queued.insert(key) {
                state.background_measure.push_back(job);
                added = true;
            }
        }
        if added {
            self.condvar.notify_all();
        }
    }

    pub fn enqueue_search_job(&self, job: SearchDocumentJob) {
        let mut state = self.lock_state();
        if state.shutdown {
            return;
        }
        state.background_search.clear();
        state.background_search.push_back(job);
        self.condvar.notify_all();
    }

    pub fn enqueue_verify_reload(&self, mut job: VerifyReloadJob) {
        let mut state = self.lock_state();
        if state.shutdown {
            return;
        }
        state.next_reload_seq += 1;
        job.seq = state.next_reload_seq;
        state
            .background_reload
            .retain(|existing| existing.buffer_id != job.buffer_id);
        state.background_reload.push_back(job);
        self.condvar.notify_all();
    }

    pub fn enqueue_open_document(&self, job: OpenDocumentJob) {
        let mut state = self.lock_state();
        if state.shutdown {
            return;
        }
        state
            .background_open
            .retain(|existing| existing.pane_id != job.pane_id);
        state.background_open.push_back(job);
        self.condvar.notify_all();
    }

    /// Prune queued cover jobs whose keys are not in `keep_keys`, returning the dropped keys so
    /// the caller can unmark them in `CoverCache`, then enqueue `new_jobs` (deduplicated).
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

    /// Pop the highest-priority pending job eligible for `worker_idx`
    /// (`worker_count` total workers), parking on `Condvar` when none is
    /// eligible.
    ///
    /// When `worker_count > 1`, Worker 0 owns interactive EPUB work
    /// (`OpenDocument`, `RenderPage`, `VerifyReload`) so a preopened,
    /// laid-out EPUB handle is always reused without a second layout on
    /// another worker, while Workers 1..N absorb long background work
    /// (`SearchDocument`, `RenderCover`) so searches never starve visible
    /// EPUB renders.
    pub fn pop_blocking_for(&self, worker_idx: usize, worker_count: usize) -> Option<WorkerJob> {
        let epub_owner = worker_idx == 0;
        let allow_background_heavy = worker_count <= 1 || worker_idx != 0;
        let allow_render = |job: &RenderPageJob| epub_owner || job.format != DocFormat::Epub;

        let mut guard = self.lock_state();
        loop {
            let state = &mut *guard;
            if state.shutdown {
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
                return Some(WorkerJob::VerifyReload(job));
            }

            if allow_background_heavy {
                state
                    .background_search
                    .retain(|job| job.active_search_gen.load(Ordering::Relaxed) == job.search_gen);
                if let Some(job) = state.background_search.pop_front() {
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
                return Some(WorkerJob::RenderPage {
                    priority: RenderPriority::AdjacentPrefetch,
                    job,
                });
            }

            if let Some(job) = state.background_measure.pop_front() {
                return Some(WorkerJob::MeasurePage(job));
            }

            if allow_background_heavy && let Some(job) = state.background_covers.pop_front() {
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
        state.cookie_aborted.remove(&tile_id);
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
        // Belt-and-braces registry cleanup (panic path never reaches
        // the worker's unregister hook).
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
            state.cancel_requeues.remove(&job.tile_id);
            state.cookie_aborted.remove(&job.tile_id);
            return;
        }
        // Count only aborts that actually requeue — scroll-away
        // cancellations nobody wants must not burn the budget.
        if state.shutdown
            || !state
                .wanted_by_pane
                .values()
                .any(|wanted| wanted.contains(&job.tile_id))
        {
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
            // The queued run must not inherit this run's abort mark:
            // the worker pre-checks should_abort (incl. the mark)
            // before registering a fresh cookie.
            state.cookie_aborted.remove(&job.tile_id);
            return;
        }
        let attempts = state.cancel_requeues.entry(job.tile_id).or_insert(0);
        if *attempts >= 3 {
            state.cancel_requeues.remove(&job.tile_id);
            state.cookie_aborted.remove(&job.tile_id);
            return;
        }
        *attempts += 1;
        // Fresh run, fresh mark (see already_queued above).
        state.cookie_aborted.remove(&job.tile_id);
        // Back of the visible queue: a cancelled job must not be
        // promoted ahead of never-started visible work.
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
        // Only abort an in-flight TileId when NO active pane wants it anymore.
        // This prevents rapid open/viewport-sync updates or scrolling in a sibling
        // split pane from cancelling shared visible tiles.
        !state
            .wanted_by_pane
            .values()
            .any(|wanted| wanted.contains(&job.tile_id))
    }

    /// True when a *newer* verify for this buffer is queued or in
    /// flight behind the one being applied: the older snapshot must be
    /// dropped or the newer one (same expected epoch) is then rejected
    /// as stale and the buffer sticks on the older content forever.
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
        for tile_id in live {
            abort_cookie_ptr(&mut state, tile_id);
        }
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

/// Abort a MuPDF cookie owned by a worker thread and mark the tile
/// aborted. `fz_cookie.abort` is the first field (offset 0, verified
/// against mupdf-sys device.h), so a volatile write through the raw
/// pointer avoids materializing `&mut Cookie` across threads; the
/// owning worker unregisters the pointer (under this same lock)
/// before the cookie is dropped, so the pointer stays valid.
#[allow(unsafe_code)] // SAFETY argument on the block below
fn abort_cookie_ptr(state: &mut MailboxState, tile_id: TileId) {
    if let Some(&ptr) = state.cookie_ptrs.get(&tile_id)
        && ptr != 0
    {
        state.cookie_aborted.insert(tile_id);
        // SAFETY: `ptr` is `&mupdf::Cookie` (single-field wrapper:
        // offset 0 holds the `*mut fz_cookie`); dereference once to
        // the C struct, whose offset 0 is `int abort`.
        unsafe {
            let inner = *(ptr as *const *mut i32);
            if !inner.is_null() {
                std::ptr::write_volatile(inner, 1);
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
