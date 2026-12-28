use std::fs::File;
use std::io::Read;
use std::path::Path;

use rusqlite::{Connection, OptionalExtension, params};

use crate::{LeafError, Result};

fn dict_err(msg: impl Into<String>) -> LeafError {
    LeafError::Dict(msg.into())
}
use serde::Deserialize;
use serde_json::Value;
use zip::ZipArchive;

use crate::store::now_unix_secs;

#[derive(Debug, Clone, Deserialize)]
struct YomitanIndex {
    title: String,
    revision: String,
    format: Option<i64>,
    #[serde(default)]
    version: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportedDictSummary {
    pub title: String,
    pub revision: String,
    pub entry_count: usize,
    pub meta_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DictMetadata {
    pub id: i64,
    pub title: String,
    pub revision: String,
    pub format: i64,
    pub priority: i64,
    pub enabled: bool,
    pub entry_count: usize,
}

pub fn normalize_expression(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.trim().chars() {
        match ch {
            '’' | '‘' => out.push('\''),
            '“' | '”' => out.push('"'),
            other => {
                for lc in other.to_lowercase() {
                    out.push(lc);
                }
            }
        }
    }
    out
}

pub fn flatten_structured_content(value: &Value) -> String {
    let mut out = String::new();
    flatten_sc_inner(value, &mut out);
    collapse_blank_lines(&out)
}

fn push_newline_if_needed(out: &mut String) {
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
}

fn flatten_sc_inner(value: &Value, out: &mut String) {
    match value {
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
        Value::String(s) => out.push_str(s),
        Value::Array(items) => {
            for item in items {
                flatten_sc_inner(item, out);
            }
        }
        Value::Object(map) => {
            let kind = map.get("type").and_then(Value::as_str).unwrap_or("");
            if kind == "image" {
                return;
            }
            if kind == "text" {
                if let Some(txt) = map.get("text").and_then(Value::as_str) {
                    out.push_str(txt);
                }
                return;
            }
            let tag = map.get("tag").and_then(Value::as_str).unwrap_or("");
            if tag == "img" {
                return;
            }
            if tag == "br" {
                out.push('\n');
                return;
            }
            let is_li = tag == "li";
            let is_block = matches!(tag, "div" | "p" | "tr");
            if is_li {
                push_newline_if_needed(out);
                out.push_str("· ");
            } else if is_block {
                push_newline_if_needed(out);
            }
            if let Some(content) = map.get("content") {
                flatten_sc_inner(content, out);
            }
            if is_li || is_block {
                push_newline_if_needed(out);
            }
        }
    }
}

fn collapse_blank_lines(raw: &str) -> String {
    let mut lines: Vec<&str> = Vec::new();
    let mut prev_blank = true;
    for line in raw.lines() {
        let trimmed = line.trim_end();
        if trimmed.is_empty() {
            if !prev_blank {
                lines.push("");
                prev_blank = true;
            }
        } else {
            lines.push(trimmed);
            prev_blank = false;
        }
    }
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    lines.join("\n").trim().to_owned()
}

fn flatten_glossary_field(value: &Value) -> String {
    match value {
        Value::Array(items) => {
            let mut parts = Vec::with_capacity(items.len());
            for item in items {
                let s = flatten_structured_content(item);
                if !s.is_empty() {
                    parts.push(s);
                }
            }
            collapse_blank_lines(&parts.join("\n"))
        }
        other => flatten_structured_content(other),
    }
}

fn extract_freq_meta(data: &Value) -> Option<(String, Option<i64>)> {
    match data {
        Value::Number(n) => Some((
            n.to_string(),
            n.as_i64().or_else(|| n.as_f64().map(|f| f.round() as i64)),
        )),
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() {
                None
            } else {
                Some((t.to_owned(), t.parse::<i64>().ok()))
            }
        }
        Value::Object(map) => {
            if let Some(nested) = map.get("frequency") {
                return extract_freq_meta(nested);
            }
            let numeric_rank = map
                .get("value")
                .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f.round() as i64)));
            let display = map
                .get("displayValue")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .or_else(|| {
                    map.get("value").and_then(|v| match v {
                        Value::String(s) => {
                            let t = s.trim();
                            (!t.is_empty()).then(|| t.to_owned())
                        }
                        Value::Number(n) => Some(n.to_string()),
                        _ => None,
                    })
                })?;
            Some((display, numeric_rank))
        }
        _ => None,
    }
}

