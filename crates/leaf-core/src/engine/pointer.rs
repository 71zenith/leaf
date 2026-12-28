mod extract;
mod float;
mod selection;
mod spatial;

use super::*;
use crate::pane::visual::{VisualKind, VisualPos};

impl AppState {
    pub fn page_point_at_pane_pos(
        &self,
        slot: SplitSlot,
        pane_pos: (f32, f32),
    ) -> Option<(crate::buffer::PageKey, f32, f32)> {
        let layout = self.try_layout_for(slot)?;
        let pane = self.layout.active_pane(slot);
        let buffer_id = pane.buffer_id?;
        let buffer = self.buffers.get(buffer_id)?;
        let (viewport_w, viewport_h) = pane.last_viewport;
        let (px, py) = pane_pos;
        // Hit-test against the DISPLAY scroll (smooth offset included),
        // matching what is drawn this frame.
        let (display_scroll_x, display_scroll_y) =
            crate::pane::effective_display_scroll(pane, &layout, viewport_w, viewport_h);
        let doc_y = py + display_scroll_y;
        let start = layout
            .rows
            .partition_point(|r| r.doc_y + r.height_px < doc_y);
        for row in &layout.rows[start..] {
            if row.doc_y > doc_y {
                break;
            }
            for p in &row.pages {
                let left = p.doc_x - display_scroll_x;
                let top = p.doc_y - display_scroll_y;
                if px >= left && px <= left + p.width_px && py >= top && py <= top + p.height_px {
                    let page_key = buffer.page_key(p.page_idx);
                    let [cx, cy, cw, ch] = self.page_crop_uv(&page_key);
                    let vx = ((px - left) / p.width_px.max(1.0)).clamp(0.0, 1.0);
                    let vy = ((py - top) / p.height_px.max(1.0)).clamp(0.0, 1.0);
                    let nx = (cx + vx * cw).clamp(0.0, 1.0);
                    let ny = (cy + vy * ch).clamp(0.0, 1.0);
                    return Some((page_key, nx, ny));
                }
            }
        }
        None
    }

    pub fn link_at_pane_pos(&mut self, pane_id: PaneId, pane_pos: (f32, f32)) -> Option<PageLink> {
        self.link_at_pane_pos_inner(pane_id, pane_pos, true)
    }

    /// Passive hover link lookup: avoids triggering a synchronous main-thread
    /// EPUB layout when Worker 0 hasn't delivered `PageMetadataReady` yet.
    fn link_at_pane_pos_hover(
        &mut self,
        pane_id: PaneId,
        pane_pos: (f32, f32),
    ) -> Option<PageLink> {
        self.link_at_pane_pos_inner(pane_id, pane_pos, false)
    }

    fn link_at_pane_pos_inner(
        &mut self,
        pane_id: PaneId,
        pane_pos: (f32, f32),
        allow_sync_epub_open: bool,
    ) -> Option<PageLink> {
        let slot = self.slot_for_pane_id(pane_id)?;
        let (page_key, nx, ny) = self.page_point_at_pane_pos(slot, pane_pos)?;
        if !allow_sync_epub_open
            && !self.caches.link_cache.contains_key(&page_key)
            && !self.caches.main_docs.contains_key(&page_key.version)
            && self
                .buffers
                .get(page_key.version.buffer_id)
                .is_some_and(|b| b.format == DocFormat::Epub)
        {
            return None;
        }
        let links = self.ensure_page_links(page_key.version.buffer_id, page_key.page);
        links
            .iter()
            .find(|l| {
                nx >= l.rect_norm[0]
                    && nx <= l.rect_norm[2]
                    && ny >= l.rect_norm[1]
                    && ny <= l.rect_norm[3]
            })
            .cloned()
    }

