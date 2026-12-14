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

#[derive(Debug, Clone)]
pub struct ReadingSessionRecord {
    pub file_path: PathBuf,
    pub format: String,
    pub start_ts: i64,
    pub end_ts: i64,
    pub active_secs: i64,
    pub unique_pages_added: u32,
}

#[derive(Debug, Default)]
pub struct InitialStoreData {
    pub docs: HashMap<PathBuf, SavedDocState>,
    pub recent_files: Vec<RecentFileEntry>,
    pub yank_ring: Vec<String>,
    pub bookmarks: Vec<BookmarkEntry>,
    pub page_dwell: Vec<PageDwellRecord>,
    pub reading_sessions: Vec<ReadingSessionRecord>,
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
    RecordSession(ReadingSessionRecord),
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
                        .map(|(dl, _)| dl.saturating_duration_since(Instant::now()))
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
                        Ok(StoreMsg::RecordSession(rec)) => {
                            if let Err(e) = write_reading_session(&conn, &rec) {
                                tracing::error!(%e, "sqlite reading session write failed");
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
                        .filter(|&(_, (dl, _))| now >= *dl)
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
        let _ = self.tx.send(StoreMsg::SaveDoc(doc));
    }

    pub fn push_yank(&self, content: String, source_path: Option<PathBuf>, page: u32) {
        let _ = self.tx.send(StoreMsg::PushYank {
            content,
            source_path,
            page,
        });
    }

    pub fn upsert_bookmark(&self, entry: BookmarkEntry) {
        let _ = self.tx.send(StoreMsg::UpsertBookmark(entry));
    }

    pub fn delete_bookmark(&self, scope_path: Option<PathBuf>, register: char) {
        let _ = self.tx.send(StoreMsg::DeleteBookmark {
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
        let _ = self.tx.send(StoreMsg::RecordPageDwell {
            file_path,
            page,
            delta_secs,
            delta_visits,
            last_ts,
        });
    }

    pub fn record_session(&self, rec: ReadingSessionRecord) {
        let _ = self.tx.send(StoreMsg::RecordSession(rec));
    }

    pub fn update_pace_samples(&self, file_path: PathBuf, pace_samples_json: String) {
        let _ = self.tx.send(StoreMsg::UpdatePaceSamples {
            file_path,
            pace_samples_json,
        });
    }

    pub fn delete_doc_state(&self, file_path: PathBuf) {
        let _ = self.tx.send(StoreMsg::DeleteDocState(file_path));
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
            let _ = h.join();
        }
    }
}

/// Path <-> storage bytes. SQLite TEXT columns accept BLOB values, so
/// we bind raw OsStr bytes: non-UTF-8 filenames round-trip exactly
/// instead of being mangled by to_string_lossy into U+FFFD.
fn path_bytes(p: &Path) -> Vec<u8> {
    std::os::unix::ffi::OsStrExt::as_bytes(p.as_os_str()).to_vec()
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

pub fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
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
        CREATE TABLE IF NOT EXISTS reading_sessions (
            id                 INTEGER PRIMARY KEY AUTOINCREMENT,
            file_path          TEXT NOT NULL,
            format             TEXT NOT NULL,
            start_ts           INTEGER NOT NULL,
            end_ts             INTEGER NOT NULL,
            active_secs        INTEGER NOT NULL,
            unique_pages_added INTEGER NOT NULL DEFAULT 0
        );
        CREATE INDEX IF NOT EXISTS idx_sessions_start ON reading_sessions(start_ts);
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
    let _ = conn.pragma_update(None, "user_version", 1);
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
        "SELECT canonical_path, title, format, page, norm_y, zoom_json, overrides_json, last_opened, total_pages, pace_samples_json
         FROM document_state
         ORDER BY last_opened DESC",
    )?;
    let rows = stmt.query_map([], |row| {
        let path_s = cell_bytes(&row.get::<_, rusqlite::types::Value>(0)?);
        let title: String = row.get(1)?;
        let format: String = row.get(2)?;
        let page: i64 = row.get(3)?;
        let norm_y: f64 = row.get(4)?;
        let zoom_json: String = row.get(5)?;
        let overrides_json: String = row.get(6)?;
        let last_opened: i64 = row.get(7)?;
        let total_pages: i64 = row.get(8)?;
        let pace_samples_json: String = row.get(9)?;
        let zoom_mode: ZoomMode = serde_json::from_str(&zoom_json).unwrap_or(ZoomMode::FitWidth);
        let overrides: WindowOverrides = serde_json::from_str(&overrides_json).unwrap_or_default();
        let pace_samples: Vec<f32> = serde_json::from_str(&pace_samples_json).unwrap_or_default();
        Ok(SavedDocState {
            canonical_path: path_from_bytes(&path_s),
            title,
            format,
            page: page.max(0) as u32,
            norm_y: (norm_y as f32).clamp(0.0, 1.0),
            zoom_mode,
            overrides,
            last_opened,
            total_pages: total_pages.max(0) as u32,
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

    let mut y_stmt = conn.prepare("SELECT content FROM yank_ring ORDER BY id DESC LIMIT 200")?;
    let y_rows = y_stmt.query_map([], |row| row.get::<_, String>(0))?;
    for y in y_rows.flatten() {
        out.yank_ring.push(y);
    }

    let mut b_stmt = conn.prepare(
        "SELECT scope_path, register, target_path, title, label, page, norm_y, norm_x, updated_at
         FROM bookmarks
         ORDER BY updated_at DESC",
    )?;
    let b_rows = b_stmt.query_map([], |row| {
        let scope_s = cell_bytes(&row.get::<_, rusqlite::types::Value>(0)?);
        let reg_s: String = row.get(1)?;
        let target_s = cell_bytes(&row.get::<_, rusqlite::types::Value>(2)?);
        let title: String = row.get(3)?;
        let label: String = row.get(4)?;
        let page: i64 = row.get(5)?;
        let norm_y: f64 = row.get(6)?;
        let norm_x: f64 = row.get(7)?;
        let updated_at: i64 = row.get(8)?;
        let register = reg_s.chars().next().unwrap_or('a');
        Ok(BookmarkEntry {
            scope_path: (!scope_s.is_empty()).then(|| path_from_bytes(&scope_s)),
            register,
            target_path: path_from_bytes(&target_s),
            title,
            label,
            page: page.max(0) as u32,
            norm_y: (norm_y as f32).clamp(0.0, 1.0),
            norm_x: (norm_x as f32).clamp(0.0, 1.0),
            updated_at,
        })
    })?;
    for b in b_rows.flatten() {
        out.bookmarks.push(b);
    }

    if load_analytics {
        let mut pd_stmt = conn.prepare(
            "SELECT file_path, page, total_secs, visits, last_ts
             FROM page_dwell",
        )?;
        let pd_rows = pd_stmt.query_map([], |row| {
            let path_s = cell_bytes(&row.get::<_, rusqlite::types::Value>(0)?);
            let page: i64 = row.get(1)?;
            let total_secs: f64 = row.get(2)?;
            let visits: i64 = row.get(3)?;
            let last_ts: i64 = row.get(4)?;
            Ok(PageDwellRecord {
                file_path: path_from_bytes(&path_s),
                page: page.max(0) as u32,
                total_secs: total_secs as f32,
                visits: visits.max(0) as u32,
                last_ts,
            })
        })?;
        for pd in pd_rows.flatten() {
            out.page_dwell.push(pd);
        }

        let mut rs_stmt = conn.prepare(
            "SELECT file_path, format, start_ts, end_ts, active_secs, unique_pages_added
             FROM reading_sessions
             ORDER BY start_ts ASC",
        )?;
        let rs_rows = rs_stmt.query_map([], |row| {
            let path_s = cell_bytes(&row.get::<_, rusqlite::types::Value>(0)?);
            let format: String = row.get(1)?;
            let start_ts: i64 = row.get(2)?;
            let end_ts: i64 = row.get(3)?;
            let active_secs: i64 = row.get(4)?;
            let unique_pages_added: i64 = row.get(5)?;
            Ok(ReadingSessionRecord {
                file_path: path_from_bytes(&path_s),
                format,
                start_ts,
                end_ts,
                active_secs: active_secs.max(0),
                unique_pages_added: unique_pages_added.max(0) as u32,
            })
        })?;
        for rs in rs_rows.flatten() {
            out.reading_sessions.push(rs);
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
        "INSERT INTO document_state (canonical_path, title, format, page, norm_y, zoom_json, overrides_json, last_opened, total_pages, pace_samples_json)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
         ON CONFLICT(canonical_path) DO UPDATE SET
            title = excluded.title,
            format = excluded.format,
            page = excluded.page,
            norm_y = excluded.norm_y,
            zoom_json = excluded.zoom_json,
            overrides_json = excluded.overrides_json,
            last_opened = excluded.last_opened,
            pace_samples_json = excluded.pace_samples_json,
            total_pages = CASE WHEN excluded.total_pages > 0 THEN excluded.total_pages ELSE document_state.total_pages END",
        params![
            path_bytes(&doc.canonical_path),
            doc.title,
            doc.format,
            doc.page as i64,
            doc.norm_y as f64,
            zoom_json,
            overrides_json,
            doc.last_opened,
            doc.total_pages as i64,
            pace_samples_json,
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
    let src = source_path.map(path_bytes);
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
    let scope_s: rusqlite::types::Value = match &entry.scope_path {
        Some(p) => rusqlite::types::Value::Blob(path_bytes(p)),
        None => rusqlite::types::Value::Text(String::new()),
    };
    let reg_s = entry.register.to_string();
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
            scope_s,
            reg_s,
            path_bytes(&entry.target_path),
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
    let scope_s: rusqlite::types::Value = match scope_path {
        Some(p) => rusqlite::types::Value::Blob(path_bytes(p)),
        None => rusqlite::types::Value::Text(String::new()),
    };
    let reg_s = register.to_string();
    conn.execute(
        "DELETE FROM bookmarks WHERE scope_path = ?1 AND register = ?2",
        params![scope_s, reg_s],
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
            path_bytes(file_path),
            page as i64,
            delta_secs as f64,
            delta_visits as i64,
            last_ts,
        ],
    )?;
    Ok(())
}

fn write_reading_session(conn: &Connection, rec: &ReadingSessionRecord) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO reading_sessions (file_path, format, start_ts, end_ts, active_secs, unique_pages_added)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            path_bytes(&rec.file_path),
            rec.format,
            rec.start_ts,
            rec.end_ts,
            rec.active_secs,
            rec.unique_pages_added as i64,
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
        params![path_bytes(file_path), pace_samples_json],
    )?;
    Ok(())
}

fn delete_doc_state_row(conn: &Connection, file_path: &Path) -> rusqlite::Result<()> {
    let path_s = path_bytes(file_path);
    conn.execute_batch("BEGIN IMMEDIATE;")?;
    let res = (|| {
        conn.execute(
            "DELETE FROM document_state WHERE canonical_path = ?1",
            params![path_s],
        )?;
        conn.execute(
            "DELETE FROM page_dwell WHERE file_path = ?1",
            params![path_s],
        )?;
        conn.execute(
            "DELETE FROM reading_sessions WHERE file_path = ?1",
            params![path_s],
        )?;
        Ok(())
    })();
    if res.is_ok() {
        conn.execute_batch("COMMIT;")?;
    } else {
        let _ = conn.execute_batch("ROLLBACK;");
    }
    res
}
