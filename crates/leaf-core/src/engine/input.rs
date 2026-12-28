use super::*;
use crate::keymap::{OverlayTier, RawKeyInput, RouteOutcome};

impl AppState {
    /// Route and execute one key press across all surfaces; returns whether the
    /// frontend should suppress autorepeat for this physical key.
    pub fn handle_key_press(&mut self, raw: &RawKeyInput) -> bool {
        self.analytics_on_input();
        let tier = self.overlay_tier();
        let outcome = self.route_key_press(raw, tier);
        if matches!(outcome, RouteOutcome::DismissFloatAndRepass) {
            self.close_float();
            let next_outcome = self.route_key_press(raw, OverlayTier::None);
            return self.apply_route_outcome(next_outcome);
        }
        self.apply_route_outcome(outcome)
    }

    fn apply_route_outcome(&mut self, outcome: RouteOutcome) -> bool {
        match outcome {
            RouteOutcome::ConsumedPending {
                start_which_key_seq: Some(seq),
            } => {
                self.pending_effects.push(EngineEffect::StartWhichKeyTimer {
                    seq,
                    delay_ms: self.config.raw.general.which_key_delay_ms,
                });
                false
            }
            RouteOutcome::DispatchCommands { commands, count } => {
                let modal_before = (self.picker().is_some(), self.mode(), self.float().is_some());
                for (i, mut inv) in commands.into_iter().enumerate() {
                    if i == 0 && inv.count.is_none() {
                        inv.count = count;
                    }
                    self.enqueue_command(inv);
                }
                self.process_commands();
                self.stage_visible_gpu_tiles(false);
                // Arm autorepeat suppression only when dispatch changed modal state
                // (picker, submode, float): arming always would kill hold-to-scroll.
                let modal_after = (self.picker().is_some(), self.mode(), self.float().is_some());
                modal_before != modal_after
            }
            RouteOutcome::Esc => {
                self.escape();
                true
            }
            RouteOutcome::LinkHintBackspace => {
                self.on_link_hint_backspace();
                false
            }
            RouteOutcome::VisualKey(token) => {
                let visual_pending = self.sel_vis.visual.as_ref().is_some_and(|v| {
                    v.yank_pending
                        || v.pending_g
                        || v.pending_find.is_some()
                        || v.pending_obj_around.is_some()
                        || v.pending_mark.is_some()
                });
                let suppress = visual_pending || matches!(token.as_str(), "v" | "V" | "K");
                self.on_visual_key(&token);
                suppress
            }
            RouteOutcome::LinkHintChar(ch) => {
                self.on_link_hint_char(ch);
                true
            }
            RouteOutcome::MarkRegisterKey(ch) => {
                self.on_mark_register_key(ch);
                true
            }
            RouteOutcome::FloatScroll { delta_lines } => {
                // A focused link-peek float has no scroll state: j/k scrolls the
                // document (and drops the peek) instead of being swallowed.
                if delta_lines.abs() <= 9
                    && matches!(
                        self.overlays.float.as_ref().map(|f| &f.payload),
                        Some(FloatPayload::PdfLinkPeek { .. })
                    )
                {
                    self.close_float();
                    let step =
                        self.active_pane().effective_view().scroll_step_px * delta_lines as f32;
                    self.scroll_pane_by(self.active_slot, 0.0, step);
                    // Skip GPU staging while micro-scrolling within the same visible page range.
                    self.stage_visible_gpu_tiles(true);
                    return false;
                }
                let cols = self
                    .overlays
                    .float
                    .as_ref()
                    .map(|f| self.dict_wrap_cols_for_float(f))
                    .unwrap_or(50);
                if let Some(f) = &mut self.overlays.float {
                    f.scroll_by(delta_lines as isize, cols);
                }
                false
            }
            RouteOutcome::FloatEntryStep { delta } => {
                let cols = self
                    .overlays
                    .float
                    .as_ref()
                    .map(|f| self.dict_wrap_cols_for_float(f))
                    .unwrap_or(50);
                if let Some(f) = &mut self.overlays.float {
                    f.step_entry(delta as isize, cols);
                }
                false
            }
            RouteOutcome::FloatYank => {
                self.handle_float_yank();
                true
            }
            RouteOutcome::FloatJump => {
                let settings_action = match self.overlays.float.as_ref().map(|f| &f.payload) {
                    Some(FloatPayload::SettingsMenu { selected, rows, .. }) => {
                        if let Some(r) = rows.get(*selected) {
                            Some(r.action)
                        } else if *selected == rows.len() {
                            Some("tts_toggle")
                        } else if *selected == rows.len() + 1 {
                            Some("tts_speed_up")
                        } else if *selected == rows.len() + 2 {
                            Some("tts_volume_up")
                        } else {
                            None
                        }
                    }
                    _ => None,
                };
                if let Some(action) = settings_action {
                    self.handle_settings_action(action);
                    return true;
                }
                self.handle_float_jump();
                true
            }
            RouteOutcome::FloatSideStep { delta } => {
                let settings_action = match self.overlays.float.as_ref().map(|f| &f.payload) {
                    Some(FloatPayload::SettingsMenu { selected, rows, .. }) => {
                        if let Some(r) = rows.get(*selected) {
                            // Never trigger navigation rows on h/l so the menu stays open.
                            match r.action {
                                "toc" | "page_map" | "recent" | "commands" | "theme"
                                | "session_stats" => None,
                                act => Some(act),
                            }
                        } else if *selected == rows.len() {
                            Some(if delta < 0 { "tts_prev" } else { "tts_next" })
                        } else if *selected == rows.len() + 1 {
                            Some(if delta < 0 {
                                "tts_speed_down"
                            } else {
                                "tts_speed_up"
                            })
                        } else if *selected == rows.len() + 2 {
                            Some(if delta < 0 {
                                "tts_volume_down"
                            } else {
                                "tts_volume_up"
                            })
                        } else {
                            None
                        }
                    }
                    _ => None,
                };
                if let Some(action) = settings_action {
                    self.handle_settings_action(action);
                }
                false
            }
            RouteOutcome::Ignored => {
                if self.mode() == InputMode::Visual {
                    self.clear_visual_pendings();
                }
                false
            }
            _ => false,
        }
    }

