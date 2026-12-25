mod schema;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError, Sender, SyncSender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, params};

use crate::bookmarks::BookmarkEntry;
use crate::buffer::TocEntry;
use crate::config::WindowOverrides;
use crate::pane::ZoomMode;
use crate::picker::RecentFileEntry;

/// Cached EPUB pagination keyed by `(file_len, mtime_nanos, config_key)` so an
/// unchanged EPUB shows chrome/progress/TOC without the open/render round-trip.
#[derive(Debug, Clone)]
pub struct CachedEpubLayout {
    pub canonical_path: PathBuf,
    pub file_len: u64,
    pub mtime_nanos: String,
    pub config_key: String,
    pub title: String,
    pub page_count: u32,
    pub toc: Vec<TocEntry>,
}

/// Persistent named workspace snapshot (single or dual split + open pages).
#[derive(Debug, Clone, PartialEq)]
pub struct WorkspaceRecord {
    pub name: String,
    pub dual: bool,
    pub split_ratio: f32,
    pub active_is_secondary: bool,
    pub primary_path: Option<PathBuf>,
    pub primary_page: u32,
    pub secondary_path: Option<PathBuf>,
    pub secondary_page: u32,
    pub updated_at: i64,
}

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

#[derive(Debug, Clone)]
pub struct SessionRecord {
    pub started_at: i64,
    pub ended_at: i64,
    pub duration_sec: u64,
    pub pages_read: u32,
}