fn ensure_dicts_schema(connection: &Connection) -> Result<()> {
    crate::store::schema::set_busy_timeout(connection, "dicts.db");
    connection
        .execute_batch(
            "PRAGMA journal_mode = WAL;
         PRAGMA foreign_keys = ON;
         PRAGMA synchronous = NORMAL;
         CREATE TABLE IF NOT EXISTS dictionaries (
             id          INTEGER PRIMARY KEY AUTOINCREMENT,
             title       TEXT NOT NULL UNIQUE,
             revision    TEXT NOT NULL,
             format      INTEGER NOT NULL,
             priority    INTEGER NOT NULL DEFAULT 100,
             enabled     INTEGER NOT NULL DEFAULT 1,
             entry_count INTEGER NOT NULL DEFAULT 0,
             imported_at INTEGER NOT NULL
         );
         CREATE TABLE IF NOT EXISTS terms (
             id              INTEGER PRIMARY KEY AUTOINCREMENT,
             dict_id         INTEGER NOT NULL REFERENCES dictionaries(id) ON DELETE CASCADE,
             expression      TEXT NOT NULL,
             expression_norm TEXT NOT NULL,
             reading         TEXT NOT NULL,
             definition_tags TEXT NOT NULL,
             rules           TEXT NOT NULL,
             score           INTEGER NOT NULL DEFAULT 0,
             glossary_text   TEXT NOT NULL,
             sequence        INTEGER NOT NULL DEFAULT 0,
             term_tags       TEXT NOT NULL
         );
         CREATE INDEX IF NOT EXISTS idx_terms_expr_norm ON terms(expression_norm);
         CREATE INDEX IF NOT EXISTS idx_terms_dict      ON terms(dict_id);
         CREATE TABLE IF NOT EXISTS term_meta (
             id              INTEGER PRIMARY KEY AUTOINCREMENT,
             dict_id         INTEGER NOT NULL REFERENCES dictionaries(id) ON DELETE CASCADE,
             expression_norm TEXT NOT NULL,
             mode            TEXT NOT NULL,
             display_value   TEXT NOT NULL,
             numeric_rank    INTEGER
         );
         CREATE INDEX IF NOT EXISTS idx_meta_expr_norm ON term_meta(expression_norm);
         CREATE INDEX IF NOT EXISTS idx_meta_dict      ON term_meta(dict_id);",
        )
        .map_err(|e| dict_err(format!("dicts.db schema init failed: {e}")))
}

/// Decompression caps so a zip bomb cannot OOM the import thread.
const MAX_INDEX_BYTES: u64 = 2_000_000;
const MAX_BANK_BYTES: u64 = 64_000_000;
const MAX_TOTAL_BANK_BYTES: u64 = 1_000_000_000;
const MAX_IMPORTED_ROWS: usize = 5_000_000;

fn read_capped_entry<R: Read>(entry: R, cap: u64, label: &str) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    entry
        .take(cap.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|e| dict_err(format!("failed reading {label}: {e}")))?;
    if bytes.len() as u64 > cap {
        return Err(dict_err(format!("{label} exceeds size cap")));
    }
    Ok(bytes)
}

struct CappedReader<R> {
    inner: R,
    read: u64,
    cap: u64,
}

impl<R: Read> Read for CappedReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.read = self.read.saturating_add(n as u64);
        if self.read > self.cap {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "entry exceeds size cap",
            ));
        }
        Ok(n)
    }
}

