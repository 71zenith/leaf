use super::*;

impl AppState {
    pub fn enqueue_command(&mut self, inv: CommandInvocation) {
        self.command_queue.push(inv);
    }

    pub fn drain_pending_effects(&mut self) -> Vec<EngineEffect> {
        std::mem::take(&mut self.pending_effects)
    }

    pub fn process_commands(&mut self) -> Vec<EngineEffect> {
        let mut effects = std::mem::take(&mut self.pending_effects);
        let mut processed = 0usize;

        while let Some(inv) = self.command_queue.pop_capped(processed) {
            processed += 1;
            self.execute_command(inv, &mut effects);
        }

        effects.append(&mut self.pending_effects);
        let evictions = self.tiles.take_evictions();
        if !evictions.is_empty() {
            effects.push(EngineEffect::TileEvicted(evictions));
        }
        effects
    }

    pub(super) fn execute_command(
        &mut self,
        inv: CommandInvocation,
        effects: &mut Vec<EngineEffect>,
    ) {
        let count = inv.count;
        match inv.name.as_str() {
            "app.quit" => {
                effects.push(EngineEffect::Quit);
            }
            "app.version" => {
                let text = format!(
                    "leaf {}\nmupdf 1.27.2 (mupdf crate 0.8.0)\niced 0.15-dev (git 1778a67) · wgpu 30\nlinux · rust reader for PDF / EPUB / CBZ",
                    env!("CARGO_PKG_VERSION")
                );
                let pane = self.active_pane();
                let (vw, vh) = pane.last_viewport;
                let lines: Vec<String> = text.lines().map(str::to_owned).collect();
                self.float = Some(FloatSurfaceState {
                    pane_id: pane.id,
                    tier: FloatTier::Tier3Focused,
                    anchor_pane_rect: [
                        ((vw - 420.0).max(16.0)) * 0.5,
                        (vh * 0.35).max(16.0),
                        420.0,
                        0.0,
                    ],
                    preferred_w: 420.0,
                    preferred_h: 140.0,
                    hover_seq: self.hover_grace_seq,
                    pointer_over_link: false,
                    pointer_over_card: false,
                    payload: FloatPayload::PipeOutput {
                        title: "leaf version".to_owned(),
                        source_page: pane.active_page,
                        lines: lines.clone(),
                        scroll_line: 0,
                        full_text: text,
                    },
                });
            }
            "file.open_dialog" => {
                effects.push(EngineEffect::OpenFileDialog);
            }
            "file.open" => {
                if let Some(path_str) = inv.args.first() {
                    let path = Path::new(path_str);
                    let res = if DocFormat::detect(path).ok() == Some(DocFormat::Epub) {
                        self.open_path_async_in_slot(path, self.active_slot)
                            .map(|_| ())
                    } else {
                        self.open_path_in_active_pane(path).map(|_| ())
                    };
                    if let Err(err) = res {
                        let t =
                            self.push_toast(NotifySeverity::Error, "Open failed", err.to_string());
                        effects.push(EngineEffect::Toast(t));
                    }
                } else {
                    effects.push(EngineEffect::OpenFileDialog);
                }
            }
            "config.reload" => match self.reload_config() {
                Ok(()) => {
                    let t = self.push_toast(
                        NotifySeverity::Ok,
                        "Config reloaded",
                        "Preserved live WindowOverrides",
                    );
                    effects.push(EngineEffect::Toast(t));
                }
                Err(err) => {
                    let t = self.push_toast(NotifySeverity::Error, "Config reload failed", err);
                    effects.push(EngineEffect::Toast(t));
                }
            },
            "picker.commands" => self.open_picker(PickerSource::Commands),
            "picker.ex" => self.open_picker(PickerSource::ExCommand),
            "picker.buffers" => self.open_picker(PickerSource::Buffers),
            "picker.recent" => self.open_picker(PickerSource::RecentFiles),
            "picker.toc" => {
                if self.require_open_doc(effects) {
                    self.open_picker(PickerSource::Toc);
                }
            }
            "picker.bookmarks" => self.open_picker(PickerSource::Bookmarks),
            "picker.search" => {
                if self.require_open_doc(effects) {
                    self.open_picker(PickerSource::Search);
                }
            }
            "picker.search_backward" => {
                if self.require_open_doc(effects) {
                    self.open_picker(PickerSource::SearchBackward);
                }
            }
            "picker.yanks" => self.open_picker(PickerSource::Yanks),
            "library.open" => {
                self.open_library_in_active_pane();
            }
            "library.left" => {
                let (pid, vw, vh) = {
                    let p = self.active_pane();
                    (p.id, p.last_viewport.0, p.last_viewport.1)
                };
                if let Some(lib) = self.active_pane_mut().library_mut() {
                    lib.move_left(vw, vh);
                }
                self.request_visible_covers_for_pane_id(pid);
            }
            "library.right" => {
                let (pid, vw, vh) = {
                    let p = self.active_pane();
                    (p.id, p.last_viewport.0, p.last_viewport.1)
                };
                let should_open = self
                    .active_pane_mut()
                    .library_mut()
                    .is_some_and(|lib| lib.move_right(vw, vh));
                if should_open {
                    self.open_selected_library_item(false, effects);
                } else {
                    self.request_visible_covers_for_pane_id(pid);
                }
            }
            "library.down" => {
                let (pid, vw, vh) = {
                    let p = self.active_pane();
                    (p.id, p.last_viewport.0, p.last_viewport.1)
                };
                if let Some(lib) = self.active_pane_mut().library_mut() {
                    lib.move_down(count.unwrap_or(1) as usize, vw, vh);
                }
                self.request_visible_covers_for_pane_id(pid);
            }
            "library.up" => {
                let (pid, vw, vh) = {
                    let p = self.active_pane();
                    (p.id, p.last_viewport.0, p.last_viewport.1)
                };
                if let Some(lib) = self.active_pane_mut().library_mut() {
                    lib.move_up(count.unwrap_or(1) as usize, vw, vh);
                }
                self.request_visible_covers_for_pane_id(pid);
            }
            "library.prev_section" => {
                let (pid, vw, vh) = {
                    let p = self.active_pane();
                    (p.id, p.last_viewport.0, p.last_viewport.1)
                };
                if let Some(lib) = self.active_pane_mut().library_mut() {
                    lib.prev_section(count.unwrap_or(1) as usize, vw, vh);
                }
                self.request_visible_covers_for_pane_id(pid);
            }
            "library.next_section" => {
                let (pid, vw, vh) = {
                    let p = self.active_pane();
                    (p.id, p.last_viewport.0, p.last_viewport.1)
                };
                if let Some(lib) = self.active_pane_mut().library_mut() {
                    lib.next_section(count.unwrap_or(1) as usize, vw, vh);
                }
                self.request_visible_covers_for_pane_id(pid);
            }
            "library.first" => {
                let (pid, vw, vh) = {
                    let p = self.active_pane();
                    (p.id, p.last_viewport.0, p.last_viewport.1)
                };
                if let Some(lib) = self.active_pane_mut().library_mut() {
                    lib.goto_first(count, vw, vh);
                }
                self.request_visible_covers_for_pane_id(pid);
            }
            "library.last" => {
                let (pid, vw, vh) = {
                    let p = self.active_pane();
                    (p.id, p.last_viewport.0, p.last_viewport.1)
                };
                if let Some(lib) = self.active_pane_mut().library_mut() {
                    lib.goto_last(count, vw, vh);
                }
                self.request_visible_covers_for_pane_id(pid);
            }
            "library.half_page_down" => {
                let (pid, vw, vh) = {
                    let p = self.active_pane();
                    (p.id, p.last_viewport.0, p.last_viewport.1)
                };
                if let Some(lib) = self.active_pane_mut().library_mut() {
                    lib.half_page_down(vw, vh);
                }
                self.request_visible_covers_for_pane_id(pid);
            }
            "library.half_page_up" => {
                let (pid, vw, vh) = {
                    let p = self.active_pane();
                    (p.id, p.last_viewport.0, p.last_viewport.1)
                };
                if let Some(lib) = self.active_pane_mut().library_mut() {
                    lib.half_page_up(vw, vh);
                }
                self.request_visible_covers_for_pane_id(pid);
            }
            "library.toggle_view" => {
                let (pid, vw, vh) = {
                    let p = self.active_pane();
                    (p.id, p.last_viewport.0, p.last_viewport.1)
                };
                if let Some(lib) = self.active_pane_mut().library_mut() {
                    lib.toggle_view_mode(vw, vh);
                }
                self.request_visible_covers_for_pane_id(pid);
            }
            "library.filter" => {
                if let Some(lib) = self.active_pane_mut().library_mut() {
                    if !lib.filter_editing {
                        lib.filter_saved = Some((lib.filter_query.clone(), lib.filter_locked));
                    }
                    lib.filter_editing = true;
                    lib.filter_locked = false;
                }
                self.refresh_selection_or_search_flag();
            }
            "library.filter_next" => {
                let (pid, vw, vh) = {
                    let p = self.active_pane();
                    (p.id, p.last_viewport.0, p.last_viewport.1)
                };
                if let Some(lib) = self.active_pane_mut().library_mut() {
                    lib.step_item(true, vw, vh);
                }
                self.request_visible_covers_for_pane_id(pid);
            }
            "library.filter_prev" => {
                let (pid, vw, vh) = {
                    let p = self.active_pane();
                    (p.id, p.last_viewport.0, p.last_viewport.1)
                };
                if let Some(lib) = self.active_pane_mut().library_mut() {
                    lib.step_item(false, vw, vh);
                }
                self.request_visible_covers_for_pane_id(pid);
            }
            "library.open_selected" => {
                self.open_selected_library_item(false, effects);
            }
            "library.open_selected_split" => {
                self.open_selected_library_item(true, effects);
            }
            "library.reload" => {
                let pid = self.active_pane().id;
                self.invalidate_covers();
                self.reload_library_in_pane(pid);
            }
            "library.delete_local" => {
                self.delete_selected_local_item(effects);
            }
            "link.follow" => self.enter_link_hints(false, effects),
            "link.peek" => self.enter_link_hints(true, effects),
            "mark.set_prompt" => {
                if self.require_open_doc(effects) {
                    self.mode = InputMode::MarkSet;
                }
            }
            "mark.jump_prompt" => {
                self.mode = InputMode::MarkJump;
            }
            "mark.set" => {
                if !self.require_open_doc(effects) {
                    return;
                }
                if let Some(reg) = inv.args.first().and_then(|s| s.chars().next()) {
                    self.set_bookmark(reg, effects);
                } else {
                    self.mode = InputMode::MarkSet;
                }
            }
            "mark.del" => {
                if let Some(reg) = inv.args.first().and_then(|s| s.chars().next()) {
                    self.delete_bookmark(reg, effects);
                }
            }
            "view.set" => {
                self.execute_view_set(&inv.args, effects);
            }
            "view.toggle_zen" => {
                self.zen_mode = !self.zen_mode;
            }
            "view.toggle_smooth_scroll" => {
                let pane = self.active_pane_mut();
                let next = !pane.effective_view().smooth_scroll;
                pane.overrides.smooth_scroll = Some(next);
                if !next {
                    pane.stop_smooth_scroll();
                }
            }
            "view.toggle_dark" => {
                let pane = self.active_pane_mut();
                let current = pane.effective_view().shader;
                pane.overrides.shader = Some(if current == ShaderMode::Dark {
                    ShaderMode::None
                } else {
                    ShaderMode::Dark
                });
            }
            "view.toggle_shader" => {
                let pane = self.active_pane_mut();
                let next = match pane.effective_view().shader {
                    ShaderMode::None => ShaderMode::Dark,
                    ShaderMode::Dark => ShaderMode::Sepia,
                    ShaderMode::Sepia => ShaderMode::None,
                };
                pane.overrides.shader = Some(next);
            }
            "view.toggle_spread" => {
                let pane = self.active_pane_mut();
                let next = match pane.effective_view().spread {
                    SpreadMode::Single => SpreadMode::Dual,
                    SpreadMode::Dual => SpreadMode::Single,
                };
                pane.overrides.spread = Some(next);
                pane.anchor.anchor_page = pane.active_page;
                pane.anchor.norm_y = 0.0;
                pane.just_jumped = true;
                self.sync_analytics_for_active_pane(false);
                self.schedule_renders_for_slot(self.active_slot);
            }
            "view.toggle_spread_offset" => {
                let pane = self.active_pane_mut();
                let next = !pane.effective_view().spread_offset;
                pane.overrides.spread_offset = Some(next);
                pane.anchor.anchor_page = pane.active_page;
                pane.anchor.norm_y = 0.0;
                pane.just_jumped = true;
                self.sync_analytics_for_active_pane(false);
                self.schedule_renders_for_slot(self.active_slot);
            }
            "view.toggle_scroll_mode" => {
                let pane = self.active_pane_mut();
                let next = match pane.effective_view().scroll_mode {
                    ScrollMode::Continuous => ScrollMode::Paged,
                    ScrollMode::Paged => ScrollMode::Continuous,
                };
                pane.overrides.scroll_mode = Some(next);
                pane.anchor.anchor_page = pane.active_page;
                pane.anchor.norm_y = 0.0;
                pane.just_jumped = true;
                self.schedule_renders_for_slot(self.active_slot);
            }
            "view.toggle_direction" => {
                let pane = self.active_pane_mut();
                let next = match pane.effective_view().direction {
                    ReadingDirection::Ltr => ReadingDirection::Rtl,
                    ReadingDirection::Rtl => ReadingDirection::Ltr,
                };
                pane.overrides.direction = Some(next);
                self.schedule_renders_for_slot(self.active_slot);
            }
            "view.zoom_fit_width" => {
                let pane = self.active_pane_mut();
                pane.overrides.zoom_mode = Some(ZoomMode::FitWidth);
                self.schedule_renders_for_slot(self.active_slot);
            }
            "view.zoom_fit_page" => {
                let pane = self.active_pane_mut();
                pane.overrides.zoom_mode = Some(ZoomMode::FitPage);
                self.schedule_renders_for_slot(self.active_slot);
            }
            "view.zoom_in" => {
                let factor = self.config.raw.view.zoom_step;
                for _ in 0..count.unwrap_or(1).min(50) {
                    self.step_zoom(self.active_slot, factor, inv.cursor_pane_pos);
                }
            }
            "view.zoom_out" => {
                let factor = 1.0 / self.config.raw.view.zoom_step.max(1.01);
                for _ in 0..count.unwrap_or(1).min(50) {
                    self.step_zoom(self.active_slot, factor, inv.cursor_pane_pos);
                }
            }
            "nav.scroll_down" => {
                let view = self.active_pane().effective_view();
                let step = view.scroll_step_px * count.unwrap_or(1) as f32;
                match view.scroll_mode {
                    ScrollMode::Paged => {
                        self.turn_row(self.active_slot, count.unwrap_or(1) as isize)
                    }
                    ScrollMode::Continuous => self.scroll_pane_by(self.active_slot, 0.0, step),
                }
            }
            "nav.scroll_up" => {
                let view = self.active_pane().effective_view();
                let step = view.scroll_step_px * count.unwrap_or(1) as f32;
                match view.scroll_mode {
                    ScrollMode::Paged => {
                        self.turn_row(self.active_slot, -(count.unwrap_or(1) as isize))
                    }
                    ScrollMode::Continuous => self.scroll_pane_by(self.active_slot, 0.0, -step),
                }
            }
            "nav.scroll_left" => {
                self.pan_or_turn_horizontal(self.active_slot, -1, count.unwrap_or(1));
            }
            "nav.scroll_right" => {
                self.pan_or_turn_horizontal(self.active_slot, 1, count.unwrap_or(1));
            }
            "nav.half_page_down" => {
                let vh = self.active_pane().last_viewport.1;
                let view = self.active_pane().effective_view();
                let ratio = self.config.raw.view.half_page_ratio;
                let n = count.unwrap_or(1) as isize;
                match view.scroll_mode {
                    ScrollMode::Paged => self.turn_row(self.active_slot, n),
                    ScrollMode::Continuous => {
                        self.scroll_pane_by(self.active_slot, 0.0, vh * ratio * n as f32)
                    }
                }
            }
            "nav.half_page_up" => {
                let vh = self.active_pane().last_viewport.1;
                let view = self.active_pane().effective_view();
                let ratio = self.config.raw.view.half_page_ratio;
                let n = count.unwrap_or(1) as isize;
                match view.scroll_mode {
                    ScrollMode::Paged => self.turn_row(self.active_slot, -n),
                    ScrollMode::Continuous => {
                        self.scroll_pane_by(self.active_slot, 0.0, -(vh * ratio * n as f32))
                    }
                }
            }
            "nav.next_page" => {
                self.turn_row(self.active_slot, count.unwrap_or(1) as isize);
            }
            "nav.prev_page" => {
                self.turn_row(self.active_slot, -(count.unwrap_or(1) as isize));
            }
            "nav.goto_first" => {
                let target = count.map(|c| c.saturating_sub(1)).unwrap_or(0);
                self.jump_to_page(self.active_slot, target, 0.0, true);
            }
            "nav.goto_last" => {
                if let Some(c) = count {
                    self.jump_to_page(self.active_slot, c.saturating_sub(1), 0.0, true);
                } else if let Some(bid) = self.active_pane().buffer_id
                    && let Some(buf) = self.buffers.get(bid)
                {
                    let last = buf.page_count().saturating_sub(1) as u32;
                    self.jump_to_page(self.active_slot, last, 0.0, true);
                }
            }
            "nav.goto" => {
                if let Some(arg) = inv.args.first()
                    && let Ok(p) = arg.parse::<u32>()
                {
                    self.jump_to_page(self.active_slot, p.saturating_sub(1), 0.0, true);
                }
            }
            "nav.jump_back" => {
                self.jump_back_in_active_pane();
            }
            "nav.jump_forward" => {
                self.jump_forward_in_active_pane();
            }
            "search.next" => {
                for _ in 0..count.unwrap_or(1).min(1000) {
                    self.step_search(true, effects);
                }
            }
            "search.prev" => {
                for _ in 0..count.unwrap_or(1).min(1000) {
                    self.step_search(false, effects);
                }
            }
            "search.clear" => {
                self.clear_search_and_selection();
            }
            "selection.yank" => {
                self.yank_selection(effects);
            }
            "visual.enter" => {
                if self.require_open_doc(effects) {
                    self.enter_visual(crate::pane::visual::VisualKind::Caret, effects);
                }
            }
            "visual.enter_line" => {
                if self.require_open_doc(effects) {
                    self.enter_visual(crate::pane::visual::VisualKind::Line, effects);
                }
            }
            "visual.reselect" => {
                self.reselect_visual(effects);
            }
            "visual.exit" => {
                if self.mode == InputMode::Visual {
                    self.exit_visual();
                }
            }
            "visual.yank" => {
                let count = inv.count.unwrap_or(1);
                self.visual_yank(count, effects);
            }
            "mode.magnify" => {
                if self.mode == InputMode::Magnify || self.require_open_doc(effects) {
                    self.toggle_magnify(inv.cursor_pane_pos);
                }
            }
            "magnify.exit" => {
                self.exit_submode_to_base();
            }
            "magnify.left" => {
                let n = self.config.raw.magnify.nudge_px;
                self.nudge_magnify(-n, 0.0);
            }
            "magnify.right" => {
                let n = self.config.raw.magnify.nudge_px;
                self.nudge_magnify(n, 0.0);
            }
            "magnify.up" => {
                let n = self.config.raw.magnify.nudge_px;
                self.nudge_magnify(0.0, -n);
            }
            "magnify.down" => {
                let n = self.config.raw.magnify.nudge_px;
                self.nudge_magnify(0.0, n);
            }
            "magnify.narrow" => self.resize_magnify(-32.0, 0.0),
            "magnify.wider" => self.resize_magnify(32.0, 0.0),
            "magnify.shorter" => self.resize_magnify(0.0, -24.0),
            "magnify.taller" => self.resize_magnify(0.0, 24.0),
            "magnify.zoom_in" => self.zoom_magnify(true),
            "magnify.zoom_out" => self.zoom_magnify(false),
            "mode.region_select" => {
                if self.require_open_doc(effects) {
                    self.enter_region_select(inv.args.first().cloned());
                }
            }
            "pipe.ocr" => {
                if self.require_open_doc(effects) {
                    self.enter_region_select(Some("ocr".to_owned()));
                }
            }
            "dict.lookup_selection" => {
                if self.require_open_doc(effects) {
                    self.lookup_selection_dict(effects);
                }
            }
            "dict.lookup" => {
                self.lookup_manual_dict(&inv.args.join(" "), effects);
            }
            "dict.import" => {
                self.import_dict_async(&inv.args.join(" "), effects);
            }
            "dict.list" => {
                self.open_dict_list_float(effects);
            }
            "dict.toggle" => {
                self.cmd_toggle_dict(&inv.args.join(" "), effects);
            }
            "dict.remove" => {
                self.cmd_remove_dict(&inv.args.join(" "), effects);
            }
            "dict.priority" => {
                self.cmd_priority_dict(&inv.args, effects);
            }
            "sys.pipe" => {
                if self.require_open_doc(effects) {
                    self.execute_sys_pipe(&inv.args, effects);
                }
            }
            "pane.split_vertical" => {
                self.split_active();
                self.sync_mode_for_active_pane();
                self.sync_analytics_for_active_pane(false);
                self.sync_discord_immediate();
            }
            "pane.focus_next" => {
                if self.layout.is_dual() {
                    self.active_slot = match self.active_slot {
                        SplitSlot::Primary => SplitSlot::Secondary,
                        SplitSlot::Secondary => SplitSlot::Primary,
                    };
                    self.sync_mode_for_active_pane();
                    self.sync_analytics_for_active_pane(false);
                    self.sync_discord_immediate();
                }
            }
            "pane.focus_left" => {
                if self.layout.is_dual() {
                    self.active_slot = SplitSlot::Primary;
                    self.sync_mode_for_active_pane();
                    self.sync_analytics_for_active_pane(false);
                    self.sync_discord_immediate();
                }
            }
            "pane.focus_right" => {
                if self.layout.is_dual() {
                    self.active_slot = SplitSlot::Secondary;
                    self.sync_mode_for_active_pane();
                    self.sync_analytics_for_active_pane(false);
                    self.sync_discord_immediate();
                }
            }
            "pane.swap" => {
                self.layout.swap_panes();
                self.sync_mode_for_active_pane();
                self.sync_analytics_for_active_pane(false);
                self.sync_discord_immediate();
                self.schedule_all_pane_renders();
            }
            "pane.shrink" => {
                self.layout.adjust_ratio(-0.05);
                self.schedule_all_pane_renders();
            }
            "pane.grow" => {
                self.layout.adjust_ratio(0.05);
                self.schedule_all_pane_renders();
            }
            "pane.close" => {
                self.close_active_pane(effects);
                self.sync_mode_for_active_pane();
                self.sync_analytics_for_active_pane(false);
                self.sync_discord_immediate();
            }
            "buffer.close" => {
                self.close_active_buffer();
                self.sync_mode_for_active_pane();
                self.sync_analytics_for_active_pane(false);
                self.sync_discord_immediate();
            }
            "buffer.welcome" => {
                self.show_welcome_in_slot(self.active_slot);
                self.sync_mode_for_active_pane();
                self.sync_analytics_for_active_pane(false);
                self.sync_discord_immediate();
            }
            _ => {
                tracing::warn!(cmd = %inv.name, "unknown command dispatched");
            }
        }
    }

