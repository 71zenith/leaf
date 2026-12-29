//! `leaf` desktop binary entry point: CLI parsing, logging, and `iced` application launch.

mod app;
mod input;
mod theme;
mod viewport;
mod widgets;

use leaf_core::cli::{CliAction, parse_args};
use leaf_core::config::{Config, XdgDirs, init_logging_with_options, install_panic_hook};

use crate::app::LeafApp;
use crate::theme::{font_for_family, load_custom_font_bytes, resolve_system_monospace};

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
        Ok(CliAction::RunMcp { socket_path }) => {
            if let Err(err) = leaf_core::ipc::mcp::run_mcp_stdio(socket_path) {
                eprintln!("leaf-mcp: {err}");
                std::process::exit(1);
            }
            std::process::exit(0);
        }
        Ok(CliAction::RunRemote {
            socket_path,
            command,
            args,
        }) => {
            let client = leaf_core::ipc::IpcClient::new(socket_path);
            match client.call(
                "command.run",
                serde_json::json!({ "name": command, "args": args }),
            ) {
                Ok(resp) => {
                    if let Some(err) = resp.error {
                        eprintln!("leaf --remote error {}: {}", err.code, err.message);
                        std::process::exit(1);
                    }
                    if let Ok(text) = serde_json::to_string_pretty(&resp.result) {
                        println!("{text}");
                    }
                    std::process::exit(0);
                }
                Err(err) => {
                    eprintln!("leaf --remote failed: {err}");
                    std::process::exit(1);
                }
            }
        }
        Ok(CliAction::Run(cli)) => cli,
        Err(err) => {
            let msg = err.strip_prefix("error: ").unwrap_or(&err);
            eprintln!("error: {msg}");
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
    tracing::info!(version = env!("CARGO_PKG_VERSION"), log_level = ?cli.log_level, log_stderr = cli.log_stderr, no_config = cli.no_config, "starting leaf");

    let (config, config_error) = if cli.no_config {
        tracing::info!("--no-config set, using default configuration");
        (Config::default(), None)
    } else if let Some(path) = &cli.config_path {
        match Config::load_from_path(path) {
            Ok(cfg) => {
                tracing::info!(path = %path.display(), "loaded config from --config path");
                (cfg, None)
            }
            Err(err) => {
                tracing::warn!(path = %path.display(), %err, "failed to load --config file, using defaults");
                (Config::default(), Some(err.to_string()))
            }
        }
    } else {
        match Config::load_from_xdg(&xdg) {
            Ok(cfg) => {
                tracing::info!(config_dir = %xdg.config_dir.display(), "loaded user config from XDG");
                (cfg, None)
            }
            Err(err) => {
                tracing::warn!(%err, "failed to load user config.toml, using defaults");
                (Config::default(), Some(err.to_string()))
            }
        }
    };

    let custom_font_bytes = config
        .raw
        .theme
        .font_path
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .and_then(load_custom_font_bytes);
    let custom_family = custom_font_bytes
        .as_deref()
        .and_then(crate::theme::resolve_custom_font_family);
    let mut extra_fonts = Vec::new();
    // Always resolve system monospace at startup so `:config.reload` can fall back cleanly.
    let sys_mono = resolve_system_monospace();
    let effective_family = if !config.raw.theme.font_family.trim().is_empty() {
        config.raw.theme.font_family.clone()
    } else if let Some(family) = custom_family {
        family
    } else if let Some(sys) = sys_mono {
        extra_fonts.extend(sys.font_bytes);
        sys.family
    } else {
        String::new()
    };
    let default_font = font_for_family(&effective_family, false);
    if let Some(bytes) = custom_font_bytes {
        tracing::info!(bytes = bytes.len(), "registering custom font");
        extra_fonts.push(bytes);
    }

    let (win_w, win_h) = (config.raw.window.width, config.raw.window.height);
    tracing::info!(font_family = %effective_family, extra_fonts = extra_fonts.len(), win_w, win_h, "launching iced application");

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

    if !extra_fonts.is_empty() {
        builder = builder.fonts(extra_fonts);
    }

    let result = builder.run();
    match &result {
        Ok(()) => tracing::info!("leaf exited cleanly"),
        Err(err) => tracing::error!(%err, "iced application exited with error"),
    }
    result
}