fn stream_bank_json<F>(
    archive: &mut ZipArchive<File>,
    bank_index: usize,
    bank_name: &str,
    total_bank_bytes: &mut u64,
    mut on_row: F,
) -> Result<()>
where
    F: FnMut(Value) -> Result<()>,
{
    let remaining = MAX_TOTAL_BANK_BYTES.saturating_sub(*total_bank_bytes);
    if remaining == 0 {
        return Err(dict_err("dictionary banks exceed total size cap"));
    }
    let entry_cap = MAX_BANK_BYTES.min(remaining);
    let entry = archive
        .by_index(bank_index)
        .map_err(|e| dict_err(format!("failed reading {bank_name}: {e}")))?;
    if entry.size() > entry_cap {
        return Err(dict_err(format!(
            "{bank_name} exceeds size cap ({} > {entry_cap} bytes)",
            entry.size()
        )));
    }
    let mut reader = std::io::BufReader::new(CappedReader {
        inner: entry,
        read: 0,
        cap: entry_cap,
    });

    struct RowStreamVisitor<'a, F> {
        on_row: &'a mut F,
        row_err: &'a mut Option<LeafError>,
    }

    impl<'de, F> serde::de::Visitor<'de> for RowStreamVisitor<'_, F>
    where
        F: FnMut(Value) -> Result<()>,
    {
        type Value = ();

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a JSON array of Yomitan bank rows")
        }

        fn visit_seq<A>(self, mut seq: A) -> std::result::Result<(), A::Error>
        where
            A: serde::de::SeqAccess<'de>,
        {
            while let Some(row) = seq.next_element::<Value>()? {
                if let Err(err) = (self.on_row)(row) {
                    *self.row_err = Some(err);
                    return Err(serde::de::Error::custom("row import aborted"));
                }
            }
            Ok(())
        }
    }

    let mut row_err: Option<LeafError> = None;
    {
        let mut de = serde_json::Deserializer::from_reader(&mut reader);
        let visitor = RowStreamVisitor {
            on_row: &mut on_row,
            row_err: &mut row_err,
        };
        if let Err(err) = serde::Deserializer::deserialize_seq(&mut de, visitor) {
            if let Some(re) = row_err.take() {
                return Err(re);
            }
            return Err(dict_err(format!("invalid JSON in {bank_name}: {err}")));
        }
    }
    *total_bank_bytes = total_bank_bytes.saturating_add(reader.into_inner().read);
    Ok(())
}

fn open_writable_dicts(db_path: &Path) -> Result<Connection> {
    let connection =
        Connection::open(db_path).map_err(|e| dict_err(format!("failed opening dicts.db: {e}")))?;
    ensure_dicts_schema(&connection)?;
    Ok(connection)
}

fn value_as_str(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(" "),
        _ => String::new(),
    }
}

