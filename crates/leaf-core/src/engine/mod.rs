mod bookmarks;
mod commands;
mod commands_set;
mod dict;
pub mod downloads;
mod highlights;
mod input;
mod layout;
mod library;
mod link_hints;
mod navigation;
mod open_path;
pub mod page_map;
mod password;
mod picker;
mod pointer;
mod presence;
mod reload;
mod render;
mod render_tracker;
mod search;
pub mod sessions;
mod settings;
mod surface;
mod tts;
mod visual;
mod worker;
pub mod workspaces;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use futures::channel::mpsc::Sender;
use smallvec::SmallVec;

use crate::analytics::{AnalyticsEngine, PageChange};
use crate::bookmarks::{BookmarkEntry, BookmarkStore, is_local_register, is_valid_mark_register};
use crate::buffer::{
    Buffer, BufferId, BufferManager, BufferVersion, DocFormat, DocumentMetadataSnapshot,
    DocumentWatcher, LinkTarget, PageLink, PasswordStore, buffer_generation,
    extract_page_links_from_doc, open_mupdf_document,
};
use crate::clock::{Clock, SystemClock};
use crate::command::{CommandInvocation, CommandQueue, CommandRegistry};
use crate::config::{Config, DictScanModifier, WindowOverrides, XdgDirs};
use crate::dict::{
    DictReader, ScanWindow, import_yomitan_path, remove_dictionary, set_dictionary_priority,
    toggle_dictionary, word_span_at_char,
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
    ComputedLayout, LayoutMetrics, ROW_GAP_PX, anchor_from_scroll, build_spread_rows_cached,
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
use crate::render::mailbox::RenderMailbox;
use crate::render::{
    MeasurePageJob, OpenDocumentJob, OpenFailure, RenderCoverJob, RenderPageJob, SearchDocumentJob,
    TileAcceptance, TileCache, TileId, TileRequests, VerifyReloadJob, WorkerEvent, WorkerMailbox,
    WorkerPool, clamp_raster_dimensions,
};
use crate::search::SearchState;
use crate::selection::{SelectionState, hit_test_char, line_bounds_around, word_bounds_around};
use crate::store::{InitialStoreData, SavedDocState, StoreHandle};
use crate::text::{PageTextData, extract_page_text_from_doc, merge_line_union_rects};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputMode {
    Welcome,
    Normal,
    Visual,
    Magnify,
    RegionSelect,
    LinkHints,
    PageMap,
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
            InputMode::PageMap => "MAP",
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

/// Where `AppState::reload_config` loads configuration from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ConfigSource {
    #[default]
    Xdg,
    File(PathBuf),
    NoConfig,
}

#[derive(Debug, Clone)]
pub enum EngineEffect {
    Quit,
    OpenFileDialog,
    TileEvicted(Vec<TileId>),
    /// The CPU tile cache emptied while the GPU still held residents;
    /// drop all GPU textures in lockstep.
    ClearAllTiles,
    /// A worker raster accepted into the cache; upload it to the GPU.
    /// The engine owns accept/reject, the UI only performs the upload.
    UploadTile {
        tile_id: TileId,
        width: u32,
        height: u32,
        rgba: std::sync::Arc<[u8]>,
    },
    Toast(ToastItem),
    CopyToClipboard(String),
    /// Copy raw RGBA pixels to the clipboard as an image (follow-mode image hints).
    CopyImageToClipboard {
        rgba: std::sync::Arc<[u8]>,
        width: u32,
        height: u32,
    },
    StartHoverGraceTimer(u64),
    StartWhichKeyTimer {
        seq: u64,
        delay_ms: u64,
    },
    ScheduleDiscordDebounce {
        seq: u64,
        delay_secs: u64,
    },
    ScheduleSearchDebounce {
        seq: u64,
        delay_ms: u64,
    },
    ScheduleSelectionEdgeTick {
        pane_id: PaneId,
        delay_ms: u64,
    },
}

/// Per-page image rects (normalized) for `f`-hint image targeting.
type ImageRectCache =
    crate::render::LruCache<crate::buffer::PageKey, std::sync::Arc<Vec<[f32; 4]>>>;

/// Last valid page index of `buffer` (0 for an empty buffer).
fn last_page_index(buffer: &Buffer) -> u32 {
    buffer.page_count().saturating_sub(1) as u32
}

fn clamp_page(page: u32, buffer: &Buffer) -> u32 {
    page.min(last_page_index(buffer))
}

/// Whether a cached `version` entry survives a reload of `buffer_id`
/// to `new_epoch` (entries of other buffers always survive).
fn version_survives_reload(
    version: &BufferVersion,
    buffer_id: BufferId,
    new_epoch: crate::buffer::ReloadEpoch,
) -> bool {
    version.buffer_id != buffer_id || version.epoch == new_epoch
}

pub struct AppState {
    xdg: XdgDirs,
    config: Config,
    trie: KeyTrie,
    input_router: InputRouter,
    buffers: BufferManager,
    pane_ids: PaneIdAllocator,
    layout: SplitLayout,
    active_slot: SplitSlot,
    /// Which register prompt is open; the rest of the exclusive
    /// surface is derived (see `engine::surface`).
    mark: Option<surface::MarkPending>,
    zen_mode: bool,
    config_source: ConfigSource,
    scale_factor: f32,
    tiles: TileCache,
    commands: CommandRegistry,
    command_queue: CommandQueue,
    clock: Arc<dyn Clock>,
    tile_requests: Arc<dyn TileRequests>,
    pool: Option<WorkerPool>,
    watcher: Option<DocumentWatcher>,
    picker: Option<PickerState>,
    float: Option<FloatSurfaceState>,
    magnify: Option<MagnifyState>,
    region_select: Option<RegionSelectState>,
    link_hints: Option<LinkHintState>,
    page_map: Option<page_map::PageMapState>,
    active_pipe: Option<(String, u64)>,
    toasts: ToastQueue,
    suppress_info_toasts: bool,
    recent_files: Vec<RecentFileEntry>,
    bookmarks: BookmarkStore,
    highlights: crate::highlights::HighlightStore,
    mru_ex_commands: Vec<String>,
    command_frecency: HashMap<String, (u32, i64)>,
    selection: Option<SelectionState>,
    visual: Option<crate::pane::visual::VisualState>,
    visual_last: Option<crate::pane::visual::VisualState>,
    search: SearchState,
    /// Monotonic seq for debounced search starts; stale timers are ignored.
    search_debounce_seq: u64,
    yank_ring: Vec<String>,
    text_cache: crate::render::LruCache<crate::buffer::PageKey, Arc<PageTextData>>,
    image_cache: ImageRectCache,
    link_cache: crate::render::LruCache<crate::buffer::PageKey, Vec<PageLink>>,
    main_docs: HashMap<crate::buffer::BufferVersion, mupdf::Document>,
    hovered_link: Option<(PaneId, PageLink)>,
    store: Option<StoreHandle>,
    saved_docs: HashMap<PathBuf, SavedDocState>,
    epub_layout_cache: HashMap<PathBuf, crate::store::CachedEpubLayout>,
    workspaces: std::collections::BTreeMap<String, crate::store::WorkspaceRecord>,
    session_history: Vec<crate::store::SessionRecord>,
    reading_session: Option<sessions::ReadingSession>,
    search_whole_word: bool,
    region_output_override: Option<String>,
    cover_cache: CoverCache,
    /// Library states parked when a pane switches to a document, so reopening
    /// restores scroll/filter/cursor instead of rebuilding.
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
    wheel_accum: f32,
    last_pane_cursor_pos: Option<(f32, f32)>,
    click_state: Option<(Instant, PaneId, (f32, f32), u8)>,
    render_tracker: render_tracker::RenderTracker,
    gpu_resident_tiles: HashSet<TileId>,
    last_staged_pages: HashMap<PaneId, (BufferId, crate::buffer::ReloadEpoch, u32, u32, u16)>,
    library_reload_seq: u64,
    library_applied_seq: u64,
    pipe_seq: u64,
    pipe_finished_seq: u64,
    pointer_drag_moved: bool,
    pointer_drag_origin: Option<(f32, f32)>,
    last_library_click: Option<(Instant, PaneId, String)>,
    crop_margins: bool,
    sync_scroll: bool,
    /// Char hit at press time when the press landed on a link, so a later drag
    /// anchors there instead of at the threshold crossing.
    selection_press_anchor: Option<(crate::buffer::PageKey, usize)>,
    pending_open_seq: u64,
    pending_open_by_pane: HashMap<PaneId, (u64, PathBuf, Option<JumpTarget>)>,
    pending_page_spec_by_pane: HashMap<PaneId, String>,
    /// Session-only passwords for encrypted documents, shared with workers.
    passwords: PasswordStore,
    /// The encrypted document awaiting a password in the picker.
    password_request: Option<password::PasswordRequest>,
    dict_reader: Option<DictReader>,
    last_dict_scan: Option<(BufferId, u32, std::ops::Range<usize>)>,
    tts: tts::TtsState,
    tts_backend: Arc<dyn crate::tts::TtsBackend>,
}

impl AppState {
    pub fn new(xdg: XdgDirs, config: Config, worker_events_tx: Sender<WorkerEvent>) -> Self {
        let (store, initial_data) = match StoreHandle::open_and_load_with_options(
            &xdg.state_db(),
            config.raw.session.enabled,
        ) {
            Ok((handle, data)) => (Some(handle), data),
            Err(err) => {
                tracing::warn!(%err, "failed to open SQLite state store");
                (None, InitialStoreData::default())
            }
        };

        let InitialStoreData {
            docs,
            recent_files,
            yank_ring,
            bookmarks: saved_bookmarks,
            page_dwell,
            epub_layouts,
            workspaces,
            session_history,
            command_frecency,
            highlights: saved_highlights,
        } = initial_data;

        let mut bookmarks = BookmarkStore::default();
        bookmarks.load_all(saved_bookmarks);

        let mut analytics = AnalyticsEngine::default();
        let pace_by_path: Vec<(PathBuf, Vec<f32>)> = docs
            .iter()
            .map(|(p, doc)| (p.clone(), doc.pace_samples.clone()))
            .collect();
        analytics.hydrate(page_dwell, pace_by_path);

        let passwords = PasswordStore::new();
        let watcher = DocumentWatcher::spawn(
            crate::config::constants::RELOAD_DEBOUNCE_MS,
            worker_events_tx.clone(),
        );
        if watcher.is_none() {
            tracing::warn!("file watcher failed to spawn; disk reload disabled");
        }
        let pool = WorkerPool::spawn(
            config.raw.render.worker_threads,
            config.raw.epub.clone(),
            worker_events_tx.clone(),
            crate::render::pool::WorkerLimits {
                doc_cache: crate::config::constants::WORKER_DOC_CACHE,
                preopened_grace: std::time::Duration::from_secs(
                    crate::config::constants::PREOPENED_GRACE_SECS,
                ),
                text_cache: crate::config::constants::WORKER_TEXT_CACHE,
                search_throttle_pages: crate::config::constants::SEARCH_THROTTLE_PAGES,
                display_list_cache: crate::config::constants::DISPLAY_LIST_CACHE,
            },
            passwords.clone(),
        );
        let tile_requests: Arc<dyn TileRequests> =
            Arc::new(WorkerMailbox::new(Arc::clone(pool.mailbox())));
        let discord = if config.raw.discord.enabled {
            let worker = DiscordWorker::spawn(&config.raw.discord.client_id);
            if worker.is_none() {
                tracing::warn!("discord presence worker failed to spawn");
            } else {
                tracing::info!("discord presence worker started");
            }
            worker
        } else {
            None
        };
        let dict_reader = DictReader::open_readonly(&xdg.dicts_db());
        tracing::info!(
            store = store.is_some(),
            watcher = watcher.is_some(),
            worker_threads = config.raw.render.worker_threads,
            discord = discord.is_some(),
            dict_reader = dict_reader.is_some(),
            "AppState initialized"
        );
        let clock: Arc<dyn Clock> = Arc::new(SystemClock);

        let mut state =
            Self::with_parts(xdg, config, worker_events_tx, clock, tile_requests, store);
        state.pool = Some(pool);
        state.watcher = watcher;
        state.discord = discord;
        state.dict_reader = dict_reader;
        state.bookmarks = bookmarks;
        state.analytics = analytics;
        state.recent_files = recent_files;
        state.yank_ring = yank_ring;
        state.saved_docs = docs;
        state.epub_layout_cache = epub_layouts;
        state.workspaces = workspaces;
        state.session_history = session_history;
        state.command_frecency = command_frecency;
        state.highlights = crate::highlights::HighlightStore::from_entries(saved_highlights);
        state.passwords = passwords;
        state
    }

    /// Build state from the three test seams (clock, tile requests, store)
    /// without spawning workers, a watcher or background threads; `new` delegates here.
    pub fn with_parts(
        xdg: XdgDirs,
        config: Config,
        worker_events_tx: Sender<WorkerEvent>,
        clock: Arc<dyn Clock>,
        tile_requests: Arc<dyn TileRequests>,
        store: Option<StoreHandle>,
    ) -> Self {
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
        crate::buffer::set_epub_font_family(if config.raw.epub.enabled {
            config.raw.epub.font_family.clone().into()
        } else {
            None
        });
        let text_cache_pages = crate::config::constants::TEXT_CACHE_PAGES;
        let toast_max_items = crate::config::constants::TOAST_MAX_ITEMS;
        let search_whole_word = config.raw.search.whole_word;
        let crop_margins = config.raw.view.crop_margins;
        let sync_scroll = config.raw.view.sync_scroll;
        let reading_session = config
            .raw
            .session
            .enabled
            .then(|| sessions::ReadingSession {
                started_at: clock.now(),
                paused_at: None,
                accumulated_secs: 0,
                target_secs: None,
                pages_read: HashSet::new(),
                completed_notified: false,
            });
        let link_cache_pages = crate::config::constants::LINK_CACHE_PAGES;

        let tts_backend = crate::tts::default_tts_backend(worker_events_tx.clone());
        let tts_stop_at_chapter_end = config.raw.tts.stop_at_chapter_end;
        Self {
            xdg,
            config,
            trie,
            input_router: InputRouter::default(),
            buffers: BufferManager::new(),
            pane_ids,
            layout: SplitLayout::Single(primary),
            active_slot: SplitSlot::Primary,
            mark: None,
            zen_mode,
            config_source: ConfigSource::Xdg,
            scale_factor: 1.0,
            tiles,
            commands: CommandRegistry::with_builtins(),
            command_queue: CommandQueue::new(),
            clock,
            tile_requests,
            pool: None,
            watcher: None,
            picker: None,
            float: None,
            magnify: None,
            region_select: None,
            link_hints: None,
            page_map: None,
            active_pipe: None,
            toasts: {
                let mut q = ToastQueue::default();
                q.set_max_items(toast_max_items);
                q
            },
            suppress_info_toasts: false,
            recent_files: Vec::new(),
            bookmarks: BookmarkStore::default(),
            highlights: crate::highlights::HighlightStore::from_entries(Vec::new()),
            mru_ex_commands: Vec::new(),
            command_frecency: HashMap::new(),
            selection: None,
            visual: None,
            visual_last: None,
            search: SearchState::default(),
            search_debounce_seq: 0,
            yank_ring: Vec::new(),
            text_cache: crate::render::LruCache::new(text_cache_pages),
            image_cache: crate::render::LruCache::new(256),
            link_cache: crate::render::LruCache::new(link_cache_pages),
            main_docs: HashMap::new(),
            hovered_link: None,
            store,
            saved_docs: HashMap::new(),
            epub_layout_cache: HashMap::new(),
            workspaces: std::collections::BTreeMap::new(),
            session_history: Vec::new(),
            reading_session,
            search_whole_word,
            region_output_override: None,
            cover_cache: CoverCache::default(),
            parked_libraries: HashMap::new(),
            swallow_next_pointer_up: false,
            cover_gen: 0,
            last_calibre_books: Vec::new(),
            analytics: AnalyticsEngine::default(),
            window_focused: true,
            discord: None,
            discord_session_doc: None,
            discord_debounce_seq: 0,
            pending_effects: Vec::new(),
            worker_events_tx,
            hover_grace_seq: 0,
            wheel_accum: 0.0,
            last_pane_cursor_pos: None,
            click_state: None,
            render_tracker: render_tracker::RenderTracker::new(),
            gpu_resident_tiles: HashSet::new(),
            last_staged_pages: HashMap::new(),
            library_reload_seq: 0,
            library_applied_seq: 0,
            pipe_seq: 0,
            pipe_finished_seq: 0,
            pointer_drag_moved: false,
            pointer_drag_origin: None,
            last_library_click: None,
            crop_margins,
            sync_scroll,
            selection_press_anchor: None,
            pending_open_seq: 0,
            pending_open_by_pane: HashMap::new(),
            pending_page_spec_by_pane: HashMap::new(),
            passwords: PasswordStore::new(),
            password_request: None,
            dict_reader: None,
            last_dict_scan: None,
            tts: tts::TtsState {
                stop_at_chapter_end: tts_stop_at_chapter_end,
                ..tts::TtsState::default()
            },
            tts_backend,
        }
    }

    fn worker_mailbox(&self) -> Option<&RenderMailbox> {
        self.pool.as_ref().map(|pool| pool.mailbox().as_ref())
    }

    pub fn layout_metrics(&self) -> LayoutMetrics {
        LayoutMetrics::default()
    }

    /// Queue a toast and its `EngineEffect::Toast`; effects reach the UI when
    /// the pending queue drains (command processing, worker events, apply point).
    pub fn push_toast(
        &mut self,
        severity: NotifySeverity,
        title: impl Into<String>,
        body: impl Into<String>,
    ) {
        if self.suppress_info_toasts
            && matches!(severity, NotifySeverity::Info | NotifySeverity::Ok)
        {
            return;
        }
        let info_ms = crate::config::constants::TOAST_DURATION_MS;
        let err_ms = crate::config::constants::TOAST_ERROR_DURATION_MS;
        let item = self
            .toasts
            .push_with_durations(severity, title, body, info_ms, err_ms);
        self.pending_effects.push(EngineEffect::Toast(item));
    }

    pub(in crate::engine) fn toast_info(
        &mut self,
        title: impl Into<String>,
        body: impl Into<String>,
    ) {
        self.push_toast(NotifySeverity::Info, title, body);
    }
    pub(in crate::engine) fn toast_ok(
        &mut self,
        title: impl Into<String>,
        body: impl Into<String>,
    ) {
        self.push_toast(NotifySeverity::Ok, title, body);
    }
    pub(in crate::engine) fn toast_warn(
        &mut self,
        title: impl Into<String>,
        body: impl Into<String>,
    ) {
        self.push_toast(NotifySeverity::Warn, title, body);
    }
    pub(in crate::engine) fn toast_error(
        &mut self,
        title: impl Into<String>,
        body: impl Into<String>,
    ) {
        self.push_toast(NotifySeverity::Error, title, body);
    }

    pub fn active_pane(&self) -> &Pane {
        self.layout.active_pane(self.active_slot)
    }

    pub fn active_pane_mut(&mut self) -> &mut Pane {
        self.layout.active_pane_mut(self.active_slot)
    }

    pub fn set_scale_factor(&mut self, scale_factor: f32) {
        let clamped = scale_factor.clamp(1.0, 3.0);
        if (clamped - self.scale_factor).abs() > 0.01 {
            tracing::info!(
                old = self.scale_factor,
                new = clamped,
                "scale factor changed; evicting tile cache"
            );
            self.scale_factor = clamped;
            self.tiles.evict_all();
            self.flush_tile_evictions();
            self.schedule_all_pane_renders();
        }
    }

    /// Update `pane.last_viewport`; with `defer_if_cached` (interactive resize),
    /// returns true without re-rastering when the zoom bucket is already cached.
    pub fn set_pane_viewport_deferring_rerender(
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
        // `active_page` derives from layout; refresh it after the viewport change.
        if let Some(slot) = self.slot_for_pane_id(pane_id) {
            self.refresh_active_page(slot);
        }
        if defer_if_cached
            && let Some(pane) = self.layout.pane_by_id(pane_id)
            && let Some(buffer_id) = pane.buffer_id
            && let Some(buffer) = self.buffers.get(buffer_id)
            && self
                .tiles
                .best_available_with_epoch_fallback_cached(
                    buffer.id,
                    buffer.reload_epoch,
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

    pub fn set_config_source(&mut self, source: ConfigSource) {
        self.config_source = source;
    }

    pub fn set_zen_mode(&mut self, enabled: bool) {
        self.zen_mode = enabled;
    }

    /// Jump the active pane to a PDF logical label (case-insensitive) or
    /// 1-based physical page number. Returns `true` when the spec matched.
    pub fn jump_to_page_spec(&mut self, spec: &str) -> bool {
        let token = spec.trim();
        let Some(buffer_id) = self.active_pane().buffer_id else {
            return false;
        };
        let Some(buffer) = self.buffers.get(buffer_id) else {
            return false;
        };
        let total = buffer.page_count();
        if total == 0 {
            return false;
        }
        let target_idx = buffer
            .page_labels
            .iter()
            .position(|l| l.as_deref().is_some_and(|s| s.eq_ignore_ascii_case(token)))
            .or_else(|| {
                token
                    .parse::<usize>()
                    .ok()
                    .filter(|&p| p >= 1 && p <= total)
                    .map(|p| p - 1)
            });
        let Some(idx) = target_idx else {
            return false;
        };
        tracing::info!(spec = token, page = idx + 1, "jumping to CLI page spec");
        self.jump_to_page(self.active_slot, idx as u32, 0.0, false);
        true
    }

    pub fn reload_config(&mut self) -> std::result::Result<(), String> {
        let new_cfg = match &self.config_source {
            ConfigSource::Xdg => Config::load_from_xdg(&self.xdg).map_err(|e| {
                tracing::error!(err = %e, "failed to reload XDG config");
                e.to_string()
            })?,
            ConfigSource::File(path) => Config::load_from_path(path).map_err(|e| {
                tracing::error!(path = %path.display(), err = %e, "failed to reload config file");
                e.to_string()
            })?,
            ConfigSource::NoConfig => Config::default(),
        };
        tracing::info!(source = ?self.config_source, "config reloaded");
        let old_epub = self.config.raw.epub.clone();
        let old_workers = self.config.raw.render.worker_threads;
        let old_vram = self.config.raw.render.vram_budget_mb;
        let old_ram = self.config.raw.render.ram_budget_mb;
        let old_analytics = self.config.raw.session.enabled;
        let old_library_path = self.config.raw.calibre.library_path.clone();

        self.trie = KeyTrie::from_config(&new_cfg.raw);
        if let Some(pool) = &self.pool {
            pool.update_epub_config(new_cfg.raw.epub.clone());
        }
        self.config = new_cfg;
        self.toasts
            .set_max_items(crate::config::constants::TOAST_MAX_ITEMS);
        crate::buffer::set_epub_font_family(if self.config.raw.epub.enabled {
            self.config.raw.epub.font_family.clone().into()
        } else {
            None
        });

        // Re-evaluate [[rules]] base_view per pane, preserving live WindowOverrides.
        let mut pane_paths: Vec<(PaneId, Option<PathBuf>)> = Vec::new();
        for pane in self.layout.iter() {
            let path = pane
                .buffer_id
                .and_then(|buffer_id| self.buffers.get(buffer_id))
                .map(|b| b.path.clone());
            pane_paths.push((pane.id, path));
        }
        for (pid, path) in pane_paths {
            let base_view = self.config.view_settings_for_path(path.as_deref());
            if let Some(pane) = self.layout.pane_by_id_mut(pid) {
                pane.base_view = base_view;
                // Card width is captured at state creation; refresh it so reload applies.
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
        if self.config.raw.session.enabled != old_analytics {
            restart_fields.push("session.enabled");
        }
        if !restart_fields.is_empty() {
            tracing::warn!(fields = ?restart_fields, "config reload requires restart for fields");
            self.toast_info(
                "Restart required",
                format!("Restart needed for: {}", restart_fields.join(", ")),
            );
        }

        self.reload_discord_worker();
        self.schedule_all_pane_renders();

        // A changed Calibre path invalidates the book list; reload live and parked libraries.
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
                // Invalidate in-flight queries so they cannot resurrect books from the old path.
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

    /// Invalidate cached covers/failures and bump the cover generation so
    /// in-flight cover jobs cannot insert stale rasters or re-mark failures.
    pub fn invalidate_covers(&mut self) {
        self.cover_gen += 1;
        self.cover_cache.clear_all();
    }

    pub fn persist_pane_doc_state(&mut self, slot: SplitSlot) {
        let pane = self.layout.active_pane(slot);
        let Some(buffer_id) = pane.buffer_id else {
            return;
        };
        let Some(buffer) = self.buffers.get(buffer_id) else {
            return;
        };
        let eff = pane.effective_view();
        let saved = SavedDocState {
            canonical_path: buffer.path.clone(),
            title: buffer.title.clone(),
            format: buffer.format.as_str().to_owned(),
            page: pane.anchor.anchor_page,
            norm_y: pane.anchor.norm_y,
            norm_x: pane.anchor.norm_x,
            zoom_mode: eff.zoom_mode,
            overrides: pane.overrides,
            last_opened: self.clock.unix_secs(),
            total_pages: buffer.page_count() as u32,
            pace_samples: self.analytics.pace_samples_for(&buffer.path).to_vec(),
        };
        self.saved_docs.insert(buffer.path.clone(), saved.clone());
        if let Some(store) = &self.store {
            store.save_doc_debounced(saved);
        }
    }

    pub fn shutdown_flush(&mut self) {
        tracing::info!("shutting down engine; flushing state");
        // Persist every pane's position (paged turns included) before flushing the store.
        let slots: Vec<SplitSlot> = match &self.layout {
            SplitLayout::Single(_) => vec![SplitSlot::Primary],
            SplitLayout::Dual { .. } => vec![SplitSlot::Primary, SplitSlot::Secondary],
        };
        // Same-buffer dual: both panes share a store key, so persist only the active slot.
        let (primary_buffer_id, secondary_buffer_id) = match &self.layout {
            SplitLayout::Single(p) => (p.buffer_id, None),
            SplitLayout::Dual {
                primary, secondary, ..
            } => (primary.buffer_id, secondary.buffer_id),
        };
        let same_buffer_dual =
            primary_buffer_id.is_some() && primary_buffer_id == secondary_buffer_id;
        for slot in slots {
            if same_buffer_dual && slot != self.active_slot {
                continue;
            }
            self.persist_pane_doc_state(slot);
        }
        let now = self.clock.now();
        let now_unix = self.clock.unix_secs();
        self.session_finish_and_persist(false);
        self.analytics
            .flush_on_shutdown_at(now, now_unix, self.store.as_ref());
        if let Some(d) = &mut self.discord {
            d.shutdown();
        }
        if self.config.raw.general.restore_session {
            self.workspace_save_inner("_last", false);
        }
        if let Some(store) = &self.store {
            store.flush_sync();
        }
        sweep_pid_temp_dir();
        tracing::debug!("shutdown flush complete");
    }

    /// Reopen the previous session's panes/split from the reserved `"_last"`
    /// workspace when `[general] restore_session = true`.
    pub fn restore_last_session(&mut self) {
        if !self.config.raw.general.restore_session {
            return;
        }
        self.workspace_load_inner("_last", false);
    }

    pub fn status_mode_label(&self) -> String {
        if self.mode() == InputMode::Magnify
            && let Some(mag) = &self.magnify
        {
            return mag.status_badge();
        }
        if self.mode() == InputMode::LinkHints
            && let Some(hints) = &self.link_hints
        {
            return if hints.peek_only {
                "PEEK".to_owned()
            } else {
                "FOLLOW".to_owned()
            };
        }
        self.mode().status_label().to_owned()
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
            self.toast_warn("No document open", "Open a document first");
            false
        }
    }

    pub fn exit_submode_to_base(&mut self) {
        let prev_mode = self.mode();
        if prev_mode == InputMode::Visual
            && let Some(vis) = &mut self.visual
            && (vis.yank_pending
                || vis.pending_find.is_some()
                || vis.pending_g
                || vis.pending_obj_around.is_some()
                || vis.pending_mark.is_some()
                || vis.count.is_some())
        {
            vis.yank_pending = false;
            vis.count = None;
            vis.pending_find = None;
            vis.pending_obj_around = None;
            vis.pending_mark = None;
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
        self.page_map = None;
        self.mark = None;
        self.sync_mode_for_active_pane();
        let next_mode = self.mode();
        if prev_mode != next_mode {
            tracing::debug!(?prev_mode, ?next_mode, "exited submode to base");
        }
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

    fn buffer_for_pane(&self, pane: &Pane) -> Option<&Buffer> {
        pane.buffer_id
            .and_then(|buffer_id| self.buffers.get(buffer_id))
    }

    fn active_buffer(&self) -> Option<&Buffer> {
        self.buffer_for_pane(self.active_pane())
    }

    fn buffer_page_count(&self, buffer_id: BufferId) -> u32 {
        self.buffers
            .get(buffer_id)
            .map(|b| b.page_count() as u32)
            .unwrap_or(0)
    }

    pub fn close_float(&mut self) {
        self.float = None;
    }

    /// Switch the active pane slot without focus side-effects; callers needing
    /// mode/analytics/Discord sync use `after_pane_switch`.
    pub fn set_active_slot(&mut self, slot: SplitSlot) {
        self.active_slot = slot;
    }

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

    pub fn command_queue(&self) -> &CommandQueue {
        &self.command_queue
    }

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
        self.surfaces().mode()
    }

    /// Which tier consumes the next key press; the ladder lives in `engine::surface`.
    pub fn overlay_tier(&self) -> crate::keymap::OverlayTier {
        self.surfaces().tier()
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
    pub fn magnify(&self) -> &Option<MagnifyState> {
        &self.magnify
    }
    pub fn region_select_state(&self) -> &Option<RegionSelectState> {
        &self.region_select
    }
    pub fn link_hints(&self) -> &Option<LinkHintState> {
        &self.link_hints
    }

    pub fn best_available_tile_id(&self, tile_id: &TileId) -> Option<TileId> {
        self.tiles.best_available_cached(
            tile_id.buffer_id,
            tile_id.reload_epoch,
            tile_id.page_idx,
            tile_id.zoom_bucket,
        )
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
    /// Record input for pace sampling; uses the store handle locally to keep the
    /// disjoint-field borrow split.
    pub fn analytics_on_input(&mut self) {
        let now = self.clock.now();
        let now_unix = self.clock.unix_secs();
        self.analytics
            .on_input_at(now, now_unix, self.store.as_ref());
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

    /// Route one raw key through the input router: the UI supplies the overlay tier
    /// (what is on screen), while mode and the key trie stay engine-owned.
    pub(super) fn route_key_press(
        &mut self,
        input: &crate::keymap::RawKeyInput,
        tier: crate::keymap::OverlayTier,
    ) -> crate::keymap::RouteOutcome {
        let outcome = self
            .input_router
            .route_key_press(input, tier, self.mode(), &self.trie);
        // which_key_enabled = false strips the popup timer; chords are unaffected.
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

    /// Display label for a welcome-mode keymap token, walking the welcome trie
    /// (global layer merged in); `None` when unbound.
    pub fn welcome_shortcut_label(&self, token: &str) -> Option<String> {
        let mut node = &self.trie.welcome;
        for part in token.split_whitespace() {
            node = node.children.get(part)?;
        }
        node.label.clone()
    }

    pub fn welcome_shortcut_action(&self, token: &str) -> Option<CommandInvocation> {
        let mut node = &self.trie.welcome;
        for part in token.split_whitespace() {
            node = node.children.get(part)?;
        }
        node.action.as_ref()?.first().cloned()
    }

    /// Most recently read book `(path, title, progress_pct)` for the welcome screen.
    pub fn last_read_book(&self) -> Option<(PathBuf, String, Option<u32>)> {
        let entry = self.recent_files.first()?;
        let pct = self.saved_docs.get(&entry.path).and_then(|s| {
            (s.total_pages > 0)
                .then(|| (((s.page + 1) as f32 / s.total_pages as f32) * 100.0).round() as u32)
                .map(|p| p.min(100))
        });
        Some((entry.path.clone(), entry.title.clone(), pct))
    }

    /// Drop input owners that no longer belong to the focused pane. Mode derives
    /// from what remains, so nothing here assigns it.
    pub fn sync_mode_for_active_pane(&mut self) {
        let pane_kind = match &self.active_pane().content {
            PaneContent::Empty => surface::PaneKind::Empty,
            PaneContent::Library(_) => surface::PaneKind::Library,
            PaneContent::Document(_) => surface::PaneKind::Document,
        };
        if pane_kind == surface::PaneKind::Document {
            // Visual state is tied to its buffer; drop it on pane switch.
            let stale = self
                .visual
                .as_ref()
                .is_some_and(|v| Some(v.buffer_id) != self.active_pane().buffer_id);
            if stale {
                self.visual = None;
            }
        } else {
            self.magnify = None;
            self.region_select = None;
            self.link_hints = None;
            self.page_map = None;
            self.mark = None;
            self.visual = None;
        }
        // Submodes anchored to another pane are invisible but still swallow keys: drop them.
        let active_id = self.active_pane().id;
        let active_buf = self.active_pane().buffer_id;
        if self
            .link_hints
            .as_ref()
            .is_some_and(|h| h.pane_id != active_id)
        {
            self.link_hints = None;
        }
        if self
            .page_map
            .as_ref()
            .is_some_and(|m| m.pane_id != active_id || Some(m.buffer_id) != active_buf)
        {
            self.page_map = None;
        }
        if self
            .region_select
            .as_ref()
            .is_some_and(|r| r.pane_id != active_id)
        {
            self.region_select = None;
        }
        if self.float.as_ref().is_some_and(|f| f.pane_id != active_id) {
            self.float = None;
        }
        self.refresh_selection_or_search_flag();
    }
}

pub use crate::config::expand_tilde;
