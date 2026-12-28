use super::*;

fn parse_bool_logged(key: &str, val: &str) -> Option<bool> {
    val.parse::<bool>().ok().or_else(|| {
        tracing::warn!(key, val, "invalid bool value in :set");
        None
    })
}

impl AppState {
    fn parse_set_arg<T: std::str::FromStr>(
        &mut self,
        val: &str,
        key: &str,
        title: &str,
        expected: &str,
    ) -> Option<T> {
        val.parse::<T>().ok().or_else(|| {
            tracing::warn!(key, val, expected, "invalid :set argument");
            self.toast_warn(
                title,
                format!("Expected {expected} for '{key}', got '{val}'"),
            );
            None
        })
    }

    fn apply_epub_font_setting(&mut self) {
        let fam = self
            .config
            .raw
            .epub
            .enabled
            .then(|| self.config.raw.epub.font_family.clone());
        crate::buffer::set_epub_font_family(fam);
        self.reflow_open_epubs();
    }

    pub(super) fn execute_view_set(&mut self, args: &[String]) {
        if args.len() < 2 {
            self.toast_warn(
                "Usage: :set <key> <value>",
                "Keys: shader, preserve_images, highlight_color, spread, spread_offset, direction, scroll_mode, crop_margins, sync_scroll, zen, smooth_scroll, show_header, show_statusline, show_progress_bar, font_family, scroll_step_px, zoom_step, wheel_zoom_step, half_page_ratio, wheel_scroll_px, prefetch_pages, search.wrap, search.whole_word, dict.ocr_pipe, epub.enabled|font_family|font_size|page_width|page_height|margin",
            );
            return;
        }
        let (key, val) = (args[0].as_str(), args[1].as_str());
        tracing::info!(key, val, "applying :set option");
        let pane = self.active_pane_mut();
        match key {
            "shader" => match val {
                "none" => {
                    pane.overrides.shader = Some(ShaderMode::None);
                    self.persist_pane_doc_state(self.active_slot);
                }
                "dark" | "sepia" => {
                    pane.overrides.shader = Some(if val == "dark" {
                        ShaderMode::Dark
                    } else {
                        ShaderMode::Sepia
                    });
                    self.persist_pane_doc_state(self.active_slot);
                    self.ensure_visible_page_images(self.active_slot);
                }
                _ => {
                    tracing::warn!(key, val, "invalid shader value in :set");
                    self.toast_warn(
                        "Invalid shader",
                        format!("Expected none|dark|sepia, got '{val}'"),
                    );
                }
            },
            "preserve_images" => match val {
                "true" | "on" | "1" => {
                    pane.overrides.preserve_images = Some(true);
                    self.persist_pane_doc_state(self.active_slot);
                    self.ensure_visible_page_images(self.active_slot);
                }
                "false" | "off" | "0" => {
                    pane.overrides.preserve_images = Some(false);
                    self.persist_pane_doc_state(self.active_slot);
                }
                _ => {
                    tracing::warn!(key, val, "invalid preserve_images value in :set");
                    self.toast_warn(
                        "Invalid preserve_images",
                        format!("Expected true|false, got '{val}'"),
                    );
                }
            },
            "spread" => match val {
                "single" | "dual" => {
                    pane.overrides.spread = Some(if val == "single" {
                        SpreadMode::Single
                    } else {
                        SpreadMode::Dual
                    });
                    pane.anchor.norm_x = 0.0;
                    self.persist_pane_doc_state(self.active_slot);
                    self.schedule_renders_for_slot(self.active_slot);
                }
                _ => tracing::warn!(key, val, "invalid spread value in :set"),
            },
            "direction" => match val {
                "ltr" | "rtl" => {
                    pane.overrides.direction = Some(if val == "ltr" {
                        ReadingDirection::Ltr
                    } else {
                        ReadingDirection::Rtl
                    });
                    pane.anchor.norm_x = 0.0;
                    self.persist_pane_doc_state(self.active_slot);
                    self.schedule_renders_for_slot(self.active_slot);
                }
                _ => tracing::warn!(key, val, "invalid direction value in :set"),
            },
            "scroll_mode" => match val {
                "continuous" | "paged" => {
                    pane.overrides.scroll_mode = Some(if val == "continuous" {
                        ScrollMode::Continuous
                    } else {
                        ScrollMode::Paged
                    });
                    self.persist_pane_doc_state(self.active_slot);
                    self.schedule_renders_for_slot(self.active_slot);
                }
                _ => tracing::warn!(key, val, "invalid scroll_mode value in :set"),
            },
            "spread_offset" => {
                if let Some(b) = parse_bool_logged(key, val) {
                    pane.overrides.spread_offset = Some(b);
                    self.persist_pane_doc_state(self.active_slot);
                    self.schedule_renders_for_slot(self.active_slot);
                }
            }
            "zen" | "zen_mode" => {
                if let Some(b) = parse_bool_logged(key, val) {
                    self.flags.zen_mode = b;
                }
            }
            "smooth_scroll" => {
                if let Some(b) = parse_bool_logged(key, val) {
                    pane.overrides.smooth_scroll = Some(b);
                    if !b {
                        pane.stop_smooth_scroll();
                    }
                    self.persist_pane_doc_state(self.active_slot);
                }
            }
            "auto_hide_cursor" => {
                if let Some(b) = parse_bool_logged(key, val) {
                    self.config.raw.general.auto_hide_cursor = b;
                }
            }
            "cursor_hide_delay_ms" => {
                let Some(v) = self.parse_set_arg(val, key, "Invalid number", "integer") else {
                    return;
                };
                self.config.raw.general.cursor_hide_delay_ms = v;
                self.config.raw.sanitize();
            }
            "font_family" => {
                let family = args[1..].join(" ");
                if !family.trim().is_empty() {
                    self.config.raw.theme.font_family = family;
                }
            }
            "epub.font_family" => {
                self.config.raw.epub.font_family = args[1..].join(" ").trim().to_owned();
                self.apply_epub_font_setting();
            }
            "epub.enabled" => {
                let Some(enabled) = self.parse_set_arg(val, key, "Invalid value", "true/false")
                else {
                    return;
                };
                self.config.raw.epub.enabled = enabled;
                self.apply_epub_font_setting();
            }
            "epub.font_size"
            | "epub.page_width"
            | "epub.page_height"
            | "epub.margin"
            | "scroll_step_px"
            | "auto_scroll_speed_px"
            | "auto_scroll_step_px"
            | "zoom_step"
            | "wheel_zoom_step"
            | "half_page_ratio"
            | "wheel_scroll_px" => {
                let Some(v) = self.parse_set_arg(val, key, "Invalid number", "float") else {
                    return;
                };
                let epub = &mut self.config.raw.epub;
                let view = &mut self.config.raw.view;
                match key {
                    "epub.font_size" => epub.font_size = v,
                    "epub.page_width" => epub.page_width = v,
                    "epub.page_height" => epub.page_height = v,
                    "epub.margin" => epub.margin = v,
                    "scroll_step_px" => view.scroll_step_px = v,
                    "auto_scroll_speed_px" => view.auto_scroll_speed_px = v,
                    "auto_scroll_step_px" => view.auto_scroll_step_px = v,
                    "zoom_step" => view.zoom_step = v,
                    "wheel_zoom_step" => view.wheel_zoom_step = v,
                    "half_page_ratio" => view.half_page_ratio = v,
                    _ => view.wheel_scroll_px = v,
                }
                self.config.raw.sanitize();
                let step_px = self.config.raw.view.scroll_step_px;
                for pane in self.layout.iter_mut() {
                    pane.base_view.scroll_step_px = step_px;
                }
                if key.starts_with("epub.") {
                    self.reflow_open_epubs();
                }
            }
            "prefetch_pages" => {
                let Some(v) = self.parse_set_arg(val, key, "Invalid number", "integer") else {
                    return;
                };
                self.config.raw.render.prefetch_pages = v;
                self.config.raw.sanitize();
            }
            "search.wrap" => {
                if let Some(b) = parse_bool_logged(key, val) {
                    self.config.raw.search.wrap = b;
                }
            }
            "search.whole_word" | "whole_word" => {
                if let Some(b) = parse_bool_logged(key, val) {
                    self.config.raw.search.whole_word = b;
                    self.sel_vis.search_whole_word = b;
                }
            }
            "highlight_color" | "view.highlight_color" => {
                match crate::highlights::HighlightColor::parse(val) {
                    Some(c) => self.config.raw.view.highlight_color = c,
                    None => {
                        tracing::warn!(key, val, "invalid highlight_color in :set");
                        self.toast_warn(
                            "Invalid highlight_color",
                            format!("Expected yellow|green|blue|red|purple, got '{val}'"),
                        );
                    }
                }
            }
            "show_header" => {
                if let Some(b) = parse_bool_logged(key, val) {
                    self.config.raw.view.show_header = b;
                }
            }
            "show_statusline" => {
                if let Some(b) = parse_bool_logged(key, val) {
                    self.config.raw.view.show_statusline = b;
                }
            }
            "show_progress_bar" => {
                if let Some(b) = parse_bool_logged(key, val) {
                    self.config.raw.view.show_progress_bar = b;
                }
            }
            "crop_margins" => {
                if let Some(b) = parse_bool_logged(key, val) {
                    self.config.raw.view.crop_margins = b;
                    self.flags.crop_margins = b;
                    self.active_pane_mut().overrides.crop_margins = Some(b);
                    if b && let Some(buffer_id) = self.active_pane().buffer_id {
                        let page = self.active_pane().active_page;
                        self.ensure_page_text(buffer_id, page);
                    }
                    self.persist_pane_doc_state(self.active_slot);
                    self.schedule_all_pane_renders();
                    self.stage_visible_gpu_tiles(false);
                }
            }
            "sync_scroll" => {
                if let Some(b) = parse_bool_logged(key, val) {
                    self.config.raw.view.sync_scroll = b;
                    self.flags.sync_scroll = b;
                }
            }
            "dict.ocr_pipe" => {
                self.config.raw.dict.ocr_pipe = val.trim().to_owned();
                self.config.raw.sanitize();
            }
            _ => {
                tracing::warn!(key, "unknown :set option");
                self.toast_warn("Unknown option", format!("Unrecognized :set key '{key}'"));
            }
        }
        // View changes can move the largest visible page.
        self.refresh_active_page(self.active_slot);
    }

