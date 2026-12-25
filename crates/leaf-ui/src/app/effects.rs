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
}
