use super::super::*;

use crate::pane::visual::{
    OperatorRange, VisualKind, VisualPos, visual_caret_rect, visual_find, visual_range,
    visual_word_object,
};
use crate::text::merge_line_union_rects;

impl AppState {
    pub(super) fn visual_find_char(
        &mut self,
        c: char,
        forward: bool,
        till: bool,
        count: u32,
        effects: &mut Vec<EngineEffect>,
    ) {
        let Some(visual_state) = self.sel_vis.visual.clone() else {
            return;
        };
        let yank = visual_state.yank_pending;
        let origin = visual_state.cursor;
        let count = if yank {
            Self::visual_total_count(&visual_state, count)
        } else {
            count.max(1)
        };
        if let Some(v) = &mut self.sel_vis.visual {
            v.yank_pending = false;
        }
        let buffer_id = visual_state.buffer_id;
        let Some(text) = self
            .ensure_page_text(buffer_id, visual_state.cursor.page)
            .cloned()
        else {
            return;
        };
        if text.chars.is_empty() {
            return;
        }
        let repeat = c == '\0';
        let (ch, fwd, till2) = if repeat {
            let Some((lc, lf, lt)) = visual_state.find else {
                return;
            };
            (lc, forward == lf, lt)
        } else {
            if let Some(v) = &mut self.sel_vis.visual {
                v.find = Some((c, forward, till));
            }
            (c, forward, till)
        };
        let repeat_flag = repeat;
        let pos = visual_find(
            &text,
            visual_state.cursor.idx,
            ch,
            fwd,
            till2,
            repeat_flag,
            count,
        );
        if let Some(v) = &mut self.sel_vis.visual {
            v.cursor.idx = pos;
            v.curswant = -1.0;
        }
        if yank && pos != origin.idx {
            let range = if fwd {
                OperatorRange::Inclusive
            } else {
                OperatorRange::Exclusive
            };
            self.visual_yank_range(origin, range, effects);
        }
        self.finish_visual_move();
    }

    pub(super) fn visual_select_word(
        &mut self,
        big: bool,
        around: bool,
        count: u32,
        effects: &mut Vec<EngineEffect>,
    ) {
        let Some(visual_state) = self.sel_vis.visual.clone() else {
            return;
        };
        let yank = visual_state.yank_pending;
        let count = if yank {
            Self::visual_total_count(&visual_state, count)
        } else {
            count
        };
        let buffer_id = visual_state.buffer_id;
        let page = visual_state.cursor.page;
        if let Some(v) = &mut self.sel_vis.visual {
            v.yank_pending = false;
        }
        let Some(text) = self.ensure_page_text_arc(buffer_id, page) else {
            tracing::trace!(?buffer_id, page, "visual text object skipped: no page text");
            return;
        };
        if text.chars.is_empty() {
            return;
        }
        let (first, last) = visual_word_object(&text, visual_state.cursor.idx, big, around, count);
        if yank {
            let first_pos = VisualPos { page, idx: first };
            self.visual_copy_range(first_pos, VisualPos { page, idx: last }, false, effects);
            if let Some(v) = &mut self.sel_vis.visual {
                v.flash = Some((first_pos, VisualPos { page, idx: last }));
                v.cursor = first_pos;
                v.anchor = first_pos;
                v.curswant = -1.0;
            }
            self.visual_ensure_visible();
            self.schedule_renders_for_slot(self.active_slot);
            return;
        }
        if let Some(v) = &mut self.sel_vis.visual {
            v.kind = VisualKind::Char;
            v.anchor = VisualPos { page, idx: first };
            v.cursor = VisualPos { page, idx: last };
            v.curswant = -1.0;
        }
        self.visual_ensure_visible();
        self.refresh_selection_or_search_flag();
        self.schedule_renders_for_slot(self.active_slot);
    }

    /// Paragraph text object (`ip` / `ap`): selects the contiguous MuPDF text
    /// block (`block_idx`) containing the visual cursor.
    pub(super) fn visual_select_paragraph(&mut self, count: u32, effects: &mut Vec<EngineEffect>) {
        let Some(visual_state) = self.sel_vis.visual.clone() else {
            return;
        };
        let yank = visual_state.yank_pending;
        let count = if yank {
            visual_state.yank_count.saturating_mul(count.max(1))
        } else {
            count.max(1)
        };
        let buffer_id = visual_state.buffer_id;
        let page = visual_state.cursor.page;
        if let Some(v) = &mut self.sel_vis.visual {
            v.yank_pending = false;
        }
        let Some(text) = self.ensure_page_text_arc(buffer_id, page) else {
            tracing::trace!(?buffer_id, page, "visual text object skipped: no page text");
            return;
        };
        if text.chars.is_empty() {
            return;
        }
        let cur = visual_state.cursor.idx.min(text.chars.len() - 1);
        let start_block = text.chars[cur].block_idx;
        let first = text
            .chars
            .iter()
            .position(|c| c.block_idx == start_block)
            .unwrap_or(cur);
        let mut last = cur;
        let mut blocks_seen = 1u32;
        let mut cur_block = start_block;
        for (i, ch) in text.chars.iter().enumerate().skip(first) {
            if ch.block_idx != cur_block {
                if blocks_seen >= count.max(1) {
                    break;
                }
                cur_block = ch.block_idx;
                blocks_seen += 1;
            }
            last = i;
        }
        self.apply_visual_object_span(page, first, last, yank, effects);
    }

