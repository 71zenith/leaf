use super::*;

impl AppState {
    pub(super) fn make_measure_job(
        buffer: &Buffer,
        reload_epoch: crate::buffer::ReloadEpoch,
        logical_page: usize,
    ) -> MeasurePageJob {
        MeasurePageJob {
            buffer_id: buffer.id,
            generation: buffer_generation(buffer.id),
            reload_epoch,
            path: buffer.path.clone(),
            format: buffer.format,
            logical_page,
            mupdf_page_idx: buffer.mupdf_page_index(logical_page),
        }
    }

    /// Mark `jobs` as requested and enqueue them (attach/reload path;
    /// the lazy path adds failed-probe backoff on top of this set).
    pub(super) fn enqueue_measure_jobs(&self, jobs: Vec<MeasurePageJob>) {
        self.render
            .tracker
            .mark_measures_requested(jobs.iter().map(|job| {
                crate::buffer::PageKey::new(
                    crate::buffer::BufferVersion::new(job.buffer_id, job.reload_epoch),
                    job.logical_page as u32,
                )
            }));
        if let Some(mailbox) = self.worker_mailbox() {
            mailbox.enqueue_measure_jobs(jobs);
        }
    }

    fn tile_id_for(buffer: &Buffer, page_idx: u32, zoom_bucket: u16) -> TileId {
        TileId {
            buffer_id: buffer.id,
            reload_epoch: buffer.reload_epoch,
            page_idx,
            zoom_bucket,
        }
    }

    pub(super) fn clear_pane_render_state(&self, pane_id: PaneId) {
        self.render.tiles.clear_pane_protected(pane_id);
        self.tile_requests.clear_pane(pane_id);
    }

    /// Enqueue a measure job for a visible page still at the unmeasured seed;
    /// the attach-time cap only covers the first pages + anchor window.
    fn enqueue_lazy_measure(&self, buffer: &Buffer, page_idx: u32) {
        let key = buffer.page_key(page_idx);
        // Back off after a failed probe so a corrupt page cannot churn workers.
        if !self
            .render
            .tracker
            .try_request_measure(key, self.clock.now())
        {
            return;
        }
        if let Some(mailbox) = self.worker_mailbox() {
            mailbox.enqueue_measure_jobs(vec![Self::make_measure_job(
                buffer,
                buffer.reload_epoch,
                page_idx as usize,
            )]);
        }
    }

    pub(super) fn tile_failed_recently(&self, tile_id: &TileId) -> bool {
        self.render
            .tracker
            .is_tile_backed_off(tile_id, self.clock.now())
    }

    fn effective_render_scale(&self, buffer: &Buffer, page_idx: u32, layout_scale: f32) -> f32 {
        if self.flags.crop_margins {
            let key = crate::buffer::PageKey::new(buffer.version(), page_idx);
            layout_scale * self.page_crop_scale(&key)
        } else {
            layout_scale
        }
    }

    fn make_tile_job(
        &self,
        pane_id: PaneId,
        buffer: &Buffer,
        page_idx: u32,
        bucket: u16,
        scale: f32,
    ) -> (TileId, RenderPageJob) {
        let tile_id = Self::tile_id_for(buffer, page_idx, bucket);
        let page_size = buffer.page_sizes[page_idx as usize];
        let (tw, th) = clamp_raster_dimensions(
            page_size.width,
            page_size.height,
            scale,
            self.flags.scale_factor,
            crate::config::constants::MAX_TEXTURE_EDGE,
        );
        (
            tile_id,
            RenderPageJob {
                pane_id,
                tile_id,
                path: buffer.path.clone(),
                format: buffer.format,
                mupdf_page_idx: buffer.mupdf_page_index(page_idx as usize),
                target_w: tw,
                target_h: th,
            },
        )
    }

    pub fn schedule_all_pane_renders(&self) {
        match &self.layout {
            SplitLayout::Single(p) => self.schedule_renders_for_pane(p),
            SplitLayout::Dual {
                primary, secondary, ..
            } => {
                self.schedule_renders_for_pane(primary);
                self.schedule_renders_for_pane(secondary);
            }
        }
    }

