use std::path::Path;
use std::time::Duration;

use rusqlite::{Connection, params};

use super::{cell_bytes, collect_query, desired_path_value, storage_is_desired};

/// One-time migration (user_version 1 -> 2): unify path storage to
/// the canonical conditional format (TEXT if valid UTF-8, else BLOB)
/// and merge duplicate rows a TEXT row and its BLOB twin may have
/// created while both storage classes were written. Best-effort:
/// failures log and leave mixed storage (readers handle both).
fn migrate_path_storage(conn: &Connection) {
    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap_or(0);
    if version >= 2 {
        return;
    }
    let work = || -> rusqlite::Result<()> {
        conn.execute_batch("BEGIN IMMEDIATE")?;
        let res = migrate_path_storage_inner(conn);
        match &res {
            Ok(()) => {
                conn.pragma_update(None, "user_version", 2)
                    .and_then(|()| conn.execute_batch("COMMIT"))
                    .inspect_err(|_| {
                        let _ = conn.execute_batch("ROLLBACK");
                    })?;
            }
            Err(_) => {
                let _ = conn.execute_batch("ROLLBACK");
            }
        }
        res
    };
    if let Err(e) = work() {
        tracing::error!(%e, "path storage migration failed; continuing with mixed storage");
    }
}

/// One-time migration to user_version 3 (breaking, by design):
/// - bookmarks: intentionally NOT converted. v2 rows span two
///   storage eras with no version marker (row-relative before the
///   page-norm fix, page-relative after), and no formula inverts
///   row-relative correctly across single/spread-offset/RTL modes —
///   converting would corrupt the page-relative majority to maybe
///   fix a shrinking minority of dual-spread marks. Rows keep their
///   stored values; new marks are page-relative.
/// - reading_sessions dropped (session recording was removed; the
///   table was created-but-unused legacy).
/// - document_state gains norm_x (row-relative pair of norm_y) so
///   horizontal anchor position persists and restores.
fn migrate_to_v3(conn: &Connection) {
    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap_or(0);
    if version >= 3 {
        return;
    }
    let work = || -> rusqlite::Result<()> {
        conn.execute_batch("BEGIN IMMEDIATE")?;
        // Version re-read INSIDE the transaction: two processes racing
        // the migration can't both pass the check (BEGIN IMMEDIATE
        // serializes writers; the loser re-reads version >= 3 here).
        let res = (|| {
            let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
            if version >= 3 {
                return Ok(false);
            }
            exec_add_column_if_missing(
                conn,
                "ALTER TABLE document_state ADD COLUMN norm_x REAL NOT NULL DEFAULT 0.0",
            )?;
            conn.execute_batch("DROP TABLE IF EXISTS reading_sessions;")?;
            Ok::<bool, rusqlite::Error>(true)
        })();
        match res {
            Ok(true) => conn
                .pragma_update(None, "user_version", 3)
                .and_then(|()| conn.execute_batch("COMMIT"))
                .inspect_err(|_| {
                    let _ = conn.execute_batch("ROLLBACK");
                }),
            Ok(false) => conn.execute_batch("COMMIT"),
            Err(e) => {
                let _ = conn.execute_batch("ROLLBACK");
                Err(e)
            }
        }
    };
    if let Err(e) = work() {
        tracing::error!(%e, "v3 migration failed; continuing with v2 schema semantics");
    }
}

