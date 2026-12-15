use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError, Sender, SyncSender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, params};

use crate::bookmarks::BookmarkEntry;
use crate::config::WindowOverrides;
use crate::pane::ZoomMode;
use crate::picker::RecentFileEntry;

#[derive(Debug, Clone)]
pub struct SavedDocState {
    pub canonical_path: PathBuf,
    pub title: String,
    pub format: String,
    pub page: u32,
    pub norm_y: f32,
    pub norm_x: f32,
    pub zoom_mode: ZoomMode,
    pub overrides: WindowOverrides,
    pub last_opened: i64,
    pub total_pages: u32,
    pub pace_samples: Vec<f32>,
}

#[derive(Debug, Clone)]
pub struct PageDwellRecord {
    pub file_path: PathBuf,
    pub page: u32,
    pub total_secs: f32,
    pub visits: u32,
    pub last_ts: i64,
}

#[derive(Debug, Default)]
pub struct InitialStoreData {
    pub docs: HashMap<PathBuf, SavedDocState>,
    pub recent_files: Vec<RecentFileEntry>,
    pub yank_ring: Vec<String>,
    pub bookmarks: Vec<BookmarkEntry>,
    pub page_dwell: Vec<PageDwellRecord>,
}

enum StoreMsg {
    SaveDoc(SavedDocState),
    PushYank {
        content: String,
        source_path: Option<PathBuf>,
        page: u32,
    },
    UpsertBookmark(BookmarkEntry),
    DeleteBookmark {
        scope_path: Option<PathBuf>,
        register: char,
    },
    RecordPageDwell {
        file_path: PathBuf,
        page: u32,
        delta_secs: f32,
        delta_visits: u32,
        last_ts: i64,
    },
    UpdatePaceSamples {
        file_path: PathBuf,
        pace_samples_json: String,
    },
    DeleteDocState(PathBuf),
    Flush(SyncSender<()>),
    Shutdown(SyncSender<()>),
}

/// Asynchronous SQLite `WAL` persistence writer (`busy_timeout = 5000ms`),
/// debouncing document scroll saves (`500ms`) with synchronous exit flushing.
pub struct StoreHandle {
    tx: Sender<StoreMsg>,
    handle: Option<JoinHandle<()>>,
}

impl StoreHandle {
    pub fn open_and_load(db_path: &Path) -> std::result::Result<(Self, InitialStoreData), String> {
        Self::open_and_load_with_options(db_path, true)
    }

