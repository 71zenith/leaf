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
        let progress_strip_height = if self.progress_bar_visible() {
            self.ui_theme.progress_bar_height()
        } else {
            0.0
        };
        self.engine.sync_pane_viewports(
            [content.x, content.y, content.width, content.height],
            progress_strip_height,
            defer_if_cached,
        )
    }
}