    pub fn on_pane_pointer_moved_with_mods(
        &mut self,
        pane_id: PaneId,
        pane_pos: (f32, f32),
        mods: (bool, bool, bool),
    ) {
        if self.overlays.picker.is_some() {
            return;
        }
        self.pointer.last_pane_cursor_pos = Some(pane_pos);

        if self.mode() == InputMode::Magnify
            && let Some(slot) = self.slot_for_pane_id(pane_id)
            && slot == self.active_slot
        {
            if let Some((ox, oy)) = self.pointer.drag_origin
                && (pane_pos.0 - ox).powi(2) + (pane_pos.1 - oy).powi(2)
                    > crate::config::constants::CLICK_DRAG_PX.powi(2)
            {
                self.pointer.drag_moved = true;
            }
            let (viewport_w, viewport_h) = self.active_pane().last_viewport;
            if let Some(mag) = &mut self.overlays.magnify {
                mag.on_mouse_move(pane_pos, viewport_w, viewport_h);
            }
            self.schedule_renders_for_slot(slot);
            return;
        }

        if self.mode() == InputMode::RegionSelect {
            if let Some(reg) = &mut self.overlays.region_select
                && reg.pane_id == pane_id
                && reg.start_pos.is_some()
            {
                reg.cur_pos = Some(pane_pos);
            }
            return;
        }

        // Drag extends the visual head: 4px threshold for Char/Line (tremor
        // guard), Caret follows freely; edge auto-scroll applies.
        if self.mode() == InputMode::Visual {
            if let Some((ox, oy)) = self.pointer.drag_origin {
                let beyond = (pane_pos.0 - ox).powi(2) + (pane_pos.1 - oy).powi(2)
                    > crate::config::constants::CLICK_DRAG_PX.powi(2);
                if beyond {
                    self.pointer.drag_moved = true;
                }
                let is_caret = self
                    .sel_vis
                    .visual
                    .as_ref()
                    .is_some_and(|v| v.kind == VisualKind::Caret);
                if (self.pointer.drag_moved || is_caret)
                    && let Some(slot) = self.slot_for_pane_id(pane_id)
                    && let Some((page_key, nx, ny)) = self.page_point_at_pane_pos(slot, pane_pos)
                    && self.move_visual_cursor_to_point(&page_key, nx, ny)
                {
                    self.visual_ensure_visible();
                    self.schedule_renders_for_slot(slot);
                }
                if self.visual_edge_dir(pane_id).is_some() {
                    let delay_ms = crate::config::constants::EDGE_SCROLL_MS;
                    self.pending_effects
                        .push(EngineEffect::ScheduleSelectionEdgeTick { pane_id, delay_ms });
                }
            }
            return;
        }
        // Keyboard submodes own the pointer: no hover peeks, dict scans, or
        // drag extension under hint labels; a leftover drag selection stops.
        if matches!(
            self.mode(),
            InputMode::LinkHints | InputMode::MarkSet | InputMode::MarkJump
        ) {
            if let Some(sel) = &mut self.sel_vis.selection {
                sel.is_dragging = false;
            }
            return;
        }

        let prev_link = self.pointer.hovered_link.as_ref().map(|(_, l)| l.clone());
        let link = self.link_at_pane_pos_hover(pane_id, pane_pos);
        self.pointer.hovered_link = link.clone().map(|l| (pane_id, l));

        // 250ms hover grace bridge over link OR Tier 1 card.
        if let Some(l) = &link {
            let is_peekable =
                matches!(l.target, LinkTarget::Internal { .. }) || l.uri.contains('#');
            if is_peekable {
                // Identity is uri + source page + target + rect, not uri
                // alone: internal links commonly share `uri == ""`.
                let same_link = prev_link.as_ref().is_some_and(|p| {
                    p.uri == l.uri
                        && p.source_page == l.source_page
                        && p.target == l.target
                        && p.rect_norm == l.rect_norm
                }) && self
                    .overlays
                    .float
                    .as_ref()
                    .is_some_and(|f| f.tier == FloatTier::Hover);
                if same_link {
                    if let Some(f) = &mut self.overlays.float {
                        f.pointer_over_link = true;
                        self.overlays.hover_grace_seq += 1;
                        f.hover_seq = self.overlays.hover_grace_seq;
                    }
                } else if self
                    .overlays
                    .float
                    .as_ref()
                    .is_none_or(|f| f.tier == FloatTier::Hover)
                {
                    let anchor = self.link_rect_in_pane(pane_id, l).unwrap_or([
                        pane_pos.0,
                        pane_pos.1,
                        crate::config::constants::FLOAT_HOVER_ANCHOR_WIDTH,
                        crate::config::constants::FLOAT_HOVER_ANCHOR_HEIGHT,
                    ]);
                    self.open_link_peek_float(pane_id, l, anchor, FloatTier::Hover);
                }
            }
        } else if let Some(f) = &mut self.overlays.float
            && f.tier == FloatTier::Hover
            && f.pointer_over_link
        {
            f.pointer_over_link = false;
            if !f.pointer_over_card {
                self.overlays.hover_grace_seq += 1;
                f.hover_seq = self.overlays.hover_grace_seq;
                self.pending_effects
                    .push(EngineEffect::StartHoverGraceTimer(f.hover_seq));
            }
        }

        if link.is_none()
            && self
                .sel_vis
                .selection
                .as_ref()
                .is_none_or(|s| !s.is_dragging)
        {
            let mut effects = Vec::new();
            self.try_dict_hover_scan(pane_id, pane_pos, mods, &mut effects);
            self.pending_effects.extend(effects);
        }

        if let Some((ox, oy)) = self.pointer.drag_origin
            && !self.pointer.drag_moved
        {
            let dx = pane_pos.0 - ox;
            let dy = pane_pos.1 - oy;
            if dx * dx + dy * dy >= crate::config::constants::CLICK_DRAG_PX.powi(2) {
                self.pointer.drag_moved = true;
                // Dragging on an image/scanned page (no text layer) toasts
                // instead of starting a selection.
                if self
                    .sel_vis
                    .selection
                    .as_ref()
                    .is_none_or(|s| !s.is_dragging)
                    && let Some(slot) = self.slot_for_pane_id(pane_id)
                    && let Some((page_key, nx, ny)) = self.page_point_at_pane_pos(slot, pane_pos)
                {
                    if let Some(text) =
                        self.ensure_page_text(page_key.version.buffer_id, page_key.page)
                        && let Some(idx) = hit_test_char(text, nx, ny)
                    {
                        // Anchor at the press char when the drag
                        // started on a link (recorded at pointer-down).
                        let (anchor_page, anchor_idx) = match self.pointer.selection_press_anchor {
                            Some((press_key, pidx)) if press_key.version == page_key.version => {
                                (press_key.page, pidx)
                            }
                            _ => (page_key.page, idx),
                        };
                        self.sel_vis.selection = Some(SelectionState {
                            version: page_key.version,
                            anchor_page,
                            anchor_idx,
                            head_page: page_key.page,
                            head_idx: idx,
                            is_dragging: true,
                        });
                        self.refresh_selection_or_search_flag();
                    } else {
                        self.pointer.drag_origin = None;
                        self.toast_warn("No text layer", "No text layer — use OCR pipe");
                    }
                }
            }
        }

        if let Some(slot) = self.slot_for_pane_id(pane_id)
            && let Some((page_key, nx, ny)) = self.page_point_at_pane_pos(slot, pane_pos)
        {
            self.move_selection_head_to_point(&page_key, nx, ny);
        }
        if self.selection_edge_dir(pane_id).is_some() || self.visual_edge_dir(pane_id).is_some() {
            let delay_ms = crate::config::constants::EDGE_SCROLL_MS;
            self.pending_effects
                .push(EngineEffect::ScheduleSelectionEdgeTick { pane_id, delay_ms });
        }
    }