    pub fn handle_settings_action(&mut self, action: &'static str) {
        match action {
            "toc" | "page_map" | "commands" | "recent" | "theme" | "session_stats"
            | "tts_voice" => {
                self.close_float();
            }
            _ => {}
        }
        let cmd = match action {
            "zoom_cycle" => "view.cycle_zoom",
            "shader" => "view.toggle_shader",
            "preserve_images" => "view.toggle_preserve_images",
            "spread" => "view.toggle_spread",
            "spread_offset" => "view.toggle_spread_offset",
            "direction" => "view.toggle_direction",
            "scroll_mode" => "view.toggle_scroll_mode",
            "smooth" => "view.toggle_smooth_scroll",
            "auto_scroll" => "view.toggle_auto_scroll",
            "crop" => "view.toggle_crop",
            "zen" => "view.toggle_zen",
            "highlight_color" => "highlight.set_color",
            "theme" => "picker.themes",
            "discord" => "discord.toggle",
            "session_pause" => "session.pause",
            "session_stop" => {
                self.session_stop();
                self.session_show_stats();
                return;
            }
            "session_start_25" => {
                self.session_start(Some(25));
                self.session_show_stats();
                return;
            }
            "session_start_50" => {
                self.session_start(Some(50));
                self.session_show_stats();
                return;
            }
            "session_stats" => "session.stats",
            "tts_toggle" => "tts.toggle",
            "tts_stop" => "tts.stop",
            "tts_voice" => "tts.voice",
            "tts_download" => "tts.download",
            "tts_prev" => "tts.prev",
            "tts_next" => "tts.next",
            "tts_speed_down" => "tts.speed_down",
            "tts_speed_up" | "tts_speed" => "tts.speed_up",
            "tts_volume_down" => "tts.volume_down",
            "tts_volume_up" => "tts.volume_up",
            "toc" => "picker.toc",
            "page_map" => "view.page_map",
            "commands" => "picker.commands",
            "recent" => "picker.buffers",
            _ => "",
        };
        if cmd.is_empty() {
            tracing::warn!(action, "unknown settings menu action");
            return;
        }
        tracing::debug!(action, cmd, "executing settings menu action");
        let was_stats_card = matches!(
            self.overlays.float.as_ref().map(|f| &f.payload),
            Some(FloatPayload::StatsCard { .. })
        );
        // Suppress routine Info/Ok toasts while adjusting directly inside Quick Settings.
        let prev_suppress = self.flags.suppress_info_toasts;
        self.flags.suppress_info_toasts = true;
        self.enqueue_command(CommandInvocation::new(cmd));
        self.process_commands();
        self.flags.suppress_info_toasts = prev_suppress;
        self.refresh_settings_menu();
        if was_stats_card && matches!(action, "session_pause" | "session_stop") {
            self.session_show_stats();
        }
        self.stage_visible_gpu_tiles(false);
    }

