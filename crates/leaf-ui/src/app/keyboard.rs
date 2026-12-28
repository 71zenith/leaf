use std::time::Duration;

use iced::Task;
use iced::keyboard::{self, Modifiers};
use iced::mouse;
use iced::window;

use crate::input::{physical_key_to_code, to_raw_key_input};

use super::timers::delayed_task;
use super::{LeafApp, Message};

impl LeafApp {
    /// Move picker selection to `idx` without wrapping: a click or hover can outlive a
    /// refresh that shrank the candidate list.
    pub(super) fn move_picker_selection_to(&mut self, idx: usize, from_hover: bool) {
        // Hover must not fight keyboard navigation: jittering rows re-enter constantly.
        if from_hover
            && self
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

    /// Arm autorepeat suppression after a modal transition so held-key repeats cannot re-fire it.
    fn suppress_repeat(&mut self, physical_code: Option<u32>) {
        if let Some(code) = physical_code {
            self.engine
                .input_router_mut()
                .release_guard
                .suppress_on_transition([code]);
        }
    }

    pub(super) fn spawn_hover_grace_timer(&self, seq: u64) -> Task<Message> {
        let delay = leaf_core::config::constants::HOVER_GRACE_MS;
        delayed_task(Duration::from_millis(delay), seq, |s| {
            Message::Timer(super::TimerKind::HoverGrace, s)
        })
    }

    /// Pointer left the window or focus: clear hover and start the hover grace timer,
    /// mirroring the engine's move-off-link path.
    pub(super) fn clear_hover_on_pointer_left(&mut self) -> Task<Message> {
        self.cursor_hidden = false;
        self.engine.on_pointer_left();
        self.apply_effects()
    }

    pub(super) fn should_hide_cursor(&self) -> bool {
        let cfg = &self.engine.config().raw.general;
        if !cfg.auto_hide_cursor {
            return false;
        }
        self.engine.active_pane().buffer_id.is_some()
            && self.engine.picker().is_none()
            && self.engine.float().is_none()
            && self.engine.region_select_state().is_none()
            && self.engine.page_map().is_none()
    }

    pub(super) fn arm_cursor_hide_timer(&mut self, delay: Duration) -> Task<Message> {
        self.cursor_timer_armed = true;
        delayed_task(delay, 0, |s| {
            Message::Timer(super::TimerKind::CursorHide, s)
        })
    }

    pub(super) fn reveal_cursor_and_arm(&mut self) -> Task<Message> {
        self.cursor_hidden = false;
        self.last_cursor_move = Some(std::time::Instant::now());
        let cfg = &self.engine.config().raw.general;
        if !cfg.auto_hide_cursor || cfg.cursor_hide_delay_ms == 0 || self.cursor_timer_armed {
            return Task::none();
        }
        self.arm_cursor_hide_timer(Duration::from_millis(cfg.cursor_hide_delay_ms))
    }

    pub(super) fn on_cursor_hide_timer(&mut self) -> Task<Message> {
        self.cursor_timer_armed = false;
        let cfg = &self.engine.config().raw.general;
        if !cfg.auto_hide_cursor || cfg.cursor_hide_delay_ms == 0 {
            self.cursor_hidden = false;
            return Task::none();
        }
        let delay = Duration::from_millis(cfg.cursor_hide_delay_ms);
        if let Some(last) = self.last_cursor_move {
            let elapsed = last.elapsed();
            if elapsed < delay {
                return self.arm_cursor_hide_timer(delay - elapsed);
            }
        }
        if self.should_hide_cursor() {
            self.cursor_hidden = true;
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
                        tracing::trace!(active = !text.is_empty(), len = text.len(), "IME preedit");
                        self.engine.input_router_mut().ime_preedit_active = !text.is_empty();
                    }
                    iced::advanced::input_method::Event::Closed => {
                        tracing::trace!("IME closed");
                        self.engine.input_router_mut().ime_preedit_active = false;
                    }
                    iced::advanced::input_method::Event::Commit(text) => {
                        tracing::trace!(len = text.len(), "IME commit");
                        self.engine.input_router_mut().ime_preedit_active = false;
                    }
                    _ => {}
                }
                Task::none()
            }
            iced::Event::Window(window_event) => match window_event {
                window::Event::Opened { size, .. } => {
                    tracing::info!(width = size.width, height = size.height, "window opened");
                    self.window_size = size;
                    self.sync_pane_viewports();
                    self.engine.stage_visible_gpu_tiles(false);
                    Task::batch([
                        window::oldest().map(Message::WindowOpened),
                        self.apply_effects(),
                    ])
                }
                window::Event::Resized(size) => {
                    tracing::debug!(width = size.width, height = size.height, "window resized");
                    self.window_size = size;
                    if self.sync_pane_viewports_on_resize() {
                        self.resize_seq += 1;
                        let seq = self.resize_seq;
                        return Task::batch([
                            self.apply_effects(),
                            delayed_task(Duration::from_millis(90), seq, |s| {
                                Message::Timer(super::TimerKind::ResizeSettle, s)
                            }),
                        ]);
                    }
                    self.engine
                        .on_page_map_viewport_resized(self.engine.active_pane().id);
                    self.apply_effects()
                }
                window::Event::Rescaled(factor) => {
                    tracing::debug!(factor, "window rescaled");
                    self.engine.set_scale_factor(factor);
                    self.refresh_themes();
                    self.sync_pane_viewports();
                    self.engine.stage_visible_gpu_tiles(false);
                    self.apply_effects()
                }
                window::Event::CloseRequested => {
                    tracing::info!("window close requested; flushing and exiting");
                    self.engine.shutdown_flush();
                    iced::exit()
                }
                window::Event::Focused => {
                    tracing::debug!("window focused");
                    self.engine.on_window_focus_change(true);
                    Task::none()
                }
                window::Event::Unfocused => {
                    tracing::debug!("window unfocused");
                    self.modifiers = Modifiers::empty();
                    self.engine.on_window_unfocused();
                    self.engine.on_window_focus_change(false);
                    self.clear_hover_on_pointer_left()
                }
                window::Event::FileHovered(_) => {
                    self.file_hovered = true;
                    Task::none()
                }
                window::Event::FilesHoveredLeft => {
                    self.file_hovered = false;
                    Task::none()
                }
                window::Event::FileDropped(path) => {
                    let slot = self.slot_at_cursor();
                    tracing::info!(path = %path.display(), ?slot, "file dropped onto window");
                    self.file_hovered = false;
                    self.engine.open_dropped_file(&path, slot);
                    self.sync_pane_viewports();
                    self.apply_effects()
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
                    tracing::trace!(code, "key released");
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
                    tracing::trace!(?modified_key, ?modifiers, repeat, ?status, "key pressed");
                    self.modifiers = modifiers;
                    // Bare modifier presses must not reach the key router, or they clear
                    // pending counts (5G, 50%), chords (SPC w >), and Visual operators (fA, ya().
                    if matches!(
                        modified_key,
                        keyboard::Key::Named(
                            keyboard::key::Named::Shift
                                | keyboard::key::Named::Control
                                | keyboard::key::Named::Alt
                                | keyboard::key::Named::Super
                                | keyboard::key::Named::Meta
                                | keyboard::key::Named::AltGraph
                                | keyboard::key::Named::CapsLock
                                | keyboard::key::Named::NumLock
                                | keyboard::key::Named::ScrollLock
                        )
                    ) {
                        return Task::none();
                    }
                    // Checked before the Captured early-return: a repeat of the key that just
                    // opened a modal would otherwise land as text in the freshly focused input.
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
                    self.cursor_hidden = self.should_hide_cursor();
                    self.finish_engine_step(prev_font_path)
                }
            },
            iced::Event::Mouse(mouse::Event::CursorMoved { position }) => {
                self.cursor_pos = position;
                self.reveal_cursor_and_arm()
            }
            iced::Event::Mouse(mouse::Event::CursorLeft) => self.clear_hover_on_pointer_left(),
            iced::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                // The viewport captures in-bounds releases, so an Ignored release here means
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
                tracing::trace!(?delta, "global wheel scrolled");
                let cursor_task = self.reveal_cursor_and_arm();
                if self.engine.picker().is_some() {
                    let dy_rows = match delta {
                        mouse::ScrollDelta::Lines { y, .. } => -y,
                        mouse::ScrollDelta::Pixels { y, .. } => -y / 24.0,
                    };
                    self.engine.handle_picker_wheel(dy_rows);
                    self.engine.stage_visible_gpu_tiles(false);
                    return Task::batch([cursor_task, self.apply_effects()]);
                }
                if self.engine.page_map().is_some() {
                    const PAGE_MAP_PIXEL_STEP: f32 = 18.0;
                    let dy_rows = match delta {
                        mouse::ScrollDelta::Lines { y, .. } => {
                            self.page_map_wheel_accum = 0.0;
                            if y > 0.0 {
                                -1
                            } else if y < 0.0 {
                                1
                            } else {
                                0
                            }
                        }
                        mouse::ScrollDelta::Pixels { y, .. } => {
                            self.page_map_wheel_accum += y;
                            let steps = (self.page_map_wheel_accum / PAGE_MAP_PIXEL_STEP).trunc();
                            if steps.abs() >= 1.0 {
                                self.page_map_wheel_accum -= steps * PAGE_MAP_PIXEL_STEP;
                                -(steps as i32)
                            } else {
                                0
                            }
                        }
                    };
                    if dy_rows != 0 {
                        self.engine.handle_page_map_wheel(dy_rows);
                    }
                    return Task::batch([cursor_task, self.apply_effects()]);
                }
                if status == iced::event::Status::Captured {
                    return cursor_task;
                }
                let slot = self.slot_at_cursor();
                let line_height_px = self.engine.config().raw.view.wheel_scroll_px;
                let dy_px = match delta {
                    mouse::ScrollDelta::Lines { y, .. } => -y * line_height_px,
                    mouse::ScrollDelta::Pixels { y, .. } => -y,
                };
                self.engine.handle_global_wheel_scroll(slot, dy_px);
                Task::batch([cursor_task, self.apply_effects()])
            }
            _ => Task::none(),
        }
    }
}
