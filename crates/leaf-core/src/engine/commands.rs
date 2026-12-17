use super::*;

impl AppState {
    pub fn enqueue_command(&mut self, inv: CommandInvocation) {
        self.command_queue.push(inv);
    }

    pub fn drain_pending_effects(&mut self) -> Vec<EngineEffect> {
        std::mem::take(&mut self.pending_effects)
    }

    /// Run the queued commands; their effects join the pending queue.
    /// Nothing on this boundary returns an effect list — the UI drains
    /// `drain_pending_effects` once, at its apply point.
    pub fn process_commands(&mut self) {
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
        self.pending_effects = effects;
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
                // Leaf's version derives from Cargo.toml so it cannot
                // drift; component versions stay literal — leaf-core
                // must not depend on iced/wgpu, and the mupdf safe
                // crate exposes no version const.
                let text = format!(
                    "leaf {}\nmupdf 1.27.2 (mupdf crate 0.8.0)\niced 0.15-dev (git 1778a67) · wgpu 30\nlinux · rust reader for PDF / EPUB / CBZ",
                    env!("CARGO_PKG_VERSION")
                );
                let pane = self.active_pane();
                let (viewport_w, viewport_h) = pane.last_viewport;
                let version_w = self.config.raw.floats.version_width;
                let lines: Vec<String> = text.lines().map(str::to_owned).collect();
                self.float = Some(FloatSurfaceState {
                    pane_id: pane.id,
                    tier: FloatTier::Focused,
                    anchor_pane_rect: [
                        ((viewport_w - version_w).max(16.0)) * 0.5,
                        (viewport_h * 0.35).max(16.0),
                        version_w,
                        0.0,
                    ],
                    preferred_w: version_w,
                    preferred_h: self.config.raw.floats.version_height,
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
                        self.open_path_on_worker_in_slot(path, self.active_slot)
                            .map(|_| ())
                    } else {
                        self.open_path_in_active_pane(path).map(|_| ())
                    };
                    if let Err(err) = res {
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
                    self.push_toast(NotifySeverity::Error, "Config reload failed", err);
                }
            },
            "picker.commands" => self.open_picker(PickerSource::Commands),
            "picker.ex" => self.open_picker(PickerSource::ExCommand),
            "picker.buffers" => self.open_picker(PickerSource::Buffers),
            "picker.recent" => self.open_picker(PickerSource::RecentFiles),
            "picker.toc" => {
                if self.require_open_doc() {
                    self.open_picker(PickerSource::Toc);
                }
            }
            "picker.bookmarks" => self.open_picker(PickerSource::Bookmarks),
            "picker.search" => {
                if self.require_open_doc() {
                    self.open_picker(PickerSource::Search);
                }
            }
            "picker.search_backward" => {
                if self.require_open_doc() {
                    self.open_picker(PickerSource::SearchBackward);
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
            "library.toggle_view" => self.with_active_library(|lib, viewport_w, viewport_h| {
                lib.toggle_view_mode(viewport_w, viewport_h)
            }),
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
                }
            }
            "view.set" => {
                self.execute_view_set(&inv.args);
            }
            "view.toggle_zen" => {
                self.zen_mode = !self.zen_mode;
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
                pane.anchor.norm_x = 0.0;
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
                pane.anchor.norm_x = 0.0;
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
                pane.anchor.norm_x = 0.0;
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
                // Pairing flips: a stored row-relative x would mirror.
                pane.anchor.norm_x = 0.0;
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
                self.yank_selection(effects);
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
                if self.require_open_doc() {
                    self.enter_region_select(inv.args.first().cloned());
                }
            }
            "pipe.ocr" => {
                if self.require_open_doc() {
                    self.enter_region_select(Some("ocr".to_owned()));
                }
            }
            "dict.lookup_selection" => {
                if self.require_open_doc() {
                    self.lookup_selection_dict();
                }
            }
            "dict.lookup" => {
                self.lookup_manual_dict(&inv.args.join(" "));
            }
            "dict.import" => {
                self.import_dict_async(&inv.args.join(" "));
            }
            "dict.list" => {
                self.open_dict_list_float();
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
                    self.active_slot = match self.active_slot {
                        SplitSlot::Primary => SplitSlot::Secondary,
                        SplitSlot::Secondary => SplitSlot::Primary,
                    };
                    self.after_pane_switch();
                }
            }
            "pane.focus_left" => {
                if self.layout.is_dual() {
                    self.active_slot = SplitSlot::Primary;
                    self.after_pane_switch();
                }
            }
            "pane.focus_right" => {
                if self.layout.is_dual() {
                    self.active_slot = SplitSlot::Secondary;
                    self.after_pane_switch();
                }
            }
            "pane.swap" => {
                self.layout.swap_panes();
                self.after_pane_switch();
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

    /// Parse a `:set` value, toasting the standard invalid-value
    /// message and returning `None` on failure (callers return).
    fn parse_set_arg<T: std::str::FromStr>(
        &mut self,
        val: &str,
        key: &str,
        title: &str,
        expected: &str,
    ) -> Option<T> {
        match val.parse::<T>() {
            Ok(v) => Some(v),
            Err(_) => {
                self.push_toast(
                    NotifySeverity::Warn,
                    title,
                    format!("Expected {expected} for '{key}', got '{val}'"),
                );
                None
            }
        }
    }

    pub(super) fn execute_view_set(&mut self, args: &[String]) {
        if args.len() < 2 {
            self.push_toast(
                NotifySeverity::Warn,
                "Usage: :set <key> <value>",
                "Keys: shader, spread, spread_offset, direction, scroll_mode, zen, smooth_scroll, font_family, scroll_step_px, zoom_step, wheel_zoom_step, half_page_ratio, wheel_scroll_px, prefetch_pages, search.wrap, epub.enabled|font_family|font_size|page_width|page_height|margin",
            );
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
                    self.push_toast(
                        NotifySeverity::Warn,
                        "Invalid shader",
                        format!("Expected none|dark|sepia, got '{val}'"),
                    );
                }
            },
            "spread" => match val {
                "single" => {
                    pane.overrides.spread = Some(SpreadMode::Single);
                    pane.anchor.norm_x = 0.0;
                    self.schedule_renders_for_slot(self.active_slot);
                }
                "dual" => {
                    pane.overrides.spread = Some(SpreadMode::Dual);
                    pane.anchor.norm_x = 0.0;
                    self.schedule_renders_for_slot(self.active_slot);
                }
                _ => {}
            },
            "direction" => match val {
                "ltr" => {
                    pane.overrides.direction = Some(ReadingDirection::Ltr);
                    pane.anchor.norm_x = 0.0;
                    self.schedule_renders_for_slot(self.active_slot);
                }
                "rtl" => {
                    pane.overrides.direction = Some(ReadingDirection::Rtl);
                    pane.anchor.norm_x = 0.0;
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
            "zen" | "zen_mode" => {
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
            "epub.font_family" => {
                let family = args[1..].join(" ");
                self.config.raw.epub.font_family = family.trim().to_owned();
                crate::buffer::set_epub_font_family(if self.config.raw.epub.enabled {
                    self.config.raw.epub.font_family.clone().into()
                } else {
                    None
                });
                self.reflow_open_epubs();
            }
            "epub.enabled" => {
                let Some(enabled) = self.parse_set_arg(val, key, "Invalid value", "true/false")
                else {
                    return;
                };
                self.config.raw.epub.enabled = enabled;
                crate::buffer::set_epub_font_family(if enabled {
                    self.config.raw.epub.font_family.clone().into()
                } else {
                    None
                });
                self.reflow_open_epubs();
            }
            "epub.font_size" | "epub.page_width" | "epub.page_height" | "epub.margin" => {
                let Some(v) = self.parse_set_arg(val, key, "Invalid number", "float") else {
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
                self.reflow_open_epubs();
            }
            "scroll_step_px" | "zoom_step" | "wheel_zoom_step" | "half_page_ratio"
            | "wheel_scroll_px" => {
                let Some(v) = self.parse_set_arg(val, key, "Invalid number", "float") else {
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
                let Some(v) = self.parse_set_arg(val, key, "Invalid number", "integer") else {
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
                self.push_toast(
                    NotifySeverity::Warn,
                    "Unknown option",
                    format!("Unrecognized :set key '{key}'"),
                );
            }
        }
        // view changes can move the largest visible page.
        self.refresh_active_page(self.active_slot);
    }

    pub(super) fn execute_sys_pipe(&mut self, args: &[String]) {
        if args.is_empty() {
            self.push_toast(
                NotifySeverity::Warn,
                "Usage: :pipe [--region] <name>",
                "No pipe name supplied",
            );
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
            self.push_toast(
                NotifySeverity::Error,
                "Unknown pipe",
                format!("No [pipes.{name}] configured in config.toml"),
            );
            return;
        }

        if is_region {
            self.enter_region_select(Some(name));
        } else {
            self.launch_pipe(&name, None);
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

    pub(super) fn launch_pipe(&mut self, name: &str, temp_crop: Option<PathBuf>) {
        let Some(cfg) = self.resolve_pipe_config(name) else {
            return;
        };
        let (source_page, file_str, buffer_id) = {
            let pane = self.active_pane();
            let Some(buffer_id) = pane.buffer_id else {
                self.push_toast(
                    NotifySeverity::Warn,
                    "No open buffer",
                    "Open a document before running sys.pipe",
                );
                return;
            };
            let file_s = self
                .buffers
                .get(buffer_id)
                .map(|b| b.path.to_string_lossy().into_owned())
                .unwrap_or_default();
            (pane.active_page, file_s, buffer_id)
        };
        let sel_text = if let Some(sel) = self.selection.clone() {
            self.selection_yank_text(&sel).unwrap_or_default()
        } else if let Some((first, last)) = self.visual_bounds() {
            self.visual_range_text(first, last, false)
        } else {
            String::new()
        };
        let page_text = if let Some(text) = self.ensure_page_text(buffer_id, source_page) {
            crate::text::normalize_selected_text(&text.chars)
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
