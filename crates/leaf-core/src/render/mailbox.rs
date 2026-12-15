use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use crate::buffer::{BufferId, DocFormat};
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
    pub pane_seq: u64,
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
    pub reload_epoch: u64,
    pub path: PathBuf,
    pub format: DocFormat,
    pub logical_page: usize,
    pub mupdf_page_idx: usize,
}

#[derive(Debug, Clone)]
pub struct SearchDocumentJob {
    pub buffer_id: BufferId,
    pub generation: u32,
    pub reload_epoch: u64,
    pub search_gen: u64,
    pub active_search_gen: Arc<AtomicU64>,
    pub path: PathBuf,
    pub format: DocFormat,
    pub query: String,
    pub case_sensitive: bool,
    pub max_hits: usize,
    pub total_pages: usize,
    pub cbz_remap: Option<Vec<usize>>,
}

#[derive(Debug, Clone)]
pub struct VerifyReloadJob {
    pub buffer_id: BufferId,
    pub generation: u32,
    pub expected_epoch: u64,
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
    pane_seq: HashMap<PaneId, u64>,
    buffer_epoch: HashMap<BufferId, u64>,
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
    reload_in_flight: Vec<(BufferId, u64, u64)>,
    next_reload_seq: u64,
    removed_seq: u64,
    removed_buffers: VecDeque<(u64, BufferId)>,
}

/// Non-blocking, latest-state coalescing priority mailbox (`Visible` > `AdjacentPrefetch` > `Background`).
/// Worker threads park on `Condvar` when idle (0% idle CPU).
#[derive(Debug)]
pub struct RenderMailbox {
    inner: Mutex<MailboxState>,
    cv: Condvar,
}

impl Default for RenderMailbox {
    fn default() -> Self {
        Self::new()
    }
}

