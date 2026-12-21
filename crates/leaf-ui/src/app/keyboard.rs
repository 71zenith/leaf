use std::time::Duration;

use iced::Task;
use iced::keyboard::{self, Modifiers};
use iced::mouse;
use iced::window;

use leaf_core::NotifySeverity;
use leaf_core::float::FloatTier;
use leaf_core::keymap::OverlayTier;

use crate::input::{physical_key_to_code, to_raw_key_input};

use super::timers::delayed_task;
use super::{LeafApp, Message};

impl LeafApp {
    /// Move picker selection to `idx`. The bounds guard matters for
    /// clicks/hovers queued before a refresh shrank the candidate
    /// list: wrapping would land on an arbitrary row.
    pub(super) fn move_picker_selection_to(&mut self, idx: usize) {
        // Hover must not fight keyboard navigation: rows scrolling
        // under a resting/jittering mouse re-enter constantly.
        if self
            .last_picker_key_nav
            .is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(700))
        {
            return;
        }
        let Some(picker) = self.engine.picker() else {
            return;
        };
        if idx < picker.candidates.len() {
            let delta = idx as isize - picker.selected as isize;
            self.engine.move_picker_selection(delta);
        }
    }

    pub(super) fn current_overlay_tier(&self) -> OverlayTier {
        self.engine.overlay_tier()
    }

    /// Arm autorepeat suppression for a press that changed modal
    /// state, so its held-key repeats cannot re-fire the transition.
    fn suppress_repeat(&mut self, physical_code: Option<u32>) {
        if let Some(code) = physical_code {
            self.engine
                .input_router_mut()
                .release_guard
                .suppress_on_transition([code]);
        }
    }

    pub(super) fn spawn_hover_grace_timer(&self, seq: u64) -> Task<Message> {
        let delay = self.engine.config().raw.general.hover_grace_ms;
        delayed_task(Duration::from_millis(delay), seq, Message::HoverGraceTimer)
    }

    /// Pointer left the window (or window lost focus): clear hover state and
    /// start the Tier-1 hover grace timer, mirroring the engine's
    /// move-off-link path (`on_pane_pointer_moved` with no link).
    pub(super) fn clear_hover_on_pointer_left(&mut self) -> Task<Message> {
        self.engine.clear_hovered_link();
        if let Some(f) = self.engine.float_mut()
            && f.tier == FloatTier::Hover
        {
            f.pointer_over_link = false;
        }
        if let Some(seq) = self.engine.float_pointer_exit() {
            return self.spawn_hover_grace_timer(seq);
        }
        Task::none()
    }

    pub(super) fn handle_iced_event(
        &mut self,
        ev: iced::Event,
        status: iced::event::Status,
    ) -> Task<Message> {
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
            iced::Event::Window(window_event) => match window_event {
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
                        return delayed_task(
                            Duration::from_millis(90),
                            seq,
                            Message::ResizeSettleTimer,
                        );
                    }
                    Task::none()
                }
                window::Event::Rescaled(factor) => {
                    self.engine.set_scale_factor(factor);
                    self.refresh_themes();
                    self.apply_effects()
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
                    match self.engine.open_path_on_worker_in_slot(&path, slot) {
                        Ok(Some(_)) => {
                            self.sync_pane_viewports();
                            self.engine.stage_visible_gpu_tiles(false);
                            return self.apply_effects();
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
                            return self.apply_effects();
                        }
                    }
                    Task::none()
                }
                _ => Task::none(),
            },
            iced::Event::Keyboard(keyboard_event) => match keyboard_event {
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
                    let raw = to_raw_key_input(
                        &modified_key,
                        modifiers,
                        physical_key_to_code(&physical_key),
                        repeat,
                    );
                    let prev_font_path = self.engine.config().raw.theme.font_path.clone();
                    if self.engine.handle_key_press(&raw) {
                        self.suppress_repeat(raw.physical_code);
                    }
                    self.finish_engine_step(prev_font_path)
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
                // the drag ended outside any viewport widget.
                if status != iced::event::Status::Ignored {
                    return Task::none();
                }
                let content = self.content_bounds();
                let progress_strip_height = if self.progress_bar_visible() {
                    self.ui_theme.progress_bar_height()
                } else {
                    0.0
                };
                self.engine.on_global_pointer_release(
                    (self.cursor_pos.x, self.cursor_pos.y),
                    [content.x, content.y, content.width, content.height],
                    progress_strip_height,
                );
                self.apply_effects()
            }
            iced::Event::Mouse(mouse::Event::WheelScrolled { delta }) => {
                let slot = self.slot_at_cursor();
                let line_height_px = self.engine.config().raw.view.wheel_scroll_px;
                let dy_px = match delta {
                    mouse::ScrollDelta::Lines { y, .. } => -y * line_height_px,
                    mouse::ScrollDelta::Pixels { y, .. } => -y,
                };
                self.engine.handle_global_wheel_scroll(slot, dy_px);
                Task::none()
            }
            _ => Task::none(),
        }
    }
}
