use iced::Rectangle;

use leaf_core::pane::{PaneId, SplitLayout, SplitSlot};

use super::LeafApp;

impl LeafApp {
    pub(super) fn split_pane_widths(available_width: f32, ratio: f32) -> (f32, f32) {
        let clamped_ratio = ratio.clamp(0.15, 0.85);
        let primary_width = (available_width.max(2.0) * clamped_ratio).round().max(1.0);
        let secondary_width = (available_width.max(2.0) - primary_width).max(1.0);
        (primary_width, secondary_width)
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
        let SplitLayout::Dual { ratio, .. } = self.engine.layout() else {
            return SplitSlot::Primary;
        };
        let content = self.content_bounds();
        let (primary_width, _) = Self::split_pane_widths(content.width, *ratio);
        if self.cursor_pos.x <= content.x + primary_width {
            SplitSlot::Primary
        } else {
            SplitSlot::Secondary
        }
    }

    pub(super) fn slot_for_pane(&self, id: PaneId) -> Option<SplitSlot> {
        match &self.engine.layout() {
            SplitLayout::Single(p) => (p.id == id).then_some(SplitSlot::Primary),
            SplitLayout::Dual {
                primary, secondary, ..
            } => {
                if primary.id == id {
                    Some(SplitSlot::Primary)
                } else if secondary.id == id {
                    Some(SplitSlot::Secondary)
                } else {
                    None
                }
            }
        }
    }

    pub(super) fn focus_pane_by_id(&mut self, id: PaneId) {
        if let Some(slot) = self.slot_for_pane(id) {
            let changed = self.engine.active_slot() != slot;
            self.engine.set_active_slot(slot);
            if let Some(buffer_id) = self.engine.active_pane().buffer_id {
                self.engine.buffers_mut().touch_mru(buffer_id);
            }
            if changed {
                self.engine.input_router_mut().resolver.clear();
                self.engine.after_pane_switch();
            }
        }
    }
}