impl RenderMailbox {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(MailboxState::default()),
            cv: Condvar::new(),
        }
    }

    pub fn set_buffer_epoch(&self, buffer_id: BufferId, epoch: u64) {
        let mut st = self.inner.lock().expect("mailbox lock poisoned");
        st.buffer_epoch.insert(buffer_id, epoch);
    }

    pub fn remove_buffer(&self, buffer_id: BufferId) {
        let mut st = self.inner.lock().expect("mailbox lock poisoned");
        // Abort this buffer's in-flight renders, then purge registry
        // state so closed buffers cannot leak entries.
        let doomed: Vec<TileId> = st
            .cookie_ptrs
            .keys()
            .copied()
            .filter(|t| t.buffer_id == buffer_id)
            .collect();
        for tid in doomed {
            abort_cookie_ptr(&mut st, tid);
        }
        st.cookie_ptrs.retain(|t, _| t.buffer_id != buffer_id);
        st.cookie_aborted.retain(|t| t.buffer_id != buffer_id);
        st.cancel_requeues.retain(|t, _| t.buffer_id != buffer_id);
        st.buffer_epoch.remove(&buffer_id);
        st.background_measure
            .retain(|job| job.buffer_id != buffer_id);
        // B-R10: closed buffers must not leave search/reload work queued
        // (workers would scan/verify a document that no longer exists).
        st.background_search
            .retain(|job| job.buffer_id != buffer_id);
        st.background_reload
            .retain(|job| job.buffer_id != buffer_id);
        st.reload_in_flight.retain(|(b, _, _)| *b != buffer_id);
        for set in st.wanted_by_pane.values_mut() {
            set.retain(|t| t.buffer_id != buffer_id);
        }
        for q in st.visible_by_pane.values_mut() {
            q.retain(|j| j.tile_id.buffer_id != buffer_id);
        }
        for q in st.prefetch_by_pane.values_mut() {
            q.retain(|j| j.tile_id.buffer_id != buffer_id);
        }
        st.removed_seq += 1;
        let seq = st.removed_seq;
        st.removed_buffers.push_back((seq, buffer_id));
        if st.removed_buffers.len() > 256 {
            st.removed_buffers.pop_front();
        }
        self.cv.notify_all();
    }

    pub fn removed_buffers_since(&self, seen_seq: &mut u64) -> Vec<BufferId> {
        let st = self.inner.lock().expect("mailbox lock poisoned");
        if st.removed_seq == *seen_seq {
            return Vec::new();
        }
        let ids: Vec<BufferId> = st
            .removed_buffers
            .iter()
            .filter(|(seq, _)| *seq > *seen_seq)
            .map(|(_, bid)| *bid)
            .collect();
        *seen_seq = st.removed_seq;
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
        let mut st = self.inner.lock().expect("mailbox lock poisoned");
        if st.shutdown {
            return;
        }
        let next_seq = st.pane_seq.get(&pane_id).copied().unwrap_or(0) + 1;
        st.pane_seq.insert(pane_id, next_seq);

        let mut wanted = HashSet::with_capacity(visible.len() + prefetch.len());
        for job in &mut visible {
            job.pane_seq = next_seq;
            wanted.insert(job.tile_id);
        }
        for job in &mut prefetch {
            job.pane_seq = next_seq;
            wanted.insert(job.tile_id);
        }
        // U13: only wake workers when the wanted/queued sets actually changed.
        // `pane_seq` bumps on every call, so compare TileIds (and the wanted
        let wanted_changed = match st.wanted_by_pane.get(&pane_id) {
            Some(old) => *old != wanted,
            None => !wanted.is_empty(),
        };
        if wanted.is_empty() {
            st.wanted_by_pane.remove(&pane_id);
        } else {
            st.wanted_by_pane.insert(pane_id, wanted);
        }
        // Abort in-flight renders nobody wants anymore, mid-run.
        abort_unwanted_cookies(&mut st);

        visible.retain(|j| !st.in_flight_tiles.contains(&j.tile_id));
        prefetch.retain(|j| !st.in_flight_tiles.contains(&j.tile_id));

        let visible_changed = !queue_tile_ids_eq(st.visible_by_pane.get(&pane_id), &visible);
        let prefetch_changed = !queue_tile_ids_eq(st.prefetch_by_pane.get(&pane_id), &prefetch);

        if visible.is_empty() {
            st.visible_by_pane.remove(&pane_id);
        } else {
            st.visible_by_pane.insert(pane_id, VecDeque::from(visible));
        }

        if prefetch.is_empty() {
            st.prefetch_by_pane.remove(&pane_id);
        } else {
            st.prefetch_by_pane
                .insert(pane_id, VecDeque::from(prefetch));
        }

        st.pane_order.retain(|&p| p != pane_id);
        st.pane_order.push_front(pane_id);

        if wanted_changed || visible_changed || prefetch_changed {
            self.cv.notify_all();
        }
    }

    pub fn clear_pane(&self, pane_id: PaneId) {
        let mut st = self.inner.lock().expect("mailbox lock poisoned");
        let next_seq = st.pane_seq.get(&pane_id).copied().unwrap_or(0) + 1;
        st.pane_seq.insert(pane_id, next_seq);
        st.wanted_by_pane.remove(&pane_id);
        st.visible_by_pane.remove(&pane_id);
        st.prefetch_by_pane.remove(&pane_id);
        st.pane_order.retain(|&p| p != pane_id);
        abort_unwanted_cookies(&mut st);
    }

    pub fn enqueue_single_visible(&self, mut job: RenderPageJob) {
        let mut st = self.inner.lock().expect("mailbox lock poisoned");
        if st.shutdown {
            return;
        }
        st.wanted_by_pane
            .entry(job.pane_id)
            .or_default()
            .insert(job.tile_id);
        if st.in_flight_tiles.contains(&job.tile_id) {
            return;
        }
        job.pane_seq = st.pane_seq.get(&job.pane_id).copied().unwrap_or(0);
        let q = st.visible_by_pane.entry(job.pane_id).or_default();
        if !q.iter().any(|existing| existing.tile_id == job.tile_id) {
            q.push_back(job);
            self.cv.notify_all();
        }
    }

    pub fn enqueue_measure_jobs(&self, jobs: Vec<MeasurePageJob>) {
        if jobs.is_empty() {
            return;
        }
        let mut st = self.inner.lock().expect("mailbox lock poisoned");
        if st.shutdown {
            return;
        }
        // P-L4: build the queued-key set once (O(N)) instead of scanning the
        // whole queue per job (O(N^2) under the mailbox lock). Accepted jobs
        // are inserted into the set too, deduping within the batch itself.
        let mut queued: HashSet<(BufferId, u32, u64, usize)> = st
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
                st.background_measure.push_back(job);
                added = true;
            }
        }
        if added {
            self.cv.notify_all();
        }
    }

    pub fn enqueue_search_job(&self, job: SearchDocumentJob) {
        let mut st = self.inner.lock().expect("mailbox lock poisoned");
        if st.shutdown {
            return;
        }
        st.background_search.clear();
        st.background_search.push_back(job);
        self.cv.notify_all();
    }

    pub fn enqueue_verify_reload(&self, mut job: VerifyReloadJob) {
        let mut st = self.inner.lock().expect("mailbox lock poisoned");
        if st.shutdown {
            return;
        }
        st.next_reload_seq += 1;
        job.seq = st.next_reload_seq;
        st.background_reload
            .retain(|existing| existing.buffer_id != job.buffer_id);
        st.background_reload.push_back(job);
        self.cv.notify_all();
    }

    pub fn enqueue_open_document(&self, job: OpenDocumentJob) {
        let mut st = self.inner.lock().expect("mailbox lock poisoned");
        if st.shutdown {
            return;
        }
        st.background_open
            .retain(|existing| existing.pane_id != job.pane_id);
        st.background_open.push_back(job);
        self.cv.notify_all();
    }

    /// Prune queued cover jobs whose keys are not in `keep_keys`, returning the dropped keys so
    /// the caller can unmark them in `CoverCache`, then enqueue `new_jobs` (deduplicated).
    pub fn replace_cover_jobs(
        &self,
        keep_keys: &HashSet<String>,
        new_jobs: Vec<RenderCoverJob>,
    ) -> Vec<String> {
        let mut st = self.inner.lock().expect("mailbox lock poisoned");
        if st.shutdown {
            return Vec::new();
        }
        let prev_len = st.background_covers.len();
        let mut dropped = Vec::new();
        let mut retained = VecDeque::with_capacity(prev_len);
        let mut seen = HashSet::with_capacity(prev_len + new_jobs.len());
        while let Some(job) = st.background_covers.pop_front() {
            if keep_keys.contains(&job.item_key) && seen.insert(job.item_key.clone()) {
                retained.push_back(job);
            } else {
                dropped.push(job.item_key);
            }
        }
        st.background_covers = retained;
        let mut added = false;
        for job in new_jobs {
            if seen.insert(job.item_key.clone()) {
                st.background_covers.push_back(job);
                added = true;
            }
        }
        if added {
            self.cv.notify_all();
        }
        dropped
    }

    pub fn pop_blocking(&self) -> Option<WorkerJob> {
        self.pop_blocking_for_worker(0)
    }

    pub fn pop_blocking_for_worker(&self, _worker_idx: usize) -> Option<WorkerJob> {
        // No EPUB taboo worker: pinning EPUB to worker 0 let one long
        // search starve every visible EPUB tile while other workers
        // idled. Any worker may open the document into its own cache.
        let mut guard = self.inner.lock().expect("mailbox lock poisoned");
        loop {
            let st = &mut *guard;
            if st.shutdown {
                return None;
            }

            if let Some(job) = pop_from_pane_queues(
                &mut st.visible_by_pane,
                &st.pane_order,
                &st.in_flight_tiles,
                &st.wanted_by_pane,
            ) {
                st.in_flight_tiles.insert(job.tile_id);
                return Some(WorkerJob::RenderPage {
                    priority: RenderPriority::Visible,
                    job,
                });
            }

            if let Some(pos) = st.background_open.iter().position(|_| true)
                && let Some(job) = st.background_open.remove(pos)
            {
                return Some(WorkerJob::OpenDocument(job));
            }

            if let Some(pos) = st.background_reload.iter().position(|_| true)
                && let Some(job) = st.background_reload.remove(pos)
            {
                st.reload_in_flight
                    .push((job.buffer_id, job.expected_epoch, job.seq));
                return Some(WorkerJob::VerifyReload(job));
            }

            st.background_search
                .retain(|job| job.active_search_gen.load(Ordering::Relaxed) == job.search_gen);
            if let Some(pos) = st.background_search.iter().position(|_| true)
                && let Some(job) = st.background_search.remove(pos)
            {
                return Some(WorkerJob::SearchDocument(job));
            }

            if let Some(job) = pop_from_pane_queues(
                &mut st.prefetch_by_pane,
                &st.pane_order,
                &st.in_flight_tiles,
                &st.wanted_by_pane,
            ) {
                st.in_flight_tiles.insert(job.tile_id);
                return Some(WorkerJob::RenderPage {
                    priority: RenderPriority::AdjacentPrefetch,
                    job,
                });
            }

            if let Some(pos) = st.background_measure.iter().position(|_| true)
                && let Some(job) = st.background_measure.remove(pos)
            {
                return Some(WorkerJob::MeasurePage(job));
            }

            if let Some(pos) = st.background_covers.iter().position(|_| true)
                && let Some(job) = st.background_covers.remove(pos)
            {
                return Some(WorkerJob::RenderCover(job));
            }

            guard = self.cv.wait(guard).expect("mailbox condvar wait failed");
        }
    }

    pub fn register_cookie(&self, tile_id: TileId, ptr: usize) {
        let mut st = self.inner.lock().expect("mailbox lock poisoned");
        st.cookie_ptrs.insert(tile_id, ptr);
        st.cookie_aborted.remove(&tile_id);
    }

    pub fn cookie_was_aborted(&self, tile_id: TileId) -> bool {
        let st = self.inner.lock().expect("mailbox lock poisoned");
        st.cookie_aborted.contains(&tile_id)
    }

    pub fn unregister_cookie(&self, tile_id: TileId) {
        let mut st = self.inner.lock().expect("mailbox lock poisoned");
        st.cookie_ptrs.remove(&tile_id);
    }

    pub fn finish_in_flight(&self, tile_id: &TileId) {
        let mut st = self.inner.lock().expect("mailbox lock poisoned");
        st.in_flight_tiles.remove(tile_id);
        st.cancel_requeues.remove(tile_id);
        // Belt-and-braces registry cleanup (panic path never reaches
        // the worker's unregister hook).
        st.cookie_ptrs.remove(tile_id);
        st.cookie_aborted.remove(tile_id);
    }

    pub fn finish_in_flight_cancelled(&self, job: RenderPageJob) {
        let mut st = self.inner.lock().expect("mailbox lock poisoned");
        st.in_flight_tiles.remove(&job.tile_id);
        st.cookie_ptrs.remove(&job.tile_id);
        // Epoch-stale jobs must never requeue (the busy-spin loop).
        if let Some(&min_epoch) = st.buffer_epoch.get(&job.tile_id.buffer_id)
            && job.tile_id.reload_epoch < min_epoch
        {
            st.cancel_requeues.remove(&job.tile_id);
            st.cookie_aborted.remove(&job.tile_id);
            return;
        }
        // Count only aborts that actually requeue — scroll-away
        // cancellations nobody wants must not burn the budget.
        if st.shutdown
            || !st
                .wanted_by_pane
                .values()
                .any(|wanted| wanted.contains(&job.tile_id))
        {
            // Nobody wants it: don't leak the abort mark / attempts.
            st.cancel_requeues.remove(&job.tile_id);
            st.cookie_aborted.remove(&job.tile_id);
            return;
        }
        let already_queued = st
            .visible_by_pane
            .get(&job.pane_id)
            .is_some_and(|q| q.iter().any(|existing| existing.tile_id == job.tile_id));
        if already_queued {
            return;
        }
        let attempts = st.cancel_requeues.entry(job.tile_id).or_insert(0);
        if *attempts >= 3 {
            st.cancel_requeues.remove(&job.tile_id);
            st.cookie_aborted.remove(&job.tile_id);
            return;
        }
        *attempts += 1;
        // Back of the visible queue: a cancelled job must not be
        // promoted ahead of never-started visible work.
        st.visible_by_pane
            .entry(job.pane_id)
            .or_default()
            .push_back(job);
        self.cv.notify_all();
    }

    pub fn is_render_stale(&self, job: &RenderPageJob) -> bool {
        let st = self.inner.lock().expect("mailbox lock poisoned");
        if st.shutdown {
            return true;
        }
        if let Some(&min_epoch) = st.buffer_epoch.get(&job.tile_id.buffer_id)
            && job.tile_id.reload_epoch < min_epoch
        {
            return true;
        }
        // Only abort an in-flight TileId when NO active pane wants it anymore.
        // This prevents rapid open/viewport-sync updates or scrolling in a sibling
        // split pane from cancelling shared visible tiles.
        !st.wanted_by_pane
            .values()
            .any(|wanted| wanted.contains(&job.tile_id))
    }

    /// True when a *newer* verify for this buffer is queued or in
    /// flight behind the one being applied: the older snapshot must be
    /// dropped or the newer one (same expected epoch) is then rejected
    /// as stale and the buffer sticks on the older content forever.
    pub fn has_newer_reload(&self, buffer_id: BufferId, my_seq: u64) -> bool {
        let st = self.inner.lock().expect("mailbox lock poisoned");
        let queued_newer = st
            .background_reload
            .iter()
            .any(|j| j.buffer_id == buffer_id && j.seq > my_seq);
        queued_newer
            || st
                .reload_in_flight
                .iter()
                .any(|&(b, _, seq)| b == buffer_id && seq > my_seq)
    }

    pub fn finish_reload(&self, buffer_id: BufferId, seq: u64) {
        let mut st = self.inner.lock().expect("mailbox lock poisoned");
        if let Some(pos) = st
            .reload_in_flight
            .iter()
            .position(|&(b, _, s)| b == buffer_id && s == seq)
        {
            st.reload_in_flight.remove(pos);
        }
    }

    pub fn shutdown(&self) {
        let mut st = self.inner.lock().expect("mailbox lock poisoned");
        // Abort live renders so worker joins in Drop are prompt.
        let live: Vec<TileId> = st.cookie_ptrs.keys().copied().collect();
        for tid in live {
            abort_cookie_ptr(&mut st, tid);
        }
        st.shutdown = true;
        st.wanted_by_pane.clear();
        st.visible_by_pane.clear();
        st.prefetch_by_pane.clear();
        st.background_measure.clear();
        st.background_search.clear();
        st.background_covers.clear();
        st.background_reload.clear();
        st.background_open.clear();
        self.cv.notify_all();
    }
}

