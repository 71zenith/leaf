use std::fs::File;
use std::io::Read;
use std::path::Path;

use rusqlite::{Connection, OptionalExtension, params};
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

fn ensure_dicts_schema(connection: &Connection) -> std::result::Result<(), String> {
    if let Err(e) = connection.busy_timeout(std::time::Duration::from_millis(5000)) {
        tracing::warn!(%e, "dicts.db busy_timeout setup failed");
    }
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
        .map_err(|e| format!("dicts.db schema init failed: {e}"))
}

/// Decompression caps so a zip bomb cannot OOM the import thread.
const MAX_INDEX_BYTES: u64 = 2_000_000;
const MAX_BANK_BYTES: u64 = 512_000_000;
const MAX_TOTAL_BANK_BYTES: u64 = 1_000_000_000;
const MAX_IMPORTED_ROWS: usize = 2_000_000;

/// Read one zip entry up to `cap` bytes, failing when it exceeds it.
fn read_capped_entry<R: Read>(
    entry: R,
    cap: u64,
    label: &str,
) -> std::result::Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    entry
        .take(cap + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("failed reading {label}: {e}"))?;
    if bytes.len() as u64 > cap {
        return Err(format!("{label} exceeds size cap"));
    }
    Ok(bytes)
}

/// Reads one bank JSON, charging its bytes against the cumulative cap.
fn read_bank_json(
    archive: &mut ZipArchive<File>,
    bank_name: &str,
    total_bank_bytes: &mut u64,
) -> std::result::Result<Vec<Value>, String> {
    let entry = archive
        .by_name(bank_name)
        .map_err(|e| format!("failed reading {bank_name}: {e}"))?;
    let bytes = read_capped_entry(entry, MAX_BANK_BYTES, bank_name)?;
    *total_bank_bytes += bytes.len() as u64;
    if *total_bank_bytes > MAX_TOTAL_BANK_BYTES {
        return Err("dictionary banks exceed total size cap".to_owned());
    }
    serde_json::from_slice(&bytes).map_err(|e| format!("invalid JSON in {bank_name}: {e}"))
}