pub fn import_yomitan_zip(db_path: &Path, zip_path: &Path) -> Result<ImportedDictSummary> {
    if let Some(parent) = db_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|e| dict_err(format!("failed to create dicts.db parent dir: {e}")))?;
    }

    let file = File::open(zip_path).map_err(|e| {
        dict_err(format!(
            "failed to open archive {}: {e}",
            zip_path.display()
        ))
    })?;
    let mut archive = ZipArchive::new(file)
        .map_err(|e| dict_err(format!("invalid zip archive {}: {e}", zip_path.display())))?;

    let index: YomitanIndex = {
        let index_entry = archive
            .by_name("index.json")
            .map_err(|_| dict_err("archive missing index.json (not a Yomitan v3 dictionary)"))?;
        let bytes = read_capped_entry(index_entry, MAX_INDEX_BYTES, "index.json")?;
        serde_json::from_slice(&bytes).map_err(|e| dict_err(format!("invalid index.json: {e}")))?
    };

    let fmt = index.format.or(index.version).unwrap_or(0);
    if fmt != 3 {
        return Err(dict_err(format!(
            "unsupported Yomitan format {fmt} in \"{}\" (expected v3)",
            index.title
        )));
    }
    let title = index.title.trim().to_owned();
    if title.is_empty() {
        return Err(dict_err("Yomitan index.json has empty title"));
    }

    let mut seen_banks = std::collections::HashSet::new();
    let mut term_banks: Vec<(usize, String)> = Vec::new();
    let mut meta_banks: Vec<(usize, String)> = Vec::new();
    for idx in 0..archive.len() {
        let Some(Ok(name)) = archive.name_for_index(idx) else {
            continue;
        };
        let name = name.into_owned();
        if (name.starts_with("term_bank_") || name.starts_with("term_meta_bank_"))
            && name.ends_with(".json")
            && seen_banks.insert(name.clone())
        {
            if name.starts_with("term_meta_bank_") {
                meta_banks.push((idx, name));
            } else {
                term_banks.push((idx, name));
            }
        }
    }
    term_banks.sort_by(|a, b| natord::compare(&a.1, &b.1));
    meta_banks.sort_by(|a, b| natord::compare(&a.1, &b.1));

    tracing::info!(zip = %zip_path.display(), title = %title, revision = %index.revision, term_banks = term_banks.len(), meta_banks = meta_banks.len(), "starting Yomitan dictionary import");

    let mut connection = open_writable_dicts(db_path)?;

    let transaction = connection
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|e| dict_err(format!("failed to begin dicts.db transaction: {e}")))?;

    let (preserved_priority, preserved_enabled): (i64, i64) = transaction
        .query_row(
            "SELECT priority, enabled FROM dictionaries WHERE title = ?1",
            params![&title],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(|e| dict_err(format!("priority query failed: {e}")))?
        .unwrap_or((100, 1));

    transaction
        .execute("DELETE FROM dictionaries WHERE title = ?1", params![&title])
        .map_err(|e| dict_err(format!("failed replacing prior dictionary: {e}")))?;

    transaction.execute(
        "INSERT INTO dictionaries (title, revision, format, priority, enabled, entry_count, imported_at)
         VALUES (?1, ?2, ?3, ?4, ?5, 0, ?6)",
        params![
            &title,
            &index.revision,
            fmt,
            preserved_priority,
            preserved_enabled,
            now_unix_secs()
        ],
    )
    .map_err(|e| dict_err(format!("failed inserting dictionary row: {e}")))?;
    let dict_id = transaction.last_insert_rowid();

    let mut entry_count = 0usize;
    let mut seen_term_rows = 0usize;
    let mut total_bank_bytes: u64 = 0;
    {
        let mut term_statement = transaction
            .prepare_cached(
                "INSERT INTO terms
                 (dict_id, expression, expression_norm, reading, definition_tags, rules, score, glossary_text, sequence, term_tags)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            )
            .map_err(|e| dict_err(format!("prepare terms failed: {e}")))?;

        for (bank_idx, bank_name) in &term_banks {
            stream_bank_json(
                &mut archive,
                *bank_idx,
                bank_name,
                &mut total_bank_bytes,
                |row| {
                    seen_term_rows = seen_term_rows.saturating_add(1);
                    if seen_term_rows > MAX_IMPORTED_ROWS {
                        return Err(dict_err("dictionary exceeds cumulative row cap"));
                    }
                    let Some(arr) = row.as_array() else {
                        return Ok(());
                    };
                    if arr.len() < 6 {
                        return Ok(());
                    }
                    let expr = value_as_str(arr.first());
                    let expr_norm = normalize_expression(&expr);
                    if expr_norm.is_empty() {
                        return Ok(());
                    }
                    let reading = value_as_str(arr.get(1));
                    let def_tags = value_as_str(arr.get(2));
                    let rules = value_as_str(arr.get(3));
                    let score = arr
                        .get(4)
                        .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f.round() as i64)))
                        .unwrap_or(0);
                    let glossary_text = arr.get(5).map(flatten_glossary_field).unwrap_or_default();
                    let sequence = arr.get(6).and_then(Value::as_i64).unwrap_or(0);
                    let term_tags = value_as_str(arr.get(7));

                    term_statement
                        .execute(params![
                            dict_id,
                            expr,
                            expr_norm,
                            reading,
                            def_tags,
                            rules,
                            score,
                            glossary_text,
                            sequence,
                            term_tags,
                        ])
                        .map_err(|e| dict_err(format!("term insert failed: {e}")))?;
                    entry_count += 1;
                    Ok(())
                },
            )?;
        }
    }

    let mut meta_count = 0usize;
    {
        let mut meta_statement = transaction
            .prepare_cached(
                "INSERT INTO term_meta (dict_id, expression_norm, mode, display_value, numeric_rank)
                 VALUES (?1, ?2, 'freq', ?3, ?4)",
            )
            .map_err(|e| dict_err(format!("prepare term_meta failed: {e}")))?;

        let mut seen_meta_rows = 0usize;
        for (bank_idx, bank_name) in &meta_banks {
            stream_bank_json(
                &mut archive,
                *bank_idx,
                bank_name,
                &mut total_bank_bytes,
                |row| {
                    seen_meta_rows = seen_meta_rows.saturating_add(1);
                    if seen_meta_rows > MAX_IMPORTED_ROWS {
                        return Err(dict_err("dictionary meta banks exceed cumulative row cap"));
                    }
                    let Some(arr) = row.as_array() else {
                        return Ok(());
                    };
                    if arr.len() < 3 {
                        return Ok(());
                    }
                    if arr.get(1).and_then(Value::as_str) != Some("freq") {
                        return Ok(());
                    }
                    let expr_norm = normalize_expression(&value_as_str(arr.first()));
                    if expr_norm.is_empty() {
                        return Ok(());
                    }
                    if let Some((display_value, rank)) = arr.get(2).and_then(extract_freq_meta) {
                        meta_statement
                            .execute(params![dict_id, expr_norm, display_value, rank])
                            .map_err(|e| dict_err(format!("term_meta insert failed: {e}")))?;
                        meta_count += 1;
                    }
                    Ok(())
                },
            )?;
        }
    }

    if entry_count == 0 && meta_count == 0 {
        // Fail so the transaction rolls back, keeping any same-title dictionary intact.
        tracing::warn!(title = %title, zip = %zip_path.display(), "rolling back empty Yomitan dictionary import");
        return Err(dict_err(format!(
            "no term or metadata entries imported from \"{title}\" (no matching banks or all rows malformed)"
        )));
    }

    transaction
        .execute(
            "UPDATE dictionaries SET entry_count = ?1 WHERE id = ?2",
            params![entry_count as i64, dict_id],
        )
        .map_err(|e| dict_err(format!("failed updating entry_count: {e}")))?;

    transaction.commit().map_err(|e| {
        tracing::warn!(title = %title, %e, "dicts.db commit failed");
        dict_err(format!("dicts.db commit failed: {e}"))
    })?;

    tracing::info!(title = %title, revision = %index.revision, entry_count, meta_count, "committed Yomitan dictionary import");

    Ok(ImportedDictSummary {
        title,
        revision: index.revision,
        entry_count,
        meta_count,
    })
}