fn migrate_path_storage_inner(conn: &Connection) -> rusqlite::Result<()> {
    use rusqlite::types::Value;
    // document_state: keep newest (last_opened) per path bytes.
    {
        let rows: Vec<(i64, Value, i64)> = collect_query(
            conn,
            "SELECT rowid, canonical_path, last_opened FROM document_state",
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, Value>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            },
        )?;
        let mut groups: std::collections::HashMap<Vec<u8>, Vec<(i64, Value, i64)>> =
            std::collections::HashMap::new();
        for (rowid, key, last) in rows {
            groups
                .entry(cell_bytes(&key))
                .or_default()
                .push((rowid, key, last));
        }
        for (bytes, mut members) in groups {
            members.sort_by_key(|m| m.2);
            let (keep_rowid, keep_val, _) = members.pop().expect("non-empty group");
            for (rowid, _, _) in &members {
                conn.execute(
                    "DELETE FROM document_state WHERE rowid = ?1",
                    params![rowid],
                )?;
            }
            if !storage_is_desired(&keep_val, &bytes) {
                conn.execute(
                    "UPDATE document_state SET canonical_path = ?1 WHERE rowid = ?2",
                    params![desired_path_value(&bytes), keep_rowid],
                )?;
            }
        }
    }
    // bookmarks: keep newest (updated_at) per (scope bytes, register);
    // empty-text scope is the global marker and stays TEXT.
    {
        let rows: Vec<(i64, Value, String, Value, i64)> = collect_query(
            conn,
            "SELECT rowid, scope_path, register, target_path, updated_at FROM bookmarks",
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, Value>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Value>(3)?,
                    r.get::<_, i64>(4)?,
                ))
            },
        )?;
        type BKey = (Vec<u8>, String);
        let mut groups: std::collections::HashMap<BKey, Vec<(i64, Value, Value, i64)>> =
            std::collections::HashMap::new();
        for (rowid, scope, reg, target, upd) in rows {
            groups
                .entry((cell_bytes(&scope), reg))
                .or_default()
                .push((rowid, scope, target, upd));
        }
        for ((scope_bytes, _), mut members) in groups {
            members.sort_by_key(|m| m.3);
            let (keep_rowid, keep_scope, keep_target, _) = members.pop().expect("non-empty group");
            for (rowid, _, _, _) in &members {
                conn.execute("DELETE FROM bookmarks WHERE rowid = ?1", params![rowid])?;
            }
            let new_scope = if scope_bytes.is_empty() {
                Value::Text(String::new())
            } else {
                desired_path_value(&scope_bytes)
            };
            let target_bytes = cell_bytes(&keep_target);
            if !storage_is_desired(&keep_scope, &scope_bytes)
                || !storage_is_desired(&keep_target, &target_bytes)
            {
                conn.execute(
                    "UPDATE bookmarks SET scope_path = ?1, target_path = ?2 WHERE rowid = ?3",
                    params![new_scope, desired_path_value(&target_bytes), keep_rowid],
                )?;
            }
        }
    }
    // page_dwell: merge duplicates (sum secs/visits, max last_ts).
    {
        let rows: Vec<(i64, Value, i64, f64, i64, i64)> = collect_query(
            conn,
            "SELECT rowid, file_path, page, total_secs, visits, last_ts FROM page_dwell",
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, Value>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, f64>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, i64>(5)?,
                ))
            },
        )?;
        type DKey = (Vec<u8>, i64);
        type DRow = (i64, Value, f64, i64, i64);
        let mut groups: std::collections::HashMap<DKey, Vec<DRow>> =
            std::collections::HashMap::new();
        for (rowid, key, page, secs, visits, last) in rows {
            groups
                .entry((cell_bytes(&key), page))
                .or_default()
                .push((rowid, key, secs, visits, last));
        }
        for ((bytes, page), members) in groups {
            let merged_secs: f64 = members.iter().map(|m| m.2).sum();
            let merged_visits: i64 = members.iter().map(|m| m.3).sum();
            let merged_last: i64 = members.iter().map(|m| m.4).max().unwrap_or(0);
            let needs_merge = members.len() > 1
                || !(members.len() == 1 && storage_is_desired(&members[0].1, &bytes));
            if !needs_merge {
                continue;
            }
            for (rowid, _, _, _, _) in &members {
                conn.execute("DELETE FROM page_dwell WHERE rowid = ?1", params![rowid])?;
            }
            conn.execute(
                "INSERT INTO page_dwell (file_path, page, total_secs, visits, last_ts)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    desired_path_value(&bytes),
                    page,
                    merged_secs,
                    merged_visits,
                    merged_last
                ],
            )?;
        }
    }
    // Append-only tables: unify storage class in place (no PK merges).
    for (table, col) in [("yank_ring", "source_path")] {
        let rows: Vec<(i64, Value)> = collect_query(
            conn,
            &format!("SELECT rowid, {col} FROM {table} WHERE {col} IS NOT NULL"),
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Value>(1)?)),
        )?;
        for (rowid, val) in rows {
            let bytes = cell_bytes(&val);
            if !storage_is_desired(&val, &bytes) {
                conn.execute(
                    &format!("UPDATE {table} SET {col} = ?1 WHERE rowid = ?2"),
                    params![desired_path_value(&bytes), rowid],
                )?;
            }
        }
    }
    Ok(())
}

