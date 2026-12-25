use iced::Rectangle;

use leaf_core::pane::{PaneId, SplitMetrics, SplitSlot};

use super::LeafApp;

impl LeafApp {
    /// The two pane rectangles for the current split in logical window coordinates.
    /// View, pointer mapping and viewport sync share them so they cannot disagree on the boundary.
    pub(super) fn split_pane_rects(&self) -> [[f32; 4]; 2] {
        let content = self.content_bounds();
        self.engine.layout().pane_rects(
            [content.x, content.y, content.width, content.height],
            SplitMetrics {
                scale_factor: self.engine.scale_factor(),
            },
        )
    }

    pub(super) fn header_visible(&self) -> bool {
        !self.engine.zen_mode() && self.engine.config().raw.view.show_header
    }

    pub(super) fn statusline_visible(&self) -> bool {
        !self.engine.zen_mode() && self.engine.config().raw.view.show_statusline
    }

    pub(super) fn progress_bar_visible(&self) -> bool {
        !self.engine.zen_mode() && self.engine.config().raw.view.show_progress_bar
    }

    pub(super) fn content_bounds(&self) -> Rectangle {
        let ui = &self.ui_theme;
        let hairline = ui.hairline();
        let top = if self.header_visible() {
            ui.header_height()
        } else {
            0.0
        };
        let bottom = if self.statusline_visible() {
            ui.statusline_height() + hairline
        } else {
            0.0
        };
        Rectangle {
            x: 0.0,
            y: top,
            width: self.window_size.width.max(1.0),
            height: (self.window_size.height - top - bottom).max(1.0),
        }
    }

    pub(super) fn slot_at_cursor(&self) -> SplitSlot {
        if !self.engine.layout().is_dual() {
            return SplitSlot::Primary;
        }
        let rects = self.split_pane_rects();
        if self.cursor_pos.x <= rects[0][0] + rects[0][2] {
            SplitSlot::Primary
        } else {
            SplitSlot::Secondary
        }
    }

    pub(super) fn focus_pane_by_id(&mut self, id: PaneId) {
        self.engine.focus_pane(id);
    }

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
        let changed = self.engine.sync_pane_viewports(
            [content.x, content.y, content.width, content.height],
            progress_strip_height,
            defer_if_cached,
        );
        if changed {
            tracing::debug!(
                x = content.x,
                y = content.y,
                w = content.width,
                h = content.height,
                progress_strip_height,
                defer_if_cached,
                "pane viewport bounds changed"
            );
        }
        changed
    }
}
