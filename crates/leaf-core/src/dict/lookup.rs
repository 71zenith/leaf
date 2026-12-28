use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;
use std::path::Path;

use rusqlite::{Connection, OpenFlags};

use crate::dict::deinflect::deinflect_word;
use crate::dict::import::normalize_expression;

const MAX_GROUPED_ENTRIES: usize = 15;

#[derive(Debug, Clone)]
pub struct ScanWindow {
    pub text: String,
    pub target_char_idx: usize,
}

#[derive(Debug, Clone)]
pub struct DictDefinitionBlock {
    pub dict_title: String,
    pub definition_tags: String,
    pub glossary_text: String,
}

#[derive(Debug, Clone)]
pub struct GroupedEntry {
    pub expression: String,
    pub expression_norm: String,
    pub reading: String,
    pub matched_surface: String,
    pub matched_char_ranges: Vec<Range<usize>>,
    pub inflection_reason: Option<String>,
    pub freq_badge: Option<String>,
    pub definitions_by_dict: Vec<DictDefinitionBlock>,
}

#[derive(Debug, Clone)]
pub struct LookupResult {
    pub matched_char_ranges: Vec<Range<usize>>,
    pub entries: Vec<GroupedEntry>,
}

#[derive(Debug, Clone)]
struct ScanToken {
    norm: String,
    surface: String,
    ranges: Vec<Range<usize>>,
}

#[derive(Debug, Clone)]
struct CandidateQuery {
    expr_norm: String,
    word_count: usize,
    is_exact: bool,
    surface: String,
    reason: Option<String>,
    ranges: Vec<Range<usize>>,
}

fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || matches!(ch, '\'' | '’' | '-')
}

