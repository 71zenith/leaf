use super::{ConfigFile, clamp_finite};

impl ConfigFile {
    /// Clamp non-finite or extreme numeric fields at load so typos cannot poison layout or timers.
    pub fn sanitize(&mut self) {
        // Non-finite fallbacks come from the embedded defaults, never literals here.
        let defaults = ConfigFile::default();
        macro_rules! clamp {
            ($sec:ident . $field:ident, $lo:expr, $hi:expr) => {{
                let orig = self.$sec.$field;
                let next = clamp_finite(orig, defaults.$sec.$field, $lo, $hi);
                if next != orig {
                    tracing::warn!(
                        key = concat!(stringify!($sec), ".", stringify!($field)),
                        original = orig,
                        clamped = next,
                        "config value out of range or non-finite; clamped"
                    );
                }
                self.$sec.$field = next;
            }};
        }
        macro_rules! clamp_font {
            ($($field:ident),+ $(,)?) => {
                $(
                    {
                        let orig = self.theme.font_sizes.$field;
                        let next = clamp_finite(
                            orig,
                            defaults.theme.font_sizes.$field,
                            6.0,
                            64.0,
                        );
                        if next != orig {
                            tracing::warn!(
                                key = concat!("theme.font_sizes.", stringify!($field)),
                                original = orig,
                                clamped = next,
                                "config value out of range or non-finite; clamped"
                            );
                        }
                        self.theme.font_sizes.$field = next;
                    }
                )+
            };
        }
        macro_rules! clamp_int {
            ($sec:ident . $field:ident, $lo:expr, $hi:expr) => {{
                let orig = self.$sec.$field;
                let next = orig.clamp($lo, $hi);
                if next != orig {
                    tracing::warn!(
                        key = concat!(stringify!($sec), ".", stringify!($field)),
                        original = orig,
                        clamped = next,
                        "config value out of range; clamped"
                    );
                }
                self.$sec.$field = next;
            }};
        }

        let orig_wk = self.general.which_key_delay_ms;
        self.general.which_key_delay_ms = orig_wk.min(10_000);
        if self.general.which_key_delay_ms != orig_wk {
            tracing::warn!(
                key = "general.which_key_delay_ms",
                original = orig_wk,
                clamped = self.general.which_key_delay_ms,
                "config value out of range; clamped"
            );
        }
        if self.general.hint_chars.trim().chars().count() < 4 {
            tracing::warn!(
                key = "general.hint_chars",
                value = %self.general.hint_chars,
                fallback = %defaults.general.hint_chars,
                "hint_chars has fewer than 4 characters; resetting to default"
            );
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

        clamp_int!(render.worker_threads, 1, 4);
        let orig_pf = self.render.prefetch_pages;
        self.render.prefetch_pages = orig_pf.min(64);
        if self.render.prefetch_pages != orig_pf {
            tracing::warn!(
                key = "render.prefetch_pages",
                original = orig_pf,
                clamped = self.render.prefetch_pages,
                "config value out of range; clamped"
            );
        }
        clamp_int!(render.vram_budget_mb, 32, 8192);
        clamp_int!(render.ram_budget_mb, 32, 8192);

        clamp!(calibre.card_width, 110.0, 280.0);
        clamp_int!(discord.debounce_secs, 1, 300);
        clamp_int!(dict.max_phrase_words, 1, 8);
        self.dict.ocr_pipe = self.dict.ocr_pipe.trim().to_owned();
        if self.dict.ocr_pipe.is_empty() {
            tracing::warn!(
                key = "dict.ocr_pipe",
                fallback = %defaults.dict.ocr_pipe,
                "empty ocr_pipe; resetting to default"
            );
            self.dict.ocr_pipe = defaults.dict.ocr_pipe.clone();
        }

        self.tts.voice = self.tts.voice.trim().to_owned();
        if self.tts.voice.is_empty() {
            tracing::warn!(
                key = "tts.voice",
                fallback = %defaults.tts.voice,
                "empty tts.voice; resetting to default"
            );
            self.tts.voice = defaults.tts.voice.clone();
        }
        clamp!(tts.speed, 0.5, 2.0);
        clamp!(tts.volume, 0.0, 2.0);
        clamp_int!(tts.default_sleep_minutes, 1, 480);

        clamp_font!(chrome, picker, overlay, caption);
    }
}
