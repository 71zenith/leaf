use std::ffi::{OsStr, OsString};
use std::fmt;
use std::path::PathBuf;

use clap::{CommandFactory, Parser, ValueEnum};

use crate::config::expand_tilde;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum LogLevel {
    Error,
    Warn,
    Info,
    Debug,
    Trace,
}

impl LogLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warn => "warn",
            Self::Info => "info",
            Self::Debug => "debug",
            Self::Trace => "trace",
        }
    }
}

impl fmt::Display for LogLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CliArgs {
    pub files: Vec<PathBuf>,
    pub config_path: Option<PathBuf>,
    pub no_config: bool,
    pub page: Option<String>,
    pub library: bool,
    pub zen: bool,
    pub log_level: Option<LogLevel>,
    pub log_stderr: bool,
    pub ipc_socket: Option<PathBuf>,
    pub ipc_allow_unsafe: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliAction {
    Run(CliArgs),
    RunMcp {
        socket_path: PathBuf,
    },
    RunRemote {
        socket_path: PathBuf,
        command: String,
        args: Vec<String>,
    },
    Help(String),
    Version(String),
    PrintDefaultConfig(&'static str),
}

#[derive(Debug, Parser)]
#[command(
    name = "leaf",
    version,
    about = "Keyboard-first Linux reader for PDF, EPUB, and CBZ"
)]
struct RawCli {
    /// Print built-in default config.toml and exit
    #[arg(long)]
    print_default_config: bool,

    /// Load an alternate config.toml (persists on :config.reload)
    #[arg(short, long, value_name = "PATH")]
    config: Option<PathBuf>,

    /// Ignore user config.toml and use built-in defaults
    #[arg(long)]
    no_config: bool,

    /// Jump to a 1-based page number or PDF label on first file
    #[arg(short, long, value_name = "PAGE")]
    page: Option<String>,

    /// Open directly into the library pane
    #[arg(long)]
    library: bool,

    /// Start in zen mode
    #[arg(long)]
    zen: bool,

    /// Log level: error, warn, info, debug, trace
    #[arg(long, value_enum, ignore_case = true, value_name = "LEVEL")]
    log_level: Option<LogLevel>,

    /// Mirror logs to stderr in addition to the log file
    #[arg(long)]
    log_stderr: bool,

    /// Enable Unix-socket JSON-RPC IPC server (optional custom socket path via --ipc=PATH)
    #[arg(
        long,
        value_name = "PATH",
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = ""
    )]
    ipc: Option<String>,

    /// Allow unsafe commands (sys.pipe, library.delete_local) over IPC
    #[arg(long)]
    ipc_allow_unsafe: bool,

    /// Run as a stdio MCP server proxying to the --ipc Unix socket
    #[arg(long)]
    mcp: bool,

    /// Send a registered command to a running leaf --ipc instance and exit
    #[arg(long, value_name = "COMMAND")]
    remote: Option<String>,

    /// Document paths to open (or arguments to --remote)
    #[arg(value_name = "PATH")]
    files: Vec<PathBuf>,
}

