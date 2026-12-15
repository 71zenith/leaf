use super::*;

impl AppState {
    pub(super) fn measure_requested_set(
        &self,
    ) -> std::sync::MutexGuard<'_, HashSet<crate::buffer::PageKey>> {
        self.measure_requested
            .lock()
            .expect("measure_requested lock poisoned")
    }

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
        {
            let mut requested = self.measure_requested_set();
            for job in &jobs {
                requested.insert(crate::buffer::PageKey::new(
                    crate::buffer::BufferVersion::new(job.buffer_id, job.reload_epoch),
                    job.logical_page as u32,
                ));
            }
        }
        self.pool.mailbox().enqueue_measure_jobs(jobs);
    }

    fn tile_id_for(buffer: &Buffer, page_idx: u32, zoom_bucket: u16) -> TileId {
        TileId {
            buffer_id: buffer.id,
            reload_epoch: buffer.reload_epoch,
            page_idx,
            zoom_bucket,
        }
    }

    fn clear_pane_render_state(&self, pane_id: PaneId) {
        self.tiles.clear_pane_protected(pane_id);
        self.pool.mailbox().clear_pane(pane_id);
    }

    /// Enqueue a measure job for a visible page whose size is still
    /// the unmeasured seed (lazy measurement on approach; the
    /// attach-time cap only covers the first pages + anchor window).
    fn enqueue_lazy_measure(&self, buffer: &Buffer, page_idx: u32) {
        let key = buffer.page_key(page_idx);
        // Backoff after a failed probe (mirrors the failed-tile
        // negative cache): a corrupt page must not churn workers.
        if self
            .failed_measures
            .get(&key)
            .is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(5))
        {
            return;
        }
        let newly = {
            let mut requested = self.measure_requested_set();
            requested.insert(key)
        };
        if !newly {
            return;
        }
        self.pool
            .mailbox()
            .enqueue_measure_jobs(vec![Self::make_measure_job(
                buffer,
                buffer.reload_epoch,
                page_idx as usize,
            )]);
    }

    pub(super) fn tile_failed_recently(&self, tile_id: &TileId) -> bool {
        self.failed_tiles
            .get(tile_id)
            .is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(5))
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
            self.scale_factor,
            self.config.raw.render.max_texture_edge,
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
            // No visible rows: drop stale wanted/protected state so
            // workers don't keep rendering for a layout that no
            // longer exists.
            self.clear_pane_render_state(pane.id);
            return;
        }

        let bucket = quantize_zoom_bucket(layout.scale, self.scale_factor);

        let mut visible_jobs = Vec::new();
        let mut visible_rows = Vec::new();
        let mut protected_tiles: HashSet<TileId> = HashSet::new();
        let max_display_scroll_y =
            (layout.total_height_px + layout.overscroll_px - viewport_h).max(0.0);
        let display_scroll_y =
            (layout.scroll_y + pane.smooth_offset_y).clamp(0.0, max_display_scroll_y);
        let vis_top = layout.scroll_y.min(display_scroll_y) - ROW_GAP_PX;
        let vis_bot = layout.scroll_y.max(display_scroll_y) + viewport_h + ROW_GAP_PX;

        for row in &layout.rows {
            let is_visible = match view.scroll_mode {
                ScrollMode::Paged => true,
                ScrollMode::Continuous => {
                    row.doc_y + row.height_px >= vis_top && row.doc_y <= vis_bot
                }
            };
            if is_visible {
                visible_rows.push(row.row_idx);
                for page in &row.pages {
                    let (tile_id, job) =
                        self.make_tile_job(pane.id, buffer, page.page_idx, bucket, layout.scale);
                    protected_tiles.insert(tile_id);
                    if !buffer.page_sizes[page.page_idx as usize].measured {
                        self.enqueue_lazy_measure(buffer, page.page_idx);
                    }
                    if !self.tiles.contains(&tile_id) && !self.tile_failed_recently(&tile_id) {
                        visible_jobs.push(job);
                    }
                }
            }
        }

        // Also schedule high-DPI Magnify tile when Magnify submode is active on this pane.
        if self.mode == InputMode::Magnify
            && pane.id == self.active_pane().id
            && let Some(mag) = &self.magnify
        {
            let mag_bucket =
                quantize_zoom_bucket(layout.scale * mag.zoom_factor, self.scale_factor);
            // Mirror the view (app.rs view_magnify_lens): clamped lens
            // centre against effective (smooth-scroll) display scroll,
            // not the raw reticle against the settled scroll.
            let (display_scroll_x, display_scroll_y) = {
                let max_display_scroll_x = (layout.total_width_px - viewport_w).max(0.0);
                let max_display_scroll_y =
                    (layout.total_height_px + layout.overscroll_px - viewport_h).max(0.0);
                (
                    (layout.scroll_x + pane.smooth_offset_x).clamp(0.0, max_display_scroll_x),
                    (layout.scroll_y + pane.smooth_offset_y).clamp(0.0, max_display_scroll_y),
                )
            };
            let [lx, ly, lw, lh] = mag.lens_rect_in_pane(viewport_w, viewport_h);
            let (center_x, center_y) = (lx + lw * 0.5, ly + lh * 0.5);
            for row in &layout.rows {
                for p in &row.pages {
                    let px = p.doc_x - display_scroll_x;
                    let py = p.doc_y - display_scroll_y;
                    if center_x >= px
                        && center_x <= px + p.width_px
                        && center_y >= py
                        && center_y <= py + p.height_px
                    {
                        let (mag_tid, job) = self.make_tile_job(
                            pane.id,
                            buffer,
                            p.page_idx,
                            mag_bucket,
                            layout.scale * mag.zoom_factor,
                        );
                        protected_tiles.insert(mag_tid);
                        if !self.tiles.contains(&mag_tid) && !self.tile_failed_recently(&mag_tid) {
                            visible_jobs.push(job);
                        }
                    }
                }
            }
        }

        // Also include an open PdfLinkPeek float's target page so `set_pane_requests`
        // does not accidentally drop or cancel the peek preview render.
        if let Some(f) = &self.float
            && f.pane_id == pane.id
            && let FloatPayload::PdfLinkPeek {
                buffer_id: target_bid,
                target_page,
                ..
            } = &f.payload
            && let Some(target_buffer) = self.buffers.get(*target_bid)
            && (*target_page as usize) < target_buffer.page_count()
        {
            let peek_tile_id = Self::tile_id_for(target_buffer, *target_page, bucket);
            protected_tiles.insert(peek_tile_id);
            if !self.tiles.contains(&peek_tile_id)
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
                    if !self.tiles.contains(&tile_id) && !self.tile_failed_recently(&tile_id) {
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

        self.tiles.set_pane_protected(pane.id, protected_tiles);
        self.pool
            .mailbox()
            .set_pane_requests(pane.id, visible_jobs, prefetch_jobs);
    }
}
