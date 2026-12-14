use std::io::Write;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::channel::mpsc::{UnboundedReceiver, unbounded};
use mupdf::{Colorspace, ImageFormat, Pixmap};
use tempfile::TempDir;
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

use leaf_core::buffer::buffer_generation;
use leaf_core::command::CommandInvocation;
use leaf_core::config::{Config, XdgDirs};
use leaf_core::float::{FloatPayload, FloatSurfaceState, FloatTier};
use leaf_core::pane::SplitSlot;
use leaf_core::pane::jumplist::JumpTarget;
use leaf_core::picker::PickerSource;
use leaf_core::render::{TileId, WorkerEvent};
use leaf_core::search::{SearchHit, SearchState, search_page_normalized};
use leaf_core::selection::SelectionState;
use leaf_core::text::{PageTextData, TextCharBox, normalize_selected_text};
use leaf_core::{AppState, EngineEffect, NotifySeverity};

/// Write a valid multi-page PDF 1.4 with standard Base14 Helvetica text streams.
fn write_text_pdf(path: &Path, page_texts: &[&str]) {
    let mut objects: Vec<String> = Vec::new();
    // 1: Catalog, 2: Pages, 3: Helvetica Font, then per-page (Page obj + Contents stream)
    let page_count = page_texts.len();
    let kids: Vec<String> = (0..page_count)
        .map(|i| format!("{} 0 R", 4 + i * 2))
        .collect();
    objects.push("<< /Type /Catalog /Pages 2 0 R >>".to_owned());
    objects.push(format!(
        "<< /Type /Pages /Kids [{}] /Count {} >>",
        kids.join(" "),
        page_count
    ));
    objects.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned());

    for (i, txt) in page_texts.iter().enumerate() {
        let page_obj_num = 4 + i * 2;
        let stream_obj_num = page_obj_num + 1;
        let escaped = txt
            .replace('\\', "\\\\")
            .replace('(', "\\(")
            .replace(')', "\\)");
        let stream_body = format!("BT /F1 12 Tf 72 720 Td ({escaped}) Tj ET\n");
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 3 0 R >> >> /Contents {stream_obj_num} 0 R >>"
        ));
        objects.push(format!(
            "<< /Length {} >>\nstream\n{}endstream",
            stream_body.len(),
            stream_body
        ));
    }

    let mut bytes = b"%PDF-1.4\n".to_vec();
    let mut offsets = vec![0usize];
    for (idx, body) in objects.iter().enumerate() {
        offsets.push(bytes.len());
        bytes.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", idx + 1).as_bytes());
    }
    let xref_offset = bytes.len();
    bytes.extend_from_slice(format!("xref\n0 {}\n", objects.len() + 1).as_bytes());
    bytes.extend_from_slice(b"0000000000 65535 f \n");
    for &off in offsets.iter().skip(1) {
        bytes.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    bytes.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    std::fs::write(path, bytes).unwrap();
}

fn write_reflow_epub(path: &Path) {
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
  <rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles>
</container>"#,
    )
    .unwrap();

    zw.start_file("OEBPS/content.opf", deflated).unwrap();
    zw.write_all(
        br#"<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://www.idpf.org/2007/opf" unique-identifier="uid" version="2.0">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:title>Reflow Book</dc:title>
    <dc:language>en</dc:language>
    <dc:identifier id="uid">urn:uuid:m3-epub</dc:identifier>
  </metadata>
  <manifest>
    <item id="ncx" href="toc.ncx" media-type="application/x-dtbncx+xml"/>
    <item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/>
  </manifest>
  <spine toc="ncx"><itemref idref="ch1"/></spine>
</package>"#,
    )
    .unwrap();

    zw.start_file("OEBPS/toc.ncx", deflated).unwrap();
    zw.write_all(
        br#"<?xml version="1.0" encoding="utf-8"?>
<ncx xmlns="http://www.daisy.org/z3986/2005/ncx/" version="2005-1">
  <head><meta name="dtb:uid" content="urn:uuid:m3-epub"/></head>
  <docTitle><text>Reflow Book</text></docTitle>
  <navMap><navPoint id="n1" playOrder="1"><navLabel><text>Intro</text></navLabel><content src="ch1.xhtml"/></navPoint></navMap>
</ncx>"#,
    )
    .unwrap();

    let para = "<p>Leaf separates pure core state from GPU presentation while preserving sharp geometry and responsive search across many paragraphs of structured prose.</p>\n";
    let body = para.repeat(32);
    zw.start_file("OEBPS/ch1.xhtml", deflated).unwrap();
    zw.write_all(
        format!(
            r#"<html xmlns="http://www.w3.org/1999/xhtml"><head><title>Ch1</title></head><body><h1>Intro</h1>{body}</body></html>"#
        )
        .as_bytes(),
    )
    .unwrap();
    zw.finish().unwrap();
}