    /// Sentence text object (`is` / `as`) in visual mode.
    pub(super) fn visual_select_sentence(
        &mut self,
        around: bool,
        count: u32,
        effects: &mut Vec<EngineEffect>,
    ) {
        let Some(visual_state) = self.sel_vis.visual.clone() else {
            return;
        };
        let yank = visual_state.yank_pending;
        let count = if yank {
            visual_state.yank_count.saturating_mul(count.max(1))
        } else {
            count.max(1)
        };
        let buffer_id = visual_state.buffer_id;
        let page = visual_state.cursor.page;
        if let Some(v) = &mut self.sel_vis.visual {
            v.yank_pending = false;
        }
        let Some(text) = self.ensure_page_text_arc(buffer_id, page) else {
            tracing::trace!(?buffer_id, page, "visual text object skipped: no page text");
            return;
        };
        if text.chars.is_empty() {
            return;
        }
        let n = text.chars.len();
        let cur = visual_state.cursor.idx.min(n - 1);
        let is_term = |c: char| matches!(c, '.' | '!' | '?');
        let start_block = text.chars[cur].block_idx;
        let mut first = cur;
        while first > 0 {
            let prev = &text.chars[first - 1];
            if prev.block_idx != start_block || is_term(prev.ch) {
                break;
            }
            first -= 1;
        }
        while first < cur && text.chars[first].ch.is_whitespace() {
            first += 1;
        }
        let mut last = cur;
        let mut remaining = count;
        while last + 1 < n {
            let ch = text.chars[last].ch;
            if is_term(ch) {
                remaining -= 1;
                if remaining == 0 {
                    break;
                }
            } else if text.chars[last + 1].block_idx != text.chars[last].block_idx {
                remaining = remaining.saturating_sub(1);
                if remaining == 0 {
                    break;
                }
            }
            last += 1;
        }
        if around {
            while last + 1 < n
                && text.chars[last + 1].block_idx == text.chars[last].block_idx
                && text.chars[last + 1].ch.is_whitespace()
            {
                last += 1;
            }
        }
        self.apply_visual_object_span(page, first, last, yank, effects);
    }

    /// Delimited quote/bracket text object (`i"` / `a"` / `i(` / `a(` / `i[` / `a[` / `i{` / `a{`).
    pub(super) fn visual_select_delimited(
        &mut self,
        open: char,
        close: char,
        around: bool,
        effects: &mut Vec<EngineEffect>,
    ) {
        let Some(visual_state) = self.sel_vis.visual.clone() else {
            return;
        };
        let yank = visual_state.yank_pending;
        let buffer_id = visual_state.buffer_id;
        let page = visual_state.cursor.page;
        if let Some(v) = &mut self.sel_vis.visual {
            v.yank_pending = false;
        }
        let Some(text) = self.ensure_page_text_arc(buffer_id, page) else {
            tracing::trace!(?buffer_id, page, "visual text object skipped: no page text");
            return;
        };
        if text.chars.is_empty() {
            return;
        }
        let n = text.chars.len();
        let cur = visual_state.cursor.idx.min(n - 1);
        let (left, right) = if open == close {
            let l = (0..=cur).rev().find(|&i| text.chars[i].ch == open);
            let r = (cur + 1..n).find(|&i| text.chars[i].ch == close);
            match (l, r) {
                (Some(l), Some(r)) => (l, r),
                _ => return,
            }
        } else {
            let mut depth = 0i32;
            let mut l_found = None;
            for i in (0..=cur).rev() {
                let ch = text.chars[i].ch;
                if ch == close && i != cur {
                    depth += 1;
                } else if ch == open {
                    if depth == 0 {
                        l_found = Some(i);
                        break;
                    }
                    depth -= 1;
                }
            }
            let Some(l) = l_found else {
                return;
            };
            let mut depth = 0i32;
            let mut r_found = None;
            for i in (l + 1)..n {
                let ch = text.chars[i].ch;
                if ch == open {
                    depth += 1;
                } else if ch == close {
                    if depth == 0 {
                        r_found = Some(i);
                        break;
                    }
                    depth -= 1;
                }
            }
            let Some(r) = r_found else {
                return;
            };
            (l, r)
        };
        let (first, last) = if around {
            (left, right)
        } else if left < right.saturating_sub(1) {
            (left + 1, right - 1)
        } else {
            return;
        };
        self.apply_visual_object_span(page, first, last, yank, effects);
    }

