pub(crate) mod schema;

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

macro_rules! store_fwd {
    (@one $fn_name:ident ($arg:ident : $ty:ty) => $variant:ident) => {
        pub fn $fn_name(&self, $arg: $ty) { self.send_logged(StoreMsg::$variant($arg)); }
    };
    (@one $fn_name:ident ($($arg:ident : $ty:ty),+) => $variant:ident) => {
        pub fn $fn_name(&self, $($arg: $ty),+) { self.send_logged(StoreMsg::$variant { $($arg),+ }); }
    };
    ($($fn_name:ident ($($args:tt)*) => $variant:ident),+ $(,)?) => {
        $(store_fwd!(@one $fn_name ($($args)*) => $variant);)+
    };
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
                            pending_docs.insert(doc.canonical_path.clone(), (Instant::now() + debounce, doc));
                        }
                        Ok(StoreMsg::PushYank { content, source_path, page }) =>
                            log_write_err(write_yank(&conn, &content, source_path.as_deref(), page), "sqlite yank write failed"),
                        Ok(StoreMsg::UpsertBookmark(entry)) =>
                            log_write_err(write_bookmark(&conn, &entry), "sqlite bookmark write failed"),
                        Ok(StoreMsg::DeleteBookmark { scope_path, register }) =>
                            log_write_err(delete_bookmark_row(&conn, scope_path.as_deref(), register), "sqlite bookmark delete write failed"),
                        Ok(StoreMsg::RecordPageDwell { file_path, page, delta_secs, delta_visits, last_ts }) =>
                            log_write_err(write_page_dwell(&conn, &file_path, page, delta_secs, delta_visits, last_ts), "sqlite page dwell write failed"),
                        Ok(StoreMsg::UpdatePaceSamples { file_path, pace_samples_json }) => {
                            log_write_err(write_pace_samples(&conn, &file_path, &pace_samples_json), "sqlite pace samples write failed");
                            // A later debounced SaveDoc flush would overwrite this newer pace with its
                            // older snapshot, so patch the pending doc in place.
                            if let Some((_, doc)) = pending_docs.get_mut(&file_path) {
                                match serde_json::from_str::<Vec<f32>>(&pace_samples_json) {
                                    Ok(samples) => doc.pace_samples = samples,
                                    Err(e) => tracing::warn!(%e, path = %file_path.display(), "failed to parse pace_samples_json when patching pending doc"),
                                }
                            }
                        }
                        Ok(StoreMsg::SaveEpubLayout(layout)) =>
                            if let Err(e) = write_epub_layout(&conn, &layout) { tracing::error!(%e, path = %layout.canonical_path.display(), "sqlite epub layout cache write failed"); },
                        Ok(StoreMsg::SaveWorkspace(ws)) =>
                            if let Err(e) = write_workspace(&conn, &ws) { tracing::error!(%e, name = %ws.name, "sqlite workspace save failed"); },
                        Ok(StoreMsg::DeleteWorkspace(name)) =>
                            if let Err(e) = conn.execute("DELETE FROM workspaces WHERE name = ?1", params![name]) { tracing::error!(%e, %name, "sqlite workspace delete failed"); },
                        Ok(StoreMsg::RecordSession(rec)) => log_write_err(conn.execute(
                            "INSERT INTO reading_sessions (started_at, ended_at, duration_sec, pages_read) VALUES (?1, ?2, ?3, ?4)",
                            params![rec.started_at, rec.ended_at, rec.duration_sec as i64, rec.pages_read as i64],
                        ), "sqlite session history write failed"),
                        Ok(StoreMsg::RecordCommandFrecency { command, last_used_at }) =>
                            if let Err(e) = conn.execute(
                                "INSERT INTO command_frecency (command, count, last_used_at) VALUES (?1, 1, ?2) ON CONFLICT(command) DO UPDATE SET count = count + 1, last_used_at = excluded.last_used_at",
                                params![command, last_used_at],
                            ) { tracing::error!(%e, %command, "sqlite command frecency write failed"); },
                        Ok(StoreMsg::UpsertHighlight(entry)) => {
                            let rects_json = json_or(&entry.rects, "[]");
                            if let Err(e) = conn.execute(
                                "INSERT INTO highlights (id, doc_path, page, rects_json, text, note, color, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8) ON CONFLICT(id) DO UPDATE SET color = excluded.color, note = excluded.note",
                                params![entry.id as i64, path_param(&entry.doc_path), entry.page as i64, rects_json, entry.text, entry.note, entry.color.label(), entry.created_at],
                            ) { tracing::error!(%e, id = entry.id, "sqlite highlight upsert failed"); }
                        }
                        Ok(StoreMsg::DeleteHighlight(id)) =>
                            if let Err(e) = conn.execute("DELETE FROM highlights WHERE id = ?1", params![id as i64]) { tracing::error!(%e, id, "sqlite highlight delete failed"); },
                        Ok(StoreMsg::DeleteDocState(file_path)) => {
                            pending_docs.remove(&file_path);
                            log_write_err(delete_doc_state_row(&conn, &file_path), "sqlite doc state delete failed");
                        }
                        Ok(StoreMsg::Flush(ack)) => { flush_all_pending(&conn, &mut pending_docs); let _ = ack.send(()); }
                        Ok(StoreMsg::Shutdown(ack)) => { flush_all_pending(&conn, &mut pending_docs); let _ = ack.send(()); break; }
                        Err(RecvTimeoutError::Disconnected) => { flush_all_pending(&conn, &mut pending_docs); break; }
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

    store_fwd! {
        save_doc_debounced(doc: SavedDocState) => SaveDoc,
        push_yank(content: String, source_path: Option<PathBuf>, page: u32) => PushYank,
        upsert_bookmark(entry: BookmarkEntry) => UpsertBookmark,
        delete_bookmark(scope_path: Option<PathBuf>, register: char) => DeleteBookmark,
        record_page_dwell(file_path: PathBuf, page: u32, delta_secs: f32, delta_visits: u32, last_ts: i64) => RecordPageDwell,
        update_pace_samples(file_path: PathBuf, pace_samples_json: String) => UpdatePaceSamples,
        save_epub_layout(layout: CachedEpubLayout) => SaveEpubLayout,
        save_workspace(ws: WorkspaceRecord) => SaveWorkspace,
        delete_workspace(name: String) => DeleteWorkspace,
        record_session(rec: SessionRecord) => RecordSession,
        record_command_frecency(command: String, last_used_at: i64) => RecordCommandFrecency,
        upsert_highlight(entry: crate::highlights::HighlightEntry) => UpsertHighlight,
        delete_highlight(id: u64) => DeleteHighlight,
        delete_doc_state(file_path: PathBuf) => DeleteDocState,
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

fn log_write_err<T>(res: rusqlite::Result<T>, label: &str) {
    if let Err(e) = res {
        tracing::error!(%e, "{label}");
    }
}

fn json_or_warn<T: serde::de::DeserializeOwned>(raw: &str, default: T, ctx: &str) -> T {
    serde_json::from_str(raw).unwrap_or_else(|e| {
        tracing::warn!(%e, "{ctx}");
        default
    })
}

fn json_or(val: &impl serde::Serialize, fallback: &str) -> String {
    serde_json::to_string(val).unwrap_or_else(|_| fallback.to_owned())
}
/// Raw Unix path bytes, preserving non-UTF-8 sequences instead of U+FFFD.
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
    use std::os::unix::ffi::OsStringExt;
    PathBuf::from(<std::ffi::OsString as OsStringExt>::from_vec(b.to_vec()))
}

