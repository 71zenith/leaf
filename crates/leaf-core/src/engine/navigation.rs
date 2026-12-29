//! Scrolling, jumping, per-pane margin crop, visible-tile queries, and `PaneProjection` wiring.

use super::*;

/// Resolved crop UV, quantized zoom bucket, and best cached tile for a visible page.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VisiblePageTile {
    pub crop_uv: [f32; 4],
    pub bucket: u16,
    pub tile_id: Option<crate::render::TileId>,
}

impl AppState {
    /// Focus `pane_id`, touching its buffer MRU; a slot change clears pending chord state.
    pub fn focus_pane(&mut self, pane_id: PaneId) -> bool {
        let Some(slot) = self.slot_for_pane_id(pane_id) else {
            return false;
        };
        let changed = self.active_slot != slot;
        self.set_active_slot(slot);
        if let Some(buffer_id) = self.active_pane().buffer_id {
            self.buffers.touch_mru(buffer_id);
        }
        if changed {
            self.cmd.input_router.resolver.clear();
            self.after_pane_switch();
        }
        changed
    }

    pub fn split_active(&mut self) {
        if self.layout.is_dual() {
            tracing::debug!("split_active ignored: already dual");
            return;
        }
        let SplitLayout::Single(primary) = &self.layout else {
            return;
        };
        let mut secondary = primary.clone();
        secondary.id = self.pane_ids.alloc();
        secondary.jumplist = JumpList::new();
        secondary.stop_smooth_scroll();
        tracing::info!(primary_id = ?primary.id, secondary_id = ?secondary.id, "split pane vertically");
        self.layout = SplitLayout::Dual {
            primary: primary.clone(),
            secondary,
            ratio: 0.5,
        };
        self.active_slot = SplitSlot::Secondary;
        self.after_pane_switch();
        self.schedule_all_pane_renders();
    }

    pub(super) fn close_active_pane(&mut self, effects: &mut Vec<EngineEffect>) {
        let active_id = self.active_pane().id;
        match &self.layout {
            SplitLayout::Single(_) => {
                self.tts_stop();
                effects.push(EngineEffect::Quit);
            }
            SplitLayout::Dual {
                primary, secondary, ..
            } => {
                tracing::info!(closed_pane = ?active_id, ?self.active_slot, "closing active split pane");
                self.tile_requests.clear_pane(active_id);
                self.pane_ids.free(active_id);
                let survivor = match self.active_slot {
                    SplitSlot::Primary => secondary.clone(),
                    SplitSlot::Secondary => primary.clone(),
                };
                self.layout = SplitLayout::Single(survivor);
                self.active_slot = SplitSlot::Primary;
                self.pending_open.clear_pane(active_id);
                self.library.parked_libraries.remove(&active_id);
                self.render.last_staged_pages.remove(&active_id);
                if self
                    .pointer
                    .hovered_link
                    .as_ref()
                    .is_some_and(|(pid, _)| *pid == active_id)
                {
                    self.pointer.hovered_link = None;
                }
                if self
                    .overlays
                    .float
                    .as_ref()
                    .is_some_and(|f| f.pane_id == active_id)
                {
                    self.overlays.float = None;
                }
                self.render.tiles.clear_pane_protected(active_id);
                self.after_pane_switch();
                self.prune_inactive_main_docs();
                self.schedule_all_pane_renders();
            }
        }
    }

