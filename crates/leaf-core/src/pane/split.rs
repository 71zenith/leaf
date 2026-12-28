use crate::pane::{Pane, PaneId};

/// Geometry inputs that affect how a split's bounds divide into panes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SplitMetrics {
    /// Display scale factor; pane edges snap to the physical pixel grid so layout,
    /// pointer mapping, and the rendered view share one boundary at fractional DPI.
    pub scale_factor: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitSlot {
    Primary,
    Secondary,
}

/// Strictly vertical non-recursive Dual Split.
#[derive(Debug, Clone)]
pub enum SplitLayout {
    Single(Pane),
    Dual {
        primary: Pane,
        secondary: Pane,
        ratio: f32,
    },
}

impl SplitLayout {
    /// The two pane rects `[x, y, width, height]` for `bounds`.
    ///
    /// The split is vertical, so the secondary starts where the primary ends and
    /// both span the full height. The edge snaps to the physical pixel grid and
    /// the widths sum exactly to the bounds width, so no seam can open. For
    /// `Single`, the second rect is zero-width at the right edge and ignored.
    pub fn pane_rects(&self, bounds: [f32; 4], metrics: SplitMetrics) -> [[f32; 4]; 2] {
        let [x, y, width, height] = bounds;
        let scale = if metrics.scale_factor.is_finite() {
            metrics.scale_factor.clamp(1.0, 3.0)
        } else {
            tracing::warn!(
                scale_factor = metrics.scale_factor,
                "non-finite scale_factor in split layout; falling back to 1.0"
            );
            1.0
        };
        let primary_width = match self {
            SplitLayout::Single(_) => width,
            SplitLayout::Dual { ratio, .. } => {
                let total = width.max(0.0);
                let min_edge = (1.0 / scale).min(total * 0.5);
                let clamped = if ratio.is_finite() {
                    ratio.clamp(0.15, 0.85)
                } else {
                    tracing::warn!(
                        ratio = *ratio,
                        "non-finite split ratio; falling back to 0.5"
                    );
                    0.5
                };
                let snapped = (total * clamped * scale).round() / scale;
                snapped.clamp(min_edge, (total - min_edge).max(min_edge))
            }
        };
        let secondary_width = match self {
            SplitLayout::Single(_) => 0.0,
            SplitLayout::Dual { .. } => (width - primary_width).max(0.0),
        };
        [
            [x, y, primary_width, height],
            [x + primary_width, y, secondary_width, height],
        ]
    }

    pub fn is_dual(&self) -> bool {
        matches!(self, SplitLayout::Dual { .. })
    }

    pub fn slot_for_pane_id(&self, pane_id: PaneId) -> Option<SplitSlot> {
        match self {
            SplitLayout::Single(p) if p.id == pane_id => Some(SplitSlot::Primary),
            SplitLayout::Dual { primary, .. } if primary.id == pane_id => Some(SplitSlot::Primary),
            SplitLayout::Dual { secondary, .. } if secondary.id == pane_id => {
                Some(SplitSlot::Secondary)
            }
            _ => None,
        }
    }

    pub fn active_pane(&self, slot: SplitSlot) -> &Pane {
        match self {
            SplitLayout::Single(p) => p,
            SplitLayout::Dual {
                primary, secondary, ..
            } => match slot {
                SplitSlot::Primary => primary,
                SplitSlot::Secondary => secondary,
            },
        }
    }

    pub fn active_pane_mut(&mut self, slot: SplitSlot) -> &mut Pane {
        match self {
            SplitLayout::Single(p) => p,
            SplitLayout::Dual {
                primary, secondary, ..
            } => match slot {
                SplitSlot::Primary => primary,
                SplitSlot::Secondary => secondary,
            },
        }
    }

    pub fn pane_by_id(&self, id: PaneId) -> Option<&Pane> {
        match self {
            SplitLayout::Single(p) => (p.id == id).then_some(p),
            SplitLayout::Dual {
                primary, secondary, ..
            } => {
                if primary.id == id {
                    Some(primary)
                } else if secondary.id == id {
                    Some(secondary)
                } else {
                    None
                }
            }
        }
    }

    pub fn pane_by_id_mut(&mut self, id: PaneId) -> Option<&mut Pane> {
        match self {
            SplitLayout::Single(p) => (p.id == id).then_some(p),
            SplitLayout::Dual {
                primary, secondary, ..
            } => {
                if primary.id == id {
                    Some(primary)
                } else if secondary.id == id {
                    Some(secondary)
                } else {
                    None
                }
            }
        }
    }

    pub fn iter(&self) -> Vec<&Pane> {
        match self {
            SplitLayout::Single(p) => vec![p],
            SplitLayout::Dual {
                primary, secondary, ..
            } => vec![primary, secondary],
        }
    }

    pub fn iter_mut(&mut self) -> Vec<&mut Pane> {
        match self {
            SplitLayout::Single(p) => vec![p],
            SplitLayout::Dual {
                primary, secondary, ..
            } => vec![primary, secondary],
        }
    }

    pub fn swap_panes(&mut self) {
        if let SplitLayout::Dual {
            primary, secondary, ..
        } = self
        {
            std::mem::swap(primary, secondary);
            tracing::debug!(
                primary = ?primary.id,
                secondary = ?secondary.id,
                "swapped split panes"
            );
        }
    }