/// `?1, ?2, ...` list for a rusqlite `IN (...)` clause of `count` params.
fn in_placeholders(count: usize) -> String {
    (1..=count)
        .map(|i| format!("?{i}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Deinflected one/two-word variants as non-exact candidates (head only).
fn push_deinflected_candidates(
    candidates: &mut Vec<CandidateQuery>,
    head_norm: &str,
    tail_norm: Option<&str>,
    surface: &str,
    ranges: &[Range<usize>],
) {
    for (lemma, reason) in deinflect_word(head_norm) {
        let (expr_norm, word_count) = match tail_norm {
            Some(tail) => (format!("{lemma} {tail}"), 2),
            None => (lemma, 1),
        };
        candidates.push(CandidateQuery {
            expr_norm,
            word_count,
            is_exact: false,
            surface: surface.to_owned(),
            reason: Some(format!("{reason} (\"{surface}\")")),
            ranges: ranges.to_vec(),
        });
    }
}

fn strip_outer_punct(s: &str) -> &str {
    s.trim_matches(|c: char| !c.is_alphanumeric())
}

fn is_cjk_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{3005}'
            | '\u{3040}'..='\u{309F}'
            | '\u{30A0}'..='\u{30FF}'
            | '\u{3400}'..='\u{4DBF}'
            | '\u{4E00}'..='\u{9FFF}'
            | '\u{AC00}'..='\u{D7AF}'
            | '\u{F900}'..='\u{FAFF}'
            | '\u{20000}'..='\u{2CEAF}'
    )
}

fn extract_raw_word_span(chars: &[char], idx: usize) -> Option<(usize, usize)> {
    if idx >= chars.len() || !is_word_char(chars[idx]) {
        return None;
    }
    if is_cjk_char(chars[idx]) {
        return Some((idx, idx + 1));
    }
    let mut s = idx;
    while s > 0 && is_word_char(chars[s - 1]) && !is_cjk_char(chars[s - 1]) {
        s -= 1;
    }
    let mut e = idx + 1;
    while e < chars.len() && is_word_char(chars[e]) && !is_cjk_char(chars[e]) {
        e += 1;
    }
    Some((s, e))
}

fn skip_single_linebreak_spaces(chars: &[char], mut idx: usize) -> Option<usize> {
    if idx < chars.len() && chars[idx] == '\r' {
        idx += 1;
    }
    if idx >= chars.len() || chars[idx] != '\n' {
        return None;
    }
    idx += 1;
    while idx < chars.len() && matches!(chars[idx], ' ' | '\t') {
        idx += 1;
    }
    Some(idx)
}

fn prev_linebreak_skip_spaces(chars: &[char], mut idx: usize) -> Option<usize> {
    while idx > 0 && matches!(chars[idx - 1], ' ' | '\t') {
        idx -= 1;
    }
    if idx == 0 || chars[idx - 1] != '\n' {
        return None;
    }
    idx -= 1;
    if idx > 0 && chars[idx - 1] == '\r' {
        idx -= 1;
    }
    Some(idx)
}

/// One scan token from joined text plus source ranges; `None` if nothing alphanumeric remains.
fn make_scan_token(
    joined: &str,
    ranges: impl IntoIterator<Item = Range<usize>>,
) -> Option<ScanToken> {
    let clean = strip_outer_punct(joined);
    if clean.is_empty() {
        return None;
    }
    Some(ScanToken {
        norm: normalize_expression(clean),
        surface: clean.to_owned(),
        ranges: ranges.into_iter().collect(),
    })
}

fn build_scan_tokens(
    window: &ScanWindow,
    max_words: usize,
) -> Option<(Vec<ScanToken>, Range<usize>)> {
    let chars: Vec<char> = window.text.chars().collect();
    let (raw_s, raw_e) = extract_raw_word_span(&chars, window.target_char_idx)?;
    let hovered_span = raw_s..raw_e;

    // Rejoin a word hyphenated across the previous line break ("impos-\nsible").
    let first_token = if let Some(line_break_pos) = prev_linebreak_skip_spaces(&chars, raw_s)
        && line_break_pos > 0
        && chars[line_break_pos - 1] == '-'
        && let Some((prev_s, prev_e)) = extract_raw_word_span(&chars, line_break_pos - 1)
    {
        let left_raw: String = chars[prev_s..prev_e].iter().collect();
        let right_raw: String = chars[raw_s..raw_e].iter().collect();
        let stitched = format!("{}{}", left_raw.trim_end_matches('-'), right_raw);
        Some((
            make_scan_token(&stitched, [prev_s..prev_e, raw_s..raw_e])?,
            raw_e,
        ))
    } else {
        let raw_word: String = chars[raw_s..raw_e].iter().collect();
        if raw_word.ends_with('-')
            && let Some(next_line_start) = skip_single_linebreak_spaces(&chars, raw_e)
            && let Some((next_s, next_e)) = extract_raw_word_span(&chars, next_line_start)
        {
            let right_raw: String = chars[next_s..next_e].iter().collect();
            let stitched = format!("{}{}", raw_word.trim_end_matches('-'), right_raw);
            Some((
                make_scan_token(&stitched, [raw_s..raw_e, next_s..next_e])?,
                next_e,
            ))
        } else {
            Some((
                make_scan_token(&raw_word, std::iter::once(raw_s..raw_e))?,
                raw_e,
            ))
        }
    };

    let (first, mut cursor) = first_token?;
    let token_limit = if first.surface.chars().next().is_some_and(is_cjk_char) {
        max_words.max(8)
    } else {
        max_words
    };
    let mut tokens = vec![first];

    while tokens.len() < token_limit && cursor < chars.len() {
        let mut crossed_sentence_stop = false;
        while cursor < chars.len() && !is_word_char(chars[cursor]) {
            if matches!(
                chars[cursor],
                '.' | '!'
                    | '?'
                    | ';'
                    | '\r'
                    | '\n'
                    | '。'
                    | '！'
                    | '？'
                    | '；'
                    | '、'
                    | '「'
                    | '」'
            ) {
                crossed_sentence_stop = true;
                break;
            }
            cursor += 1;
        }
        if crossed_sentence_stop || cursor >= chars.len() {
            break;
        }
        let Some((word_start, word_end)) = extract_raw_word_span(&chars, cursor) else {
            break;
        };
        let raw_word: String = chars[word_start..word_end].iter().collect();
        if raw_word.ends_with('-')
            && let Some(next_start) = skip_single_linebreak_spaces(&chars, word_end)
            && let Some((next_span_start, next_span_end)) =
                extract_raw_word_span(&chars, next_start)
        {
            let right_word: String = chars[next_span_start..next_span_end].iter().collect();
            let stitched = format!("{}{}", raw_word.trim_end_matches('-'), right_word);
            if let Some(token) = make_scan_token(
                &stitched,
                [word_start..word_end, next_span_start..next_span_end],
            ) {
                tokens.push(token);
            }
            cursor = next_span_end;
        } else {
            if let Some(token) = make_scan_token(&raw_word, std::iter::once(word_start..word_end)) {
                tokens.push(token);
            }
            cursor = word_end;
        }
    }

    Some((tokens, hovered_span))
}

fn build_candidates(tokens: &[ScanToken], max_words: usize) -> Vec<CandidateQuery> {
    let mut candidates = Vec::new();
    let is_cjk = tokens
        .first()
        .and_then(|t| t.surface.chars().next())
        .is_some_and(is_cjk_char);
    let sep = if is_cjk { "" } else { " " };
    let max_k = if is_cjk {
        tokens.len().min(max_words.max(8))
    } else {
        tokens.len().min(max_words)
    };
    for k in (1..=max_k).rev() {
        let slice = &tokens[..k];
        let expr_norm = slice
            .iter()
            .map(|t| t.norm.as_str())
            .collect::<Vec<_>>()
            .join(sep);
        let surface = slice
            .iter()
            .map(|t| t.surface.as_str())
            .collect::<Vec<_>>()
            .join(sep);
        let ranges: Vec<Range<usize>> = slice
            .iter()
            .flat_map(|t| t.ranges.iter().cloned())
            .collect();
        candidates.push(CandidateQuery {
            expr_norm,
            word_count: k,
            is_exact: true,
            surface: surface.clone(),
            reason: None,
            ranges: ranges.clone(),
        });

        if k == 2 {
            push_deinflected_candidates(
                &mut candidates,
                &slice[0].norm,
                Some(&slice[1].norm),
                &surface,
                &ranges,
            );
        } else if k == 1 {
            push_deinflected_candidates(&mut candidates, &slice[0].norm, None, &surface, &ranges);
        }
    }
    candidates
}

pub struct DictReader {
    connection: Connection,
}

impl DictReader {
    pub fn open_readonly(db_path: &Path) -> Option<Self> {
        if !db_path.exists() {
            return None;
        }
        let connection = Connection::open_with_flags(
            db_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(
            |e| tracing::warn!(path = %db_path.display(), %e, "failed to open dicts.db read-only"),
        )
        .ok()?;
        crate::store::schema::set_busy_timeout(&connection, "dicts.db");
        let has_enabled: bool = connection
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM dictionaries WHERE enabled = 1 LIMIT 1)",
                [],
                |row| row.get(0),
            )
            .unwrap_or(false);
        if !has_enabled {
            tracing::debug!(path = %db_path.display(), "dicts.db has no enabled dictionaries");
            return None;
        }
        Some(Self { connection })
    }

    pub fn lookup_scan(
        &self,
        window: &ScanWindow,
        max_phrase_words: usize,
    ) -> Option<LookupResult> {
        let (tokens, _hovered_span) = build_scan_tokens(window, max_phrase_words.clamp(1, 8))?;
        let candidates = build_candidates(&tokens, max_phrase_words.clamp(1, 8));
        self.query_candidates(&candidates)
    }

    pub fn lookup_term(&self, term: &str) -> Option<LookupResult> {
        let trimmed = strip_outer_punct(term.trim());
        if trimmed.is_empty() {
            return None;
        }
        let norm = normalize_expression(trimmed);
        let words: Vec<&str> = norm.split_whitespace().collect();
        let wc = words.len().max(1);
        let mut candidates = vec![CandidateQuery {
            expr_norm: words.join(" "),
            word_count: wc,
            is_exact: true,
            surface: trimmed.to_owned(),
            reason: None,
            ranges: Vec::new(),
        }];
        if wc == 1 {
            push_deinflected_candidates(&mut candidates, words[0], None, trimmed, &[]);
        } else if wc == 2 {
            push_deinflected_candidates(&mut candidates, words[0], Some(words[1]), trimmed, &[]);
        }
        self.query_candidates(&candidates)
    }

    fn query_candidates(&self, candidates: &[CandidateQuery]) -> Option<LookupResult> {
        if candidates.is_empty() {
            return None;
        }

        let mut best_cand: HashMap<String, &CandidateQuery> = HashMap::new();
        for c in candidates {
            best_cand
                .entry(c.expr_norm.clone())
                .and_modify(|prev| {
                    if (c.word_count, c.is_exact) > (prev.word_count, prev.is_exact) {
                        *prev = c;
                    }
                })
                .or_insert(c);
        }

        let unique_norms: Vec<String> = best_cand.keys().cloned().collect();
        let placeholders = in_placeholders(unique_norms.len());

        let sql = format!(
            "SELECT d.title, d.priority, t.expression, t.expression_norm, t.reading, t.definition_tags, t.score, t.glossary_text
             FROM terms t
             JOIN dictionaries d ON t.dict_id = d.id
             WHERE d.enabled = 1 AND t.expression_norm IN ({placeholders})"
        );
        let mut statement = self
            .connection
            .prepare(&sql)
            .map_err(|e| tracing::warn!(%e, "dicts.db term lookup prepare failed"))
            .ok()?;
        let params = rusqlite::params_from_iter(unique_norms.iter());
        #[derive(Clone)]
        struct RawRow {
            dict_title: String,
            priority: i64,
            expression: String,
            expr_norm: String,
            reading: String,
            def_tags: String,
            score: i64,
            glossary_text: String,
            word_count: usize,
            is_exact: bool,
        }

        let mut matched_rows: Vec<RawRow> = Vec::new();
        let iter = statement
            .query_map(params, |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, i64>(6)?,
                    row.get::<_, String>(7)?,
                ))
            })
            .map_err(|e| tracing::warn!(%e, "dicts.db term lookup query failed"))
            .ok()?;

        for item in crate::store::schema::collect_rows(iter, "dicts.terms") {
            let Some(cand) = best_cand.get(&item.3) else {
                continue;
            };
            matched_rows.push(RawRow {
                dict_title: item.0,
                priority: item.1,
                expression: item.2,
                expr_norm: item.3,
                reading: item.4,
                def_tags: item.5,
                score: item.6,
                glossary_text: item.7,
                word_count: cand.word_count,
                is_exact: cand.is_exact,
            });
        }

        if matched_rows.is_empty() {
            return None;
        }

        let mut matched_norms: Vec<String> = Vec::new();
        let mut seen_norm: HashSet<&str> = HashSet::new();
        for r in &matched_rows {
            if seen_norm.insert(&r.expr_norm) {
                matched_norms.push(r.expr_norm.clone());
            }
        }
        let mut freq_map: HashMap<String, (Option<i64>, String)> = HashMap::new();
        if !matched_norms.is_empty() {
            let freq_placeholders = in_placeholders(matched_norms.len());
            let freq_sql = format!(
                "SELECT m.expression_norm, m.display_value, m.numeric_rank
                 FROM term_meta m
                 JOIN dictionaries d ON m.dict_id = d.id
                 WHERE d.enabled = 1 AND m.mode = 'freq' AND m.expression_norm IN ({freq_placeholders})"
            );
            match self.connection.prepare(&freq_sql) {
                Ok(mut fstmt) => {
                    let fparams = rusqlite::params_from_iter(matched_norms.iter());
                    match fstmt.query_map(fparams, |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, Option<i64>>(2)?,
                        ))
                    }) {
                        Ok(frows) => {
                            for (expression_norm, display_value, rank) in
                                crate::store::schema::collect_rows(frows, "dicts.term_meta")
                            {
                                freq_map
                                    .entry(expression_norm)
                                    .and_modify(|prev| {
                                        let better = match (prev.0, rank) {
                                            (Some(a), Some(b)) => b < a,
                                            (None, Some(_)) => true,
                                            _ => false,
                                        };
                                        if better {
                                            *prev = (rank, display_value.clone());
                                        }
                                    })
                                    .or_insert((rank, display_value));
                            }
                        }
                        Err(e) => tracing::warn!(%e, "dicts.db term_meta query failed"),
                    }
                }
                Err(e) => tracing::warn!(%e, "dicts.db term_meta prepare failed"),
            }
        }

        // Longer and exact matches first, then dictionary priority, then score.
        matched_rows.sort_by(|a, b| {
            b.word_count
                .cmp(&a.word_count)
                .then_with(|| b.is_exact.cmp(&a.is_exact))
                .then_with(|| a.priority.cmp(&b.priority))
                .then_with(|| b.score.cmp(&a.score))
        });

        let mut order: Vec<String> = Vec::new();
        let mut by_norm: HashMap<String, Vec<RawRow>> = HashMap::new();
        for r in matched_rows {
            if !by_norm.contains_key(&r.expr_norm) {
                if order.len() >= MAX_GROUPED_ENTRIES {
                    continue;
                }
                order.push(r.expr_norm.clone());
            }
            by_norm.entry(r.expr_norm.clone()).or_default().push(r);
        }

        let mut entries = Vec::with_capacity(order.len());
        for norm_key in order {
            let Some(rows) = by_norm.remove(&norm_key) else {
                continue;
            };
            let expr_owned = rows[0].expression.clone();
            let reading = rows
                .iter()
                .map(|r| r.reading.trim())
                .find(|r| !r.is_empty() && !r.eq_ignore_ascii_case(&expr_owned))
                .unwrap_or("")
                .to_owned();
            let cand = best_cand[&norm_key];
            let freq_badge = freq_map
                .get(&norm_key)
                .map(|(_, display_value)| display_value.clone());

            let mut defs_by_dict: BTreeMap<(i64, String), DictDefinitionBlock> = BTreeMap::new();
            for r in rows {
                let dkey = (r.priority, r.dict_title.clone());
                defs_by_dict
                    .entry(dkey)
                    .and_modify(|block| {
                        if !r.glossary_text.is_empty() {
                            if !block.glossary_text.is_empty() {
                                block.glossary_text.push('\n');
                            }
                            block.glossary_text.push_str(&r.glossary_text);
                        }
                        if !r.def_tags.is_empty()
                            && !block
                                .definition_tags
                                .split(" · ")
                                .any(|tag| tag == r.def_tags)
                        {
                            if !block.definition_tags.is_empty() {
                                block.definition_tags.push_str(" · ");
                            }
                            block.definition_tags.push_str(&r.def_tags);
                        }
                    })
                    .or_insert_with(|| DictDefinitionBlock {
                        dict_title: r.dict_title,
                        definition_tags: r.def_tags,
                        glossary_text: r.glossary_text,
                    });
            }

            entries.push(GroupedEntry {
                expression: expr_owned,
                expression_norm: norm_key,
                reading,
                matched_surface: cand.surface.clone(),
                matched_char_ranges: cand.ranges.clone(),
                inflection_reason: cand.reason.clone(),
                freq_badge,
                definitions_by_dict: defs_by_dict.into_values().collect(),
            });
        }

        let top_ranges = entries
            .first()
            .map(|e| e.matched_char_ranges.clone())
            .unwrap_or_default();
        tracing::trace!(
            candidates = candidates.len(),
            entries = entries.len(),
            "dictionary lookup completed"
        );
        Some(LookupResult {
            matched_char_ranges: top_ranges,
            entries,
        })
    }
}

