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
        let Some(visual_state) = self.visual.clone() else {
            return;
        };
        let yank = visual_state.yank_pending;
        let origin = visual_state.cursor;
        let count = if yank {
            Self::visual_total_count(&visual_state, count)
        } else {
            count.max(1)
        };
        if let Some(v) = &mut self.visual {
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
            if let Some(v) = &mut self.visual {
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
        if let Some(v) = &mut self.visual {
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
        let Some(visual_state) = self.visual.clone() else {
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
        if let Some(v) = &mut self.visual {
            v.yank_pending = false;
        }
        let Some(text) = self.ensure_page_text(buffer_id, page).cloned() else {
            return;
        };
        if text.chars.is_empty() {
            return;
        }
        let (first, last) = visual_word_object(&text, visual_state.cursor.idx, big, around, count);
        if yank {
            let first_pos = VisualPos { page, idx: first };
            self.visual_copy_range(first_pos, VisualPos { page, idx: last }, false, effects);
            if let Some(v) = &mut self.visual {
                v.flash = Some((first_pos, VisualPos { page, idx: last }));
                v.cursor = first_pos;
                v.anchor = first_pos;
                v.curswant = -1.0;
            }
            self.visual_ensure_visible();
            self.schedule_renders_for_slot(self.active_slot);
            return;
        }
        if let Some(v) = &mut self.visual {
            v.kind = VisualKind::Char;
            v.anchor = VisualPos { page, idx: first };
            v.cursor = VisualPos { page, idx: last };
            v.curswant = -1.0;
        }
        self.visual_ensure_visible();
        self.refresh_selection_or_search_flag();
        self.schedule_renders_for_slot(self.active_slot);
    }

    pub(in crate::engine) fn visual_ensure_visible(&mut self) {
        let Some(visual_state) = self.visual.clone() else {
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
        let text = self.ensure_page_text(buffer_id, caret_page).cloned();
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
                let target = (caret_doc_y - viewport_h * 0.35).clamp(
                    0.0,
                    (layout.total_height_px + layout.overscroll_px - viewport_h).max(0.0),
                );
                Some(crate::pane::layout::anchor_from_scroll(
                    &layout,
                    view.scroll_mode,
                    layout.scroll_x,
                    target,
                ))
            } else {
                None
            };
            // Pages intersecting the viewport, for text preloading below.
            let visible_pages: Vec<u32> = layout
                .rows
                .iter()
                .filter(|r| {
                    r.doc_y + r.height_px >= layout.scroll_y
                        && r.doc_y <= layout.scroll_y + viewport_h
                })
                .flat_map(|r| r.pages.iter().map(|pg| pg.page_idx))
                .collect();
            (layout.active_page, anchor, visible_pages)
        };
        if let Some(anchor) = new_anchor {
            let pane_mut = self.layout.active_pane_mut(slot);
            pane_mut.anchor = anchor;
            pane_mut.active_page = active_page;
            pane_mut.just_jumped = false;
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
        let Some(visual_state) = &self.visual else {
            return (Vec::new(), None);
        };
        if visual_state.buffer_id != buffer_id {
            return (Vec::new(), None);
        }
        let Some(buffer) = self.buffers.get(buffer_id) else {
            return (Vec::new(), None);
        };
        let page_key = buffer.page_key(page_idx);
        let Some(text) = self.text_cache.peek(&page_key) else {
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
