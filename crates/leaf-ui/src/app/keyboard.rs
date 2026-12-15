use std::time::Duration;

use iced::Task;
use iced::keyboard::{self, Modifiers};
use iced::mouse;
use iced::widget::operation;
use iced::window;

use leaf_core::float::FloatTier;
use leaf_core::keymap::{EscAction, OverlayTier, RouteOutcome};
use leaf_core::pane::{SplitLayout, SplitSlot};
use leaf_core::{InputMode, NotifySeverity};

use crate::input::{physical_key_to_code, to_raw_key_input};
use crate::widgets::picker::{PICKER_INPUT_ID, PickerControlKey, match_picker_control_key};

use super::timers::async_sleep;
use super::{LeafApp, Message};

impl LeafApp {
    pub(super) fn handle_settings_action(&mut self, action: &'static str) -> Task<Message> {
        match action {
            "toc" | "commands" | "recent" => {
                self.engine.close_float();
            }
            _ => {}
        }
        let cmd = match action {
            "zoom_cycle" => "view.cycle_zoom",
            "shader" => "view.toggle_shader",
            "spread" => "view.toggle_spread",
            "direction" => "view.toggle_direction",
            "scroll_mode" => "view.toggle_scroll_mode",
            "smooth" => "view.toggle_smooth_scroll",
            "zen" => "view.toggle_zen",
            "toc" => "picker.toc",
            "commands" => "picker.commands",
            "recent" => "picker.recent",
            _ => "",
        };
        if cmd.is_empty() {
            return Task::none();
        }
        self.engine
            .enqueue_command(leaf_core::command::CommandInvocation::new(cmd));
        let task = self.process_engine_commands();
        self.engine.refresh_settings_menu();
        task
    }

    pub(super) fn handle_picker_control(&mut self, ctrl: PickerControlKey) -> Task<Message> {
        match ctrl {
            PickerControlKey::Esc => {
                self.engine.close_picker_and_restore();
                Task::none()
            }
            PickerControlKey::Enter { secondary } => {
                let effects = self.engine.commit_picker(secondary);
                let mut task = self.apply_effects(effects);
                // Commit may have opened a fresh picker (e.g. M-x ->
                // picker.ex): focus its input like the dispatch path.
                if self.engine.picker().is_some() {
                    task = Task::batch([task, operation::focus(PICKER_INPUT_ID)]);
                }
                task
            }
            PickerControlKey::Tab | PickerControlKey::Down => {
                self.engine.move_picker_selection(1);
                Task::none()
            }
            PickerControlKey::Up => {
                self.engine.move_picker_selection(-1);
                Task::none()
            }
            PickerControlKey::ClearLine => {
                self.engine.picker_clear_query();
                let effs = self.engine.drain_pending_effects();
                self.apply_effects(effs)
            }
            PickerControlKey::DeleteWord => {
                self.engine.picker_delete_word();
                let effs = self.engine.drain_pending_effects();
                self.apply_effects(effs)
            }
        }
    }

    pub(super) fn current_overlay_tier(&self) -> OverlayTier {
        if self.engine.picker().is_some() {
            OverlayTier::ModalPicker
        } else if self.engine.mode() == InputMode::RegionSelect {
            OverlayTier::ModalRegionSelect
        } else if let Some(f) = &self.engine.float()
            && (f.tier == FloatTier::Tier3Focused
                || (matches!(f.payload, leaf_core::float::FloatPayload::Dictionary { .. })
                    && f.pointer_over_card))
        {
            OverlayTier::FocusedFloat {
                dismiss_on_unhandled: f.dismiss_on_unhandled(),
            }
        } else {
            OverlayTier::None
        }
    }

    pub(super) fn spawn_hover_grace_timer(&self, seq: u64) -> Task<Message> {
        let delay = self.engine.config().raw.general.hover_grace_ms;
        Task::perform(
            async move {
                async_sleep(Duration::from_millis(delay)).await;
                seq
            },
            Message::HoverGraceTimer,
        )
    }