pub fn import_yomitan_path(db_path: &Path, path: &Path) -> Vec<Result<ImportedDictSummary>> {
    if path.is_dir() {
        let rd = match std::fs::read_dir(path) {
            Ok(rd) => rd,
            Err(e) => {
                tracing::warn!(path = %path.display(), %e, "cannot read dictionary directory");
                return vec![Err(dict_err(format!(
                    "cannot read directory {}",
                    path.display()
                )))];
            }
        };
        let mut zips: Vec<_> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.is_file()
                    && p.extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"))
            })
            .collect();
        zips.sort();
        if zips.is_empty() {
            return vec![Err(dict_err(format!(
                "no .zip files found in {}",
                path.display()
            )))];
        }
        zips.into_iter()
            .map(|z| import_yomitan_zip(db_path, &z))
            .collect()
    } else {
        vec![import_yomitan_zip(db_path, path)]
    }
}

pub fn list_dictionaries(db_path: &Path) -> Result<Vec<DictMetadata>> {
    if !db_path.exists() {
        return Ok(Vec::new());
    }
    let connection = Connection::open_with_flags(
        db_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| dict_err(format!("failed opening dicts.db: {e}")))?;
    crate::store::schema::set_busy_timeout(&connection, "dicts.db");
    let mut statement = connection.prepare("SELECT id, title, revision, format, priority, enabled, entry_count FROM dictionaries ORDER BY priority ASC, id ASC").map_err(|e| dict_err(format!("query dictionaries failed: {e}")))?;
    let rows = statement
        .query_map([], |row| {
            Ok(DictMetadata {
                id: row.get(0)?,
                title: row.get(1)?,
                revision: row.get(2)?,
                format: row.get(3)?,
                priority: row.get(4)?,
                enabled: row.get::<_, i64>(5)? != 0,
                entry_count: row.get::<_, i64>(6)?.max(0) as usize,
            })
        })
        .map_err(|e| dict_err(format!("map dictionaries failed: {e}")))?;
    Ok(crate::store::schema::collect_rows(rows, "dictionaries"))
}

pub fn toggle_dictionary(db_path: &Path, title: &str) -> Result<bool> {
    if !db_path.exists() {
        return Err(dict_err("No dictionaries installed"));
    }
    let connection = open_writable_dicts(db_path)?;
    let cur: Option<i64> = connection
        .query_row(
            "SELECT enabled FROM dictionaries WHERE title = ?1",
            params![title],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| dict_err(format!("lookup dictionary failed: {e}")))?;
    let Some(cur_val) = cur else {
        return Err(dict_err(format!("Dictionary \"{title}\" not found")));
    };
    let next = if cur_val == 0 { 1 } else { 0 };
    connection
        .execute(
            "UPDATE dictionaries SET enabled = ?1 WHERE title = ?2",
            params![next, title],
        )
        .map_err(|e| dict_err(format!("toggle failed: {e}")))?;
    Ok(next != 0)
}

