use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use tracing_appender::non_blocking::WorkerGuard;
use tracing_subscriber::EnvFilter;

#[derive(Debug, Clone)]
pub struct XdgDirs {
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    pub state_dir: PathBuf,
    pub cache_dir: PathBuf,
}

impl XdgDirs {
    /// Resolve and create the four `$XDG_*_HOME/leaf` directories on startup.
    pub fn ensure_created() -> std::io::Result<Self> {
        let home = env::var_os("HOME")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                tracing::warn!("HOME unset or empty; falling back to '.' for XDG dirs");
                PathBuf::from(".")
            });

        let resolve_xdg = |var: &str, default_rel: &str| -> PathBuf {
            env::var_os(var)
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .unwrap_or_else(|| home.join(default_rel))
        };

        let config_base = resolve_xdg("XDG_CONFIG_HOME", ".config");
        let data_base = resolve_xdg("XDG_DATA_HOME", ".local/share");
        let state_base = resolve_xdg("XDG_STATE_HOME", ".local/state");
        let cache_base = resolve_xdg("XDG_CACHE_HOME", ".cache");

        let dirs = Self {
            config_dir: config_base.join("leaf"),
            data_dir: data_base.join("leaf"),
            state_dir: state_base.join("leaf"),
            cache_dir: cache_base.join("leaf"),
        };

        fs::create_dir_all(&dirs.config_dir)?;
        fs::create_dir_all(&dirs.data_dir)?;
        fs::create_dir_all(&dirs.state_dir)?;
        fs::create_dir_all(&dirs.cache_dir)?;
        fs::create_dir_all(dirs.covers_cache_dir())?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for private_dir in [&dirs.data_dir, &dirs.state_dir] {
                if let Err(e) = fs::set_permissions(private_dir, fs::Permissions::from_mode(0o700))
                {
                    tracing::warn!(path = %private_dir.display(), %e, "failed to chmod XDG dir to 0700");
                }
            }
        }

        Ok(dirs)
    }

    pub fn from_root(root: &Path) -> Self {
        Self {
            config_dir: root.join("cfg"),
            data_dir: root.join("data"),
            state_dir: root.join("state"),
            cache_dir: root.join("cache"),
        }
    }

    pub fn config_file(&self) -> PathBuf {
        self.config_dir.join("config.toml")
    }

    pub fn state_db(&self) -> PathBuf {
        self.data_dir.join("state.db")
    }

    pub fn dicts_db(&self) -> PathBuf {
        self.data_dir.join("dicts.db")
    }

    pub fn covers_cache_dir(&self) -> PathBuf {
        self.cache_dir.join("covers")
    }
}

/// Replace a leading `$HOME` prefix with `~` for display.
pub fn shorten_home(path: &Path) -> String {
    let s = path.to_string_lossy();
    if let Ok(home) = env::var("HOME")
        && !home.is_empty()
    {
        let home = home.trim_end_matches('/');
        if s == home {
            return "~".to_owned();
        }
        if let Some(rest) = s.strip_prefix(home)
            && rest.starts_with('/')
        {
            return format!("~{rest}");
        }
    }
    s.into_owned()
}

/// Sanitize an arbitrary title/URL segment into a safe filename stem capped at `max_len`.
pub fn sanitize_filename_stem(raw: &str, max_len: usize) -> String {
    let stem: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .take(max_len)
        .collect();
    if stem.is_empty() {
        "leaf".to_owned()
    } else {
        stem
    }
}

