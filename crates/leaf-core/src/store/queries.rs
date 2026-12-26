use std::path::Path;

use rusqlite::Connection;

use super::{
    CachedEpubLayout, InitialStoreData, PageDwellRecord, RecentFileEntry, SavedDocState,
    SessionRecord, WorkspaceRecord, json_or_warn, row_opt_path, row_page, row_path, row_unit,
    schema,
};
use crate::bookmarks::BookmarkEntry;
use crate::buffer::TocEntry;
use crate::config::WindowOverrides;
use crate::pane::ZoomMode;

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

pub(super) fn load_initial_sync_with_options(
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
                overrides: json_or_warn(
                    &overrides_json,
                    WindowOverrides::default(),
                    "corrupt overrides_json; defaulting",
                ),
                last_opened: row.get(7)?,
                total_pages: row_page(row, 8)?,
                pace_samples: json_or_warn(
                    &pace_samples_json,
                    Vec::new(),
                    "corrupt pace_samples_json; defaulting",
                ),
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
         LIMIT 5000",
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
