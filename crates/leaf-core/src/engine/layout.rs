//! One query for a pane's computed layout.
//!
//! Pane-relative operations (scrolling, rendering, hit-testing, extraction,
//! analytics) all need the same inputs: effective view, viewport, buffer, spread
//! rows and metrics. This gathers them in one place.

use super::*;

impl AppState {
    /// The computed layout for `slot`, or `None` when the pane has no
    /// buffer to lay out.
    ///
    /// Cheap to call repeatedly: `compute_layout_with_metrics` caches on the full input set.
    pub fn try_layout_for(&self, slot: SplitSlot) -> Option<Arc<ComputedLayout>> {
        let pane = self.layout.active_pane(slot);
        let buffer = self.buffer_for_pane(pane)?;
        Some(compute_layout_with_metrics(
            buffer,
            &pane.effective_view(),
            pane.anchor,
            pane.just_jumped,
            pane.last_viewport.0,
            pane.last_viewport.1,
            self.layout_metrics(),
        ))
    }

    pub fn try_active_layout(&self) -> Option<Arc<ComputedLayout>> {
        self.try_layout_for(self.active_slot)
    }

    /// Sync every pane's viewport dimensions from `content_bounds` and
    /// refresh visible library covers. Returns true when any pane
    /// deferred re-rasterization during an interactive resize.
    pub fn sync_pane_viewports(
        &mut self,
        content_bounds: [f32; 4],
        progress_strip_height: f32,
        defer_if_cached: bool,
    ) -> bool {
        let pane_height = (content_bounds[3] - progress_strip_height).max(1.0);
        let rects = self.layout.pane_rects(
            content_bounds,
            crate::pane::SplitMetrics {
                scale_factor: self.flags.scale_factor,
            },
        );
        let pane_info: Vec<(PaneId, bool)> = self
            .layout
            .iter()
            .iter()
            .map(|p| (p.id, p.is_library()))
            .collect();
        let mut deferred = false;
        for (idx, (id, is_library)) in pane_info.into_iter().enumerate() {
            if let Some(rect) = rects.get(idx) {
                deferred |= self.set_pane_viewport_deferring_rerender(
                    id,
                    rect[2],
                    pane_height,
                    defer_if_cached,
                );
                if is_library {
                    self.request_visible_covers_for_pane_id(id);
                }
                if self
                    .overlays
                    .page_map
                    .as_ref()
                    .is_some_and(|m| m.pane_id == id)
                {
                    self.on_page_map_viewport_resized(id);
                }
            }
        }
        if deferred {
            tracing::trace!("pane viewport sync deferred re-render during resize");
        }
        deferred
    }
}
