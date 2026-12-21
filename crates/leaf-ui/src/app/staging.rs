use leaf_core::pane::PaneId;

use super::LeafApp;

impl LeafApp {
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
        let rects = self.split_pane_rects();
        match pane_info.as_slice() {
            [(id, is_library)] => {
                deferred |= self.engine.set_pane_viewport_deferring_rerender(
                    *id,
                    rects[0][2],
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
                deferred |= self.engine.set_pane_viewport_deferring_rerender(
                    *primary_id,
                    rects[0][2],
                    pane_height,
                    defer_if_cached,
                );
                deferred |= self.engine.set_pane_viewport_deferring_rerender(
                    *secondary_id,
                    rects[1][2],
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