    pub fn schedule_renders_for_slot(&self, slot: SplitSlot) {
        self.schedule_renders_for_pane(self.layout.active_pane(slot));
    }

    pub fn schedule_renders_for_pane_id(&self, pane_id: PaneId) {
        if let Some(p) = self.layout.pane_by_id(pane_id) {
            self.schedule_renders_for_pane(p);
        }
    }

    pub(super) fn schedule_renders_for_pane(&self, pane: &Pane) {
        if self
            .overlays
            .page_map
            .as_ref()
            .is_some_and(|m| m.pane_id == pane.id)
        {
            return;
        }
        self.schedule_renders_for_pane_impl(pane, true);
    }

    pub(super) fn schedule_renders_for_pane_impl(&self, pane: &Pane, include_prefetch: bool) {
        let Some(buffer_id) = pane.buffer_id else {
            self.clear_pane_render_state(pane.id);
            return;
        };
        let Some(buffer) = self.buffers.get(buffer_id) else {
            self.clear_pane_render_state(pane.id);
            return;
        };

        let view = pane.effective_view();
        let (viewport_w, viewport_h) = pane.last_viewport;
        let layout = compute_layout_with_metrics(
            buffer,
            &view,
            pane.anchor,
            pane.just_jumped,
            viewport_w,
            viewport_h,
            self.layout_metrics(),
        );
        if layout.rows.is_empty() {
            tracing::warn!(pane_id = ?pane.id, ?buffer_id, "empty layout rows; clearing pane render state");
            // No visible rows: drop stale wanted/protected state so workers stop
            // rendering for a layout that no longer exists.
            self.clear_pane_render_state(pane.id);
            return;
        }

        let bucket = quantize_zoom_bucket(layout.scale, self.flags.scale_factor);

        let mut visible_rows = Vec::new();
        let mut visible_candidates = Vec::new();
        let mut protected_tiles: HashSet<TileId> = HashSet::new();
        let (display_scroll_x, display_scroll_y) =
            crate::pane::effective_display_scroll(pane, &layout, viewport_w, viewport_h);
        let vis_top = layout.scroll_y.min(display_scroll_y) - ROW_GAP_PX;
        let vis_bot = layout.scroll_y.max(display_scroll_y) + viewport_h + ROW_GAP_PX;
        let view_center_y = display_scroll_y + viewport_h * 0.5;

        let rows_to_check: &[crate::pane::PositionedRow] = match view.scroll_mode {
            ScrollMode::Paged => &layout.rows,
            ScrollMode::Continuous => layout.visible_rows_in_band(vis_top, vis_bot),
        };
        for row in rows_to_check {
            visible_rows.push(row.row_idx);
            let row_center_y = row.doc_y + row.height_px * 0.5;
            let dist = (row_center_y - view_center_y).abs();
            for page in &row.pages {
                visible_candidates.push((dist, page.page_idx));
            }
        }

        const MAX_VISIBLE_RENDER_JOBS: usize = 32;
        const MAX_VISIBLE_MEASURE_JOBS: usize = 32;
        if visible_candidates.len() > MAX_VISIBLE_RENDER_JOBS {
            visible_candidates.sort_by(|a, b| a.0.total_cmp(&b.0));
        }
        let pane_id = pane.id;
        let visible_pages: Vec<u32> = visible_candidates
            .into_iter()
            .take(MAX_VISIBLE_RENDER_JOBS)
            .map(|(_, page_idx)| page_idx)
            .collect();
        let Some(buffer) = self.buffers.get(buffer_id) else {
            return;
        };
        let mut visible_jobs = Vec::with_capacity(visible_pages.len());
        let mut measure_count = 0usize;
        for page_idx in visible_pages {
            let render_scale = self.effective_render_scale(buffer, page_idx, layout.scale);
            let render_bucket = quantize_zoom_bucket(render_scale, self.flags.scale_factor);
            let (tile_id, job) =
                self.make_tile_job(pane_id, buffer, page_idx, render_bucket, render_scale);
            protected_tiles.insert(tile_id);
            if measure_count < MAX_VISIBLE_MEASURE_JOBS
                && !buffer.page_sizes[page_idx as usize].measured
            {
                self.enqueue_lazy_measure(buffer, page_idx);
                measure_count += 1;
            }
            if !self.render.tiles.contains(&tile_id) && !self.tile_failed_recently(&tile_id) {
                visible_jobs.push(job);
            }
        }

        if self.mode() == InputMode::Magnify
            && pane.id == self.active_pane().id
            && let Some(mag) = &self.overlays.magnify
        {
            let mag_bucket =
                quantize_zoom_bucket(layout.scale * mag.zoom_factor, self.flags.scale_factor);
            // Mirror the view: clamped lens centre against effective (smooth-scroll)
            // display scroll, not the raw reticle against settled scroll.
            let [lx, ly, lw, lh] = mag.lens_rect_in_pane(viewport_w, viewport_h);
            let (center_x, center_y) = (lx + lw * 0.5, ly + lh * 0.5);
            if let Some(p) =
                layout.page_at_doc_point(display_scroll_x + center_x, display_scroll_y + center_y)
            {
                let (mag_tid, job) = self.make_tile_job(
                    pane.id,
                    buffer,
                    p.page_idx,
                    mag_bucket,
                    layout.scale * mag.zoom_factor,
                );
                protected_tiles.insert(mag_tid);
                if !self.render.tiles.contains(&mag_tid) && !self.tile_failed_recently(&mag_tid) {
                    visible_jobs.push(job);
                }
            }
        }

        // Include an open PdfLinkPeek target page so `set_pane_requests` does not
        // drop or cancel the peek preview render.
        if let Some(f) = &self.overlays.float
            && f.pane_id == pane.id
            && let FloatPayload::PdfLinkPeek {
                buffer_id: target_buffer_id,
                target_page,
                ..
            } = &f.payload
            && let Some(target_buffer) = self.buffers.get(*target_buffer_id)
            && (*target_page as usize) < target_buffer.page_count()
        {
            let peek_tile_id = Self::tile_id_for(target_buffer, *target_page, bucket);
            protected_tiles.insert(peek_tile_id);
            if !self.render.tiles.contains(&peek_tile_id)
                && !self.tile_failed_recently(&peek_tile_id)
                && !visible_jobs.iter().any(|j| j.tile_id == peek_tile_id)
            {
                let (_, job) =
                    self.make_tile_job(pane.id, target_buffer, *target_page, bucket, layout.scale);
                visible_jobs.push(job);
            }
        }

        let mut prefetch_jobs = Vec::new();
        if include_prefetch {
            let all_rows = build_spread_rows_cached(
                buffer.id,
                buffer.sizes_version,
                &buffer.page_sizes,
                view.spread,
                view.spread_offset,
                view.direction,
            );
            let min_vis = visible_rows
                .iter()
                .copied()
                .min()
                .unwrap_or(layout.active_row);
            let max_vis = visible_rows
                .iter()
                .copied()
                .max()
                .unwrap_or(layout.active_row);
            let prefetch_radius = self.config.raw.render.prefetch_pages;
            let prefetch_start = min_vis.saturating_sub(prefetch_radius);
            let prefetch_end = (max_vis + prefetch_radius).min(all_rows.len().saturating_sub(1));

            for (r_idx, row) in all_rows
                .iter()
                .enumerate()
                .take(prefetch_end + 1)
                .skip(prefetch_start)
            {
                if visible_rows.contains(&r_idx) {
                    continue;
                }
                for slot in &row.slots {
                    let tile_id = Self::tile_id_for(buffer, slot.page_idx, bucket);
                    if !buffer.page_sizes[slot.page_idx as usize].measured {
                        self.enqueue_lazy_measure(buffer, slot.page_idx);
                    }
                    if !self.render.tiles.contains(&tile_id) && !self.tile_failed_recently(&tile_id)
                    {
                        let (_, job) = self.make_tile_job(
                            pane.id,
                            buffer,
                            slot.page_idx,
                            bucket,
                            layout.scale,
                        );
                        prefetch_jobs.push(job);
                    }
                }
            }
        }

        self.render
            .tiles
            .set_pane_protected(pane.id, protected_tiles);
        self.tile_requests
            .set_pane_requests(pane.id, visible_jobs, prefetch_jobs);
    }

