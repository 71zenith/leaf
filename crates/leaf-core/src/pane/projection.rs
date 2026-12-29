//! Bidirectional projection between `pane` pixel coordinates and a `buffer`'s
//! normalized page space, accounting for display scroll and per-`pane` `margin crop`.

use super::Pane;
use super::layout::{ComputedLayout, effective_display_scroll};

/// Map a normalized page-space rect `[x0, y0, x1, y1]` into the cropped
/// page-quad coordinate space `[0..1]` for `crop_uv = [u, v, w, h]`.
pub fn map_norm_rect_through_crop(rect: [f32; 4], crop_uv: [f32; 4]) -> [f32; 4] {
    let [cx, cy, cw, ch] = crop_uv;
    let cw = cw.max(1e-4);
    let ch = ch.max(1e-4);
    [
        ((rect[0] - cx) / cw).clamp(0.0, 1.0),
        ((rect[1] - cy) / ch).clamp(0.0, 1.0),
        ((rect[2] - cx) / cw).clamp(0.0, 1.0),
        ((rect[3] - cy) / ch).clamp(0.0, 1.0),
    ]
}

/// Pure coordinate projection for one `pane` at its current display scroll.
pub struct PaneProjection<'a, F> {
    layout: &'a ComputedLayout,
    display_scroll_x: f32,
    display_scroll_y: f32,
    crop_uv: F,
}