#[derive(Debug, Default)]
pub struct InitialStoreData {
    pub docs: HashMap<PathBuf, SavedDocState>,
    pub recent_files: Vec<RecentFileEntry>,
    pub yank_ring: Vec<String>,
    pub bookmarks: Vec<BookmarkEntry>,
    pub page_dwell: Vec<PageDwellRecord>,
    pub epub_layouts: HashMap<PathBuf, CachedEpubLayout>,
    pub workspaces: std::collections::BTreeMap<String, WorkspaceRecord>,
    pub session_history: Vec<SessionRecord>,
    pub command_frecency: HashMap<String, (u32, i64)>,
    pub highlights: Vec<crate::highlights::HighlightEntry>,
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
    SaveEpubLayout(CachedEpubLayout),
    SaveWorkspace(WorkspaceRecord),
    DeleteWorkspace(String),
    RecordSession(SessionRecord),
    RecordCommandFrecency {
        command: String,
        last_used_at: i64,
    },
    UpsertHighlight(crate::highlights::HighlightEntry),
    DeleteHighlight(u64),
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
            Ok(data) => {
                tracing::info!(
                    path = %db_path.display(),
                    docs = data.docs.len(),
                    yanks = data.yank_ring.len(),
                    bookmarks = data.bookmarks.len(),
                    page_dwell = data.page_dwell.len(),
                    epub_layouts = data.epub_layouts.len(),
                    workspaces = data.workspaces.len(),
                    sessions = data.session_history.len(),
                    frecency = data.command_frecency.len(),
                    highlights = data.highlights.len(),
                    "sqlite store loaded"
                );
                data
            }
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
                let conn = match schema::open_configured_conn(&db) {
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
                            // A later debounced SaveDoc flush would overwrite this newer pace with its
                            // older snapshot, so patch the pending doc in place.
                            if let Some((_, doc)) = pending_docs.get_mut(&file_path) {
                                match serde_json::from_str::<Vec<f32>>(&pace_samples_json) {
                                    Ok(samples) => doc.pace_samples = samples,
                                    Err(e) => tracing::warn!(%e, path = %file_path.display(), "failed to parse pace_samples_json when patching pending doc"),
                                }
                            }
                        }
                        Ok(StoreMsg::SaveEpubLayout(layout)) => {
                            if let Err(e) = write_epub_layout(&conn, &layout) {
                                tracing::error!(%e, path = %layout.canonical_path.display(), "sqlite epub layout cache write failed");
                            }
                        }
                        Ok(StoreMsg::SaveWorkspace(ws)) => {
                            if let Err(e) = write_workspace(&conn, &ws) {
                                tracing::error!(%e, name = %ws.name, "sqlite workspace save failed");
                            }
                        }
                        Ok(StoreMsg::DeleteWorkspace(name)) => {
                            if let Err(e) = conn.execute("DELETE FROM workspaces WHERE name = ?1", params![name]) {
                                tracing::error!(%e, %name, "sqlite workspace delete failed");
                            }
                        }
                        Ok(StoreMsg::RecordSession(rec)) => {
                            if let Err(e) = conn.execute(
                                "INSERT INTO reading_sessions (started_at, ended_at, duration_sec, pages_read)
                                 VALUES (?1, ?2, ?3, ?4)",
                                params![rec.started_at, rec.ended_at, rec.duration_sec as i64, rec.pages_read as i64],
                            ) {
                                tracing::error!(%e, "sqlite session history write failed");
                            }
                        }
                        Ok(StoreMsg::RecordCommandFrecency { command, last_used_at }) => {
                            if let Err(e) = conn.execute(
                                "INSERT INTO command_frecency (command, count, last_used_at)
                                 VALUES (?1, 1, ?2)
                                 ON CONFLICT(command) DO UPDATE SET
                                    count = count + 1,
                                    last_used_at = excluded.last_used_at",
                                params![command, last_used_at],
                            ) {
                                tracing::error!(%e, %command, "sqlite command frecency write failed");
                            }
                        }
                        Ok(StoreMsg::UpsertHighlight(entry)) => {
                            let rects_json =
                                serde_json::to_string(&entry.rects).unwrap_or_else(|_| "[]".to_owned());
                            if let Err(e) = conn.execute(
                                "INSERT INTO highlights (id, doc_path, page, rects_json, text, note, color, created_at)
                                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                                 ON CONFLICT(id) DO UPDATE SET
                                    color = excluded.color,
                                    note = excluded.note",
                                params![
                                    entry.id as i64,
                                    path_param(&entry.doc_path),
                                    entry.page as i64,
                                    rects_json,
                                    entry.text,
                                    entry.note,
                                    entry.color.label(),
                                    entry.created_at,
                                ],
                            ) {
                                tracing::error!(%e, id = entry.id, "sqlite highlight upsert failed");
                            }
                        }
                        Ok(StoreMsg::DeleteHighlight(id)) => {
                            if let Err(e) = conn.execute(
                                "DELETE FROM highlights WHERE id = ?1",
                                params![id as i64],
                            ) {
                                tracing::error!(%e, id, "sqlite highlight delete failed");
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

    pub fn save_epub_layout(&self, layout: CachedEpubLayout) {
        self.send_logged(StoreMsg::SaveEpubLayout(layout));
    }

    pub fn save_workspace(&self, ws: WorkspaceRecord) {
        self.send_logged(StoreMsg::SaveWorkspace(ws));
    }

    pub fn delete_workspace(&self, name: String) {
        self.send_logged(StoreMsg::DeleteWorkspace(name));
    }

    pub fn record_session(&self, rec: SessionRecord) {
        self.send_logged(StoreMsg::RecordSession(rec));
    }

    pub fn record_command_frecency(&self, command: String, last_used_at: i64) {
        self.send_logged(StoreMsg::RecordCommandFrecency {
            command,
            last_used_at,
        });
    }

    pub fn upsert_highlight(&self, entry: crate::highlights::HighlightEntry) {
        self.send_logged(StoreMsg::UpsertHighlight(entry));
    }

    pub fn delete_highlight(&self, id: u64) {
        self.send_logged(StoreMsg::DeleteHighlight(id));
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
        // busy_timeout (5s) can exceed one 2s wait: retry bounded and surface a real
        // failure instead of silently returning unflushed.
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
        if self.tx.send(StoreMsg::Shutdown(ack_tx)).is_ok()
            && let Err(e) = ack_rx.recv_timeout(Duration::from_secs(2))
        {
            tracing::warn!(%e, "sqlite shutdown ack failed or timed out");
        }
        if let Some(h) = self.handle.take() {
            let deadline = std::time::Instant::now() + Duration::from_secs(6);
            while !h.is_finished() && std::time::Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(25));
            }
            if h.is_finished() {
                if h.join().is_err() {
                    tracing::warn!("sqlite writer thread panicked during shutdown");
                }
            } else {
                tracing::error!("sqlite writer did not stop within 6s; detaching");
                drop(h);
            }
        }
    }
}

/// Path <-> storage bytes: bind raw OsStr bytes so non-UTF-8 names round-trip
/// exactly instead of becoming U+FFFD through `to_string_lossy`.
fn path_bytes(p: &Path) -> Vec<u8> {
    std::os::unix::ffi::OsStrExt::as_bytes(p.as_os_str()).to_vec()
}

