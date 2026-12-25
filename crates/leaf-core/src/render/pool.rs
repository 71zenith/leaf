use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, RwLock};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use futures::channel::mpsc::Sender;
use mupdf::{DisplayList, Document};

use crate::buffer::cbz::remap_page_index;
use crate::buffer::{
    BufferId, BufferVersion, DocFormat, PasswordStore, RasterHooks, RasterRequest, ReloadEpoch,
    extract_page_links_from_doc, measure_page_size, open_doc_with_epub_config,
    open_mupdf_document_with_format, prewarm_font_source, rasterize_mupdf_page_for_format,
};
use crate::config::EpubConfig;
use crate::library::load_or_generate_cover;
use crate::pane::{PaneId, SplitSlot};
use crate::render::{
    LruCache, OpenDocumentJob, RenderMailbox, RenderPageJob, SearchDocumentJob, TileId,
    VerifyReloadJob, WorkerJob,
};
use crate::search::{SearchHit, normalize_search_query_with_case};
use crate::text::{PageTextData, extract_page_text_from_doc};

/// Display-list cache key: one buffer revision + MuPDF page index.
type DisplayListKey = (BufferVersion, usize);

type WorkerDocCache = HashMap<BufferVersion, WorkerDoc>;

/// `(len, mtime_nanos)` identity stamp for pre-opened adoption: a close +
/// external edit + reopen must never adopt the old handle.
#[derive(Clone, Copy, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified_nanos: u128,
}

struct PreopenedDoc {
    config: EpubConfig,
    document: Document,
    opened_at: Instant,
    stamp: FileStamp,
}

type PreopenedDocs = HashMap<PathBuf, PreopenedDoc>;

/// One worker-owned document plus its display lists. Lists nest inside the
/// entry so evicting the document atomically drops them.
struct WorkerDoc {
    document: Document,
    /// Display lists by MuPDF page index; `None` (failed/aborted) is retried next render.
    lists: HashMap<usize, Option<DisplayList>>,
    /// Pages rendered at least once: recording is deferred to a page's 2nd render
    /// (e.g. zoom) so single-pass scrolling avoids 2x tree traversal on first paint.
    seen_pages: std::collections::HashSet<usize>,
}

struct WorkerCachedPage {
    text: Arc<PageTextData>,
    hay_ci: Option<Arc<crate::search::PageHaystack>>,
    hay_cs: Option<Arc<crate::search::PageHaystack>>,
}

struct WorkerTextCache {
    inner: LruCache<(BufferVersion, usize), WorkerCachedPage>,
}

impl WorkerTextCache {
    fn with_capacity(capacity: usize) -> Self {
        Self {
            inner: LruCache::new(capacity),
        }
    }

    fn get_or_build_haystack(
        &mut self,
        key: (BufferVersion, usize),
        case_sensitive: bool,
    ) -> Option<(Arc<PageTextData>, Arc<crate::search::PageHaystack>)> {
        let existing = self.inner.peek(&key)?;
        let text = Arc::clone(&existing.text);
        let cached_hay = if case_sensitive {
            existing.hay_cs.as_ref().map(Arc::clone)
        } else {
            existing.hay_ci.as_ref().map(Arc::clone)
        };
        self.inner.touch(&key);
        if let Some(hay) = cached_hay {
            return Some((text, hay));
        }
        let built = Arc::new(crate::search::PageHaystack::build(&text, case_sensitive));
        let updated = WorkerCachedPage {
            text: Arc::clone(&text),
            hay_ci: if case_sensitive {
                self.inner
                    .peek(&key)
                    .and_then(|e| e.hay_ci.as_ref().map(Arc::clone))
            } else {
                Some(Arc::clone(&built))
            },
            hay_cs: if case_sensitive {
                Some(Arc::clone(&built))
            } else {
                self.inner
                    .peek(&key)
                    .and_then(|e| e.hay_cs.as_ref().map(Arc::clone))
            },
        };
        self.inner.insert(key, updated);
        Some((text, built))
    }

    fn insert_with_haystack(
        &mut self,
        key: (BufferVersion, usize),
        page_text: Arc<PageTextData>,
        case_sensitive: bool,
    ) -> Arc<crate::search::PageHaystack> {
        let hay = Arc::new(crate::search::PageHaystack::build(
            &page_text,
            case_sensitive,
        ));
        let entry = WorkerCachedPage {
            text: page_text,
            hay_ci: (!case_sensitive).then(|| Arc::clone(&hay)),
            hay_cs: case_sensitive.then(|| Arc::clone(&hay)),
        };
        self.inner.insert(key, entry);
        hay
    }