/// One path column read as (TEXT legacy | BLOB) -> `PathBuf`.
fn row_path(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<PathBuf> {
    Ok(path_from_bytes(&cell_bytes(
        &row.get::<_, rusqlite::types::Value>(index)?,
    )))
}

fn row_opt_path(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<Option<PathBuf>> {
    match row.get::<_, rusqlite::types::Value>(index)? {
        rusqlite::types::Value::Null => Ok(None),
        val => {
            let bytes = cell_bytes(&val);
            Ok((!bytes.is_empty()).then(|| path_from_bytes(&bytes)))
        }
    }
}

fn row_page(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<u32> {
    Ok(row.get::<_, i64>(index)?.max(0) as u32)
}

fn row_unit(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<f32> {
    let v = row.get::<_, f64>(index)? as f32;
    Ok(if v.is_finite() {
        v.clamp(0.0, 1.0)
    } else {
        0.0
    })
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

fn load_rows<T>(
    conn: &Connection,
    sql: &str,
    label: &str,
    map: impl FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
) -> rusqlite::Result<Vec<T>> {
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map([], map)?;
    Ok(schema::collect_rows(rows, label))
}

fn load_initial_sync_with_options(
    db_path: &Path,
    load_analytics: bool,
) -> rusqlite::Result<InitialStoreData> {
    let conn = schema::open_configured_conn(db_path)?;
    let mut out = InitialStoreData::default();

    for item in load_rows(
        &conn,
        "SELECT canonical_path, title, format, page, norm_y, zoom_json, overrides_json, last_opened, total_pages, pace_samples_json, norm_x
         FROM document_state
         ORDER BY last_opened DESC",
        "document_state",
        |row| {
            let canonical_path = row_path(row, 0)?;
            let zoom_json: String = row.get(5)?;
            let overrides_json: String = row.get(6)?;
            let pace_samples_json: String = row.get(9)?;
            let zoom_mode: ZoomMode = serde_json::from_str(&zoom_json).unwrap_or_else(|e| {
                tracing::warn!(%e, path = %canonical_path.display(), "corrupt zoom_json; defaulting to FitWidth");
                ZoomMode::FitWidth
            });
            Ok(SavedDocState {
                title: row.get(1)?,
                format: row.get(2)?,
                page: row_page(row, 3)?,
                norm_y: row_unit(row, 4)?,
                zoom_mode,
                overrides: json_or_warn(&overrides_json, WindowOverrides::default(), "corrupt overrides_json; defaulting"),
                last_opened: row.get(7)?,
                total_pages: row_page(row, 8)?,
                pace_samples: json_or_warn(&pace_samples_json, Vec::new(), "corrupt pace_samples_json; defaulting"),
                norm_x: row_unit(row, 10)?,
                canonical_path,
            })
        },
    )? {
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

    out.yank_ring = load_rows(
        &conn,
        "SELECT content FROM yank_ring ORDER BY id DESC LIMIT 200",
        "yank_ring",
        |row| row.get::<_, String>(0),
    )?;

    out.bookmarks = load_rows(
        &conn,
        "SELECT scope_path, register, target_path, title, label, page, norm_y, norm_x, updated_at
         FROM bookmarks
         ORDER BY updated_at DESC",
        "bookmarks",
        |row| {
            let scope_path = row_path(row, 0)?;
            let register_text: String = row.get(1)?;
            Ok(BookmarkEntry {
                scope_path: (!scope_path.as_os_str().is_empty()).then_some(scope_path),
                register: register_text.chars().next().unwrap_or('a'),
                target_path: row_path(row, 2)?,
                title: row.get(3)?,
                label: row.get(4)?,
                page: row_page(row, 5)?,
                norm_y: row_unit(row, 6)?,
                norm_x: row_unit(row, 7)?,
                updated_at: row.get(8)?,
            })
        },
    )?;

    if load_analytics {
        out.page_dwell = load_rows(
            &conn,
            "SELECT file_path, page, total_secs, visits, last_ts FROM page_dwell",
            "page_dwell",
            |row| {
                Ok(PageDwellRecord {
                    file_path: row_path(row, 0)?,
                    page: row_page(row, 1)?,
                    total_secs: row.get::<_, f64>(2)? as f32,
                    visits: row_page(row, 3)?,
                    last_ts: row.get(4)?,
                })
            },
        )?;
    }

    for layout in schema::load_rows_logged(
        &conn,
        "SELECT canonical_path, file_len, mtime_nanos, config_key, title, page_count, toc_json
         FROM epub_layout_cache
         ORDER BY updated_at DESC
         LIMIT 500",
        "epub_layout_cache",
        |row| {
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
        },
    ) {
        if layout.page_count > 0 {
            out.epub_layouts
                .insert(layout.canonical_path.clone(), layout);
        }
    }

    for ws in schema::load_rows_logged(
        &conn,
        "SELECT name, dual, split_ratio, active_is_secondary, primary_path, primary_page, secondary_path, secondary_page, updated_at
         FROM workspaces
         ORDER BY updated_at DESC",
        "workspaces",
        |row| {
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
                split_ratio: {
                    let r = split_ratio as f32;
                    if r.is_finite() {
                        r.clamp(0.15, 0.85)
                    } else {
                        0.5
                    }
                },
                active_is_secondary: active_is_secondary != 0,
                primary_path,
                primary_page,
                secondary_path,
                secondary_page,
                updated_at,
            })
        },
    ) {
        out.workspaces.insert(ws.name.clone(), ws);
    }

    out.session_history = schema::load_rows_logged(
        &conn,
        "SELECT started_at, ended_at, duration_sec, pages_read
         FROM reading_sessions
         ORDER BY ended_at DESC
         LIMIT 50",
        "reading_sessions",
        |row| {
            Ok(SessionRecord {
                started_at: row.get(0)?,
                ended_at: row.get(1)?,
                duration_sec: row.get::<_, i64>(2)?.max(0) as u64,
                pages_read: row.get::<_, i64>(3)?.max(0) as u32,
            })
        },
    );

    for (cmd, count, last_used_at) in schema::load_rows_logged(
        &conn,
        "SELECT command, count, last_used_at FROM command_frecency",
        "command_frecency",
        |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?.max(0) as u32,
                row.get::<_, i64>(2)?,
            ))
        },
    ) {
        out.command_frecency.insert(cmd, (count, last_used_at));
    }

    out.highlights = schema::load_rows_logged(
        &conn,
        "SELECT id, doc_path, page, rects_json, text, note, color, created_at
         FROM highlights
         ORDER BY id ASC",
        "highlights",
        |row| {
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
        },
    );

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
    let toc_json = json_or(&layout.toc, "[]");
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
        schema::rollback_logged(conn, "flush");
        tracing::error!(%e, "sqlite flush COMMIT failed");
    }
}