fn write_cbz(path: &Path, dir: &Path) {
    let img_path = dir.join("01.png");
    let cs = Colorspace::device_rgb();
    let mut pm = Pixmap::new_with_w_h(&cs, 120, 180, true).unwrap();
    pm.clear_with(200).unwrap();
    pm.save_as(img_path.to_str().unwrap(), ImageFormat::PNG)
        .unwrap();
    let png_bytes = std::fs::read(&img_path).unwrap();

    let file = std::fs::File::create(path).unwrap();
    let mut zw = ZipWriter::new(file);
    zw.start_file("01.png", SimpleFileOptions::default())
        .unwrap();
    zw.write_all(&png_bytes).unwrap();
    zw.finish().unwrap();
}

fn make_test_app(tmp: &TempDir) -> (AppState, UnboundedReceiver<WorkerEvent>) {
    let xdg = XdgDirs::for_temp_root(tmp.path());
    std::fs::create_dir_all(&xdg.config_dir).unwrap();
    std::fs::create_dir_all(&xdg.data_dir).unwrap();
    std::fs::create_dir_all(&xdg.state_dir).unwrap();
    std::fs::create_dir_all(&xdg.cache_dir).unwrap();
    let (tx, rx) = unbounded();
    (AppState::new(xdg, Config::default(), tx), rx)
}

#[test]
fn test_jumplist_back_forward_and_truncation() {
    let tmp = TempDir::new().unwrap();
    let (mut app, _rx) = make_test_app(&tmp);
    let pdf = tmp.path().join("jumps.pdf");
    write_text_pdf(&pdf, &["P1", "P2", "P3", "P4", "P5", "P6"]);
    app.open_path_in_slot(&pdf, SplitSlot::Primary).unwrap();

    // Linear turn_row should NOT push JumpList.
    app.turn_row(SplitSlot::Primary, 1);
    assert_eq!(app.active_pane().active_page, 1);
    assert!(app.active_pane().jumplist.is_empty());

    // Non-linear jumps record origin: 1 -> 4 -> 5.
    app.jump_to_page(SplitSlot::Primary, 4, 0.25, true);
    app.jump_to_page(SplitSlot::Primary, 5, 0.50, true);
    assert_eq!(app.active_pane().active_page, 5);

    // `nav.jump_back` (C-o) returns 5 -> 4 -> 1.
    app.enqueue_command(CommandInvocation::new("nav.jump_back"));
    let _ = app.process_commands();
    assert_eq!(app.active_pane().active_page, 4);

    app.enqueue_command(CommandInvocation::new("nav.jump_back"));
    let _ = app.process_commands();
    assert_eq!(app.active_pane().active_page, 1);

    // `nav.jump_forward` (C-i) goes 1 -> 4, then new jump to 2 truncates 5!
    app.enqueue_command(CommandInvocation::new("nav.jump_forward"));
    let _ = app.process_commands();
    assert_eq!(app.active_pane().active_page, 4);

    app.jump_to_page(SplitSlot::Primary, 2, 0.0, true);
    assert!(!app.jump_forward_in_active_pane());
}

