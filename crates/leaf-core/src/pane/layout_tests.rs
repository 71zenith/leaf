use std::path::PathBuf;

use super::*;

fn test_view(
    scroll_mode: ScrollMode,
    zoom_mode: ZoomMode,
    spread: SpreadMode,
    direction: ReadingDirection,
    spread_offset: bool,
) -> PaneViewSettings {
    PaneViewSettings {
        scroll_mode,
        zoom_mode,
        spread,
        direction,
        spread_offset,
        shader: crate::pane::ShaderMode::None,
        preserve_images: true,
        smooth_scroll: false,
        scroll_step_px: 64.0,
    }
}

/// Test-only convenience wrapper over `compute_layout_with_metrics` with default metrics.
fn compute_layout(
    buffer: &Buffer,
    view: PaneViewSettings,
    anchor: ScrollAnchor,
    just_jumped: bool,
    (viewport_w, viewport_h): (f32, f32),
) -> Arc<ComputedLayout> {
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
        test_view(
            ScrollMode::Continuous,
            ZoomMode::Manual(1.0),
            SpreadMode::Single,
            ReadingDirection::Ltr,
            false,
        ),
        ScrollAnchor {
            anchor_page: 1,
            norm_y: 0.0,
            norm_x: 0.0,
        },
        false,
        (400.0, 600.0),
    );
    // narrow row centred on total width basis: (800-200)/2.
    assert_eq!(layout.rows[1].doc_x, 300.0);
    // Narrow anchor row still pans.
    assert_eq!(layout.scroll_x, 300.0);

    // Total width within viewport: no pan at all.
    let buffer = buffer_with_sizes(&[(200.0, 100.0)]);
    let layout = compute_layout(
        &buffer,
        test_view(
            ScrollMode::Continuous,
            ZoomMode::Manual(1.0),
            SpreadMode::Single,
            ReadingDirection::Ltr,
            false,
        ),
        ScrollAnchor {
            anchor_page: 0,
            norm_y: 0.0,
            norm_x: 1.0,
        },
        false,
        (400.0, 600.0),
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
            test_view(
                scroll_mode,
                ZoomMode::Manual(1.0),
                SpreadMode::Dual,
                ReadingDirection::Ltr,
                false,
            ),
            ScrollAnchor {
                anchor_page: 1,
                norm_y: 0.0,
                norm_x: 0.0,
            },
            false,
            (400.0, 600.0),
        );
        assert_eq!(layout.active_page, 0, "{scroll_mode:?}");
    }

    // Equal partners: anchor wins the tie in both modes.
    let buffer = buffer_with_sizes(&[(100.0, 100.0), (100.0, 100.0)]);
    for scroll_mode in [ScrollMode::Continuous, ScrollMode::Paged] {
        let layout = compute_layout(
            &buffer,
            test_view(
                scroll_mode,
                ZoomMode::Manual(1.0),
                SpreadMode::Dual,
                ReadingDirection::Ltr,
                false,
            ),
            ScrollAnchor {
                anchor_page: 1,
                norm_y: 0.0,
                norm_x: 0.0,
            },
            false,
            (400.0, 600.0),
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

#[test]
fn anchor_from_scroll_round_trips_continuously_across_page_gaps() {
    let buffer = buffer_with_sizes(&[(400.0, 600.0); 4]);
    let view = test_view(
        ScrollMode::Continuous,
        ZoomMode::Manual(1.0),
        SpreadMode::Single,
        ReadingDirection::Ltr,
        false,
    );
    let viewport = (500.0, 400.0);

    let initial = compute_layout(&buffer, view, ScrollAnchor::default(), false, viewport);
    let (_, max_y) = initial.scroll_limits();
    assert!(max_y > 1000.0);

    // Every scroll position (including across page_gap_px boundaries) must round-trip cleanly.
    let mut y = 0.0f32;
    while y <= max_y {
        let anchor = anchor_from_scroll(&initial, ScrollMode::Continuous, 0.0, y);
        let recomputed = compute_layout(&buffer, view, anchor, false, viewport);
        assert!(
            (recomputed.scroll_y - y).abs() < 0.5,
            "scroll_y round-trip drifted at y={y}: got {} (anchor={anchor:?})",
            recomputed.scroll_y
        );
        y += 3.0;
    }
}

#[test]
fn anchor_from_scroll_preserves_full_horizontal_pan_on_narrow_anchor_row() {
    // Cover row (400pt) centered above a wide dual spread (800pt).
    let buffer = buffer_with_sizes(&[(400.0, 600.0), (400.0, 600.0), (400.0, 600.0)]);
    let view = test_view(
        ScrollMode::Continuous,
        ZoomMode::Manual(1.0),
        SpreadMode::Dual,
        ReadingDirection::Ltr,
        true,
    );
    let viewport = (500.0, 800.0);

    let initial = compute_layout(&buffer, view, ScrollAnchor::default(), false, viewport);
    let (max_x, _) = initial.scroll_limits();
    assert!(max_x > 250.0);
    assert!(initial.rows[0].doc_x > 100.0);

    for target_x in [0.0, 25.0, 100.0, initial.rows[0].doc_x, max_x] {
        let anchor = anchor_from_scroll(&initial, ScrollMode::Continuous, target_x, 0.0);
        let recomputed = compute_layout(&buffer, view, anchor, false, viewport);
        assert!(
            (recomputed.scroll_x - target_x).abs() < 0.5,
            "scroll_x round-trip failed at x={target_x}: got {} (anchor={anchor:?})",
            recomputed.scroll_x
        );
    }
}

#[test]
fn effective_raster_scale_and_zoom_bucket_handle_non_finite_inputs() {
    assert_eq!(effective_raster_scale(f32::NAN, 2.0), 2.0);
    assert_eq!(effective_raster_scale(f32::INFINITY, 2.0), 2.0);
    assert_eq!(effective_raster_scale(-1.0, 2.0), 2.0);
    assert_eq!(effective_raster_scale(1.5, f32::NAN), 1.5);
    assert_eq!(effective_raster_scale(1.5, f32::INFINITY), 1.5);
    assert_eq!(effective_raster_scale(1.5, 5.0), 4.5);

    assert_eq!(quantize_zoom_bucket(f32::NAN, f32::NAN), 100);
    assert_eq!(quantize_zoom_bucket(f32::INFINITY, 2.0), 200);
    assert_eq!(quantize_zoom_bucket(0.01, 1.0), 10);
    assert_eq!(quantize_zoom_bucket(100.0, 3.0), 1200);
}