pub fn word_span_at_char(text: &str, target_char_idx: usize) -> Option<Range<usize>> {
    let chars: Vec<char> = text.chars().collect();
    let (s, e) = extract_raw_word_span(&chars, target_char_idx)?;
    Some(s..e)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dict::import::{import_yomitan_zip, set_dictionary_priority, toggle_dictionary};
    use serde_json::{Value, json};
    use std::fs::File;
    use std::io::Write;
    use zip::ZipWriter;
    use zip::write::SimpleFileOptions;

    fn write_yomitan_zip(path: &Path, title: &str, terms: &Value, metas: Option<&Value>) {
        let file = File::create(path).expect("create zip");
        let mut writer = ZipWriter::new(file);
        let opts = SimpleFileOptions::default();

        let index = json!({
            "title": title,
            "revision": "1",
            "format": 3
        });
        writer.start_file("index.json", opts).expect("start index");
        writer
            .write_all(&serde_json::to_vec(&index).expect("ser index"))
            .expect("write index");

        writer
            .start_file("term_bank_1.json", opts)
            .expect("start term bank");
        writer
            .write_all(&serde_json::to_vec(terms).expect("ser terms"))
            .expect("write terms");

        if let Some(meta_val) = metas {
            writer
                .start_file("term_meta_bank_1.json", opts)
                .expect("start meta bank");
            writer
                .write_all(&serde_json::to_vec(meta_val).expect("ser meta"))
                .expect("write meta");
        }

        writer.finish().expect("finish zip");
    }

    #[test]
    fn open_readonly_returns_none_for_missing_empty_and_disabled_dbs() {
        let dir = tempfile::tempdir().expect("tempdir");

        // Missing file.
        let missing = dir.path().join("nope.db");
        assert!(DictReader::open_readonly(&missing).is_none());

        // Empty schema DB (0 rows).
        let empty = dir.path().join("empty.db");
        {
            let conn = Connection::open(&empty).expect("create empty db");
            conn.execute_batch(
                "CREATE TABLE dictionaries (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    title TEXT NOT NULL UNIQUE,
                    revision TEXT NOT NULL,
                    format INTEGER NOT NULL,
                    priority INTEGER NOT NULL DEFAULT 100,
                    enabled INTEGER NOT NULL DEFAULT 1,
                    entry_count INTEGER NOT NULL DEFAULT 0,
                    imported_at INTEGER NOT NULL
                );",
            )
            .expect("create schema");
        }
        assert!(DictReader::open_readonly(&empty).is_none());

        // DB with only disabled dictionaries.
        let disabled_db = dir.path().join("disabled.db");
        let zip = dir.path().join("d.zip");
        write_yomitan_zip(
            &zip,
            "OnlyDict",
            &json!([["cat", "", "n", "", 0, ["feline"], 1, ""]]),
            None,
        );
        import_yomitan_zip(&disabled_db, &zip).expect("import dict");
        assert!(DictReader::open_readonly(&disabled_db).is_some());
        toggle_dictionary(&disabled_db, "OnlyDict").expect("disable dict");
        assert!(DictReader::open_readonly(&disabled_db).is_none());
    }

    #[test]
    fn lookup_term_exact_normalized_deinflected_punct_and_miss() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = dir.path().join("dicts.db");
        let zip = dir.path().join("main.zip");
        write_yomitan_zip(
            &zip,
            "Main",
            &json!([
                ["run", "rʌn", "v", "", 10, ["Move swiftly."], 1, ""],
                ["cat", "", "n", "", 5, ["Feline."], 2, ""],
                ["don't", "", "contr", "", 1, ["Do not."], 3, ""]
            ]),
            None,
        );
        import_yomitan_zip(&db, &zip).expect("import");
        let reader = DictReader::open_readonly(&db).expect("open reader");

        // Exact match.
        let exact = reader.lookup_term("run").expect("exact run");
        assert_eq!(exact.entries[0].expression, "run");
        assert_eq!(exact.entries[0].reading, "rʌn");
        assert!(exact.entries[0].inflection_reason.is_none());

        // Case + curly apostrophe normalization.
        let norm = reader.lookup_term("  DON’T  ").expect("normalized don't");
        assert_eq!(norm.entries[0].expression, "don't");

        // Outer punctuation stripped.
        let punct = reader.lookup_term("(\"cat!\")").expect("punct cat");
        assert_eq!(punct.entries[0].expression, "cat");

        // Deinflected gerund.
        let gerund = reader.lookup_term("running").expect("deinflected running");
        assert_eq!(gerund.entries[0].expression, "run");
        let reason = gerund.entries[0]
            .inflection_reason
            .as_deref()
            .expect("inflection reason");
        assert!(
            reason.contains("gerund/-ing"),
            "unexpected reason: {reason}"
        );
        assert!(reason.contains("running"), "unexpected reason: {reason}");

        // Deinflected irregular past tense.
        let past = reader.lookup_term("ran").expect("deinflected ran");
        assert_eq!(past.entries[0].expression, "run");
        assert!(
            past.entries[0]
                .inflection_reason
                .as_deref()
                .is_some_and(|r| r.contains("past"))
        );

        // Empty, punctuation-only, and unknown terms.
        assert!(reader.lookup_term("   ").is_none());
        assert!(reader.lookup_term("...").is_none());
        assert!(reader.lookup_term("zzzzunknown").is_none());
    }

    #[test]
    fn lookup_scan_prefers_multi_word_phrase_and_stops_at_sentence_boundary() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = dir.path().join("dicts.db");
        let zip = dir.path().join("phrases.zip");
        write_yomitan_zip(
            &zip,
            "Phrases",
            &json!([
                ["turn", "", "v", "", 5, ["Rotate."], 1, ""],
                ["turn on", "", "phr", "", 5, ["Activate."], 2, ""],
                [
                    "impossible",
                    "",
                    "adj",
                    "",
                    5,
                    ["Not able to occur."],
                    3,
                    ""
                ]
            ]),
            None,
        );
        import_yomitan_zip(&db, &zip).expect("import");
        let reader = DictReader::open_readonly(&db).expect("open reader");

        let phrase_res = reader
            .lookup_scan(
                &ScanWindow {
                    text: "turn on the light".to_owned(),
                    target_char_idx: 1,
                },
                4,
            )
            .expect("phrase lookup");
        assert_eq!(phrase_res.entries[0].expression, "turn on");
        assert_eq!(phrase_res.matched_char_ranges, vec![0..4, 5..7]);

        // Sentence stop prevents crossing '.' to form "turn on".
        let boundary_res = reader
            .lookup_scan(
                &ScanWindow {
                    text: "turn. on".to_owned(),
                    target_char_idx: 0,
                },
                4,
            )
            .expect("boundary lookup");
        assert_eq!(boundary_res.entries.len(), 1);
        assert_eq!(boundary_res.entries[0].expression, "turn");

        // Hyphenated linebreak rejoining from both halves.
        let hyph_text = "impos-\nsible world";
        let first_half = reader
            .lookup_scan(
                &ScanWindow {
                    text: hyph_text.to_owned(),
                    target_char_idx: 0,
                },
                2,
            )
            .expect("hyphen first half");
        assert_eq!(first_half.entries[0].expression, "impossible");

        let second_half = reader
            .lookup_scan(
                &ScanWindow {
                    text: hyph_text.to_owned(),
                    target_char_idx: 7,
                },
                2,
            )
            .expect("hyphen second half");
        assert_eq!(second_half.entries[0].expression, "impossible");
    }

    #[test]
    fn dictionary_priority_ordering_and_freq_metadata() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = dir.path().join("dicts.db");
        let zip_low = dir.path().join("low.zip");
        let zip_high = dir.path().join("high.zip");
        let zip_off = dir.path().join("off.zip");

        write_yomitan_zip(
            &zip_low,
            "LowPrio",
            &json!([["light", "", "n", "", 1, ["Low def."], 1, ""]]),
            Some(&json!([["light", "freq", 500]])),
        );
        write_yomitan_zip(
            &zip_high,
            "HighPrio",
            &json!([["light", "", "n", "", 1, ["High def."], 1, ""]]),
            Some(&json!([["light", "freq", 9000]])),
        );
        write_yomitan_zip(
            &zip_off,
            "DisabledDict",
            &json!([["light", "", "n", "", 1, ["Hidden def."], 1, ""]]),
            Some(&json!([["light", "freq", 1]])),
        );

        import_yomitan_zip(&db, &zip_low).expect("import low");
        import_yomitan_zip(&db, &zip_high).expect("import high");
        import_yomitan_zip(&db, &zip_off).expect("import off");

        set_dictionary_priority(&db, "HighPrio", 10).expect("set high prio");
        set_dictionary_priority(&db, "LowPrio", 200).expect("set low prio");
        toggle_dictionary(&db, "DisabledDict").expect("disable third dict");

        let reader = DictReader::open_readonly(&db).expect("open reader");
        let res = reader.lookup_term("light").expect("lookup light");
        assert_eq!(res.entries.len(), 1);
        let entry = &res.entries[0];

        let titles: Vec<&str> = entry
            .definitions_by_dict
            .iter()
            .map(|d| d.dict_title.as_str())
            .collect();
        assert_eq!(titles, vec!["HighPrio", "LowPrio"]);
        // Lowest numeric rank across enabled dicts wins (DisabledDict's 1 is excluded).
        assert_eq!(entry.freq_badge.as_deref(), Some("500"));
    }

    #[test]
    fn word_span_at_char_handles_words_and_boundaries() {
        assert_eq!(word_span_at_char("hello world", 0), Some(0..5));
        assert_eq!(word_span_at_char("hello world", 5), None);
        assert_eq!(word_span_at_char("hello world", 6), Some(6..11));
        assert_eq!(word_span_at_char("hello world", 99), None);
        assert_eq!(word_span_at_char("東京に行く", 0), Some(0..1));
        assert_eq!(word_span_at_char("東京に行く", 2), Some(2..3));
    }

    #[test]
    fn lookup_scan_handles_unspaced_cjk_prefix_matching() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("dicts.db");
        let zip = dir.path().join("jp.zip");
        write_yomitan_zip(
            &zip,
            "JMdict",
            &json!([
                ["東京", "とうきょう", "n", "", 0, ["Tokyo"], 1, ""],
                ["東", "ひがし", "n", "", 0, ["east"], 2, ""],
                ["行く", "いく", "v5k-s", "", 0, ["to go"], 3, ""]
            ]),
            None,
        );
        import_yomitan_zip(&db, &zip).unwrap();
        let reader = DictReader::open_readonly(&db).unwrap();

        let res = reader
            .lookup_scan(
                &ScanWindow {
                    text: "東京に行く".to_owned(),
                    target_char_idx: 0,
                },
                4,
            )
            .expect("should match longest CJK prefix");
        assert_eq!(res.entries[0].expression, "東京");

        let verb = reader
            .lookup_scan(
                &ScanWindow {
                    text: "東京に行く".to_owned(),
                    target_char_idx: 3,
                },
                4,
            )
            .expect("should match mid-sentence CJK word");
        assert_eq!(verb.entries[0].expression, "行く");
    }
}
