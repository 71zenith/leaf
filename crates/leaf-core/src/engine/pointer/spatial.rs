use super::super::*;

impl AppState {
    pub(in crate::engine) fn toggle_magnify(&mut self, cursor_pos: Option<(f32, f32)>) {
        if self.mode() == InputMode::Magnify {
            tracing::debug!("exiting magnify mode");
            self.exit_submode_to_base();
        } else {
            tracing::debug!("entering magnify mode");
            let (viewport_w, viewport_h) = self.active_pane().last_viewport;
            self.magnify = Some(MagnifyState::centered_in(
                viewport_w,
                viewport_h,
                cursor_pos.or(self.pointer.last_pane_cursor_pos),
                self.config.raw.magnify.default_zoom,
                (
                    self.config.raw.magnify.width,
                    self.config.raw.magnify.height,
                ),
                crate::pane::MagnifyLimits {
                    min_zoom: crate::config::constants::MAGNIFY_MIN_ZOOM,
                    max_zoom: crate::config::constants::MAGNIFY_MAX_ZOOM,
                    jitter_px: crate::config::constants::MAGNIFY_JITTER_PX,
                    box_min: (
                        crate::config::constants::MAGNIFY_BOX_MIN_WIDTH,
                        crate::config::constants::MAGNIFY_BOX_MIN_HEIGHT,
                    ),
                    box_max: (
                        crate::config::constants::MAGNIFY_BOX_MAX_WIDTH,
                        crate::config::constants::MAGNIFY_BOX_MAX_HEIGHT,
                    ),
                },
            ));
            self.schedule_renders_for_slot(self.active_slot);
        }
    }

    pub(in crate::engine) fn nudge_magnify(&mut self, dx: f32, dy: f32) {
        if self.mode() != InputMode::Magnify {
            return;
        }
        let (viewport_w, viewport_h) = self.active_pane().last_viewport;
        let last_mouse = self
            .pointer
            .last_pane_cursor_pos
            .unwrap_or((viewport_w * 0.5, viewport_h * 0.5));
        if let Some(mag) = &mut self.magnify {
            mag.move_reticle(dx, dy, viewport_w, viewport_h, last_mouse);
        }
        self.schedule_renders_for_slot(self.active_slot);
    }

    pub(in crate::engine) fn resize_magnify(&mut self, dw: f32, dh: f32) {
        if let Some(mag) = &mut self.magnify {
            mag.resize_box(dw, dh);
        }
    }

    pub fn zoom_magnify(&mut self, zoom_in: bool) {
        let step = self.config.raw.magnify.zoom_step;
        if let Some(mag) = &mut self.magnify {
            mag.step_zoom(zoom_in, step);
        }
        self.schedule_renders_for_slot(self.active_slot);
    }

    pub(in crate::engine) fn enter_region_select(&mut self, pipe_name: Option<String>) {
        tracing::debug!(pipe = ?pipe_name, "entering region select mode");
        let pane_id = self.active_pane().id;
        self.region_select = Some(RegionSelectState {
            pipe_name,
            pane_id,
            start_pos: None,
            cur_pos: None,
        });
    }

