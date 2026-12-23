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
use iced::{Element, Length, Point, Size, Subscription, Task};

use leaf_core::command::CommandInvocation;
use leaf_core::config::{Config, RgbColor, XdgDirs};
use leaf_core::pane::{
    ComputedLayout, Pane, PaneContent, PaneId, SplitLayout, SplitSlot, compute_layout_with_metrics,
};
use leaf_core::render::WorkerEvent;
use leaf_core::{AppState, EngineEffect, InputMode, NotifySeverity};

use crate::theme::{UiTheme, build_iced_theme, load_custom_font_bytes, to_iced_color};
use crate::viewport::{
    GpuSyncOp, GpuSyncQueue, PendingTextureUpload, SharedGpuSync, ViewportInteraction,
};
use crate::widgets::float::floating_surface_card;
use crate::widgets::header::{header_bar, pane_top_progress_strip};
use crate::widgets::library::library_pane_view;
use crate::widgets::notify::notification_stack;
use crate::widgets::picker::{PICKER_INPUT_ID, picker_modal};
use crate::widgets::solid_fill;
use crate::widgets::which_key::which_key_popup;

use self::timers::{delayed_task, install_signal_watcher, spawn_toast_timer};
use self::welcome::{home_username_color, random_accent_slot, resolve_username};

mod document_view;
mod keyboard;
mod panes;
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimerKind {
    ResizeSettle,
    WhichKey,
    HoverGrace,
    DiscordDebounce,
    SearchDebounce,
}

