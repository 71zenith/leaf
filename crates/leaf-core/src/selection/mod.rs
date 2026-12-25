use crate::text::{PageTextData, merge_line_union_rects};

#[derive(Debug, Clone, PartialEq)]
pub struct SelectionState {
    pub version: crate::buffer::BufferVersion,
    pub anchor_page: u32,
    pub anchor_idx: usize,
    pub head_page: u32,
    pub head_idx: usize,
    pub is_dragging: bool,
}

impl SelectionState {
    /// Ordered (start, end) endpoints as (page, char idx) pairs.
    pub fn ordered(&self) -> ((u32, usize), (u32, usize)) {
        let a = (self.anchor_page, self.anchor_idx);
        let b = (self.head_page, self.head_idx);
        if a <= b { (a, b) } else { (b, a) }
    }

    /// Char range of this selection within `page`, if it intersects.
    pub fn segment_range(&self, page: u32) -> Option<(usize, usize)> {
        let ((p0, i0), (p1, i1)) = self.ordered();
        if page < p0 || page > p1 {
            return None;
        }
        if p0 == p1 {
            Some((i0.min(i1), i0.max(i1)))
        } else if page == p0 {
            Some((i0, usize::MAX))
        } else if page == p1 {
            Some((0, i1))
        } else {
            Some((0, usize::MAX))
        }
    }

    pub fn line_rects(&self, page: u32, text: &PageTextData) -> Vec<[f32; 4]> {
        if text.chars.is_empty() {
            tracing::trace!(page, "line_rects early return: empty page text");
            return Vec::new();
        }
        let Some((start, end)) = self.segment_range(page) else {
            return Vec::new();
        };
        let hi = end.min(text.chars.len().saturating_sub(1));
        if start > hi {
            tracing::trace!(page, start, hi, "line_rects early return: empty range");
            return Vec::new();
        }
        merge_line_union_rects(&text.chars[start..=hi])
    }
}

/// Locate the nearest character index in `PageTextData` to normalized `[nx, ny]`.
pub fn hit_test_char(text: &PageTextData, nx: f32, ny: f32) -> Option<usize> {
    if text.chars.is_empty() {
        tracing::trace!(nx, ny, "hit_test_char early return: empty page text");
        return None;
    }
    let mut best_idx = 0usize;
    let mut best_dist = f32::INFINITY;

    for (idx, ch) in text.chars.iter().enumerate() {
        let [x0, y0, x1, y1] = ch.rect_norm;
        if nx >= x0 && nx <= x1 && ny >= y0 && ny <= y1 {
            return Some(idx);
        }
        let dx = if nx < x0 {
            x0 - nx
        } else if nx > x1 {
            nx - x1
        } else {
            0.0
        };
        let dy = if ny < y0 {
            y0 - ny
        } else if ny > y1 {
            ny - y1
        } else {
            0.0
        };
        // Heavily weight vertical distance so line transitions match reading order.
        let dist = dy * dy * 16.0 + dx * dx;
        if dist < best_dist {
            best_dist = dist;
            best_idx = idx;
        }
    }
    Some(best_idx)
}

pub fn word_bounds_around(text: &PageTextData, char_idx: usize) -> (usize, usize) {
    if text.chars.is_empty() {
        return (0, 0);
    }
    let idx = char_idx.min(text.chars.len() - 1);
    let is_word = |c: char| c.is_alphanumeric() || c == '_' || c == '-';
    if !is_word(text.chars[idx].ch) {
        return (idx, idx);
    }
    let line_key = (text.chars[idx].block_idx, text.chars[idx].line_idx);
    let mut start = idx;
    while start > 0 {
        let prev = &text.chars[start - 1];
        if (prev.block_idx, prev.line_idx) != line_key || !is_word(prev.ch) {
            break;
        }
        start -= 1;
    }
    let mut end = idx;
    while end + 1 < text.chars.len() {
        let next = &text.chars[end + 1];
        if (next.block_idx, next.line_idx) != line_key || !is_word(next.ch) {
            break;
        }
        end += 1;
    }
    (start, end)
}

pub fn line_bounds_around(text: &PageTextData, char_idx: usize) -> (usize, usize) {
    if text.chars.is_empty() {
        return (0, 0);
    }
    let idx = char_idx.min(text.chars.len() - 1);
    let line_key = (text.chars[idx].block_idx, text.chars[idx].line_idx);
    let mut start = idx;
    while start > 0
        && (
            text.chars[start - 1].block_idx,
            text.chars[start - 1].line_idx,
        ) == line_key
    {
        start -= 1;
    }
    let mut end = idx;
    while end + 1 < text.chars.len()
        && (text.chars[end + 1].block_idx, text.chars[end + 1].line_idx) == line_key
    {
        end += 1;
    }
    (start, end)
}
