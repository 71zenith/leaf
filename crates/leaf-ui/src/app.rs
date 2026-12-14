use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures::channel::mpsc::{UnboundedReceiver, unbounded};
use iced::alignment::{Horizontal, Vertical};
use iced::keyboard::{self, Modifiers};
use iced::mouse;
use iced::widget::{
    column, container, image as iced_image, mouse_area, operation, row, shader, space, stack, text,
};
use iced::window;
use iced::{Background, Element, Length, Padding, Point, Rectangle, Size, Subscription, Task};
use rustc_hash::FxHashSet;

use leaf_core::buffer::{Buffer, LinkTarget, PageLink, buffer_generation, save_rgba_png};
use leaf_core::command::CommandInvocation;
use leaf_core::config::{Config, RgbColor, XdgDirs};
use leaf_core::float::{FloatPayload, FloatSurfaceState, FloatTier};
use leaf_core::keymap::{EscAction, OverlayTier, RouteOutcome};
use leaf_core::notify::ToastItem;
use leaf_core::pane::{
    Pane, PaneContent, PaneId, ScrollMode, SplitLayout, SplitSlot, SpreadMode, build_spread_rows,
    compute_layout, quantize_zoom_bucket, row_index_for_page,
};
use leaf_core::render::{TileId, WorkerEvent};
use leaf_core::store::now_unix_secs;
use leaf_core::{AppState, EngineEffect, InputMode, NotifySeverity, expand_tilde};

use crate::input::{physical_key_to_code, to_raw_key_input};
use crate::theme::{UiTheme, build_iced_theme, hairline_px, sharp_border, to_iced, to_iced_alpha};
use crate::viewport::{
    DrawPageQuad, DrawSolidRect, GpuSyncQueue, PendingTextureUpload, SharedGpuSync,
    ViewportInteraction, ViewportProgram,
};
use crate::widgets::float::floating_surface_card;
use crate::widgets::header::{header_bar, pane_top_progress_strip};
use crate::widgets::library::library_pane_view;
use crate::widgets::notify::notification_stack;
use crate::widgets::picker::{
    PICKER_INPUT_ID, PickerControlKey, match_picker_control_key, picker_modal,
};
use crate::widgets::statusline::{StatuslineData, statusline};
use crate::widgets::which_key::which_key_popup;

#[derive(Clone)]
struct WorkerStreamHandle(u64, Arc<Mutex<Option<UnboundedReceiver<WorkerEvent>>>>);

impl Hash for WorkerStreamHandle {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.hash(state);
    }
}

#[derive(Debug, Clone)]
pub enum Message {
    Worker(WorkerEvent),
    Event(iced::Event, iced::event::Status),
    WindowOpened(Option<window::Id>),
    Viewport(ViewportInteraction),
    OpenDialogResult(Option<PathBuf>),
    ResizeSettle(u64),
    SmoothScrollFrame(Instant),
    FontLoaded(std::result::Result<(), iced::font::Error>),
    WhichKeyTimer(u64),
    HoverGraceTimer(u64),
    DiscordDebounce(u64),
    SearchDebounceTimer(u64),
    DismissToast(u64),
    FloatMouseEnter,
    FloatMouseExit,
    FloatPromoteFocus,
    PickerQueryChanged(String),
    PickerControl(PickerControlKey),
    PickerSelectRow(usize),
    PickerBackdropDismiss,
    PickerCardNoop,
    LibraryFocusPane(PaneId),
    LibraryClickItem(PaneId, String),
    TakeScreenshot(PathBuf),
    ScreenshotCaptured(PathBuf, window::Screenshot),
}

pub struct LeafApp {
    engine: AppState,
    gpu_sync: SharedGpuSync,
    gpu_resident_tiles: FxHashSet<TileId>,
    cover_handles: HashMap<String, iced_image::Handle>,
    last_library_click: Option<(Instant, PaneId, String)>,
    worker_rx_handle: WorkerStreamHandle,
    modifiers: Modifiers,
    window_id: Option<window::Id>,
    window_size: Size,
    cursor_pos: Point,
    username: String,
    home_accent_slot: usize,
    resize_seq: u64,
    last_anim_instant: Option<Instant>,
}

fn resolve_username() -> String {
    for var in ["USER", "LOGNAME", "USERNAME"] {
        if let Ok(val) = std::env::var(var) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return trimmed.to_owned();
            }
        }
    }
    "leaf".to_owned()
}

fn random_accent_slot() -> usize {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(1);
    let mut x = nanos ^ ((std::process::id() as u64) << 17);
    x ^= x >> 30;
    x = x.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^= x >> 31;
    (x as usize) % 7
}

impl LeafApp {
    pub fn boot(
        xdg: XdgDirs,
        config: Config,
        config_error: Option<String>,
        initial_files: Vec<PathBuf>,
    ) -> (Self, Task<Message>) {
        let (tx, rx) = unbounded();
        let mut engine = AppState::new(xdg, config, tx);
        let gpu_sync = Arc::new(Mutex::new(GpuSyncQueue::default()));

        let mut initial_toasts = Vec::new();
        if let Some(err) = config_error {
            initial_toasts.push(engine.push_toast(
                NotifySeverity::Error,
                "Config error (using defaults)",
                err,
            ));
        }

        if let Some(first) = initial_files.first()
            && let Err(err) = engine.open_path_in_slot(first, SplitSlot::Primary)
        {
            tracing::error!(path = %first.display(), %err, "failed to open initial file");
            initial_toasts.push(engine.push_toast(
                NotifySeverity::Error,
                "Open failed",
                err.to_string(),
            ));
        }
        if let Some(second) = initial_files.get(1) {
            engine.split_active();
            if let Err(err) = engine.open_path_in_slot(second, SplitSlot::Secondary) {
                tracing::error!(path = %second.display(), %err, "failed to open second file");
                initial_toasts.push(engine.push_toast(
                    NotifySeverity::Error,
                    "Open failed",
                    err.to_string(),
                ));
            }
            engine.active_slot = SplitSlot::Primary;
        }

        let mut boot_tasks = Vec::new();
        for t in initial_toasts {
            boot_tasks.push(spawn_toast_timer(&t));
        }

        if let Ok(cmds_str) = std::env::var("LEAF_BOOT_COMMANDS") {
            for raw_cmd in cmds_str.split(';').map(str::trim).filter(|s| !s.is_empty()) {
                if let Some(prefix) = raw_cmd.strip_prefix("whichkey ") {
                    for tok in prefix.split_whitespace() {
                        let _ = engine
                            .input_router
                            .resolver
                            .feed(tok, &engine.trie, engine.mode);
                    }
                    let _ = engine.input_router.resolver.on_which_key_timer(1);
                    // Force `which_key_visible` via a sequence probe if seq_id advanced.
                    for seq in 1..=16 {
                        if engine.input_router.resolver.on_which_key_timer(seq) {
                            break;
                        }
                    }
                } else if let Some(q) = raw_cmd.strip_prefix("picker.query ") {
                    engine.update_picker_query(q.to_owned());
                } else if let Some(q) = raw_cmd.strip_prefix("search ") {
                    engine.start_search(q.to_owned());
                } else if let Some(rest) = raw_cmd.strip_prefix("select.word ") {
                    let mut parts = rest.split_whitespace();
                    if let (Some(p_s), Some(c_s)) = (parts.next(), parts.next())
                        && let (Ok(p_idx), Ok(c_idx)) = (p_s.parse::<u32>(), c_s.parse::<usize>())
                        && let Some(bid) = engine.active_pane().buffer_id
                        && let Some(epoch) = engine.buffers.get(bid).map(|b| b.reload_epoch.0)
                        && let Some(text) = engine.ensure_page_text(bid, p_idx)
                        && !text.chars.is_empty()
                    {
                        let (a, b) = leaf_core::selection::word_bounds_around(
                            text,
                            c_idx.min(text.chars.len() - 1),
                        );
                        engine.selection = Some(leaf_core::selection::SelectionState {
                            buffer_id: bid,
                            reload_epoch: epoch,
                            page_idx: p_idx,
                            anchor_idx: a,
                            head_idx: b,
                            is_dragging: false,
                        });
                        engine.input_router.has_search_or_selection = true;
                    }
                } else if let Some(rest) = raw_cmd.strip_prefix("peek.page ") {
                    let mut parts = rest.split_whitespace();
                    if let (Some(p_s), Some(ny_s)) = (parts.next(), parts.next())
                        && let (Ok(tp), Ok(ny)) = (p_s.parse::<u32>(), ny_s.parse::<f32>())
                    {
                        let pid = engine.active_pane().id;
                        let link = PageLink {
                            rect_norm: [0.1, 0.2, 0.3, 0.25],
                            source_page: 0,
                            target: LinkTarget::Internal {
                                page_idx: tp,
                                norm_x: Some(0.0),
                                norm_y: Some(ny),
                            },
                            uri: String::new(),
                        };
                        engine.open_link_peek_float(
                            pid,
                            &link,
                            [140.0, 260.0, 180.0, 20.0],
                            FloatTier::Tier3Focused,
                        );
                    }
                } else if let Some(rest) = raw_cmd.strip_prefix("float.pipe ") {
                    if let Some((title, body_raw)) = rest.split_once('|') {
                        let full_text = body_raw.replace("\\n", "\n");
                        let lines: Vec<String> = full_text.lines().map(str::to_owned).collect();
                        let pid = engine.active_pane().id;
                        let page = engine.active_pane().active_page;
                        let (vw, vh) = engine.active_pane().last_viewport;
                        engine.float = Some(FloatSurfaceState {
                            pane_id: pid,
                            tier: FloatTier::Tier3Focused,
                            anchor_pane_rect: [vw * 0.5 - 260.0, vh * 0.22, 520.0, 20.0],
                            preferred_w: 520.0,
                            preferred_h: 360.0,
                            hover_seq: 0,
                            pointer_over_link: false,
                            pointer_over_card: false,
                            payload: FloatPayload::PipeOutput {
                                title: title.to_owned(),
                                source_page: page,
                                lines,
                                scroll_line: 0,
                                full_text,
                            },
                        });
                    }
                } else if let Some(msg) = raw_cmd.strip_prefix("toast.info ") {
                    let t = engine.push_toast(NotifySeverity::Info, "Info", msg);
                    boot_tasks.push(spawn_toast_timer(&t));
                } else if let Some(msg) = raw_cmd.strip_prefix("toast.ok ") {
                    let t = engine.push_toast(NotifySeverity::Ok, "Reloaded", msg);
                    boot_tasks.push(spawn_toast_timer(&t));
                } else if let Some(msg) = raw_cmd.strip_prefix("toast.warn ") {
                    let t = engine.push_toast(NotifySeverity::Warn, "Warning", msg);
                    boot_tasks.push(spawn_toast_timer(&t));
                } else if let Some(msg) = raw_cmd.strip_prefix("toast.error ") {
                    let t = engine.push_toast(NotifySeverity::Error, "Error", msg);
                    boot_tasks.push(spawn_toast_timer(&t));
                } else if let Some(rest) = raw_cmd.strip_prefix("hover.link ") {
                    let mut parts = rest.split_whitespace();
                    if let (Some(p_s), Some(i_s)) = (parts.next(), parts.next())
                        && let (Ok(pg), Ok(idx)) = (p_s.parse::<u32>(), i_s.parse::<usize>())
                    {
                        let want_peek = parts.next() == Some("peek");
                        if let Some(link) = engine.set_hovered_link_by_index(pg, idx)
                            && want_peek
                        {
                            let pid = engine.active_pane().id;
                            let anchor = engine
                                .link_rect_in_pane(pid, &link)
                                .unwrap_or([120.0, 120.0, 140.0, 18.0]);
                            engine.open_link_peek_float(
                                pid,
                                &link,
                                anchor,
                                FloatTier::Tier3Focused,
                            );
                        }
                    }
                } else if let Some(ch_s) = raw_cmd.strip_prefix("hint.char ") {
                    if let Some(ch) = ch_s.chars().next() {
                        let _ = engine.on_link_hint_char(ch);
                    }
                } else {
                    let mut parts = raw_cmd.split_whitespace();
                    if let Some(name) = parts.next() {
                        let args: Vec<String> = parts.map(str::to_owned).collect();
                        engine.enqueue_command(CommandInvocation::new(name).with_args(args));
                        let _ = engine.process_commands();
                    }
                }
            }
        }

        if let Ok(spec) = std::env::var("LEAF_SCREENSHOT_AFTER_MS")
            && let Some((ms_str, out_path)) = spec.split_once(':')
            && let Ok(ms) = ms_str.parse::<u64>()
        {
            let path = PathBuf::from(out_path);
            boot_tasks.push(Task::perform(
                async move {
                    async_sleep(Duration::from_millis(ms)).await;
                    path
                },
                Message::TakeScreenshot,
            ));
        }

        if engine.picker.is_some() {
            boot_tasks.push(operation::focus(PICKER_INPUT_ID));
        }

        let app = Self {
            engine,
            gpu_sync,
            gpu_resident_tiles: FxHashSet::default(),
            cover_handles: HashMap::new(),
            last_library_click: None,
            worker_rx_handle: WorkerStreamHandle(1, Arc::new(Mutex::new(Some(rx)))),
            modifiers: Modifiers::empty(),
            window_id: None,
            window_size: Size::new(1280.0, 820.0),
            cursor_pos: Point::ORIGIN,
            username: resolve_username(),
            home_accent_slot: random_accent_slot(),
            resize_seq: 0,
            last_anim_instant: None,
        };
        (app, Task::batch(boot_tasks))
    }