    pub(super) fn close_active_buffer(&mut self) {
        // Library is a pseudo-buffer: `:bd` parks it and falls back to the
        // most-recently-used document (or the welcome screen).
        if self.active_pane().library().is_some() {
            self.park_pane_library(self.active_slot);
            if let Some(next_buffer_id) = self.buffers.mru_ids().first().copied()
                && let Some(path) = self.buffers.get(next_buffer_id).map(|b| b.path.clone())
            {
                self.attach_existing_buffer_in_slot(&path, next_buffer_id, self.active_slot);
            } else {
                self.show_welcome_in_slot(self.active_slot);
            }
            return;
        }
        let Some(closed_buffer_id) = self.active_pane().buffer_id else {
            return;
        };
        self.persist_pane_doc_state(self.active_slot);
        tracing::info!(?closed_buffer_id, "closing active buffer");
        if let Some(removed) = self.buffers.remove(closed_buffer_id)
            && let Some(w) = &self.watcher
        {
            w.unwatch(&removed.path);
        }
        self.render.tracker.prune_buffer(closed_buffer_id);
        self.tts_stop_if_buffer(closed_buffer_id);
        self.caches
            .text_cache
            .retain(|k, _| k.version.buffer_id != closed_buffer_id);
        self.caches
            .image_cache
            .retain(|k, _| k.version.buffer_id != closed_buffer_id);
        self.caches
            .link_cache
            .retain(|k, _| k.version.buffer_id != closed_buffer_id);
        self.caches
            .main_docs
            .retain(|v, _| v.buffer_id != closed_buffer_id);
        if self
            .sel_vis
            .selection
            .as_ref()
            .is_some_and(|s| s.version.buffer_id == closed_buffer_id)
        {
            self.sel_vis.selection = None;
        }
        self.invalidate_surfaces(super::surface::SurfaceInvalidation::BufferClosed {
            buffer_id: closed_buffer_id,
        });
        self.dict.clear_buffer(closed_buffer_id);
        if self.active_pane().buffer_id == Some(closed_buffer_id) {
            // Search hits belong to the closed buffer.
            self.clear_search();
        }
        self.render.tiles.evict_buffer(closed_buffer_id);
        self.tile_requests.remove_buffer(closed_buffer_id);

        let next_buffer_id = self.buffers.mru_ids().first().copied();
        let mut cleared_panes: SmallVec<[PaneId; 2]> = SmallVec::new();
        for pane in self.layout.iter_mut() {
            pane.jumplist.remove_buffer(closed_buffer_id);
            if pane.buffer_id == Some(closed_buffer_id) {
                if let Some(replacement_buffer_id) = next_buffer_id {
                    pane.set_document(replacement_buffer_id);
                    if let Some(buffer) = self.buffers.get(replacement_buffer_id) {
                        pane.base_view = self.config.view_settings_for_path(Some(&buffer.path));
                        if let Some(saved) = self.user.saved_docs.get(&buffer.path) {
                            pane.anchor = ScrollAnchor {
                                anchor_page: saved.page,
                                norm_x: saved.norm_x,
                                norm_y: saved.norm_y,
                            };
                            pane.active_page = saved.page;
                            pane.overrides = saved.overrides;
                        } else {
                            pane.anchor = ScrollAnchor::default();
                            pane.active_page = 0;
                            pane.overrides = Default::default();
                        }
                    } else {
                        pane.anchor = ScrollAnchor::default();
                        pane.active_page = 0;
                        pane.overrides = Default::default();
                    }
                } else {
                    pane.set_empty();
                    cleared_panes.push(pane.id);
                    pane.anchor = ScrollAnchor::default();
                    pane.active_page = 0;
                    pane.overrides = Default::default();
                }
                pane.stop_smooth_scroll();
            }
        }
        for pid in cleared_panes {
            self.render.tiles.clear_pane_protected(pid);
        }
        self.prune_inactive_main_docs();
        self.sync_mode_for_active_pane();
        self.schedule_all_pane_renders();
    }

    /// Drop `pane_id`'s hover peek and its Tier-1 hover float; both describe the pre-scroll position.
    fn clear_hover_for_pane(&mut self, pane_id: PaneId) {
        if self
            .pointer
            .hovered_link
            .as_ref()
            .is_some_and(|(pid, _)| *pid == pane_id)
        {
            self.pointer.hovered_link = None;
        }
        if self
            .overlays
            .float
            .as_ref()
            .is_some_and(|f| f.pane_id == pane_id && f.tier == crate::float::FloatTier::Hover)
        {
            self.overlays.float = None;
        }
    }

    pub fn crop_margins_for_pane(&self, pane: &Pane) -> bool {
        let path = pane
            .buffer_id
            .and_then(|id| self.buffers.get(id))
            .map(|b| b.path.as_path());
        pane.overrides
            .crop_margins
            .or_else(|| self.config.crop_margins_override_for_path(path))
            .unwrap_or(self.config.raw.view.crop_margins)
    }

    pub fn crop_margins(&self) -> bool {
        self.crop_margins_for_pane(self.active_pane())
    }

    pub fn toggle_crop_margins(&mut self) {
        let next = !self.crop_margins();
        self.active_pane_mut().overrides.crop_margins = Some(next);
        self.persist_pane_doc_state(self.active_slot);
        if next && let Some(buffer_id) = self.active_pane().buffer_id {
            let page = self.active_pane().active_page;
            let _ = self.ensure_page_text(buffer_id, page);
        }
        let state = if next { "ON" } else { "OFF" };
        self.toast_info("Margin crop", state);
        self.schedule_renders_for_slot(self.active_slot);
        self.stage_visible_gpu_tiles(false);
    }

    /// Horizontal magnification factor introduced by `page_crop_uv_for_pane` (`1.0` when uncropped).
    pub fn page_crop_scale_for_pane(&self, pane: &Pane, page_key: &crate::buffer::PageKey) -> f32 {
        let [_, _, cw, _] = self.page_crop_uv_for_pane(pane, page_key);
        1.0 / cw.clamp(0.25, 1.0)
    }