    pub(super) fn execute_sys_pipe(&mut self, args: &[String]) {
        if args.is_empty() {
            self.toast_warn("Usage: :pipe [--region] <name>", "No pipe name supplied");
            return;
        }
        let (is_region, name) = if args[0] == "--region" {
            let Some(n) = args.get(1) else {
                self.enter_region_select(None);
                return;
            };
            (true, n.clone())
        } else {
            (
                self.resolve_pipe_config(&args[0]).is_some_and(|p| p.region),
                args[0].clone(),
            )
        };
        if self.resolve_pipe_config(&name).is_none() {
            tracing::warn!(pipe = %name, "unknown sys.pipe requested");
            self.toast_error(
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
        if self.ipc_block_unsafe {
            tracing::warn!(pipe = %name, "blocked unsafe pipe launch over IPC");
            self.toast_warn(
                "Blocked over IPC",
                format!("pipe '{name}' requires --ipc-allow-unsafe"),
            );
            return;
        }
        let output_override = self.pipe.region_output_override.take();
        let Some(mut cfg) = self.resolve_pipe_config(name) else {
            tracing::warn!(pipe = %name, "launch_pipe called for unknown pipe");
            return;
        };
        if let Some(ov) = output_override {
            cfg.output = Some(ov);
        }
        let (source_page, file_str, buffer_id) = {
            let pane = self.active_pane();
            let Some(buffer_id) = pane.buffer_id else {
                tracing::warn!(pipe = %name, "sys.pipe aborted: no open buffer");
                self.toast_warn("No open buffer", "Open a document before running sys.pipe");
                return;
            };
            let file_s = self
                .buffers
                .get(buffer_id)
                .map(|b| b.path.to_string_lossy().into_owned())
                .unwrap_or_default();
            (pane.active_page, file_s, buffer_id)
        };
        let sel_text = self.active_selection().map(|s| s.text).unwrap_or_default();
        let page_text = self
            .ensure_page_text(buffer_id, source_page)
            .map(|t| crate::text::normalize_selected_text(&t.chars))
            .unwrap_or_default();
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
        self.pipe.seq += 1;
        let seq = self.pipe.seq;
        self.pipe.active = Some((name.to_owned(), seq));
        tracing::info!(pipe = %name, seq, page = source_page + 1, has_region_crop = temp_crop.is_some(), sel_len = tokens.selection.len(), "launching sys.pipe");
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
