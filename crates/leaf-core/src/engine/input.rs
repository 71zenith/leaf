use super::*;
use crate::keymap::{LogicalKey, NamedKey, OverlayTier, RawKeyInput, RouteOutcome};

impl AppState {
    /// Route and execute one key press across all surfaces (library
    /// filter editing, active float, picker, submodes, and key trie).
    /// Returns whether the frontend should suppress autorepeat for this
    /// physical key.
    pub fn handle_key_press(&mut self, raw: &RawKeyInput) -> bool {
        self.analytics_on_input();
        let tier = self.overlay_tier();
        if matches!(tier, OverlayTier::None)
            && !self.input_router.ime_preedit_active
            && self.is_library_filter_editing()
            && let Some(suppress) = self.handle_library_filter_key(raw)
        {
            return suppress;
        }
        let outcome = self.route_key_press(raw, tier);
        if matches!(outcome, RouteOutcome::DismissFloatAndRepass) {
            self.close_float();
            let next_outcome = self.route_key_press(raw, OverlayTier::None);
            return self.apply_route_outcome(next_outcome);
        }
        self.apply_route_outcome(outcome)
    }

    /// Returns `Some(suppress_repeat)` when the library filter consumes
    /// the key, or `None` for navigation arrows that fall through.
    fn handle_library_filter_key(&mut self, raw: &RawKeyInput) -> Option<bool> {
        let filter_action = crate::keymap::canonicalize_key(raw).and_then(|tok| {
            self.config
                .raw
                .keymap
                .picker
                .get(&tok)
                .and_then(|v| match v {
                    crate::config::BindingValue::Command(c) => Some(c.clone()),
                    crate::config::BindingValue::Detailed { cmd, .. } => cmd.clone(),
                    crate::config::BindingValue::Chain(_) => None,
                })
                .or_else(|| (tok == "Backspace").then(|| "backspace".to_owned()))
        });
        match filter_action.as_deref() {
            Some("cancel") => {
                self.handle_library_filter_cancel();
                return Some(true);
            }
            Some("confirm") => {
                self.handle_library_filter_submit();
                return Some(true);
            }
            Some("backspace") => {
                self.handle_library_filter_backspace();
                return Some(false);
            }
            Some("delete-word") => {
                self.handle_library_filter_delete_word();
                return Some(false);
            }
            Some("clear-line") => {
                self.handle_library_filter_clear();
                return Some(false);
            }
            _ => {}
        }
        let m = raw.modifiers;
        let plain = !m.control && !m.alt && !m.logo;
        let ctrl_only = m.control && !m.alt && !m.logo;
        match &raw.key {
            LogicalKey::Named(NamedKey::Escape) if plain => {
                self.handle_library_filter_cancel();
                Some(true)
            }
            LogicalKey::Named(NamedKey::Enter) if plain => {
                self.handle_library_filter_submit();
                Some(true)
            }
            LogicalKey::Named(NamedKey::Backspace) if ctrl_only => {
                self.handle_library_filter_delete_word();
                Some(false)
            }
            LogicalKey::Named(NamedKey::Backspace) if plain => {
                self.handle_library_filter_backspace();
                Some(false)
            }
            LogicalKey::Named(NamedKey::Space) if plain => {
                self.handle_library_filter_char(' ');
                Some(false)
            }
            LogicalKey::Character(s) if ctrl_only && s.eq_ignore_ascii_case("u") => {
                self.handle_library_filter_clear();
                Some(false)
            }
            LogicalKey::Character(s) if ctrl_only && s.eq_ignore_ascii_case("w") => {
                self.handle_library_filter_delete_word();
                Some(false)
            }
            LogicalKey::Character(s) if plain => {
                for ch in s.chars() {
                    self.handle_library_filter_char(ch);
                }
                Some(false)
            }
            LogicalKey::Named(NamedKey::Up | NamedKey::Down) => None,
            _ => Some(false),
        }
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
                // Arm autorepeat suppression ONLY when the dispatch
                // changed modal state (picker opened, submode entered,
                // float appeared). Arming every dispatch would kill
                // hold-to-scroll/zoom/step for ordinary motions.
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
                let visual_pending = self.visual.as_ref().is_some_and(|v| {
                    v.yank_pending
                        || v.pending_g
                        || v.pending_find.is_some()
                        || v.pending_obj_around.is_some()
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
                // A focused link-peek float has no scroll state: j/k
                // scrolls the document (and drops the peek) instead of
                // being swallowed for nothing.
                if delta_lines.abs() <= 9
                    && matches!(
                        self.float.as_ref().map(|f| &f.payload),
                        Some(FloatPayload::PdfLinkPeek { .. })
                    )
                {
                    self.close_float();
                    let step =
                        self.active_pane().effective_view().scroll_step_px * delta_lines as f32;
                    self.scroll_pane_by(self.active_slot, 0.0, step);
                    // Skip redundant GPU staging when micro-scrolling within the same
                    // visible page range (avoids per-pixel-event staging churn).
                    self.stage_visible_gpu_tiles(true);
                    return false;
                }
                let cols = self
                    .float
                    .as_ref()
                    .map(|f| self.dict_wrap_cols_for_float(f))
                    .unwrap_or(50);
                if let Some(f) = &mut self.float {
                    f.scroll_by(delta_lines as isize, cols);
                }
                false
            }
            RouteOutcome::FloatEntryStep { delta } => {
                let cols = self
                    .float
                    .as_ref()
                    .map(|f| self.dict_wrap_cols_for_float(f))
                    .unwrap_or(50);
                if let Some(f) = &mut self.float {
                    f.step_entry(delta as isize, cols);
                }
                false
            }
            RouteOutcome::FloatYank => {
                self.handle_float_yank();
                true
            }
            RouteOutcome::FloatJump => {
                let settings_action = match self.float.as_ref().map(|f| &f.payload) {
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
                let settings_action = match self.float.as_ref().map(|f| &f.payload) {
                    Some(FloatPayload::SettingsMenu { selected, rows, .. }) => {
                        if let Some(r) = rows.get(*selected) {
                            // Never trigger navigation rows on h/l so the menu stays open.
                            match r.action {
                                "toc" | "recent" | "commands" | "theme" | "session_stats" => None,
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
            "toc" | "commands" | "recent" | "theme" | "session_stats" | "tts_voice" => {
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
            "crop" => "view.toggle_crop",
            "zen" => "view.toggle_zen",
            "header" => "view.toggle_header",
            "statusline" => "view.toggle_statusline",
            "progress_bar" => "view.toggle_progress_bar",
            "highlight_color" => "highlight.set_color",
            "theme" => "picker.themes",
            "diff" => "diff.toggle",
            "discord" => "discord.toggle",
            "session_pause" => "session.pause",
            "session_stop" => "session.stop",
            "session_eta" => {
                self.config.raw.session.statusline_eta = !self.config.raw.session.statusline_eta;
                self.refresh_settings_menu();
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
            "commands" => "picker.commands",
            "recent" => "picker.buffers",
            _ => "",
        };
        if cmd.is_empty() {
            return;
        }
        let was_stats_card = matches!(
            self.float.as_ref().map(|f| &f.payload),
            Some(FloatPayload::StatsCard { .. })
        );
        self.enqueue_command(CommandInvocation::new(cmd));
        self.process_commands();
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
        self.wheel_accum += dy_rows;
        let steps = self.wheel_accum.trunc();
        if steps != 0.0 {
            self.move_picker_selection(steps as isize);
            self.wheel_accum -= steps;
        }
    }

    /// Dispatch a wheel scroll event over the viewport: picker selection
    /// (accumulated across trackpad micro-events), scrollable float, or
    /// pane scroll / paged row turn.
    pub fn handle_wheel_scroll(&mut self, pane_id: PaneId, dx: f32, dy: f32) {
        if self.picker().is_some() {
            self.handle_picker_wheel(dy);
            return;
        }
        if let Some(f) = &self.float
            && (f.pointer_over_card || (f.tier == FloatTier::Focused && !f.dismiss_on_unhandled()))
        {
            let cols = self.dict_wrap_cols_for_float(f);
            if let Some(f) = &mut self.float {
                if dy > 0.0 {
                    f.scroll_by(1, cols);
                } else if dy < 0.0 {
                    f.scroll_by(-1, cols);
                }
            }
            return;
        }
        if let Some(slot) = self.slot_for_pane_id(pane_id) {
            let view = self.layout.active_pane(slot).effective_view();
            if view.scroll_mode == ScrollMode::Paged {
                if dy > 4.0 {
                    self.turn_row(slot, 1);
                } else if dy < -4.0 {
                    self.turn_row(slot, -1);
                }
            } else {
                self.scroll_pane_by(slot, dx, dy);
            }
            // Skip redundant GPU staging when micro-scrolling within the same
            // visible page range (avoids per-pixel-event staging churn).
            self.stage_visible_gpu_tiles(true);
        }
    }

    /// Dispatch a global wheel scroll event (used by the library pane
    /// when the pointer is outside document viewport widgets).
    pub fn handle_global_wheel_scroll(&mut self, slot: SplitSlot, dy_px: f32) {
        if self.picker().is_some() || self.float.is_some() {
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
        if self.picker.is_some() {
            return;
        }
        if self.mode() == InputMode::Magnify {
            self.zoom_magnify(factor > 1.0);
            return;
        }
        if let Some(FloatPayload::PdfLinkPeek { zoom_h, .. }) =
            self.float.as_mut().map(|f| &mut f.payload)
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
        self.input_router.on_unfocused();
    }

    pub fn on_which_key_timer(&mut self, seq: u64) -> bool {
        self.input_router.resolver.on_which_key_timer(seq)
    }
}