    pub(super) fn finish_region_select(&mut self, pane_id: PaneId, end_pos: (f32, f32)) {
        if let Some(reg) = &mut self.region_select
            && reg.pane_id == pane_id
        {
            reg.cur_pos = Some(end_pos);
        }
        let output_override = self.pipe.region_output_override.take();
        let reg_opt = self.region_select.take();
        self.exit_submode_to_base();

        let Some(reg) = reg_opt else {
            return;
        };
        let Some([x0, y0, w, h]) = reg.normalized_pane_rect() else {
            return;
        };
        if w <= 12.0 || h <= 12.0 {
            return;
        }
        let Some(slot) = self.slot_for_pane_id(reg.pane_id) else {
            return;
        };
        let Some(layout) = self.try_layout_for(slot) else {
            return;
        };
        let pane = self.layout.active_pane(slot);
        let Some(buffer_id) = pane.buffer_id else {
            return;
        };
        let Some(buffer) = self.buffers.get(buffer_id) else {
            return;
        };
        let (viewport_w, viewport_h) = pane.last_viewport;
        let (display_scroll_x, display_scroll_y) =
            crate::pane::effective_display_scroll(pane, &layout, viewport_w, viewport_h);
        let (sx0, sy0, sx1, sy1) = (x0, y0, x0 + w, y0 + h);
        // Intersect the drag rect against visible pages and pick the page with the
        // largest overlap, so overshooting any edge clamps cleanly instead of aborting.
        let mut best: Option<(f32, u32, [f32; 4])> = None;
        for row in layout.rows.iter() {
            for p in &row.pages {
                let left = p.doc_x - display_scroll_x;
                let top = p.doc_y - display_scroll_y;
                let right = left + p.width_px;
                let bottom = top + p.height_px;
                let ix0 = sx0.max(left);
                let iy0 = sy0.max(top);
                let ix1 = sx1.min(right);
                let iy1 = sy1.min(bottom);
                let area = (ix1 - ix0).max(0.0) * (iy1 - iy0).max(0.0);
                if area > best.as_ref().map_or(0.0, |b| b.0) {
                    let page_key = buffer.page_key(p.page_idx);
                    let [cx, cy, cw, ch] = self.page_crop_uv(&page_key);
                    let vx0 = ((ix0 - left) / p.width_px.max(1.0)).clamp(0.0, 1.0);
                    let vy0 = ((iy0 - top) / p.height_px.max(1.0)).clamp(0.0, 1.0);
                    let vx1 = ((ix1 - left) / p.width_px.max(1.0)).clamp(0.0, 1.0);
                    let vy1 = ((iy1 - top) / p.height_px.max(1.0)).clamp(0.0, 1.0);
                    best = Some((
                        area,
                        p.page_idx,
                        [
                            (cx + vx0 * cw).clamp(0.0, 1.0),
                            (cy + vy0 * ch).clamp(0.0, 1.0),
                            (cx + vx1 * cw).clamp(0.0, 1.0),
                            (cy + vy1 * ch).clamp(0.0, 1.0),
                        ],
                    ));
                }
            }
        }
        let Some((_, page_idx, norm_rect)) = best else {
            self.toast_warn("Region select", "Selection does not overlap a page");
            return;
        };
        let [nx0, ny0, nx1, ny1] = norm_rect;
        if (nx1 - nx0) <= 1e-4 || (ny1 - ny0) <= 1e-4 {
            return;
        }
        let path = buffer.path.clone();
        let format = buffer.format;
        let mu_idx = buffer.mupdf_page_index(page_idx as usize);
        let epub_cfg = self.config.raw.epub.clone();

        match rasterize_page_region_png(
            &path,
            format,
            &epub_cfg,
            &self.passwords,
            mu_idx,
            [nx0.min(nx1), ny0.min(ny1), nx0.max(nx1), ny0.max(ny1)],
            crate::config::constants::REGION_COPY_DPI,
            crate::config::constants::REGION_COPY_MAX_EDGE,
        ) {
            Ok(crop_path) => {
                tracing::info!(path = %crop_path.display(), page = page_idx + 1, "rasterized region crop PNG");
                let target_pipe = reg.pipe_name.or_else(|| {
                    if self.config.raw.pipes.contains_key("ocr") {
                        Some("ocr".to_owned())
                    } else if self.config.raw.pipes.len() == 1 {
                        self.config.raw.pipes.keys().next().cloned()
                    } else {
                        None
                    }
                });
                if let Some(pipe_name) = target_pipe {
                    self.pipe.region_output_override = output_override;
                    self.launch_pipe(&pipe_name, Some(crop_path));
                } else {
                    self.toast_ok("Region captured", crop_path.display().to_string());
                }
            }
            Err(err) => {
                tracing::error!(path = %path.display(), page = page_idx + 1, %err, "rasterize_page_region_png failed");
                self.toast_error("Region crop failed", err.to_string());
            }
        }
    }
}
