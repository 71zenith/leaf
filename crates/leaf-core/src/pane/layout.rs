use std::cell::RefCell;
use std::sync::Arc;

use crate::buffer::backend::normalized_clamped;
use crate::buffer::{Buffer, BufferId, PageSizePt};
use crate::config::PaneViewSettings;
use crate::pane::{Pane, ReadingDirection, ScrollAnchor, ScrollMode, SpreadMode, ZoomMode};
use crate::render::LruCache;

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct SpreadRowsCacheKey {
    buffer_id: BufferId,
    sizes_version: u64,
    page_count: usize,
    spread: SpreadMode,
    spread_offset: bool,
    direction: ReadingDirection,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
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
        viewport_w: f32,
        viewport_h: f32,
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
            vw_bits: viewport_w.to_bits(),
            vh_bits: viewport_h.to_bits(),
            page_gap_bits: metrics.page_gap_px.to_bits(),
            pane_pad_bits: metrics.pane_padding_px.to_bits(),
            overscroll_bits: metrics.overscroll_ratio.to_bits(),
            min_zoom_bits: metrics.min_zoom.to_bits(),
            max_zoom_bits: metrics.max_zoom.to_bits(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct ContinuousGeomKey {
    buffer_id: BufferId,
    sizes_version: u64,
    page_count: usize,
    zoom_tag: u8,
    zoom_bits: u32,
    spread: SpreadMode,
    direction: ReadingDirection,
    spread_offset: bool,
    vw_bits: u32,
    vh_bits: u32,
    page_gap_bits: u32,
    pane_pad_bits: u32,
    overscroll_bits: u32,
    min_zoom_bits: u32,
    max_zoom_bits: u32,
}

#[derive(Debug, Clone)]
struct ContinuousGeom {
    scale: f32,
    rows: Arc<Vec<PositionedRow>>,
    total_width_px: f32,
    total_height_px: f32,
    overscroll_px: f32,
}

thread_local! {
    static SPREAD_ROWS_CACHE: RefCell<LruCache<SpreadRowsCacheKey, Arc<Vec<SpreadRow>>>> =
        RefCell::new(LruCache::new(LAYOUT_CACHE_CAP));
    static CONTINUOUS_GEOM_CACHE: RefCell<LruCache<ContinuousGeomKey, Arc<ContinuousGeom>>> =
        RefCell::new(LruCache::new(LAYOUT_CACHE_CAP));
    static LAYOUT_CACHE: RefCell<LruCache<LayoutCacheKey, Arc<ComputedLayout>>> =
        RefCell::new(LruCache::new(LAYOUT_CACHE_CAP));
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
    if let Some(hit) = SPREAD_ROWS_CACHE.with(|c| c.borrow_mut().get(&key).cloned()) {
        return hit;
    }
    let rows = Arc::new(build_spread_rows(
        page_sizes,
        spread,
        spread_offset,
        direction,
    ));
    SPREAD_ROWS_CACHE.with(|c| c.borrow_mut().insert(key, Arc::clone(&rows)));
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
    fn contains_page(&self, page_idx: u32) -> bool {
        self.slots.iter().any(|s| s.page_idx == page_idx)
    }

    pub fn min_page(&self) -> u32 {
        self.slots.iter().map(|s| s.page_idx).min().unwrap_or(0)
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
    pub rows: Arc<Vec<PositionedRow>>,
    pub total_width_px: f32,
    pub total_height_px: f32,
    pub overscroll_px: f32,
    /// The viewport this layout was computed for, so scroll limits are
    /// readable without the caller carrying them around separately.
    pub viewport_w: f32,
    pub viewport_h: f32,
    pub scroll_x: f32,
    pub scroll_y: f32,
    pub active_row: usize,
    pub active_page: u32,
}

/// Compute effective scale from `ZoomMode` against the active spread row (or max row width)
/// following `zathura/adjustment.c`.
fn resolve_scale_with_metrics(
    rows: &[SpreadRow],
    anchor_row: usize,
    scroll_mode: ScrollMode,
    zoom_mode: ZoomMode,
    viewport_w: f32,
    viewport_h: f32,
    metrics: LayoutMetrics,
) -> f32 {
    let viewport_w = (viewport_w - metrics.pane_padding_px).max(40.0);
    let viewport_h = (viewport_h - metrics.pane_padding_px).max(40.0);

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
            viewport_w / ref_w.max(1.0)
        }
        ZoomMode::FitPage => {
            let scale_x = viewport_w / row.width_pt.max(1.0);
            let scale_y = viewport_h / row.height_pt.max(1.0);
            scale_x.min(scale_y)
        }
    };

    raw.clamp(metrics.min_zoom, metrics.max_zoom)
}

pub fn row_index_for_page(rows: &[SpreadRow], page_idx: u32) -> usize {
    // Rows are built in strictly increasing `min_page()` order; binary-search
    // instead of scanning linearly on large documents. Out-of-range pages
    // (e.g. a stale anchor after a reload shrinks the book) fall back to the
    // last row, not the first.
    let idx = rows.partition_point(|r| r.min_page() <= page_idx);
    if let Some(cand) = idx.checked_sub(1)
        && rows[cand].contains_page(page_idx)
    {
        return cand;
    }
    rows.len().saturating_sub(1)
}

/// Pick the active page inside a row by largest visible vertical slice
/// (`doc_y..doc_y+height` ∩ `scroll_y..scroll_y+viewport_h`).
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

/// Maximum `(scroll_x, scroll_y)` for the given content/viewport extents.
fn scroll_limits(
    total_width_px: f32,
    total_height_px: f32,
    overscroll_px: f32,
    viewport_w: f32,
    viewport_h: f32,
) -> (f32, f32) {
    (
        (total_width_px - viewport_w).max(0.0),
        (total_height_px + overscroll_px - viewport_h).max(0.0),
    )
}

impl ComputedLayout {
    /// Maximum scroll offsets. Callers used to re-derive this from the
    /// totals and their own copy of the viewport.
    pub fn scroll_limits(&self) -> (f32, f32) {
        scroll_limits(
            self.total_width_px,
            self.total_height_px,
            self.overscroll_px,
            self.viewport_w,
            self.viewport_h,
        )
    }

    /// Slice of rows intersecting the vertical document band `[top, bottom]`
    /// in O(log N) via `partition_point` (rows are ordered by `doc_y`).
    pub fn visible_rows_in_band(&self, top: f32, bottom: f32) -> &[PositionedRow] {
        let start = self
            .rows
            .partition_point(|row| row.doc_y + row.height_px < top);
        let end = start + self.rows[start..].partition_point(|row| row.doc_y <= bottom);
        &self.rows[start..end]
    }

    /// Page under document coordinates `(doc_x, doc_y)`, found in O(log N).
    pub fn page_at_doc_point(&self, doc_x: f32, doc_y: f32) -> Option<&PositionedPage> {
        for row in self.visible_rows_in_band(doc_y, doc_y) {
            for p in &row.pages {
                if doc_x >= p.doc_x
                    && doc_x <= p.doc_x + p.width_px
                    && doc_y >= p.doc_y
                    && doc_y <= p.doc_y + p.height_px
                {
                    return Some(p);
                }
            }
        }
        None
    }

    /// Locate a positioned page by index in O(log N) (rows are ordered by min page).
    pub fn find_page(&self, page_idx: u32) -> Option<&PositionedPage> {
        let idx = self
            .rows
            .partition_point(|r| r.pages.iter().map(|p| p.page_idx).min().unwrap_or(0) <= page_idx);
        let row = self.rows.get(idx.checked_sub(1)?)?;
        row.pages.iter().find(|p| p.page_idx == page_idx)
    }

    /// Page indices of every row intersecting the viewport, in row
    /// order (duplicates possible when a page spans rows — callers
    /// only test membership).
    pub fn visible_page_indices(&self) -> Vec<u32> {
        let top = self.scroll_y;
        let bottom = top + self.viewport_h;
        self.visible_rows_in_band(top, bottom)
            .iter()
            .flat_map(|row| row.pages.iter().map(|page| page.page_idx))
            .collect()
    }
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
    let viewport_w = viewport_w.max(1.0);
    let viewport_h = viewport_h.max(1.0);
    let key = LayoutCacheKey::new(
        buffer,
        view,
        anchor,
        just_jumped,
        viewport_w,
        viewport_h,
        metrics,
    );
    if let Some(hit) = LAYOUT_CACHE.with(|c| c.borrow_mut().get(&key).cloned()) {
        return hit;
    }

    let computed = compute_layout_uncached(
        buffer,
        view,
        anchor,
        just_jumped,
        viewport_w,
        viewport_h,
        metrics,
    );
    let arc = Arc::new(computed);
    LAYOUT_CACHE.with(|c| c.borrow_mut().insert(key, Arc::clone(&arc)));
    arc
}

fn compute_layout_uncached(
    buffer: &Buffer,
    view: &PaneViewSettings,
    anchor: ScrollAnchor,
    just_jumped: bool,
    viewport_w: f32,
    viewport_h: f32,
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
            rows: Arc::new(Vec::new()),
            total_width_px: viewport_w,
            total_height_px: viewport_h,
            overscroll_px: 0.0,
            viewport_w,
            viewport_h,
            scroll_x: 0.0,
            scroll_y: 0.0,
            active_row: 0,
            active_page: 0,
        };
    }

    let anchor_row_idx = row_index_for_page(&rows, anchor.anchor_page);
    let (scale, positioned_rows, total_width_px, total_height_px, overscroll_px) = match scroll_mode
    {
        ScrollMode::Continuous => {
            // In continuous mode, FitWidth and Manual produce identical geometry
            // regardless of scroll anchor; reuse cached positioned rows across scroll frames.
            let anchor_independent = matches!(zoom_mode, ZoomMode::FitWidth | ZoomMode::Manual(_));
            let geom_key = anchor_independent.then(|| {
                let (zoom_tag, zoom_bits) = match zoom_mode {
                    ZoomMode::FitWidth => (0, 0),
                    ZoomMode::FitPage => (1, 0),
                    ZoomMode::Manual(s) => (2, s.to_bits()),
                };
                ContinuousGeomKey {
                    buffer_id: buffer.id,
                    sizes_version: buffer.sizes_version,
                    page_count: buffer.page_sizes.len(),
                    zoom_tag,
                    zoom_bits,
                    spread,
                    direction,
                    spread_offset,
                    vw_bits: viewport_w.to_bits(),
                    vh_bits: viewport_h.to_bits(),
                    page_gap_bits: metrics.page_gap_px.to_bits(),
                    pane_pad_bits: metrics.pane_padding_px.to_bits(),
                    overscroll_bits: metrics.overscroll_ratio.to_bits(),
                    min_zoom_bits: metrics.min_zoom.to_bits(),
                    max_zoom_bits: metrics.max_zoom.to_bits(),
                }
            });
            let cached_geom = geom_key
                .and_then(|k| CONTINUOUS_GEOM_CACHE.with(|c| c.borrow_mut().get(&k).cloned()));
            let geom = if let Some(hit) = cached_geom {
                hit
            } else {
                let scale = resolve_scale_with_metrics(
                    &rows,
                    anchor_row_idx,
                    scroll_mode,
                    zoom_mode,
                    viewport_w,
                    viewport_h,
                    metrics,
                );
                let max_row_w_px = rows
                    .iter()
                    .map(|r| r.width_pt * scale)
                    .fold(0.0f32, f32::max);
                let total_width_px = max_row_w_px.max(viewport_w);

                // Single centre basis for every row : when some row is
                // wider than the viewport all rows centre on the total width,
                // when none is, total == viewport_w so this is viewport-centring.
                let basis = total_width_px.max(viewport_w);
                let mut cursor_y = CONTINUOUS_TOP_PAD_PX;
                let mut built_rows = Vec::with_capacity(rows.len());
                for row in rows.iter() {
                    let row_width = row.width_pt * scale;
                    let row_height = row.height_pt * scale;
                    let row_x = (basis - row_width) * 0.5;
                    let pages = row
                        .slots
                        .iter()
                        .map(|slot| PositionedPage {
                            page_idx: slot.page_idx,
                            row_idx: row.row_idx,
                            doc_x: row_x + slot.x_pt * scale,
                            doc_y: cursor_y + slot.y_pt * scale,
                            width_px: slot.size_pt.width * scale,
                            height_px: slot.size_pt.height * scale,
                        })
                        .collect();

                    built_rows.push(PositionedRow {
                        row_idx: row.row_idx,
                        doc_x: row_x,
                        doc_y: cursor_y,
                        width_px: row_width,
                        height_px: row_height,
                        pages,
                    });

                    cursor_y += row_height + metrics.page_gap_px;
                }
                let total_height_px =
                    (cursor_y - metrics.page_gap_px + CONTINUOUS_TOP_PAD_PX).max(1.0);
                let overscroll_px = viewport_h * metrics.overscroll_ratio;
                let arc = Arc::new(ContinuousGeom {
                    scale,
                    rows: Arc::new(built_rows),
                    total_width_px,
                    total_height_px,
                    overscroll_px,
                });
                if let Some(k) = geom_key {
                    CONTINUOUS_GEOM_CACHE.with(|c| c.borrow_mut().insert(k, Arc::clone(&arc)));
                }
                arc
            };
            (
                geom.scale,
                Arc::clone(&geom.rows),
                geom.total_width_px,
                geom.total_height_px,
                geom.overscroll_px,
            )
        }
        ScrollMode::Paged => {
            let scale = resolve_scale_with_metrics(
                &rows,
                anchor_row_idx,
                scroll_mode,
                zoom_mode,
                viewport_w,
                viewport_h,
                metrics,
            );
            let row = &rows[anchor_row_idx];
            let row_width = row.width_pt * scale;
            let row_height = row.height_pt * scale;
            let total_width_px = row_width.max(viewport_w);
            let total_height_px = row_height.max(viewport_h);

            let row_x = if row_width < viewport_w {
                (viewport_w - row_width) * 0.5
            } else {
                0.0
            };
            let row_y = if row_height < viewport_h {
                (viewport_h - row_height) * 0.5
            } else {
                0.0
            };

            let pages = row
                .slots
                .iter()
                .map(|slot| PositionedPage {
                    page_idx: slot.page_idx,
                    row_idx: row.row_idx,
                    doc_x: row_x + slot.x_pt * scale,
                    doc_y: row_y + slot.y_pt * scale,
                    width_px: slot.size_pt.width * scale,
                    height_px: slot.size_pt.height * scale,
                })
                .collect();

            (
                scale,
                Arc::new(vec![PositionedRow {
                    row_idx: row.row_idx,
                    doc_x: row_x,
                    doc_y: row_y,
                    width_px: row_width,
                    height_px: row_height,
                    pages,
                }]),
                total_width_px,
                total_height_px,
                0.0,
            )
        }
    };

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
            if anchor_row_pos.height_px <= viewport_h {
                0.0
            } else {
                anchor_row_pos.doc_y + anchor.norm_y * anchor_row_pos.height_px
            }
        }
    };
    let (max_scroll_x, max_scroll_y) = scroll_limits(
        total_width_px,
        total_height_px,
        overscroll_px,
        viewport_w,
        viewport_h,
    );
    let scroll_y = raw_scroll_y.clamp(0.0, max_scroll_y);

    // Base the pan decision on total content width, not the anchor row's
    // width: a narrow anchor row in a book with wider rows still pans.
    let raw_scroll_x = if total_width_px <= viewport_w {
        0.0
    } else {
        anchor_row_pos.doc_x + anchor.norm_x * anchor_row_pos.width_px
    };
    let scroll_x = raw_scroll_x.clamp(0.0, max_scroll_x);

    // Determine active_row & active_page by largest visible vertical slice.
    let (active_row, active_page) = if scroll_mode == ScrollMode::Paged {
        let page = pick_active_page(
            &anchor_row_pos.pages,
            scroll_y,
            viewport_h,
            anchor.anchor_page,
        );
        (anchor_row_idx, page)
    } else {
        let mut best_row_idx = anchor_row_idx;
        let mut best_overlap = -1.0f32;
        let view_bottom = scroll_y + viewport_h;
        let start = positioned_rows.partition_point(|r| r.doc_y + r.height_px < scroll_y);
        for row in &positioned_rows[start..] {
            if row.doc_y > view_bottom {
                break;
            }
            let top = row.doc_y.max(scroll_y);
            let bottom = (row.doc_y + row.height_px).min(view_bottom);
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
        let best_page = pick_active_page(&best_row.pages, scroll_y, viewport_h, anchor.anchor_page);
        (best_row_idx, best_page)
    };

    ComputedLayout {
        scale,
        rows: positioned_rows,
        total_width_px,
        total_height_px,
        overscroll_px,
        viewport_w,
        viewport_h,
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
) -> ScrollAnchor {
    if layout.rows.is_empty() {
        return ScrollAnchor::default();
    }

    let row = if scroll_mode == ScrollMode::Paged {
        &layout.rows[0]
    } else {
        // Pick the row whose interval covers `scroll_y`, or the first row whose padded bottom > scroll_y.
        let idx = layout.rows.partition_point(|candidate| {
            candidate.doc_y + candidate.height_px - CONTINUOUS_TOP_PAD_PX * 0.5 <= scroll_y
        });
        layout
            .rows
            .get(idx)
            .or_else(|| layout.rows.last())
            .unwrap_or(&layout.rows[0])
    };

    let row_origin_y = if scroll_mode == ScrollMode::Continuous {
        (row.doc_y - CONTINUOUS_TOP_PAD_PX).max(0.0)
    } else {
        row.doc_y
    };
    let norm_y = normalized_clamped(scroll_y, row_origin_y, row.height_px);
    let norm_x = normalized_clamped(scroll_x, row.doc_x, row.width_px);

    // Lowest page index in the row, for deterministic spread anchoring.
    let anchor_page = row.pages.iter().map(|p| p.page_idx).min().unwrap_or(0);

    ScrollAnchor {
        anchor_page,
        norm_y,
        norm_x,
    }
}

/// Cursor-anchored progressive zoom (keeps the page point under the
/// cursor stationary while zooming):
/// Project `(cursor_x, cursor_y)` in unclamped document coordinates, apply `new_scale`,
/// keep that exact point pinned under `(cursor_x, cursor_y)`, and clamp last.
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

    // Locate target row in old layout closest to doc_cursor_y in O(log N).
    let idx = old_layout
        .rows
        .partition_point(|r| r.doc_y + r.height_px < doc_cursor_y);
    let target_row_pos = [idx.checked_sub(1), Some(idx)]
        .into_iter()
        .flatten()
        .filter_map(|i| old_layout.rows.get(i))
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

    if new_layout.rows.is_empty() {
        return (ZoomMode::Manual(clamped_scale), old_anchor);
    }

    let new_row = if old_view.scroll_mode == ScrollMode::Paged {
        &new_layout.rows[0]
    } else {
        &new_layout.rows[target_row_idx.min(new_layout.rows.len() - 1)]
    };

    let unclamped_sx = new_row.doc_x + rel_rx * new_row.width_px - cursor_x;
    let unclamped_sy = new_row.doc_y + rel_ry * new_row.height_px - cursor_y;

    let (max_sx, max_sy) = scroll_limits(
        new_layout.total_width_px,
        new_layout.total_height_px,
        new_layout.overscroll_px,
        viewport_w.max(1.0),
        viewport_h.max(1.0),
    );

    let final_sx = unclamped_sx.clamp(0.0, max_sx);
    let final_sy = unclamped_sy.clamp(0.0, max_sy);

    let final_anchor = anchor_from_scroll(&new_layout, old_view.scroll_mode, final_sx, final_sy);
    (new_zoom, final_anchor)
}

