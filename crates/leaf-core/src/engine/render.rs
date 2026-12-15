use super::*;

impl AppState {
    /// Enqueue a measure job for a visible page whose size is still
    /// the unmeasured seed (lazy measurement on approach; the
    /// attach-time cap only covers the first pages + anchor window).
    fn enqueue_lazy_measure(&self, buf: &Buffer, page_idx: u32) {
        let key = (buf.id, buf.reload_epoch.0, page_idx as usize);
        let newly = {
            let mut req = self
                .measure_requested
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            req.insert(key)
        };
        if !newly {
            return;
        }
        self.pool
            .mailbox()
            .enqueue_measure_jobs(vec![MeasurePageJob {
                buffer_id: buf.id,
                generation: buffer_generation(buf.id),
                reload_epoch: buf.reload_epoch.0,
                path: buf.path.clone(),
                format: buf.format,
                logical_page: page_idx as usize,
                mupdf_page_idx: buf.mupdf_page_index(page_idx as usize),
            }]);
    }

    pub(super) fn tile_failed_recently(&self, tile_id: &TileId) -> bool {
        self.failed_tiles
            .get(tile_id)
            .is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(5))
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
        let Some(bid) = pane.buffer_id else {
            self.tiles.clear_pane_protected(pane.id);
            self.pool.mailbox().clear_pane(pane.id);
            return;
        };
        let Some(buf) = self.buffers.get(bid) else {
            self.tiles.clear_pane_protected(pane.id);
            self.pool.mailbox().clear_pane(pane.id);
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
        if layout.rows.is_empty() {
            return;
        }

        let bucket = quantize_zoom_bucket(layout.scale, self.scale_factor);
        let generation = buffer_generation(buf.id);
        let epoch = buf.reload_epoch.0;
        let max_edge = self.config.raw.render.max_texture_edge;

        let mut visible_jobs = Vec::new();
        let mut visible_rows = Vec::new();
        let mut protected_tiles: HashSet<TileId> = HashSet::new();
        let max_sy = (layout.total_height_px + layout.overscroll_px - vh).max(0.0);
        let disp_sy = (layout.scroll_y + pane.smooth_offset_y).clamp(0.0, max_sy);
        let vis_top = layout.scroll_y.min(disp_sy) - ROW_GAP_PX;
        let vis_bot = layout.scroll_y.max(disp_sy) + vh + ROW_GAP_PX;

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
                    let tile_id = TileId {
                        buffer_id: buf.id,
                        generation,
                        reload_epoch: epoch,
                        page_idx: page.page_idx,
                        zoom_bucket: bucket,
                    };
                    protected_tiles.insert(tile_id);
                    if !buf.page_sizes[page.page_idx as usize].measured {
                        self.enqueue_lazy_measure(buf, page.page_idx);
                    }
                    if !self.tiles.contains(&tile_id) && !self.tile_failed_recently(&tile_id) {
                        let sz = buf.page_sizes[page.page_idx as usize];
                        let (tw, th) = clamp_raster_dimensions(
                            sz.width,
                            sz.height,
                            layout.scale,
                            self.scale_factor,
                            max_edge,
                        );
                        visible_jobs.push(RenderPageJob {
                            pane_id: pane.id,
                            pane_seq: 0,
                            tile_id,
                            path: buf.path.clone(),
                            format: buf.format,
                            mupdf_page_idx: buf.mupdf_page_index(page.page_idx as usize),
                            target_w: tw,
                            target_h: th,
                        });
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
            let (disp_sx, disp_sy) = {
                let max_sx = (layout.total_width_px - vw).max(0.0);
                let max_sy = (layout.total_height_px + layout.overscroll_px - vh).max(0.0);
                (
                    (layout.scroll_x + pane.smooth_offset_x).clamp(0.0, max_sx),
                    (layout.scroll_y + pane.smooth_offset_y).clamp(0.0, max_sy),
                )
            };
            let [lx, ly, lw, lh] = mag.lens_rect_in_pane(vw, vh);
            let (cx, cy) = (lx + lw * 0.5, ly + lh * 0.5);
            for row in &layout.rows {
                for p in &row.pages {
                    let px = p.doc_x - disp_sx;
                    let py = p.doc_y - disp_sy;
                    if cx >= px && cx <= px + p.width_px && cy >= py && cy <= py + p.height_px {
                        let mag_tid = TileId {
                            buffer_id: buf.id,
                            generation,
                            reload_epoch: epoch,
                            page_idx: p.page_idx,
                            zoom_bucket: mag_bucket,
                        };
                        protected_tiles.insert(mag_tid);
                        if !self.tiles.contains(&mag_tid) && !self.tile_failed_recently(&mag_tid) {
                            let sz = buf.page_sizes[p.page_idx as usize];
                            let (tw, th) = clamp_raster_dimensions(
                                sz.width,
                                sz.height,
                                layout.scale * mag.zoom_factor,
                                self.scale_factor,
                                max_edge,
                            );
                            visible_jobs.push(RenderPageJob {
                                pane_id: pane.id,
                                pane_seq: 0,
                                tile_id: mag_tid,
                                path: buf.path.clone(),
                                format: buf.format,
                                mupdf_page_idx: buf.mupdf_page_index(p.page_idx as usize),
                                target_w: tw,
                                target_h: th,
                            });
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
            && let Some(tb) = self.buffers.get(*target_bid)
            && (*target_page as usize) < tb.page_count()
        {
            let peek_tid = TileId {
                buffer_id: tb.id,
                generation: buffer_generation(tb.id),
                reload_epoch: tb.reload_epoch.0,
                page_idx: *target_page,
                zoom_bucket: bucket,
            };
            protected_tiles.insert(peek_tid);
            if !self.tiles.contains(&peek_tid)
                && !self.tile_failed_recently(&peek_tid)
                && !visible_jobs.iter().any(|j| j.tile_id == peek_tid)
            {
                let sz = tb.page_sizes[*target_page as usize];
                let (tw, th) = clamp_raster_dimensions(
                    sz.width,
                    sz.height,
                    layout.scale,
                    self.scale_factor,
                    max_edge,
                );
                visible_jobs.push(RenderPageJob {
                    pane_id: pane.id,
                    pane_seq: 0,
                    tile_id: peek_tid,
                    path: tb.path.clone(),
                    format: tb.format,
                    mupdf_page_idx: tb.mupdf_page_index(*target_page as usize),
                    target_w: tw,
                    target_h: th,
                });
            }
        }

        let mut prefetch_jobs = Vec::new();
        if include_prefetch {
            let all_rows = build_spread_rows_cached(
                buf.id,
                buf.sizes_version,
                &buf.page_sizes,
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
            let pf_start = min_vis.saturating_sub(prefetch_radius);
            let pf_end = (max_vis + prefetch_radius).min(all_rows.len().saturating_sub(1));

            for (r_idx, row) in all_rows.iter().enumerate().take(pf_end + 1).skip(pf_start) {
                if visible_rows.contains(&r_idx) {
                    continue;
                }
                for slot in &row.slots {
                    let tile_id = TileId {
                        buffer_id: buf.id,
                        generation,
                        reload_epoch: epoch,
                        page_idx: slot.page_idx,
                        zoom_bucket: bucket,
                    };
                    if !buf.page_sizes[slot.page_idx as usize].measured {
                        self.enqueue_lazy_measure(buf, slot.page_idx);
                    }
                    if !self.tiles.contains(&tile_id) && !self.tile_failed_recently(&tile_id) {
                        let sz = buf.page_sizes[slot.page_idx as usize];
                        let (tw, th) = clamp_raster_dimensions(
                            sz.width,
                            sz.height,
                            layout.scale,
                            self.scale_factor,
                            max_edge,
                        );
                        prefetch_jobs.push(RenderPageJob {
                            pane_id: pane.id,
                            pane_seq: 0,
                            tile_id,
                            path: buf.path.clone(),
                            format: buf.format,
                            mupdf_page_idx: buf.mupdf_page_index(slot.page_idx as usize),
                            target_w: tw,
                            target_h: th,
                        });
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