    pub(super) fn execute_view_set(&mut self, args: &[String], effects: &mut Vec<EngineEffect>) {
        if args.len() < 2 {
            let t = self.push_toast(
                NotifySeverity::Warn,
                "Usage: :set <key> <value>",
                "Keys: shader, spread, spread_offset, direction, scroll_mode, zen, smooth_scroll, font_family, scroll_step_px, zoom_step, wheel_zoom_step, half_page_ratio, wheel_scroll_px, prefetch_pages, search.wrap, epub.font_size|page_width|page_height|margin",
            );
            effects.push(EngineEffect::Toast(t));
            return;
        }
        let key = args[0].as_str();
        let val = args[1].as_str();
        let pane = self.active_pane_mut();
        match key {
            "shader" => match val {
                "none" => pane.overrides.shader = Some(ShaderMode::None),
                "dark" => pane.overrides.shader = Some(ShaderMode::Dark),
                "sepia" => pane.overrides.shader = Some(ShaderMode::Sepia),
                _ => {
                    let t = self.push_toast(
                        NotifySeverity::Warn,
                        "Invalid shader",
                        format!("Expected none|dark|sepia, got '{val}'"),
                    );
                    effects.push(EngineEffect::Toast(t));
                }
            },
            "spread" => match val {
                "single" => {
                    pane.overrides.spread = Some(SpreadMode::Single);
                    self.schedule_renders_for_slot(self.active_slot);
                }
                "dual" => {
                    pane.overrides.spread = Some(SpreadMode::Dual);
                    self.schedule_renders_for_slot(self.active_slot);
                }
                _ => {}
            },
            "direction" => match val {
                "ltr" => {
                    pane.overrides.direction = Some(ReadingDirection::Ltr);
                    self.schedule_renders_for_slot(self.active_slot);
                }
                "rtl" => {
                    pane.overrides.direction = Some(ReadingDirection::Rtl);
                    self.schedule_renders_for_slot(self.active_slot);
                }
                _ => {}
            },
            "scroll_mode" => match val {
                "continuous" => {
                    pane.overrides.scroll_mode = Some(ScrollMode::Continuous);
                    self.schedule_renders_for_slot(self.active_slot);
                }
                "paged" => {
                    pane.overrides.scroll_mode = Some(ScrollMode::Paged);
                    self.schedule_renders_for_slot(self.active_slot);
                }
                _ => {}
            },
            "spread_offset" => {
                if let Ok(b) = val.parse::<bool>() {
                    pane.overrides.spread_offset = Some(b);
                    self.schedule_renders_for_slot(self.active_slot);
                }
            }
            "zen" => {
                if let Ok(b) = val.parse::<bool>() {
                    self.zen_mode = b;
                }
            }
            "smooth_scroll" => {
                if let Ok(b) = val.parse::<bool>() {
                    pane.overrides.smooth_scroll = Some(b);
                    if !b {
                        pane.stop_smooth_scroll();
                    }
                }
            }
            "font_family" => {
                let family = args[1..].join(" ");
                if !family.trim().is_empty() {
                    self.config.raw.theme.font_family = family;
                }
            }
            "epub.font_size" | "epub.page_width" | "epub.page_height" | "epub.margin" => {
                let Ok(v) = val.parse::<f32>() else {
                    let t = self.push_toast(
                        NotifySeverity::Warn,
                        "Invalid number",
                        format!("Expected float for '{key}', got '{val}'"),
                    );
                    effects.push(EngineEffect::Toast(t));
                    return;
                };
                match key {
                    "epub.font_size" => self.config.raw.epub.font_size = v,
                    "epub.page_width" => self.config.raw.epub.page_width = v,
                    "epub.page_height" => self.config.raw.epub.page_height = v,
                    "epub.margin" => self.config.raw.epub.margin = v,
                    _ => {}
                }
                self.config.raw.sanitize();
                self.reflow_open_epubs(effects);
            }
            "scroll_step_px" | "zoom_step" | "wheel_zoom_step" | "half_page_ratio"
            | "wheel_scroll_px" => {
                let Ok(v) = val.parse::<f32>() else {
                    let t = self.push_toast(
                        NotifySeverity::Warn,
                        "Invalid number",
                        format!("Expected float for '{key}', got '{val}'"),
                    );
                    effects.push(EngineEffect::Toast(t));
                    return;
                };
                match key {
                    "scroll_step_px" => self.config.raw.view.scroll_step_px = v,
                    "zoom_step" => self.config.raw.view.zoom_step = v,
                    "wheel_zoom_step" => self.config.raw.view.wheel_zoom_step = v,
                    "half_page_ratio" => self.config.raw.view.half_page_ratio = v,
                    _ => self.config.raw.view.wheel_scroll_px = v,
                }
                self.config.raw.sanitize();
            }
            "prefetch_pages" => {
                let Ok(v) = val.parse::<usize>() else {
                    let t = self.push_toast(
                        NotifySeverity::Warn,
                        "Invalid number",
                        format!("Expected integer for '{key}', got '{val}'"),
                    );
                    effects.push(EngineEffect::Toast(t));
                    return;
                };
                self.config.raw.render.prefetch_pages = v;
                self.config.raw.sanitize();
            }
            "search.wrap" => {
                if let Ok(b) = val.parse::<bool>() {
                    self.config.raw.search.wrap = b;
                }
            }
            _ => {
                let t = self.push_toast(
                    NotifySeverity::Warn,
                    "Unknown option",
                    format!("Unrecognized :set key '{key}'"),
                );
                effects.push(EngineEffect::Toast(t));
            }
        }
        // B-POS3: view changes can move the largest visible page.
        self.refresh_active_page(self.active_slot);
    }

