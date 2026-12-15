use std::sync::Arc;

use leaf_core::pane::{
    PaneId, SplitLayout, compute_layout_with_metrics, effective_display_scroll,
    quantize_zoom_bucket,
};
use leaf_core::render::TileId;

use crate::viewport::{GpuSyncOp, PendingTextureUpload};

use super::LeafApp;

fn row_is_visible(
    document_y: f32,
    height_px: f32,
    visible_doc_top: f32,
    visible_doc_bottom: f32,
) -> bool {
    document_y + height_px >= visible_doc_top && document_y <= visible_doc_bottom
}

impl LeafApp {
    /// CPU cache emptied but GPU still holds tiles: drop the GPU
    /// residents and queue a clear. Returns whether a clear happened.
    fn clear_gpu_tiles_if_orphaned(&mut self) -> bool {
        if self.engine.tiles().is_empty() && !self.gpu_resident_tiles.is_empty() {
            self.gpu_resident_tiles.clear();
            let mut sync = self.gpu_sync.lock().expect("gpu sync lock poisoned");
            sync.ops.push(GpuSyncOp::ClearAll);
            true
        } else {
            false
        }
    }

    pub(super) fn push_gpu_evictions(&mut self, evictions: Vec<TileId>) {
        let orphan_clear = self.engine.tiles().is_empty() && !self.gpu_resident_tiles.is_empty();
        if evictions.is_empty() && !orphan_clear {
            return;
        }
        let _ = self.clear_gpu_tiles_if_orphaned();
        for tile_id in &evictions {
            self.gpu_resident_tiles.remove(tile_id);
        }
        if !evictions.is_empty() {
            let mut sync = self.gpu_sync.lock().expect("gpu sync lock poisoned");
            sync.ops.extend(evictions.into_iter().map(GpuSyncOp::Evict));
        }
    }

    pub(super) fn stage_missing_gpu_tiles(&mut self) {
        self.stage_missing_gpu_tiles_if_needed(false);
    }

    pub(super) fn stage_missing_gpu_tiles_if_needed(&mut self, skip_if_unchanged: bool) {
        if self.clear_gpu_tiles_if_orphaned() {
            self.last_staged_pages.clear();
        }
        let metrics = self.engine.layout_metrics();
        let mut uploads = Vec::new();
        for pane in self.engine.layout().iter() {
            let Some(buffer_id) = pane.buffer_id else {
                self.last_staged_pages.remove(&pane.id);
                continue;
            };
            let Some(buffer) = self.engine.buffers().get(buffer_id) else {
                self.last_staged_pages.remove(&pane.id);
                continue;
            };
            let view = pane.effective_view();
            let (viewport_width, viewport_height) = pane.last_viewport;
            let layout = compute_layout_with_metrics(
                buffer,
                &view,
                pane.anchor,
                pane.just_jumped,
                viewport_width,
                viewport_height,
                metrics,
            );
            let bucket = quantize_zoom_bucket(layout.scale, self.engine.scale_factor());
            let epoch = buffer.reload_epoch;
            let (_, display_scroll_y) =
                effective_display_scroll(pane, &layout, viewport_width, viewport_height);
            let visible_doc_top = layout.scroll_y.min(display_scroll_y) - 20.0;
            let visible_doc_bottom = layout.scroll_y.max(display_scroll_y) + viewport_height + 20.0;
            let mut min_visible_page = u32::MAX;
            let mut max_visible_page = 0u32;
            for row in &layout.rows {
                if !row_is_visible(
                    row.doc_y,
                    row.height_px,
                    visible_doc_top,
                    visible_doc_bottom,
                ) {
                    continue;
                }
                for page in &row.pages {
                    min_visible_page = min_visible_page.min(page.page_idx);
                    max_visible_page = max_visible_page.max(page.page_idx);
                }
            }
            if min_visible_page == u32::MAX {
                continue;
            }
            let staged_signature = (buffer.id, epoch, min_visible_page, max_visible_page, bucket);
            if skip_if_unchanged && self.last_staged_pages.get(&pane.id) == Some(&staged_signature)
            {
                continue;
            }
            self.last_staged_pages.insert(pane.id, staged_signature);
            for row in &layout.rows {
                if !row_is_visible(
                    row.doc_y,
                    row.height_px,
                    visible_doc_top,
                    visible_doc_bottom,
                ) {
                    continue;
                }
                for page in &row.pages {
                    if let Some(tile_id) = self
                        .engine
                        .tiles()
                        .best_available_with_epoch_fallback_cached(
                            buffer.id,
                            epoch,
                            page.page_idx,
                            bucket,
                        )
                        && !self.gpu_resident_tiles.contains(&tile_id)
                        && let Some(cached) = self.engine.tiles().get_cached(&tile_id)
                    {
                        self.gpu_resident_tiles.insert(tile_id);
                        uploads.push(PendingTextureUpload {
                            tile_id,
                            width: cached.width,
                            height: cached.height,
                            rgba: Arc::clone(&cached.rgba),
                        });
                    }
                }
            }
        }
        if !uploads.is_empty() {
            let mut sync = self.gpu_sync.lock().expect("gpu sync lock poisoned");
            sync.ops.extend(uploads.into_iter().map(GpuSyncOp::Upload));
        }
    }

    pub(super) fn sync_pane_viewports(&mut self) {
        let _ = self.sync_pane_viewports_inner(false);
    }

    pub(super) fn sync_pane_viewports_on_resize(&mut self) -> bool {
        self.sync_pane_viewports_inner(true)
    }

    fn sync_pane_viewports_inner(&mut self, defer_if_cached: bool) -> bool {
        let content = self.content_bounds();
        let ui = &self.ui_theme;
        let progress_strip_height = if self.progress_bar_visible() {
            ui.progress_bar_height()
        } else {
            0.0
        };
        let pane_height = (content.height - progress_strip_height).max(1.0);
        let mut deferred = false;
        // Borrow first, act after: collecting `(id, is_library)` avoids cloning
        // the whole layout (incl. any library) on every sync.
        let pane_info: Vec<(PaneId, bool)> = self
            .engine
            .layout()
            .iter()
            .iter()
            .map(|p| (p.id, p.is_library()))
            .collect();
        let dual_ratio = match &self.engine.layout() {
            SplitLayout::Dual { ratio, .. } => Some(*ratio),
            SplitLayout::Single(_) => None,
        };
        match pane_info.as_slice() {
            [(id, is_library)] => {
                deferred |= self.engine.set_pane_viewport_deferring_rerender(
                    *id,
                    content.width,
                    pane_height,
                    defer_if_cached,
                );
                if *is_library {
                    self.engine.request_visible_covers_for_pane_id(*id);
                }
            }
            [
                (primary_id, primary_is_library),
                (secondary_id, secondary_is_library),
            ] => {
                let Some(ratio) = dual_ratio else {
                    return deferred;
                };
                let (primary_width, secondary_width) =
                    Self::split_pane_widths(content.width, ratio);
                deferred |= self.engine.set_pane_viewport_deferring_rerender(
                    *primary_id,
                    primary_width,
                    pane_height,
                    defer_if_cached,
                );
                deferred |= self.engine.set_pane_viewport_deferring_rerender(
                    *secondary_id,
                    secondary_width,
                    pane_height,
                    defer_if_cached,
                );
                if *primary_is_library {
                    self.engine.request_visible_covers_for_pane_id(*primary_id);
                }
                if *secondary_is_library {
                    self.engine
                        .request_visible_covers_for_pane_id(*secondary_id);
                }
            }
            _ => {}
        }
        deferred
    }
}