    pub fn title(&self) -> String {
        let pane = self.engine.active_pane();
        if pane.is_library() {
            return "Library — leaf".to_owned();
        }
        if let Some(bid) = pane.buffer_id
            && let Some(buf) = self.engine.buffers.get(bid)
        {
            return format!("{} — leaf", buf.title);
        }
        "leaf".to_owned()
    }

    pub fn theme(&self) -> iced::Theme {
        build_iced_theme(&self.engine.config.palette)
    }

    pub fn subscription(&self) -> Subscription<Message> {
        let worker_sub = Subscription::run_with(self.worker_rx_handle.clone(), |handle| {
            let rx = handle
                .1
                .lock()
                .expect("worker rx lock poisoned")
                .take()
                .expect("worker receiver taken twice");
            futures::StreamExt::map(rx, Message::Worker)
        });

        let events_sub =
            iced::event::listen_with(|event, status, _id| Some(Message::Event(event, status)));

        if self.engine.any_pane_smooth_animating() {
            let frame_sub = window::frames().map(Message::SmoothScrollFrame);
            Subscription::batch([worker_sub, events_sub, frame_sub])
        } else {
            Subscription::batch([worker_sub, events_sub])
        }
    }

    pub fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Worker(ev) => {
                if let WorkerEvent::TileRendered {
                    tile_id,
                    width,
                    height,
                    rgba,
                    ..
                } = &ev
                {
                    let valid = self.engine.buffers.get(tile_id.buffer_id).is_some_and(|b| {
                        buffer_generation(b.id) == tile_id.generation
                            && b.reload_epoch.0 == tile_id.reload_epoch
                    });
                    if valid {
                        self.gpu_resident_tiles.insert(*tile_id);
                        let mut sync = self.gpu_sync.lock().expect("gpu sync lock poisoned");
                        sync.uploads.push(PendingTextureUpload {
                            tile_id: *tile_id,
                            width: *width,
                            height: *height,
                            rgba: Arc::clone(rgba),
                        });
                    }
                } else if let WorkerEvent::CoverReady {
                    item_key,
                    width,
                    height,
                    rgba,
                } = &ev
                {
                    let handle = iced_image::Handle::from_rgba(*width, *height, rgba.to_vec());
                    self.cover_handles.insert(item_key.clone(), handle);
                }
                let before_last_toast = self.engine.toasts.items().last().map(|t| t.id);
                let evictions = self.engine.handle_worker_event(ev);
                self.cover_handles
                    .retain(|k, _| self.engine.cover_cache.contains(k));
                self.push_gpu_evictions(evictions);
                if let Some(new_toast) = self
                    .engine
                    .toasts
                    .items()
                    .last()
                    .filter(|t| Some(t.id) != before_last_toast)
                {
                    return spawn_toast_timer(new_toast);
                }
                Task::none()
            }
            Message::Event(ev, status) => self.handle_iced_event(ev, status),
            Message::WindowOpened(id) => {
                if let Some(wid) = id {
                    self.window_id = Some(wid);
                }
                Task::none()
            }
            Message::Viewport(interaction) => {
                match interaction {
                    ViewportInteraction::FocusPane(pid) => {
                        self.focus_pane_by_id(pid);
                    }
                    ViewportInteraction::PointerMoved { pane_id, pos } => {
                        if self.engine.picker.is_some() {
                            return Task::none();
                        }
                        let effs = self.engine.on_pane_pointer_moved(pane_id, pos);
                        return self.apply_effects(effs);
                    }
                    ViewportInteraction::PointerLeft => {
                        return self.clear_hover_on_pointer_left();
                    }
                    ViewportInteraction::PointerDown { pane_id, pos } => {
                        if self.engine.picker.is_some() {
                            return Task::none();
                        }
                        self.engine.analytics.on_input_at(
                            Instant::now(),
                            now_unix_secs(),
                            self.engine.store.as_ref(),
                        );
                        let effs = self.engine.on_pane_pointer_down(pane_id, pos);
                        return self.apply_effects(effs);
                    }
                    ViewportInteraction::PointerUp { pane_id, pos } => {
                        if self.engine.picker.is_some() {
                            return Task::none();
                        }
                        let effs = self.engine.on_pane_pointer_up(pane_id, pos);
                        return self.apply_effects(effs);
                    }
                    ViewportInteraction::WheelScroll { pane_id, dx, dy } => {
                        if self.engine.picker.is_some() {
                            return Task::none();
                        }
                        if let Some(slot) = self.slot_for_pane(pane_id) {
                            let view = self.engine.layout.active_pane(slot).effective_view();
                            if view.scroll_mode == ScrollMode::Paged {
                                if dy > 4.0 {
                                    self.engine.turn_row(slot, 1);
                                } else if dy < -4.0 {
                                    self.engine.turn_row(slot, -1);
                                }
                            } else {
                                self.engine.scroll_pane_by(slot, dx, dy);
                            }
                            let effs = self.engine.drain_pending_effects();
                            return self.apply_effects(effs);
                        }
                    }
                    ViewportInteraction::WheelZoom {
                        pane_id,
                        factor,
                        cursor_pane_pos,
                    } => {
                        if self.engine.picker.is_some() {
                            return Task::none();
                        }
                        if self.engine.mode == InputMode::Magnify {
                            self.engine.zoom_magnify(factor > 1.0);
                            return Task::none();
                        }
                        if let Some(slot) = self.slot_for_pane(pane_id) {
                            self.engine.step_zoom(slot, factor, Some(cursor_pane_pos));
                        }
                    }
                }
                Task::none()
            }
            Message::OpenDialogResult(path) => {
                if let Some(p) = path {
                    match self.engine.open_path_in_active_pane(&p) {
                        Ok(_) => {
                            self.sync_pane_viewports();
                            self.stage_missing_gpu_tiles();
                        }
                        Err(err) => {
                            let toast = self.engine.push_toast(
                                NotifySeverity::Error,
                                "Open failed",
                                err.to_string(),
                            );
                            return spawn_toast_timer(&toast);
                        }
                    }
                }
                Task::none()
            }
            Message::ResizeSettle(seq) => {
                if seq == self.resize_seq {
                    self.engine.schedule_all_pane_renders();
                }
                Task::none()
            }
            Message::SmoothScrollFrame(now) => {
                let dt = self
                    .last_anim_instant
                    .map(|prev| now.saturating_duration_since(prev).as_secs_f32())
                    .unwrap_or(1.0 / 60.0);
                let still = self.engine.step_smooth_scroll(dt);
                self.last_anim_instant = if still { Some(now) } else { None };
                Task::none()
            }
            Message::FontLoaded(_) => Task::none(),
            Message::WhichKeyTimer(seq) => {
                let _ = self.engine.input_router.resolver.on_which_key_timer(seq);
                Task::none()
            }
            Message::HoverGraceTimer(seq) => {
                self.engine.on_hover_grace_timer(seq);
                Task::none()
            }
            Message::DiscordDebounce(seq) => {
                self.engine.on_discord_debounce_timer(seq);
                Task::none()
            }
            Message::SearchDebounceTimer(seq) => {
                self.engine.on_search_debounce_timer(seq);
                Task::none()
            }
            Message::DismissToast(id) => {
                self.engine.toasts.dismiss(id);
                Task::none()
            }
            Message::FloatMouseEnter => {
                self.engine.float_pointer_enter();
                Task::none()
            }
            Message::FloatMouseExit => {
                if let Some(seq) = self.engine.float_pointer_exit() {
                    let delay = self.engine.config.raw.general.hover_grace_ms;
                    return Task::perform(
                        async move {
                            async_sleep(Duration::from_millis(delay)).await;
                            seq
                        },
                        Message::HoverGraceTimer,
                    );
                }
                Task::none()
            }
            Message::FloatPromoteFocus => {
                self.engine.promote_float_to_focused();
                Task::none()
            }
            Message::PickerQueryChanged(q) => {
                self.engine.update_picker_query(q);
                // Drain a possible ScheduleSearchDebounce effect so the
                // timer task actually spawns.
                let effs = self.engine.drain_pending_effects();
                self.apply_effects(effs)
            }
            Message::PickerControl(ctrl) => self.handle_picker_control(ctrl),
            Message::PickerSelectRow(idx) => {
                if let Some(picker) = &mut self.engine.picker {
                    let cur = picker.selected as isize;
                    picker.move_selection(idx as isize - cur);
                }
                let effects = self.engine.commit_picker(false);
                self.apply_effects(effects)
            }
            Message::PickerBackdropDismiss => {
                self.engine.close_picker_and_restore();
                Task::none()
            }
            Message::PickerCardNoop => Task::none(),
            Message::LibraryFocusPane(pid) => {
                self.focus_pane_by_id(pid);
                Task::none()
            }
            Message::LibraryClickItem(pid, key) => {
                self.focus_pane_by_id(pid);
                let now = Instant::now();
                let is_double = self.last_library_click.as_ref().is_some_and(|(t, p, k)| {
                    *p == pid && *k == key && now.duration_since(*t) <= Duration::from_millis(380)
                });
                self.last_library_click = Some((now, pid, key.clone()));

                if let Some(slot) = self.slot_for_pane(pid) {
                    let (vw, vh) = self.engine.layout.active_pane(slot).last_viewport;
                    if let Some(lib) = self.engine.layout.active_pane_mut(slot).library_mut() {
                        let _ = lib.select_by_key(&key, vw, vh);
                    }
                    if is_double {
                        let mut effs = Vec::new();
                        self.engine.open_selected_library_item(false, &mut effs);
                        self.sync_pane_viewports();
                        self.stage_missing_gpu_tiles();
                        return self.apply_effects(effs);
                    }
                    self.engine.request_visible_covers_for_pane_id(pid);
                }
                Task::none()
            }
            Message::TakeScreenshot(out_path) => {
                if let Some(wid) = self.window_id {
                    return window::screenshot(wid)
                        .map(move |shot| Message::ScreenshotCaptured(out_path.clone(), shot));
                }
                self.engine.shutdown_flush();
                iced::exit()
            }
            Message::ScreenshotCaptured(out_path, shot) => {
                if let Some(parent) = out_path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                if let Err(err) =
                    save_rgba_png(&out_path, shot.size.width, shot.size.height, &shot.rgba)
                {
                    tracing::error!(path = %out_path.display(), %err, "failed to save screenshot");
                }
                self.engine.shutdown_flush();
                iced::exit()
            }
        }
    }

    fn handle_picker_control(&mut self, ctrl: PickerControlKey) -> Task<Message> {
        match ctrl {
            PickerControlKey::Esc => {
                self.engine.close_picker_and_restore();
                Task::none()
            }
            PickerControlKey::Enter { secondary } => {
                let effects = self.engine.commit_picker(secondary);
                self.apply_effects(effects)
            }
            PickerControlKey::Tab | PickerControlKey::Down => {
                self.engine.move_picker_selection(1);
                Task::none()
            }
            PickerControlKey::Up => {
                self.engine.move_picker_selection(-1);
                Task::none()
            }
            PickerControlKey::ClearLine => {
                self.engine.picker_clear_query();
                Task::none()
            }
            PickerControlKey::DeleteWord => {
                self.engine.picker_delete_word();
                Task::none()
            }
        }
    }

    fn current_overlay_tier(&self) -> OverlayTier {
        if self.engine.picker.is_some() {
            OverlayTier::ModalPicker
        } else if self.engine.mode == InputMode::RegionSelect {
            OverlayTier::ModalRegionSelect
        } else if let Some(f) = &self.engine.float
            && f.tier == FloatTier::Tier3Focused
        {
            OverlayTier::FocusedFloat {
                dismiss_on_unhandled: f.dismiss_on_unhandled(),
            }
        } else {
            OverlayTier::None
        }
    }

    /// Pointer left the window (or window lost focus): clear hover state and
    /// start the Tier-1 hover grace timer, mirroring the engine's
    /// move-off-link path (`on_pane_pointer_moved` with no link).
    fn clear_hover_on_pointer_left(&mut self) -> Task<Message> {
        self.engine.hovered_link = None;
        if let Some(f) = &mut self.engine.float
            && f.tier == FloatTier::Tier1Hover
        {
            f.pointer_over_link = false;
        }
        if let Some(seq) = self.engine.float_pointer_exit() {
            let delay = self.engine.config.raw.general.hover_grace_ms;
            return Task::perform(
                async move {
                    async_sleep(Duration::from_millis(delay)).await;
                    seq
                },
                Message::HoverGraceTimer,
            );
        }
        Task::none()
    }

    fn handle_iced_event(&mut self, ev: iced::Event, status: iced::event::Status) -> Task<Message> {
        if self.engine.picker.is_some()
            && !self.engine.input_router.ime_preedit_active
            && let iced::Event::Keyboard(keyboard::Event::KeyPressed {
                modified_key,
                modifiers,
                ..
            }) = &ev
            && let Some(ctrl) = match_picker_control_key(modified_key, *modifiers)
        {
            if status == iced::event::Status::Ignored {
                return self.handle_picker_control(ctrl);
            }
            return Task::none();
        }
        match ev {
            iced::Event::InputMethod(ime) => {
                match ime {
                    iced::advanced::input_method::Event::Preedit(text, _) => {
                        self.engine.input_router.ime_preedit_active = !text.is_empty();
                    }
                    iced::advanced::input_method::Event::Closed
                    | iced::advanced::input_method::Event::Commit(_) => {
                        self.engine.input_router.ime_preedit_active = false;
                    }
                    _ => {}
                }
                Task::none()
            }
            iced::Event::Window(wev) => match wev {
                window::Event::Opened { size, .. } => {
                    self.window_size = size;
                    self.sync_pane_viewports();
                    window::oldest().map(Message::WindowOpened)
                }
                window::Event::Resized(size) => {
                    self.window_size = size;
                    if self.sync_pane_viewports_on_resize() {
                        self.resize_seq += 1;
                        let seq = self.resize_seq;
                        return Task::perform(
                            async move {
                                async_sleep(Duration::from_millis(90)).await;
                                seq
                            },
                            Message::ResizeSettle,
                        );
                    }
                    Task::none()
                }
                window::Event::Rescaled(factor) => {
                    let evictions = self.engine.set_scale_factor(factor);
                    self.push_gpu_evictions(evictions);
                    Task::none()
                }
                window::Event::CloseRequested => {
                    self.engine.shutdown_flush();
                    iced::exit()
                }
                window::Event::Focused => {
                    self.engine.on_window_focus_change(true);
                    Task::none()
                }
                window::Event::Unfocused => {
                    self.modifiers = Modifiers::empty();
                    self.engine.input_router.on_unfocused();
                    self.engine.on_window_focus_change(false);
                    self.clear_hover_on_pointer_left()
                }
                window::Event::FileDropped(path) => {
                    let slot = self.slot_at_cursor();
                    self.engine.active_slot = slot;
                    match self.engine.open_path_in_slot(&path, slot) {
                        Ok(_) => {
                            self.sync_pane_viewports();
                            self.stage_missing_gpu_tiles();
                        }
                        Err(err) => {
                            let toast = self.engine.push_toast(
                                NotifySeverity::Error,
                                "Drop failed",
                                err.to_string(),
                            );
                            return spawn_toast_timer(&toast);
                        }
                    }
                    Task::none()
                }
                _ => Task::none(),
            },
            iced::Event::Keyboard(kev) => match kev {
                keyboard::Event::ModifiersChanged(m) => {
                    self.modifiers = m;
                    Task::none()
                }
                keyboard::Event::KeyReleased { physical_key, .. } => {
                    let code = physical_key_to_code(&physical_key);
                    let _ = self
                        .engine
                        .input_router
                        .release_guard
                        .should_ignore_release(code);
                    Task::none()
                }
                keyboard::Event::KeyPressed {
                    modified_key,
                    modifiers,
                    physical_key,
                    repeat,
                    ..
                } => {
                    self.modifiers = modifiers;
                    self.engine.analytics.on_input_at(
                        Instant::now(),
                        now_unix_secs(),
                        self.engine.store.as_ref(),
                    );
                    let tier = self.current_overlay_tier();
                    if matches!(tier, OverlayTier::None)
                        && !self.engine.input_router.ime_preedit_active
                        && self.engine.is_library_filter_editing()
                    {
                        match &modified_key {
                            keyboard::Key::Named(keyboard::key::Named::Escape) => {
                                self.engine.handle_library_filter_cancel();
                                return Task::none();
                            }
                            keyboard::Key::Named(keyboard::key::Named::Enter) => {
                                self.engine.handle_library_filter_submit();
                                return Task::none();
                            }
                            keyboard::Key::Named(keyboard::key::Named::Backspace) => {
                                self.engine.handle_library_filter_backspace();
                                return Task::none();
                            }
                            keyboard::Key::Named(keyboard::key::Named::Space) => {
                                self.engine.handle_library_filter_char(' ');
                                return Task::none();
                            }
                            keyboard::Key::Character(s)
                                if !modifiers.control()
                                    && !modifiers.alt()
                                    && !modifiers.logo() =>
                            {
                                for ch in s.chars() {
                                    self.engine.handle_library_filter_char(ch);
                                }
                                return Task::none();
                            }
                            _ => {}
                        }
                    }
                    let raw = to_raw_key_input(
                        &modified_key,
                        modifiers,
                        physical_key_to_code(&physical_key),
                        repeat,
                    );
                    let outcome = self.engine.input_router.route_key_press(
                        &raw,
                        tier,
                        self.engine.mode,
                        &self.engine.trie,
                    );
                    if matches!(outcome, RouteOutcome::DismissFloatAndRepass) {
                        self.engine.float = None;
                        let next_outcome = self.engine.input_router.route_key_press(
                            &raw,
                            OverlayTier::None,
                            self.engine.mode,
                            &self.engine.trie,
                        );
                        return self.handle_route_outcome(next_outcome, raw.physical_code);
                    }
                    self.handle_route_outcome(outcome, raw.physical_code)
                }
            },
            iced::Event::Mouse(mouse::Event::CursorMoved { position }) => {
                self.cursor_pos = position;
                Task::none()
            }
            iced::Event::Mouse(mouse::Event::CursorLeft) => self.clear_hover_on_pointer_left(),
            iced::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                // Global release path: the viewport widget only sees in-bounds
                // releases (and captures them), so an Ignored release here means
                // it landed outside the pane. Finish RegionSelect / end a
                // selection drag at the clamped pane-local cursor position
                // instead of leaving the drag stuck.
                if self.engine.picker.is_some() || status != iced::event::Status::Ignored {
                    return Task::none();
                }
                let in_region = self.engine.mode == InputMode::RegionSelect
                    && self
                        .engine
                        .region_select
                        .as_ref()
                        .is_some_and(|r| r.start_pos.is_some());
                let sel_buffer = self
                    .engine
                    .selection
                    .as_ref()
                    .filter(|s| s.is_dragging)
                    .map(|s| s.buffer_id);
                if !in_region && sel_buffer.is_none() {
                    return Task::none();
                }
                let pane_id = if in_region {
                    self.engine.region_select.as_ref().map(|r| r.pane_id)
                } else if let Some(bid) = sel_buffer {
                    self.engine
                        .layout
                        .iter()
                        .iter()
                        .find(|p| p.buffer_id == Some(bid))
                        .map(|p| p.id)
                        .or(Some(self.engine.active_pane().id))
                } else {
                    None
                };
                let Some(pane_id) = pane_id else {
                    return Task::none();
                };
                let Some(slot) = self.slot_for_pane(pane_id) else {
                    return Task::none();
                };
                let content = self.content_bounds();
                let ui = self.ui_theme();
                let strip_h = if self.engine.zen_mode {
                    0.0
                } else {
                    ui.progress_bar_height()
                };
                let avail_w = content.width.max(2.0);
                let (pane_w, x_off) = match &self.engine.layout {
                    SplitLayout::Single(_) => (content.width, 0.0),
                    SplitLayout::Dual { ratio, .. } => {
                        let w1 = (avail_w * ratio).round().max(1.0);
                        match slot {
                            SplitSlot::Primary => (w1, 0.0),
                            SplitSlot::Secondary => ((avail_w - w1).max(1.0), w1),
                        }
                    }
                };
                let pane_h = (content.height - strip_h).max(1.0);
                let pos = (
                    (self.cursor_pos.x - content.x - x_off).clamp(0.0, pane_w.max(1.0)),
                    (self.cursor_pos.y - content.y - strip_h).clamp(0.0, pane_h),
                );
                let effs = self.engine.on_pane_pointer_up(pane_id, pos);
                self.apply_effects(effs)
            }
            iced::Event::Mouse(mouse::Event::WheelScrolled { delta }) => {
                if self.engine.picker.is_some() || self.engine.float.is_some() {
                    return Task::none();
                }
                let slot = self.slot_at_cursor();
                let pane_id = self.engine.layout.active_pane(slot).id;
                if self.engine.layout.active_pane(slot).is_library() {
                    let dy_px = match delta {
                        mouse::ScrollDelta::Lines { y, .. } => -y * 48.0,
                        mouse::ScrollDelta::Pixels { y, .. } => -y,
                    };
                    let (vw, vh) = self.engine.layout.active_pane(slot).last_viewport;
                    if let Some(lib) = self.engine.layout.active_pane_mut(slot).library_mut() {
                        lib.scroll_by_wheel(dy_px, vw, vh);
                    }
                    self.engine.request_visible_covers_for_pane_id(pane_id);
                }
                Task::none()
            }
            _ => Task::none(),
        }
    }

    fn handle_route_outcome(
        &mut self,
        outcome: RouteOutcome,
        physical_code: Option<u32>,
    ) -> Task<Message> {
        match outcome {
            RouteOutcome::ConsumedPending {
                start_which_key_seq: Some(seq),
            } => {
                let delay = self.engine.config.raw.general.which_key_delay_ms;
                Task::perform(
                    async move {
                        async_sleep(Duration::from_millis(delay)).await;
                        seq
                    },
                    Message::WhichKeyTimer,
                )
            }
            RouteOutcome::DispatchCommands { commands, count } => {
                for mut inv in commands {
                    if inv.count.is_none() {
                        inv.count = count;
                    }
                    self.engine.enqueue_command(inv);
                }
                if let Some(code) = physical_code {
                    self.engine
                        .input_router
                        .release_guard
                        .suppress_on_transition([code]);
                }
                self.process_engine_commands()
            }
            RouteOutcome::Esc(action) => match action {
                EscAction::ClosePickerAndRestore => {
                    self.engine.close_picker_and_restore();
                    Task::none()
                }
                EscAction::CloseFocusedFloat => {
                    self.engine.float = None;
                    Task::none()
                }
                EscAction::ExitSubmodeToNormal => {
                    self.engine.mode = InputMode::Normal;
                    self.engine.magnify = None;
                    self.engine.region_select = None;
                    self.engine.link_hints = None;
                    Task::none()
                }
                EscAction::ClearSearchOrSelection => {
                    self.engine.clear_search_and_selection();
                    Task::none()
                }
                EscAction::CancelPendingChord | EscAction::NoOp => Task::none(),
            },
            RouteOutcome::LinkHintBackspace => {
                self.engine.on_link_hint_backspace();
                Task::none()
            }
            RouteOutcome::LinkHintChar(ch) => {
                let effs = self.engine.on_link_hint_char(ch);
                self.apply_effects(effs)
            }
            RouteOutcome::MarkRegisterKey(ch) => {
                let effs = self.engine.on_mark_register_key(ch);
                self.apply_effects(effs)
            }
            RouteOutcome::FloatScroll { delta_lines } => {
                if let Some(f) = &mut self.engine.float {
                    f.scroll_by(delta_lines as isize);
                }
                Task::none()
            }
            RouteOutcome::FloatYank => {
                let mut effs = Vec::new();
                self.engine.handle_float_yank(&mut effs);
                self.apply_effects(effs)
            }
            RouteOutcome::FloatJump => {
                self.engine.handle_float_jump();
                Task::none()
            }
            _ => Task::none(),
        }
    }

    fn process_engine_commands(&mut self) -> Task<Message> {
        let was_picker_open = self.engine.picker.is_some();
        let prev_font_path = self.engine.config.raw.theme.font_path.clone();
        let effects = self.engine.process_commands();
        self.sync_pane_viewports();
        self.stage_missing_gpu_tiles();
        let mut task = self.apply_effects(effects);
        if self.engine.config.raw.theme.font_path != prev_font_path
            && let Some(p) = self.engine.config.raw.theme.font_path.as_deref()
            && let Ok(bytes) = std::fs::read(expand_tilde(Path::new(p)))
        {
            task = Task::batch([task, iced::font::load(bytes).map(Message::FontLoaded)]);
        }
        if !was_picker_open && self.engine.picker.is_some() {
            task = Task::batch([task, operation::focus(PICKER_INPUT_ID)]);
        }
        task
    }

    fn apply_effects(&mut self, effects: Vec<EngineEffect>) -> Task<Message> {
        let mut tasks = Vec::new();
        for eff in effects {
            match eff {
                EngineEffect::Quit => {
                    self.engine.shutdown_flush();
                    tasks.push(iced::exit());
                }
                EngineEffect::OpenFileDialog => {
                    tasks.push(Task::perform(
                        async move {
                            let (tx, rx) = futures::channel::oneshot::channel();
                            std::thread::spawn(move || {
                                let picked = rfd::FileDialog::new()
                                    .add_filter("Documents & Comics", &["pdf", "epub", "cbz"])
                                    .pick_file();
                                let _ = tx.send(picked);
                            });
                            rx.await.ok().flatten()
                        },
                        Message::OpenDialogResult,
                    ));
                }
                EngineEffect::TileEvicted(evictions) => {
                    self.push_gpu_evictions(evictions);
                }
                EngineEffect::Toast(toast) => {
                    tasks.push(spawn_toast_timer(&toast));
                }
                EngineEffect::CopyToClipboard(text) => {
                    tasks.push(iced::clipboard::write(text));
                }
                EngineEffect::OpenExternalUrl(url) => {
                    let effs = self.engine.launch_external_url(&url);
                    for sub in effs {
                        if let EngineEffect::Toast(t) = sub {
                            tasks.push(spawn_toast_timer(&t));
                        }
                    }
                }
                EngineEffect::StartHoverGraceTimer(seq) => {
                    let delay = self.engine.config.raw.general.hover_grace_ms;
                    tasks.push(Task::perform(
                        async move {
                            async_sleep(Duration::from_millis(delay)).await;
                            seq
                        },
                        Message::HoverGraceTimer,
                    ));
                }
                EngineEffect::ScheduleSearchDebounce { seq, delay_ms } => {
                    tasks.push(Task::perform(
                        async move {
                            async_sleep(Duration::from_millis(delay_ms)).await;
                            seq
                        },
                        Message::SearchDebounceTimer,
                    ));
                }
                EngineEffect::ScheduleDiscordDebounce { seq, delay_secs } => {
                    tasks.push(Task::perform(
                        async move {
                            async_sleep(Duration::from_secs(delay_secs)).await;
                            seq
                        },
                        Message::DiscordDebounce,
                    ));
                }
                EngineEffect::PeekLinkTarget {
                    source_page,
                    target,
                } => {
                    let pid = self.engine.active_pane().id;
                    let (vw, vh) = self.engine.active_pane().last_viewport;
                    let link = PageLink {
                        rect_norm: [0.1, 0.1, 0.3, 0.14],
                        source_page,
                        target,
                        uri: String::new(),
                    };
                    self.engine.open_link_peek_float(
                        pid,
                        &link,
                        [vw * 0.25, vh * 0.20, 140.0, 20.0],
                        FloatTier::Tier3Focused,
                    );
                }
            }
        }
        Task::batch(tasks)
    }

    fn push_gpu_evictions(&mut self, evictions: Vec<TileId>) {
        if evictions.is_empty() {
            return;
        }
        for tid in &evictions {
            self.gpu_resident_tiles.remove(tid);
        }
        let mut sync = self.gpu_sync.lock().expect("gpu sync lock poisoned");
        sync.evictions.extend(evictions);
    }

    fn stage_missing_gpu_tiles(&mut self) {
        let mut uploads = Vec::new();
        for pane in self.engine.layout.iter() {
            let Some(bid) = pane.buffer_id else {
                continue;
            };
            let Some(buf) = self.engine.buffers.get(bid) else {
                continue;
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
            let bucket = quantize_zoom_bucket(layout.scale, self.engine.scale_factor);
            let generation = buffer_generation(buf.id);
            let epoch = buf.reload_epoch.0;
            for row in &layout.rows {
                let sy_top = row.doc_y - layout.scroll_y;
                if sy_top + row.height_px < -20.0 || sy_top > vh + 20.0 {
                    continue;
                }
                for p in &row.pages {
                    if let Some(tid) = self
                        .engine
                        .tiles
                        .best_available_with_epoch_fallback_readonly(
                            buf.id, generation, epoch, p.page_idx, bucket,
                        )
                        && !self.gpu_resident_tiles.contains(&tid)
                        && let Some(cached) = self.engine.tiles.get_readonly(&tid)
                    {
                        self.gpu_resident_tiles.insert(tid);
                        uploads.push(PendingTextureUpload {
                            tile_id: tid,
                            width: cached.width,
                            height: cached.height,
                            rgba: Arc::clone(&cached.rgba),
                        });
                    }
                }
            }
        }
        if !uploads.is_empty() {
            let mut sync = self.gpu_sync.lock().expect("gpu sync lock poisoned");
            sync.uploads.extend(uploads);
        }
    }

    fn ui_theme(&self) -> UiTheme {
        UiTheme {
            palette: self.engine.config.palette.clone(),
            font_family: self.engine.config.raw.theme.font_family.clone(),
            sizes: self.engine.config.raw.theme.font_sizes.clone(),
            scale_factor: self.engine.scale_factor,
        }
    }

    fn content_bounds(&self) -> Rectangle {
        let ui = self.ui_theme();
        let hairline = hairline_px(self.engine.scale_factor);
        let top = if self.engine.zen_mode {
            0.0
        } else {
            ui.header_height()
        };
        let bottom = if self.engine.zen_mode {
            0.0
        } else {
            ui.statusline_height() + hairline
        };
        Rectangle {
            x: 0.0,
            y: top,
            width: self.window_size.width.max(1.0),
            height: (self.window_size.height - top - bottom).max(1.0),
        }
    }

    fn sync_pane_viewports(&mut self) {
        let _ = self.sync_pane_viewports_inner(false);
    }

    fn sync_pane_viewports_on_resize(&mut self) -> bool {
        self.sync_pane_viewports_inner(true)
    }

    fn sync_pane_viewports_inner(&mut self, defer_if_cached: bool) -> bool {
        let content = self.content_bounds();
        let ui = self.ui_theme();
        let strip_h = if self.engine.zen_mode {
            0.0
        } else {
            ui.progress_bar_height()
        };
        let h = (content.height - strip_h).max(1.0);
        let mut deferred = false;
        // Borrow first, act after: collecting `(id, is_library)` avoids cloning
        // the whole layout (incl. any library) on every sync.
        let pane_info: Vec<(PaneId, bool)> = self
            .engine
            .layout
            .iter()
            .iter()
            .map(|p| (p.id, p.is_library()))
            .collect();
        let dual_ratio = match &self.engine.layout {
            SplitLayout::Dual { ratio, .. } => Some(*ratio),
            SplitLayout::Single(_) => None,
        };
        match pane_info.as_slice() {
            [(id, is_library)] => {
                deferred |=
                    self.engine
                        .set_pane_viewport_ex(*id, content.width, h, defer_if_cached);
                if *is_library {
                    self.engine.request_visible_covers_for_pane_id(*id);
                }
            }
            [
                (primary_id, primary_is_library),
                (secondary_id, secondary_is_library),
            ] => {
                let Some(ratio) = dual_ratio else {
                    return deferred;
                };
                let avail_w = content.width.max(2.0);
                let w1 = (avail_w * ratio).round().max(1.0);
                let w2 = (avail_w - w1).max(1.0);
                deferred |= self
                    .engine
                    .set_pane_viewport_ex(*primary_id, w1, h, defer_if_cached);
                deferred |= self
                    .engine
                    .set_pane_viewport_ex(*secondary_id, w2, h, defer_if_cached);
                if *primary_is_library {
                    self.engine.request_visible_covers_for_pane_id(*primary_id);
                }
                if *secondary_is_library {
                    self.engine
                        .request_visible_covers_for_pane_id(*secondary_id);
                }
            }
            _ => {}
        }
        deferred
    }

    fn slot_at_cursor(&self) -> SplitSlot {
        let SplitLayout::Dual { ratio, .. } = self.engine.layout else {
            return SplitSlot::Primary;
        };
        let content = self.content_bounds();
        if self.cursor_pos.x <= content.width * ratio {
            SplitSlot::Primary
        } else {
            SplitSlot::Secondary
        }
    }

    fn slot_for_pane(&self, id: PaneId) -> Option<SplitSlot> {
        match &self.engine.layout {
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

    fn focus_pane_by_id(&mut self, id: PaneId) {
        if let Some(slot) = self.slot_for_pane(id) {
            let changed = self.engine.active_slot != slot;
            self.engine.active_slot = slot;
            if let Some(bid) = self.engine.active_pane().buffer_id {
                self.engine.buffers.touch_mru(bid);
            }
            if changed {
                self.engine.sync_mode_for_active_pane();
                self.engine.sync_analytics_for_active_pane(false);
                self.engine.sync_discord_immediate();
            }
        }
    }

    pub fn view(&self) -> Element<'_, Message> {
        let ui = self.ui_theme();
        let active_pane = self.engine.active_pane();
        let active_buf = active_pane
            .buffer_id
            .and_then(|bid| self.engine.buffers.get(bid));

        let mut base_col = column![].width(Length::Fill).height(Length::Fill);

        if !self.engine.zen_mode {
            let lib_sub = active_pane.library().and_then(|l| l.status_filter_badge());
            let (title, chapter) = if let Some(buf) = active_buf {
                (
                    buf.title.as_str(),
                    buf.chapter_title(active_pane.active_page),
                )
            } else if active_pane.is_library() {
                ("Library", lib_sub.as_deref())
            } else {
                ("leaf", None)
            };
            base_col = base_col.push(header_bar(&ui, title, chapter, self.window_size.width));
        }

        let viewport_area = self.view_split_area(&ui);
        base_col = base_col.push(
            container(viewport_area)
                .width(Length::Fill)
                .height(Length::Fill),
        );

        if !self.engine.zen_mode {
            let status_el = self.view_statusline(&ui, active_pane, active_buf);
            base_col = base_col.push(status_el);
        }

        let mut layers: Vec<Element<'_, Message>> = vec![base_col.into()];

        // Tier 1: Passive `which-key` (never shown when modal picker is open).
        if self.engine.picker.is_none()
            && let Some((prefix, entries)) = self.engine.input_router.resolver.active_which_key()
        {
            layers.push(which_key_popup(
                &ui,
                prefix,
                entries,
                self.window_size.width,
            ));
        }

        // Tier 2: Exclusive Modal Unified Picker.
        if let Some(picker) = &self.engine.picker {
            layers.push(picker_modal(
                &ui,
                picker,
                self.window_size.width,
                self.engine.input_router.ime_preedit_active,
                Message::PickerQueryChanged,
                Message::PickerControl,
                Message::PickerBackdropDismiss,
                Message::PickerCardNoop,
                Message::PickerSelectRow,
            ));
        }

        // Tier 1: Top-Right Left-Strip Notifications.
        if !self.engine.toasts.items().is_empty() {
            layers.push(notification_stack(
                &ui,
                self.engine.toasts.items(),
                Message::DismissToast,
            ));
        }

        stack(layers)
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }

    fn view_split_area(&self, ui: &UiTheme) -> Element<'_, Message> {
        match &self.engine.layout {
            SplitLayout::Single(pane) => self.view_single_pane(ui, pane, true),
            SplitLayout::Dual {
                primary,
                secondary,
                ratio,
            } => {
                let p_active = self.engine.active_slot == SplitSlot::Primary;
                let s_active = self.engine.active_slot == SplitSlot::Secondary;

                let p_el = self.view_single_pane(ui, primary, p_active);
                let s_el = self.view_single_pane(ui, secondary, s_active);

                let p_weight = ((*ratio) * 1000.0).round().clamp(150.0, 850.0) as u16;
                let s_weight = 1000u16.saturating_sub(p_weight).max(150);

                // Padding around pages separates vertical splits cleanly with zero divider line.
                row![
                    container(p_el)
                        .width(Length::FillPortion(p_weight))
                        .height(Length::Fill),
                    container(s_el)
                        .width(Length::FillPortion(s_weight))
                        .height(Length::Fill),
                ]
                .width(Length::Fill)
                .height(Length::Fill)
                .into()
            }
        }
    }

    fn view_single_pane(&self, ui: &UiTheme, pane: &Pane, is_active: bool) -> Element<'_, Message> {
        let buf = pane.buffer_id.and_then(|bid| self.engine.buffers.get(bid));
        let (progress, chapter_ticks) = if let Some(buf) = buf {
            let total = buf.page_count().max(1) as f32;
            ((pane.active_page as f32 + 1.0) / total, buf.chapter_ticks())
        } else {
            (0.0, Vec::new())
        };

        let mut col = column![].width(Length::Fill).height(Length::Fill);
        if !self.engine.zen_mode {
            // Progress bars take dedicated layout height and stay locally active on every buffer pane.
            col = col.push(pane_top_progress_strip(
                ui,
                buf.is_some(),
                progress,
                &chapter_ticks,
            ));
        }

        let mut pane_layers: Vec<Element<'_, Message>> = match &pane.content {
            PaneContent::Document(_) if buf.is_some() => {
                let buf = buf.expect("checked");
                let canvas = self.view_document_shader(ui, pane, buf, is_active);
                let mut v = vec![canvas];
                if is_active
                    && self.engine.mode == InputMode::LinkHints
                    && let Some(hints) = &self.engine.link_hints
                    && hints.pane_id == pane.id
                {
                    v.extend(self.view_link_hint_badges(ui, pane, buf, hints));
                }
                if is_active
                    && self.engine.mode == InputMode::Magnify
                    && let Some(mag) = &self.engine.magnify
                    && let Some(lens) = self.view_magnify_lens(ui, pane, buf, mag)
                {
                    v.push(lens);
                }
                v
            }
            PaneContent::Library(lib) => vec![library_pane_view(
                ui,
                pane.id,
                lib,
                pane.last_viewport,
                &self.engine.config.raw.calibre.format_priority,
                &self.cover_handles,
                Message::LibraryClickItem,
                Message::LibraryFocusPane(pane.id),
            )],
            _ => vec![self.view_home_screen(ui, pane.id)],
        };

        if is_active
            && let Some(f) = &self.engine.float
            && f.pane_id == pane.id
        {
            let view = pane.effective_view();
            let peek_page_aspect = match &f.payload {
                FloatPayload::PdfLinkPeek {
                    buffer_id,
                    target_page,
                    ..
                } => self.engine.buffers.get(*buffer_id).and_then(|tb| {
                    tb.page_sizes
                        .get(*target_page as usize)
                        .map(|s| s.width / s.height.max(1.0))
                }),
                _ => None,
            };
            let peek_tile_id = match &f.payload {
                FloatPayload::PdfLinkPeek {
                    buffer_id,
                    target_page,
                    ..
                } => self.engine.buffers.get(*buffer_id).and_then(|tb| {
                    let layout = compute_layout(
                        tb,
                        view.scroll_mode,
                        view.zoom_mode,
                        view.spread,
                        view.direction,
                        view.spread_offset,
                        pane.anchor,
                        pane.just_jumped,
                        pane.last_viewport.0,
                        pane.last_viewport.1,
                    );
                    let bkt = quantize_zoom_bucket(layout.scale, self.engine.scale_factor);
                    self.find_best_tile_readonly(
                        tb.id,
                        buffer_generation(tb.id),
                        tb.reload_epoch.0,
                        *target_page,
                        bkt,
                    )
                }),
                _ => None,
            };
            pane_layers.push(floating_surface_card(
                ui,
                f,
                pane.last_viewport,
                peek_tile_id,
                peek_page_aspect,
                view.shader,
                Arc::clone(&self.gpu_sync),
                self.modifiers,
                Message::Viewport,
                Message::FloatMouseEnter,
                Message::FloatMouseExit,
                Message::FloatPromoteFocus,
            ));
        }

        if pane_layers.len() == 1 {
            col = col.push(pane_layers.pop().expect("len is 1"));
        } else {
            col = col.push(stack(pane_layers).width(Length::Fill).height(Length::Fill));
        }

        col.into()
    }

    fn home_username_color(&self, ui: &UiTheme) -> RgbColor {
        let p = &ui.palette;
        let raw = [
            p.base08, p.base09, p.base0a, p.base0b, p.base0c, p.base0d, p.base0e,
        ];
        let mut unique: Vec<RgbColor> = Vec::with_capacity(raw.len());
        for c in raw {
            if !unique.iter().any(|u| {
                (u.r - c.r).abs() < 0.005 && (u.g - c.g).abs() < 0.005 && (u.b - c.b).abs() < 0.005
            }) {
                unique.push(c);
            }
        }
        let chromatic: Vec<RgbColor> = unique
            .iter()
            .copied()
            .filter(|c| (c.r - c.g).abs() > 0.01 || (c.g - c.b).abs() > 0.01)
            .collect();
        let pool = if chromatic.is_empty() {
            &unique
        } else {
            &chromatic
        };
        pool[self.home_accent_slot % pool.len()]
    }

    fn view_home_screen<'a>(&self, ui: &UiTheme, pane_id: PaneId) -> Element<'a, Message> {
        let p = &ui.palette;
        let font = ui.font();
        let font_bold = ui.font_bold();
        let bg = to_iced(p.base00);
        let fg = to_iced(p.base05);
        let muted = to_iced(p.base04);
        let key_col = to_iced(p.base0d);
        let rule_col = to_iced(p.base03);
        let user_col = to_iced(self.home_username_color(ui));

        let greeting_sz = (ui.sizes.picker_prompt * 1.55).round();
        let hint_sz = ui.sizes.statusline;

        let greeting = row![
            text("hello, ")
                .font(font)
                .size(greeting_sz)
                .color(fg)
                .wrapping(text::Wrapping::None),
            text(self.username.clone())
                .font(font_bold)
                .size(greeting_sz)
                .color(user_col)
                .wrapping(text::Wrapping::None),
        ]
        .align_y(Vertical::Center);

        let rule_w = (greeting_sz * 10.5).round().max(220.0);
        let rule = container(space::horizontal().height(Length::Fixed(ui.hairline())))
            .width(Length::Fixed(rule_w))
            .height(Length::Fixed(ui.hairline()))
            .style(move |_| container::Style {
                background: Some(Background::Color(rule_col)),
                ..Default::default()
            });

        let hint_row = |key: &'static str, desc: &'static str| -> Element<'a, Message> {
            row![
                container(
                    text(key)
                        .font(font_bold)
                        .size(hint_sz)
                        .color(key_col)
                        .wrapping(text::Wrapping::None)
                )
                .width(Length::Fixed((ui.char_advance(hint_sz) * 9.0).ceil())),
                text(desc)
                    .font(font)
                    .size(hint_sz)
                    .color(muted)
                    .wrapping(text::Wrapping::None),
            ]
            .spacing(8.0)
            .align_y(Vertical::Center)
            .into()
        };

        let hints = column![
            hint_row("SPC f f", "open file"),
            hint_row("SPC f r", "recent files"),
            hint_row("SPC b", "bookmarks"),
            hint_row(":q", "quit"),
        ]
        .spacing(6.0);

        let body = column![greeting, rule, hints]
            .spacing(14.0)
            .align_x(Horizontal::Center);

        let box_el = container(body)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Horizontal::Center)
            .align_y(Vertical::Center)
            .style(move |_| container::Style {
                background: Some(Background::Color(bg)),
                ..Default::default()
            });

        mouse_area(box_el)
            .on_press(Message::Viewport(ViewportInteraction::FocusPane(pane_id)))
            .into()
    }

    fn view_link_hint_badges<'a>(
        &self,
        ui: &UiTheme,
        pane: &Pane,
        buf: &Buffer,
        hints: &leaf_core::keymap::LinkHintState,
    ) -> Vec<Element<'a, Message>> {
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
        let (disp_sx, disp_sy) = effective_display_scroll(pane, &layout, vw, vh);
        let p = &ui.palette;
        let font = ui.font();
        let font_bold = ui.font_bold();
        let size = ui.sizes.statusline;
        let hairline = ui.hairline();
        let bg = to_iced(p.base01);
        let border_col = to_iced(p.base0a);
        let typed_col = to_iced(p.base04);
        let rem_col = to_iced(p.base0a);
        let badge_h = (size * 1.55).round().max(18.0);
        let adv = ui.char_advance(size);

        let mut layers = Vec::new();
        for item in hints.matching_items() {
            // Find page geometry in current layout so hints stay pinned during smooth scroll.
            let Some(page_pos) = layout
                .rows
                .iter()
                .flat_map(|r| r.pages.iter())
                .find(|pg| pg.page_idx == item.link.source_page)
            else {
                continue;
            };
            let px = page_pos.doc_x - disp_sx;
            let py = page_pos.doc_y - disp_sy;
            let lx = px + item.link.rect_norm[0] * page_pos.width_px;
            let ly = py + item.link.rect_norm[1] * page_pos.height_px;
            let badge_w = (item.label.len() as f32 * adv + 10.0).ceil();
            let clamped_x = lx.clamp(4.0, (vw - badge_w - 4.0).max(4.0));
            let clamped_y = ly.clamp(4.0, (vh - badge_h - 4.0).max(4.0));

            let typed_len = hints.typed.len().min(item.label.len());
            let (typed_part, rem_part) = item.label.split_at(typed_len);
            let mut label_row = row![].align_y(Vertical::Center);
            if !typed_part.is_empty() {
                label_row = label_row.push(
                    text(typed_part.to_owned())
                        .font(font)
                        .size(size)
                        .color(typed_col)
                        .wrapping(text::Wrapping::None),
                );
            }
            label_row = label_row.push(
                text(rem_part.to_owned())
                    .font(font_bold)
                    .size(size)
                    .color(rem_col)
                    .wrapping(text::Wrapping::None),
            );

            let pill = container(label_row)
                .height(Length::Fixed(badge_h))
                .padding([0.0, 5.0])
                .align_y(Vertical::Center)
                .style(move |_| container::Style {
                    background: Some(Background::Color(bg)),
                    border: sharp_border(border_col, hairline),
                    ..Default::default()
                });

            layers.push(
                container(pill)
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .padding(Padding {
                        top: clamped_y,
                        right: 0.0,
                        bottom: 0.0,
                        left: clamped_x,
                    })
                    .align_x(Horizontal::Left)
                    .align_y(Vertical::Top)
                    .into(),
            );
        }
        layers
    }

    fn view_document_shader(
        &self,
        ui: &UiTheme,
        pane: &Pane,
        buf: &Buffer,
        is_focused: bool,
    ) -> Element<'_, Message> {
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
        let (disp_sx, disp_sy) = effective_display_scroll(pane, &layout, vw, vh);

        let bucket = quantize_zoom_bucket(layout.scale, self.engine.scale_factor);
        let generation = buffer_generation(buf.id);
        let epoch = buf.reload_epoch.0;
        let frame_rgba = ui.palette.page_frame.to_array();
        let is_dark = view.shader == leaf_core::pane::ShaderMode::Dark;
        let sel_rgb = ui.palette.base0d;
        let active_hit_rgb = ui.palette.base0a;
        let show_search_for_pane = self.engine.active_pane().buffer_id == Some(buf.id);

        let mut pages = Vec::new();
        let mut frame_rects = Vec::new();
        let mut overlay_rects = Vec::new();

        for row in &layout.rows {
            let sy_top = row.doc_y - disp_sy;
            let sy_bot = sy_top + row.height_px;
            if sy_bot < -20.0 || sy_top > vh + 20.0 {
                continue;
            }

            frame_rects.push(DrawSolidRect {
                rect: Rectangle {
                    x: row.doc_x - disp_sx,
                    y: sy_top,
                    width: row.width_px,
                    height: row.height_px,
                },
                color: frame_rgba,
                border_color: None,
            });

            for p in &row.pages {
                let tile_id =
                    self.find_best_tile_readonly(buf.id, generation, epoch, p.page_idx, bucket);
                let page_x = p.doc_x - disp_sx;
                let page_y = p.doc_y - disp_sy;
                pages.push(DrawPageQuad {
                    tile_id,
                    rect: Rectangle {
                        x: page_x,
                        y: page_y,
                        width: p.width_px,
                        height: p.height_px,
                    },
                    uv_rect: [0.0, 0.0, 1.0, 1.0],
                    shader_mode: view.shader,
                });

                // Hovered link visual highlight (`base0D` tint + crisp 1px border).
                if is_focused
                    && let Some((hl_pid, hl_link)) = &self.engine.hovered_link
                    && *hl_pid == pane.id
                    && hl_link.source_page == p.page_idx
                {
                    let r = hl_link.rect_norm;
                    overlay_rects.push(DrawSolidRect {
                        rect: Rectangle {
                            x: page_x + r[0] * p.width_px,
                            y: page_y + r[1] * p.height_px,
                            width: ((r[2] - r[0]) * p.width_px).max(4.0),
                            height: ((r[3] - r[1]) * p.height_px).max(4.0),
                        },
                        color: [sel_rgb.r, sel_rgb.g, sel_rgb.b, 0.20],
                        border_color: Some([sel_rgb.r, sel_rgb.g, sel_rgb.b, 0.88]),
                    });
                }

                // Matching on-canvas link hint outlines (`base0A`).
                if is_focused
                    && self.engine.mode == InputMode::LinkHints
                    && let Some(hints) = &self.engine.link_hints
                    && hints.pane_id == pane.id
                {
                    for item in hints.matching_items() {
                        if item.link.source_page != p.page_idx {
                            continue;
                        }
                        let r = item.link.rect_norm;
                        overlay_rects.push(DrawSolidRect {
                            rect: Rectangle {
                                x: page_x + r[0] * p.width_px,
                                y: page_y + r[1] * p.height_px,
                                width: ((r[2] - r[0]) * p.width_px).max(4.0),
                                height: ((r[3] - r[1]) * p.height_px).max(4.0),
                            },
                            color: [active_hit_rgb.r, active_hit_rgb.g, active_hit_rgb.b, 0.14],
                            border_color: Some([
                                active_hit_rgb.r,
                                active_hit_rgb.g,
                                active_hit_rgb.b,
                                0.90,
                            ]),
                        });
                    }
                }

                // Post-shader line-merged text selection overlays.
                for r in self.engine.selection_line_rects(buf.id, epoch, p.page_idx) {
                    overlay_rects.push(DrawSolidRect {
                        rect: Rectangle {
                            x: page_x + r[0] * p.width_px,
                            y: page_y + r[1] * p.height_px,
                            width: (r[2] - r[0]) * p.width_px,
                            height: (r[3] - r[1]) * p.height_px,
                        },
                        color: [
                            sel_rgb.r,
                            sel_rgb.g,
                            sel_rgb.b,
                            if is_dark { 0.18 } else { 0.24 },
                        ],
                        border_color: if is_dark {
                            Some([sel_rgb.r, sel_rgb.g, sel_rgb.b, 0.85])
                        } else {
                            None
                        },
                    });
                }

                // Post-shader search hit overlays (`base0A` active / `base0D` passive).
                if show_search_for_pane {
                    for hit in &self.engine.search.hits {
                        if hit.page_idx != p.page_idx {
                            continue;
                        }
                        let is_active_hit = self.engine.search.active_hit == Some(hit.hit_idx);
                        let c = if is_active_hit {
                            active_hit_rgb
                        } else {
                            sel_rgb
                        };
                        let alpha = if is_dark {
                            if is_active_hit { 0.22 } else { 0.14 }
                        } else if is_active_hit {
                            0.36
                        } else {
                            0.22
                        };
                        let border_color = if is_dark {
                            Some([c.r, c.g, c.b, if is_active_hit { 0.95 } else { 0.72 }])
                        } else if is_active_hit {
                            Some([c.r, c.g, c.b, 0.90])
                        } else {
                            None
                        };
                        for r in &hit.line_rects {
                            overlay_rects.push(DrawSolidRect {
                                rect: Rectangle {
                                    x: page_x + r[0] * p.width_px,
                                    y: page_y + r[1] * p.height_px,
                                    width: (r[2] - r[0]) * p.width_px,
                                    height: (r[3] - r[1]) * p.height_px,
                                },
                                color: [c.r, c.g, c.b, alpha],
                                border_color,
                            });
                        }
                    }
                }
            }
        }

        // `RegionSelect` dimmed canvas overlay + rubber-band rectangle.
        let is_region_select = is_focused && self.engine.mode == InputMode::RegionSelect;
        if is_region_select {
            overlay_rects.push(DrawSolidRect {
                rect: Rectangle {
                    x: 0.0,
                    y: 0.0,
                    width: vw,
                    height: vh,
                },
                color: [0.0, 0.0, 0.0, 0.42],
                border_color: None,
            });
            if let Some(reg) = &self.engine.region_select
                && reg.pane_id == pane.id
                && let Some([rx, ry, rw, rh]) = reg.normalized_pane_rect()
                && rw > 1.0
                && rh > 1.0
            {
                overlay_rects.push(DrawSolidRect {
                    rect: Rectangle {
                        x: rx,
                        y: ry,
                        width: rw,
                        height: rh,
                    },
                    color: [sel_rgb.r, sel_rgb.g, sel_rgb.b, 0.14],
                    border_color: Some([sel_rgb.r, sel_rgb.g, sel_rgb.b, 0.95]),
                });
            }
        }

        let over_link = is_focused
            && self
                .engine
                .hovered_link
                .as_ref()
                .is_some_and(|(pid, _)| *pid == pane.id);

        let program = ViewportProgram {
            pane_id: pane.id,
            interactive: true,
            is_focused,
            over_link,
            is_region_select,
            void_color: ui.palette.base00,
            dark_paper: ui.palette.dark_paper,
            dark_ink: ui.palette.base05,
            pages,
            frame_rects,
            overlay_rects,
            gpu_sync: Arc::clone(&self.gpu_sync),
            modifiers: self.modifiers,
            on_interaction: Message::Viewport,
        };

        shader(program)
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }

    fn view_magnify_lens(
        &self,
        ui: &UiTheme,
        pane: &Pane,
        buf: &Buffer,
        mag: &leaf_core::pane::MagnifyState,
    ) -> Option<Element<'_, Message>> {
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
        // Source anchor is the lens box's *clamped* centre, not the raw
        // reticle position: at pane edges the box is displaced inward, and
        // using the raw centre would offset the magnified point from the
        // box centre by the clamp delta × zoom.
        let [lx, ly, lw, lh] = mag.lens_rect_in_pane(vw, vh);
        let (cx, cy) = (lx + lw * 0.5, ly + lh * 0.5);
        let target_page = layout.rows.iter().flat_map(|r| r.pages.iter()).find(|p| {
            let px = p.doc_x - layout.scroll_x;
            let py = p.doc_y - layout.scroll_y;
            cx >= px && cx <= px + p.width_px && cy >= py && cy <= py + p.height_px
        })?;

        let px = target_page.doc_x - layout.scroll_x;
        let py = target_page.doc_y - layout.scroll_y;
        let nx = ((cx - px) / target_page.width_px.max(1.0)).clamp(0.0, 1.0);
        let ny = ((cy - py) / target_page.height_px.max(1.0)).clamp(0.0, 1.0);

        let zoomed_w = target_page.width_px * mag.zoom_factor;
        let zoomed_h = target_page.height_px * mag.zoom_factor;
        let draw_x = lw * 0.5 - nx * zoomed_w;
        let draw_y = lh * 0.5 - ny * zoomed_h;

        let mag_bucket =
            quantize_zoom_bucket(layout.scale * mag.zoom_factor, self.engine.scale_factor);
        let tile_id = self.find_best_tile_readonly(
            buf.id,
            buffer_generation(buf.id),
            buf.reload_epoch.0,
            target_page.page_idx,
            mag_bucket,
        );

        let program = ViewportProgram {
            pane_id: pane.id,
            interactive: false,
            is_focused: false,
            over_link: false,
            is_region_select: false,
            void_color: ui.palette.base00,
            dark_paper: ui.palette.dark_paper,
            dark_ink: ui.palette.base05,
            pages: vec![DrawPageQuad {
                tile_id,
                rect: Rectangle {
                    x: draw_x,
                    y: draw_y,
                    width: zoomed_w,
                    height: zoomed_h,
                },
                uv_rect: [0.0, 0.0, 1.0, 1.0],
                shader_mode: view.shader,
            }],
            frame_rects: vec![DrawSolidRect {
                rect: Rectangle {
                    x: draw_x,
                    y: draw_y,
                    width: zoomed_w,
                    height: zoomed_h,
                },
                color: ui.palette.page_frame.to_array(),
                border_color: None,
            }],
            overlay_rects: vec![DrawSolidRect {
                rect: Rectangle {
                    x: 0.0,
                    y: 0.0,
                    width: lw,
                    height: lh,
                },
                color: [0.0, 0.0, 0.0, 0.0],
                border_color: Some(ui.palette.base04.to_array()),
            }],
            gpu_sync: Arc::clone(&self.gpu_sync),
            modifiers: self.modifiers,
            on_interaction: Message::Viewport,
        };

        let _ = to_iced_alpha;
        let lens_box = container(shader(program).width(Length::Fill).height(Length::Fill))
            .width(Length::Fixed(lw))
            .height(Length::Fixed(lh));

        Some(
            container(lens_box)
                .width(Length::Fill)
                .height(Length::Fill)
                .padding(Padding {
                    top: ly.max(0.0),
                    right: 0.0,
                    bottom: 0.0,
                    left: lx.max(0.0),
                })
                .align_x(Horizontal::Left)
                .align_y(Vertical::Top)
                .into(),
        )
    }

    fn find_best_tile_readonly(
        &self,
        buffer_id: leaf_core::buffer::BufferId,
        generation: u32,
        reload_epoch: u64,
        page_idx: u32,
        target_bucket: u16,
    ) -> Option<TileId> {
        self.engine
            .tiles
            .best_available_with_epoch_fallback_readonly(
                buffer_id,
                generation,
                reload_epoch,
                page_idx,
                target_bucket,
            )
    }

    fn view_statusline<'a>(
        &'a self,
        ui: &UiTheme,
        pane: &Pane,
        buf: Option<&'a Buffer>,
    ) -> Element<'a, Message> {
        let view = pane.effective_view();
        let pending = self.engine.input_router.resolver.pending_display();

        if let Some(buf) = buf {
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
            let rows = build_spread_rows(
                &buf.page_sizes,
                view.spread,
                view.spread_offset,
                view.direction,
            );
            let active_row_idx = row_index_for_page(&rows, pane.active_page);
            let physical_page_label = if let Some(row) = rows.get(active_row_idx) {
                let (a, b) = row.page_range_1based();
                match b {
                    Some(b_page) => format!("{a}-{b_page}/{}", buf.page_count()),
                    None => format!("{a}/{}", buf.page_count()),
                }
            } else {
                format!("{}/{}", pane.active_page + 1, buf.page_count())
            };

            let logical_page_label = buf
                .page_label(pane.active_page as usize)
                .map(|lbl| format!("({lbl})"));

            let mut scroll_flags = vec![match view.scroll_mode {
                ScrollMode::Continuous => "CONT",
                ScrollMode::Paged => "PAGE",
            }];
            if view.spread == SpreadMode::Dual {
                scroll_flags.push("DUAL");
            }
            if view.direction == leaf_core::pane::ReadingDirection::Rtl {
                scroll_flags.push("RTL");
            }

            let hovered_link = self
                .engine
                .hovered_link
                .as_ref()
                .filter(|(pid, _)| *pid == pane.id)
                .map(|(_, link)| match &link.target {
                    leaf_core::buffer::LinkTarget::External(url) => url.clone(),
                    leaf_core::buffer::LinkTarget::Internal { page_idx, .. } => {
                        format!("-> p.{}", page_idx + 1)
                    }
                });

            let selection_active = self
                .engine
                .selection
                .as_ref()
                .is_some_and(|s| Some(s.buffer_id) == pane.buffer_id);

            let eta_label = if self.engine.config.raw.analytics.enabled
                && self.engine.config.raw.analytics.statusline_eta
                && !self.engine.config.is_analytics_ignored(&buf.path)
            {
                self.engine.analytics.statusline_eta(buf, pane.active_page)
            } else {
                None
            };

            let data = StatuslineData {
                mode_label: self.engine.status_mode_label(),
                search_counter: self.engine.search.status_badge(),
                filter_label: None,
                selection_active,
                pipe_label: self.engine.status_pipe_label(),
                format_label: Some(buf.format.as_str()),
                scroll_flags,
                shader_label: view.shader.label(),
                eta_label,
                hovered_link,
                pending_keys: pending,
                zoom_label: view.zoom_mode.format_status(layout.scale),
                physical_page_label,
                logical_page_label,
            };
            statusline(ui, &data, self.window_size.width)
        } else if let Some(lib) = pane.library() {
            let filter_label = if lib.filter_locked {
                lib.status_filter_badge()
            } else {
                None
            };
            let view_lbl = match lib.view_mode {
                leaf_core::config::LibraryViewMode::Grid => "GRID",
                leaf_core::config::LibraryViewMode::List => "LIST",
            };
            let data = StatuslineData {
                mode_label: self.engine.status_mode_label(),
                search_counter: None,
                filter_label,
                selection_active: false,
                pipe_label: self.engine.status_pipe_label(),
                format_label: Some("LIB"),
                scroll_flags: vec![view_lbl],
                shader_label: None,
                eta_label: None,
                hovered_link: None,
                pending_keys: pending,
                zoom_label: String::new(),
                physical_page_label: format!("{} books", lib.total_visible_items()),
                logical_page_label: None,
            };
            statusline(ui, &data, self.window_size.width)
        } else {
            let data = StatuslineData {
                mode_label: self.engine.status_mode_label(),
                search_counter: None,
                filter_label: None,
                selection_active: false,
                pipe_label: self.engine.status_pipe_label(),
                format_label: None,
                scroll_flags: Vec::new(),
                shader_label: None,
                eta_label: None,
                hovered_link: None,
                pending_keys: pending,
                zoom_label: String::new(),
                physical_page_label: "0/0".to_owned(),
                logical_page_label: None,
            };
            statusline(ui, &data, self.window_size.width)
        }
    }
}

fn effective_display_scroll(
    pane: &Pane,
    layout: &leaf_core::pane::ComputedLayout,
    vw: f32,
    vh: f32,
) -> (f32, f32) {
    let max_sx = (layout.total_width_px - vw).max(0.0);
    let max_sy = (layout.total_height_px + layout.overscroll_px - vh).max(0.0);
    (
        (layout.scroll_x + pane.smooth_offset_x).clamp(0.0, max_sx),
        (layout.scroll_y + pane.smooth_offset_y).clamp(0.0, max_sy),
    )
}

async fn async_sleep(duration: Duration) {
    let (tx, rx) = futures::channel::oneshot::channel::<()>();
    std::thread::spawn(move || {
        std::thread::sleep(duration);
        let _ = tx.send(());
    });
    let _ = rx.await;
}

fn spawn_toast_timer(toast: &ToastItem) -> Task<Message> {
    let id = toast.id;
    let ms = toast.duration_ms;
    Task::perform(
        async move {
            async_sleep(Duration::from_millis(ms)).await;
            id
        },
        Message::DismissToast,
    )
}
