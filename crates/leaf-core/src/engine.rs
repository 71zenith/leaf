use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use futures::channel::mpsc::UnboundedSender;
use smallvec::SmallVec;

use crate::analytics::AnalyticsEngine;
use crate::bookmarks::{BookmarkEntry, BookmarkStore, is_local_register, is_valid_mark_register};
use crate::buffer::{
    Buffer, BufferId, BufferManager, DocFormat, DocumentWatcher, LinkTarget, PageLink,
    buffer_generation, extract_page_links, extract_page_links_from_doc, open_mupdf_document,
};
use crate::command::{CommandInvocation, CommandQueue, CommandRegistry};
use crate::config::{Config, XdgDirs};
use crate::discord::{DiscordWorker, PresenceSnapshot, format_presence_payload};
use crate::error::{LeafError, Result};
use crate::float::{FloatPayload, FloatSurfaceState, FloatTier, extract_epub_footnote};
use crate::keymap::{InputRouter, KeyTrie, LinkHintItem, LinkHintState, generate_hint_labels};
use crate::library::{
    CachedCover, CalibreBookRecord, CoverCache, LibraryState, build_library_items_and_sections,
    query_calibre_library,
};
use crate::notify::{ToastItem, ToastQueue};
use crate::pane::jumplist::JumpTarget;
use crate::pane::layout::{
    MAX_ZOOM_SCALE, MIN_ZOOM_SCALE, ROW_GAP_PX, anchor_from_scroll, build_spread_rows,
    compute_layout, quantize_zoom_bucket, row_index_for_page, zoom_around_cursor,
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
    MeasurePageJob, RenderCoverJob, RenderPageJob, SearchDocumentJob, TileCache, TileId,
    VerifyReloadJob, WorkerEvent, WorkerPool, clamp_raster_dimensions,
};
use crate::search::SearchState;
use crate::selection::{SelectionState, hit_test_char, line_bounds_around, word_bounds_around};
use crate::store::{SavedDocState, StoreHandle, now_unix_secs};
use crate::text::{PageTextData, extract_page_text, extract_page_text_from_doc};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputMode {
    Normal,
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
            InputMode::Normal => "NORMAL",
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
    OpenExternalUrl(String),
    StartHoverGraceTimer(u64),
    ScheduleDiscordDebounce {
        seq: u64,
        delay_secs: u64,
    },
    ScheduleSearchDebounce {
        seq: u64,
        delay_ms: u64,
    },
    PeekLinkTarget {
        source_page: u32,
        target: LinkTarget,
    },
}

pub struct AppState {
    pub xdg: XdgDirs,
    pub config: Config,
    pub trie: KeyTrie,
    pub input_router: InputRouter,
    pub buffers: BufferManager,
    pub pane_ids: PaneIdAllocator,
    pub layout: SplitLayout,
    pub active_slot: SplitSlot,
    pub mode: InputMode,
    pub zen_mode: bool,
    pub scale_factor: f32,
    pub tiles: TileCache,
    pub commands: CommandRegistry,
    pub command_queue: CommandQueue,
    pub pool: WorkerPool,
    pub watcher: Option<DocumentWatcher>,
    pub picker: Option<PickerState>,
    pub float: Option<FloatSurfaceState>,
    pub magnify: Option<MagnifyState>,
    pub region_select: Option<RegionSelectState>,
    pub link_hints: Option<LinkHintState>,
    pub active_pipe: Option<String>,
    pub toasts: ToastQueue,
    pub recent_files: Vec<RecentFileEntry>,
    pub bookmarks: BookmarkStore,
    pub mru_ex_commands: Vec<String>,
    pub selection: Option<SelectionState>,
    pub search: SearchState,
    /// Monotonic seq for debounced search starts; stale timers are ignored.
    pub search_debounce_seq: u64,
    pub yank_ring: Vec<String>,
    pub text_cache: HashMap<(BufferId, u64, u32), PageTextData>,
    pub link_cache: HashMap<(BufferId, u64, u32), Vec<PageLink>>,
    main_docs: HashMap<(BufferId, u64), mupdf::Document>,
    pub hovered_link: Option<(PaneId, PageLink)>,
    pub store: Option<StoreHandle>,
    pub saved_docs: HashMap<PathBuf, SavedDocState>,
    pub cover_cache: CoverCache,
    pub last_calibre_books: Vec<CalibreBookRecord>,
    pub analytics: AnalyticsEngine,
    pub window_focused: bool,
    discord: Option<DiscordWorker>,
    discord_session_doc: Option<(PathBuf, i64)>,
    discord_debounce_seq: u64,
    pending_effects: Vec<EngineEffect>,
    worker_events_tx: UnboundedSender<WorkerEvent>,
    hover_grace_seq: u64,
    last_pane_cursor_pos: Option<(f32, f32)>,
    click_state: Option<(Instant, (f32, f32), u8)>,
    pointer_drag_moved: bool,
    pointer_drag_origin: Option<(f32, f32)>,
}

