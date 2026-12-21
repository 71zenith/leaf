use super::{ConfigFile, clamp_finite};

impl ConfigFile {
    /// Clamp / reset non-finite (`NaN`/`inf`) or extreme numeric fields at config load
    /// so untrusted/typo values cannot poison scroll anchors, MuPDF layout, or sleep timers.
    pub fn sanitize(&mut self) {
        // Non-finite fallbacks come from the embedded defaults (the
        // single source in defaults/config.toml), never literals here.
        let defaults = ConfigFile::default();
        macro_rules! clamp {
            ($sec:ident . $field:ident, $lo:expr, $hi:expr) => {
                self.$sec.$field = clamp_finite(self.$sec.$field, defaults.$sec.$field, $lo, $hi);
            };
        }
        macro_rules! clamp_font {
            ($($field:ident),+ $(,)?) => {
                $(
                    self.theme.font_sizes.$field = clamp_finite(
                        self.theme.font_sizes.$field,
                        defaults.theme.font_sizes.$field,
                        6.0,
                        64.0,
                    );
                )+
            };
        }

        self.general.which_key_delay_ms = self.general.which_key_delay_ms.min(10_000);
        self.general.which_key_hide_delay_ms = self.general.which_key_hide_delay_ms.min(30_000);
        self.general.toast_max_items = self.general.toast_max_items.clamp(1, 20);
        self.general.reload_debounce_ms = self.general.reload_debounce_ms.clamp(50, 2000);
        self.general.hover_grace_ms = self.general.hover_grace_ms.min(10_000);
        self.general.toast_duration_ms = self.general.toast_duration_ms.clamp(250, 30_000);
        self.general.toast_error_duration_ms =
            self.general.toast_error_duration_ms.clamp(500, 60_000);
        if self.general.hint_chars.trim().chars().count() < 4 {
            self.general.hint_chars = defaults.general.hint_chars.clone();
        }
        clamp!(general.min_hint_image_pt, 0.0, 200.0);
        clamp!(general.fallback_viewport_width, 320.0, 7680.0);
        clamp!(general.fallback_viewport_height, 240.0, 4320.0);
        self.general.visual_walk_cap = self.general.visual_walk_cap.clamp(1, 512);
        self.general.visual_probe_cap = self.general.visual_probe_cap.clamp(1, 1024);

        clamp!(window.width, 320.0, 7680.0);
        clamp!(window.height, 240.0, 4320.0);

        clamp!(view.scroll_step_px, 1.0, 2000.0);
        clamp!(view.edge_scroll_px, 0.0, 200.0);
        self.view.edge_scroll_ms = self.view.edge_scroll_ms.clamp(10, 500);
        clamp!(view.wheel_scroll_px, 1.0, 2000.0);
        clamp!(view.smooth_scroll_speed, 4.0, 120.0);
        clamp!(view.half_page_ratio, 0.1, 1.0);
        clamp!(view.zoom_step, 1.01, 3.0);
        clamp!(view.wheel_zoom_step, 1.01, 3.0);
        clamp!(view.min_zoom, 0.05, 1.0);
        clamp!(view.max_zoom, 1.5, 16.0);
        if self.view.max_zoom < self.view.min_zoom {
            self.view.max_zoom = (self.view.min_zoom * 2.0).max(1.5);
        }
        clamp!(view.page_gap_px, 0.0, 120.0);
        clamp!(view.pane_padding_px, 0.0, 200.0);
        clamp!(view.overscroll_ratio, 0.0, 0.9);

        self.search.debounce_ms = self.search.debounce_ms.min(10_000);
        self.search.max_hits = self.search.max_hits.clamp(50, 20_000);

        clamp!(magnify.default_zoom, 1.5, 6.0);
        clamp!(magnify.min_zoom, 1.0, 4.0);
        clamp!(magnify.max_zoom, self.magnify.min_zoom.max(1.0), 12.0);
        clamp!(magnify.jitter_px, 0.0, 64.0);
        clamp!(
            magnify.default_zoom,
            self.magnify.min_zoom,
            self.magnify.max_zoom
        );
        clamp!(magnify.zoom_step, 0.1, 2.0);
        clamp!(magnify.width, 120.0, 900.0);
        clamp!(magnify.height, 80.0, 700.0);
        clamp!(magnify.nudge_px, 1.0, 200.0);
        clamp!(magnify.box_min_width, 40.0, 400.0);
        clamp!(magnify.box_min_height, 30.0, 300.0);
        clamp!(magnify.box_max_width, self.magnify.box_min_width, 1600.0);
        clamp!(magnify.box_max_height, self.magnify.box_min_height, 1200.0);

        self.picker.visible_rows = self.picker.visible_rows.clamp(4, 48);
        clamp!(picker.max_width, 320.0, 1600.0);

        self.epub.font_family = self.epub.font_family.trim().to_owned();
        clamp!(epub.page_width, 100.0, 4000.0);
        clamp!(epub.page_height, 100.0, 4000.0);
        clamp!(epub.margin, 0.0, 200.0);
        clamp!(epub.font_size, 4.0, 128.0);

        clamp!(mouse.click_drag_px, 0.5, 50.0);
        self.mouse.double_click_ms = self.mouse.double_click_ms.clamp(50, 2000);
        clamp!(mouse.double_click_px, 0.5, 50.0);
        clamp!(mouse.edge_step_ratio, 0.02, 0.5);

        self.render.worker_threads = self.render.worker_threads.clamp(1, 4);
        self.render.text_cache_pages = self.render.text_cache_pages.clamp(16, 4096);
        self.render.link_cache_pages = self.render.link_cache_pages.clamp(16, 4096);
        self.render.display_list_cache = self.render.display_list_cache.clamp(1, 64);
        self.render.worker_doc_cache = self.render.worker_doc_cache.clamp(4, 256);
        self.render.worker_text_cache = self.render.worker_text_cache.clamp(64, 8192);
        self.render.search_throttle_pages = self.render.search_throttle_pages.clamp(1, 1024);
        self.render.completion_capacity = self.render.completion_capacity.clamp(4, 1024);
        self.render.max_texture_edge = self.render.max_texture_edge.clamp(2560, 3072);
        self.render.prefetch_pages = self.render.prefetch_pages.min(64);
        self.render.vram_budget_mb = self.render.vram_budget_mb.clamp(32, 8192);
        self.render.ram_budget_mb = self.render.ram_budget_mb.clamp(32, 8192);
        self.render.region_copy_dpi = self.render.region_copy_dpi.clamp(72, 600);
        self.render.region_copy_max_edge = self.render.region_copy_max_edge.clamp(200, 4096);
        self.render.measure_max_pages = self.render.measure_max_pages.clamp(16, 1024);
        self.render.measure_anchor_window = self.render.measure_anchor_window.clamp(0, 128);

        clamp!(calibre.card_width, 110.0, 280.0);
        self.discord.debounce_secs = self.discord.debounce_secs.clamp(1, 300);
        self.dict.max_phrase_words = self.dict.max_phrase_words.clamp(1, 8);
        self.dict.scan_context_lines = self.dict.scan_context_lines.min(8);
        clamp!(dict.float_max_width, 220.0, 1000.0);
        clamp!(dict.float_max_height, 160.0, 900.0);

        self.tts.voice = self.tts.voice.trim().to_owned();
        if self.tts.voice.is_empty() {
            self.tts.voice = defaults.tts.voice.clone();
        }
        clamp!(tts.speed, 0.5, 2.0);
        clamp!(tts.volume, 0.0, 2.0);
        clamp!(tts.header_margin, 0.0, 0.25);
        clamp!(tts.footer_margin, 0.0, 0.25);

        clamp!(floats.version_width, 120.0, 1200.0);
        clamp!(floats.version_height, 80.0, 900.0);
        clamp!(floats.pipe_width, 120.0, 1200.0);
        clamp!(floats.pipe_height, 80.0, 900.0);
        clamp!(floats.settings_width, 120.0, 1200.0);
        clamp!(floats.settings_height, 80.0, 900.0);
        clamp!(floats.peek_link_width, 120.0, 1200.0);
        clamp!(floats.peek_link_height, 80.0, 900.0);
        clamp!(floats.peek_footnote_width, 120.0, 1200.0);
        clamp!(floats.peek_footnote_height, 80.0, 900.0);
        clamp!(floats.peek_anchor_width, 120.0, 1200.0);
        clamp!(floats.peek_anchor_height, 8.0, 200.0);
        clamp!(floats.hover_anchor_width, 8.0, 400.0);
        clamp!(floats.hover_anchor_height, 8.0, 200.0);
        clamp!(floats.dict_anchor_width, 8.0, 400.0);
        clamp!(floats.dict_anchor_height, 8.0, 200.0);
        clamp!(floats.dict_list_width, 120.0, 1200.0);
        clamp!(floats.dict_list_height, 80.0, 900.0);

        clamp_font!(
            header_title,
            header_chapter,
            statusline,
            float_footer,
            which_key,
            notify_title,
            notify_body,
            picker_prompt,
            picker_label,
            picker_marginalia,
        );
    }
}
