use serde::{Deserialize, Serialize};

use crate::buffer::{Buffer, PageSizePt};
use crate::pane::{ReadingDirection, ScrollAnchor, ScrollMode, SpreadMode, ZoomMode};

pub const ROW_GAP_PX: f32 = 12.0;
pub const CONTINUOUS_TOP_PAD_PX: f32 = 16.0;
pub const OVERSCROLL_RATIO: f32 = 0.35;
pub const MIN_ZOOM_SCALE: f32 = 0.10;
pub const MAX_ZOOM_SCALE: f32 = 8.00;
const FIT_HORIZONTAL_MARGIN_PX: f32 = 24.0;
const FIT_VERTICAL_MARGIN_PX: f32 = 24.0;

#[derive(Debug, Clone, PartialEq)]
pub struct SpreadSlot {
    pub page_idx: u32,
    pub size_pt: PageSizePt,
    /// Horizontal offset inside the row in logical points.
    pub x_pt: f32,
    /// Vertical offset inside the row in logical points (centering shorter page in pair).
    pub y_pt: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SpreadRow {
    pub row_idx: usize,
    pub slots: Vec<SpreadSlot>,
    pub width_pt: f32,
    pub height_pt: f32,
}

impl SpreadRow {
    pub fn contains_page(&self, page_idx: u32) -> bool {
        self.slots.iter().any(|s| s.page_idx == page_idx)
    }

    pub fn min_page(&self) -> u32 {
        self.slots
            .iter()
            .map(|s| s.page_idx)
            .min()
            .unwrap_or(0)
    }

    pub fn max_page(&self) -> u32 {
        self.slots
            .iter()
            .map(|s| s.page_idx)
            .max()
            .unwrap_or(0)
    }