    pub fn on_pane_pointer_down(&mut self, pane_id: PaneId, pane_pos: (f32, f32)) {
        if self.overlays.picker.is_some() {
            return;
        }
        self.pointer.last_pane_cursor_pos = Some(pane_pos);

        if self.mode() == InputMode::RegionSelect {
            self.overlays.region_select = Some(RegionSelectState {
                pipe_name: self
                    .overlays
                    .region_select
                    .as_ref()
                    .and_then(|r| r.pipe_name.clone()),
                pane_id,
                start_pos: Some(pane_pos),
                cur_pos: Some(pane_pos),
            });
            return;
        }

        if self.mode() == InputMode::Magnify {
            // Plain click (no drag) exits magnify on release.
            self.pointer.drag_origin = Some(pane_pos);
            self.pointer.drag_moved = false;
            return;
        }
        if self.mode() == InputMode::Visual {
            // Mouse is first-class in Visual: click sets caret, double-click
            // selects word, drag extends. Reposition cancels pendings so they
            // cannot fire from the click.
            self.clear_visual_pendings();
            self.sel_vis.selection = None;
            self.refresh_selection_or_search_flag();
            self.pointer.drag_origin = Some(pane_pos);
            self.pointer.drag_moved = false;
            let now = self.clock.now();
            let click_count = self.click_count_for(pane_id, pane_pos, now);
            if let Some(slot) = self.slot_for_pane_id(pane_id)
                && let Some((page_key, nx, ny)) = self.page_point_at_pane_pos(slot, pane_pos)
                && self
                    .sel_vis
                    .visual
                    .as_ref()
                    .is_some_and(|v| v.buffer_id == page_key.version.buffer_id)
                && let Some(text) = self.ensure_page_text(page_key.version.buffer_id, page_key.page)
                && let Some(idx) = hit_test_char(text, nx, ny)
            {
                if click_count >= 2 {
                    let (wa, wb) = word_bounds_around(text, idx);
                    if let Some(v) = &mut self.sel_vis.visual {
                        v.kind = VisualKind::Char;
                        v.anchor = VisualPos {
                            page: page_key.page,
                            idx: wa,
                        };
                        v.cursor = VisualPos {
                            page: page_key.page,
                            idx: wb,
                        };
                        v.curswant = -1.0;
                    }
                } else if let Some(v) = &mut self.sel_vis.visual {
                    v.cursor = VisualPos {
                        page: page_key.page,
                        idx,
                    };
                    // Single click restarts the selection anchor at
                    // the click point (kind preserved).
                    v.anchor = v.cursor;
                    v.curswant = -1.0;
                }
                self.pointer.click_state = Some((now, pane_id, pane_pos, click_count));
                self.visual_ensure_visible();
                self.schedule_renders_for_slot(slot);
            }
            return;
        }
        if matches!(self.mode(), InputMode::MarkSet | InputMode::MarkJump) {
            // Clicking cancels the mark prompt (like Esc); swallow
            // the matching release so it can't clear a selection.
            self.exit_submode_to_base();
            self.pointer.swallow_next_pointer_up = true;
            return;
        }
        if self.mode() == InputMode::LinkHints {
            // Record the press so the release can act as a click
            // (follow, or peek when hinting with `F`).
            self.pointer.drag_origin = Some(pane_pos);
            self.pointer.drag_moved = false;
            let now = self.clock.now();
            self.pointer.click_state = Some((now, pane_id, pane_pos, 1));
            return;
        }
        // Dismiss `dismiss_on_unhandled` Tier 3 float when clicking document outside it.
        if self
            .overlays
            .float
            .as_ref()
            .is_some_and(|f| f.tier == FloatTier::Focused && f.dismiss_on_unhandled())
        {
            self.overlays.float = None;
        }

        let now = self.clock.now();
        let click_count = self.click_count_for(pane_id, pane_pos, now);
        self.pointer.click_state = Some((now, pane_id, pane_pos, click_count));
        self.pointer.drag_moved = false;
        self.pointer.drag_origin = None;

        let Some(slot) = self.slot_for_pane_id(pane_id) else {
            return;
        };
        let Some((page_key, nx, ny)) = self.page_point_at_pane_pos(slot, pane_pos) else {
            self.sel_vis.selection = None;
            self.refresh_selection_or_search_flag();
            return;
        };
        let buffer_id = page_key.version.buffer_id;
        let page_idx = page_key.page;

        if click_count == 2
            && let Some(link) = self.link_at_pane_pos(pane_id, pane_pos)
            && let LinkTarget::Internal {
                page_idx: tp,
                norm_x,
                norm_y,
            } = link.target
        {
            // Double-clicking an internal link jumps immediately and closes peek float.
            self.overlays.float = None;
            self.jump_to_page_xy(slot, tp, norm_x.unwrap_or(0.0), norm_y.unwrap_or(0.0), true);
            return;
        }

        self.pointer.drag_origin = Some(pane_pos);

        if click_count >= 2 {
            if let Some(text) = self.ensure_page_text(buffer_id, page_idx)
                && let Some(idx) = hit_test_char(text, nx, ny)
            {
                let (anchor_idx, head_idx) = if click_count == 2 {
                    word_bounds_around(text, idx)
                } else {
                    line_bounds_around(text, idx)
                };
                self.sel_vis.selection = Some(SelectionState {
                    version: page_key.version,
                    anchor_page: page_idx,
                    anchor_idx,
                    head_page: page_idx,
                    head_idx,
                    is_dragging: false,
                });
                self.refresh_selection_or_search_flag();
            } else {
                self.toast_warn("No text layer", "No text layer — use OCR pipe");
            }
        } else {
            let over_link = self.link_at_pane_pos(pane_id, pane_pos).is_some();
            if over_link {
                // Record the press char so a drag starting on the
                // link anchors at the press, not the threshold point.
                self.pointer.selection_press_anchor = self
                    .ensure_page_text(buffer_id, page_idx)
                    .and_then(|text| hit_test_char(text, nx, ny))
                    .map(|idx| (page_key, idx));
            } else if let Some(text) = self.ensure_page_text(buffer_id, page_idx)
                && !text.chars.is_empty()
                && let Some(idx) = hit_test_char(text, nx, ny)
            {
                self.sel_vis.selection = Some(SelectionState {
                    version: page_key.version,
                    anchor_page: page_idx,
                    anchor_idx: idx,
                    head_page: page_idx,
                    head_idx: idx,
                    is_dragging: true,
                });
                self.refresh_selection_or_search_flag();
            }
        }
    }