    fn clear_orphaned_gpu_tiles(&mut self) {
        if self.render.tiles.is_empty() && !self.render.gpu_resident_tiles.is_empty() {
            self.render.gpu_resident_tiles.clear();
            self.render.last_staged_pages.clear();
            self.pending_effects.push(EngineEffect::ClearAllTiles);
        }
    }

    /// Reconcile GPU tile residency with CPU cache evictions and empty
    /// caches, emitting `ClearAllTiles` / `TileEvicted` via `pending_effects`.
    pub(super) fn flush_tile_evictions(&mut self) {
        self.clear_orphaned_gpu_tiles();
        let evictions = self.render.tiles.take_evictions();
        if !evictions.is_empty() {
            tracing::trace!(count = evictions.len(), "flushing tile evictions");
            for tile_id in &evictions {
                self.render.gpu_resident_tiles.remove(tile_id);
            }
            self.render.last_staged_pages.clear();
            self.pending_effects
                .push(EngineEffect::TileEvicted(evictions));
        }
    }

    /// Stage CPU-cached tiles visible in active panes that are not yet GPU-resident,
    /// emitting `UploadTile` / `ClearAllTiles` through `pending_effects`.
    pub fn stage_visible_gpu_tiles(&mut self, skip_if_unchanged: bool) {
        self.clear_orphaned_gpu_tiles();
        let mut uploads = Vec::new();
        let mut visible_pages = Vec::new();
        for slot in [SplitSlot::Primary, SplitSlot::Secondary] {
            if slot == SplitSlot::Secondary && !self.layout.is_dual() {
                continue;
            }
            let pane = self.layout.active_pane(slot);
            let pane_id = pane.id;
            let Some(buffer_id) = pane.buffer_id else {
                self.render.last_staged_pages.remove(&pane_id);
                continue;
            };
            let Some(buffer) = self.buffers.get(buffer_id) else {
                self.render.last_staged_pages.remove(&pane_id);
                continue;
            };
            let Some(layout) = self.try_layout_for(slot) else {
                continue;
            };
            let (viewport_width, viewport_height) = pane.last_viewport;
            let epoch = buffer.reload_epoch;
            let (_, display_scroll_y) = crate::pane::effective_display_scroll(
                pane,
                &layout,
                viewport_width,
                viewport_height,
            );
            let visible_doc_top = layout.scroll_y.min(display_scroll_y) - 20.0;
            let visible_doc_bottom = layout.scroll_y.max(display_scroll_y) + viewport_height + 20.0;
            visible_pages.clear();
            let mut min_visible_page = u32::MAX;
            let mut max_visible_page = 0u32;
            for row in layout.visible_rows_in_band(visible_doc_top, visible_doc_bottom) {
                for page in &row.pages {
                    min_visible_page = min_visible_page.min(page.page_idx);
                    max_visible_page = max_visible_page.max(page.page_idx);
                    visible_pages.push(page.page_idx);
                }
            }
            if visible_pages.is_empty() {
                continue;
            }
            let active_bucket = quantize_zoom_bucket(
                self.effective_render_scale(buffer, pane.active_page, layout.scale),
                self.flags.scale_factor,
            );
            let staged_signature = (
                buffer.id,
                epoch,
                min_visible_page,
                max_visible_page,
                active_bucket,
            );
            if skip_if_unchanged
                && self.render.last_staged_pages.get(&pane_id) == Some(&staged_signature)
            {
                continue;
            }
            self.render
                .last_staged_pages
                .insert(pane_id, staged_signature);
            for &page_idx in &visible_pages {
                let page_bucket = quantize_zoom_bucket(
                    self.effective_render_scale(buffer, page_idx, layout.scale),
                    self.flags.scale_factor,
                );
                if let Some(tile_id) = self.render.tiles.best_available_with_epoch_fallback_cached(
                    buffer.id,
                    epoch,
                    page_idx,
                    page_bucket,
                ) && !self.render.gpu_resident_tiles.contains(&tile_id)
                    && let Some(cached) = self.render.tiles.get_cached(&tile_id)
                {
                    self.render.gpu_resident_tiles.insert(tile_id);
                    uploads.push(EngineEffect::UploadTile {
                        tile_id,
                        width: cached.width,
                        height: cached.height,
                        rgba: Arc::clone(&cached.rgba),
                    });
                }
            }
        }
        if !uploads.is_empty() {
            tracing::trace!(count = uploads.len(), "staging visible GPU tiles");
        }
        self.pending_effects.extend(uploads);
    }

