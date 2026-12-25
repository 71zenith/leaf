use std::sync::OnceLock;

use leaf_core::AppState;

use crate::theme::{UiTheme, build_iced_theme, resolve_system_monospace};

use super::LeafApp;
use super::welcome::home_username_color;

fn cached_system_mono_family() -> Option<&'static str> {
    static FAMILY: OnceLock<Option<String>> = OnceLock::new();
    FAMILY
        .get_or_init(|| resolve_system_monospace().map(|s| s.family))
        .as_deref()
}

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
        let font_family = if configured.is_empty() && !has_font_path {
            cached_system_mono_family().unwrap_or("").to_owned()
        } else {
            configured.to_owned()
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
    }
}
