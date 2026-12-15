use std::cmp::Ordering;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;

use crate::buffer::BufferId;
use crate::config::SearchCaseMode;
use crate::text::{PageTextData, TextCharBox, merge_line_union_rects, push_expanded_char};

pub const MAX_SEARCH_QUERY_CHARS: usize = 512;
pub const MAX_SEARCH_HITS: usize = 20_000;

/// Trim whitespace and cap query length so pathological inputs do not stall workers.
pub fn clamp_search_query(raw: &str) -> String {
    raw.trim().chars().take(MAX_SEARCH_QUERY_CHARS).collect()
}

pub fn is_query_case_sensitive(raw: &str, mode: SearchCaseMode) -> bool {
    match mode {
        SearchCaseMode::Insensitive => false,
        SearchCaseMode::Sensitive => true,
        SearchCaseMode::Smart => raw.chars().any(char::is_uppercase),
    }
}

#[derive(Debug, Clone)]
pub struct SearchHit {
    pub hit_idx: usize,
    pub page_idx: u32,
    pub norm_x: f32,
    pub norm_y: f32,
    pub line_rects: Vec<[f32; 4]>,
    pub snippet: String,
}

/// Push one source char into a search string in NFD form: canonical
/// decomposition is per-char context-free, so composed query text
/// (caf\u{e9}) matches decomposed PDF text (e + U+0301) and vice
/// versa. Ligature expansion (compatibility) stays in
/// `push_expanded_char`, applied per decomposed char.
fn push_search_char(out: &mut String, ch: char, lowercase: bool) {
    let mut any = false;
    unicode_normalization::char::decompose_canonical(ch, |d| {
        any = true;
        push_expanded_char(out, d, lowercase);
    });
    if !any {
        push_expanded_char(out, ch, lowercase);
    }
}

