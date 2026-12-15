use super::{ConfigFile, clamp_finite};

impl ConfigFile {
    /// Clamp / reset non-finite (`NaN`/`inf`) or extreme numeric fields at config load
    /// so untrusted/typo values cannot poison scroll anchors, MuPDF layout, or sleep timers.
    pub fn sanitize(&mut self) {
        // Non-finite fallbacks come from the embedded defaults (the
        // single source in defaults/config.toml), never literals here.
        let defaults = ConfigFile::default();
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
        self.general.min_hint_image_pt = clamp_finite(
            self.general.min_hint_image_pt,
            defaults.general.min_hint_image_pt,
            0.0,
            200.0,
        );
        self.general.fallback_viewport_width = clamp_finite(
            self.general.fallback_viewport_width,
            defaults.general.fallback_viewport_width,
            320.0,
            7680.0,
        );
        self.general.fallback_viewport_height = clamp_finite(
            self.general.fallback_viewport_height,
            defaults.general.fallback_viewport_height,
            240.0,
            4320.0,
        );
        self.general.visual_walk_cap = self.general.visual_walk_cap.clamp(1, 512);
        self.general.visual_probe_cap = self.general.visual_probe_cap.clamp(1, 1024);

        self.window.width = clamp_finite(self.window.width, defaults.window.width, 320.0, 7680.0);
        self.window.height =
            clamp_finite(self.window.height, defaults.window.height, 240.0, 4320.0);

        self.view.scroll_step_px = clamp_finite(
            self.view.scroll_step_px,
            defaults.view.scroll_step_px,
            1.0,
            2000.0,
        );
        self.view.edge_scroll_px = clamp_finite(
            self.view.edge_scroll_px,
            defaults.view.edge_scroll_px,
            0.0,
            200.0,
        );
        self.view.edge_scroll_ms = self.view.edge_scroll_ms.clamp(10, 500);
        self.view.wheel_scroll_px = clamp_finite(
            self.view.wheel_scroll_px,
            defaults.view.wheel_scroll_px,
            1.0,
            2000.0,
        );
        self.view.smooth_scroll_speed = clamp_finite(
            self.view.smooth_scroll_speed,
            defaults.view.smooth_scroll_speed,
            4.0,
            120.0,
        );
        self.view.half_page_ratio = clamp_finite(
            self.view.half_page_ratio,
            defaults.view.half_page_ratio,
            0.1,
            1.0,
        );
        self.view.zoom_step = clamp_finite(self.view.zoom_step, defaults.view.zoom_step, 1.01, 3.0);
        self.view.wheel_zoom_step = clamp_finite(
            self.view.wheel_zoom_step,
            defaults.view.wheel_zoom_step,
            1.01,
            3.0,
        );
        self.view.min_zoom = clamp_finite(self.view.min_zoom, defaults.view.min_zoom, 0.05, 1.0);
        self.view.max_zoom = clamp_finite(self.view.max_zoom, defaults.view.max_zoom, 1.5, 16.0);
        if self.view.max_zoom < self.view.min_zoom {
            self.view.max_zoom = (self.view.min_zoom * 2.0).max(1.5);
        }
        self.view.page_gap_px =
            clamp_finite(self.view.page_gap_px, defaults.view.page_gap_px, 0.0, 120.0);
        self.view.pane_padding_px = clamp_finite(
            self.view.pane_padding_px,
            defaults.view.pane_padding_px,
            0.0,
            200.0,
        );
        self.view.overscroll_ratio = clamp_finite(
            self.view.overscroll_ratio,
            defaults.view.overscroll_ratio,
            0.0,
            0.9,
        );

        self.search.debounce_ms = self.search.debounce_ms.min(10_000);
        self.search.max_hits = self.search.max_hits.clamp(50, 20_000);

        self.magnify.default_zoom = clamp_finite(
            self.magnify.default_zoom,
            defaults.magnify.default_zoom,
            1.5,
            6.0,
        );
        self.magnify.min_zoom =
            clamp_finite(self.magnify.min_zoom, defaults.magnify.min_zoom, 1.0, 4.0);
        self.magnify.max_zoom = clamp_finite(
            self.magnify.max_zoom,
            defaults.magnify.max_zoom,
            self.magnify.min_zoom.max(1.0),
            12.0,
        );
        self.magnify.jitter_px = clamp_finite(
            self.magnify.jitter_px,
            defaults.magnify.jitter_px,
            0.0,
            64.0,
        );
        self.magnify.default_zoom = clamp_finite(
            self.magnify.default_zoom,
            defaults.magnify.default_zoom,
            self.magnify.min_zoom,
            self.magnify.max_zoom,
        );
        self.magnify.zoom_step =
            clamp_finite(self.magnify.zoom_step, defaults.magnify.zoom_step, 0.1, 2.0);
        self.magnify.width = clamp_finite(self.magnify.width, defaults.magnify.width, 120.0, 900.0);
        self.magnify.height =
            clamp_finite(self.magnify.height, defaults.magnify.height, 80.0, 700.0);
        self.magnify.nudge_px =
            clamp_finite(self.magnify.nudge_px, defaults.magnify.nudge_px, 1.0, 200.0);
        self.magnify.box_min_width = clamp_finite(
            self.magnify.box_min_width,
            defaults.magnify.box_min_width,
            40.0,
            400.0,
        );
        self.magnify.box_min_height = clamp_finite(
            self.magnify.box_min_height,
            defaults.magnify.box_min_height,
            30.0,
            300.0,
        );
        self.magnify.box_max_width = clamp_finite(
            self.magnify.box_max_width,
            defaults.magnify.box_max_width,
            self.magnify.box_min_width,
            1600.0,
        );
        self.magnify.box_max_height = clamp_finite(
            self.magnify.box_max_height,
            defaults.magnify.box_max_height,
            self.magnify.box_min_height,
            1200.0,
        );

        self.picker.visible_rows = self.picker.visible_rows.clamp(4, 48);
        self.picker.max_width = clamp_finite(
            self.picker.max_width,
            defaults.picker.max_width,
            320.0,
            1600.0,
        );

        self.epub.font_family = self.epub.font_family.trim().to_owned();
        self.epub.page_width = clamp_finite(
            self.epub.page_width,
            defaults.epub.page_width,
            100.0,
            4000.0,
        );
        self.epub.page_height = clamp_finite(
            self.epub.page_height,
            defaults.epub.page_height,
            100.0,
            4000.0,
        );
        self.epub.margin = clamp_finite(self.epub.margin, defaults.epub.margin, 0.0, 200.0);
        self.epub.font_size =
            clamp_finite(self.epub.font_size, defaults.epub.font_size, 4.0, 128.0);

        self.mouse.click_drag_px = clamp_finite(
            self.mouse.click_drag_px,
            defaults.mouse.click_drag_px,
            0.5,
            50.0,
        );
        self.mouse.double_click_ms = self.mouse.double_click_ms.clamp(50, 2000);
        self.mouse.double_click_px = clamp_finite(
            self.mouse.double_click_px,
            defaults.mouse.double_click_px,
            0.5,
            50.0,
        );
        self.mouse.edge_step_ratio = clamp_finite(
            self.mouse.edge_step_ratio,
            defaults.mouse.edge_step_ratio,
            0.02,
            0.5,
        );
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

        self.calibre.card_width = clamp_finite(
            self.calibre.card_width,
            defaults.calibre.card_width,
            110.0,
            280.0,
        );
        self.discord.debounce_secs = self.discord.debounce_secs.clamp(1, 300);
        self.dict.max_phrase_words = self.dict.max_phrase_words.clamp(1, 8);
        self.dict.scan_context_lines = self.dict.scan_context_lines.min(8);
        self.dict.float_max_width = clamp_finite(
            self.dict.float_max_width,
            defaults.dict.float_max_width,
            220.0,
            1000.0,
        );
        self.dict.float_max_height = clamp_finite(
            self.dict.float_max_height,
            defaults.dict.float_max_height,
            160.0,
            900.0,
        );

        self.floats.version_width = clamp_finite(
            self.floats.version_width,
            defaults.floats.version_width,
            120.0,
            1200.0,
        );
        self.floats.version_height = clamp_finite(
            self.floats.version_height,
            defaults.floats.version_height,
            80.0,
            900.0,
        );
        self.floats.pipe_width = clamp_finite(
            self.floats.pipe_width,
            defaults.floats.pipe_width,
            120.0,
            1200.0,
        );
        self.floats.pipe_height = clamp_finite(
            self.floats.pipe_height,
            defaults.floats.pipe_height,
            80.0,
            900.0,
        );
        self.floats.settings_width = clamp_finite(
            self.floats.settings_width,
            defaults.floats.settings_width,
            120.0,
            1200.0,
        );
        self.floats.settings_height = clamp_finite(
            self.floats.settings_height,
            defaults.floats.settings_height,
            80.0,
            900.0,
        );
        self.floats.peek_link_width = clamp_finite(
            self.floats.peek_link_width,
            defaults.floats.peek_link_width,
            120.0,
            1200.0,
        );
        self.floats.peek_link_height = clamp_finite(
            self.floats.peek_link_height,
            defaults.floats.peek_link_height,
            80.0,
            900.0,
        );
        self.floats.peek_footnote_width = clamp_finite(
            self.floats.peek_footnote_width,
            defaults.floats.peek_footnote_width,
            120.0,
            1200.0,
        );
        self.floats.peek_footnote_height = clamp_finite(
            self.floats.peek_footnote_height,
            defaults.floats.peek_footnote_height,
            80.0,
            900.0,
        );
        self.floats.peek_anchor_width = clamp_finite(
            self.floats.peek_anchor_width,
            defaults.floats.peek_anchor_width,
            120.0,
            1200.0,
        );
        self.floats.peek_anchor_height = clamp_finite(
            self.floats.peek_anchor_height,
            defaults.floats.peek_anchor_height,
            8.0,
            200.0,
        );
        self.floats.hover_anchor_width = clamp_finite(
            self.floats.hover_anchor_width,
            defaults.floats.hover_anchor_width,
            8.0,
            400.0,
        );
        self.floats.hover_anchor_height = clamp_finite(
            self.floats.hover_anchor_height,
            defaults.floats.hover_anchor_height,
            8.0,
            200.0,
        );
        self.floats.dict_anchor_width = clamp_finite(
            self.floats.dict_anchor_width,
            defaults.floats.dict_anchor_width,
            8.0,
            400.0,
        );
        self.floats.dict_anchor_height = clamp_finite(
            self.floats.dict_anchor_height,
            defaults.floats.dict_anchor_height,
            8.0,
            200.0,
        );
        self.floats.dict_list_width = clamp_finite(
            self.floats.dict_list_width,
            defaults.floats.dict_list_width,
            120.0,
            1200.0,
        );
        self.floats.dict_list_height = clamp_finite(
            self.floats.dict_list_height,
            defaults.floats.dict_list_height,
            80.0,
            900.0,
        );

        let font_sizes = &mut self.theme.font_sizes;
        let default_sizes = &defaults.theme.font_sizes;
        font_sizes.header_title = clamp_finite(
            font_sizes.header_title,
            default_sizes.header_title,
            6.0,
            64.0,
        );
        font_sizes.header_chapter = clamp_finite(
            font_sizes.header_chapter,
            default_sizes.header_chapter,
            6.0,
            64.0,
        );
        font_sizes.statusline =
            clamp_finite(font_sizes.statusline, default_sizes.statusline, 6.0, 64.0);
        font_sizes.float_footer = clamp_finite(
            font_sizes.float_footer,
            default_sizes.float_footer,
            6.0,
            64.0,
        );
        font_sizes.which_key =
            clamp_finite(font_sizes.which_key, default_sizes.which_key, 6.0, 64.0);
        font_sizes.notify_title = clamp_finite(
            font_sizes.notify_title,
            default_sizes.notify_title,
            6.0,
            64.0,
        );
        font_sizes.notify_body =
            clamp_finite(font_sizes.notify_body, default_sizes.notify_body, 6.0, 64.0);
        font_sizes.picker_prompt = clamp_finite(
            font_sizes.picker_prompt,
            default_sizes.picker_prompt,
            6.0,
            64.0,
        );
        font_sizes.picker_label = clamp_finite(
            font_sizes.picker_label,
            default_sizes.picker_label,
            6.0,
            64.0,
        );
        font_sizes.picker_marginalia = clamp_finite(
            font_sizes.picker_marginalia,
            default_sizes.picker_marginalia,
            6.0,
            64.0,
        );
    }
}
