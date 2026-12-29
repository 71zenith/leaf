//! `LeafApp` iced state, message update loop, subscriptions, and root view composition.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use futures::channel::mpsc::Receiver;
use iced::advanced::Widget as _;
use iced::keyboard::Modifiers;
use iced::widget::{column, container, image as iced_image, row, space, stack};
use iced::window;
use iced::{Element, Length, Point, Size, Subscription, Task};

use leaf_core::command::CommandInvocation;
use leaf_core::config::RgbColor;
use leaf_core::pane::{
    ComputedLayout, Pane, PaneContent, PaneId, SplitLayout, SplitSlot, compute_layout_with_metrics,
};
use leaf_core::render::WorkerEvent;
use leaf_core::{AppState, InputMode, NotifySeverity};

use crate::theme::{UiTheme, to_iced_color};
use crate::viewport::{SharedGpuSync, ViewportInteraction};
use crate::widgets::float::{FloatMessages, FloatViewport, floating_surface_card};
use crate::widgets::header::{header_bar, pane_top_progress_strip};
use crate::widgets::library::{LibraryAssets, LibraryHints, library_pane_view};
use crate::widgets::notify::notification_stack;
use crate::widgets::picker::{PickerFrame, PickerMessages, picker_modal};
use crate::widgets::solid_fill;
use crate::widgets::which_key::which_key_popup;

mod boot;
mod document_view;
mod effects;
mod ipc_server;
mod keyboard;
mod page_map;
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
    CursorHide,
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
    AutoScrollTick,
    SecondTick,
    FontLoaded(std::result::Result<(), iced::font::Error>),
    SelectionEdgeTick(leaf_core::pane::PaneId),
    HeaderMenuToggle,
    SettingsAction(&'static str),
    TtsBarClick(bool, f32),
    DictEntryClick(usize),
    PickerHoverRow(usize),
    OpenTocPicker,
    StatuslineModeClick,
    StatuslineZoomClick,
    StatuslineTtsClick,
    StatuslineSessionClick,
    DismissToast(u64),
    CopyToast(u64),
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
    PageMapJump(u32),
    IpcRequest(ipc_server::IpcEnvelope),
    IpcScreenshotCaptured(u64, window::Screenshot),
    IpcWaitIdleReady(u64),
    ScaleFactorQueried(f32),
    WelcomeAction(PaneId, CommandInvocation),
    WelcomeOpenPath(PaneId, PathBuf),
}

pub struct LeafApp {
    engine: AppState,
    gpu_sync: SharedGpuSync,
    cover_handles: HashMap<String, iced_image::Handle>,
    /// Suppresses hover rows briefly after keyboard navigation so mouse jitter
    /// cannot steal the picker selection.
    last_picker_key_nav: Option<Instant>,
    worker_rx_handle: WorkerStreamHandle,
    ipc_rx_handle: Option<ipc_server::IpcStreamHandle>,
    ipc_socket_path: Option<PathBuf>,
    ipc_allow_unsafe: bool,
    cache_dir: PathBuf,
    file_dialog_open: bool,
    ipc_seq: u64,
    pending_ipc_screenshots: HashMap<u64, (PathBuf, serde_json::Value, ipc_server::IpcReplySlot)>,
    pending_ipc_idle: HashMap<u64, (serde_json::Value, ipc_server::IpcReplySlot)>,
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
    last_smooth_scroll_instant: Option<Instant>,
    last_auto_scroll_instant: Option<Instant>,
    file_hovered: bool,
    cursor_hidden: bool,
    cursor_timer_armed: bool,
    last_cursor_move: Option<Instant>,
    page_map_wheel_accum: f32,
}

impl LeafApp {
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

