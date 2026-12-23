use std::collections::HashSet;

use super::*;

/// Difference category for Smart Document Diff overlays in Dual Split.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffKind {
    Changed,
    OnlyHere,
}

impl AppState {
    pub fn diff_active(&self) -> bool {
        self.diff_mode && self.layout.is_dual()
    }

    pub fn diff_toggle(&mut self) {
        if !self.layout.is_dual() {
            self.push_toast(
                NotifySeverity::Warn,
                "Diff requires Dual Split",
                "Open two documents side-by-side first (SPC w v)",
            );
            return;
        }
        self.diff_mode = !self.diff_mode;
        if self.diff_mode {
            self.sync_scroll = true;
            for slot in [SplitSlot::Primary, SplitSlot::Secondary] {
                if let Some(bid) = self.layout.active_pane(slot).buffer_id {
                    let page = self.layout.active_pane(slot).active_page;
                    let _ = self.ensure_page_text_arc(bid, page);
                }
            }
            self.push_toast(
                NotifySeverity::Ok,
                "Document diff ON",
                "Highlighting line differences across split panes (sync scroll enabled)",
            );
        } else {
            self.push_toast(NotifySeverity::Info, "Document diff OFF", "");
        }
    }

    /// Compute diff highlight rectangles for `pane_id` on `page_idx` by comparing
    /// normalized text lines against the sibling split pane's corresponding page.
    pub fn diff_rects_for_pane(&self, pane_id: PaneId, page_idx: u32) -> Vec<([f32; 4], DiffKind)> {
        if !self.diff_active() {
            return Vec::new();
        }
        let Some(slot) = self.slot_for_pane_id(pane_id) else {
            return Vec::new();
        };
        let other_slot = match slot {
            SplitSlot::Primary => SplitSlot::Secondary,
            SplitSlot::Secondary => SplitSlot::Primary,
        };
        let pane = self.layout.active_pane(slot);
        let other = self.layout.active_pane(other_slot);
        let (Some(bid), Some(other_bid)) = (pane.buffer_id, other.buffer_id) else {
            return Vec::new();
        };
        let (Some(buf), Some(other_buf)) = (self.buffers.get(bid), self.buffers.get(other_bid))
        else {
            return Vec::new();
        };
        let page_key = buf.page_key(page_idx);
        let other_page = page_idx.min(other_buf.page_count().saturating_sub(1) as u32);
        let other_key = other_buf.page_key(other_page);
        let (Some(text_a), Some(text_b)) = (
            self.text_cache.peek(&page_key),
            self.text_cache.peek(&other_key),
        ) else {
            return Vec::new();
        };

        let lines_a = extract_diff_lines(text_a);
        let lines_b = extract_diff_lines(text_b);
        let set_b: HashSet<&str> = lines_b.iter().map(|(s, _)| s.as_str()).collect();

        let mut out = Vec::new();
        for (idx, (line_str, rect)) in lines_a.iter().enumerate() {
            if !set_b.contains(line_str.as_str()) {
                let kind = if lines_b.get(idx).is_some() {
                    DiffKind::Changed
                } else {
                    DiffKind::OnlyHere
                };
                out.push((*rect, kind));
            }
        }
        out
    }

    /// Jump to the next or previous page whose text differs between Primary and Secondary.
    pub fn diff_step_page(&mut self, forward: bool) {
        if !self.diff_active() {
            self.push_toast(
                NotifySeverity::Warn,
                "Diff not active",
                "Enable diff mode first (:diff.toggle)",
            );
            return;
        }
        let (Some(bid_a), Some(bid_b)) = (
            self.layout.active_pane(SplitSlot::Primary).buffer_id,
            self.layout.active_pane(SplitSlot::Secondary).buffer_id,
        ) else {
            return;
        };
        let max_pages = self
            .buffers
            .get(bid_a)
            .map(|b| b.page_count())
            .unwrap_or(0)
            .max(self.buffers.get(bid_b).map(|b| b.page_count()).unwrap_or(0));
        if max_pages <= 1 {
            return;
        }
        let cur = self.active_pane().active_page as usize;
        let scan: Vec<usize> = if forward {
            (cur + 1..max_pages).collect()
        } else {
            (0..cur).rev().collect()
        };
        for p in scan {
            let pa = p.min(
                self.buffers
                    .get(bid_a)
                    .map(|b| b.page_count().saturating_sub(1))
                    .unwrap_or(0),
            ) as u32;
            let pb = p.min(
                self.buffers
                    .get(bid_b)
                    .map(|b| b.page_count().saturating_sub(1))
                    .unwrap_or(0),
            ) as u32;
            let la = self
                .ensure_page_text_arc(bid_a, pa)
                .map(|t| extract_diff_lines(&t))
                .unwrap_or_default();
            let lb = self
                .ensure_page_text_arc(bid_b, pb)
                .map(|t| extract_diff_lines(&t))
                .unwrap_or_default();
            let differs =
                la.len() != lb.len() || la.iter().zip(lb.iter()).any(|((a, _), (b, _))| a != b);
            if differs {
                self.jump_to_page(SplitSlot::Primary, pa, 0.0, true);
                self.jump_to_page(SplitSlot::Secondary, pb, 0.0, true);
                return;
            }
        }
        self.push_toast(
            NotifySeverity::Info,
            "No more differences",
            if forward {
                "Reached end of document"
            } else {
                "Reached start of document"
            },
        );
    }
}

fn extract_diff_lines(text: &crate::text::PageTextData) -> Vec<(String, [f32; 4])> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < text.chars.len() {
        let key = (text.chars[i].block_idx, text.chars[i].line_idx);
        let mut j = i + 1;
        while j < text.chars.len() && (text.chars[j].block_idx, text.chars[j].line_idx) == key {
            j += 1;
        }
        let line: String = text.chars[i..j]
            .iter()
            .map(|c| c.ch)
            .collect::<String>()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if !line.is_empty() {
            let rects = crate::text::merge_line_union_rects(&text.chars[i..j]);
            if let Some(&r) = rects.first() {
                out.push((line, r));
            }
        }
        i = j;
    }
    out
}