    /// Yank the active selection iff the click lands inside it
    /// (char-level check). Returns true when yanked.
    fn yank_selection_if_clicked_inside(&mut self, pane_id: PaneId, pane_pos: (f32, f32)) -> bool {
        let Some(sel) = self.sel_vis.selection.clone() else {
            return false;
        };
        let Some(slot) = self.slot_for_pane_id(pane_id) else {
            return false;
        };
        let Some((page_key, nx, ny)) = self.page_point_at_pane_pos(slot, pane_pos) else {
            return false;
        };
        if page_key.version != sel.version {
            return false;
        }
        let Some((lo, hi)) = sel.segment_range(page_key.page) else {
            return false;
        };
        let Some(text) = self.caches.text_cache.peek(&page_key) else {
            return false;
        };
        let Some(idx) = hit_test_char(text, nx, ny) else {
            return false;
        };
        if !(lo..=hi.min(text.chars.len().saturating_sub(1))).contains(&idx) {
            return false;
        }
        self.yank_selection();
        true
    }

    /// Run the configured click action; callers dismiss floats and guard
    /// submodes first.
    fn dispatch_mouse_click_action(
        &mut self,
        action: crate::config::MouseClickAction,
        pane_id: PaneId,
        pane_pos: (f32, f32),
    ) {
        match action {
            crate::config::MouseClickAction::Follow => {
                if self.yank_selection_if_clicked_inside(pane_id, pane_pos)
                    || self.mode() == InputMode::Visual
                {
                    return;
                }
                self.follow_link_at(pane_id, pane_pos);
            }
            crate::config::MouseClickAction::Peek => {
                if !self.peek_link_or_image_at(pane_id, pane_pos) {
                    self.yank_selection_if_clicked_inside(pane_id, pane_pos);
                }
            }
            crate::config::MouseClickAction::Yank => {
                if self.sel_vis.selection.is_some() {
                    self.yank_selection();
                } else {
                    self.peek_link_or_image_at(pane_id, pane_pos);
                }
            }
        }
    }

