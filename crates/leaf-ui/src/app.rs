use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures::channel::mpsc::{Receiver, channel};
use iced::advanced::Widget as _;
use iced::alignment::{Horizontal, Vertical};
use iced::keyboard::{self, Modifiers};
use iced::mouse;
use iced::widget::{
    column, container, image as iced_image, mouse_area, operation, row, shader, space, stack, text,
};
use iced::window;
use iced::{Background, Element, Length, Padding, Point, Rectangle, Size, Subscription, Task};
use rustc_hash::FxHashSet;

use leaf_core::buffer::{Buffer, BufferId};
#[cfg(feature = "qa-harness")]
use leaf_core::command::CommandInvocation;
use leaf_core::config::{Config, RgbColor, XdgDirs};
use leaf_core::float::{FloatPayload, FloatTier};
use leaf_core::keymap::{EscAction, OverlayTier, RouteOutcome};
use leaf_core::notify::ToastItem;
use leaf_core::pane::{
    ComputedLayout, Pane, PaneContent, PaneId, ScrollMode, SplitLayout, SplitSlot, SpreadMode,
    compute_layout_with_metrics, quantize_zoom_bucket,
};
use leaf_core::render::{TileId, WorkerEvent};
use leaf_core::{AppState, EngineEffect, InputMode, NotifySeverity, expand_tilde};

