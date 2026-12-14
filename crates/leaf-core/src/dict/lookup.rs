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

fn strip_outer_punct(s: &str) -> &str {
    s.trim_matches(|c: char| !c.is_alphanumeric())
}

fn extract_raw_word_span(chars: &[char], idx: usize) -> Option<(usize, usize)> {
    if idx >= chars.len() || !is_word_char(chars[idx]) {
        return None;
    }
    let mut s = idx;
    while s > 0 && is_word_char(chars[s - 1]) {
        s -= 1;
    }
    let mut e = idx + 1;
    while e < chars.len() && is_word_char(chars[e]) {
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

fn build_scan_tokens(
    window: &ScanWindow,
    max_words: usize,
) -> Option<(Vec<ScanToken>, Range<usize>)> {
    let chars: Vec<char> = window.text.chars().collect();
    let (raw_s, raw_e) = extract_raw_word_span(&chars, window.target_char_idx)?;
    let hovered_span = raw_s..raw_e;

    // Check if the hovered token continues from a hyphenated previous line ("impos-\nsible").
    let first_token = if let Some(line_break_pos) = prev_linebreak_skip_spaces(&chars, raw_s)
        && line_break_pos > 0
        && chars[line_break_pos - 1] == '-'
        && let Some((prev_s, prev_e)) = extract_raw_word_span(&chars, line_break_pos - 1)
    {
        let left_raw: String = chars[prev_s..prev_e].iter().collect();
        let right_raw: String = chars[raw_s..raw_e].iter().collect();
        let stitched = format!("{}{}", left_raw.trim_end_matches('-'), right_raw);
        let clean = strip_outer_punct(&stitched);
        if clean.is_empty() {
            return None;
        }
        Some((
            ScanToken {
                norm: normalize_expression(clean),
                surface: clean.to_owned(),
                ranges: vec![prev_s..prev_e, raw_s..raw_e],
            },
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
            let clean = strip_outer_punct(&stitched);
            if clean.is_empty() {
                return None;
            }
            Some((
                ScanToken {
                    norm: normalize_expression(clean),
                    surface: clean.to_owned(),
                    ranges: vec![raw_s..raw_e, next_s..next_e],
                },
                next_e,
            ))
        } else {
            let clean = strip_outer_punct(&raw_word);
            if clean.is_empty() {
                return None;
            }
            Some((
                ScanToken {
                    norm: normalize_expression(clean),
                    surface: clean.to_owned(),
                    ranges: std::iter::once(raw_s..raw_e).collect(),
                },
                raw_e,
            ))
        }
    };

    let (first, mut cursor) = first_token?;
    let mut tokens = vec![first];

    while tokens.len() < max_words && cursor < chars.len() {
        let mut crossed_sentence_stop = false;
        while cursor < chars.len() && !is_word_char(chars[cursor]) {
            if matches!(chars[cursor], '.' | '!' | '?' | ';' | '\r' | '\n') {
                crossed_sentence_stop = true;
                break;
            }
            cursor += 1;
        }
        if crossed_sentence_stop || cursor >= chars.len() {
            break;
        }
        let Some((ws, we)) = extract_raw_word_span(&chars, cursor) else {
            break;
        };
        let raw_w: String = chars[ws..we].iter().collect();
        if raw_w.ends_with('-')
            && let Some(next_start) = skip_single_linebreak_spaces(&chars, we)
            && let Some((ns, ne)) = extract_raw_word_span(&chars, next_start)
        {
            let right_w: String = chars[ns..ne].iter().collect();
            let stitched = format!("{}{}", raw_w.trim_end_matches('-'), right_w);
            let clean = strip_outer_punct(&stitched);
            if !clean.is_empty() {
                tokens.push(ScanToken {
                    norm: normalize_expression(clean),
                    surface: clean.to_owned(),
                    ranges: vec![ws..we, ns..ne],
                });
            }
            cursor = ne;
        } else {
            let clean = strip_outer_punct(&raw_w);
            if !clean.is_empty() {
                tokens.push(ScanToken {
                    norm: normalize_expression(clean),
                    surface: clean.to_owned(),
                    ranges: std::iter::once(ws..we).collect(),
                });
            }
            cursor = we;
        }
    }

    Some((tokens, hovered_span))
}

fn build_candidates(tokens: &[ScanToken], max_words: usize) -> Vec<CandidateQuery> {
    let mut cands = Vec::new();
    let max_k = tokens.len().min(max_words);
    for k in (1..=max_k).rev() {
        let slice = &tokens[..k];
        let expr_norm = slice
            .iter()
            .map(|t| t.norm.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        let surface = slice
            .iter()
            .map(|t| t.surface.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        let ranges: Vec<Range<usize>> = slice
            .iter()
            .flat_map(|t| t.ranges.iter().cloned())
            .collect();
        cands.push(CandidateQuery {
            expr_norm,
            word_count: k,
            is_exact: true,
            surface: surface.clone(),
            reason: None,
            ranges: ranges.clone(),
        });

        if k == 2 {
            let head_deinflected = deinflect_word(&slice[0].norm);
            for (lemma, reason) in head_deinflected {
                cands.push(CandidateQuery {
                    expr_norm: format!("{lemma} {}", slice[1].norm),
                    word_count: 2,
                    is_exact: false,
                    surface: surface.clone(),
                    reason: Some(format!("{reason} (\"{surface}\")")),
                    ranges: ranges.clone(),
                });
            }
        } else if k == 1 {
            for (lemma, reason) in deinflect_word(&slice[0].norm) {
                cands.push(CandidateQuery {
                    expr_norm: lemma,
                    word_count: 1,
                    is_exact: false,
                    surface: surface.clone(),
                    reason: Some(format!("{reason} (\"{surface}\")")),
                    ranges: ranges.clone(),
                });
            }
        }
    }
    cands
}

pub struct DictReader {
    conn: Connection,
}

impl DictReader {
    pub fn open_readonly(db_path: &Path) -> Option<Self> {
        if !db_path.exists() {
            return None;
        }
        let conn = Connection::open_with_flags(
            db_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .ok()?;
        Some(Self { conn })
    }

    pub fn lookup_scan(
        &self,
        window: &ScanWindow,
        max_phrase_words: usize,
    ) -> Option<LookupResult> {
        let (tokens, _hovered_span) = build_scan_tokens(window, max_phrase_words.clamp(1, 8))?;
        let cands = build_candidates(&tokens, max_phrase_words.clamp(1, 8));
        self.query_candidates(&cands)
    }

    pub fn lookup_term(&self, term: &str) -> Option<LookupResult> {
        let trimmed = strip_outer_punct(term.trim());
        if trimmed.is_empty() {
            return None;
        }
        let norm = normalize_expression(trimmed);
        let words: Vec<&str> = norm.split_whitespace().collect();
        let wc = words.len().max(1);
        let mut cands = vec![CandidateQuery {
            expr_norm: words.join(" "),
            word_count: wc,
            is_exact: true,
            surface: trimmed.to_owned(),
            reason: None,
            ranges: Vec::new(),
        }];
        if wc == 1 {
            for (lemma, reason) in deinflect_word(words[0]) {
                cands.push(CandidateQuery {
                    expr_norm: lemma,
                    word_count: 1,
                    is_exact: false,
                    surface: trimmed.to_owned(),
                    reason: Some(format!("{reason} (\"{trimmed}\")")),
                    ranges: Vec::new(),
                });
            }
        } else if wc == 2 {
            for (lemma, reason) in deinflect_word(words[0]) {
                cands.push(CandidateQuery {
                    expr_norm: format!("{lemma} {}", words[1]),
                    word_count: 2,
                    is_exact: false,
                    surface: trimmed.to_owned(),
                    reason: Some(format!("{reason} (\"{trimmed}\")")),
                    ranges: Vec::new(),
                });
            }
        }
        self.query_candidates(&cands)
    }

    fn query_candidates(&self, cands: &[CandidateQuery]) -> Option<LookupResult> {
        if cands.is_empty() {
            return None;
        }

        // Best candidate metadata per normalized expression.
        let mut best_cand: HashMap<String, &CandidateQuery> = HashMap::new();
        for c in cands {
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
        let placeholders = (1..=unique_norms.len())
            .map(|i| format!("?{i}"))
            .collect::<Vec<_>>()
            .join(", ");

        let sql = format!(
            "SELECT d.title, d.priority, t.expression, t.expression_norm, t.reading, t.definition_tags, t.score, t.glossary_text
             FROM terms t
             JOIN dictionaries d ON t.dict_id = d.id
             WHERE d.enabled = 1 AND t.expression_norm IN ({placeholders})"
        );
        let mut stmt = self.conn.prepare(&sql).ok()?;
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
        let iter = stmt
            .query_map(params, |row| {
                let dict_title: String = row.get(0)?;
                let priority: i64 = row.get(1)?;
                let expression: String = row.get(2)?;
                let expr_norm: String = row.get(3)?;
                let reading: String = row.get(4)?;
                let def_tags: String = row.get(5)?;
                let score: i64 = row.get(6)?;
                let glossary_text: String = row.get(7)?;
                Ok((
                    dict_title,
                    priority,
                    expression,
                    expr_norm,
                    reading,
                    def_tags,
                    score,
                    glossary_text,
                ))
            })
            .ok()?;

        for item in iter.flatten() {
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

        // Fetch frequency metadata strictly for matched headwords.
        let mut matched_norms: Vec<String> = Vec::new();
        let mut seen_norm: HashSet<&str> = HashSet::new();
        for r in &matched_rows {
            if seen_norm.insert(&r.expr_norm) {
                matched_norms.push(r.expr_norm.clone());
            }
        }
        let mut freq_map: HashMap<String, (Option<i64>, String)> = HashMap::new();
        if !matched_norms.is_empty() {
            let fp = (1..=matched_norms.len())
                .map(|i| format!("?{i}"))
                .collect::<Vec<_>>()
                .join(", ");
            let fsql = format!(
                "SELECT m.expression_norm, m.display_value, m.numeric_rank
                 FROM term_meta m
                 JOIN dictionaries d ON m.dict_id = d.id
                 WHERE d.enabled = 1 AND m.mode = 'freq' AND m.expression_norm IN ({fp})"
            );
            if let Ok(mut fstmt) = self.conn.prepare(&fsql) {
                let fparams = rusqlite::params_from_iter(matched_norms.iter());
                if let Ok(frows) = fstmt.query_map(fparams, |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, Option<i64>>(2)?,
                    ))
                }) {
                    for (enorm, disp, rank) in frows.flatten() {
                        freq_map
                            .entry(enorm)
                            .and_modify(|prev| {
                                let better = match (prev.0, rank) {
                                    (Some(a), Some(b)) => b < a,
                                    (None, Some(_)) => true,
                                    _ => false,
                                };
                                if better {
                                    *prev = (rank, disp.clone());
                                }
                            })
                            .or_insert((rank, disp));
                    }
                }
            }
        }

        // Rank: matched_word_count DESC, is_exact_match DESC, priority ASC, score DESC.
        matched_rows.sort_by(|a, b| {
            b.word_count
                .cmp(&a.word_count)
                .then_with(|| b.is_exact.cmp(&a.is_exact))
                .then_with(|| a.priority.cmp(&b.priority))
                .then_with(|| b.score.cmp(&a.score))
        });

        // Group rows by `expression_norm`, preserving rank order.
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
            let freq_badge = freq_map.get(&norm_key).map(|(_, disp)| disp.clone());

            // Group dictionary blocks by priority + title cleanly.
            let mut defs_by_dict: BTreeMap<(i64, String), DictDefinitionBlock> = BTreeMap::new();
            for r in rows {
                let dkey = (r.priority, r.dict_title.clone());
                defs_by_dict
                    .entry(dkey)
                    .and_modify(|blk| {
                        if !r.glossary_text.is_empty() {
                            if !blk.glossary_text.is_empty() {
                                blk.glossary_text.push('\n');
                            }
                            blk.glossary_text.push_str(&r.glossary_text);
                        }
                        if !r.def_tags.is_empty() && !blk.definition_tags.contains(&r.def_tags) {
                            if !blk.definition_tags.is_empty() {
                                blk.definition_tags.push_str(" · ");
                            }
                            blk.definition_tags.push_str(&r.def_tags);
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
