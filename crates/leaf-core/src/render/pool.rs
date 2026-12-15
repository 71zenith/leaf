use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, RwLock};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use futures::channel::mpsc::Sender;
use mupdf::{DisplayList, Document};

use crate::buffer::{
    BufferId, DocFormat, DocumentMetadataSnapshot, PageSizePt, measure_page_size,
    open_doc_with_epub_cfg, open_mupdf_document, rasterize_mupdf_page,
};
use crate::config::EpubConfig;
use crate::dict::ImportedDictSummary;
use crate::library::{CalibreBookRecord, load_or_generate_cover};
use crate::pane::{PaneId, SplitSlot};
use crate::render::{
    OpenDocumentJob, RenderMailbox, RenderPageJob, SearchDocumentJob, TileId, VerifyReloadJob,
    WorkerJob,
};
use crate::search::{SearchHit, normalize_search_query_with_case, search_page_with_case};
use crate::text::{PageTextData, extract_page_text_from_doc};

const WORKER_TEXT_CACHE_CAP: usize = 512;

/// Display-list cache key: one buffer revision + MuPDF page index.
type DlKey = (crate::buffer::BufferVersion, usize);

/// One worker-owned document plus the display lists built from it.
/// Lists nest inside the doc entry so evicting the doc (handle cap,
/// buffer removal) atomically drops its lists — a list can never
/// outlive the document it was recorded against.
struct WorkerDoc {
    document: Document,
    /// Display lists by MuPDF page index (`None` = build failed or
    /// aborted; the slot is retried on the next render).
    lists: HashMap<usize, Option<DisplayList>>,
}

struct WorkerTextCache {
    inner: crate::render::LruCache<(crate::buffer::BufferVersion, usize), Arc<PageTextData>>,
}

impl WorkerTextCache {
    fn with_capacity(cap: usize) -> Self {
        Self {
            inner: crate::render::LruCache::new(cap),
        }
    }
}

impl Default for WorkerTextCache {
    fn default() -> Self {
        Self::with_capacity(WORKER_TEXT_CACHE_CAP)
    }
}

impl WorkerTextCache {
    fn get(&mut self, key: (crate::buffer::BufferVersion, usize)) -> Option<&Arc<PageTextData>> {
        self.inner.get(&key)
    }

    fn insert(&mut self, key: (crate::buffer::BufferVersion, usize), val: Arc<PageTextData>) {
        self.inner.insert(key, val);
    }

    fn prune_removed(&mut self, removed: &[BufferId]) {
        if !removed.is_empty() {
            self.inner
                .retain(|(version, _), _| !removed.contains(&version.buffer_id));
        }
    }

    fn prune_old_epochs(&mut self, buffer_id: BufferId, current_epoch: u64) {
        self.inner.retain(|(version, _), _| {
            !(version.buffer_id == buffer_id && version.epoch.0 < current_epoch)
        });
    }
}

#[derive(Debug, Clone)]
pub enum WorkerEvent {
    TileRendered {
        pane_id: PaneId,
        tile_id: TileId,
        width: u32,
        height: u32,
        rgba: Arc<[u8]>,
    },
    PageMeasured {
        buffer_id: BufferId,
        generation: u32,
        reload_epoch: u64,
        page_idx: usize,
        size: PageSizePt,
    },
    RenderFailed {
        pane_id: PaneId,
        tile_id: TileId,
        error: String,
    },
    SearchProgress {
        buffer_id: BufferId,
        search_gen: u64,
        reload_epoch: u64,
        scanned_pages: u32,
        total_pages: u32,
        new_hits: Vec<SearchHit>,
        done: bool,
    },
    FileChangedOnDisk(PathBuf),
    /// SIGINT/SIGTERM observed by the UI's signal watcher thread:
    /// flush state and exit through the normal path.
    SignalQuit,
    /// Off-thread region rasterization for clipboard image copy
    /// finished (hint activation spawns the work; the engine
    /// re-validates `version` against the pane's current buffer).
    ImageCopied {
        pane_id: PaneId,
        version: crate::buffer::BufferVersion,
        result: Result<(std::sync::Arc<[u8]>, u32, u32), String>,
    },
    ReloadVerified {
        buffer_id: BufferId,
        generation: u32,
        expected_epoch: u64,
        seq: u64,
        snapshot: DocumentMetadataSnapshot,
    },
    DocumentOpened {
        slot: SplitSlot,
        pane_id: PaneId,
        path: PathBuf,
        request_seq: u64,
        result: std::result::Result<DocumentMetadataSnapshot, String>,
    },
    PipeFinished {
        seq: u64,
        name: String,
        title: String,
        output_mode: String,
        source_page: u32,
        stdout_text: Option<String>,
        error_msg: Option<String>,
        temp_crop: Option<PathBuf>,
    },
    LibraryLoaded {
        pane_id: PaneId,
        seq: u64,
        calibre_books: Vec<CalibreBookRecord>,
        error: Option<String>,
    },
    CoverReady {
        generation: u64,
        item_key: String,
        width: u32,
        height: u32,
        rgba: Arc<[u8]>,
    },
    CoverFailed {
        generation: u64,
        item_key: String,
    },
    DictImportFinished {
        results: Vec<std::result::Result<ImportedDictSummary, String>>,
    },
}

