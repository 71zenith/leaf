use super::*;

impl AppState {
    pub fn enqueue_command(&mut self, inv: CommandInvocation) {
        self.command_queue.push(inv);
    }

    pub fn drain_pending_effects(&mut self) -> Vec<EngineEffect> {
        std::mem::take(&mut self.pending_effects)
    }

    /// Run the queued commands, appending their effects to the pending queue.
    /// No boundary function returns an effect list; the UI drains `drain_pending_effects`.
    pub fn process_commands(&mut self) {
        let mut effects = std::mem::take(&mut self.pending_effects);
        let mut processed = 0usize;

        while let Some(inv) = self.command_queue.pop_capped(processed) {
            processed += 1;
            tracing::debug!(cmd = %inv.name, count = ?inv.count, args = ?inv.args, "executing command");
            self.execute_command(inv, &mut effects);
        }

        effects.append(&mut self.pending_effects);
        self.pending_effects = effects;
        self.flush_tile_evictions();
    }

    fn start_ocr_region(&mut self, lookup_dict: bool) {
        if !self.require_open_doc() {
            return;
        }
        if lookup_dict {
            self.enter_dict_ocr_region();
        } else {
            self.enter_region_select(Some("ocr".to_owned()));
        }
    }

    fn reset_active_anchor_and_rerender(&mut self, sync_analytics: bool) {
        let pane = self.active_pane_mut();
        pane.anchor.anchor_page = pane.active_page;
        pane.anchor.norm_y = 0.0;
        pane.anchor.norm_x = 0.0;
        pane.just_jumped = true;
        if sync_analytics {
            self.sync_analytics_for_active_pane(false);
        }
        self.schedule_renders_for_slot(self.active_slot);
    }

