use std::path::Path;
use std::time::Duration;

use rusqlite::Connection;

/// Current SQLite schema version.
const SCHEMA_VERSION: i64 = 4;

pub(super) fn open_configured_conn(path: &Path) -> rusqlite::Result<Connection> {
    if let Some(parent) = path.parent()
        && let Err(e) = std::fs::create_dir_all(parent)
    {
        tracing::warn!(path = %parent.display(), %e, "failed to create sqlite parent directory");
    }
    let conn = Connection::open(path)?;
    conn.busy_timeout(Duration::from_millis(5000))?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS document_state (
            canonical_path    TEXT PRIMARY KEY,
            title             TEXT NOT NULL,
            format            TEXT NOT NULL,
            page              INTEGER NOT NULL,
            norm_y            REAL NOT NULL,
            norm_x            REAL NOT NULL DEFAULT 0.0,
            zoom_json         TEXT NOT NULL,
            overrides_json    TEXT NOT NULL,
            last_opened       INTEGER NOT NULL,
            total_pages       INTEGER NOT NULL DEFAULT 0,
            pace_samples_json TEXT NOT NULL DEFAULT '[]'
        );
        CREATE TABLE IF NOT EXISTS yank_ring (
            id          INTEGER PRIMARY KEY AUTOINCREMENT,
            content     TEXT NOT NULL,
            source_path TEXT,
            page        INTEGER NOT NULL,
            created_at  INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS bookmarks (
            scope_path  TEXT NOT NULL,
            register    TEXT NOT NULL,
            target_path TEXT NOT NULL,
            title       TEXT NOT NULL,
            label       TEXT NOT NULL,
            page        INTEGER NOT NULL,
            norm_y      REAL NOT NULL,
            norm_x      REAL NOT NULL,
            updated_at  INTEGER NOT NULL,
            PRIMARY KEY (scope_path, register)
        );
        CREATE TABLE IF NOT EXISTS page_dwell (
            file_path  TEXT NOT NULL,
            page       INTEGER NOT NULL,
            total_secs REAL NOT NULL DEFAULT 0.0,
            visits     INTEGER NOT NULL DEFAULT 0,
            last_ts    INTEGER NOT NULL,
            PRIMARY KEY (file_path, page)
        );
        CREATE TABLE IF NOT EXISTS epub_layout_cache (
            canonical_path TEXT PRIMARY KEY,
            file_len       INTEGER NOT NULL,
            mtime_nanos    TEXT NOT NULL,
            config_key     TEXT NOT NULL,
            title          TEXT NOT NULL,
            page_count     INTEGER NOT NULL,
            toc_json       TEXT NOT NULL,
            updated_at     INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS workspaces (
            name                TEXT PRIMARY KEY,
            dual                INTEGER NOT NULL,
            split_ratio         REAL NOT NULL,
            active_is_secondary INTEGER NOT NULL,
            primary_path        TEXT,
            primary_page        INTEGER NOT NULL DEFAULT 0,
            secondary_path      TEXT,
            secondary_page      INTEGER NOT NULL DEFAULT 0,
            updated_at          INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS reading_sessions (
            id           INTEGER PRIMARY KEY AUTOINCREMENT,
            started_at   INTEGER NOT NULL,
            ended_at     INTEGER NOT NULL,
            duration_sec INTEGER NOT NULL,
            pages_read   INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS command_frecency (
            command      TEXT PRIMARY KEY,
            count        INTEGER NOT NULL,
            last_used_at INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS highlights (
            id         INTEGER PRIMARY KEY,
            doc_path   TEXT NOT NULL,
            page       INTEGER NOT NULL,
            rects_json TEXT NOT NULL,
            text       TEXT NOT NULL,
            note       TEXT NOT NULL,
            color      TEXT NOT NULL,
            created_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_highlights_doc_path
            ON highlights(doc_path);
        CREATE INDEX IF NOT EXISTS idx_document_state_last_opened
            ON document_state(last_opened DESC);
        CREATE INDEX IF NOT EXISTS idx_reading_sessions_started_at
            ON reading_sessions(started_at DESC);",
    )?;
    conn.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    tracing::debug!(
        path = %path.display(),
        schema_version = SCHEMA_VERSION,
        "sqlite connection configured"
    );
    Ok(conn)
}