/// Parse CLI arguments (excluding `argv[0]`).
pub fn parse_args<I, S>(args: I) -> std::result::Result<CliAction, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let argv: Vec<OsString> = std::iter::once(OsString::from("leaf"))
        .chain(args.into_iter().map(|s| s.as_ref().to_os_string()))
        .collect();

    match RawCli::try_parse_from(argv) {
        Ok(raw) => {
            if raw.print_default_config {
                return Ok(CliAction::PrintDefaultConfig(
                    crate::config::DEFAULT_CONFIG_TOML,
                ));
            }
            let explicit_socket = raw
                .ipc
                .as_deref()
                .filter(|p| !p.is_empty())
                .map(|p| expand_tilde(&PathBuf::from(p)));
            if raw.mcp {
                let socket_path = explicit_socket.unwrap_or_else(crate::ipc::default_socket_path);
                return Ok(CliAction::RunMcp { socket_path });
            }
            if let Some(command) = raw.remote {
                let socket_path = explicit_socket.unwrap_or_else(crate::ipc::default_socket_path);
                let args = raw
                    .files
                    .into_iter()
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect();
                return Ok(CliAction::RunRemote {
                    socket_path,
                    command,
                    args,
                });
            }
            let ipc_socket = raw.ipc.map(|p| {
                if p.is_empty() {
                    crate::ipc::pid_socket_path()
                } else {
                    expand_tilde(&PathBuf::from(p))
                }
            });
            if let Some(p) = &raw.page
                && p.is_empty()
            {
                return Err("missing value for --page".to_owned());
            }
            Ok(CliAction::Run(CliArgs {
                files: raw.files,
                config_path: raw.config.map(|p| expand_tilde(&p)),
                no_config: raw.no_config,
                page: raw.page,
                library: raw.library,
                zen: raw.zen,
                log_level: raw.log_level,
                log_stderr: raw.log_stderr,
                ipc_socket,
                ipc_allow_unsafe: raw.ipc_allow_unsafe,
            }))
        }
        Err(err) => match err.kind() {
            clap::error::ErrorKind::DisplayHelp => {
                Ok(CliAction::Help(RawCli::command().render_help().to_string()))
            }
            clap::error::ErrorKind::DisplayVersion => Ok(CliAction::Version(format!(
                "leaf {}",
                env!("CARGO_PKG_VERSION")
            ))),
            _ => Err(err.to_string()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn help_and_version_short_circuit() {
        assert!(matches!(parse_args(["-h"]), Ok(CliAction::Help(_))));
        assert!(matches!(parse_args(["--help"]), Ok(CliAction::Help(_))));
        assert_eq!(
            parse_args(["-V"]),
            Ok(CliAction::Version(format!(
                "leaf {}",
                env!("CARGO_PKG_VERSION")
            )))
        );
        assert_eq!(
            parse_args(["--version"]),
            Ok(CliAction::Version(format!(
                "leaf {}",
                env!("CARGO_PKG_VERSION")
            )))
        );
    }

    #[test]
    fn parses_all_flags_and_equals_syntax() {
        let action = parse_args([
            "-c",
            "/tmp/leaf.toml",
            "--no-config",
            "--page=iv",
            "--library",
            "--zen",
            "--log-level=DEBUG",
            "--log-stderr",
            "book.pdf",
            "--",
            "-weird.pdf",
        ])
        .unwrap();
        let CliAction::Run(args) = action else {
            panic!("expected Run");
        };
        assert_eq!(args.config_path, Some(PathBuf::from("/tmp/leaf.toml")));
        assert!(args.no_config);
        assert_eq!(args.page.as_deref(), Some("iv"));
        assert!(args.library);
        assert!(args.zen);
        assert_eq!(args.log_level, Some(LogLevel::Debug));
        assert!(args.log_stderr);
        assert_eq!(
            args.files,
            vec![PathBuf::from("book.pdf"), PathBuf::from("-weird.pdf")]
        );
    }

    #[test]
    fn rejects_unknown_flags_missing_values_and_bad_log_levels() {
        assert!(parse_args(["--bogus"]).unwrap_err().contains("--bogus"));
        assert!(parse_args(["--config"]).is_err());
        assert!(parse_args(["--page="]).is_err());
        assert!(parse_args(["--log-level", "verbose"]).is_err());
    }

    #[test]
    fn ipc_flag_does_not_consume_positional_file() {
        let CliAction::Run(args) = parse_args(["--ipc", "book.pdf"]).unwrap() else {
            panic!("expected Run");
        };
        assert_eq!(args.ipc_socket, Some(crate::ipc::pid_socket_path()));
        assert_eq!(args.files, vec![PathBuf::from("book.pdf")]);

        let CliAction::Run(args) = parse_args(["--ipc=/tmp/custom.sock", "book.pdf"]).unwrap()
        else {
            panic!("expected Run");
        };
        assert_eq!(args.ipc_socket, Some(PathBuf::from("/tmp/custom.sock")));
        assert_eq!(args.files, vec![PathBuf::from("book.pdf")]);
    }
}
