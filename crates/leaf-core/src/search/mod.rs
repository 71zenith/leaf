use std::sync::Arc;
use std::sync::atomic::AtomicU64;

use crate::text::{PageTextData, merge_line_union_rects, push_expanded_char};

#[derive(Debug, Clone)]
pub struct SearchHit {
    pub hit_idx: usize,
    pub page_idx: u32,
    pub norm_x: f32,
    pub norm_y: f32,
    pub line_rects: Vec<[f32; 4]>,
    pub snippet: String,
}

/// Normalize a user query string identically to the document haystack.
pub fn normalize_search_query(raw: &str) -> String {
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
            push_expanded_char(&mut out, ch, true);
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Search `PageTextData` for normalized `norm_query`, handling case folding,
/// ligature expansion, whitespace collapsing, and soft line-break de-hyphenation.
pub fn search_page_normalized(
    page_idx: u32,
    text: &PageTextData,
    norm_query: &str,
) -> Vec<SearchHit> {
    if norm_query.is_empty() || text.chars.is_empty() {
        return Vec::new();
    }

    let chars = &text.chars;
    let mut hay = String::with_capacity(chars.len());
    // Byte index in `hay` -> char index in `text.chars`.
    let mut byte_to_char_idx: Vec<usize> = Vec::with_capacity(chars.len());

    let mut prev_block = chars[0].block_idx;
    let mut prev_line = chars[0].line_idx;
    let mut prev_space = true;

    for (idx, box_ch) in chars.iter().enumerate() {
        if box_ch.block_idx != prev_block || box_ch.line_idx != prev_line {
            let same_block = box_ch.block_idx == prev_block;
            let trimmed = hay.trim_end_matches(' ');
            let next_non_ws = chars[idx..]
                .iter()
                .find(|c| c.block_idx == box_ch.block_idx && !c.ch.is_whitespace())
                .map(|c| c.ch);
            let is_soft_hyphen = same_block
                && (trimmed.ends_with('-') || trimmed.ends_with('\u{00AD}'))
                && next_non_ws.is_some_and(|c| c.is_lowercase());

            if is_soft_hyphen {
                while hay.ends_with(' ') {
                    hay.pop();
                    byte_to_char_idx.pop();
                }
                if hay.ends_with('-') || hay.ends_with('\u{00AD}') {
                    hay.pop();
                    byte_to_char_idx.pop();
                }
                prev_space = false;
            } else if !prev_space {
                hay.push(' ');
                byte_to_char_idx.push(idx);
                prev_space = true;
            }
            prev_block = box_ch.block_idx;
            prev_line = box_ch.line_idx;
        }

        if box_ch.ch.is_whitespace() {
            if !prev_space {
                hay.push(' ');
                byte_to_char_idx.push(idx);
                prev_space = true;
            }
            continue;
        }

        prev_space = false;
        let before = hay.len();
        push_expanded_char(&mut hay, box_ch.ch, true);
        let added = hay.len() - before;
        for _ in 0..added {
            byte_to_char_idx.push(idx);
        }
    }

    let mut hits = Vec::new();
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
                let snip_lo = start_b.saturating_sub(24);
                let snip_hi = (end_b + 36).min(hay.len());
                // Snap slice bounds safely to UTF-8 char boundaries.
                let mut a = snip_lo;
                while a > 0 && !hay.is_char_boundary(a) {
                    a -= 1;
                }
                let mut b = snip_hi;
                while b < hay.len() && !hay.is_char_boundary(b) {
                    b += 1;
                }
                let snippet = format!(
                    "{}{}{}",
                    if a > 0 { "…" } else { "" },
                    hay[a..b].trim(),
                    if b < hay.len() { "…" } else { "" },
                );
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
        search_from = start_b
            + hay[start_b..]
                .chars()
                .next()
                .map(|c| c.len_utf8())
                .unwrap_or(1);
    }

    hits
}

#[derive(Debug)]
pub struct SearchState {
    pub query: String,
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

impl SearchState {
    pub fn step_relative(
        &mut self,
        cur_page: u32,
        cur_norm_y: f32,
        forward: bool,
    ) -> Option<(usize, bool)> {
        if self.hits.is_empty() {
            self.active_hit = None;
            return None;
        }

        if forward {
            if let Some(cur) = self.active_hit {
                let next = (cur + 1) % self.hits.len();
                let wrapped = cur + 1 >= self.hits.len();
                self.active_hit = Some(next);
                return Some((next, wrapped));
            }
            if let Some(pos) = self.hits.iter().position(|h| {
                h.page_idx > cur_page
                    || (h.page_idx == cur_page && h.norm_y >= cur_norm_y - 0.005)
            }) {
                self.active_hit = Some(pos);
                Some((pos, false))
            } else {
                self.active_hit = Some(0);
                Some((0, true))
            }
        } else {
            if let Some(cur) = self.active_hit {
                let wrapped = cur == 0;
                let prev = if cur == 0 {
                    self.hits.len() - 1
                } else {
                    cur - 1
                };
                self.active_hit = Some(prev);
                return Some((prev, wrapped));
            }
            if let Some(pos) = self.hits.iter().rposition(|h| {
                h.page_idx < cur_page
                    || (h.page_idx == cur_page && h.norm_y <= cur_norm_y + 0.005)
            }) {
                self.active_hit = Some(pos);
                Some((pos, false))
            } else {
                let last = self.hits.len() - 1;
                self.active_hit = Some(last);
                Some((last, true))
            }
        }
    }

    pub fn sort_and_reindex_hits(&mut self) {
        self.hits.sort_by(|a, b| {
            a.page_idx
                .cmp(&b.page_idx)
                .then_with(|| a.norm_y.total_cmp(&b.norm_y))
                .then_with(|| a.norm_x.total_cmp(&b.norm_x))
        });
        for (i, hit) in self.hits.iter_mut().enumerate() {
            hit.hit_idx = i;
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