#[test]
fn test_selection_dehyphenate_ligatures_yank_and_cbz_guard() {
    // 1) Pure unit check of ligatures, soft line-wrap de-hyphenation, paragraph `\n\n`, and line-union boxes.
    let synthetic = PageTextData {
        chars: vec![
            TextCharBox {
                ch: 'ﬁ',
                rect_norm: [0.1, 0.1, 0.12, 0.12],
                block_idx: 0,
                line_idx: 0,
            },
            TextCharBox {
                ch: 'r',
                rect_norm: [0.12, 0.1, 0.14, 0.12],
                block_idx: 0,
                line_idx: 0,
            },
            TextCharBox {
                ch: 's',
                rect_norm: [0.14, 0.1, 0.16, 0.12],
                block_idx: 0,
                line_idx: 0,
            },
            TextCharBox {
                ch: 't',
                rect_norm: [0.16, 0.1, 0.18, 0.12],
                block_idx: 0,
                line_idx: 0,
            },
            TextCharBox {
                ch: ' ',
                rect_norm: [0.18, 0.1, 0.19, 0.12],
                block_idx: 0,
                line_idx: 0,
            },
            TextCharBox {
                ch: 'h',
                rect_norm: [0.20, 0.1, 0.22, 0.12],
                block_idx: 0,
                line_idx: 0,
            },
            TextCharBox {
                ch: 'y',
                rect_norm: [0.22, 0.1, 0.24, 0.12],
                block_idx: 0,
                line_idx: 0,
            },
            TextCharBox {
                ch: '-',
                rect_norm: [0.24, 0.1, 0.25, 0.12],
                block_idx: 0,
                line_idx: 0,
            },
            TextCharBox {
                ch: 'p',
                rect_norm: [0.10, 0.14, 0.12, 0.16],
                block_idx: 0,
                line_idx: 1,
            },
            TextCharBox {
                ch: 'h',
                rect_norm: [0.12, 0.14, 0.14, 0.16],
                block_idx: 0,
                line_idx: 1,
            },
            TextCharBox {
                ch: 'e',
                rect_norm: [0.14, 0.14, 0.16, 0.16],
                block_idx: 0,
                line_idx: 1,
            },
            TextCharBox {
                ch: 'n',
                rect_norm: [0.16, 0.14, 0.18, 0.16],
                block_idx: 0,
                line_idx: 1,
            },
            TextCharBox {
                ch: 'ﬂ',
                rect_norm: [0.10, 0.22, 0.12, 0.24],
                block_idx: 1,
                line_idx: 0,
            },
            TextCharBox {
                ch: 'u',
                rect_norm: [0.12, 0.22, 0.14, 0.24],
                block_idx: 1,
                line_idx: 0,
            },
            TextCharBox {
                ch: 'x',
                rect_norm: [0.14, 0.22, 0.16, 0.24],
                block_idx: 1,
                line_idx: 0,
            },
        ],
    };
    let normalized = normalize_selected_text(&synthetic.chars);
    assert_eq!(normalized, "first hyphen\n\nflux");

    // 2) End-to-end AppState selection on real PDF + keep selection active after yank + CBZ guard.
    let tmp = TempDir::new().unwrap();
    let (mut app, _rx) = make_test_app(&tmp);
    let pdf = tmp.path().join("sel.pdf");
    write_text_pdf(&pdf, &["Architectural Leaf Alpha"]);
    let bid = app.open_path_in_slot(&pdf, SplitSlot::Primary).unwrap();
    let epoch = app.buffers.get(bid).unwrap().reload_epoch.0;
    let text = app.ensure_page_text(bid, 0).unwrap();
    assert!(!text.chars.is_empty());

    app.selection = Some(SelectionState {
        buffer_id: bid,
        reload_epoch: epoch,
        page_idx: 0,
        anchor_idx: 0,
        head_idx: text.chars.len() - 1,
        is_dragging: false,
    });
    let line_rects = app.selection_line_rects(bid, epoch, 0);
    assert_eq!(line_rects.len(), 1); // Merged into single line-union rect!

    app.enqueue_command(CommandInvocation::new("selection.yank"));
    let effects = app.process_commands();
    assert!(effects.iter().any(|e| matches!(
        e,
        EngineEffect::CopyToClipboard(s) if s.contains("Architectural Leaf Alpha")
    )));
    assert_eq!(app.yank_ring.len(), 1);
    // Yanking clears active selection automatically.
    assert!(app.selection.is_none());

    // 3) `.cbz` textless guard emits `"No text layer — use OCR pipe"` toast on drag attempt.
    let cbz = tmp.path().join("comic.cbz");
    write_cbz(&cbz, tmp.path());
    app.open_path_in_slot(&cbz, SplitSlot::Primary).unwrap();
    let pane_id = app.active_pane().id;
    let (vw, vh) = app.active_pane().last_viewport;
    let _ = app.on_pane_pointer_down(pane_id, (vw * 0.5, vh * 0.5));
    let move_effects = app.on_pane_pointer_moved(pane_id, (vw * 0.5 + 30.0, vh * 0.5 + 10.0));
    assert!(move_effects.iter().any(|e| matches!(
        e,
        EngineEffect::Toast(t) if t.severity == NotifySeverity::Warn && t.body.contains("OCR pipe")
    )));
    assert!(app.selection.is_none());
}