    pub fn open_and_load_with_options(
        db_path: &Path,
        load_analytics: bool,
    ) -> std::result::Result<(Self, InitialStoreData), String> {
        let initial = match load_initial_sync_with_options(db_path, load_analytics) {
            Ok(data) => data,
            Err(err) => {
                tracing::warn!(path = %db_path.display(), %err, "sqlite initial load failed; continuing with empty state");
                InitialStoreData::default()
            }
        };
        let db = db_path.to_path_buf();
        let (tx, rx) = mpsc::channel::<StoreMsg>();

        let handle = thread::Builder::new()
            .name("leaf-sqlite-store".to_owned())
            .spawn(move || {
                let conn = match open_configured_conn(&db) {
                    Ok(c) => c,
                    Err(e) => {
                        tracing::error!(path = %db.display(), %e, "sqlite open failed");
                        return;
                    }
                };
                let debounce = Duration::from_millis(500);
                let mut pending_docs: HashMap<PathBuf, (Instant, SavedDocState)> = HashMap::new();

                loop {
                    let next_timeout = pending_docs
                        .values()
                        .map(|(deadline, _)| deadline.saturating_duration_since(Instant::now()))
                        .min();

                    let msg = match next_timeout {
                        Some(wait) => rx.recv_timeout(wait),
                        None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
                    };

                    match msg {
                        Ok(StoreMsg::SaveDoc(doc)) => {
                            pending_docs.insert(
                                doc.canonical_path.clone(),
                                (Instant::now() + debounce, doc),
                            );
                        }
                        Ok(StoreMsg::PushYank {
                            content,
                            source_path,
                            page,
                        }) => {
                            if let Err(e) = write_yank(&conn, &content, source_path.as_deref(), page) { tracing::error!(%e, "sqlite yank write failed"); }
                        }
                        Ok(StoreMsg::UpsertBookmark(entry)) => {
                            if let Err(e) = write_bookmark(&conn, &entry) { tracing::error!(%e, "sqlite bookmark write failed"); }
                        }
                        Ok(StoreMsg::DeleteBookmark {
                            scope_path,
                            register,
                        }) => {
                            if let Err(e) = delete_bookmark_row(&conn, scope_path.as_deref(), register) { tracing::error!(%e, "sqlite bookmark delete write failed"); }
                        }
                        Ok(StoreMsg::RecordPageDwell {
                            file_path,
                            page,
                            delta_secs,
                            delta_visits,
                            last_ts,
                        }) => {
                            if let Err(e) = write_page_dwell(
                                &conn,
                                &file_path,
                                page,
                                delta_secs,
                                delta_visits,
                                last_ts,
                            ) {
                                tracing::error!(%e, "sqlite page dwell write failed");
                            }
                        }
                        Ok(StoreMsg::UpdatePaceSamples {
                            file_path,
                            pace_samples_json,
                        }) => {
                            if let Err(e) = write_pace_samples(&conn, &file_path, &pace_samples_json) {
                                tracing::error!(%e, "sqlite pace samples write failed");
                            }
                            // A debounced SaveDoc flushed later would
                            // overwrite this newer pace with its older
                            // snapshot; patch the pending doc in place.
                            if let Some((_, doc)) = pending_docs.get_mut(&file_path)
                                && let Ok(samples) =
                                    serde_json::from_str::<Vec<f32>>(&pace_samples_json)
                            {
                                doc.pace_samples = samples;
                            }
                        }
                        Ok(StoreMsg::DeleteDocState(file_path)) => {
                            pending_docs.remove(&file_path);
                            if let Err(e) = delete_doc_state_row(&conn, &file_path) {
                                tracing::error!(%e, "sqlite doc state delete failed");
                            }
                        }
                        Ok(StoreMsg::Flush(ack)) => {
                            flush_all_pending(&conn, &mut pending_docs);
                            let _ = ack.send(());
                        }
                        Ok(StoreMsg::Shutdown(ack)) => {
                            flush_all_pending(&conn, &mut pending_docs);
                            let _ = ack.send(());
                            break;
                        }
                        Err(RecvTimeoutError::Disconnected) => {
                            flush_all_pending(&conn, &mut pending_docs);
                            break;
                        }
                        Err(RecvTimeoutError::Timeout) => {}
                    }

                    let now = Instant::now();
                    let ready: Vec<PathBuf> = pending_docs
                        .iter()
                        .filter(|&(_, (deadline, _))| now >= *deadline)
                        .map(|(p, _)| p.clone())
                        .collect();
                    for path in ready {
                        if let Some((_, doc)) = pending_docs.remove(&path)
                            && let Err(e) = write_doc_state(&conn, &doc)
                        {
                            tracing::error!(%e, path = %path.display(), "sqlite doc state write failed");
                        }
                    }
                }
            })
            .map_err(|e| e.to_string())?;

        Ok((
            Self {
                tx,
                handle: Some(handle),
            },
            initial,
        ))
    }

    pub fn save_doc_debounced(&self, doc: SavedDocState) {
        self.send_logged(StoreMsg::SaveDoc(doc));
    }

    pub fn push_yank(&self, content: String, source_path: Option<PathBuf>, page: u32) {
        self.send_logged(StoreMsg::PushYank {
            content,
            source_path,
            page,
        });
    }

    pub fn upsert_bookmark(&self, entry: BookmarkEntry) {
        self.send_logged(StoreMsg::UpsertBookmark(entry));
    }

    pub fn delete_bookmark(&self, scope_path: Option<PathBuf>, register: char) {
        self.send_logged(StoreMsg::DeleteBookmark {
            scope_path,
            register,
        });
    }

    pub fn record_page_dwell(
        &self,
        file_path: PathBuf,
        page: u32,
        delta_secs: f32,
        delta_visits: u32,
        last_ts: i64,
    ) {
        self.send_logged(StoreMsg::RecordPageDwell {
            file_path,
            page,
            delta_secs,
            delta_visits,
            last_ts,
        });
    }

    pub fn update_pace_samples(&self, file_path: PathBuf, pace_samples_json: String) {
        self.send_logged(StoreMsg::UpdatePaceSamples {
            file_path,
            pace_samples_json,
        });
    }