fn path_param(p: &Path) -> rusqlite::types::Value {
    desired_path_value(&path_bytes(p))
}

fn desired_path_value(bytes: &[u8]) -> rusqlite::types::Value {
    match std::str::from_utf8(bytes) {
        Ok(s) => rusqlite::types::Value::Text(s.to_owned()),
        Err(_) => rusqlite::types::Value::Blob(bytes.to_vec()),
    }
}

/// Read a path cell stored as BLOB or TEXT.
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

/// One nullable path column read as NULL -> `None`, else (TEXT | BLOB) -> `Some(PathBuf)`.
fn row_opt_path(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<Option<PathBuf>> {
    match row.get::<_, rusqlite::types::Value>(index)? {
        rusqlite::types::Value::Null => Ok(None),
        val => {
            let bytes = cell_bytes(&val);
            Ok((!bytes.is_empty()).then(|| path_from_bytes(&bytes)))
        }
    }
}

/// One page/count column clamped to a non-negative `u32`.
fn row_page(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<u32> {
    Ok(row.get::<_, i64>(index)?.max(0) as u32)
}

/// One normalized-coordinate column clamped to `0.0..=1.0`.
fn row_unit(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<f32> {
    Ok((row.get::<_, f64>(index)? as f32).clamp(0.0, 1.0))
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

fn load_initial_sync_with_options(
    db_path: &Path,
    load_analytics: bool,
) -> rusqlite::Result<InitialStoreData> {
    let conn = schema::open_configured_conn(db_path)?;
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

    for row in rows {
        let item = match row {
            Ok(item) => item,
            Err(e) => {
                tracing::warn!(%e, "failed to decode document_state row");
                continue;
            }
        };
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
    for row in y_rows {
        match row {
            Ok(y) => out.yank_ring.push(y),
            Err(e) => tracing::warn!(%e, "failed to decode yank_ring row"),
        }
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
    for row in b_rows {
        match row {
            Ok(b) => out.bookmarks.push(b),
            Err(e) => tracing::warn!(%e, "failed to decode bookmark row"),
        }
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
        for row in pd_rows {
            match row {
                Ok(pd) => out.page_dwell.push(pd),
                Err(e) => tracing::warn!(%e, "failed to decode page_dwell row"),
            }
        }
    }

    match conn.prepare(
        "SELECT canonical_path, file_len, mtime_nanos, config_key, title, page_count, toc_json
         FROM epub_layout_cache
         ORDER BY updated_at DESC
         LIMIT 500",
    ) {
        Ok(mut epub_stmt) => match epub_stmt.query_map([], |row| {
            let canonical_path = row_path(row, 0)?;
            let file_len: i64 = row.get(1)?;
            let mtime_nanos: String = row.get(2)?;
            let config_key: String = row.get(3)?;
            let title: String = row.get(4)?;
            let page_count = row_page(row, 5)?;
            let toc_json: String = row.get(6)?;
            let toc: Vec<TocEntry> = serde_json::from_str(&toc_json).unwrap_or_else(|e| {
                tracing::warn!(%e, path = %canonical_path.display(), "corrupt epub toc_json; defaulting to empty");
                Vec::new()
            });
            Ok(CachedEpubLayout {
                canonical_path,
                file_len: file_len.max(0) as u64,
                mtime_nanos,
                config_key,
                title,
                page_count,
                toc,
            })
        }) {
            Ok(e_rows) => {
                for row in e_rows {
                    match row {
                        Ok(layout) => {
                            if layout.page_count > 0 {
                                out.epub_layouts
                                    .insert(layout.canonical_path.clone(), layout);
                            }
                        }
                        Err(e) => tracing::warn!(%e, "failed to decode epub_layout_cache row"),
                    }
                }
            }
            Err(e) => tracing::warn!(%e, "failed to query epub_layout_cache"),
        },
        Err(e) => tracing::warn!(%e, "failed to prepare epub_layout_cache query"),
    }

    match conn.prepare(
        "SELECT name, dual, split_ratio, active_is_secondary, primary_path, primary_page, secondary_path, secondary_page, updated_at
         FROM workspaces
         ORDER BY updated_at DESC",
    ) {
        Ok(mut ws_stmt) => match ws_stmt.query_map([], |row| {
            let name: String = row.get(0)?;
            let dual: i64 = row.get(1)?;
            let split_ratio: f64 = row.get(2)?;
            let active_is_secondary: i64 = row.get(3)?;
            let primary_path = row_opt_path(row, 4)?;
            let primary_page = row_page(row, 5)?;
            let secondary_path = row_opt_path(row, 6)?;
            let secondary_page = row_page(row, 7)?;
            let updated_at: i64 = row.get(8)?;
            Ok(WorkspaceRecord {
                name,
                dual: dual != 0,
                split_ratio: (split_ratio as f32).clamp(0.15, 0.85),
                active_is_secondary: active_is_secondary != 0,
                primary_path,
                primary_page,
                secondary_path,
                secondary_page,
                updated_at,
            })
        }) {
            Ok(ws_rows) => {
                for row in ws_rows {
                    match row {
                        Ok(ws) => {
                            out.workspaces.insert(ws.name.clone(), ws);
                        }
                        Err(e) => tracing::warn!(%e, "failed to decode workspace row"),
                    }
                }
            }
            Err(e) => tracing::warn!(%e, "failed to query workspaces"),
        },
        Err(e) => tracing::warn!(%e, "failed to prepare workspaces query"),
    }

    match conn.prepare(
        "SELECT started_at, ended_at, duration_sec, pages_read
         FROM reading_sessions
         ORDER BY ended_at DESC
         LIMIT 50",
    ) {
        Ok(mut s_stmt) => match s_stmt.query_map([], |row| {
            Ok(SessionRecord {
                started_at: row.get(0)?,
                ended_at: row.get(1)?,
                duration_sec: row.get::<_, i64>(2)?.max(0) as u64,
                pages_read: row.get::<_, i64>(3)?.max(0) as u32,
            })
        }) {
            Ok(s_rows) => {
                for row in s_rows {
                    match row {
                        Ok(rec) => out.session_history.push(rec),
                        Err(e) => tracing::warn!(%e, "failed to decode reading_sessions row"),
                    }
                }
            }
            Err(e) => tracing::warn!(%e, "failed to query reading_sessions"),
        },
        Err(e) => tracing::warn!(%e, "failed to prepare reading_sessions query"),
    }

    match conn.prepare("SELECT command, count, last_used_at FROM command_frecency") {
        Ok(mut f_stmt) => match f_stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?.max(0) as u32,
                row.get::<_, i64>(2)?,
            ))
        }) {
            Ok(f_rows) => {
                for row in f_rows {
                    match row {
                        Ok((cmd, count, last_used_at)) => {
                            out.command_frecency.insert(cmd, (count, last_used_at));
                        }
                        Err(e) => tracing::warn!(%e, "failed to decode command_frecency row"),
                    }
                }
            }
            Err(e) => tracing::warn!(%e, "failed to query command_frecency"),
        },
        Err(e) => tracing::warn!(%e, "failed to prepare command_frecency query"),
    }

    match conn.prepare(
        "SELECT id, doc_path, page, rects_json, text, note, color, created_at
         FROM highlights
         ORDER BY id ASC",
    ) {
        Ok(mut h_stmt) => match h_stmt.query_map([], |row| {
            let id = row.get::<_, i64>(0)?.max(0) as u64;
            let doc_path = row_path(row, 1)?;
            let page = row.get::<_, i64>(2)?.max(0) as u32;
            let rects_json: String = row.get(3)?;
            let rects: Vec<[f32; 4]> = serde_json::from_str(&rects_json).unwrap_or_else(|e| {
                tracing::warn!(%e, id, path = %doc_path.display(), "corrupt highlight rects_json; defaulting to empty");
                Vec::new()
            });
            let text: String = row.get(4)?;
            let note: String = row.get(5)?;
            let color_str: String = row.get(6)?;
            let color = crate::highlights::HighlightColor::parse(&color_str).unwrap_or_else(|| {
                tracing::warn!(id, color = %color_str, "unknown stored highlight color; using default");
                crate::highlights::HighlightColor::default()
            });
            let created_at: i64 = row.get(7)?;
            Ok(crate::highlights::HighlightEntry {
                id,
                doc_path,
                page,
                rects,
                text,
                note,
                color,
                created_at,
            })
        }) {
            Ok(h_rows) => {
                for row in h_rows {
                    match row {
                        Ok(h) => out.highlights.push(h),
                        Err(e) => tracing::warn!(%e, "failed to decode highlight row"),
                    }
                }
            }
            Err(e) => tracing::warn!(%e, "failed to query highlights"),
        },
        Err(e) => tracing::warn!(%e, "failed to prepare highlights query"),
    }

    Ok(out)
}

fn write_workspace(conn: &Connection, ws: &WorkspaceRecord) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO workspaces
            (name, dual, split_ratio, active_is_secondary, primary_path, primary_page, secondary_path, secondary_page, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT(name) DO UPDATE SET
            dual = excluded.dual,
            split_ratio = excluded.split_ratio,
            active_is_secondary = excluded.active_is_secondary,
            primary_path = excluded.primary_path,
            primary_page = excluded.primary_page,
            secondary_path = excluded.secondary_path,
            secondary_page = excluded.secondary_page,
            updated_at = excluded.updated_at",
        params![
            ws.name,
            i64::from(ws.dual),
            ws.split_ratio as f64,
            i64::from(ws.active_is_secondary),
            ws.primary_path.as_deref().map(path_param),
            ws.primary_page as i64,
            ws.secondary_path.as_deref().map(path_param),
            ws.secondary_page as i64,
            ws.updated_at,
        ],
    )?;
    Ok(())
}

fn write_epub_layout(conn: &Connection, layout: &CachedEpubLayout) -> rusqlite::Result<()> {
    let toc_json = serde_json::to_string(&layout.toc).unwrap_or_else(|_| "[]".to_owned());
    let now = now_unix_secs();
    conn.execute(
        "INSERT INTO epub_layout_cache
            (canonical_path, file_len, mtime_nanos, config_key, title, page_count, toc_json, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT(canonical_path) DO UPDATE SET
            file_len = excluded.file_len,
            mtime_nanos = excluded.mtime_nanos,
            config_key = excluded.config_key,
            title = excluded.title,
            page_count = excluded.page_count,
            toc_json = excluded.toc_json,
            updated_at = excluded.updated_at",
        params![
            path_param(&layout.canonical_path),
            layout.file_len as i64,
            layout.mtime_nanos,
            layout.config_key,
            layout.title,
            layout.page_count as i64,
            toc_json,
            now,
        ],
    )?;
    conn.execute(
        "DELETE FROM epub_layout_cache
         WHERE canonical_path NOT IN (
             SELECT canonical_path FROM epub_layout_cache ORDER BY updated_at DESC LIMIT 500
         )",
        [],
    )?;
    Ok(())
}

fn flush_all_pending(conn: &Connection, pending: &mut HashMap<PathBuf, (Instant, SavedDocState)>) {
    if pending.is_empty() {
        return;
    }
    let started_tx = match conn.execute_batch("BEGIN IMMEDIATE") {
        Ok(()) => true,
        Err(e) => {
            tracing::warn!(%e, "sqlite flush BEGIN IMMEDIATE failed; flushing without transaction");
            false
        }
    };
    for (_, (_, doc)) in pending.drain() {
        if let Err(e) = write_doc_state(conn, &doc) {
            tracing::error!(%e, path = %doc.canonical_path.display(), "sqlite flush write failed");
        }
    }
    if started_tx && let Err(e) = conn.execute_batch("COMMIT") {
        if let Err(rb) = conn.execute_batch("ROLLBACK") {
            tracing::warn!(%rb, "sqlite flush ROLLBACK failed");
        }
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

// UPDATE-only: an INSERT fallback would need dummy values for the NOT NULL columns.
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
        conn.execute(
            "DELETE FROM epub_layout_cache WHERE canonical_path = ?1",
            params![path_value],
        )?;
        conn.execute(
            "DELETE FROM highlights WHERE doc_path = ?1",
            params![path_value],
        )?;
        Ok(())
    })();
    if res.is_ok() {
        // A failed COMMIT must not leave the reused writer connection in an open transaction.
        if let Err(e) = conn.execute_batch("COMMIT;") {
            if let Err(rb) = conn.execute_batch("ROLLBACK;") {
                tracing::warn!(%rb, path = %file_path.display(), "sqlite delete_doc_state ROLLBACK failed");
            }
            return Err(e);
        }
    } else if let Err(rb) = conn.execute_batch("ROLLBACK;") {
        tracing::warn!(%rb, path = %file_path.display(), "sqlite delete_doc_state ROLLBACK failed");
    }
    res
}
