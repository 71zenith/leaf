use super::*;

impl AppState {
    pub fn settings_menu_payload(&self) -> FloatPayload {
        use crate::float::{SettingsMenuRow, SettingsTtsControls};
        let view = self.active_pane().effective_view();
        let on_off = |b: bool| if b { "ON" } else { "OFF" }.to_owned();
        let tts_state = match self.tts_playback_state() {
            crate::tts::TtsPlaybackState::Playing => "PAUSE",
            crate::tts::TtsPlaybackState::Paused => "RESUME",
            crate::tts::TtsPlaybackState::Stopped => "PLAY",
        };
        let row = |section: Option<&'static str>,
                   action: &'static str,
                   label: &'static str,
                   value: String| SettingsMenuRow {
            action,
            label,
            value,
            section,
        };
        let rows = vec![
            row(
                Some("VIEW"),
                "shader",
                "Shader",
                view.shader.label().unwrap_or("NONE").to_owned(),
            ),
            row(
                None,
                "preserve_images",
                "Preserve images",
                on_off(view.preserve_images),
            ),
            row(
                None,
                "zoom_cycle",
                "Zoom",
                match view.zoom_mode {
                    crate::pane::ZoomMode::FitWidth => "FIT-W".to_owned(),
                    crate::pane::ZoomMode::FitPage => "FIT-P".to_owned(),
                    crate::pane::ZoomMode::Manual(m) => format!("{:.0}%", m * 100.0),
                },
            ),
            row(
                None,
                "spread",
                "Spread",
                on_off(view.spread != crate::pane::SpreadMode::Single),
            ),
            row(
                None,
                "spread_offset",
                "Cover offset",
                on_off(view.spread_offset),
            ),
            row(
                None,
                "direction",
                "Direction",
                if view.direction == crate::pane::ReadingDirection::Rtl {
                    "RTL"
                } else {
                    "LTR"
                }
                .to_owned(),
            ),
            row(
                None,
                "scroll_mode",
                "Scroll mode",
                if view.scroll_mode == crate::pane::ScrollMode::Paged {
                    "PAGED"
                } else {
                    "CONTINUOUS"
                }
                .to_owned(),
            ),
            row(None, "smooth", "Smooth scroll", on_off(view.smooth_scroll)),
            row(None, "crop", "Crop margins", on_off(self.crop_margins)),
            row(None, "zen", "Zen mode", on_off(self.zen_mode)),
            row(
                None,
                "header",
                "Show header",
                on_off(self.config.raw.view.show_header),
            ),
            row(
                None,
                "statusline",
                "Show statusline",
                on_off(self.config.raw.view.show_statusline),
            ),
            row(
                None,
                "progress_bar",
                "Progress bar",
                on_off(self.config.raw.view.show_progress_bar),
            ),
            row(
                None,
                "highlight_color",
                "Highlight color",
                self.config
                    .raw
                    .view
                    .highlight_color
                    .label()
                    .to_ascii_uppercase(),
            ),
            row(
                Some("TOOLS"),
                "theme",
                "Theme",
                self.config.raw.theme.name.clone(),
            ),
            row(None, "diff", "Document diff", on_off(self.diff_active())),
            row(
                None,
                "discord",
                "Discord presence",
                on_off(self.config.raw.discord.enabled),
            ),
            row(
                None,
                "session_pause",
                "Session",
                self.session_status_label()
                    .unwrap_or_else(|| "STOPPED".to_owned()),
            ),
            row(
                None,
                "session_eta",
                "Statusline ETA",
                on_off(self.config.raw.session.statusline_eta),
            ),
            row(None, "session_stats", "Reading stats", String::new()),
            row(Some("NAVIGATE"), "toc", "Table of contents", String::new()),
            row(None, "recent", "Recent files", String::new()),
            row(None, "commands", "Command palette", String::new()),
        ];
        FloatPayload::SettingsMenu {
            selected: 0,
            rows,
            tts: SettingsTtsControls {
                state_label: tts_state,
                speed: self.config.raw.tts.speed,
                volume: self.config.raw.tts.volume,
                model_ready: {
                    let configured = self.config.raw.tts.model_dir.trim();
                    let dir = if configured.is_empty() {
                        self.xdg.data_dir.join("tts")
                    } else {
                        crate::config::expand_tilde(Path::new(configured))
                    };
                    dir.join("model.onnx").is_file() && dir.join("assets.json").is_file()
                },
            },
        }
    }

