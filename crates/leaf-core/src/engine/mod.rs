mod commands;
mod dict;
mod library;
mod navigation;
mod picker;
mod pointer;
mod render;
mod search;
mod visual;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use futures::channel::mpsc::Sender;
use smallvec::SmallVec;

use crate::analytics::AnalyticsEngine;
use crate::bookmarks::{BookmarkEntry, BookmarkStore, is_local_register, is_valid_mark_register};
use crate::buffer::{
    Buffer, BufferId, BufferManager, DocFormat, DocumentMetadataSnapshot, DocumentWatcher,
    LinkTarget, PageLink, buffer_generation, extract_page_links_from_doc, open_mupdf_document,
};
use crate::command::{CommandInvocation, CommandQueue, CommandRegistry};
use crate::config::{Config, DictScanModifier, WindowOverrides, XdgDirs};
use crate::dict::{
    DictReader, ScanWindow, import_yomitan_path, list_dictionaries, remove_dictionary,
    set_dictionary_priority, toggle_dictionary, word_span_at_char,
};
use crate::discord::{DiscordWorker, PresenceSnapshot, format_presence_payload};
use crate::error::{LeafError, Result};
use crate::float::{FloatPayload, FloatSurfaceState, FloatTier, extract_epub_footnote};
use crate::keymap::{
    InputRouter, KeyTrie, LinkHintItem, LinkHintState, generate_hint_labels_with_alphabet,
};
use crate::library::{
    CachedCover, CalibreBookRecord, CoverCache, LibraryState, build_library_items_and_sections,
    query_calibre_library,
};
use crate::notify::{ToastItem, ToastQueue};
use crate::pane::jumplist::JumpTarget;
use crate::pane::layout::{
    LayoutMetrics, ROW_GAP_PX, anchor_from_scroll, build_spread_rows_cached,
    compute_layout_with_metrics, quantize_zoom_bucket, row_index_for_page,
    zoom_around_cursor_with_metrics,
};
use crate::pane::{
    JumpList, MagnifyState, Pane, PaneContent, PaneId, PaneIdAllocator, ReadingDirection,
    ScrollAnchor, ScrollMode, ShaderMode, SplitLayout, SplitSlot, SpreadMode, ZoomMode,
};
use crate::picker::{PickerContext, PickerPayload, PickerSource, PickerState, RecentFileEntry};
use crate::pipe::{
    PipeTokens, RegionSelectState, rasterize_page_region_png, spawn_pipe_command,
    sweep_pid_temp_dir,
};
use crate::render::{
    MeasurePageJob, OpenDocumentJob, RenderCoverJob, RenderPageJob, SearchDocumentJob, TileCache,
    TileId, VerifyReloadJob, WorkerEvent, WorkerPool, clamp_raster_dimensions,
};
use crate::search::SearchState;
use crate::selection::{SelectionState, hit_test_char, line_bounds_around, word_bounds_around};
use crate::store::{SavedDocState, StoreHandle, now_unix_secs};
use crate::text::{PageTextData, extract_page_text_from_doc, merge_line_union_rects};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputMode {
    Welcome,
    Normal,
    Visual,
    Magnify,
    RegionSelect,
    LinkHints,
    MarkSet,
    MarkJump,
    Library,
}