    pub(super) fn execute_command(
        &mut self,
        inv: CommandInvocation,
        effects: &mut Vec<EngineEffect>,
    ) {
        let count = inv.count;
        let repeat = count.unwrap_or(1);
        match inv.name.as_str() {
            "app.quit" => {
                effects.push(EngineEffect::Quit);
            }
            "app.version" => {
                // Leaf's version derives from Cargo.toml so it cannot drift;
                // component versions stay literal (leaf-core must not depend on
                // iced/wgpu, and the safe mupdf crate exposes no version const).
                let text = format!(
                    "leaf {}\nmupdf 1.27.2 (mupdf crate 0.8.0)\niced 0.15-dev (git 1778a67) · wgpu 30\nlinux · rust reader for PDF / EPUB / CBZ",
                    env!("CARGO_PKG_VERSION")
                );
                self.open_centered_text_card(
                    "leaf version".to_owned(),
                    text,
                    crate::config::constants::FLOAT_VERSION_WIDTH,
                    crate::config::constants::FLOAT_VERSION_HEIGHT,
                );
            }
            "file.open_dialog" => {
                effects.push(EngineEffect::OpenFileDialog);
            }
            "file.open" => {
                if let Some(path_str) = inv.args.first() {
                    if let Err(err) =
                        self.open_path_in_slot_auto(Path::new(path_str), self.active_slot)
                    {
                        tracing::error!(path = %path_str, %err, "file.open command failed");
                        self.push_toast(NotifySeverity::Error, "Open failed", err.to_string());
                    }
                } else {
                    effects.push(EngineEffect::OpenFileDialog);
                }
            }
            "config.reload" => match self.reload_config() {
                Ok(()) => {
                    self.push_toast(
                        NotifySeverity::Ok,
                        "Config reloaded",
                        "Preserved live WindowOverrides",
                    );
                }
                Err(err) => {
                    tracing::error!(%err, "config.reload command failed");
                    self.push_toast(NotifySeverity::Error, "Config reload failed", err);
                }
            },
            "picker.commands" => self.open_picker(PickerSource::Commands { ex: false }),
            "picker.ex" => self.open_picker(PickerSource::Commands { ex: true }),
            "picker.buffers" => self.open_picker(PickerSource::Buffers),
            "picker.toc" => {
                if self.require_open_doc() {
                    self.open_picker(PickerSource::Toc);
                }
            }
            "picker.annotations" => self.open_picker(PickerSource::Annotations),
            "picker.search" => {
                if self.require_open_doc() {
                    self.open_picker(PickerSource::Search { backward: false });
                }
            }
            "picker.search_backward" => {
                if self.require_open_doc() {
                    self.open_picker(PickerSource::Search { backward: true });
                }
            }
            "picker.yanks" => self.open_picker(PickerSource::Yanks),
            "picker.confirm" => {
                let secondary = inv.args.iter().any(|arg| arg == "secondary");
                self.commit_picker(secondary);
            }
            "picker.cancel" => self.close_picker_and_restore(),
            "picker.next" => self.move_picker_selection(repeat as isize),
            "picker.prev" => self.move_picker_selection(-(repeat as isize)),
            "picker.clear_query" => self.picker_clear_query(),
            "picker.delete_word" => self.picker_delete_word(),
            "library.open" => {
                self.open_library_in_active_pane();
            }
            "library.left" => self.with_active_library(|lib, viewport_w, viewport_h| {
                lib.move_left(viewport_w, viewport_h)
            }),
            "library.right" => {
                if self.with_active_library_bool(|lib, viewport_w, viewport_h| {
                    lib.move_right(viewport_w, viewport_h)
                }) {
                    self.open_selected_library_item(false);
                }
            }
            "library.down" => self.with_active_library(|lib, viewport_w, viewport_h| {
                lib.move_down(repeat as usize, viewport_w, viewport_h)
            }),
            "library.up" => self.with_active_library(|lib, viewport_w, viewport_h| {
                lib.move_up(repeat as usize, viewport_w, viewport_h)
            }),
            "library.prev_section" => self.with_active_library(|lib, viewport_w, viewport_h| {
                lib.prev_section(repeat as usize, viewport_w, viewport_h)
            }),
            "library.next_section" => self.with_active_library(|lib, viewport_w, viewport_h| {
                lib.next_section(repeat as usize, viewport_w, viewport_h)
            }),
            "library.first" => self.with_active_library(|lib, viewport_w, viewport_h| {
                lib.goto_first(count, viewport_w, viewport_h)
            }),
            "library.last" => self.with_active_library(|lib, viewport_w, viewport_h| {
                lib.goto_last(count, viewport_w, viewport_h)
            }),
            "library.half_page_down" => self.with_active_library(|lib, viewport_w, viewport_h| {
                lib.half_page_down(viewport_w, viewport_h)
            }),
            "library.half_page_up" => self.with_active_library(|lib, viewport_w, viewport_h| {
                lib.half_page_up(viewport_w, viewport_h)
            }),
            "library.zoom_in" => {
                self.config.raw.calibre.card_width =
                    (self.config.raw.calibre.card_width + 20.0).clamp(110.0, 280.0);
                self.push_toast(
                    NotifySeverity::Info,
                    "Library cover size",
                    format!("{:.0}px", self.config.raw.calibre.card_width),
                );
            }
            "library.zoom_out" => {
                self.config.raw.calibre.card_width =
                    (self.config.raw.calibre.card_width - 20.0).clamp(110.0, 280.0);
                self.push_toast(
                    NotifySeverity::Info,
                    "Library cover size",
                    format!("{:.0}px", self.config.raw.calibre.card_width),
                );
            }
            "library.toggle_view" => self.with_active_library(|lib, viewport_w, viewport_h| {
                lib.toggle_view_mode(viewport_w, viewport_h)
            }),
            "library.filter" | "library.search" => {
                self.open_library_search_picker();
            }
            "library.clear_filter" => {
                let pid = self.active_pane().id;
                if let Some(lib) = self.active_pane_mut().library_mut() {
                    lib.clear_filter();
                }
                self.refresh_selection_or_search_flag();
                self.request_visible_covers_for_pane_id(pid);
            }
            "library.filter_next" => self.with_active_library(|lib, viewport_w, viewport_h| {
                lib.step_item(true, viewport_w, viewport_h)
            }),
            "library.filter_prev" => self.with_active_library(|lib, viewport_w, viewport_h| {
                lib.step_item(false, viewport_w, viewport_h)
            }),
            "library.open_selected" => {
                self.open_selected_library_item(false);
            }
            "library.open_selected_split" => {
                self.open_selected_library_item(true);
            }
            "library.reload" => {
                let pid = self.active_pane().id;
                self.invalidate_covers();
                self.reload_library_in_pane(pid);
            }
            "library.delete_local" => {
                self.delete_selected_local_item();
            }
            "link.follow" => self.enter_link_hints(false),
            "link.peek" => self.enter_link_hints(true),
            "mark.set_prompt" => {
                if self.require_open_doc() {
                    self.mark = Some(surface::MarkPending::Set);
                }
            }
            "mark.jump_prompt" => {
                self.mark = Some(surface::MarkPending::Jump);
            }
            "mark.set" => {
                if !self.require_open_doc() {
                    return;
                }
                if let Some(reg) = inv.args.first().and_then(|s| s.chars().next()) {
                    self.set_bookmark(reg);
                } else {
                    self.mark = Some(surface::MarkPending::Set);
                }
            }
            "mark.del" => {
                if let Some(reg) = inv.args.first().and_then(|s| s.chars().next()) {
                    self.delete_bookmark(reg);
                } else {
                    tracing::warn!("mark.del called without register argument");
                }
            }
            "view.set" => {
                self.execute_view_set(&inv.args);
            }
            "view.toggle_zen" => {
                self.zen_mode = !self.zen_mode;
                if self.zen_mode {
                    self.push_toast(
                        NotifySeverity::Info,
                        "Zen mode ON",
                        "Press SPC t z to restore chrome",
                    );
                }
            }
            "epub.font_up" => {
                self.config.raw.epub.font_size += 1.0;
                self.config.raw.sanitize();
                self.reflow_open_epubs();
                let sz = self.config.raw.epub.font_size;
                self.push_toast(NotifySeverity::Info, "EPUB font size", format!("{sz:.1}pt"));
            }
            "epub.font_down" => {
                self.config.raw.epub.font_size -= 1.0;
                self.config.raw.sanitize();
                self.reflow_open_epubs();
                let sz = self.config.raw.epub.font_size;
                self.push_toast(NotifySeverity::Info, "EPUB font size", format!("{sz:.1}pt"));
            }
            "view.toggle_crop" => {
                self.toggle_crop_margins();
            }
            "view.page_map" => {
                self.toggle_page_map();
            }
            "view.settings_menu" => {
                self.toggle_settings_menu();
            }
            "view.cycle_zoom" => {
                self.cycle_zoom_mode();
                self.refresh_settings_menu();
            }
            "view.toggle_smooth_scroll" => {
                let pane = self.active_pane_mut();
                let next = !pane.effective_view().smooth_scroll;
                pane.overrides.smooth_scroll = Some(next);
                if !next {
                    pane.stop_smooth_scroll();
                }
                self.persist_pane_doc_state(self.active_slot);
            }
            "view.toggle_shader" => {
                let pane = self.active_pane_mut();
                let next = match pane.effective_view().shader {
                    ShaderMode::None => ShaderMode::Dark,
                    ShaderMode::Dark => ShaderMode::Sepia,
                    ShaderMode::Sepia => ShaderMode::None,
                };
                pane.overrides.shader = Some(next);
                self.ensure_visible_page_images(self.active_slot);
                self.persist_pane_doc_state(self.active_slot);
            }
            "view.toggle_spread" => {
                let pane = self.active_pane_mut();
                let next = match pane.effective_view().spread {
                    SpreadMode::Single => SpreadMode::Dual,
                    SpreadMode::Dual => SpreadMode::Single,
                };
                pane.overrides.spread = Some(next);
                self.reset_active_anchor_and_rerender(true);
                self.persist_pane_doc_state(self.active_slot);
            }
            "view.toggle_spread_offset" => {
                let pane = self.active_pane_mut();
                pane.overrides.spread_offset = Some(!pane.effective_view().spread_offset);
                self.reset_active_anchor_and_rerender(true);
                self.persist_pane_doc_state(self.active_slot);
            }
            "view.toggle_scroll_mode" => {
                let pane = self.active_pane_mut();
                let next = match pane.effective_view().scroll_mode {
                    ScrollMode::Continuous => ScrollMode::Paged,
                    ScrollMode::Paged => ScrollMode::Continuous,
                };
                pane.overrides.scroll_mode = Some(next);
                self.reset_active_anchor_and_rerender(false);
                self.persist_pane_doc_state(self.active_slot);
            }
            "view.toggle_direction" => {
                let pane = self.active_pane_mut();
                let next = match pane.effective_view().direction {
                    ReadingDirection::Ltr => ReadingDirection::Rtl,
                    ReadingDirection::Rtl => ReadingDirection::Ltr,
                };
                pane.overrides.direction = Some(next);
                // Pairing flips: a stored row-relative x would mirror.
                pane.anchor.norm_x = 0.0;
                self.schedule_renders_for_slot(self.active_slot);
                self.persist_pane_doc_state(self.active_slot);
            }
            "view.zoom_fit_width" => {
                let pane = self.active_pane_mut();
                pane.overrides.zoom_mode = Some(ZoomMode::FitWidth);
                self.schedule_renders_for_slot(self.active_slot);
                self.persist_pane_doc_state(self.active_slot);
            }
            "view.zoom_fit_page" => {
                let pane = self.active_pane_mut();
                pane.overrides.zoom_mode = Some(ZoomMode::FitPage);
                self.schedule_renders_for_slot(self.active_slot);
                self.persist_pane_doc_state(self.active_slot);
            }
            "view.zoom_in" | "view.zoom_out" => {
                let factor = if inv.name == "view.zoom_in" {
                    self.config.raw.view.zoom_step
                } else {
                    1.0 / self.config.raw.view.zoom_step.max(1.01)
                };
                for _ in 0..repeat.min(50) {
                    self.step_zoom(self.active_slot, factor, inv.cursor_pane_pos);
                }
            }
            "nav.scroll_down" | "nav.scroll_up" => {
                let dir: isize = if inv.name == "nav.scroll_down" { 1 } else { -1 };
                let view = self.active_pane().effective_view();
                let step = view.scroll_step_px * repeat as f32;
                match view.scroll_mode {
                    ScrollMode::Paged => self.turn_row(self.active_slot, dir * repeat as isize),
                    ScrollMode::Continuous => {
                        self.scroll_pane_by(self.active_slot, 0.0, dir as f32 * step)
                    }
                }
            }
            "nav.scroll_left" | "nav.scroll_right" => {
                let dir_sign = if inv.name == "nav.scroll_right" {
                    1
                } else {
                    -1
                };
                self.pan_or_turn_horizontal(self.active_slot, dir_sign, repeat);
            }
            "nav.half_page_down" | "nav.half_page_up" => {
                let dir: isize = if inv.name == "nav.half_page_down" {
                    1
                } else {
                    -1
                };
                let viewport_h = self.active_pane().last_viewport.1;
                let view = self.active_pane().effective_view();
                let ratio = self.config.raw.view.half_page_ratio;
                let n = dir * repeat as isize;
                match view.scroll_mode {
                    ScrollMode::Paged => self.turn_row(self.active_slot, n),
                    ScrollMode::Continuous => {
                        self.scroll_pane_by(self.active_slot, 0.0, viewport_h * ratio * n as f32)
                    }
                }
            }
            "nav.next_page" | "nav.prev_page" => {
                let dir: isize = if inv.name == "nav.next_page" { 1 } else { -1 };
                self.turn_row(self.active_slot, dir * repeat as isize);
            }
            "nav.next_chapter" => self.step_chapter(true),
            "nav.prev_chapter" => self.step_chapter(false),
            "nav.goto_first" => {
                let target = count.map(|c| c.saturating_sub(1)).unwrap_or(0);
                self.jump_to_page(self.active_slot, target, 0.0, true);
            }
            "nav.goto_last" => {
                if let Some(c) = count {
                    self.jump_to_page(self.active_slot, c.saturating_sub(1), 0.0, true);
                } else if let Some(buffer) = self.active_buffer() {
                    self.jump_to_page(self.active_slot, last_page_index(buffer), 0.0, true);
                }
            }
            "nav.goto" => {
                if let Some(arg) = inv.args.first() {
                    if let Ok(p) = arg.parse::<u32>() {
                        self.jump_to_page(self.active_slot, p.saturating_sub(1), 0.0, true);
                    } else {
                        tracing::warn!(arg = %arg, "nav.goto invalid page number");
                    }
                } else {
                    tracing::warn!("nav.goto called without page argument");
                }
            }
            "nav.jump_back" => {
                self.jump_back_in_active_pane();
            }
            "nav.jump_forward" => {
                self.jump_forward_in_active_pane();
            }
            "search.next" | "search.prev" => {
                let forward = inv.name == "search.next";
                for _ in 0..repeat.min(1000) {
                    self.step_search(forward);
                }
            }
            "search.clear" => {
                self.clear_search_and_selection();
            }
            "selection.yank" => {
                self.yank_selection();
            }
            "visual.enter" => {
                if self.require_open_doc() {
                    self.enter_visual(crate::pane::visual::VisualKind::Caret);
                }
            }
            "visual.enter_line" => {
                if self.require_open_doc() {
                    self.enter_visual(crate::pane::visual::VisualKind::Line);
                }
            }
            "visual.reselect" => {
                self.reselect_visual();
            }
            "mode.magnify" => {
                if self.mode() == InputMode::Magnify || self.require_open_doc() {
                    self.toggle_magnify(inv.cursor_pane_pos);
                }
            }
            "magnify.exit" => {
                self.exit_submode_to_base();
            }
            cmd @ ("page_map.left"
            | "page_map.right"
            | "page_map.up"
            | "page_map.down"
            | "page_map.half_page_down"
            | "page_map.half_page_up"
            | "page_map.first"
            | "page_map.last"
            | "page_map.open"
            | "page_map.exit") => {
                self.execute_page_map_command(cmd, count);
            }
            cmd @ ("magnify.left" | "magnify.right" | "magnify.up" | "magnify.down") => {
                let n = self.config.raw.magnify.nudge_px;
                let (dx, dy) = match cmd {
                    "magnify.left" => (-n, 0.0),
                    "magnify.right" => (n, 0.0),
                    "magnify.up" => (0.0, -n),
                    _ => (0.0, n),
                };
                self.nudge_magnify(dx, dy);
            }
            "magnify.narrow" => self.resize_magnify(-32.0, 0.0),
            "magnify.wider" => self.resize_magnify(32.0, 0.0),
            "magnify.shorter" => self.resize_magnify(0.0, -24.0),
            "magnify.taller" => self.resize_magnify(0.0, 24.0),
            "magnify.zoom_in" => self.zoom_magnify(true),
            "magnify.zoom_out" => self.zoom_magnify(false),
            "mode.region_select" => {
                if self.require_open_doc() {
                    self.enter_region_select(inv.args.first().cloned());
                }
            }
            "pipe.ocr" => self.start_ocr_region(false),
            "dict.lookup" => {
                let term = inv.args.join(" ");
                if term.trim().is_empty() {
                    if self.require_open_doc() {
                        self.lookup_selection_dict();
                    }
                } else {
                    self.lookup_manual_dict(&term);
                }
            }
            "dict.import" => {
                self.import_dict_async(&inv.args.join(" "));
            }
            "dict.list" => {
                self.open_picker(PickerSource::Dicts);
            }
            "dict.toggle" => {
                self.cmd_toggle_dict(&inv.args.join(" "));
            }
            "dict.remove" => {
                self.cmd_remove_dict(&inv.args.join(" "));
            }
            "dict.priority" => {
                self.cmd_priority_dict(&inv.args);
            }
            "tts.toggle" => self.tts_toggle(),
            "tts.read_selection" => self.tts_read_selection(),
            "tts.stop" => self.tts_stop(),
            "tts.next" => self.tts_step_sentence(true),
            "tts.prev" => self.tts_step_sentence(false),
            "tts.next_paragraph" => self.tts_step_paragraph(true),
            "tts.prev_paragraph" => self.tts_step_paragraph(false),
            "session.toggle" => {
                let mins = inv.args.first().and_then(|s| s.parse::<u64>().ok());
                self.session_toggle(mins);
            }
            "session.pause" => self.session_pause_toggle(),
            "session.stats" => self.session_show_stats(),
            "picker.themes" => self.open_picker(PickerSource::Themes),
            "picker.keymaps" => self.open_picker(PickerSource::Keymaps),
            "discord.toggle" => {
                self.config.raw.discord.enabled = !self.config.raw.discord.enabled;
                let on = self.config.raw.discord.enabled;
                self.reload_discord_worker();
                self.push_toast(
                    NotifySeverity::Info,
                    "Discord presence",
                    if on { "ON" } else { "OFF" },
                );
            }
            "workspace.save" => self.workspace_save(&inv.args.join(" ")),
            "workspace.load" => self.workspace_load(&inv.args.join(" ")),
            "workspace.delete" => self.workspace_delete(&inv.args.join(" ")),
            "picker.workspaces" => self.open_picker(PickerSource::Workspaces),
            "search.toggle_case" => {
                use crate::config::SearchCaseMode;
                let next = match self.config.raw.search.case_mode {
                    SearchCaseMode::Smart => SearchCaseMode::Sensitive,
                    SearchCaseMode::Sensitive => SearchCaseMode::Insensitive,
                    SearchCaseMode::Insensitive => SearchCaseMode::Smart,
                };
                self.config.raw.search.case_mode = next;
                let label = match next {
                    SearchCaseMode::Smart => "smart",
                    SearchCaseMode::Sensitive => "sensitive",
                    SearchCaseMode::Insensitive => "insensitive",
                };
                self.push_toast(NotifySeverity::Info, "Search case mode", label);
                if !self.search.query.is_empty() {
                    let q = self.search.query.clone();
                    let back = self.search.backward;
                    self.start_search_with_options(q, back, false);
                }
            }
            "search.toggle_whole_word" => {
                self.search_whole_word = !self.search_whole_word;
                self.push_toast(
                    NotifySeverity::Info,
                    "Whole-word search",
                    if self.search_whole_word { "ON" } else { "OFF" },
                );
                if !self.search.query.is_empty() {
                    let q = self.search.query.clone();
                    let back = self.search.backward;
                    self.start_search_with_options(q, back, false);
                }
            }
            "nav.goto_percent" => {
                let pct_opt = inv
                    .args
                    .first()
                    .and_then(|raw| raw.trim().trim_end_matches('%').parse::<f32>().ok())
                    .or_else(|| (repeat > 0).then_some(repeat as f32));
                if let Some(pct) = pct_opt
                    && let Some(buffer_id) = self.active_pane().buffer_id
                    && let Some(buf) = self.buffers.get(buffer_id)
                {
                    let max_p = buf.page_count().saturating_sub(1);
                    let target = ((pct.clamp(0.0, 100.0) / 100.0) * max_p as f32).round() as u32;
                    self.jump_to_page(self.active_slot, target, 0.0, true);
                }
            }
            "dict.ocr" => self.start_ocr_region(true),
            "view.toggle_preserve_images" => {
                let next = !self.active_pane().effective_view().preserve_images;
                self.active_pane_mut().overrides.preserve_images = Some(next);
                if next {
                    self.ensure_visible_page_images(self.active_slot);
                }
                self.persist_pane_doc_state(self.active_slot);
                self.push_toast(
                    NotifySeverity::Info,
                    "Preserve images in dark/sepia",
                    if next { "ON" } else { "OFF" },
                );
            }
            "view.toggle_header" => {
                self.config.raw.view.show_header = !self.config.raw.view.show_header;
                let on = self.config.raw.view.show_header;
                self.push_toast(
                    NotifySeverity::Info,
                    "Header bar",
                    if on { "ON" } else { "OFF" },
                );
            }
            "view.toggle_statusline" => {
                self.config.raw.view.show_statusline = !self.config.raw.view.show_statusline;
                let on = self.config.raw.view.show_statusline;
                self.push_toast(
                    NotifySeverity::Info,
                    "Statusline",
                    if on { "ON" } else { "OFF" },
                );
            }
            "view.toggle_progress_bar" => {
                self.config.raw.view.show_progress_bar = !self.config.raw.view.show_progress_bar;
                let on = self.config.raw.view.show_progress_bar;
                self.push_toast(
                    NotifySeverity::Info,
                    "Progress bar",
                    if on { "ON" } else { "OFF" },
                );
            }
            "file.copy_path" => {
                if let Some(buffer_id) = self.active_pane().buffer_id
                    && let Some(path) = self
                        .buffers
                        .get(buffer_id)
                        .map(|b| b.path.to_string_lossy().into_owned())
                {
                    effects.push(EngineEffect::CopyToClipboard(path.clone()));
                    self.push_toast(NotifySeverity::Ok, "Path copied", path);
                } else {
                    self.push_toast(NotifySeverity::Warn, "No document", "Open a document first");
                }
            }
            "file.reveal" => {
                if let Some(buffer_id) = self.active_pane().buffer_id
                    && let Some(dir) = self
                        .buffers
                        .get(buffer_id)
                        .and_then(|b| b.path.parent())
                        .map(|p| p.to_path_buf())
                {
                    if let Err(err) = open::that_detached(&dir) {
                        tracing::error!(dir = %dir.display(), %err, "file.reveal failed to open folder");
                        self.push_toast(
                            NotifySeverity::Error,
                            "Failed to open folder",
                            err.to_string(),
                        );
                    } else {
                        tracing::info!(dir = %dir.display(), "opened containing folder");
                        self.push_toast(
                            NotifySeverity::Info,
                            "Opening folder",
                            dir.to_string_lossy().into_owned(),
                        );
                    }
                } else {
                    self.push_toast(NotifySeverity::Warn, "No document", "Open a document first");
                }
            }
            "tts.speed_up" => self.tts_adjust_speed(0.1),
            "tts.speed_down" => self.tts_adjust_speed(-0.1),
            "tts.volume_up" => self.tts_adjust_volume(0.1),
            "tts.volume_down" => self.tts_adjust_volume(-0.1),
            "tts.voice" => self.open_picker(PickerSource::TtsVoices),
            "tts.resume" => self.tts_resume_saved(),
            "tts.toggle_chapter_stop" => self.tts_toggle_chapter_stop(),
            "tts.sleep" => {
                let mins = inv
                    .args
                    .first()
                    .and_then(|s| s.parse::<u64>().ok())
                    .or(count.map(|c| c as u64))
                    .unwrap_or_else(|| {
                        if self.tts.sleep_deadline.is_some() {
                            0
                        } else {
                            self.config.raw.tts.default_sleep_minutes
                        }
                    });
                self.tts_set_sleep_minutes(mins);
            }
            "tts.export" => {
                let scope = inv.args.first().map(String::as_str).unwrap_or("page");
                let out_path = inv
                    .args
                    .get(1)
                    .map(|p| crate::config::expand_tilde(Path::new(p)));
                self.tts_export_audio(scope, out_path);
            }
            "tts.download" => self.download_tts_model(),
            "dict.download" => self.download_dict(&inv.args.join(" ")),
            "highlight.add" => {
                if let Some((first, rest)) = inv.args.split_first()
                    && let Some(color) = crate::highlights::HighlightColor::parse(first)
                {
                    self.highlight_add_colored(color, rest.join(" "));
                } else {
                    self.highlight_add(inv.args.join(" "));
                }
            }
            "highlight.set_color" => {
                self.highlight_set_color(inv.args.first().map(String::as_str));
            }
            "highlight.remove" => self.highlight_remove(inv.args.first().map(String::as_str)),
            "highlight.export" => {
                self.highlight_export_markdown_filtered(inv.args.first().map(String::as_str))
            }
            "sys.pipe" => {
                if self.require_open_doc() {
                    self.execute_sys_pipe(&inv.args);
                }
            }
            "pane.split_vertical" => {
                self.split_active();
                self.after_pane_switch();
            }
            "pane.focus_next" => {
                if self.layout.is_dual() {
                    self.active_slot = if self.active_slot == SplitSlot::Primary {
                        SplitSlot::Secondary
                    } else {
                        SplitSlot::Primary
                    };
                    self.after_pane_switch();
                }
            }
            "pane.swap" => {
                self.layout.swap_panes();
                self.after_pane_switch();
                self.schedule_all_pane_renders();
            }
            "pane.toggle_sync_scroll" => {
                self.toggle_sync_scroll();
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
                self.after_pane_switch();
            }
            "buffer.close" => {
                self.close_active_buffer();
                self.after_pane_switch();
            }
            "buffer.welcome" => {
                self.show_welcome_in_slot(self.active_slot);
                self.after_pane_switch();
            }
            _ => {
                tracing::warn!(cmd = %inv.name, "unknown command dispatched");
                self.push_toast(NotifySeverity::Error, "Unknown command", inv.name.clone());
            }
        }
    }
}
