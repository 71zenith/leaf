use super::*;

impl AppState {
    /// Parse a `:set` value, toasting on failure and returning `None` (callers return).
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
                tracing::warn!(key, val, expected, "invalid :set argument");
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
                "Keys: shader, preserve_images, highlight_color, spread, spread_offset, direction, scroll_mode, crop_margins, sync_scroll, zen, smooth_scroll, show_header, show_statusline, show_progress_bar, font_family, scroll_step_px, zoom_step, wheel_zoom_step, half_page_ratio, wheel_scroll_px, prefetch_pages, search.wrap, search.whole_word, dict.ocr_pipe, epub.enabled|font_family|font_size|page_width|page_height|margin",
            );
            return;
        }
        let key = args[0].as_str();
        let val = args[1].as_str();
        tracing::info!(key, val, "applying :set option");
        let pane = self.active_pane_mut();
        match key {
            "shader" => match val {
                "none" => pane.overrides.shader = Some(ShaderMode::None),
                "dark" => {
                    pane.overrides.shader = Some(ShaderMode::Dark);
                    self.ensure_visible_page_images(self.active_slot);
                }
                "sepia" => {
                    pane.overrides.shader = Some(ShaderMode::Sepia);
                    self.ensure_visible_page_images(self.active_slot);
                }
                _ => {
                    tracing::warn!(key, val, "invalid shader value in :set");
                    self.push_toast(
                        NotifySeverity::Warn,
                        "Invalid shader",
                        format!("Expected none|dark|sepia, got '{val}'"),
                    );
                }
            },
            "preserve_images" => match val {
                "true" | "on" | "1" => {
                    pane.overrides.preserve_images = Some(true);
                    self.ensure_visible_page_images(self.active_slot);
                }
                "false" | "off" | "0" => pane.overrides.preserve_images = Some(false),
                _ => {
                    tracing::warn!(key, val, "invalid preserve_images value in :set");
                    self.push_toast(
                        NotifySeverity::Warn,
                        "Invalid preserve_images",
                        format!("Expected true|false, got '{val}'"),
                    );
                }
            },
            "spread" => {
                let mode = match val {
                    "single" => Some(SpreadMode::Single),
                    "dual" => Some(SpreadMode::Dual),
                    _ => None,
                };
                if let Some(m) = mode {
                    pane.overrides.spread = Some(m);
                    pane.anchor.norm_x = 0.0;
                    self.schedule_renders_for_slot(self.active_slot);
                } else {
                    tracing::warn!(key, val, "invalid spread value in :set");
                }
            }
            "direction" => {
                let dir = match val {
                    "ltr" => Some(ReadingDirection::Ltr),
                    "rtl" => Some(ReadingDirection::Rtl),
                    _ => None,
                };
                if let Some(d) = dir {
                    pane.overrides.direction = Some(d);
                    pane.anchor.norm_x = 0.0;
                    self.schedule_renders_for_slot(self.active_slot);
                } else {
                    tracing::warn!(key, val, "invalid direction value in :set");
                }
            }
            "scroll_mode" => {
                let mode = match val {
                    "continuous" => Some(ScrollMode::Continuous),
                    "paged" => Some(ScrollMode::Paged),
                    _ => None,
                };
                if let Some(m) = mode {
                    pane.overrides.scroll_mode = Some(m);
                    self.schedule_renders_for_slot(self.active_slot);
                } else {
                    tracing::warn!(key, val, "invalid scroll_mode value in :set");
                }
            }
            "spread_offset" => {
                if let Ok(b) = val.parse::<bool>() {
                    pane.overrides.spread_offset = Some(b);
                    self.schedule_renders_for_slot(self.active_slot);
                } else {
                    tracing::warn!(key, val, "invalid bool value in :set");
                }
            }
            "zen" | "zen_mode" => {
                if let Ok(b) = val.parse::<bool>() {
                    self.zen_mode = b;
                } else {
                    tracing::warn!(key, val, "invalid bool value in :set");
                }
            }
            "smooth_scroll" => {
                if let Ok(b) = val.parse::<bool>() {
                    pane.overrides.smooth_scroll = Some(b);
                    if !b {
                        pane.stop_smooth_scroll();
                    }
                } else {
                    tracing::warn!(key, val, "invalid bool value in :set");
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
            "epub.font_size" | "epub.page_width" | "epub.page_height" | "epub.margin"
            | "scroll_step_px" | "zoom_step" | "wheel_zoom_step" | "half_page_ratio"
            | "wheel_scroll_px" => {
                let Some(v) = self.parse_set_arg(val, key, "Invalid number", "float") else {
                    return;
                };
                let is_epub = key.starts_with("epub.");
                match key {
                    "epub.font_size" => self.config.raw.epub.font_size = v,
                    "epub.page_width" => self.config.raw.epub.page_width = v,
                    "epub.page_height" => self.config.raw.epub.page_height = v,
                    "epub.margin" => self.config.raw.epub.margin = v,
                    "scroll_step_px" => self.config.raw.view.scroll_step_px = v,
                    "zoom_step" => self.config.raw.view.zoom_step = v,
                    "wheel_zoom_step" => self.config.raw.view.wheel_zoom_step = v,
                    "half_page_ratio" => self.config.raw.view.half_page_ratio = v,
                    _ => self.config.raw.view.wheel_scroll_px = v,
                }
                self.config.raw.sanitize();
                let step_px = self.config.raw.view.scroll_step_px;
                for pane in self.layout.iter_mut() {
                    pane.base_view.scroll_step_px = step_px;
                }
                if is_epub {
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
                if let Ok(b) = val.parse::<bool>() {
                    self.config.raw.search.wrap = b;
                } else {
                    tracing::warn!(key, val, "invalid bool value in :set");
                }
            }
            "search.whole_word" | "whole_word" => {
                if let Ok(b) = val.parse::<bool>() {
                    self.config.raw.search.whole_word = b;
                    self.search_whole_word = b;
                } else {
                    tracing::warn!(key, val, "invalid bool value in :set");
                }
            }
            "highlight_color" | "view.highlight_color" => {
                if let Some(c) = crate::highlights::HighlightColor::parse(val) {
                    self.config.raw.view.highlight_color = c;
                } else {
                    tracing::warn!(key, val, "invalid highlight_color in :set");
                    self.push_toast(
                        NotifySeverity::Warn,
                        "Invalid highlight_color",
                        format!("Expected yellow|green|blue|red|purple, got '{val}'"),
                    );
                }
            }
            "show_header" => {
                if let Ok(b) = val.parse::<bool>() {
                    self.config.raw.view.show_header = b;
                } else {
                    tracing::warn!(key, val, "invalid bool value in :set");
                }
            }
            "show_statusline" => {
                if let Ok(b) = val.parse::<bool>() {
                    self.config.raw.view.show_statusline = b;
                } else {
                    tracing::warn!(key, val, "invalid bool value in :set");
                }
            }
            "show_progress_bar" => {
                if let Ok(b) = val.parse::<bool>() {
                    self.config.raw.view.show_progress_bar = b;
                } else {
                    tracing::warn!(key, val, "invalid bool value in :set");
                }
            }
            "crop_margins" => {
                if let Ok(b) = val.parse::<bool>() {
                    self.config.raw.view.crop_margins = b;
                    self.crop_margins = b;
                    self.active_pane_mut().overrides.crop_margins = Some(b);
                    if b {
                        let pane = self.active_pane();
                        if let Some(buffer_id) = pane.buffer_id {
                            let page = pane.active_page;
                            self.ensure_page_text(buffer_id, page);
                        }
                    }
                    self.persist_pane_doc_state(self.active_slot);
                    self.stage_visible_gpu_tiles(false);
                } else {
                    tracing::warn!(key, val, "invalid bool value in :set");
                }
            }
            "sync_scroll" => {
                if let Ok(b) = val.parse::<bool>() {
                    self.config.raw.view.sync_scroll = b;
                    self.sync_scroll = b;
                } else {
                    tracing::warn!(key, val, "invalid bool value in :set");
                }
            }
            "dict.ocr_pipe" => {
                self.config.raw.dict.ocr_pipe = val.trim().to_owned();
                self.config.raw.sanitize();
            }
            _ => {
                tracing::warn!(key, "unknown :set option");
                self.push_toast(
                    NotifySeverity::Warn,
                    "Unknown option",
                    format!("Unrecognized :set key '{key}'"),
                );
            }
        }
        // View changes can move the largest visible page.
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
            tracing::warn!(pipe = %name, "unknown sys.pipe requested");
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
        let output_override = self.region_output_override.take();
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
        let sel_text = self.active_selection().map(|s| s.text).unwrap_or_default();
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
        tracing::info!(
            pipe = %name,
            seq,
            page = source_page + 1,
            has_region_crop = temp_crop.is_some(),
            sel_len = tokens.selection.len(),
            "launching sys.pipe"
        );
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