    /// Physical page label summary for statusline (`74` or `74-75`, always ascending).
    pub fn page_range_1based(&self) -> (u32, Option<u32>) {
        let min = self.min_page() + 1;
        let max = self.max_page() + 1;
        if min == max {
            (min, None)
        } else {
            (min, Some(max))
        }
    }
}

/// Port of Zathura's `zathura/document.c` spread row builder (`pages_per_row`,
/// `first_page_column` for `spread_offset`, `page_right_to_left`) with a landscape
/// solo-row override for wide `.cbz` double-page scans (`w > h`).
pub fn build_spread_rows(
    page_sizes: &[PageSizePt],
    spread: SpreadMode,
    spread_offset: bool,
    direction: ReadingDirection,
) -> Vec<SpreadRow> {
    if page_sizes.is_empty() {
        return Vec::new();
    }

    let mut rows = Vec::new();
    let mut i = 0usize;

    while i < page_sizes.len() {
        let current = page_sizes[i];
        let is_landscape = current.width > current.height;
        let is_offset_cover = spread == SpreadMode::Dual && spread_offset && i == 0;

        let pair_next = if spread == SpreadMode::Dual
            && !is_offset_cover
            && !is_landscape
            && i + 1 < page_sizes.len()
        {
            let next = page_sizes[i + 1];
            next.width <= next.height
        } else {
            false
        };

        if pair_next {
            let left_first = direction == ReadingDirection::Ltr;
            let (left_idx, left_sz, right_idx, right_sz) = if left_first {
                (i as u32, page_sizes[i], (i + 1) as u32, page_sizes[i + 1])
            } else {
                ((i + 1) as u32, page_sizes[i + 1], i as u32, page_sizes[i])
            };

            let row_h = left_sz.height.max(right_sz.height);
            let row_w = left_sz.width + right_sz.width;
            let slots = vec![
                SpreadSlot {
                    page_idx: left_idx,
                    size_pt: left_sz,
                    x_pt: 0.0,
                    y_pt: (row_h - left_sz.height) * 0.5,
                },
                SpreadSlot {
                    page_idx: right_idx,
                    size_pt: right_sz,
                    // 0px inner seam between paired spread pages!
                    x_pt: left_sz.width,
                    y_pt: (row_h - right_sz.height) * 0.5,
                },
            ];
            rows.push(SpreadRow {
                row_idx: rows.len(),
                slots,
                width_pt: row_w,
                height_pt: row_h,
            });
            i += 2;
        } else {
            rows.push(SpreadRow {
                row_idx: rows.len(),
                slots: vec![SpreadSlot {
                    page_idx: i as u32,
                    size_pt: current,
                    x_pt: 0.0,
                    y_pt: 0.0,
                }],
                width_pt: current.width,
                height_pt: current.height,
            });
            i += 1;
        }
    }

    rows
}

#[derive(Debug, Clone)]
pub struct PositionedPage {
    pub page_idx: u32,
    pub row_idx: usize,
    /// Logical pane-space coordinates relative to document origin `(0, 0)` (before scroll).
    pub doc_x: f32,
    pub doc_y: f32,
    pub width_px: f32,
    pub height_px: f32,
}

#[derive(Debug, Clone)]
pub struct PositionedRow {
    pub row_idx: usize,
    pub doc_x: f32,
    pub doc_y: f32,
    pub width_px: f32,
    pub height_px: f32,
    pub pages: Vec<PositionedPage>,
}

#[derive(Debug, Clone)]
pub struct ComputedLayout {
    pub scale: f32,
    pub rows: Vec<PositionedRow>,
    pub total_width_px: f32,
    pub total_height_px: f32,
    pub overscroll_px: f32,
    pub scroll_x: f32,
    pub scroll_y: f32,
    pub active_row: usize,
    pub active_page: u32,
}

/// Compute effective scale from `ZoomMode` against the active spread row (or max row width)
/// following `zathura/adjustment.c`.
pub fn resolve_scale(
    rows: &[SpreadRow],
    anchor_row: usize,
    scroll_mode: ScrollMode,
    zoom_mode: ZoomMode,
    viewport_w: f32,
    viewport_h: f32,
) -> f32 {
    let vw = (viewport_w - FIT_HORIZONTAL_MARGIN_PX).max(40.0);
    let vh = (viewport_h - FIT_VERTICAL_MARGIN_PX).max(40.0);

    let row = rows.get(anchor_row).or_else(|| rows.first());
    let Some(row) = row else {
        return 1.0;
    };

    let raw = match zoom_mode {
        ZoomMode::Manual(s) => s,
        ZoomMode::FitWidth => {
            let ref_w = match scroll_mode {
                ScrollMode::Paged => row.width_pt,
                ScrollMode::Continuous => rows
                    .iter()
                    .map(|r| r.width_pt)
                    .fold(row.width_pt, f32::max),
            };
            vw / ref_w.max(1.0)
        }
        ZoomMode::FitPage => {
            let sx = vw / row.width_pt.max(1.0);
            let sy = vh / row.height_pt.max(1.0);
            sx.min(sy)
        }
    };

    raw.clamp(MIN_ZOOM_SCALE, MAX_ZOOM_SCALE)
}

pub fn row_index_for_page(rows: &[SpreadRow], page_idx: u32) -> usize {
    rows.iter()
        .position(|r| r.contains_page(page_idx))
        .unwrap_or(0)
}

#[allow(clippy::too_many_arguments)]
pub fn compute_layout(
    buffer: &Buffer,
    scroll_mode: ScrollMode,
    zoom_mode: ZoomMode,
    spread: SpreadMode,
    direction: ReadingDirection,
    spread_offset: bool,
    anchor: ScrollAnchor,
    just_jumped: bool,
    viewport_w: f32,
    viewport_h: f32,
) -> ComputedLayout {
    let vw = viewport_w.max(1.0);
    let vh = viewport_h.max(1.0);
    let rows = build_spread_rows(&buffer.page_sizes, spread, spread_offset, direction);
    if rows.is_empty() {
        return ComputedLayout {
            scale: 1.0,
            rows: Vec::new(),
            total_width_px: vw,
            total_height_px: vh,
            overscroll_px: 0.0,
            scroll_x: 0.0,
            scroll_y: 0.0,
            active_row: 0,
            active_page: 0,
        };
    }

    let anchor_row_idx = row_index_for_page(&rows, anchor.anchor_page);
    let scale = resolve_scale(&rows, anchor_row_idx, scroll_mode, zoom_mode, vw, vh);

    let mut positioned_rows = Vec::new();
    let total_width_px;
    let total_height_px;
    let mut overscroll_px = 0.0f32;

    match scroll_mode {
        ScrollMode::Continuous => {
            let max_row_w_px = rows
                .iter()
                .map(|r| r.width_pt * scale)
                .fold(0.0f32, f32::max);
            total_width_px = max_row_w_px.max(vw);

            let mut cursor_y = CONTINUOUS_TOP_PAD_PX;
            for row in &rows {
                let rw = row.width_pt * scale;
                let rh = row.height_pt * scale;
                let rx = if rw < vw {
                    (vw - rw) * 0.5
                } else {
                    (total_width_px - rw) * 0.5
                };
                let pages = row
                    .slots
                    .iter()
                    .map(|slot| PositionedPage {
                        page_idx: slot.page_idx,
                        row_idx: row.row_idx,
                        doc_x: rx + slot.x_pt * scale,
                        doc_y: cursor_y + slot.y_pt * scale,
                        width_px: slot.size_pt.width * scale,
                        height_px: slot.size_pt.height * scale,
                    })
                    .collect();

                positioned_rows.push(PositionedRow {
                    row_idx: row.row_idx,
                    doc_x: rx,
                    doc_y: cursor_y,
                    width_px: rw,
                    height_px: rh,
                    pages,
                });

                cursor_y += rh + ROW_GAP_PX;
            }
            total_height_px = (cursor_y - ROW_GAP_PX + CONTINUOUS_TOP_PAD_PX).max(1.0);
            overscroll_px = vh * OVERSCROLL_RATIO;
        }
        ScrollMode::Paged => {
            let row = &rows[anchor_row_idx];
            let rw = row.width_pt * scale;
            let rh = row.height_pt * scale;
            total_width_px = rw.max(vw);
            total_height_px = rh.max(vh);

            let rx = if rw < vw { (vw - rw) * 0.5 } else { 0.0 };
            let ry = if rh < vh { (vh - rh) * 0.5 } else { 0.0 };

            let pages = row
                .slots
                .iter()
                .map(|slot| PositionedPage {
                    page_idx: slot.page_idx,
                    row_idx: row.row_idx,
                    doc_x: rx + slot.x_pt * scale,
                    doc_y: ry + slot.y_pt * scale,
                    width_px: slot.size_pt.width * scale,
                    height_px: slot.size_pt.height * scale,
                })
                .collect();

            positioned_rows.push(PositionedRow {
                row_idx: row.row_idx,
                doc_x: rx,
                doc_y: ry,
                width_px: rw,
                height_px: rh,
                pages,
            });
        }
    }

    // Reconstruct scroll_x / scroll_y from anchor.
    let anchor_row_pos = match scroll_mode {
        ScrollMode::Continuous => &positioned_rows[anchor_row_idx],
        ScrollMode::Paged => &positioned_rows[0],
    };

    let raw_scroll_y = match scroll_mode {
        ScrollMode::Continuous => {
            (anchor_row_pos.doc_y - CONTINUOUS_TOP_PAD_PX).max(0.0)
                + anchor.norm_y * anchor_row_pos.height_px
        }
        ScrollMode::Paged => {
            if anchor_row_pos.height_px <= vh {
                0.0
            } else {
                anchor_row_pos.doc_y + anchor.norm_y * anchor_row_pos.height_px
            }
        }
    };
    let max_scroll_y = (total_height_px + overscroll_px - vh).max(0.0);
    let scroll_y = raw_scroll_y.clamp(0.0, max_scroll_y);

    let max_scroll_x = (total_width_px - vw).max(0.0);
    let raw_scroll_x = if anchor_row_pos.width_px <= vw {
        0.0
    } else {
        anchor_row_pos.doc_x + anchor.norm_x * anchor_row_pos.width_px
    };
    let scroll_x = raw_scroll_x.clamp(0.0, max_scroll_x);

    // Determine active_row & active_page by largest visible vertical slice.
    let (active_row, active_page) = if scroll_mode == ScrollMode::Paged {
        let page = if anchor_row_pos
            .pages
            .iter()
            .any(|p| p.page_idx == anchor.anchor_page)
        {
            anchor.anchor_page
        } else {
            anchor_row_pos
                .pages
                .first()
                .map(|p| p.page_idx)
                .unwrap_or(0)
        };
        (anchor_row_idx, page)
    } else {
        let mut best_row_idx = anchor_row_idx;
        let mut best_overlap = -1.0f32;
        for row in &positioned_rows {
            let top = row.doc_y.max(scroll_y);
            let bottom = (row.doc_y + row.height_px).min(scroll_y + vh);
            let overlap = (bottom - top).max(0.0);
            let tie_break = just_jumped && row.row_idx == anchor_row_idx;
            if overlap > best_overlap + 0.5 || (tie_break && (overlap - best_overlap).abs() <= 0.5 && overlap > 0.0) {
                best_overlap = overlap;
                best_row_idx = row.row_idx;
            }
        }
        let best_row = &positioned_rows[best_row_idx];
        let best_page = if best_row
            .pages
            .iter()
            .any(|p| p.page_idx == anchor.anchor_page)
        {
            anchor.anchor_page
        } else {
            best_row
                .pages
                .iter()
                .map(|p| p.page_idx)
                .min()
                .unwrap_or(0)
        };
        (best_row_idx, best_page)
    };

    ComputedLayout {
        scale,
        rows: positioned_rows,
        total_width_px,
        total_height_px,
        overscroll_px,
        scroll_x,
        scroll_y,
        active_row,
        active_page,
    }
}

/// Convert an absolute `(scroll_x, scroll_y)` into the canonical `ScrollAnchor`.
pub fn anchor_from_scroll(
    layout: &ComputedLayout,
    scroll_mode: ScrollMode,
    scroll_x: f32,
    scroll_y: f32,
    viewport_h: f32,
) -> ScrollAnchor {
    if layout.rows.is_empty() {
        return ScrollAnchor::default();
    }

    let row = if scroll_mode == ScrollMode::Paged {
        &layout.rows[0]
    } else {
        // Pick the row whose interval covers `scroll_y`, or the first row whose padded bottom > scroll_y.
        layout
            .rows
            .iter()
            .find(|r| r.doc_y + r.height_px - CONTINUOUS_TOP_PAD_PX * 0.5 > scroll_y)
            .or_else(|| layout.rows.last())
            .unwrap_or(&layout.rows[0])
    };

    let row_origin_y = if scroll_mode == ScrollMode::Continuous {
        (row.doc_y - CONTINUOUS_TOP_PAD_PX).max(0.0)
    } else {
        row.doc_y
    };
    let norm_y = ((scroll_y - row_origin_y) / row.height_px.max(1.0)).clamp(0.0, 1.0);
    let norm_x = ((scroll_x - row.doc_x) / row.width_px.max(1.0)).clamp(0.0, 1.0);

    // Choose anchor_page inside row (lowest page index for deterministic spread anchoring,
    // or best visible page).
    let _ = viewport_h;
    let anchor_page = row
        .pages
        .iter()
        .map(|p| p.page_idx)
        .min()
        .unwrap_or(0);

    ScrollAnchor {
        anchor_page,
        norm_y,
        norm_x,
    }
}

/// Cursor-anchored progressive zoom (`SPEC.md` §8):
/// Project `(cursor_x, cursor_y)` in unclamped document coordinates, apply `new_scale`,
/// keep that exact point pinned under `(cursor_x, cursor_y)`, and clamp last.
#[allow(clippy::too_many_arguments)]
pub fn zoom_around_cursor(
    buffer: &Buffer,
    scroll_mode: ScrollMode,
    old_zoom: ZoomMode,
    new_scale: f32,
    spread: SpreadMode,
    direction: ReadingDirection,
    spread_offset: bool,
    old_anchor: ScrollAnchor,
    viewport_w: f32,
    viewport_h: f32,
    cursor_x: f32,
    cursor_y: f32,
) -> (ZoomMode, ScrollAnchor) {
    let clamped_scale = new_scale.clamp(MIN_ZOOM_SCALE, MAX_ZOOM_SCALE);
    let old_layout = compute_layout(
        buffer,
        scroll_mode,
        old_zoom,
        spread,
        direction,
        spread_offset,
        old_anchor,
        false,
        viewport_w,
        viewport_h,
    );

    if old_layout.rows.is_empty() {
        return (ZoomMode::Manual(clamped_scale), old_anchor);
    }

    let doc_cursor_x = old_layout.scroll_x + cursor_x;
    let doc_cursor_y = old_layout.scroll_y + cursor_y;

    // Locate target row in old layout closest to doc_cursor_y.
    let target_row_pos = old_layout
        .rows
        .iter()
        .min_by(|a, b| {
            let da = distance_to_interval(doc_cursor_y, a.doc_y, a.doc_y + a.height_px);
            let db = distance_to_interval(doc_cursor_y, b.doc_y, b.doc_y + b.height_px);
            da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
        })
        .unwrap_or(&old_layout.rows[0]);

    let rel_rx = (doc_cursor_x - target_row_pos.doc_x) / target_row_pos.width_px.max(1.0);
    let rel_ry = (doc_cursor_y - target_row_pos.doc_y) / target_row_pos.height_px.max(1.0);
    let target_row_idx = target_row_pos.row_idx;
    let target_page = target_row_pos
        .pages
        .iter()
        .map(|p| p.page_idx)
        .min()
        .unwrap_or(0);

    let new_zoom = ZoomMode::Manual(clamped_scale);
    let probe_anchor = ScrollAnchor {
        anchor_page: target_page,
        norm_y: 0.0,
        norm_x: 0.0,
    };
    let new_layout = compute_layout(
        buffer,
        scroll_mode,
        new_zoom,
        spread,
        direction,
        spread_offset,
        probe_anchor,
        false,
        viewport_w,
        viewport_h,
    );

    let new_row = if scroll_mode == ScrollMode::Paged {
        &new_layout.rows[0]
    } else {
        &new_layout.rows[target_row_idx.min(new_layout.rows.len() - 1)]
    };

    let unclamped_sx = new_row.doc_x + rel_rx * new_row.width_px - cursor_x;
    let unclamped_sy = new_row.doc_y + rel_ry * new_row.height_px - cursor_y;

    let max_sx = (new_layout.total_width_px - viewport_w.max(1.0)).max(0.0);
    let max_sy = (new_layout.total_height_px + new_layout.overscroll_px - viewport_h.max(1.0)).max(0.0);

    let final_sx = unclamped_sx.clamp(0.0, max_sx);
    let final_sy = unclamped_sy.clamp(0.0, max_sy);

    let final_anchor = anchor_from_scroll(&new_layout, scroll_mode, final_sx, final_sy, viewport_h);
    (new_zoom, final_anchor)
}

fn distance_to_interval(val: f32, start: f32, end: f32) -> f32 {
    if val < start {
        start - val
    } else if val > end {
        val - end
    } else {
        0.0
    }
}

/// Discretize effective physical raster scale into cacheable ZoomBuckets so
/// progressive zoom reuses buckets cleanly and settles on crisp tiles.
pub fn quantize_zoom_bucket(logical_scale: f32, scale_factor: f32) -> u16 {
    let eff = (logical_scale * scale_factor.clamp(1.0, 3.0)).clamp(0.1, 12.0);
    (eff * 100.0).round().clamp(10.0, 1200.0) as u16
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PaneBoundsRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}
