use leaf_core::AppState;

use crate::theme::{
    UiTheme, build_iced_theme, cached_custom_font_family, cached_system_mono_family,
};

use super::LeafApp;
use super::welcome::home_username_color;

impl LeafApp {
    pub(super) fn build_ui_theme(engine: &AppState) -> UiTheme {
        let configured = engine.config().raw.theme.font_family.trim();
        let has_font_path = engine
            .config()
            .raw
            .theme
            .font_path
            .as_deref()
            .is_some_and(|p| !p.trim().is_empty());
        let font_family = if !configured.is_empty() {
            configured.to_owned()
        } else if has_font_path && let Some(custom) = cached_custom_font_family() {
            custom.to_owned()
        } else {
            cached_system_mono_family().unwrap_or("").to_owned()
        };
        UiTheme {
            palette: engine.config().palette.clone(),
            font_family,
            sizes: engine.config().raw.theme.font_sizes.clone(),
            scale_factor: engine.scale_factor(),
        }
    }

    pub(super) fn refresh_themes(&mut self) {
        self.ui_theme = Self::build_ui_theme(&self.engine);
        self.iced_theme = build_iced_theme(&self.engine.config().palette);
        self.home_user_color =
            home_username_color(&self.engine.config().palette, self.home_accent_slot);
        tracing::debug!(
            theme = %self.ui_theme.palette.name,
            font_family = %self.ui_theme.font_family,
            scale_factor = self.ui_theme.scale_factor,
            "refreshed UI theme"
        );
    }
}
