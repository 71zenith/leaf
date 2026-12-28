use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use futures::channel::mpsc::channel;
use iced::keyboard::Modifiers;
use iced::widget::operation;
use iced::{Point, Size, Task};

use leaf_core::config::{Config, XdgDirs};
use leaf_core::pane::SplitSlot;
use leaf_core::{AppState, NotifySeverity};

use super::timers::install_signal_watcher;
use super::welcome::{home_username_color, random_accent_slot, resolve_username};
use super::{LeafApp, Message, WorkerStreamHandle};
use crate::theme::build_iced_theme;
use crate::viewport::GpuSyncQueue;
use crate::widgets::picker::PICKER_INPUT_ID;

impl LeafApp {
    fn open_initial_path(engine: &mut AppState, path: &Path, slot: SplitSlot) {
        if let Err(err) = engine.open_path_in_slot_auto(path, slot) {
            let label = match slot {
                SplitSlot::Primary => "failed to open initial file",
                SplitSlot::Secondary => "failed to open second file",
            };
            tracing::error!(path = %path.display(), %err, "{label}");
            engine.push_toast(NotifySeverity::Error, "Open failed", err.to_string());
        }
    }

    pub fn boot(
        xdg: XdgDirs,
        config: Config,
        config_error: Option<String>,
        cli: leaf_core::cli::CliArgs,
    ) -> (Self, Task<Message>) {
        let (tx, rx) = channel(leaf_core::config::constants::COMPLETION_CAPACITY);
        tracing::info!(
            files = cli.files.len(),
            library = cli.library,
            zen = cli.zen,
            no_config = cli.no_config,
            "LeafApp::boot starting"
        );
        install_signal_watcher(tx.clone());
        let cache_dir = xdg.cache_dir.clone();
        let mut engine = AppState::new(xdg, config, tx);
        let config_source = if cli.no_config {
            leaf_core::ConfigSource::NoConfig
        } else if let Some(path) = cli.config_path {
            leaf_core::ConfigSource::File(path)
        } else {
            leaf_core::ConfigSource::Xdg
        };
        engine.set_config_source(config_source);
        let gpu_sync = Arc::new(Mutex::new(GpuSyncQueue::default()));

        if let Some(err) = config_error {
            engine.push_toast(NotifySeverity::Error, "Config error (using defaults)", err);
        }

        if let Some(first) = cli.files.first() {
            Self::open_initial_path(&mut engine, first, SplitSlot::Primary);
            if let Some(spec) = &cli.page {
                let primary_id = engine.layout().active_pane(SplitSlot::Primary).id;
                if engine.pane_has_pending_open(primary_id) {
                    engine.set_pending_page_spec(SplitSlot::Primary, spec.clone());
                } else if !engine.jump_to_page_spec(spec) {
                    engine.push_toast(
                        NotifySeverity::Warn,
                        "Page not found",
                        format!("Could not jump to '{spec}'"),
                    );
                }
            }
        }
        if let Some(second) = cli.files.get(1) {
            engine.split_active();
            Self::open_initial_path(&mut engine, second, SplitSlot::Secondary);
            engine.set_active_slot(SplitSlot::Primary);
        }
        for extra in cli.files.iter().skip(2) {
            if let Err(err) = engine.open_background_buffer(extra) {
                tracing::warn!(path = %extra.display(), %err, "failed to open extra CLI file");
            }
        }
        if cli.files.is_empty() && !cli.library {
            engine.restore_last_session();
        }
        if cli.library {
            if cli.files.is_empty() {
                engine.open_library_in_active_pane();
            } else {
                tracing::warn!(
                    file_count = cli.files.len(),
                    "--library ignored because file paths were provided"
                );
            }
        }
        if cli.zen {
            engine.set_zen_mode(true);
        }

        let mut boot_tasks = Vec::new();

        if engine.picker().is_some() {
            boot_tasks.push(operation::focus(PICKER_INPUT_ID));
        }

        let win_w = engine.config().raw.window.width;
        let win_h = engine.config().raw.window.height;
        let home_accent_slot = random_accent_slot();
        let ui_theme = Self::build_ui_theme(&engine);
        let iced_theme = build_iced_theme(&engine.config().palette);
        let home_user_color = home_username_color(&engine.config().palette, home_accent_slot);

        let ipc_allow_unsafe = cli.ipc_allow_unsafe;
        let ipc_socket_path = cli.ipc_socket.clone().or_else(|| {
            engine
                .config()
                .raw
                .general
                .ipc
                .then(leaf_core::ipc::pid_socket_path)
        });
        let ipc_rx_handle = ipc_socket_path.as_ref().and_then(|path| {
            match super::ipc_server::spawn_ipc_server(path.clone()) {
                Ok(handle) => {
                    tracing::info!(path = %path.display(), "IPC server listening");
                    Some(handle)
                }
                Err(err) => {
                    tracing::error!(path = %path.display(), %err, "failed to start IPC server");
                    engine.push_toast(NotifySeverity::Error, "IPC server failed", err.to_string());
                    None
                }
            }
        });

        let ipc_socket_path = ipc_rx_handle.is_some().then_some(ipc_socket_path).flatten();

        let mut app = Self {
            engine,
            gpu_sync,
            cover_handles: HashMap::new(),
            last_picker_key_nav: None,
            worker_rx_handle: WorkerStreamHandle {
                id: 1,
                receiver: Arc::new(Mutex::new(Some(rx))),
            },
            ipc_rx_handle,
            ipc_socket_path,
            ipc_allow_unsafe,
            cache_dir,
            file_dialog_open: false,
            ipc_seq: 0,
            pending_ipc_screenshots: HashMap::new(),
            pending_ipc_idle: HashMap::new(),
            modifiers: Modifiers::empty(),
            window_id: None,
            window_size: Size::new(win_w, win_h),
            cursor_pos: Point::ORIGIN,
            username: resolve_username(),
            home_accent_slot,
            ui_theme,
            iced_theme,
            home_user_color,
            resize_seq: 0,
            last_smooth_scroll_instant: None,
            last_auto_scroll_instant: None,
            file_hovered: false,
            cursor_hidden: false,
            cursor_timer_armed: false,
            last_cursor_move: None,
            page_map_wheel_accum: 0.0,
        };
        let boot_flush = app.apply_effects();
        tracing::info!(
            win_w,
            win_h,
            ipc_enabled = app.ipc_socket_path.is_some(),
            "LeafApp::boot complete"
        );
        (app, Task::batch([Task::batch(boot_tasks), boot_flush]))
    }
}