    /// Scroll the open picker by fractional row steps (1.0 = one row down).
    pub fn handle_picker_wheel(&mut self, dy_rows: f32) {
        if self.picker().is_none() {
            return;
        }
        self.pointer.wheel_accum += dy_rows;
        let steps = self.pointer.wheel_accum.trunc();
        if steps != 0.0 {
            self.move_picker_selection(steps as isize);
            self.pointer.wheel_accum -= steps;
        }
    }

    /// Dispatch a wheel scroll over the viewport: picker selection (accumulated
    /// across trackpad micro-events), scrollable float, or pane scroll/turn.
    pub fn handle_wheel_scroll(&mut self, pane_id: PaneId, dx: f32, dy: f32) {
        if self.picker().is_some() {
            self.handle_picker_wheel(dy);
            return;
        }
        if self.try_scroll_float(dy) {
            return;
        }
        if let Some(slot) = self.slot_for_pane_id(pane_id) {
            let view = self.layout.active_pane(slot).effective_view();
            if view.scroll_mode == ScrollMode::Paged {
                if dy > 4.0 {
                    self.scroll_or_turn_vertical(slot, dy, 1);
                } else if dy < -4.0 {
                    self.scroll_or_turn_vertical(slot, dy, -1);
                } else if dx.abs() > 0.5 {
                    self.scroll_pane_by(slot, dx, 0.0);
                }
            } else {
                self.scroll_pane_by(slot, dx, dy);
            }
            // Skip GPU staging while micro-scrolling within the same visible page range.
            self.stage_visible_gpu_tiles(true);
        }
    }

    fn try_scroll_float(&mut self, dy: f32) -> bool {
        if let Some(f) = &self.overlays.float
            && (f.pointer_over_card || (f.tier == FloatTier::Focused && !f.dismiss_on_unhandled()))
        {
            let cols = self.dict_wrap_cols_for_float(f);
            if let Some(f) = &mut self.overlays.float {
                if dy > 0.0 {
                    f.scroll_by(1, cols);
                } else if dy < 0.0 {
                    f.scroll_by(-1, cols);
                }
            }
            return true;
        }
        false
    }

    /// Dispatch a global wheel scroll (library pane, pointer outside document
    /// viewport widgets).
    pub fn handle_global_wheel_scroll(&mut self, slot: SplitSlot, dy_px: f32) {
        if self.picker().is_some() {
            return;
        }
        if self.try_scroll_float(dy_px) {
            return;
        }
        if self.overlays.float.is_some() {
            return;
        }
        let pane_id = self.layout.active_pane(slot).id;
        if self.layout.active_pane(slot).is_library() {
            let (viewport_width, viewport_height) = self.layout.active_pane(slot).last_viewport;
            if let Some(library) = self.layout.active_pane_mut(slot).library_mut() {
                library.scroll_by_wheel(dy_px, viewport_width, viewport_height);
            }
            self.request_visible_covers_for_pane_id(pane_id);
        }
    }

    /// Handle wheel zoom across picker, magnify lens, and document zoom.
    pub fn handle_wheel_zoom(&mut self, pane_id: PaneId, factor: f32, cursor_pane_pos: (f32, f32)) {
        if self.overlays.picker.is_some() {
            return;
        }
        if self.mode() == InputMode::Magnify {
            self.zoom_magnify(factor > 1.0);
            return;
        }
        if let Some(FloatPayload::PdfLinkPeek { zoom_h, .. }) =
            self.overlays.float.as_mut().map(|f| &mut f.payload)
            && factor.is_finite()
            && factor > 0.0
        {
            *zoom_h = (*zoom_h / factor).clamp(0.08, 0.65);
            return;
        }
        if let Some(slot) = self.slot_for_pane_id(pane_id) {
            self.step_zoom(slot, factor, Some(cursor_pane_pos));
            self.stage_visible_gpu_tiles(false);
        }
    }

    pub fn on_window_unfocused(&mut self) {
        self.cmd.input_router.on_unfocused();
    }

    pub fn on_which_key_timer(&mut self, seq: u64) -> bool {
        self.cmd.input_router.resolver.on_which_key_timer(seq)
    }
}
