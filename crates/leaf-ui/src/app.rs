use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::channel::mpsc::{Receiver, channel};
use iced::advanced::Widget as _;
use iced::keyboard::Modifiers;
use iced::widget::{column, container, image as iced_image, operation, row, space, stack};
use iced::window;
use iced::{Element, Length, Point, Rectangle, Size, Subscription, Task};
use rustc_hash::FxHashSet;

use leaf_core::buffer::{BufferId, ReloadEpoch};
#[cfg(feature = "qa-harness")]
use leaf_core::command::CommandInvocation;
use leaf_core::config::{Config, RgbColor, XdgDirs};
use leaf_core::float::{FloatPayload, FloatTier};
use leaf_core::pane::{
    ComputedLayout, Pane, PaneContent, PaneId, ScrollMode, SplitLayout, SplitSlot,
    compute_layout_with_metrics, quantize_zoom_bucket,
};
use leaf_core::render::{TileId, WorkerEvent};
use leaf_core::{AppState, EngineEffect, InputMode, NotifySeverity};

use crate::theme::{UiTheme, build_iced_theme, load_custom_font_bytes, to_iced_color};
use crate::viewport::{
    GpuSyncOp, GpuSyncQueue, PendingTextureUpload, SharedGpuSync, ViewportInteraction,
};
use crate::widgets::float::floating_surface_card;
use crate::widgets::header::{header_bar, pane_top_progress_strip};
use crate::widgets::library::library_pane_view;
use crate::widgets::notify::notification_stack;
use crate::widgets::picker::{PickerControlKey, picker_input_id, picker_modal};
use crate::widgets::solid_fill;
use crate::widgets::which_key::which_key_popup;

use self::timers::{delayed_task, install_signal_watcher, spawn_toast_timer};
use self::welcome::{home_username_color, random_accent_slot, resolve_username};

mod document_view;
mod keyboard;
mod staging;
mod statusline;
mod theme_build;
mod timers;
mod welcome;

#[derive(Clone)]
struct WorkerStreamHandle {
    id: u64,
    receiver: Arc<Mutex<Option<Receiver<WorkerEvent>>>>,
}

impl Hash for WorkerStreamHandle {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.id.hash(state);
    }
}

#[derive(Debug, Clone)]
pub enum Message {
    Worker(WorkerEvent),
    Event(iced::Event, iced::event::Status),
    WindowOpened(Option<window::Id>),
    Viewport(ViewportInteraction),
    OpenDialogResult(Option<PathBuf>),
    ResizeSettleTimer(u64),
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
    DiscordDebounceTimer(u64),
    SearchDebounceTimer(u64),
    DismissToast(u64),
    FloatMouseEnter,
    FloatMouseExit,
    FloatPromoteFocus,
    PickerQueryChanged(String),
    PickerControl(PickerControlKey),
    PickerSelectRow(usize),
    PickerBackdropDismiss,
    Noop,
    LibraryFocusPane(PaneId),
    LibraryClickItem(PaneId, String),
    #[cfg(feature = "qa-harness")]
    TakeScreenshot(PathBuf),
    #[cfg(feature = "qa-harness")]
    ScreenshotCaptured(PathBuf, window::Screenshot),
    #[cfg(feature = "qa-harness")]
    QaBootSegment(String),
}

pub struct LeafApp {
    engine: AppState,
    gpu_sync: SharedGpuSync,
    gpu_resident_tiles: FxHashSet<TileId>,
    last_staged_pages: HashMap<PaneId, (BufferId, ReloadEpoch, u32, u32, u16)>,
    cover_handles: HashMap<String, iced_image::Handle>,
    last_library_click: Option<(Instant, PaneId, String)>,
    worker_rx_handle: WorkerStreamHandle,
    modifiers: Modifiers,
    window_id: Option<window::Id>,
    window_size: Size,
    cursor_pos: Point,
    username: String,
    home_accent_slot: usize,
    ui_theme: UiTheme,
    iced_theme: iced::Theme,
    home_user_color: RgbColor,
    resize_seq: u64,
    last_anim_instant: Option<Instant>,
    wheel_accum: f32,
}