    /// `[mouse] right_click` action (`follow` default: yank inside
    /// selection, else follow link; Visual allows only the yank).
    pub fn on_pane_right_click(&mut self, pane_id: PaneId, pane_pos: (f32, f32)) {
        if self.overlays.picker.is_some() {
            return;
        }
        if self
            .overlays
            .float
            .as_ref()
            .is_some_and(|f| f.pane_id == pane_id)
        {
            self.overlays.float = None;
            return;
        }
        if matches!(
            self.mode(),
            InputMode::Magnify
                | InputMode::RegionSelect
                | InputMode::LinkHints
                | InputMode::MarkSet
                | InputMode::MarkJump
        ) {
            return;
        }
        self.dispatch_mouse_click_action(self.config.raw.mouse.right_click, pane_id, pane_pos);
    }

    /// Middle-click: the configured `[mouse] middle_click` action
    /// (`peek` default). No-op in submodes and over focused floats.
    pub fn on_pane_middle_click(&mut self, pane_id: PaneId, pane_pos: (f32, f32)) {
        if self.overlays.picker.is_some() {
            return;
        }
        if self.mode() != InputMode::Normal && self.mode() != InputMode::Library {
            return;
        }
        if self
            .overlays
            .float
            .as_ref()
            .is_some_and(|f| f.tier == FloatTier::Focused && !f.dismiss_on_unhandled())
        {
            return;
        }
        self.dispatch_mouse_click_action(self.config.raw.mouse.middle_click, pane_id, pane_pos);
    }