    pub fn delete_doc_state(&self, file_path: PathBuf) {
        self.send_logged(StoreMsg::DeleteDocState(file_path));
    }

    fn send_logged(&self, msg: StoreMsg) {
        if self.tx.send(msg).is_err() {
            tracing::error!("sqlite writer unavailable; write dropped");
        }
    }

    pub fn flush_sync(&self) {
        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        if self.tx.send(StoreMsg::Flush(ack_tx)).is_err() {
            tracing::error!("sqlite flush: writer channel closed");
            return;
        }
        // The writer's busy_timeout (5s) can legitimately exceed a
        // single 2s wait: keep waiting bounded retries and surface a
        // real failure instead of silently returning unflushed.
        for _ in 0..3 {
            match ack_rx.recv_timeout(Duration::from_secs(2)) {
                Ok(()) => return,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    tracing::error!("sqlite flush: writer died before ack");
                    return;
                }
            }
        }
        tracing::error!("sqlite flush: no ack after 6s");
    }
}

impl Drop for StoreHandle {
    fn drop(&mut self) {
        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        if self.tx.send(StoreMsg::Shutdown(ack_tx)).is_ok() {
            let _ = ack_rx.recv_timeout(Duration::from_secs(2));
        }
        if let Some(h) = self.handle.take() {
            let deadline = std::time::Instant::now() + Duration::from_secs(6);
            while !h.is_finished() && std::time::Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(25));
            }
            if h.is_finished() {
                let _ = h.join();
            } else {
                tracing::error!("sqlite writer did not stop within 6s; detaching");
                drop(h);
            }
        }
    }
}

/// Path <-> storage bytes. SQLite TEXT columns accept BLOB values, so
/// we bind raw OsStr bytes: non-UTF-8 filenames round-trip exactly
/// instead of being mangled by to_string_lossy into U+FFFD.
fn path_bytes(p: &Path) -> Vec<u8> {
    std::os::unix::ffi::OsStrExt::as_bytes(p.as_os_str()).to_vec()
}

/// Canonical storage value for a path: TEXT when the bytes are valid
/// UTF-8 (matches all legacy rows, so PK equality/upserts unify),
/// BLOB only for genuinely non-UTF-8 names.
fn path_param(p: &Path) -> rusqlite::types::Value {
    desired_path_value(&path_bytes(p))
}

fn desired_path_value(bytes: &[u8]) -> rusqlite::types::Value {
    match std::str::from_utf8(bytes) {
        Ok(s) => rusqlite::types::Value::Text(s.to_owned()),
        Err(_) => rusqlite::types::Value::Blob(bytes.to_vec()),
    }
}

fn storage_is_desired(v: &rusqlite::types::Value, bytes: &[u8]) -> bool {
    match (v, std::str::from_utf8(bytes)) {
        (rusqlite::types::Value::Text(t), Ok(s)) => t == s,
        (rusqlite::types::Value::Blob(b), Err(_)) => b.as_slice() == bytes,
        _ => false,
    }
}

/// Read a path cell stored either as BLOB (new writes) or TEXT
/// (legacy rows): rusqlite's Vec<u8> conversion rejects TEXT, which
/// would silently truncate query iterators at the first legacy row.
fn cell_bytes(v: &rusqlite::types::Value) -> Vec<u8> {
    match v {
        rusqlite::types::Value::Blob(b) => b.clone(),
        rusqlite::types::Value::Text(t) => t.clone().into_bytes(),
        rusqlite::types::Value::Null => Vec::new(),
        rusqlite::types::Value::Integer(i) => i.to_string().into_bytes(),
        rusqlite::types::Value::Real(r) => r.to_string().into_bytes(),
    }
}

fn path_from_bytes(b: &[u8]) -> PathBuf {
    {
        use std::os::unix::ffi::OsStringExt;
        PathBuf::from(<std::ffi::OsString as OsStringExt>::from_vec(b.to_vec()))
    }
}

