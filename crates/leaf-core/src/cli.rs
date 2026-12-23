use std::ffi::OsStr;
use std::fmt;
use std::path::PathBuf;

use crate::config::expand_tilde;

pub const HELP_TEXT: &str = "\
Usage: leaf [OPTIONS] [PATH ...]

Options:
  -h, --help                Print help and exit
  -V, --version               Print version and exit
      --print-default-config  Print built-in default config.toml and exit
  -c, --config <PATH>         Load an alternate config.toml (persists on :config.reload)
      --no-config           Ignore user config.toml and use built-in defaults
  -p, --page <PAGE>         Jump to a 1-based page number or PDF label on first file
      --library             Open directly into the library pane
      --zen                 Start in zen mode
      --log-level <LEVEL>   Log level: error, warn, info, debug, trace
      --log-stderr          Mirror logs to stderr in addition to the log file
      --                    Stop parsing flags
";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogLevel {
    Error,
    Warn,
    Info,
    Debug,
    Trace,
}

impl LogLevel {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "error" => Some(Self::Error),
            "warn" => Some(Self::Warn),
            "info" => Some(Self::Info),
            "debug" => Some(Self::Debug),
            "trace" => Some(Self::Trace),
            _ => None,
        }
    }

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
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliAction {
    Run(CliArgs),
    Help(&'static str),
    Version(String),
    PrintDefaultConfig(&'static str),
}

fn require_value(
    flag: &str,
    inline: Option<&str>,
    iter: &mut impl Iterator<Item = std::ffi::OsString>,
) -> std::result::Result<String, String> {
    if let Some(val) = inline {
        if val.is_empty() {
            return Err(format!("missing value for {flag}\n\n{HELP_TEXT}"));
        }
        return Ok(val.to_owned());
    }
    let next = iter
        .next()
        .ok_or_else(|| format!("missing value for {flag}\n\n{HELP_TEXT}"))?;
    next.into_string()
        .map_err(|_| format!("non-UTF-8 value for {flag}\n\n{HELP_TEXT}"))
}

/// Parse CLI arguments (excluding `argv[0]`).
pub fn parse_args<I, S>(args: I) -> std::result::Result<CliAction, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let mut iter = args.into_iter().map(|s| s.as_ref().to_os_string());
    let mut parsed = CliArgs::default();
    let mut positional_only = false;

    while let Some(raw) = iter.next() {
        if positional_only {
            parsed.files.push(PathBuf::from(raw));
            continue;
        }
        let Ok(text) = raw.clone().into_string() else {
            parsed.files.push(PathBuf::from(raw));
            continue;
        };
        if text == "--" {
            positional_only = true;
            continue;
        }
        if text == "-h" || text == "--help" {
            return Ok(CliAction::Help(HELP_TEXT));
        }
        if text == "-V" || text == "--version" {
            return Ok(CliAction::Version(format!(
                "leaf {}",
                env!("CARGO_PKG_VERSION")
            )));
        }
        if text == "--print-default-config" {
            return Ok(CliAction::PrintDefaultConfig(
                crate::config::DEFAULT_CONFIG_TOML,
            ));
        }
        if text == "--no-config" {
            parsed.no_config = true;
            continue;
        }
        if text == "--library" {
            parsed.library = true;
            continue;
        }
        if text == "--zen" {
            parsed.zen = true;
            continue;
        }
        if text == "--log-stderr" {
            parsed.log_stderr = true;
            continue;
        }
        if text == "-c" || text == "--config" {
            let val = require_value(&text, None, &mut iter)?;
            parsed.config_path = Some(expand_tilde(std::path::Path::new(&val)));
            continue;
        }
        if let Some(val) = text.strip_prefix("--config=") {
            let val = require_value("--config", Some(val), &mut iter)?;
            parsed.config_path = Some(expand_tilde(std::path::Path::new(&val)));
            continue;
        }
        if text == "-p" || text == "--page" {
            let val = require_value(&text, None, &mut iter)?;
            parsed.page = Some(val);
            continue;
        }
        if let Some(val) = text.strip_prefix("--page=") {
            let val = require_value("--page", Some(val), &mut iter)?;
            parsed.page = Some(val);
            continue;
        }
        if text == "--log-level" {
            let val = require_value(&text, None, &mut iter)?;
            let level = LogLevel::parse(&val)
                .ok_or_else(|| format!("invalid log level '{val}'\n\n{HELP_TEXT}"))?;
            parsed.log_level = Some(level);
            continue;
        }
        if let Some(val) = text.strip_prefix("--log-level=") {
            let val = require_value("--log-level", Some(val), &mut iter)?;
            let level = LogLevel::parse(&val)
                .ok_or_else(|| format!("invalid log level '{val}'\n\n{HELP_TEXT}"))?;
            parsed.log_level = Some(level);
            continue;
        }
        if text.starts_with('-') && text != "-" {
            return Err(format!("unknown flag: {text}\n\n{HELP_TEXT}"));
        }
        parsed.files.push(PathBuf::from(raw));
    }

    Ok(CliAction::Run(parsed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn help_and_version_short_circuit() {
        assert_eq!(parse_args(["-h"]), Ok(CliAction::Help(HELP_TEXT)));
        assert_eq!(parse_args(["--help"]), Ok(CliAction::Help(HELP_TEXT)));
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
        assert!(
            parse_args(["--config"])
                .unwrap_err()
                .contains("missing value")
        );
        assert!(
            parse_args(["--page="])
                .unwrap_err()
                .contains("missing value")
        );
        assert!(
            parse_args(["--log-level", "verbose"])
                .unwrap_err()
                .contains("invalid log level")
        );
    }
}
