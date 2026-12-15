mod app;
mod input;
mod theme;
mod viewport;
mod widgets;

use std::path::{Path, PathBuf};

use leaf_core::config::{Config, XdgDirs, init_logging, install_panic_hook};
use leaf_core::expand_tilde;

use crate::app::LeafApp;
use crate::theme::{font_for_family};

fn main() -> iced::Result {
    let xdg = XdgDirs::ensure_created().expect("failed to create XDG directories");
    let _log_guard = init_logging(&xdg.state_dir);
    install_panic_hook();

    let (config, config_error) = match Config::load_from_xdg(&xdg) {
        Ok(cfg) => (cfg, None),
        Err(err) => {
            tracing::warn!(%err, "failed to load user config.toml, using defaults");
            (Config::default(), Some(err.to_string()))
        }
    };

    let initial_files: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    let default_font = font_for_family(&config.raw.theme.font_family, false);
    let custom_font_bytes = config
        .raw
        .theme
        .font_path
        .as_deref()
        .filter(|p| !p.trim().is_empty())
        .map(|p| expand_tilde(Path::new(p)))
        .and_then(|p| match std::fs::read(&p) {
            Ok(bytes) => Some(bytes),
            Err(e) => {
                tracing::warn!(%e, path = %p.display(), "theme.font_path unreadable; using bundled font");
                None
            }
        });

    let (win_w, win_h) = (config.raw.window.width, config.raw.window.height);

    let mut builder = iced::application(
        move || {
            LeafApp::boot(
                xdg.clone(),
                config.clone(),
                config_error.clone(),
                initial_files.clone(),
            )
        },
        LeafApp::update,
        LeafApp::view,
    )
    .title(LeafApp::title)
    .theme(LeafApp::theme)
    .subscription(LeafApp::subscription)
    .font(default_font)
    .window_size((win_w, win_h))
    .exit_on_close_request(false);

    if let Some(bytes) = custom_font_bytes {
        builder = builder.fonts([bytes]);
    }

    builder.run()
}
