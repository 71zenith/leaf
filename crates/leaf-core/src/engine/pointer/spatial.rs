use super::super::*;

impl AppState {
    pub(in crate::engine) fn toggle_magnify(&mut self, cursor_pos: Option<(f32, f32)>) {
        if self.mode == InputMode::Magnify {
            self.exit_submode_to_base();
        } else {
            let (viewport_w, viewport_h) = self.active_pane().last_viewport;
            self.mode = InputMode::Magnify;
            self.magnify = Some(MagnifyState::centered_in(
                viewport_w,
                viewport_h,
                cursor_pos.or(self.last_pane_cursor_pos),
                self.config.raw.magnify.default_zoom,
                (
                    self.config.raw.magnify.width,
                    self.config.raw.magnify.height,
                ),
                crate::pane::MagnifyLimits {
                    min_zoom: self.config.raw.magnify.min_zoom,
                    max_zoom: self.config.raw.magnify.max_zoom,
                    jitter_px: self.config.raw.magnify.jitter_px,
                    box_min: (
                        self.config.raw.magnify.box_min_width,
                        self.config.raw.magnify.box_min_height,
                    ),
                    box_max: (
                        self.config.raw.magnify.box_max_width,
                        self.config.raw.magnify.box_max_height,
                    ),
                },
            ));
            self.schedule_renders_for_slot(self.active_slot);
        }
    }

    pub(in crate::engine) fn nudge_magnify(&mut self, dx: f32, dy: f32) {
        if self.mode != InputMode::Magnify {
            return;
        }
        let (viewport_w, viewport_h) = self.active_pane().last_viewport;
        let last_mouse = self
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
        let pane_id = self.active_pane().id;
        self.mode = InputMode::RegionSelect;
        self.region_select = Some(RegionSelectState {
            pipe_name,
            pane_id,
            start_pos: None,
            cur_pos: None,
        });
    }

    pub(super) fn finish_region_select(
        &mut self,
        pane_id: PaneId,
        end_pos: (f32, f32),
    ) -> Vec<EngineEffect> {
        let effects = Vec::new();
        if let Some(reg) = &mut self.region_select {
            reg.cur_pos = Some(end_pos);
        }
        let reg_opt = self.region_select.take();
        self.exit_submode_to_base();

        let Some(reg) = reg_opt else {
            return effects;
        };
        let Some([x0, y0, w, h]) = reg.normalized_pane_rect() else {
            return effects;
        };
        if w <= 12.0 || h <= 12.0 {
            return effects;
        }
        let Some(slot) = self.slot_for_pane_id(pane_id) else {
            return effects;
        };
        let Some((page_key, nx0, ny0)) = self.page_point_at_pane_pos(slot, (x0, y0)) else {
            return effects;
        };
        let buffer_id = page_key.version.buffer_id;
        let page_idx = page_key.page;
        // The far corner may land in the page margin (or on the next page)
        // when the drag overshoots the page edge by a few px. Shrink the
        let mut end = (x0 + w, y0 + h);
        let mut resolved: Option<(f32, f32)> = None;
        for _ in 0..64 {
            match self.page_point_at_pane_pos(slot, end) {
                Some((key2, nx, ny))
                    if key2.version.buffer_id == buffer_id && key2.page == page_idx =>
                {
                    resolved = Some((nx, ny));
                    break;
                }
                _ => {
                    end = (x0 + (end.0 - x0) * 0.95, y0 + (end.1 - y0) * 0.95);
                }
            }
        }
        let Some((nx1, ny1)) = resolved else {
            self.push_toast(
                NotifySeverity::Warn,
                "Region select",
                "Drag must start and end on the same page",
            );
            return effects;
        };

        let Some(buffer) = self.buffers.get(buffer_id) else {
            return effects;
        };
        let path = buffer.path.clone();
        let format = buffer.format;
        let mu_idx = buffer.mupdf_page_index(page_idx as usize);
        let epub_cfg = self.config.raw.epub.clone();

        match rasterize_page_region_png(
            &path,
            format,
            &epub_cfg,
            mu_idx,
            [nx0.min(nx1), ny0.min(ny1), nx0.max(nx1), ny0.max(ny1)],
            self.config.raw.render.region_copy_dpi,
            self.config.raw.render.region_copy_max_edge,
        ) {
            Ok(crop_path) => {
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
                    self.launch_pipe(&pipe_name, Some(crop_path));
                } else {
                    self.push_toast(
                        NotifySeverity::Ok,
                        "Region captured",
                        crop_path.display().to_string(),
                    );
                }
            }
            Err(err) => {
                self.push_toast(NotifySeverity::Error, "Region crop failed", err.to_string());
            }
        }
        effects
    }
}