impl<'a, F> PaneProjection<'a, F>
where
    F: Fn(u32) -> [f32; 4],
{
    pub fn new(pane: &Pane, layout: &'a ComputedLayout, crop_uv: F) -> Self {
        let (viewport_w, viewport_h) = pane.last_viewport;
        let (display_scroll_x, display_scroll_y) =
            effective_display_scroll(pane, layout, viewport_w, viewport_h);
        Self {
            layout,
            display_scroll_x,
            display_scroll_y,
            crop_uv,
        }
    }

    pub fn display_scroll(&self) -> (f32, f32) {
        (self.display_scroll_x, self.display_scroll_y)
    }

    /// Hit-test a `pane`-space point `(px, py)` into `(page_idx, norm_x, norm_y)`.
    pub fn hit_test(&self, pane_pos: (f32, f32)) -> Option<(u32, f32, f32)> {
        let (px, py) = pane_pos;
        let doc_y = py + self.display_scroll_y;
        let start = self
            .layout
            .rows
            .partition_point(|r| r.doc_y + r.height_px < doc_y);
        for row in &self.layout.rows[start..] {
            if row.doc_y > doc_y {
                break;
            }
            for p in &row.pages {
                let left = p.doc_x - self.display_scroll_x;
                let top = p.doc_y - self.display_scroll_y;
                if px >= left && px <= left + p.width_px && py >= top && py <= top + p.height_px {
                    let [cx, cy, cw, ch] = (self.crop_uv)(p.page_idx);
                    let vx = ((px - left) / p.width_px.max(1.0)).clamp(0.0, 1.0);
                    let vy = ((py - top) / p.height_px.max(1.0)).clamp(0.0, 1.0);
                    let nx = (cx + vx * cw).clamp(0.0, 1.0);
                    let ny = (cy + vy * ch).clamp(0.0, 1.0);
                    return Some((p.page_idx, nx, ny));
                }
            }
        }
        None
    }

    /// Intersect a `pane`-space rect `[x0, y0, w, h]` against visible pages and
    /// return `(page_idx, [nx0, ny0, nx1, ny1])` for the page with largest overlap.
    pub fn intersect_rect(&self, rect: [f32; 4]) -> Option<(u32, [f32; 4])> {
        let [x0, y0, w, h] = rect;
        let (sx0, sy0, sx1, sy1) = (x0, y0, x0 + w, y0 + h);
        let mut best: Option<(f32, u32, [f32; 4])> = None;
        for row in self.layout.rows.iter() {
            for p in &row.pages {
                let left = p.doc_x - self.display_scroll_x;
                let top = p.doc_y - self.display_scroll_y;
                let right = left + p.width_px;
                let bottom = top + p.height_px;
                let ix0 = sx0.max(left);
                let iy0 = sy0.max(top);
                let ix1 = sx1.min(right);
                let iy1 = sy1.min(bottom);
                let area = (ix1 - ix0).max(0.0) * (iy1 - iy0).max(0.0);
                if area > best.as_ref().map_or(0.0, |b| b.0) {
                    let [cx, cy, cw, ch] = (self.crop_uv)(p.page_idx);
                    let vx0 = ((ix0 - left) / p.width_px.max(1.0)).clamp(0.0, 1.0);
                    let vy0 = ((iy0 - top) / p.height_px.max(1.0)).clamp(0.0, 1.0);
                    let vx1 = ((ix1 - left) / p.width_px.max(1.0)).clamp(0.0, 1.0);
                    let vy1 = ((iy1 - top) / p.height_px.max(1.0)).clamp(0.0, 1.0);
                    best = Some((
                        area,
                        p.page_idx,
                        [
                            (cx + vx0 * cw).clamp(0.0, 1.0),
                            (cy + vy0 * ch).clamp(0.0, 1.0),
                            (cx + vx1 * cw).clamp(0.0, 1.0),
                            (cy + vy1 * ch).clamp(0.0, 1.0),
                        ],
                    ));
                }
            }
        }
        best.map(|(_, page_idx, norm_rect)| (page_idx, norm_rect))
    }

    /// Project a normalized page-space rect `[x0, y0, x1, y1]` into `pane`-space `[x, y, w, h]`.
    pub fn project_norm_rect(&self, page_idx: u32, rect_norm: [f32; 4]) -> Option<[f32; 4]> {
        let p = self.layout.find_page(page_idx)?;
        let r = map_norm_rect_through_crop(rect_norm, (self.crop_uv)(page_idx));
        let px = p.doc_x - self.display_scroll_x;
        let py = p.doc_y - self.display_scroll_y;
        Some([
            px + r[0] * p.width_px,
            py + r[1] * p.height_px,
            (r[2] - r[0]) * p.width_px,
            (r[3] - r[1]) * p.height_px,
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    use crate::pane::{PositionedPage, PositionedRow};

    fn test_layout() -> ComputedLayout {
        let page = PositionedPage {
            page_idx: 0,
            row_idx: 0,
            doc_x: 100.0,
            doc_y: 50.0,
            width_px: 400.0,
            height_px: 600.0,
        };
        let row = PositionedRow {
            row_idx: 0,
            doc_x: 100.0,
            doc_y: 50.0,
            width_px: 400.0,
            height_px: 600.0,
            pages: vec![page],
        };
        ComputedLayout {
            scale: 1.0,
            rows: Arc::new(vec![row]),
            total_width_px: 600.0,
            total_height_px: 700.0,
            overscroll_px: 0.0,
            viewport_w: 800.0,
            viewport_h: 600.0,
            scroll_x: 0.0,
            scroll_y: 0.0,
            active_row: 0,
            active_page: 0,
        }
    }

    #[test]
    fn hit_test_and_project_round_trip_through_margin_crop() {
        let layout = test_layout();
        let crop = [0.1, 0.2, 0.8, 0.6];
        let proj = PaneProjection {
            layout: &layout,
            display_scroll_x: 20.0,
            display_scroll_y: 10.0,
            crop_uv: |_| crop,
        };

        let rect_norm = [0.3, 0.35, 0.7, 0.65];
        let [x, y, w, h] = proj.project_norm_rect(0, rect_norm).expect("page 0");
        assert!(w > 0.0 && h > 0.0);

        let (page_idx, nx, ny) = proj.hit_test((x + w * 0.5, y + h * 0.5)).expect("hit");
        assert_eq!(page_idx, 0);
        assert!((nx - 0.5).abs() < 1e-4, "nx={nx}");
        assert!((ny - 0.5).abs() < 1e-4, "ny={ny}");

        let (i_page, [ix0, iy0, ix1, iy1]) = proj.intersect_rect([x, y, w, h]).expect("intersect");
        assert_eq!(i_page, 0);
        assert!((ix0 - rect_norm[0]).abs() < 1e-4);
        assert!((iy0 - rect_norm[1]).abs() < 1e-4);
        assert!((ix1 - rect_norm[2]).abs() < 1e-4);
        assert!((iy1 - rect_norm[3]).abs() < 1e-4);
    }
}
