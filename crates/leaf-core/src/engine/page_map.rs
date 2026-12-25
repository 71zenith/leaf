use super::AppState;
use crate::buffer::BufferId;
use crate::pane::PaneId;
use crate::render::{RenderPageJob, TileId};

/// Low-resolution zoom bucket used for page-map thumbnails so they reuse the
/// existing `TileCache` and `wgpu` shader pipeline without extra memory overhead.
pub const PAGE_MAP_ZOOM_BUCKET: u16 = 25;
pub const PAGE_MAP_CELL_W: f32 = 136.0;
pub const PAGE_MAP_CELL_H: f32 = 200.0;
pub const PAGE_MAP_GAP: f32 = 14.0;
pub const PAGE_MAP_PAD: f32 = 24.0;
pub const PAGE_MAP_HEADER_H: f32 = 28.0;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageMapState {
    pub pane_id: PaneId,
    pub buffer_id: BufferId,
    pub selected_page: u32,
    pub scroll_row: usize,
}

impl PageMapState {
    pub fn cols_for_width(pane_w: f32) -> usize {
        crate::library::grid_cols(pane_w - PAGE_MAP_PAD * 2.0, PAGE_MAP_CELL_W, PAGE_MAP_GAP)
    }

    pub fn visible_rows(pane_h: f32) -> usize {
        crate::library::grid_cols(
            pane_h - PAGE_MAP_HEADER_H - PAGE_MAP_PAD * 2.0,
            PAGE_MAP_CELL_H,
            PAGE_MAP_GAP,
        )
    }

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
        self.page_map.as_ref()
    }

    pub fn toggle_page_map(&mut self) {
        if self.page_map.is_some() {
            self.page_map = None;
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
        let cols = PageMapState::cols_for_width(pw);
        let vis_rows = PageMapState::visible_rows(ph);
        let mut state = PageMapState {
            pane_id,
            buffer_id,
            selected_page: active_page.min(page_count.saturating_sub(1)),
            scroll_row: 0,
        };
        state.ensure_selected_visible(cols, vis_rows);
        self.exit_submode_to_base();
        self.page_map = Some(state);
        self.request_page_map_tiles();
    }

    pub fn page_map_jump_to(&mut self, page_idx: u32) {
        self.page_map = None;
        self.jump_to_page(self.active_slot, page_idx, 0.0, true);
        self.stage_visible_gpu_tiles(false);
    }

    pub(super) fn on_page_map_key(&mut self, token: &str) {
        let Some(mut map) = self.page_map.clone() else {
            return;
        };
        let Some(buffer) = self.buffers.get(map.buffer_id) else {
            self.page_map = None;
            return;
        };
        let page_count = buffer.page_count() as u32;
        if page_count == 0 {
            self.page_map = None;
            return;
        }
        let (pw, ph) = self.active_pane().last_viewport;
        let cols = PageMapState::cols_for_width(pw);
        let vis_rows = PageMapState::visible_rows(ph);
        let max_page = page_count.saturating_sub(1);

        match token {
            "Enter" | "Return" => {
                self.page_map_jump_to(map.selected_page);
                return;
            }
            "q" => {
                self.page_map = None;
                return;
            }
            "l" | "Right" => map.selected_page = (map.selected_page + 1).min(max_page),
            "h" | "Left" => map.selected_page = map.selected_page.saturating_sub(1),
            "j" | "Down" => map.selected_page = (map.selected_page + cols as u32).min(max_page),
            "k" | "Up" => map.selected_page = map.selected_page.saturating_sub(cols as u32),
            "C-d" | "PageDown" => {
                let jump = (cols * (vis_rows / 2).max(1)) as u32;
                map.selected_page = (map.selected_page + jump).min(max_page);
            }
            "C-u" | "PageUp" => {
                let jump = (cols * (vis_rows / 2).max(1)) as u32;
                map.selected_page = map.selected_page.saturating_sub(jump);
            }
            "g" | "Home" => map.selected_page = 0,
            "G" | "End" => map.selected_page = max_page,
            _ => return,
        }

        map.ensure_selected_visible(cols, vis_rows);
        self.page_map = Some(map);
        self.request_page_map_tiles();
    }

    /// Queue missing low-res thumbnail tiles for the currently visible page-map rows.
    pub fn request_page_map_tiles(&mut self) {
        let Some(map) = self.page_map.clone() else {
            return;
        };
        let Some(buffer) = self.buffers.get(map.buffer_id) else {
            return;
        };
        let page_count = buffer.page_count() as u32;
        let pane = self.active_pane();
        let (pw, ph) = pane.last_viewport;
        let cols = PageMapState::cols_for_width(pw);
        let vis_rows = PageMapState::visible_rows(ph);
        let start_page = (map.scroll_row * cols) as u32;
        let end_page = ((map.scroll_row + vis_rows + 1) * cols).min(page_count as usize) as u32;
        let scale = self.scale_factor.max(1.0);
        let base_w = (PAGE_MAP_CELL_W * scale).round().max(64.0);
        let base_h = (PAGE_MAP_CELL_H * scale).round().max(90.0);

        for page_idx in start_page..end_page {
            if self
                .tiles
                .best_available_cached(
                    map.buffer_id,
                    buffer.reload_epoch,
                    page_idx,
                    PAGE_MAP_ZOOM_BUCKET,
                )
                .is_some()
            {
                continue;
            }
            let size = buffer.page_sizes[page_idx as usize];
            let aspect = (size.width / size.height.max(1.0)).clamp(0.4, 2.5);
            let (target_w, target_h) = if aspect > base_w / base_h {
                (base_w as u32, (base_w / aspect).round().max(1.0) as u32)
            } else {
                ((base_h * aspect).round().max(1.0) as u32, base_h as u32)
            };
            let tile_id = TileId {
                buffer_id: map.buffer_id,
                reload_epoch: buffer.reload_epoch,
                page_idx,
                zoom_bucket: PAGE_MAP_ZOOM_BUCKET,
            };
            let job = RenderPageJob {
                pane_id: map.pane_id,
                tile_id,
                path: buffer.path.clone(),
                format: buffer.format,
                mupdf_page_idx: buffer.mupdf_page_index(page_idx as usize),
                target_w,
                target_h,
            };
            self.tile_requests.enqueue_single_visible(job);
        }
    }
}