    /// Clear transient pointer-drag state (used on mode exits and
    /// welcome switches so a stale origin can't ghost-start a drag).
    pub fn clear_pointer_drag_state(&mut self) {
        self.pointer.drag_origin = None;
        self.pointer.drag_moved = false;
        self.pointer.click_state = None;
        self.pointer.swallow_next_pointer_up = false;
        self.pointer.selection_press_anchor = None;
    }

    pub fn has_pointer_drag_origin(&self) -> bool {
        self.pointer.drag_origin.is_some()
    }

    /// Finish an active drag (region select, visual, or selection) when the
    /// left mouse button is released outside any viewport widget.
    pub fn on_global_pointer_release(
        &mut self,
        cursor_pos: (f32, f32),
        content_bounds: [f32; 4],
        progress_strip_height: f32,
    ) {
        if self.picker().is_some() {
            return;
        }
        let in_region = self.mode() == InputMode::RegionSelect
            && self
                .overlays
                .region_select
                .as_ref()
                .is_some_and(|r| r.start_pos.is_some());
        let selection_buffer_id = self
            .sel_vis
            .selection
            .as_ref()
            .filter(|s| s.is_dragging)
            .map(|s| s.version.buffer_id);
        let visual_drag = self.mode() == InputMode::Visual && self.pointer.drag_origin.is_some();
        if !in_region && selection_buffer_id.is_none() && !visual_drag {
            return;
        }
        let pane_id = if in_region {
            self.overlays.region_select.as_ref().map(|r| r.pane_id)
        } else if visual_drag && selection_buffer_id.is_none() {
            Some(self.active_pane().id)
        } else if let Some(buffer_id) = selection_buffer_id {
            self.layout
                .iter()
                .iter()
                .find(|p| p.buffer_id == Some(buffer_id))
                .map(|p| p.id)
                .or(Some(self.active_pane().id))
        } else {
            None
        };
        let Some(pane_id) = pane_id else {
            return;
        };
        let Some(slot) = self.slot_for_pane_id(pane_id) else {
            return;
        };
        let rects = self.layout.pane_rects(
            content_bounds,
            crate::pane::SplitMetrics {
                scale_factor: self.flags.scale_factor,
            },
        );
        let pane_rect = match slot {
            SplitSlot::Primary => rects[0],
            SplitSlot::Secondary => rects[1],
        };
        let pane_width = pane_rect[2];
        let pane_x_offset = pane_rect[0] - content_bounds[0];
        let pane_height = (content_bounds[3] - progress_strip_height).max(1.0);
        let pos = (
            (cursor_pos.0 - content_bounds[0] - pane_x_offset).clamp(0.0, pane_width.max(1.0)),
            (cursor_pos.1 - content_bounds[1] - progress_strip_height).clamp(0.0, pane_height),
        );
        self.on_pane_pointer_up(pane_id, pos);
    }

    pub fn on_pane_pointer_up(&mut self, pane_id: PaneId, pane_pos: (f32, f32)) {
        self.on_pane_pointer_up_with_mods(pane_id, pane_pos, (false, false, false));
    }

