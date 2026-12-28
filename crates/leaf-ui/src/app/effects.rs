use std::time::Duration;

use iced::Task;
use iced::widget::operation;

use leaf_core::EngineEffect;

use super::timers::{delayed_task, spawn_toast_timer};
use super::{LeafApp, Message, TimerKind};
use crate::theme::load_custom_font_bytes;
use crate::viewport::{GpuSyncOp, PendingTextureUpload};
use crate::widgets::picker::PICKER_INPUT_ID;

impl LeafApp {
    pub(super) fn dispatch_command(&mut self, name: &str) -> Task<Message> {
        self.engine
            .enqueue_command(leaf_core::command::CommandInvocation::new(name));
        self.process_engine_commands()
    }

    pub(super) fn process_engine_commands(&mut self) -> Task<Message> {
        let prev_font_path = self.engine.config().raw.theme.font_path.clone();
        self.engine.process_commands();
        self.finish_engine_step(prev_font_path)
    }

    pub(super) fn finish_engine_step(&mut self, prev_font_path: Option<String>) -> Task<Message> {
        let mut font_task = Task::none();
        if self.engine.config().raw.theme.font_path != prev_font_path {
            crate::theme::clear_custom_font_family();
            if let Some(bytes) = self
                .engine
                .config()
                .raw
                .theme
                .font_path
                .as_deref()
                .and_then(load_custom_font_bytes)
            {
                crate::theme::resolve_custom_font_family(&bytes);
                font_task = iced::font::load(bytes).map(Message::FontLoaded);
            }
        }
        self.refresh_themes();
        self.sync_pane_viewports();
        self.engine.stage_visible_gpu_tiles(false);
        let task = Task::batch([self.apply_effects(), font_task]);
        self.focus_picker_if_open(task)
    }

    /// An open picker owns input focus, so every command re-focuses its input;
    /// this also picks up a generation swap after a query rewrite.
    pub(super) fn focus_picker_if_open(&self, task: Task<Message>) -> Task<Message> {
        if self.engine.picker().is_some() {
            Task::batch([task, operation::focus(PICKER_INPUT_ID)])
        } else {
            task
        }
    }

    pub(super) fn apply_effects(&mut self) -> Task<Message> {
        let effects = self.engine.drain_pending_effects();
        if !effects.is_empty() {
            tracing::trace!(count = effects.len(), "applying engine effects batch");
        }
        let mut tasks = Vec::new();
        for effect in effects {
            match effect {
                EngineEffect::Quit => {
                    tracing::info!("EngineEffect::Quit received; flushing and exiting");
                    self.engine.shutdown_flush();
                    tasks.push(iced::exit());
                }
                EngineEffect::OpenFileDialog => {
                    if self.file_dialog_open {
                        tracing::debug!("file dialog already open; ignoring duplicate request");
                        continue;
                    }
                    self.file_dialog_open = true;
                    tracing::debug!("opening native file dialog");
                    tasks.push(Task::perform(
                        async move {
                            let (tx, rx) = futures::channel::oneshot::channel();
                            std::thread::spawn(move || {
                                let picked = rfd::FileDialog::new()
                                    .add_filter("Documents & Comics", &["pdf", "epub", "cbz"])
                                    .pick_file();
                                if tx.send(picked).is_err() {
                                    tracing::warn!("file dialog result receiver dropped");
                                }
                            });
                            match rx.await {
                                Ok(path) => path,
                                Err(_) => {
                                    tracing::warn!("file dialog channel closed unexpectedly");
                                    None
                                }
                            }
                        },
                        Message::OpenDialogResult,
                    ));
                }
                EngineEffect::TileEvicted(evictions) => {
                    if !evictions.is_empty() {
                        tracing::trace!(count = evictions.len(), "queueing GPU tile evictions");
                        let mut sync = self.gpu_sync.lock().expect("gpu sync lock poisoned");
                        // Drop superseded pending uploads immediately so evicted buffers free
                        // even while no document viewport shader is mounted.
                        sync.ops.retain(|op| {
                            !matches!(op, GpuSyncOp::Upload(u) if evictions.contains(&u.tile_id))
                        });
                        sync.ops.extend(evictions.into_iter().map(GpuSyncOp::Evict));
                    }
                }
                EngineEffect::ClearAllTiles => {
                    tracing::debug!("queueing GPU ClearAllTiles");
                    let mut sync = self.gpu_sync.lock().expect("gpu sync lock poisoned");
                    sync.ops.clear();
                    sync.ops.push(GpuSyncOp::ClearAll);
                }
                EngineEffect::UploadTile {
                    tile_id,
                    width,
                    height,
                    rgba,
                } => {
                    tracing::trace!(
                        ?tile_id,
                        width,
                        height,
                        bytes = rgba.len(),
                        "queueing GPU tile upload"
                    );
                    let mut sync = self.gpu_sync.lock().expect("gpu sync lock poisoned");
                    sync.ops.push(GpuSyncOp::Upload(PendingTextureUpload {
                        tile_id,
                        width,
                        height,
                        rgba,
                    }));
                }
                EngineEffect::Toast(toast) => {
                    if toast.duration_ms > 0 {
                        tracing::trace!(
                            id = toast.id,
                            duration_ms = toast.duration_ms,
                            "spawning toast dismiss timer"
                        );
                        tasks.push(spawn_toast_timer(&toast));
                    } else {
                        tracing::trace!(id = toast.id, "keeping sticky toast until dismissed");
                    }
                }
                EngineEffect::CopyToClipboard(text) => {
                    tracing::trace!(bytes = text.len(), "copying text to clipboard");
                    tasks.push(iced::clipboard::write(text).map(|_| Message::Noop));
                }
                EngineEffect::CopyImageToClipboard {
                    rgba,
                    width,
                    height,
                } => {
                    tracing::trace!(
                        width,
                        height,
                        bytes = rgba.len(),
                        "copying image to clipboard"
                    );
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
                    tracing::trace!(seq, "starting hover grace timer");
                    tasks.push(self.spawn_hover_grace_timer(seq));
                }
                EngineEffect::StartWhichKeyTimer { seq, delay_ms } => {
                    tracing::trace!(seq, delay_ms, "starting which-key timer");
                    tasks.push(delayed_task(Duration::from_millis(delay_ms), seq, |s| {
                        Message::Timer(TimerKind::WhichKey, s)
                    }));
                }
                EngineEffect::ScheduleSearchDebounce { seq, delay_ms } => {
                    tracing::trace!(seq, delay_ms, "scheduling search debounce timer");
                    tasks.push(delayed_task(Duration::from_millis(delay_ms), seq, |s| {
                        Message::Timer(TimerKind::SearchDebounce, s)
                    }));
                }
                EngineEffect::ScheduleSelectionEdgeTick { pane_id, delay_ms } => {
                    tracing::trace!(?pane_id, delay_ms, "scheduling selection edge tick");
                    tasks.push(delayed_task(
                        Duration::from_millis(delay_ms),
                        pane_id,
                        Message::SelectionEdgeTick,
                    ));
                }
                EngineEffect::ScheduleDiscordDebounce { seq, delay_secs } => {
                    tracing::trace!(seq, delay_secs, "scheduling discord debounce timer");
                    tasks.push(delayed_task(Duration::from_secs(delay_secs), seq, |s| {
                        Message::Timer(TimerKind::DiscordDebounce, s)
                    }));
                }
            }
        }
        Task::batch(tasks)
    }
}