/// Open `dicts.db` for writing with the schema ensured.
fn open_writable_dicts(db_path: &Path) -> std::result::Result<Connection, String> {
    let connection =
        Connection::open(db_path).map_err(|e| format!("failed opening dicts.db: {e}"))?;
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

pub fn import_yomitan_zip(
    db_path: &Path,
    zip_path: &Path,
) -> std::result::Result<ImportedDictSummary, String> {
    if let Some(parent) = db_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create dicts.db parent dir: {e}"))?;
    }

    let file = File::open(zip_path)
        .map_err(|e| format!("failed to open archive {}: {e}", zip_path.display()))?;
    let mut archive = ZipArchive::new(file)
        .map_err(|e| format!("invalid zip archive {}: {e}", zip_path.display()))?;

    let index: YomitanIndex = {
        let index_entry = archive
            .by_name("index.json")
            .map_err(|_| "archive missing index.json (not a Yomitan v3 dictionary)".to_owned())?;
        let bytes = read_capped_entry(index_entry, MAX_INDEX_BYTES, "index.json")?;
        serde_json::from_slice(&bytes).map_err(|e| format!("invalid index.json: {e}"))?
    };

    let fmt = index.format.or(index.version).unwrap_or(0);
    if fmt != 3 {
        return Err(format!(
            "unsupported Yomitan format {fmt} in \"{}\" (expected v3)",
            index.title
        ));
    }
    let title = index.title.trim().to_owned();
    if title.is_empty() {
        return Err("Yomitan index.json has empty title".to_owned());
    }

    let mut term_bank_names: Vec<String> = Vec::new();
    let mut meta_bank_names: Vec<String> = Vec::new();
    for name in archive.file_names().flatten() {
        let name = name.into_owned();
        if name.starts_with("term_bank_") && name.ends_with(".json") {
            term_bank_names.push(name);
        } else if name.starts_with("term_meta_bank_") && name.ends_with(".json") {
            meta_bank_names.push(name);
        }
    }
    term_bank_names.sort_by(|a, b| natord::compare(a, b));
    meta_bank_names.sort_by(|a, b| natord::compare(a, b));

    tracing::info!(
        zip = %zip_path.display(),
        title = %title,
        revision = %index.revision,
        term_banks = term_bank_names.len(),
        meta_banks = meta_bank_names.len(),
        "starting Yomitan dictionary import"
    );

    let mut connection = open_writable_dicts(db_path)?;

    let transaction = connection
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|e| format!("failed to begin dicts.db transaction: {e}"))?;

    let (preserved_priority, preserved_enabled): (i64, i64) = transaction
        .query_row(
            "SELECT priority, enabled FROM dictionaries WHERE title = ?1",
            params![&title],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(|e| format!("priority query failed: {e}"))?
        .unwrap_or((100, 1));

    transaction
        .execute("DELETE FROM dictionaries WHERE title = ?1", params![&title])
        .map_err(|e| format!("failed replacing prior dictionary: {e}"))?;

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
    .map_err(|e| format!("failed inserting dictionary row: {e}"))?;
    let dict_id = transaction.last_insert_rowid();

    let mut entry_count = 0usize;
    let mut total_bank_bytes: u64 = 0;
    {
        let mut term_statement = transaction
            .prepare_cached(
                "INSERT INTO terms
                 (dict_id, expression, expression_norm, reading, definition_tags, rules, score, glossary_text, sequence, term_tags)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            )
            .map_err(|e| format!("prepare terms failed: {e}"))?;

        for bank_name in &term_bank_names {
            let rows = read_bank_json(&mut archive, bank_name, &mut total_bank_bytes)?;
            if entry_count + rows.len() > MAX_IMPORTED_ROWS {
                return Err("dictionary exceeds cumulative row cap".to_owned());
            }
            for row in rows {
                let Some(arr) = row.as_array() else {
                    continue;
                };
                if arr.len() < 6 {
                    continue;
                }
                let expr = value_as_str(arr.first());
                let expr_norm = normalize_expression(&expr);
                if expr_norm.is_empty() {
                    continue;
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
                    .map_err(|e| format!("term insert failed: {e}"))?;
                entry_count += 1;
            }
        }
    }

    let mut meta_count = 0usize;
    {
        let mut meta_statement = transaction
            .prepare_cached(
                "INSERT INTO term_meta (dict_id, expression_norm, mode, display_value, numeric_rank)
                 VALUES (?1, ?2, 'freq', ?3, ?4)",
            )
            .map_err(|e| format!("prepare term_meta failed: {e}"))?;

        for bank_name in &meta_bank_names {
            let rows = read_bank_json(&mut archive, bank_name, &mut total_bank_bytes)?;
            if meta_count + rows.len() > MAX_IMPORTED_ROWS {
                return Err("dictionary meta banks exceed cumulative row cap".to_owned());
            }
            for row in rows {
                let Some(arr) = row.as_array() else {
                    continue;
                };
                if arr.len() < 3 {
                    continue;
                }
                if arr.get(1).and_then(Value::as_str) != Some("freq") {
                    continue;
                }
                let expr_norm = normalize_expression(&value_as_str(arr.first()));
                if expr_norm.is_empty() {
                    continue;
                }
                if let Some((display_value, rank)) = arr.get(2).and_then(extract_freq_meta) {
                    meta_statement
                        .execute(params![dict_id, expr_norm, display_value, rank])
                        .map_err(|e| format!("term_meta insert failed: {e}"))?;
                    meta_count += 1;
                }
            }
        }
    }

    if entry_count == 0 && meta_count == 0 {
        // Fail so the transaction rolls back, keeping any same-title dictionary intact.
        tracing::warn!(
            title = %title,
            zip = %zip_path.display(),
            "rolling back empty Yomitan dictionary import"
        );
        return Err(format!(
            "no term or metadata entries imported from \"{title}\" (no matching banks or all rows malformed)"
        ));
    }

    transaction
        .execute(
            "UPDATE dictionaries SET entry_count = ?1 WHERE id = ?2",
            params![entry_count as i64, dict_id],
        )
        .map_err(|e| format!("failed updating entry_count: {e}"))?;

    transaction.commit().map_err(|e| {
        tracing::warn!(title = %title, %e, "dicts.db commit failed");
        format!("dicts.db commit failed: {e}")
    })?;

    tracing::info!(
        title = %title,
        revision = %index.revision,
        entry_count,
        meta_count,
        "committed Yomitan dictionary import"
    );

    Ok(ImportedDictSummary {
        title,
        revision: index.revision,
        entry_count,
        meta_count,
    })
}

pub fn import_yomitan_path(
    db_path: &Path,
    path: &Path,
) -> Vec<std::result::Result<ImportedDictSummary, String>> {
    if path.is_dir() {
        let rd = match std::fs::read_dir(path) {
            Ok(rd) => rd,
            Err(e) => {
                tracing::warn!(path = %path.display(), %e, "cannot read dictionary directory");
                return vec![Err(format!("cannot read directory {}", path.display()))];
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
            return vec![Err(format!("no .zip files found in {}", path.display()))];
        }
        zips.into_iter()
            .map(|z| import_yomitan_zip(db_path, &z))
            .collect()
    } else {
        vec![import_yomitan_zip(db_path, path)]
    }
}

pub fn list_dictionaries(db_path: &Path) -> std::result::Result<Vec<DictMetadata>, String> {
    if !db_path.exists() {
        return Ok(Vec::new());
    }
    let connection = Connection::open_with_flags(
        db_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("failed opening dicts.db: {e}"))?;
    if let Err(e) = connection.busy_timeout(std::time::Duration::from_millis(5000)) {
        tracing::warn!(path = %db_path.display(), %e, "dicts.db busy_timeout setup failed");
    }
    let mut statement = connection
        .prepare(
            "SELECT id, title, revision, format, priority, enabled, entry_count
             FROM dictionaries
             ORDER BY priority ASC, id ASC",
        )
        .map_err(|e| format!("query dictionaries failed: {e}"))?;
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
        .map_err(|e| format!("map dictionaries failed: {e}"))?;
    let mut out = Vec::new();
    for row in rows {
        match row {
            Ok(meta) => out.push(meta),
            Err(e) => {
                tracing::warn!(path = %db_path.display(), %e, "failed to decode dictionary row")
            }
        }
    }
    Ok(out)
}

pub fn toggle_dictionary(db_path: &Path, title: &str) -> std::result::Result<bool, String> {
    if !db_path.exists() {
        return Err("No dictionaries installed".to_owned());
    }
    let connection = open_writable_dicts(db_path)?;
    let cur: Option<i64> = connection
        .query_row(
            "SELECT enabled FROM dictionaries WHERE title = ?1",
            params![title],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| format!("lookup dictionary failed: {e}"))?;
    let Some(cur_val) = cur else {
        return Err(format!("Dictionary \"{title}\" not found"));
    };
    let next = if cur_val == 0 { 1 } else { 0 };
    connection
        .execute(
            "UPDATE dictionaries SET enabled = ?1 WHERE title = ?2",
            params![next, title],
        )
        .map_err(|e| format!("toggle failed: {e}"))?;
    Ok(next != 0)
}

pub fn remove_dictionary(db_path: &Path, title: &str) -> std::result::Result<(), String> {
    if !db_path.exists() {
        return Err("No dictionaries installed".to_owned());
    }
    let connection = open_writable_dicts(db_path)?;
    let changed = connection
        .execute("DELETE FROM dictionaries WHERE title = ?1", params![title])
        .map_err(|e| format!("remove failed: {e}"))?;
    if changed == 0 {
        return Err(format!("Dictionary \"{title}\" not found"));
    }
    Ok(())
}

pub fn set_dictionary_priority(
    db_path: &Path,
    title: &str,
    priority: i64,
) -> std::result::Result<(), String> {
    if !db_path.exists() {
        return Err("No dictionaries installed".to_owned());
    }
    let connection = open_writable_dicts(db_path)?;
    let changed = connection
        .execute(
            "UPDATE dictionaries SET priority = ?1 WHERE title = ?2",
            params![priority, title],
        )
        .map_err(|e| format!("priority update failed: {e}"))?;
    if changed == 0 {
        return Err(format!("Dictionary \"{title}\" not found"));
    }
    Ok(())
}
