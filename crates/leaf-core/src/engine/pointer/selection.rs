use super::super::*;
use crate::pane::visual::{VisualKind, VisualPos};

impl AppState {
    /// Run one auto-scroll step for whichever drag selection (mouse or
    /// visual) is near a pane edge, re-scheduling the tick while active.
    pub fn pointer_edge_step(&mut self, pane_id: PaneId) {
        let stepped = self.selection_edge_step(pane_id) || self.visual_edge_step(pane_id);
        if stepped {
            let delay_ms = crate::config::constants::EDGE_SCROLL_MS;
            self.pending_effects
                .push(EngineEffect::ScheduleSelectionEdgeTick { pane_id, delay_ms });
        }
    }

    pub fn visual_edge_dir(&self, pane_id: PaneId) -> Option<i32> {
        if self.mode() != InputMode::Visual || self.pointer.drag_origin.is_none() {
            return None;
        }
        self.pane_edge_dir(pane_id)
    }

    /// One visual-drag edge step: scroll toward the held edge and
    /// extend the caret head to the text now under the pointer.
    pub fn visual_edge_step(&mut self, pane_id: PaneId) -> bool {
        let Some(dir) = self.visual_edge_dir(pane_id) else {
            return false;
        };
        let Some(slot) = self.slot_for_pane_id(pane_id) else {
            return false;
        };
        self.scroll_toward_pane_edge(slot, dir);
        if let Some(pos) = self.pointer.last_pane_cursor_pos
            && let Some((page_key, nx, ny)) = self.page_point_at_pane_pos(slot, pos)
            && self.move_visual_cursor_to_point(&page_key, nx, ny)
        {
            self.visual_ensure_visible();
        }
        self.visual_edge_dir(pane_id).is_some()
    }

    /// Gather yank text across every page the selection spans
    /// (segments joined with newlines).
    pub fn selection_yank_text(&mut self, sel: &SelectionState) -> Option<String> {
        let ((p0, _), (p1, _)) = sel.ordered();
        let mut parts: Vec<String> = Vec::new();
        for page in p0..=p1 {
            // A page whose text lookup fails (e.g. selection outlived
            // a page-count shrink) is skipped, not fatal to the yank.
            let Some(text) = self.ensure_page_text(sel.version.buffer_id, page) else {
                continue;
            };
            if text.chars.is_empty() {
                continue;
            }
            let Some((start, end)) = sel.segment_range(page) else {
                continue;
            };
            let hi = end.min(text.chars.len().saturating_sub(1));
            if start > hi {
                continue;
            }
            let seg = crate::text::normalize_selected_text(&text.chars[start..=hi]);
            if !seg.is_empty() {
                parts.push(seg);
            }
        }
        if parts.is_empty() {
            None
        } else {
            Some(parts.join("\n"))
        }
    }

    /// Selection edge auto-scroll state: Some(dir) while a drag
    /// selection's pointer is within 28px of the pane's top/bottom.
    pub fn selection_edge_dir(&self, pane_id: PaneId) -> Option<i32> {
        let sel = self.sel_vis.selection.as_ref()?;
        if !sel.is_dragging {
            return None;
        }
        self.pane_edge_dir(pane_id)
    }

    /// One edge step: scroll toward the held edge and extend the selection
    /// head to the text now under the pointer. Returns true while still in
    /// the edge zone (caller re-arms the timer).
    pub fn selection_edge_step(&mut self, pane_id: PaneId) -> bool {
        let Some(dir) = self.selection_edge_dir(pane_id) else {
            return false;
        };
        let Some(slot) = self.slot_for_pane_id(pane_id) else {
            return false;
        };
        self.scroll_toward_pane_edge(slot, dir);
        // Extend/retract the head to whatever text is now under the
        // stationary pointer after the scroll.
        if let Some(pos) = self.pointer.last_pane_cursor_pos
            && let Some((page_key, nx, ny)) = self.page_point_at_pane_pos(slot, pos)
        {
            self.move_selection_head_to_point(&page_key, nx, ny);
        }
        self.refresh_selection_or_search_flag();
        self.selection_edge_dir(pane_id).is_some()
    }

    /// Click multiplicity cycles 1 -> 2 -> 3 -> 1 for presses within
    /// the double-click window/radius (pure; callers store it).
    pub(super) fn click_count_for(
        &self,
        pane_id: PaneId,
        pane_pos: (f32, f32),
        now: Instant,
    ) -> u8 {
        match self.pointer.click_state {
            Some((prev_t, prev_pane, prev_pos, prev_count))
                if prev_pane == pane_id
                    && now.duration_since(prev_t)
                        <= Duration::from_millis(crate::config::constants::DOUBLE_CLICK_MS)
                    && (pane_pos.0 - prev_pos.0).hypot(pane_pos.1 - prev_pos.1)
                        <= crate::config::constants::DOUBLE_CLICK_PX =>
            {
                (prev_count % 3) + 1
            }
            _ => 1,
        }
    }

    /// Some(-1/1) while the last pointer position is within the
    /// pane's top/bottom edge zone, for `pane_id`.
    fn pane_edge_dir(&self, pane_id: PaneId) -> Option<i32> {
        let pos = self.pointer.last_pane_cursor_pos?;
        let slot = self.slot_for_pane_id(pane_id)?;
        let pane = self.layout.active_pane(slot);
        if pane.id != pane_id {
            return None;
        }
        let viewport_h = pane.last_viewport.1;
        let edge_px = crate::config::constants::EDGE_SCROLL_PX;
        if pos.1 < edge_px {
            Some(-1)
        } else if pos.1 > viewport_h - edge_px {
            Some(1)
        } else {
            None
        }
    }