/// Keep at most `keep` log files (`leaf.log` and `leaf.log.*`) in `state_dir`.
pub fn prune_old_logs(state_dir: &Path, keep: usize) {
    let rd = match fs::read_dir(state_dir) {
        Ok(rd) => rd,
        Err(e) => {
            tracing::warn!(path = %state_dir.display(), %e, "failed to read log directory for pruning");
            return;
        }
    };
    let mut files: Vec<(bool, String, PathBuf)> = rd
        .flatten()
        .filter_map(|entry| {
            let ft = entry.file_type().ok()?;
            if !ft.is_file() {
                return None;
            }
            let name = entry.file_name().into_string().ok()?;
            if name == "leaf.log" || name.starts_with("leaf.log.") {
                Some((name == "leaf.log", name, entry.path()))
            } else {
                None
            }
        })
        .collect();
    // Sort newest first: active `leaf.log` first, then descending date suffix.
    files.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    for (_, _, path) in files.into_iter().skip(keep) {
        if let Err(e) = fs::remove_file(&path) {
            tracing::warn!(path = %path.display(), %e, "failed to prune old log file");
        } else {
            tracing::debug!(path = %path.display(), "pruned old log file");
        }
    }
}

/// Initialize rotating daily `tracing` logs in `$XDG_STATE_HOME/leaf/leaf.log`.
pub fn init_logging(state_dir: &Path) -> Option<WorkerGuard> {
    init_logging_with_options(state_dir, None, false)
}

/// Initialize rotating daily logs with optional CLI level override and stderr mirroring.
pub fn init_logging_with_options(
    state_dir: &Path,
    log_level: Option<crate::cli::LogLevel>,
    log_stderr: bool,
) -> Option<WorkerGuard> {
    use std::io::IsTerminal;
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::util::SubscriberInitExt;

    prune_old_logs(state_dir, 10);
    let file_appender = tracing_appender::rolling::daily(state_dir, "leaf.log");
    let (non_blocking, guard) = tracing_appender::non_blocking(file_appender);
    let filter = match log_level {
        Some(level) => {
            let base = env::var("RUST_LOG")
                .ok()
                .filter(|v| !v.trim().is_empty())
                .and_then(|v| EnvFilter::try_new(v).ok());
            if let Some(mut f) = base {
                if let Ok(d) = format!("leaf_core={level}").parse() {
                    f = f.add_directive(d);
                }
                if let Ok(d) = format!("leaf_ui={level}").parse() {
                    f = f.add_directive(d);
                }
                f
            } else {
                EnvFilter::new(format!("leaf_core={level},leaf_ui={level},warn"))
            }
        }
        None => EnvFilter::try_from_default_env()
            .unwrap_or_else(|_| EnvFilter::new("leaf_core=info,leaf_ui=info,warn")),
    };

    let file_layer = tracing_subscriber::fmt::layer()
        .with_thread_names(true)
        .with_thread_ids(true)
        .with_writer(non_blocking)
        .with_ansi(false);

    if log_stderr {
        let force_color = env::var_os("CLICOLOR_FORCE").is_some_and(|v| v != "0")
            || env::var_os("FORCE_COLOR").is_some_and(|v| v != "0");
        let use_ansi =
            force_color || (std::io::stderr().is_terminal() && env::var_os("NO_COLOR").is_none());
        let stderr_layer = tracing_subscriber::fmt::layer()
            .with_thread_names(true)
            .with_thread_ids(true)
            .with_writer(std::io::stderr)
            .with_ansi(use_ansi);
        let _ = tracing_subscriber::registry()
            .with(filter)
            .with(file_layer)
            .with(stderr_layer)
            .try_init();
    } else {
        let _ = tracing_subscriber::registry()
            .with(filter)
            .with(file_layer)
            .try_init();
    }

    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        state_dir = %state_dir.display(),
        level = ?log_level,
        log_stderr,
        "leaf starting"
    );

    Some(guard)
}

/// Log panics through `tracing` before delegating to the previous hook; idempotent.
pub fn install_panic_hook() {
    static INSTALLED: std::sync::Once = std::sync::Once::new();
    INSTALLED.call_once(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let loc = info
                .location()
                .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
                .unwrap_or_else(|| "<unknown>".to_owned());
            let payload = if let Some(s) = info.payload().downcast_ref::<&str>() {
                (*s).to_owned()
            } else if let Some(s) = info.payload().downcast_ref::<String>() {
                s.clone()
            } else {
                "<non-string panic payload>".to_owned()
            };
            tracing::error!(location = %loc, payload = %payload, "unhandled panic");
            prev(info);
        }));
    });
}