#[derive(Debug, Clone)]
pub enum Message {
    Worker(WorkerEvent),
    Event(iced::Event, iced::event::Status),
    WindowOpened(Option<window::Id>),
    Viewport(ViewportInteraction),
    OpenDialogResult(Option<PathBuf>),
    Timer(TimerKind, u64),
    SmoothScrollFrame(Instant),
    FontLoaded(std::result::Result<(), iced::font::Error>),
    SelectionEdgeTick(leaf_core::pane::PaneId),
    HeaderMenuToggle,
    SettingsAction(&'static str),
    TtsBarClick(bool, f32),
    DictEntryClick(usize),
    PickerHoverRow(usize),
    OpenTocPicker,
    OpenPath(PathBuf),
    ProgressScrub(PaneId, f32),
    StatuslineModeClick,
    StatuslineZoomClick,
    StatuslineTtsClick,
    StatuslineSessionClick,
    DismissToast(u64),
    FloatMouseEnter,
    FloatMouseExit,
    FloatPromoteFocus,
    PickerEdit(leaf_core::picker::PickerEdit, Option<u32>),
    PickerIgnoreInput(String),
    PickerCommand(CommandInvocation),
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
    cover_handles: HashMap<String, iced_image::Handle>,
    /// Last keyboard-driven picker navigation; hover rows arriving
    /// shortly after are ignored so resting-mouse jitter cannot
    /// snap the selection back during C-n/C-p/arrow navigation.
    last_picker_key_nav: Option<Instant>,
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
    file_hovered: bool,
}

impl LeafApp {
    fn open_initial_path(engine: &mut AppState, path: &Path, slot: SplitSlot) {
        if let Err(err) = engine.open_path_in_slot_auto(path, slot) {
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
        cli: leaf_core::cli::CliArgs,
    ) -> (Self, Task<Message>) {
        let (tx, rx) = channel(leaf_core::config::constants::COMPLETION_CAPACITY);
        install_signal_watcher(tx.clone());
        let mut engine = AppState::new(xdg, config, tx);
        let config_source = if cli.no_config {
            leaf_core::ConfigSource::NoConfig
        } else if let Some(path) = cli.config_path {
            leaf_core::ConfigSource::File(path)
        } else {
            leaf_core::ConfigSource::Xdg
        };
        engine.set_config_source(config_source);
        let gpu_sync = Arc::new(Mutex::new(GpuSyncQueue::default()));

        if let Some(err) = config_error {
            engine.push_toast(NotifySeverity::Error, "Config error (using defaults)", err);
        }

        if let Some(first) = cli.files.first() {
            Self::open_initial_path(&mut engine, first, SplitSlot::Primary);
            if let Some(spec) = &cli.page {
                let primary_id = engine.layout().active_pane(SplitSlot::Primary).id;
                if engine.pane_has_pending_open(primary_id) {
                    engine.set_pending_page_spec(SplitSlot::Primary, spec.clone());
                } else if !engine.jump_to_page_spec(spec) {
                    engine.push_toast(
                        NotifySeverity::Warn,
                        "Page not found",
                        format!("Could not jump to '{spec}'"),
                    );
                }
            }
        }
        if let Some(second) = cli.files.get(1) {
            engine.split_active();
            Self::open_initial_path(&mut engine, second, SplitSlot::Secondary);
            engine.set_active_slot(SplitSlot::Primary);
        }
        for extra in cli.files.iter().skip(2) {
            if let Err(err) = engine.open_background_buffer(extra) {
                tracing::warn!(path = %extra.display(), %err, "failed to open extra CLI file");
            }
        }
        if cli.files.is_empty() && !cli.library {
            engine.restore_last_session();
        }
        if cli.library && cli.files.is_empty() {
            engine.open_library_in_active_pane();
        }
        if cli.zen {
            engine.set_zen_mode(true);
        }

        let mut boot_tasks = Vec::new();
        Self::run_qa_boot_harness(&mut engine, &mut boot_tasks);

        if engine.picker().is_some() {
            boot_tasks.push(operation::focus(PICKER_INPUT_ID));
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
            cover_handles: HashMap::new(),
            last_picker_key_nav: None,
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
            file_hovered: false,
        };
        // Flush boot-time queued effects (initial toasts) through the
        // single delivery point.
        let boot_flush = app.apply_effects();
        (app, Task::batch([Task::batch(boot_tasks), boot_flush]))
    }

    /// QA harness (feature `qa-harness`): LEAF_BOOT_COMMANDS /
    /// LEAF_SCREENSHOT_AFTER_MS env backdoors for screenshot-driven
    /// visual QA. Not compiled into normal builds.
    #[cfg(feature = "qa-harness")]
    fn apply_qa_segment(engine: &mut leaf_core::AppState, raw_cmd: &str) {
        if let Some(q) = raw_cmd.strip_prefix("picker.query ") {
            engine.update_picker_query(q.to_owned());
        } else if let Some(q) = raw_cmd.strip_prefix("search ") {
            engine.start_search(q.to_owned());
        } else if let Some(keys) = raw_cmd.strip_prefix("visual.keys ") {
            for tok in keys.split_whitespace() {
                engine.on_visual_key(tok);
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
                    engine.process_commands();
                }
            }
        }
    }

    #[cfg(feature = "qa-harness")]
    fn run_qa_boot_harness(engine: &mut leaf_core::AppState, boot_tasks: &mut Vec<Task<Message>>) {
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
                    Self::apply_qa_segment(engine, raw_cmd);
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
    ) {
    }

