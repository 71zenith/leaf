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
use iced::{Background, Element, Length, Point, Rectangle, Size, Subscription, Task};
use rustc_hash::FxHashSet;

use leaf_core::buffer::{Buffer, BufferId};
#[cfg(feature = "qa-harness")]
use leaf_core::command::CommandInvocation;
use leaf_core::config::{Config, RgbColor, XdgDirs};
use leaf_core::float::{FloatPayload, FloatTier};
use leaf_core::pane::{
    ComputedLayout, Pane, PaneContent, PaneId, ScrollMode, SplitLayout, SplitSlot, SpreadMode,
    compute_layout_with_metrics, quantize_zoom_bucket,
};
use leaf_core::render::{TileId, WorkerEvent};
use leaf_core::{AppState, EngineEffect, InputMode, NotifySeverity, expand_tilde};

use crate::theme::{UiTheme, build_iced_theme, to_iced};
use crate::viewport::{
    GpuSyncOp, GpuSyncQueue, PendingTextureUpload, SharedGpuSync, ViewportInteraction,
};
use crate::widgets::float::floating_surface_card;
use crate::widgets::header::{header_bar, pane_top_progress_strip};
use crate::widgets::library::library_pane_view;
use crate::widgets::notify::notification_stack;
use crate::widgets::picker::{PICKER_INPUT_ID, PickerControlKey, picker_modal};
use crate::widgets::statusline::{StatuslineData, statusline};
use crate::widgets::which_key::which_key_popup;

use self::timers::{async_sleep, install_signal_watcher, spawn_toast_timer};
use self::welcome::{random_accent_slot, resolve_username};

mod document_view;
mod keyboard;
mod staging;
mod theme_build;
mod timers;
mod welcome;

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

    fn split_pane_widths(avail_w: f32, ratio: f32) -> (f32, f32) {
        let clamped_ratio = ratio.clamp(0.15, 0.85);
        let w1 = (avail_w.max(2.0) * clamped_ratio).round().max(1.0);
        let w2 = (avail_w.max(2.0) - w1).max(1.0);
        (w1, w2)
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