    pub(super) fn execute_sys_pipe(&mut self, args: &[String], effects: &mut Vec<EngineEffect>) {
        if args.is_empty() {
            let t = self.push_toast(
                NotifySeverity::Warn,
                "Usage: :pipe [--region] <name>",
                "No pipe name supplied",
            );
            effects.push(EngineEffect::Toast(t));
            return;
        }
        let (is_region, name) = if args[0] == "--region" {
            let Some(n) = args.get(1) else {
                self.enter_region_select(None);
                return;
            };
            (true, n.clone())
        } else {
            let configured_region = self.resolve_pipe_config(&args[0]).is_some_and(|p| p.region);
            (configured_region, args[0].clone())
        };

        if self.resolve_pipe_config(&name).is_none() {
            let t = self.push_toast(
                NotifySeverity::Error,
                "Unknown pipe",
                format!("No [pipes.{name}] configured in config.toml"),
            );
            effects.push(EngineEffect::Toast(t));
            return;
        }

        if is_region {
            self.enter_region_select(Some(name));
        } else {
            self.launch_pipe(&name, None, effects);
        }
    }

    pub(super) fn resolve_pipe_config(&self, name: &str) -> Option<crate::config::PipeConfig> {
        self.config
            .raw
            .pipes
            .get(name)
            .cloned()
            .or_else(|| (name == "ocr").then(crate::pipe::default_tesseract_ocr_pipe))
    }

