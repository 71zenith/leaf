use leaf_core::AppState;

use crate::theme::{UiTheme, build_iced_theme};

use super::LeafApp;
use super::welcome::home_username_color;

impl LeafApp {
    pub(super) fn build_ui_theme(engine: &AppState) -> UiTheme {
        UiTheme {
            palette: engine.config().palette.clone(),
            font_family: engine.config().raw.theme.font_family.clone(),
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
