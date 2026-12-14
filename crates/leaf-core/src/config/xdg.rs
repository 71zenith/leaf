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
    /// Resolve and create `$XDG_CONFIG_HOME/leaf`, `$XDG_DATA_HOME/leaf`,
    /// `$XDG_STATE_HOME/leaf`, and `$XDG_CACHE_HOME/leaf` on startup.
    pub fn ensure_created() -> std::io::Result<Self> {
        let home = env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));

        let config_base = env::var_os("XDG_CONFIG_HOME")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"));
        let data_base = env::var_os("XDG_DATA_HOME")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".local/share"));
        let state_base = env::var_os("XDG_STATE_HOME")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".local/state"));
        let cache_base = env::var_os("XDG_CACHE_HOME")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".cache"));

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

        Ok(dirs)
    }

    pub fn for_temp_root(root: &Path) -> Self {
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

    pub fn covers_cache_dir(&self) -> PathBuf {
        self.cache_dir.join("covers")
    }
}

/// Initialize rotating daily `tracing` logs in `$XDG_STATE_HOME/leaf/leaf.log`.
pub fn init_logging(state_dir: &Path) -> Option<WorkerGuard> {
    let file_appender = tracing_appender::rolling::daily(state_dir, "leaf.log");
    let (non_blocking, guard) = tracing_appender::non_blocking(file_appender);
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));

    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(non_blocking)
        .with_ansi(false)
        .try_init();

    Some(guard)
}