    pub fn adjust_ratio(&mut self, delta: f32) {
        if !delta.is_finite() {
            return;
        }
        if let SplitLayout::Dual { ratio, .. } = self {
            let prev = *ratio;
            let next = if prev.is_finite() {
                (prev + delta).clamp(0.15, 0.85)
            } else {
                0.5
            };
            *ratio = next;
            tracing::trace!(prev, next = *ratio, delta, "adjusted split ratio");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::PaneViewSettings;
    use crate::pane::{
        JumpList, PaneContent, ReadingDirection, ScrollAnchor, ScrollMode, ShaderMode, SpreadMode,
        ZoomMode,
    };

    fn pane() -> Pane {
        Pane {
            id: PaneId::default(),
            content: PaneContent::Empty,
            buffer_id: None,
            anchor: ScrollAnchor::default(),
            active_page: 0,
            just_jumped: false,
            base_view: PaneViewSettings {
                scroll_mode: ScrollMode::Continuous,
                zoom_mode: ZoomMode::FitPage,
                spread: SpreadMode::Single,
                direction: ReadingDirection::Ltr,
                spread_offset: false,
                shader: ShaderMode::None,
                preserve_images: true,
                smooth_scroll: false,
                scroll_step_px: 64.0,
            },
            overrides: Default::default(),
            jumplist: JumpList::new(),
            last_viewport: (0.0, 0.0),
            smooth_offset_x: 0.0,
            smooth_offset_y: 0.0,
        }
    }

    fn dual(ratio: f32) -> SplitLayout {
        SplitLayout::Dual {
            primary: pane(),
            secondary: pane(),
            ratio,
        }
    }

    fn metrics(scale_factor: f32) -> SplitMetrics {
        SplitMetrics { scale_factor }
    }

    #[test]
    fn single_pane_covers_the_bounds() {
        let layout = SplitLayout::Single(pane());
        let rects = layout.pane_rects([0.0, 30.0, 800.0, 600.0], metrics(1.0));
        assert_eq!(rects[0], [0.0, 30.0, 800.0, 600.0]);
        assert_eq!(rects[1], [800.0, 30.0, 0.0, 600.0]);
    }

    #[test]
    fn dual_rects_are_contiguous_and_sum_to_the_bounds() {
        let layout = dual(0.3333);
        let rects = layout.pane_rects([0.0, 30.0, 1000.0, 700.0], metrics(1.0));
        assert_eq!(rects[0][0], 0.0);
        assert_eq!(rects[0][2], 333.0);
        assert_eq!(rects[1][0], 333.0);
        assert_eq!(rects[1][2], 667.0);
        assert_eq!(rects[0][2] + rects[1][2], 1000.0);
        assert_eq!(rects[0][3], 700.0);
        assert_eq!(rects[1][3], 700.0);
    }

    #[test]
    fn edge_snaps_to_the_physical_pixel_grid() {
        let layout = dual(0.3333);
        let rects = layout.pane_rects([0.0, 0.0, 1000.0, 500.0], metrics(2.0));
        // 1000 * 0.3333 * 2 = 666.6 physical px -> 667 -> 333.5 logical.
        assert_eq!(rects[0][2], 333.5);
        assert_eq!(rects[1][2], 666.5);
        assert_eq!(rects[0][2] + rects[1][2], 1000.0);
    }

    #[test]
    fn ratio_is_clamped_to_the_draggable_range() {
        let low = dual(0.01).pane_rects([0.0, 0.0, 1000.0, 500.0], metrics(1.0));
        let high = dual(0.99).pane_rects([0.0, 0.0, 1000.0, 500.0], metrics(1.0));
        assert_eq!(low[0][2], 150.0);
        assert_eq!(high[0][2], 850.0);
        assert_eq!(low[1][2], 850.0);
        assert_eq!(high[1][2], 150.0);
    }

    #[test]
    fn non_finite_inputs_fall_back_to_a_safe_split() {
        let from_nan = dual(f32::NAN).pane_rects([0.0, 0.0, 1000.0, 500.0], metrics(f32::NAN));
        assert_eq!(from_nan[0][2], 500.0);
        assert_eq!(from_nan[1][2], 500.0);

        let tiny = dual(0.5).pane_rects([0.0, 0.0, 1.0, 500.0], metrics(1.0));
        assert_eq!(tiny[0][2], 0.5);
        assert_eq!(tiny[1][2], 0.5);
    }

    #[test]
    fn adjust_ratio_ignores_non_finite_delta() {
        let mut layout = dual(0.4);
        layout.adjust_ratio(f32::NAN);
        assert!(matches!(layout, SplitLayout::Dual { ratio, .. } if (ratio - 0.4).abs() < 1e-6));
        layout.adjust_ratio(f32::INFINITY);
        assert!(matches!(layout, SplitLayout::Dual { ratio, .. } if (ratio - 0.4).abs() < 1e-6));
        layout.adjust_ratio(f32::NEG_INFINITY);
        assert!(matches!(layout, SplitLayout::Dual { ratio, .. } if (ratio - 0.4).abs() < 1e-6));
    }
}