    fn prune_removed(&mut self, removed: &[BufferId]) {
        if !removed.is_empty() {
            self.inner
                .retain(|(version, _), _| !removed.contains(&version.buffer_id));
        }
    }

    fn prune_old_epochs(&mut self, buffer_id: BufferId, current_epoch: ReloadEpoch) {
        self.inner.retain(|(version, _), _| {
            !(version.buffer_id == buffer_id && version.epoch < current_epoch)
        });
    }
}

pub(crate) use super::events::spawn_named;
pub use super::events::{WorkerEvent, send_event, try_send_event};

fn epub_config_snapshot(epub_config: &Arc<RwLock<EpubConfig>>) -> EpubConfig {
    epub_config
        .read()
        .expect("epub config lock poisoned")
        .clone()
}

/// Per-thread dependencies shared by every job handler.
#[derive(Clone, Copy)]
struct WorkerEnv<'a> {
    mailbox: &'a RenderMailbox,
    limits: WorkerLimits,
    epub_config: &'a Arc<RwLock<EpubConfig>>,
    passwords: &'a PasswordStore,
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

/// Failure reason for an async `OpenDocument` job; distinct so the engine can
/// prompt for a password instead of toasting a generic open error.
#[derive(Debug, Clone)]
pub enum OpenFailure {
    PasswordRequired,
    Other(String),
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
        passwords: PasswordStore,
    ) -> Self {
        let count = worker_count.clamp(1, 4);
        tracing::info!(workers = count, "spawning MuPDF worker pool");
        let mailbox = Arc::new(RenderMailbox::new());
        let epub_cfg = Arc::new(RwLock::new(epub_config));
        let mut handles = Vec::with_capacity(count);

        for idx in 0..count {
            let mailbox = Arc::clone(&mailbox);
            let epub_config = Arc::clone(&epub_cfg);
            let passwords = passwords.clone();
            let tx = events_tx.clone();
            let handle = thread::Builder::new()
                .name(format!("mupdf-worker-{idx}"))
                // MuPDF outline loading recurses in C over hostile nesting depth; a
                // 2MiB default stack overflows before leaf's own depth cap can engage.
                .stack_size(64 * 1024 * 1024)
                .spawn(move || worker_loop(idx, count, mailbox, epub_config, passwords, tx, limits))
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

    pub fn update_epub_config(&self, epub_config: EpubConfig) {
        let mut guard = self.epub_config.write().expect("epub config lock poisoned");
        *guard = epub_config;
    }

    pub fn shutdown(mut self) {
        tracing::info!(
            workers = self.handles.len(),
            "shutting down MuPDF worker pool"
        );
        self.mailbox.shutdown();
        for handle in self.handles.drain(..) {
            if handle.join().is_err() {
                tracing::warn!("MuPDF worker thread panicked during shutdown");
            }
        }
    }
}

impl Drop for WorkerPool {
    fn drop(&mut self) {
        self.mailbox.shutdown();
        for handle in self.handles.drain(..) {
            if handle.join().is_err() {
                tracing::warn!("MuPDF worker thread panicked during drop");
            }
        }
    }
}

fn worker_loop(
    worker_idx: usize,
    worker_count: usize,
    mailbox: Arc<RenderMailbox>,
    epub_config: Arc<RwLock<EpubConfig>>,
    passwords: PasswordStore,
    tx: Sender<WorkerEvent>,
    limits: WorkerLimits,
) {
    // Pre-warm Worker 0's fontconfig source so the first EPUB open skips cold-start init.
    if worker_idx == 0 {
        prewarm_font_source();
    }
    // Thread-local cache of `!Send` `mupdf::Document` handles and extracted text pages.
    let mut doc_cache: WorkerDocCache = HashMap::new();
    let mut display_list_order: LruCache<DisplayListKey, ()> =
        LruCache::new(limits.display_list_cache.max(1));
    let mut preopened_docs: PreopenedDocs = HashMap::new();
    let mut text_cache = WorkerTextCache::with_capacity(limits.text_cache);
    let mut extracted_epub_pages: std::collections::HashSet<(BufferVersion, u32)> =
        std::collections::HashSet::new();
    let mut extracted_image_pages: std::collections::HashSet<(BufferVersion, u32)> =
        std::collections::HashSet::new();
    let mut seen_removed_seq = 0u64;

    let env = WorkerEnv {
        mailbox: &mailbox,
        limits,
        epub_config: &epub_config,
        passwords: &passwords,
    };

    while let Some(job) = mailbox.pop_blocking_for(worker_idx, worker_count) {
        let removed = mailbox.removed_buffers_since(&mut seen_removed_seq);
        if !removed.is_empty() {
            // Lists nest inside document entries: retaining docs drops lists too.
            doc_cache.retain(|version, _| !removed.contains(&version.buffer_id));
            display_list_order.retain(|(version, _), _| !removed.contains(&version.buffer_id));
            text_cache.prune_removed(&removed);
            extracted_epub_pages.retain(|(version, _)| !removed.contains(&version.buffer_id));
            extracted_image_pages.retain(|(version, _)| !removed.contains(&version.buffer_id));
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
                reload_epoch: ReloadEpoch,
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
                reload_epoch: ReloadEpoch,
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
        // A panic in MuPDF glue must not kill the thread: a dead worker wedges its
        // in-flight tile forever and silently shrinks the pool.
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            match job {
                WorkerJob::RenderPage { priority, job } => {
                    let tile_id = job.tile_id;
                    let _span = tracing::debug_span!(
                        "worker.render_page",
                        buffer = ?tile_id.buffer_id,
                        page = tile_id.page_idx,
                        zoom_bucket = tile_id.zoom_bucket,
                    )
                    .entered();
                    if mailbox.is_render_stale(&job) {
                        tracing::trace!(tile = ?tile_id, "skipping stale RenderPage job before execution");
                        mailbox.finish_in_flight_cancelled(job);
                        return;
                    }

                    let res = handle_render_job(
                        env,
                        &mut doc_cache,
                        &mut display_list_order,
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
                            // Pixels are already on the way to the UI; warm text + links for
                            // visible EPUB pages and image rects for visible/prefetched PDF/EPUB
                            // pages so Dark/Sepia `preserve_images` works on first display
                            // without pressing `f`.
                            if matches!(job.format, DocFormat::Epub | DocFormat::Pdf) {
                                let version =
                                    BufferVersion::new(tile_id.buffer_id, tile_id.reload_epoch);
                                if extracted_epub_pages.len() >= 256 {
                                    extracted_epub_pages.clear();
                                }
                                if extracted_image_pages.len() >= 256 {
                                    extracted_image_pages.clear();
                                }
                                let is_visible = priority == crate::render::RenderPriority::Visible;
                                let should_extract_epub_meta =
                                    is_visible && job.format == DocFormat::Epub;
                                // Track image extraction and visible EPUB text/link extraction
                                // separately so prefetched EPUB pages still extract text/links
                                // once they become visible.
                                let need_images =
                                    extracted_image_pages.insert((version, tile_id.page_idx));
                                let need_epub_meta = should_extract_epub_meta
                                    && extracted_epub_pages.insert((version, tile_id.page_idx));
                                if (need_images || need_epub_meta)
                                    && let Some(entry) = doc_cache.get(&version)
                                {
                                    let (text, links) = if need_epub_meta {
                                        let text = match extract_page_text_from_doc(
                                            &entry.document,
                                            job.mupdf_page_idx,
                                        ) {
                                            Ok(t) => Some(t),
                                            Err(err) => {
                                                tracing::debug!(page = tile_id.page_idx, %err, "worker EPUB text extraction failed");
                                                None
                                            }
                                        };
                                        let links = match extract_page_links_from_doc(
                                            &entry.document,
                                            tile_id.page_idx,
                                            job.mupdf_page_idx,
                                        ) {
                                            Ok(l) => Some(l),
                                            Err(err) => {
                                                tracing::debug!(page = tile_id.page_idx, %err, "worker EPUB link extraction failed");
                                                None
                                            }
                                        };
                                        (text, links)
                                    } else {
                                        (None, None)
                                    };
                                    let images = if need_images {
                                        match crate::text::extract_page_images_from_doc(
                                            &entry.document,
                                            job.mupdf_page_idx,
                                            crate::config::constants::MIN_HINT_IMAGE_PT,
                                        ) {
                                            Ok(imgs) => Some(imgs),
                                            Err(err) => {
                                                tracing::debug!(page = tile_id.page_idx, %err, "worker image rect extraction failed");
                                                None
                                            }
                                        }
                                    } else {
                                        None
                                    };
                                    if text.is_some() || links.is_some() || images.is_some() {
                                        send_event(
                                            &tx,
                                            WorkerEvent::PageMetadataReady {
                                                version,
                                                page_idx: tile_id.page_idx,
                                                text,
                                                links,
                                                images,
                                            },
                                        );
                                    }
                                }
                            }
                        }
                        Ok(None) => {
                            // Cancelled cleanly via Cookie: re-queue if still wanted.
                            mailbox.finish_in_flight_cancelled(job);
                        }
                        Err(err) => {
                            tracing::warn!(
                                worker = worker_idx,
                                tile = ?tile_id,
                                pane_id = ?job.pane_id,
                                error = %err,
                                "page render failed"
                            );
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
                WorkerJob::MeasurePage(measure_job) => {
                    let _span = tracing::debug_span!(
                        "worker.measure_page",
                        buffer = ?measure_job.buffer_id,
                        page = measure_job.logical_page,
                        path = %measure_job.path.display(),
                    )
                    .entered();
                    let key = BufferVersion::new(measure_job.buffer_id, measure_job.reload_epoch);
                    let measured = (|| {
                        let entry = match get_or_open_worker_doc(
                            limits,
                            &mut doc_cache,
                            &mut display_list_order,
                            &mut preopened_docs,
                            &passwords,
                            WorkerDocTarget {
                                key,
                                path: &measure_job.path,
                                format: measure_job.format,
                            },
                            &epub_config,
                        ) {
                            Ok(entry) => entry,
                            Err(err) => {
                                tracing::warn!(
                                    worker = worker_idx,
                                    path = %measure_job.path.display(),
                                    page = measure_job.logical_page,
                                    error = %err,
                                    "MeasurePage failed to open document"
                                );
                                return None;
                            }
                        };
                        match measure_page_size(
                            &entry.document,
                            measure_job.format,
                            None, // measure_job carries exact mupdf_page_idx
                            measure_job.mupdf_page_idx,
                        ) {
                            Ok(size) => Some(size),
                            Err(err) => {
                                tracing::warn!(
                                    worker = worker_idx,
                                    path = %measure_job.path.display(),
                                    page = measure_job.logical_page,
                                    %err,
                                    "MeasurePage failed"
                                );
                                None
                            }
                        }
                    })();
                    // Always report back: on failure the unmeasured default clears the engine's
                    // requested key so the page can be measured again later.
                    send_event(
                        &tx,
                        WorkerEvent::PageMeasured {
                            buffer_id: measure_job.buffer_id,
                            generation: measure_job.generation,
                            reload_epoch: measure_job.reload_epoch,
                            page_idx: measure_job.logical_page,
                            size: measured.unwrap_or_default(),
                        },
                    );
                }
                WorkerJob::SearchDocument(search_job) => {
                    handle_search_job(
                        env,
                        &mut doc_cache,
                        &mut display_list_order,
                        &mut preopened_docs,
                        &mut text_cache,
                        &search_job,
                        &tx,
                    );
                }
                WorkerJob::OpenDocument(open_job) => {
                    handle_open_document(
                        &epub_config,
                        &mut preopened_docs,
                        &passwords,
                        &open_job,
                        &tx,
                    );
                }
                WorkerJob::VerifyReload(reload_job) => {
                    handle_verify_reload(
                        &mailbox,
                        &epub_config,
                        &mut preopened_docs,
                        &passwords,
                        &reload_job,
                        &tx,
                    );
                }
                WorkerJob::RenderCover(cover_job) => {
                    let _span = tracing::debug_span!(
                        "worker.render_cover",
                        item_key = %cover_job.item_key,
                        generation = cover_job.generation,
                    )
                    .entered();
                    let epub_config = epub_config_snapshot(&epub_config);
                    let doc_fallback = cover_job
                        .doc_fallback
                        .as_ref()
                        .map(|(f, p)| (*f, p.as_path()));
                    match load_or_generate_cover(
                        &cover_job.item_key,
                        cover_job.calibre_cover.as_deref(),
                        doc_fallback,
                        &cover_job.covers_dir,
                        &epub_config,
                        &passwords,
                    ) {
                        Ok(Some(cover)) => {
                            send_event(
                                &tx,
                                WorkerEvent::CoverReady {
                                    generation: cover_job.generation,
                                    item_key: cover_job.item_key,
                                    width: cover.width,
                                    height: cover.height,
                                    rgba: cover.rgba,
                                },
                            );
                        }
                        Ok(None) => {
                            tracing::debug!(item_key = %cover_job.item_key, "no cover available for library item");
                            send_event(
                                &tx,
                                WorkerEvent::CoverFailed {
                                    generation: cover_job.generation,
                                    item_key: cover_job.item_key,
                                },
                            );
                        }
                        Err(err) => {
                            tracing::warn!(item_key = %cover_job.item_key, %err, "failed to load or generate cover");
                            send_event(
                                &tx,
                                WorkerEvent::CoverFailed {
                                    generation: cover_job.generation,
                                    item_key: cover_job.item_key,
                                },
                            );
                        }
                    }
                }
            }
        }));
        if outcome.is_err() {
            tracing::error!(worker = worker_idx, "worker panicked; dropping job");
            // Every job kind gets its cleanup/event so a MuPDF panic cannot wedge a
            // subsystem (cookie registry, reload, search, open, cover).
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
                            result: Err(OpenFailure::Other(
                                "worker panicked during open".to_owned(),
                            )),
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
                    // Unmeasured default: the engine clears the requested key so a later pass retries.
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

fn handle_search_job(
    env: WorkerEnv<'_>,
    doc_cache: &mut WorkerDocCache,
    display_list_order: &mut LruCache<DisplayListKey, ()>,
    preopened_docs: &mut PreopenedDocs,
    text_cache: &mut WorkerTextCache,
    job: &SearchDocumentJob,
    tx: &Sender<WorkerEvent>,
) {
    let _span = tracing::debug_span!(
        "worker.search",
        buffer = ?job.buffer_id,
        search_gen = job.search_gen,
        path = %job.path.display(),
    )
    .entered();
    let WorkerEnv {
        mailbox,
        limits,
        epub_config,
        passwords,
    } = env;
    text_cache.prune_old_epochs(job.buffer_id, job.reload_epoch);
    let clamped = crate::search::clamp_search_query(&job.query);
    let norm_query = normalize_search_query_with_case(&clamped, job.case_sensitive);
    let max_hits = job.max_hits.clamp(50, 20_000);
    let send_progress = |scanned_pages: u32, new_hits: Vec<SearchHit>, done: bool| {
        send_event(
            tx,
            WorkerEvent::SearchProgress {
                buffer_id: job.buffer_id,
                search_gen: job.search_gen,
                reload_epoch: job.reload_epoch,
                scanned_pages,
                total_pages: job.total_pages as u32,
                new_hits,
                done,
            },
        );
    };
    if norm_query.is_empty() || job.total_pages == 0 {
        tracing::trace!(
            buffer_id = ?job.buffer_id,
            search_gen = job.search_gen,
            total_pages = job.total_pages,
            "search job exited early: empty query or zero pages"
        );
        send_progress(0, Vec::new(), true);
        return;
    }

    let version = BufferVersion::new(job.buffer_id, job.reload_epoch);
    let entry = match get_or_open_worker_doc(
        limits,
        doc_cache,
        display_list_order,
        preopened_docs,
        passwords,
        WorkerDocTarget {
            key: version,
            path: &job.path,
            format: job.format,
        },
        epub_config,
    ) {
        Ok(entry) => entry,
        Err(err) => {
            tracing::warn!(
                buffer_id = ?job.buffer_id,
                path = %job.path.display(),
                error = %err,
                "search job failed to open document"
            );
            send_progress(0, Vec::new(), true);
            return;
        }
    };

    let mut batch_hits: Vec<SearchHit> = Vec::new();
    let mut total_hits_sent: usize = 0;
    let start_page = job.start_page.min(job.total_pages.saturating_sub(1));
    let mut prev_page_text: Option<(u32, Arc<PageTextData>, Arc<crate::search::PageHaystack>)> =
        None;
    // Save the first non-empty page at/after `start_page` so the wrapped pass at
    // `start_page - 1` still catches matches straddling the wrap seam, even
    // across empty/image pages.
    let mut start_boundary_page: Option<(Arc<PageTextData>, Arc<crate::search::PageHaystack>)> =
        None;
    let mut start_boundary_open = start_page > 0;
    let mut first_hit_flushed = false;

    for (step_idx, page_idx) in (start_page..job.total_pages)
        .chain(0..start_page)
        .enumerate()
    {
        if job.active_search_gen.load(Ordering::Relaxed) != job.search_gen {
            tracing::trace!(buffer_id = ?job.buffer_id, search_gen = job.search_gen, "search job superseded; stopping");
            return;
        }
        if mailbox.is_shutdown() {
            tracing::trace!(buffer_id = ?job.buffer_id, search_gen = job.search_gen, "search job stopped on shutdown");
            return;
        }
        // Reset cross-page chain at the wrap boundary (`total_pages - 1` -> `0`).
        if start_page > 0 && page_idx == 0 {
            prev_page_text = None;
            start_boundary_open = false;
        }
        // Cap checked on textless/failed pages too, so a capped search stops early.
        if total_hits_sent + batch_hits.len() >= max_hits {
            tracing::debug!(
                buffer_id = ?job.buffer_id,
                search_gen = job.search_gen,
                max_hits,
                scanned = step_idx,
                "search job hit cap reached"
            );
            send_progress(step_idx as u32, batch_hits, true);
            return;
        }
        let mupdf_page_idx = remap_page_index(job.cbz_remap.as_deref(), page_idx);
        let mut capped = false;
        let text_key = (version, mupdf_page_idx);
        let page_and_hay: Option<(Arc<PageTextData>, Arc<crate::search::PageHaystack>)> =
            if let Some(hit) = text_cache.get_or_build_haystack(text_key, job.case_sensitive) {
                Some(hit)
            } else {
                match extract_page_text_from_doc(&entry.document, mupdf_page_idx) {
                    Ok(extracted) => {
                        let arc = Arc::new(extracted);
                        let hay = text_cache.insert_with_haystack(
                            text_key,
                            Arc::clone(&arc),
                            job.case_sensitive,
                        );
                        Some((arc, hay))
                    }
                    Err(err) => {
                        tracing::debug!(
                            buffer_id = ?job.buffer_id,
                            page = page_idx,
                            mupdf_page = mupdf_page_idx,
                            %err,
                            "search text extraction failed on page"
                        );
                        None
                    }
                }
            };
        if let Some((page_text, cur_hay)) = page_and_hay {
            if start_boundary_open && !page_text.chars.is_empty() {
                start_boundary_page = Some((Arc::clone(&page_text), Arc::clone(&cur_hay)));
                start_boundary_open = false;
            }
            // Phrases split across a page boundary (fixed-layout EPUBs) anchor on the previous page.
            if let Some((prev_idx, prev_arc, prev_hay)) = &prev_page_text {
                let mut cross = crate::search::search_cross_page_with_haystack(
                    *prev_idx,
                    prev_arc,
                    prev_hay,
                    &page_text,
                    &cur_hay,
                    &norm_query,
                    job.whole_word,
                );
                let remaining = max_hits.saturating_sub(total_hits_sent + batch_hits.len());
                if cross.len() >= remaining {
                    cross.truncate(remaining);
                    capped = true;
                }
                batch_hits.extend(cross);
            }
            if !capped {
                let mut page_hits = crate::search::search_page_with_haystack_opts(
                    page_idx as u32,
                    &page_text,
                    &cur_hay,
                    &norm_query,
                    job.whole_word,
                );
                let remaining = max_hits.saturating_sub(total_hits_sent + batch_hits.len());
                if page_hits.len() >= remaining {
                    page_hits.truncate(remaining);
                    capped = true;
                }
                batch_hits.extend(page_hits);
            }
            // Empty pages (image plates) keep the chain: they add no text, so the
            // previous text page stays the join partner; only an extraction error breaks it.
            if !page_text.chars.is_empty() {
                prev_page_text = Some((page_idx as u32, Arc::clone(&page_text), cur_hay));
            }
        } else {
            prev_page_text = None;
            start_boundary_open = false;
        }

        // At `start_page - 1`, join with `start_page` so the wrap seam never misses a phrase.
        if start_page > 0
            && page_idx + 1 == start_page
            && !capped
            && let Some((prev_idx, prev_arc, prev_hay)) = &prev_page_text
            && let Some((start_arc, start_hay)) = &start_boundary_page
        {
            let mut cross = crate::search::search_cross_page_with_haystack(
                *prev_idx,
                prev_arc,
                prev_hay,
                start_arc,
                start_hay,
                &norm_query,
                job.whole_word,
            );
            let remaining = max_hits.saturating_sub(total_hits_sent + batch_hits.len());
            if cross.len() >= remaining {
                cross.truncate(remaining);
                capped = true;
            }
            batch_hits.extend(cross);
        }

        let scanned = (step_idx + 1) as u32;
        if capped {
            send_progress(scanned, batch_hits, true);
            return;
        }
        // Flush immediately on the very first batch that produces hits so
        // on-screen `/` jumps land in milliseconds, then throttle every N pages.
        if !first_hit_flushed && !batch_hits.is_empty() {
            first_hit_flushed = true;
            total_hits_sent += batch_hits.len();
            send_progress(scanned, std::mem::take(&mut batch_hits), false);
        } else {
            let throttle = limits.search_throttle_pages.max(1) as usize;
            if (step_idx + 1) >= throttle && (step_idx + 1) % throttle == 0 {
                total_hits_sent += batch_hits.len();
                send_progress(scanned, std::mem::take(&mut batch_hits), false);
            }
        }
    }

    if job.active_search_gen.load(Ordering::Relaxed) == job.search_gen {
        send_progress(job.total_pages as u32, batch_hits, true);
    }
}

fn file_stamp(path: &Path) -> FileStamp {
    match std::fs::metadata(path) {
        Ok(metadata) => {
            let nanos = metadata
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            FileStamp {
                len: metadata.len(),
                modified_nanos: nanos,
            }
        }
        Err(err) => {
            tracing::debug!(path = %path.display(), %err, "failed to read file metadata for stamp");
            FileStamp {
                len: 0,
                modified_nanos: 0,
            }
        }
    }
}

fn insert_preopened(
    preopened_docs: &mut PreopenedDocs,
    path: &Path,
    config: EpubConfig,
    document: Document,
) {
    preopened_docs.insert(
        path.to_path_buf(),
        PreopenedDoc {
            config,
            document,
            opened_at: Instant::now(),
            stamp: file_stamp(path),
        },
    );
}

fn handle_open_document(
    epub_config: &Arc<RwLock<EpubConfig>>,
    preopened_docs: &mut PreopenedDocs,
    passwords: &PasswordStore,
    job: &OpenDocumentJob,
    tx: &Sender<WorkerEvent>,
) {
    let _span = tracing::info_span!(
        "worker.open_doc",
        path = %job.path.display(),
        pane = ?job.pane_id,
        request_seq = job.request_seq,
    )
    .entered();
    let epub_config = epub_config_snapshot(epub_config);
    let result =
        match open_mupdf_document_with_format(&job.path, job.format, &epub_config, None, passwords)
        {
            Ok((document, snapshot)) => {
                tracing::debug!(
                    pane_id = ?job.pane_id,
                    path = %job.path.display(),
                    format = snapshot.format.as_str(),
                    pages = snapshot.page_sizes.len(),
                    "async open document succeeded"
                );
                make_room_for_preopened(preopened_docs, &job.path);
                insert_preopened(preopened_docs, &job.path, epub_config, document);
                Ok(snapshot)
            }
            Err(
                crate::error::LeafError::PasswordRequired
                | crate::error::LeafError::IncorrectPassword,
            ) => {
                tracing::info!(
                    pane_id = ?job.pane_id,
                    path = %job.path.display(),
                    "async open document requires password"
                );
                Err(OpenFailure::PasswordRequired)
            }
            Err(err) => {
                tracing::warn!(
                    pane_id = ?job.pane_id,
                    path = %job.path.display(),
                    %err,
                    "async open document failed"
                );
                Err(OpenFailure::Other(err.to_string()))
            }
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
    preopened_docs: &mut PreopenedDocs,
    passwords: &PasswordStore,
    job: &VerifyReloadJob,
    tx: &Sender<WorkerEvent>,
) {
    let epub_config = epub_config_snapshot(epub_config);
    // Partial/corrupt writes fail cleanly here without disturbing the active document.
    if let Ok((document, snapshot)) =
        open_mupdf_document_with_format(&job.path, job.format, &epub_config, None, passwords)
    {
        make_room_for_preopened(preopened_docs, &job.path);
        insert_preopened(preopened_docs, &job.path, epub_config, document);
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
        // No event will ever arrive for this job, so unregister it or later verifies
        // look "newer" than a ghost entry. The warn matters: a transient partial write
        // otherwise leaves the buffer silently stale until the next filesystem event.
        tracing::warn!(
            buffer_id = ?job.buffer_id,
            path = %job.path.display(),
            "reload verify failed to open document; keeping stale buffer"
        );
        mailbox.finish_reload(job.buffer_id, job.seq);
    }
}

type RenderedTileBytes = (u32, u32, Arc<[u8]>);

fn handle_render_job(
    env: WorkerEnv<'_>,
    doc_cache: &mut WorkerDocCache,
    display_list_order: &mut LruCache<DisplayListKey, ()>,
    preopened_docs: &mut PreopenedDocs,
    job: &RenderPageJob,
) -> std::result::Result<Option<RenderedTileBytes>, String> {
    let WorkerEnv {
        mailbox,
        limits,
        epub_config,
        passwords,
    } = env;
    let key = BufferVersion::new(job.tile_id.buffer_id, job.tile_id.reload_epoch);
    // Drop display lists from older epochs of this buffer.
    for (version, entry) in doc_cache.iter_mut() {
        if version.buffer_id == key.buffer_id && version.epoch < key.epoch {
            entry.lists.clear();
        }
    }
    display_list_order.retain(|(version, _), _| {
        !(version.buffer_id == key.buffer_id && version.epoch < key.epoch)
    });
    // LRU touch/evict before borrowing the document entry; CBZ pages never record DisplayLists.
    if job.format != DocFormat::Cbz {
        let display_list_key = (key, job.mupdf_page_idx);
        if !display_list_order.touch(&display_list_key) {
            for evicted in display_list_order.insert_evicting(display_list_key, ()) {
                if let Some(doc_entry) = doc_cache.get_mut(&evicted.0) {
                    doc_entry.lists.remove(&evicted.1);
                }
            }
        }
    }
    let entry = get_or_open_worker_doc(
        limits,
        doc_cache,
        display_list_order,
        preopened_docs,
        passwords,
        WorkerDocTarget {
            key,
            path: &job.path,
            format: job.format,
        },
        epub_config,
    )?;
    // Disjoint field borrows: replay against the document while mutating its lists slot.
    let WorkerDoc {
        document,
        lists,
        seen_pages,
    } = entry;
    let record_display_list =
        job.format != DocFormat::Cbz && !seen_pages.insert(job.mupdf_page_idx);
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
    let request = RasterRequest {
        mupdf_page_idx: job.mupdf_page_idx,
        target_w: job.target_w,
        target_h: job.target_h,
        format: job.format,
        record_display_list,
    };
    let hooks = RasterHooks {
        should_abort: &abort_check,
        cookie_hook: &cookie_hook,
    };
    match rasterize_mupdf_page_for_format(document, request, hooks, slot) {
        Ok(Some(bytes)) => Ok(Some((job.target_w, job.target_h, bytes))),
        Ok(None) => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

/// Caps pre-opened handles at four, evicting an arbitrary one unless `path` is replaced in place.
fn make_room_for_preopened(preopened_docs: &mut PreopenedDocs, path: &Path) {
    if preopened_docs.len() >= 4
        && !preopened_docs.contains_key(path)
        && let Some(evict_key) = preopened_docs.keys().next().cloned()
    {
        preopened_docs.remove(&evict_key);
    }
}

/// Identifies the worker-side document a job needs.
struct WorkerDocTarget<'p> {
    key: BufferVersion,
    path: &'p Path,
    format: DocFormat,
}

fn get_or_open_worker_doc<'a>(
    limits: WorkerLimits,
    doc_cache: &'a mut WorkerDocCache,
    display_list_order: &mut LruCache<DisplayListKey, ()>,
    preopened_docs: &mut PreopenedDocs,
    passwords: &PasswordStore,
    target: WorkerDocTarget<'_>,
    epub_config: &Arc<RwLock<EpubConfig>>,
) -> std::result::Result<&'a mut WorkerDoc, String> {
    let WorkerDocTarget { key, path, format } = target;
    // Drop any older reload_epoch handle for this same buffer so worker RAM stays bounded.
    doc_cache
        .retain(|version, _| !(version.buffer_id == key.buffer_id && version.epoch < key.epoch));
    display_list_order.retain(|(version, _), _| {
        !(version.buffer_id == key.buffer_id && version.epoch < key.epoch)
    });
    // Bound handles: every opened file otherwise keeps a `Document` alive for the
    // process lifetime.
    while doc_cache.len() >= limits.doc_cache && !doc_cache.contains_key(&key) {
        let Some(old) = doc_cache.keys().copied().find(|k| *k != key) else {
            break;
        };
        tracing::debug!(evicted = ?old, cache_len = doc_cache.len(), "evicting worker document handle");
        doc_cache.remove(&old);
        display_list_order.retain(|(version, _), _| *version != old);
    }

    if let std::collections::hash_map::Entry::Vacant(entry) = doc_cache.entry(key) {
        let epub_config = epub_config_snapshot(epub_config);
        // Freshness bound: adopt a pre-opened handle only for the work it was
        // opened for, never after a close + external edit + reopen.
        if let Some(preopened) = preopened_docs.remove(path)
            && preopened.opened_at.elapsed() <= limits.preopened_grace
            && file_stamp(path) == preopened.stamp
            && (format != DocFormat::Epub || preopened.config == epub_config)
        {
            tracing::debug!(key = ?key, path = %path.display(), "adopted preopened worker document handle");
            entry.insert(WorkerDoc {
                document: preopened.document,
                lists: HashMap::new(),
                seen_pages: std::collections::HashSet::new(),
            });
            return Ok(doc_cache.get_mut(&key).expect("just inserted"));
        }
        tracing::debug!(key = ?key, path = %path.display(), format = format.as_str(), "worker doc cache miss; opening handle");
        let opened = open_doc_with_epub_config(path, format, &epub_config, passwords)
            .map_err(|e| e.to_string())?;
        entry.insert(WorkerDoc {
            document: opened,
            lists: HashMap::new(),
            seen_pages: std::collections::HashSet::new(),
        });
    } else {
        tracing::trace!(key = ?key, "worker doc cache hit");
    }

    Ok(doc_cache.get_mut(&key).expect("just inserted"))
}
