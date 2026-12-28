use std::path::PathBuf;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum LeafError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("MuPDF error: {0}")]
    MuPdf(#[from] mupdf::Error),

    #[error("ZIP error: {0}")]
    Zip(#[from] zip::result::ZipError),

    #[error("TOML parse error: {0}")]
    TomlDe(#[from] toml::de::Error),

    #[error("TOML serialize error: {0}")]
    TomlSer(#[from] toml::ser::Error),

    #[error("Glob pattern error: {0}")]
    Glob(#[from] globset::Error),

    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("Unsupported or empty document: {0}")]
    UnsupportedDocument(String),

    #[error("Document requires a password")]
    PasswordRequired,

    #[error("Incorrect password")]
    IncorrectPassword,

    #[error("File not found: {0}")]
    FileNotFound(PathBuf),

    #[error("Config error: {0}")]
    Config(String),

    #[error("HTTP error: {0}")]
    Http(String),

    #[error("Dictionary error: {0}")]
    Dict(String),

    #[error("TTS error: {0}")]
    Tts(String),
}

pub type Result<T> = std::result::Result<T, LeafError>;