fn distance_to_interval(value: f32, start: f32, end: f32) -> f32 {
    if value < start {
        start - value
    } else if value > end {
        value - end
    } else {
        0.0
    }
}

/// Effective device-pixel scale: logical zoom times the display scale
/// factor (clamped to HiDPI range). Shared by zoom buckets and raster sizing.
pub(crate) fn effective_raster_scale(logical_scale: f32, scale_factor: f32) -> f32 {
    logical_scale * scale_factor.clamp(1.0, 3.0)
}

/// Discretize effective physical raster scale into cacheable ZoomBuckets so
/// progressive zoom reuses buckets cleanly and settles on crisp tiles.
pub fn quantize_zoom_bucket(logical_scale: f32, scale_factor: f32) -> u16 {
    let effective_scale = effective_raster_scale(logical_scale, scale_factor).clamp(0.1, 12.0);
    (effective_scale * 100.0).round().clamp(10.0, 1200.0) as u16
}

/// Display scroll including the transient smooth-scroll offset
/// (clamped to the scrollable range). Hit-testing must use this,
/// not the raw layout scroll, or clicks land on the wrong
/// char/link mid-animation.
pub fn effective_display_scroll(
    pane: &Pane,
    layout: &ComputedLayout,
    viewport_w: f32,
    viewport_h: f32,
) -> (f32, f32) {
    let (max_sx, max_sy) = scroll_limits(
        layout.total_width_px,
        layout.total_height_px,
        layout.overscroll_px,
        viewport_w,
        viewport_h,
    );
    (
        (layout.scroll_x + pane.smooth_offset_x).clamp(0.0, max_sx),
        (layout.scroll_y + pane.smooth_offset_y).clamp(0.0, max_sy),
    )
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    /// Test-only copy of the former production wrapper (deleted
    /// with the `_with_metrics` migration); defaults match production.
    #[allow(clippy::too_many_arguments)]
    fn compute_layout(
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
            preserve_images: true,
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
            chapter_ticks: Vec::new(),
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
        let buffer = buffer_with_sizes(&[(800.0, 100.0), (200.0, 100.0)]);
        let layout = compute_layout(
            &buffer,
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
        // narrow row centred on total width basis: (800-200)/2.
        assert_eq!(layout.rows[1].doc_x, 300.0);
        // narrow anchor row still pans (was snapped to 0).
        assert_eq!(layout.scroll_x, 300.0);

        // Total width within viewport: no pan at all.
        let buffer = buffer_with_sizes(&[(200.0, 100.0)]);
        let layout = compute_layout(
            &buffer,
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
        let buffer = buffer_with_sizes(&[(100.0, 200.0), (100.0, 100.0)]);
        for scroll_mode in [ScrollMode::Continuous, ScrollMode::Paged] {
            let layout = compute_layout(
                &buffer,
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
        let buffer = buffer_with_sizes(&[(100.0, 100.0), (100.0, 100.0)]);
        for scroll_mode in [ScrollMode::Continuous, ScrollMode::Paged] {
            let layout = compute_layout(
                &buffer,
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

    #[test]
    fn scroll_limits_and_visible_pages_come_from_the_layout() {
        let layout = ComputedLayout {
            scale: 1.0,
            rows: Arc::new(vec![
                PositionedRow {
                    row_idx: 0,
                    doc_x: 0.0,
                    doc_y: 0.0,
                    width_px: 100.0,
                    height_px: 100.0,
                    pages: vec![positioned(0, 0.0, 100.0)],
                },
                PositionedRow {
                    row_idx: 1,
                    doc_x: 0.0,
                    doc_y: 1000.0,
                    width_px: 100.0,
                    height_px: 100.0,
                    pages: vec![positioned(1, 1000.0, 100.0)],
                },
            ]),
            total_width_px: 300.0,
            total_height_px: 1200.0,
            overscroll_px: 40.0,
            viewport_w: 100.0,
            viewport_h: 200.0,
            scroll_x: 0.0,
            scroll_y: 0.0,
            active_row: 0,
            active_page: 0,
        };
        assert_eq!(layout.scroll_limits(), (200.0, 1040.0));
        assert_eq!(layout.visible_page_indices(), vec![0]);
    }
}