impl LeafApp {
    fn open_initial_path(engine: &mut AppState, path: &Path, slot: SplitSlot) {
        let is_epub = leaf_core::buffer::DocFormat::detect(path).ok()
            == Some(leaf_core::buffer::DocFormat::Epub);
        let result = if is_epub {
            engine.open_path_on_worker_in_slot(path, slot).map(|_| ())
        } else {
            engine.open_path_in_slot(path, slot).map(|_| ())
        };
        if let Err(err) = result {
            let label = match slot {
                SplitSlot::Primary => "failed to open initial file",
                SplitSlot::Secondary => "failed to open second file",
            };
            tracing::error!(path = %path.display(), %err, "{label}");
            engine.push_toast(NotifySeverity::Error, "Open failed", err.to_string());
        }
    }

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
            Self::open_initial_path(&mut engine, first, SplitSlot::Primary);
        }
        if let Some(second) = initial_files.get(1) {
            engine.split_active();
            Self::open_initial_path(&mut engine, second, SplitSlot::Secondary);
            engine.set_active_slot(SplitSlot::Primary);
        }

        let mut boot_tasks = Vec::new();

        let mut boot_effects = Vec::new();
        Self::run_qa_boot_harness(&mut engine, &mut boot_tasks, &mut boot_effects);

        if engine.picker().is_some() {
            boot_tasks.push(operation::focus(picker_input_id(
                engine.picker().map_or(0, |p| p.query_generation),
            )));
        }

        let win_w = engine.config().raw.window.width;
        let win_h = engine.config().raw.window.height;
        let home_accent_slot = random_accent_slot();
        let ui_theme = Self::build_ui_theme(&engine);
        let iced_theme = build_iced_theme(&engine.config().palette);
        let home_user_color = home_username_color(&engine.config().palette, home_accent_slot);

        let mut app = Self {
            engine,
            gpu_sync,
            gpu_resident_tiles: FxHashSet::default(),
            last_staged_pages: HashMap::new(),
            cover_handles: HashMap::new(),
            last_library_click: None,
            worker_rx_handle: WorkerStreamHandle {
                id: 1,
                receiver: Arc::new(Mutex::new(Some(rx))),
            },
            modifiers: Modifiers::empty(),
            window_id: None,
            window_size: Size::new(win_w, win_h),
            cursor_pos: Point::ORIGIN,
            username: resolve_username(),
            home_accent_slot,
            ui_theme,
            iced_theme,
            home_user_color,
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
    fn apply_qa_segment(
        engine: &mut leaf_core::AppState,
        raw_cmd: &str,
    ) -> Vec<leaf_core::EngineEffect> {
        let mut effects = Vec::new();
        if let Some(q) = raw_cmd.strip_prefix("picker.query ") {
            engine.update_picker_query_programmatic(q.to_owned());
        } else if let Some(q) = raw_cmd.strip_prefix("search ") {
            engine.start_search(q.to_owned());
        } else if let Some(keys) = raw_cmd.strip_prefix("visual.keys ") {
            for tok in keys.split_whitespace() {
                engine.on_visual_key(tok, &mut effects);
            }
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
                    effects.extend(engine.process_commands());
                }
            }
        }
        effects
    }

    #[cfg(feature = "qa-harness")]
    fn run_qa_boot_harness(
        engine: &mut leaf_core::AppState,
        boot_tasks: &mut Vec<Task<Message>>,
        boot_effects: &mut Vec<leaf_core::EngineEffect>,
    ) {
        if let Ok(cmds_str) = std::env::var("LEAF_BOOT_COMMANDS") {
            // Segments are spaced 1.5s apart: file.open is async (EPUB
            // snapshot/layout runs on the worker pool), so commands
            // issued in the same instant would run against the welcome
            // pane and silently no-op.
            for (idx, raw_cmd) in cmds_str
                .split(';')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .enumerate()
            {
                if idx == 0 {
                    boot_effects.extend(Self::apply_qa_segment(engine, raw_cmd));
                } else {
                    boot_tasks.push(delayed_task(
                        Duration::from_millis((idx as u64) * 1500),
                        raw_cmd.to_owned(),
                        Message::QaBootSegment,
                    ));
                }
            }
        }

        if let Ok(spec) = std::env::var("LEAF_SCREENSHOT_AFTER_MS")
            && let Some((ms_str, out_path)) = spec.split_once(':')
            && let Ok(ms) = ms_str.parse::<u64>()
        {
            let path = PathBuf::from(out_path);
            boot_tasks.push(delayed_task(
                Duration::from_millis(ms),
                path,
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
        if let Some(buffer_id) = pane.buffer_id
            && let Some(buf) = self.engine.buffers().get(buffer_id)
        {
            return format!("{} — leaf", buf.title);
        }
        "leaf".to_owned()
    }

    pub fn theme(&self) -> iced::Theme {
        self.iced_theme.clone()
    }

    pub fn subscription(&self) -> Subscription<Message> {
        let worker_sub = Subscription::run_with(self.worker_rx_handle.clone(), |handle| {
            let rx = handle
                .receiver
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
                        .is_some_and(|b| b.reload_epoch == tile_id.reload_epoch);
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
                        let effects = self
                            .engine
                            .on_pane_pointer_moved_with_mods(pane_id, pos, mods);
                        let mut task = self.apply_effects(effects);
                        // Dragging near the pane edge: start the
                        // auto-scroll ticker (it self-sustains while
                        // the pointer stays in the edge zone).
                        if self.engine.selection_edge_dir(pane_id).is_some()
                            || self.engine.visual_edge_dir(pane_id).is_some()
                        {
                            let edge_ms = self.engine.config().raw.view.edge_scroll_ms;
                            task = Task::batch([
                                task,
                                delayed_task(
                                    Duration::from_millis(edge_ms),
                                    pane_id,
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
                        let effects = self.engine.on_pane_right_click(pane_id, pos);
                        return self.apply_effects(effects);
                    }
                    ViewportInteraction::MiddleClick { pane_id, pos } => {
                        if self.engine.picker().is_some() {
                            return Task::none();
                        }
                        let effects = self.engine.on_pane_middle_click(pane_id, pos);
                        return self.apply_effects(effects);
                    }
                    ViewportInteraction::PointerDown { pane_id, pos } => {
                        if self.engine.picker().is_some() {
                            return Task::none();
                        }
                        self.engine.analytics_on_input();
                        let effects = self.engine.on_pane_pointer_down(pane_id, pos);
                        return self.apply_effects(effects);
                    }
                    ViewportInteraction::PointerUp { pane_id, pos } => {
                        if self.engine.picker().is_some() {
                            return Task::none();
                        }
                        let effects = self.engine.on_pane_pointer_up(pane_id, pos);
                        return self.apply_effects(effects);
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
                            let effects = self.engine.drain_pending_effects();
                            return self.apply_effects(effects);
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
                        .open_path_on_worker_in_slot(&p, self.engine.active_slot())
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
            Message::ResizeSettleTimer(seq) => {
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
                    delayed_task(
                        Duration::from_millis(
                            self.engine.config().raw.general.which_key_hide_delay_ms,
                        ),
                        seq,
                        Message::WhichKeyHideTimer,
                    )
                } else {
                    Task::none()
                }
            }
            Message::HeaderMenuToggle => self.dispatch_command("view.settings_menu"),
            Message::SettingsAction(action) => self.handle_settings_action(action),
            Message::DictEntryClick(idx) => {
                self.engine.activate_dict_entry(idx);
                Task::none()
            }
            Message::PickerHoverRow(idx) => {
                // Hover drives the same path as keyboard (live preview).
                self.move_picker_selection_to(idx);
                Task::none()
            }
            Message::OpenTocPicker => self.dispatch_command("picker.toc"),
            Message::StatuslineModeClick => self.dispatch_command("picker.commands"),
            Message::StatuslineZoomClick => self.handle_settings_action("zoom_cycle"),
            Message::SelectionEdgeTick(pane_id) => {
                let stepped = self.engine.selection_edge_step(pane_id)
                    || self.engine.visual_edge_step(pane_id);
                let drain = self.apply_effects(Vec::new());
                if stepped {
                    let edge_ms = self.engine.config().raw.view.edge_scroll_ms;
                    Task::batch([
                        drain,
                        delayed_task(
                            Duration::from_millis(edge_ms),
                            pane_id,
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
            Message::DiscordDebounceTimer(seq) => {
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
                let effects = self.engine.drain_pending_effects();
                self.apply_effects(effects)
            }
            Message::PickerControl(ctrl) => self.handle_picker_control(ctrl),
            Message::PickerSelectRow(idx) => {
                self.move_picker_selection_to(idx);
                let effects = self.engine.commit_picker(false);
                let mut task = self.apply_effects(effects);
                if self.engine.picker().is_some() {
                    task = Task::batch([task, operation::focus(self.current_picker_input_id())]);
                }
                task
            }
            Message::PickerBackdropDismiss => {
                self.engine.close_picker_and_restore();
                Task::none()
            }
            Message::Noop => Task::none(),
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
                    let (viewport_w, viewport_h) =
                        self.engine.layout().active_pane(slot).last_viewport;
                    if let Some(lib) = self.engine.layout_mut().active_pane_mut(slot).library_mut()
                    {
                        let _ = lib.select_by_key(&key, viewport_w, viewport_h);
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
            Message::QaBootSegment(segment) => {
                let effects = Self::apply_qa_segment(&mut self.engine, &segment);
                let mut task = self.apply_effects(effects);
                if self.engine.picker().is_some() {
                    task = Task::batch([task, operation::focus(self.current_picker_input_id())]);
                }
                task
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

    fn split_pane_widths(avail_w: f32, ratio: f32) -> (f32, f32) {
        let clamped_ratio = ratio.clamp(0.15, 0.85);
        let w1 = (avail_w.max(2.0) * clamped_ratio).round().max(1.0);
        let w2 = (avail_w.max(2.0) - w1).max(1.0);
        (w1, w2)
    }

    fn dispatch_command(&mut self, name: &str) -> Task<Message> {
        self.engine
            .enqueue_command(leaf_core::command::CommandInvocation::new(name));
        self.process_engine_commands()
    }

    fn process_engine_commands(&mut self) -> Task<Message> {
        let was_picker_open = self.engine.picker().is_some();
        let prev_font_path = self.engine.config().raw.theme.font_path.clone();
        let effects = self.engine.process_commands();
        self.refresh_themes();
        self.sync_pane_viewports();
        self.stage_missing_gpu_tiles();
        let mut task = self.apply_effects(effects);
        if self.engine.config().raw.theme.font_path != prev_font_path
            && let Some(bytes) = self
                .engine
                .config()
                .raw
                .theme
                .font_path
                .as_deref()
                .and_then(load_custom_font_bytes)
        {
            task = Task::batch([task, iced::font::load(bytes).map(Message::FontLoaded)]);
        }
        if !was_picker_open && self.engine.picker().is_some() {
            task = Task::batch([task, operation::focus(self.current_picker_input_id())]);
        }
        task
    }

    fn current_picker_input_id(&self) -> &'static str {
        picker_input_id(
            self.engine
                .picker()
                .map_or(0, |picker| picker.query_generation),
        )
    }

    fn apply_effects(&mut self, effects: Vec<EngineEffect>) -> Task<Message> {
        // Single delivery point: toasts queued by any direct engine
        // call since the last drain ride along here.
        let mut effects = effects;
        effects.extend(self.engine.drain_pending_effects());
        let mut tasks = Vec::new();
        for effect in effects {
            match effect {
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
                    tasks.push(iced::clipboard::write(text).map(|_| Message::Noop));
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
                            .map(|_| Message::Noop),
                    );
                }
                EngineEffect::StartHoverGraceTimer(seq) => {
                    tasks.push(self.spawn_hover_grace_timer(seq));
                }
                EngineEffect::ScheduleSearchDebounce { seq, delay_ms } => {
                    tasks.push(delayed_task(
                        Duration::from_millis(delay_ms),
                        seq,
                        Message::SearchDebounceTimer,
                    ));
                }
                EngineEffect::ScheduleDiscordDebounce { seq, delay_secs } => {
                    tasks.push(delayed_task(
                        Duration::from_secs(delay_secs),
                        seq,
                        Message::DiscordDebounceTimer,
                    ));
                }
            }
        }
        Task::batch(tasks)
    }

    fn header_visible(&self) -> bool {
        !self.engine.zen_mode() && self.engine.config().raw.view.show_header
    }

    fn statusline_visible(&self) -> bool {
        !self.engine.zen_mode() && self.engine.config().raw.view.show_statusline
    }

    fn progress_bar_visible(&self) -> bool {
        !self.engine.zen_mode() && self.engine.config().raw.view.show_progress_bar
    }

    fn content_bounds(&self) -> Rectangle {
        let ui = &self.ui_theme;
        let hairline = ui.hairline();
        let top = if self.header_visible() {
            ui.header_height()
        } else {
            0.0
        };
        let bottom = if self.statusline_visible() {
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
            if let Some(buffer_id) = self.engine.active_pane().buffer_id {
                self.engine.buffers_mut().touch_mru(buffer_id);
            }
            if changed {
                self.engine.input_router_mut().resolver.clear();
                self.engine.after_pane_switch();
            }
        }
    }

    pub fn view(&self) -> Element<'_, Message> {
        let ui = &self.ui_theme;
        let active_pane = self.engine.active_pane();
        let active_buf = active_pane
            .buffer_id
            .and_then(|buffer_id| self.engine.buffers().get(buffer_id));

        let mut base_col = column![].width(Length::Fill).height(Length::Fill);

        if self.header_visible() {
            let lib_sub = active_pane.library().and_then(|l| l.status_filter_badge());
            let (title, chapter) = if let Some(buf) = active_buf {
                (
                    Some(buf.title.as_str()),
                    buf.chapter_title(active_pane.active_page),
                )
            } else if active_pane.is_library() {
                (None, lib_sub.as_deref())
            } else {
                (None, None)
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

        if self.statusline_visible() {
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
                Message::Noop,
                Message::PickerSelectRow,
                Message::PickerHoverRow,
            ));
        }

        // Tier 1: Left-Strip Notifications ([general] toast_position).
        if !self.engine.toasts().items().is_empty() {
            layers.push(notification_stack(
                ui,
                self.engine.toasts().items(),
                self.engine.config().raw.general.toast_position,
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
            .and_then(|buffer_id| self.engine.buffers().get(buffer_id));
        let (progress, chapter_ticks) = if let Some(buf) = buf {
            let total = buf.page_count().max(1) as f32;
            ((pane.active_page as f32 + 1.0) / total, buf.chapter_ticks())
        } else {
            (0.0, Vec::new())
        };

        let mut col = column![].width(Length::Fill).height(Length::Fill);
        if self.progress_bar_visible() {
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
                    let mut layers = vec![canvas];
                    if is_active
                        && self.engine.mode() == InputMode::LinkHints
                        && let Some(hints) = &self.engine.link_hints()
                        && hints.pane_id == pane.id
                    {
                        layers.extend(self.view_link_hint_badges(ui, pane, layout, hints));
                    }
                    if is_active
                        && self.engine.mode() == InputMode::Magnify
                        && let Some(magnify) = &self.engine.magnify()
                        && let Some(lens) = self.view_magnify_lens(ui, pane, buf, layout, magnify)
                    {
                        layers.push(lens);
                    }
                    layers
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
                    let void_col = to_iced_color(ui.palette.base00);
                    vec![
                        container(space::vertical().height(Length::Fill))
                            .width(Length::Fill)
                            .height(Length::Fill)
                            .style(move |_| solid_fill(void_col))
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
                } => self
                    .engine
                    .buffers()
                    .get(*buffer_id)
                    .and_then(|target_buffer| {
                        target_buffer
                            .page_sizes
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
                } => self
                    .engine
                    .buffers()
                    .get(*buffer_id)
                    .and_then(|target_buffer| {
                        let scale = if Some(target_buffer.id) == buf.map(|b| b.id) {
                            doc_layout.as_ref().map(|l| l.scale).unwrap_or(1.0)
                        } else {
                            compute_layout_with_metrics(
                                target_buffer,
                                &view,
                                pane.anchor,
                                pane.just_jumped,
                                pane.last_viewport.0,
                                pane.last_viewport.1,
                                metrics,
                            )
                            .scale
                        };
                        let bucket = quantize_zoom_bucket(scale, self.engine.scale_factor());
                        self.engine
                            .tiles()
                            .best_available_with_epoch_fallback_cached(
                                target_buffer.id,
                                target_buffer.reload_epoch,
                                *target_page,
                                bucket,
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
                self.engine.config().raw.view.wheel_scroll_px,
                self.engine.config().raw.view.wheel_zoom_step,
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
}
