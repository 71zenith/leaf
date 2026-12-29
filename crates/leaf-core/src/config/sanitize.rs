use super::{ConfigFile, clamp_finite};

fn clamp_f32(dst: &mut f32, default: f32, lo: f32, hi: f32, key: &str) {
    let orig = *dst;
    let next = clamp_finite(orig, default, lo, hi);
    if next != orig {
        tracing::warn!(
            key,
            original = orig,
            clamped = next,
            "config value out of range or non-finite; clamped"
        );
    }
    *dst = next;
}

fn reset_if_empty(dst: &mut String, default: &str, key: &str, msg: &str) {
    let trimmed = dst.trim();
    if trimmed.is_empty() {
        tracing::warn!(key, fallback = %default, "{msg}");
        *dst = default.to_owned();
    } else if trimmed.len() != dst.len() {
        *dst = trimmed.to_owned();
    }
}

impl ConfigFile {
    /// Clamp non-finite or extreme numeric fields at load so typos cannot poison layout or timers.
    pub fn sanitize(&mut self) {
        // Non-finite fallbacks come from the embedded defaults, never literals here.
        let defaults = ConfigFile::default();
        macro_rules! clamp {
            ($sec:ident . $field:ident, $lo:expr, $hi:expr) => {
                clamp_f32(
                    &mut self.$sec.$field,
                    defaults.$sec.$field,
                    $lo,
                    $hi,
                    concat!(stringify!($sec), ".", stringify!($field)),
                );
            };
        }
        macro_rules! clamp_font {
            ($($field:ident),+ $(,)?) => {
                $(clamp_f32(
                    &mut self.theme.font_sizes.$field,
                    defaults.theme.font_sizes.$field,
                    6.0,
                    64.0,
                    concat!("theme.font_sizes.", stringify!($field)),
                );)+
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

        clamp_int!(general.which_key_delay_ms, 0, 10_000);
        clamp_int!(general.cursor_hide_delay_ms, 0, 60_000);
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

        clamp!(view.auto_scroll_speed_px, 5.0, 1000.0);
        clamp!(view.auto_scroll_step_px, 1.0, 200.0);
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
        clamp_int!(render.prefetch_pages, 0, 64);
        clamp_int!(render.vram_budget_mb, 32, 8192);
        clamp_int!(render.ram_budget_mb, 32, 8192);

        clamp!(calibre.card_width, 110.0, 280.0);
        clamp_int!(discord.debounce_secs, 1, 300);
        clamp_int!(dict.max_phrase_words, 1, 8);
        reset_if_empty(
            &mut self.dict.ocr_pipe,
            &defaults.dict.ocr_pipe,
            "dict.ocr_pipe",
            "empty ocr_pipe; resetting to default",
        );

        reset_if_empty(
            &mut self.tts.voice,
            &defaults.tts.voice,
            "tts.voice",
            "empty tts.voice; resetting to default",
        );
        clamp!(
            tts.speed,
            super::constants::TTS_SPEED_MIN,
            super::constants::TTS_SPEED_MAX
        );
        clamp!(
            tts.volume,
            super::constants::TTS_VOLUME_MIN,
            super::constants::TTS_VOLUME_MAX
        );
        clamp_int!(tts.default_sleep_minutes, 1, 480);

        clamp_font!(chrome, picker, overlay, caption);
    }
}
