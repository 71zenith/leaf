//! `leaf-core`: UI-free document reader engine (MuPDF, layout, keymaps, persistence, TTS, IPC).

pub mod analytics;
pub mod bookmarks;
pub mod buffer;
pub mod cli;
pub mod clock;
pub mod command;
pub mod config;
pub mod dict;
pub mod discord;
pub mod engine;
pub mod error;
pub mod float;
pub mod highlights;
pub mod ipc;
pub mod keymap;
pub mod library;
pub mod notify;
pub mod pane;
pub mod picker;
pub mod pipe;
pub mod render;
pub mod search;
pub mod selection;
pub mod store;
pub mod text;
pub mod tts;

pub use clock::{Clock, SystemClock, TestClock};
pub use config::expand_tilde;
pub use engine::{AppState, ConfigSource, EngineEffect, InputMode, NotifySeverity};
pub use error::{LeafError, Result};
