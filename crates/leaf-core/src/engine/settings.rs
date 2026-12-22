use super::*;

impl AppState {
    pub fn settings_menu_payload(&self) -> FloatPayload {
        let view = self.active_pane().effective_view();
        FloatPayload::SettingsMenu {
            selected: 0,
            shader: view.shader.label().unwrap_or("NONE").to_owned(),
            preserve_images: view.preserve_images,
            zoom: match view.zoom_mode {
                crate::pane::ZoomMode::FitWidth => "FIT-W".to_owned(),
                crate::pane::ZoomMode::FitPage => "FIT-P".to_owned(),
                crate::pane::ZoomMode::Manual(m) => format!("{:.0}%", m * 100.0),
            },
            spread: view.spread != crate::pane::SpreadMode::Single,
            rtl: view.direction == crate::pane::ReadingDirection::Rtl,
            paged: view.scroll_mode == crate::pane::ScrollMode::Paged,
            smooth: view.smooth_scroll,
            zen: self.zen_mode,
            diff: self.diff_active(),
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