fn write_doc_state(conn: &Connection, doc: &SavedDocState) -> rusqlite::Result<()> {
    let zoom_json = json_or(&doc.zoom_mode, "\"fit_width\"");
    let overrides_json = json_or(&doc.overrides, "{}");
    let pace_samples_json = json_or(&doc.pace_samples, "[]");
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
    let pv = path_param(file_path);
    conn.execute_batch("BEGIN IMMEDIATE;")?;
    let res = (|| {
        for sql in [
            "DELETE FROM document_state WHERE canonical_path = ?1",
            "DELETE FROM page_dwell WHERE file_path = ?1",
            "DELETE FROM bookmarks WHERE scope_path = ?1 OR target_path = ?1",
            "DELETE FROM epub_layout_cache WHERE canonical_path = ?1",
            "DELETE FROM highlights WHERE doc_path = ?1",
        ] {
            conn.execute(sql, params![&pv])?;
        }
        Ok(())
    })();
    if res.is_ok() {
        // A failed COMMIT must not leave the reused writer connection in an open transaction.
        if let Err(e) = conn.execute_batch("COMMIT;") {
            schema::rollback_logged(conn, "delete_doc_state");
            return Err(e);
        }
    } else {
        schema::rollback_logged(conn, "delete_doc_state");
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::highlights::{HighlightColor, HighlightEntry};

    fn sample_doc(path: &Path, title: &str, page: u32) -> SavedDocState {
        SavedDocState {
            canonical_path: path.to_path_buf(),
            title: title.to_owned(),
            format: "PDF".to_owned(),
            page,
            norm_y: 0.42,
            norm_x: 0.15,
            zoom_mode: ZoomMode::Manual(1.25),
            overrides: WindowOverrides::default(),
            last_opened: 1_700_000_123,
            total_pages: 100,
            pace_samples: vec![1.5, 2.0, 2.5],
        }
    }

    #[test]
    fn sqlite_round_trip_all_tables_and_options() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("state.db");
        let doc_path = dir.path().join("book.pdf");
        let other_path = dir.path().join("other.epub");

        let (handle, initial) = StoreHandle::open_and_load_with_options(&db_path, true).unwrap();
        assert!(initial.docs.is_empty());
        assert!(initial.yank_ring.is_empty());
        assert!(initial.bookmarks.is_empty());
        assert!(initial.page_dwell.is_empty());
        assert!(initial.epub_layouts.is_empty());
        assert!(initial.workspaces.is_empty());
        assert!(initial.session_history.is_empty());
        assert!(initial.command_frecency.is_empty());
        assert!(initial.highlights.is_empty());

        handle.save_doc_debounced(sample_doc(&doc_path, "Book One", 7));
        handle.update_pace_samples(doc_path.clone(), "[3.0,4.0]".to_owned());

        handle.push_yank("first yank".to_owned(), Some(doc_path.clone()), 7);
        handle.push_yank("second yank".to_owned(), None, 0);

        handle.upsert_bookmark(BookmarkEntry {
            scope_path: Some(doc_path.clone()),
            register: 'a',
            target_path: doc_path.clone(),
            title: "Book One".to_owned(),
            label: "Ch 2".to_owned(),
            page: 12,
            norm_y: 0.3,
            norm_x: 0.1,
            updated_at: 200,
        });
        handle.upsert_bookmark(BookmarkEntry {
            scope_path: None,
            register: 'A',
            target_path: other_path.clone(),
            title: "Other".to_owned(),
            label: "Global".to_owned(),
            page: 3,
            norm_y: 0.5,
            norm_x: 0.0,
            updated_at: 201,
        });

        handle.record_page_dwell(doc_path.clone(), 7, 12.5, 2, 300);
        handle.record_page_dwell(doc_path.clone(), 7, 7.5, 1, 350);

        handle.save_epub_layout(CachedEpubLayout {
            canonical_path: other_path.clone(),
            file_len: 4096,
            mtime_nanos: "123456789".to_owned(),
            config_key: "480x680@14".to_owned(),
            title: "Other EPUB".to_owned(),
            page_count: 88,
            toc: vec![TocEntry {
                title: "Chapter 1".to_owned(),
                depth: 0,
                page_idx: 2,
                norm_y: 0.0,
            }],
        });

        handle.save_workspace(WorkspaceRecord {
            name: "research".to_owned(),
            dual: true,
            split_ratio: 0.6,
            active_is_secondary: true,
            primary_path: Some(doc_path.clone()),
            primary_page: 7,
            secondary_path: Some(other_path.clone()),
            secondary_page: 3,
            updated_at: 400,
        });

        handle.record_session(SessionRecord {
            started_at: 1000,
            ended_at: 1600,
            duration_sec: 600,
            pages_read: 18,
        });

        handle.record_command_frecency("picker.files".to_owned(), 500);
        handle.record_command_frecency("picker.files".to_owned(), 510);

        handle.upsert_highlight(HighlightEntry {
            id: 42,
            doc_path: doc_path.clone(),
            page: 7,
            rects: vec![[0.1, 0.2, 0.5, 0.25]],
            text: "highlighted line".to_owned(),
            note: "remember this".to_owned(),
            color: HighlightColor::Blue,
            created_at: 600,
        });

        handle.flush_sync();
        drop(handle);

        // Reload with analytics enabled.
        let (handle2, loaded) = StoreHandle::open_and_load_with_options(&db_path, true).unwrap();
        let saved = loaded.docs.get(&doc_path).expect("doc_state missing");
        assert_eq!(saved.title, "Book One");
        assert_eq!(saved.page, 7);
        assert_eq!(saved.total_pages, 100);
        assert_eq!(saved.zoom_mode, ZoomMode::Manual(1.25));
        assert!((saved.norm_y - 0.42).abs() < 1e-4);
        assert!((saved.norm_x - 0.15).abs() < 1e-4);
        // update_pace_samples patched the pending debounced SaveDoc before flush.
        assert_eq!(saved.pace_samples, vec![3.0, 4.0]);
        assert_eq!(loaded.recent_files.len(), 1);

        assert_eq!(
            loaded.yank_ring,
            vec!["second yank".to_owned(), "first yank".to_owned()]
        );

        assert_eq!(loaded.bookmarks.len(), 2);
        assert_eq!(loaded.bookmarks[0].register, 'A');
        assert_eq!(loaded.bookmarks[0].scope_path, None);
        assert_eq!(loaded.bookmarks[1].register, 'a');
        assert_eq!(loaded.bookmarks[1].scope_path, Some(doc_path.clone()));

        assert_eq!(loaded.page_dwell.len(), 1);
        assert!((loaded.page_dwell[0].total_secs - 20.0).abs() < 1e-4);
        assert_eq!(loaded.page_dwell[0].visits, 3);
        assert_eq!(loaded.page_dwell[0].last_ts, 350);

        let epub = loaded
            .epub_layouts
            .get(&other_path)
            .expect("epub_layout_cache missing");
        assert_eq!(epub.page_count, 88);
        assert_eq!(epub.toc.len(), 1);
        assert_eq!(epub.toc[0].title, "Chapter 1");

        let ws = loaded
            .workspaces
            .get("research")
            .expect("workspace missing");
        assert!(ws.dual);
        assert!((ws.split_ratio - 0.6).abs() < 1e-4);
        assert!(ws.active_is_secondary);
        assert_eq!(ws.primary_path.as_ref(), Some(&doc_path));
        assert_eq!(ws.secondary_path.as_ref(), Some(&other_path));

        assert_eq!(loaded.session_history.len(), 1);
        assert_eq!(loaded.session_history[0].duration_sec, 600);
        assert_eq!(loaded.session_history[0].pages_read, 18);

        assert_eq!(loaded.command_frecency.get("picker.files"), Some(&(2, 510)));

        assert_eq!(loaded.highlights.len(), 1);
        assert_eq!(loaded.highlights[0].id, 42);
        assert_eq!(loaded.highlights[0].color, HighlightColor::Blue);
        assert_eq!(loaded.highlights[0].note, "remember this");

        drop(handle2);

        // Reload with analytics disabled: page_dwell is skipped.
        let (_handle3, no_analytics) =
            StoreHandle::open_and_load_with_options(&db_path, false).unwrap();
        assert!(no_analytics.page_dwell.is_empty());
        assert_eq!(no_analytics.docs.len(), 1);
    }

    #[test]
    fn delete_doc_state_removes_doc_and_related_rows() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("state.db");
        let target = dir.path().join("remove.pdf");
        let keep = dir.path().join("keep.pdf");

        let (handle, _) = StoreHandle::open_and_load_with_options(&db_path, true).unwrap();
        handle.save_doc_debounced(sample_doc(&target, "Remove Me", 2));
        handle.save_doc_debounced(sample_doc(&keep, "Keep Me", 5));
        handle.flush_sync();

        // Also queue another debounced save for target that delete_doc_state must cancel.
        handle.save_doc_debounced(sample_doc(&target, "Stale Pending", 9));
        handle.record_page_dwell(target.clone(), 2, 10.0, 1, 100);
        handle.record_page_dwell(keep.clone(), 5, 10.0, 1, 100);
        handle.upsert_bookmark(BookmarkEntry {
            scope_path: Some(target.clone()),
            register: 'b',
            target_path: target.clone(),
            title: "Remove".to_owned(),
            label: "Local".to_owned(),
            page: 2,
            norm_y: 0.0,
            norm_x: 0.0,
            updated_at: 100,
        });
        handle.upsert_bookmark(BookmarkEntry {
            scope_path: None,
            register: 'B',
            target_path: target.clone(),
            title: "Remove".to_owned(),
            label: "Global".to_owned(),
            page: 2,
            norm_y: 0.0,
            norm_x: 0.0,
            updated_at: 101,
        });
        handle.save_epub_layout(CachedEpubLayout {
            canonical_path: target.clone(),
            file_len: 100,
            mtime_nanos: "1".to_owned(),
            config_key: "k".to_owned(),
            title: "Remove".to_owned(),
            page_count: 10,
            toc: Vec::new(),
        });
        handle.upsert_highlight(HighlightEntry {
            id: 1,
            doc_path: target.clone(),
            page: 2,
            rects: vec![[0.0, 0.0, 0.5, 0.5]],
            text: "gone".to_owned(),
            note: String::new(),
            color: HighlightColor::Yellow,
            created_at: 100,
        });
        handle.upsert_highlight(HighlightEntry {
            id: 2,
            doc_path: keep.clone(),
            page: 5,
            rects: vec![[0.0, 0.0, 0.5, 0.5]],
            text: "stays".to_owned(),
            note: String::new(),
            color: HighlightColor::Green,
            created_at: 101,
        });

        handle.delete_doc_state(target.clone());
        handle.flush_sync();
        drop(handle);

        let (_, loaded) = StoreHandle::open_and_load_with_options(&db_path, true).unwrap();
        assert!(!loaded.docs.contains_key(&target));
        assert!(loaded.docs.contains_key(&keep));
        assert_eq!(loaded.page_dwell.len(), 1);
        assert_eq!(loaded.page_dwell[0].file_path, keep);
        assert!(loaded.bookmarks.is_empty());
        assert!(!loaded.epub_layouts.contains_key(&target));
        assert_eq!(loaded.highlights.len(), 1);
        assert_eq!(loaded.highlights[0].id, 2);
    }

    #[test]
    fn corrupt_json_columns_fall_back_without_panicking() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("corrupt.db");
        let conn = schema::open_configured_conn(&db_path).unwrap();
        let doc_path = "/tmp/corrupt-book.pdf";
        let epub_path = "/tmp/corrupt-book.epub";

        conn.execute(
            "INSERT INTO document_state
                (canonical_path, title, format, page, norm_y, norm_x, zoom_json, overrides_json, last_opened, total_pages, pace_samples_json)
             VALUES (?1, 'Corrupt', 'PDF', 1, 0.5, 0.25, '{not-json', 'broken', 100, 10, 'oops')",
            params![doc_path],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO epub_layout_cache
                (canonical_path, file_len, mtime_nanos, config_key, title, page_count, toc_json, updated_at)
             VALUES (?1, 10, '1', 'cfg', 'Corrupt EPUB', 5, '[bad', 100)",
            params![epub_path],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO highlights
                (id, doc_path, page, rects_json, text, note, color, created_at)
             VALUES (9, ?1, 1, 'not-an-array', 'txt', '', 'ultraviolet', 100)",
            params![doc_path],
        )
        .unwrap();
        drop(conn);

        let (_handle, loaded) = StoreHandle::open_and_load_with_options(&db_path, true).unwrap();
        let doc = loaded
            .docs
            .get(Path::new(doc_path))
            .expect("corrupt doc row should still load");
        assert_eq!(doc.zoom_mode, ZoomMode::FitWidth);
        assert!(doc.pace_samples.is_empty());

        let epub = loaded
            .epub_layouts
            .get(Path::new(epub_path))
            .expect("corrupt epub cache row should still load");
        assert!(epub.toc.is_empty());

        assert_eq!(loaded.highlights.len(), 1);
        assert!(loaded.highlights[0].rects.is_empty());
        assert_eq!(loaded.highlights[0].color, HighlightColor::default());
    }
}
