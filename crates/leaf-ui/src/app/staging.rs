use std::sync::Arc;

use leaf_core::pane::{PaneId, SplitLayout, compute_layout_with_metrics, quantize_zoom_bucket};
use leaf_core::render::TileId;

use crate::viewport::{GpuSyncOp, PendingTextureUpload};

use super::LeafApp;
use super::effective_display_scroll;

impl LeafApp {
    pub(super) fn push_gpu_evictions(&mut self, evictions: Vec<TileId>) {
        let orphan_clear = self.engine.tiles().is_empty() && !self.gpu_resident_tiles.is_empty();
        if evictions.is_empty() && !orphan_clear {
            return;
        }
        if orphan_clear {
            self.gpu_resident_tiles.clear();
        }
        for tid in &evictions {
            self.gpu_resident_tiles.remove(tid);
        }
        let mut sync = self.gpu_sync.lock().expect("gpu sync lock poisoned");
        if orphan_clear {
            sync.ops.push(GpuSyncOp::ClearAll);
        }
        sync.ops.extend(evictions.into_iter().map(GpuSyncOp::Evict));
    }

    pub(super) fn stage_missing_gpu_tiles(&mut self) {
        self.stage_missing_gpu_tiles_if_needed(false);
    }

    pub(super) fn stage_missing_gpu_tiles_if_needed(&mut self, skip_if_unchanged: bool) {
        if self.engine.tiles().is_empty() && !self.gpu_resident_tiles.is_empty() {
            self.gpu_resident_tiles.clear();
            self.last_staged_pages.clear();
            let mut sync = self.gpu_sync.lock().expect("gpu sync lock poisoned");
            sync.ops.push(GpuSyncOp::ClearAll);
        }
        let metrics = self.engine.layout_metrics();
        let mut uploads = Vec::new();
        for pane in self.engine.layout().iter() {
            let Some(bid) = pane.buffer_id else {
                self.last_staged_pages.remove(&pane.id);
                continue;
            };
            let Some(buf) = self.engine.buffers().get(bid) else {
                self.last_staged_pages.remove(&pane.id);
                continue;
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
                metrics,
            );
            let bucket = quantize_zoom_bucket(layout.scale, self.engine.scale_factor());
            let epoch = buf.reload_epoch.0;
            let (_, disp_sy) = effective_display_scroll(pane, &layout, vw, vh);
            let vis_top = layout.scroll_y.min(disp_sy) - 20.0;
            let vis_bot = layout.scroll_y.max(disp_sy) + vh + 20.0;
            let mut min_vis = u32::MAX;
            let mut max_vis = 0u32;
            for row in &layout.rows {
                if row.doc_y + row.height_px < vis_top || row.doc_y > vis_bot {
                    continue;
                }
                for p in &row.pages {
                    min_vis = min_vis.min(p.page_idx);
                    max_vis = max_vis.max(p.page_idx);
                }
            }
            if min_vis == u32::MAX {
                continue;
            }
            let sig = (buf.id, epoch, min_vis, max_vis, bucket);
            if skip_if_unchanged && self.last_staged_pages.get(&pane.id) == Some(&sig) {
                continue;
            }
            self.last_staged_pages.insert(pane.id, sig);
            for row in &layout.rows {
                if row.doc_y + row.height_px < vis_top || row.doc_y > vis_bot {
                    continue;
                }
                for p in &row.pages {
                    if let Some(tid) = self
                        .engine
                        .tiles()
                        .best_available_with_epoch_fallback_readonly(
                            buf.id, epoch, p.page_idx, bucket,
                        )
                        && !self.gpu_resident_tiles.contains(&tid)
                        && let Some(cached) = self.engine.tiles().get_readonly(&tid)
                    {
                        self.gpu_resident_tiles.insert(tid);
                        uploads.push(PendingTextureUpload {
                            tile_id: tid,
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

    pub(super) fn sync_pane_viewports_inner(&mut self, defer_if_cached: bool) -> bool {
        let content = self.content_bounds();
        let ui = self.ui_theme();
        let show_prog = !self.engine.zen_mode() && self.engine.config().raw.view.show_progress_bar;
        let strip_h = if show_prog {
            ui.progress_bar_height()
        } else {
            0.0
        };
        let h = (content.height - strip_h).max(1.0);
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
                deferred |=
                    self.engine
                        .set_pane_viewport_ex(*id, content.width, h, defer_if_cached);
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
                let (w1, w2) = Self::split_pane_widths(content.width, ratio);
                deferred |= self
                    .engine
                    .set_pane_viewport_ex(*primary_id, w1, h, defer_if_cached);
                deferred |= self
                    .engine
                    .set_pane_viewport_ex(*secondary_id, w2, h, defer_if_cached);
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