pub fn remove_dictionary(db_path: &Path, title: &str) -> Result<()> {
    if !db_path.exists() {
        return Err(dict_err("No dictionaries installed"));
    }
    let connection = open_writable_dicts(db_path)?;
    let changed = connection
        .execute("DELETE FROM dictionaries WHERE title = ?1", params![title])
        .map_err(|e| dict_err(format!("remove failed: {e}")))?;
    if changed == 0 {
        return Err(dict_err(format!("Dictionary \"{title}\" not found")));
    }
    Ok(())
}

pub fn set_dictionary_priority(db_path: &Path, title: &str, priority: i64) -> Result<()> {
    if !db_path.exists() {
        return Err(dict_err("No dictionaries installed"));
    }
    let connection = open_writable_dicts(db_path)?;
    let changed = connection
        .execute(
            "UPDATE dictionaries SET priority = ?1 WHERE title = ?2",
            params![priority, title],
        )
        .map_err(|e| dict_err(format!("priority update failed: {e}")))?;
    if changed == 0 {
        return Err(dict_err(format!("Dictionary \"{title}\" not found")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Write;
    use zip::ZipWriter;
    use zip::write::SimpleFileOptions;

    fn write_zip(path: &Path, files: &[(&str, Vec<u8>)]) {
        let file = File::create(path).expect("create zip file");
        let mut writer = ZipWriter::new(file);
        let opts = SimpleFileOptions::default();
        for (name, bytes) in files {
            writer.start_file(*name, opts).expect("start zip entry");
            writer.write_all(bytes).expect("write zip entry");
        }
        writer.finish().expect("finish zip archive");
    }

    fn json_bytes(v: &Value) -> Vec<u8> {
        serde_json::to_vec(v).expect("serialize json")
    }

    fn sample_v3_zip(path: &Path, title: &str, revision: &str) {
        let index = json!({
            "title": title,
            "revision": revision,
            "format": 3
        });
        let terms = json!([
            [
                "Run",
                "rʌn",
                "v",
                "",
                10,
                [
                    {
                        "type": "structured-content",
                        "content": [
                            { "tag": "div", "content": "To move swiftly." },
                            { "tag": "ul", "content": [{ "tag": "li", "content": "Sprint" }] },
                            { "type": "image", "path": "ignored.png" }
                        ]
                    }
                ],
                1,
                "common"
            ],
            ["short-row"],
            ["   ", "", "", "", 0, ["blank"], 2, ""],
            ["cat", "", "n", "", 5, ["A feline animal."], 3, ""]
        ]);
        let metas = json!([
            ["Run", "freq", { "value": 120, "displayValue": "120" }],
            ["cat", "pitch", { "reading": "cat", "pitches": [] }],
            ["cat", "freq", 450]
        ]);
        write_zip(
            path,
            &[
                ("index.json", json_bytes(&index)),
                ("term_bank_1.json", json_bytes(&terms)),
                ("term_meta_bank_1.json", json_bytes(&metas)),
            ],
        );
    }

    #[test]
    fn normalize_expression_lowercases_trims_and_straightens_quotes() {
        assert_eq!(normalize_expression("  “Don’t”  "), "\"don't\"");
        assert_eq!(normalize_expression("‘HELLO’"), "'hello'");
    }

    #[test]
    fn flatten_glossary_field_handles_strings_and_structured_json() {
        let plain = json!(["First sense.", "Second sense."]);
        assert_eq!(
            flatten_glossary_field(&plain),
            "First sense.\nSecond sense."
        );

        let structured = json!([
            {
                "type": "structured-content",
                "content": [
                    { "type": "text", "text": "Intro" },
                    { "tag": "br" },
                    { "tag": "br" },
                    { "tag": "div", "content": "Body" },
                    { "tag": "ul", "content": [
                        { "tag": "li", "content": "One" },
                        { "tag": "li", "content": "Two" }
                    ]},
                    { "tag": "img", "path": "x.png" },
                    { "type": "image", "path": "y.png" },
                    null,
                    true,
                    123
                ]
            }
        ]);
        let flat = flatten_glossary_field(&structured);
        assert_eq!(flat, "Intro\n\nBody\n· One\n· Two");
    }

    #[test]
    fn extract_freq_meta_variants() {
        assert_eq!(
            extract_freq_meta(&json!(42)),
            Some(("42".to_owned(), Some(42)))
        );
        assert_eq!(
            extract_freq_meta(&json!(42.6)),
            Some(("42.6".to_owned(), Some(43)))
        );
        assert_eq!(
            extract_freq_meta(&json!(" 15 ")),
            Some(("15".to_owned(), Some(15)))
        );
        assert_eq!(extract_freq_meta(&json!("   ")), None);
        assert_eq!(
            extract_freq_meta(&json!({ "value": 7, "displayValue": "7th" })),
            Some(("7th".to_owned(), Some(7)))
        );
        assert_eq!(
            extract_freq_meta(&json!({ "frequency": { "value": 12 } })),
            Some(("12".to_owned(), Some(12)))
        );
    }

    #[test]
    fn import_round_trip_and_dictionary_management() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = dir.path().join("dicts.db");
        let zip_a = dir.path().join("alpha.zip");
        let zip_b = dir.path().join("beta.zip");

        assert!(list_dictionaries(&db).expect("missing db ok").is_empty());
        assert!(toggle_dictionary(&db, "Alpha").is_err());
        assert!(set_dictionary_priority(&db, "Alpha", 10).is_err());
        assert!(remove_dictionary(&db, "Alpha").is_err());

        sample_v3_zip(&zip_a, "Alpha", "rev-1");
        let summary = import_yomitan_zip(&db, &zip_a).expect("import alpha");
        assert_eq!(
            summary,
            ImportedDictSummary {
                title: "Alpha".to_owned(),
                revision: "rev-1".to_owned(),
                entry_count: 2,
                meta_count: 2,
            }
        );

        let dicts = list_dictionaries(&db).expect("list after import");
        assert_eq!(dicts.len(), 1);
        assert_eq!(dicts[0].title, "Alpha");
        assert_eq!(dicts[0].priority, 100);
        assert!(dicts[0].enabled);
        assert_eq!(dicts[0].format, 3);
        assert_eq!(dicts[0].entry_count, 2);

        // Toggle off and verify persistence across re-import of the same title.
        assert!(!toggle_dictionary(&db, "Alpha").expect("toggle off"));
        set_dictionary_priority(&db, "Alpha", 10).expect("set priority");

        sample_v3_zip(&zip_a, "Alpha", "rev-2");
        let reimport = import_yomitan_zip(&db, &zip_a).expect("reimport alpha");
        assert_eq!(reimport.revision, "rev-2");

        sample_v3_zip(&zip_b, "Beta", "rev-1");
        import_yomitan_zip(&db, &zip_b).expect("import beta");

        let dicts = list_dictionaries(&db).expect("list two dicts");
        assert_eq!(dicts.len(), 2);
        assert_eq!(dicts[0].title, "Alpha");
        assert_eq!(dicts[0].revision, "rev-2");
        assert_eq!(dicts[0].priority, 10);
        assert!(!dicts[0].enabled);
        assert_eq!(dicts[1].title, "Beta");
        assert_eq!(dicts[1].priority, 100);

        assert!(toggle_dictionary(&db, "Alpha").expect("toggle back on"));
        assert!(toggle_dictionary(&db, "Missing").is_err());
        assert!(set_dictionary_priority(&db, "Missing", 5).is_err());
        assert!(remove_dictionary(&db, "Missing").is_err());

        remove_dictionary(&db, "Alpha").expect("remove alpha");
        let remaining = list_dictionaries(&db).expect("list after remove");
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].title, "Beta");
    }

    #[test]
    fn import_rejects_missing_invalid_and_unsupported_index() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = dir.path().join("dicts.db");

        let missing_idx = dir.path().join("no_index.zip");
        write_zip(&missing_idx, &[("term_bank_1.json", b"[]".to_vec())]);
        let err = import_yomitan_zip(&db, &missing_idx)
            .expect_err("missing index")
            .to_string();
        assert!(err.contains("missing index.json"), "unexpected err: {err}");

        let bad_json = dir.path().join("bad_index.zip");
        write_zip(&bad_json, &[("index.json", b"{not json".to_vec())]);
        let err = import_yomitan_zip(&db, &bad_json)
            .expect_err("bad index json")
            .to_string();
        assert!(err.contains("invalid index.json"), "unexpected err: {err}");

        let wrong_fmt = dir.path().join("v1.zip");
        write_zip(
            &wrong_fmt,
            &[(
                "index.json",
                json_bytes(&json!({ "title": "Old", "revision": "1", "format": 1 })),
            )],
        );
        let err = import_yomitan_zip(&db, &wrong_fmt)
            .expect_err("unsupported format")
            .to_string();
        assert!(
            err.contains("unsupported Yomitan format"),
            "unexpected err: {err}"
        );

        let empty_title = dir.path().join("empty_title.zip");
        write_zip(
            &empty_title,
            &[(
                "index.json",
                json_bytes(&json!({ "title": "   ", "revision": "1", "format": 3 })),
            )],
        );
        let err = import_yomitan_zip(&db, &empty_title)
            .expect_err("empty title")
            .to_string();
        assert!(err.contains("empty title"), "unexpected err: {err}");
    }

    #[test]
    fn empty_reimport_rolls_back_and_preserves_existing_dictionary() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = dir.path().join("dicts.db");
        let zip = dir.path().join("dict.zip");

        sample_v3_zip(&zip, "Keeper", "rev-1");
        import_yomitan_zip(&db, &zip).expect("initial import");

        // Re-import same title with zero valid rows.
        write_zip(
            &zip,
            &[
                (
                    "index.json",
                    json_bytes(&json!({ "title": "Keeper", "revision": "rev-2", "format": 3 })),
                ),
                ("term_bank_1.json", json_bytes(&json!([["bad"]]))),
            ],
        );
        let err = import_yomitan_zip(&db, &zip)
            .expect_err("empty import must fail")
            .to_string();
        assert!(err.contains("no term or metadata"), "unexpected err: {err}");

        let dicts = list_dictionaries(&db).expect("list after rollback");
        assert_eq!(dicts.len(), 1);
        assert_eq!(dicts[0].title, "Keeper");
        assert_eq!(dicts[0].revision, "rev-1");
        assert_eq!(dicts[0].entry_count, 2);
    }

    #[test]
    fn import_yomitan_path_empty_dir_returns_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = dir.path().join("dicts.db");
        let empty = dir.path().join("empty_zips");
        std::fs::create_dir_all(&empty).expect("create empty dir");

        let results = import_yomitan_path(&db, &empty);
        assert_eq!(results.len(), 1);
        let err = results[0].as_ref().expect_err("expected empty dir error");
        assert!(
            err.to_string().contains("no .zip files found"),
            "unexpected err: {err}"
        );
    }

    fn crc32(data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &byte in data {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg() & 0xEDB8_8320;
                crc = (crc >> 1) ^ mask;
            }
        }
        !crc
    }

    fn write_stored_zip_allowing_duplicates(path: &Path, files: &[(&str, Vec<u8>)]) {
        let mut out = Vec::new();
        let mut central = Vec::new();
        for (name, bytes) in files {
            let name_b = name.as_bytes();
            let offset = out.len() as u32;
            let len = bytes.len() as u32;
            let crc = crc32(bytes);
            out.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
            out.extend_from_slice(&20u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&crc.to_le_bytes());
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&(name_b.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(name_b);
            out.extend_from_slice(bytes);
            central.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
            central.extend_from_slice(&20u16.to_le_bytes());
            central.extend_from_slice(&20u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u32.to_le_bytes());
            central.extend_from_slice(&crc.to_le_bytes());
            central.extend_from_slice(&len.to_le_bytes());
            central.extend_from_slice(&len.to_le_bytes());
            central.extend_from_slice(&(name_b.len() as u16).to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u32.to_le_bytes());
            central.extend_from_slice(&offset.to_le_bytes());
            central.extend_from_slice(name_b);
        }
        let cd_offset = out.len() as u32;
        let cd_size = central.len() as u32;
        let count = files.len() as u16;
        out.extend_from_slice(&central);
        out.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        std::fs::write(path, out).expect("write duplicate zip");
    }

    #[test]
    fn duplicate_term_bank_entries_in_zip_are_imported_once() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = dir.path().join("dicts.db");
        let zip = dir.path().join("dup.zip");

        write_stored_zip_allowing_duplicates(
            &zip,
            &[
                (
                    "index.json",
                    json_bytes(&json!({ "title": "DupDict", "revision": "1", "format": 3 })),
                ),
                (
                    "term_bank_1.json",
                    json_bytes(&json!([["猫", "ねこ", "", "", 10, ["cat"], 1, ""]])),
                ),
                (
                    "term_bank_1.json",
                    json_bytes(&json!([["犬", "いぬ", "", "", 10, ["dog"], 2, ""]])),
                ),
            ],
        );

        let summary = import_yomitan_zip(&db, &zip).expect("import dup zip");
        assert_eq!(summary.entry_count, 1);
    }
}
