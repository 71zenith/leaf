use super::*;

impl AppState {
    pub fn split_active(&mut self) {
        if self.layout.is_dual() {
            return;
        }
        let SplitLayout::Single(primary) = &self.layout else {
            return;
        };
        let mut secondary = primary.clone();
        secondary.id = self.pane_ids.alloc();
        secondary.jumplist = JumpList::new();
        secondary.stop_smooth_scroll();
        self.layout = SplitLayout::Dual {
            primary: primary.clone(),
            secondary,
            ratio: 0.5,
        };
        self.active_slot = SplitSlot::Secondary;
        self.schedule_all_pane_renders();
    }

    pub(super) fn close_active_pane(&mut self, effects: &mut Vec<EngineEffect>) {
        let active_id = self.active_pane().id;
        match &self.layout {
            SplitLayout::Single(_) => {
                effects.push(EngineEffect::Quit);
            }
            SplitLayout::Dual {
                primary, secondary, ..
            } => {
                self.pool.mailbox().clear_pane(active_id);
                self.pane_ids.free(active_id);
                let survivor = match self.active_slot {
                    SplitSlot::Primary => secondary.clone(),
                    SplitSlot::Secondary => primary.clone(),
                };
                self.layout = SplitLayout::Single(survivor);
                self.active_slot = SplitSlot::Primary;
                self.pending_open_by_pane.remove(&active_id);
                self.parked_libraries.remove(&active_id);
                if self.float.as_ref().is_some_and(|f| f.pane_id == active_id) {
                    self.float = None;
                }
                self.tiles.clear_pane_protected(active_id);
                self.prune_inactive_main_docs();
                self.schedule_all_pane_renders();
            }
        }
    }

    pub(super) fn close_active_buffer(&mut self) {
        // Library is a pseudo-buffer: `:bd` parks it and lands on the
        // most-recently-used document (or the welcome screen).
        if self.active_pane().library().is_some() {
            self.park_pane_library(self.active_slot);
            if let Some(next_bid) = self.buffers.mru_ids().first().copied()
                && let Some(path) = self.buffers.get(next_bid).map(|b| b.path.clone())
            {
                self.attach_existing_buffer_in_slot(&path, next_bid, self.active_slot);
            } else {
                self.show_welcome_in_slot(self.active_slot);
            }
            return;
        }
        let Some(victim_bid) = self.active_pane().buffer_id else {
            return;
        };
        if let Some(removed) = self.buffers.remove(victim_bid)
            && let Some(w) = &self.watcher
        {
            w.unwatch(&removed.path);
        }
        self.failed_tiles.retain(|t, _| t.buffer_id != victim_bid);
        self.failed_measures
            .retain(|key, _| key.version.buffer_id != victim_bid);
        if let Ok(mut req) = self.measure_requested.lock() {
            req.retain(|key| key.version.buffer_id != victim_bid);
        }
        self.text_cache
            .retain(|key, _| key.version.buffer_id != victim_bid);
        self.image_cache
            .retain(|key, _| key.version.buffer_id != victim_bid);
        self.link_cache
            .retain(|key, _| key.version.buffer_id != victim_bid);
        self.main_docs.retain(|v, _| v.buffer_id != victim_bid);
        if self
            .selection
            .as_ref()
            .is_some_and(|s| s.version.buffer_id == victim_bid)
        {
            self.selection = None;
        }
        if self.active_pane().buffer_id == Some(victim_bid) {
            // search hits belong to the closed buffer.
            self.clear_search();
        }
        self.tiles.evict_buffer(victim_bid);
        self.pool.mailbox().remove_buffer(victim_bid);

        let next_bid = self.buffers.mru_ids().first().copied();
        let mut cleared_panes: SmallVec<[PaneId; 2]> = SmallVec::new();
        for pane in self.layout.iter_mut() {
            pane.jumplist.remove_buffer(victim_bid);
            if pane.buffer_id == Some(victim_bid) {
                if let Some(nbid) = next_bid {
                    pane.set_document(nbid);
                    if let Some(buf) = self.buffers.get(nbid) {
                        pane.base_view = self.config.view_settings_for_path(Some(&buf.path));
                    }
                } else {
                    pane.set_empty();
                    cleared_panes.push(pane.id);
                }
                pane.anchor = ScrollAnchor::default();
                pane.active_page = 0;
                pane.overrides = Default::default();
            }
        }
        for pid in cleared_panes {
            self.tiles.clear_pane_protected(pid);
        }
        self.prune_inactive_main_docs();
        self.sync_mode_for_active_pane();
        self.schedule_all_pane_renders();
    }