    pub fn title(&self) -> String {
        let pane = self.engine.active_pane();
        if pane.is_library() {
            return "Library — leaf".to_owned();
        }
        if let Some(buffer_id) = pane.buffer_id
            && let Some(buffer) = self.engine.buffers().get(buffer_id)
        {
            return format!("{} — leaf", buffer.title);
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

        let events_sub = iced::event::listen_with(|event, status, _id| {
            let handled = matches!(
                &event,
                iced::Event::InputMethod(_)
                    | iced::Event::Keyboard(_)
                    | iced::Event::Window(
                        window::Event::Opened { .. }
                            | window::Event::Resized(_)
                            | window::Event::Rescaled(_)
                            | window::Event::CloseRequested
                            | window::Event::Focused
                            | window::Event::Unfocused
                            | window::Event::FileHovered(_)
                            | window::Event::FilesHoveredLeft
                            | window::Event::FileDropped(_),
                    )
                    | iced::Event::Mouse(
                        iced::mouse::Event::CursorMoved { .. }
                            | iced::mouse::Event::CursorLeft
                            | iced::mouse::Event::ButtonReleased(iced::mouse::Button::Left)
                            | iced::mouse::Event::WheelScrolled { .. },
                    )
            );
            handled.then_some(Message::Event(event, status))
        });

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
                if let WorkerEvent::CoverReady {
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
                self.engine.handle_worker_event(ev);
                if opened_ok {
                    self.sync_pane_viewports();
                    self.engine.stage_visible_gpu_tiles(false);
                }
                self.cover_handles
                    .retain(|k, _| self.engine.cover_cache().contains(k));
                self.apply_effects()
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
                        if self.engine.picker().is_none() {
                            self.focus_pane_by_id(pid);
                        }
                    }
                    ViewportInteraction::PointerMoved { pane_id, pos } => {
                        let mods = (
                            self.modifiers.shift(),
                            self.modifiers.alt(),
                            self.modifiers.control(),
                        );
                        self.engine
                            .on_pane_pointer_moved_with_mods(pane_id, pos, mods);
                        return self.apply_effects();
                    }
                    ViewportInteraction::PointerLeft => {
                        return self.clear_hover_on_pointer_left();
                    }
                    ViewportInteraction::RightClick { pane_id, pos } => {
                        self.engine.on_pane_right_click(pane_id, pos);
                        return self.apply_effects();
                    }
                    ViewportInteraction::MiddleClick { pane_id, pos } => {
                        self.engine.on_pane_middle_click(pane_id, pos);
                        return self.apply_effects();
                    }
                    ViewportInteraction::PointerDown { pane_id, pos } => {
                        self.engine.analytics_on_input();
                        self.engine.on_pane_pointer_down(pane_id, pos);
                        return self.apply_effects();
                    }
                    ViewportInteraction::PointerUp { pane_id, pos } => {
                        let mods = (
                            self.modifiers.shift(),
                            self.modifiers.alt(),
                            self.modifiers.control(),
                        );
                        self.engine.on_pane_pointer_up_with_mods(pane_id, pos, mods);
                        return self.apply_effects();
                    }
                    ViewportInteraction::WheelScroll { pane_id, dx, dy } => {
                        self.engine.handle_wheel_scroll(pane_id, dx, dy);
                        return self.apply_effects();
                    }
                    ViewportInteraction::WheelZoom {
                        pane_id,
                        factor,
                        cursor_pane_pos,
                    } => {
                        self.engine
                            .handle_wheel_zoom(pane_id, factor, cursor_pane_pos);
                        return self.apply_effects();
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
                            self.engine.stage_visible_gpu_tiles(false);
                            return self.apply_effects();
                        }
                        Ok(None) => {}
                        Err(err) => {
                            self.engine.push_toast(
                                NotifySeverity::Error,
                                "Open failed",
                                err.to_string(),
                            );
                            return self.apply_effects();
                        }
                    }
                }
                Task::none()
            }
            Message::Timer(kind, seq) => match kind {
                TimerKind::ResizeSettle => {
                    if seq == self.resize_seq {
                        self.engine.schedule_all_pane_renders();
                    }
                    Task::none()
                }
                TimerKind::WhichKey => {
                    let _ = self.engine.on_which_key_timer(seq);
                    Task::none()
                }
                TimerKind::HoverGrace => {
                    self.engine.on_hover_grace_timer(seq);
                    Task::none()
                }
                TimerKind::DiscordDebounce => {
                    self.engine.on_discord_debounce_timer(seq);
                    Task::none()
                }
                TimerKind::SearchDebounce => {
                    self.engine.on_search_debounce_timer(seq);
                    Task::none()
                }
            },
            Message::SmoothScrollFrame(now) => {
                let dt = self
                    .last_anim_instant
                    .map(|prev| now.saturating_duration_since(prev).as_secs_f32())
                    .unwrap_or(1.0 / 60.0);
                let still = self.engine.step_smooth_scroll(dt);
                self.last_anim_instant = if still { Some(now) } else { None };
                self.engine.stage_visible_gpu_tiles(true);
                self.apply_effects()
            }
            Message::FontLoaded(_) => Task::none(),
            Message::HeaderMenuToggle => self.dispatch_command("view.settings_menu"),
            Message::SettingsAction(action) => {
                self.engine.handle_settings_action(action);
                self.finish_engine_step(self.engine.config().raw.theme.font_path.clone())
            }
            Message::DictEntryClick(idx) => {
                self.engine.activate_dict_entry(idx);
                Task::none()
            }
            Message::TtsBarClick(is_speed, val) => {
                if is_speed {
                    self.engine.tts_set_speed(val);
                } else {
                    self.engine.tts_set_volume(val);
                }
                self.apply_effects()
            }
            Message::PickerHoverRow(idx) => {
                // Hover drives the same path as keyboard (live preview).
                self.move_picker_selection_to(idx, true);
                self.engine.stage_visible_gpu_tiles(false);
                self.apply_effects()
            }
            Message::OpenTocPicker => self.dispatch_command("picker.toc"),
            Message::OpenPath(path) => {
                let slot = self.engine.active_slot();
                if let Err(err) = self.engine.open_path_in_slot_auto(&path, slot) {
                    self.engine
                        .push_toast(NotifySeverity::Error, "Open failed", err.to_string());
                }
                self.sync_pane_viewports();
                self.apply_effects()
            }
            Message::ProgressScrub(pane_id, frac) => {
                let slot = match self.engine.layout() {
                    SplitLayout::Single(p) if p.id == pane_id => Some(SplitSlot::Primary),
                    SplitLayout::Dual { primary, .. } if primary.id == pane_id => {
                        Some(SplitSlot::Primary)
                    }
                    SplitLayout::Dual { secondary, .. } if secondary.id == pane_id => {
                        Some(SplitSlot::Secondary)
                    }
                    _ => None,
                };
                if let Some(slot) = slot {
                    let buf_id = self.engine.layout().active_pane(slot).buffer_id;
                    if let Some(bid) = buf_id
                        && let Some(buf) = self.engine.buffers().get(bid)
                    {
                        let count = buf.page_count().max(1);
                        let target = ((count as f32 - 1.0) * frac.clamp(0.0, 1.0)).round() as u32;
                        self.engine.jump_to_page(slot, target, 0.0, true);
                        self.engine.stage_visible_gpu_tiles(false);
                    }
                }
                self.apply_effects()
            }
            Message::StatuslineModeClick => self.dispatch_command("picker.commands"),
            Message::StatuslineTtsClick => self.dispatch_command("tts.toggle"),
            Message::StatuslineSessionClick => self.dispatch_command("session.stats"),
            Message::StatuslineZoomClick => {
                self.engine.handle_settings_action("zoom_cycle");
                self.finish_engine_step(self.engine.config().raw.theme.font_path.clone())
            }
            Message::SelectionEdgeTick(pane_id) => {
                self.engine.pointer_edge_step(pane_id);
                self.apply_effects()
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
                self.engine.float_pointer_exit();
                self.apply_effects()
            }
            Message::FloatPromoteFocus => {
                self.engine.on_float_click();
                self.apply_effects()
            }
            Message::PickerEdit(edit, repeat_code) => {
                if repeat_code.is_some()
                    && self
                        .engine
                        .input_router()
                        .release_guard
                        .should_ignore_repeat(repeat_code)
                {
                    return Task::none();
                }
                self.engine.edit_picker_query(edit);
                // Drain a possible ScheduleSearchDebounce effect so the
                // timer task actually spawns.
                self.apply_effects()
            }
            Message::PickerIgnoreInput(pasted) => {
                // Regular typing and IME commits are intercepted before the
                // inner TextInput; non-empty input arriving here comes from
                // clipboard paste (Ctrl+V / Cmd+V).
                let cleaned: String = pasted
                    .chars()
                    .map(|c| if c == '\r' || c == '\n' { ' ' } else { c })
                    .collect();
                if cleaned.is_empty() {
                    return Task::none();
                }
                self.engine
                    .edit_picker_query(leaf_core::picker::PickerEdit::Insert(cleaned));
                self.apply_effects()
            }
            Message::PickerCommand(command) => {
                if matches!(command.name.as_str(), "picker.next" | "picker.prev") {
                    self.last_picker_key_nav = Some(Instant::now());
                }
                self.engine.enqueue_command(command);
                self.process_engine_commands()
            }
            Message::PickerSelectRow(idx) => {
                self.move_picker_selection_to(idx, false);
                self.dispatch_command("picker.confirm")
            }
            Message::PickerBackdropDismiss => self.dispatch_command("picker.cancel"),
            Message::Noop => Task::none(),
            Message::LibraryFocusPane(pid) => {
                self.focus_pane_by_id(pid);
                Task::none()
            }
            Message::LibraryClickItem(pid, key) => {
                self.focus_pane_by_id(pid);
                self.engine.on_library_item_click(pid, &key);
                self.sync_pane_viewports();
                self.apply_effects()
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
                Self::apply_qa_segment(&mut self.engine, &segment);
                let task = self.apply_effects();
                self.focus_picker_if_open(task)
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

    fn dispatch_command(&mut self, name: &str) -> Task<Message> {
        self.engine
            .enqueue_command(leaf_core::command::CommandInvocation::new(name));
        self.process_engine_commands()
    }

    fn process_engine_commands(&mut self) -> Task<Message> {
        let prev_font_path = self.engine.config().raw.theme.font_path.clone();
        self.engine.process_commands();
        self.finish_engine_step(prev_font_path)
    }

    fn finish_engine_step(&mut self, prev_font_path: Option<String>) -> Task<Message> {
        self.refresh_themes();
        self.sync_pane_viewports();
        self.engine.stage_visible_gpu_tiles(false);
        let mut task = self.apply_effects();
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
        self.focus_picker_if_open(task)
    }

    /// An open picker owns input focus: every command that ran while it
    /// is open (or opened it) ends by re-focusing the current input,
    /// which also picks up a generation swap after a query rewrite.
    fn focus_picker_if_open(&self, task: Task<Message>) -> Task<Message> {
        if self.engine.picker().is_some() {
            Task::batch([task, operation::focus(PICKER_INPUT_ID)])
        } else {
            task
        }
    }

    fn apply_effects(&mut self) -> Task<Message> {
        let effects = self.engine.drain_pending_effects();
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
                    if !evictions.is_empty() {
                        let mut sync = self.gpu_sync.lock().expect("gpu sync lock poisoned");
                        sync.ops.extend(evictions.into_iter().map(GpuSyncOp::Evict));
                    }
                }
                EngineEffect::ClearAllTiles => {
                    let mut sync = self.gpu_sync.lock().expect("gpu sync lock poisoned");
                    sync.ops.push(GpuSyncOp::ClearAll);
                }
                EngineEffect::UploadTile {
                    tile_id,
                    width,
                    height,
                    rgba,
                } => {
                    let mut sync = self.gpu_sync.lock().expect("gpu sync lock poisoned");
                    sync.ops.push(GpuSyncOp::Upload(PendingTextureUpload {
                        tile_id,
                        width,
                        height,
                        rgba,
                    }));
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
                EngineEffect::StartWhichKeyTimer { seq, delay_ms } => {
                    tasks.push(delayed_task(Duration::from_millis(delay_ms), seq, |s| {
                        Message::Timer(TimerKind::WhichKey, s)
                    }));
                }
                EngineEffect::ScheduleSearchDebounce { seq, delay_ms } => {
                    tasks.push(delayed_task(Duration::from_millis(delay_ms), seq, |s| {
                        Message::Timer(TimerKind::SearchDebounce, s)
                    }));
                }
                EngineEffect::ScheduleSelectionEdgeTick { pane_id, delay_ms } => {
                    tasks.push(delayed_task(
                        Duration::from_millis(delay_ms),
                        pane_id,
                        Message::SelectionEdgeTick,
                    ));
                }
                EngineEffect::ScheduleDiscordDebounce { seq, delay_secs } => {
                    tasks.push(delayed_task(Duration::from_secs(delay_secs), seq, |s| {
                        Message::Timer(TimerKind::DiscordDebounce, s)
                    }));
                }
            }
        }
        Task::batch(tasks)
    }

    pub fn view(&self) -> Element<'_, Message> {
        let ui = &self.ui_theme;
        let active_pane = self.engine.active_pane();
        let active_buffer = active_pane
            .buffer_id
            .and_then(|buffer_id| self.engine.buffers().get(buffer_id));

        let mut base_column = column![].width(Length::Fill).height(Length::Fill);

        if self.header_visible() {
            let lib_sub = active_pane.library().and_then(|l| l.status_filter_badge());
            let (title, chapter) = if let Some(buffer) = active_buffer {
                (
                    Some(buffer.title.as_str()),
                    buffer.chapter_title(active_pane.active_page),
                )
            } else if active_pane.is_library() {
                (None, lib_sub.as_deref())
            } else {
                (None, None)
            };
            let menu_open = matches!(
                self.engine.float().map(|f| &f.payload),
                Some(leaf_core::float::FloatPayload::SettingsMenu { .. })
            );
            base_column = base_column.push(header_bar(
                ui,
                title,
                chapter,
                self.window_size.width,
                menu_open,
                Message::HeaderMenuToggle,
                Message::OpenTocPicker,
            ));
        }

        let viewport_area = self.view_split_area(ui);
        base_column = base_column.push(
            container(viewport_area)
                .width(Length::Fill)
                .height(Length::Fill)
                ._boxed(),
        );

        if self.statusline_visible() {
            let status_el = self.view_statusline(ui, active_pane, active_buffer);
            base_column = base_column.push(status_el);
        }

        let mut layers: Vec<Element<'_, Message>> = vec![base_column._boxed()];

        // Tier 1: Passive `which-key` (never shown when modal picker is open).
        if self.engine.picker().is_none()
            && let Some((prefix, entries)) = self.engine.input_router().resolver.active_which_key()
        {
            layers.push(which_key_popup(ui, prefix, entries, self.window_size.width));
        }

        // Tier 2: Exclusive Modal Unified Picker.
        if let Some(picker) = &self.engine.picker() {
            let search_badge = matches!(
                picker.source,
                leaf_core::picker::PickerSource::Search { .. }
            )
            .then(|| self.engine.search_status_badge());
            layers.push(picker_modal(
                ui,
                picker,
                &self.engine.config().raw.keymap.picker,
                leaf_core::config::constants::PICKER_MAX_WIDTH,
                self.window_size.width,
                self.engine.input_router().ime_preedit_active,
                search_badge,
                Message::PickerEdit,
                Message::PickerIgnoreInput,
                Message::PickerCommand,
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

        // Minimal drag-and-drop overlay: flat 1px base0d frame + centered label.
        if self.file_hovered {
            let accent = to_iced_color(ui.palette.base0d);
            let card_bg = to_iced_color(ui.palette.base01);
            let fg = to_iced_color(ui.palette.base06);
            let hairline = ui.hairline();
            let badge = container(
                iced::widget::text("Drop to open")
                    .font(ui.bold_font())
                    .size(ui.sizes.overlay)
                    .color(fg),
            )
            .padding([crate::theme::SPACING_SM, crate::theme::SPACING_LG])
            .style(move |_| crate::widgets::sharp_card_style(card_bg, accent, hairline));
            layers.push(
                container(badge)
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .align_x(iced::alignment::Horizontal::Center)
                    .align_y(iced::alignment::Vertical::Center)
                    .style(move |_| container::Style {
                        border: crate::theme::sharp_border(accent, (hairline * 2.0).max(2.0)),
                        ..Default::default()
                    })
                    ._boxed(),
            );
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
                primary, secondary, ..
            } => {
                let p_active = self.engine.active_slot() == SplitSlot::Primary;
                let s_active = self.engine.active_slot() == SplitSlot::Secondary;

                let p_el = self.view_single_pane(ui, primary, p_active);
                let s_el = self.view_single_pane(ui, secondary, s_active);
                // Pane widths come from core so the rendered boundary is
                // the same one pointer mapping and viewport sync use.
                let rects = self.split_pane_rects();

                // Padding around pages separates vertical splits cleanly with zero divider line.
                row![
                    container(p_el)
                        .width(Length::Fixed(rects[0][2]))
                        .height(Length::Fill),
                    container(s_el)
                        .width(Length::Fixed(rects[1][2]))
                        .height(Length::Fill),
                ]
                .width(Length::Fill)
                .height(Length::Fill)
                ._boxed()
            }
        }
    }

    fn view_single_pane(&self, ui: &UiTheme, pane: &Pane, is_active: bool) -> Element<'_, Message> {
        let buffer = pane
            .buffer_id
            .and_then(|buffer_id| self.engine.buffers().get(buffer_id));
        let (progress, chapter_ticks): (f32, &[f32]) = if let Some(buffer) = buffer {
            let total = buffer.page_count().max(1) as f32;
            (
                (pane.active_page as f32 + 1.0) / total,
                buffer.chapter_ticks(),
            )
        } else {
            (0.0, &[])
        };

        let mut col = column![].width(Length::Fill).height(Length::Fill);
        if self.progress_bar_visible() {
            let pane_id = pane.id;
            let total_pages = buffer.map(|b| b.page_count() as u32).unwrap_or(0);
            // Progress bars take dedicated layout height and stay locally active on every buffer pane.
            col = col.push(pane_top_progress_strip(
                ui,
                buffer.is_some(),
                is_active,
                progress,
                total_pages,
                chapter_ticks,
                move |frac| Message::ProgressScrub(pane_id, frac),
            ));
        }

        let view = pane.effective_view();
        let metrics = self.engine.layout_metrics();
        let doc_layout: Option<Arc<ComputedLayout>> = match (&pane.content, buffer) {
            (PaneContent::Document(_), Some(buffer)) => Some(compute_layout_with_metrics(
                buffer,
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
            match (&pane.content, buffer, doc_layout.as_deref()) {
                (PaneContent::Document(_), Some(buffer), Some(layout)) => {
                    let canvas = self.view_document_shader(ui, pane, buffer, layout, is_active);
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
                        && let Some(lens) =
                            self.view_magnify_lens(ui, pane, buffer, layout, magnify)
                    {
                        layers.push(lens);
                    }
                    layers
                }
                (PaneContent::Library(library), _, _) => vec![library_pane_view(
                    ui,
                    pane.id,
                    library,
                    pane.last_viewport,
                    &self.engine.config().raw.calibre.format_priority,
                    &self.cover_handles,
                    Message::LibraryClickItem,
                    Message::LibraryFocusPane(pane.id),
                )],
                // While an async open is in flight for this pane,
                // show void instead of flashing the welcome screen.
                _ if self.engine.pane_has_pending_open(pane.id) => {
                    let void_color = to_iced_color(ui.palette.base00);
                    vec![
                        container(space::vertical().height(Length::Fill))
                            .width(Length::Fill)
                            .height(Length::Fill)
                            .style(move |_| solid_fill(void_color))
                            ._boxed(),
                    ]
                }
                _ => vec![self.view_home_screen(ui, pane.id)],
            };

        if is_active
            && let Some(f) = &self.engine.float()
            && f.pane_id == pane.id
        {
            let (peek_tile_id, peek_page_aspect) =
                self.engine.peek_float_tile(pane, doc_layout.as_deref());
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
                Message::TtsBarClick,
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