/// One path column read as (TEXT legacy | BLOB) -> `PathBuf`.
fn row_path(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<PathBuf> {
    Ok(path_from_bytes(&cell_bytes(
        &row.get::<_, rusqlite::types::Value>(index)?,
    )))
}

/// One page/count column clamped to a non-negative `u32`.
fn row_page(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<u32> {
    Ok(row.get::<_, i64>(index)?.max(0) as u32)
}

/// One normalized-coordinate column clamped to `0.0..=1.0`.
fn row_unit(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<f32> {
    Ok((row.get::<_, f64>(index)? as f32).clamp(0.0, 1.0))
}

/// Collect every row of a query, propagating the first mapping error
/// (the migration path fails loud; the initial load below instead
/// skips corrupt rows with `flatten`).
fn collect_query<T, F>(conn: &Connection, sql: &str, map_row: F) -> rusqlite::Result<Vec<T>>
where
    F: FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
{
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt
        .query_map([], map_row)?
        .collect::<rusqlite::Result<Vec<T>>>()?;
    Ok(rows)
}

/// Bookmark scope cell: the document path, or empty TEXT for global marks.
fn bookmark_scope_value(scope_path: Option<&Path>) -> rusqlite::types::Value {
    match scope_path {
        Some(path) => path_param(path),
        None => rusqlite::types::Value::Text(String::new()),
    }
}

pub fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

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
                conn.pragma_update(None, "user_version", 2)?;
                conn.execute_batch("COMMIT")?;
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
    let work = || -> rusqlite::Result<()> {
        conn.execute_batch("BEGIN IMMEDIATE")?;
        // Version re-read INSIDE the transaction: two processes racing
        // the migration can't both pass the check (BEGIN IMMEDIATE
        // serializes writers; the loser re-reads version 3 here).
        let res = (|| {
            let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
            if version >= 3 {
                return Ok(());
            }
            let _ = exec_add_column_if_missing(
                conn,
                "ALTER TABLE document_state ADD COLUMN norm_x REAL NOT NULL DEFAULT 0.0",
            );
            conn.execute_batch("DROP TABLE IF EXISTS reading_sessions;")?;
            Ok::<(), rusqlite::Error>(())
        })();
        match res {
            Ok(()) => conn
                .pragma_update(None, "user_version", 3)
                .and_then(|()| conn.execute_batch("COMMIT"))
                .inspect_err(|_| {
                    let _ = conn.execute_batch("ROLLBACK");
                }),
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

fn open_configured_conn(path: &Path) -> rusqlite::Result<Connection> {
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
        );",
    )?;
    ensure_document_state_columns(&conn)?;
    migrate_path_storage(&conn);
    migrate_to_v3(&conn);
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

fn load_initial_sync_with_options(
    db_path: &Path,
    load_analytics: bool,
) -> rusqlite::Result<InitialStoreData> {
    let conn = open_configured_conn(db_path)?;
    let mut out = InitialStoreData::default();

    let mut stmt = conn.prepare(
        "SELECT canonical_path, title, format, page, norm_y, zoom_json, overrides_json, last_opened, total_pages, pace_samples_json, norm_x
         FROM document_state
         ORDER BY last_opened DESC",
    )?;
    let rows = stmt.query_map([], |row| {
        let canonical_path = row_path(row, 0)?;
        let title: String = row.get(1)?;
        let format: String = row.get(2)?;
        let page = row_page(row, 3)?;
        let norm_y = row_unit(row, 4)?;
        let zoom_json: String = row.get(5)?;
        let overrides_json: String = row.get(6)?;
        let last_opened: i64 = row.get(7)?;
        let total_pages = row_page(row, 8)?;
        let pace_samples_json: String = row.get(9)?;
        let norm_x = row_unit(row, 10)?;
        let zoom_mode: ZoomMode = serde_json::from_str(&zoom_json).unwrap_or_else(|e| {
            tracing::warn!(%e, path = %canonical_path.display(), "corrupt zoom_json; defaulting to FitWidth");
            ZoomMode::FitWidth
        });
        let overrides: WindowOverrides = serde_json::from_str(&overrides_json).unwrap_or_else(|e| {
            tracing::warn!(%e, "corrupt overrides_json; defaulting");
            WindowOverrides::default()
        });
        let pace_samples: Vec<f32> = serde_json::from_str(&pace_samples_json).unwrap_or_else(|e| {
            tracing::warn!(%e, "corrupt pace_samples_json; defaulting");
            Vec::new()
        });
        Ok(SavedDocState {
            canonical_path,
            title,
            format,
            page,
            norm_y,
            norm_x,
            zoom_mode,
            overrides,
            last_opened,
            total_pages,
            pace_samples,
        })
    })?;

    for item in rows.flatten() {
        if out.recent_files.len() < 100 {
            out.recent_files.push(RecentFileEntry {
                path: item.canonical_path.clone(),
                title: item.title.clone(),
                page: item.page,
                format: item.format.clone(),
            });
        }
        out.docs.insert(item.canonical_path.clone(), item);
    }

    let mut yank_stmt = conn.prepare("SELECT content FROM yank_ring ORDER BY id DESC LIMIT 200")?;
    let y_rows = yank_stmt.query_map([], |row| row.get::<_, String>(0))?;
    for y in y_rows.flatten() {
        out.yank_ring.push(y);
    }

    let mut bookmark_stmt = conn.prepare(
        "SELECT scope_path, register, target_path, title, label, page, norm_y, norm_x, updated_at
         FROM bookmarks
         ORDER BY updated_at DESC",
    )?;
    let b_rows = bookmark_stmt.query_map([], |row| {
        let scope_path = row_path(row, 0)?;
        let register_text: String = row.get(1)?;
        let updated_at: i64 = row.get(8)?;
        Ok(BookmarkEntry {
            scope_path: (!scope_path.as_os_str().is_empty()).then_some(scope_path),
            register: register_text.chars().next().unwrap_or('a'),
            target_path: row_path(row, 2)?,
            title: row.get(3)?,
            label: row.get(4)?,
            page: row_page(row, 5)?,
            norm_y: row_unit(row, 6)?,
            norm_x: row_unit(row, 7)?,
            updated_at,
        })
    })?;
    for b in b_rows.flatten() {
        out.bookmarks.push(b);
    }

    if load_analytics {
        let mut page_dwell_stmt = conn.prepare(
            "SELECT file_path, page, total_secs, visits, last_ts
             FROM page_dwell",
        )?;
        let pd_rows = page_dwell_stmt.query_map([], |row| {
            Ok(PageDwellRecord {
                file_path: row_path(row, 0)?,
                page: row_page(row, 1)?,
                total_secs: row.get::<_, f64>(2)? as f32,
                visits: row_page(row, 3)?,
                last_ts: row.get(4)?,
            })
        })?;
        for pd in pd_rows.flatten() {
            out.page_dwell.push(pd);
        }
    }

    Ok(out)
}

fn flush_all_pending(conn: &Connection, pending: &mut HashMap<PathBuf, (Instant, SavedDocState)>) {
    if pending.is_empty() {
        return;
    }
    let started_tx = conn.execute_batch("BEGIN IMMEDIATE").is_ok();
    for (_, (_, doc)) in pending.drain() {
        if let Err(e) = write_doc_state(conn, &doc) {
            tracing::error!(%e, path = %doc.canonical_path.display(), "sqlite flush write failed");
        }
    }
    if started_tx && let Err(e) = conn.execute_batch("COMMIT") {
        tracing::error!(%e, "sqlite flush COMMIT failed");
    }
}

fn write_doc_state(conn: &Connection, doc: &SavedDocState) -> rusqlite::Result<()> {
    let zoom_json =
        serde_json::to_string(&doc.zoom_mode).unwrap_or_else(|_| "\"fit_width\"".to_owned());
    let overrides_json = serde_json::to_string(&doc.overrides).unwrap_or_else(|_| "{}".to_owned());
    let pace_samples_json =
        serde_json::to_string(&doc.pace_samples).unwrap_or_else(|_| "[]".to_owned());
    conn.execute(
        "INSERT INTO document_state (canonical_path, title, format, page, norm_y, zoom_json, overrides_json, last_opened, total_pages, pace_samples_json, norm_x)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
         ON CONFLICT(canonical_path) DO UPDATE SET
            title = excluded.title,
            format = excluded.format,
            page = excluded.page,
            norm_y = excluded.norm_y,
            norm_x = excluded.norm_x,
            zoom_json = excluded.zoom_json,
            overrides_json = excluded.overrides_json,
            last_opened = excluded.last_opened,
            pace_samples_json = excluded.pace_samples_json,
            total_pages = CASE WHEN excluded.total_pages > 0 THEN excluded.total_pages ELSE document_state.total_pages END",
        params![
            path_param(&doc.canonical_path),
            doc.title,
            doc.format,
            doc.page as i64,
            doc.norm_y as f64,
            zoom_json,
            overrides_json,
            doc.last_opened,
            doc.total_pages as i64,
            pace_samples_json,
            doc.norm_x as f64,
        ],
    )?;
    Ok(())
}

fn write_yank(
    conn: &Connection,
    content: &str,
    source_path: Option<&Path>,
    page: u32,
) -> rusqlite::Result<()> {
    let ts = now_unix_secs();
    let src = source_path.map(path_param);
    conn.execute(
        "INSERT INTO yank_ring (content, source_path, page, created_at) VALUES (?1, ?2, ?3, ?4)",
        params![content, src, page as i64, ts],
    )?;
    conn.execute(
        "DELETE FROM yank_ring WHERE id NOT IN (SELECT id FROM yank_ring ORDER BY id DESC LIMIT 200)",
        [],
    )?;
    Ok(())
}

fn write_bookmark(conn: &Connection, entry: &BookmarkEntry) -> rusqlite::Result<()> {
    let scope_value = bookmark_scope_value(entry.scope_path.as_deref());
    let register_text = entry.register.to_string();
    conn.execute(
        "INSERT INTO bookmarks (scope_path, register, target_path, title, label, page, norm_y, norm_x, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT(scope_path, register) DO UPDATE SET
            target_path = excluded.target_path,
            title = excluded.title,
            label = excluded.label,
            page = excluded.page,
            norm_y = excluded.norm_y,
            norm_x = excluded.norm_x,
            updated_at = excluded.updated_at",
        params![
            scope_value,
            register_text,
            path_param(&entry.target_path),
            entry.title,
            entry.label,
            entry.page as i64,
            entry.norm_y as f64,
            entry.norm_x as f64,
            entry.updated_at,
        ],
    )?;
    Ok(())
}

fn delete_bookmark_row(
    conn: &Connection,
    scope_path: Option<&Path>,
    register: char,
) -> rusqlite::Result<()> {
    conn.execute(
        "DELETE FROM bookmarks WHERE scope_path = ?1 AND register = ?2",
        params![bookmark_scope_value(scope_path), register.to_string()],
    )?;
    Ok(())
}

fn write_page_dwell(
    conn: &Connection,
    file_path: &Path,
    page: u32,
    delta_secs: f32,
    delta_visits: u32,
    last_ts: i64,
) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO page_dwell (file_path, page, total_secs, visits, last_ts)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(file_path, page) DO UPDATE SET
            total_secs = page_dwell.total_secs + excluded.total_secs,
            visits = page_dwell.visits + excluded.visits,
            last_ts = MAX(page_dwell.last_ts, excluded.last_ts)",
        params![
            path_param(file_path),
            page as i64,
            delta_secs as f64,
            delta_visits as i64,
            last_ts,
        ],
    )?;
    Ok(())
}

// UPDATE-only by design: an INSERT fallback for a missing doc row would
// need dummy values for the NOT NULL title/format/page/norm_y/zoom_json/
fn write_pace_samples(
    conn: &Connection,
    file_path: &Path,
    pace_samples_json: &str,
) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE document_state SET pace_samples_json = ?2 WHERE canonical_path = ?1",
        params![path_param(file_path), pace_samples_json],
    )?;
    Ok(())
}

fn delete_doc_state_row(conn: &Connection, file_path: &Path) -> rusqlite::Result<()> {
    let path_value = path_param(file_path);
    conn.execute_batch("BEGIN IMMEDIATE;")?;
    let res = (|| {
        conn.execute(
            "DELETE FROM document_state WHERE canonical_path = ?1",
            params![path_value],
        )?;
        conn.execute(
            "DELETE FROM page_dwell WHERE file_path = ?1",
            params![path_value],
        )?;
        conn.execute(
            "DELETE FROM bookmarks WHERE scope_path = ?1 OR target_path = ?1",
            params![path_value],
        )?;
        Ok(())
    })();
    if res.is_ok() {
        // A failed COMMIT must not leave the writer connection in an
        // open transaction (it is reused for every later flush).
        if let Err(e) = conn.execute_batch("COMMIT;") {
            let _ = conn.execute_batch("ROLLBACK;");
            return Err(e);
        }
    } else {
        let _ = conn.execute_batch("ROLLBACK;");
    }
    res
}
