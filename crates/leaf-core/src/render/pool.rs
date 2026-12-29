//! MuPDF worker thread pool with per-thread LRU document cache and panic isolation.

use std::collections::{HashMap, HashSet};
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
    seen_pages: HashSet<usize>,
}

struct WorkerDocs {
    docs: WorkerDocCache,
    doc_order: std::collections::VecDeque<BufferVersion>,
    list_order: LruCache<DisplayListKey, ()>,
    preopened: PreopenedDocs,
}

impl WorkerDocs {
    fn new(display_list_cache: usize) -> Self {
        Self {
            docs: HashMap::new(),
            doc_order: std::collections::VecDeque::new(),
            list_order: LruCache::new(display_list_cache.max(1)),
            preopened: HashMap::new(),
        }
    }

    fn touch_doc(&mut self, key: BufferVersion) {
        if let Some(pos) = self.doc_order.iter().position(|v| *v == key) {
            self.doc_order.remove(pos);
        }
        self.doc_order.push_back(key);
    }

    fn clear(&mut self) {
        self.docs.clear();
        self.doc_order.clear();
        self.list_order.clear();
    }

    fn prune_removed(&mut self, removed: &[BufferId]) {
        // Lists nest inside document entries: retaining docs drops lists too.
        self.docs
            .retain(|version, _| !removed.contains(&version.buffer_id));
        self.doc_order
            .retain(|version| !removed.contains(&version.buffer_id));
        self.list_order
            .retain(|(version, _), _| !removed.contains(&version.buffer_id));
    }

    fn prune_old_epochs(&mut self, key: BufferVersion) {
        let keep = |v: &BufferVersion| !(v.buffer_id == key.buffer_id && v.epoch < key.epoch);
        self.docs.retain(|v, _| keep(v));
        self.doc_order.retain(keep);
        self.list_order.retain(|(v, _), _| keep(v));
    }

    fn cache_preopened(&mut self, path: &Path, config: EpubConfig, document: Document) {
        self.preopened
            .retain(|_, pre| pre.opened_at.elapsed() <= std::time::Duration::from_secs(30));
        if self.preopened.len() >= 4
            && !self.preopened.contains_key(path)
            && let Some(evict_key) = self.preopened.keys().next().cloned()
        {
            self.preopened.remove(&evict_key);
        }
        self.preopened.insert(
            path.to_path_buf(),
            PreopenedDoc {
                config,
                document,
                opened_at: Instant::now(),
                stamp: file_stamp(path),
            },
        );
    }

