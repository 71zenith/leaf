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
    crate::store::schema::set_busy_timeout(&connection, "calibre");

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
        for (book_id, name) in crate::store::schema::collect_rows(rows, "calibre.authors") {
            authors_by_book.entry(book_id).or_default().push(name);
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
        for (book_id, fmt_upper, file_stem) in
            crate::store::schema::collect_rows(rows, "calibre.data")
        {
            if let Some(fmt) = parse_doc_format(&fmt_upper) {
                formats_by_book
                    .entry(book_id)
                    .or_default()
                    .push((fmt, file_stem));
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
                let fpath = book_dir.join(format!("{stem}.{}", fmt.as_str().to_ascii_lowercase()));
                let Ok(resolved) = std::fs::canonicalize(&fpath) else {
                    tracing::debug!(book_id = id, path = %fpath.display(), "skipping missing or unreadable calibre format");
                    continue;
                };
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

    tracing::info!(path = %db_path.display(), books = books.len(), "loaded calibre library");
    Ok(books)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn create_minimal_calibre_db(root: &Path) -> Connection {
        let conn = Connection::open(root.join("metadata.db")).unwrap();
        conn.execute_batch(
            "CREATE TABLE books (
                id INTEGER PRIMARY KEY,
                title TEXT NOT NULL,
                path TEXT NOT NULL,
                series_index REAL
            );
            CREATE TABLE authors (
                id INTEGER PRIMARY KEY,
                name TEXT NOT NULL
            );
            CREATE TABLE books_authors_link (
                id INTEGER PRIMARY KEY,
                book INTEGER NOT NULL,
                author INTEGER NOT NULL
            );
            CREATE TABLE data (
                id INTEGER PRIMARY KEY,
                book INTEGER NOT NULL,
                format TEXT NOT NULL,
                name TEXT NOT NULL
            );
            CREATE TABLE series (
                id INTEGER PRIMARY KEY,
                name TEXT NOT NULL
            );
            CREATE TABLE books_series_link (
                id INTEGER PRIMARY KEY,
                book INTEGER NOT NULL,
                series INTEGER NOT NULL
            );",
        )
        .unwrap();
        conn
    }

    #[test]
    fn missing_metadata_db_returns_empty_ok() {
        let dir = tempfile::tempdir().unwrap();
        let books = query_calibre_library(dir.path()).unwrap();
        assert!(books.is_empty());
        assert!(query_calibre_library(Path::new("")).unwrap().is_empty());
    }

    #[test]
    fn loads_valid_books_authors_series_and_supported_formats() {
        let dir = tempfile::tempdir().unwrap();
        let conn = create_minimal_calibre_db(dir.path());

        let book_dir = dir.path().join("Author One/Dune (1)");
        std::fs::create_dir_all(&book_dir).unwrap();
        std::fs::write(book_dir.join("Dune - Author One.epub"), b"epub").unwrap();
        std::fs::write(book_dir.join("Dune - Author One.pdf"), b"pdf").unwrap();

        conn.execute(
            "INSERT INTO books (id, title, path, series_index) VALUES (1, 'Dune', 'Author One/Dune (1)', 1.0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO authors (id, name) VALUES (10, 'Frank Herbert')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO books_authors_link (id, book, author) VALUES (1, 1, 10)",
            [],
        )
        .unwrap();
        conn.execute("INSERT INTO series (id, name) VALUES (20, 'Dune Saga')", [])
            .unwrap();
        conn.execute(
            "INSERT INTO books_series_link (id, book, series) VALUES (1, 1, 20)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO data (id, book, format, name) VALUES
                (1, 1, 'EPUB', 'Dune - Author One'),
                (2, 1, 'PDF', 'Dune - Author One'),
                (3, 1, 'MOBI', 'Dune - Author One')",
            [],
        )
        .unwrap();
        drop(conn);

        let books = query_calibre_library(dir.path()).unwrap();
        assert_eq!(books.len(), 1);
        let book = &books[0];
        assert_eq!(book.id, 1);
        assert_eq!(book.title, "Dune");
        assert_eq!(book.authors, vec!["Frank Herbert"]);
        assert_eq!(book.series_name.as_deref(), Some("Dune Saga"));
        assert_eq!(book.series_index, Some(1.0));
        assert_eq!(book.formats.len(), 2);
        assert!(book.formats.iter().any(|f| f.format == DocFormat::Epub));
        assert!(book.formats.iter().any(|f| f.format == DocFormat::Pdf));
    }

    #[test]
    fn skips_path_traversal_entries() {
        let dir = tempfile::tempdir().unwrap();
        let conn = create_minimal_calibre_db(dir.path());

        let safe_dir = dir.path().join("Author/Safe (2)");
        std::fs::create_dir_all(&safe_dir).unwrap();
        std::fs::write(safe_dir.join("Safe.cbz"), b"cbz").unwrap();

        conn.execute(
            "INSERT INTO books (id, title, path, series_index) VALUES
                (1, 'Evil Path', '../escape', NULL),
                (2, 'Evil Stem', 'Author/Safe (2)', NULL),
                (3, 'Good Book', 'Author/Safe (2)', NULL)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO data (id, book, format, name) VALUES
                (1, 1, 'PDF', 'evil'),
                (2, 2, 'PDF', '../outside'),
                (3, 3, 'CBZ', 'Safe')",
            [],
        )
        .unwrap();
        drop(conn);

        let books = query_calibre_library(dir.path()).unwrap();
        assert_eq!(books.len(), 1);
        assert_eq!(books[0].title, "Good Book");
        assert_eq!(books[0].formats[0].format, DocFormat::Cbz);
    }
}
