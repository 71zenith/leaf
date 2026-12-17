//! One query for a pane's computed layout.
//!
//! Pane-relative operations — scrolling, rendering, hit-testing,
//! extraction, analytics — all need the same six inputs: the pane's
//! effective view, its viewport, its buffer, the spread rows and the
//! layout metrics. Each used to gather them by hand, which is why the
//! same five lines appeared twenty times and why three callers
//! re-derived maximum scroll on their own.

use super::*;

impl AppState {
    /// The computed layout for `slot`, or `None` when the pane has no
    /// buffer to lay out.
    ///
    /// Cheap to call repeatedly: `compute_layout_with_metrics` serves
    /// from its own cache keyed on the full input set.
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

    /// The computed layout for the active pane.
    pub fn try_active_layout(&self) -> Option<Arc<ComputedLayout>> {
        self.try_layout_for(self.active_slot)
    }
}