    /// Hover peek state describes the pre-scroll position: drop it
    /// (and any Tier-1 hover float anchored at it) for `pane_id`.
    fn clear_hover_for_pane(&mut self, pane_id: PaneId) {
        if self
            .hovered_link
            .as_ref()
            .is_some_and(|(pid, _)| *pid == pane_id)
        {
            self.hovered_link = None;
        }
        if self
            .float
            .as_ref()
            .is_some_and(|f| f.pane_id == pane_id && f.tier == crate::float::FloatTier::Tier1Hover)
        {
            self.float = None;
        }
    }

    pub fn scroll_pane_by(&mut self, slot: SplitSlot, dx: f32, dy: f32) {
        let pane_id = self.layout.active_pane(slot).id;
        self.clear_hover_for_pane(pane_id);
        let pane = self.layout.active_pane(slot);
        let Some(bid) = pane.buffer_id else {
            return;
        };
        let Some(buf) = self.buffers.get(bid) else {
            return;
        };
        let view = pane.effective_view();
        let (vw, vh) = pane.last_viewport;
        let metrics = self.layout_metrics();
        let layout =
            compute_layout_with_metrics(buf, &view, pane.anchor, pane.just_jumped, vw, vh, metrics);
        let old_page = pane.active_page;
        let old_disp_sx = layout.scroll_x + pane.smooth_offset_x;
        let old_disp_sy = layout.scroll_y + pane.smooth_offset_y;
        let max_sx = (layout.total_width_px - vw).max(0.0);
        let max_sy = (layout.total_height_px + layout.overscroll_px - vh).max(0.0);
        let new_sx = (layout.scroll_x + dx).clamp(0.0, max_sx);
        let new_sy = (layout.scroll_y + dy).clamp(0.0, max_sy);

        let new_anchor = anchor_from_scroll(&layout, view.scroll_mode, new_sx, new_sy, vh);
        let new_layout =
            compute_layout_with_metrics(buf, &view, new_anchor, false, vw, vh, metrics);

        let pane_mut = self.layout.active_pane_mut(slot);
        pane_mut.anchor = new_anchor;
        pane_mut.active_page = new_layout.active_page;
        pane_mut.just_jumped = false;
        if view.smooth_scroll && view.scroll_mode == ScrollMode::Continuous {
            pane_mut.smooth_offset_x =
                (old_disp_sx - new_layout.scroll_x).clamp(-vw * 2.5, vw * 2.5);
            pane_mut.smooth_offset_y =
                (old_disp_sy - new_layout.scroll_y).clamp(-vh * 2.5, vh * 2.5);
        } else {
            pane_mut.stop_smooth_scroll();
        }
        if slot == self.active_slot {
            if old_page != new_layout.active_page {
                let is_seq = (new_layout.active_page as isize - old_page as isize).abs() <= 2;
                self.sync_analytics_for_active_pane(is_seq);
                self.schedule_discord_debounce();
            } else {
                self.analytics
                    .on_input_at(Instant::now(), now_unix_secs(), self.store.as_ref());
            }
        }
        self.persist_pane_doc_state(slot);
        self.schedule_renders_for_slot(slot);
    }

