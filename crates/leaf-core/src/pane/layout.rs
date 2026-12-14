use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::buffer::{Buffer, BufferId, PageSizePt};
use crate::config::{PaneViewSettings, ViewConfig};
use crate::pane::{ReadingDirection, ScrollAnchor, ScrollMode, SpreadMode, ZoomMode};

const LAYOUT_CACHE_CAP: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LayoutMetrics {
    pub page_gap_px: f32,
    pub pane_padding_px: f32,
    pub overscroll_ratio: f32,
    pub min_zoom: f32,
    pub max_zoom: f32,
}

impl Default for LayoutMetrics {
    fn default() -> Self {
        Self {
            page_gap_px: ROW_GAP_PX,
            pane_padding_px: FIT_HORIZONTAL_MARGIN_PX,
            overscroll_ratio: OVERSCROLL_RATIO,
            min_zoom: MIN_ZOOM_SCALE,
            max_zoom: MAX_ZOOM_SCALE,
        }
    }
}

impl From<&ViewConfig> for LayoutMetrics {
    fn from(v: &ViewConfig) -> Self {
        Self {
            page_gap_px: v.page_gap_px,
            pane_padding_px: v.pane_padding_px,
            overscroll_ratio: v.overscroll_ratio,
            min_zoom: v.min_zoom,
            max_zoom: v.max_zoom,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SpreadRowsCacheKey {
    buffer_id: BufferId,
    sizes_version: u64,
    page_count: usize,
    spread: SpreadMode,
    spread_offset: bool,
    direction: ReadingDirection,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LayoutCacheKey {
    buffer_id: BufferId,
    sizes_version: u64,
    page_count: usize,
    scroll_mode: ScrollMode,
    zoom_tag: u8,
    zoom_bits: u32,
    spread: SpreadMode,
    direction: ReadingDirection,
    spread_offset: bool,
    anchor_page: u32,
    norm_x_bits: u32,
    norm_y_bits: u32,
    just_jumped: bool,
    vw_bits: u32,
    vh_bits: u32,
    page_gap_bits: u32,
    pane_pad_bits: u32,
    overscroll_bits: u32,
    min_zoom_bits: u32,
    max_zoom_bits: u32,
}

impl LayoutCacheKey {
    fn new(
        buffer: &Buffer,
        view: &PaneViewSettings,
        anchor: ScrollAnchor,
        just_jumped: bool,
        vw: f32,
        vh: f32,
        metrics: LayoutMetrics,
    ) -> Self {
        let (zoom_tag, zoom_bits) = match view.zoom_mode {
            ZoomMode::FitWidth => (0, 0),
            ZoomMode::FitPage => (1, 0),
            ZoomMode::Manual(s) => (2, s.to_bits()),
        };
        Self {
            buffer_id: buffer.id,
            sizes_version: buffer.sizes_version,
            page_count: buffer.page_sizes.len(),
            scroll_mode: view.scroll_mode,
            zoom_tag,
            zoom_bits,
            spread: view.spread,
            direction: view.direction,
            spread_offset: view.spread_offset,
            anchor_page: anchor.anchor_page,
            norm_x_bits: anchor.norm_x.to_bits(),
            norm_y_bits: anchor.norm_y.to_bits(),
            just_jumped,
            vw_bits: vw.to_bits(),
            vh_bits: vh.to_bits(),
            page_gap_bits: metrics.page_gap_px.to_bits(),
            pane_pad_bits: metrics.pane_padding_px.to_bits(),
            overscroll_bits: metrics.overscroll_ratio.to_bits(),
            min_zoom_bits: metrics.min_zoom.to_bits(),
            max_zoom_bits: metrics.max_zoom.to_bits(),
        }
    }
}

thread_local! {
    static SPREAD_ROWS_CACHE: RefCell<VecDeque<(SpreadRowsCacheKey, Arc<Vec<SpreadRow>>)>> =
        const { RefCell::new(VecDeque::new()) };
    static LAYOUT_CACHE: RefCell<VecDeque<(LayoutCacheKey, Arc<ComputedLayout>)>> =
        const { RefCell::new(VecDeque::new()) };
}

fn cache_get<K: PartialEq + Copy, V: Clone>(
    deque: &mut VecDeque<(K, Arc<V>)>,
    key: K,
) -> Option<Arc<V>> {
    let pos = deque.iter().rposition(|(k, _)| *k == key)?;
    let entry = deque.remove(pos)?;
    let val = Arc::clone(&entry.1);
    deque.push_back(entry);
    Some(val)
}

fn cache_put<K, V>(deque: &mut VecDeque<(K, Arc<V>)>, key: K, val: Arc<V>) {
    if deque.len() >= LAYOUT_CACHE_CAP {
        deque.pop_front();
    }
    deque.push_back((key, val));
}

pub fn build_spread_rows_cached(
    buffer_id: BufferId,
    sizes_version: u64,
    page_sizes: &[PageSizePt],
    spread: SpreadMode,
    spread_offset: bool,
    direction: ReadingDirection,
) -> Arc<Vec<SpreadRow>> {
    let key = SpreadRowsCacheKey {
        buffer_id,
        sizes_version,
        page_count: page_sizes.len(),
        spread,
        spread_offset,
        direction,
    };
    if let Some(hit) = SPREAD_ROWS_CACHE.with(|c| cache_get(&mut c.borrow_mut(), key)) {
        return hit;
    }
    let rows = Arc::new(build_spread_rows(
        page_sizes,
        spread,
        spread_offset,
        direction,
    ));
    SPREAD_ROWS_CACHE.with(|c| cache_put(&mut c.borrow_mut(), key, Arc::clone(&rows)));
    rows
}

pub const ROW_GAP_PX: f32 = 12.0;
pub const CONTINUOUS_TOP_PAD_PX: f32 = 16.0;
pub const OVERSCROLL_RATIO: f32 = 0.35;
pub const MIN_ZOOM_SCALE: f32 = 0.10;
pub const MAX_ZOOM_SCALE: f32 = 8.00;
const FIT_HORIZONTAL_MARGIN_PX: f32 = 24.0;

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
        self.slots.iter().map(|s| s.page_idx).min().unwrap_or(0)
    }

    pub fn max_page(&self) -> u32 {
        self.slots.iter().map(|s| s.page_idx).max().unwrap_or(0)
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
    resolve_scale_with_metrics(
        rows,
        anchor_row,
        scroll_mode,
        zoom_mode,
        viewport_w,
        viewport_h,
        LayoutMetrics::default(),
    )
}

pub fn resolve_scale_with_metrics(
    rows: &[SpreadRow],
    anchor_row: usize,
    scroll_mode: ScrollMode,
    zoom_mode: ZoomMode,
    viewport_w: f32,
    viewport_h: f32,
    metrics: LayoutMetrics,
) -> f32 {
    let vw = (viewport_w - metrics.pane_padding_px).max(40.0);
    let vh = (viewport_h - metrics.pane_padding_px).max(40.0);

    let row = rows.get(anchor_row).or_else(|| rows.first());
    let Some(row) = row else {
        return 1.0;
    };

    let raw = match zoom_mode {
        ZoomMode::Manual(s) => s,
        ZoomMode::FitWidth => {
            let ref_w = match scroll_mode {
                ScrollMode::Paged => row.width_pt,
                ScrollMode::Continuous => {
                    rows.iter().map(|r| r.width_pt).fold(row.width_pt, f32::max)
                }
            };
            vw / ref_w.max(1.0)
        }
        ZoomMode::FitPage => {
            let sx = vw / row.width_pt.max(1.0);
            let sy = vh / row.height_pt.max(1.0);
            sx.min(sy)
        }
    };

    raw.clamp(metrics.min_zoom, metrics.max_zoom)
}

pub fn row_index_for_page(rows: &[SpreadRow], page_idx: u32) -> usize {
    // Out-of-range pages (e.g. a stale anchor after a reload shrinks the
    // book) fall back to the last row, not the first. Empty input keeps
    // the previous `0` (handled by callers' empty guards / saturating_sub).
    rows.iter()
        .position(|r| r.contains_page(page_idx))
        .unwrap_or_else(|| rows.len().saturating_sub(1))
}

/// Pick the active page inside a row by largest visible vertical slice
/// (`doc_y..doc_y+height` ∩ `scroll_y..scroll_y+viewport_h`).
/// Ties within 0.5px favour `anchor_page` when present in the row;
/// remaining exact ties keep the smallest page index (previous fallback).
fn pick_active_page(
    pages: &[PositionedPage],
    scroll_y: f32,
    viewport_h: f32,
    anchor_page: u32,
) -> u32 {
    fn overlap(page: &PositionedPage, scroll_y: f32, viewport_h: f32) -> f32 {
        let top = page.doc_y.max(scroll_y);
        let bottom = (page.doc_y + page.height_px).min(scroll_y + viewport_h);
        (bottom - top).max(0.0)
    }

    let Some(mut best) = pages.first() else {
        return 0;
    };
    let mut best_overlap = overlap(best, scroll_y, viewport_h);
    for page in &pages[1..] {
        let page_overlap = overlap(page, scroll_y, viewport_h);
        if page_overlap > best_overlap
            || (page_overlap == best_overlap && page.page_idx < best.page_idx)
        {
            best = page;
            best_overlap = page_overlap;
        }
    }

    if let Some(anchor) = pages.iter().find(|p| p.page_idx == anchor_page)
        && best_overlap - overlap(anchor, scroll_y, viewport_h) <= 0.5
    {
        return anchor_page;
    }
    best.page_idx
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
) -> Arc<ComputedLayout> {
    let view = PaneViewSettings {
        scroll_mode,
        zoom_mode,
        spread,
        direction,
        spread_offset,
        shader: crate::pane::ShaderMode::None,
        smooth_scroll: false,
        scroll_step_px: 64.0,
    };
    compute_layout_with_metrics(
        buffer,
        &view,
        anchor,
        just_jumped,
        viewport_w,
        viewport_h,
        LayoutMetrics::default(),
    )
}

pub fn compute_layout_with_metrics(
    buffer: &Buffer,
    view: &PaneViewSettings,
    anchor: ScrollAnchor,
    just_jumped: bool,
    viewport_w: f32,
    viewport_h: f32,
    metrics: LayoutMetrics,
) -> Arc<ComputedLayout> {
    let vw = viewport_w.max(1.0);
    let vh = viewport_h.max(1.0);
    let key = LayoutCacheKey::new(buffer, view, anchor, just_jumped, vw, vh, metrics);
    if let Some(hit) = LAYOUT_CACHE.with(|c| cache_get(&mut c.borrow_mut(), key)) {
        return hit;
    }

    let computed = compute_layout_uncached(buffer, view, anchor, just_jumped, vw, vh, metrics);
    let arc = Arc::new(computed);
    LAYOUT_CACHE.with(|c| cache_put(&mut c.borrow_mut(), key, Arc::clone(&arc)));
    arc
}

fn compute_layout_uncached(
    buffer: &Buffer,
    view: &PaneViewSettings,
    anchor: ScrollAnchor,
    just_jumped: bool,
    vw: f32,
    vh: f32,
    metrics: LayoutMetrics,
) -> ComputedLayout {
    let scroll_mode = view.scroll_mode;
    let zoom_mode = view.zoom_mode;
    let spread = view.spread;
    let direction = view.direction;
    let spread_offset = view.spread_offset;

    let rows = build_spread_rows_cached(
        buffer.id,
        buffer.sizes_version,
        &buffer.page_sizes,
        spread,
        spread_offset,
        direction,
    );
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
    let scale = resolve_scale_with_metrics(
        &rows,
        anchor_row_idx,
        scroll_mode,
        zoom_mode,
        vw,
        vh,
        metrics,
    );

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

            // Single centre basis for every row (B-L2): when some row is
            // wider than the viewport all rows centre on the total width,
            // when none is, total == vw so this is viewport-centring.
            let basis = total_width_px.max(vw);
            let mut cursor_y = CONTINUOUS_TOP_PAD_PX;
            for row in rows.iter() {
                let rw = row.width_pt * scale;
                let rh = row.height_pt * scale;
                let rx = (basis - rw) * 0.5;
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

                cursor_y += rh + metrics.page_gap_px;
            }
            total_height_px = (cursor_y - metrics.page_gap_px + CONTINUOUS_TOP_PAD_PX).max(1.0);
            overscroll_px = vh * metrics.overscroll_ratio;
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
    // Base the pan decision on total content width, not the anchor row's
    // width (B-L1): a narrow anchor row in a book with wider rows still
    // has a valid horizontal pan. Paged is unaffected: its
    // total_width_px is `rw.max(vw)`, so `total <= vw` iff `rw <= vw`.
    let raw_scroll_x = if total_width_px <= vw {
        0.0
    } else {
        anchor_row_pos.doc_x + anchor.norm_x * anchor_row_pos.width_px
    };
    let scroll_x = raw_scroll_x.clamp(0.0, max_scroll_x);

    // Determine active_row & active_page by largest visible vertical slice.
    let (active_row, active_page) = if scroll_mode == ScrollMode::Paged {
        let page = pick_active_page(&anchor_row_pos.pages, scroll_y, vh, anchor.anchor_page);
        (anchor_row_idx, page)
    } else {
        let mut best_row_idx = anchor_row_idx;
        let mut best_overlap = -1.0f32;
        for row in &positioned_rows {
            let top = row.doc_y.max(scroll_y);
            let bottom = (row.doc_y + row.height_px).min(scroll_y + vh);
            let overlap = (bottom - top).max(0.0);
            let tie_break = just_jumped && row.row_idx == anchor_row_idx;
            if overlap > best_overlap + 0.5
                || (tie_break && (overlap - best_overlap).abs() <= 0.5 && overlap > 0.0)
            {
                best_overlap = overlap;
                best_row_idx = row.row_idx;
            }
        }
        let best_row = &positioned_rows[best_row_idx];
        let best_page = pick_active_page(&best_row.pages, scroll_y, vh, anchor.anchor_page);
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
    let anchor_page = row.pages.iter().map(|p| p.page_idx).min().unwrap_or(0);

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
    let old_view = PaneViewSettings {
        scroll_mode,
        zoom_mode: old_zoom,
        spread,
        direction,
        spread_offset,
        shader: crate::pane::ShaderMode::None,
        smooth_scroll: false,
        scroll_step_px: 64.0,
    };
    zoom_around_cursor_with_metrics(
        buffer,
        &old_view,
        new_scale,
        old_anchor,
        (viewport_w, viewport_h),
        (cursor_x, cursor_y),
        LayoutMetrics::default(),
    )
}

pub fn zoom_around_cursor_with_metrics(
    buffer: &Buffer,
    old_view: &PaneViewSettings,
    new_scale: f32,
    old_anchor: ScrollAnchor,
    viewport: (f32, f32),
    cursor_pos: (f32, f32),
    metrics: LayoutMetrics,
) -> (ZoomMode, ScrollAnchor) {
    let (viewport_w, viewport_h) = viewport;
    let (cursor_x, cursor_y) = cursor_pos;
    let clamped_scale = new_scale.clamp(metrics.min_zoom, metrics.max_zoom);
    let old_layout = compute_layout_with_metrics(
        buffer, old_view, old_anchor, false, viewport_w, viewport_h, metrics,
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
    let mut new_view = *old_view;
    new_view.zoom_mode = new_zoom;
    let probe_anchor = ScrollAnchor {
        anchor_page: target_page,
        norm_y: 0.0,
        norm_x: 0.0,
    };
    let new_layout = compute_layout_with_metrics(
        buffer,
        &new_view,
        probe_anchor,
        false,
        viewport_w,
        viewport_h,
        metrics,
    );

    let new_row = if old_view.scroll_mode == ScrollMode::Paged {
        &new_layout.rows[0]
    } else {
        &new_layout.rows[target_row_idx.min(new_layout.rows.len() - 1)]
    };

    let unclamped_sx = new_row.doc_x + rel_rx * new_row.width_px - cursor_x;
    let unclamped_sy = new_row.doc_y + rel_ry * new_row.height_px - cursor_y;

    let max_sx = (new_layout.total_width_px - viewport_w.max(1.0)).max(0.0);
    let max_sy =
        (new_layout.total_height_px + new_layout.overscroll_px - viewport_h.max(1.0)).max(0.0);

    let final_sx = unclamped_sx.clamp(0.0, max_sx);
    let final_sy = unclamped_sy.clamp(0.0, max_sy);

    let final_anchor = anchor_from_scroll(
        &new_layout,
        old_view.scroll_mode,
        final_sx,
        final_sy,
        viewport_h,
    );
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

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::buffer::{BufferId, DocFormat, ReloadEpoch};

    fn buffer_with_sizes(sizes: &[(f32, f32)]) -> Buffer {
        let mut slots: slotmap::SlotMap<BufferId, ()> = slotmap::SlotMap::with_key();
        let id = slots.insert(());
        Buffer {
            id,
            path: PathBuf::new(),
            format: DocFormat::Pdf,
            title: String::new(),
            reload_epoch: ReloadEpoch::default(),
            sizes_version: crate::buffer::next_sizes_version(),
            page_sizes: sizes
                .iter()
                .map(|&(width, height)| PageSizePt {
                    width,
                    height,
                    measured: true,
                })
                .collect(),
            page_labels: Vec::new(),
            toc: Vec::new(),
            cbz_remap: None,
        }
    }

    fn positioned(page_idx: u32, doc_y: f32, height_px: f32) -> PositionedPage {
        PositionedPage {
            page_idx,
            row_idx: 0,
            doc_x: 0.0,
            doc_y,
            width_px: 100.0,
            height_px,
        }
    }

    #[test]
    fn pick_active_page_uses_largest_slice_and_anchor_on_tie() {
        // Viewport 0..120: page 0 slice 100, page 1 slice 70.
        let pages = vec![positioned(0, 0.0, 100.0), positioned(1, 50.0, 100.0)];
        assert_eq!(pick_active_page(&pages, 0.0, 120.0, 1), 0);

        // Equal slices: anchor wins the 0.5px tie.
        let pages = vec![positioned(0, 20.0, 80.0), positioned(1, 20.0, 80.0)];
        assert_eq!(pick_active_page(&pages, 0.0, 120.0, 1), 1);
        // No anchor in row: smallest page index on an exact tie.
        assert_eq!(pick_active_page(&pages, 0.0, 120.0, 9), 0);
        assert_eq!(pick_active_page(&[], 0.0, 120.0, 9), 0);
    }

    #[test]
    fn row_index_for_page_out_of_range_falls_back_to_last_row() {
        let rows = build_spread_rows(
            &[
                PageSizePt {
                    width: 100.0,
                    height: 100.0,
                    measured: true,
                },
                PageSizePt {
                    width: 100.0,
                    height: 100.0,
                    measured: true,
                },
                PageSizePt {
                    width: 100.0,
                    height: 100.0,
                    measured: true,
                },
            ],
            SpreadMode::Single,
            false,
            ReadingDirection::Ltr,
        );
        assert_eq!(row_index_for_page(&rows, 1), 1);
        assert_eq!(row_index_for_page(&rows, 99), 2);
        assert_eq!(row_index_for_page(&[], 99), 0);
    }

    #[test]
    fn continuous_narrow_anchor_row_keeps_pan_and_centres_on_total_width() {
        // Viewport 400 wide; a wide row makes total width 800.
        let buf = buffer_with_sizes(&[(800.0, 100.0), (200.0, 100.0)]);
        let layout = compute_layout(
            &buf,
            ScrollMode::Continuous,
            ZoomMode::Manual(1.0),
            SpreadMode::Single,
            ReadingDirection::Ltr,
            false,
            ScrollAnchor {
                anchor_page: 1,
                norm_y: 0.0,
                norm_x: 0.0,
            },
            false,
            400.0,
            600.0,
        );
        // B-L2: narrow row centred on total width basis: (800-200)/2.
        assert_eq!(layout.rows[1].doc_x, 300.0);
        // B-L1: narrow anchor row still pans (was snapped to 0).
        assert_eq!(layout.scroll_x, 300.0);

        // Total width within viewport: no pan at all.
        let buf = buffer_with_sizes(&[(200.0, 100.0)]);
        let layout = compute_layout(
            &buf,
            ScrollMode::Continuous,
            ZoomMode::Manual(1.0),
            SpreadMode::Single,
            ReadingDirection::Ltr,
            false,
            ScrollAnchor {
                anchor_page: 0,
                norm_y: 0.0,
                norm_x: 1.0,
            },
            false,
            400.0,
            600.0,
        );
        assert_eq!(layout.scroll_x, 0.0);
    }

    #[test]
    fn active_page_is_largest_per_page_slice_in_both_modes() {
        // Dual pair: tall page 0 (200) beside short page 1 (100, centred).
        let buf = buffer_with_sizes(&[(100.0, 200.0), (100.0, 100.0)]);
        for scroll_mode in [ScrollMode::Continuous, ScrollMode::Paged] {
            let layout = compute_layout(
                &buf,
                scroll_mode,
                ZoomMode::Manual(1.0),
                SpreadMode::Dual,
                ReadingDirection::Ltr,
                false,
                ScrollAnchor {
                    anchor_page: 1,
                    norm_y: 0.0,
                    norm_x: 0.0,
                },
                false,
                400.0,
                600.0,
            );
            assert_eq!(layout.active_page, 0, "{scroll_mode:?}");
        }

        // Equal partners: anchor wins the tie in both modes.
        let buf = buffer_with_sizes(&[(100.0, 100.0), (100.0, 100.0)]);
        for scroll_mode in [ScrollMode::Continuous, ScrollMode::Paged] {
            let layout = compute_layout(
                &buf,
                scroll_mode,
                ZoomMode::Manual(1.0),
                SpreadMode::Dual,
                ReadingDirection::Ltr,
                false,
                ScrollAnchor {
                    anchor_page: 1,
                    norm_y: 0.0,
                    norm_x: 0.0,
                },
                false,
                400.0,
                600.0,
            );
            assert_eq!(layout.active_page, 1, "{scroll_mode:?}");
        }
    }
}