#[test]
fn test_streaming_search_wrap_and_clear() {
    let tmp = TempDir::new().unwrap();
    let (mut app, mut rx) = make_test_app(&tmp);
    let pdf = tmp.path().join("search.pdf");
    write_text_pdf(
        &pdf,
        &[
            "Page one introduces modal workflows",
            "Page two mentions other topics",
            "Page three revisits Modal workflows again",
        ],
    );
    app.open_path_in_slot(&pdf, SplitSlot::Primary).unwrap();

    app.start_search("modal workflows".to_owned());
    let deadline = Instant::now() + Duration::from_secs(5);
    while !app.search.done && Instant::now() < deadline {
        if let Ok(ev) = rx.try_recv() {
            let _ = app.handle_worker_event(ev);
        } else {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    assert!(app.search.done, "streaming search timed out");
    assert_eq!(app.search.hits.len(), 2);
    assert_eq!(app.search.hits[0].page_idx, 0);
    assert_eq!(app.search.hits[1].page_idx, 2);
    assert_eq!(app.search.status_badge().as_deref(), Some("1/2"));

    // Viewport-relative `n` (B-S1): the anchor is still at the top of
    // page 0, before hit 0, so the first `n` jumps to hit 0 itself
    // instead of skipping it via `(active + 1)`.
    let mut effects = Vec::new();
    app.step_search(true, &mut effects);
    assert_eq!(app.active_pane().active_page, 0);
    assert_eq!(app.search.status_badge().as_deref(), Some("1/2"));
    assert!(effects.is_empty());

    // The anchor now sits exactly on hit 0: the next `n` advances to hit 1.
    app.step_search(true, &mut effects);
    assert_eq!(app.active_pane().active_page, 2);
    assert_eq!(app.search.status_badge().as_deref(), Some("2/2"));
    assert!(effects.is_empty());

    // Smooth scrolling residual settles to zero (`any_pane_smooth_animating() == false` at rest).
    app.scroll_pane_by(SplitSlot::Primary, 0.0, 120.0);
    if app.active_pane().effective_view().smooth_scroll {
        for _ in 0..120 {
            if !app.step_smooth_scroll(1.0 / 60.0) {
                break;
            }
        }
        assert!(!app.any_pane_smooth_animating());
    }

    app.step_search(true, &mut effects);
    assert_eq!(app.active_pane().active_page, 0);
    assert!(effects.iter().any(|e| matches!(
        e,
        EngineEffect::Toast(t) if t.severity == NotifySeverity::Info && t.title == "Search wrapped"
    )));

    app.clear_search_and_selection();
    assert!(app.search.hits.is_empty());
    assert!(!app.input_router.has_search_or_selection);
}

#[test]
fn test_search_typing_is_debounced() {
    let tmp = TempDir::new().unwrap();
    let (mut app, mut rx) = make_test_app(&tmp);
    let pdf = tmp.path().join("debounce.pdf");
    write_text_pdf(
        &pdf,
        &[
            "Page one introduces modal workflows",
            "Page two mentions other topics",
        ],
    );
    app.open_path_in_slot(&pdf, SplitSlot::Primary).unwrap();
    app.open_picker(PickerSource::Search);

    // Typing must not start a scan (or flicker results) per keystroke.
    app.update_picker_query("mo".to_owned());
    assert!(app.search.query.is_empty(), "scan started before debounce");
    let stale_seq = app.search_debounce_seq;
    app.update_picker_query("modal".to_owned());
    assert!(
        app.search.query.is_empty(),
        "scan restarted on second keystroke"
    );
    let seq = app.search_debounce_seq;
    assert!(seq > stale_seq);

    // Stale timer ignored; current timer starts exactly one scan.
    app.on_search_debounce_timer(stale_seq);
    assert!(app.search.query.is_empty());
    app.on_search_debounce_timer(seq);
    assert_eq!(app.search.query, "modal");
    assert!(!app.search.done);

    let deadline = Instant::now() + Duration::from_secs(5);
    while !app.search.done && Instant::now() < deadline {
        if let Ok(ev) = rx.try_recv() {
            let _ = app.handle_worker_event(ev);
        } else {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    assert!(app.search.done, "debounced search timed out");
    assert_eq!(app.search.hits.len(), 1);

    // Dropping below 2 chars clears immediately without scanning.
    app.update_picker_query("m".to_owned());
    assert!(app.search.query.is_empty());
    assert!(app.search.done);
    assert!(app.search.hits.is_empty());
}

#[test]
fn test_epub_reflow_preserves_anchor_and_zero_flicker_reload() {
    let tmp = TempDir::new().unwrap();
    let (mut app, mut rx) = make_test_app(&tmp);

    // 1) EPUB reflow via `:set epub.font_size` preserves proportional progress and bumps ReloadEpoch.
    let epub = tmp.path().join("reflow.epub");
    write_reflow_epub(&epub);
    let epub_bid = app.open_path_in_slot(&epub, SplitSlot::Primary).unwrap();
    let old_count = app.buffers.get(epub_bid).unwrap().page_count();
    let old_epoch = app.buffers.get(epub_bid).unwrap().reload_epoch.0;
    assert!(old_count >= 2);
    let start_page = (old_count / 2) as u32;
    app.jump_to_page(SplitSlot::Primary, start_page, 0.0, false);

    app.enqueue_command(
        CommandInvocation::new("view.set")
            .with_args(vec!["epub.font_size".to_owned(), "18".to_owned()]),
    );
    let _ = app.process_commands();

    let new_buf = app.buffers.get(epub_bid).unwrap();
    assert!(new_buf.reload_epoch.0 > old_epoch);
    assert!(new_buf.page_count() > old_count);
    let expected_approx = (start_page as f32 / old_count as f32) * new_buf.page_count() as f32;
    let actual_page = app.active_pane().active_page as f32;
    assert!((actual_page - expected_approx).abs() <= 1.5);

    // 2) Zero-flicker ReloadEpoch swap & corrupt intermediate write rejection!
    let pdf = tmp.path().join("live_tex.pdf");
    write_text_pdf(&pdf, &["Draft v1"]);
    let pdf_bid = app.open_path_in_slot(&pdf, SplitSlot::Primary).unwrap();
    let generation = buffer_generation(pdf_bid);
    let epoch1 = app.buffers.get(pdf_bid).unwrap().reload_epoch.0;

    // Seed an epoch-1 tile in TileCache to verify fallback while epoch-2 renders.
    let tile_e1 = TileId {
        buffer_id: pdf_bid,
        generation,
        reload_epoch: epoch1,
        page_idx: 0,
        zoom_bucket: 100,
    };
    app.tiles
        .insert(tile_e1, 100, 100, Arc::from(vec![255u8; 40_000]));

    // Write corrupt truncated bytes -> worker reload check must ignore silently & preserve epoch1.
    std::fs::write(&pdf, b"%PDF-1.4\ntruncated-garbage").unwrap();
    let _ = app.handle_worker_event(WorkerEvent::FileChangedOnDisk(pdf.clone()));
    std::thread::sleep(Duration::from_millis(80));
    while let Ok(ev) = rx.try_recv() {
        let _ = app.handle_worker_event(ev);
    }
    assert_eq!(app.buffers.get(pdf_bid).unwrap().reload_epoch.0, epoch1);
    assert_eq!(app.buffers.get(pdf_bid).unwrap().page_count(), 1);

    // Now write valid updated 2-page PDF -> worker verifies -> ReloadVerified bumps epoch to epoch2,
    // old tile_e1 still serves via fallback lookup until new tile_e2 arrives, then tile_e1 is evicted!
    write_text_pdf(&pdf, &["Final v2 page 1", "Final v2 page 2"]);
    let _ = app.handle_worker_event(WorkerEvent::FileChangedOnDisk(pdf.clone()));
    let deadline = Instant::now() + Duration::from_secs(5);
    while app.buffers.get(pdf_bid).unwrap().reload_epoch.0 == epoch1 && Instant::now() < deadline {
        if let Ok(ev) = rx.try_recv() {
            let _ = app.handle_worker_event(ev);
        } else {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    let epoch2 = app.buffers.get(pdf_bid).unwrap().reload_epoch.0;
    assert_eq!(epoch2, epoch1 + 1);
    assert_eq!(app.buffers.get(pdf_bid).unwrap().page_count(), 2);
    // Epoch-1 fallback remains available before new epoch-2 tile is cached!
    assert_eq!(
        app.tiles
            .best_available_with_epoch_fallback_readonly(pdf_bid, generation, epoch2, 0, 100),
        Some(tile_e1)
    );
    // When epoch-2 tile finishes rendering, epoch-1 tile for page 0 is evicted in lockstep!
    let tile_e2 = TileId {
        buffer_id: pdf_bid,
        generation,
        reload_epoch: epoch2,
        page_idx: 0,
        zoom_bucket: 100,
    };
    let evicted = app.handle_worker_event(WorkerEvent::TileRendered {
        pane_id: app.active_pane().id,
        tile_id: tile_e2,
        width: 100,
        height: 100,
        rgba: Arc::from(vec![240u8; 40_000]),
    });
    assert!(evicted.contains(&tile_e1));
}

#[test]
fn test_search_step_relative_viewport_unit() {
    fn hit(page_idx: u32, norm_y: f32, norm_x: f32) -> SearchHit {
        SearchHit {
            hit_idx: 0,
            page_idx,
            norm_x,
            norm_y,
            line_rects: Vec::new(),
            snippet: String::new(),
        }
    }
    let mut hits = vec![
        hit(0, 0.1, 0.1),
        hit(0, 0.1, 0.5),
        hit(1, 0.2, 0.1),
        hit(3, 0.5, 0.1),
    ];
    for (i, h) in hits.iter_mut().enumerate() {
        h.hit_idx = i;
    }
    let mk = |active_hit: Option<usize>| SearchState {
        hits: hits.clone(),
        active_hit,
        ..Default::default()
    };

    // At the active hit (same page+norm_y): advance in list order, even
    // to a second hit on the same line.
    let mut s = mk(Some(0));
    assert_eq!(s.step_relative(0, 0.1, true), Some((1, false)));
    let mut s = mk(Some(2));
    assert_eq!(s.step_relative(1, 0.2, false), Some((1, false)));

    // Manual scroll past `active_hit`: recompute from the viewport, not
    // `(active + 1) % len` — page 2 is before hit 3 but after hit 2.
    let mut s = mk(Some(0));
    assert_eq!(s.step_relative(2, 0.0, true), Some((3, false)));
    // Backward from the top of page 1: nearest hit strictly before.
    let mut s = mk(Some(3));
    assert_eq!(s.step_relative(1, 0.0, false), Some((1, false)));

    // Wraps report `wrapped = true` in both directions.
    let mut s = mk(Some(0));
    assert_eq!(s.step_relative(3, 0.9, true), Some((0, true)));
    let mut s = mk(Some(2));
    assert_eq!(s.step_relative(0, 0.05, false), Some((3, true)));

    // No hits: clears active and returns None.
    let mut s = SearchState::default();
    assert_eq!(s.step_relative(0, 0.0, true), None);
    assert_eq!(s.active_hit, None);
}

#[test]
fn test_search_viewport_relative_after_manual_scroll() {
    let tmp = TempDir::new().unwrap();
    let (mut app, mut rx) = make_test_app(&tmp);
    let pdf = tmp.path().join("manual_scroll_search.pdf");
    write_text_pdf(
        &pdf,
        &[
            "needle alpha",
            "needle beta",
            "needle gamma",
            "needle delta",
        ],
    );
    app.open_path_in_slot(&pdf, SplitSlot::Primary).unwrap();

    app.start_search("needle".to_owned());
    let deadline = Instant::now() + Duration::from_secs(5);
    while !app.search.done && Instant::now() < deadline {
        if let Ok(ev) = rx.try_recv() {
            let _ = app.handle_worker_event(ev);
        } else {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    assert!(app.search.done, "streaming search timed out");
    assert_eq!(app.search.hits.len(), 4);

    // Manual scroll to the top of page 2 (past hits on pages 0-1, before
    // the hit on page 2): `n` must go forward to page 2, not back to page 1.
    app.jump_to_page(SplitSlot::Primary, 2, 0.0, false);
    let mut effects = Vec::new();
    app.step_search(true, &mut effects);
    assert_eq!(app.active_pane().active_page, 2);
    assert_eq!(app.search.status_badge().as_deref(), Some("3/4"));
    assert!(effects.is_empty());

    // `N` from the top of page 1 goes to the page-0 hit strictly before it.
    app.jump_to_page(SplitSlot::Primary, 1, 0.0, false);
    effects.clear();
    app.step_search(false, &mut effects);
    assert_eq!(app.active_pane().active_page, 0);
    assert_eq!(app.search.status_badge().as_deref(), Some("1/4"));
    assert!(effects.is_empty());

    // Past the last hit, `n` wraps to the first with a Warn toast.
    app.jump_to_page(SplitSlot::Primary, 3, 0.999, false);
    effects.clear();
    app.step_search(true, &mut effects);
    assert_eq!(app.active_pane().active_page, 0);
    assert!(effects.iter().any(|e| matches!(
        e,
        EngineEffect::Toast(t) if t.severity == NotifySeverity::Info && t.title == "Search wrapped"
    )));

    // Before the first hit, `N` wraps to the last.
    app.jump_to_page(SplitSlot::Primary, 0, 0.0, false);
    effects.clear();
    app.step_search(false, &mut effects);
    assert_eq!(app.active_pane().active_page, 3);
    assert!(effects.iter().any(|e| matches!(
        e,
        EngineEffect::Toast(t) if t.severity == NotifySeverity::Info && t.title == "Search wrapped"
    )));
}

#[test]
fn test_persist_and_jumplist_use_anchor_page_pair() {
    let tmp = TempDir::new().unwrap();
    let (mut app, _rx) = make_test_app(&tmp);
    let pdf = tmp.path().join("persist_pair.pdf");
    write_text_pdf(&pdf, &["P1", "P2", "P3", "P4"]);
    let bid = app.open_path_in_slot(&pdf, SplitSlot::Primary).unwrap();
    let path = app.buffers.get(bid).unwrap().path.clone();

    // Simulate a stale/divergent `active_page` (largest-visible slice)
    // while the anchor still points at page 1, norm_y 0.25 (B-POS1).
    app.jump_to_page(SplitSlot::Primary, 1, 0.25, false);
    app.active_pane_mut().active_page = 3;
    app.persist_pane_doc_state(SplitSlot::Primary);
    assert_eq!(app.saved_docs.get(&path).unwrap().page, 1);
    assert_eq!(app.saved_docs.get(&path).unwrap().norm_y, 0.25);

    // The jumplist origin for a recorded jump is the anchor pair too.
    app.jump_to_page(SplitSlot::Primary, 2, 0.0, true);
    let has_origin = app.active_pane().jumplist.entries().iter().any(|e| {
        if let JumpTarget::Document { page, norm_y, .. } = e {
            *page == 1 && (*norm_y - 0.25).abs() < 1e-6
        } else {
            false
        }
    });
    assert!(
        has_origin,
        "jumplist origin must use anchor anchor_page+norm_y"
    );

    // Paged turns persist too (Q8): saved page was 2 after the recorded
    // jump above; turning back to row 1 must rewrite it to 1.
    assert_eq!(app.saved_docs.get(&path).unwrap().page, 2);
    app.jump_to_page(SplitSlot::Primary, 0, 0.0, false);
    app.turn_row(SplitSlot::Primary, 1);
    assert_eq!(app.active_pane().anchor.anchor_page, 1);
    assert_eq!(app.saved_docs.get(&path).unwrap().page, 1);
}

#[test]
fn test_turn_row_at_boundary_is_noop() {
    let tmp = TempDir::new().unwrap();
    let (mut app, _rx) = make_test_app(&tmp);
    let pdf = tmp.path().join("turn_boundary.pdf");
    write_text_pdf(&pdf, &["P1", "P2", "P3"]);
    app.open_path_in_slot(&pdf, SplitSlot::Primary).unwrap();

    // On the last row, turning forward must not snap the anchor to 0.0.
    app.jump_to_page(SplitSlot::Primary, 2, 0.5, false);
    app.turn_row(SplitSlot::Primary, 1);
    assert_eq!(app.active_pane().anchor.anchor_page, 2);
    assert_eq!(app.active_pane().anchor.norm_y, 0.5);
    assert_eq!(app.active_pane().active_page, 2);

    // Likewise at the first row turning backward.
    app.jump_to_page(SplitSlot::Primary, 0, 0.5, false);
    app.turn_row(SplitSlot::Primary, -1);
    assert_eq!(app.active_pane().anchor.anchor_page, 0);
    assert_eq!(app.active_pane().anchor.norm_y, 0.5);
}

#[test]
fn test_picker_delete_word_multibyte_whitespace() {
    let tmp = TempDir::new().unwrap();
    let (mut app, _rx) = make_test_app(&tmp);
    app.open_picker(PickerSource::Search);

    // NBSP (2 bytes) and em-space (3 bytes) must not panic `C-w` slicing.
    if let Some(p) = &mut app.picker {
        p.query = "alpha\u{00A0}beta".to_owned();
    }
    app.picker_delete_word();
    assert_eq!(app.picker.as_ref().unwrap().query, "alpha\u{00A0}");

    if let Some(p) = &mut app.picker {
        p.query = "alpha\u{2003}beta".to_owned();
    }
    app.picker_delete_word();
    assert_eq!(app.picker.as_ref().unwrap().query, "alpha\u{2003}");
}

#[test]
fn test_search_soft_hyphen_map_and_ligature_dedup() {
    let bx = |ch: char, rect_norm: [f32; 4], line_idx: usize| TextCharBox {
        ch,
        rect_norm,
        block_idx: 0,
        line_idx,
    };

    // B-S3: U+00AD is 2 bytes; removing it at a soft line break must pop
    // 2 byte-map entries or later hits shift by one glyph.
    let shy = PageTextData {
        chars: vec![
            bx('a', [0.02, 0.10, 0.04, 0.12], 0),
            bx('b', [0.04, 0.10, 0.06, 0.12], 0),
            bx('\u{00AD}', [0.06, 0.10, 0.08, 0.12], 0),
            bx('c', [0.02, 0.14, 0.04, 0.16], 1),
            bx('d', [0.04, 0.14, 0.06, 0.16], 1),
        ],
    };
    let hits = search_page_normalized(0, &shy, "cd");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].line_rects, vec![[0.02, 0.14, 0.06, 0.16]]);

    // B-S4: ligature-internal duplicate hits share a char span/rect.
    let one_lig = PageTextData {
        chars: vec![bx('\u{FB00}', [0.1, 0.1, 0.2, 0.12], 0)],
    };
    assert_eq!(search_page_normalized(0, &one_lig, "f").len(), 1);

    let two_lig = PageTextData {
        chars: vec![
            bx('\u{FB00}', [0.1, 0.1, 0.2, 0.12], 0),
            bx('\u{FB00}', [0.2, 0.1, 0.3, 0.12], 0),
        ],
    };
    let hits = search_page_normalized(0, &two_lig, "ff");
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].line_rects, vec![[0.1, 0.1, 0.2, 0.12]]);
    assert_eq!(hits[1].line_rects, vec![[0.2, 0.1, 0.3, 0.12]]);
}

#[test]
fn test_float_jump_without_target_keeps_pipe_card() {
    let tmp = TempDir::new().unwrap();
    let (mut app, _rx) = make_test_app(&tmp);
    let pane_id = app.active_pane().id;
    app.float = Some(FloatSurfaceState {
        pane_id,
        tier: FloatTier::Tier3Focused,
        anchor_pane_rect: [0.0, 0.0, 480.0, 20.0],
        preferred_w: 480.0,
        preferred_h: 360.0,
        hover_seq: 0,
        pointer_over_link: false,
        pointer_over_card: false,
        payload: FloatPayload::PipeOutput {
            title: "pipe".to_owned(),
            source_page: 0,
            lines: vec!["out".to_owned()],
            scroll_line: 0,
            full_text: "out".to_owned(),
        },
    });
    // Q18: PipeOutput has no jump target; Enter must not destroy the card.
    app.handle_float_jump();
    assert!(app.float.is_some());
}