    /// One edge auto-scroll step in `slot` toward `dir`, plus the
    /// render scheduling every edge step needs.
    fn scroll_toward_pane_edge(&mut self, slot: SplitSlot, dir: i32) {
        let (viewport_h, view) = {
            let pane = self.layout.active_pane(slot);
            (pane.last_viewport.1, pane.effective_view())
        };
        match view.scroll_mode {
            ScrollMode::Paged => self.turn_row(slot, dir as isize),
            ScrollMode::Continuous => {
                let step = (viewport_h * crate::config::constants::EDGE_STEP_RATIO)
                    .max(view.scroll_step_px);
                self.scroll_pane_by(slot, 0.0, dir as f32 * step);
            }
        }
        self.schedule_renders_for_slot(slot);
    }

    /// Place the visual cursor at the char under page-relative (`nx`, `ny`)
    /// when `page_key`'s buffer matches; returns true when moved.
    pub(super) fn move_visual_cursor_to_point(
        &mut self,
        page_key: &crate::buffer::PageKey,
        nx: f32,
        ny: f32,
    ) -> bool {
        let matches_buffer = self
            .sel_vis
            .visual
            .as_ref()
            .is_some_and(|v| v.buffer_id == page_key.version.buffer_id);
        if !matches_buffer {
            return false;
        }
        let Some(text) = self.ensure_page_text(page_key.version.buffer_id, page_key.page) else {
            return false;
        };
        let Some(idx) = hit_test_char(text, nx, ny) else {
            return false;
        };
        if let Some(v) = &mut self.sel_vis.visual {
            v.cursor = VisualPos {
                page: page_key.page,
                idx,
            };
            if v.kind == VisualKind::Caret {
                v.anchor = v.cursor;
            }
            v.curswant = -1.0;
        }
        true
    }

    /// Move the dragging selection's head to the char under page-relative
    /// (`nx`, `ny`) when `page_key` is the selection's version; returns true
    /// when moved.
    pub(super) fn move_selection_head_to_point(
        &mut self,
        page_key: &crate::buffer::PageKey,
        nx: f32,
        ny: f32,
    ) -> bool {
        let head_ok = self
            .sel_vis
            .selection
            .as_ref()
            .is_some_and(|sel| sel.is_dragging && sel.version == page_key.version);
        if !head_ok {
            return false;
        }
        let Some(text) = self.ensure_page_text(page_key.version.buffer_id, page_key.page) else {
            return false;
        };
        let Some(idx) = hit_test_char(text, nx, ny) else {
            return false;
        };
        if let Some(sel) = &mut self.sel_vis.selection {
            sel.head_page = page_key.page;
            sel.head_idx = idx;
        }
        true
    }

    /// Record `text` in the yank ring and queue it for the clipboard.
    /// Returns its char count (for "N chars" toasts).
    pub(in crate::engine) fn yank_to_clipboard(
        &mut self,
        text: String,
        effects: &mut Vec<EngineEffect>,
    ) -> usize {
        let char_count = text.chars().count();
        self.record_yank(text.clone());
        effects.push(EngineEffect::CopyToClipboard(text));
        char_count
    }

    pub fn yank_selection(&mut self) {
        let Some(sel) = self.sel_vis.selection.clone() else {
            return;
        };
        if self.active_pane().buffer_id != Some(sel.version.buffer_id) {
            tracing::warn!(sel_buffer = ?sel.version.buffer_id, active_buffer = ?self.active_pane().buffer_id, "clearing stale selection belonging to another document");
            self.sel_vis.selection = None;
            self.refresh_selection_or_search_flag();
            self.toast_warn(
                "Selection cleared",
                "Selection belonged to another document",
            );
            return;
        }
        let Some(yanked) = self.selection_yank_text(&sel) else {
            return;
        };
        if yanked.is_empty() {
            return;
        }
        let mut effects = Vec::new();
        let yank_chars = self.yank_to_clipboard(yanked, &mut effects);
        self.pending_effects.extend(effects);
        self.sel_vis.selection = None;
        self.refresh_selection_or_search_flag();
        self.toast_ok("Yanked selection", format!("{yank_chars} chars"));
    }

    pub fn record_yank(&mut self, text: String) {
        let (src_path, src_page) = {
            let pane = self.active_pane();
            (
                self.active_buffer().map(|b| b.path.clone()),
                pane.active_page,
            )
        };
        if let Some(store) = &self.store {
            store.push_yank(text.clone(), src_path, src_page);
        }
        self.sel_vis.yank_ring.retain(|s| s != &text);
        self.sel_vis.yank_ring.insert(0, text);
        if self.sel_vis.yank_ring.len() > 200 {
            self.sel_vis.yank_ring.truncate(200);
        }
    }

    pub fn selection_line_rects(&self, page_key: &crate::buffer::PageKey) -> Vec<[f32; 4]> {
        let page_idx = page_key.page;
        let Some(sel) = &self.sel_vis.selection else {
            return Vec::new();
        };
        if sel.version != page_key.version || sel.segment_range(page_idx).is_none() {
            return Vec::new();
        }
        self.caches
            .text_cache
            .peek(page_key)
            .map(|text| sel.line_rects(page_idx, text))
            .unwrap_or_default()
    }
}