    pub fn on_pane_pointer_up_with_mods(
        &mut self,
        pane_id: PaneId,
        pane_pos: (f32, f32),
        mods: (bool, bool, bool),
    ) {
        if self.overlays.picker.is_some() {
            return;
        }
        self.pointer.selection_press_anchor = None;
        if self.mode() == InputMode::RegionSelect {
            self.finish_region_select(pane_id, pane_pos);
            return;
        }
        if self.mode() == InputMode::Magnify {
            let plain_click = self.pointer.drag_origin.take().is_some() && !self.pointer.drag_moved;
            if plain_click && self.config.raw.mouse.magnify_click_exit {
                self.exit_submode_to_base();
            }
            self.pointer.drag_moved = false;
            return;
        }
        if std::mem::take(&mut self.pointer.swallow_next_pointer_up) {
            self.pointer.drag_origin.take();
            self.pointer.drag_moved = false;
            return;
        }
        if self.mode() == InputMode::LinkHints {
            // Clicking a link while hinting follows it (after exiting the
            // submode); with `F` (peek_only) it peeks instead, like the
            // keyboard path.
            if let Some(link) = self.link_at_pane_pos(pane_id, pane_pos) {
                let peek_only = self
                    .overlays
                    .link_hints
                    .as_ref()
                    .is_some_and(|h| h.peek_only);
                self.exit_submode_to_base();
                if peek_only {
                    self.pointer.drag_origin.take();
                    self.pointer.drag_moved = false;
                    let is_internal = matches!(link.target, LinkTarget::Internal { .. });
                    let anchor = self.link_rect_in_pane(pane_id, &link).unwrap_or([
                        pane_pos.0,
                        pane_pos.1,
                        crate::config::constants::FLOAT_PEEK_ANCHOR_WIDTH,
                        crate::config::constants::FLOAT_PEEK_ANCHOR_HEIGHT,
                    ]);
                    self.peek_link(pane_id, &link, anchor, FloatTier::Focused);
                    if is_internal && let Some(slot) = self.slot_for_pane_id(pane_id) {
                        self.schedule_renders_for_slot(slot);
                    }
                    return;
                }
            } else {
                self.pointer.drag_origin.take();
                self.pointer.drag_moved = false;
                return;
            }
        } else if matches!(
            self.mode(),
            InputMode::Visual | InputMode::MarkSet | InputMode::MarkJump
        ) {
            self.pointer.drag_origin.take();
            self.pointer.drag_moved = false;
            if let Some(sel) = &mut self.sel_vis.selection {
                sel.is_dragging = false;
            }
            return;
        }

        let was_drag = self.pointer.drag_moved;
        let had_press = self.pointer.drag_origin.take().is_some();
        self.pointer.drag_moved = false;

        let now = self.clock.now();
        let valid_single_click = self
            .pointer
            .click_state
            .is_some_and(|(t, press_pane, _, c)| {
                press_pane == pane_id
                    && c == 1
                    && now.saturating_duration_since(t) <= Duration::from_millis(800)
            });
        let click_count = self.pointer.click_state.map(|(_, _, _, c)| c).unwrap_or(1);

        if let Some(sel) = &mut self.sel_vis.selection
            && sel.is_dragging
        {
            sel.is_dragging = false;
            if !was_drag && click_count == 1 && sel.anchor_idx == sel.head_idx {
                self.sel_vis.selection = None;
            }
        } else if !was_drag && click_count == 1 {
            self.sel_vis.selection = None;
        }
        self.refresh_selection_or_search_flag();

        if had_press && !was_drag && valid_single_click {
            if let Some(link) = self.link_at_pane_pos(pane_id, pane_pos)
                && let Some(slot) = self.slot_for_pane_id(pane_id)
            {
                self.follow_link_target(slot, link.target);
            } else if mods.1
                && self.tts_playback_state() != crate::tts::TtsPlaybackState::Stopped
                && let Some(slot) = self.slot_for_pane_id(pane_id)
                && let Some((page_key, nx, ny)) = self.page_point_at_pane_pos(slot, pane_pos)
                && let Some(text) =
                    self.ensure_page_text_arc(page_key.version.buffer_id, page_key.page)
                && let Some(idx) = hit_test_char(&text, nx, ny)
            {
                self.tts_jump_to_char(page_key.version.buffer_id, page_key.page, idx);
            }
        }
    }

    pub fn launch_external_url(&mut self, url: &str) {
        let trimmed = url.trim();
        let lower = trimmed.to_ascii_lowercase();
        let allowed = lower.starts_with("http://")
            || lower.starts_with("https://")
            || lower.starts_with("mailto:");
        if !allowed {
            tracing::warn!(url = trimmed, "blocked disallowed external URL scheme");
            self.toast_warn("Blocked external URL scheme", trimmed);
            return;
        }
        match open::that_detached(trimmed) {
            Ok(()) => {
                tracing::info!(url = trimmed, "opened external URL");
                self.toast_info("Opened external link", trimmed);
            }
            Err(err) => {
                tracing::error!(url = trimmed, %err, "failed to open external URL");
                self.toast_error("Failed to open link", format!("{url}: {err}"));
            }
        }
    }
}