    pub fn search_status_badge(&self) -> String {
        let case = match self.config.raw.search.case_mode {
            crate::config::SearchCaseMode::Smart => "smart",
            crate::config::SearchCaseMode::Sensitive => "case",
            crate::config::SearchCaseMode::Insensitive => "nocase",
        };
        if self.search_whole_word {
            format!("[{case}] [word]")
        } else {
            format!("[{case}]")
        }
    }

    /// Cycle zoom mode (statusline zoom click): fit-width -> fit-page
    /// -> 100% -> fit-width.
    pub fn cycle_zoom_mode(&mut self) {
        let next = match self.active_pane().effective_view().zoom_mode {
            crate::pane::ZoomMode::FitWidth => crate::pane::ZoomMode::FitPage,
            crate::pane::ZoomMode::FitPage => crate::pane::ZoomMode::Manual(1.0),
            crate::pane::ZoomMode::Manual(_) => crate::pane::ZoomMode::FitWidth,
        };
        self.active_pane_mut().overrides.zoom_mode = Some(next);
        // Same tail as step_zoom: layout depends on zoom mode, so
        // re-anchor the page and persist, not just re-render tiles.
        self.refresh_active_page(self.active_slot);
        self.schedule_renders_for_slot(self.active_slot);
        self.persist_pane_doc_state(self.active_slot);
    }

    pub fn toggle_settings_menu(&mut self) {
        let is_menu = matches!(
            self.float.as_ref().map(|f| &f.payload),
            Some(FloatPayload::SettingsMenu { .. })
        );
        if is_menu {
            self.float = None;
            return;
        }
        // Tier discipline: the menu must not open over the
        // exclusive picker or from a keyboard submode, and must not
        // silently destroy a sticky focused float.
        if self.picker.is_some() {
            return;
        }
        if matches!(
            self.mode(),
            InputMode::Visual
                | InputMode::LinkHints
                | InputMode::MarkSet
                | InputMode::MarkJump
                | InputMode::Magnify
                | InputMode::RegionSelect
        ) {
            return;
        }
        if self
            .float
            .as_ref()
            .is_some_and(|f| f.tier == FloatTier::Focused && !f.dismiss_on_unhandled())
        {
            return;
        }
        let pane = self.active_pane().clone();
        let (viewport_w, _viewport_h) = pane.last_viewport;
        let settings_w = crate::config::constants::FLOAT_SETTINGS_WIDTH;
        self.float = Some(FloatSurfaceState {
            pane_id: pane.id,
            tier: FloatTier::Focused,
            // Card top lands at pane-local y=14 (anchor -12 + height 20
            // + gap 6): tucked just under the header button, above the
            // command-palette card line.
            anchor_pane_rect: [
                (viewport_w - settings_w - 16.0).max(8.0),
                -12.0,
                settings_w,
                20.0,
            ],
            preferred_w: settings_w,
            preferred_h: crate::config::constants::FLOAT_SETTINGS_HEIGHT,
            hover_seq: self.hover_grace_seq,
            pointer_over_link: false,
            pointer_over_card: false,
            payload: self.settings_menu_payload(),
        });
    }

    pub(super) fn refresh_settings_menu(&mut self) {
        let prior_selected = match self.float.as_ref().map(|f| &f.payload) {
            Some(FloatPayload::SettingsMenu { selected, .. }) => Some(*selected),
            _ => None,
        };
        if prior_selected.is_some() {
            let mut payload = self.settings_menu_payload();
            if let FloatPayload::SettingsMenu { selected, .. } = &mut payload {
                *selected = prior_selected.unwrap_or(0);
            }
            if let Some(f) = &mut self.float {
                f.payload = payload;
            }
        }
    }
}
