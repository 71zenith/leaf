use std::io::Write;
use std::path::Path;
use std::sync::Arc;

use futures::channel::mpsc::channel;
use mupdf::{Colorspace, ImageFormat, Pixmap};
use tempfile::TempDir;
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

use leaf_core::AppState;
use leaf_core::buffer::{DocFormat, PageSizePt, open_mupdf_document, rasterize_mupdf_page};
use leaf_core::command::CommandInvocation;
use leaf_core::config::PaneViewSettings;
use leaf_core::config::{Config, EpubConfig, XdgDirs};
use leaf_core::pane::{
    LayoutMetrics, ReadingDirection, ScrollAnchor, ScrollMode, ShaderMode, SplitSlot, SpreadMode,
    ZoomMode, build_spread_rows, compute_layout_with_metrics, zoom_around_cursor_with_metrics,
};

/// Test-local wrappers over the `_with_metrics` layout entry points
/// (the production wrappers were deleted with the migration).
#[allow(clippy::too_many_arguments)]
fn compute_layout(
    buffer: &leaf_core::buffer::Buffer,
    scroll_mode: ScrollMode,
    zoom_mode: ZoomMode,
    spread: SpreadMode,
    direction: ReadingDirection,
    spread_offset: bool,
    anchor: ScrollAnchor,
    just_jumped: bool,
    viewport_w: f32,
    viewport_h: f32,
) -> std::sync::Arc<leaf_core::pane::ComputedLayout> {
    let view = PaneViewSettings {
        scroll_mode,
        zoom_mode,
        spread,
        direction,
        spread_offset,
        shader: ShaderMode::None,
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

#[allow(clippy::too_many_arguments)]
fn zoom_around_cursor(
    buffer: &leaf_core::buffer::Buffer,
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
        shader: ShaderMode::None,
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
use leaf_core::render::{
    RenderMailbox, RenderPageJob, RenderPriority, TileCache, TileId, WorkerJob,
};

fn make_png_bytes(dir: &Path, name: &str, w: u32, h: u32, r: u8, g: u8, b: u8) -> Vec<u8> {
    let p = dir.join(name);
    let cs = Colorspace::device_rgb();
    let mut pm = Pixmap::new_with_w_h(&cs, w as i32, h as i32, true).unwrap();
    let stride = pm.stride() as usize;
    let samples = pm.samples_mut();
    for y in 0..h as usize {
        for x in 0..w as usize {
            let off = y * stride + x * 4;
            samples[off] = r;
            samples[off + 1] = g;
            samples[off + 2] = b;
            samples[off + 3] = 255;
        }
    }
    pm.save_as(p.to_str().unwrap(), ImageFormat::PNG).unwrap();
    std::fs::read(&p).unwrap()
}

fn write_test_pdf(path: &Path) {
    // Valid 3-page PDF with page labels (i, ii, 1) and text.
    let mut doc = mupdf::pdf::PdfDocument::new();
    for _ in 0..3 {
        let _page = doc.new_page(mupdf::Size::A4).unwrap();
    }
    doc.set_page_label_rule(mupdf::PageLabelRule {
        index: 0,
        style: mupdf::PageLabelStyle::LowerRoman,
        prefix: String::new(),
        start: 1,
    })
    .unwrap();
    doc.set_page_label_rule(mupdf::PageLabelRule {
        index: 2,
        style: mupdf::PageLabelStyle::Decimal,
        prefix: String::new(),
        start: 1,
    })
    .unwrap();
    doc.save(path.to_str().unwrap()).unwrap();
}

fn write_test_epub(path: &Path) {
    let file = std::fs::File::create(path).unwrap();
    let mut zw = ZipWriter::new(file);
    let stored = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let deflated = SimpleFileOptions::default();

    zw.start_file("mimetype", stored).unwrap();
    zw.write_all(b"application/epub+zip").unwrap();

    zw.start_file("META-INF/container.xml", deflated).unwrap();
    zw.write_all(
        br#"<?xml version="1.0" encoding="UTF-8"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>"#,
    )
    .unwrap();

    zw.start_file("OEBPS/content.opf", deflated).unwrap();
    zw.write_all(
        br#"<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://www.idpf.org/2007/opf" unique-identifier="uid" version="2.0">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:title>Test Book</dc:title>
    <dc:language>en</dc:language>
    <dc:identifier id="uid">urn:uuid:1234</dc:identifier>
  </metadata>
  <manifest>
    <item id="ncx" href="toc.ncx" media-type="application/x-dtbncx+xml"/>
    <item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/>
    <item id="ch2" href="ch2.xhtml" media-type="application/xhtml+xml"/>
  </manifest>
  <spine toc="ncx">
    <itemref idref="ch1"/>
    <itemref idref="ch2"/>
  </spine>
</package>"#,
    )
    .unwrap();

    zw.start_file("OEBPS/toc.ncx", deflated).unwrap();
    zw.write_all(
        br#"<?xml version="1.0" encoding="utf-8"?>
<ncx xmlns="http://www.daisy.org/z3986/2005/ncx/" version="2005-1">
  <navMap>
    <navPoint id="n1" playOrder="1">
      <navLabel><text>Chapter One</text></navLabel>
      <content src="ch1.xhtml"/>
    </navPoint>
    <navPoint id="n2" playOrder="2">
      <navLabel><text>Chapter Two</text></navLabel>
      <content src="ch2.xhtml"/>
    </navPoint>
  </navMap>
</ncx>"#,
    )
    .unwrap();

    zw.start_file("OEBPS/ch1.xhtml", deflated).unwrap();
    zw.write_all(
        br#"<?xml version="1.0" encoding="utf-8"?>
<html xmlns="http://www.w3.org/1999/xhtml">
<head><title>Chapter One</title></head>
<body><h1>Chapter One</h1><p>Hello fixed page EPUB world.</p></body>
</html>"#,
    )
    .unwrap();

    zw.start_file("OEBPS/ch2.xhtml", deflated).unwrap();
    zw.write_all(
        br#"<?xml version="1.0" encoding="utf-8"?>
<html xmlns="http://www.w3.org/1999/xhtml">
<head><title>Chapter Two</title></head>
<body><h1>Chapter Two</h1><p>Second chapter content.</p></body>
</html>"#,
    )
    .unwrap();

    zw.finish().unwrap();
}

fn write_test_cbz(path: &Path, tmp: &Path) {
    let p1 = make_png_bytes(tmp, "p1.png", 120, 180, 200, 40, 40);
    let p2 = make_png_bytes(tmp, "p2.png", 120, 180, 40, 200, 40);
    let p10 = make_png_bytes(tmp, "p10.png", 120, 180, 40, 40, 200);
    let p11 = make_png_bytes(tmp, "p11.png", 260, 180, 220, 220, 40);

    let file = std::fs::File::create(path).unwrap();
    let mut zw = ZipWriter::new(file);
    let opts = SimpleFileOptions::default();

    // Intentionally insert out-of-order + junk entries.
    zw.start_file("__MACOSX/._1.png", opts).unwrap();
    zw.write_all(&p1).unwrap();

    zw.start_file("notes.txt", opts).unwrap();
    zw.write_all(b"readme").unwrap();

    zw.start_file("10.png", opts).unwrap();
    zw.write_all(&p10).unwrap();

    zw.start_file("2.png", opts).unwrap();
    zw.write_all(&p2).unwrap();

    zw.start_file("1.png", opts).unwrap();
    zw.write_all(&p1).unwrap();

    zw.start_file("11_spread.png", opts).unwrap();
    zw.write_all(&p11).unwrap();

    zw.finish().unwrap();
}

#[test]
fn pdf_open_labels_and_rasterize() {
    let tmp = TempDir::new().unwrap();
    let pdf_path = tmp.path().join("sample.pdf");
    write_test_pdf(&pdf_path);

    let (doc, snap) = open_mupdf_document(&pdf_path, &EpubConfig::default()).unwrap();
    assert_eq!(snap.format, DocFormat::Pdf);
    assert_eq!(snap.page_count, 3);
    assert_eq!(snap.page_labels[0].as_deref(), Some("i"));
    assert_eq!(snap.page_labels[1].as_deref(), Some("ii"));
    assert_eq!(snap.page_labels[2].as_deref(), Some("1"));

    let rgba = rasterize_mupdf_page(&doc, 0, 100, 141, &|| false, &mut None, &|_| {})
        .unwrap()
        .unwrap();
    assert_eq!(rgba.len(), 100 * 141 * 4);
    // Opaque white background cleared before drawing.
    assert_eq!(rgba[0..4], [255, 255, 255, 255]);

    // Display-list path (shared slot) must match direct rasterization,
    // including at upscale where a wrong run-area would clip to blank.
    let mut slot = None;
    let direct_big = rasterize_mupdf_page(&doc, 0, 800, 1128, &|| false, &mut None, &|_| {})
        .unwrap()
        .unwrap();
    let via_list1 = rasterize_mupdf_page(&doc, 0, 800, 1128, &|| false, &mut slot, &|_| {})
        .unwrap()
        .unwrap();
    let via_list2 = rasterize_mupdf_page(&doc, 0, 800, 1128, &|| false, &mut slot, &|_| {})
        .unwrap()
        .unwrap();
    assert!(slot.is_some(), "display list should be cached in the slot");
    assert_eq!(via_list1, direct_big);
    assert_eq!(via_list2, direct_big);
}

#[test]
fn epub_fixed_page_layout_and_toc() {
    let tmp = TempDir::new().unwrap();
    let epub_path = tmp.path().join("book.epub");
    write_test_epub(&epub_path);

    let epub_cfg = EpubConfig::default();
    let (_doc, snap) = open_mupdf_document(&epub_path, &epub_cfg).unwrap();
    assert_eq!(snap.format, DocFormat::Epub);
    assert_eq!(snap.title, "Test Book");
    assert!(snap.page_count >= 2);
    assert_eq!(snap.page_sizes[0].width, 480.0);
    assert_eq!(snap.page_sizes[0].height, 680.0);
    assert!(!snap.toc.is_empty());
}

#[test]
fn cbz_natural_sort_remap_and_rtl_spread_math() {
    let tmp = TempDir::new().unwrap();
    let cbz_path = tmp.path().join("comic.cbz");
    write_test_cbz(&cbz_path, tmp.path());

    let (doc, snap) = open_mupdf_document(&cbz_path, &EpubConfig::default()).unwrap();
    assert_eq!(snap.format, DocFormat::Cbz);
    // 4 clean images (1.png, 2.png, 10.png, 11_spread.png); __MACOSX & notes.txt filtered.
    assert_eq!(snap.page_count, 4);
    let remap = snap.cbz_remap.as_ref().unwrap();
    assert_eq!(remap.len(), 4);

    // Rasterize logical page 0 (1.png = red) and page 1 (2.png = green) through MuPDF.
    let rgba0 = rasterize_mupdf_page(&doc, remap[0], 16, 16, &|| false, &mut None, &|_| {})
        .unwrap()
        .unwrap();
    assert!(
        rgba0[0] > 180 && rgba0[1] < 80,
        "logical page 0 must be red 1.png"
    );

    let rgba1 = rasterize_mupdf_page(&doc, remap[1], 16, 16, &|| false, &mut None, &|_| {})
        .unwrap()
        .unwrap();
    assert!(
        rgba1[1] > 180 && rgba1[0] < 80,
        "logical page 1 must be green 2.png"
    );

    // Measure page 3 (11_spread.png = 260x180 landscape -> 130x90 pt at 144 DPI).
    let sizes = vec![
        PageSizePt {
            width: 60.0,
            height: 90.0,
            measured: true,
        },
        PageSizePt {
            width: 60.0,
            height: 90.0,
            measured: true,
        },
        PageSizePt {
            width: 60.0,
            height: 90.0,
            measured: true,
        },
        PageSizePt {
            width: 130.0,
            height: 90.0,
            measured: true,
        },
    ];
    let rows = build_spread_rows(&sizes, SpreadMode::Dual, true, ReadingDirection::Rtl);
    assert_eq!(rows.len(), 3);
    // Row 0: cover page 0 solo
    assert_eq!(rows[0].slots.len(), 1);
    assert_eq!(rows[0].slots[0].page_idx, 0);
    // Row 1: RTL pairs [2, 1] flush (0px inner seam)
    assert_eq!(rows[1].slots.len(), 2);
    assert_eq!(rows[1].slots[0].page_idx, 2);
    assert_eq!(rows[1].slots[1].page_idx, 1);
    assert_eq!(rows[1].slots[1].x_pt, 60.0);
    // Row 2: landscape double-spread solo
    assert_eq!(rows[2].slots.len(), 1);
    assert_eq!(rows[2].slots[0].page_idx, 3);
}

#[test]
fn cursor_anchored_zoom_and_overscroll() {
    let tmp = TempDir::new().unwrap();
    let pdf_path = tmp.path().join("zoom.pdf");
    write_test_pdf(&pdf_path);

    let xdg = XdgDirs::from_root(tmp.path());
    let (tx, _rx) = channel(64);
    let mut state = AppState::new(xdg, Config::default(), tx);
    let bid = state.open_path_in_active_pane(&pdf_path).unwrap();
    let buf = state.buffers().get(bid).unwrap();

    let layout1 = compute_layout(
        buf,
        ScrollMode::Continuous,
        ZoomMode::Manual(1.0),
        SpreadMode::Single,
        ReadingDirection::Ltr,
        false,
        ScrollAnchor {
            anchor_page: 1,
            norm_y: 0.2,
            norm_x: 0.0,
        },
        false,
        800.0,
        600.0,
    );
    assert!((layout1.overscroll_px - 210.0).abs() < 0.1);

    let cursor = (400.0, 300.0);
    let (z2, anchor2) = zoom_around_cursor(
        buf,
        ScrollMode::Continuous,
        ZoomMode::Manual(1.0),
        2.0,
        SpreadMode::Single,
        ReadingDirection::Ltr,
        false,
        ScrollAnchor {
            anchor_page: 1,
            norm_y: 0.2,
            norm_x: 0.0,
        },
        800.0,
        600.0,
        cursor.0,
        cursor.1,
    );
    assert_eq!(z2, ZoomMode::Manual(2.0));
    let layout2 = compute_layout(
        buf,
        ScrollMode::Continuous,
        z2,
        SpreadMode::Single,
        ReadingDirection::Ltr,
        false,
        anchor2,
        false,
        800.0,
        600.0,
    );

    // Check the page coordinate under cursor stayed near the same point.
    let doc_y1 = layout1.scroll_y + cursor.1;
    let row1 = &layout1.rows[1];
    let rel1 = (doc_y1 - row1.doc_y) / row1.height_px;

    let doc_y2 = layout2.scroll_y + cursor.1;
    let row2 = &layout2.rows[1];
    let rel2 = (doc_y2 - row2.doc_y) / row2.height_px;
    assert!((rel1 - rel2).abs() < 0.01, "rel1={rel1} rel2={rel2}");
}

#[test]
fn coalescing_mailbox_and_tile_lru_eviction() {
    let mut panes = leaf_core::pane::PaneIdAllocator::default();
    let p1 = panes.alloc();
    let mut bufs = leaf_core::buffer::BufferManager::new();
    let tmp = TempDir::new().unwrap();
    let pdf_path = tmp.path().join("a.pdf");
    write_test_pdf(&pdf_path);
    let (_d, snap) = open_mupdf_document(&pdf_path, &EpubConfig::default()).unwrap();
    let bid = bufs.insert_or_replace(pdf_path.clone(), snap);

    let mb = RenderMailbox::new();
    let mk_job = |page_idx| RenderPageJob {
        pane_id: p1,
        tile_id: TileId {
            buffer_id: bid,
            reload_epoch: 1,
            page_idx,
            zoom_bucket: 100,
        },
        path: pdf_path.clone(),
        format: DocFormat::Pdf,
        mupdf_page_idx: page_idx as usize,
        target_w: 100,
        target_h: 100,
    };

    mb.set_pane_requests(p1, vec![mk_job(0)], vec![mk_job(1)]);
    let first = mb.pop_blocking().unwrap();
    let popped_job = match first {
        WorkerJob::RenderPage { priority, job } => {
            assert_eq!(priority, RenderPriority::Visible);
            assert_eq!(job.tile_id.page_idx, 0);
            job
        }
        _ => panic!("expected visible render job"),
    };

    // Re-submitting requests that still include page 0 must keep in-flight page 0 alive!
    mb.set_pane_requests(p1, vec![mk_job(0)], vec![mk_job(2)]);
    assert!(!mb.is_render_stale(&popped_job));

    // Sibling split pane wanting the same tile protects it even if p1 scrolls away!
    let p2 = panes.alloc();
    mb.set_pane_requests(p2, vec![mk_job(0)], vec![]);
    mb.set_pane_requests(p1, vec![mk_job(3)], vec![]);
    assert!(!mb.is_render_stale(&popped_job));

    // Only once NO pane wants page 0 does it become stale.
    mb.set_pane_requests(p2, vec![mk_job(2)], vec![]);
    assert!(mb.is_render_stale(&popped_job));

    // LRU TileCache eviction lockstep check (32MB minimum budget).
    let mut cache = TileCache::new(32, 32);
    let chunk: Arc<[u8]> = Arc::from(vec![0u8; 18 * 1024 * 1024]);
    let t1 = mk_job(0).tile_id;
    let t2 = mk_job(1).tile_id;
    cache.insert(t1, 100, 100, Arc::clone(&chunk));
    cache.insert(t2, 100, 100, Arc::clone(&chunk));
    let evictions = cache.take_evictions();
    assert_eq!(evictions, vec![t1]);
}

#[test]
fn dual_split_clones_live_pane_state_and_command_cap() {
    let tmp = TempDir::new().unwrap();
    let pdf_path = tmp.path().join("split.pdf");
    write_test_pdf(&pdf_path);
    let xdg = XdgDirs::from_root(tmp.path());
    let (tx, _rx) = channel(64);
    let mut state = AppState::new(xdg, Config::default(), tx);
    state.open_path_in_active_pane(&pdf_path).unwrap();
    state.jump_to_page(SplitSlot::Primary, 2, 0.25, true);

    state.split_active();
    assert_eq!(
        state.layout().active_pane(SplitSlot::Secondary).active_page,
        2
    );

    // Enqueue 100 commands and ensure FIFO cap of 64 clears overflow cleanly.
    for _ in 0..100 {
        state.enqueue_command(CommandInvocation::new("pane.focus_next"));
    }
    let _ = state.process_commands();
    assert!(state.command_queue().is_empty());
}