    /// Coordinate projection between `pane` pixel space and `buffer` normalized page space.
    pub fn pane_projection<'a>(
        &'a self,
        pane: &'a Pane,
        buffer: &'a Buffer,
        layout: &'a ComputedLayout,
    ) -> crate::pane::PaneProjection<'a, impl Fn(u32) -> [f32; 4] + 'a> {
        crate::pane::PaneProjection::new(pane, layout, move |page_idx| {
            self.page_crop_uv_for_pane(pane, &buffer.page_key(page_idx))
        })
    }

    /// Single visible-tile query shared by scheduling, GPU staging, and drawing.
    pub fn visible_tile_for(
        &self,
        pane: &Pane,
        buffer: &Buffer,
        page_idx: u32,
        layout_scale: f32,
    ) -> VisiblePageTile {
        self.visible_tile_with_zoom_for(pane, buffer, page_idx, layout_scale, 1.0)
    }

    /// Visible-tile query with an extra zoom multiplier (e.g. magnify lens).
    pub fn visible_tile_with_zoom_for(
        &self,
        pane: &Pane,
        buffer: &Buffer,
        page_idx: u32,
        layout_scale: f32,
        extra_zoom: f32,
    ) -> VisiblePageTile {
        let page_key = buffer.page_key(page_idx);
        let crop_uv = self.page_crop_uv_for_pane(pane, &page_key);
        let crop_scale = 1.0 / crop_uv[2].clamp(0.25, 1.0);
        let bucket = quantize_zoom_bucket(
            layout_scale * crop_scale * extra_zoom,
            self.flags.scale_factor,
        );
        let tile_id = self.render.tiles.best_available_with_epoch_fallback_cached(
            buffer.id,
            buffer.reload_epoch,
            page_idx,
            bucket,
        );
        VisiblePageTile {
            crop_uv,
            bucket,
            tile_id,
        }
    }

    /// Map a normalized page-space rect `[x0, y0, x1, y1]` into the cropped
    /// page-quad coordinate space `[0..1]` for `crop_uv = [u, v, w, h]`.
    pub fn map_norm_rect_through_crop(rect: [f32; 4], crop_uv: [f32; 4]) -> [f32; 4] {
        crate::pane::map_norm_rect_through_crop(rect, crop_uv)
    }

    /// Normalized UV crop rect `[u, v, w, h]` for `page_key` when margin crop is enabled on `pane`.
    pub fn page_crop_uv_for_pane(
        &self,
        pane: &Pane,
        page_key: &crate::buffer::PageKey,
    ) -> [f32; 4] {
        const FULL: [f32; 4] = [0.0, 0.0, 1.0, 1.0];
        if !self.crop_margins_for_pane(pane) {
            return FULL;
        }
        let (mut x0, mut y0, mut x1, mut y1) = (
            f32::INFINITY,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NEG_INFINITY,
        );
        let mut grow = |r: [f32; 4]| {
            x0 = x0.min(r[0]);
            y0 = y0.min(r[1]);
            x1 = x1.max(r[2]);
            y1 = y1.max(r[3]);
        };
        if let Some(text) = self.caches.text_cache.peek(page_key) {
            for ch in &text.chars {
                if !ch.ch.is_whitespace() {
                    grow(ch.rect_norm);
                }
            }
        }
        if let Some(images) = self.caches.image_cache.peek(page_key) {
            for &r in images.iter() {
                grow(r);
            }
        }
        if !(x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite()) {
            return FULL;
        }
        let (cx0, cy0, cx1, cy1) = (
            (x0 - 0.02).clamp(0.0, 1.0),
            (y0 - 0.02).clamp(0.0, 1.0),
            (x1 + 0.02).clamp(0.0, 1.0),
            (y1 + 0.02).clamp(0.0, 1.0),
        );
        let cw = cx1 - cx0;
        let ch = cy1 - cy0;
        if cw < 0.25 || ch < 0.25 {
            FULL
        } else {
            [cx0, cy0, cw, ch]
        }
    }

    /// In `ScrollMode::Paged`, scroll vertically within a zoomed-in page when there is
    /// remaining vertical headroom; otherwise turn by `turn_pages` rows.
    pub(super) fn scroll_or_turn_vertical(&mut self, slot: SplitSlot, dy: f32, turn_pages: isize) {
        if let Some(layout) = self.try_layout_for(slot) {
            let viewport_h = self.layout.active_pane(slot).last_viewport.1;
            let max_scroll_y = (layout.total_height_px - viewport_h).max(0.0);
            if max_scroll_y > 1.0
                && ((dy > 0.0 && layout.scroll_y < max_scroll_y - 1.0)
                    || (dy < 0.0 && layout.scroll_y > 1.0))
            {
                self.scroll_pane_by(slot, 0.0, dy);
                return;
            }
        }
        self.turn_row(slot, turn_pages);
    }

    pub fn sync_scroll(&self) -> bool {
        self.flags.sync_scroll
    }

    pub fn toggle_sync_scroll(&mut self) {
        self.flags.sync_scroll = !self.flags.sync_scroll;
        let state = if self.flags.sync_scroll { "ON" } else { "OFF" };
        self.toast_info("Sync scroll", state);
    }

    pub fn is_auto_scrolling(&self) -> bool {
        self.flags.auto_scroll
    }

    pub fn stop_auto_scroll(&mut self) {
        self.flags.auto_scroll = false;
    }

    pub fn toggle_auto_scroll(&mut self) {
        if self.flags.auto_scroll {
            self.flags.auto_scroll = false;
            self.toast_info("Auto-scroll", "OFF");
            return;
        }
        let pane = self.active_pane();
        if pane.buffer_id.is_none() {
            self.toast_warn("Auto-scroll", "No document open");
            return;
        }
        if pane.effective_view().scroll_mode != ScrollMode::Continuous {
            self.toast_warn("Auto-scroll", "Requires continuous scroll mode");
            return;
        }
        self.active_pane_mut().stop_smooth_scroll();
        self.flags.auto_scroll = true;
        let speed = self.config.raw.view.auto_scroll_speed_px;
        self.toast_info("Auto-scroll", format!("{speed:.0} px/s"));
    }

    pub fn adjust_auto_scroll_speed(&mut self, dir: f32) {
        let step = self.config.raw.view.auto_scroll_step_px;
        self.config.raw.view.auto_scroll_speed_px += dir * step;
        self.config.raw.sanitize();
        let speed = self.config.raw.view.auto_scroll_speed_px;
        self.toast_info("Auto-scroll speed", format!("{speed:.0} px/s"));
    }

    fn auto_scroll_paused(&self) -> bool {
        self.overlays.picker.is_some()
            || self.overlays.page_map.is_some()
            || self.overlays.region_select.is_some()
            || self.overlays.magnify.is_some()
            || self.active_pane().buffer_id.is_none()
            || self.active_pane().effective_view().scroll_mode != ScrollMode::Continuous
    }

    pub fn needs_frame_tick(&self) -> bool {
        self.any_pane_smooth_animating() || (self.flags.auto_scroll && !self.auto_scroll_paused())
    }

    pub fn step_auto_scroll(&mut self, dt_secs: f32) -> bool {
        if !self.flags.auto_scroll {
            return false;
        }
        let pane = self.active_pane();
        if pane.buffer_id.is_none() || pane.effective_view().scroll_mode != ScrollMode::Continuous {
            self.flags.auto_scroll = false;
            return false;
        }
        if self.auto_scroll_paused() {
            return false;
        }
        let slot = self.active_slot;
        let dy = self.config.raw.view.auto_scroll_speed_px * dt_secs.clamp(0.001, 0.1);
        let moved = self.scroll_pane_by_inner(slot, 0.0, dy, false);
        if self.flags.sync_scroll && self.layout.is_dual() {
            let other = match slot {
                SplitSlot::Primary => SplitSlot::Secondary,
                SplitSlot::Secondary => SplitSlot::Primary,
            };
            self.scroll_pane_by_inner(other, 0.0, dy, false);
        }
        if !moved {
            self.flags.auto_scroll = false;
            self.toast_info("Auto-scroll", "Reached end of document");
            return false;
        }
        true
    }

    pub fn scroll_pane_by(&mut self, slot: SplitSlot, dx: f32, dy: f32) {
        if self.flags.auto_scroll && (dx.abs() > 0.0 || dy.abs() > 0.0) {
            self.flags.auto_scroll = false;
        }
        self.scroll_pane_by_inner(slot, dx, dy, true);
        if self.flags.sync_scroll && self.layout.is_dual() {
            let other = match slot {
                SplitSlot::Primary => SplitSlot::Secondary,
                SplitSlot::Secondary => SplitSlot::Primary,
            };
            self.scroll_pane_by_inner(other, dx, dy, true);
        }
    }

    fn scroll_pane_by_inner(
        &mut self,
        slot: SplitSlot,
        dx: f32,
        dy: f32,
        allow_smooth: bool,
    ) -> bool {
        let pane_id = self.layout.active_pane(slot).id;
        self.clear_hover_for_pane(pane_id);
        let Some(layout) = self.try_layout_for(slot) else {
            return false;
        };
        let pane = self.layout.active_pane(slot);
        let view = pane.effective_view();
        let old_page = pane.active_page;
        let old_disp_sx = layout.scroll_x + pane.smooth_offset_x;
        let old_disp_sy = layout.scroll_y + pane.smooth_offset_y;
        let (viewport_w, viewport_h) = pane.last_viewport;
        let (max_sx, max_sy) = layout.scroll_limits();
        let new_sx = (layout.scroll_x + dx).clamp(0.0, max_sx);
        let new_sy = (layout.scroll_y + dy).clamp(0.0, max_sy);
        let moved =
            (new_sx - layout.scroll_x).abs() > 0.001 || (new_sy - layout.scroll_y).abs() > 0.001;
        let new_anchor = anchor_from_scroll(&layout, view.scroll_mode, new_sx, new_sy);

        let pane_mut = self.layout.active_pane_mut(slot);
        pane_mut.anchor = new_anchor;
        pane_mut.just_jumped = false;
        let Some(new_layout) = self.try_layout_for(slot) else {
            return false;
        };

        let pane_mut = self.layout.active_pane_mut(slot);
        pane_mut.active_page = new_layout.active_page;
        if allow_smooth && view.smooth_scroll && view.scroll_mode == ScrollMode::Continuous {
            pane_mut.smooth_offset_x =
                (old_disp_sx - new_layout.scroll_x).clamp(-viewport_w * 2.5, viewport_w * 2.5);
            pane_mut.smooth_offset_y =
                (old_disp_sy - new_layout.scroll_y).clamp(-viewport_h * 2.5, viewport_h * 2.5);
        } else {
            pane_mut.stop_smooth_scroll();
        }
        if slot == self.active_slot {
            if old_page != new_layout.active_page {
                let is_seq = (new_layout.active_page as isize - old_page as isize).abs() <= 2;
                self.sync_analytics_for_active_pane(is_seq);
                self.schedule_discord_debounce();
            } else {
                let now = self.clock.now();
                let now_unix = self.clock.unix_secs();
                self.analytics
                    .on_input_at(now, now_unix, self.store.as_ref());
            }
        }
        if moved {
            self.persist_pane_doc_state(slot);
        }
        self.ensure_visible_page_images(slot);
        self.schedule_renders_for_slot(slot);
        moved
    }

    pub fn any_pane_smooth_animating(&self) -> bool {
        self.layout
            .iter()
            .into_iter()
            .any(|p| p.is_smooth_animating())
    }

    pub fn step_smooth_scroll(&mut self, dt_secs: f32) -> bool {
        let speed = crate::config::constants::SMOOTH_SCROLL_SPEED;
        let mut still = false;
        for pane in self.layout.iter_mut() {
            if pane.is_smooth_animating() {
                still |= pane.step_smooth_scroll_with_speed(dt_secs, speed);
            }
        }
        still
    }

    pub(super) fn pan_or_turn_horizontal(&mut self, slot: SplitSlot, dir_sign: isize, count: u32) {
        let Some(layout) = self.try_layout_for(slot) else {
            return;
        };
        let pane = self.layout.active_pane(slot);
        let view = pane.effective_view();
        let (viewport_w, _) = pane.last_viewport;
        let can_pan_h = layout.total_width_px > viewport_w + 1.0;
        if view.scroll_mode == ScrollMode::Continuous || can_pan_h {
            let step = view.scroll_step_px * count as f32 * dir_sign as f32;
            self.scroll_pane_by(slot, step, 0.0);
        } else {
            let row_delta = match view.direction {
                ReadingDirection::Ltr => dir_sign * count as isize,
                ReadingDirection::Rtl => -dir_sign * count as isize,
            };
            self.turn_row(slot, row_delta);
        }
    }

    pub fn turn_row(&mut self, slot: SplitSlot, row_delta: isize) {
        self.flags.auto_scroll = false;
        self.turn_row_inner(slot, row_delta);
        if self.flags.sync_scroll && self.layout.is_dual() {
            let other = match slot {
                SplitSlot::Primary => SplitSlot::Secondary,
                SplitSlot::Secondary => SplitSlot::Primary,
            };
            self.turn_row_inner(other, row_delta);
        }
    }

    fn turn_row_inner(&mut self, slot: SplitSlot, row_delta: isize) {
        let pane = self.layout.active_pane(slot);
        let Some(buffer) = self.buffer_for_pane(pane) else {
            return;
        };
        let view = pane.effective_view();
        let rows = build_spread_rows_cached(
            buffer.id,
            buffer.sizes_version,
            &buffer.page_sizes,
            view.spread,
            view.spread_offset,
            view.direction,
        );
        if rows.is_empty() {
            return;
        }
        let cur_row = row_index_for_page(&rows, pane.active_page);
        let target_row = (cur_row as isize + row_delta).clamp(0, rows.len() as isize - 1) as usize;
        if target_row == cur_row {
            // At the boundary turning is a no-op; jumping would snap the anchor to the row top.
            return;
        }
        self.jump_to_page_inner(
            slot,
            rows[target_row].min_page(),
            0.0,
            0.0,
            false,
            row_delta.abs() == 1,
        );
        // Paged turns must persist the reading position.
        self.persist_pane_doc_state(slot);
    }

    /// Jump to the next or previous TOC chapter from the active page (`]]` / `[[`).
    pub fn step_chapter(&mut self, forward: bool) {
        let slot = self.active_slot;
        let pane = self.layout.active_pane(slot);
        let active_page = pane.active_page;
        let Some(buffer) = self.buffer_for_pane(pane) else {
            return;
        };
        if buffer.toc.is_empty() {
            self.toast_info("No chapters", "Document has no table of contents");
            return;
        }
        let target = if forward {
            buffer.toc.iter().find(|e| e.page_idx > active_page)
        } else {
            buffer.toc.iter().rev().find(|e| e.page_idx < active_page)
        }
        .map(|e| (e.page_idx, e.norm_y));
        if let Some((page, norm_y)) = target {
            self.jump_to_page(slot, page, norm_y, true);
        } else {
            self.toast_info(
                "Chapter",
                if forward {
                    "Already at last chapter"
                } else {
                    "Already at first chapter"
                },
            );
        }
    }

    pub fn jump_to_page(
        &mut self,
        slot: SplitSlot,
        page_0based: u32,
        norm_y: f32,
        record_jump: bool,
    ) {
        self.jump_to_page_inner(slot, page_0based, 0.0, norm_y, record_jump, false);
    }

    /// Like `jump_to_page` but carries a page-relative horizontal position (search hits, links, bookmarks).
    pub fn jump_to_page_xy(
        &mut self,
        slot: SplitSlot,
        page_0based: u32,
        norm_x: f32,
        norm_y: f32,
        record_jump: bool,
    ) {
        self.jump_to_page_inner(slot, page_0based, norm_x, norm_y, record_jump, false);
    }

    /// Convert page-relative (`norm_x`, `norm_y`) to row-relative fractions, since
    /// layout anchors are row-relative; identity for single-page rows.
    pub(super) fn row_norm_for_page(
        &self,
        slot: SplitSlot,
        page_idx: u32,
        norm_x: f32,
        norm_y: f32,
    ) -> (f32, f32) {
        let pane = self.layout.active_pane(slot);
        let Some(buffer) = self.buffer_for_pane(pane) else {
            return (norm_x, norm_y);
        };
        let view = pane.effective_view();
        let rows = build_spread_rows_cached(
            buffer.id,
            buffer.sizes_version,
            &buffer.page_sizes,
            view.spread,
            view.spread_offset,
            view.direction,
        );
        for row in rows.iter() {
            if let Some(s) = row.slots.iter().find(|s| s.page_idx == page_idx) {
                let rx = if row.width_pt > 0.0 {
                    ((s.x_pt + norm_x * s.size_pt.width) / row.width_pt).clamp(0.0, 1.0)
                } else {
                    norm_x
                };
                let ry = if row.height_pt > 0.0 {
                    ((s.y_pt + norm_y * s.size_pt.height) / row.height_pt).clamp(0.0, 1.0)
                } else {
                    norm_y
                };
                return (rx, ry);
            }
        }
        (norm_x, norm_y)
    }

    /// Inverse of `row_norm_for_page`: page-relative (`norm_x`, `norm_y`) of the pane's current anchor.
    pub(super) fn page_norm_for_anchor(&self, slot: SplitSlot) -> (f32, f32) {
        let pane = self.layout.active_pane(slot);
        let page_idx = pane.anchor.anchor_page;
        let (rx, ry) = (pane.anchor.norm_x, pane.anchor.norm_y);
        let Some(buffer) = self.buffer_for_pane(pane) else {
            return (rx, ry);
        };
        let view = pane.effective_view();
        let rows = build_spread_rows_cached(
            buffer.id,
            buffer.sizes_version,
            &buffer.page_sizes,
            view.spread,
            view.spread_offset,
            view.direction,
        );
        for row in rows.iter() {
            if let Some(s) = row.slots.iter().find(|s| s.page_idx == page_idx) {
                let px = if s.size_pt.width > 0.0 {
                    ((rx * row.width_pt - s.x_pt) / s.size_pt.width).clamp(0.0, 1.0)
                } else {
                    rx
                };
                let py = if s.size_pt.height > 0.0 {
                    ((ry * row.height_pt - s.y_pt) / s.size_pt.height).clamp(0.0, 1.0)
                } else {
                    ry
                };
                return (px, py);
            }
        }
        (rx, ry)
    }

    pub(super) fn jump_to_page_inner(
        &mut self,
        slot: SplitSlot,
        page_0based: u32,
        norm_x: f32,
        norm_y: f32,
        record_jump: bool,
        is_sequential: bool,
    ) {
        let (pane_id, buffer_id, origin_anchor) = {
            let pane = self.layout.active_pane(slot);
            (pane.id, pane.buffer_id, pane.anchor)
        };
        self.clear_hover_for_pane(pane_id);
        let Some(buffer_id) = buffer_id else {
            return;
        };
        let Some(buffer) = self.buffers.get(buffer_id) else {
            return;
        };
        let clamped_page = clamp_page(page_0based, buffer);
        let origin_entry = JumpTarget::document(
            buffer_id,
            origin_anchor.anchor_page,
            None,
            origin_anchor.norm_y,
            origin_anchor.norm_x,
        );

        if record_jump {
            self.layout
                .active_pane_mut(slot)
                .jumplist
                .push(origin_entry);
        }
        self.apply_page_anchor(slot, clamped_page, norm_x, norm_y);
        if slot == self.active_slot {
            self.sync_analytics_for_active_pane(is_sequential);
            self.schedule_discord_debounce();
        }
        if record_jump {
            self.persist_pane_doc_state(slot);
        }
        self.schedule_renders_for_slot(slot);
    }

    /// Set the pane anchor and active page to `clamped_page` at page-relative
    /// (`norm_x`, `norm_y`), clearing smooth scroll.
    fn apply_page_anchor(&mut self, slot: SplitSlot, clamped_page: u32, norm_x: f32, norm_y: f32) {
        let (row_x, row_y) = self.row_norm_for_page(slot, clamped_page, norm_x, norm_y);
        let pane_mut = self.layout.active_pane_mut(slot);
        pane_mut.anchor = ScrollAnchor {
            anchor_page: clamped_page,
            norm_y: row_y,
            norm_x: row_x,
        };
        pane_mut.active_page = clamped_page;
        pane_mut.just_jumped = true;
        pane_mut.stop_smooth_scroll();
    }

    /// Transient jump used during Consult live preview (suppresses Jump List,
    /// SQLite writes, and `AdjacentPrefetch`).
    pub(super) fn jump_to_page_transient(
        &mut self,
        slot: SplitSlot,
        page_0based: u32,
        norm_x: f32,
        norm_y: f32,
    ) {
        let pane = self.layout.active_pane(slot);
        let Some(buffer_id) = pane.buffer_id else {
            return;
        };
        let Some(buffer) = self.buffers.get(buffer_id) else {
            return;
        };
        let clamped_page = clamp_page(page_0based, buffer);
        self.apply_page_anchor(slot, clamped_page, norm_x, norm_y);
        self.schedule_renders_for_pane_impl(self.layout.active_pane(slot), false);
    }

    /// Recompute `active_page` from the anchor and viewport; the stored page goes
    /// stale after zoom, resize, or `:set` view changes.
    pub(super) fn refresh_active_page(&mut self, slot: SplitSlot) {
        let Some(layout) = self.try_layout_for(slot) else {
            return;
        };
        let active_page = layout.active_page;
        self.layout.active_pane_mut(slot).active_page = active_page;
    }

    pub fn step_zoom(&mut self, slot: SplitSlot, factor: f32, cursor_pane_pos: Option<(f32, f32)>) {
        let pane = self.layout.active_pane(slot);
        let Some(buffer_id) = pane.buffer_id else {
            return;
        };
        let Some(buffer) = self.buffers.get(buffer_id) else {
            return;
        };
        let view = pane.effective_view();
        let (viewport_w, viewport_h) = pane.last_viewport;
        let metrics = self.layout_metrics();
        let layout = compute_layout_with_metrics(
            buffer,
            &view,
            pane.anchor,
            pane.just_jumped,
            viewport_w,
            viewport_h,
            metrics,
        );
        if !factor.is_finite() || factor <= 0.0 {
            return;
        }
        let new_scale = (layout.scale * factor).clamp(metrics.min_zoom, metrics.max_zoom);
        let (cx, cy) = cursor_pane_pos.unwrap_or((viewport_w * 0.5, viewport_h * 0.5));
        let (new_zoom, new_anchor) = zoom_around_cursor_with_metrics(
            buffer,
            &view,
            new_scale,
            pane.anchor,
            (viewport_w, viewport_h),
            (cx, cy),
            metrics,
        );

        let pane_mut = self.layout.active_pane_mut(slot);
        pane_mut.overrides.zoom_mode = Some(new_zoom);
        pane_mut.anchor = new_anchor;
        pane_mut.just_jumped = false;
        pane_mut.stop_smooth_scroll();
        self.refresh_active_page(slot);
        self.persist_pane_doc_state(slot);
        self.ensure_visible_page_images(slot);
        self.schedule_renders_for_slot(slot);
    }

    pub fn jump_back_in_active_pane(&mut self) -> bool {
        let cur = {
            let pane = self.active_pane();
            if let Some(lib) = pane.library() {
                JumpTarget::library(lib.selected_key.clone().unwrap_or_default(), lib.scroll_y)
            } else if let Some(buffer_id) = pane.buffer_id {
                JumpTarget::document(
                    buffer_id,
                    pane.anchor.anchor_page,
                    None,
                    pane.anchor.norm_y,
                    pane.anchor.norm_x,
                )
            } else {
                return false;
            }
        };
        let target = self.active_pane_mut().jumplist.jump_back(cur);
        if let Some(entry) = target {
            self.apply_jump_entry(entry);
            true
        } else {
            self.toast_info("Jump list", "At oldest position");
            false
        }
    }

    pub fn jump_forward_in_active_pane(&mut self) -> bool {
        let target = self.active_pane_mut().jumplist.jump_forward();
        if let Some(entry) = target {
            self.apply_jump_entry(entry);
            true
        } else {
            self.toast_info("Jump list", "At newest position");
            false
        }
    }

    pub(super) fn apply_jump_entry(&mut self, entry: JumpTarget) {
        match entry {
            JumpTarget::Document {
                buffer_id,
                page,
                epub_uri: _,
                norm_y,
                norm_x,
            } => {
                let Some(buffer) = self.buffers.get(buffer_id) else {
                    tracing::debug!(?buffer_id, "apply_jump_entry skipped: buffer missing");
                    return;
                };
                let clamped_page = clamp_page(page, buffer);
                let new_base = self.config.view_settings_for_path(Some(&buffer.path));
                let switched = self.active_pane().buffer_id != Some(buffer_id);
                if switched {
                    self.park_pane_library(self.active_slot);
                }
                let pane = self.active_pane_mut();
                if switched {
                    pane.set_document(buffer_id);
                    pane.base_view = new_base;
                    pane.overrides = Default::default();
                }
                pane.anchor = ScrollAnchor {
                    anchor_page: clamped_page,
                    norm_y: norm_y.clamp(0.0, 1.0),
                    norm_x: norm_x.clamp(0.0, 1.0),
                };
                pane.active_page = clamped_page;
                pane.just_jumped = true;
                pane.stop_smooth_scroll();
                if switched {
                    self.buffers.touch_mru(buffer_id);
                    self.prune_inactive_main_docs();
                    // Selection/search from the previous document must not survive
                    // a cross-buffer jump (yank would copy text that is not displayed).
                    self.sel_vis.selection = None;
                    self.pointer.hovered_link = None;
                    if self.search.state.buffer_id != Some(buffer_id) {
                        self.clear_search();
                    }
                }
                self.sync_mode_for_active_pane();
                self.sync_analytics_for_active_pane(false);
                if switched {
                    self.sync_discord_immediate();
                } else {
                    self.schedule_discord_debounce();
                }
                self.schedule_renders_for_slot(self.active_slot);
            }
            JumpTarget::Library { item_key, scroll_y } => {
                let pane_id = self.active_pane().id;
                let (viewport_w, viewport_h) = self.active_pane().last_viewport;
                let mut state = match self.library.parked_libraries.remove(&pane_id) {
                    Some(mut parked) => {
                        parked.card_width = self.config.raw.calibre.card_width;
                        parked
                    }
                    None => {
                        let mut fresh = LibraryState::from_config(&self.config.raw.calibre);
                        let (items, sections) = build_library_items_and_sections(
                            self.library.last_calibre_books.clone(),
                            &self.user.saved_docs,
                            &self.analytics,
                        );
                        fresh.set_data(items, sections);
                        fresh
                    }
                };
                state.scroll_y = scroll_y.max(0.0);
                if !item_key.is_empty() {
                    let _ = state.select_by_key(&item_key, viewport_w, viewport_h);
                }
                if viewport_w > 0.0 && viewport_h > 0.0 {
                    state.clamp_scroll(viewport_w, viewport_h);
                }
                self.active_pane_mut().set_library(state);
                self.render.tiles.clear_pane_protected(pane_id);
                self.after_pane_switch();
                self.reload_library_in_pane(pane_id);
            }
        }
    }
}
