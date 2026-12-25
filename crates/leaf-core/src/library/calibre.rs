use std::collections::HashMap;
use std::path::Path;

use rusqlite::{Connection, OpenFlags};

use crate::buffer::DocFormat;

use super::{CalibreBookRecord, LibraryFormat};

pub(super) fn parse_doc_format(ext_upper: &str) -> Option<DocFormat> {
    match ext_upper.trim().to_ascii_uppercase().as_str() {
        "PDF" => Some(DocFormat::Pdf),
        "EPUB" => Some(DocFormat::Epub),
        "CBZ" => Some(DocFormat::Cbz),
        _ => None,
    }
}

fn is_safe_relative_subpath(rel: &str) -> bool {
    let p = Path::new(rel);
    if p.is_absolute() {
        return false;
    }
    !p.components().any(|c| {
        matches!(
            c,
            std::path::Component::ParentDir
                | std::path::Component::RootDir
                | std::path::Component::Prefix(_)
        )
    })
}

/// Strictly read-only Calibre `metadata.db` loader (`SQLITE_OPEN_READ_ONLY | SQLITE_OPEN_NO_MUTEX`).
pub fn query_calibre_library(library_path: &Path) -> Result<Vec<CalibreBookRecord>, String> {
    if library_path.as_os_str().is_empty() {
        return Ok(Vec::new());
    }
    let root = crate::expand_tilde(library_path);
    let canon_root = std::fs::canonicalize(&root).unwrap_or_else(|_| root.clone());
    let db_path = root.join("metadata.db");
    if !db_path.exists() {
        tracing::debug!(path = %db_path.display(), "calibre metadata.db not found");
        return Ok(Vec::new());
    }

    let connection = Connection::open_with_flags(
        &db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| {
        tracing::warn!(path = %db_path.display(), %e, "failed to open calibre metadata.db");
        format!("failed to open {}: {e}", db_path.display())
    })?;
    if let Err(e) = connection.busy_timeout(std::time::Duration::from_millis(5000)) {
        tracing::warn!(path = %db_path.display(), %e, "calibre busy_timeout setup failed");
    }

    let mut authors_by_book: HashMap<i64, Vec<String>> = HashMap::new();
    {
        let mut statement = connection
            .prepare(
                "SELECT bal.book, a.name
                 FROM books_authors_link bal
                 JOIN authors a ON a.id = bal.author
                 ORDER BY bal.id ASC",
            )
            .map_err(|e| format!("calibre authors query failed: {e}"))?;
        let rows = statement
            .query_map([], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|e| format!("calibre authors map failed: {e}"))?;
        for row in rows {
            match row {
                Ok((book_id, name)) => authors_by_book.entry(book_id).or_default().push(name),
                Err(e) => tracing::warn!(%e, "failed to decode calibre author row"),
            }
        }
    }

    let mut formats_by_book: HashMap<i64, Vec<(DocFormat, String)>> = HashMap::new();
    {
        let mut statement = connection
            .prepare(
                "SELECT d.book, UPPER(d.format), d.name
                 FROM data d
                 WHERE UPPER(d.format) IN ('PDF', 'EPUB', 'CBZ')",
            )
            .map_err(|e| format!("calibre data query failed: {e}"))?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .map_err(|e| format!("calibre data map failed: {e}"))?;
        for row in rows {
            match row {
                Ok((book_id, fmt_upper, file_stem)) => {
                    if let Some(fmt) = parse_doc_format(&fmt_upper) {
                        formats_by_book
                            .entry(book_id)
                            .or_default()
                            .push((fmt, file_stem));
                    }
                }
                Err(e) => tracing::warn!(%e, "failed to decode calibre data row"),
            }
        }
    }

    let mut books = Vec::new();
    {
        let mut statement = connection
            .prepare(
                "SELECT b.id, b.title, b.path, b.series_index, s.name
                 FROM books b
                 LEFT JOIN books_series_link bsl ON bsl.book = b.id
                 LEFT JOIN series s ON s.id = bsl.series",
            )
            .map_err(|e| format!("calibre books query failed: {e}"))?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<f64>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                ))
            })
            .map_err(|e| format!("calibre books map failed: {e}"))?;

        for row in rows {
            let (id, title, rel_path, series_index, series_name) = match row {
                Ok(v) => v,
                Err(e) => {
                    tracing::warn!(%e, "failed to decode calibre book row");
                    continue;
                }
            };
            let Some(raw_fmts) = formats_by_book.remove(&id) else {
                continue;
            };
            if !is_safe_relative_subpath(&rel_path) {
                tracing::warn!(book_id = id, rel_path = %rel_path, "skipping calibre book with unsafe relative path");
                continue;
            }
            let book_dir = root.join(&rel_path);
            let mut formats = Vec::with_capacity(raw_fmts.len());
            for (fmt, stem) in raw_fmts {
                if !is_safe_relative_subpath(&stem) {
                    tracing::warn!(book_id = id, stem = %stem, "skipping calibre format with unsafe file stem");
                    continue;
                }
                let ext = fmt.as_str().to_ascii_lowercase();
                let fpath = book_dir.join(format!("{stem}.{ext}"));
                let resolved = std::fs::canonicalize(&fpath).unwrap_or(fpath);
                if !resolved.starts_with(&canon_root) {
                    tracing::warn!(book_id = id, path = %resolved.display(), "skipping calibre format outside library root");
                    continue;
                }
                formats.push(LibraryFormat {
                    format: fmt,
                    path: resolved,
                });
            }
            if formats.is_empty() {
                continue;
            }
            let cover_candidate = book_dir.join("cover.jpg");
            let cover_path = std::fs::canonicalize(&cover_candidate)
                .ok()
                .filter(|c| c.starts_with(&canon_root));
            let series_clean = series_name.and_then(|s| {
                let t = s.trim();
                (!t.is_empty()).then(|| t.to_owned())
            });
            books.push(CalibreBookRecord {
                id,
                title,
                authors: authors_by_book.remove(&id).unwrap_or_default(),
                series_name: series_clean.clone(),
                series_index: series_clean.as_ref().and(series_index),
                cover_path,
                formats,
            });
        }
    }

    tracing::info!(
        path = %db_path.display(),
        books = books.len(),
        "loaded calibre library"
    );
    Ok(books)
}
