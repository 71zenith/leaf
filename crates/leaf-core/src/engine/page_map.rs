use super::AppState;
use crate::buffer::BufferId;
use crate::pane::PaneId;
use crate::render::{RenderPageJob, TileId};

/// Low-resolution zoom bucket used for page-map thumbnails so they reuse the
/// existing `TileCache` and `wgpu` shader pipeline without extra memory overhead.
pub const PAGE_MAP_ZOOM_BUCKET: u16 = 25;
pub const PAGE_MAP_TARGET_W: f32 = 136.0;
pub const PAGE_MAP_CELL_ASPECT: f32 = 136.0 / 200.0;
pub const PAGE_MAP_GAP: f32 = 14.0;
pub const PAGE_MAP_PAD: f32 = 24.0;

/// Responsive page-map grid geometry filling the entire pane on any window size.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PageMapGrid {
    pub cols: usize,
    pub rows: usize,
    pub cell_w: f32,
    pub cell_h: f32,
}

impl PageMapGrid {
    pub fn compute(pane_w: f32, pane_h: f32) -> Self {
        Self::compute_with_config(pane_w, pane_h, &crate::config::PageMapConfig::default())
    }

    pub fn compute_with_config(
        pane_w: f32,
        pane_h: f32,
        cfg: &crate::config::PageMapConfig,
    ) -> Self {
        let gap = cfg.gap;
        let pad = cfg.padding;
        let avail_w = (pane_w - pad * 2.0).max(64.0);
        let avail_h = (pane_h - pad * 2.0).max(96.0);
        let cols = crate::library::grid_cols(avail_w, cfg.card_width, gap);
        let cell_w = ((avail_w - gap * cols.saturating_sub(1) as f32) / cols as f32).max(48.0);
        let ideal_h = cell_w / PAGE_MAP_CELL_ASPECT;
        let rows = ((avail_h + gap) / (ideal_h + gap)).round().max(1.0) as usize;
        let cell_h = ((avail_h - gap * rows.saturating_sub(1) as f32) / rows as f32).max(64.0);
        Self {
            cols,
            rows,
            cell_w,
            cell_h,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageMapState {
    pub pane_id: PaneId,
    pub buffer_id: BufferId,
    pub selected_page: u32,
    pub scroll_row: usize,
}

impl PageMapState {
    pub fn ensure_selected_visible(&mut self, cols: usize, vis_rows: usize) {
        let sel_row = (self.selected_page as usize) / cols.max(1);
        if sel_row < self.scroll_row {
            self.scroll_row = sel_row;
        } else if sel_row >= self.scroll_row + vis_rows.max(1) {
            self.scroll_row = sel_row + 1 - vis_rows.max(1);
        }
    }
}

impl AppState {
    pub fn page_map(&self) -> Option<&PageMapState> {
        self.overlays.page_map.as_ref()
    }

    pub fn toggle_page_map(&mut self) {
        if self.overlays.page_map.is_some() {
            tracing::debug!("closing page map");
            self.overlays.page_map = None;
            self.schedule_all_pane_renders();
            return;
        }
        let pane = self.active_pane();
        let (Some(buffer_id), pane_id, active_page) = (pane.buffer_id, pane.id, pane.active_page)
        else {
            return;
        };
        let Some(buffer) = self.buffers.get(buffer_id) else {
            return;
        };
        let page_count = buffer.page_count() as u32;
        if page_count == 0 {
            return;
        }
        let (pw, ph) = pane.last_viewport;
        let grid = PageMapGrid::compute_with_config(pw, ph, &self.config.raw.page_map);
        let mut state = PageMapState {
            pane_id,
            buffer_id,
            selected_page: active_page.min(page_count.saturating_sub(1)),
            scroll_row: 0,
        };
        state.ensure_selected_visible(grid.cols, grid.rows);
        self.clear_visual_pendings();
        self.exit_submode_to_base();
        self.overlays.page_map = Some(state);
        tracing::debug!(
            ?pane_id,
            ?buffer_id,
            page_count,
            cols = grid.cols,
            rows = grid.rows,
            "opened page map"
        );
        self.request_page_map_tiles();
    }

    pub fn page_map_jump_to(&mut self, page_idx: u32) {
        tracing::debug!(page = page_idx + 1, "jumping from page map");
        self.overlays.page_map = None;
        self.jump_to_page(self.active_slot, page_idx, 0.0, true);
        self.stage_visible_gpu_tiles(false);
    }

    pub(super) fn execute_page_map_command(&mut self, cmd: &str, count: Option<u32>) {
        let Some(mut map) = self.overlays.page_map.clone() else {
            return;
        };
        let Some(buffer) = self.buffers.get(map.buffer_id) else {
            self.overlays.page_map = None;
            return;
        };
        let page_count = buffer.page_count() as u32;
        if page_count == 0 {
            self.overlays.page_map = None;
            return;
        }
        let (pw, ph) = self.active_pane().last_viewport;
        let grid = PageMapGrid::compute_with_config(pw, ph, &self.config.raw.page_map);
        let cols = grid.cols;
        let vis_rows = grid.rows;
        let max_page = page_count.saturating_sub(1);
        let repeat = count.unwrap_or(1).max(1);

        match cmd {
            "page_map.open" => {
                self.page_map_jump_to(map.selected_page);
                return;
            }
            "page_map.exit" => {
                self.overlays.page_map = None;
                return;
            }
            "page_map.right" => {
                map.selected_page = map.selected_page.saturating_add(repeat).min(max_page);
            }
            "page_map.left" => map.selected_page = map.selected_page.saturating_sub(repeat),
            "page_map.down" => {
                let delta = (cols as u32).saturating_mul(repeat);
                map.selected_page = map.selected_page.saturating_add(delta).min(max_page);
            }
            "page_map.up" => {
                let delta = (cols as u32).saturating_mul(repeat);
                map.selected_page = map.selected_page.saturating_sub(delta);
            }
            "page_map.half_page_down" => {
                let jump = ((cols * (vis_rows / 2).max(1)) as u32).saturating_mul(repeat);
                map.selected_page = map.selected_page.saturating_add(jump).min(max_page);
            }
            "page_map.half_page_up" => {
                let jump = ((cols * (vis_rows / 2).max(1)) as u32).saturating_mul(repeat);
                map.selected_page = map.selected_page.saturating_sub(jump);
            }
            "page_map.first" => map.selected_page = 0,
            "page_map.last" => map.selected_page = max_page,
            _ => return,
        }

        map.ensure_selected_visible(cols, vis_rows);
        self.overlays.page_map = Some(map);
        self.request_page_map_tiles();
    }

    pub fn handle_page_map_wheel(&mut self, dy_rows: i32) {
        if dy_rows == 0 {
            return;
        }
        let Some(mut map) = self.overlays.page_map.clone() else {
            return;
        };
        let Some(buffer) = self.buffers.get(map.buffer_id) else {
            return;
        };
        let page_count = buffer.page_count();
        if page_count == 0 {
            return;
        }
        let (pw, ph) = self.active_pane().last_viewport;
        let grid = PageMapGrid::compute_with_config(pw, ph, &self.config.raw.page_map);
        let total_rows = page_count.div_ceil(grid.cols.max(1));
        let max_scroll = total_rows.saturating_sub(grid.rows);
        map.scroll_row = if dy_rows > 0 {
            map.scroll_row
                .saturating_add(dy_rows as usize)
                .min(max_scroll)
        } else {
            map.scroll_row
                .saturating_sub(dy_rows.unsigned_abs() as usize)
        };
        self.overlays.page_map = Some(map);
        self.request_page_map_tiles();
    }

    /// Re-anchor `scroll_row` and queue thumbnail tiles after a pane resize while Page Map is open.
    pub fn on_page_map_viewport_resized(&mut self, pane_id: PaneId) {
        let Some(mut map) = self.overlays.page_map.clone() else {
            return;
        };
        if map.pane_id != pane_id {
            return;
        }
        let Some(buffer) = self.buffers.get(map.buffer_id) else {
            return;
        };
        let page_count = buffer.page_count();
        if page_count == 0 {
            return;
        }
        let Some(pane) = self.layout.pane_by_id(pane_id) else {
            return;
        };
        let (pw, ph) = pane.last_viewport;
        let grid = PageMapGrid::compute_with_config(pw, ph, &self.config.raw.page_map);
        let total_rows = page_count.div_ceil(grid.cols.max(1));
        let max_scroll = total_rows.saturating_sub(grid.rows);
        map.scroll_row = map.scroll_row.min(max_scroll);
        map.ensure_selected_visible(grid.cols, grid.rows);
        map.scroll_row = map.scroll_row.min(max_scroll);
        self.overlays.page_map = Some(map);
        self.request_page_map_tiles();
    }

    /// Queue missing low-res thumbnail tiles for the currently visible page-map rows.
    pub fn request_page_map_tiles(&mut self) {
        let Some(map) = self.overlays.page_map.clone() else {
            return;
        };
        let Some(buffer) = self.buffers.get(map.buffer_id) else {
            return;
        };
        let page_count = buffer.page_count() as u32;
        let pane = self.active_pane();
        let (pw, ph) = pane.last_viewport;
        let grid = PageMapGrid::compute_with_config(pw, ph, &self.config.raw.page_map);
        let cols = grid.cols;
        let vis_rows = grid.rows;
        let start_page = (map.scroll_row * cols) as u32;
        let end_page = ((map.scroll_row + vis_rows + 1) * cols).min(page_count as usize) as u32;
        let scale = self.flags.scale_factor.max(1.0);
        let base_w = (grid.cell_w * scale).round().max(64.0);
        let base_h = (grid.cell_h * scale).round().max(90.0);

        let mut jobs = Vec::new();
        let mut protected = std::collections::HashSet::new();
        for page_idx in start_page..end_page {
            let tile_id = TileId {
                buffer_id: map.buffer_id,
                reload_epoch: buffer.reload_epoch,
                page_idx,
                zoom_bucket: PAGE_MAP_ZOOM_BUCKET,
            };
            protected.insert(tile_id);
            if let Some(cached_id) = self.render.tiles.best_available_cached(
                map.buffer_id,
                buffer.reload_epoch,
                page_idx,
                PAGE_MAP_ZOOM_BUCKET,
            ) {
                if !self.render.gpu_resident_tiles.contains(&cached_id)
                    && let Some(cached) = self.render.tiles.get_cached(&cached_id)
                {
                    self.render.gpu_resident_tiles.insert(cached_id);
                    self.pending_effects
                        .push(crate::engine::EngineEffect::UploadTile {
                            tile_id: cached_id,
                            width: cached.width,
                            height: cached.height,
                            rgba: std::sync::Arc::clone(&cached.rgba),
                        });
                }
                continue;
            }
            let size = buffer.page_sizes[page_idx as usize];
            let aspect = (size.width / size.height.max(1.0)).clamp(0.4, 2.5);
            let (target_w, target_h) = if aspect > base_w / base_h {
                (base_w as u32, (base_w / aspect).round().max(1.0) as u32)
            } else {
                ((base_h * aspect).round().max(1.0) as u32, base_h as u32)
            };
            if self.tile_failed_recently(&tile_id) {
                continue;
            }
            jobs.push(RenderPageJob {
                pane_id: map.pane_id,
                tile_id,
                path: buffer.path.clone(),
                format: buffer.format,
                mupdf_page_idx: buffer.mupdf_page_index(page_idx as usize),
                target_w,
                target_h,
            });
        }
        self.tile_requests
            .set_pane_requests(map.pane_id, jobs, Vec::new());
        self.render.tiles.set_pane_protected(map.pane_id, protected);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_map_grid_scroll_clamps_on_widen() {
        let narrow = PageMapGrid::compute(600.0, 800.0);
        let wide = PageMapGrid::compute(1920.0, 1080.0);
        assert!(wide.cols > narrow.cols);

        let page_count = 100usize;
        let mut map = PageMapState {
            pane_id: PaneId::default(),
            buffer_id: BufferId::default(),
            selected_page: 95,
            scroll_row: 0,
        };
        map.ensure_selected_visible(narrow.cols, narrow.rows);
        let narrow_total = page_count.div_ceil(narrow.cols);
        assert!(map.scroll_row < narrow_total);

        // Widening the window shrinks total_rows; clamping + ensure_selected_visible keeps it valid.
        let wide_total = page_count.div_ceil(wide.cols);
        let max_scroll = wide_total.saturating_sub(wide.rows);
        map.scroll_row = map.scroll_row.min(max_scroll);
        map.ensure_selected_visible(wide.cols, wide.rows);
        assert!(map.scroll_row <= max_scroll);
        assert!(map.scroll_row * wide.cols <= map.selected_page as usize);
    }
}