pub(super) fn open_configured_conn(path: &Path) -> rusqlite::Result<Connection> {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let conn = Connection::open(path)?;
    conn.busy_timeout(Duration::from_millis(5000))?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS document_state (
            canonical_path TEXT PRIMARY KEY,
            title TEXT NOT NULL,
            format TEXT NOT NULL,
            page INTEGER NOT NULL,
            norm_y REAL NOT NULL,
            norm_x REAL NOT NULL DEFAULT 0.0,
            zoom_json TEXT NOT NULL,
            overrides_json TEXT NOT NULL,
            last_opened INTEGER NOT NULL,
            total_pages INTEGER NOT NULL DEFAULT 0,
            pace_samples_json TEXT NOT NULL DEFAULT '[]'
        );
        CREATE TABLE IF NOT EXISTS yank_ring (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            content TEXT NOT NULL,
            source_path TEXT,
            page INTEGER NOT NULL,
            created_at INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS bookmarks (
            scope_path TEXT NOT NULL,
            register TEXT NOT NULL,
            target_path TEXT NOT NULL,
            title TEXT NOT NULL,
            label TEXT NOT NULL,
            page INTEGER NOT NULL,
            norm_y REAL NOT NULL,
            norm_x REAL NOT NULL,
            updated_at INTEGER NOT NULL,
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
        );",
    )?;
    ensure_document_state_columns(&conn)?;
    migrate_path_storage(&conn);
    migrate_to_v3(&conn);
    // Created after migrate_to_v3 because v3 dropped the unused legacy table.
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS reading_sessions (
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
        );",
    )?;
    Ok(conn)
}

fn exec_add_column_if_missing(conn: &Connection, sql: &str) -> rusqlite::Result<()> {
    match conn.execute(sql, []) {
        Ok(_) => Ok(()),
        Err(rusqlite::Error::SqliteFailure(_, Some(ref msg)))
            if msg.contains("duplicate column name") =>
        {
            Ok(())
        }
        Err(e) => Err(e),
    }
}

fn ensure_document_state_columns(conn: &Connection) -> rusqlite::Result<()> {
    let mut stmt = conn.prepare("PRAGMA table_info(document_state)")?;
    let cols: Vec<String> = stmt
        .query_map([], |row| row.get::<_, String>(1))?
        .flatten()
        .collect();
    if !cols.iter().any(|c| c == "total_pages") {
        exec_add_column_if_missing(
            conn,
            "ALTER TABLE document_state ADD COLUMN total_pages INTEGER NOT NULL DEFAULT 0",
        )?;
    }
    if !cols.iter().any(|c| c == "norm_x") {
        exec_add_column_if_missing(
            conn,
            "ALTER TABLE document_state ADD COLUMN norm_x REAL NOT NULL DEFAULT 0.0",
        )?;
    }
    if !cols.iter().any(|c| c == "pace_samples_json") {
        exec_add_column_if_missing(
            conn,
            "ALTER TABLE document_state ADD COLUMN pace_samples_json TEXT NOT NULL DEFAULT '[]'",
        )?;
    }
    Ok(())
}