impl AppState {
    pub fn new(
        xdg: XdgDirs,
        config: Config,
        worker_events_tx: UnboundedSender<WorkerEvent>,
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
        let (store, initial_data) = match StoreHandle::open_and_load(&xdg.state_db()) {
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
        analytics.hydrate(
            initial_data.page_dwell,
            initial_data.reading_sessions,
            pace_by_path,
        );

        let watcher = DocumentWatcher::spawn(
            config.raw.general.reload_debounce_ms,
            worker_events_tx.clone(),
        );
        let pool = WorkerPool::spawn(
            config.raw.render.worker_threads,
            config.raw.epub.clone(),
            worker_events_tx.clone(),
        );
        let discord = if config.raw.discord.enabled {
            DiscordWorker::spawn(&config.raw.discord.client_id)
        } else {
            None
        };

        Self {
            xdg,
            config,
            trie,
            input_router: InputRouter::default(),
            buffers: BufferManager::new(),
            pane_ids,
            layout: SplitLayout::Single(primary),
            active_slot: SplitSlot::Primary,
            mode: InputMode::Normal,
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
            toasts: ToastQueue::default(),
            recent_files: initial_data.recent_files,
            bookmarks,
            mru_ex_commands: Vec::new(),
            selection: None,
            search: SearchState::default(),
            search_debounce_seq: 0,
            yank_ring: initial_data.yank_ring,
            text_cache: HashMap::new(),
            link_cache: HashMap::new(),
            main_docs: HashMap::new(),
            hovered_link: None,
            store,
            saved_docs: initial_data.docs,
            cover_cache: CoverCache::default(),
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
            pointer_drag_moved: false,
            pointer_drag_origin: None,
        }
    }

    pub fn push_toast(
        &mut self,
        severity: NotifySeverity,
        title: impl Into<String>,
        body: impl Into<String>,
    ) -> ToastItem {
        self.toasts.push(severity, title, body)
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

    pub fn set_pane_viewport(&mut self, pane_id: PaneId, width: f32, height: f32) {
        let _ = self.set_pane_viewport_ex(pane_id, width, height, false);
    }

    /// Updates `pane.last_viewport` and, when `defer_if_cached` is true during interactive
    /// resize, avoids flooding workers with intermediate zoom-bucket re-rasters when
    /// a fallback tile is already cached for the pane's active page.
    /// Returns `true` if a render was NOT scheduled immediately and should run on resize settle.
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
        // B-POS3: `active_page` is derived from layout; refresh it after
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
                    buffer_generation(buf.id),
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
        self.trie = KeyTrie::from_config(&new_cfg.raw);
        self.pool.update_epub_config(new_cfg.raw.epub.clone());
        self.config = new_cfg;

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
            }
        }
        self.reload_discord_worker();
        self.schedule_all_pane_renders();
        Ok(())
    }

    pub fn open_path_in_active_pane(&mut self, raw_path: &Path) -> Result<BufferId> {
        self.open_path_in_slot(raw_path, self.active_slot)
    }

    pub fn open_path_in_slot(&mut self, raw_path: &Path, slot: SplitSlot) -> Result<BufferId> {
        let expanded = expand_tilde(raw_path);
        let abs = if expanded.is_absolute() {
            expanded
        } else {
            std::env::current_dir()?.join(expanded)
        };
        let canonical = std::fs::canonicalize(&abs).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                LeafError::FileNotFound(abs.clone())
            } else {
                LeafError::Io(e)
            }
        })?;

        let (buffer_id, cloned_state) =
            if let Some(existing_id) = self.buffers.find_by_canonical_path(&canonical) {
                self.buffers.touch_mru(existing_id);
                let sibling_state = self
                    .layout
                    .iter()
                    .into_iter()
                    .find(|p| p.buffer_id == Some(existing_id))
                    .map(|p| (p.anchor, p.active_page, p.overrides));
                (existing_id, sibling_state)
            } else {
                let (doc, snapshot) = open_mupdf_document(&canonical, &self.config.raw.epub)?;
                let id = self.buffers.insert_or_replace(canonical.clone(), snapshot);
                if let Some(buf) = self.buffers.get(id) {
                    let epoch = buf.reload_epoch.0;
                    self.main_docs.insert((id, epoch), doc);
                    self.main_docs
                        .retain(|&(bid, ep), _| bid != id || ep == epoch);
                    self.pool.mailbox().set_buffer_epoch(id, epoch);
                    let generation = buffer_generation(id);
                    let format = buf.format;
                    let path = buf.path.clone();
                    let mut measure_jobs = Vec::new();
                    for (logical_page, sz) in buf.page_sizes.iter().enumerate() {
                        if !sz.measured {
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
                    }
                    self.pool.mailbox().enqueue_measure_jobs(measure_jobs);
                }
                (id, None)
            };

        let restored_state = if cloned_state.is_none() {
            self.saved_docs.get(&canonical).map(|saved| {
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
                        norm_x: 0.0,
                    },
                    pg,
                    overrides,
                )
            })
        } else {
            None
        };

        let base_view = self.config.view_settings_for_path(Some(&canonical));
        let prev_bid = self.layout.active_pane(slot).buffer_id;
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
            pane.overrides = Default::default();
        }
        pane.just_jumped = true;
        pane.stop_smooth_scroll();
        let recorded_page = pane.active_page;
        if slot == self.active_slot && prev_bid != Some(buffer_id) {
            // B-S2: hits belong to the previous buffer; invalidate the
            // search (generation bump drops in-flight batches).
            self.clear_search();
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
            self.sync_mode_for_active_pane();
            self.sync_analytics_for_active_pane(false);
            self.sync_discord_immediate();
        }
        self.schedule_renders_for_slot(slot);
        Ok(buffer_id)
    }

    fn record_recent_entry(&mut self, entry: RecentFileEntry) {
        self.recent_files.retain(|r| r.path != entry.path);
        self.recent_files.insert(0, entry);
        if self.recent_files.len() > 100 {
            self.recent_files.truncate(100);
        }
    }

    fn build_picker_ctx_lists(&self) -> (Vec<&Buffer>, Vec<BookmarkEntry>) {
        let mru_bufs: Vec<&Buffer> = self
            .buffers
            .mru_ids()
            .iter()
            .filter_map(|&id| self.buffers.get(id))
            .collect();
        let active_path = self
            .active_pane()
            .buffer_id
            .and_then(|bid| self.buffers.get(bid))
            .map(|b| b.path.as_path());
        let bookmarks = self.bookmarks.list_for_picker(active_path);
        (mru_bufs, bookmarks)
    }

    pub fn open_picker(&mut self, source: PickerSource) {
        let pane = self.active_pane();
        let origin = (pane.buffer_id, pane.anchor, pane.active_page);
        let (mru_bufs, bookmarks) = self.build_picker_ctx_lists();
        let active_buf = pane.buffer_id.and_then(|id| self.buffers.get(id));

        let ctx = PickerContext {
            commands: &self.commands,
            config: &self.config,
            active_buffer: active_buf,
            mru_buffers: &mru_bufs,
            recent_files: &self.recent_files,
            bookmarks: &bookmarks,
            mru_ex_commands: &self.mru_ex_commands,
            search_hits: &self.search.hits,
            yank_ring: &self.yank_ring,
        };
        let mut picker = PickerState::open(source, &ctx, origin);
        if source == PickerSource::Search && !self.search.query.is_empty() {
            picker.set_query(self.search.query.clone(), &ctx);
            picker.refresh_search_results(&self.search.hits, self.search_picker_header_note());
        }
        self.picker = Some(picker);
    }

    fn search_picker_header_note(&self) -> Option<String> {
        if self.search.query.trim().is_empty() {
            return None;
        }
        if !self.search.done {
            Some(format!(
                "indexing {}/{} · {} hits",
                self.search.scanned_pages,
                self.search.total_pages,
                self.search.hits.len()
            ))
        } else {
            Some(format!("{} hits", self.search.hits.len()))
        }
    }

    pub fn update_picker_query(&mut self, query: String) {
        let is_search = self
            .picker
            .as_ref()
            .is_some_and(|p| p.source == PickerSource::Search);
        if is_search {
            if let Some(picker) = &mut self.picker {
                picker.query = query.clone();
            }
            if query.trim().chars().count() < 2 {
                // Below the debounce/min-length gate: clear immediately
                // (also cancels any in-flight scan via generation bump).
                self.start_search(String::new());
            } else {
                // Debounce: typing must not restart a whole-book scan (and
                // flicker the results) on every keystroke. The previous
                // results stay on screen until the timer fires; stale
                // timers are ignored by seq.
                self.search_debounce_seq += 1;
                let seq = self.search_debounce_seq;
                let delay_ms = self.config.raw.general.search_debounce_ms;
                self.pending_effects
                    .push(EngineEffect::ScheduleSearchDebounce { seq, delay_ms });
            }
            return;
        }
        let mut picker = self.picker.take();
        if let Some(picker_ref) = &mut picker {
            let pane = self.active_pane();
            let (mru_bufs, bookmarks) = self.build_picker_ctx_lists();
            let active_buf = pane.buffer_id.and_then(|id| self.buffers.get(id));
            let ctx = PickerContext {
                commands: &self.commands,
                config: &self.config,
                active_buffer: active_buf,
                mru_buffers: &mru_bufs,
                recent_files: &self.recent_files,
                bookmarks: &bookmarks,
                mru_ex_commands: &self.mru_ex_commands,
                search_hits: &self.search.hits,
                yank_ring: &self.yank_ring,
            };
            picker_ref.set_query(query, &ctx);
        }
        self.picker = picker;
        self.apply_picker_live_preview();
    }

    pub fn picker_clear_query(&mut self) {
        if self
            .picker
            .as_ref()
            .is_some_and(|p| p.source == PickerSource::Search)
        {
            self.update_picker_query(String::new());
            return;
        }
        let mut picker = self.picker.take();
        if let Some(picker_ref) = &mut picker {
            let pane = self.active_pane();
            let (mru_bufs, bookmarks) = self.build_picker_ctx_lists();
            let active_buf = pane.buffer_id.and_then(|id| self.buffers.get(id));
            let ctx = PickerContext {
                commands: &self.commands,
                config: &self.config,
                active_buffer: active_buf,
                mru_buffers: &mru_bufs,
                recent_files: &self.recent_files,
                bookmarks: &bookmarks,
                mru_ex_commands: &self.mru_ex_commands,
                search_hits: &self.search.hits,
                yank_ring: &self.yank_ring,
            };
            picker_ref.clear_query(&ctx);
        }
        self.picker = picker;
        self.apply_picker_live_preview();
    }

    pub fn picker_delete_word(&mut self) {
        if let Some(picker) = &self.picker
            && picker.source == PickerSource::Search
        {
            let trimmed = picker.query.trim_end_matches(char::is_whitespace);
            let next = match trimmed.rfind(char::is_whitespace) {
                // `idx` is the char's first byte; slice past the whole
                // char so multibyte whitespace (NBSP, em-space) is safe.
                Some(idx) => {
                    let end = idx + trimmed[idx..].chars().next().map_or(1, |c| c.len_utf8());
                    trimmed.get(..end).unwrap_or_default().to_owned()
                }
                None => String::new(),
            };
            self.update_picker_query(next);
            return;
        }
        let mut picker = self.picker.take();
        if let Some(picker_ref) = &mut picker {
            let pane = self.active_pane();
            let (mru_bufs, bookmarks) = self.build_picker_ctx_lists();
            let active_buf = pane.buffer_id.and_then(|id| self.buffers.get(id));
            let ctx = PickerContext {
                commands: &self.commands,
                config: &self.config,
                active_buffer: active_buf,
                mru_buffers: &mru_bufs,
                recent_files: &self.recent_files,
                bookmarks: &bookmarks,
                mru_ex_commands: &self.mru_ex_commands,
                search_hits: &self.search.hits,
                yank_ring: &self.yank_ring,
            };
            picker_ref.delete_word_backwards(&ctx);
        }
        self.picker = picker;
        self.apply_picker_live_preview();
    }

    pub fn move_picker_selection(&mut self, delta: isize) {
        if let Some(picker) = &mut self.picker
            && picker.move_selection(delta)
        {
            self.apply_picker_live_preview();
        }
    }

    /// Consult `Transient` live preview: moves viewport without pushing Jump List,
    /// triggering SQLite writes, or issuing `AdjacentPrefetch`.
    fn apply_picker_live_preview(&mut self) {
        let active_path = self
            .active_pane()
            .buffer_id
            .and_then(|bid| self.buffers.get(bid))
            .map(|b| b.path.clone());
        let Some(picker) = &mut self.picker else {
            return;
        };
        if !picker.source.supports_live_preview() {
            return;
        }
        let Some(cand) = picker.selected_candidate().cloned() else {
            return;
        };
        match cand.payload {
            PickerPayload::Toc { page_idx, norm_y }
            | PickerPayload::SearchHit {
                page_idx, norm_y, ..
            } => {
                picker.preview_moved = true;
                self.jump_to_page_transient(self.active_slot, page_idx, norm_y);
            }
            PickerPayload::Bookmark(bm)
                if active_path.as_deref() == Some(bm.target_path.as_path()) =>
            {
                picker.preview_moved = true;
                self.jump_to_page_transient(self.active_slot, bm.page, bm.norm_y);
            }
            _ => {}
        }
    }

    pub fn close_picker_and_restore(&mut self) {
        let Some(picker) = self.picker.take() else {
            return;
        };
        if picker.source == PickerSource::Search {
            self.clear_search();
        }
        if picker.preview_moved
            && let Some((orig_bid, orig_anchor, orig_page)) = picker.pre_preview_state
        {
            let pane = self.active_pane_mut();
            if pane.buffer_id == orig_bid {
                pane.anchor = orig_anchor;
                pane.active_page = orig_page;
                pane.just_jumped = true;
                pane.stop_smooth_scroll();
                self.schedule_renders_for_slot(self.active_slot);
            }
        }
    }

    pub fn commit_picker(&mut self, _secondary_action: bool) -> Vec<EngineEffect> {
        let Some(picker) = self.picker.take() else {
            return Vec::new();
        };
        let Some(cand) = picker.selected_candidate().cloned() else {
            return Vec::new();
        };

        // Restore pre-preview state before applying committed jump so Jump List records true origin!
        if picker.preview_moved
            && let Some((orig_bid, orig_anchor, orig_page)) = picker.pre_preview_state
        {
            let pane = self.active_pane_mut();
            if pane.buffer_id == orig_bid {
                pane.anchor = orig_anchor;
                pane.active_page = orig_page;
            }
        }

        let mut effects = Vec::new();
        match cand.payload {
            PickerPayload::Command {
                invocation,
                record_ex_mru,
            } => {
                if let Some(ex) = record_ex_mru {
                    self.record_ex_mru(ex);
                }
                self.enqueue_command(invocation);
                effects.extend(self.process_commands());
            }
            PickerPayload::Goto {
                page_idx,
                norm_y,
                record_ex_mru,
            } => {
                if let Some(ex) = record_ex_mru {
                    self.record_ex_mru(ex);
                }
                self.jump_to_page(self.active_slot, page_idx, norm_y, true);
            }
            PickerPayload::Buffer(bid) => {
                if let Some(buf) = self.buffers.get(bid) {
                    let path = buf.path.clone();
                    if let Err(err) = self.open_path_in_slot(&path, self.active_slot) {
                        let t = self.push_toast(
                            NotifySeverity::Error,
                            "Buffer switch failed",
                            err.to_string(),
                        );
                        effects.push(EngineEffect::Toast(t));
                    }
                }
            }
            PickerPayload::RecentFile(path) => {
                if let Err(err) = self.open_path_in_active_pane(&path) {
                    let t = self.push_toast(NotifySeverity::Error, "Open failed", err.to_string());
                    effects.push(EngineEffect::Toast(t));
                }
            }
            PickerPayload::Toc { page_idx, norm_y } => {
                self.jump_to_page(self.active_slot, page_idx, norm_y, true);
            }
            PickerPayload::Bookmark(bm) => {
                self.jump_to_bookmark_entry(&bm, &mut effects);
            }
            PickerPayload::SearchHit {
                page_idx,
                norm_y,
                hit_idx,
            } => {
                self.search.active_hit = Some(hit_idx);
                self.input_router.has_search_or_selection = true;
                self.jump_to_page(self.active_slot, page_idx, norm_y, true);
            }
            PickerPayload::Yank(text) => {
                effects.push(EngineEffect::CopyToClipboard(text));
                let t = self.push_toast(NotifySeverity::Ok, "Copied yank item", "");
                effects.push(EngineEffect::Toast(t));
            }
        }
        effects
    }

    fn record_ex_mru(&mut self, token: String) {
        self.mru_ex_commands.retain(|s| s != &token);
        self.mru_ex_commands.insert(0, token);
        if self.mru_ex_commands.len() > 50 {
            self.mru_ex_commands.truncate(50);
        }
    }

    pub fn handle_worker_event(&mut self, event: WorkerEvent) -> Vec<TileId> {
        match event {
            WorkerEvent::TileRendered {
                pane_id: _,
                tile_id,
                width,
                height,
                rgba,
            } => {
                let valid = self.buffers.get(tile_id.buffer_id).is_some_and(|b| {
                    buffer_generation(b.id) == tile_id.generation
                        && b.reload_epoch.0 == tile_id.reload_epoch
                });
                if !valid {
                    return Vec::new();
                }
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
                let mut size_changed = false;
                if let Some(buf) = self.buffers.get_mut(buffer_id)
                    && buffer_generation(buf.id) == generation
                    && buf.reload_epoch.0 == reload_epoch
                    && let Some(slot) = buf.page_sizes.get_mut(page_idx)
                {
                    size_changed = slot.width != size.width || slot.height != size.height;
                    *slot = size;
                }
                if size_changed {
                    // T2: only panes showing this buffer need re-render.
                    // A buffer in no pane needs nothing scheduled at all
                    // (scheduling all panes here was a per-measure storm
                    // for background buffers).
                    for pane in self.layout.iter() {
                        if pane.buffer_id == Some(buffer_id) {
                            self.schedule_renders_for_pane(pane);
                        }
                    }
                }
                Vec::new()
            }
            WorkerEvent::RenderFailed {
                pane_id: _,
                tile_id,
                error,
            } => {
                tracing::warn!(?tile_id, %error, "worker failed to rasterize page");
                Vec::new()
            }
            WorkerEvent::SearchProgress {
                buffer_id,
                search_gen,
                scanned_pages,
                total_pages,
                new_hits,
                done,
            } => {
                if search_gen != self.search.generation {
                    return Vec::new();
                }
                if self.active_pane().buffer_id != Some(buffer_id) {
                    return Vec::new();
                }
                self.search.scanned_pages = scanned_pages;
                self.search.total_pages = total_pages;
                self.search.done = done;
                let had_new_hits = !new_hits.is_empty();
                let hits_before = self.search.hits.len();
                self.search.append_streamed_hits(new_hits, done);
                if had_new_hits && self.search.active_hit.is_none() {
                    let pane = self.active_pane();
                    let cur_p = pane.anchor.anchor_page;
                    let cur_y = pane.anchor.norm_y;
                    let _ = self.search.step_relative(cur_p, cur_y, true);
                }
                // Q15: only clone the hits snapshot when a Search picker
                // is actually open, and even then only on `done` or when
                // the hit count crosses a 256-hit boundary — rebuilding
                // all candidates per batch stalled the UI thread.
                let refresh_picker = done || hits_before / 256 != self.search.hits.len() / 256;
                if refresh_picker
                    && self
                        .picker
                        .as_ref()
                        .is_some_and(|p| p.source == PickerSource::Search)
                {
                    let header_note = self.search_picker_header_note();
                    let hits_snapshot = self.search.hits.clone();
                    if let Some(picker) = &mut self.picker {
                        picker.refresh_search_results(&hits_snapshot, header_note);
                    }
                }
                Vec::new()
            }
            WorkerEvent::FileChangedOnDisk(path) => {
                if let Some(bid) = self.buffers.find_by_canonical_path(&path)
                    && let Some(buf) = self.buffers.get(bid)
                {
                    self.pool.mailbox().enqueue_verify_reload(VerifyReloadJob {
                        buffer_id: bid,
                        generation: buffer_generation(bid),
                        expected_epoch: buf.reload_epoch.0,
                        path: buf.path.clone(),
                    });
                }
                Vec::new()
            }
            WorkerEvent::ReloadVerified {
                buffer_id,
                generation,
                expected_epoch,
                snapshot,
            } => {
                let matches = self.buffers.get(buffer_id).is_some_and(|b| {
                    buffer_generation(b.id) == generation && b.reload_epoch.0 == expected_epoch
                });
                if !matches {
                    return Vec::new();
                }
                if let Some(new_epoch) = self.buffers.apply_reload_snapshot(buffer_id, snapshot) {
                    self.finish_buffer_reload(buffer_id, new_epoch, None);
                }
                self.tiles.take_evictions()
            }
            WorkerEvent::PipeFinished {
                name: _,
                title,
                output_mode,
                source_page,
                stdout_text,
                error_msg,
                temp_crop: _,
            } => {
                self.active_pipe = None;
                if let Some(err) = error_msg {
                    let _ = self.push_toast(NotifySeverity::Error, title, err);
                } else if let Some(stdout) = stdout_text {
                    match output_mode.as_str() {
                        "toast" => {
                            let summary: String =
                                stdout.lines().take(3).collect::<Vec<_>>().join(" ");
                            let _ = self.push_toast(NotifySeverity::Ok, title, summary);
                        }
                        "clipboard" | "replace" => {
                            self.record_yank(stdout.clone());
                            let _ = self.push_toast(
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
                                preferred_w: 520.0,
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
                calibre_books,
                error,
            } => {
                if let Some(err) = error {
                    let _ = self.push_toast(NotifySeverity::Warn, "Calibre query warning", err);
                }
                self.last_calibre_books = calibre_books;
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
                self.request_visible_covers_for_pane_id(pane_id);
                Vec::new()
            }
            WorkerEvent::CoverReady {
                item_key,
                width,
                height,
                rgba,
            } => {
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
            WorkerEvent::CoverFailed { item_key } => {
                self.cover_cache.mark_failed(&item_key);
                Vec::new()
            }
        }
    }

    pub fn enqueue_command(&mut self, inv: CommandInvocation) {
        self.command_queue.push(inv);
    }

    pub fn drain_pending_effects(&mut self) -> Vec<EngineEffect> {
        std::mem::take(&mut self.pending_effects)
    }

    pub fn process_commands(&mut self) -> Vec<EngineEffect> {
        let mut effects = std::mem::take(&mut self.pending_effects);
        let mut processed = 0usize;

        while let Some(inv) = self.command_queue.pop_capped(processed) {
            processed += 1;
            self.execute_command(inv, &mut effects);
        }

        effects.append(&mut self.pending_effects);
        let evictions = self.tiles.take_evictions();
        if !evictions.is_empty() {
            effects.push(EngineEffect::TileEvicted(evictions));
        }
        effects
    }

    fn execute_command(&mut self, inv: CommandInvocation, effects: &mut Vec<EngineEffect>) {
        let count = inv.count;
        match inv.name.as_str() {
            "app.quit" => {
                effects.push(EngineEffect::Quit);
            }
            "file.open_dialog" => {
                effects.push(EngineEffect::OpenFileDialog);
            }
            "file.open" => {
                if let Some(path_str) = inv.args.first() {
                    if let Err(err) = self.open_path_in_active_pane(Path::new(path_str)) {
                        let t =
                            self.push_toast(NotifySeverity::Error, "Open failed", err.to_string());
                        effects.push(EngineEffect::Toast(t));
                    }
                } else {
                    effects.push(EngineEffect::OpenFileDialog);
                }
            }
            "config.reload" => match self.reload_config() {
                Ok(()) => {
                    let t = self.push_toast(
                        NotifySeverity::Ok,
                        "Config reloaded",
                        "Preserved live WindowOverrides",
                    );
                    effects.push(EngineEffect::Toast(t));
                }
                Err(err) => {
                    let t = self.push_toast(NotifySeverity::Error, "Config reload failed", err);
                    effects.push(EngineEffect::Toast(t));
                }
            },
            "picker.commands" => self.open_picker(PickerSource::Commands),
            "picker.ex" => self.open_picker(PickerSource::ExCommand),
            "picker.buffers" => self.open_picker(PickerSource::Buffers),
            "picker.recent" => self.open_picker(PickerSource::RecentFiles),
            "picker.toc" => self.open_picker(PickerSource::Toc),
            "picker.bookmarks" => self.open_picker(PickerSource::Bookmarks),
            "picker.search" => self.open_picker(PickerSource::Search),
            "picker.yanks" => self.open_picker(PickerSource::Yanks),
            "analytics.open" => self.open_analytics_float(),
            "library.open" => {
                self.open_library_in_active_pane();
            }
            "library.left" => {
                let (pid, vw, vh) = {
                    let p = self.active_pane();
                    (p.id, p.last_viewport.0, p.last_viewport.1)
                };
                if let Some(lib) = self.active_pane_mut().library_mut() {
                    lib.move_left(vw, vh);
                }
                self.request_visible_covers_for_pane_id(pid);
            }
            "library.right" => {
                let (pid, vw, vh) = {
                    let p = self.active_pane();
                    (p.id, p.last_viewport.0, p.last_viewport.1)
                };
                let should_open = self
                    .active_pane_mut()
                    .library_mut()
                    .is_some_and(|lib| lib.move_right(vw, vh));
                if should_open {
                    self.open_selected_library_item(false, effects);
                } else {
                    self.request_visible_covers_for_pane_id(pid);
                }
            }
            "library.down" => {
                let (pid, vw, vh) = {
                    let p = self.active_pane();
                    (p.id, p.last_viewport.0, p.last_viewport.1)
                };
                if let Some(lib) = self.active_pane_mut().library_mut() {
                    lib.move_down(count.unwrap_or(1) as usize, vw, vh);
                }
                self.request_visible_covers_for_pane_id(pid);
            }
            "library.up" => {
                let (pid, vw, vh) = {
                    let p = self.active_pane();
                    (p.id, p.last_viewport.0, p.last_viewport.1)
                };
                if let Some(lib) = self.active_pane_mut().library_mut() {
                    lib.move_up(count.unwrap_or(1) as usize, vw, vh);
                }
                self.request_visible_covers_for_pane_id(pid);
            }
            "library.prev_section" => {
                let (pid, vw, vh) = {
                    let p = self.active_pane();
                    (p.id, p.last_viewport.0, p.last_viewport.1)
                };
                if let Some(lib) = self.active_pane_mut().library_mut() {
                    lib.prev_section(count.unwrap_or(1) as usize, vw, vh);
                }
                self.request_visible_covers_for_pane_id(pid);
            }
            "library.next_section" => {
                let (pid, vw, vh) = {
                    let p = self.active_pane();
                    (p.id, p.last_viewport.0, p.last_viewport.1)
                };
                if let Some(lib) = self.active_pane_mut().library_mut() {
                    lib.next_section(count.unwrap_or(1) as usize, vw, vh);
                }
                self.request_visible_covers_for_pane_id(pid);
            }
            "library.first" => {
                let (pid, vw, vh) = {
                    let p = self.active_pane();
                    (p.id, p.last_viewport.0, p.last_viewport.1)
                };
                if let Some(lib) = self.active_pane_mut().library_mut() {
                    lib.goto_first(count, vw, vh);
                }
                self.request_visible_covers_for_pane_id(pid);
            }
            "library.last" => {
                let (pid, vw, vh) = {
                    let p = self.active_pane();
                    (p.id, p.last_viewport.0, p.last_viewport.1)
                };
                if let Some(lib) = self.active_pane_mut().library_mut() {
                    lib.goto_last(count, vw, vh);
                }
                self.request_visible_covers_for_pane_id(pid);
            }
            "library.half_page_down" => {
                let (pid, vw, vh) = {
                    let p = self.active_pane();
                    (p.id, p.last_viewport.0, p.last_viewport.1)
                };
                if let Some(lib) = self.active_pane_mut().library_mut() {
                    lib.half_page_down(vw, vh);
                }
                self.request_visible_covers_for_pane_id(pid);
            }
            "library.half_page_up" => {
                let (pid, vw, vh) = {
                    let p = self.active_pane();
                    (p.id, p.last_viewport.0, p.last_viewport.1)
                };
                if let Some(lib) = self.active_pane_mut().library_mut() {
                    lib.half_page_up(vw, vh);
                }
                self.request_visible_covers_for_pane_id(pid);
            }
            "library.toggle_view" => {
                let (pid, vw, vh) = {
                    let p = self.active_pane();
                    (p.id, p.last_viewport.0, p.last_viewport.1)
                };
                if let Some(lib) = self.active_pane_mut().library_mut() {
                    lib.toggle_view_mode(vw, vh);
                }
                self.request_visible_covers_for_pane_id(pid);
            }
            "library.filter" => {
                if let Some(lib) = self.active_pane_mut().library_mut() {
                    lib.filter_editing = true;
                    lib.filter_locked = false;
                }
                self.refresh_selection_or_search_flag();
            }
            "library.filter_next" => {
                let (pid, vw, vh) = {
                    let p = self.active_pane();
                    (p.id, p.last_viewport.0, p.last_viewport.1)
                };
                if let Some(lib) = self.active_pane_mut().library_mut() {
                    lib.step_item(true, vw, vh);
                }
                self.request_visible_covers_for_pane_id(pid);
            }
            "library.filter_prev" => {
                let (pid, vw, vh) = {
                    let p = self.active_pane();
                    (p.id, p.last_viewport.0, p.last_viewport.1)
                };
                if let Some(lib) = self.active_pane_mut().library_mut() {
                    lib.step_item(false, vw, vh);
                }
                self.request_visible_covers_for_pane_id(pid);
            }
            "library.open_selected" => {
                self.open_selected_library_item(false, effects);
            }
            "library.open_selected_split" => {
                self.open_selected_library_item(true, effects);
            }
            "library.reload" => {
                let pid = self.active_pane().id;
                self.cover_cache.clear_failures();
                self.reload_library_in_pane(pid);
            }
            "library.delete_local" => {
                self.delete_selected_local_item(effects);
            }
            "link.follow" => self.enter_link_hints(false, effects),
            "link.peek" => self.enter_link_hints(true, effects),
            "mark.set_prompt" => {
                if self.active_pane().buffer_id.is_none() {
                    let t = self.push_toast(
                        NotifySeverity::Warn,
                        "No active document",
                        "Open a document before setting a bookmark",
                    );
                    effects.push(EngineEffect::Toast(t));
                } else {
                    self.mode = InputMode::MarkSet;
                }
            }
            "mark.jump_prompt" => {
                self.mode = InputMode::MarkJump;
            }
            "mark.set" => {
                if let Some(reg) = inv.args.first().and_then(|s| s.chars().next()) {
                    self.set_bookmark(reg, effects);
                } else {
                    self.mode = InputMode::MarkSet;
                }
            }
            "mark.del" => {
                if let Some(reg) = inv.args.first().and_then(|s| s.chars().next()) {
                    self.delete_bookmark(reg, effects);
                }
            }
            "view.set" => {
                self.execute_view_set(&inv.args, effects);
            }
            "view.toggle_zen" => {
                self.zen_mode = !self.zen_mode;
            }
            "view.toggle_smooth_scroll" => {
                let pane = self.active_pane_mut();
                let next = !pane.effective_view().smooth_scroll;
                pane.overrides.smooth_scroll = Some(next);
                if !next {
                    pane.stop_smooth_scroll();
                }
            }
            "view.toggle_dark" => {
                let pane = self.active_pane_mut();
                let current = pane.effective_view().shader;
                pane.overrides.shader = Some(if current == ShaderMode::Dark {
                    ShaderMode::None
                } else {
                    ShaderMode::Dark
                });
            }
            "view.toggle_shader" => {
                let pane = self.active_pane_mut();
                let next = match pane.effective_view().shader {
                    ShaderMode::None => ShaderMode::Dark,
                    ShaderMode::Dark => ShaderMode::Sepia,
                    ShaderMode::Sepia => ShaderMode::None,
                };
                pane.overrides.shader = Some(next);
            }
            "view.toggle_spread" => {
                let pane = self.active_pane_mut();
                let next = match pane.effective_view().spread {
                    SpreadMode::Single => SpreadMode::Dual,
                    SpreadMode::Dual => SpreadMode::Single,
                };
                pane.overrides.spread = Some(next);
                pane.anchor.anchor_page = pane.active_page;
                pane.anchor.norm_y = 0.0;
                pane.just_jumped = true;
                self.sync_analytics_for_active_pane(false);
                self.schedule_renders_for_slot(self.active_slot);
            }
            "view.toggle_spread_offset" => {
                let pane = self.active_pane_mut();
                let next = !pane.effective_view().spread_offset;
                pane.overrides.spread_offset = Some(next);
                pane.anchor.anchor_page = pane.active_page;
                pane.anchor.norm_y = 0.0;
                pane.just_jumped = true;
                self.sync_analytics_for_active_pane(false);
                self.schedule_renders_for_slot(self.active_slot);
            }
            "view.toggle_scroll_mode" => {
                let pane = self.active_pane_mut();
                let next = match pane.effective_view().scroll_mode {
                    ScrollMode::Continuous => ScrollMode::Paged,
                    ScrollMode::Paged => ScrollMode::Continuous,
                };
                pane.overrides.scroll_mode = Some(next);
                pane.anchor.anchor_page = pane.active_page;
                pane.anchor.norm_y = 0.0;
                pane.just_jumped = true;
                self.schedule_renders_for_slot(self.active_slot);
            }
            "view.toggle_direction" => {
                let pane = self.active_pane_mut();
                let next = match pane.effective_view().direction {
                    ReadingDirection::Ltr => ReadingDirection::Rtl,
                    ReadingDirection::Rtl => ReadingDirection::Ltr,
                };
                pane.overrides.direction = Some(next);
                self.schedule_renders_for_slot(self.active_slot);
            }
            "view.zoom_fit_width" => {
                let pane = self.active_pane_mut();
                pane.overrides.zoom_mode = Some(ZoomMode::FitWidth);
                self.schedule_renders_for_slot(self.active_slot);
            }
            "view.zoom_fit_page" => {
                let pane = self.active_pane_mut();
                pane.overrides.zoom_mode = Some(ZoomMode::FitPage);
                self.schedule_renders_for_slot(self.active_slot);
            }
            "view.zoom_in" => {
                self.step_zoom(self.active_slot, 1.15, inv.cursor_pane_pos);
            }
            "view.zoom_out" => {
                self.step_zoom(self.active_slot, 1.0 / 1.15, inv.cursor_pane_pos);
            }
            "nav.scroll_down" => {
                let step = self.config.raw.view.scroll_step_px * count.unwrap_or(1) as f32;
                let view = self.active_pane().effective_view();
                match view.scroll_mode {
                    ScrollMode::Paged => {
                        self.turn_row(self.active_slot, count.unwrap_or(1) as isize)
                    }
                    ScrollMode::Continuous => self.scroll_pane_by(self.active_slot, 0.0, step),
                }
            }
            "nav.scroll_up" => {
                let step = self.config.raw.view.scroll_step_px * count.unwrap_or(1) as f32;
                let view = self.active_pane().effective_view();
                match view.scroll_mode {
                    ScrollMode::Paged => {
                        self.turn_row(self.active_slot, -(count.unwrap_or(1) as isize))
                    }
                    ScrollMode::Continuous => self.scroll_pane_by(self.active_slot, 0.0, -step),
                }
            }
            "nav.scroll_left" => {
                self.pan_or_turn_horizontal(self.active_slot, -1, count.unwrap_or(1));
            }
            "nav.scroll_right" => {
                self.pan_or_turn_horizontal(self.active_slot, 1, count.unwrap_or(1));
            }
            "nav.half_page_down" => {
                let vh = self.active_pane().last_viewport.1;
                let view = self.active_pane().effective_view();
                match view.scroll_mode {
                    ScrollMode::Paged => self.turn_row(self.active_slot, 1),
                    ScrollMode::Continuous => self.scroll_pane_by(self.active_slot, 0.0, vh * 0.5),
                }
            }
            "nav.half_page_up" => {
                let vh = self.active_pane().last_viewport.1;
                let view = self.active_pane().effective_view();
                match view.scroll_mode {
                    ScrollMode::Paged => self.turn_row(self.active_slot, -1),
                    ScrollMode::Continuous => {
                        self.scroll_pane_by(self.active_slot, 0.0, -(vh * 0.5))
                    }
                }
            }
            "nav.next_page" => {
                self.turn_row(self.active_slot, count.unwrap_or(1) as isize);
            }
            "nav.prev_page" => {
                self.turn_row(self.active_slot, -(count.unwrap_or(1) as isize));
            }
            "nav.goto_first" => {
                let target = count.map(|c| c.saturating_sub(1)).unwrap_or(0);
                self.jump_to_page(self.active_slot, target, 0.0, true);
            }
            "nav.goto_last" => {
                if let Some(c) = count {
                    self.jump_to_page(self.active_slot, c.saturating_sub(1), 0.0, true);
                } else if let Some(bid) = self.active_pane().buffer_id
                    && let Some(buf) = self.buffers.get(bid)
                {
                    let last = buf.page_count().saturating_sub(1) as u32;
                    self.jump_to_page(self.active_slot, last, 0.0, true);
                }
            }
            "nav.goto" => {
                if let Some(arg) = inv.args.first()
                    && let Ok(p) = arg.parse::<u32>()
                {
                    self.jump_to_page(self.active_slot, p.saturating_sub(1), 0.0, true);
                }
            }
            "nav.jump_back" => {
                self.jump_back_in_active_pane();
            }
            "nav.jump_forward" => {
                self.jump_forward_in_active_pane();
            }
            "search.next" => {
                self.step_search(true, effects);
            }
            "search.prev" => {
                self.step_search(false, effects);
            }
            "search.clear" => {
                self.clear_search_and_selection();
            }
            "selection.yank" => {
                self.yank_selection(effects);
            }
            "mode.magnify" => {
                self.toggle_magnify(inv.cursor_pane_pos);
            }
            "magnify.exit" => {
                self.mode = InputMode::Normal;
                self.magnify = None;
            }
            "magnify.left" => self.nudge_magnify(-24.0, 0.0),
            "magnify.right" => self.nudge_magnify(24.0, 0.0),
            "magnify.up" => self.nudge_magnify(0.0, -24.0),
            "magnify.down" => self.nudge_magnify(0.0, 24.0),
            "magnify.narrow" => self.resize_magnify(-32.0, 0.0),
            "magnify.wider" => self.resize_magnify(32.0, 0.0),
            "magnify.shorter" => self.resize_magnify(0.0, -24.0),
            "magnify.taller" => self.resize_magnify(0.0, 24.0),
            "magnify.zoom_in" => self.zoom_magnify(true),
            "magnify.zoom_out" => self.zoom_magnify(false),
            "mode.region_select" => {
                self.enter_region_select(inv.args.first().cloned());
            }
            "sys.pipe" => {
                self.execute_sys_pipe(&inv.args, effects);
            }
            "pane.split_vertical" => {
                self.split_active();
                self.sync_mode_for_active_pane();
                self.sync_analytics_for_active_pane(false);
                self.sync_discord_immediate();
            }
            "pane.focus_next" => {
                if self.layout.is_dual() {
                    self.active_slot = match self.active_slot {
                        SplitSlot::Primary => SplitSlot::Secondary,
                        SplitSlot::Secondary => SplitSlot::Primary,
                    };
                    self.sync_mode_for_active_pane();
                    self.sync_analytics_for_active_pane(false);
                    self.sync_discord_immediate();
                }
            }
            "pane.focus_left" => {
                if self.layout.is_dual() {
                    self.active_slot = SplitSlot::Primary;
                    self.sync_mode_for_active_pane();
                    self.sync_analytics_for_active_pane(false);
                    self.sync_discord_immediate();
                }
            }
            "pane.focus_right" => {
                if self.layout.is_dual() {
                    self.active_slot = SplitSlot::Secondary;
                    self.sync_mode_for_active_pane();
                    self.sync_analytics_for_active_pane(false);
                    self.sync_discord_immediate();
                }
            }
            "pane.swap" => {
                self.layout.swap_panes();
                self.sync_mode_for_active_pane();
                self.sync_analytics_for_active_pane(false);
                self.sync_discord_immediate();
                self.schedule_all_pane_renders();
            }
            "pane.shrink" => {
                self.layout.adjust_ratio(-0.05);
                self.schedule_all_pane_renders();
            }
            "pane.grow" => {
                self.layout.adjust_ratio(0.05);
                self.schedule_all_pane_renders();
            }
            "pane.close" => {
                self.close_active_pane(effects);
                self.sync_mode_for_active_pane();
                self.sync_analytics_for_active_pane(false);
                self.sync_discord_immediate();
            }
            "buffer.close" => {
                self.close_active_buffer();
                self.sync_mode_for_active_pane();
                self.sync_analytics_for_active_pane(false);
                self.sync_discord_immediate();
            }
            _ => {
                tracing::debug!(cmd = %inv.name, "command not handled in current milestone");
            }
        }
    }

    fn execute_view_set(&mut self, args: &[String], effects: &mut Vec<EngineEffect>) {
        if args.len() < 2 {
            let t = self.push_toast(
                NotifySeverity::Warn,
                "Usage: :set <key> <value>",
                "Keys: shader, spread, spread_offset, direction, scroll_mode, zen",
            );
            effects.push(EngineEffect::Toast(t));
            return;
        }
        let key = args[0].as_str();
        let val = args[1].as_str();
        let pane = self.active_pane_mut();
        match key {
            "shader" => match val {
                "none" => pane.overrides.shader = Some(ShaderMode::None),
                "dark" => pane.overrides.shader = Some(ShaderMode::Dark),
                "sepia" => pane.overrides.shader = Some(ShaderMode::Sepia),
                _ => {
                    let t = self.push_toast(
                        NotifySeverity::Warn,
                        "Invalid shader",
                        format!("Expected none|dark|sepia, got '{val}'"),
                    );
                    effects.push(EngineEffect::Toast(t));
                }
            },
            "spread" => match val {
                "single" => {
                    pane.overrides.spread = Some(SpreadMode::Single);
                    self.schedule_renders_for_slot(self.active_slot);
                }
                "dual" => {
                    pane.overrides.spread = Some(SpreadMode::Dual);
                    self.schedule_renders_for_slot(self.active_slot);
                }
                _ => {}
            },
            "direction" => match val {
                "ltr" => {
                    pane.overrides.direction = Some(ReadingDirection::Ltr);
                    self.schedule_renders_for_slot(self.active_slot);
                }
                "rtl" => {
                    pane.overrides.direction = Some(ReadingDirection::Rtl);
                    self.schedule_renders_for_slot(self.active_slot);
                }
                _ => {}
            },
            "scroll_mode" => match val {
                "continuous" => {
                    pane.overrides.scroll_mode = Some(ScrollMode::Continuous);
                    self.schedule_renders_for_slot(self.active_slot);
                }
                "paged" => {
                    pane.overrides.scroll_mode = Some(ScrollMode::Paged);
                    self.schedule_renders_for_slot(self.active_slot);
                }
                _ => {}
            },
            "spread_offset" => {
                if let Ok(b) = val.parse::<bool>() {
                    pane.overrides.spread_offset = Some(b);
                    self.schedule_renders_for_slot(self.active_slot);
                }
            }
            "zen" => {
                if let Ok(b) = val.parse::<bool>() {
                    self.zen_mode = b;
                }
            }
            "smooth_scroll" => {
                if let Ok(b) = val.parse::<bool>() {
                    pane.overrides.smooth_scroll = Some(b);
                    if !b {
                        pane.stop_smooth_scroll();
                    }
                }
            }
            "font_family" => {
                let family = args[1..].join(" ");
                if !family.trim().is_empty() {
                    self.config.raw.theme.font_family = family;
                }
            }
            "epub.font_size" | "epub.page_width" | "epub.page_height" | "epub.line_height"
            | "epub.margin" => {
                let Ok(v) = val.parse::<f32>() else {
                    let t = self.push_toast(
                        NotifySeverity::Warn,
                        "Invalid number",
                        format!("Expected float for '{key}', got '{val}'"),
                    );
                    effects.push(EngineEffect::Toast(t));
                    return;
                };
                match key {
                    "epub.font_size" => self.config.raw.epub.font_size = v.clamp(6.0, 36.0),
                    "epub.page_width" => self.config.raw.epub.page_width = v.clamp(200.0, 1200.0),
                    "epub.page_height" => self.config.raw.epub.page_height = v.clamp(200.0, 1600.0),
                    "epub.line_height" => self.config.raw.epub.line_height = v.clamp(1.0, 3.0),
                    "epub.margin" => self.config.raw.epub.margin = v.clamp(0.0, 144.0),
                    _ => {}
                }
                self.reflow_open_epubs(effects);
            }
            _ => {
                let t = self.push_toast(
                    NotifySeverity::Warn,
                    "Unknown option",
                    format!("Unrecognized :set key '{key}'"),
                );
                effects.push(EngineEffect::Toast(t));
            }
        }
        // B-POS3: view changes can move the largest visible page.
        self.refresh_active_page(self.active_slot);
    }

    pub fn split_active(&mut self) {
        if self.layout.is_dual() {
            return;
        }
        let SplitLayout::Single(primary) = &self.layout else {
            return;
        };
        let mut secondary = primary.clone();
        secondary.id = self.pane_ids.alloc();
        secondary.jumplist = JumpList::new();
        secondary.stop_smooth_scroll();
        self.layout = SplitLayout::Dual {
            primary: primary.clone(),
            secondary,
            ratio: 0.5,
        };
        self.active_slot = SplitSlot::Secondary;
        self.schedule_all_pane_renders();
    }

    fn close_active_pane(&mut self, effects: &mut Vec<EngineEffect>) {
        let active_id = self.active_pane().id;
        match &self.layout {
            SplitLayout::Single(_) => {
                effects.push(EngineEffect::Quit);
            }
            SplitLayout::Dual {
                primary, secondary, ..
            } => {
                self.pool.mailbox().clear_pane(active_id);
                self.pane_ids.free(active_id);
                let survivor = match self.active_slot {
                    SplitSlot::Primary => secondary.clone(),
                    SplitSlot::Secondary => primary.clone(),
                };
                self.layout = SplitLayout::Single(survivor);
                self.active_slot = SplitSlot::Primary;
                self.schedule_all_pane_renders();
            }
        }
    }

    fn close_active_buffer(&mut self) {
        let Some(victim_bid) = self.active_pane().buffer_id else {
            return;
        };
        if let Some(removed) = self.buffers.remove(victim_bid)
            && let Some(w) = &self.watcher
        {
            w.unwatch(&removed.path);
        }
        self.text_cache.retain(|&(bid, _, _), _| bid != victim_bid);
        self.link_cache.retain(|&(bid, _, _), _| bid != victim_bid);
        self.main_docs.retain(|&(bid, _), _| bid != victim_bid);
        if self
            .selection
            .as_ref()
            .is_some_and(|s| s.buffer_id == victim_bid)
        {
            self.selection = None;
        }
        if self.active_pane().buffer_id == Some(victim_bid) {
            // B-S2: search hits belong to the closed buffer.
            self.clear_search();
        }
        self.tiles.evict_buffer(victim_bid);
        self.pool.mailbox().remove_buffer(victim_bid);

        let next_bid = self.buffers.mru_ids().first().copied();
        for pane in self.layout.iter_mut() {
            pane.jumplist.remove_buffer(victim_bid);
            if pane.buffer_id == Some(victim_bid) {
                if let Some(nbid) = next_bid {
                    pane.set_document(nbid);
                    if let Some(buf) = self.buffers.get(nbid) {
                        pane.base_view = self.config.view_settings_for_path(Some(&buf.path));
                    }
                } else {
                    pane.set_empty();
                }
                pane.anchor = ScrollAnchor::default();
                pane.active_page = 0;
                pane.overrides = Default::default();
            }
        }
        self.schedule_all_pane_renders();
    }

    pub fn scroll_pane_by(&mut self, slot: SplitSlot, dx: f32, dy: f32) {
        let pane = self.layout.active_pane(slot);
        let Some(bid) = pane.buffer_id else {
            return;
        };
        let Some(buf) = self.buffers.get(bid) else {
            return;
        };
        let view = pane.effective_view();
        let (vw, vh) = pane.last_viewport;
        let layout = compute_layout(
            buf,
            view.scroll_mode,
            view.zoom_mode,
            view.spread,
            view.direction,
            view.spread_offset,
            pane.anchor,
            pane.just_jumped,
            vw,
            vh,
        );
        let old_page = pane.active_page;
        let old_disp_sx = layout.scroll_x + pane.smooth_offset_x;
        let old_disp_sy = layout.scroll_y + pane.smooth_offset_y;
        let max_sx = (layout.total_width_px - vw).max(0.0);
        let max_sy = (layout.total_height_px + layout.overscroll_px - vh).max(0.0);
        let new_sx = (layout.scroll_x + dx).clamp(0.0, max_sx);
        let new_sy = (layout.scroll_y + dy).clamp(0.0, max_sy);

        let new_anchor = anchor_from_scroll(&layout, view.scroll_mode, new_sx, new_sy, vh);
        let new_layout = compute_layout(
            buf,
            view.scroll_mode,
            view.zoom_mode,
            view.spread,
            view.direction,
            view.spread_offset,
            new_anchor,
            false,
            vw,
            vh,
        );

        let pane_mut = self.layout.active_pane_mut(slot);
        pane_mut.anchor = new_anchor;
        pane_mut.active_page = new_layout.active_page;
        pane_mut.just_jumped = false;
        if view.smooth_scroll && view.scroll_mode == ScrollMode::Continuous {
            pane_mut.smooth_offset_x =
                (old_disp_sx - new_layout.scroll_x).clamp(-vw * 2.5, vw * 2.5);
            pane_mut.smooth_offset_y =
                (old_disp_sy - new_layout.scroll_y).clamp(-vh * 2.5, vh * 2.5);
        } else {
            pane_mut.stop_smooth_scroll();
        }
        if slot == self.active_slot {
            if old_page != new_layout.active_page {
                let is_seq = (new_layout.active_page as isize - old_page as isize).abs() <= 2;
                self.sync_analytics_for_active_pane(is_seq);
                self.schedule_discord_debounce();
            } else {
                self.analytics
                    .on_input_at(Instant::now(), now_unix_secs(), self.store.as_ref());
            }
        }
        self.persist_pane_doc_state(slot);
        self.schedule_renders_for_slot(slot);
    }

    pub fn any_pane_smooth_animating(&self) -> bool {
        self.layout
            .iter()
            .into_iter()
            .any(|p| p.is_smooth_animating())
    }

    pub fn step_smooth_scroll(&mut self, dt_secs: f32) -> bool {
        let mut still = false;
        for pane in self.layout.iter_mut() {
            if pane.is_smooth_animating() {
                still |= pane.step_smooth_scroll(dt_secs);
            }
        }
        still
    }

    fn pan_or_turn_horizontal(&mut self, slot: SplitSlot, dir_sign: isize, count: u32) {
        let pane = self.layout.active_pane(slot);
        let Some(bid) = pane.buffer_id else {
            return;
        };
        let Some(buf) = self.buffers.get(bid) else {
            return;
        };
        let view = pane.effective_view();
        let (vw, vh) = pane.last_viewport;
        let layout = compute_layout(
            buf,
            view.scroll_mode,
            view.zoom_mode,
            view.spread,
            view.direction,
            view.spread_offset,
            pane.anchor,
            pane.just_jumped,
            vw,
            vh,
        );

        let can_pan_h = layout.total_width_px > vw + 1.0;
        if view.scroll_mode == ScrollMode::Continuous || can_pan_h {
            let step = self.config.raw.view.scroll_step_px * count as f32 * dir_sign as f32;
            self.scroll_pane_by(slot, step, 0.0);
        } else {
            let row_delta = match view.direction {
                ReadingDirection::Ltr => dir_sign * count as isize,
                ReadingDirection::Rtl => -dir_sign * count as isize,
            };
            self.turn_row(slot, row_delta);
        }
    }

    pub fn turn_row(&mut self, slot: SplitSlot, row_delta: isize) {
        let pane = self.layout.active_pane(slot);
        let Some(bid) = pane.buffer_id else {
            return;
        };
        let Some(buf) = self.buffers.get(bid) else {
            return;
        };
        let view = pane.effective_view();
        let rows = build_spread_rows(
            &buf.page_sizes,
            view.spread,
            view.spread_offset,
            view.direction,
        );
        if rows.is_empty() {
            return;
        }
        let cur_row = row_index_for_page(&rows, pane.active_page);
        let target_row = (cur_row as isize + row_delta).clamp(0, rows.len() as isize - 1) as usize;
        if target_row == cur_row {
            // B-POS7: at the boundary (or zero delta) turning is a no-op;
            // jumping would snap the anchor back to the row top.
            return;
        }
        let target_page = rows[target_row].min_page();
        let is_seq = row_delta.abs() == 1;
        self.jump_to_page_inner(slot, target_page, 0.0, false, is_seq);
        // Q8/B-POS2: paged turns must persist the reading position.
        self.persist_pane_doc_state(slot);
    }

    pub fn jump_to_page(
        &mut self,
        slot: SplitSlot,
        page_0based: u32,
        norm_y: f32,
        record_jump: bool,
    ) {
        self.jump_to_page_inner(slot, page_0based, norm_y, record_jump, false);
    }

    fn jump_to_page_inner(
        &mut self,
        slot: SplitSlot,
        page_0based: u32,
        norm_y: f32,
        record_jump: bool,
        is_sequential: bool,
    ) {
        let pane = self.layout.active_pane(slot);
        let Some(bid) = pane.buffer_id else {
            return;
        };
        let Some(buf) = self.buffers.get(bid) else {
            return;
        };
        let clamped_page = page_0based.min(buf.page_count().saturating_sub(1) as u32);
        let origin_entry = JumpTarget::document(
            bid,
            pane.anchor.anchor_page,
            None,
            pane.anchor.norm_y,
            pane.anchor.norm_x,
        );

        let pane_mut = self.layout.active_pane_mut(slot);
        if record_jump {
            pane_mut.jumplist.push(origin_entry);
        }
        pane_mut.anchor = ScrollAnchor {
            anchor_page: clamped_page,
            norm_y: norm_y.clamp(0.0, 1.0),
            norm_x: 0.0,
        };
        pane_mut.active_page = clamped_page;
        pane_mut.just_jumped = true;
        pane_mut.stop_smooth_scroll();
        if slot == self.active_slot {
            self.sync_analytics_for_active_pane(is_sequential);
            self.schedule_discord_debounce();
        }
        if record_jump {
            self.persist_pane_doc_state(slot);
        }
        self.schedule_renders_for_slot(slot);
    }

    /// Transient jump used during Consult live preview (suppresses Jump List,
    /// SQLite writes, and `AdjacentPrefetch`).
    fn jump_to_page_transient(&mut self, slot: SplitSlot, page_0based: u32, norm_y: f32) {
        let pane = self.layout.active_pane(slot);
        let Some(bid) = pane.buffer_id else {
            return;
        };
        let Some(buf) = self.buffers.get(bid) else {
            return;
        };
        let clamped_page = page_0based.min(buf.page_count().saturating_sub(1) as u32);
        let pane_mut = self.layout.active_pane_mut(slot);
        pane_mut.anchor = ScrollAnchor {
            anchor_page: clamped_page,
            norm_y: norm_y.clamp(0.0, 1.0),
            norm_x: 0.0,
        };
        pane_mut.active_page = clamped_page;
        pane_mut.just_jumped = true;
        pane_mut.stop_smooth_scroll();
        self.schedule_renders_for_pane_impl(self.layout.active_pane(slot), false);
    }

    /// B-POS3: `active_page` is a layout-derived value; recompute it from
    /// the pane's current anchor/viewport instead of trusting the stale
    /// stored page after zoom, resize, or `:set` view changes.
    fn refresh_active_page(&mut self, slot: SplitSlot) {
        let pane = self.layout.active_pane(slot);
        let Some(bid) = pane.buffer_id else {
            return;
        };
        let view = pane.effective_view();
        let anchor = pane.anchor;
        let just_jumped = pane.just_jumped;
        let (vw, vh) = pane.last_viewport;
        let Some(buf) = self.buffers.get(bid) else {
            return;
        };
        let active_page = compute_layout(
            buf,
            view.scroll_mode,
            view.zoom_mode,
            view.spread,
            view.direction,
            view.spread_offset,
            anchor,
            just_jumped,
            vw,
            vh,
        )
        .active_page;
        self.layout.active_pane_mut(slot).active_page = active_page;
    }

    pub fn step_zoom(&mut self, slot: SplitSlot, factor: f32, cursor_pane_pos: Option<(f32, f32)>) {
        let pane = self.layout.active_pane(slot);
        let Some(bid) = pane.buffer_id else {
            return;
        };
        let Some(buf) = self.buffers.get(bid) else {
            return;
        };
        let view = pane.effective_view();
        let (vw, vh) = pane.last_viewport;
        let layout = compute_layout(
            buf,
            view.scroll_mode,
            view.zoom_mode,
            view.spread,
            view.direction,
            view.spread_offset,
            pane.anchor,
            pane.just_jumped,
            vw,
            vh,
        );
        let new_scale = (layout.scale * factor).clamp(MIN_ZOOM_SCALE, MAX_ZOOM_SCALE);
        let (cx, cy) = cursor_pane_pos.unwrap_or((vw * 0.5, vh * 0.5));
        let (new_zoom, new_anchor) = zoom_around_cursor(
            buf,
            view.scroll_mode,
            view.zoom_mode,
            new_scale,
            view.spread,
            view.direction,
            view.spread_offset,
            pane.anchor,
            vw,
            vh,
            cx,
            cy,
        );

        let pane_mut = self.layout.active_pane_mut(slot);
        pane_mut.overrides.zoom_mode = Some(new_zoom);
        pane_mut.anchor = new_anchor;
        pane_mut.just_jumped = false;
        pane_mut.stop_smooth_scroll();
        self.refresh_active_page(slot);
        self.persist_pane_doc_state(slot);
        self.schedule_renders_for_slot(slot);
    }

    pub fn jump_back_in_active_pane(&mut self) -> bool {
        let cur = {
            let pane = self.active_pane();
            if let Some(lib) = pane.library() {
                JumpTarget::library(lib.selected_key.clone().unwrap_or_default(), lib.scroll_y)
            } else if let Some(bid) = pane.buffer_id {
                JumpTarget::document(
                    bid,
                    pane.anchor.anchor_page,
                    None,
                    pane.anchor.norm_y,
                    pane.anchor.norm_x,
                )
            } else {
                return false;
            }
        };
        let target = self.active_pane_mut().jumplist.jump_back(cur);
        if let Some(entry) = target {
            self.apply_jump_entry(entry);
            true
        } else {
            false
        }
    }

    pub fn jump_forward_in_active_pane(&mut self) -> bool {
        let target = self.active_pane_mut().jumplist.jump_forward();
        if let Some(entry) = target {
            self.apply_jump_entry(entry);
            true
        } else {
            false
        }
    }

    fn apply_jump_entry(&mut self, entry: JumpTarget) {
        match entry {
            JumpTarget::Document {
                buffer_id,
                page,
                epub_uri: _,
                norm_y,
                norm_x,
            } => {
                let Some(buf) = self.buffers.get(buffer_id) else {
                    return;
                };
                let max_page = buf.page_count().saturating_sub(1) as u32;
                let clamped_page = page.min(max_page);
                let new_base = self.config.view_settings_for_path(Some(&buf.path));
                let switched = self.active_pane().buffer_id != Some(buffer_id);
                let pane = self.active_pane_mut();
                if switched {
                    pane.set_document(buffer_id);
                    pane.base_view = new_base;
                    pane.overrides = Default::default();
                }
                pane.anchor = ScrollAnchor {
                    anchor_page: clamped_page,
                    norm_y: norm_y.clamp(0.0, 1.0),
                    norm_x: norm_x.clamp(0.0, 1.0),
                };
                pane.active_page = clamped_page;
                pane.just_jumped = true;
                pane.stop_smooth_scroll();
                if switched {
                    self.buffers.touch_mru(buffer_id);
                }
                self.sync_mode_for_active_pane();
                self.sync_analytics_for_active_pane(false);
                if switched {
                    self.sync_discord_immediate();
                } else {
                    self.schedule_discord_debounce();
                }
                self.schedule_renders_for_slot(self.active_slot);
            }
            JumpTarget::Library { item_key, scroll_y } => {
                let pane_id = self.active_pane().id;
                let (vw, vh) = self.active_pane().last_viewport;
                let mut state = LibraryState::from_config(&self.config.raw.calibre);
                let (items, sections) = build_library_items_and_sections(
                    self.last_calibre_books.clone(),
                    &self.saved_docs,
                    &self.analytics,
                );
                state.set_data(items, sections);
                state.scroll_y = scroll_y.max(0.0);
                if !item_key.is_empty() {
                    let _ = state.select_by_key(&item_key, vw, vh);
                }
                self.active_pane_mut().set_library(state);
                self.sync_mode_for_active_pane();
                self.sync_analytics_for_active_pane(false);
                self.sync_discord_immediate();
                self.reload_library_in_pane(pane_id);
            }
        }
    }

    pub fn finish_buffer_reload(
        &mut self,
        buffer_id: BufferId,
        new_epoch: u64,
        proportional_progress: Option<f32>,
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
        // NOTE: stale-epoch tiles are deliberately NOT bulk-evicted here —
        // they are the zero-flicker fallback until their new-epoch
        // replacements render (evict_older_epochs_for_page on insert);
        // LRU pressure reclaims the rest. (B-R6 bulk eviction here would
        // blank revisited pages during the reload gap.)
        self.text_cache
            .retain(|&(bid, ep, _), _| bid != buffer_id || ep == new_epoch);
        self.link_cache
            .retain(|&(bid, ep, _), _| bid != buffer_id || ep == new_epoch);
        self.main_docs
            .retain(|&(bid, ep), _| bid != buffer_id || ep == new_epoch);
        if self
            .selection
            .as_ref()
            .is_some_and(|s| s.buffer_id == buffer_id && s.reload_epoch != new_epoch)
        {
            self.selection = None;
        }
        self.hovered_link = None;
        if self.active_pane().buffer_id == Some(buffer_id) {
            // B-S2: hits/rects are epoch-specific. `SearchProgress`
            // carries no epoch, so clearing + bumping the search
            // generation here drops any in-flight stale batches.
            self.clear_search();
        }

        for pane in self.layout.iter_mut() {
            if pane.buffer_id == Some(buffer_id) {
                if let Some(frac) = proportional_progress {
                    let f = frac.clamp(0.0, 0.9999) * page_count as f32;
                    let target_p = (f.floor() as usize).min(page_count - 1) as u32;
                    let ny = f.fract().clamp(0.0, 1.0);
                    pane.active_page = target_p;
                    pane.anchor = ScrollAnchor {
                        anchor_page: target_p,
                        norm_y: ny,
                        norm_x: 0.0,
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
            let jobs = unmeasured
                .into_iter()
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
            self.pool.mailbox().enqueue_measure_jobs(jobs);
        }
        self.schedule_all_pane_renders();
        self.refresh_selection_or_search_flag();
    }

    pub fn reflow_open_epubs(&mut self, effects: &mut Vec<EngineEffect>) {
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
            let old_count = buf.page_count().max(1) as f32;
            let prog = self
                .layout
                .iter()
                .into_iter()
                .find(|p| p.buffer_id == Some(bid))
                .map(|p| (p.anchor.anchor_page as f32 + p.anchor.norm_y) / old_count);

            match open_mupdf_document(&path, &epub_cfg) {
                Ok((doc, snapshot)) => {
                    if let Some(new_epoch) = self.buffers.apply_reload_snapshot(bid, snapshot) {
                        self.main_docs.insert((bid, new_epoch), doc);
                        self.finish_buffer_reload(bid, new_epoch, prog);
                    }
                }
                Err(err) => {
                    let t = self.push_toast(
                        NotifySeverity::Error,
                        "EPUB reflow failed",
                        err.to_string(),
                    );
                    effects.push(EngineEffect::Toast(t));
                }
            }
        }
    }

    pub fn start_search(&mut self, query: String) {
        self.search.generation += 1;
        let gen_id = self.search.generation;
        self.search.active_gen.store(gen_id, Ordering::Relaxed);
        self.search.query = query.clone();
        self.search.buffer_id = None;
        self.search.hits.clear();
        self.search.active_hit = None;
        self.search.scanned_pages = 0;

        let trimmed = query.trim().to_owned();
        if trimmed.is_empty() {
            self.search.total_pages = 0;
            self.search.done = true;
            if let Some(picker) = &mut self.picker
                && picker.source == PickerSource::Search
            {
                picker.refresh_search_results(&[], None);
            }
            self.refresh_selection_or_search_flag();
            return;
        }

        let Some(bid) = self.active_pane().buffer_id else {
            self.search.total_pages = 0;
            self.search.done = true;
            return;
        };
        let Some(buf) = self.buffers.get(bid) else {
            return;
        };

        let total_pages = buf.page_count();
        let job = SearchDocumentJob {
            buffer_id: bid,
            generation: buffer_generation(bid),
            reload_epoch: buf.reload_epoch.0,
            search_gen: gen_id,
            active_search_gen: Arc::clone(&self.search.active_gen),
            path: buf.path.clone(),
            format: buf.format,
            query: trimmed,
            total_pages,
            cbz_remap: buf.cbz_remap.clone(),
        };

        self.search.buffer_id = Some(bid);
        self.search.total_pages = total_pages as u32;
        self.search.done = false;
        self.refresh_selection_or_search_flag();

        let note = self.search_picker_header_note();
        if let Some(picker) = &mut self.picker
            && picker.source == PickerSource::Search
        {
            picker.refresh_search_results(&[], note);
        }

        self.pool.mailbox().enqueue_search_job(job);
    }

    pub fn clear_search(&mut self) {
        // Invalidate any pending debounced search start.
        self.search_debounce_seq += 1;
        self.search.generation += 1;
        self.search
            .active_gen
            .store(self.search.generation, Ordering::Relaxed);
        self.search.query.clear();
        self.search.buffer_id = None;
        self.search.hits.clear();
        self.search.active_hit = None;
        self.search.scanned_pages = 0;
        self.search.total_pages = 0;
        self.search.done = true;
        self.refresh_selection_or_search_flag();
    }

    /// Debounce expiry for search typing: start the scan only for the
    /// latest seq, only while the Search picker is still open.
    pub fn on_search_debounce_timer(&mut self, seq: u64) {
        if seq != self.search_debounce_seq {
            return;
        }
        let Some(picker) = &self.picker else {
            return;
        };
        if picker.source != PickerSource::Search {
            return;
        }
        let query = picker.query.clone();
        if query.trim().chars().count() < 2 {
            return;
        }
        self.start_search(query);
    }

    pub fn clear_search_and_selection(&mut self) {
        self.clear_search();
        self.selection = None;
        if let Some(lib) = self.active_pane_mut().library_mut()
            && (!lib.filter_query.is_empty() || lib.filter_editing || lib.filter_locked)
        {
            let pid = self.active_pane().id;
            if let Some(l) = self.active_pane_mut().library_mut() {
                l.clear_filter();
            }
            self.request_visible_covers_for_pane_id(pid);
        }
        self.refresh_selection_or_search_flag();
    }

    fn refresh_selection_or_search_flag(&mut self) {
        let lib_filter_active = self
            .active_pane()
            .library()
            .is_some_and(|l| l.filter_locked || !l.filter_query.is_empty());
        self.input_router.has_search_or_selection =
            self.selection.is_some() || !self.search.query.trim().is_empty() || lib_filter_active;
    }

    pub fn step_search(&mut self, forward: bool, effects: &mut Vec<EngineEffect>) {
        // Ownership guard: hits belong to the buffer the search started in.
        // Focus/swap/jumplist switches can change the active buffer without
        // clearing search — never jump on another buffer's hits.
        if self.search.buffer_id.is_some() && self.search.buffer_id != self.active_pane().buffer_id
        {
            self.clear_search();
            return;
        }
        let pane = self.active_pane();
        let cur_p = pane.anchor.anchor_page;
        let cur_y = pane.anchor.norm_y;
        let Some((idx, wrapped)) = self.search.step_relative(cur_p, cur_y, forward) else {
            return;
        };
        if let Some(hit) = self.search.hits.get(idx).cloned() {
            self.jump_to_page(self.active_slot, hit.page_idx, hit.norm_y, true);
        }
        if wrapped {
            let t = self.push_toast(
                NotifySeverity::Info,
                "Search wrapped",
                if forward {
                    "Wrapped around to first match"
                } else {
                    "Wrapped around to last match"
                },
            );
            effects.push(EngineEffect::Toast(t));
        }
    }

    pub fn ensure_page_text(
        &mut self,
        buffer_id: BufferId,
        page_idx: u32,
    ) -> Option<&PageTextData> {
        let (path, format, epoch, mu_idx) = {
            let buf = self.buffers.get(buffer_id)?;
            if page_idx as usize >= buf.page_count() {
                return None;
            }
            (
                buf.path.clone(),
                buf.format,
                buf.reload_epoch.0,
                buf.mupdf_page_index(page_idx as usize),
            )
        };
        let key = (buffer_id, epoch, page_idx);
        if !self.text_cache.contains_key(&key) {
            let doc_key = (buffer_id, epoch);
            let data = if let Some(doc) = self.main_docs.get(&doc_key) {
                extract_page_text_from_doc(doc, mu_idx).unwrap_or_default()
            } else if let Ok(doc) =
                crate::buffer::open_doc_with_epub_cfg(&path, format, &self.config.raw.epub)
            {
                let res = extract_page_text_from_doc(&doc, mu_idx).unwrap_or_default();
                self.main_docs.insert(doc_key, doc);
                res
            } else {
                extract_page_text(&path, format, &self.config.raw.epub, mu_idx).unwrap_or_default()
            };
            self.text_cache.insert(key, data);
        }
        self.text_cache.get(&key)
    }

    pub fn ensure_page_links(&mut self, buffer_id: BufferId, page_idx: u32) -> &[PageLink] {
        let maybe_meta = self.buffers.get(buffer_id).and_then(|buf| {
            (page_idx as usize).lt(&buf.page_count()).then(|| {
                (
                    buf.path.clone(),
                    buf.format,
                    buf.reload_epoch.0,
                    buf.mupdf_page_index(page_idx as usize),
                )
            })
        });
        let Some((path, format, epoch, mu_idx)) = maybe_meta else {
            return &[];
        };
        let key = (buffer_id, epoch, page_idx);
        if !self.link_cache.contains_key(&key) {
            let doc_key = (buffer_id, epoch);
            let links = if let Some(doc) = self.main_docs.get(&doc_key) {
                extract_page_links_from_doc(doc, page_idx, mu_idx).unwrap_or_default()
            } else if let Ok(doc) =
                crate::buffer::open_doc_with_epub_cfg(&path, format, &self.config.raw.epub)
            {
                let res = extract_page_links_from_doc(&doc, page_idx, mu_idx).unwrap_or_default();
                self.main_docs.insert(doc_key, doc);
                res
            } else {
                extract_page_links(&path, format, &self.config.raw.epub, page_idx, mu_idx)
                    .unwrap_or_default()
            };
            self.link_cache.insert(key, links);
        }
        self.link_cache
            .get(&key)
            .map(|v| v.as_slice())
            .unwrap_or(&[])
    }

    pub fn page_point_at_pane_pos(
        &self,
        slot: SplitSlot,
        pane_pos: (f32, f32),
    ) -> Option<(BufferId, u64, u32, f32, f32)> {
        let pane = self.layout.active_pane(slot);
        let bid = pane.buffer_id?;
        let buf = self.buffers.get(bid)?;
        let view = pane.effective_view();
        let (vw, vh) = pane.last_viewport;
        let layout = compute_layout(
            buf,
            view.scroll_mode,
            view.zoom_mode,
            view.spread,
            view.direction,
            view.spread_offset,
            pane.anchor,
            pane.just_jumped,
            vw,
            vh,
        );
        let (px, py) = pane_pos;
        for row in &layout.rows {
            for p in &row.pages {
                let left = p.doc_x - layout.scroll_x;
                let top = p.doc_y - layout.scroll_y;
                if px >= left && px <= left + p.width_px && py >= top && py <= top + p.height_px {
                    let nx = ((px - left) / p.width_px.max(1.0)).clamp(0.0, 1.0);
                    let ny = ((py - top) / p.height_px.max(1.0)).clamp(0.0, 1.0);
                    return Some((bid, buf.reload_epoch.0, p.page_idx, nx, ny));
                }
            }
        }
        None
    }

    pub fn link_at_pane_pos(&mut self, pane_id: PaneId, pane_pos: (f32, f32)) -> Option<PageLink> {
        let slot = self.slot_for_pane_id(pane_id)?;
        let (bid, _epoch, page_idx, nx, ny) = self.page_point_at_pane_pos(slot, pane_pos)?;
        let links = self.ensure_page_links(bid, page_idx);
        links
            .iter()
            .find(|l| {
                nx >= l.rect_norm[0]
                    && nx <= l.rect_norm[2]
                    && ny >= l.rect_norm[1]
                    && ny <= l.rect_norm[3]
            })
            .cloned()
    }

    pub fn on_pane_pointer_moved(
        &mut self,
        pane_id: PaneId,
        pane_pos: (f32, f32),
    ) -> Vec<EngineEffect> {
        let mut effects = Vec::new();
        self.last_pane_cursor_pos = Some(pane_pos);

        if self.mode == InputMode::Magnify
            && let Some(slot) = self.slot_for_pane_id(pane_id)
            && slot == self.active_slot
        {
            let (vw, vh) = self.active_pane().last_viewport;
            if let Some(mag) = &mut self.magnify {
                mag.on_mouse_move(pane_pos, vw, vh);
            }
            self.schedule_renders_for_slot(slot);
            return effects;
        }

        if self.mode == InputMode::RegionSelect {
            if let Some(reg) = &mut self.region_select
                && reg.pane_id == pane_id
                && reg.start_pos.is_some()
            {
                reg.cur_pos = Some(pane_pos);
            }
            return effects;
        }

        let prev_link = self.hovered_link.as_ref().map(|(_, l)| l.clone());
        let link = self.link_at_pane_pos(pane_id, pane_pos);
        self.hovered_link = link.clone().map(|l| (pane_id, l));

        // 250ms hover grace bridge over link OR Tier 1 card.
        if let Some(l) = &link {
            let is_peekable =
                matches!(l.target, LinkTarget::Internal { .. }) || l.uri.contains('#');
            if is_peekable {
                // Q14: identity is uri + source page + target + rect, not
                // uri alone (internal links commonly share `uri == ""`).
                let same_link = prev_link.as_ref().is_some_and(|p| {
                    p.uri == l.uri
                        && p.source_page == l.source_page
                        && p.target == l.target
                        && p.rect_norm == l.rect_norm
                }) && self
                    .float
                    .as_ref()
                    .is_some_and(|f| f.tier == FloatTier::Tier1Hover);
                if same_link {
                    if let Some(f) = &mut self.float {
                        f.pointer_over_link = true;
                        self.hover_grace_seq += 1;
                        f.hover_seq = self.hover_grace_seq;
                    }
                } else if self
                    .float
                    .as_ref()
                    .is_none_or(|f| f.tier == FloatTier::Tier1Hover)
                {
                    let anchor = self
                        .link_pane_rect(pane_id, l)
                        .unwrap_or([pane_pos.0, pane_pos.1, 20.0, 16.0]);
                    self.open_link_peek_float(pane_id, l, anchor, FloatTier::Tier1Hover);
                }
            }
        } else if let Some(f) = &mut self.float
            && f.tier == FloatTier::Tier1Hover
            && f.pointer_over_link
        {
            f.pointer_over_link = false;
            if !f.pointer_over_card {
                self.hover_grace_seq += 1;
                f.hover_seq = self.hover_grace_seq;
                effects.push(EngineEffect::StartHoverGraceTimer(f.hover_seq));
            }
        }

        if let Some((ox, oy)) = self.pointer_drag_origin
            && !self.pointer_drag_moved
        {
            let dx = pane_pos.0 - ox;
            let dy = pane_pos.1 - oy;
            if dx * dx + dy * dy >= 16.0 {
                self.pointer_drag_moved = true;
                // Trigger selection guard if user starts dragging on an image/scanned page!
                if self.selection.as_ref().is_none_or(|s| !s.is_dragging)
                    && let Some(slot) = self.slot_for_pane_id(pane_id)
                    && let Some((bid, epoch, page_idx, nx, ny)) =
                        self.page_point_at_pane_pos(slot, pane_pos)
                {
                    if let Some(text) = self.ensure_page_text(bid, page_idx)
                        && let Some(idx) = hit_test_char(text, nx, ny)
                    {
                        self.selection = Some(SelectionState {
                            buffer_id: bid,
                            reload_epoch: epoch,
                            page_idx,
                            anchor_idx: idx,
                            head_idx: idx,
                            is_dragging: true,
                        });
                        self.refresh_selection_or_search_flag();
                    } else {
                        self.pointer_drag_origin = None;
                        let t = self.push_toast(
                            NotifySeverity::Warn,
                            "No text layer",
                            "No text layer — use OCR pipe",
                        );
                        effects.push(EngineEffect::Toast(t));
                    }
                }
            }
        }

        if let Some((sel_bid, sel_epoch, sel_page)) = self
            .selection
            .as_ref()
            .filter(|s| s.is_dragging)
            .map(|s| (s.buffer_id, s.reload_epoch, s.page_idx))
            && let Some(slot) = self.slot_for_pane_id(pane_id)
            && let Some((bid, epoch, page_idx, nx, ny)) =
                self.page_point_at_pane_pos(slot, pane_pos)
            && bid == sel_bid
            && epoch == sel_epoch
            && page_idx == sel_page
            && let Some(text) = self.ensure_page_text(sel_bid, sel_page)
            && let Some(idx) = hit_test_char(text, nx, ny)
            && let Some(s) = &mut self.selection
        {
            s.head_idx = idx;
        }
        effects
    }

    pub fn on_pane_pointer_down(
        &mut self,
        pane_id: PaneId,
        pane_pos: (f32, f32),
    ) -> Vec<EngineEffect> {
        let mut effects = Vec::new();
        self.last_pane_cursor_pos = Some(pane_pos);

        if self.mode == InputMode::RegionSelect {
            self.region_select = Some(RegionSelectState {
                pipe_name: self
                    .region_select
                    .as_ref()
                    .and_then(|r| r.pipe_name.clone()),
                pane_id,
                start_pos: Some(pane_pos),
                cur_pos: Some(pane_pos),
            });
            return effects;
        }

        if self.mode == InputMode::Magnify {
            return effects;
        }

        // Dismiss `dismiss_on_unhandled` Tier 3 float when clicking document outside it.
        if self
            .float
            .as_ref()
            .is_some_and(|f| f.tier == FloatTier::Tier3Focused && f.dismiss_on_unhandled())
        {
            self.float = None;
        }

        let now = Instant::now();
        let click_count = match self.click_state {
            Some((prev_t, prev_pos, prev_cnt))
                if now.duration_since(prev_t) <= Duration::from_millis(380)
                    && (pane_pos.0 - prev_pos.0).hypot(pane_pos.1 - prev_pos.1) <= 6.0 =>
            {
                (prev_cnt % 3) + 1
            }
            _ => 1,
        };
        self.click_state = Some((now, pane_pos, click_count));
        self.pointer_drag_moved = false;
        self.pointer_drag_origin = Some(pane_pos);

        let Some(slot) = self.slot_for_pane_id(pane_id) else {
            return effects;
        };
        let Some((bid, epoch, page_idx, nx, ny)) = self.page_point_at_pane_pos(slot, pane_pos)
        else {
            self.selection = None;
            self.refresh_selection_or_search_flag();
            return effects;
        };

        if click_count == 2
            && let Some(link) = self.link_at_pane_pos(pane_id, pane_pos)
            && let LinkTarget::Internal {
                page_idx: tp,
                norm_y,
                ..
            } = link.target
        {
            // Double-clicking an internal link jumps immediately and closes peek float.
            self.float = None;
            self.jump_to_page(slot, tp, norm_y.unwrap_or(0.0), true);
            return effects;
        }

        if click_count >= 2 {
            if let Some(text) = self.ensure_page_text(bid, page_idx)
                && let Some(idx) = hit_test_char(text, nx, ny)
            {
                let (anchor_idx, head_idx) = if click_count == 2 {
                    word_bounds_around(text, idx)
                } else {
                    line_bounds_around(text, idx)
                };
                self.selection = Some(SelectionState {
                    buffer_id: bid,
                    reload_epoch: epoch,
                    page_idx,
                    anchor_idx,
                    head_idx,
                    is_dragging: false,
                });
                self.refresh_selection_or_search_flag();
            } else {
                let t = self.push_toast(
                    NotifySeverity::Warn,
                    "No text layer",
                    "No text layer — use OCR pipe",
                );
                effects.push(EngineEffect::Toast(t));
            }
        } else {
            let over_link = self.link_at_pane_pos(pane_id, pane_pos).is_some();
            if !over_link
                && let Some(text) = self.ensure_page_text(bid, page_idx)
                && !text.chars.is_empty()
                && let Some(idx) = hit_test_char(text, nx, ny)
            {
                self.selection = Some(SelectionState {
                    buffer_id: bid,
                    reload_epoch: epoch,
                    page_idx,
                    anchor_idx: idx,
                    head_idx: idx,
                    is_dragging: true,
                });
            }
        }
        effects
    }

    pub fn on_pane_pointer_up(
        &mut self,
        pane_id: PaneId,
        pane_pos: (f32, f32),
    ) -> Vec<EngineEffect> {
        let mut effects = Vec::new();
        if self.mode == InputMode::RegionSelect {
            return self.finish_region_select(pane_id, pane_pos);
        }
        if self.mode == InputMode::Magnify {
            return effects;
        }

        let was_drag = self.pointer_drag_moved;
        self.pointer_drag_origin = None;
        self.pointer_drag_moved = false;

        let click_count = self.click_state.map(|(_, _, c)| c).unwrap_or(1);

        if let Some(sel) = &mut self.selection
            && sel.is_dragging
        {
            sel.is_dragging = false;
            if !was_drag && click_count == 1 && sel.anchor_idx == sel.head_idx {
                self.selection = None;
            }
        } else if !was_drag && click_count == 1 {
            self.selection = None;
        }
        self.refresh_selection_or_search_flag();

        if !was_drag
            && click_count == 1
            && let Some(link) = self.link_at_pane_pos(pane_id, pane_pos)
            && let Some(slot) = self.slot_for_pane_id(pane_id)
        {
            match link.target {
                LinkTarget::External(url) => {
                    effects.extend(self.launch_external_url(&url));
                }
                LinkTarget::Internal {
                    page_idx, norm_y, ..
                } => {
                    self.float = None;
                    self.jump_to_page(slot, page_idx, norm_y.unwrap_or(0.0), true);
                }
            }
        }
        effects
    }

    pub fn launch_external_url(&mut self, url: &str) -> Vec<EngineEffect> {
        let mut effects = Vec::new();
        match open::that_detached(url) {
            Ok(()) => {
                let t = self.push_toast(NotifySeverity::Info, "Opened external link", url);
                effects.push(EngineEffect::Toast(t));
            }
            Err(err) => {
                let t = self.push_toast(
                    NotifySeverity::Error,
                    "Failed to open link",
                    format!("{url}: {err}"),
                );
                effects.push(EngineEffect::Toast(t));
            }
        }
        effects
    }

    pub fn yank_selection(&mut self, effects: &mut Vec<EngineEffect>) {
        let Some(sel) = self.selection.clone() else {
            return;
        };
        let Some(text) = self.ensure_page_text(sel.buffer_id, sel.page_idx) else {
            return;
        };
        let yanked = sel.yank_text(text);
        if yanked.is_empty() {
            return;
        }
        self.record_yank(yanked.clone());
        effects.push(EngineEffect::CopyToClipboard(yanked));
        self.selection = None;
        self.refresh_selection_or_search_flag();
        let t = self.push_toast(NotifySeverity::Ok, "Yanked selection", "");
        effects.push(EngineEffect::Toast(t));
    }

    pub fn record_yank(&mut self, text: String) {
        let (src_path, src_page) = {
            let pane = self.active_pane();
            (
                pane.buffer_id
                    .and_then(|id| self.buffers.get(id))
                    .map(|b| b.path.clone()),
                pane.active_page,
            )
        };
        if let Some(store) = &self.store {
            store.push_yank(text.clone(), src_path, src_page);
        }
        self.yank_ring.retain(|s| s != &text);
        self.yank_ring.insert(0, text);
        if self.yank_ring.len() > 200 {
            self.yank_ring.truncate(200);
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
        // Q8/B-POS2: persist every pane's position (paged turns in a
        // non-active pane included) before flushing the store.
        let slots: Vec<SplitSlot> = match &self.layout {
            SplitLayout::Single(_) => vec![SplitSlot::Primary],
            SplitLayout::Dual { .. } => vec![SplitSlot::Primary, SplitSlot::Secondary],
        };
        // Same-buffer dual: both panes persist to the same store key, so
        // persisting Secondary after Primary would let a never-scrolled
        // secondary overwrite the primary's fresher position. Persist only
        // the primary in that case (scrolls already persist live anyway).
        let primary_buffer = self.layout.active_pane(SplitSlot::Primary).buffer_id;
        for slot in slots {
            if slot == SplitSlot::Secondary
                && primary_buffer.is_some()
                && self.layout.active_pane(slot).buffer_id == primary_buffer
            {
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
        let rows = build_spread_rows(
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

    pub fn open_analytics_float(&mut self) {
        let now = Instant::now();
        let now_unix = now_unix_secs();
        self.analytics
            .on_input_at(now, now_unix, self.store.as_ref());
        let pane = self.active_pane();
        let pane_id = pane.id;
        let (vw, vh) = pane.last_viewport;
        let active_page = pane.active_page;
        let active_buf = pane.buffer_id.and_then(|bid| self.buffers.get(bid));
        let snapshot = self
            .analytics
            .build_overlay_snapshot(active_buf, active_page, now_unix);
        self.float = Some(FloatSurfaceState {
            pane_id,
            tier: FloatTier::Tier3Focused,
            anchor_pane_rect: [vw * 0.5 - 260.0, vh * 0.5 - 230.0, 520.0, 460.0],
            preferred_w: 520.0,
            preferred_h: 460.0,
            hover_seq: self.hover_grace_seq,
            pointer_over_link: false,
            pointer_over_card: false,
            payload: FloatPayload::Analytics {
                snapshot,
                selected_idx: 0,
            },
        });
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
            .map(|n| format!("PIPE:{}", n.to_ascii_uppercase()))
    }

    fn toggle_magnify(&mut self, cursor_pos: Option<(f32, f32)>) {
        if self.mode == InputMode::Magnify {
            self.mode = InputMode::Normal;
            self.magnify = None;
        } else {
            let (vw, vh) = self.active_pane().last_viewport;
            self.mode = InputMode::Magnify;
            self.magnify = Some(MagnifyState::centered_in(
                vw,
                vh,
                cursor_pos.or(self.last_pane_cursor_pos),
            ));
            self.schedule_renders_for_slot(self.active_slot);
        }
    }

    fn nudge_magnify(&mut self, dx: f32, dy: f32) {
        if self.mode != InputMode::Magnify {
            return;
        }
        let (vw, vh) = self.active_pane().last_viewport;
        let last_mouse = self.last_pane_cursor_pos.unwrap_or((vw * 0.5, vh * 0.5));
        if let Some(mag) = &mut self.magnify {
            mag.move_reticle(dx, dy, vw, vh, last_mouse);
        }
        self.schedule_renders_for_slot(self.active_slot);
    }

    fn resize_magnify(&mut self, dw: f32, dh: f32) {
        if let Some(mag) = &mut self.magnify {
            mag.resize_box(dw, dh);
        }
    }

    pub fn zoom_magnify(&mut self, zoom_in: bool) {
        if let Some(mag) = &mut self.magnify {
            mag.step_zoom(zoom_in);
        }
        self.schedule_renders_for_slot(self.active_slot);
    }

    fn enter_region_select(&mut self, pipe_name: Option<String>) {
        let pane_id = self.active_pane().id;
        self.mode = InputMode::RegionSelect;
        self.region_select = Some(RegionSelectState {
            pipe_name,
            pane_id,
            start_pos: None,
            cur_pos: None,
        });
    }

    fn finish_region_select(&mut self, pane_id: PaneId, end_pos: (f32, f32)) -> Vec<EngineEffect> {
        let mut effects = Vec::new();
        if let Some(reg) = &mut self.region_select {
            reg.cur_pos = Some(end_pos);
        }
        let reg_opt = self.region_select.take();
        self.mode = InputMode::Normal;

        let Some(reg) = reg_opt else {
            return effects;
        };
        let Some([x0, y0, w, h]) = reg.normalized_pane_rect() else {
            return effects;
        };
        if w <= 12.0 || h <= 12.0 {
            return effects;
        }
        let Some(slot) = self.slot_for_pane_id(pane_id) else {
            return effects;
        };
        let Some((bid, _epoch, page_idx, nx0, ny0)) = self.page_point_at_pane_pos(slot, (x0, y0))
        else {
            return effects;
        };
        // The far corner may land in the page margin (or on the next page)
        // when the drag overshoots the page edge by a few px. Shrink the
        // rect toward the near corner until the far corner resolves onto
        // the start page instead of silently discarding the capture.
        let mut end = (x0 + w, y0 + h);
        let mut resolved: Option<(f32, f32)> = None;
        for _ in 0..64 {
            match self.page_point_at_pane_pos(slot, end) {
                Some((bid2, _ep2, page2, nx, ny)) if bid2 == bid && page2 == page_idx => {
                    resolved = Some((nx, ny));
                    break;
                }
                _ => {
                    end = (x0 + (end.0 - x0) * 0.95, y0 + (end.1 - y0) * 0.95);
                }
            }
        }
        let Some((nx1, ny1)) = resolved else {
            let t = self.push_toast(
                NotifySeverity::Warn,
                "Region select",
                "Drag must start and end on the same page",
            );
            effects.push(EngineEffect::Toast(t));
            return effects;
        };

        let Some(buf) = self.buffers.get(bid) else {
            return effects;
        };
        let path = buf.path.clone();
        let format = buf.format;
        let mu_idx = buf.mupdf_page_index(page_idx as usize);
        let epub_cfg = self.config.raw.epub.clone();

        match rasterize_page_region_png(
            &path,
            format,
            &epub_cfg,
            mu_idx,
            [nx0.min(nx1), ny0.min(ny1), nx0.max(nx1), ny0.max(ny1)],
        ) {
            Ok(crop_path) => {
                let target_pipe = reg.pipe_name.or_else(|| {
                    if self.config.raw.pipes.contains_key("ocr") {
                        Some("ocr".to_owned())
                    } else if self.config.raw.pipes.len() == 1 {
                        self.config.raw.pipes.keys().next().cloned()
                    } else {
                        None
                    }
                });
                if let Some(pipe_name) = target_pipe {
                    self.launch_pipe(&pipe_name, Some(crop_path), effects.as_mut());
                } else {
                    let t = self.push_toast(
                        NotifySeverity::Ok,
                        "Region captured",
                        crop_path.display().to_string(),
                    );
                    effects.push(EngineEffect::Toast(t));
                }
            }
            Err(err) => {
                let t =
                    self.push_toast(NotifySeverity::Error, "Region crop failed", err.to_string());
                effects.push(EngineEffect::Toast(t));
            }
        }
        effects
    }

    fn execute_sys_pipe(&mut self, args: &[String], effects: &mut Vec<EngineEffect>) {
        if args.is_empty() {
            let t = self.push_toast(
                NotifySeverity::Warn,
                "Usage: :pipe [--region] <name>",
                "No pipe name supplied",
            );
            effects.push(EngineEffect::Toast(t));
            return;
        }
        let (is_region, name) = if args[0] == "--region" {
            let Some(n) = args.get(1) else {
                self.enter_region_select(None);
                return;
            };
            (true, n.clone())
        } else {
            let configured_region = self
                .config
                .raw
                .pipes
                .get(&args[0])
                .is_some_and(|p| p.region);
            (configured_region, args[0].clone())
        };

        if !self.config.raw.pipes.contains_key(&name) {
            let t = self.push_toast(
                NotifySeverity::Error,
                "Unknown pipe",
                format!("No [pipes.{name}] configured in config.toml"),
            );
            effects.push(EngineEffect::Toast(t));
            return;
        }

        if is_region {
            self.enter_region_select(Some(name));
        } else {
            self.launch_pipe(&name, None, effects);
        }
    }

    fn launch_pipe(
        &mut self,
        name: &str,
        temp_crop: Option<PathBuf>,
        effects: &mut Vec<EngineEffect>,
    ) {
        let Some(cfg) = self.config.raw.pipes.get(name).cloned() else {
            return;
        };
        let (source_page, file_str, selection_str, bid) = {
            let pane = self.active_pane();
            let Some(bid) = pane.buffer_id else {
                let t = self.push_toast(
                    NotifySeverity::Warn,
                    "No open buffer",
                    "Open a document before running sys.pipe",
                );
                effects.push(EngineEffect::Toast(t));
                return;
            };
            let file_s = self
                .buffers
                .get(bid)
                .map(|b| b.path.to_string_lossy().into_owned())
                .unwrap_or_default();
            (pane.active_page, file_s, String::new(), bid)
        };
        let sel_text = if let Some(sel) = self.selection.clone()
            && let Some(pt) = self.ensure_page_text(sel.buffer_id, sel.page_idx)
        {
            sel.yank_text(pt)
        } else {
            selection_str
        };
        let page_text = if let Some(pt) = self.ensure_page_text(bid, source_page) {
            crate::text::normalize_selected_text(&pt.chars)
        } else {
            String::new()
        };
        let tokens = PipeTokens {
            selection: sel_text,
            page_text,
            region_png: temp_crop
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default(),
            file: file_str,
            page_1based: (source_page + 1).to_string(),
        };
        self.active_pipe = Some(name.to_owned());
        spawn_pipe_command(
            name.to_owned(),
            cfg,
            tokens,
            source_page,
            temp_crop,
            self.worker_events_tx.clone(),
        );
    }

    fn link_pane_rect(&self, pane_id: PaneId, link: &PageLink) -> Option<[f32; 4]> {
        let slot = self.slot_for_pane_id(pane_id)?;
        let pane = self.layout.active_pane(slot);
        let buf = self.buffers.get(pane.buffer_id?)?;
        let view = pane.effective_view();
        let (vw, vh) = pane.last_viewport;
        let layout = compute_layout(
            buf,
            view.scroll_mode,
            view.zoom_mode,
            view.spread,
            view.direction,
            view.spread_offset,
            pane.anchor,
            pane.just_jumped,
            vw,
            vh,
        );
        for row in &layout.rows {
            for p in &row.pages {
                if p.page_idx == link.source_page {
                    let px = p.doc_x - layout.scroll_x;
                    let py = p.doc_y - layout.scroll_y;
                    return Some([
                        px + link.rect_norm[0] * p.width_px,
                        py + link.rect_norm[1] * p.height_px,
                        (link.rect_norm[2] - link.rect_norm[0]) * p.width_px,
                        (link.rect_norm[3] - link.rect_norm[1]) * p.height_px,
                    ]);
                }
            }
        }
        None
    }

    pub fn open_link_peek_float(
        &mut self,
        pane_id: PaneId,
        link: &PageLink,
        anchor_pane_rect: [f32; 4],
        tier: FloatTier,
    ) {
        let Some(slot) = self.slot_for_pane_id(pane_id) else {
            return;
        };
        let pane = self.layout.active_pane(slot);
        let Some(bid) = pane.buffer_id else {
            return;
        };
        let Some(buf) = self.buffers.get(bid) else {
            return;
        };
        let (target_page, norm_x, norm_y) = match &link.target {
            LinkTarget::Internal {
                page_idx,
                norm_x,
                norm_y,
            } => (*page_idx, norm_x.unwrap_or(0.0), norm_y.unwrap_or(0.0)),
            LinkTarget::External(_) => return,
        };

        self.hover_grace_seq += 1;
        let seq = self.hover_grace_seq;

        let payload = if buf.format == DocFormat::Epub
            && link.uri.contains('#')
            && let Some(text) = extract_epub_footnote(&buf.path, &link.uri)
        {
            FloatPayload::EpubFootnote {
                title: format!("Footnote · p.{}", target_page + 1),
                plain_text: text,
                target_page,
                norm_y,
                scroll_line: 0,
            }
        } else {
            let clamped = target_page.min(buf.page_count().saturating_sub(1) as u32);
            let sz = buf.page_sizes[clamped as usize];
            let view = pane.effective_view();
            let (vw, vh) = pane.last_viewport;
            let layout = compute_layout(
                buf,
                view.scroll_mode,
                view.zoom_mode,
                view.spread,
                view.direction,
                view.spread_offset,
                pane.anchor,
                pane.just_jumped,
                vw,
                vh,
            );
            let bucket = quantize_zoom_bucket(layout.scale, self.scale_factor);
            let tile_id = TileId {
                buffer_id: buf.id,
                generation: buffer_generation(buf.id),
                reload_epoch: buf.reload_epoch.0,
                page_idx: clamped,
                zoom_bucket: bucket,
            };
            if !self.tiles.contains(&tile_id) {
                let (tw, th) = clamp_raster_dimensions(
                    sz.width,
                    sz.height,
                    layout.scale,
                    self.scale_factor,
                    self.config.raw.render.max_texture_edge,
                );
                let job = RenderPageJob {
                    pane_id,
                    pane_seq: 0,
                    tile_id,
                    path: buf.path.clone(),
                    format: buf.format,
                    mupdf_page_idx: buf.mupdf_page_index(clamped as usize),
                    target_w: tw,
                    target_h: th,
                };
                self.pool.mailbox().enqueue_single_visible(job);
            }
            FloatPayload::PdfLinkPeek {
                buffer_id: bid,
                target_page: clamped,
                norm_x,
                norm_y,
            }
        };

        let (pw, ph) = match payload {
            FloatPayload::PdfLinkPeek { .. } => (420.0, 240.0),
            FloatPayload::EpubFootnote { .. } => (440.0, 240.0),
            FloatPayload::PipeOutput { .. } => (520.0, 360.0),
            FloatPayload::Analytics { .. } => (520.0, 460.0),
        };
        self.float = Some(FloatSurfaceState {
            pane_id,
            tier,
            anchor_pane_rect,
            preferred_w: pw,
            preferred_h: ph,
            hover_seq: seq,
            pointer_over_link: tier == FloatTier::Tier1Hover,
            pointer_over_card: false,
            payload,
        });
    }

    pub fn float_pointer_enter(&mut self) {
        if let Some(f) = &mut self.float {
            f.pointer_over_card = true;
            self.hover_grace_seq += 1;
            f.hover_seq = self.hover_grace_seq;
        }
    }

    pub fn float_pointer_exit(&mut self) -> Option<u64> {
        if let Some(f) = &mut self.float {
            f.pointer_over_card = false;
            if f.tier == FloatTier::Tier1Hover && !f.pointer_over_link {
                self.hover_grace_seq += 1;
                f.hover_seq = self.hover_grace_seq;
                return Some(f.hover_seq);
            }
        }
        None
    }

    pub fn on_hover_grace_timer(&mut self, seq: u64) {
        if let Some(f) = &self.float
            && f.tier == FloatTier::Tier1Hover
            && f.hover_seq == seq
            && !f.pointer_over_link
            && !f.pointer_over_card
        {
            self.float = None;
        }
    }

    pub fn promote_float_to_focused(&mut self) {
        if let Some(f) = &mut self.float {
            f.tier = FloatTier::Tier3Focused;
        }
    }

    pub fn handle_float_jump(&mut self) {
        let Some(f) = &self.float else {
            return;
        };
        let Some((page, ny)) = f.jump_target() else {
            // Q18: payloads without a jump target (e.g. `sys.pipe`
            // cards) are not dismissed by Enter.
            return;
        };
        let slot = self.slot_for_pane_id(f.pane_id).unwrap_or(self.active_slot);
        self.float = None;
        self.jump_to_page(slot, page, ny, true);
    }

    pub fn handle_float_yank(&mut self, effects: &mut Vec<EngineEffect>) {
        if let Some(f) = &self.float
            && let Some(txt) = f.yank_text()
        {
            self.record_yank(txt.clone());
            effects.push(EngineEffect::CopyToClipboard(txt));
            let t = self.push_toast(NotifySeverity::Ok, "Yanked float text", "");
            effects.push(EngineEffect::Toast(t));
        }
    }

    pub fn selection_line_rects(
        &self,
        buffer_id: BufferId,
        epoch: u64,
        page_idx: u32,
    ) -> Vec<[f32; 4]> {
        let Some(sel) = &self.selection else {
            return Vec::new();
        };
        if sel.buffer_id != buffer_id || sel.reload_epoch != epoch || sel.page_idx != page_idx {
            return Vec::new();
        }
        if !sel.is_dragging && sel.anchor_idx == sel.head_idx {
            // Single click candidate before any drag movement; double-click/word could still be 1 char if 1-letter word.
        }
        self.text_cache
            .get(&(buffer_id, epoch, page_idx))
            .map(|text| sel.line_rects(text))
            .unwrap_or_default()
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

    pub fn schedule_all_pane_renders(&self) {
        match &self.layout {
            SplitLayout::Single(p) => self.schedule_renders_for_pane(p),
            SplitLayout::Dual {
                primary, secondary, ..
            } => {
                self.schedule_renders_for_pane(primary);
                self.schedule_renders_for_pane(secondary);
            }
        }
    }

    pub fn schedule_renders_for_slot(&self, slot: SplitSlot) {
        self.schedule_renders_for_pane(self.layout.active_pane(slot));
    }

    pub fn schedule_renders_for_pane_id(&self, pane_id: PaneId) {
        if let Some(p) = self.layout.pane_by_id(pane_id) {
            self.schedule_renders_for_pane(p);
        }
    }

    fn schedule_renders_for_pane(&self, pane: &Pane) {
        self.schedule_renders_for_pane_impl(pane, true);
    }

    fn schedule_renders_for_pane_impl(&self, pane: &Pane, include_prefetch: bool) {
        let Some(bid) = pane.buffer_id else {
            self.pool.mailbox().clear_pane(pane.id);
            return;
        };
        let Some(buf) = self.buffers.get(bid) else {
            self.pool.mailbox().clear_pane(pane.id);
            return;
        };

        let view = pane.effective_view();
        let (vw, vh) = pane.last_viewport;
        let layout = compute_layout(
            buf,
            view.scroll_mode,
            view.zoom_mode,
            view.spread,
            view.direction,
            view.spread_offset,
            pane.anchor,
            pane.just_jumped,
            vw,
            vh,
        );
        if layout.rows.is_empty() {
            return;
        }

        let bucket = quantize_zoom_bucket(layout.scale, self.scale_factor);
        let generation = buffer_generation(buf.id);
        let epoch = buf.reload_epoch.0;
        let max_edge = self.config.raw.render.max_texture_edge;

        let mut visible_jobs = Vec::new();
        let mut visible_rows = Vec::new();

        for row in &layout.rows {
            let is_visible = match view.scroll_mode {
                ScrollMode::Paged => true,
                ScrollMode::Continuous => {
                    row.doc_y + row.height_px >= layout.scroll_y - ROW_GAP_PX
                        && row.doc_y <= layout.scroll_y + vh + ROW_GAP_PX
                }
            };
            if is_visible {
                visible_rows.push(row.row_idx);
                for page in &row.pages {
                    let tile_id = TileId {
                        buffer_id: buf.id,
                        generation,
                        reload_epoch: epoch,
                        page_idx: page.page_idx,
                        zoom_bucket: bucket,
                    };
                    if !self.tiles.contains(&tile_id) {
                        let sz = buf.page_sizes[page.page_idx as usize];
                        let (tw, th) = clamp_raster_dimensions(
                            sz.width,
                            sz.height,
                            layout.scale,
                            self.scale_factor,
                            max_edge,
                        );
                        visible_jobs.push(RenderPageJob {
                            pane_id: pane.id,
                            pane_seq: 0,
                            tile_id,
                            path: buf.path.clone(),
                            format: buf.format,
                            mupdf_page_idx: buf.mupdf_page_index(page.page_idx as usize),
                            target_w: tw,
                            target_h: th,
                        });
                    }
                }
            }
        }

        // Also schedule high-DPI Magnify tile when Magnify submode is active on this pane.
        if self.mode == InputMode::Magnify
            && pane.id == self.active_pane().id
            && let Some(mag) = &self.magnify
        {
            let mag_bucket =
                quantize_zoom_bucket(layout.scale * mag.zoom_factor, self.scale_factor);
            for row in &layout.rows {
                for p in &row.pages {
                    let px = p.doc_x - layout.scroll_x;
                    let py = p.doc_y - layout.scroll_y;
                    let (cx, cy) = mag.center_pane_pos;
                    if cx >= px && cx <= px + p.width_px && cy >= py && cy <= py + p.height_px {
                        let mag_tid = TileId {
                            buffer_id: buf.id,
                            generation,
                            reload_epoch: epoch,
                            page_idx: p.page_idx,
                            zoom_bucket: mag_bucket,
                        };
                        if !self.tiles.contains(&mag_tid) {
                            let sz = buf.page_sizes[p.page_idx as usize];
                            let (tw, th) = clamp_raster_dimensions(
                                sz.width,
                                sz.height,
                                layout.scale * mag.zoom_factor,
                                self.scale_factor,
                                max_edge,
                            );
                            visible_jobs.push(RenderPageJob {
                                pane_id: pane.id,
                                pane_seq: 0,
                                tile_id: mag_tid,
                                path: buf.path.clone(),
                                format: buf.format,
                                mupdf_page_idx: buf.mupdf_page_index(p.page_idx as usize),
                                target_w: tw,
                                target_h: th,
                            });
                        }
                    }
                }
            }
        }

        // Also include an open PdfLinkPeek float's target page so `set_pane_requests`
        // does not accidentally drop or cancel the peek preview render.
        if let Some(f) = &self.float
            && f.pane_id == pane.id
            && let FloatPayload::PdfLinkPeek {
                buffer_id: target_bid,
                target_page,
                ..
            } = &f.payload
            && let Some(tb) = self.buffers.get(*target_bid)
            && (*target_page as usize) < tb.page_count()
        {
            let peek_tid = TileId {
                buffer_id: tb.id,
                generation: buffer_generation(tb.id),
                reload_epoch: tb.reload_epoch.0,
                page_idx: *target_page,
                zoom_bucket: bucket,
            };
            if !self.tiles.contains(&peek_tid)
                && !visible_jobs.iter().any(|j| j.tile_id == peek_tid)
            {
                let sz = tb.page_sizes[*target_page as usize];
                let (tw, th) = clamp_raster_dimensions(
                    sz.width,
                    sz.height,
                    layout.scale,
                    self.scale_factor,
                    max_edge,
                );
                visible_jobs.push(RenderPageJob {
                    pane_id: pane.id,
                    pane_seq: 0,
                    tile_id: peek_tid,
                    path: tb.path.clone(),
                    format: tb.format,
                    mupdf_page_idx: tb.mupdf_page_index(*target_page as usize),
                    target_w: tw,
                    target_h: th,
                });
            }
        }

        let mut prefetch_jobs = Vec::new();
        if include_prefetch {
            let all_rows = build_spread_rows(
                &buf.page_sizes,
                view.spread,
                view.spread_offset,
                view.direction,
            );
            let min_vis = visible_rows
                .iter()
                .copied()
                .min()
                .unwrap_or(layout.active_row);
            let max_vis = visible_rows
                .iter()
                .copied()
                .max()
                .unwrap_or(layout.active_row);
            let prefetch_radius = self.config.raw.render.prefetch_pages;
            let pf_start = min_vis.saturating_sub(prefetch_radius);
            let pf_end = (max_vis + prefetch_radius).min(all_rows.len().saturating_sub(1));

            for (r_idx, row) in all_rows.iter().enumerate().take(pf_end + 1).skip(pf_start) {
                if visible_rows.contains(&r_idx) {
                    continue;
                }
                for slot in &row.slots {
                    let tile_id = TileId {
                        buffer_id: buf.id,
                        generation,
                        reload_epoch: epoch,
                        page_idx: slot.page_idx,
                        zoom_bucket: bucket,
                    };
                    if !self.tiles.contains(&tile_id) {
                        let sz = buf.page_sizes[slot.page_idx as usize];
                        let (tw, th) = clamp_raster_dimensions(
                            sz.width,
                            sz.height,
                            layout.scale,
                            self.scale_factor,
                            max_edge,
                        );
                        prefetch_jobs.push(RenderPageJob {
                            pane_id: pane.id,
                            pane_seq: 0,
                            tile_id,
                            path: buf.path.clone(),
                            format: buf.format,
                            mupdf_page_idx: buf.mupdf_page_index(slot.page_idx as usize),
                            target_w: tw,
                            target_h: th,
                        });
                    }
                }
            }
        }

        self.pool
            .mailbox()
            .set_pane_requests(pane.id, visible_jobs, prefetch_jobs);
    }

    pub fn enter_link_hints(&mut self, peek_only: bool, effects: &mut Vec<EngineEffect>) {
        let (pane_id, bid, vw, vh) = {
            let p = self.active_pane();
            (p.id, p.buffer_id, p.last_viewport.0, p.last_viewport.1)
        };
        let Some(bid) = bid else {
            let t = self.push_toast(
                NotifySeverity::Warn,
                "No open buffer",
                "Open a document to follow links",
            );
            effects.push(EngineEffect::Toast(t));
            return;
        };

        let visible_pages = {
            let Some(buf) = self.buffers.get(bid) else {
                return;
            };
            let pane = self.active_pane();
            let view = pane.effective_view();
            let layout = compute_layout(
                buf,
                view.scroll_mode,
                view.zoom_mode,
                view.spread,
                view.direction,
                view.spread_offset,
                pane.anchor,
                pane.just_jumped,
                vw,
                vh,
            );
            let mut pages = Vec::new();
            for row in &layout.rows {
                for p in &row.pages {
                    let px = p.doc_x - layout.scroll_x;
                    let py = p.doc_y - layout.scroll_y;
                    if px + p.width_px >= 0.0 && px <= vw && py + p.height_px >= 0.0 && py <= vh {
                        pages.push((p.page_idx, px, py, p.width_px, p.height_px));
                    }
                }
            }
            pages
        };

        let mut candidates: Vec<(PageLink, [f32; 4])> = Vec::new();
        for (page_idx, px, py, pw, ph) in visible_pages {
            let links = self.ensure_page_links(bid, page_idx).to_vec();
            for link in links {
                let lx = px + link.rect_norm[0] * pw;
                let ly = py + link.rect_norm[1] * ph;
                let lw = ((link.rect_norm[2] - link.rect_norm[0]) * pw).max(4.0);
                let lh = ((link.rect_norm[3] - link.rect_norm[1]) * ph).max(4.0);
                if lx + lw >= 0.0 && lx <= vw && ly + lh >= 0.0 && ly <= vh {
                    candidates.push((link, [lx, ly, lw, lh]));
                }
            }
        }

        if candidates.is_empty() {
            let t = self.push_toast(
                NotifySeverity::Info,
                "No visible links",
                "No hyperlinks found on visible pages",
            );
            effects.push(EngineEffect::Toast(t));
            return;
        }

        let labels = generate_hint_labels(candidates.len());
        let items = candidates
            .into_iter()
            .zip(labels)
            .map(|((link, pane_rect), label)| LinkHintItem {
                label,
                link,
                pane_rect,
            })
            .collect();

        self.link_hints = Some(LinkHintState {
            pane_id,
            peek_only,
            typed: String::new(),
            items,
        });
        self.mode = InputMode::LinkHints;
    }

    pub fn on_link_hint_backspace(&mut self) {
        if let Some(hints) = &mut self.link_hints {
            hints.typed.pop();
        }
    }

    pub fn on_link_hint_char(&mut self, ch: char) -> Vec<EngineEffect> {
        let mut effects = Vec::new();
        let Some(hints) = &mut self.link_hints else {
            self.mode = InputMode::Normal;
            return effects;
        };
        let mut next_typed = hints.typed.clone();
        next_typed.push(ch);
        if !hints.has_prefix(&next_typed) {
            return effects;
        }
        hints.typed = next_typed;
        let Some(matched) = hints.exact_match(&hints.typed).cloned() else {
            return effects;
        };

        let pane_id = hints.pane_id;
        let peek_only = hints.peek_only;
        self.link_hints = None;
        self.mode = InputMode::Normal;

        if peek_only {
            match &matched.link.target {
                LinkTarget::Internal { .. } => {
                    self.open_link_peek_float(
                        pane_id,
                        &matched.link,
                        matched.pane_rect,
                        FloatTier::Tier3Focused,
                    );
                    if let Some(slot) = self.slot_for_pane_id(pane_id) {
                        self.schedule_renders_for_slot(slot);
                    }
                }
                LinkTarget::External(url) => {
                    let t = self.push_toast(NotifySeverity::Info, "External link URL", url.clone());
                    effects.push(EngineEffect::Toast(t));
                }
            }
        } else {
            match matched.link.target {
                LinkTarget::External(url) => {
                    effects.extend(self.launch_external_url(&url));
                }
                LinkTarget::Internal {
                    page_idx, norm_y, ..
                } => {
                    if let Some(slot) = self.slot_for_pane_id(pane_id) {
                        self.float = None;
                        self.jump_to_page(slot, page_idx, norm_y.unwrap_or(0.0), true);
                    }
                }
            }
        }
        effects
    }

    pub fn on_mark_register_key(&mut self, reg: char) -> Vec<EngineEffect> {
        let mut effects = Vec::new();
        let mode = self.mode;
        self.mode = InputMode::Normal;
        match mode {
            InputMode::MarkSet => self.set_bookmark(reg, &mut effects),
            InputMode::MarkJump => {
                if reg == '\'' || reg == '`' {
                    self.jump_back_in_active_pane();
                } else {
                    self.jump_bookmark(reg, &mut effects);
                }
            }
            _ => {}
        }
        effects
    }

    pub fn set_bookmark(&mut self, reg: char, effects: &mut Vec<EngineEffect>) {
        if !is_valid_mark_register(reg) {
            let t = self.push_toast(
                NotifySeverity::Warn,
                "Invalid mark",
                "Use a-z (local) or A-Z / 0-9 (global bookmark)",
            );
            effects.push(EngineEffect::Toast(t));
            return;
        }
        let (path, title, label, page, norm_y, norm_x) = {
            let pane = self.active_pane();
            let Some(bid) = pane.buffer_id else {
                return;
            };
            let Some(buf) = self.buffers.get(bid) else {
                return;
            };
            let ch_label = buf
                .chapter_title(pane.active_page)
                .map(str::to_owned)
                .unwrap_or_else(|| format!("Page {}", pane.active_page + 1));
            (
                buf.path.clone(),
                buf.title.clone(),
                ch_label,
                pane.active_page,
                pane.anchor.norm_y,
                pane.anchor.norm_x,
            )
        };
        let scope_path = is_local_register(reg).then(|| path.clone());
        let entry = BookmarkEntry {
            scope_path,
            register: reg,
            target_path: path,
            title,
            label,
            page,
            norm_y,
            norm_x,
            updated_at: now_unix_secs(),
        };
        self.bookmarks.insert(entry.clone());
        if let Some(store) = &self.store {
            store.upsert_bookmark(entry);
        }
        let kind = if is_local_register(reg) {
            "Local bookmark"
        } else {
            "Global bookmark"
        };
        let t = self.push_toast(
            NotifySeverity::Ok,
            format!("{kind} '{reg}' set"),
            format!("p.{}", page + 1),
        );
        effects.push(EngineEffect::Toast(t));
    }

    pub fn jump_bookmark(&mut self, reg: char, effects: &mut Vec<EngineEffect>) {
        if !is_valid_mark_register(reg) {
            return;
        }
        let active_path = self
            .active_pane()
            .buffer_id
            .and_then(|bid| self.buffers.get(bid))
            .map(|b| b.path.clone());
        let Some(entry) = self
            .bookmarks
            .get_for_doc(active_path.as_deref(), reg)
            .cloned()
        else {
            let t = self.push_toast(
                NotifySeverity::Warn,
                format!("Mark '{reg}' not set"),
                "Press m <key> to save a bookmark",
            );
            effects.push(EngineEffect::Toast(t));
            return;
        };
        self.jump_to_bookmark_entry(&entry, effects);
    }

    pub fn jump_to_bookmark_entry(
        &mut self,
        entry: &BookmarkEntry,
        effects: &mut Vec<EngineEffect>,
    ) {
        let cur_path = self
            .active_pane()
            .buffer_id
            .and_then(|bid| self.buffers.get(bid))
            .map(|b| b.path.clone());

        if cur_path.as_deref() == Some(entry.target_path.as_path()) {
            self.jump_to_page(self.active_slot, entry.page, entry.norm_y, true);
            return;
        }

        // Record current position before switching document so `C-o` can return across buffers.
        let origin_jump = {
            let pane = self.active_pane();
            pane.buffer_id.map(|bid| {
                JumpTarget::document(
                    bid,
                    pane.anchor.anchor_page,
                    None,
                    pane.anchor.norm_y,
                    pane.anchor.norm_x,
                )
            })
        };

        match self.open_path_in_slot(&entry.target_path, self.active_slot) {
            Ok(_) => {
                if let Some(origin) = origin_jump {
                    self.active_pane_mut().jumplist.push(origin);
                }
                self.jump_to_page(self.active_slot, entry.page, entry.norm_y, false);
            }
            Err(err) => {
                let t = self.push_toast(
                    NotifySeverity::Error,
                    "Bookmark open failed",
                    err.to_string(),
                );
                effects.push(EngineEffect::Toast(t));
            }
        }
    }

    pub fn delete_bookmark(&mut self, reg: char, effects: &mut Vec<EngineEffect>) {
        if !is_valid_mark_register(reg) {
            return;
        }
        let active_path = self
            .active_pane()
            .buffer_id
            .and_then(|bid| self.buffers.get(bid))
            .map(|b| b.path.clone());
        let removed = if is_local_register(reg) {
            active_path.as_ref().and_then(|p| {
                let r = self.bookmarks.remove_local(p, reg);
                if r.is_some()
                    && let Some(store) = &self.store
                {
                    store.delete_bookmark(Some(p.clone()), reg);
                }
                r
            })
        } else {
            let r = self.bookmarks.remove_global(reg);
            if r.is_some()
                && let Some(store) = &self.store
            {
                store.delete_bookmark(None, reg);
            }
            r
        };
        let t = if removed.is_some() {
            self.push_toast(NotifySeverity::Ok, format!("Deleted mark '{reg}'"), "")
        } else {
            self.push_toast(NotifySeverity::Warn, format!("Mark '{reg}' not set"), "")
        };
        effects.push(EngineEffect::Toast(t));
    }

    pub fn set_hovered_link_by_index(
        &mut self,
        page_idx: u32,
        link_idx: usize,
    ) -> Option<PageLink> {
        let pane_id = self.active_pane().id;
        let bid = self.active_pane().buffer_id?;
        let links = self.ensure_page_links(bid, page_idx).to_vec();
        let link = links.into_iter().nth(link_idx)?;
        self.hovered_link = Some((pane_id, link.clone()));
        Some(link)
    }

    pub fn link_rect_in_pane(&self, pane_id: PaneId, link: &PageLink) -> Option<[f32; 4]> {
        self.link_pane_rect(pane_id, link)
    }

    pub fn sync_mode_for_active_pane(&mut self) {
        if self.active_pane().is_library() {
            self.mode = InputMode::Library;
        } else if self.mode == InputMode::Library {
            self.mode = InputMode::Normal;
        }
        self.refresh_selection_or_search_flag();
    }

    pub fn open_library_in_active_pane(&mut self) {
        self.open_library_in_slot(self.active_slot);
    }

    pub fn open_library_in_slot(&mut self, slot: SplitSlot) {
        let mut state = LibraryState::from_config(&self.config.raw.calibre);
        let calibre_configured = !self.config.raw.calibre.library_path.trim().is_empty();
        if !calibre_configured || !self.last_calibre_books.is_empty() {
            let (items, sections) = build_library_items_and_sections(
                self.last_calibre_books.clone(),
                &self.saved_docs,
                &self.analytics,
            );
            state.set_data(items, sections);
        }
        state.loading = calibre_configured;

        let pane_id = {
            let pane = self.layout.active_pane_mut(slot);
            pane.set_library(state);
            pane.id
        };
        if slot == self.active_slot {
            self.sync_mode_for_active_pane();
            self.sync_analytics_for_active_pane(false);
            self.sync_discord_immediate();
        }
        self.request_visible_covers_for_pane_id(pane_id);
        self.reload_library_in_pane(pane_id);
    }

    pub fn reload_library_in_pane(&mut self, pane_id: PaneId) {
        let lib_path = PathBuf::from(self.config.raw.calibre.library_path.trim());
        if lib_path.as_os_str().is_empty() {
            let (items, sections) =
                build_library_items_and_sections(Vec::new(), &self.saved_docs, &self.analytics);
            for pane in self.layout.iter_mut() {
                if let Some(lib) = pane.library_mut() {
                    lib.set_data(items.clone(), sections.clone());
                }
            }
            self.request_visible_covers_for_pane_id(pane_id);
            return;
        }

        let tx = self.worker_events_tx.clone();
        std::thread::spawn(move || {
            let res = query_calibre_library(&lib_path);
            match res {
                Ok(calibre_books) => {
                    let _ = tx.unbounded_send(WorkerEvent::LibraryLoaded {
                        pane_id,
                        calibre_books,
                        error: None,
                    });
                }
                Err(err) => {
                    let _ = tx.unbounded_send(WorkerEvent::LibraryLoaded {
                        pane_id,
                        calibre_books: Vec::new(),
                        error: Some(err),
                    });
                }
            }
        });
    }

    pub fn request_visible_covers_for_pane_id(&mut self, pane_id: PaneId) {
        let Some(pane) = self.layout.pane_by_id(pane_id) else {
            return;
        };
        let Some(lib) = pane.library() else {
            return;
        };
        let (vw, vh) = pane.last_viewport;
        let visible_keys = lib.visible_item_keys_with_prefetch(vw, vh);
        let covers_dir = self.xdg.covers_cache_dir();
        let priority = &self.config.raw.calibre.format_priority;

        let mut jobs = Vec::new();
        for key in visible_keys {
            // get() (not contains()) so requested covers bump LRU recency.
            if self.cover_cache.get(&key).is_some() || self.cover_cache.is_in_flight_or_failed(&key)
            {
                continue;
            }
            let Some(item) = lib.all_items.iter().find(|i| i.key == key) else {
                continue;
            };
            let calibre_cover = item.cover_path().map(Path::to_path_buf);
            let doc_fallback = item.open_target(priority);
            if calibre_cover.is_none() && doc_fallback.is_none() {
                continue;
            }
            self.cover_cache.mark_in_flight(key.clone());
            jobs.push(RenderCoverJob {
                item_key: key,
                calibre_cover,
                doc_fallback,
                covers_dir: covers_dir.clone(),
            });
        }
        self.pool.mailbox().enqueue_cover_jobs(jobs);
    }

    pub fn is_library_filter_editing(&self) -> bool {
        self.active_pane()
            .library()
            .is_some_and(|l| l.filter_editing)
    }

    pub fn handle_library_filter_char(&mut self, ch: char) {
        let pid = self.active_pane().id;
        if let Some(lib) = self.active_pane_mut().library_mut()
            && lib.filter_editing
        {
            lib.filter_query.push(ch);
            lib.apply_filter();
        }
        self.refresh_selection_or_search_flag();
        self.request_visible_covers_for_pane_id(pid);
    }

    pub fn handle_library_filter_backspace(&mut self) {
        let pid = self.active_pane().id;
        if let Some(lib) = self.active_pane_mut().library_mut()
            && lib.filter_editing
        {
            lib.filter_query.pop();
            lib.apply_filter();
        }
        self.refresh_selection_or_search_flag();
        self.request_visible_covers_for_pane_id(pid);
    }

    pub fn handle_library_filter_submit(&mut self) {
        if let Some(lib) = self.active_pane_mut().library_mut()
            && lib.filter_editing
        {
            lib.filter_editing = false;
            lib.filter_locked = !lib.filter_query.trim().is_empty();
        }
        self.refresh_selection_or_search_flag();
    }

    pub fn handle_library_filter_cancel(&mut self) {
        let pid = self.active_pane().id;
        if let Some(lib) = self.active_pane_mut().library_mut() {
            lib.clear_filter();
        }
        self.refresh_selection_or_search_flag();
        self.request_visible_covers_for_pane_id(pid);
    }

    pub fn open_selected_library_item(&mut self, in_split: bool, effects: &mut Vec<EngineEffect>) {
        let (target_opt, jump_origin_opt) = {
            let pane = self.active_pane();
            let Some(lib) = pane.library() else {
                return;
            };
            let Some(item) = lib.selected_item() else {
                return;
            };
            let target = item
                .open_target(&self.config.raw.calibre.format_priority)
                .map(|(_, path)| path);
            let origin = JumpTarget::library(item.key.clone(), lib.scroll_y);
            (
                target,
                Some((origin, item.title().to_owned(), item.is_missing())),
            )
        };

        let Some(path) = target_opt else {
            let msg = if jump_origin_opt.as_ref().is_some_and(|(_, _, miss)| *miss) {
                "File missing on disk (press dd to remove from Leaf Library)"
            } else {
                "No readable PDF/EPUB/CBZ format found for this book"
            };
            let t = self.push_toast(NotifySeverity::Warn, "Cannot open item", msg);
            effects.push(EngineEffect::Toast(t));
            return;
        };

        if in_split {
            if !self.layout.is_dual() {
                self.split_active();
            }
            let target_slot = match self.active_slot {
                SplitSlot::Primary => SplitSlot::Secondary,
                SplitSlot::Secondary => SplitSlot::Primary,
            };
            if let Err(err) = self.open_path_in_slot(&path, target_slot) {
                let t = self.push_toast(NotifySeverity::Error, "Open failed", err.to_string());
                effects.push(EngineEffect::Toast(t));
            } else {
                self.active_slot = target_slot;
                self.sync_mode_for_active_pane();
                self.sync_analytics_for_active_pane(false);
                self.sync_discord_immediate();
            }
            return;
        }

        match self.open_path_in_slot(&path, self.active_slot) {
            Ok(_) => {
                if let Some((origin, _, _)) = jump_origin_opt {
                    self.active_pane_mut().jumplist.push(origin);
                }
            }
            Err(err) => {
                let t = self.push_toast(NotifySeverity::Error, "Open failed", err.to_string());
                effects.push(EngineEffect::Toast(t));
            }
        }
    }

    pub fn delete_selected_local_item(&mut self, effects: &mut Vec<EngineEffect>) {
        let local_target = {
            let Some(lib) = self.active_pane().library() else {
                return;
            };
            let Some(item) = lib.selected_item() else {
                return;
            };
            item.local_path()
                .map(|p| (p.to_path_buf(), item.title().to_owned()))
        };

        let Some((path, title)) = local_target else {
            let t = self.push_toast(
                NotifySeverity::Warn,
                "Calibre item protected",
                "dd only removes non-Calibre entries from Leaf Library",
            );
            effects.push(EngineEffect::Toast(t));
            return;
        };

        self.saved_docs.remove(&path);
        self.recent_files.retain(|r| r.path != path);
        self.analytics.remove_doc(&path);
        if let Some(store) = &self.store {
            store.delete_doc_state(path.clone());
        }
        let mut panes_to_refresh = Vec::new();
        for pane in self.layout.iter_mut() {
            if let Some(lib) = pane.library_mut() {
                lib.remove_local_item(&path);
                panes_to_refresh.push(pane.id);
            }
        }
        for pid in panes_to_refresh {
            self.request_visible_covers_for_pane_id(pid);
        }
        self.refresh_selection_or_search_flag();
        let t = self.push_toast(NotifySeverity::Ok, "Removed from Leaf Library", title);
        effects.push(EngineEffect::Toast(t));
    }
}

pub fn expand_tilde(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix("~/") {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home).join(rest);
        }
    } else if s == "~"
        && let Some(home) = std::env::var_os("HOME")
    {
        return PathBuf::from(home);
    }
    path.to_path_buf()
}