use crate::input::{physical_key_to_code, to_raw_key_input};
use crate::theme::{UiTheme, build_iced_theme, sharp_border, to_iced};
use crate::viewport::{
    DrawPageQuad, DrawSolidRect, GpuSyncOp, GpuSyncQueue, PendingTextureUpload, SharedGpuSync,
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
struct WorkerStreamHandle(u64, Arc<Mutex<Option<Receiver<WorkerEvent>>>>);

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
    SelectionEdgeTick(leaf_core::pane::PaneId),
    HeaderMenuToggle,
    SettingsAction(&'static str),
    DictEntryClick(usize),
    PickerHoverRow(usize),
    OpenTocPicker,
    StatuslineModeClick,
    StatuslineZoomClick,
    WhichKeyHideTimer(u64),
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
    #[cfg(feature = "qa-harness")]
    TakeScreenshot(PathBuf),
    #[cfg(feature = "qa-harness")]
    ScreenshotCaptured(PathBuf, window::Screenshot),
}

pub struct LeafApp {
    engine: AppState,
    gpu_sync: SharedGpuSync,
    gpu_resident_tiles: FxHashSet<TileId>,
    last_staged_pages: HashMap<PaneId, (BufferId, u64, u32, u32, u16)>,
    cover_handles: HashMap<String, iced_image::Handle>,
    last_library_click: Option<(Instant, PaneId, String)>,
    worker_rx_handle: WorkerStreamHandle,
    modifiers: Modifiers,
    window_id: Option<window::Id>,
    window_size: Size,
    cursor_pos: Point,
    username: String,
    home_accent_slot: usize,
    ui_theme_cached: UiTheme,
    iced_theme_cached: iced::Theme,
    home_user_color_cached: RgbColor,
    resize_seq: u64,
    last_anim_instant: Option<Instant>,
    wheel_accum: f32,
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

/// SIGINT/SIGTERM watcher: a tiny libc signal(2) handler flips an
/// atomic flag; a poll thread forwards it as a WorkerEvent so the
/// app flushes positions/analytics and exits through the normal
/// quit path instead of dying with debounced state unflushed.
static SIGNAL_QUIT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

extern "C" fn leaf_signal_handler(_sig: i32) {
    // Second signal while a (possibly hung) flush is running: exit
    // immediately instead of requiring SIGKILL. _exit is
    // async-signal-safe.
    if SIGNAL_QUIT.swap(true, std::sync::atomic::Ordering::SeqCst) {
        unsafe extern "C" {
            fn _exit(status: i32) -> !;
        }
        unsafe { _exit(130) }
    }
}

fn install_signal_watcher(tx: futures::channel::mpsc::Sender<WorkerEvent>) {
    static INSTALLED: std::sync::Once = std::sync::Once::new();
    INSTALLED.call_once(|| {
        // SAFETY: signal(2) with a plain fn pointer handler that only
        // touches an atomic flag is async-signal-safe.
        unsafe {
            unsafe extern "C" {
                fn signal(signum: i32, handler: usize) -> usize;
            }
            signal(2, leaf_signal_handler as *const () as usize); // SIGINT
            signal(15, leaf_signal_handler as *const () as usize); // SIGTERM
        }
        std::thread::Builder::new()
            .name("leaf-signal-watcher".to_owned())
            .spawn(move || {
                loop {
                    if SIGNAL_QUIT.load(std::sync::atomic::Ordering::SeqCst) {
                        leaf_core::render::pool::send_event(&tx, WorkerEvent::SignalQuit);
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
            })
            .map_err(|e| {
                tracing::error!(%e, "failed to spawn signal watcher; SIGINT/SIGTERM flush-and-exit disabled");
            })
            .ok();
    });
}

impl LeafApp {
    pub fn boot(
        xdg: XdgDirs,
        config: Config,
        config_error: Option<String>,
        initial_files: Vec<PathBuf>,
    ) -> (Self, Task<Message>) {
        let (tx, rx) = channel(config.raw.render.completion_capacity);
        install_signal_watcher(tx.clone());
        let mut engine = AppState::new(xdg, config, tx);
        let gpu_sync = Arc::new(Mutex::new(GpuSyncQueue::default()));

        if let Some(err) = config_error {
            engine.push_toast(NotifySeverity::Error, "Config error (using defaults)", err);
        }

        if let Some(first) = initial_files.first() {
            let is_epub = leaf_core::buffer::DocFormat::detect(first).ok()
                == Some(leaf_core::buffer::DocFormat::Epub);
            let res = if is_epub {
                engine
                    .open_path_async_in_slot(first, SplitSlot::Primary)
                    .map(|_| ())
            } else {
                engine
                    .open_path_in_slot(first, SplitSlot::Primary)
                    .map(|_| ())
            };
            if let Err(err) = res {
                tracing::error!(path = %first.display(), %err, "failed to open initial file");
                engine.push_toast(NotifySeverity::Error, "Open failed", err.to_string());
            }
        }
        if let Some(second) = initial_files.get(1) {
            engine.split_active();
            let is_epub = leaf_core::buffer::DocFormat::detect(second).ok()
                == Some(leaf_core::buffer::DocFormat::Epub);
            let res = if is_epub {
                engine
                    .open_path_async_in_slot(second, SplitSlot::Secondary)
                    .map(|_| ())
            } else {
                engine
                    .open_path_in_slot(second, SplitSlot::Secondary)
                    .map(|_| ())
            };
            if let Err(err) = res {
                tracing::error!(path = %second.display(), %err, "failed to open second file");
                engine.push_toast(NotifySeverity::Error, "Open failed", err.to_string());
            }
            engine.set_active_slot(SplitSlot::Primary);
        }

        let mut boot_tasks = Vec::new();

        let mut boot_effects = Vec::new();
        Self::run_qa_boot_harness(&mut engine, &mut boot_tasks, &mut boot_effects);

        if engine.picker().is_some() {
            boot_tasks.push(operation::focus(PICKER_INPUT_ID));
        }

        let win_w = engine.config().raw.window.width;
        let win_h = engine.config().raw.window.height;
        let home_accent_slot = random_accent_slot();
        let ui_theme_cached = Self::build_ui_theme(&engine);
        let iced_theme_cached = build_iced_theme(&engine.config().palette);
        let home_user_color_cached =
            Self::compute_home_username_color(&engine.config().palette, home_accent_slot);

        let mut app = Self {
            engine,
            gpu_sync,
            gpu_resident_tiles: FxHashSet::default(),
            last_staged_pages: HashMap::new(),
            cover_handles: HashMap::new(),
            last_library_click: None,
            worker_rx_handle: WorkerStreamHandle(1, Arc::new(Mutex::new(Some(rx)))),
            modifiers: Modifiers::empty(),
            window_id: None,
            window_size: Size::new(win_w, win_h),
            cursor_pos: Point::ORIGIN,
            username: resolve_username(),
            home_accent_slot,
            ui_theme_cached,
            iced_theme_cached,
            home_user_color_cached,
            resize_seq: 0,
            last_anim_instant: None,
            wheel_accum: 0.0,
        };
        // Flush boot-time queued effects (initial toasts) through the
        // single delivery point.
        let boot_flush = app.apply_effects(boot_effects);
        (app, Task::batch([Task::batch(boot_tasks), boot_flush]))
    }

    /// QA harness (feature `qa-harness`): LEAF_BOOT_COMMANDS /
    /// LEAF_SCREENSHOT_AFTER_MS env backdoors for screenshot-driven
    /// visual QA. Not compiled into normal builds.
    #[cfg(feature = "qa-harness")]
    fn run_qa_boot_harness(
        engine: &mut leaf_core::AppState,
        boot_tasks: &mut Vec<Task<Message>>,
        boot_effects: &mut Vec<leaf_core::EngineEffect>,
    ) {
        if let Ok(cmds_str) = std::env::var("LEAF_BOOT_COMMANDS") {
            for raw_cmd in cmds_str.split(';').map(str::trim).filter(|s| !s.is_empty()) {
                if let Some(q) = raw_cmd.strip_prefix("picker.query ") {
                    engine.update_picker_query(q.to_owned());
                } else if let Some(q) = raw_cmd.strip_prefix("search ") {
                    engine.start_search(q.to_owned());
                } else if let Some(keys) = raw_cmd.strip_prefix("visual.keys ") {
                    let mut effs = Vec::new();
                    for tok in keys.split_whitespace() {
                        engine.on_visual_key(tok, &mut effs);
                    }
                    boot_effects.extend(effs);
                } else {
                    let mut parts = raw_cmd.split_whitespace();
                    if let Some(name) = parts.next() {
                        if leaf_core::command::CommandRegistry::canonical_name(name).is_none() {
                            engine.push_toast(
                                NotifySeverity::Warn,
                                "Unknown boot command",
                                name.to_owned(),
                            );
                        } else {
                            let args: Vec<String> = parts.map(str::to_owned).collect();
                            engine.enqueue_command(CommandInvocation::new(name).with_args(args));
                            boot_effects.extend(engine.process_commands());
                        }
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
    }

    #[cfg(not(feature = "qa-harness"))]
    fn run_qa_boot_harness(
        _engine: &mut leaf_core::AppState,
        _boot_tasks: &mut Vec<Task<Message>>,
        _boot_effects: &mut Vec<leaf_core::EngineEffect>,
    ) {
    }

    pub fn title(&self) -> String {
        let pane = self.engine.active_pane();
        if pane.is_library() {
            return "Library — leaf".to_owned();
        }
        if let Some(bid) = pane.buffer_id
            && let Some(buf) = self.engine.buffers().get(bid)
        {
            return format!("{} — leaf", buf.title);
        }
        "leaf".to_owned()
    }

    pub fn theme(&self) -> iced::Theme {
        self.iced_theme_cached.clone()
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
                if matches!(ev, WorkerEvent::SignalQuit) {
                    // SIGINT/SIGTERM: run the same flush-and-exit path
                    // as an in-app quit (debounced positions would
                    // otherwise be lost with the process).
                    self.engine.shutdown_flush();
                    return iced::exit();
                }
                if let WorkerEvent::TileRendered {
                    tile_id,
                    width,
                    height,
                    rgba,
                    ..
                } = &ev
                {
                    let valid = self
                        .engine
                        .buffers()
                        .get(tile_id.buffer_id)
                        .is_some_and(|b| b.reload_epoch.0 == tile_id.reload_epoch);
                    if valid {
                        self.gpu_resident_tiles.insert(*tile_id);
                        let mut sync = self.gpu_sync.lock().expect("gpu sync lock poisoned");
                        sync.ops.push(GpuSyncOp::Upload(PendingTextureUpload {
                            tile_id: *tile_id,
                            width: *width,
                            height: *height,
                            rgba: Arc::clone(rgba),
                        }));
                    }
                } else if let WorkerEvent::CoverReady {
                    generation: _,
                    item_key,
                    width,
                    height,
                    rgba,
                } = &ev
                {
                    let handle = iced_image::Handle::from_rgba(*width, *height, rgba.to_vec());
                    self.cover_handles.insert(item_key.clone(), handle);
                }
                let opened_ok = matches!(&ev, WorkerEvent::DocumentOpened { result: Ok(_), .. });
                let effects = self.engine.handle_worker_event(ev);
                if opened_ok {
                    self.sync_pane_viewports();
                    self.stage_missing_gpu_tiles();
                }
                self.cover_handles
                    .retain(|k, _| self.engine.cover_cache().contains(k));
                self.apply_effects(effects)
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
                        if self.engine.picker().is_some() {
                            return Task::none();
                        }
                        let mods = (
                            self.modifiers.shift(),
                            self.modifiers.alt(),
                            self.modifiers.control(),
                        );
                        let effs = self
                            .engine
                            .on_pane_pointer_moved_with_mods(pane_id, pos, mods);
                        let mut task = self.apply_effects(effs);
                        // Dragging near the pane edge: start the
                        // auto-scroll ticker (it self-sustains while
                        // the pointer stays in the edge zone).
                        if self.engine.selection_edge_dir(pane_id).is_some()
                            || self.engine.visual_edge_dir(pane_id).is_some()
                        {
                            let edge_ms = self.engine.config().raw.view.edge_scroll_ms;
                            task = Task::batch([
                                task,
                                Task::perform(
                                    async move {
                                        async_sleep(Duration::from_millis(edge_ms)).await;
                                        pane_id
                                    },
                                    Message::SelectionEdgeTick,
                                ),
                            ]);
                        }
                        return task;
                    }
                    ViewportInteraction::PointerLeft => {
                        return self.clear_hover_on_pointer_left();
                    }
                    ViewportInteraction::RightClick { pane_id, pos } => {
                        if self.engine.picker().is_some() {
                            return Task::none();
                        }
                        let effs = self.engine.on_pane_right_click(pane_id, pos);
                        return self.apply_effects(effs);
                    }
                    ViewportInteraction::MiddleClick { pane_id, pos } => {
                        if self.engine.picker().is_some() {
                            return Task::none();
                        }
                        let effs = self.engine.on_pane_middle_click(pane_id, pos);
                        return self.apply_effects(effs);
                    }
                    ViewportInteraction::PointerDown { pane_id, pos } => {
                        if self.engine.picker().is_some() {
                            return Task::none();
                        }
                        self.engine.analytics_on_input();
                        let effs = self.engine.on_pane_pointer_down(pane_id, pos);
                        return self.apply_effects(effs);
                    }
                    ViewportInteraction::PointerUp { pane_id, pos } => {
                        if self.engine.picker().is_some() {
                            return Task::none();
                        }
                        let effs = self.engine.on_pane_pointer_up(pane_id, pos);
                        return self.apply_effects(effs);
                    }
                    ViewportInteraction::WheelScroll { pane_id, dx, dy } => {
                        if self.engine.picker().is_some() {
                            // Mouse wheel drives the picker selection,
                            // accumulated so trackpad pixel streams
                            // don't spin one row per micro-event.
                            self.wheel_accum += dy;
                            let steps = self.wheel_accum.trunc();
                            if steps != 0.0 {
                                self.engine.move_picker_selection(steps as isize);
                                self.wheel_accum -= steps;
                            }
                            return Task::none();
                        }
                        if let Some(f) = &self.engine.float()
                            && (f.pointer_over_card
                                || (f.tier == FloatTier::Tier3Focused && !f.dismiss_on_unhandled()))
                        {
                            let cols = self.engine.dict_wrap_cols_for_float(f);
                            let f = self.engine.float_mut().expect("float checked");
                            if dy > 0.0 {
                                f.scroll_by(1, cols);
                            } else if dy < 0.0 {
                                f.scroll_by(-1, cols);
                            }
                            return Task::none();
                        }
                        if let Some(slot) = self.slot_for_pane(pane_id) {
                            let view = self.engine.layout().active_pane(slot).effective_view();
                            if view.scroll_mode == ScrollMode::Paged {
                                if dy > 4.0 {
                                    self.engine.turn_row(slot, 1);
                                } else if dy < -4.0 {
                                    self.engine.turn_row(slot, -1);
                                }
                            } else {
                                self.engine.scroll_pane_by(slot, dx, dy);
                            }
                            self.stage_missing_gpu_tiles();
                            let effs = self.engine.drain_pending_effects();
                            return self.apply_effects(effs);
                        }
                    }
                    ViewportInteraction::WheelZoom {
                        pane_id,
                        factor,
                        cursor_pane_pos,
                    } => {
                        if self.engine.picker().is_some() {
                            return Task::none();
                        }
                        if self.engine.mode() == InputMode::Magnify {
                            self.engine.zoom_magnify(factor > 1.0);
                            return Task::none();
                        }
                        if let Some(slot) = self.slot_for_pane(pane_id) {
                            self.engine.step_zoom(slot, factor, Some(cursor_pane_pos));
                            self.stage_missing_gpu_tiles();
                        }
                    }
                }
                Task::none()
            }
            Message::OpenDialogResult(path) => {
                if let Some(p) = path {
                    match self
                        .engine
                        .open_path_async_in_slot(&p, self.engine.active_slot())
                    {
                        Ok(Some(_)) => {
                            self.sync_pane_viewports();
                            self.stage_missing_gpu_tiles();
                        }
                        Ok(None) => {}
                        Err(err) => {
                            self.engine.push_toast(
                                NotifySeverity::Error,
                                "Open failed",
                                err.to_string(),
                            );
                            return self.apply_effects(Vec::new());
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
                self.stage_missing_gpu_tiles_if_needed(true);
                Task::none()
            }
            Message::FontLoaded(_) => Task::none(),
            Message::WhichKeyTimer(seq) => {
                if self
                    .engine
                    .input_router_mut()
                    .resolver
                    .on_which_key_timer(seq)
                {
                    Task::perform(
                        async move {
                            async_sleep(Duration::from_millis(3000)).await;
                            seq
                        },
                        Message::WhichKeyHideTimer,
                    )
                } else {
                    Task::none()
                }
            }
            Message::HeaderMenuToggle => {
                self.engine
                    .enqueue_command(leaf_core::command::CommandInvocation::new(
                        "view.settings_menu",
                    ));
                self.process_engine_commands()
            }
            Message::SettingsAction(action) => self.handle_settings_action(action),
            Message::DictEntryClick(idx) => {
                self.engine.activate_dict_entry(idx);
                Task::none()
            }
            Message::PickerHoverRow(idx) => {
                // Hover drives the same path as keyboard (live preview).
                let len = self
                    .engine
                    .picker()
                    .as_ref()
                    .map(|p| p.candidates.len())
                    .unwrap_or(0);
                if idx < len {
                    let cur = self.engine.picker().map(|p| p.selected).unwrap_or(0);
                    self.engine
                        .move_picker_selection(idx as isize - cur as isize);
                }
                Task::none()
            }
            Message::OpenTocPicker => {
                self.engine
                    .enqueue_command(leaf_core::command::CommandInvocation::new("picker.toc"));
                self.process_engine_commands()
            }
            Message::StatuslineModeClick => {
                self.engine
                    .enqueue_command(leaf_core::command::CommandInvocation::new(
                        "picker.commands",
                    ));
                self.process_engine_commands()
            }
            Message::StatuslineZoomClick => self.handle_settings_action("zoom_cycle"),
            Message::SelectionEdgeTick(pane_id) => {
                let stepped = self.engine.selection_edge_step(pane_id)
                    || self.engine.visual_edge_step(pane_id);
                let drain = self.apply_effects(Vec::new());
                if stepped {
                    let edge_ms = self.engine.config().raw.view.edge_scroll_ms;
                    Task::batch([
                        drain,
                        Task::perform(
                            async move {
                                async_sleep(Duration::from_millis(edge_ms)).await;
                                pane_id
                            },
                            Message::SelectionEdgeTick,
                        ),
                    ])
                } else {
                    drain
                }
            }
            Message::WhichKeyHideTimer(seq) => {
                self.engine.input_router_mut().resolver.hide_which_key(seq);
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
                self.engine.toasts_mut().dismiss(id);
                Task::none()
            }
            Message::FloatMouseEnter => {
                self.engine.float_pointer_enter();
                Task::none()
            }
            Message::FloatMouseExit => {
                if let Some(seq) = self.engine.float_pointer_exit() {
                    return self.spawn_hover_grace_timer(seq);
                }
                Task::none()
            }
            Message::FloatPromoteFocus => {
                // Clicking an already-focused link peek jumps to its
                // target (mouse equivalent of RET); otherwise promote.
                let peek_focused = matches!(
                    self.engine.float().map(|f| f.tier),
                    Some(leaf_core::float::FloatTier::Tier3Focused)
                ) && self
                    .engine
                    .float()
                    .as_ref()
                    .is_some_and(|f| f.jump_target().is_some());
                if peek_focused {
                    self.engine.handle_float_jump();
                } else {
                    self.engine.promote_float_to_focused();
                }
                self.apply_effects(Vec::new())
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
                // Guard like hover: a click queued before a refresh
                // shrank the list must not wrap onto an arbitrary row.
                let len = self
                    .engine
                    .picker()
                    .map(|p| p.candidates.len())
                    .unwrap_or(0);
                if idx < len {
                    let cur = self.engine.picker().map(|p| p.selected).unwrap_or(0);
                    self.engine
                        .move_picker_selection(idx as isize - cur as isize);
                }
                let effects = self.engine.commit_picker(false);
                let mut task = self.apply_effects(effects);
                if self.engine.picker().is_some() {
                    task = Task::batch([task, operation::focus(PICKER_INPUT_ID)]);
                }
                task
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
                    let (vw, vh) = self.engine.layout().active_pane(slot).last_viewport;
                    if let Some(lib) = self.engine.layout_mut().active_pane_mut(slot).library_mut()
                    {
                        let _ = lib.select_by_key(&key, vw, vh);
                    }
                    if is_double {
                        self.engine.open_selected_library_item(false);
                        self.sync_pane_viewports();
                        self.stage_missing_gpu_tiles();
                        return self.apply_effects(Vec::new());
                    }
                    self.engine.request_visible_covers_for_pane_id(pid);
                }
                Task::none()
            }
            #[cfg(feature = "qa-harness")]
            Message::TakeScreenshot(out_path) => {
                if let Some(wid) = self.window_id {
                    return window::screenshot(wid)
                        .map(move |shot| Message::ScreenshotCaptured(out_path.clone(), shot));
                }
                self.engine.shutdown_flush();
                iced::exit()
            }
            #[cfg(feature = "qa-harness")]
            Message::ScreenshotCaptured(out_path, shot) => {
                if let Some(parent) = out_path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                if let Err(err) = leaf_core::buffer::save_rgba_png(
                    &out_path,
                    shot.size.width,
                    shot.size.height,
                    &shot.rgba,
                ) {
                    tracing::error!(path = %out_path.display(), %err, "failed to save screenshot");
                }
                self.engine.shutdown_flush();
                iced::exit()
            }
        }
    }

    fn handle_settings_action(&mut self, action: &'static str) -> Task<Message> {
        match action {
            "toc" | "commands" | "recent" => {
                self.engine.close_float();
            }
            _ => {}
        }
        let cmd = match action {
            "zoom_cycle" => "view.cycle_zoom",
            "shader" => "view.toggle_shader",
            "spread" => "view.toggle_spread",
            "direction" => "view.toggle_direction",
            "scroll_mode" => "view.toggle_scroll_mode",
            "smooth" => "view.toggle_smooth_scroll",
            "zen" => "view.toggle_zen",
            "toc" => "picker.toc",
            "commands" => "picker.commands",
            "recent" => "picker.recent",
            _ => "",
        };
        if cmd.is_empty() {
            return Task::none();
        }
        self.engine
            .enqueue_command(leaf_core::command::CommandInvocation::new(cmd));
        let task = self.process_engine_commands();
        self.engine.refresh_settings_menu();
        task
    }

    fn handle_picker_control(&mut self, ctrl: PickerControlKey) -> Task<Message> {
        match ctrl {
            PickerControlKey::Esc => {
                self.engine.close_picker_and_restore();
                Task::none()
            }
            PickerControlKey::Enter { secondary } => {
                let effects = self.engine.commit_picker(secondary);
                let mut task = self.apply_effects(effects);
                // Commit may have opened a fresh picker (e.g. M-x ->
                // picker.ex): focus its input like the dispatch path.
                if self.engine.picker().is_some() {
                    task = Task::batch([task, operation::focus(PICKER_INPUT_ID)]);
                }
                task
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
                let effs = self.engine.drain_pending_effects();
                self.apply_effects(effs)
            }
            PickerControlKey::DeleteWord => {
                self.engine.picker_delete_word();
                let effs = self.engine.drain_pending_effects();
                self.apply_effects(effs)
            }
        }
    }

    fn current_overlay_tier(&self) -> OverlayTier {
        if self.engine.picker().is_some() {
            OverlayTier::ModalPicker
        } else if self.engine.mode() == InputMode::RegionSelect {
            OverlayTier::ModalRegionSelect
        } else if let Some(f) = &self.engine.float()
            && (f.tier == FloatTier::Tier3Focused
                || (matches!(f.payload, leaf_core::float::FloatPayload::Dictionary { .. })
                    && f.pointer_over_card))
        {
            OverlayTier::FocusedFloat {
                dismiss_on_unhandled: f.dismiss_on_unhandled(),
            }
        } else {
            OverlayTier::None
        }
    }

    fn spawn_hover_grace_timer(&self, seq: u64) -> Task<Message> {
        let delay = self.engine.config().raw.general.hover_grace_ms;
        Task::perform(
            async move {
                async_sleep(Duration::from_millis(delay)).await;
                seq
            },
            Message::HoverGraceTimer,
        )
    }

    fn split_pane_widths(avail_w: f32, ratio: f32) -> (f32, f32) {
        let clamped_ratio = ratio.clamp(0.15, 0.85);
        let w1 = (avail_w.max(2.0) * clamped_ratio).round().max(1.0);
        let w2 = (avail_w.max(2.0) - w1).max(1.0);
        (w1, w2)
    }

    /// Pointer left the window (or window lost focus): clear hover state and
    /// start the Tier-1 hover grace timer, mirroring the engine's
    /// move-off-link path (`on_pane_pointer_moved` with no link).
    fn clear_hover_on_pointer_left(&mut self) -> Task<Message> {
        self.engine.clear_hovered_link();
        if let Some(f) = self.engine.float_mut()
            && f.tier == FloatTier::Tier1Hover
        {
            f.pointer_over_link = false;
        }
        if let Some(seq) = self.engine.float_pointer_exit() {
            return self.spawn_hover_grace_timer(seq);
        }
        Task::none()
    }

    fn handle_iced_event(&mut self, ev: iced::Event, status: iced::event::Status) -> Task<Message> {
        if self.engine.picker().is_some()
            && !self.engine.input_router_mut().ime_preedit_active
            && let iced::Event::Keyboard(keyboard::Event::KeyPressed {
                modified_key,
                modifiers,
                ..
            }) = &ev
            && let Some(ctrl) = match_picker_control_key(
                modified_key,
                *modifiers,
                &self.engine.config().raw.keymap.picker,
            )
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
                        self.engine.input_router_mut().ime_preedit_active = !text.is_empty();
                    }
                    iced::advanced::input_method::Event::Closed => {
                        self.engine.input_router_mut().ime_preedit_active = false;
                    }
                    iced::advanced::input_method::Event::Commit(text) => {
                        self.engine.input_router_mut().ime_preedit_active = false;
                        if self.current_overlay_tier() == OverlayTier::None
                            && self.engine.is_library_filter_editing()
                        {
                            for ch in text.chars().filter(|c| !c.is_control()) {
                                self.engine.handle_library_filter_char(ch);
                            }
                        }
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
                    self.refresh_cached_themes();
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
                    self.engine.input_router_mut().on_unfocused();
                    self.engine.on_window_focus_change(false);
                    self.clear_hover_on_pointer_left()
                }
                window::Event::FileDropped(path) => {
                    let slot = self.slot_at_cursor();
                    let prev_slot = self.engine.active_slot();
                    self.engine.set_active_slot(slot);
                    self.engine.after_pane_switch();
                    match self.engine.open_path_async_in_slot(&path, slot) {
                        Ok(Some(_)) => {
                            self.sync_pane_viewports();
                            self.stage_missing_gpu_tiles();
                        }
                        Ok(None) => {}
                        Err(err) => {
                            self.engine.set_active_slot(prev_slot);
                            self.engine.after_pane_switch();
                            self.engine.push_toast(
                                NotifySeverity::Error,
                                "Drop failed",
                                err.to_string(),
                            );
                            return self.apply_effects(Vec::new());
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
                        .input_router_mut()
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
                    // Autorepeat of a key that just opened/closed a modal
                    // must not re-fire — checked BEFORE the Captured
                    // early-return, or the freshly focused picker input
                    // would capture the opening key's repeats as text.
                    // (Only modal-transition codes are ever armed, so
                    // ordinary typing/hold repeats are unaffected.)
                    if repeat
                        && self
                            .engine
                            .input_router_mut()
                            .release_guard
                            .should_ignore_repeat(physical_key_to_code(&physical_key))
                    {
                        return Task::none();
                    }
                    if status == iced::event::Status::Captured {
                        return Task::none();
                    }
                    self.engine.analytics_on_input();
                    let tier = self.current_overlay_tier();
                    if matches!(tier, OverlayTier::None)
                        && !self.engine.input_router_mut().ime_preedit_active
                        && self.engine.is_library_filter_editing()
                    {
                        // Configured filter bindings ([keymap.filter])
                        // first; unmapped keys keep built-in behavior.
                        let raw = to_raw_key_input(
                            &modified_key,
                            modifiers,
                            physical_key_to_code(&physical_key),
                            repeat,
                        );
                        let filter_action = leaf_core::keymap::canonicalize_key(&raw)
                            .and_then(|tok| self.engine.config().raw.keymap.filter.get(&tok))
                            .and_then(|v| match v {
                                leaf_core::config::BindingValue::Command(c) => Some(c.clone()),
                                leaf_core::config::BindingValue::Detailed { cmd, .. } => {
                                    cmd.clone()
                                }
                                leaf_core::config::BindingValue::Chain(_) => None,
                            });
                        match filter_action.as_deref() {
                            Some("cancel") => {
                                if let Some(code) = physical_key_to_code(&physical_key) {
                                    self.engine
                                        .input_router_mut()
                                        .release_guard
                                        .suppress_on_transition([code]);
                                }
                                self.engine.handle_library_filter_cancel();
                                return Task::none();
                            }
                            Some("confirm") => {
                                if let Some(code) = physical_key_to_code(&physical_key) {
                                    self.engine
                                        .input_router_mut()
                                        .release_guard
                                        .suppress_on_transition([code]);
                                }
                                self.engine.handle_library_filter_submit();
                                return Task::none();
                            }
                            Some("backspace") => {
                                self.engine.handle_library_filter_backspace();
                                return Task::none();
                            }
                            Some("delete-word") => {
                                self.engine.handle_library_filter_delete_word();
                                return Task::none();
                            }
                            Some("clear-line") => {
                                self.engine.handle_library_filter_clear();
                                return Task::none();
                            }
                            _ => {}
                        }
                        let plain = !modifiers.control() && !modifiers.alt() && !modifiers.logo();
                        match &modified_key {
                            keyboard::Key::Named(keyboard::key::Named::Escape) if plain => {
                                if let Some(code) = physical_key_to_code(&physical_key) {
                                    self.engine
                                        .input_router_mut()
                                        .release_guard
                                        .suppress_on_transition([code]);
                                }
                                self.engine.handle_library_filter_cancel();
                                return Task::none();
                            }
                            keyboard::Key::Named(keyboard::key::Named::Enter) if plain => {
                                if let Some(code) = physical_key_to_code(&physical_key) {
                                    self.engine
                                        .input_router_mut()
                                        .release_guard
                                        .suppress_on_transition([code]);
                                }
                                self.engine.handle_library_filter_submit();
                                return Task::none();
                            }
                            keyboard::Key::Named(keyboard::key::Named::Backspace)
                                if modifiers.control() && !modifiers.alt() && !modifiers.logo() =>
                            {
                                self.engine.handle_library_filter_delete_word();
                                return Task::none();
                            }
                            keyboard::Key::Named(keyboard::key::Named::Backspace) if plain => {
                                self.engine.handle_library_filter_backspace();
                                return Task::none();
                            }
                            keyboard::Key::Named(keyboard::key::Named::Space) if plain => {
                                self.engine.handle_library_filter_char(' ');
                                return Task::none();
                            }
                            keyboard::Key::Character(s)
                                if modifiers.control()
                                    && !modifiers.alt()
                                    && !modifiers.logo()
                                    && s.eq_ignore_ascii_case("u") =>
                            {
                                self.engine.handle_library_filter_clear();
                                return Task::none();
                            }
                            keyboard::Key::Character(s)
                                if modifiers.control()
                                    && !modifiers.alt()
                                    && !modifiers.logo()
                                    && s.eq_ignore_ascii_case("w") =>
                            {
                                self.engine.handle_library_filter_delete_word();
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
                            // While editing, keys are ours: swallow
                            // everything except list navigation arrows,
                            // which fall through to the library trie.
                            _ => {
                                if !matches!(
                                    &modified_key,
                                    keyboard::Key::Named(
                                        keyboard::key::Named::ArrowUp
                                            | keyboard::key::Named::ArrowDown
                                    )
                                ) {
                                    return Task::none();
                                }
                            }
                        }
                    }
                    let raw = to_raw_key_input(
                        &modified_key,
                        modifiers,
                        physical_key_to_code(&physical_key),
                        repeat,
                    );
                    let outcome = self.engine.route_key_press(&raw, tier);
                    if matches!(outcome, RouteOutcome::DismissFloatAndRepass) {
                        self.engine.close_float();
                        let next_outcome = self.engine.route_key_press(&raw, OverlayTier::None);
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
                if self.engine.picker().is_some() || status != iced::event::Status::Ignored {
                    return Task::none();
                }
                let in_region = self.engine.mode() == InputMode::RegionSelect
                    && self
                        .engine
                        .region_select_state()
                        .as_ref()
                        .is_some_and(|r| r.start_pos.is_some());
                let sel_buffer = self
                    .engine
                    .selection()
                    .as_ref()
                    .filter(|s| s.is_dragging)
                    .map(|s| s.version.buffer_id);
                let visual_drag = self.engine.mode() == InputMode::Visual
                    && self.engine.has_pointer_drag_origin();
                if !in_region && sel_buffer.is_none() && !visual_drag {
                    return Task::none();
                }
                let pane_id = if in_region {
                    self.engine
                        .region_select_state()
                        .as_ref()
                        .map(|r| r.pane_id)
                } else if visual_drag && sel_buffer.is_none() {
                    Some(self.engine.active_pane().id)
                } else if let Some(bid) = sel_buffer {
                    self.engine
                        .layout()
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
                let strip_h = if self.engine.zen_mode() {
                    0.0
                } else {
                    ui.progress_bar_height()
                };
                let avail_w = content.width.max(2.0);
                let (pane_w, x_off) = match &self.engine.layout() {
                    SplitLayout::Single(_) => (content.width, 0.0),
                    SplitLayout::Dual { ratio, .. } => {
                        let (w1, w2) = Self::split_pane_widths(avail_w, *ratio);
                        match slot {
                            SplitSlot::Primary => (w1, 0.0),
                            SplitSlot::Secondary => (w2, w1),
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
                if self.engine.picker().is_some() || self.engine.float().is_some() {
                    return Task::none();
                }
                let slot = self.slot_at_cursor();
                let pane_id = self.engine.layout().active_pane(slot).id;
                if self.engine.layout().active_pane(slot).is_library() {
                    let line_px = self.engine.config().raw.view.wheel_scroll_px;
                    let dy_px = match delta {
                        mouse::ScrollDelta::Lines { y, .. } => -y * line_px,
                        mouse::ScrollDelta::Pixels { y, .. } => -y,
                    };
                    let (vw, vh) = self.engine.layout().active_pane(slot).last_viewport;
                    if let Some(lib) = self.engine.layout_mut().active_pane_mut(slot).library_mut()
                    {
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
                let delay = self.engine.config().raw.general.which_key_delay_ms;
                Task::perform(
                    async move {
                        async_sleep(Duration::from_millis(delay)).await;
                        seq
                    },
                    Message::WhichKeyTimer,
                )
            }
            RouteOutcome::DispatchCommands { commands, count } => {
                let modal_before = (
                    self.engine.picker().is_some(),
                    self.engine.mode(),
                    self.engine.float().is_some(),
                );
                for (i, mut inv) in commands.into_iter().enumerate() {
                    if i == 0 && inv.count.is_none() {
                        inv.count = count;
                    }
                    self.engine.enqueue_command(inv);
                }
                let task = self.process_engine_commands();
                // Arm autorepeat suppression ONLY when the dispatch
                // changed modal state (picker opened, submode entered,
                // float appeared). Arming every dispatch would kill
                // hold-to-scroll/zoom/step for ordinary motions.
                let modal_after = (
                    self.engine.picker().is_some(),
                    self.engine.mode(),
                    self.engine.float().is_some(),
                );
                if modal_before != modal_after
                    && let Some(code) = physical_code
                {
                    self.engine
                        .input_router_mut()
                        .release_guard
                        .suppress_on_transition([code]);
                }
                task
            }
            RouteOutcome::Esc(action) => {
                if let Some(code) = physical_code {
                    self.engine
                        .input_router_mut()
                        .release_guard
                        .suppress_on_transition([code]);
                }
                match action {
                    EscAction::ClosePickerAndRestore => {
                        self.engine.close_picker_and_restore();
                        Task::none()
                    }
                    EscAction::CloseFocusedFloat => {
                        self.engine.close_float();
                        Task::none()
                    }
                    EscAction::ExitSubmodeToNormal => {
                        self.engine.exit_submode_to_base();
                        Task::none()
                    }
                    EscAction::ClearSearchOrSelection => {
                        if self
                            .engine
                            .float()
                            .is_some_and(|f| f.tier == FloatTier::Tier3Focused)
                        {
                            self.engine.close_float();
                        } else {
                            self.engine.clear_search_and_selection();
                        }
                        Task::none()
                    }
                    EscAction::NoOp => {
                        if self
                            .engine
                            .float()
                            .is_some_and(|f| f.tier == FloatTier::Tier3Focused)
                        {
                            self.engine.close_float();
                        }
                        Task::none()
                    }
                    EscAction::CancelPendingChord => Task::none(),
                }
            }
            RouteOutcome::LinkHintBackspace => {
                self.engine.on_link_hint_backspace();
                Task::none()
            }
            RouteOutcome::VisualKey(token) => {
                // Arm autorepeat suppression when this press can be
                // satisfied/cancelled by its own repeats (toggles and
                // pending operators/find/g/object) or re-fires K.
                let visual_pending = self.engine.visual().as_ref().is_some_and(|v| {
                    v.yank_pending
                        || v.pending_g
                        || v.pending_find.is_some()
                        || v.pending_obj_around.is_some()
                });
                if (visual_pending || matches!(token.as_str(), "v" | "V" | "K"))
                    && let Some(code) = physical_code
                {
                    self.engine
                        .input_router_mut()
                        .release_guard
                        .suppress_on_transition([code]);
                }
                let mut effs = Vec::new();
                self.engine.on_visual_key(&token, &mut effs);
                self.apply_effects(effs)
            }
            RouteOutcome::LinkHintChar(ch) => {
                // First press exits hint mode; arm suppression so its
                // repeats don't execute as Normal-mode keys.
                if let Some(code) = physical_code {
                    self.engine
                        .input_router_mut()
                        .release_guard
                        .suppress_on_transition([code]);
                }
                let effs = self.engine.on_link_hint_char(ch);
                self.apply_effects(effs)
            }
            RouteOutcome::MarkRegisterKey(ch) => {
                if let Some(code) = physical_code {
                    self.engine
                        .input_router_mut()
                        .release_guard
                        .suppress_on_transition([code]);
                }
                let effs = self.engine.on_mark_register_key(ch);
                self.apply_effects(effs)
            }
            RouteOutcome::FloatScroll { delta_lines } => {
                // A focused link-peek float has no scroll state: j/k
                // scrolls the document (and drops the peek) instead of
                // being swallowed for nothing.
                if delta_lines.abs() <= 9
                    && matches!(
                        self.engine.float().map(|f| &f.payload),
                        Some(leaf_core::float::FloatPayload::PdfLinkPeek { .. })
                    )
                {
                    self.engine.close_float();
                    let step = self.engine.active_pane().effective_view().scroll_step_px
                        * delta_lines as f32;
                    self.engine
                        .scroll_pane_by(self.engine.active_slot(), 0.0, step);
                    self.stage_missing_gpu_tiles();
                    return self.apply_effects(Vec::new());
                }
                let cols = self
                    .engine
                    .float()
                    .as_ref()
                    .map(|f| self.engine.dict_wrap_cols_for_float(f))
                    .unwrap_or(50);
                if let Some(f) = self.engine.float_mut() {
                    f.scroll_by(delta_lines as isize, cols);
                }
                Task::none()
            }
            RouteOutcome::FloatEntryStep { delta } => {
                let cols = self
                    .engine
                    .float()
                    .as_ref()
                    .map(|f| self.engine.dict_wrap_cols_for_float(f))
                    .unwrap_or(50);
                if let Some(f) = self.engine.float_mut() {
                    f.step_entry(delta as isize, cols);
                }
                Task::none()
            }
            RouteOutcome::FloatYank => {
                if let Some(code) = physical_code {
                    self.engine
                        .input_router_mut()
                        .release_guard
                        .suppress_on_transition([code]);
                }
                let mut effs = Vec::new();
                self.engine.handle_float_yank(&mut effs);
                self.apply_effects(effs)
            }
            RouteOutcome::FloatJump => {
                let settings_selected = match self.engine.float().map(|f| &f.payload) {
                    Some(leaf_core::float::FloatPayload::SettingsMenu { selected, .. }) => {
                        Some(*selected)
                    }
                    _ => None,
                };
                if let Some(selected) = settings_selected {
                    // Entity actions (toggles, cycles) must not repeat
                    // while Enter is held.
                    if let Some(code) = physical_code {
                        self.engine
                            .input_router_mut()
                            .release_guard
                            .suppress_on_transition([code]);
                    }
                    let action = leaf_core::float::SETTINGS_MENU_ACTIONS
                        .get(selected)
                        .copied()
                        .unwrap_or("shader");
                    return self.handle_settings_action(action);
                }
                if let Some(code) = physical_code {
                    self.engine
                        .input_router_mut()
                        .release_guard
                        .suppress_on_transition([code]);
                }
                self.engine.handle_float_jump();
                self.apply_effects(Vec::new())
            }
            RouteOutcome::Ignored => {
                if self.engine.mode() == leaf_core::InputMode::Visual {
                    self.engine.clear_visual_pendings();
                }
                Task::none()
            }
            _ => Task::none(),
        }
    }

    fn process_engine_commands(&mut self) -> Task<Message> {
        let was_picker_open = self.engine.picker().is_some();
        let prev_font_path = self.engine.config().raw.theme.font_path.clone();
        let effects = self.engine.process_commands();
        self.refresh_cached_themes();
        self.sync_pane_viewports();
        self.stage_missing_gpu_tiles();
        let mut task = self.apply_effects(effects);
        if self.engine.config().raw.theme.font_path != prev_font_path
            && let Some(p) = self
                .engine
                .config()
                .raw
                .theme
                .font_path
                .as_deref()
                .filter(|p| !p.trim().is_empty())
        {
            match std::fs::read(expand_tilde(Path::new(p))) {
                Ok(bytes) => {
                    task = Task::batch([task, iced::font::load(bytes).map(Message::FontLoaded)]);
                }
                Err(e) => {
                    tracing::warn!(%e, path = %p, "theme.font_path unreadable after reload");
                }
            }
        }
        if !was_picker_open && self.engine.picker().is_some() {
            task = Task::batch([task, operation::focus(PICKER_INPUT_ID)]);
        }
        task
    }

    fn apply_effects(&mut self, effects: Vec<EngineEffect>) -> Task<Message> {
        // Single delivery point: toasts queued by any direct engine
        // call since the last drain ride along here.
        let mut effects = effects;
        effects.extend(self.engine.drain_pending_effects());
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
                    tasks.push(iced::clipboard::write(text).map(|_| Message::PickerCardNoop));
                }
                EngineEffect::CopyImageToClipboard {
                    rgba,
                    width,
                    height,
                } => {
                    let image = iced::clipboard::Image {
                        rgba: rgba.to_vec().into(),
                        size: iced::Size { width, height },
                    };
                    tasks.push(
                        iced::clipboard::write(iced::clipboard::Content::Image(image))
                            .map(|_| Message::PickerCardNoop),
                    );
                }
                EngineEffect::StartHoverGraceTimer(seq) => {
                    tasks.push(self.spawn_hover_grace_timer(seq));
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
            }
        }
        Task::batch(tasks)
    }

    fn push_gpu_evictions(&mut self, evictions: Vec<TileId>) {
        let orphan_clear = self.engine.tiles().is_empty() && !self.gpu_resident_tiles.is_empty();
        if evictions.is_empty() && !orphan_clear {
            return;
        }
        if orphan_clear {
            self.gpu_resident_tiles.clear();
        }
        for tid in &evictions {
            self.gpu_resident_tiles.remove(tid);
        }
        let mut sync = self.gpu_sync.lock().expect("gpu sync lock poisoned");
        if orphan_clear {
            sync.ops.push(GpuSyncOp::ClearAll);
        }
        sync.ops.extend(evictions.into_iter().map(GpuSyncOp::Evict));
    }

    fn stage_missing_gpu_tiles(&mut self) {
        self.stage_missing_gpu_tiles_if_needed(false);
    }

    fn stage_missing_gpu_tiles_if_needed(&mut self, skip_if_unchanged: bool) {
        if self.engine.tiles().is_empty() && !self.gpu_resident_tiles.is_empty() {
            self.gpu_resident_tiles.clear();
            self.last_staged_pages.clear();
            let mut sync = self.gpu_sync.lock().expect("gpu sync lock poisoned");
            sync.ops.push(GpuSyncOp::ClearAll);
        }
        let metrics = self.engine.layout_metrics();
        let mut uploads = Vec::new();
        for pane in self.engine.layout().iter() {
            let Some(bid) = pane.buffer_id else {
                self.last_staged_pages.remove(&pane.id);
                continue;
            };
            let Some(buf) = self.engine.buffers().get(bid) else {
                self.last_staged_pages.remove(&pane.id);
                continue;
            };
            let view = pane.effective_view();
            let (vw, vh) = pane.last_viewport;
            let layout = compute_layout_with_metrics(
                buf,
                &view,
                pane.anchor,
                pane.just_jumped,
                vw,
                vh,
                metrics,
            );
            let bucket = quantize_zoom_bucket(layout.scale, self.engine.scale_factor());
            let epoch = buf.reload_epoch.0;
            let (_, disp_sy) = effective_display_scroll(pane, &layout, vw, vh);
            let vis_top = layout.scroll_y.min(disp_sy) - 20.0;
            let vis_bot = layout.scroll_y.max(disp_sy) + vh + 20.0;
            let mut min_vis = u32::MAX;
            let mut max_vis = 0u32;
            for row in &layout.rows {
                if row.doc_y + row.height_px < vis_top || row.doc_y > vis_bot {
                    continue;
                }
                for p in &row.pages {
                    min_vis = min_vis.min(p.page_idx);
                    max_vis = max_vis.max(p.page_idx);
                }
            }
            if min_vis == u32::MAX {
                continue;
            }
            let sig = (buf.id, epoch, min_vis, max_vis, bucket);
            if skip_if_unchanged && self.last_staged_pages.get(&pane.id) == Some(&sig) {
                continue;
            }
            self.last_staged_pages.insert(pane.id, sig);
            for row in &layout.rows {
                if row.doc_y + row.height_px < vis_top || row.doc_y > vis_bot {
                    continue;
                }
                for p in &row.pages {
                    if let Some(tid) = self
                        .engine
                        .tiles()
                        .best_available_with_epoch_fallback_readonly(
                            buf.id, epoch, p.page_idx, bucket,
                        )
                        && !self.gpu_resident_tiles.contains(&tid)
                        && let Some(cached) = self.engine.tiles().get_readonly(&tid)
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
            sync.ops.extend(uploads.into_iter().map(GpuSyncOp::Upload));
        }
    }

    fn build_ui_theme(engine: &AppState) -> UiTheme {
        UiTheme {
            palette: engine.config().palette.clone(),
            font_family: engine.config().raw.theme.font_family.clone(),
            sizes: engine.config().raw.theme.font_sizes.clone(),
            scale_factor: engine.scale_factor(),
        }
    }

    fn refresh_cached_themes(&mut self) {
        self.ui_theme_cached = Self::build_ui_theme(&self.engine);
        self.iced_theme_cached = build_iced_theme(&self.engine.config().palette);
        self.home_user_color_cached =
            Self::compute_home_username_color(&self.engine.config().palette, self.home_accent_slot);
    }

    fn ui_theme(&self) -> &UiTheme {
        &self.ui_theme_cached
    }

    fn content_bounds(&self) -> Rectangle {
        let ui = self.ui_theme();
        let hairline = ui.hairline();
        let show_header = !self.engine.zen_mode() && self.engine.config().raw.view.show_header;
        let show_status = !self.engine.zen_mode() && self.engine.config().raw.view.show_statusline;
        let top = if show_header { ui.header_height() } else { 0.0 };
        let bottom = if show_status {
            ui.statusline_height() + hairline
        } else {
            0.0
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
        let show_prog = !self.engine.zen_mode() && self.engine.config().raw.view.show_progress_bar;
        let strip_h = if show_prog {
            ui.progress_bar_height()
        } else {
            0.0
        };
        let h = (content.height - strip_h).max(1.0);
        let mut deferred = false;
        // Borrow first, act after: collecting `(id, is_library)` avoids cloning
        // the whole layout (incl. any library) on every sync.
        let pane_info: Vec<(PaneId, bool)> = self
            .engine
            .layout()
            .iter()
            .iter()
            .map(|p| (p.id, p.is_library()))
            .collect();
        let dual_ratio = match &self.engine.layout() {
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
                let (w1, w2) = Self::split_pane_widths(content.width, ratio);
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
        let SplitLayout::Dual { ratio, .. } = self.engine.layout() else {
            return SplitSlot::Primary;
        };
        let content = self.content_bounds();
        let (w1, _) = Self::split_pane_widths(content.width, *ratio);
        if self.cursor_pos.x <= content.x + w1 {
            SplitSlot::Primary
        } else {
            SplitSlot::Secondary
        }
    }

    fn slot_for_pane(&self, id: PaneId) -> Option<SplitSlot> {
        match &self.engine.layout() {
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
            let changed = self.engine.active_slot() != slot;
            self.engine.set_active_slot(slot);
            if let Some(bid) = self.engine.active_pane().buffer_id {
                self.engine.buffers_mut().touch_mru(bid);
            }
            if changed {
                self.engine.input_router_mut().resolver.clear();
                self.engine.after_pane_switch();
            }
        }
    }

    pub fn view(&self) -> Element<'_, Message> {
        let ui = self.ui_theme();
        let active_pane = self.engine.active_pane();
        let active_buf = active_pane
            .buffer_id
            .and_then(|bid| self.engine.buffers().get(bid));
        let show_header = !self.engine.zen_mode() && self.engine.config().raw.view.show_header;
        let show_status = !self.engine.zen_mode() && self.engine.config().raw.view.show_statusline;

        let mut base_col = column![].width(Length::Fill).height(Length::Fill);

        if show_header {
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
            base_col = base_col.push(header_bar(
                ui,
                title,
                chapter,
                self.window_size.width,
                Message::HeaderMenuToggle,
                Message::OpenTocPicker,
            ));
        }

        let viewport_area = self.view_split_area(ui);
        base_col = base_col.push(
            container(viewport_area)
                .width(Length::Fill)
                .height(Length::Fill)
                ._boxed(),
        );

        if show_status {
            let status_el = self.view_statusline(ui, active_pane, active_buf);
            base_col = base_col.push(status_el);
        }

        let mut layers: Vec<Element<'_, Message>> = vec![base_col._boxed()];

        // Tier 1: Passive `which-key` (never shown when modal picker is open).
        if self.engine.picker().is_none()
            && let Some((prefix, entries)) = self.engine.input_router().resolver.active_which_key()
        {
            layers.push(which_key_popup(ui, prefix, entries, self.window_size.width));
        }

        // Tier 2: Exclusive Modal Unified Picker.
        if let Some(picker) = &self.engine.picker() {
            layers.push(picker_modal(
                ui,
                picker,
                &self.engine.config().raw.keymap.picker,
                self.engine.config().raw.picker.max_width,
                self.window_size.width,
                self.engine.input_router().ime_preedit_active,
                Message::PickerQueryChanged,
                Message::PickerControl,
                Message::PickerBackdropDismiss,
                Message::PickerCardNoop,
                Message::PickerSelectRow,
                Message::PickerHoverRow,
            ));
        }

        // Tier 1: Top-Right Left-Strip Notifications.
        if !self.engine.toasts().items().is_empty() {
            layers.push(notification_stack(
                ui,
                self.engine.toasts().items(),
                Message::DismissToast,
            ));
        }

        stack(layers)
            .width(Length::Fill)
            .height(Length::Fill)
            ._boxed()
    }

    fn view_split_area(&self, ui: &UiTheme) -> Element<'_, Message> {
        match &self.engine.layout() {
            SplitLayout::Single(pane) => self.view_single_pane(ui, pane, true),
            SplitLayout::Dual {
                primary,
                secondary,
                ratio,
            } => {
                let p_active = self.engine.active_slot() == SplitSlot::Primary;
                let s_active = self.engine.active_slot() == SplitSlot::Secondary;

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
                ._boxed()
            }
        }
    }

    fn view_single_pane(&self, ui: &UiTheme, pane: &Pane, is_active: bool) -> Element<'_, Message> {
        let buf = pane
            .buffer_id
            .and_then(|bid| self.engine.buffers().get(bid));
        let (progress, chapter_ticks) = if let Some(buf) = buf {
            let total = buf.page_count().max(1) as f32;
            ((pane.active_page as f32 + 1.0) / total, buf.chapter_ticks())
        } else {
            (0.0, Vec::new())
        };

        let mut col = column![].width(Length::Fill).height(Length::Fill);
        let show_prog = !self.engine.zen_mode() && self.engine.config().raw.view.show_progress_bar;
        if show_prog {
            // Progress bars take dedicated layout height and stay locally active on every buffer pane.
            col = col.push(pane_top_progress_strip(
                ui,
                buf.is_some(),
                progress,
                &chapter_ticks,
            ));
        }

        let view = pane.effective_view();
        let metrics = self.engine.layout_metrics();
        let doc_layout: Option<Arc<ComputedLayout>> = match (&pane.content, buf) {
            (PaneContent::Document(_), Some(buf)) => Some(compute_layout_with_metrics(
                buf,
                &view,
                pane.anchor,
                pane.just_jumped,
                pane.last_viewport.0,
                pane.last_viewport.1,
                metrics,
            )),
            _ => None,
        };

        let mut pane_layers: Vec<Element<'_, Message>> =
            match (&pane.content, buf, doc_layout.as_deref()) {
                (PaneContent::Document(_), Some(buf), Some(layout)) => {
                    let canvas = self.view_document_shader(ui, pane, buf, layout, is_active);
                    let mut v = vec![canvas];
                    if is_active
                        && self.engine.mode() == InputMode::LinkHints
                        && let Some(hints) = &self.engine.link_hints()
                        && hints.pane_id == pane.id
                    {
                        v.extend(self.view_link_hint_badges(ui, pane, layout, hints));
                    }
                    if is_active
                        && self.engine.mode() == InputMode::Magnify
                        && let Some(mag) = &self.engine.magnify()
                        && let Some(lens) = self.view_magnify_lens(ui, pane, buf, layout, mag)
                    {
                        v.push(lens);
                    }
                    v
                }
                (PaneContent::Library(lib), _, _) => vec![library_pane_view(
                    ui,
                    pane.id,
                    lib,
                    pane.last_viewport,
                    &self.engine.config().raw.calibre.format_priority,
                    &self.cover_handles,
                    Message::LibraryClickItem,
                    Message::LibraryFocusPane(pane.id),
                )],
                // While an async open is in flight for this pane,
                // show void instead of flashing the welcome screen.
                _ if self.engine.pane_has_pending_open(pane.id) => {
                    let void_col = to_iced(ui.palette.base00);
                    vec![
                        container(space::vertical().height(Length::Fill))
                            .width(Length::Fill)
                            .height(Length::Fill)
                            .style(move |_| container::Style {
                                background: Some(Background::Color(void_col)),
                                ..Default::default()
                            })
                            ._boxed(),
                    ]
                }
                _ => vec![self.view_home_screen(ui, pane.id)],
            };

        if is_active
            && let Some(f) = &self.engine.float()
            && f.pane_id == pane.id
        {
            let peek_page_aspect = match &f.payload {
                FloatPayload::PdfLinkPeek {
                    buffer_id,
                    target_page,
                    ..
                } => self.engine.buffers().get(*buffer_id).and_then(|tb| {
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
                } => self.engine.buffers().get(*buffer_id).and_then(|tb| {
                    let scale = if Some(tb.id) == buf.map(|b| b.id) {
                        doc_layout.as_ref().map(|l| l.scale).unwrap_or(1.0)
                    } else {
                        compute_layout_with_metrics(
                            tb,
                            &view,
                            pane.anchor,
                            pane.just_jumped,
                            pane.last_viewport.0,
                            pane.last_viewport.1,
                            metrics,
                        )
                        .scale
                    };
                    let bkt = quantize_zoom_bucket(scale, self.engine.scale_factor());
                    self.find_best_tile_readonly(tb.id, tb.reload_epoch.0, *target_page, bkt)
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
                Message::SettingsAction,
                Message::DictEntryClick,
            ));
        }

        if pane_layers.len() == 1 {
            col = col.push(pane_layers.pop().expect("len is 1"));
        } else {
            col = col.push(
                stack(pane_layers)
                    .width(Length::Fill)
                    .height(Length::Fill)
                    ._boxed(),
            );
        }

        col._boxed()
    }

    fn compute_home_username_color(p: &leaf_core::config::ThemePalette, slot: usize) -> RgbColor {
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
        pool[slot % pool.len()]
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
        let user_col = to_iced(self.home_user_color_cached);

        let greeting_sz = (ui.sizes.picker_prompt * 1.55).round();
        let hint_sz = ui.sizes.statusline;

        // Config-driven greeting: [welcome] message/show_username.
        let welcome_cfg = &self.engine.config().raw.welcome;
        let mut greeting = row![].align_y(Vertical::Center);
        if !welcome_cfg.message.trim().is_empty() {
            greeting = greeting.push(
                text(format!("{}, ", welcome_cfg.message.trim()))
                    .font(font)
                    .size(greeting_sz)
                    .color(fg)
                    .wrapping(text::Wrapping::None),
            );
        }
        if welcome_cfg.show_username {
            greeting = greeting.push(
                text(self.username.clone())
                    .font(font_bold)
                    .size(greeting_sz)
                    .color(user_col)
                    .wrapping(text::Wrapping::None),
            );
        }
        if welcome_cfg.message.trim().is_empty() && !welcome_cfg.show_username {
            greeting = greeting.push(
                text("welcome")
                    .font(font)
                    .size(greeting_sz)
                    .color(fg)
                    .wrapping(text::Wrapping::None),
            );
        }

        let rule_w = (greeting_sz * 10.5).round().max(220.0);
        let rule = container(crate::widgets::hairline_h(rule_col, ui.hairline()))
            .width(Length::Fixed(rule_w));

        let hint_row = |key: &str, desc: &str| -> Element<'a, Message> {
            row![
                container(
                    text(key.to_owned())
                        .font(font_bold)
                        .size(hint_sz)
                        .color(key_col)
                        .wrapping(text::Wrapping::None)
                )
                .width(Length::Fixed((ui.char_advance(hint_sz) * 9.0).ceil())),
                text(desc.to_owned())
                    .font(font)
                    .size(hint_sz)
                    .color(muted)
                    .wrapping(text::Wrapping::None),
            ]
            .spacing(8.0)
            .align_y(Vertical::Center)
            ._boxed()
        };

        // Shortcut rows come from the effective welcome keymap: each
        // configured token resolves to its binding label, unbound
        // tokens (removed in user config) are skipped.
        let mut hints_col = column![].spacing(6.0);
        for token in &welcome_cfg.shortcuts {
            if let Some(label) = self.engine.welcome_shortcut_label(token) {
                hints_col = hints_col.push(hint_row(token, &label));
            }
        }
        let hints = hints_col;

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
            ._boxed()
    }

    fn view_link_hint_badges<'a>(
        &self,
        ui: &UiTheme,
        pane: &Pane,
        layout: &ComputedLayout,
        hints: &leaf_core::keymap::LinkHintState,
    ) -> Vec<Element<'a, Message>> {
        let (vw, vh) = pane.last_viewport;
        let (disp_sx, disp_sy) = effective_display_scroll(pane, layout, vw, vh);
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
                    ._boxed(),
            );
        }
        layers
    }

    fn view_document_shader(
        &self,
        ui: &UiTheme,
        pane: &Pane,
        buf: &Buffer,
        layout: &ComputedLayout,
        is_focused: bool,
    ) -> Element<'_, Message> {
        let view = pane.effective_view();
        let (vw, vh) = pane.last_viewport;
        let (disp_sx, disp_sy) = effective_display_scroll(pane, layout, vw, vh);

        let bucket = quantize_zoom_bucket(layout.scale, self.engine.scale_factor());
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
                let tile_id = self.find_best_tile_readonly(buf.id, epoch, p.page_idx, bucket);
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
                    && let Some((hl_pid, hl_link)) = &self.engine.hovered_link()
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
                    && self.engine.mode() == InputMode::LinkHints
                    && let Some(hints) = &self.engine.link_hints()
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
                for r in self.engine.selection_line_rects(&buf.page_key(p.page_idx)) {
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

                // Visual-mode selection + caret overlays.
                {
                    let (vis_rects, vis_caret) = self.engine.visual_page_rects(buf.id, p.page_idx);
                    for r in vis_rects {
                        overlay_rects.push(DrawSolidRect {
                            rect: Rectangle {
                                x: page_x + r[0] * p.width_px,
                                y: page_y + r[1] * p.height_px,
                                width: (r[2] - r[0]) * p.width_px,
                                height: (r[3] - r[1]) * p.height_px,
                            },
                            color: [sel_rgb.r, sel_rgb.g, sel_rgb.b, 0.32],
                            border_color: None,
                        });
                    }
                    if let Some(r) = vis_caret {
                        overlay_rects.push(DrawSolidRect {
                            rect: Rectangle {
                                x: page_x + r[0] * p.width_px,
                                y: page_y + r[1] * p.height_px,
                                width: (r[2] - r[0]) * p.width_px,
                                height: (r[3] - r[1]) * p.height_px,
                            },
                            color: [sel_rgb.r, sel_rgb.g, sel_rgb.b, 0.0],
                            border_color: Some([sel_rgb.r, sel_rgb.g, sel_rgb.b, 0.95]),
                        });
                    }
                }

                // Dictionary match underline (`2px` base0D).
                for r in self
                    .engine
                    .dict_underline_rects_for_page(pane.id, p.page_idx)
                {
                    let ul_h = 2.0_f32;
                    overlay_rects.push(DrawSolidRect {
                        rect: Rectangle {
                            x: page_x + r[0] * p.width_px,
                            y: (page_y + r[3] * p.height_px - ul_h).max(page_y),
                            width: ((r[2] - r[0]) * p.width_px).max(2.0),
                            height: ul_h,
                        },
                        color: [sel_rgb.r, sel_rgb.g, sel_rgb.b, 0.95],
                        border_color: None,
                    });
                }

                // Post-shader search hit overlays (`base0A` active / `base0D` passive).
                if show_search_for_pane && !self.engine.search().hits.is_empty() {
                    let start = self
                        .engine
                        .search()
                        .hits
                        .partition_point(|h| h.page_idx < p.page_idx);
                    for hit in &self.engine.search().hits[start..] {
                        if hit.page_idx != p.page_idx {
                            break;
                        }
                        let is_active_hit = self.engine.search().active_hit == Some(hit.hit_idx);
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
        let is_region_select = is_focused && self.engine.mode() == InputMode::RegionSelect;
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
            if let Some(reg) = &self.engine.region_select_state()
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
                .hovered_link()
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
            sepia_paper: ui.palette.sepia_paper,
            sepia_ink: ui.palette.sepia_ink,
            wheel_scroll_px: self.engine.config().raw.view.wheel_scroll_px,
            wheel_zoom_step: self.engine.config().raw.view.wheel_zoom_step,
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
            ._boxed()
    }

    fn view_magnify_lens(
        &self,
        ui: &UiTheme,
        pane: &Pane,
        buf: &Buffer,
        layout: &ComputedLayout,
        mag: &leaf_core::pane::MagnifyState,
    ) -> Option<Element<'_, Message>> {
        let view = pane.effective_view();
        let (vw, vh) = pane.last_viewport;
        // Source anchor is the lens box's *clamped* centre, not the raw
        // reticle position: at pane edges the box is displaced inward, and
        let (disp_sx, disp_sy) = effective_display_scroll(pane, layout, vw, vh);
        let [lx, ly, lw, lh] = mag.lens_rect_in_pane(vw, vh);
        let (cx, cy) = (lx + lw * 0.5, ly + lh * 0.5);
        let target_page = layout.rows.iter().flat_map(|r| r.pages.iter()).find(|p| {
            let px = p.doc_x - disp_sx;
            let py = p.doc_y - disp_sy;
            cx >= px && cx <= px + p.width_px && cy >= py && cy <= py + p.height_px
        })?;

        let px = target_page.doc_x - disp_sx;
        let py = target_page.doc_y - disp_sy;
        let nx = ((cx - px) / target_page.width_px.max(1.0)).clamp(0.0, 1.0);
        let ny = ((cy - py) / target_page.height_px.max(1.0)).clamp(0.0, 1.0);

        let zoomed_w = target_page.width_px * mag.zoom_factor;
        let zoomed_h = target_page.height_px * mag.zoom_factor;
        let draw_x = lw * 0.5 - nx * zoomed_w;
        let draw_y = lh * 0.5 - ny * zoomed_h;

        let mag_bucket =
            quantize_zoom_bucket(layout.scale * mag.zoom_factor, self.engine.scale_factor());
        let tile_id = self.find_best_tile_readonly(
            buf.id,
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
            sepia_paper: ui.palette.sepia_paper,
            sepia_ink: ui.palette.sepia_ink,
            wheel_scroll_px: self.engine.config().raw.view.wheel_scroll_px,
            wheel_zoom_step: self.engine.config().raw.view.wheel_zoom_step,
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
                ._boxed(),
        )
    }

    fn find_best_tile_readonly(
        &self,
        buffer_id: leaf_core::buffer::BufferId,
        reload_epoch: u64,
        page_idx: u32,
        target_bucket: u16,
    ) -> Option<TileId> {
        self.engine
            .tiles()
            .best_available_with_epoch_fallback_readonly(
                buffer_id,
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
        let pending = self.engine.input_router().resolver.pending_display();

        if let Some(buf) = buf {
            let (vw, vh) = pane.last_viewport;
            let layout = compute_layout_with_metrics(
                buf,
                &view,
                pane.anchor,
                pane.just_jumped,
                vw,
                vh,
                self.engine.layout_metrics(),
            );
            let active_row_opt = layout
                .rows
                .iter()
                .find(|r| r.pages.iter().any(|p| p.page_idx == pane.active_page))
                .or_else(|| layout.rows.get(layout.active_row));
            let physical_page_label = if let Some(row) = active_row_opt {
                let first = row
                    .pages
                    .iter()
                    .map(|p| p.page_idx + 1)
                    .min()
                    .unwrap_or(pane.active_page + 1);
                let last = row
                    .pages
                    .iter()
                    .map(|p| p.page_idx + 1)
                    .max()
                    .unwrap_or(first);
                if first == last {
                    format!("{first}/{}", buf.page_count())
                } else {
                    format!("{first}-{last}/{}", buf.page_count())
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
                .hovered_link()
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
                .selection()
                .as_ref()
                .is_some_and(|s| Some(s.version.buffer_id) == pane.buffer_id);

            let eta_label = if self.engine.config().raw.analytics.enabled
                && self.engine.config().raw.analytics.statusline_eta
                && !self.engine.config().is_analytics_ignored(&buf.path)
            {
                self.engine
                    .analytics()
                    .statusline_eta(buf, pane.active_page)
            } else {
                None
            };

            let data = StatuslineData {
                mode_label: self.engine.status_mode_label(),
                search_counter: self.engine.search().status_badge(),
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
            statusline(
                ui,
                &data,
                self.window_size.width,
                Message::StatuslineModeClick,
                Message::StatuslineZoomClick,
            )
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
            statusline(
                ui,
                &data,
                self.window_size.width,
                Message::StatuslineModeClick,
                Message::StatuslineZoomClick,
            )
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
            statusline(
                ui,
                &data,
                self.window_size.width,
                Message::StatuslineModeClick,
                Message::StatuslineZoomClick,
            )
        }
    }
}

fn effective_display_scroll(
    pane: &Pane,
    layout: &leaf_core::pane::ComputedLayout,
    vw: f32,
    vh: f32,
) -> (f32, f32) {
    leaf_core::pane::effective_display_scroll(pane, layout, vw, vh)
}

struct SharedTimerEntry {
    deadline: Instant,
    seq: u64,
    tx: futures::channel::oneshot::Sender<()>,
}

impl PartialEq for SharedTimerEntry {
    fn eq(&self, other: &Self) -> bool {
        self.deadline == other.deadline && self.seq == other.seq
    }
}

impl Eq for SharedTimerEntry {}

impl PartialOrd for SharedTimerEntry {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for SharedTimerEntry {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.deadline
            .cmp(&other.deadline)
            .then_with(|| self.seq.cmp(&other.seq))
    }
}

struct SharedTimerState {
    heap: Mutex<BinaryHeap<Reverse<SharedTimerEntry>>>,
    cvar: Condvar,
    next_seq: AtomicU64,
}

fn shared_timer_state() -> &'static Arc<SharedTimerState> {
    static SCHED: OnceLock<Arc<SharedTimerState>> = OnceLock::new();
    SCHED.get_or_init(|| {
        let state = Arc::new(SharedTimerState {
            heap: Mutex::new(BinaryHeap::new()),
            cvar: Condvar::new(),
            next_seq: AtomicU64::new(0),
        });
        let worker_state = Arc::clone(&state);
        std::thread::Builder::new()
            .name("leaf-timer".to_owned())
            .spawn(move || {
                let mut guard = worker_state.heap.lock().expect("timer heap poisoned");
                loop {
                    let now = Instant::now();
                    while let Some(Reverse(top)) = guard.peek() {
                        if top.deadline <= now {
                            let Reverse(expired) = guard.pop().expect("peeked entry");
                            drop(guard);
                            let _ = expired.tx.send(());
                            guard = worker_state.heap.lock().expect("timer heap poisoned");
                        } else {
                            break;
                        }
                    }
                    let wait_for = guard
                        .peek()
                        .map(|Reverse(top)| top.deadline.saturating_duration_since(Instant::now()));
                    guard = match wait_for {
                        None => worker_state.cvar.wait(guard).expect("timer condvar wait"),
                        Some(d) => {
                            worker_state
                                .cvar
                                .wait_timeout(guard, d)
                                .expect("timer condvar wait")
                                .0
                        }
                    };
                }
            })
            .expect("failed to spawn leaf-timer thread (all async sleeps depend on it)");
        state
    })
}

async fn async_sleep(duration: Duration) {
    let (tx, rx) = futures::channel::oneshot::channel::<()>();
    let sched = shared_timer_state();
    let seq = sched.next_seq.fetch_add(1, Ordering::Relaxed);
    let entry = SharedTimerEntry {
        deadline: Instant::now() + duration,
        seq,
        tx,
    };
    {
        let mut guard = sched.heap.lock().expect("timer heap poisoned");
        guard.push(Reverse(entry));
        sched.cvar.notify_one();
    }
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