    fn apply_visual_object_span(
        &mut self,
        page: u32,
        first: usize,
        last: usize,
        yank: bool,
        effects: &mut Vec<EngineEffect>,
    ) {
        if yank {
            let first_pos = VisualPos { page, idx: first };
            self.visual_copy_range(first_pos, VisualPos { page, idx: last }, false, effects);
            if let Some(v) = &mut self.sel_vis.visual {
                v.flash = Some((first_pos, VisualPos { page, idx: last }));
                v.cursor = first_pos;
                v.anchor = first_pos;
                v.curswant = -1.0;
            }
            self.visual_ensure_visible();
            self.schedule_renders_for_slot(self.active_slot);
            return;
        }
        if let Some(v) = &mut self.sel_vis.visual {
            v.kind = VisualKind::Char;
            v.anchor = VisualPos { page, idx: first };
            v.cursor = VisualPos { page, idx: last };
            v.curswant = -1.0;
        }
        self.visual_ensure_visible();
        self.refresh_selection_or_search_flag();
        self.schedule_renders_for_slot(self.active_slot);
    }

    /// Set a bookmark register (`m<a-z>`) at the current visual cursor position.
    pub(super) fn visual_set_mark(&mut self, register: char) {
        let Some(v) = self.sel_vis.visual.clone() else {
            return;
        };
        let Some(buffer) = self.buffers.get(v.buffer_id) else {
            return;
        };
        let path = buffer.path.clone();
        let title = buffer.title.clone();
        let (norm_x, norm_y) = self
            .ensure_page_text_arc(v.buffer_id, v.cursor.page)
            .and_then(|t| {
                t.chars
                    .get(v.cursor.idx)
                    .map(|c| (c.rect_norm[0], c.rect_norm[1]))
            })
            .unwrap_or((0.0, 0.0));
        let scope_path = register.is_ascii_lowercase().then(|| path.clone());
        let entry = crate::bookmarks::BookmarkEntry {
            scope_path,
            register,
            target_path: path,
            title,
            label: format!("p.{}", v.cursor.page + 1),
            page: v.cursor.page,
            norm_y,
            norm_x,
            updated_at: self.clock.unix_secs(),
        };
        self.user.bookmarks.insert(entry.clone());
        if let Some(store) = &self.store {
            store.upsert_bookmark(entry);
        }
        self.toast_info(
            format!("Mark '{register}' set"),
            format!("p.{}", v.cursor.page + 1),
        );
    }

    /// Jump/extend the visual cursor to a mark register (`'<a-z>` / `` `<a-z> ``).
    pub(super) fn visual_jump_mark(&mut self, register: char) {
        let Some(v) = self.sel_vis.visual.clone() else {
            return;
        };
        let Some(path) = self.buffers.get(v.buffer_id).map(|b| b.path.clone()) else {
            return;
        };
        let entry = if register.is_ascii_lowercase() {
            self.user
                .bookmarks
                .get_for_doc(Some(&path), register)
                .cloned()
        } else {
            self.user
                .bookmarks
                .get_for_doc(None, register)
                .filter(|b| b.target_path == path)
                .cloned()
        };
        let Some(entry) = entry else {
            tracing::debug!(register = %register, "visual_jump_mark skipped: mark not set in document");
            self.toast_warn(
                format!("Mark '{register}' not set"),
                "No mark in current document",
            );
            return;
        };
        let target_idx = self
            .ensure_page_text_arc(v.buffer_id, entry.page)
            .map(|t| crate::pane::visual::visual_index_at(&t, entry.norm_x, entry.norm_y))
            .unwrap_or(0);
        if let Some(vis) = &mut self.sel_vis.visual {
            vis.yank_pending = false;
            vis.cursor = VisualPos {
                page: entry.page,
                idx: target_idx,
            };
            if vis.kind == VisualKind::Caret {
                vis.anchor = vis.cursor;
            }
            vis.curswant = -1.0;
        }
        self.visual_ensure_visible();
        self.schedule_renders_for_slot(self.active_slot);
    }