/// Normalize a user query string identically to the document haystack.
pub fn normalize_search_query_with_case(raw: &str, case_sensitive: bool) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_space = true;
    for ch in raw.chars() {
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            prev_space = false;
            push_search_char(&mut out, ch, !case_sensitive);
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Search `PageTextData` for normalized `norm_query` (case-insensitive), handling
/// case folding, ligature expansion, whitespace collapsing, and soft line-break de-hyphenation.
/// Build the normalized search haystack for one page plus its
/// byte->source-char index map (shared by per-page and cross-page
/// search). Caller guarantees `chars` is non-empty.
fn build_haystack(chars: &[TextCharBox], case_sensitive: bool) -> (String, Vec<usize>) {
    let mut hay = String::with_capacity(chars.len());
    // Byte index in `hay` -> char index in `text.chars`.
    let mut byte_to_char_idx: Vec<usize> = Vec::with_capacity(chars.len());

    let mut prev_block = chars[0].block_idx;
    let mut prev_line = chars[0].line_idx;
    let mut prev_space = true;
    // After a de-hyphenated join, leading whitespace of the joined line is
    // swallowed so fragments join directly (mirrors text.rs yank rules).
    let mut joining_hyphen = false;

    for (idx, box_ch) in chars.iter().enumerate() {
        if box_ch.block_idx != prev_block || box_ch.line_idx != prev_line {
            let same_block = box_ch.block_idx == prev_block;
            let trimmed = hay.trim_end_matches(' ');
            let next_non_ws = chars[idx..]
                .iter()
                .find(|c| c.block_idx == box_ch.block_idx && !c.ch.is_whitespace())
                .map(|c| c.ch);
            // Mirrors text.rs: lowercase continuations drop the hyphen,
            // uppercase keep it and join directly; U+00AD always drops.
            // No same-block requirement: text.rs joins across blocks,
            // so search must too or hyphenated words at block
            // boundaries (one block per line) are unfindable.
            let _ = same_block;
            let is_soft_hyphen = (trimmed.ends_with('-')
                || trimmed.ends_with('\u{00AD}')
                || trimmed.ends_with('\u{2010}'))
                && next_non_ws.is_some();
            // Computed before any pops below borrow `hay` mutably.
            let keep_hyphen =
                next_non_ws.is_some_and(|c| !c.is_lowercase()) && !trimmed.ends_with('\u{00AD}');

            if is_soft_hyphen {
                while hay.ends_with(' ') {
                    hay.pop();
                    byte_to_char_idx.pop();
                }
                if !keep_hyphen
                    && (hay.ends_with('-')
                        || hay.ends_with('\u{00AD}')
                        || hay.ends_with('\u{2010}'))
                {
                    // `String::pop` removes the whole char (2 bytes for
                    // U+00AD) but the map is per-byte: pop per byte (B-S3).
                    if let Some(removed) = hay.pop() {
                        for _ in 0..removed.len_utf8() {
                            byte_to_char_idx.pop();
                        }
                    }
                }
                prev_space = false;
                joining_hyphen = true;
            } else if !prev_space {
                hay.push(' ');
                byte_to_char_idx.push(idx);
                prev_space = true;
            }
            prev_block = box_ch.block_idx;
            prev_line = box_ch.line_idx;
        }

        if box_ch.ch.is_whitespace() {
            if joining_hyphen {
                continue;
            }
            if !prev_space {
                hay.push(' ');
                byte_to_char_idx.push(idx);
                prev_space = true;
            }
            continue;
        }

        joining_hyphen = false;
        prev_space = false;
        let before = hay.len();
        push_search_char(&mut hay, box_ch.ch, !case_sensitive);
        let added = hay.len() - before;
        for _ in 0..added {
            byte_to_char_idx.push(idx);
        }
    }

    (hay, byte_to_char_idx)
}

/// Search `PageTextData` for normalized `norm_query` with explicit case sensitivity.
pub fn search_page_with_case(
    page_idx: u32,
    text: &PageTextData,
    norm_query: &str,
    case_sensitive: bool,
) -> Vec<SearchHit> {
    if norm_query.is_empty() || text.chars.is_empty() {
        return Vec::new();
    }

    let chars = &text.chars;
    let (hay, byte_to_char_idx) = build_haystack(chars, case_sensitive);
    let mut hits = Vec::new();
    let mut last_span: Option<(usize, usize)> = None;
    let mut search_from = 0usize;
    let q_len = norm_query.len();

    while let Some(rel) = hay[search_from..].find(norm_query) {
        let start_b = search_from + rel;
        let end_b = start_b + q_len;
        if let (Some(&c_start), Some(&c_end)) = (
            byte_to_char_idx.get(start_b),
            byte_to_char_idx.get(end_b.saturating_sub(1)),
        ) {
            let lo = c_start.min(c_end);
            let hi = c_end.max(c_start).min(chars.len() - 1);
            let line_rects = merge_line_union_rects(&chars[lo..=hi]);
            if let Some(first) = line_rects.first() {
                // Snippet from the *source* chars (original case and
                // ligatures), not the case-folded haystack.
                let snip_lo = lo.saturating_sub(24);
                let snip_hi = (hi + 36).min(chars.len().saturating_sub(1));
                let mut snip = String::new();
                for c in &chars[snip_lo..=snip_hi] {
                    if c.ch.is_whitespace() {
                        snip.push(' ');
                    } else {
                        snip.push(c.ch);
                    }
                }
                let snippet = format!(
                    "{}{}{}",
                    if snip_lo > 0 { "…" } else { "" },
                    snip.trim(),
                    if snip_hi + 1 < chars.len() { "…" } else { "" },
                );
                // B-S4: ligature expansion maps several hay bytes onto the
                // same source char. A later match starting at that same
                if last_span.is_none_or(|(last_lo, _)| lo != last_lo) {
                    last_span = Some((lo, hi));
                    hits.push(SearchHit {
                        hit_idx: 0,
                        page_idx,
                        norm_x: first[0],
                        norm_y: first[1],
                        line_rects,
                        snippet,
                    });
                }
            }
        }
        // Non-overlapping matches: resume past this match's end so
        // "aa" in "aaaa" yields 2 hits, not 3.
        search_from = end_b.max(start_b + 1);
    }

    hits
}

/// Cross-page phrase hits: matches that start on `prev` page and end
/// on `cur` page (fixed-layout EPUBs split sentences across pages).
/// Tries both boundary joins — with a separator space (word-boundary
/// split) and concatenated (mid-word split). The hit anchors on the
/// prev page (jump lands at the phrase start); rects cover only the
/// prev-page segment since hit rects are single-page coordinates.
pub fn search_cross_page_hits(
    prev_page_idx: u32,
    prev_text: &PageTextData,
    cur_text: &PageTextData,
    norm_query: &str,
    case_sensitive: bool,
) -> Vec<SearchHit> {
    if norm_query.is_empty() || prev_text.chars.is_empty() || cur_text.chars.is_empty() {
        return Vec::new();
    }
    let (hay_a, map_a) = build_haystack(&prev_text.chars, case_sensitive);
    let (hay_b, map_b) = build_haystack(&cur_text.chars, case_sensitive);
    if hay_a.is_empty() || hay_b.is_empty() {
        return Vec::new();
    }
    let mut hits: Vec<SearchHit> = Vec::new();
    let mut seen: Vec<(usize, usize)> = Vec::new();
    // Boundary joins: space (word-boundary split), concatenated
    // (mid-word split), and hyphen-dropped concatenated (the prev
    // page ends `exam-`, cur starts `ple` — the soft hyphen is
    // typesetting, not text). The hyphen variant only prefixes
    // hay_a, so byte->char map offsets stay valid.
    let dehyphenated = hay_a
        .trim_end_matches(['-', '\u{00ad}', '\u{2010}'])
        .to_owned();
    let mut variants: Vec<(String, usize, usize)> = vec![
        (format!("{hay_a} {hay_b}"), hay_a.len(), hay_a.len() + 1),
        (format!("{hay_a}{hay_b}"), hay_a.len(), hay_a.len()),
    ];
    if dehyphenated.len() != hay_a.len() && !dehyphenated.is_empty() {
        variants.push((
            format!("{dehyphenated}{hay_b}"),
            dehyphenated.len(),
            dehyphenated.len(),
        ));
    }
    for (combined, sep, b_start) in variants {
        let q_len = norm_query.len();
        let mut from = 0usize;
        while let Some(rel) = combined[from..].find(norm_query) {
            let s_b = from + rel;
            let e_b = s_b + q_len;
            from = e_b.max(s_b + 1);
            if !(s_b < sep && e_b > b_start) {
                continue;
            }
            let (Some(&c_start), Some(&c_end)) = (map_a.get(s_b), map_a.get(sep - 1)) else {
                continue;
            };
            let lo = c_start.min(c_end);
            let hi = c_end.max(c_start).min(prev_text.chars.len() - 1);
            if seen.contains(&(lo, hi)) {
                continue;
            }
            let line_rects = merge_line_union_rects(&prev_text.chars[lo..=hi]);
            let Some(first) = line_rects.first() else {
                continue;
            };
            seen.push((lo, hi));
            let blo = map_b
                .get(s_b.saturating_sub(b_start))
                .copied()
                .unwrap_or(0)
                .min(cur_text.chars.len() - 1);
            let bhi = map_b
                .get(e_b.saturating_sub(b_start).saturating_sub(1))
                .copied()
                .unwrap_or(blo)
                .min(cur_text.chars.len() - 1);
            let snip_lo = lo.saturating_sub(24);
            let mut snip = String::new();
            for c in &prev_text.chars[snip_lo..=hi] {
                snip.push(if c.ch.is_whitespace() { ' ' } else { c.ch });
            }
            snip.push(' ');
            let b_snip_hi = (bhi + 36).min(cur_text.chars.len() - 1);
            for c in &cur_text.chars[blo..=b_snip_hi] {
                snip.push(if c.ch.is_whitespace() { ' ' } else { c.ch });
            }
            let snippet = format!(
                "{}{}{}",
                if snip_lo > 0 { "\u{2026}" } else { "" },
                snip.trim(),
                if b_snip_hi + 1 < cur_text.chars.len() {
                    "\u{2026}"
                } else {
                    ""
                },
            );
            hits.push(SearchHit {
                hit_idx: 0,
                page_idx: prev_page_idx,
                norm_x: first[0],
                norm_y: first[1],
                line_rects,
                snippet,
            });
        }
    }
    hits
}

#[derive(Debug)]
pub struct SearchState {
    pub query: String,
    pub backward: bool,
    pub pending_jump: bool,
    /// Buffer the current hits belong to; stepping in a different active
    /// buffer clears the search instead of jumping on stale hits.
    pub buffer_id: Option<BufferId>,
    pub generation: u64,
    pub active_gen: Arc<AtomicU64>,
    pub hits: Vec<SearchHit>,
    pub active_hit: Option<usize>,
    pub scanned_pages: u32,
    pub total_pages: u32,
    pub done: bool,
}

impl Default for SearchState {
    fn default() -> Self {
        Self {
            query: String::new(),
            backward: false,
            pending_jump: false,
            buffer_id: None,
            generation: 0,
            active_gen: Arc::new(AtomicU64::new(0)),
            hits: Vec::new(),
            active_hit: None,
            scanned_pages: 0,
            total_pages: 0,
            done: true,
        }
    }
}

/// Hits arrive in scan (reading) order within each page; the only
/// ordering invariant the stream needs is ascending page. A stable
/// sort by page therefore preserves reading order (columns stay
/// together), unlike a geometric (y, x) sort which interleaves them.
fn hit_order(a: &SearchHit, b: &SearchHit) -> Ordering {
    a.page_idx.cmp(&b.page_idx)
}

impl SearchState {
    /// Viewport-relative stepping: finds the next/previous hit in
    /// reading order relative to the anchor `(cur_page, cur_norm_y,
    /// cur_norm_x)` (page-space fractions). Same-line hits compare on
    /// x with a small tolerance (anchor equality is never bit-exact
    /// after zoom/resize recompute), so stepping from a hit does not
    /// skip the rest of its line.
    pub fn step_relative_with_wrap(
        &mut self,
        cur_page: u32,
        cur_norm_y: f32,
        cur_norm_x: f32,
        forward: bool,
        wrap: bool,
    ) -> Option<(usize, bool)> {
        if self.hits.is_empty() {
            self.active_hit = None;
            return None;
        }
        const EPS: f32 = 2e-3;
        // "At the active hit" also requires the viewport not to have
        // scrolled horizontally past it — y alone would mis-step
        // same-line hits after a manual horizontal scroll.
        let at_anchor = |idx: usize, hits: &[SearchHit]| {
            hits.get(idx).is_some_and(|h| {
                h.page_idx == cur_page
                    && (h.norm_y - cur_norm_y).abs() <= EPS
                    && cur_norm_x <= h.norm_x + EPS
            })
        };
        if forward {
            let after_viewport = self.hits.iter().position(|h| {
                h.page_idx > cur_page
                    || (h.page_idx == cur_page
                        && (h.norm_y > cur_norm_y + EPS
                            || ((h.norm_y - cur_norm_y).abs() <= EPS
                                && h.norm_x > cur_norm_x + EPS)))
            });
            // When the active hit is the current position, step
            // purely by list index (reading order is monotonic even
            // though the geometric predicate is not, multi-column).
            let after_active = self.active_hit.and_then(|idx| {
                (at_anchor(idx, &self.hits) && idx + 1 < self.hits.len()).then_some(idx + 1)
            });
            let target = match after_active {
                Some(a) => Some(a),
                None => after_viewport,
            };
            match target {
                Some(pos) => {
                    self.active_hit = Some(pos);
                    Some((pos, false))
                }
                None if wrap => {
                    self.active_hit = Some(0);
                    Some((0, true))
                }
                None => None,
            }
        } else {
            let before_viewport = self.hits.iter().rposition(|h| {
                h.page_idx < cur_page
                    || (h.page_idx == cur_page
                        && (h.norm_y < cur_norm_y - EPS
                            || ((h.norm_y - cur_norm_y).abs() <= EPS
                                && h.norm_x < cur_norm_x - EPS)))
            });
            let before_active = self
                .active_hit
                .and_then(|idx| (at_anchor(idx, &self.hits) && idx > 0).then(|| idx - 1));
            let target = match before_active {
                Some(a) => Some(a),
                None => before_viewport,
            };
            match target {
                Some(pos) => {
                    self.active_hit = Some(pos);
                    Some((pos, false))
                }
                None if wrap => {
                    let last = self.hits.len() - 1;
                    self.active_hit = Some(last);
                    Some((last, true))
                }
                None => None,
            }
        }
    }

    pub fn sort_and_reindex_hits(&mut self) {
        // Remap active_hit across the resort by hit identity
        // (page + coordinates), counting duplicates so the same
        // occurrence is selected again.
        let active_key = self.active_hit.and_then(|i| {
            self.hits.get(i).map(|h| {
                let rank = self.hits[..i]
                    .iter()
                    .filter(|o| {
                        o.page_idx == h.page_idx && o.norm_x == h.norm_x && o.norm_y == h.norm_y
                    })
                    .count();
                (h.page_idx, h.norm_x, h.norm_y, rank)
            })
        });
        self.hits.sort_by(hit_order);
        for (i, hit) in self.hits.iter_mut().enumerate() {
            hit.hit_idx = i;
        }
        self.active_hit = active_key.and_then(|(page, nx, ny, rank)| {
            let mut seen = 0usize;
            self.hits.iter().position(|h| {
                if h.page_idx == page && h.norm_x == nx && h.norm_y == ny {
                    let hit_rank = seen;
                    seen += 1;
                    hit_rank == rank
                } else {
                    false
                }
            })
        });
    }

    /// Append a streamed batch (Q15): workers scan in page order, so the
    /// combined list stays sorted by appending — only re-sort when the
    pub fn append_streamed_hits(&mut self, mut new_hits: Vec<SearchHit>, done: bool) {
        if self.hits.len() >= MAX_SEARCH_HITS {
            if done {
                self.sort_and_reindex_hits();
            }
            return;
        }
        let room = MAX_SEARCH_HITS - self.hits.len();
        if new_hits.len() > room {
            new_hits.truncate(room);
        }
        if new_hits.is_empty() {
            if done {
                self.sort_and_reindex_hits();
            }
            return;
        }
        let mut out_of_order = matches!(
            (self.hits.last(), new_hits.first()),
            (Some(last), Some(first)) if hit_order(first, last) == Ordering::Less
        );
        if !out_of_order {
            out_of_order = new_hits
                .windows(2)
                .any(|w| hit_order(&w[1], &w[0]) == Ordering::Less);
        }
        let start = self.hits.len();
        self.hits.extend(new_hits);
        if out_of_order || done {
            self.sort_and_reindex_hits();
        } else {
            for (offset, hit) in self.hits[start..].iter_mut().enumerate() {
                hit.hit_idx = start + offset;
            }
        }
    }

    pub fn status_badge(&self) -> Option<String> {
        if self.query.trim().is_empty() {
            return None;
        }
        if self.hits.is_empty() {
            return Some("0/0".to_owned());
        }
        let cur = self.active_hit.map(|i| i + 1).unwrap_or(1);
        Some(format!("{cur}/{}", self.hits.len()))
    }
}