    /// Returns `true` once no active pane has a pending document open, loading library,
    /// or uncached visible page tiles.
    pub fn is_render_idle(&self) -> bool {
        if self.any_pane_smooth_animating() {
            return false;
        }
        if self
            .pending_effects
            .iter()
            .any(|e| matches!(e, EngineEffect::UploadTile { .. }))
        {
            return false;
        }
        for slot in [SplitSlot::Primary, SplitSlot::Secondary] {
            if slot == SplitSlot::Secondary && !self.layout.is_dual() {
                continue;
            }
            let pane = self.layout.active_pane(slot);
            if self.pane_has_pending_open(pane.id) {
                return false;
            }
            if pane.library().is_some_and(|l| l.loading) {
                return false;
            }
            let Some(buffer_id) = pane.buffer_id else {
                continue;
            };
            let Some(buffer) = self.buffers.get(buffer_id) else {
                continue;
            };
            let Some(layout) = self.try_layout_for(slot) else {
                continue;
            };
            let (viewport_width, viewport_height) = pane.last_viewport;
            let epoch = buffer.reload_epoch;
            let (_, display_scroll_y) = crate::pane::effective_display_scroll(
                pane,
                &layout,
                viewport_width,
                viewport_height,
            );
            let visible_doc_top = layout.scroll_y.min(display_scroll_y) - 20.0;
            let visible_doc_bottom = layout.scroll_y.max(display_scroll_y) + viewport_height + 20.0;
            for row in layout.visible_rows_in_band(visible_doc_top, visible_doc_bottom) {
                for page in &row.pages {
                    let page_bucket = quantize_zoom_bucket(
                        self.effective_render_scale(buffer, page.page_idx, layout.scale),
                        self.flags.scale_factor,
                    );
                    let Some(tile_id) =
                        self.render.tiles.best_available_with_epoch_fallback_cached(
                            buffer.id,
                            epoch,
                            page.page_idx,
                            page_bucket,
                        )
                    else {
                        return false;
                    };
                    if !self.render.gpu_resident_tiles.contains(&tile_id) {
                        return false;
                    }
                }
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::channel::mpsc::channel;
    use tempfile::TempDir;

    #[test]
    fn flush_tile_evictions_clears_last_staged_pages() {
        let tmp = TempDir::new().unwrap();
        let xdg = XdgDirs::from_root(tmp.path());
        let (tx, _rx) = channel(16);
        let mut app = AppState::new(xdg, Config::default(), tx);
        let pane_id = app.active_pane().id;
        let bid = slotmap::SlotMap::<BufferId, ()>::with_key().insert(());
        let epoch = crate::buffer::ReloadEpoch(1);
        let tile = TileId::new(bid, epoch, 0, 100);
        let rgba: Arc<[u8]> = Arc::from(vec![255u8; 4]);

        app.render.tiles.accept(tile, 1, 1, rgba, Some(epoch));
        app.render.gpu_resident_tiles.insert(tile);
        app.render
            .last_staged_pages
            .insert(pane_id, (bid, epoch, 0, 0, 100));

        app.render.tiles.evict_page(bid, 0);
        app.flush_tile_evictions();

        assert!(app.render.last_staged_pages.is_empty());
        assert!(!app.render.gpu_resident_tiles.contains(&tile));
    }
}