    pub(in crate::engine) fn visual_ensure_visible(&mut self) {
        let Some(visual_state) = self.sel_vis.visual.clone() else {
            return;
        };
        let slot = self.active_slot;
        let (buffer_id, active_page, anchor, just_jumped, last_viewport, view) = {
            let pane = self.layout.active_pane(slot);
            let Some(buffer_id) = pane.buffer_id else {
                return;
            };
            (
                buffer_id,
                pane.active_page,
                pane.anchor,
                pane.just_jumped,
                pane.last_viewport,
                pane.effective_view(),
            )
        };
        if visual_state.buffer_id != buffer_id {
            return;
        }
        let caret_page = visual_state.cursor.page;
        let text = self.ensure_page_text_arc(buffer_id, caret_page);
        let caret_norm_y = text
            .as_ref()
            .filter(|t| !t.chars.is_empty())
            .map(|t| {
                let rect = visual_caret_rect(t, visual_state.cursor.idx.min(t.chars.len() - 1));
                rect[1]
            })
            .unwrap_or(0.0);
        if caret_page != active_page {
            self.jump_to_page(slot, caret_page, caret_norm_y, false);
            return;
        }
        // Same page: scroll when the caret leaves the viewport window.
        let (viewport_w, viewport_h) = last_viewport;
        if viewport_h <= 0.0 {
            return;
        }
        let metrics = self.layout_metrics();
        let (active_page, new_anchor, visible_pages) = {
            let Some(buffer) = self.buffers.get(buffer_id) else {
                return;
            };
            let layout = compute_layout_with_metrics(
                buffer,
                &view,
                anchor,
                just_jumped,
                viewport_w,
                viewport_h,
                metrics,
            );
            let Some(row) = layout
                .rows
                .iter()
                .find(|r| r.pages.iter().any(|p| p.page_idx == caret_page))
            else {
                return;
            };
            let caret_doc_y = row.doc_y + caret_norm_y * row.height_px;
            let margin = (row.height_px * 0.05).min(60.0);
            let anchor = if caret_doc_y < layout.scroll_y + margin
                || caret_doc_y > layout.scroll_y + viewport_h - margin
            {
                let target = (caret_doc_y - viewport_h * 0.35).clamp(0.0, layout.scroll_limits().1);
                Some(crate::pane::layout::anchor_from_scroll(
                    &layout,
                    view.scroll_mode,
                    layout.scroll_x,
                    target,
                ))
            } else {
                None
            };
            let visible_pages = layout.visible_page_indices();
            (layout.active_page, anchor, visible_pages)
        };
        if let Some(anchor) = new_anchor {
            let pane_mut = self.layout.active_pane_mut(slot);
            pane_mut.anchor = anchor;
            pane_mut.active_page = active_page;
            pane_mut.just_jumped = false;
            pane_mut.stop_smooth_scroll();
        }
        // Ensure texts for selection pages inside the viewport are cached
        // so their highlight rects can render.
        if let Some((first, last)) = self.visual_bounds() {
            for page in first.page..=last.page {
                if visible_pages.contains(&page) {
                    let _ = self.ensure_page_text(buffer_id, page);
                }
            }
        }
    }

    /// Selection rects (normalized) for one page plus the caret rect.
    pub fn visual_page_rects(
        &self,
        buffer_id: BufferId,
        page_idx: u32,
    ) -> (Vec<[f32; 4]>, Option<[f32; 4]>) {
        let Some(visual_state) = &self.sel_vis.visual else {
            return (Vec::new(), None);
        };
        if visual_state.buffer_id != buffer_id {
            return (Vec::new(), None);
        }
        let Some(buffer) = self.buffers.get(buffer_id) else {
            return (Vec::new(), None);
        };
        let page_key = buffer.page_key(page_idx);
        let Some(text) = self.caches.text_cache.peek(&page_key) else {
            return (Vec::new(), None);
        };
        if text.chars.is_empty() {
            return (Vec::new(), None);
        }
        let mut rects = Vec::new();
        let range = if visual_state.has_selection() {
            Some(Self::visual_selection_bounds(visual_state))
        } else {
            visual_state.flash
        };
        if let Some((first, last)) = range
            && page_idx >= first.page
            && page_idx <= last.page
        {
            let from = if page_idx == first.page { first.idx } else { 0 };
            let to = if page_idx == last.page {
                last.idx
            } else {
                text.chars.len() - 1
            };
            let (mut lo, mut hi) = (from.min(to), from.max(to));
            if visual_state.has_selection() && visual_state.kind == VisualKind::Line {
                lo = visual_range(text, VisualKind::Line, lo, lo).0;
                hi = visual_range(text, VisualKind::Line, hi, hi).1;
            }
            lo = lo.min(text.chars.len() - 1);
            hi = hi.min(text.chars.len() - 1);
            if lo <= hi {
                rects = merge_line_union_rects(&text.chars[lo..=hi]);
            }
        }
        let caret = if visual_state.cursor.page == page_idx {
            Some(visual_caret_rect(text, visual_state.cursor.idx))
        } else {
            None
        };
        (rects, caret)
    }
}