// The bounded worker→UI completion channel's capacity comes from
// `[render] completion_capacity` at boot (see `send_event`).

/// Send one worker event, waiting briefly for capacity (~5s of
/// retries) but never parking forever: shutdown joins depend on
/// workers making progress, and a disconnected receiver fails fast.
/// A dropped event self-heals (tiles re-request on the next schedule
/// pass, searches restart) — a hung quit does not.
pub fn send_event(tx: &Sender<WorkerEvent>, event: WorkerEvent) {
    let mut tx = tx.clone();
    let mut event = event;
    for _ in 0..1000 {
        match tx.try_send(event) {
            Ok(()) => return,
            Err(e) if e.is_disconnected() => return,
            Err(e) => {
                event = e.into_inner();
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
    }
    tracing::warn!("worker event channel full for ~5s; dropping event");
}

/// Single-attempt send for main-thread producers (pipe error paths):
/// the UI thread must never block waiting for its own channel.
pub fn try_send_event(tx: &Sender<WorkerEvent>, event: WorkerEvent) {
    let mut tx = tx.clone();
    if tx.try_send(event).is_err() {
        tracing::warn!("worker event channel full/disconnected; dropping event (main-thread send)");
    }
}

/// Per-worker resource limits from `[render]` config.
#[derive(Debug, Clone, Copy)]
pub struct WorkerLimits {
    pub doc_cache: usize,
    pub preopened_grace: std::time::Duration,
    pub text_cache: usize,
    pub search_throttle_pages: u32,
    pub display_list_cache: usize,
}

pub struct WorkerPool {
    mailbox: Arc<RenderMailbox>,
    epub_config: Arc<RwLock<EpubConfig>>,
    handles: Vec<JoinHandle<()>>,
}

impl WorkerPool {
    pub fn spawn(
        worker_count: usize,
        epub_config: EpubConfig,
        events_tx: Sender<WorkerEvent>,
        limits: WorkerLimits,
    ) -> Self {
        let count = worker_count.clamp(1, 4);
        let mailbox = Arc::new(RenderMailbox::new());
        let epub_cfg = Arc::new(RwLock::new(epub_config));
        let mut handles = Vec::with_capacity(count);

        for idx in 0..count {
            let mb = Arc::clone(&mailbox);
            let cfg = Arc::clone(&epub_cfg);
            let tx = events_tx.clone();
            let handle = thread::Builder::new()
                .name(format!("mupdf-worker-{idx}"))
                // MuPDF outline loading recurses in C over hostile
                // nesting depth; default 2MiB stacks overflow far
                // earlier than leaf's own depth cap can engage.
                .stack_size(32 * 1024 * 1024)
                .spawn(move || worker_loop(idx, mb, cfg, tx, limits))
                .expect("failed to spawn mupdf worker thread");
            handles.push(handle);
        }

        Self {
            mailbox,
            epub_config: epub_cfg,
            handles,
        }
    }

    pub fn mailbox(&self) -> &Arc<RenderMailbox> {
        &self.mailbox
    }

    pub fn update_epub_config(&self, cfg: EpubConfig) {
        let mut guard = self.epub_config.write().expect("epub config lock poisoned");
        *guard = cfg;
    }

    pub fn shutdown(mut self) {
        self.mailbox.shutdown();
        for handle in self.handles.drain(..) {
            let _ = handle.join();
        }
    }
}

impl Drop for WorkerPool {
    fn drop(&mut self) {
        self.mailbox.shutdown();
        for handle in self.handles.drain(..) {
            let _ = handle.join();
        }
    }
}

fn worker_loop(
    worker_idx: usize,
    mailbox: Arc<RenderMailbox>,
    epub_config: Arc<RwLock<EpubConfig>>,
    tx: Sender<WorkerEvent>,
    limits: WorkerLimits,
) {
    // Thread-local cache of `!Send` `mupdf::Document` handles and extracted text pages.
    let mut doc_cache: HashMap<crate::buffer::BufferVersion, WorkerDoc> = HashMap::new();
    let mut dl_order: VecDeque<DlKey> = VecDeque::new();
    let mut preopened_docs: HashMap<PathBuf, (EpubConfig, Document, Instant, u64, u128)> =
        HashMap::new();
    let mut text_cache = WorkerTextCache::with_capacity(limits.text_cache);
    let mut seen_removed_seq = 0u64;

    while let Some(job) = mailbox.pop_blocking_for_worker() {
        let removed = mailbox.removed_buffers_since(&mut seen_removed_seq);
        if !removed.is_empty() {
            // Lists nest inside doc entries: retaining docs drops lists too.
            doc_cache.retain(|v, _| !removed.contains(&v.buffer_id));
            dl_order.retain(|(v, _)| !removed.contains(&v.buffer_id));
            text_cache.prune_removed(&removed);
        }
        enum PanicCtx {
            Render(TileId, PaneId),
            Verify {
                buffer_id: BufferId,
                seq: u64,
            },
            Search {
                buffer_id: BufferId,
                search_gen: u64,
                reload_epoch: u64,
                total_pages: u32,
            },
            Open {
                slot: SplitSlot,
                pane_id: PaneId,
                path: PathBuf,
                request_seq: u64,
            },
            Cover(String, u64),
            Measure {
                buffer_id: BufferId,
                generation: u32,
                reload_epoch: u64,
                page_idx: usize,
            },
        }
        let panic_ctx = match &job {
            WorkerJob::RenderPage { job, .. } => PanicCtx::Render(job.tile_id, job.pane_id),
            WorkerJob::VerifyReload(job) => PanicCtx::Verify {
                buffer_id: job.buffer_id,
                seq: job.seq,
            },
            WorkerJob::SearchDocument(job) => PanicCtx::Search {
                buffer_id: job.buffer_id,
                search_gen: job.search_gen,
                reload_epoch: job.reload_epoch,
                total_pages: job.total_pages as u32,
            },
            WorkerJob::OpenDocument(job) => PanicCtx::Open {
                slot: job.slot,
                pane_id: job.pane_id,
                path: job.path.clone(),
                request_seq: job.request_seq,
            },
            WorkerJob::RenderCover(job) => PanicCtx::Cover(job.item_key.clone(), job.generation),
            WorkerJob::MeasurePage(job) => PanicCtx::Measure {
                buffer_id: job.buffer_id,
                generation: job.generation,
                reload_epoch: job.reload_epoch,
                page_idx: job.logical_page,
            },
        };
        // A panic inside MuPDF glue must not kill the thread: a dead
        // worker wedges its in-flight tile forever (and, with EPUB
        // affinity gone, would still silently shrink the pool).
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            match job {
                WorkerJob::RenderPage { priority: _, job } => {
                    let tile_id = job.tile_id;
                    if mailbox.is_render_stale(&job) {
                        mailbox.finish_in_flight_cancelled(job);
                        return;
                    }

                    let res = handle_render_job(
                        &mailbox,
                        &epub_config,
                        &mut doc_cache,
                        &mut dl_order,
                        limits,
                        &mut preopened_docs,
                        &job,
                    );

                    match res {
                        Ok(Some((w, h, rgba))) => {
                            mailbox.finish_in_flight(&tile_id);
                            send_event(
                                &tx,
                                WorkerEvent::TileRendered {
                                    pane_id: job.pane_id,
                                    tile_id,
                                    width: w,
                                    height: h,
                                    rgba,
                                },
                            );
                        }
                        Ok(None) => {
                            // Cancelled cleanly via Cookie: re-queue if still wanted.
                            mailbox.finish_in_flight_cancelled(job);
                        }
                        Err(err) => {
                            mailbox.finish_in_flight(&tile_id);
                            send_event(
                                &tx,
                                WorkerEvent::RenderFailed {
                                    pane_id: job.pane_id,
                                    tile_id,
                                    error: err,
                                },
                            );
                        }
                    }
                }
                WorkerJob::MeasurePage(mjob) => {
                    let key = crate::buffer::BufferVersion::new(
                        mjob.buffer_id,
                        crate::buffer::ReloadEpoch(mjob.reload_epoch),
                    );
                    let measured = (|| {
                        let entry = get_or_open_worker_doc(
                            limits,
                            &mut doc_cache,
                            &mut preopened_docs,
                            key,
                            &mjob.path,
                            mjob.format,
                            &epub_config,
                        )
                        .ok()?;
                        measure_page_size(
                            &entry.document,
                            mjob.format,
                            None, // mjob carries exact mupdf_page_idx
                            mjob.mupdf_page_idx,
                        )
                        .ok()
                    })();
                    // Always report back: on failure the unmeasured
                    // default clears the engine's requested key so
                    // the page can be measured again on a later pass.
                    send_event(
                        &tx,
                        WorkerEvent::PageMeasured {
                            buffer_id: mjob.buffer_id,
                            generation: mjob.generation,
                            reload_epoch: mjob.reload_epoch,
                            page_idx: mjob.logical_page,
                            size: measured.unwrap_or_default(),
                        },
                    );
                }
                WorkerJob::SearchDocument(sjob) => {
                    handle_search_job(
                        &mailbox,
                        limits,
                        &epub_config,
                        &mut doc_cache,
                        &mut preopened_docs,
                        &mut text_cache,
                        &sjob,
                        &tx,
                    );
                }
                WorkerJob::OpenDocument(ojob) => {
                    handle_open_document(&epub_config, &mut preopened_docs, &ojob, &tx);
                }
                WorkerJob::VerifyReload(rjob) => {
                    handle_verify_reload(&mailbox, &epub_config, &mut preopened_docs, &rjob, &tx);
                }
                WorkerJob::RenderCover(cjob) => {
                    let cfg = epub_config
                        .read()
                        .expect("epub config lock poisoned")
                        .clone();
                    let doc_fallback = cjob.doc_fallback.as_ref().map(|(f, p)| (*f, p.as_path()));
                    match load_or_generate_cover(
                        &cjob.item_key,
                        cjob.calibre_cover.as_deref(),
                        doc_fallback,
                        &cjob.covers_dir,
                        &cfg,
                    ) {
                        Ok(Some(cov)) => {
                            send_event(
                                &tx,
                                WorkerEvent::CoverReady {
                                    generation: cjob.generation,
                                    item_key: cjob.item_key,
                                    width: cov.width,
                                    height: cov.height,
                                    rgba: cov.rgba,
                                },
                            );
                        }
                        _ => {
                            send_event(
                                &tx,
                                WorkerEvent::CoverFailed {
                                    generation: cjob.generation,
                                    item_key: cjob.item_key,
                                },
                            );
                        }
                    }
                }
            }
        }));
        if outcome.is_err() {
            tracing::error!(worker = worker_idx, "worker panicked; dropping job");
            // Every job kind gets its completion cleanup/event so no
            // subsystem wedges (stale cookie registry, ghost reload,
            // stuck search/open/cover) on a MuPDF panic.
            match panic_ctx {
                PanicCtx::Render(tile_id, pane_id) => {
                    mailbox.unregister_cookie(tile_id);
                    mailbox.finish_in_flight(&tile_id);
                    send_event(
                        &tx,
                        WorkerEvent::RenderFailed {
                            pane_id,
                            tile_id,
                            error: "worker panicked during render".to_owned(),
                        },
                    );
                }
                PanicCtx::Verify { buffer_id, seq, .. } => {
                    mailbox.finish_reload(buffer_id, seq);
                }
                PanicCtx::Search {
                    buffer_id,
                    search_gen,
                    reload_epoch,
                    total_pages,
                } => {
                    send_event(
                        &tx,
                        WorkerEvent::SearchProgress {
                            buffer_id,
                            search_gen,
                            reload_epoch,
                            scanned_pages: 0,
                            total_pages,
                            new_hits: Vec::new(),
                            done: true,
                        },
                    );
                }
                PanicCtx::Open {
                    slot,
                    pane_id,
                    path,
                    request_seq,
                } => {
                    send_event(
                        &tx,
                        WorkerEvent::DocumentOpened {
                            slot,
                            pane_id,
                            path,
                            request_seq,
                            result: Err("worker panicked during open".to_owned()),
                        },
                    );
                }
                PanicCtx::Cover(item_key, generation) => {
                    send_event(
                        &tx,
                        WorkerEvent::CoverFailed {
                            generation,
                            item_key,
                        },
                    );
                }
                PanicCtx::Measure {
                    buffer_id,
                    generation,
                    reload_epoch,
                    page_idx,
                } => {
                    // Unmeasured default: engine clears the requested
                    // key so a later render pass can retry.
                    send_event(
                        &tx,
                        WorkerEvent::PageMeasured {
                            buffer_id,
                            generation,
                            reload_epoch,
                            page_idx,
                            size: crate::buffer::PageSizePt::default(),
                        },
                    );
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_search_job(
    mailbox: &RenderMailbox,
    limits: WorkerLimits,
    epub_config: &Arc<RwLock<EpubConfig>>,
    doc_cache: &mut HashMap<crate::buffer::BufferVersion, WorkerDoc>,
    preopened_docs: &mut HashMap<PathBuf, (EpubConfig, Document, Instant, u64, u128)>,
    text_cache: &mut WorkerTextCache,
    job: &SearchDocumentJob,
    tx: &Sender<WorkerEvent>,
) {
    text_cache.prune_old_epochs(job.buffer_id, job.reload_epoch);
    let clamped = crate::search::clamp_search_query(&job.query);
    let norm_query = normalize_search_query_with_case(&clamped, job.case_sensitive);
    let max_hits = job.max_hits.clamp(50, 20_000);
    if norm_query.is_empty() || job.total_pages == 0 {
        send_event(
            tx,
            WorkerEvent::SearchProgress {
                buffer_id: job.buffer_id,
                search_gen: job.search_gen,
                reload_epoch: job.reload_epoch,
                scanned_pages: 0,
                total_pages: job.total_pages as u32,
                new_hits: Vec::new(),
                done: true,
            },
        );
        return;
    }

    let version = crate::buffer::BufferVersion::new(
        job.buffer_id,
        crate::buffer::ReloadEpoch(job.reload_epoch),
    );
    let key = version;
    let Ok(entry) = get_or_open_worker_doc(
        limits,
        doc_cache,
        preopened_docs,
        key,
        &job.path,
        job.format,
        epub_config,
    ) else {
        send_event(
            tx,
            WorkerEvent::SearchProgress {
                buffer_id: job.buffer_id,
                search_gen: job.search_gen,
                reload_epoch: job.reload_epoch,
                scanned_pages: 0,
                total_pages: job.total_pages as u32,
                new_hits: Vec::new(),
                done: true,
            },
        );
        return;
    };

    let mut batch_hits: Vec<SearchHit> = Vec::new();
    let mut total_hits_sent: usize = 0;
    let mut prev_page_text: Option<(u32, Arc<PageTextData>)> = None;
    for page_idx in 0..job.total_pages {
        if job.active_search_gen.load(Ordering::Relaxed) != job.search_gen {
            return;
        }
        if mailbox.is_shutdown() {
            return;
        }
        // Cap reached on textless/failed pages too: stop scanning
        // instead of walking to the last page doing no useful work.
        if total_hits_sent + batch_hits.len() >= max_hits {
            send_event(
                tx,
                WorkerEvent::SearchProgress {
                    buffer_id: job.buffer_id,
                    search_gen: job.search_gen,
                    reload_epoch: job.reload_epoch,
                    scanned_pages: page_idx as u32,
                    total_pages: job.total_pages as u32,
                    new_hits: batch_hits,
                    done: true,
                },
            );
            return;
        }
        let mu_idx = job
            .cbz_remap
            .as_ref()
            .and_then(|r| r.get(page_idx).copied())
            .unwrap_or(page_idx);
        let mut capped = false;
        let tkey = (version, mu_idx);
        let page_text_opt: Option<Arc<PageTextData>> = if let Some(cached) = text_cache.get(tkey) {
            Some(Arc::clone(cached))
        } else if let Ok(pt) = extract_page_text_from_doc(&entry.document, mu_idx) {
            let arc = Arc::new(pt);
            text_cache.insert(tkey, Arc::clone(&arc));
            Some(arc)
        } else {
            None
        };
        if let Some(page_text) = page_text_opt {
            // Phrases split across the page boundary (fixed-layout
            // EPUBs) anchor on the previous page.
            if let Some((prev_idx, prev_arc)) = &prev_page_text {
                let mut cross = crate::search::search_cross_page_hits(
                    *prev_idx,
                    prev_arc,
                    &page_text,
                    &norm_query,
                    job.case_sensitive,
                );
                let remaining = max_hits.saturating_sub(total_hits_sent + batch_hits.len());
                if cross.len() >= remaining {
                    cross.truncate(remaining);
                    capped = cross.is_empty() && remaining == 0;
                }
                batch_hits.extend(cross);
            }
            let mut page_hits =
                search_page_with_case(page_idx as u32, &page_text, &norm_query, job.case_sensitive);
            let remaining = max_hits.saturating_sub(total_hits_sent + batch_hits.len());
            if page_hits.len() >= remaining {
                page_hits.truncate(remaining);
                capped = true;
            }
            batch_hits.extend(page_hits);
            // Known-empty pages (image plates) don't break the
            // cross-page chain: they contribute no text, so the
            // previous text page stays the join partner. Only an
            // extraction error (else branch) breaks it.
            if !page_text.chars.is_empty() {
                prev_page_text = Some((page_idx as u32, Arc::clone(&page_text)));
            }
        } else {
            prev_page_text = None;
        }

        let scanned = (page_idx + 1) as u32;
        if capped {
            send_event(
                tx,
                WorkerEvent::SearchProgress {
                    buffer_id: job.buffer_id,
                    search_gen: job.search_gen,
                    reload_epoch: job.reload_epoch,
                    scanned_pages: scanned,
                    total_pages: job.total_pages as u32,
                    new_hits: batch_hits,
                    done: true,
                },
            );
            return;
        }
        // Throttle progress events: every 32 pages (the final `done` event
        // flushes the remainder). Previously every 4 pages — or any page
        // with a hit — flooded the main thread with per-batch handling.
        if page_idx + 1 >= limits.search_throttle_pages as usize
            && (page_idx + 1) % limits.search_throttle_pages as usize == 0
        {
            total_hits_sent += batch_hits.len();
            send_event(
                tx,
                WorkerEvent::SearchProgress {
                    buffer_id: job.buffer_id,
                    search_gen: job.search_gen,
                    reload_epoch: job.reload_epoch,
                    scanned_pages: scanned,
                    total_pages: job.total_pages as u32,
                    new_hits: std::mem::take(&mut batch_hits),
                    done: false,
                },
            );
        }
    }

    if job.active_search_gen.load(Ordering::Relaxed) == job.search_gen {
        send_event(
            tx,
            WorkerEvent::SearchProgress {
                buffer_id: job.buffer_id,
                search_gen: job.search_gen,
                reload_epoch: job.reload_epoch,
                scanned_pages: job.total_pages as u32,
                total_pages: job.total_pages as u32,
                new_hits: batch_hits,
                done: true,
            },
        );
    }
}

/// (len, mtime_nanos) identity stamp for pre-opened doc adoption: a
/// close + external edit + reopen of the same path must never adopt
/// the previous handle within the freshness window.
fn file_stamp(path: &Path) -> (u64, u128) {
    match std::fs::metadata(path) {
        Ok(m) => {
            let nanos = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            (m.len(), nanos)
        }
        Err(_) => (0, 0),
    }
}

fn handle_open_document(
    epub_config: &Arc<RwLock<EpubConfig>>,
    preopened_docs: &mut HashMap<PathBuf, (EpubConfig, Document, Instant, u64, u128)>,
    job: &OpenDocumentJob,
    tx: &Sender<WorkerEvent>,
) {
    let cfg = epub_config
        .read()
        .expect("epub config lock poisoned")
        .clone();
    let result = match open_mupdf_document(&job.path, &cfg) {
        Ok((doc, snapshot)) => {
            if preopened_docs.len() >= 4
                && let Some(evict_key) = preopened_docs.keys().next().cloned()
            {
                preopened_docs.remove(&evict_key);
            }
            let stamp = file_stamp(&job.path);
            preopened_docs.insert(
                job.path.clone(),
                (cfg, doc, Instant::now(), stamp.0, stamp.1),
            );
            Ok(snapshot)
        }
        Err(err) => Err(err.to_string()),
    };
    send_event(
        tx,
        WorkerEvent::DocumentOpened {
            slot: job.slot,
            pane_id: job.pane_id,
            path: job.path.clone(),
            request_seq: job.request_seq,
            result,
        },
    );
}

fn handle_verify_reload(
    mailbox: &RenderMailbox,
    epub_config: &Arc<RwLock<EpubConfig>>,
    preopened_docs: &mut HashMap<PathBuf, (EpubConfig, Document, Instant, u64, u128)>,
    job: &VerifyReloadJob,
    tx: &Sender<WorkerEvent>,
) {
    let cfg = epub_config
        .read()
        .expect("epub config lock poisoned")
        .clone();
    // Partial/corrupt writes fail cleanly here without disturbing the active document.
    if let Ok((doc, snapshot)) = open_mupdf_document(&job.path, &cfg) {
        if preopened_docs.len() >= 4
            && !preopened_docs.contains_key(&job.path)
            && let Some(evict_key) = preopened_docs.keys().next().cloned()
        {
            preopened_docs.remove(&evict_key);
        }
        let stamp = file_stamp(&job.path);
        preopened_docs.insert(
            job.path.clone(),
            (cfg, doc, Instant::now(), stamp.0, stamp.1),
        );
        send_event(
            tx,
            WorkerEvent::ReloadVerified {
                buffer_id: job.buffer_id,
                generation: job.generation,
                expected_epoch: job.expected_epoch,
                seq: job.seq,
                snapshot,
            },
        );
    } else {
        // No event will ever arrive for this job: unregister it from
        // the mailbox's in-flight reload list so later verifies are
        // not mistaken for "newer" than a ghost entry. Logged: a
        // transient partial write would otherwise leave the buffer
        // silently stale until the next filesystem event.
        tracing::warn!(
            buffer_id = ?job.buffer_id,
            path = %job.path.display(),
            "reload verify failed to open document; keeping stale buffer"
        );
        mailbox.finish_reload(job.buffer_id, job.seq);
    }
}

type RenderedTileBytes = (u32, u32, Arc<[u8]>);

#[allow(clippy::too_many_arguments)]
fn handle_render_job(
    mailbox: &RenderMailbox,
    epub_config: &Arc<RwLock<EpubConfig>>,
    doc_cache: &mut HashMap<crate::buffer::BufferVersion, WorkerDoc>,
    dl_order: &mut VecDeque<DlKey>,
    limits: WorkerLimits,
    preopened_docs: &mut HashMap<PathBuf, (EpubConfig, Document, Instant, u64, u128)>,
    job: &RenderPageJob,
) -> std::result::Result<Option<RenderedTileBytes>, String> {
    let key = crate::buffer::BufferVersion::new(
        job.tile_id.buffer_id,
        crate::buffer::ReloadEpoch(job.tile_id.reload_epoch),
    );
    // Drop display lists from older epochs of this buffer.
    for (v, entry) in doc_cache.iter_mut() {
        if v.buffer_id == key.buffer_id && v.epoch < key.epoch {
            entry.lists.clear();
        }
    }
    dl_order.retain(|(v, _)| !(v.buffer_id == key.buffer_id && v.epoch < key.epoch));
    // LRU touch/evict runs before borrowing the doc entry below.
    let dl_key = (key, job.mupdf_page_idx);
    if let Some(pos) = dl_order.iter().position(|k| *k == dl_key) {
        let k = dl_order.remove(pos).expect("position found");
        dl_order.push_back(k);
    } else {
        dl_order.push_back(dl_key);
        while dl_order.len() > limits.display_list_cache.max(1) {
            if let Some(old) = dl_order.pop_front() {
                if let Some(doc_entry) = doc_cache.get_mut(&old.0) {
                    doc_entry.lists.remove(&old.1);
                }
            } else {
                break;
            }
        }
    }
    let entry = get_or_open_worker_doc(
        limits,
        doc_cache,
        preopened_docs,
        key,
        &job.path,
        job.format,
        epub_config,
    )?;
    // Disjoint field borrows: replay/record against the document
    // while its lists slot is mutated for this page.
    let WorkerDoc { document, lists } = entry;
    let slot = lists.entry(job.mupdf_page_idx).or_insert(None);
    let abort_check = || {
        // MuPDF abort breaks runs without setting `incomplete`, so the
        // mailbox's aborted-mark is part of the stale predicate.
        mailbox.is_render_stale(job) || mailbox.cookie_was_aborted(job.tile_id)
    };
    let tile_id = job.tile_id;
    let cookie_hook = |ptr: usize| {
        if ptr == 0 {
            mailbox.unregister_cookie(tile_id);
        } else {
            mailbox.register_cookie(tile_id, ptr);
        }
    };
    match rasterize_mupdf_page(
        document,
        job.mupdf_page_idx,
        job.target_w,
        job.target_h,
        &abort_check,
        slot,
        &cookie_hook,
    ) {
        Ok(Some(bytes)) => Ok(Some((job.target_w, job.target_h, Arc::from(bytes)))),
        Ok(None) => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

fn get_or_open_worker_doc<'a>(
    limits: WorkerLimits,
    doc_cache: &'a mut HashMap<crate::buffer::BufferVersion, WorkerDoc>,
    preopened_docs: &mut HashMap<PathBuf, (EpubConfig, Document, Instant, u64, u128)>,
    key: crate::buffer::BufferVersion,
    path: &Path,
    format: DocFormat,
    epub_config: &Arc<RwLock<EpubConfig>>,
) -> std::result::Result<&'a mut WorkerDoc, String> {
    // Drop any older reload_epoch handle for this same buffer so worker RAM stays bounded.
    doc_cache.retain(|v, _| !(v.buffer_id == key.buffer_id && v.epoch < key.epoch));
    // Bound worker handle count (every opened file otherwise keeps a
    // Document alive in every worker for the process lifetime).
    while doc_cache.len() >= limits.doc_cache && !doc_cache.contains_key(&key) {
        let Some(old) = doc_cache.keys().copied().find(|k| *k != key) else {
            break;
        };
        doc_cache.remove(&old);
    }

    if let std::collections::hash_map::Entry::Vacant(entry) = doc_cache.entry(key) {
        let cfg = epub_config
            .read()
            .expect("epub config lock poisoned")
            .clone();
        // Freshness bound: a pre-opened handle is only adopted for the
        // work it was opened for (first render / post-reload render),
        // never resurrected after a close + external edit + reopen.
        if let Some((saved_cfg, doc, opened_at, len0, mtime0)) = preopened_docs.remove(path)
            && opened_at.elapsed() <= limits.preopened_grace
            && file_stamp(path) == (len0, mtime0)
            && (format != DocFormat::Epub || saved_cfg == cfg)
        {
            entry.insert(WorkerDoc {
                document: doc,
                lists: HashMap::new(),
            });
            return Ok(doc_cache.get_mut(&key).expect("just inserted"));
        }
        let opened = open_doc_with_epub_cfg(path, format, &cfg).map_err(|e| e.to_string())?;
        entry.insert(WorkerDoc {
            document: opened,
            lists: HashMap::new(),
        });
    }

    Ok(doc_cache.get_mut(&key).expect("just inserted"))
}
