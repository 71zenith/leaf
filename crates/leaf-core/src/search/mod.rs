use std::cmp::Ordering;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;

use crate::buffer::BufferId;
use crate::config::SearchCaseMode;
use crate::text::{
    PageTextData, TextCharBox, ends_with_soft_hyphen, is_soft_hyphen_join, keep_soft_hyphen,
    merge_line_union_rects, push_expanded_char, trim_soft_hyphens,
};

const MAX_SEARCH_QUERY_CHARS: usize = 512;
const MAX_SEARCH_HITS: usize = 20_000;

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

/// Push one source char into the search string in NFD form: per-char canonical
/// decomposition lets composed query text match decomposed PDF text. Ligature
/// expansion stays in `push_expanded_char`, applied per decomposed char.
fn push_search_char(out: &mut String, ch: char, lowercase: bool) {
    // Fast path for ASCII: no NFD decomposition, no ligatures, no ß folding.
    if ch.is_ascii() {
        out.push(if lowercase {
            ch.to_ascii_lowercase()
        } else {
            ch
        });
        return;
    }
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

/// Build one page's normalized search haystack plus its byte->source-char index
/// map; shared by per-page and cross-page search.
fn build_haystack(chars: &[TextCharBox], case_sensitive: bool) -> (String, Vec<usize>) {
    if chars.is_empty() {
        return (String::new(), Vec::new());
    }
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
            let trimmed = hay.trim_end_matches(' ');
            let next_non_ws = chars[idx..]
                .iter()
                .find(|c| c.block_idx == box_ch.block_idx && !c.ch.is_whitespace())
                .map(|c| c.ch);
            // No same-block requirement: text.rs joins across blocks, so search must
            // too, or hyphenated words at block boundaries are unfindable.
            // Computed before any pops below borrow `hay` mutably.
            let is_soft_hyphen = is_soft_hyphen_join(trimmed, next_non_ws);
            let keep_hyphen = keep_soft_hyphen(trimmed, next_non_ws);

            if is_soft_hyphen {
                while hay.ends_with(' ') {
                    hay.pop();
                    byte_to_char_idx.pop();
                }
                if !keep_hyphen && ends_with_soft_hyphen(&hay) {
                    // `String::pop` removes the whole char but the map is per byte, so pop per byte.
                    if let Some(removed) = hay.pop() {
                        for _ in 0..removed.len_utf8() {
                            byte_to_char_idx.pop();
                        }
                    }
                }
                prev_space = false;
                joining_hyphen = true;
            } else if !prev_space {
                let cjk_join = hay.chars().last().is_some_and(crate::text::is_cjk_char)
                    && crate::text::is_cjk_char(box_ch.ch);
                if !cjk_join {
                    hay.push(' ');
                    byte_to_char_idx.push(idx);
                    prev_space = true;
                }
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

/// Source chars rendered as a snippet: original case, typographic ligatures
/// expanded to readable ASCII, and whitespace collapsed to single spaces.
fn snippet_text(chars: &[TextCharBox]) -> String {
    let mut snippet = String::with_capacity(chars.len());
    for char_box in chars {
        if char_box.ch.is_whitespace() {
            snippet.push(' ');
        } else {
            crate::text::push_expanded_char(&mut snippet, char_box.ch, false);
        }
    }
    snippet
}

fn format_snippet(snippet: &str, prefix_truncated: bool, suffix_truncated: bool) -> String {
    format!(
        "{}{}{}",
        if prefix_truncated { "\u{2026}" } else { "" },
        snippet.trim(),
        if suffix_truncated { "\u{2026}" } else { "" },
    )
}

/// Build one hit for source span `chars[lo..=hi]`; `None` when the span
/// has no visible line rect (degenerate glyphs only).
fn hit_from_span(
    page_idx: u32,
    chars: &[TextCharBox],
    lo: usize,
    hi: usize,
    snippet: String,
) -> Option<SearchHit> {
    let line_rects = merge_line_union_rects(&chars[lo..=hi]);
    let first_rect = line_rects.first()?;
    Some(SearchHit {
        hit_idx: 0,
        page_idx,
        norm_x: first_rect[0],
        norm_y: first_rect[1],
        line_rects,
        snippet,
    })
}

/// Precomputed normalized haystack and byte-to-char-index mapping for a page.
pub(crate) struct PageHaystack {
    hay: String,
    byte_to_char_idx: Vec<usize>,
}

impl PageHaystack {
    pub(crate) fn build(text: &PageTextData, case_sensitive: bool) -> Self {
        let (hay, byte_to_char_idx) = build_haystack(&text.chars, case_sensitive);
        Self {
            hay,
            byte_to_char_idx,
        }
    }
}

fn ceil_char_boundary(s: &str, mut idx: usize) -> usize {
    idx = idx.min(s.len());
    while idx < s.len() && !s.is_char_boundary(idx) {
        idx += 1;
    }
    idx
}

fn floor_char_boundary(s: &str, mut idx: usize) -> usize {
    idx = idx.min(s.len());
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

pub(crate) fn search_page_with_haystack_opts(
    page_idx: u32,
    text: &PageTextData,
    haystack: &PageHaystack,
    norm_query: &str,
    whole_word: bool,
) -> Vec<SearchHit> {
    if norm_query.is_empty() || text.chars.is_empty() {
        return Vec::new();
    }

    let chars = &text.chars;
    let hay = &haystack.hay;
    let byte_to_char_idx = &haystack.byte_to_char_idx;
    let mut hits = Vec::new();
    let mut last_span: Option<(usize, usize)> = None;
    let mut search_from = 0usize;
    let q_len = norm_query.len();

    while let Some(rel) = hay[search_from..].find(norm_query) {
        let start_b = search_from + rel;
        let end_b = start_b + q_len;
        // Reject matches that stop in the middle of an NFD combining sequence
        // (e.g. `"cafe"` matching `"café"`).
        if hay[end_b..]
            .chars()
            .next()
            .is_some_and(unicode_normalization::char::is_combining_mark)
        {
            search_from = ceil_char_boundary(hay, start_b + 1);
            continue;
        }
        if whole_word {
            let left_ok = start_b == 0
                || hay[..start_b]
                    .chars()
                    .rev()
                    .find(|&c| !unicode_normalization::char::is_combining_mark(c))
                    .is_none_or(|c| !c.is_alphanumeric() && c != '_');
            let right_ok = end_b >= hay.len()
                || hay[end_b..]
                    .chars()
                    .next()
                    .is_none_or(|c| !c.is_alphanumeric() && c != '_');
            if !left_ok || !right_ok {
                search_from = ceil_char_boundary(hay, start_b + 1);
                continue;
            }
        }
        if let (Some(&c_start), Some(&c_end)) = (
            byte_to_char_idx.get(start_b),
            byte_to_char_idx.get(end_b.saturating_sub(1)),
        ) {
            let lo = c_start.min(c_end);
            let hi = c_end.max(c_start).min(chars.len() - 1);
            // Snippet from source chars (original case/ligatures), not the case-folded haystack.
            let snippet_lo = lo.saturating_sub(24);
            let snippet_hi = (hi + 36).min(chars.len().saturating_sub(1));
            let snippet = format_snippet(
                &snippet_text(&chars[snippet_lo..=snippet_hi]),
                snippet_lo > 0,
                snippet_hi + 1 < chars.len(),
            );
            // Ligature expansion maps several hay bytes to one source char, so a
            // later match starting at that char is the same hit.
            if last_span.is_none_or(|(last_lo, _)| lo != last_lo) {
                if let Some(hit) = hit_from_span(page_idx, chars, lo, hi, snippet) {
                    last_span = Some((lo, hi));
                    hits.push(hit);
                } else {
                    tracing::trace!(
                        page = page_idx,
                        lo,
                        hi,
                        "skipped search hit span with no visible line rect"
                    );
                }
            }
        }
        // Non-overlapping matches: resume past this match's end so
        // "aa" in "aaaa" yields 2 hits, not 3.
        search_from = end_b.max(start_b + 1);
    }

    hits
}

pub(crate) fn search_cross_page_with_haystack(
    prev_page_idx: u32,
    prev_text: &PageTextData,
    prev_hay: &PageHaystack,
    cur_text: &PageTextData,
    cur_hay: &PageHaystack,
    norm_query: &str,
    whole_word: bool,
) -> Vec<SearchHit> {
    if norm_query.is_empty() || prev_text.chars.is_empty() || cur_text.chars.is_empty() {
        return Vec::new();
    }
    let hay_a = &prev_hay.hay;
    let map_a = &prev_hay.byte_to_char_idx;
    let hay_b = &cur_hay.hay;
    let map_b = &cur_hay.byte_to_char_idx;
    if hay_a.is_empty() || hay_b.is_empty() {
        return Vec::new();
    }

    let q_len = norm_query.len();
    let win_len = q_len.saturating_sub(1);
    let head_end = ceil_char_boundary(hay_b, win_len.min(hay_b.len()));
    let b_win = &hay_b[..head_end];

    let a_tail_start = floor_char_boundary(hay_a, hay_a.len().saturating_sub(win_len));
    let a_win = &hay_a[a_tail_start..];

    let mut hits: Vec<SearchHit> = Vec::new();
    let mut seen: Vec<(usize, usize)> = Vec::new();
    // Boundary joins: space (word split), concatenated (mid-word), and hyphen-dropped
    // concatenated (`exam-` + `ple`: the soft hyphen is typesetting, not text). The
    // hyphen variant only prefixes hay_a, so byte->char map offsets stay valid.
    let mut variants: Vec<(String, usize, usize, usize)> = vec![
        (
            format!("{a_win} {b_win}"),
            a_win.len(),
            a_win.len() + 1,
            a_tail_start,
        ),
        (
            format!("{a_win}{b_win}"),
            a_win.len(),
            a_win.len(),
            a_tail_start,
        ),
    ];
    let trimmed_a = hay_a.trim_end_matches(' ');
    let dehyphenated = trim_soft_hyphens(trimmed_a);
    if dehyphenated.len() != trimmed_a.len() && !dehyphenated.is_empty() {
        let deh_tail_start =
            floor_char_boundary(dehyphenated, dehyphenated.len().saturating_sub(win_len));
        let deh_win = &dehyphenated[deh_tail_start..];
        variants.push((
            format!("{deh_win}{b_win}"),
            deh_win.len(),
            deh_win.len(),
            deh_tail_start,
        ));
    }
    for (combined, sep, b_start, a_offset) in variants {
        let mut from = 0usize;
        while let Some(rel) = combined[from..].find(norm_query) {
            let s_b = from + rel;
            let e_b = s_b + q_len;
            if !(s_b < sep && e_b > b_start) {
                from = ceil_char_boundary(&combined, s_b + 1);
                continue;
            }
            let b_end = e_b.saturating_sub(b_start).min(hay_b.len());
            if hay_b[b_end..]
                .chars()
                .next()
                .is_some_and(unicode_normalization::char::is_combining_mark)
            {
                from = ceil_char_boundary(&combined, s_b + 1);
                continue;
            }
            if whole_word {
                let left_ok = hay_a[..a_offset + s_b]
                    .chars()
                    .rev()
                    .find(|&c| !unicode_normalization::char::is_combining_mark(c))
                    .is_none_or(|c| !c.is_alphanumeric() && c != '_');
                let right_ok = hay_b[b_end..]
                    .chars()
                    .next()
                    .is_none_or(|c| !c.is_alphanumeric() && c != '_');
                if !left_ok || !right_ok {
                    from = ceil_char_boundary(&combined, s_b + 1);
                    continue;
                }
            }
            from = e_b.max(s_b + 1);
            let (Some(&c_start), Some(&c_end)) =
                (map_a.get(a_offset + s_b), map_a.get(a_offset + sep - 1))
            else {
                continue;
            };
            let lo = c_start.min(c_end);
            let hi = c_end.max(c_start).min(prev_text.chars.len() - 1);
            if seen.contains(&(lo, hi)) {
                continue;
            }
            let next_page_lo = map_b
                .get(s_b.saturating_sub(b_start))
                .copied()
                .unwrap_or(0)
                .min(cur_text.chars.len() - 1);
            let next_page_hi = map_b
                .get(e_b.saturating_sub(b_start).saturating_sub(1))
                .copied()
                .unwrap_or(next_page_lo)
                .min(cur_text.chars.len() - 1);
            let snippet_lo = lo.saturating_sub(24);
            let next_snippet_hi = (next_page_hi + 36)
                .min(cur_text.chars.len() - 1)
                .max(next_page_lo);
            let mut snippet = snippet_text(&prev_text.chars[snippet_lo..=hi]);
            snippet.push(' ');
            snippet.push_str(&snippet_text(
                &cur_text.chars[next_page_lo..=next_snippet_hi],
            ));
            let snippet = format_snippet(
                &snippet,
                snippet_lo > 0,
                next_snippet_hi + 1 < cur_text.chars.len(),
            );
            if let Some(hit) = hit_from_span(prev_page_idx, &prev_text.chars, lo, hi, snippet) {
                seen.push((lo, hi));
                hits.push(hit);
            }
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

/// Hits arrive in reading order within each page, so a stable sort by page
/// preserves reading order (columns stay together), unlike a geometric (y, x) sort.
fn hit_order(a: &SearchHit, b: &SearchHit) -> Ordering {
    a.page_idx.cmp(&b.page_idx)
}

impl SearchState {
    /// Viewport-relative stepping: find the next/previous hit in reading order
    /// relative to the anchor `(cur_page, cur_norm_y, cur_norm_x)`. Same-line hits
    /// compare on x with a small tolerance, since anchors are never bit-exact after zoom.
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
        // "At the active hit" also requires the viewport not to have scrolled past
        // it horizontally: y alone mis-steps same-line hits after a horizontal scroll.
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
            // When the active hit is the current position, step by list index:
            // reading order is monotonic even when the geometric predicate is not (multi-column).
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

    /// Append a streamed batch: workers scan in page order, so appending keeps the list
    /// sorted; re-sort only when a batch arrives out of order or on `done`.
    pub fn append_streamed_hits(&mut self, mut new_hits: Vec<SearchHit>, done: bool) {
        if self.hits.len() >= MAX_SEARCH_HITS {
            tracing::debug!(
                max_hits = MAX_SEARCH_HITS,
                dropped = new_hits.len(),
                "search hit list at cap; ignoring streamed batch"
            );
            if done {
                self.sort_and_reindex_hits();
            }
            return;
        }
        let room = MAX_SEARCH_HITS - self.hits.len();
        if new_hits.len() > room {
            tracing::debug!(
                max_hits = MAX_SEARCH_HITS,
                incoming = new_hits.len(),
                kept = room,
                "truncating streamed search hits at cap"
            );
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

#[cfg(test)]
mod tests {
    use super::*;

    fn page_from_lines(lines: &[&str]) -> PageTextData {
        let mut chars = Vec::new();
        for (line_idx, line) in lines.iter().enumerate() {
            let y0 = 0.1 + line_idx as f32 * 0.04;
            for (col, ch) in line.chars().enumerate() {
                let x0 = 0.1 + col as f32 * 0.015;
                chars.push(crate::text::TextCharBox {
                    ch,
                    rect_norm: [x0, y0, x0 + 0.015, y0 + 0.025],
                    block_idx: 0,
                    line_idx: line_idx as u32,
                });
            }
        }
        PageTextData { chars }
    }

    #[test]
    fn empty_page_haystack_does_not_panic() {
        let empty = PageTextData::default();
        let hay_ci = PageHaystack::build(&empty, false);
        let hay_cs = PageHaystack::build(&empty, true);
        assert!(search_page_with_haystack_opts(0, &empty, &hay_ci, "test", false).is_empty());
        assert!(search_page_with_haystack_opts(0, &empty, &hay_cs, "test", false).is_empty());
        assert!(
            search_cross_page_with_haystack(0, &empty, &hay_ci, &empty, &hay_ci, "test", false)
                .is_empty()
        );
    }

    #[test]
    fn search_case_folding_whole_word_and_diacritics() {
        let page = page_from_lines(&["The über cafés serve résumé and Cafe."]);
        let hay_ci = PageHaystack::build(&page, false);
        let hay_cs = PageHaystack::build(&page, true);

        // Case-insensitive vs case-sensitive matching.
        assert_eq!(
            search_page_with_haystack_opts(0, &page, &hay_ci, "cafe", false).len(),
            1
        );
        assert_eq!(
            search_page_with_haystack_opts(0, &page, &hay_cs, "Cafe", false).len(),
            1
        );
        assert!(search_page_with_haystack_opts(0, &page, &hay_cs, "cafe", false).is_empty());

        // Whole-word boundaries must not split inside accented/NFD words.
        assert!(search_page_with_haystack_opts(0, &page, &hay_ci, "ber", true).is_empty());
        assert!(search_page_with_haystack_opts(0, &page, &hay_ci, "s", true).is_empty());
        assert!(search_page_with_haystack_opts(0, &page, &hay_ci, "sum", true).is_empty());
        let q_uber = normalize_search_query_with_case("über", false);
        assert_eq!(
            search_page_with_haystack_opts(0, &page, &hay_ci, &q_uber, true).len(),
            1
        );
    }

    #[test]
    fn search_line_wraps_cjk_and_cross_page_boundaries() {
        let cjk_page = page_from_lines(&["これは日本", "語のテスト"]);
        let cjk_hay = PageHaystack::build(&cjk_page, false);
        assert_eq!(
            search_page_with_haystack_opts(0, &cjk_page, &cjk_hay, "日本語", false).len(),
            1
        );

        let p0 = page_from_lines(&["trailing space "]);
        let p1 = page_from_lines(&["nextword here"]);
        let h0 = PageHaystack::build(&p0, false);
        let h1 = PageHaystack::build(&p1, false);
        assert!(
            search_cross_page_with_haystack(0, &p0, &h0, &p1, &h1, "spacenextword", false)
                .is_empty()
        );
        assert_eq!(
            search_cross_page_with_haystack(0, &p0, &h0, &p1, &h1, "space nextword", false).len(),
            1
        );

        let ph0 = page_from_lines(&["extraor-"]);
        let ph1 = page_from_lines(&["dinary"]);
        let hh0 = PageHaystack::build(&ph0, false);
        let hh1 = PageHaystack::build(&ph1, false);
        assert_eq!(
            search_cross_page_with_haystack(0, &ph0, &hh0, &ph1, &hh1, "extraordinary", false)
                .len(),
            1
        );
    }

    #[test]
    fn search_ligatures_and_pua_queries() {
        let page = page_from_lines(&["The MIT office"]);
        let hay_ci = PageHaystack::build(&page, false);
        let q_th = normalize_search_query_with_case("\u{E049}e", false);
        let q_fi = normalize_search_query_with_case("o\u{FB03}ce", false);
        assert_eq!(q_th, "the");
        assert_eq!(q_fi, "office");
        assert_eq!(
            search_page_with_haystack_opts(0, &page, &hay_ci, &q_th, true).len(),
            1
        );
        assert_eq!(
            search_page_with_haystack_opts(0, &page, &hay_ci, &q_fi, true).len(),
            1
        );
    }
}