fn queue_tile_ids_eq(queue: Option<&VecDeque<RenderPageJob>>, jobs: &[RenderPageJob]) -> bool {
    match queue {
        None => jobs.is_empty(),
        Some(q) => {
            q.len() == jobs.len()
                && q.iter()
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
) -> Option<RenderPageJob> {
    let pop_valid = |q: &mut VecDeque<RenderPageJob>| -> Option<RenderPageJob> {
        let mut found = None;
        while let Some(job) = q.pop_front() {
            if in_flight.contains(&job.tile_id)
                || !wanted_by_pane.values().any(|s| s.contains(&job.tile_id))
            {
                continue;
            }
            found = Some(job);
            break;
        }
        found
    };

    for &pane_id in order {
        if let Some(q) = map.get_mut(&pane_id) {
            let found = pop_valid(q);
            if q.is_empty() {
                map.remove(&pane_id);
            }
            if found.is_some() {
                return found;
            }
        }
    }
    let keys: Vec<PaneId> = map.keys().copied().collect();
    for k in keys {
        if let Some(q) = map.get_mut(&k) {
            let found = pop_valid(q);
            if q.is_empty() {
                map.remove(&k);
            }
            if found.is_some() {
                return found;
            }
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
fn abort_cookie_ptr(st: &mut MailboxState, tile_id: TileId) {
    if let Some(&ptr) = st.cookie_ptrs.get(&tile_id)
        && ptr != 0
    {
        st.cookie_aborted.insert(tile_id);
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
fn abort_unwanted_cookies(st: &mut MailboxState) {
    let unwanted: Vec<TileId> = st
        .cookie_ptrs
        .keys()
        .copied()
        .filter(|tid| !st.wanted_by_pane.values().any(|w| w.contains(tid)))
        .collect();
    for tid in unwanted {
        abort_cookie_ptr(st, tid);
    }
}