    pub fn any_pane_smooth_animating(&self) -> bool {
        self.layout
            .iter()
            .into_iter()
            .any(|p| p.is_smooth_animating())
    }

    pub fn step_smooth_scroll(&mut self, dt_secs: f32) -> bool {
        let speed = self.config.raw.view.smooth_scroll_speed;
        let mut still = false;
        for pane in self.layout.iter_mut() {
            if pane.is_smooth_animating() {
                still |= pane.step_smooth_scroll_with_speed(dt_secs, speed);
            }
        }
        still
    }

    pub(super) fn pan_or_turn_horizontal(&mut self, slot: SplitSlot, dir_sign: isize, count: u32) {
        let pane = self.layout.active_pane(slot);
        let Some(bid) = pane.buffer_id else {
            return;
        };
        let Some(buf) = self.buffers.get(bid) else {
            return;
        };
        let view = pane.effective_view();
        let (vw, vh) = pane.last_viewport;
        let layout = compute_layout_with_metrics(
            buf,
            &view,
            pane.anchor,
            pane.just_jumped,
            vw,
            vh,
            self.layout_metrics(),
        );

        let can_pan_h = layout.total_width_px > vw + 1.0;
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
        let pane = self.layout.active_pane(slot);
        let Some(bid) = pane.buffer_id else {
            return;
        };
        let Some(buf) = self.buffers.get(bid) else {
            return;
        };
        let view = pane.effective_view();
        let rows = build_spread_rows_cached(
            buf.id,
            buf.sizes_version,
            &buf.page_sizes,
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
            // at the boundary (or zero delta) turning is a no-op;
            // jumping would snap the anchor back to the row top.
            return;
        }
        let target_page = rows[target_row].min_page();
        let is_seq = row_delta.abs() == 1;
        self.jump_to_page_inner(slot, target_page, 0.0, 0.0, false, is_seq);
        // Q8/paged turns must persist the reading position.
        self.persist_pane_doc_state(slot);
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

    /// Jump carrying a page-relative horizontal position (search hits,
    /// links, bookmarks) that plain `jump_to_page` used to discard.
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

    /// Convert a page-relative (norm_x, norm_y) into the anchor's
    /// row-relative fractions (layout anchors are row-relative; in
    /// single-page rows this is the identity).
    pub(super) fn row_norm_for_page(
        &self,
        slot: SplitSlot,
        page_idx: u32,
        norm_x: f32,
        norm_y: f32,
    ) -> (f32, f32) {
        let pane = self.layout.active_pane(slot);
        let Some(buf) = pane.buffer_id.and_then(|bid| self.buffers.get(bid)) else {
            return (norm_x, norm_y);
        };
        let view = pane.effective_view();
        let rows = build_spread_rows_cached(
            buf.id,
            buf.sizes_version,
            &buf.page_sizes,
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

    /// Inverse of `row_norm_for_page` for the pane's current anchor:
    /// page-relative (norm_x, norm_y) of the anchor point.
    pub(super) fn page_norm_for_anchor(&self, slot: SplitSlot) -> (f32, f32) {
        let pane = self.layout.active_pane(slot);
        let page_idx = pane.anchor.anchor_page;
        let (rx, ry) = (pane.anchor.norm_x, pane.anchor.norm_y);
        let Some(buf) = pane.buffer_id.and_then(|bid| self.buffers.get(bid)) else {
            return (rx, ry);
        };
        let view = pane.effective_view();
        let rows = build_spread_rows_cached(
            buf.id,
            buf.sizes_version,
            &buf.page_sizes,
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
        let (pane_id, bid, origin_anchor) = {
            let pane = self.layout.active_pane(slot);
            (pane.id, pane.buffer_id, pane.anchor)
        };
        self.clear_hover_for_pane(pane_id);
        let Some(bid) = bid else {
            return;
        };
        let Some(buf) = self.buffers.get(bid) else {
            return;
        };
        let clamped_page = page_0based.min(buf.page_count().saturating_sub(1) as u32);
        let origin_entry = JumpTarget::document(
            bid,
            origin_anchor.anchor_page,
            None,
            origin_anchor.norm_y,
            origin_anchor.norm_x,
        );

        let (row_x, row_y) = self.row_norm_for_page(slot, clamped_page, norm_x, norm_y);
        let pane_mut = self.layout.active_pane_mut(slot);
        if record_jump {
            pane_mut.jumplist.push(origin_entry);
        }
        pane_mut.anchor = ScrollAnchor {
            anchor_page: clamped_page,
            norm_y: row_y,
            norm_x: row_x,
        };
        pane_mut.active_page = clamped_page;
        pane_mut.just_jumped = true;
        pane_mut.stop_smooth_scroll();
        if slot == self.active_slot {
            self.sync_analytics_for_active_pane(is_sequential);
            self.schedule_discord_debounce();
        }
        if record_jump {
            self.persist_pane_doc_state(slot);
        }
        self.schedule_renders_for_slot(slot);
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
        let Some(bid) = pane.buffer_id else {
            return;
        };
        let Some(buf) = self.buffers.get(bid) else {
            return;
        };
        let clamped_page = page_0based.min(buf.page_count().saturating_sub(1) as u32);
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
        self.schedule_renders_for_pane_impl(self.layout.active_pane(slot), false);
    }

    /// `active_page` is a layout-derived value; recompute it from
    /// the pane's current anchor/viewport instead of trusting the stale
    /// stored page after zoom, resize, or `:set` view changes.
    pub(super) fn refresh_active_page(&mut self, slot: SplitSlot) {
        let pane = self.layout.active_pane(slot);
        let Some(bid) = pane.buffer_id else {
            return;
        };
        let view = pane.effective_view();
        let anchor = pane.anchor;
        let just_jumped = pane.just_jumped;
        let (vw, vh) = pane.last_viewport;
        let Some(buf) = self.buffers.get(bid) else {
            return;
        };
        let metrics = self.layout_metrics();
        let active_page =
            compute_layout_with_metrics(buf, &view, anchor, just_jumped, vw, vh, metrics)
                .active_page;
        self.layout.active_pane_mut(slot).active_page = active_page;
    }

    pub fn step_zoom(&mut self, slot: SplitSlot, factor: f32, cursor_pane_pos: Option<(f32, f32)>) {
        let pane = self.layout.active_pane(slot);
        let Some(bid) = pane.buffer_id else {
            return;
        };
        let Some(buf) = self.buffers.get(bid) else {
            return;
        };
        let view = pane.effective_view();
        let (vw, vh) = pane.last_viewport;
        let metrics = self.layout_metrics();
        let layout =
            compute_layout_with_metrics(buf, &view, pane.anchor, pane.just_jumped, vw, vh, metrics);
        let new_scale = (layout.scale * factor).clamp(metrics.min_zoom, metrics.max_zoom);
        let (cx, cy) = cursor_pane_pos.unwrap_or((vw * 0.5, vh * 0.5));
        let (new_zoom, new_anchor) = zoom_around_cursor_with_metrics(
            buf,
            &view,
            new_scale,
            pane.anchor,
            (vw, vh),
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
        self.schedule_renders_for_slot(slot);
    }

    pub fn jump_back_in_active_pane(&mut self) -> bool {
        let cur = {
            let pane = self.active_pane();
            if let Some(lib) = pane.library() {
                JumpTarget::library(lib.selected_key.clone().unwrap_or_default(), lib.scroll_y)
            } else if let Some(bid) = pane.buffer_id {
                JumpTarget::document(
                    bid,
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
            false
        }
    }

    pub fn jump_forward_in_active_pane(&mut self) -> bool {
        let target = self.active_pane_mut().jumplist.jump_forward();
        if let Some(entry) = target {
            self.apply_jump_entry(entry);
            true
        } else {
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
                let Some(buf) = self.buffers.get(buffer_id) else {
                    return;
                };
                let max_page = buf.page_count().saturating_sub(1) as u32;
                let clamped_page = page.min(max_page);
                let new_base = self.config.view_settings_for_path(Some(&buf.path));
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
                    // Selection/search from the previous document must
                    // not survive a cross-buffer jump (yank would copy
                    // text from a document that is not displayed).
                    self.selection = None;
                    self.hovered_link = None;
                    if self.search.buffer_id != Some(buffer_id) {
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
                let (vw, vh) = self.active_pane().last_viewport;
                let mut state = match self.parked_libraries.remove(&pane_id) {
                    Some(mut parked) => {
                        parked.card_width = self.config.raw.calibre.card_width;
                        parked
                    }
                    None => {
                        let mut fresh = LibraryState::from_config(&self.config.raw.calibre);
                        let (items, sections) = build_library_items_and_sections(
                            self.last_calibre_books.clone(),
                            &self.saved_docs,
                            &self.analytics,
                        );
                        fresh.set_data(items, sections);
                        fresh
                    }
                };
                state.scroll_y = scroll_y.max(0.0);
                if !item_key.is_empty() {
                    let _ = state.select_by_key(&item_key, vw, vh);
                }
                // Clamp the restored scroll to the (possibly
                // resized) pane.
                if vw > 0.0 && vh > 0.0 {
                    state.clamp_scroll(vw, vh);
                }
                self.active_pane_mut().set_library(state);
                self.tiles.clear_pane_protected(pane_id);
                self.after_pane_switch();
                self.reload_library_in_pane(pane_id);
            }
        }
    }

    pub fn enter_link_hints(&mut self, peek_only: bool) {
        let (pane_id, bid, vw, vh) = {
            let p = self.active_pane();
            (p.id, p.buffer_id, p.last_viewport.0, p.last_viewport.1)
        };
        let Some(bid) = bid else {
            self.push_toast(
                NotifySeverity::Warn,
                "No open buffer",
                "Open a document to follow links",
            );
            return;
        };

        let visible_pages = {
            let Some(buf) = self.buffers.get(bid) else {
                return;
            };
            let pane = self.active_pane();
            let view = pane.effective_view();
            let layout = compute_layout_with_metrics(
                buf,
                &view,
                pane.anchor,
                pane.just_jumped,
                vw,
                vh,
                self.layout_metrics(),
            );
            let mut pages = Vec::new();
            for row in &layout.rows {
                for p in &row.pages {
                    let px = p.doc_x - layout.scroll_x;
                    let py = p.doc_y - layout.scroll_y;
                    if px + p.width_px >= 0.0 && px <= vw && py + p.height_px >= 0.0 && py <= vh {
                        pages.push((p.page_idx, px, py, p.width_px, p.height_px));
                    }
                }
            }
            pages
        };

        // Links and images share the hint alphabet: an image hint
        // copies the image (follow mode) or peeks it (peek mode).
        let hint_version = self.buffers.get(bid).map(|b| b.version()).unwrap_or(
            crate::buffer::BufferVersion::new(bid, crate::buffer::ReloadEpoch(0)),
        );
        let mut candidates: Vec<(PageLink, [f32; 4], Option<[f32; 4]>)> = Vec::new();
        for (page_idx, px, py, pw, ph) in visible_pages {
            let links = self.ensure_page_links(bid, page_idx).to_vec();
            for link in links {
                let lx = px + link.rect_norm[0] * pw;
                let ly = py + link.rect_norm[1] * ph;
                let lw = ((link.rect_norm[2] - link.rect_norm[0]) * pw).max(4.0);
                let lh = ((link.rect_norm[3] - link.rect_norm[1]) * ph).max(4.0);
                if lx + lw >= 0.0 && lx <= vw && ly + lh >= 0.0 && ly <= vh {
                    candidates.push((link, [lx, ly, lw, lh], None));
                }
            }
            if let Some(images) = self.ensure_page_images(bid, page_idx) {
                for rect in images.iter() {
                    let lx = px + rect[0] * pw;
                    let ly = py + rect[1] * ph;
                    let lw = ((rect[2] - rect[0]) * pw).max(4.0);
                    let lh = ((rect[3] - rect[1]) * ph).max(4.0);
                    if lx + lw >= 0.0 && lx <= vw && ly + lh >= 0.0 && ly <= vh {
                        let synthetic = PageLink {
                            rect_norm: *rect,
                            source_page: page_idx,
                            target: LinkTarget::Internal {
                                page_idx,
                                norm_x: Some((rect[0] + rect[2]) * 0.5),
                                norm_y: Some((rect[1] + rect[3]) * 0.5),
                            },
                            uri: String::new(),
                        };
                        candidates.push((synthetic, [lx, ly, lw, lh], Some(*rect)));
                    }
                }
            }
        }

        if candidates.is_empty() {
            self.push_toast(
                NotifySeverity::Info,
                "No visible links or images",
                "No hyperlinks or images found on visible pages",
            );
            return;
        }

        let labels = generate_hint_labels_with_alphabet(
            candidates.len(),
            &self.config.raw.general.hint_chars,
        );
        let items = candidates
            .into_iter()
            .zip(labels)
            .map(|((link, pane_rect, image_rect), label)| LinkHintItem {
                label,
                version: hint_version,
                link,
                pane_rect,
                image_rect,
            })
            .collect();

        self.link_hints = Some(LinkHintState {
            pane_id,
            peek_only,
            typed: String::new(),
            items,
        });
        self.mode = InputMode::LinkHints;
    }

    pub fn on_link_hint_backspace(&mut self) {
        if let Some(hints) = &mut self.link_hints {
            hints.typed.pop();
        }
    }

    pub fn on_link_hint_char(&mut self, ch: char) -> Vec<EngineEffect> {
        let effects = Vec::new();
        let Some(hints) = &mut self.link_hints else {
            self.exit_submode_to_base();
            return effects;
        };
        let mut next_typed = hints.typed.clone();
        next_typed.push(ch);
        if !hints.has_prefix(&next_typed) {
            return effects;
        }
        hints.typed = next_typed;
        let Some(matched) = hints.exact_match(&hints.typed).cloned() else {
            return effects;
        };

        let pane_id = hints.pane_id;
        let peek_only = hints.peek_only;
        let image_rect = matched.image_rect;
        self.exit_submode_to_base();

        if let Some(rect) = image_rect {
            if peek_only {
                self.open_link_peek_float(
                    pane_id,
                    &matched.link,
                    matched.pane_rect,
                    FloatTier::Tier3Focused,
                );
                if let Some(slot) = self.slot_for_pane_id(pane_id) {
                    self.schedule_renders_for_slot(slot);
                }
                return effects;
            }
            // Follow mode on an image hint copies the image itself
            // (RGBA pixels to the clipboard). Rasterization runs on a
            // helper thread (it opens its own document handle); the
            // result returns as WorkerEvent::ImageCopied and is
            // version-checked there, so a reload landing meanwhile
            // can't apply this rect to new content.
            let page = matched.link.source_page;
            let version = matched.version;
            let Some(bid) = self.layout.pane_by_id(pane_id).and_then(|p| p.buffer_id) else {
                return effects;
            };
            let Some(buf) = self.buffers.get(bid) else {
                return effects;
            };
            if buf.version() != version {
                self.push_toast(
                    NotifySeverity::Warn,
                    "Image copy failed",
                    "Document changed since the hint was shown",
                );
                return effects;
            }
            let path = buf.path.clone();
            let format = buf.format;
            let epub_cfg = self.config.raw.epub.clone();
            let mu_idx = buf.mupdf_page_index(page as usize);
            let region_copy_dpi = self.config.raw.render.region_copy_dpi;
            let region_copy_max_edge = self.config.raw.render.region_copy_max_edge;
            let tx = self.worker_events_tx.clone();
            let spawn_result = std::thread::Builder::new()
                .name("leaf-image-copy".to_owned())
                .spawn(move || {
                    let result = crate::pipe::rasterize_page_region_rgba(
                        &path,
                        format,
                        &epub_cfg,
                        mu_idx,
                        rect,
                        region_copy_dpi,
                        region_copy_max_edge,
                    )
                    .map(|(rgba, w, h)| (std::sync::Arc::from(rgba), w, h))
                    .map_err(|e| e.to_string());
                    crate::render::pool::send_event(
                        &tx,
                        WorkerEvent::ImageCopied {
                            pane_id,
                            version,
                            result,
                        },
                    );
                });
            if spawn_result.is_err() {
                self.push_toast(
                    NotifySeverity::Warn,
                    "Image copy failed",
                    "Could not start the image rasterizer thread",
                );
            }
            return effects;
        }

        if peek_only {
            match &matched.link.target {
                LinkTarget::Internal { .. } => {
                    self.open_link_peek_float(
                        pane_id,
                        &matched.link,
                        matched.pane_rect,
                        FloatTier::Tier3Focused,
                    );
                    if let Some(slot) = self.slot_for_pane_id(pane_id) {
                        self.schedule_renders_for_slot(slot);
                    }
                }
                LinkTarget::External(url) => {
                    self.push_toast(NotifySeverity::Info, "External link URL", url.clone());
                }
            }
        } else {
            match matched.link.target {
                LinkTarget::External(url) => {
                    self.launch_external_url(&url);
                }
                LinkTarget::Internal {
                    page_idx,
                    norm_x,
                    norm_y,
                } => {
                    if let Some(slot) = self.slot_for_pane_id(pane_id) {
                        self.float = None;
                        self.jump_to_page_xy(
                            slot,
                            page_idx,
                            norm_x.unwrap_or(0.0),
                            norm_y.unwrap_or(0.0),
                            true,
                        );
                    }
                }
            }
        }
        effects
    }

    pub fn on_mark_register_key(&mut self, reg: char) -> Vec<EngineEffect> {
        let effects = Vec::new();
        let mode = self.mode;
        self.exit_submode_to_base();
        match mode {
            InputMode::MarkSet => self.set_bookmark(reg),
            InputMode::MarkJump => {
                if reg == '\'' || reg == '`' {
                    self.jump_back_in_active_pane();
                } else {
                    self.jump_bookmark(reg);
                }
            }
            _ => {}
        }
        self.sync_mode_for_active_pane();
        effects
    }

    pub fn set_bookmark(&mut self, reg: char) {
        if !is_valid_mark_register(reg) {
            self.push_toast(
                NotifySeverity::Warn,
                "Invalid mark",
                "Use a-z (local) or A-Z / 0-9 (global bookmark)",
            );
            return;
        }
        let (path, title, label, page, norm_y, norm_x) = {
            let pane = self.active_pane();
            let Some(bid) = pane.buffer_id else {
                return;
            };
            let Some(buf) = self.buffers.get(bid) else {
                return;
            };
            let ch_label = buf
                .chapter_title(pane.anchor.anchor_page)
                .map(str::to_owned)
                .unwrap_or_else(|| format!("Page {}", pane.anchor.anchor_page + 1));
            // Store PAGE-relative fractions (anchor is row-relative;
            // jumps consume page-relative and convert) — storing the
            // row-relative anchor would double-apply slot offsets in
            // dual-spread views.
            let (page_norm_x, page_norm_y) = self.page_norm_for_anchor(self.active_slot);
            (
                buf.path.clone(),
                buf.title.clone(),
                ch_label,
                pane.anchor.anchor_page,
                page_norm_y,
                page_norm_x,
            )
        };
        let scope_path = is_local_register(reg).then(|| path.clone());
        let entry = BookmarkEntry {
            scope_path,
            register: reg,
            target_path: path,
            title,
            label,
            page,
            norm_y,
            norm_x,
            updated_at: now_unix_secs(),
        };
        self.bookmarks.insert(entry.clone());
        if let Some(store) = &self.store {
            store.upsert_bookmark(entry);
        }
        let kind = if is_local_register(reg) {
            "Local bookmark"
        } else {
            "Global bookmark"
        };
        self.push_toast(
            NotifySeverity::Ok,
            format!("{kind} '{reg}' set"),
            format!("p.{}", page + 1),
        );
    }

    pub fn jump_bookmark(&mut self, reg: char) {
        if !is_valid_mark_register(reg) {
            self.push_toast(
                NotifySeverity::Warn,
                "Invalid mark",
                "Use a-z (local) or A-Z / 0-9 (global bookmark)",
            );
            return;
        }
        let active_path = self
            .active_pane()
            .buffer_id
            .and_then(|bid| self.buffers.get(bid))
            .map(|b| b.path.clone());
        let Some(entry) = self
            .bookmarks
            .get_for_doc(active_path.as_deref(), reg)
            .cloned()
        else {
            self.push_toast(
                NotifySeverity::Warn,
                format!("Mark '{reg}' not set"),
                "Press m <key> to save a bookmark",
            );
            return;
        };
        self.jump_to_bookmark_entry(&entry);
    }

    pub fn jump_to_bookmark_entry(&mut self, entry: &BookmarkEntry) {
        let cur_path = self
            .active_pane()
            .buffer_id
            .and_then(|bid| self.buffers.get(bid))
            .map(|b| b.path.clone());

        if cur_path.as_deref() == Some(entry.target_path.as_path()) {
            self.jump_to_page_xy(
                self.active_slot,
                entry.page,
                entry.norm_x,
                entry.norm_y,
                true,
            );
            return;
        }

        // Record current position before switching document so `C-o` can return across buffers.
        let origin_jump = {
            let pane = self.active_pane();
            pane.buffer_id.map(|bid| {
                JumpTarget::document(
                    bid,
                    pane.anchor.anchor_page,
                    None,
                    pane.anchor.norm_y,
                    pane.anchor.norm_x,
                )
            })
        };

        match self.open_path_in_slot(&entry.target_path, self.active_slot) {
            Ok(_) => {
                if let Some(origin) = origin_jump {
                    self.active_pane_mut().jumplist.push(origin);
                }
                self.jump_to_page_xy(
                    self.active_slot,
                    entry.page,
                    entry.norm_x,
                    entry.norm_y,
                    false,
                );
            }
            Err(err) => {
                self.push_toast(
                    NotifySeverity::Error,
                    "Bookmark open failed",
                    err.to_string(),
                );
            }
        }
    }

    pub fn delete_bookmark(&mut self, reg: char) {
        if !is_valid_mark_register(reg) {
            return;
        }
        let active_path = self
            .active_pane()
            .buffer_id
            .and_then(|bid| self.buffers.get(bid))
            .map(|b| b.path.clone());
        let removed = if is_local_register(reg) {
            active_path.as_ref().and_then(|p| {
                let r = self.bookmarks.remove_local(p, reg);
                if r.is_some()
                    && let Some(store) = &self.store
                {
                    store.delete_bookmark(Some(p.clone()), reg);
                }
                r
            })
        } else {
            let r = self.bookmarks.remove_global(reg);
            if r.is_some()
                && let Some(store) = &self.store
            {
                store.delete_bookmark(None, reg);
            }
            r
        };
        if removed.is_some() {
            self.push_toast(NotifySeverity::Ok, format!("Deleted mark '{reg}'"), "");
        } else {
            self.push_toast(NotifySeverity::Warn, format!("Mark '{reg}' not set"), "");
        }
    }
}