    /// Pointer left the window (or window lost focus): clear hover state and
    /// start the Tier-1 hover grace timer, mirroring the engine's
    /// move-off-link path (`on_pane_pointer_moved` with no link).
    pub(super) fn clear_hover_on_pointer_left(&mut self) -> Task<Message> {
        self.engine.clear_hovered_link();
        if let Some(f) = self.engine.float_mut()
            && f.tier == FloatTier::Tier1Hover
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
        if self.engine.picker().is_some()
            && !self.engine.input_router_mut().ime_preedit_active
            && let iced::Event::Keyboard(keyboard::Event::KeyPressed {
                modified_key,
                modifiers,
                ..
            }) = &ev
            && let Some(ctrl) = match_picker_control_key(
                modified_key,
                *modifiers,
                &self.engine.config().raw.keymap.picker,
            )
        {
            if status == iced::event::Status::Ignored {
                return self.handle_picker_control(ctrl);
            }
            return Task::none();
        }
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
            iced::Event::Window(wev) => match wev {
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
                        return Task::perform(
                            async move {
                                async_sleep(Duration::from_millis(90)).await;
                                seq
                            },
                            Message::ResizeSettle,
                        );
                    }
                    Task::none()
                }
                window::Event::Rescaled(factor) => {
                    let evictions = self.engine.set_scale_factor(factor);
                    self.refresh_cached_themes();
                    self.push_gpu_evictions(evictions);
                    Task::none()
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
                    match self.engine.open_path_async_in_slot(&path, slot) {
                        Ok(Some(_)) => {
                            self.sync_pane_viewports();
                            self.stage_missing_gpu_tiles();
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
                            return self.apply_effects(Vec::new());
                        }
                    }
                    Task::none()
                }
                _ => Task::none(),
            },
            iced::Event::Keyboard(kev) => match kev {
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
                    self.engine.analytics_on_input();
                    let tier = self.current_overlay_tier();
                    if matches!(tier, OverlayTier::None)
                        && !self.engine.input_router_mut().ime_preedit_active
                        && self.engine.is_library_filter_editing()
                    {
                        // Configured filter bindings ([keymap.filter])
                        // first; unmapped keys keep built-in behavior.
                        let raw = to_raw_key_input(
                            &modified_key,
                            modifiers,
                            physical_key_to_code(&physical_key),
                            repeat,
                        );
                        let filter_action = leaf_core::keymap::canonicalize_key(&raw)
                            .and_then(|tok| self.engine.config().raw.keymap.filter.get(&tok))
                            .and_then(|v| match v {
                                leaf_core::config::BindingValue::Command(c) => Some(c.clone()),
                                leaf_core::config::BindingValue::Detailed { cmd, .. } => {
                                    cmd.clone()
                                }
                                leaf_core::config::BindingValue::Chain(_) => None,
                            });
                        match filter_action.as_deref() {
                            Some("cancel") => {
                                if let Some(code) = physical_key_to_code(&physical_key) {
                                    self.engine
                                        .input_router_mut()
                                        .release_guard
                                        .suppress_on_transition([code]);
                                }
                                self.engine.handle_library_filter_cancel();
                                return Task::none();
                            }
                            Some("confirm") => {
                                if let Some(code) = physical_key_to_code(&physical_key) {
                                    self.engine
                                        .input_router_mut()
                                        .release_guard
                                        .suppress_on_transition([code]);
                                }
                                self.engine.handle_library_filter_submit();
                                return Task::none();
                            }
                            Some("backspace") => {
                                self.engine.handle_library_filter_backspace();
                                return Task::none();
                            }
                            Some("delete-word") => {
                                self.engine.handle_library_filter_delete_word();
                                return Task::none();
                            }
                            Some("clear-line") => {
                                self.engine.handle_library_filter_clear();
                                return Task::none();
                            }
                            _ => {}
                        }
                        let plain = !modifiers.control() && !modifiers.alt() && !modifiers.logo();
                        match &modified_key {
                            keyboard::Key::Named(keyboard::key::Named::Escape) if plain => {
                                if let Some(code) = physical_key_to_code(&physical_key) {
                                    self.engine
                                        .input_router_mut()
                                        .release_guard
                                        .suppress_on_transition([code]);
                                }
                                self.engine.handle_library_filter_cancel();
                                return Task::none();
                            }
                            keyboard::Key::Named(keyboard::key::Named::Enter) if plain => {
                                if let Some(code) = physical_key_to_code(&physical_key) {
                                    self.engine
                                        .input_router_mut()
                                        .release_guard
                                        .suppress_on_transition([code]);
                                }
                                self.engine.handle_library_filter_submit();
                                return Task::none();
                            }
                            keyboard::Key::Named(keyboard::key::Named::Backspace)
                                if modifiers.control() && !modifiers.alt() && !modifiers.logo() =>
                            {
                                self.engine.handle_library_filter_delete_word();
                                return Task::none();
                            }
                            keyboard::Key::Named(keyboard::key::Named::Backspace) if plain => {
                                self.engine.handle_library_filter_backspace();
                                return Task::none();
                            }
                            keyboard::Key::Named(keyboard::key::Named::Space) if plain => {
                                self.engine.handle_library_filter_char(' ');
                                return Task::none();
                            }
                            keyboard::Key::Character(s)
                                if modifiers.control()
                                    && !modifiers.alt()
                                    && !modifiers.logo()
                                    && s.eq_ignore_ascii_case("u") =>
                            {
                                self.engine.handle_library_filter_clear();
                                return Task::none();
                            }
                            keyboard::Key::Character(s)
                                if modifiers.control()
                                    && !modifiers.alt()
                                    && !modifiers.logo()
                                    && s.eq_ignore_ascii_case("w") =>
                            {
                                self.engine.handle_library_filter_delete_word();
                                return Task::none();
                            }
                            keyboard::Key::Character(s)
                                if !modifiers.control()
                                    && !modifiers.alt()
                                    && !modifiers.logo() =>
                            {
                                for ch in s.chars() {
                                    self.engine.handle_library_filter_char(ch);
                                }
                                return Task::none();
                            }
                            // While editing, keys are ours: swallow
                            // everything except list navigation arrows,
                            // which fall through to the library trie.
                            _ => {
                                if !matches!(
                                    &modified_key,
                                    keyboard::Key::Named(
                                        keyboard::key::Named::ArrowUp
                                            | keyboard::key::Named::ArrowDown
                                    )
                                ) {
                                    return Task::none();
                                }
                            }
                        }
                    }
                    let raw = to_raw_key_input(
                        &modified_key,
                        modifiers,
                        physical_key_to_code(&physical_key),
                        repeat,
                    );
                    let outcome = self.engine.route_key_press(&raw, tier);
                    if matches!(outcome, RouteOutcome::DismissFloatAndRepass) {
                        self.engine.close_float();
                        let next_outcome = self.engine.route_key_press(&raw, OverlayTier::None);
                        return self.handle_route_outcome(next_outcome, raw.physical_code);
                    }
                    self.handle_route_outcome(outcome, raw.physical_code)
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
                if self.engine.picker().is_some() || status != iced::event::Status::Ignored {
                    return Task::none();
                }
                let in_region = self.engine.mode() == InputMode::RegionSelect
                    && self
                        .engine
                        .region_select_state()
                        .as_ref()
                        .is_some_and(|r| r.start_pos.is_some());
                let sel_buffer = self
                    .engine
                    .selection()
                    .as_ref()
                    .filter(|s| s.is_dragging)
                    .map(|s| s.version.buffer_id);
                let visual_drag = self.engine.mode() == InputMode::Visual
                    && self.engine.has_pointer_drag_origin();
                if !in_region && sel_buffer.is_none() && !visual_drag {
                    return Task::none();
                }
                let pane_id = if in_region {
                    self.engine
                        .region_select_state()
                        .as_ref()
                        .map(|r| r.pane_id)
                } else if visual_drag && sel_buffer.is_none() {
                    Some(self.engine.active_pane().id)
                } else if let Some(bid) = sel_buffer {
                    self.engine
                        .layout()
                        .iter()
                        .iter()
                        .find(|p| p.buffer_id == Some(bid))
                        .map(|p| p.id)
                        .or(Some(self.engine.active_pane().id))
                } else {
                    None
                };
                let Some(pane_id) = pane_id else {
                    return Task::none();
                };
                let Some(slot) = self.slot_for_pane(pane_id) else {
                    return Task::none();
                };
                let content = self.content_bounds();
                let ui = self.ui_theme();
                let strip_h = if self.engine.zen_mode() {
                    0.0
                } else {
                    ui.progress_bar_height()
                };
                let avail_w = content.width.max(2.0);
                let (pane_w, x_off) = match &self.engine.layout() {
                    SplitLayout::Single(_) => (content.width, 0.0),
                    SplitLayout::Dual { ratio, .. } => {
                        let (w1, w2) = Self::split_pane_widths(avail_w, *ratio);
                        match slot {
                            SplitSlot::Primary => (w1, 0.0),
                            SplitSlot::Secondary => (w2, w1),
                        }
                    }
                };
                let pane_h = (content.height - strip_h).max(1.0);
                let pos = (
                    (self.cursor_pos.x - content.x - x_off).clamp(0.0, pane_w.max(1.0)),
                    (self.cursor_pos.y - content.y - strip_h).clamp(0.0, pane_h),
                );
                let effs = self.engine.on_pane_pointer_up(pane_id, pos);
                self.apply_effects(effs)
            }
            iced::Event::Mouse(mouse::Event::WheelScrolled { delta }) => {
                if self.engine.picker().is_some() || self.engine.float().is_some() {
                    return Task::none();
                }
                let slot = self.slot_at_cursor();
                let pane_id = self.engine.layout().active_pane(slot).id;
                if self.engine.layout().active_pane(slot).is_library() {
                    let line_px = self.engine.config().raw.view.wheel_scroll_px;
                    let dy_px = match delta {
                        mouse::ScrollDelta::Lines { y, .. } => -y * line_px,
                        mouse::ScrollDelta::Pixels { y, .. } => -y,
                    };
                    let (vw, vh) = self.engine.layout().active_pane(slot).last_viewport;
                    if let Some(lib) = self.engine.layout_mut().active_pane_mut(slot).library_mut()
                    {
                        lib.scroll_by_wheel(dy_px, vw, vh);
                    }
                    self.engine.request_visible_covers_for_pane_id(pane_id);
                }
                Task::none()
            }
            _ => Task::none(),
        }
    }

    pub(super) fn handle_route_outcome(
        &mut self,
        outcome: RouteOutcome,
        physical_code: Option<u32>,
    ) -> Task<Message> {
        match outcome {
            RouteOutcome::ConsumedPending {
                start_which_key_seq: Some(seq),
            } => {
                let delay = self.engine.config().raw.general.which_key_delay_ms;
                Task::perform(
                    async move {
                        async_sleep(Duration::from_millis(delay)).await;
                        seq
                    },
                    Message::WhichKeyTimer,
                )
            }
            RouteOutcome::DispatchCommands { commands, count } => {
                let modal_before = (
                    self.engine.picker().is_some(),
                    self.engine.mode(),
                    self.engine.float().is_some(),
                );
                for (i, mut inv) in commands.into_iter().enumerate() {
                    if i == 0 && inv.count.is_none() {
                        inv.count = count;
                    }
                    self.engine.enqueue_command(inv);
                }
                let task = self.process_engine_commands();
                // Arm autorepeat suppression ONLY when the dispatch
                // changed modal state (picker opened, submode entered,
                // float appeared). Arming every dispatch would kill
                // hold-to-scroll/zoom/step for ordinary motions.
                let modal_after = (
                    self.engine.picker().is_some(),
                    self.engine.mode(),
                    self.engine.float().is_some(),
                );
                if modal_before != modal_after
                    && let Some(code) = physical_code
                {
                    self.engine
                        .input_router_mut()
                        .release_guard
                        .suppress_on_transition([code]);
                }
                task
            }
            RouteOutcome::Esc(action) => {
                if let Some(code) = physical_code {
                    self.engine
                        .input_router_mut()
                        .release_guard
                        .suppress_on_transition([code]);
                }
                match action {
                    EscAction::ClosePickerAndRestore => {
                        self.engine.close_picker_and_restore();
                        Task::none()
                    }
                    EscAction::CloseFocusedFloat => {
                        self.engine.close_float();
                        Task::none()
                    }
                    EscAction::ExitSubmodeToNormal => {
                        self.engine.exit_submode_to_base();
                        Task::none()
                    }
                    EscAction::ClearSearchOrSelection => {
                        if self
                            .engine
                            .float()
                            .is_some_and(|f| f.tier == FloatTier::Tier3Focused)
                        {
                            self.engine.close_float();
                        } else {
                            self.engine.clear_search_and_selection();
                        }
                        Task::none()
                    }
                    EscAction::NoOp => {
                        if self
                            .engine
                            .float()
                            .is_some_and(|f| f.tier == FloatTier::Tier3Focused)
                        {
                            self.engine.close_float();
                        }
                        Task::none()
                    }
                    EscAction::CancelPendingChord => Task::none(),
                }
            }
            RouteOutcome::LinkHintBackspace => {
                self.engine.on_link_hint_backspace();
                Task::none()
            }
            RouteOutcome::VisualKey(token) => {
                // Arm autorepeat suppression when this press can be
                // satisfied/cancelled by its own repeats (toggles and
                // pending operators/find/g/object) or re-fires K.
                let visual_pending = self.engine.visual().as_ref().is_some_and(|v| {
                    v.yank_pending
                        || v.pending_g
                        || v.pending_find.is_some()
                        || v.pending_obj_around.is_some()
                });
                if (visual_pending || matches!(token.as_str(), "v" | "V" | "K"))
                    && let Some(code) = physical_code
                {
                    self.engine
                        .input_router_mut()
                        .release_guard
                        .suppress_on_transition([code]);
                }
                let mut effs = Vec::new();
                self.engine.on_visual_key(&token, &mut effs);
                self.apply_effects(effs)
            }
            RouteOutcome::LinkHintChar(ch) => {
                // First press exits hint mode; arm suppression so its
                // repeats don't execute as Normal-mode keys.
                if let Some(code) = physical_code {
                    self.engine
                        .input_router_mut()
                        .release_guard
                        .suppress_on_transition([code]);
                }
                let effs = self.engine.on_link_hint_char(ch);
                self.apply_effects(effs)
            }
            RouteOutcome::MarkRegisterKey(ch) => {
                if let Some(code) = physical_code {
                    self.engine
                        .input_router_mut()
                        .release_guard
                        .suppress_on_transition([code]);
                }
                let effs = self.engine.on_mark_register_key(ch);
                self.apply_effects(effs)
            }
            RouteOutcome::FloatScroll { delta_lines } => {
                // A focused link-peek float has no scroll state: j/k
                // scrolls the document (and drops the peek) instead of
                // being swallowed for nothing.
                if delta_lines.abs() <= 9
                    && matches!(
                        self.engine.float().map(|f| &f.payload),
                        Some(leaf_core::float::FloatPayload::PdfLinkPeek { .. })
                    )
                {
                    self.engine.close_float();
                    let step = self.engine.active_pane().effective_view().scroll_step_px
                        * delta_lines as f32;
                    self.engine
                        .scroll_pane_by(self.engine.active_slot(), 0.0, step);
                    self.stage_missing_gpu_tiles();
                    return self.apply_effects(Vec::new());
                }
                let cols = self
                    .engine
                    .float()
                    .as_ref()
                    .map(|f| self.engine.dict_wrap_cols_for_float(f))
                    .unwrap_or(50);
                if let Some(f) = self.engine.float_mut() {
                    f.scroll_by(delta_lines as isize, cols);
                }
                Task::none()
            }
            RouteOutcome::FloatEntryStep { delta } => {
                let cols = self
                    .engine
                    .float()
                    .as_ref()
                    .map(|f| self.engine.dict_wrap_cols_for_float(f))
                    .unwrap_or(50);
                if let Some(f) = self.engine.float_mut() {
                    f.step_entry(delta as isize, cols);
                }
                Task::none()
            }
            RouteOutcome::FloatYank => {
                if let Some(code) = physical_code {
                    self.engine
                        .input_router_mut()
                        .release_guard
                        .suppress_on_transition([code]);
                }
                let mut effs = Vec::new();
                self.engine.handle_float_yank(&mut effs);
                self.apply_effects(effs)
            }
            RouteOutcome::FloatJump => {
                let settings_selected = match self.engine.float().map(|f| &f.payload) {
                    Some(leaf_core::float::FloatPayload::SettingsMenu { selected, .. }) => {
                        Some(*selected)
                    }
                    _ => None,
                };
                if let Some(selected) = settings_selected {
                    // Entity actions (toggles, cycles) must not repeat
                    // while Enter is held.
                    if let Some(code) = physical_code {
                        self.engine
                            .input_router_mut()
                            .release_guard
                            .suppress_on_transition([code]);
                    }
                    let action = leaf_core::float::SETTINGS_MENU_ACTIONS
                        .get(selected)
                        .copied()
                        .unwrap_or("shader");
                    return self.handle_settings_action(action);
                }
                if let Some(code) = physical_code {
                    self.engine
                        .input_router_mut()
                        .release_guard
                        .suppress_on_transition([code]);
                }
                self.engine.handle_float_jump();
                self.apply_effects(Vec::new())
            }
            RouteOutcome::Ignored => {
                if self.engine.mode() == leaf_core::InputMode::Visual {
                    self.engine.clear_visual_pendings();
                }
                Task::none()
            }
            _ => Task::none(),
        }
    }
}
