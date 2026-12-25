use super::{ConfigFile, clamp_finite};

impl ConfigFile {
    /// Clamp non-finite or extreme numeric fields at load so typos cannot poison layout or timers.
    pub fn sanitize(&mut self) {
        // Non-finite fallbacks come from the embedded defaults, never literals here.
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
        if self.general.hint_chars.trim().chars().count() < 4 {
            self.general.hint_chars = defaults.general.hint_chars.clone();
        }

        clamp!(window.width, 320.0, 7680.0);
        clamp!(window.height, 240.0, 4320.0);

        clamp!(view.scroll_step_px, 1.0, 2000.0);
        clamp!(view.wheel_scroll_px, 1.0, 2000.0);
        clamp!(view.half_page_ratio, 0.1, 1.0);
        clamp!(view.zoom_step, 1.01, 3.0);
        clamp!(view.wheel_zoom_step, 1.01, 3.0);

        clamp!(
            magnify.default_zoom,
            super::constants::MAGNIFY_MIN_ZOOM,
            super::constants::MAGNIFY_MAX_ZOOM
        );
        clamp!(magnify.zoom_step, 0.1, 2.0);
        clamp!(magnify.width, 120.0, 900.0);
        clamp!(magnify.height, 80.0, 700.0);
        clamp!(magnify.nudge_px, 1.0, 200.0);

        clamp!(page_map.card_width, 80.0, 320.0);
        clamp!(page_map.gap, 4.0, 40.0);
        clamp!(page_map.padding, 0.0, 80.0);

        self.epub.font_family = self.epub.font_family.trim().to_owned();
        clamp!(epub.page_width, 100.0, 4000.0);
        clamp!(epub.page_height, 100.0, 4000.0);
        clamp!(epub.margin, 0.0, 200.0);
        clamp!(epub.font_size, 4.0, 128.0);

        self.render.worker_threads = self.render.worker_threads.clamp(1, 4);
        self.render.prefetch_pages = self.render.prefetch_pages.min(64);
        self.render.vram_budget_mb = self.render.vram_budget_mb.clamp(32, 8192);
        self.render.ram_budget_mb = self.render.ram_budget_mb.clamp(32, 8192);

        clamp!(calibre.card_width, 110.0, 280.0);
        self.discord.debounce_secs = self.discord.debounce_secs.clamp(1, 300);
        self.dict.max_phrase_words = self.dict.max_phrase_words.clamp(1, 8);
        self.dict.ocr_pipe = self.dict.ocr_pipe.trim().to_owned();
        if self.dict.ocr_pipe.is_empty() {
            self.dict.ocr_pipe = defaults.dict.ocr_pipe.clone();
        }

        self.tts.voice = self.tts.voice.trim().to_owned();
        if self.tts.voice.is_empty() {
            self.tts.voice = defaults.tts.voice.clone();
        }
        clamp!(tts.speed, 0.5, 2.0);
        clamp!(tts.volume, 0.0, 2.0);
        self.tts.default_sleep_minutes = self.tts.default_sleep_minutes.clamp(1, 480);

        clamp_font!(chrome, picker, overlay, caption);
    }
}
