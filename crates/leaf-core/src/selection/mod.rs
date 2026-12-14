use crate::buffer::BufferId;
use crate::text::{PageTextData, merge_line_union_rects, normalize_selected_text};

#[derive(Debug, Clone, PartialEq)]
pub struct SelectionState {
    pub buffer_id: BufferId,
    pub reload_epoch: u64,
    pub page_idx: u32,
    pub anchor_idx: usize,
    pub head_idx: usize,
    pub is_dragging: bool,
}

impl SelectionState {
    pub fn ordered_range(&self) -> (usize, usize) {
        if self.anchor_idx <= self.head_idx {
            (self.anchor_idx, self.head_idx)
        } else {
            (self.head_idx, self.anchor_idx)
        }
    }

    pub fn line_rects(&self, text: &PageTextData) -> Vec<[f32; 4]> {
        if text.chars.is_empty() {
            return Vec::new();
        }
        let (start, end) = self.ordered_range();
        let hi = end.min(text.chars.len().saturating_sub(1));
        if start > hi {
            return Vec::new();
        }
        merge_line_union_rects(&text.chars[start..=hi])
    }

    pub fn yank_text(&self, text: &PageTextData) -> String {
        if text.chars.is_empty() {
            return String::new();
        }
        let (start, end) = self.ordered_range();
        let hi = end.min(text.chars.len().saturating_sub(1));
        if start > hi {
            return String::new();
        }
        normalize_selected_text(&text.chars[start..=hi])
    }
}

/// Locate the nearest character index in `PageTextData` to normalized `[nx, ny]`.
pub fn hit_test_char(text: &PageTextData, nx: f32, ny: f32) -> Option<usize> {
    if text.chars.is_empty() {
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