impl InputMode {
    pub fn status_label(self) -> &'static str {
        match self {
            InputMode::Welcome => "WELCOME",
            InputMode::Normal => "NORMAL",
            InputMode::Visual => "VISUAL",
            InputMode::Magnify => "MAGNIFY",
            InputMode::RegionSelect => "REGION",
            InputMode::LinkHints => "FOLLOW",
            InputMode::MarkSet => "MARK SET",
            InputMode::MarkJump => "MARK JUMP",
            InputMode::Library => "LIBRARY",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotifySeverity {
    Info,
    Ok,
    Warn,
    Error,
}

#[derive(Debug, Clone)]
pub enum EngineEffect {
    Quit,
    OpenFileDialog,
    TileEvicted(Vec<TileId>),
    Toast(ToastItem),
    CopyToClipboard(String),
    /// Copy raw RGBA pixels to the clipboard as an image (image
    /// hints in follow mode).
    CopyImageToClipboard {
        rgba: std::sync::Arc<[u8]>,
        width: u32,
        height: u32,
    },
    StartHoverGraceTimer(u64),
    ScheduleDiscordDebounce {
        seq: u64,
        delay_secs: u64,
    },
    ScheduleSearchDebounce {
        seq: u64,
        delay_ms: u64,
    },
}

/// Per-page image rects (normalized) for `f`-hint image targeting.
type ImageRectCache =
    crate::render::LruCache<crate::buffer::PageKey, std::sync::Arc<Vec<[f32; 4]>>>;

pub struct AppState {
    xdg: XdgDirs,
    config: Config,
    trie: KeyTrie,
    input_router: InputRouter,
    buffers: BufferManager,
    pane_ids: PaneIdAllocator,
    layout: SplitLayout,
    active_slot: SplitSlot,
    mode: InputMode,
    zen_mode: bool,
    scale_factor: f32,
    tiles: TileCache,
    commands: CommandRegistry,
    command_queue: CommandQueue,
    pool: WorkerPool,
    watcher: Option<DocumentWatcher>,
    picker: Option<PickerState>,
    float: Option<FloatSurfaceState>,
    magnify: Option<MagnifyState>,
    region_select: Option<RegionSelectState>,
    link_hints: Option<LinkHintState>,
    active_pipe: Option<(String, u64)>,
    toasts: ToastQueue,
    recent_files: Vec<RecentFileEntry>,
    bookmarks: BookmarkStore,
    mru_ex_commands: Vec<String>,
    selection: Option<SelectionState>,
    visual: Option<crate::pane::visual::VisualState>,
    visual_last: Option<crate::pane::visual::VisualState>,
    search: SearchState,
    /// Monotonic seq for debounced search starts; stale timers are ignored.
    search_debounce_seq: u64,
    yank_ring: Vec<String>,
    text_cache: crate::render::LruCache<crate::buffer::PageKey, PageTextData>,
    image_cache: ImageRectCache,
    link_cache: crate::render::LruCache<crate::buffer::PageKey, Vec<PageLink>>,
    main_docs: HashMap<crate::buffer::BufferVersion, mupdf::Document>,
    hovered_link: Option<(PaneId, PageLink)>,
    store: Option<StoreHandle>,
    saved_docs: HashMap<PathBuf, SavedDocState>,
    cover_cache: CoverCache,
    /// Library states parked when a pane switches to a document, so
    /// reopening the library restores scroll/filter/cursor instead
    /// of rebuilding from scratch.
    parked_libraries: HashMap<PaneId, LibraryState>,
    /// Set when a mark-prompt cancel click must swallow its release.
    swallow_next_pointer_up: bool,
    cover_gen: u64,
    last_calibre_books: Vec<CalibreBookRecord>,
    analytics: AnalyticsEngine,
    window_focused: bool,
    discord: Option<DiscordWorker>,
    discord_session_doc: Option<(PathBuf, i64)>,
    discord_debounce_seq: u64,
    pending_effects: Vec<EngineEffect>,
    worker_events_tx: Sender<WorkerEvent>,
    hover_grace_seq: u64,
    last_pane_cursor_pos: Option<(f32, f32)>,
    click_state: Option<(Instant, PaneId, (f32, f32), u8)>,
    /// Negative cache: tiles whose rasterization just failed, with the
    /// failure instant. Scheduling skips them briefly instead of
    /// re-decoding a corrupt page on every scroll/mouse-move.
    failed_tiles: HashMap<TileId, Instant>,
    /// Pages with a measure job already enqueued (lazy measurement on
    /// approach): (buffer, epoch, logical page).
    measure_requested: std::sync::Mutex<std::collections::HashSet<crate::buffer::PageKey>>,
    /// Last failed lazy-measure probe per page: suppresses immediate
    /// re-probes (a permanently corrupt page must not churn workers).
    failed_measures: HashMap<crate::buffer::PageKey, Instant>,
    library_reload_seq: u64,
    library_applied_seq: u64,
    pipe_seq: u64,
    pipe_finished_seq: u64,
    pointer_drag_moved: bool,
    pointer_drag_origin: Option<(f32, f32)>,
    /// Char hit at press time when the press landed on a link (no
    /// selection is created then); a subsequent drag anchors there,
    /// not at the threshold-crossing point.
    selection_press_anchor: Option<(crate::buffer::PageKey, usize)>,
    pending_open_seq: u64,
    pending_open_by_pane: HashMap<PaneId, (u64, PathBuf, Option<JumpTarget>)>,
    dict_reader: Option<DictReader>,
    last_dict_scan: Option<(BufferId, u32, std::ops::Range<usize>)>,
}

impl AppState {
    pub fn new(xdg: XdgDirs, config: Config, worker_events_tx: Sender<WorkerEvent>) -> Self {
        let mut pane_ids = PaneIdAllocator::default();
        let primary_id = pane_ids.alloc();
        let base_view = config.view_settings_for_path(None);
        let zen_mode = config.raw.view.zen_mode;
        let trie = KeyTrie::from_config(&config.raw);
        let primary = Pane {
            id: primary_id,
            content: PaneContent::Empty,
            buffer_id: None,
            anchor: ScrollAnchor::default(),
            active_page: 0,
            just_jumped: false,
            base_view,
            overrides: Default::default(),
            jumplist: JumpList::new(),
            last_viewport: (1200.0, 800.0),
            smooth_offset_x: 0.0,
            smooth_offset_y: 0.0,
        };

        let tiles = TileCache::new(
            config.raw.render.vram_budget_mb,
            config.raw.render.ram_budget_mb,
        );
        let (store, initial_data) = match StoreHandle::open_and_load_with_options(
            &xdg.state_db(),
            config.raw.analytics.enabled,
        ) {
            Ok((handle, data)) => (Some(handle), data),
            Err(err) => {
                tracing::warn!(%err, "failed to open SQLite state store");
                (None, Default::default())
            }
        };

        let mut bookmarks = BookmarkStore::default();
        bookmarks.load_all(initial_data.bookmarks);

        let mut analytics = AnalyticsEngine::default();
        let pace_by_path: Vec<(PathBuf, Vec<f32>)> = initial_data
            .docs
            .iter()
            .map(|(p, doc)| (p.clone(), doc.pace_samples.clone()))
            .collect();
        analytics.hydrate(initial_data.page_dwell, pace_by_path);

        let watcher = DocumentWatcher::spawn(
            config.raw.general.reload_debounce_ms,
            worker_events_tx.clone(),
        );
        let pool = WorkerPool::spawn(
            config.raw.render.worker_threads,
            config.raw.epub.clone(),
            worker_events_tx.clone(),
            crate::render::pool::WorkerLimits {
                doc_cache: config.raw.render.worker_doc_cache,
                preopened_grace: std::time::Duration::from_secs(
                    config.raw.render.preopened_grace_secs,
                ),
                text_cache: config.raw.render.worker_text_cache,
                search_throttle_pages: config.raw.render.search_throttle_pages,
                display_list_cache: config.raw.render.display_list_cache,
            },
        );
        let discord = if config.raw.discord.enabled {
            DiscordWorker::spawn(&config.raw.discord.client_id)
        } else {
            None
        };
        let dict_reader = DictReader::open_readonly(&xdg.dicts_db());
        crate::buffer::set_epub_font_family(if config.raw.epub.enabled {
            config.raw.epub.font_family.clone().into()
        } else {
            None
        });
        let text_cache_pages = config.raw.render.text_cache_pages;
        let toast_max_items = config.raw.general.toast_max_items;
        let link_cache_pages = config.raw.render.link_cache_pages;

        Self {
            xdg,
            config,
            trie,
            input_router: InputRouter::default(),
            buffers: BufferManager::new(),
            pane_ids,
            layout: SplitLayout::Single(primary),
            active_slot: SplitSlot::Primary,
            mode: InputMode::Welcome,
            zen_mode,
            scale_factor: 1.0,
            tiles,
            commands: CommandRegistry::with_builtins(),
            command_queue: CommandQueue::new(),
            pool,
            watcher,
            picker: None,
            float: None,
            magnify: None,
            region_select: None,
            link_hints: None,
            active_pipe: None,
            toasts: {
                let mut q = ToastQueue::default();
                q.set_max_items(toast_max_items);
                q
            },
            recent_files: initial_data.recent_files,
            bookmarks,
            mru_ex_commands: Vec::new(),
            selection: None,
            visual: None,
            visual_last: None,
            search: SearchState::default(),
            search_debounce_seq: 0,
            yank_ring: initial_data.yank_ring,
            text_cache: crate::render::LruCache::new(text_cache_pages),
            image_cache: crate::render::LruCache::new(64),
            link_cache: crate::render::LruCache::new(link_cache_pages),
            main_docs: HashMap::new(),
            hovered_link: None,
            store,
            saved_docs: initial_data.docs,
            cover_cache: CoverCache::default(),
            parked_libraries: HashMap::new(),
            swallow_next_pointer_up: false,
            cover_gen: 0,
            last_calibre_books: Vec::new(),
            analytics,
            window_focused: true,
            discord,
            discord_session_doc: None,
            discord_debounce_seq: 0,
            pending_effects: Vec::new(),
            worker_events_tx,
            hover_grace_seq: 0,
            last_pane_cursor_pos: None,
            click_state: None,
            failed_tiles: HashMap::new(),
            measure_requested: std::sync::Mutex::new(std::collections::HashSet::new()),
            failed_measures: HashMap::new(),
            library_reload_seq: 0,
            library_applied_seq: 0,
            pipe_seq: 0,
            pipe_finished_seq: 0,
            pointer_drag_moved: false,
            pointer_drag_origin: None,
            selection_press_anchor: None,
            pending_open_seq: 0,
            pending_open_by_pane: HashMap::new(),
            dict_reader,
            last_dict_scan: None,
        }
    }

    pub fn layout_metrics(&self) -> LayoutMetrics {
        LayoutMetrics::from(&self.config.raw.view)
    }

    /// Queue a toast notification. The matching `EngineEffect::Toast`
    /// is queued internally — callers never wrap the return value
    /// (there is none); effects are delivered when the pending queue
    /// drains (command processing, worker events, UI apply point).
    pub fn push_toast(
        &mut self,
        severity: NotifySeverity,
        title: impl Into<String>,
        body: impl Into<String>,
    ) {
        let info_ms = self.config.raw.general.toast_duration_ms;
        let err_ms = self.config.raw.general.toast_error_duration_ms;
        let item = self
            .toasts
            .push_with_durations(severity, title, body, info_ms, err_ms);
        self.pending_effects.push(EngineEffect::Toast(item));
    }

    pub fn active_pane(&self) -> &Pane {
        self.layout.active_pane(self.active_slot)
    }

    pub fn active_pane_mut(&mut self) -> &mut Pane {
        self.layout.active_pane_mut(self.active_slot)
    }

    pub fn set_scale_factor(&mut self, scale_factor: f32) -> Vec<TileId> {
        let clamped = scale_factor.clamp(1.0, 3.0);
        if (clamped - self.scale_factor).abs() > 0.01 {
            self.scale_factor = clamped;
            self.tiles.evict_all();
            let evictions = self.tiles.take_evictions();
            self.schedule_all_pane_renders();
            return evictions;
        }
        Vec::new()
    }

    /// Updates `pane.last_viewport` and, when `defer_if_cached` is true during interactive
    /// resize, avoids flooding workers with intermediate zoom-bucket re-rasters when
    pub fn set_pane_viewport_ex(
        &mut self,
        pane_id: PaneId,
        width: f32,
        height: f32,
        defer_if_cached: bool,
    ) -> bool {
        let w = width.max(1.0);
        let h = height.max(1.0);
        let changed = if let Some(pane) = self.layout.pane_by_id_mut(pane_id) {
            let diff =
                (pane.last_viewport.0 - w).abs() > 0.5 || (pane.last_viewport.1 - h).abs() > 0.5;
            pane.last_viewport = (w, h);
            diff
        } else {
            false
        };
        if !changed {
            return false;
        }
        // `active_page` is derived from layout; refresh it after
        // the viewport change instead of leaving the pre-resize value.
        if let Some(slot) = self.slot_for_pane_id(pane_id) {
            self.refresh_active_page(slot);
        }
        if defer_if_cached
            && let Some(pane) = self.layout.pane_by_id(pane_id)
            && let Some(bid) = pane.buffer_id
            && let Some(buf) = self.buffers.get(bid)
            && self
                .tiles
                .best_available_with_epoch_fallback_readonly(
                    buf.id,
                    buf.reload_epoch.0,
                    pane.active_page,
                    quantize_zoom_bucket(1.0, self.scale_factor),
                )
                .is_some()
        {
            return true;
        }
        self.schedule_renders_for_pane_id(pane_id);
        false
    }

    pub fn reload_config(&mut self) -> std::result::Result<(), String> {
        let new_cfg = Config::load_from_xdg(&self.xdg).map_err(|e| e.to_string())?;
        let old_epub = self.config.raw.epub.clone();
        let old_workers = self.config.raw.render.worker_threads;
        let old_vram = self.config.raw.render.vram_budget_mb;
        let old_ram = self.config.raw.render.ram_budget_mb;
        let old_analytics = self.config.raw.analytics.enabled;
        let old_library_path = self.config.raw.calibre.library_path.clone();

        self.trie = KeyTrie::from_config(&new_cfg.raw);
        self.pool.update_epub_config(new_cfg.raw.epub.clone());
        self.config = new_cfg;
        self.toasts
            .set_max_items(self.config.raw.general.toast_max_items);
        crate::buffer::set_epub_font_family(if self.config.raw.epub.enabled {
            self.config.raw.epub.font_family.clone().into()
        } else {
            None
        });

        // Re-evaluate `base_view` from [[rules]] for each pane while preserving live `WindowOverrides`!
        let mut pane_paths: Vec<(PaneId, Option<PathBuf>)> = Vec::new();
        for pane in self.layout.iter() {
            let path = pane
                .buffer_id
                .and_then(|bid| self.buffers.get(bid))
                .map(|b| b.path.clone());
            pane_paths.push((pane.id, path));
        }
        for (pid, path) in pane_paths {
            let base_view = self.config.view_settings_for_path(path.as_deref());
            if let Some(pane) = self.layout.pane_by_id_mut(pid) {
                pane.base_view = base_view;
                // Library card width is captured at state creation;
                // refresh it so :config.reload takes effect live.
                if let Some(lib) = pane.library_mut() {
                    lib.card_width = self.config.raw.calibre.card_width;
                }
            }
        }
        for state in self.parked_libraries.values_mut() {
            state.card_width = self.config.raw.calibre.card_width;
        }

        if self.config.raw.epub != old_epub {
            self.reflow_open_epubs();
        }

        let mut restart_fields: Vec<&'static str> = Vec::new();
        if self.config.raw.render.worker_threads != old_workers {
            restart_fields.push("render.worker_threads");
        }
        if self.config.raw.render.vram_budget_mb != old_vram {
            restart_fields.push("render.vram_budget_mb");
        }
        if self.config.raw.render.ram_budget_mb != old_ram {
            restart_fields.push("render.ram_budget_mb");
        }
        if self.config.raw.analytics.enabled != old_analytics {
            restart_fields.push("analytics.enabled");
        }
        if !restart_fields.is_empty() {
            self.push_toast(
                NotifySeverity::Info,
                "Restart required",
                format!("Restart needed for: {}", restart_fields.join(", ")),
            );
        }

        self.reload_discord_worker();
        self.schedule_all_pane_renders();

        // A changed Calibre path invalidates the cached book list;
        // reload every live (and parked) library from the new path.
        if self.config.raw.calibre.library_path != old_library_path {
            self.last_calibre_books = Vec::new();
            self.invalidate_covers();
            let pane_ids: Vec<PaneId> = self
                .layout
                .iter()
                .into_iter()
                .filter(|p| p.library().is_some())
                .map(|p| p.id)
                .collect();
            if pane_ids.is_empty() {
                // Invalidate any in-flight query so its completion
                // cannot resurrect books from the old path.
                self.library_reload_seq += 1;
                self.library_applied_seq = self.library_reload_seq;
            }
            for pid in pane_ids {
                self.reload_library_in_pane(pid);
            }
            for state in self.parked_libraries.values_mut() {
                state.loading = !self.config.raw.calibre.library_path.trim().is_empty();
            }
        }
        Ok(())
    }

    pub fn open_path_in_active_pane(&mut self, raw_path: &Path) -> Result<BufferId> {
        self.open_path_in_slot(raw_path, self.active_slot)
    }

    fn canonicalize_open_path(raw_path: &Path) -> Result<PathBuf> {
        let expanded = expand_tilde(raw_path);
        let abs = if expanded.is_absolute() {
            expanded
        } else {
            std::env::current_dir()?.join(expanded)
        };
        std::fs::canonicalize(&abs).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                LeafError::FileNotFound(abs.clone())
            } else {
                LeafError::Io(e)
            }
        })
    }

    pub fn open_path_in_slot(&mut self, raw_path: &Path, slot: SplitSlot) -> Result<BufferId> {
        let canonical = Self::canonicalize_open_path(raw_path)?;
        let pane_id = self.layout.active_pane(slot).id;
        self.pending_open_by_pane.remove(&pane_id);

        if let Some(existing_id) = self.buffers.find_by_canonical_path(&canonical) {
            return Ok(self.attach_existing_buffer_in_slot(&canonical, existing_id, slot));
        }
        let (doc, snapshot) = open_mupdf_document(&canonical, &self.config.raw.epub)?;
        Ok(self.attach_snapshot_in_slot(canonical, snapshot, Some(doc), slot))
    }

    /// Open a document asynchronously on the worker pool (returns `Ok(Some(id))`
    /// immediately if already loaded, or `Ok(None)` when queued). EPUBs run on
    /// Worker 0 and reuse the pre-laid-out handle so only a single layout pass runs.
    pub fn open_path_async_in_slot(
        &mut self,
        raw_path: &Path,
        slot: SplitSlot,
    ) -> Result<Option<BufferId>> {
        self.open_path_async_in_slot_with_jump(raw_path, slot, None)
    }

    fn open_path_async_in_slot_with_jump(
        &mut self,
        raw_path: &Path,
        slot: SplitSlot,
        jump_origin: Option<JumpTarget>,
    ) -> Result<Option<BufferId>> {
        let canonical = Self::canonicalize_open_path(raw_path)?;
        let pane_id = self.layout.active_pane(slot).id;
        if let Some(existing_id) = self.buffers.find_by_canonical_path(&canonical) {
            self.pending_open_by_pane.remove(&pane_id);
            let bid = self.attach_existing_buffer_in_slot(&canonical, existing_id, slot);
            if let Some(origin) = jump_origin {
                self.layout.active_pane_mut(slot).jumplist.push(origin);
            }
            return Ok(Some(bid));
        }

        let format = DocFormat::detect(&canonical)?;
        self.pending_open_seq = self.pending_open_seq.wrapping_add(1);
        let req_seq = self.pending_open_seq;
        self.pending_open_by_pane
            .insert(pane_id, (req_seq, canonical.clone(), jump_origin));
        self.pool.mailbox().enqueue_open_document(OpenDocumentJob {
            slot,
            pane_id,
            path: canonical,
            format,
            request_seq: req_seq,
        });
        Ok(None)
    }

    fn attach_existing_buffer_in_slot(
        &mut self,
        canonical: &Path,
        existing_id: BufferId,
        slot: SplitSlot,
    ) -> BufferId {
        let pid = self.layout.active_pane(slot).id;
        self.pending_open_by_pane.remove(&pid);
        self.buffers.touch_mru(existing_id);
        let sibling_state = self
            .layout
            .iter()
            .into_iter()
            .find(|p| p.buffer_id == Some(existing_id))
            .map(|p| (p.anchor, p.active_page, p.overrides));
        self.finish_attach_buffer_in_slot(canonical, existing_id, sibling_state, slot)
    }

    fn attach_snapshot_in_slot(
        &mut self,
        canonical: PathBuf,
        snapshot: DocumentMetadataSnapshot,
        main_doc: Option<mupdf::Document>,
        slot: SplitSlot,
    ) -> BufferId {
        let id = self.buffers.insert_or_replace(canonical.clone(), snapshot);
        if let Some(buf) = self.buffers.get(id) {
            let epoch = buf.reload_epoch.0;
            let version = buf.version();
            if let Some(doc) = main_doc {
                self.main_docs.insert(version, doc);
            }
            self.main_docs
                .retain(|v, _| v.buffer_id != id || v.epoch.0 == epoch);
            self.pool.mailbox().set_buffer_epoch(id, epoch);
            let generation = buffer_generation(id);
            let format = buf.format;
            let path = buf.path.clone();
            let unmeasured_pages: Vec<usize> = buf
                .page_sizes
                .iter()
                .enumerate()
                .filter(|(_, sz)| !sz.measured)
                .map(|(lp, _)| lp)
                .collect();
            let mut measure_jobs = Vec::new();
            for logical_page in self.capped_measure_pages(id, &unmeasured_pages) {
                measure_jobs.push(MeasurePageJob {
                    buffer_id: id,
                    generation,
                    reload_epoch: epoch,
                    path: path.clone(),
                    format,
                    logical_page,
                    mupdf_page_idx: buf.mupdf_page_index(logical_page),
                });
            }
            // Same gate the lazy path uses, so the immediately
            // following render scheduling doesn't duplicate jobs.
            if let Ok(mut req) = self.measure_requested.lock() {
                for job in &measure_jobs {
                    req.insert(crate::buffer::PageKey::new(
                        crate::buffer::BufferVersion::new(
                            job.buffer_id,
                            crate::buffer::ReloadEpoch(job.reload_epoch),
                        ),
                        job.logical_page as u32,
                    ));
                }
            }
            self.pool.mailbox().enqueue_measure_jobs(measure_jobs);
        }
        self.finish_attach_buffer_in_slot(&canonical, id, None, slot)
    }

    /// Switch the slot pane to the welcome screen (empty content):
    /// parks any library state and drops document transient state.
    pub fn show_welcome_in_slot(&mut self, slot: SplitSlot) {
        self.persist_pane_doc_state(slot);
        self.park_pane_library(slot);
        // Cancel any in-flight async open for this pane so a late
        // completion can't overwrite the welcome screen.
        let pid = self.layout.active_pane(slot).id;
        self.pending_open_by_pane.remove(&pid);
        self.clear_pointer_drag_state();
        {
            let pane = self.layout.active_pane_mut(slot);
            pane.set_empty();
            pane.anchor = ScrollAnchor::default();
            pane.active_page = 0;
            pane.overrides = Default::default();
            pane.just_jumped = true;
        }
        if slot == self.active_slot {
            self.clear_search();
            self.selection = None;
            self.visual = None;
            self.float = None;
            self.hovered_link = None;
            self.sync_mode_for_active_pane();
            self.sync_discord_immediate();
        }
        self.schedule_renders_for_slot(slot);
    }

    /// Park the slot pane's library state (if any) before its
    /// content is replaced by a document.
    pub(super) fn park_pane_library(&mut self, slot: SplitSlot) {
        let pane_id = self.layout.active_pane(slot).id;
        if let Some(state) = self.layout.active_pane_mut(slot).take_library() {
            self.parked_libraries.insert(pane_id, state);
        }
    }

    fn finish_attach_buffer_in_slot(
        &mut self,
        canonical: &Path,
        buffer_id: BufferId,
        cloned_state: Option<(ScrollAnchor, u32, WindowOverrides)>,
        slot: SplitSlot,
    ) -> BufferId {
        let restored_state = if cloned_state.is_none() {
            self.saved_docs.get(canonical).map(|saved| {
                let mut overrides = saved.overrides;
                overrides.zoom_mode = Some(saved.zoom_mode);
                let max_p = self
                    .buffers
                    .get(buffer_id)
                    .map(|b| b.page_count().saturating_sub(1) as u32)
                    .unwrap_or(0);
                let pg = saved.page.min(max_p);
                (
                    ScrollAnchor {
                        anchor_page: pg,
                        norm_y: saved.norm_y.clamp(0.0, 1.0),
                        norm_x: saved.norm_x.clamp(0.0, 1.0),
                    },
                    pg,
                    overrides,
                )
            })
        } else {
            None
        };

        let base_view = self.config.view_settings_for_path(Some(canonical));
        let prev_bid = self.layout.active_pane(slot).buffer_id;
        self.park_pane_library(slot);
        let pane = self.layout.active_pane_mut(slot);
        pane.set_document(buffer_id);
        pane.base_view = base_view;
        if let Some((anchor, active_page, overrides)) = cloned_state.or(restored_state) {
            pane.anchor = anchor;
            pane.active_page = active_page;
            pane.overrides = overrides;
        } else {
            pane.anchor = ScrollAnchor::default();
            pane.active_page = 0;
            // Fresh attach from Welcome/Library: keep the pane's
            // existing overrides (toggles made on the pseudo-buffer
            // apply to the document about to open). A doc->doc
            // switch still resets.
            if prev_bid.is_some() {
                pane.overrides = Default::default();
            }
        }
        pane.just_jumped = true;
        pane.stop_smooth_scroll();
        let recorded_page = pane.active_page;
        if slot == self.active_slot && prev_bid != Some(buffer_id) {
            // hits belong to the previous buffer; invalidate the
            // search (generation bump drops in-flight batches). The
            // mouse selection does too (it would yank invisible text).
            self.clear_search();
            self.selection = None;
            self.hovered_link = None;
        }
        if slot == self.active_slot
            && let Some(z) = self.config.zen_override_for_path(Some(canonical))
        {
            self.zen_mode = z;
        }

        if let Some(buf) = self.buffers.get(buffer_id) {
            if let Some(w) = &self.watcher {
                w.watch(&buf.path);
            }
            let entry = RecentFileEntry {
                path: buf.path.clone(),
                title: buf.title.clone(),
                page: recorded_page,
                format: buf.format.as_str().to_owned(),
            };
            self.record_recent_entry(entry);
        }

        self.persist_pane_doc_state(slot);
        if slot == self.active_slot {
            self.after_pane_switch();
        }
        self.prune_inactive_main_docs();
        self.schedule_all_pane_renders();
        buffer_id
    }

    fn record_recent_entry(&mut self, entry: RecentFileEntry) {
        self.recent_files.retain(|r| r.path != entry.path);
        self.recent_files.insert(0, entry);
        if self.recent_files.len() > 100 {
            self.recent_files.truncate(100);
        }
    }

    /// Invalidate cached covers/failures and bump the cover
    /// generation so in-flight pre-reload cover jobs cannot insert
    /// stale rasters or re-mark failures after a reload.
    pub fn invalidate_covers(&mut self) {
        self.cover_gen += 1;
        self.cover_cache.clear_all();
    }

    pub fn pane_has_pending_open(&self, pane_id: PaneId) -> bool {
        self.pending_open_by_pane.contains_key(&pane_id)
    }

    /// Apply one worker event; returns every effect it produced:
    /// tile evictions (lockstep GPU drops) plus any queued toasts.
    /// This is the single delivery channel — the UI never polls
    /// engine state to discover worker-originated notifications.
    pub fn handle_worker_event(&mut self, event: WorkerEvent) -> Vec<EngineEffect> {
        let evictions = self.handle_worker_event_inner(event);
        let mut effects: Vec<EngineEffect> = Vec::new();
        if !evictions.is_empty() {
            effects.push(EngineEffect::TileEvicted(evictions));
        }
        effects.extend(self.drain_pending_effects());
        effects
    }

    fn handle_worker_event_inner(&mut self, event: WorkerEvent) -> Vec<TileId> {
        match event {
            WorkerEvent::TileRendered {
                pane_id: _,
                tile_id,
                width,
                height,
                rgba,
            } => {
                // buffers.get on a stale slotmap id returns None, so
                // generation needs no separate check.
                let valid = self
                    .buffers
                    .get(tile_id.buffer_id)
                    .is_some_and(|b| b.reload_epoch.0 == tile_id.reload_epoch);
                if !valid {
                    return Vec::new();
                }
                // Drop rasters rendered against a stale page aspect
                // (in-flight when PageMeasured corrected the size):
                // the same TileId would otherwise keep the distortion.
                // 5% + min-size gate: legitimate rasters quantize the
                // aspect by a few % at small sizes; only gross (seed-
                // aspect) mismatches on real tiles are dropped.
                let aspect_stale = width.min(height) >= 32
                    && self
                        .buffers
                        .get(tile_id.buffer_id)
                        .and_then(|b| b.page_sizes.get(tile_id.page_idx as usize))
                        .is_some_and(|sz| {
                            let page_aspect = sz.width / sz.height.max(1.0);
                            let tile_aspect = width as f32 / (height as f32).max(1.0);
                            page_aspect > 0.0
                                && (tile_aspect - page_aspect).abs() / page_aspect > 0.05
                        });
                if aspect_stale {
                    // The app already GPU-uploaded this raster (it
                    // enqueues before the engine sees the event):
                    // queue its eviction or the texture leaks.
                    // Stamp the failed-tile suppression ONLY while the
                    // page is still unmeasured: a PageMeasured clears
                    // it when it lands. If measurement already landed
                    // (the common race — cheap measure beats slow
                    // raster), the re-render below uses the corrected
                    // size, so suppressing it would strand a blank
                    // page until the next user input.
                    self.tiles.note_external_upload(tile_id);
                    let unmeasured = self
                        .buffers
                        .get(tile_id.buffer_id)
                        .and_then(|b| b.page_sizes.get(tile_id.page_idx as usize))
                        .is_some_and(|sz| !sz.measured);
                    if unmeasured {
                        self.failed_tiles.insert(tile_id, Instant::now());
                    }
                    for pane in self.layout.iter() {
                        if pane.buffer_id == Some(tile_id.buffer_id) {
                            self.schedule_renders_for_pane(pane);
                        }
                    }
                    return self.tiles.take_evictions();
                }
                self.failed_tiles.remove(&tile_id);
                self.tiles.insert(tile_id, width, height, rgba);
                self.tiles.evict_older_epochs_for_page(
                    tile_id.buffer_id,
                    tile_id.page_idx,
                    tile_id.reload_epoch,
                );
                self.tiles.take_evictions()
            }
            WorkerEvent::PageMeasured {
                buffer_id,
                generation,
                reload_epoch,
                page_idx,
                size,
            } => {
                // A failed probe reports the unmeasured default: never
                // overwrite the seed with it, but do clear the
                // requested key so a later render pass retries.
                let page_key = crate::buffer::PageKey::new(
                    crate::buffer::BufferVersion::new(
                        buffer_id,
                        crate::buffer::ReloadEpoch(reload_epoch),
                    ),
                    page_idx as u32,
                );
                if !size.measured {
                    if let Ok(mut req) = self.measure_requested.lock() {
                        req.remove(&page_key);
                    }
                    if self.failed_measures.len() > 8192 {
                        self.failed_measures.clear();
                    }
                    self.failed_measures.insert(page_key, Instant::now());
                    return Vec::new();
                }
                self.failed_measures.remove(&page_key);
                if let Ok(mut req) = self.measure_requested.lock() {
                    req.remove(&page_key);
                }
                self.failed_tiles
                    .retain(|t, _| !(t.buffer_id == buffer_id && t.page_idx == page_idx as u32));
                let mut size_changed = false;
                let mut aspect_changed = false;
                if let Some(buf) = self.buffers.get_mut(buffer_id)
                    && buffer_generation(buf.id) == generation
                    && buf.reload_epoch.0 == reload_epoch
                    && let Some(slot) = buf.page_sizes.get_mut(page_idx)
                {
                    size_changed = slot.width != size.width || slot.height != size.height;
                    let old_aspect = slot.width / slot.height.max(1.0);
                    let new_aspect = size.width / size.height.max(1.0);
                    aspect_changed =
                        old_aspect > 0.0 && (new_aspect - old_aspect).abs() / old_aspect > 0.02;
                    *slot = size;
                    if size_changed {
                        buf.sizes_version = crate::buffer::next_sizes_version();
                    }
                }
                if aspect_changed {
                    // Cached rasters were resampled to the old aspect:
                    // the same TileId would keep the distortion forever.
                    self.tiles.evict_page(buffer_id, page_idx as u32);
                }
                if size_changed {
                    // T2: only panes showing this buffer need re-render.
                    // A buffer in no pane needs nothing scheduled at all
                    for pane in self.layout.iter() {
                        if pane.buffer_id == Some(buffer_id) {
                            self.schedule_renders_for_pane(pane);
                        }
                    }
                }
                self.tiles.take_evictions()
            }
            WorkerEvent::RenderFailed {
                pane_id: _,
                tile_id,
                error,
            } => {
                tracing::warn!(?tile_id, %error, "worker failed to rasterize page");
                if self.failed_tiles.len() > 8192 {
                    self.failed_tiles.clear();
                }
                self.failed_tiles.insert(tile_id, Instant::now());
                Vec::new()
            }
            WorkerEvent::SearchProgress {
                buffer_id,
                search_gen,
                reload_epoch,
                scanned_pages,
                total_pages,
                new_hits,
                done,
            } => {
                if search_gen != self.search.generation {
                    return Vec::new();
                }
                // Batches streamed by a pre-reload scan must never mix
                // into post-reload hits (positions refer to old content).
                if self
                    .buffers
                    .get(buffer_id)
                    .is_some_and(|b| b.reload_epoch.0 != reload_epoch)
                {
                    return Vec::new();
                }
                if self.search.buffer_id != Some(buffer_id) {
                    return Vec::new();
                }
                // Monotonic within a generation: the panic-path
                // synthetic event reports 0 and must not regress M/N.
                self.search.scanned_pages = scanned_pages.max(self.search.scanned_pages);
                self.search.total_pages = total_pages;
                self.search.done = done;
                let had_new_hits = !new_hits.is_empty();
                let hits_before = self.search.hits.len();
                self.search.append_streamed_hits(new_hits, done);
                if self.active_pane().buffer_id == Some(buffer_id) {
                    let (cur_p, cur_y, cur_x) = {
                        let pane = self.active_pane();
                        let (px, py) = self.page_norm_for_anchor(self.active_slot);
                        (pane.anchor.anchor_page, py, px)
                    };
                    if self.search.pending_jump {
                        let forward = !self.search.backward;
                        let ready = if forward {
                            done || self.search.hits.iter().any(|h| {
                                h.page_idx > cur_p
                                    || (h.page_idx == cur_p
                                        && (h.norm_y > cur_y
                                            || ((h.norm_y - cur_y).abs() <= 2e-3
                                                && h.norm_x >= cur_x)))
                            })
                        } else {
                            done || (scanned_pages > cur_p
                                && self
                                    .search
                                    .hits
                                    .iter()
                                    .any(|h| (h.page_idx, h.norm_y) < (cur_p, cur_y)))
                        };
                        if ready {
                            let wrap = self.config.raw.search.wrap;
                            if let Some((idx, _wrapped)) = self
                                .search
                                .step_relative_with_wrap(cur_p, cur_y, cur_x, forward, wrap)
                                && let Some(hit) = self.search.hits.get(idx).cloned()
                            {
                                self.jump_to_page_xy(
                                    self.active_slot,
                                    hit.page_idx,
                                    hit.norm_x,
                                    hit.norm_y,
                                    true,
                                );
                                self.search.pending_jump = false;
                            } else if done {
                                self.search.pending_jump = false;
                            }
                        }
                    } else if had_new_hits && self.search.active_hit.is_none() {
                        let _ = self.search.step_relative_with_wrap(
                            cur_p,
                            cur_y,
                            cur_x,
                            !self.search.backward,
                            self.config.raw.search.wrap,
                        );
                    }
                }
                // Q15: only clone the hits snapshot when a Search picker
                // is actually open, and even then only on `done` or when
                let refresh_picker = done || hits_before / 256 != self.search.hits.len() / 256;
                if refresh_picker && self.picker.as_ref().is_some_and(|p| p.source.is_search()) {
                    let header_note = self.search_picker_header_note();
                    let hits_snapshot = self.search.hits.clone();
                    if let Some(picker) = &mut self.picker {
                        picker.refresh_search_results(&hits_snapshot, header_note);
                    }
                }
                Vec::new()
            }
            WorkerEvent::SignalQuit => Vec::new(),
            WorkerEvent::FileChangedOnDisk(path) => {
                if let Some(bid) = self.buffers.find_by_canonical_path(&path)
                    && let Some(buf) = self.buffers.get(bid)
                {
                    self.pool.mailbox().enqueue_verify_reload(VerifyReloadJob {
                        buffer_id: bid,
                        generation: buffer_generation(bid),
                        expected_epoch: buf.reload_epoch.0,
                        seq: 0, // assigned by the mailbox at enqueue
                        path: buf.path.clone(),
                        format: buf.format,
                    });
                }
                Vec::new()
            }
            WorkerEvent::ReloadVerified {
                buffer_id,
                generation,
                expected_epoch,
                seq,
                snapshot,
            } => {
                // A newer verify (queued or in flight on another worker)
                // supersedes this snapshot: applying ours first would
                // bump the epoch and get the newer one rejected as
                // stale, sticking the buffer on old content.
                let newer_pending = self.pool.mailbox().has_newer_reload(buffer_id, seq);
                self.pool.mailbox().finish_reload(buffer_id, seq);
                if newer_pending {
                    return Vec::new();
                }
                let matches = self.buffers.get(buffer_id).is_some_and(|b| {
                    buffer_generation(b.id) == generation && b.reload_epoch.0 == expected_epoch
                });
                if !matches {
                    return Vec::new();
                }
                if let Some(new_epoch) = self.buffers.apply_reload_snapshot(buffer_id, snapshot) {
                    self.finish_buffer_reload(buffer_id, new_epoch, 0);
                }
                self.tiles.take_evictions()
            }
            WorkerEvent::DocumentOpened {
                slot,
                pane_id,
                path,
                request_seq,
                result,
            } => {
                let matches = self
                    .pending_open_by_pane
                    .get(&pane_id)
                    .is_some_and(|(seq, _, _)| *seq == request_seq);
                if !matches {
                    return Vec::new();
                }
                let (_, _, jump_origin) = self
                    .pending_open_by_pane
                    .remove(&pane_id)
                    .expect("checked pending open");
                let target_slot = self.slot_for_pane_id(pane_id).unwrap_or(slot);
                match result {
                    Ok(snapshot) => {
                        self.attach_snapshot_in_slot(path, snapshot, None, target_slot);
                        if let Some(origin) = jump_origin {
                            self.layout
                                .active_pane_mut(target_slot)
                                .jumplist
                                .push(origin);
                        }
                    }
                    Err(err) => {
                        self.push_toast(NotifySeverity::Error, "Open failed", err);
                    }
                }
                self.tiles.take_evictions()
            }
            WorkerEvent::PipeFinished {
                seq,
                name,
                title,
                output_mode,
                source_page,
                stdout_text,
                error_msg,
                temp_crop: _,
            } => {
                // Out-of-order completions: an older pipe finishing
                // after a newer one must not clear the newer pipe's
                // status or overwrite its result card.
                if seq != 0 && seq <= self.pipe_finished_seq {
                    return Vec::new();
                }
                if seq != 0 {
                    self.pipe_finished_seq = self.pipe_finished_seq.max(seq);
                }
                if self
                    .active_pipe
                    .as_ref()
                    .is_some_and(|(an, aseq)| *aseq == seq && *an == name)
                {
                    self.active_pipe = None;
                }
                if self
                    .active_pipe
                    .as_ref()
                    .is_some_and(|(_, aseq)| seq < *aseq)
                {
                    return Vec::new();
                }
                if let Some(err) = error_msg {
                    self.push_toast(NotifySeverity::Error, title, err);
                } else if let Some(stdout) = stdout_text {
                    match output_mode.as_str() {
                        "toast" => {
                            let summary: String =
                                stdout.lines().take(3).collect::<Vec<_>>().join(" ");
                            self.push_toast(NotifySeverity::Ok, title, summary);
                        }
                        "clipboard" | "replace" => {
                            self.record_yank(stdout.clone());
                            self.push_toast(
                                NotifySeverity::Ok,
                                title,
                                "Output copied to Yank Ring",
                            );
                        }
                        _ => {
                            let pane = self.active_pane();
                            let (vw, vh) = pane.last_viewport;
                            let lines: Vec<String> = stdout.lines().map(str::to_owned).collect();
                            self.float = Some(FloatSurfaceState {
                                pane_id: pane.id,
                                tier: FloatTier::Tier3Focused,
                                anchor_pane_rect: [vw * 0.5 - 240.0, vh * 0.2, 480.0, 20.0],
                                preferred_w: self.config.raw.floats.pipe_width,
                                preferred_h: 360.0,
                                hover_seq: self.hover_grace_seq,
                                pointer_over_link: false,
                                pointer_over_card: false,
                                payload: FloatPayload::PipeOutput {
                                    title,
                                    source_page,
                                    lines,
                                    scroll_line: 0,
                                    full_text: stdout,
                                },
                            });
                        }
                    }
                }
                Vec::new()
            }
            WorkerEvent::LibraryLoaded {
                pane_id,
                seq,
                calibre_books,
                error,
            } => {
                // Concurrent reloads may finish out of order: only the
                // newest snapshot applies.
                if seq < self.library_applied_seq {
                    return Vec::new();
                }
                self.library_applied_seq = seq;
                if let Some(err) = error {
                    // Transient query failure (locked db, flaky fs):
                    // keep the previously loaded books instead of
                    // wiping every Calibre section for the session.
                    self.push_toast(NotifySeverity::Warn, "Calibre query warning", err);
                    for pane in self.layout.iter_mut() {
                        if let Some(lib) = pane.library_mut() {
                            lib.loading = false;
                        }
                    }
                    for state in self.parked_libraries.values_mut() {
                        state.loading = false;
                    }
                    return Vec::new();
                }
                self.last_calibre_books = calibre_books;
                // Reload invalidates in-memory covers + failures: a
                // replaced cover.jpg must not serve the stale raster.
                self.invalidate_covers();
                let (items, sections) = build_library_items_and_sections(
                    self.last_calibre_books.clone(),
                    &self.saved_docs,
                    &self.analytics,
                );
                for pane in self.layout.iter_mut() {
                    if let Some(lib) = pane.library_mut() {
                        lib.set_data(items.clone(), sections.clone());
                    }
                }
                for state in self.parked_libraries.values_mut() {
                    state.set_data(items.clone(), sections.clone());
                }
                self.request_visible_covers_for_pane_id(pane_id);
                Vec::new()
            }
            WorkerEvent::CoverReady {
                generation,
                item_key,
                width,
                height,
                rgba,
            } => {
                if generation != self.cover_gen {
                    return Vec::new();
                }
                let _evicted = self.cover_cache.insert(
                    item_key,
                    CachedCover {
                        width,
                        height,
                        rgba,
                    },
                );
                Vec::new()
            }
            WorkerEvent::CoverFailed {
                generation,
                item_key,
            } => {
                if generation == self.cover_gen {
                    self.cover_cache.mark_failed(&item_key);
                }
                Vec::new()
            }
            WorkerEvent::ImageCopied {
                pane_id,
                version,
                result,
            } => {
                let current_version = self
                    .layout
                    .pane_by_id(pane_id)
                    .and_then(|p| p.buffer_id)
                    .and_then(|bid| self.buffers.get(bid))
                    .map(|b| b.version());
                if current_version != Some(version) {
                    self.push_toast(
                        NotifySeverity::Warn,
                        "Image copy failed",
                        "Document changed since the hint was shown",
                    );
                    return Vec::new();
                }
                match result {
                    Ok((rgba, width, height)) => {
                        self.push_toast(
                            NotifySeverity::Ok,
                            "Image copied",
                            "PNG image on clipboard",
                        );
                        self.pending_effects
                            .push(EngineEffect::CopyImageToClipboard {
                                rgba,
                                width,
                                height,
                            });
                        Vec::new()
                    }
                    Err(err) => {
                        self.push_toast(NotifySeverity::Warn, "Image copy failed", err);
                        Vec::new()
                    }
                }
            }
            WorkerEvent::DictImportFinished { results } => {
                self.dict_reader = DictReader::open_readonly(&self.xdg.dicts_db());
                for res in results {
                    match res {
                        Ok(summary) => {
                            self.push_toast(
                                NotifySeverity::Ok,
                                "Dictionary imported",
                                format!(
                                    "Imported \"{}\" ({} entries)",
                                    summary.title, summary.entry_count
                                ),
                            );
                        }
                        Err(err) => {
                            self.push_toast(NotifySeverity::Error, "Dict import failed", err);
                        }
                    }
                }
                Vec::new()
            }
        }
    }

    /// Cap attach/reload measurement fan-out: the first 128 unmeasured
    /// pages plus a window around every pane anchor showing the buffer.
    /// (Enqueueing a job per page for a 100k-page PDF at open is pure
    /// waste; remaining pages measure when approached... they are
    /// covered by the anchor window as the reader moves.)
    fn capped_measure_pages(&self, buffer_id: BufferId, pages: &[usize]) -> Vec<usize> {
        let anchors: Vec<u32> = self
            .layout
            .iter()
            .iter()
            .filter(|p| p.buffer_id == Some(buffer_id))
            .map(|p| p.anchor.anchor_page)
            .collect();
        pages
            .iter()
            .enumerate()
            .filter(|(i, p)| {
                *i < 128 || anchors.iter().any(|a| (**p as i64 - *a as i64).abs() <= 16)
            })
            .map(|(_, p)| *p)
            .collect()
    }

    pub fn finish_buffer_reload(
        &mut self,
        buffer_id: BufferId,
        new_epoch: u64,
        old_page_count: usize,
    ) {
        let Some(buf) = self.buffers.get(buffer_id) else {
            return;
        };
        let page_count = buf.page_count().max(1);
        let generation = buffer_generation(buf.id);
        let path = buf.path.clone();
        let format = buf.format;
        let unmeasured: Vec<(usize, usize)> = buf
            .page_sizes
            .iter()
            .enumerate()
            .filter(|&(_, sz)| !sz.measured)
            .map(|(lp, _)| (lp, buf.mupdf_page_index(lp)))
            .collect();

        self.pool.mailbox().set_buffer_epoch(buffer_id, new_epoch);
        if let Ok(mut req) = self.measure_requested.lock() {
            req.retain(|key| {
                key.version.buffer_id != buffer_id || key.version.epoch.0 == new_epoch
            });
        }
        self.failed_measures.retain(|key, _| {
            key.version.buffer_id != buffer_id || key.version.epoch.0 == new_epoch
        });
        // NOTE: stale-epoch tiles are deliberately NOT bulk-evicted here —
        // they are the zero-flicker fallback until their new-epoch
        self.text_cache.retain(|key, _| {
            key.version.buffer_id != buffer_id || key.version.epoch.0 == new_epoch
        });
        self.image_cache.retain(|key, _| {
            key.version.buffer_id != buffer_id || key.version.epoch.0 == new_epoch
        });
        self.link_cache.retain(|key, _| {
            key.version.buffer_id != buffer_id || key.version.epoch.0 == new_epoch
        });
        self.main_docs
            .retain(|v, _| v.buffer_id != buffer_id || v.epoch.0 == new_epoch);
        self.prune_inactive_main_docs();
        if self
            .selection
            .as_ref()
            .is_some_and(|s| s.version.buffer_id == buffer_id && s.version.epoch.0 != new_epoch)
        {
            self.selection = None;
        }
        // Visual/hints carry no epoch of their own: drop them on
        // reload so stale indices/rects can't act on new content.
        if self
            .visual
            .as_ref()
            .is_some_and(|v| v.buffer_id == buffer_id)
        {
            self.visual = None;
            if self.mode == InputMode::Visual {
                self.mode = InputMode::Normal;
            }
        }
        if self.link_hints.as_ref().is_some_and(|h| {
            h.items
                .first()
                .is_some_and(|i| i.version.buffer_id == buffer_id && i.version.epoch.0 != new_epoch)
        }) {
            self.link_hints = None;
            if self.mode == InputMode::LinkHints {
                self.mode = InputMode::Normal;
            }
        }
        if self.float.as_ref().is_some_and(|f| {
            matches!(f.payload, FloatPayload::Dictionary { .. })
                && self.layout.pane_by_id(f.pane_id).and_then(|p| p.buffer_id) == Some(buffer_id)
        }) {
            self.float = None;
        }
        if self
            .last_dict_scan
            .as_ref()
            .is_some_and(|(bid, _, _)| *bid == buffer_id)
        {
            self.last_dict_scan = None;
        }
        self.hovered_link = None;
        if self.active_pane().buffer_id == Some(buffer_id)
            || self.search.buffer_id == Some(buffer_id)
        {
            // Hits/rects are epoch-specific: clear when the reloaded
            // buffer is the one being searched, whichever pane is
            // active (in-flight batches also die on the epoch check).
            self.clear_search();
        }

        // Per-pane proportional reflow targets, computed in PAGE
        // space (anchor fractions are row-relative; dual-spread
        // anchors would otherwise double-apply slot offsets).
        let mut reflow_targets: std::collections::HashMap<PaneId, (u32, f32, f32)> =
            std::collections::HashMap::new();
        if old_page_count > 0 {
            let pane_ids: Vec<PaneId> = self
                .layout
                .iter()
                .iter()
                .filter(|p| p.buffer_id == Some(buffer_id))
                .map(|p| p.id)
                .collect();
            for pid in pane_ids {
                let Some(slot) = self.slot_for_pane_id(pid) else {
                    continue;
                };
                let pane = self.layout.active_pane(slot);
                let (page_x, page_y) = self.page_norm_for_anchor(slot);
                let frac = (pane.anchor.anchor_page as f32 + page_y) / old_page_count as f32;
                let f = frac.clamp(0.0, 0.9999) * page_count as f32;
                let target_p = (f.floor() as usize).min(page_count - 1) as u32;
                let (row_x, row_y) =
                    self.row_norm_for_page(slot, target_p, page_x, f.fract().clamp(0.0, 1.0));
                reflow_targets.insert(pid, (target_p, row_x, row_y));
            }
        }
        for pane in self.layout.iter_mut() {
            if pane.buffer_id == Some(buffer_id) {
                if let Some(&(target_p, row_x, row_y)) = reflow_targets.get(&pane.id) {
                    pane.active_page = target_p;
                    pane.anchor = ScrollAnchor {
                        anchor_page: target_p,
                        norm_y: row_y,
                        norm_x: row_x,
                    };
                    pane.just_jumped = true;
                } else {
                    let max_p = (page_count - 1) as u32;
                    pane.active_page = pane.active_page.min(max_p);
                    pane.anchor.anchor_page = pane.anchor.anchor_page.min(max_p);
                }
            }
        }

        if !unmeasured.is_empty() {
            let keep: std::collections::HashSet<usize> = self
                .capped_measure_pages(
                    buffer_id,
                    &unmeasured.iter().map(|(lp, _)| *lp).collect::<Vec<_>>(),
                )
                .into_iter()
                .collect();
            let jobs: Vec<MeasurePageJob> = unmeasured
                .into_iter()
                .filter(|(lp, _)| keep.contains(lp))
                .map(|(lp, mu)| MeasurePageJob {
                    buffer_id,
                    generation,
                    reload_epoch: new_epoch,
                    path: path.clone(),
                    format,
                    logical_page: lp,
                    mupdf_page_idx: mu,
                })
                .collect();
            if let Ok(mut req) = self.measure_requested.lock() {
                for job in &jobs {
                    req.insert(crate::buffer::PageKey::new(
                        crate::buffer::BufferVersion::new(
                            job.buffer_id,
                            crate::buffer::ReloadEpoch(job.reload_epoch),
                        ),
                        job.logical_page as u32,
                    ));
                }
            }
            self.pool.mailbox().enqueue_measure_jobs(jobs);
        }
        self.schedule_all_pane_renders();
        self.refresh_selection_or_search_flag();
    }

    pub fn reflow_open_epubs(&mut self) {
        self.pool.update_epub_config(self.config.raw.epub.clone());
        let epub_cfg = self.config.raw.epub.clone();
        let all_ids = self.buffers.mru_ids().to_vec();
        for bid in all_ids {
            let Some(buf) = self.buffers.get(bid) else {
                continue;
            };
            if buf.format != DocFormat::Epub {
                continue;
            }
            let path = buf.path.clone();
            let old_count = buf.page_count().max(1);

            match open_mupdf_document(&path, &epub_cfg) {
                Ok((doc, snapshot)) => {
                    if let Some(new_epoch) = self.buffers.apply_reload_snapshot(bid, snapshot) {
                        self.main_docs.insert(
                            crate::buffer::BufferVersion::new(
                                bid,
                                crate::buffer::ReloadEpoch(new_epoch),
                            ),
                            doc,
                        );
                        self.finish_buffer_reload(bid, new_epoch, old_count);
                    }
                }
                Err(err) => {
                    self.push_toast(NotifySeverity::Error, "EPUB reflow failed", err.to_string());
                }
            }
        }
    }

    pub fn persist_pane_doc_state(&mut self, slot: SplitSlot) {
        let pane = self.layout.active_pane(slot);
        let Some(bid) = pane.buffer_id else {
            return;
        };
        let Some(buf) = self.buffers.get(bid) else {
            return;
        };
        let eff = pane.effective_view();
        let saved = SavedDocState {
            canonical_path: buf.path.clone(),
            title: buf.title.clone(),
            format: buf.format.as_str().to_owned(),
            page: pane.anchor.anchor_page,
            norm_y: pane.anchor.norm_y,
            norm_x: pane.anchor.norm_x,
            zoom_mode: eff.zoom_mode,
            overrides: pane.overrides,
            last_opened: now_unix_secs(),
            total_pages: buf.page_count() as u32,
            pace_samples: self.analytics.pace_samples_for(&buf.path).to_vec(),
        };
        self.saved_docs.insert(buf.path.clone(), saved.clone());
        if let Some(store) = &self.store {
            store.save_doc_debounced(saved);
        }
    }

    pub fn shutdown_flush(&mut self) {
        // Q8/persist every pane's position (paged turns in a
        // non-active pane included) before flushing the store.
        let slots: Vec<SplitSlot> = match &self.layout {
            SplitLayout::Single(_) => vec![SplitSlot::Primary],
            SplitLayout::Dual { .. } => vec![SplitSlot::Primary, SplitSlot::Secondary],
        };
        // Same-buffer dual: both panes persist to the same store key, so
        // persist only the active slot to preserve whichever pane was last read.
        let (primary_buf, secondary_buf) = match &self.layout {
            SplitLayout::Single(p) => (p.buffer_id, None),
            SplitLayout::Dual {
                primary, secondary, ..
            } => (primary.buffer_id, secondary.buffer_id),
        };
        let same_buffer_dual = primary_buf.is_some() && primary_buf == secondary_buf;
        for slot in slots {
            if same_buffer_dual && slot != self.active_slot {
                continue;
            }
            self.persist_pane_doc_state(slot);
        }
        self.analytics
            .flush_on_shutdown_at(Instant::now(), now_unix_secs(), self.store.as_ref());
        if let Some(d) = &mut self.discord {
            d.shutdown();
        }
        if let Some(store) = &self.store {
            store.flush_sync();
        }
        sweep_pid_temp_dir();
    }

    fn reload_discord_worker(&mut self) {
        if let Some(mut old) = self.discord.take() {
            old.shutdown();
        }
        if self.config.raw.discord.enabled {
            self.discord = DiscordWorker::spawn(&self.config.raw.discord.client_id);
        }
        self.sync_discord_immediate();
    }

    fn build_discord_snapshot(&mut self) -> PresenceSnapshot {
        let (is_library, active_page, bid) = {
            let pane = self.active_pane();
            (pane.is_library(), pane.active_page, pane.buffer_id)
        };
        if is_library {
            self.discord_session_doc = None;
            return PresenceSnapshot::Library;
        }
        let Some(bid) = bid else {
            self.discord_session_doc = None;
            return PresenceSnapshot::Empty;
        };
        let Some((file_path, title, format, total_pages, chapter)) =
            self.buffers.get(bid).map(|buf| {
                (
                    buf.path.clone(),
                    buf.title.clone(),
                    buf.format,
                    buf.page_count().max(1) as u32,
                    crate::buffer::chapter_for_page(&buf.toc, active_page).map(|t| t.title.clone()),
                )
            })
        else {
            self.discord_session_doc = None;
            return PresenceSnapshot::Empty;
        };
        if self.config.is_discord_private(&file_path) {
            return PresenceSnapshot::Empty;
        }
        let session_start_ts = match &self.discord_session_doc {
            Some((p, ts)) if p == &file_path => *ts,
            _ => {
                let ts = now_unix_secs();
                self.discord_session_doc = Some((file_path.clone(), ts));
                ts
            }
        };
        let page_1based = (active_page + 1).min(total_pages);
        let pct = ((page_1based as f32 / total_pages as f32) * 100.0)
            .round()
            .clamp(0.0, 100.0) as u8;
        PresenceSnapshot::Document {
            file_path,
            title,
            format,
            chapter,
            page_1based,
            total_pages,
            pct,
            session_start_ts,
        }
    }

    pub fn sync_discord_immediate(&mut self) {
        self.discord_debounce_seq = self.discord_debounce_seq.wrapping_add(1);
        let snap = self.build_discord_snapshot();
        if let Some(worker) = &self.discord {
            if let Some(payload) = format_presence_payload(&snap, &self.config.raw.discord) {
                worker.update(payload);
            } else {
                worker.clear();
            }
        }
    }

    pub fn schedule_discord_debounce(&mut self) {
        if self.discord.is_none() || !self.config.raw.discord.enabled {
            return;
        }
        let is_private_or_empty = {
            let pane = self.active_pane();
            match pane.buffer_id.and_then(|bid| self.buffers.get(bid)) {
                Some(buf) => self.config.is_discord_private(&buf.path),
                None => true,
            }
        };
        if is_private_or_empty {
            self.sync_discord_immediate();
            return;
        }
        self.discord_debounce_seq = self.discord_debounce_seq.wrapping_add(1);
        let seq = self.discord_debounce_seq;
        let delay_secs = self.config.raw.discord.debounce_secs.max(1);
        self.pending_effects
            .push(EngineEffect::ScheduleDiscordDebounce { seq, delay_secs });
    }

    pub fn on_discord_debounce_timer(&mut self, seq: u64) {
        if seq == self.discord_debounce_seq {
            self.sync_discord_immediate();
        }
    }

    fn visible_pages_for_slot(&self, slot: SplitSlot) -> SmallVec<[usize; 2]> {
        let mut pages = SmallVec::new();
        let pane = self.layout.active_pane(slot);
        let Some(bid) = pane.buffer_id else {
            return pages;
        };
        let Some(buf) = self.buffers.get(bid) else {
            return pages;
        };
        let view = pane.effective_view();
        let rows = build_spread_rows_cached(
            buf.id,
            buf.sizes_version,
            &buf.page_sizes,
            view.spread,
            view.spread_offset,
            view.direction,
        );
        if let Some(row) = rows.get(row_index_for_page(&rows, pane.active_page)) {
            for s in &row.slots {
                if pages.len() < 2 {
                    pages.push(s.page_idx as usize);
                }
            }
        }
        if pages.is_empty() && (pane.active_page as usize) < buf.page_count() {
            pages.push(pane.active_page as usize);
        }
        pages
    }

    pub fn sync_analytics_for_active_pane(&mut self, is_sequential: bool) {
        let now = Instant::now();
        let now_unix = now_unix_secs();
        let pane = self.active_pane();
        let pane_id = pane.id;
        let Some(bid) = pane.buffer_id else {
            self.analytics
                .clear_active_pane(now, now_unix, self.store.as_ref());
            return;
        };
        let Some(buf) = self.buffers.get(bid) else {
            self.analytics
                .clear_active_pane(now, now_unix, self.store.as_ref());
            return;
        };
        let file_path = buf.path.clone();
        let format = buf.format;
        let ignored =
            !self.config.raw.analytics.enabled || self.config.is_analytics_ignored(&file_path);
        let pages = self.visible_pages_for_slot(self.active_slot);
        self.analytics.on_page_or_buffer_change_at(
            pane_id,
            file_path,
            format,
            pages,
            is_sequential,
            self.window_focused,
            ignored,
            now,
            now_unix,
            self.store.as_ref(),
        );
    }

    pub fn on_window_focus_change(&mut self, focused: bool) {
        self.window_focused = focused;
        self.analytics.on_focus_change_at(
            focused,
            Instant::now(),
            now_unix_secs(),
            self.store.as_ref(),
        );
    }

    pub fn settings_menu_payload(&self) -> FloatPayload {
        let view = self.active_pane().effective_view();
        FloatPayload::SettingsMenu {
            selected: 0,
            shader: view.shader.label().unwrap_or("NONE").to_owned(),
            zoom: match view.zoom_mode {
                crate::pane::ZoomMode::FitWidth => "FIT-W".to_owned(),
                crate::pane::ZoomMode::FitPage => "FIT-P".to_owned(),
                crate::pane::ZoomMode::Manual(m) => format!("{:.0}%", m * 100.0),
            },
            spread: view.spread != crate::pane::SpreadMode::Single,
            rtl: view.direction == crate::pane::ReadingDirection::Rtl,
            paged: view.scroll_mode == crate::pane::ScrollMode::Paged,
            smooth: view.smooth_scroll,
            zen: self.zen_mode,
        }
    }

    /// Cycle zoom mode (statusline zoom click): fit-width -> fit-page
    /// -> 100% -> fit-width.
    pub fn cycle_zoom_mode(&mut self) {
        let next = match self.active_pane().effective_view().zoom_mode {
            crate::pane::ZoomMode::FitWidth => crate::pane::ZoomMode::FitPage,
            crate::pane::ZoomMode::FitPage => crate::pane::ZoomMode::Manual(1.0),
            crate::pane::ZoomMode::Manual(_) => crate::pane::ZoomMode::FitWidth,
        };
        self.active_pane_mut().overrides.zoom_mode = Some(next);
        // Same tail as step_zoom: layout depends on zoom mode, so
        // re-anchor the page and persist, not just re-render tiles.
        self.refresh_active_page(self.active_slot);
        self.schedule_renders_for_slot(self.active_slot);
        self.persist_pane_doc_state(self.active_slot);
    }

    pub fn toggle_settings_menu(&mut self) {
        let is_menu = matches!(
            self.float.as_ref().map(|f| &f.payload),
            Some(FloatPayload::SettingsMenu { .. })
        );
        if is_menu {
            self.float = None;
            return;
        }
        // Tier discipline: the menu (Tier3) must not open over the
        // exclusive picker or from a keyboard submode, and must not
        // silently destroy a sticky focused float.
        if self.picker.is_some() {
            return;
        }
        if matches!(
            self.mode,
            InputMode::Visual
                | InputMode::LinkHints
                | InputMode::MarkSet
                | InputMode::MarkJump
                | InputMode::Magnify
                | InputMode::RegionSelect
        ) {
            return;
        }
        if self
            .float
            .as_ref()
            .is_some_and(|f| f.tier == FloatTier::Tier3Focused && !f.dismiss_on_unhandled())
        {
            return;
        }
        let pane = self.active_pane().clone();
        let (vw, _vh) = pane.last_viewport;
        let settings_w = self.config.raw.floats.settings_width;
        self.float = Some(FloatSurfaceState {
            pane_id: pane.id,
            tier: FloatTier::Tier3Focused,
            // Card top lands at pane-local y=14 (anchor -12 + height 20
            // + gap 6): tucked just under the header button, above the
            // command-palette card line.
            anchor_pane_rect: [(vw - settings_w - 16.0).max(8.0), -12.0, settings_w, 20.0],
            preferred_w: settings_w,
            preferred_h: self.config.raw.floats.settings_height,
            hover_seq: self.hover_grace_seq,
            pointer_over_link: false,
            pointer_over_card: false,
            payload: self.settings_menu_payload(),
        });
    }

    pub fn refresh_settings_menu(&mut self) {
        let prior_selected = match self.float.as_ref().map(|f| &f.payload) {
            Some(FloatPayload::SettingsMenu { selected, .. }) => Some(*selected),
            _ => None,
        };
        if prior_selected.is_some() {
            let mut payload = self.settings_menu_payload();
            if let FloatPayload::SettingsMenu { selected, .. } = &mut payload {
                *selected = prior_selected.unwrap_or(0);
            }
            if let Some(f) = &mut self.float {
                f.payload = payload;
            }
        }
    }

    pub fn status_mode_label(&self) -> String {
        if self.mode == InputMode::Magnify
            && let Some(mag) = &self.magnify
        {
            return mag.status_badge();
        }
        if self.mode == InputMode::LinkHints
            && let Some(hints) = &self.link_hints
        {
            return if hints.peek_only {
                "PEEK".to_owned()
            } else {
                "FOLLOW".to_owned()
            };
        }
        self.mode.status_label().to_owned()
    }

    pub fn status_pipe_label(&self) -> Option<String> {
        self.active_pipe
            .as_ref()
            .map(|(n, _)| format!("PIPE:{}", n.to_ascii_uppercase()))
    }

    fn require_open_doc(&mut self) -> bool {
        if self.active_pane().buffer_id.is_some() {
            true
        } else {
            self.push_toast(
                NotifySeverity::Warn,
                "No document open",
                "Open a document first",
            );
            false
        }
    }

    pub fn exit_submode_to_base(&mut self) {
        if self.mode == InputMode::Visual
            && let Some(vis) = &mut self.visual
            && (vis.yank_pending
                || vis.pending_find.is_some()
                || vis.pending_g
                || vis.pending_obj_around.is_some()
                || vis.count.is_some())
        {
            vis.yank_pending = false;
            vis.count = None;
            vis.pending_find = None;
            vis.pending_obj_around = None;
            vis.pending_g = false;
            return;
        }
        self.input_router.resolver.clear();
        self.clear_pointer_drag_state();
        if self.visual.is_some() {
            self.save_visual_last();
        }
        self.visual = None;
        self.magnify = None;
        self.region_select = None;
        self.link_hints = None;
        self.mode = InputMode::Normal;
        self.sync_mode_for_active_pane();
    }

    fn slot_for_pane_id(&self, id: PaneId) -> Option<SplitSlot> {
        match &self.layout {
            SplitLayout::Single(p) => (p.id == id).then_some(SplitSlot::Primary),
            SplitLayout::Dual {
                primary, secondary, ..
            } => {
                if primary.id == id {
                    Some(SplitSlot::Primary)
                } else if secondary.id == id {
                    Some(SplitSlot::Secondary)
                } else {
                    None
                }
            }
        }
    }

    /// Dismiss any open float card (UI seam; tier rules live in core).
    pub fn close_float(&mut self) {
        self.float = None;
    }

    /// Switch the active pane slot without other focus side-effects
    /// (callers that need mode/analytics/Discord sync use
    /// `after_pane_switch`).
    pub fn set_active_slot(&mut self, slot: SplitSlot) {
        self.active_slot = slot;
    }

    /// Clear the hovered-link peek state (UI seam).
    pub fn clear_hovered_link(&mut self) {
        self.hovered_link = None;
    }

    /// The pane-switch tail every focus path must run: mode derives
    /// from the new active pane, analytics/Discord follow it.
    pub fn after_pane_switch(&mut self) {
        self.sync_mode_for_active_pane();
        self.sync_analytics_for_active_pane(false);
        self.sync_discord_immediate();
    }

    /// Read access to the FIFO command queue (length/emptiness for
    /// UI diagnostics and tests).
    pub fn command_queue(&self) -> &CommandQueue {
        &self.command_queue
    }

    // ---- Field accessors -------------------------------------------------
    // AppState fields are private: the UI and integration tests go
    // through these intent-revealing accessors instead of reaching
    // into the struct. (Engine internals use the fields directly.)

    pub fn config(&self) -> &Config {
        &self.config
    }
    pub fn input_router(&self) -> &InputRouter {
        &self.input_router
    }
    pub fn input_router_mut(&mut self) -> &mut InputRouter {
        &mut self.input_router
    }
    pub fn buffers(&self) -> &BufferManager {
        &self.buffers
    }
    pub fn buffers_mut(&mut self) -> &mut BufferManager {
        &mut self.buffers
    }
    pub fn layout(&self) -> &SplitLayout {
        &self.layout
    }
    pub fn layout_mut(&mut self) -> &mut SplitLayout {
        &mut self.layout
    }
    pub fn active_slot(&self) -> SplitSlot {
        self.active_slot
    }
    pub fn mode(&self) -> InputMode {
        self.mode
    }
    pub fn zen_mode(&self) -> bool {
        self.zen_mode
    }
    pub fn scale_factor(&self) -> f32 {
        self.scale_factor
    }
    pub fn tiles(&self) -> &TileCache {
        &self.tiles
    }
    pub fn tiles_mut(&mut self) -> &mut TileCache {
        &mut self.tiles
    }
    pub fn picker(&self) -> Option<&PickerState> {
        self.picker.as_ref()
    }
    pub fn picker_mut(&mut self) -> Option<&mut PickerState> {
        self.picker.as_mut()
    }
    pub fn float(&self) -> Option<&FloatSurfaceState> {
        self.float.as_ref()
    }
    pub fn float_mut(&mut self) -> Option<&mut FloatSurfaceState> {
        self.float.as_mut()
    }
    pub fn set_float(&mut self, float: Option<FloatSurfaceState>) {
        self.float = float;
    }
    pub fn magnify(&self) -> &Option<MagnifyState> {
        &self.magnify
    }
    pub fn region_select_state(&self) -> &Option<RegionSelectState> {
        &self.region_select
    }
    pub fn link_hints(&self) -> &Option<LinkHintState> {
        &self.link_hints
    }
    pub fn toasts(&self) -> &ToastQueue {
        &self.toasts
    }
    pub fn toasts_mut(&mut self) -> &mut ToastQueue {
        &mut self.toasts
    }
    pub fn cover_cache(&self) -> &CoverCache {
        &self.cover_cache
    }
    pub fn analytics(&self) -> &AnalyticsEngine {
        &self.analytics
    }
    /// Record user input activity for pace sampling (engine-internal
    /// use of the store handle; keeps the disjoint-field borrow local).
    pub fn analytics_on_input(&mut self) {
        self.analytics
            .on_input_at(Instant::now(), now_unix_secs(), self.store.as_ref());
    }
    pub fn hovered_link(&self) -> &Option<(PaneId, PageLink)> {
        &self.hovered_link
    }
    pub fn search(&self) -> &SearchState {
        &self.search
    }
    pub fn selection(&self) -> &Option<SelectionState> {
        &self.selection
    }
    pub fn set_selection(&mut self, selection: Option<SelectionState>) {
        self.selection = selection;
    }
    pub fn visual(&self) -> &Option<crate::pane::visual::VisualState> {
        &self.visual
    }
    pub fn visual_last(&self) -> &Option<crate::pane::visual::VisualState> {
        &self.visual_last
    }
    pub fn yank_ring(&self) -> &Vec<String> {
        &self.yank_ring
    }
    pub fn bookmarks(&self) -> &BookmarkStore {
        &self.bookmarks
    }
    pub fn recent_files(&self) -> &Vec<RecentFileEntry> {
        &self.recent_files
    }
    pub fn search_debounce_seq(&self) -> u64 {
        self.search_debounce_seq
    }

    /// Route one raw key through the input router. The overlay tier
    /// is computed by the UI (it mirrors what is on screen); mode and
    /// the key trie are engine-owned, so this is the single seam.
    pub fn route_key_press(
        &mut self,
        input: &crate::keymap::RawKeyInput,
        tier: crate::keymap::OverlayTier,
    ) -> crate::keymap::RouteOutcome {
        let outcome = self
            .input_router
            .route_key_press(input, tier, self.mode, &self.trie);
        // [general] which_key_enabled = false strips the popup timer
        // arming; chords themselves are unaffected.
        if self.config.raw.general.which_key_enabled {
            outcome
        } else {
            match outcome {
                crate::keymap::RouteOutcome::ConsumedPending { .. } => {
                    crate::keymap::RouteOutcome::ConsumedPending {
                        start_which_key_seq: None,
                    }
                }
                other => other,
            }
        }
    }

    /// Display label for a welcome-mode keymap token (used by the
    /// configurable welcome-screen shortcut rows). Walks the welcome
    /// trie (global layer already merged in); `None` when unbound.
    pub fn welcome_shortcut_label(&self, token: &str) -> Option<String> {
        let mut node = &self.trie.welcome;
        for part in token.split_whitespace() {
            node = node.children.get(part)?;
        }
        node.label.clone()
    }

    pub fn sync_mode_for_active_pane(&mut self) {
        match &self.active_pane().content {
            PaneContent::Empty => {
                self.magnify = None;
                self.region_select = None;
                self.link_hints = None;
                self.visual = None;
                self.mode = InputMode::Welcome;
            }
            PaneContent::Library(_) => {
                self.magnify = None;
                self.region_select = None;
                self.link_hints = None;
                self.visual = None;
                self.mode = InputMode::Library;
            }
            PaneContent::Document(_) => {
                if matches!(self.mode, InputMode::Welcome | InputMode::Library) {
                    self.mode = InputMode::Normal;
                }
                // Visual state is tied to its buffer; drop it on pane switch.
                let stale = self
                    .visual
                    .as_ref()
                    .is_some_and(|v| Some(v.buffer_id) != self.active_pane().buffer_id);
                if stale {
                    self.visual = None;
                    if self.mode == InputMode::Visual {
                        self.mode = InputMode::Normal;
                    }
                }
            }
        }
        // Pane-bound submodes anchored to another pane are invisible
        // here but still swallow keys: drop them on focus switch.
        let active_id = self.active_pane().id;
        if self
            .link_hints
            .as_ref()
            .is_some_and(|h| h.pane_id != active_id)
        {
            self.link_hints = None;
            if self.mode == InputMode::LinkHints {
                self.mode = InputMode::Normal;
            }
        }
        if self
            .region_select
            .as_ref()
            .is_some_and(|r| r.pane_id != active_id)
        {
            self.region_select = None;
            if self.mode == InputMode::RegionSelect {
                self.mode = InputMode::Normal;
            }
        }
        if self.float.as_ref().is_some_and(|f| f.pane_id != active_id) {
            self.float = None;
        }
        self.refresh_selection_or_search_flag();
    }
}

pub use crate::config::expand_tilde;
