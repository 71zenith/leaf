use super::*;

impl AppState {
    pub fn settings_menu_payload(&self) -> FloatPayload {
        use crate::float::{SettingsMenuRow, SettingsRowKind, SettingsTtsControls};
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
                   value: String,
                   kind: SettingsRowKind| SettingsMenuRow {
            action,
            label,
            value,
            section,
            kind,
        };
        let rows = vec![
            row(
                Some("VIEW"),
                "shader",
                "Shader",
                view.shader.label().unwrap_or("NONE").to_owned(),
                SettingsRowKind::Toggle,
            ),
            row(
                None,
                "preserve_images",
                "Preserve images",
                on_off(view.preserve_images),
                SettingsRowKind::Toggle,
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
                SettingsRowKind::Toggle,
            ),
            row(
                None,
                "spread",
                "Spread",
                on_off(view.spread != crate::pane::SpreadMode::Single),
                SettingsRowKind::Toggle,
            ),
            row(
                None,
                "spread_offset",
                "Cover offset",
                on_off(view.spread_offset),
                SettingsRowKind::Toggle,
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
                SettingsRowKind::Toggle,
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
                SettingsRowKind::Toggle,
            ),
            row(
                None,
                "smooth",
                "Smooth scroll",
                on_off(view.smooth_scroll),
                SettingsRowKind::Toggle,
            ),
            row(
                None,
                "auto_scroll",
                "Auto-scroll",
                on_off(self.flags.auto_scroll),
                SettingsRowKind::Toggle,
            ),
            row(
                None,
                "crop",
                "Crop margins",
                on_off(self.crop_margins()),
                SettingsRowKind::Toggle,
            ),
            row(
                None,
                "zen",
                "Zen mode",
                on_off(self.flags.zen_mode),
                SettingsRowKind::Toggle,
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
                SettingsRowKind::Toggle,
            ),
            row(
                Some("TOOLS"),
                "theme",
                "Theme",
                self.config.raw.theme.name.clone(),
                SettingsRowKind::Navigation,
            ),
            row(
                None,
                "discord",
                "Discord presence",
                on_off(self.config.raw.discord.enabled),
                SettingsRowKind::Toggle,
            ),
            row(
                None,
                "session_pause",
                "Session",
                match &self.reading_session {
                    Some(s) if s.paused_at.is_some() => "PAUSED",
                    Some(_) => "ACTIVE",
                    None => "OFF",
                }
                .to_owned(),
                SettingsRowKind::Toggle,
            ),
            row(
                Some("NAVIGATE"),
                "toc",
                "Table of contents",
                String::new(),
                SettingsRowKind::Navigation,
            ),
            row(
                None,
                "page_map",
                "Page map",
                String::new(),
                SettingsRowKind::Navigation,
            ),
            row(
                None,
                "recent",
                "Recent files",
                String::new(),
                SettingsRowKind::Navigation,
            ),
            row(
                None,
                "commands",
                "Command palette",
                String::new(),
                SettingsRowKind::Navigation,
            ),
            row(
                Some("TTS"),
                "tts_toggle",
                "TTS",
                tts_state.to_owned(),
                SettingsRowKind::TtsTransport,
            ),
            row(
                None,
                "tts_speed_up",
                "TTS speed",
                format!("{:.1}x", self.config.raw.tts.speed),
                SettingsRowKind::TtsSpeed,
            ),
            row(
                None,
                "tts_volume_up",
                "TTS volume",
                format!("{}%", (self.config.raw.tts.volume * 100.0).round() as i32),
                SettingsRowKind::TtsVolume,
            ),
        ];
        FloatPayload::SettingsMenu {
            selected: 0,
            rows,
            tts: SettingsTtsControls {
                state_label: tts_state,
                speed: self.config.raw.tts.speed,
                volume: self.config.raw.tts.volume,
                model_ready: {
                    let dir = self.tts_model_dir();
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
        if self.sel_vis.search_whole_word {
            format!("[{case}] [word]")
        } else {
            format!("[{case}]")
        }
    }

    /// Cycle zoom mode on statusline click: fit-width -> fit-page -> 100% -> fit-width.
    pub fn cycle_zoom_mode(&mut self) {
        let next = match self.active_pane().effective_view().zoom_mode {
            crate::pane::ZoomMode::FitWidth => crate::pane::ZoomMode::FitPage,
            crate::pane::ZoomMode::FitPage => crate::pane::ZoomMode::Manual(1.0),
            crate::pane::ZoomMode::Manual(_) => crate::pane::ZoomMode::FitWidth,
        };
        self.active_pane_mut().overrides.zoom_mode = Some(next);
        tracing::debug!(?next, "cycled zoom mode");
        // Layout depends on zoom mode: re-anchor the page and persist, not just
        // re-render tiles.
        self.refresh_active_page(self.active_slot);
        self.schedule_renders_for_slot(self.active_slot);
        self.persist_pane_doc_state(self.active_slot);
    }

    pub fn toggle_settings_menu(&mut self) {
        let is_menu = matches!(
            self.overlays.float.as_ref().map(|f| &f.payload),
            Some(FloatPayload::SettingsMenu { .. })
        );
        if is_menu {
            tracing::debug!("closing settings menu");
            self.overlays.float = None;
            return;
        }
        // Tier discipline: don't open over the exclusive picker, a keyboard
        // submode, or a sticky focused float.
        if !self.surfaces().can_open_settings_menu() {
            tracing::trace!(mode = ?self.mode(), "settings menu open blocked by active surface");
            return;
        }
        tracing::debug!("opening settings menu");
        let pane = self.active_pane().clone();
        let (viewport_w, _viewport_h) = pane.last_viewport;
        let settings_w = crate::config::constants::FLOAT_SETTINGS_WIDTH;
        self.overlays.float = Some(FloatSurfaceState {
            pane_id: pane.id,
            tier: FloatTier::Focused,
            // Card top lands at pane-local y=14 (anchor -12 + height 20 + gap 6),
            // tucked under the header button, above the command-palette card.
            anchor_pane_rect: [
                (viewport_w - settings_w - 16.0).max(8.0),
                -12.0,
                settings_w,
                20.0,
            ],
            preferred_w: settings_w,
            preferred_h: crate::config::constants::FLOAT_SETTINGS_HEIGHT,
            hover_seq: self.overlays.hover_grace_seq,
            pointer_over_link: false,
            pointer_over_card: false,
            payload: self.settings_menu_payload(),
        });
    }

    pub(super) fn refresh_settings_menu(&mut self) {
        let prior_selected = match self.overlays.float.as_ref().map(|f| &f.payload) {
            Some(FloatPayload::SettingsMenu { selected, .. }) => Some(*selected),
            _ => None,
        };
        if prior_selected.is_some() {
            let mut payload = self.settings_menu_payload();
            if let FloatPayload::SettingsMenu { selected, .. } = &mut payload {
                *selected = prior_selected.unwrap_or(0);
            }
            if let Some(f) = &mut self.overlays.float {
                f.payload = payload;
            }
        }
    }
}