        let mut subs = vec![worker_sub, events_sub];
        if let Some(ipc_handle) = &self.ipc_rx_handle {
            subs.push(Subscription::run_with(ipc_handle.clone(), |handle| {
                let rx = handle
                    .receiver
                    .lock()
                    .expect("ipc rx lock poisoned")
                    .take()
                    .expect("ipc receiver taken twice");
                futures::StreamExt::map(rx, Message::IpcRequest)
            }));
        }
        if self.engine.any_pane_smooth_animating() {
            subs.push(window::frames().map(Message::SmoothScrollFrame));
        }
        if self.engine.is_auto_scrolling() {
            subs.push(Subscription::run(|| {
                futures::stream::unfold((), |()| async {
                    timers::async_sleep(std::time::Duration::from_millis(16)).await;
                    Some((Message::AutoScrollTick, ()))
                })
            }));
        }
        if self.engine.needs_second_tick() {
            subs.push(Subscription::run(|| {
                futures::stream::unfold((), |()| async {
                    timers::async_sleep(std::time::Duration::from_secs(1)).await;
                    Some((Message::SecondTick, ()))
                })
            }));
        }
        Subscription::batch(subs)
    }

    fn flush_with_idle(&mut self) -> Task<Message> {
        let task = self.apply_effects();
        self.resolve_ipc_idle_if_ready();
        task
    }

    fn sync_stage_and_flush(&mut self) -> Task<Message> {
        self.sync_pane_viewports();
        self.engine.stage_visible_gpu_tiles(false);
        self.apply_effects()
    }

    fn handle_settings_action(&mut self, action: &'static str) -> Task<Message> {
        let prev_font_path = self.engine.config().raw.theme.font_path.clone();
        self.engine.handle_settings_action(action);
        self.finish_engine_step(prev_font_path)
    }

    fn send_ipc_reply(reply: ipc_server::IpcReplySlot, resp: leaf_core::ipc::IpcResponse) -> bool {
        reply
            .lock()
            .expect("ipc reply lock poisoned")
            .take()
            .is_some_and(|tx| tx.send(resp).is_ok())
    }

    pub fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Worker(ev) => {
                if matches!(ev, WorkerEvent::SignalQuit) {
                    // SIGINT/SIGTERM share the in-app quit path so debounced positions are
                    // flushed before the process dies.
                    tracing::info!("WorkerEvent::SignalQuit received; flushing and exiting");
                    self.engine.shutdown_flush();
                    return iced::exit();
                }
                if let WorkerEvent::CoverReady {
                    item_key,
                    width,
                    height,
                    rgba,
                    ..
                } = &ev
                {
                    let handle = iced_image::Handle::from_rgba(*width, *height, rgba.to_vec());
                    self.cover_handles.insert(item_key.clone(), handle);
                }
                let was_picker_open = self.engine.picker().is_some();
                let opened_ok = matches!(&ev, WorkerEvent::DocumentOpened { result: Ok(_), .. });
                self.engine.handle_worker_event(ev);
                if opened_ok {
                    self.sync_pane_viewports();
                    self.engine.stage_visible_gpu_tiles(false);
                }
                self.cover_handles
                    .retain(|k, _| self.engine.cover_cache().contains(k));
                let picker_opened = !was_picker_open && self.engine.picker().is_some();
                let idle_task = self.flush_with_idle();
                if picker_opened {
                    self.focus_picker_if_open(idle_task)
                } else {
                    idle_task
                }
            }
            Message::Event(ev, status) => self.handle_iced_event(ev, status),
            Message::WindowOpened(id) => {
                tracing::info!(?id, "WindowOpened message received");
                if let Some(wid) = id {
                    self.window_id = Some(wid);
                    return iced::window::scale_factor(wid).map(Message::ScaleFactorQueried);
                }
                Task::none()
            }
            Message::ScaleFactorQueried(factor) => {
                if (self.engine.scale_factor() - factor).abs() > f32::EPSILON {
                    tracing::debug!(factor, "initial window scale factor queried");
                    self.engine.set_scale_factor(factor);
                    self.refresh_themes();
                    self.sync_pane_viewports();
                    self.engine.stage_visible_gpu_tiles(false);
                    return self.apply_effects();
                }
                Task::none()
            }
            Message::Viewport(interaction) => {
                let mods = (
                    self.modifiers.shift(),
                    self.modifiers.alt(),
                    self.modifiers.control(),
                );
                match interaction {
                    ViewportInteraction::FocusPane(pid) => {
                        if self.engine.picker().is_none() {
                            self.focus_pane_by_id(pid);
                            return self.apply_effects();
                        }
                        return Task::none();
                    }
                    ViewportInteraction::PointerLeft => {
                        return self.clear_hover_on_pointer_left();
                    }
                    ViewportInteraction::PointerMoved { pane_id, pos } => {
                        self.engine
                            .on_pane_pointer_moved_with_mods(pane_id, pos, mods);
                    }
                    ViewportInteraction::RightClick { pane_id, pos } => {
                        self.engine.on_pane_right_click(pane_id, pos);
                    }
                    ViewportInteraction::MiddleClick { pane_id, pos } => {
                        self.engine.on_pane_middle_click(pane_id, pos);
                    }
                    ViewportInteraction::PointerDown { pane_id, pos } => {
                        self.engine.analytics_on_input();
                        self.engine.on_pane_pointer_down(pane_id, pos);
                    }
                    ViewportInteraction::PointerUp { pane_id, pos } => {
                        self.engine.on_pane_pointer_up_with_mods(pane_id, pos, mods);
                    }
                    ViewportInteraction::WheelScroll { pane_id, dx, dy } => {
                        self.engine.handle_wheel_scroll(pane_id, dx, dy);
                    }
                    ViewportInteraction::WheelZoom {
                        pane_id,
                        factor,
                        cursor_pane_pos,
                    } => {
                        self.engine
                            .handle_wheel_zoom(pane_id, factor, cursor_pane_pos);
                    }
                }
                self.apply_effects()
            }
            Message::OpenDialogResult(Some(p)) => {
                self.file_dialog_open = false;
                match self
                    .engine
                    .open_path_on_worker_in_slot(&p, self.engine.active_slot())
                {
                    Ok(Some(_)) => self.sync_stage_and_flush(),
                    Ok(None) => Task::none(),
                    Err(err) => {
                        tracing::warn!(path = %p.display(), %err, "failed to open file from dialog");
                        self.engine.push_toast(
                            NotifySeverity::Error,
                            "Open failed",
                            err.to_string(),
                        );
                        self.apply_effects()
                    }
                }
            }
            Message::OpenDialogResult(None) => {
                self.file_dialog_open = false;
                Task::none()
            }
            Message::Timer(kind, seq) => match kind {
                TimerKind::ResizeSettle => {
                    tracing::debug!(
                        seq,
                        active_seq = self.resize_seq,
                        "Timer::ResizeSettle fired"
                    );
                    if seq == self.resize_seq {
                        self.engine.schedule_all_pane_renders();
                        if let Some(pid) = self.engine.page_map().map(|m| m.pane_id) {
                            self.engine.on_page_map_viewport_resized(pid);
                        }
                    }
                    self.apply_effects()
                }
                TimerKind::WhichKey => {
                    tracing::trace!(seq, "Timer::WhichKey fired");
                    let _ = self.engine.on_which_key_timer(seq);
                    Task::none()
                }
                TimerKind::HoverGrace => {
                    tracing::trace!(seq, "Timer::HoverGrace fired");
                    self.engine.on_hover_grace_timer(seq);
                    Task::none()
                }
                TimerKind::DiscordDebounce => {
                    tracing::debug!(seq, "Timer::DiscordDebounce fired");
                    self.engine.on_discord_debounce_timer(seq);
                    Task::none()
                }
                TimerKind::SearchDebounce => {
                    tracing::debug!(seq, "Timer::SearchDebounce fired");
                    self.engine.on_search_debounce_timer(seq);
                    Task::none()
                }
                TimerKind::CursorHide => self.on_cursor_hide_timer(),
            },
            Message::SecondTick => {
                self.engine.tts_check_sleep_timer();
                self.engine.session_check_target_reached();
                self.apply_effects()
            }
            Message::SmoothScrollFrame(now) => {
                let dt = self
                    .last_smooth_scroll_instant
                    .map(|prev| now.saturating_duration_since(prev).as_secs_f32())
                    .unwrap_or(1.0 / 60.0);
                let still = self.engine.step_smooth_scroll(dt);
                self.last_smooth_scroll_instant = still.then_some(now);
                self.engine.stage_visible_gpu_tiles(true);
                self.flush_with_idle()
            }
            Message::AutoScrollTick => {
                let now = Instant::now();
                let dt = self
                    .last_auto_scroll_instant
                    .map(|prev| now.saturating_duration_since(prev).as_secs_f32())
                    .unwrap_or(1.0 / 60.0);
                let still = self.engine.step_auto_scroll(dt);
                self.last_auto_scroll_instant = still.then_some(now);
                self.engine.stage_visible_gpu_tiles(true);
                self.flush_with_idle()
            }
            Message::FontLoaded(res) => {
                match res {
                    Ok(()) => {
                        tracing::debug!("custom font loaded into iced");
                        self.refresh_themes();
                    }
                    Err(err) => tracing::warn!(?err, "failed to load custom font into iced"),
                }
                Task::none()
            }
            Message::HeaderMenuToggle => self.dispatch_command("view.settings_menu"),
            Message::SettingsAction(action) => self.handle_settings_action(action),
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
                self.move_picker_selection_to(idx, true);
                self.engine.stage_visible_gpu_tiles(false);
                self.apply_effects()
            }
            Message::OpenTocPicker => self.dispatch_command("picker.toc"),
            Message::WelcomeAction(pane_id, command) => {
                self.focus_pane_by_id(pane_id);
                self.engine.enqueue_command(command);
                self.process_engine_commands()
            }
            Message::WelcomeOpenPath(pane_id, path) => {
                self.focus_pane_by_id(pane_id);
                let slot = self.engine.active_slot();
                if let Err(err) = self.engine.open_path_in_slot_auto(&path, slot) {
                    tracing::warn!(path = %path.display(), %err, "failed to open path");
                    self.engine
                        .push_toast(NotifySeverity::Error, "Open failed", err.to_string());
                }
                self.sync_pane_viewports();
                self.engine.stage_visible_gpu_tiles(false);
                self.apply_effects()
            }
            Message::StatuslineModeClick => self.dispatch_command("picker.commands"),
            Message::StatuslineTtsClick => self.dispatch_command("tts.toggle"),
            Message::StatuslineSessionClick => self.dispatch_command("session.stats"),
            Message::StatuslineZoomClick => self.handle_settings_action("zoom_cycle"),
            Message::SelectionEdgeTick(pane_id) => {
                self.engine.pointer_edge_step(pane_id);
                self.apply_effects()
            }
            Message::DismissToast(id) => {
                self.engine.toasts_mut().dismiss(id);
                Task::none()
            }
            Message::CopyToast(id) => {
                let text = self
                    .engine
                    .toasts()
                    .items()
                    .iter()
                    .find(|t| t.id == id)
                    .map(|t| {
                        if t.body.is_empty() {
                            t.title.clone()
                        } else {
                            t.body.clone()
                        }
                    });
                self.engine.toasts_mut().dismiss(id);
                match text {
                    Some(t) => iced::clipboard::write(t).discard(),
                    None => Task::none(),
                }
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
                self.engine.stage_visible_gpu_tiles(false);
                self.apply_effects()
            }
            Message::PickerIgnoreInput(pasted) => {
                // Typing and IME commits are intercepted before the inner TextInput, so
                // non-empty input here is clipboard paste (Ctrl+V / Cmd+V).
                let cleaned: String = pasted
                    .chars()
                    .map(|c| if c == '\r' || c == '\n' { ' ' } else { c })
                    .collect();
                if cleaned.is_empty() {
                    return Task::none();
                }
                self.engine
                    .edit_picker_query(leaf_core::picker::PickerEdit::Insert(cleaned));
                self.engine.stage_visible_gpu_tiles(false);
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
                self.apply_effects()
            }
            Message::PageMapJump(page_idx) => {
                self.engine.page_map_jump_to(page_idx);
                self.apply_effects()
            }
            Message::LibraryClickItem(pid, key) => {
                self.focus_pane_by_id(pid);
                self.engine.on_library_item_click(pid, &key);
                self.sync_pane_viewports();
                self.apply_effects()
            }
            Message::IpcRequest(env) => self.handle_ipc_request(env),
            Message::IpcScreenshotCaptured(seq, shot) => {
                if let Some((out_path, id, reply)) = self.pending_ipc_screenshots.remove(&seq) {
                    const MAX_CONCURRENT_SCREENSHOTS: usize = 4;
                    static ACTIVE_SCREENSHOTS: std::sync::atomic::AtomicUsize =
                        std::sync::atomic::AtomicUsize::new(0);
                    struct ShotGuard;
                    impl Drop for ShotGuard {
                        fn drop(&mut self) {
                            ACTIVE_SCREENSHOTS.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
                        }
                    }
                    if ACTIVE_SCREENSHOTS.fetch_add(1, std::sync::atomic::Ordering::AcqRel)
                        >= MAX_CONCURRENT_SCREENSHOTS
                    {
                        ACTIVE_SCREENSHOTS.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
                        let _ = Self::send_ipc_reply(
                            reply,
                            leaf_core::ipc::IpcResponse::err(
                                id,
                                -32000,
                                "too many concurrent screenshot writes",
                            ),
                        );
                        return Task::none();
                    }
                    let width = shot.size.width;
                    let height = shot.size.height;
                    let rgba = shot.rgba;
                    let reply_for_err = reply.clone();
                    let id_for_err = id.clone();
                    if let Err(err) = std::thread::Builder::new()
                        .name("leaf-ipc-screenshot".to_owned())
                        .spawn(move || {
                            let _guard = ShotGuard;
                            if let Some(parent) = out_path.parent()
                                && let Err(err) = std::fs::create_dir_all(parent)
                            {
                                tracing::warn!(
                                    parent = %parent.display(),
                                    %err,
                                    "failed to create IPC screenshot parent directory"
                                );
                            }
                            let resp = match leaf_core::buffer::save_rgba_png(
                                &out_path, width, height, &rgba,
                            ) {
                                Ok(()) => {
                                    tracing::info!(
                                        path = %out_path.display(),
                                        width,
                                        height,
                                        "IPC screenshot saved"
                                    );
                                    leaf_core::ipc::IpcResponse::ok(
                                        id,
                                        serde_json::json!({
                                            "ok": true,
                                            "path": out_path.display().to_string(),
                                            "width": width,
                                            "height": height,
                                        }),
                                    )
                                }
                                Err(err) => {
                                    tracing::warn!(
                                        path = %out_path.display(),
                                        %err,
                                        "failed to save IPC screenshot"
                                    );
                                    leaf_core::ipc::IpcResponse::err(id, -32603, err.to_string())
                                }
                            };
                            if !Self::send_ipc_reply(reply, resp) {
                                tracing::warn!(seq, "IPC screenshot reply receiver dropped");
                            }
                        })
                    {
                        ACTIVE_SCREENSHOTS.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
                        tracing::error!(seq, %err, "failed to spawn IPC screenshot writer thread");
                        let _ = Self::send_ipc_reply(
                            reply_for_err,
                            leaf_core::ipc::IpcResponse::err(
                                id_for_err,
                                -32603,
                                format!("failed to spawn screenshot writer: {err}"),
                            ),
                        );
                    }
                }
                Task::none()
            }
            Message::IpcWaitIdleReady(seq) => {
                if let Some((id, reply)) = self.pending_ipc_idle.remove(&seq) {
                    let idle = self.engine.is_render_idle();
                    let resp = leaf_core::ipc::IpcResponse::ok(
                        id,
                        serde_json::json!({ "ok": true, "idle": idle, "timed_out": !idle }),
                    );
                    if !Self::send_ipc_reply(reply, resp) {
                        tracing::warn!(seq, "IPC wait_idle reply receiver dropped");
                    }
                }
                Task::none()
            }
        }
    }

    pub fn view(&self) -> Element<'_, Message> {
        let ui = &self.ui_theme;
        let active_pane = self.engine.active_pane();
        let active_buffer = active_pane
            .buffer_id
            .and_then(|buffer_id| self.engine.buffers().get(buffer_id));

        let mut base_column = column![].width(Length::Fill).height(Length::Fill);

        if self.header_visible() {
            let (title, chapter) = if let Some(buffer) = active_buffer {
                (
                    Some(buffer.title.as_str()),
                    buffer.chapter_title(active_pane.active_page),
                )
            } else if active_pane.is_library() {
                (Some("LIBRARY"), None)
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

        if !self.engine.toasts().items().is_empty() {
            layers.push(notification_stack(
                ui,
                self.engine.toasts().items(),
                self.engine.config().raw.general.toast_position,
                Message::DismissToast,
                Message::CopyToast,
            ));
        }

        // Draw which-key above passive toasts so leader chords stay legible.
        if self.engine.picker().is_none()
            && let Some((prefix, entries)) = self.engine.input_router().resolver.active_which_key()
        {
            layers.push(which_key_popup(ui, prefix, entries, self.window_size.width));
        }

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
                PickerFrame {
                    max_card_width: leaf_core::config::constants::PICKER_MAX_WIDTH,
                    window_width: self.window_size.width,
                    ime_preedit: self.engine.input_router().ime_preedit_active,
                    search_badge,
                },
                PickerMessages {
                    on_edit: Message::PickerEdit,
                    on_noop: Message::PickerIgnoreInput,
                    on_command: Message::PickerCommand,
                    on_backdrop_click: Message::PickerBackdropDismiss,
                    on_card_click: Message::Noop,
                    on_select_row: Message::PickerSelectRow,
                    on_hover_row: Message::PickerHoverRow,
                },
            ));
        }

        if self.file_hovered {
            let accent = to_iced_color(ui.palette.base0d);
            let wash = iced::Color { a: 0.14, ..accent };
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
                    .style(move |_| {
                        crate::widgets::sharp_card_style(wash, accent, (hairline * 2.0).max(2.0))
                    })
                    ._boxed(),
            );
        }

        crate::widgets::cursor_guard(
            stack(layers)
                .width(Length::Fill)
                .height(Length::Fill)
                ._boxed(),
            self.cursor_hidden && self.should_hide_cursor(),
        )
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
                // Pane widths come from core so rendering, pointer mapping and viewport sync agree.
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
            // Progress bars take dedicated layout height and stay locally active on every buffer pane.
            col = col.push(pane_top_progress_strip(
                ui,
                buffer.is_some(),
                is_active,
                progress,
                chapter_ticks,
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
                        && self.engine.mode() == InputMode::PageMap
                        && let Some(map) = self.engine.page_map()
                        && map.pane_id == pane.id
                    {
                        layers.push(self.view_page_map(ui, pane, buffer, map));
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
                (PaneContent::Library(library), _, _) => {
                    let active_hints = self
                        .engine
                        .link_hints()
                        .as_ref()
                        .filter(|h| h.pane_id == pane.id);
                    let lib_hints: Option<std::collections::HashMap<String, String>> = active_hints
                        .map(|h| {
                            h.matching_items()
                                .filter_map(|it| {
                                    it.library_key
                                        .as_ref()
                                        .map(|k| (k.clone(), it.label.clone()))
                                })
                                .collect()
                        });
                    let typed = active_hints.map_or("", |h| h.typed.as_str());
                    vec![library_pane_view(
                        ui,
                        pane.id,
                        library,
                        pane.last_viewport,
                        LibraryAssets {
                            format_priority: &self.engine.config().raw.calibre.format_priority,
                            covers: &self.cover_handles,
                            hints: lib_hints
                                .as_ref()
                                .map(|labels| LibraryHints { typed, labels }),
                        },
                        Message::LibraryClickItem,
                        Message::LibraryFocusPane(pane.id),
                        Message::WelcomeAction(pane.id, CommandInvocation::new("file.open_dialog")),
                    )]
                }
                // While an async open is in flight, show void instead of the welcome screen.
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
                _ => {
                    let mut layers = vec![self.view_home_screen(ui, pane.id)];
                    let has_pending_gpu = !self
                        .gpu_sync
                        .lock()
                        .expect("gpu sync lock poisoned")
                        .ops
                        .is_empty();
                    if has_pending_gpu {
                        let drain = crate::viewport::ViewportProgram::from_palette(
                            pane.id,
                            &ui.palette,
                            ui.palette.base00,
                            Arc::clone(&self.gpu_sync),
                            self.modifiers,
                            Message::Viewport,
                        );
                        layers.push(
                            iced::widget::shader(drain)
                                .width(Length::Fixed(1.0))
                                .height(Length::Fixed(1.0))
                                ._boxed(),
                        );
                    }
                    layers
                }
            };

        if is_active
            && let Some(f) = &self.engine.float()
            && f.pane_id == pane.id
        {
            let (peek_tile_id, peek_page_aspect) =
                self.engine.peek_float_tile(pane, doc_layout.as_deref());
            let peek_preserved_images = if view.preserve_images
                && view.shader != leaf_core::pane::ShaderMode::None
                && let leaf_core::float::FloatPayload::PdfLinkPeek {
                    buffer_id,
                    target_page,
                    ..
                } = &f.payload
                && let Some(buf) = self.engine.buffers().get(*buffer_id)
                && buf.format != leaf_core::buffer::DocFormat::Cbz
            {
                self.engine
                    .cached_page_images(&buf.page_key(*target_page))
                    .cloned()
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            pane_layers.push(floating_surface_card(
                ui,
                f,
                pane.last_viewport,
                FloatViewport {
                    peek_tile_id,
                    peek_page_aspect,
                    peek_preserved_images,
                    pane_shader: view.shader,
                    wheel_scroll_px: self.engine.config().raw.view.wheel_scroll_px,
                    wheel_zoom_step: self.engine.config().raw.view.wheel_zoom_step,
                    gpu_sync: Arc::clone(&self.gpu_sync),
                    modifiers: self.modifiers,
                },
                FloatMessages {
                    on_viewport: Message::Viewport,
                    on_enter: Message::FloatMouseEnter,
                    on_exit: Message::FloatMouseExit,
                    on_promote: Message::FloatPromoteFocus,
                    on_settings: Message::SettingsAction,
                    on_dict_entry: Message::DictEntryClick,
                    on_tts_bar: Message::TtsBarClick,
                },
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
