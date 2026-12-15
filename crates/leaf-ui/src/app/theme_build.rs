use leaf_core::AppState;

use crate::theme::{UiTheme, build_iced_theme};

use super::LeafApp;

impl LeafApp {
    pub(super) fn build_ui_theme(engine: &AppState) -> UiTheme {
        UiTheme {
            palette: engine.config().palette.clone(),
            font_family: engine.config().raw.theme.font_family.clone(),
            sizes: engine.config().raw.theme.font_sizes.clone(),
            scale_factor: engine.scale_factor(),
        }
    }

    pub(super) fn refresh_cached_themes(&mut self) {
        self.ui_theme_cached = Self::build_ui_theme(&self.engine);
        self.iced_theme_cached = build_iced_theme(&self.engine.config().palette);
        self.home_user_color_cached =
            Self::compute_home_username_color(&self.engine.config().palette, self.home_accent_slot);
    }

    pub(super) fn ui_theme(&self) -> &UiTheme {
        &self.ui_theme_cached
    }
}
