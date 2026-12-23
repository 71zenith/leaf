mod app;
mod input;
mod theme;
mod viewport;
mod widgets;

use leaf_core::cli::{CliAction, parse_args};
use leaf_core::config::{Config, XdgDirs, init_logging_with_options, install_panic_hook};

use crate::app::LeafApp;
use crate::theme::{font_for_family, load_custom_font_bytes};

#[expect(clippy::print_stdout, clippy::print_stderr)]
fn main() -> iced::Result {
    let cli = match parse_args(std::env::args_os().skip(1)) {
        Ok(CliAction::Help(text)) => {
            print!("{text}");
            std::process::exit(0);
        }
        Ok(CliAction::Version(version)) => {
            println!("{version}");
            std::process::exit(0);
        }
        Ok(CliAction::PrintDefaultConfig(toml)) => {
            print!("{toml}");
            std::process::exit(0);
        }
        Ok(CliAction::Run(cli)) => cli,
        Err(err) => {
            eprintln!("error: {err}");
            std::process::exit(2);
        }
    };

    let xdg = match XdgDirs::ensure_created() {
        Ok(xdg) => xdg,
        Err(err) => {
            eprintln!("leaf: failed to create XDG directories: {err}");
            std::process::exit(1);
        }
    };
    let _log_guard = init_logging_with_options(&xdg.state_dir, cli.log_level, cli.log_stderr);
    install_panic_hook();

    let (config, config_error) = if cli.no_config {
        (Config::default(), None)
    } else if let Some(path) = &cli.config_path {
        match Config::load_from_path(path) {
            Ok(cfg) => (cfg, None),
            Err(err) => {
                tracing::warn!(path = %path.display(), %err, "failed to load --config file, using defaults");
                (Config::default(), Some(err.to_string()))
            }
        }
    } else {
        match Config::load_from_xdg(&xdg) {
            Ok(cfg) => (cfg, None),
            Err(err) => {
                tracing::warn!(%err, "failed to load user config.toml, using defaults");
                (Config::default(), Some(err.to_string()))
            }
        }
    };

    let default_font = font_for_family(&config.raw.theme.font_family, false);
    let custom_font_bytes = config
        .raw
        .theme
        .font_path
        .as_deref()
        .and_then(load_custom_font_bytes);

    let (win_w, win_h) = (config.raw.window.width, config.raw.window.height);

    let mut builder = iced::application(
        move || {
            LeafApp::boot(
                xdg.clone(),
                config.clone(),
                config_error.clone(),
                cli.clone(),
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