    pub(super) fn launch_pipe(
        &mut self,
        name: &str,
        temp_crop: Option<PathBuf>,
        effects: &mut Vec<EngineEffect>,
    ) {
        let Some(cfg) = self.resolve_pipe_config(name) else {
            return;
        };
        let (source_page, file_str, selection_str, bid) = {
            let pane = self.active_pane();
            let Some(bid) = pane.buffer_id else {
                let t = self.push_toast(
                    NotifySeverity::Warn,
                    "No open buffer",
                    "Open a document before running sys.pipe",
                );
                effects.push(EngineEffect::Toast(t));
                return;
            };
            let file_s = self
                .buffers
                .get(bid)
                .map(|b| b.path.to_string_lossy().into_owned())
                .unwrap_or_default();
            (pane.active_page, file_s, String::new(), bid)
        };
        let sel_text = if let Some(sel) = self.selection.clone() {
            self.selection_yank_text(&sel).unwrap_or_default()
        } else {
            selection_str
        };
        let page_text = if let Some(pt) = self.ensure_page_text(bid, source_page) {
            crate::text::normalize_selected_text(&pt.chars)
        } else {
            String::new()
        };
        let tokens = PipeTokens {
            selection: sel_text,
            page_text,
            region_png: temp_crop
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default(),
            file: file_str,
            page_1based: (source_page + 1).to_string(),
        };
        self.pipe_seq += 1;
        let seq = self.pipe_seq;
        self.active_pipe = Some((name.to_owned(), seq));
        spawn_pipe_command(
            seq,
            name.to_owned(),
            cfg,
            tokens,
            source_page,
            temp_crop,
            self.worker_events_tx.clone(),
        );
    }
}