    fn get_or_open(
        &mut self,
        env: WorkerEnv<'_>,
        key: BufferVersion,
        path: &Path,
        format: DocFormat,
    ) -> std::result::Result<&mut WorkerDoc, String> {
        // Drop older reload_epoch handles and expired preopened docs so worker RAM stays bounded.
        self.prune_old_epochs(key);
        self.preopened
            .retain(|_, pre| pre.opened_at.elapsed() <= env.limits.preopened_grace);
        // Bound handles: every opened file otherwise keeps a `Document` alive for the process lifetime.
        while self.docs.len() >= env.limits.doc_cache && !self.docs.contains_key(&key) {
            let Some(old) = self
                .doc_order
                .iter()
                .copied()
                .find(|k| *k != key)
                .or_else(|| self.docs.keys().copied().find(|k| *k != key))
            else {
                break;
            };
            tracing::debug!(evicted = ?old, cache_len = self.docs.len(), "evicting worker document handle");
            self.docs.remove(&old);
            self.doc_order.retain(|v| *v != old);
            self.list_order.retain(|(version, _), _| *version != old);
        }

        if let std::collections::hash_map::Entry::Vacant(entry) = self.docs.entry(key) {
            let epub_config = epub_config_snapshot(env.epub_config);
            // Freshness bound: adopt a pre-opened handle only for the work it was
            // opened for, never after a close + external edit + reopen.
            let document = if let Some(preopened) = self.preopened.remove(path)
                && preopened.opened_at.elapsed() <= env.limits.preopened_grace
                && file_stamp(path) == preopened.stamp
                && (format != DocFormat::Epub || preopened.config == epub_config)
            {
                tracing::debug!(key = ?key, path = %path.display(), "adopted preopened worker document handle");
                preopened.document
            } else {
                tracing::debug!(key = ?key, path = %path.display(), format = format.as_str(), "worker doc cache miss; opening handle");
                open_doc_with_epub_config(path, format, &epub_config, env.passwords)
                    .map_err(|e| e.to_string())?
            };
            entry.insert(WorkerDoc {
                document,
                lists: HashMap::new(),
                seen_pages: HashSet::new(),
            });
        } else {
            tracing::trace!(key = ?key, "worker doc cache hit");
        }
        self.touch_doc(key);

        Ok(self.docs.get_mut(&key).expect("just inserted"))
    }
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
        let hay_ci = existing.hay_ci.as_ref().map(Arc::clone);
        let hay_cs = existing.hay_cs.as_ref().map(Arc::clone);
        self.inner.touch(&key);
        if let Some(hay) = if case_sensitive { &hay_cs } else { &hay_ci } {
            return Some((text, Arc::clone(hay)));
        }
        let built = Arc::new(crate::search::PageHaystack::build(&text, case_sensitive));
        let (hay_ci, hay_cs) = if case_sensitive {
            (hay_ci, Some(Arc::clone(&built)))
        } else {
            (Some(Arc::clone(&built)), hay_cs)
        };
        self.inner.insert(
            key,
            WorkerCachedPage {
                text: Arc::clone(&text),
                hay_ci,
                hay_cs,
            },
        );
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

#[derive(Clone, Copy)]
struct WorkerEnv<'a> {
    mailbox: &'a RenderMailbox,
    limits: WorkerLimits,
    epub_config: &'a Arc<RwLock<EpubConfig>>,
    passwords: &'a PasswordStore,
}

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
    let mut docs = WorkerDocs::new(limits.display_list_cache);
    let mut text_cache = WorkerTextCache::with_capacity(limits.text_cache);
    let mut extracted_epub_pages: HashSet<(BufferVersion, u32)> = HashSet::new();
    let mut extracted_image_pages: HashSet<(BufferVersion, u32)> = HashSet::new();
    let mut seen_removed_seq = 0u64;

    let env = WorkerEnv {
        mailbox: &mailbox,
        limits,
        epub_config: &epub_config,
        passwords: &passwords,
    };

    while let Some(job) = mailbox.pop_blocking_for(worker_idx, worker_count) {
        match mailbox.removed_buffers_since(&mut seen_removed_seq) {
            None => {
                docs.clear();
                text_cache.inner.clear();
                extracted_epub_pages.clear();
                extracted_image_pages.clear();
            }
            Some(removed) if !removed.is_empty() => {
                docs.prune_removed(&removed);
                text_cache.prune_removed(&removed);
                extracted_epub_pages.retain(|(version, _)| !removed.contains(&version.buffer_id));
                extracted_image_pages.retain(|(version, _)| !removed.contains(&version.buffer_id));
            }
            Some(_) => {}
        }
        enum PanicCtx {
            Render(TileId, PaneId),
            Verify(BufferId, u64),
            Search(BufferId, u64, ReloadEpoch, u32),
            Open(SplitSlot, PaneId, PathBuf, u64),
            Cover(String, u64),
            Measure(BufferId, u32, ReloadEpoch, usize),
        }
        let panic_ctx = match &job {
            WorkerJob::RenderPage { job, .. } => PanicCtx::Render(job.tile_id, job.pane_id),
            WorkerJob::VerifyReload(job) => PanicCtx::Verify(job.buffer_id, job.seq),
            WorkerJob::SearchDocument(job) => PanicCtx::Search(
                job.buffer_id,
                job.search_gen,
                job.reload_epoch,
                job.total_pages as u32,
            ),
            WorkerJob::OpenDocument(job) => {
                PanicCtx::Open(job.slot, job.pane_id, job.path.clone(), job.request_seq)
            }
            WorkerJob::RenderCover(job) => PanicCtx::Cover(job.item_key.clone(), job.generation),
            WorkerJob::MeasurePage(job) => PanicCtx::Measure(
                job.buffer_id,
                job.generation,
                job.reload_epoch,
                job.logical_page,
            ),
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

                    match handle_render_job(env, &mut docs, &job) {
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
                                // Track image extraction and visible EPUB text/link extraction
                                // separately so prefetched EPUB pages still extract text/links
                                // once they become visible.
                                let need_images =
                                    extracted_image_pages.insert((version, tile_id.page_idx));
                                let need_epub_meta = priority
                                    == crate::render::RenderPriority::Visible
                                    && matches!(job.format, DocFormat::Epub | DocFormat::Pdf)
                                    && extracted_epub_pages.insert((version, tile_id.page_idx));
                                if (need_images || need_epub_meta)
                                    && let Some(entry) = docs.docs.get(&version)
                                {
                                    let (text, links) = if need_epub_meta {
                                        let text = extract_page_text_from_doc(&entry.document, job.mupdf_page_idx)
                                            .inspect_err(|err| tracing::debug!(page = tile_id.page_idx, %err, "worker EPUB text extraction failed"))
                                            .ok();
                                        let links = extract_page_links_from_doc(&entry.document, tile_id.page_idx, job.mupdf_page_idx)
                                            .inspect_err(|err| tracing::debug!(page = tile_id.page_idx, %err, "worker EPUB link extraction failed"))
                                            .ok();
                                        (text, links)
                                    } else {
                                        (None, None)
                                    };
                                    let images = need_images
                                        .then(|| {
                                            crate::text::extract_page_images_from_doc(&entry.document, job.mupdf_page_idx, crate::config::constants::MIN_HINT_IMAGE_PT)
                                                .inspect_err(|err| tracing::debug!(page = tile_id.page_idx, %err, "worker image rect extraction failed"))
                                                .ok()
                                        })
                                        .flatten();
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
                            tracing::warn!(worker = worker_idx, tile = ?tile_id, pane_id = ?job.pane_id, error = %err, "page render failed");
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
                    let measured = docs
                        .get_or_open(env, key, &measure_job.path, measure_job.format)
                        .inspect_err(|err| {
                            tracing::warn!(
                                worker = worker_idx,
                                path = %measure_job.path.display(),
                                page = measure_job.logical_page,
                                error = %err,
                                "MeasurePage failed to open document"
                            );
                        })
                        .ok()
                        .and_then(|entry| {
                            measure_page_size(
                                &entry.document,
                                measure_job.format,
                                None, // measure_job carries exact mupdf_page_idx
                                measure_job.mupdf_page_idx,
                            )
                            .inspect_err(|err| {
                                tracing::warn!(
                                    worker = worker_idx,
                                    path = %measure_job.path.display(),
                                    page = measure_job.logical_page,
                                    %err,
                                    "MeasurePage failed"
                                );
                            })
                            .ok()
                        });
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
                    handle_search_job(env, &mut docs, &mut text_cache, &search_job, &tx);
                }
                WorkerJob::OpenDocument(open_job) => {
                    handle_open_document(env, &mut docs, &open_job, &tx);
                }
                WorkerJob::VerifyReload(reload_job) => {
                    handle_verify_reload(env, &mut docs, &reload_job, &tx);
                }
                WorkerJob::RenderCover(cover_job) => {
                    let _span = tracing::debug_span!(
                        "worker.render_cover",
                        item_key = %cover_job.item_key,
                        generation = cover_job.generation,
                    )
                    .entered();
                    let epub_config = epub_config_snapshot(env.epub_config);
                    let doc_fallback = cover_job
                        .doc_fallback
                        .as_ref()
                        .map(|(f, p)| (*f, p.as_path()));
                    let event = match load_or_generate_cover(
                        &cover_job.item_key,
                        cover_job.calibre_cover.as_deref(),
                        doc_fallback,
                        &cover_job.covers_dir,
                        &epub_config,
                        env.passwords,
                    ) {
                        Ok(Some(cover)) => WorkerEvent::CoverReady {
                            generation: cover_job.generation,
                            item_key: cover_job.item_key,
                            width: cover.width,
                            height: cover.height,
                            rgba: cover.rgba,
                        },
                        Ok(None) => {
                            tracing::debug!(item_key = %cover_job.item_key, "no cover available for library item");
                            WorkerEvent::CoverFailed {
                                generation: cover_job.generation,
                                item_key: cover_job.item_key,
                            }
                        }
                        Err(err) => {
                            tracing::warn!(item_key = %cover_job.item_key, %err, "failed to load or generate cover");
                            WorkerEvent::CoverFailed {
                                generation: cover_job.generation,
                                item_key: cover_job.item_key,
                            }
                        }
                    };
                    send_event(&tx, event);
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
                PanicCtx::Verify(buffer_id, seq) => mailbox.finish_reload(buffer_id, seq),
                PanicCtx::Search(buffer_id, search_gen, reload_epoch, total_pages) => {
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
                PanicCtx::Open(slot, pane_id, path, request_seq) => {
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
                PanicCtx::Measure(buffer_id, generation, reload_epoch, page_idx) => {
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
    docs: &mut WorkerDocs,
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
    let Ok(entry) = docs.get_or_open(env, version, &job.path, job.format).inspect_err(|err| {
        tracing::warn!(buffer_id = ?job.buffer_id, path = %job.path.display(), error = %err, "search job failed to open document");
    }) else {
        send_progress(0, Vec::new(), true);
        return;
    };

    let mut batch_hits: Vec<SearchHit> = Vec::new();
    let mut total_hits_sent: usize = 0;
    let push_capped =
        |batch_hits: &mut Vec<SearchHit>, total_hits_sent: usize, hits: Vec<SearchHit>| {
            let remaining = max_hits.saturating_sub(total_hits_sent + batch_hits.len());
            let hit_cap = hits.len() >= remaining;
            batch_hits.extend(hits.into_iter().take(remaining));
            hit_cap
        };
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
        if env.mailbox.is_shutdown() {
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
            tracing::debug!(buffer_id = ?job.buffer_id, search_gen = job.search_gen, max_hits, scanned = step_idx, "search job hit cap reached");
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
                let cross = crate::search::search_cross_page_with_haystack(
                    *prev_idx,
                    prev_arc,
                    prev_hay,
                    &page_text,
                    &cur_hay,
                    &norm_query,
                    job.whole_word,
                );
                capped = push_capped(&mut batch_hits, total_hits_sent, cross);
            }
            if !capped {
                let page_hits = crate::search::search_page_with_haystack_opts(
                    page_idx as u32,
                    &page_text,
                    &cur_hay,
                    &norm_query,
                    job.whole_word,
                );
                capped = push_capped(&mut batch_hits, total_hits_sent, page_hits);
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
            let cross = crate::search::search_cross_page_with_haystack(
                *prev_idx,
                prev_arc,
                prev_hay,
                start_arc,
                start_hay,
                &norm_query,
                job.whole_word,
            );
            capped = push_capped(&mut batch_hits, total_hits_sent, cross);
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
            let throttle = env.limits.search_throttle_pages.max(1) as usize;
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
        Ok(metadata) => FileStamp {
            len: metadata.len(),
            modified_nanos: metadata
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos()),
        },
        Err(err) => {
            tracing::debug!(path = %path.display(), %err, "failed to read file metadata for stamp");
            FileStamp {
                len: 0,
                modified_nanos: 0,
            }
        }
    }
}

fn handle_open_document(
    env: WorkerEnv<'_>,
    docs: &mut WorkerDocs,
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
    let epub_config = epub_config_snapshot(env.epub_config);
    let result = match open_mupdf_document_with_format(
        &job.path,
        job.format,
        &epub_config,
        None,
        env.passwords,
    ) {
        Ok((document, snapshot)) => {
            tracing::debug!(pane_id = ?job.pane_id, path = %job.path.display(), format = snapshot.format.as_str(), pages = snapshot.page_sizes.len(), "async open document succeeded");
            docs.cache_preopened(&job.path, epub_config, document);
            Ok(snapshot)
        }
        Err(
            crate::error::LeafError::PasswordRequired | crate::error::LeafError::IncorrectPassword,
        ) => {
            tracing::info!(pane_id = ?job.pane_id, path = %job.path.display(), "async open document requires password");
            Err(OpenFailure::PasswordRequired)
        }
        Err(err) => {
            tracing::warn!(pane_id = ?job.pane_id, path = %job.path.display(), %err, "async open document failed");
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
    env: WorkerEnv<'_>,
    docs: &mut WorkerDocs,
    job: &VerifyReloadJob,
    tx: &Sender<WorkerEvent>,
) {
    let epub_config = epub_config_snapshot(env.epub_config);
    // Partial/corrupt writes fail cleanly here without disturbing the active document.
    if let Ok((document, snapshot)) =
        open_mupdf_document_with_format(&job.path, job.format, &epub_config, None, env.passwords)
    {
        docs.cache_preopened(&job.path, epub_config, document);
        if !send_event(
            tx,
            WorkerEvent::ReloadVerified {
                buffer_id: job.buffer_id,
                generation: job.generation,
                expected_epoch: job.expected_epoch,
                seq: job.seq,
                snapshot,
            },
        ) {
            env.mailbox.finish_reload(job.buffer_id, job.seq);
        }
    } else {
        // No event will ever arrive for this job, so unregister it or later verifies
        // look "newer" than a ghost entry. The warn matters: a transient partial write
        // otherwise leaves the buffer silently stale until the next filesystem event.
        tracing::warn!(
            buffer_id = ?job.buffer_id,
            path = %job.path.display(),
            "reload verify failed to open document; keeping stale buffer"
        );
        env.mailbox.finish_reload(job.buffer_id, job.seq);
    }
}

type RenderedTileBytes = (u32, u32, Arc<[u8]>);

fn handle_render_job(
    env: WorkerEnv<'_>,
    docs: &mut WorkerDocs,
    job: &RenderPageJob,
) -> std::result::Result<Option<RenderedTileBytes>, String> {
    let key = BufferVersion::new(job.tile_id.buffer_id, job.tile_id.reload_epoch);
    docs.prune_old_epochs(key);
    let WorkerDoc {
        document,
        lists,
        seen_pages,
    } = docs.get_or_open(env, key, &job.path, job.format)?;
    let record_display_list =
        job.format != DocFormat::Cbz && !seen_pages.insert(job.mupdf_page_idx);
    let has_cached_list = lists.get(&job.mupdf_page_idx).is_some_and(Option::is_some);
    let should_touch_lru = record_display_list || has_cached_list;
    let slot = lists.entry(job.mupdf_page_idx).or_insert(None);
    let mailbox = env.mailbox;
    let tile_id = job.tile_id;
    let abort_check = || {
        // MuPDF abort breaks runs without setting `incomplete`, so the
        // mailbox's aborted-mark is part of the stale predicate.
        mailbox.is_render_stale(job) || mailbox.cookie_was_aborted(tile_id)
    };
    let cookie_hook = |handle: Option<crate::buffer::CookieAbortHandle>| match handle {
        Some(handle) => mailbox.register_cookie(tile_id, handle),
        None => mailbox.unregister_cookie(tile_id),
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
    let result = rasterize_mupdf_page_for_format(document, request, hooks, slot)
        .map(|opt| opt.map(|bytes| (job.target_w, job.target_h, bytes)))
        .map_err(|e| e.to_string());
    if should_touch_lru && slot.is_some() {
        let display_list_key = (key, job.mupdf_page_idx);
        if !docs.list_order.touch(&display_list_key) {
            for evicted in docs.list_order.insert_evicting(display_list_key, ()) {
                if let Some(doc_entry) = docs.docs.get_mut(&evicted.0) {
                    doc_entry.lists.remove(&evicted.1);
                }
            }
        }
    }
    result
}
