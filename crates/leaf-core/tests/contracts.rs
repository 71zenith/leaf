//! Contract suite pinning intended public behavior: config layering, keymap, EPUB
//! overrides, navigation/search/visual/picker/library/store. Pure logic is unit-tested in `src/`.

use std::io::Write;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine as _;
use futures::channel::mpsc::{Receiver, channel};
use tempfile::TempDir;
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

use leaf_core::buffer::ReloadEpoch;
use leaf_core::command::CommandInvocation;
use leaf_core::config::{Config, XdgDirs};
use leaf_core::keymap::{KeyResolution, KeyResolver, KeyTrie};
use leaf_core::pane::SplitSlot;
use leaf_core::picker::{PickerEdit, PickerPayload, PickerSource};
use leaf_core::render::{RecordingMailbox, TileId, TileRequest, TileRequests, WorkerEvent};
use leaf_core::store::{SavedDocState, StoreHandle};
use leaf_core::{AppState, EngineEffect, InputMode, NotifySeverity};

fn write_text_pdf(path: &Path, page_texts: &[&str]) {
    let mut objects: Vec<String> = Vec::new();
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

fn make_app(tmp: &TempDir) -> (AppState, Receiver<WorkerEvent>) {
    make_app_with_config(tmp, Config::default())
}

fn make_app_with_config(tmp: &TempDir, config: Config) -> (AppState, Receiver<WorkerEvent>) {
    let xdg = XdgDirs::from_root(tmp.path());
    for d in [
        &xdg.config_dir,
        &xdg.data_dir,
        &xdg.state_dir,
        &xdg.cache_dir,
    ] {
        std::fs::create_dir_all(d).unwrap();
    }
    let (tx, rx) = channel(64);
    (AppState::new(xdg, config, tx), rx)
}

fn cmd(app: &mut AppState, name: &str) -> Vec<EngineEffect> {
    app.enqueue_command(CommandInvocation::new(name));
    app.process_commands();
    app.drain_pending_effects()
}

fn pump_until(
    app: &mut AppState,
    rx: &mut Receiver<WorkerEvent>,
    done: impl Fn(&AppState) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !done(app) && Instant::now() < deadline {
        match rx.try_recv() {
            Ok(ev) => {
                app.handle_worker_event(ev);
                // Events during a pump are not asserted on; discard them so they cannot
                // leak into the next `cmd` drain.
                let _ = app.drain_pending_effects();
            }
            Err(_) => std::thread::sleep(Duration::from_millis(5)),
        }
    }
    assert!(done(app), "timed out waiting for worker events");
}

fn feed_trie(trie: &KeyTrie, mode: InputMode, seq: &str) -> Option<String> {
    let mut resolver = KeyResolver::default();
    let mut last = None;
    for tok in seq.split_whitespace() {
        match resolver.feed(tok, trie, mode) {
            KeyResolution::Matched { commands, count: _ } => {
                last = Some(commands[0].name.clone());
            }
            KeyResolution::Pending { .. } => {}
            other => return Some(format!("unbound:{other:?}")),
        }
    }
    last
}

#[test]
fn defaults_parse_and_epub_css_gate() {
    let cfg = Config::default();
    // Enabled (default): minimal user CSS (margin + white paper only).
    let css = cfg.raw.epub.build_user_css();
    assert!(css.contains("@page") && css.contains("#ffffff"), "{css}");
    assert!(!css.contains("line-height"), "{css}");

    // Disabled: publisher CSS wins entirely.
    let off = Config::from_toml_str(Some("[epub]\nenabled = false\n"), None).unwrap();
    assert!(off.raw.epub.build_user_css().is_empty());
    assert!(!off.raw.epub.enabled);

    // Font override field round-trips.
    let named =
        Config::from_toml_str(Some("[epub]\nfont_family = \"Charis SIL\"\n"), None).unwrap();
    assert_eq!(named.raw.epub.font_family, "Charis SIL");
}

#[test]
fn global_keymap_layers_under_modes() {
    let cfg = Config::default();
    let trie = KeyTrie::from_config(&cfg.raw);
    // Shared SPC leader resolves in normal/welcome/library...
    for mode in [InputMode::Normal, InputMode::Welcome, InputMode::Library] {
        assert_eq!(
            feed_trie(&trie, mode, "SPC t q").as_deref(),
            Some("view.settings_menu"),
            "{mode:?}"
        );
        assert_eq!(
            feed_trie(&trie, mode, "SPC q q").as_deref(),
            Some("app.quit"),
            "{mode:?}"
        );
    }
    // ...but not in magnify (own minimal map).
    let magnify = feed_trie(&trie, InputMode::Magnify, "SPC t q");
    assert_ne!(magnify.as_deref(), Some("view.settings_menu"));

    // Mode-specific binding overrides the global one on collision.
    let custom = Config::from_toml_str(
        Some(
            "[keymap.global]\n\"SPC x\" = \"view.toggle_zen\"\n\
             [keymap.normal]\n\"SPC x\" = \"view.toggle_shader\"\n",
        ),
        None,
    )
    .unwrap();
    let trie2 = KeyTrie::from_config(&custom.raw);
    assert_eq!(
        feed_trie(&trie2, InputMode::Normal, "SPC x").as_deref(),
        Some("view.toggle_shader")
    );
    assert_eq!(
        feed_trie(&trie2, InputMode::Welcome, "SPC x").as_deref(),
        Some("view.toggle_zen")
    );
}

#[test]
fn configurable_sections_parse() {
    let cfg = Config::from_toml_str(
        Some(
            "[mouse]\nright_click = \"peek\"\nmagnify_click_exit = false\n\
             [render]\nworker_threads = 3\nprefetch_pages = 6\n\
             [dict]\nmax_phrase_words = 3\n\
             [general]\nwhich_key_enabled = false\n\
             [picker]\nlive_preview = false\n\
             [theme.font_sizes]\nchrome = 19.0\npicker = 17.0\noverlay = 15.0\ncaption = 14.0\n\
             [keymap.visual_remap]\n\"j\" = \"k\"\n",
        ),
        None,
    )
    .unwrap();
    assert_eq!(
        cfg.raw.mouse.right_click,
        leaf_core::config::MouseClickAction::Peek
    );
    assert!(!cfg.raw.mouse.magnify_click_exit);
    assert_eq!(cfg.raw.render.worker_threads, 3);
    assert_eq!(cfg.raw.render.prefetch_pages, 6);
    assert_eq!(cfg.raw.dict.max_phrase_words, 3);
    assert!(!cfg.raw.general.which_key_enabled);
    assert!(!cfg.raw.general.which_key_enabled);
    assert!(!cfg.raw.picker.live_preview);
    assert_eq!(cfg.raw.theme.font_sizes.chrome, 19.0);
    assert_eq!(cfg.raw.theme.font_sizes.picker_marginalia(), 15.0);
    assert_eq!(cfg.raw.theme.font_sizes.notify_title(), 16.0);
    assert_eq!(cfg.raw.theme.font_sizes.caption, 14.0);
    assert_eq!(
        cfg.raw.keymap.visual_remap.get("j").map(|s| s.as_str()),
        Some("k")
    );
}

#[test]
fn open_navigate_and_jumplist() {
    let tmp = TempDir::new().unwrap();
    let (mut app, _rx) = make_app(&tmp);
    let pdf = tmp.path().join("nav.pdf");
    write_text_pdf(
        &pdf,
        &[
            "Page one alpha",
            "Page two bravo",
            "Page three charlie",
            "Page four delta",
        ],
    );
    app.open_path_in_slot(&pdf, SplitSlot::Primary).unwrap();
    assert_eq!(app.active_pane().active_page, 0);

    // Sequential turns don't record jumplist entries.
    app.turn_row(SplitSlot::Primary, 1);
    assert_eq!(app.active_pane().active_page, 1);

    // A recorded jump (goto last) is reversible with jump_back to its origin page.
    let _ = cmd(&mut app, "nav.goto_last");
    assert_eq!(app.active_pane().active_page, 3);
    let _ = cmd(&mut app, "nav.jump_back");
    assert_eq!(app.active_pane().active_page, 1);
}

#[test]
fn search_streaming_and_wrap() {
    let tmp = TempDir::new().unwrap();
    let (mut app, mut rx) = make_app(&tmp);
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
    pump_until(&mut app, &mut rx, |a| a.search().done);
    assert_eq!(app.search().hits.len(), 2);
    assert_eq!(app.search().hits[0].page_idx, 0);
    assert_eq!(app.search().hits[1].page_idx, 2);

    // Stepping past the last hit wraps to the first with a toast, drained from the queue.
    app.jump_to_page(SplitSlot::Primary, 2, 0.999, false);
    app.step_search(true);
    let effects = app.drain_pending_effects();
    assert_eq!(app.active_pane().active_page, 0);
    assert!(effects.iter().any(|e| matches!(
        e,
        EngineEffect::Toast(t) if t.severity == NotifySeverity::Info && t.title == "Search wrapped"
    )));
}

#[test]
fn visual_motion_yank_and_remap() {
    let tmp = TempDir::new().unwrap();
    let (mut app, _rx) = make_app(&tmp);
    let pdf = tmp.path().join("visual.pdf");
    write_text_pdf(&pdf, &["alpha bravo charlie"]);
    app.open_path_in_slot(&pdf, SplitSlot::Primary).unwrap();

    let _ = cmd(&mut app, "visual.enter");
    assert_eq!(app.mode(), InputMode::Visual);
    app.on_visual_key("l");
    let idx_after_l = app.visual().as_ref().unwrap().cursor.idx;
    assert!(idx_after_l > 0, "l should move the caret right");

    // Char-select to the word end, then yank: clipboard effect plus counted toast.
    app.on_visual_key("v");
    app.on_visual_key("e");
    app.on_visual_key("y");
    let effs = app.drain_pending_effects();
    assert!(effs.iter().any(|e| matches!(
        e,
        EngineEffect::CopyToClipboard(s) if !s.is_empty()
    )));
    assert!(
        app.toasts()
            .items()
            .iter()
            .any(|t| t.title == "Yanked selection" && t.body.contains("chars"))
    );

    // Remapped key: with l->h, `l` at line start goes nowhere.
    let tmp2 = TempDir::new().unwrap();
    let cfg = Config::from_toml_str(Some("[keymap.visual_remap]\n\"l\" = \"h\"\n"), None).unwrap();
    let (mut app2, _rx2) = make_app_with_config(&tmp2, cfg);
    let pdf2 = tmp2.path().join("visual2.pdf");
    write_text_pdf(&pdf2, &["alpha bravo"]);
    app2.open_path_in_slot(&pdf2, SplitSlot::Primary).unwrap();
    let _ = cmd(&mut app2, "visual.enter");
    app2.on_visual_key("l");
    assert_eq!(app2.visual().as_ref().unwrap().cursor.idx, 0);
}

#[test]
fn library_pseudo_buffer_parking() {
    let tmp = TempDir::new().unwrap();
    let (mut app, _rx) = make_app(&tmp);
    let pdf = tmp.path().join("pseudo.pdf");
    write_text_pdf(&pdf, &["pseudo buffer page"]);
    app.open_path_in_slot(&pdf, SplitSlot::Primary).unwrap();
    // Enough saved docs that scroll 123 fits (restore clamps to fit).
    for i in 0..40 {
        let extra = tmp.path().join(format!("pseudo-extra-{i}.pdf"));
        write_text_pdf(&extra, &["extra"]);
        app.open_path_in_slot(&extra, SplitSlot::Primary).unwrap();
    }

    let _ = cmd(&mut app, "library.open");
    assert!(app.active_pane().library().is_some());
    {
        let lib = app.active_pane_mut().library_mut().unwrap();
        lib.filter_query = "pseudo".to_owned();
        lib.scroll_y = 123.0;
    }
    let _ = cmd(&mut app, "buffer.close");
    assert!(app.active_pane().buffer_id.is_some());
    assert!(app.active_pane().library().is_none());

    // Buffers picker lists the pseudo-buffers.
    let _ = cmd(&mut app, "picker.buffers");
    let picker = app.picker().expect("buffers picker open");
    assert!(
        picker
            .candidates
            .iter()
            .any(|c| matches!(c.payload, PickerPayload::Library))
    );
    assert!(
        picker
            .candidates
            .iter()
            .any(|c| matches!(c.payload, PickerPayload::Welcome))
    );
    let lib_idx = picker
        .candidates
        .iter()
        .position(|c| matches!(c.payload, PickerPayload::Library))
        .unwrap();
    app.picker_mut().unwrap().selected = lib_idx;
    app.commit_picker(false);
    let lib = app.active_pane().library().expect("library restored");
    assert_eq!(lib.filter_query, "pseudo", "parked filter preserved");
    assert_eq!(lib.scroll_y, 123.0, "parked scroll preserved");
}

#[test]
fn async_epub_open_completes() {
    let tmp = TempDir::new().unwrap();
    let (mut app, mut rx) = make_app(&tmp);
    let epub = tmp.path().join("book.epub");
    write_reflow_epub(&epub);
    app.open_path_on_worker_in_slot(&epub, SplitSlot::Primary)
        .unwrap();
    pump_until(&mut app, &mut rx, |a| a.active_pane().buffer_id.is_some());
    assert!(app.active_pane().buffer_id.is_some());
}

#[test]
fn store_delete_persists() {
    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("state.db");
    let doc_path = tmp.path().join("deleted.pdf");
    {
        let (store, _) = StoreHandle::open_and_load(&db_path).expect("open store");
        store.save_doc_debounced(SavedDocState {
            canonical_path: doc_path.clone(),
            title: "Deleted".to_owned(),
            format: "PDF".to_owned(),
            page: 0,
            norm_y: 0.0,
            norm_x: 0.0,
            zoom_mode: leaf_core::pane::ZoomMode::FitWidth,
            overrides: Default::default(),
            last_opened: 1_700_005_000,
            total_pages: 3,
            pace_samples: vec![],
        });
        store.flush_sync();
        store.delete_doc_state(doc_path.clone());
        store.flush_sync();
    }
    let (_store2, reloaded) = StoreHandle::open_and_load(&db_path).expect("reopen store");
    assert!(
        !reloaded.docs.contains_key(&doc_path),
        "deleted doc must stay deleted after reopen"
    );
}

#[test]
fn picker_actions_are_commands() {
    let tmp = TempDir::new().unwrap();
    let (mut app, _rx) = make_app(&tmp);
    let pdf = tmp.path().join("picker-cmds.pdf");
    write_text_pdf(&pdf, &["page one", "page two"]);
    app.open_path_in_slot(&pdf, SplitSlot::Primary).unwrap();

    let _ = cmd(&mut app, "picker.commands");
    assert!(app.picker().is_some());
    let before = app.picker().unwrap().selected;
    let _ = cmd(&mut app, "picker.next");
    assert_eq!(app.picker().unwrap().selected, before + 1);
    let _ = cmd(&mut app, "picker.prev");
    assert_eq!(app.picker().unwrap().selected, before);

    app.update_picker_query("nav scroll".to_owned());
    let _ = cmd(&mut app, "picker.delete_word");
    assert_eq!(app.picker().unwrap().query, "nav ");
    let _ = cmd(&mut app, "picker.clear_query");
    assert_eq!(app.picker().unwrap().query, "");
    let _ = cmd(&mut app, "picker.cancel");
    assert!(app.picker().is_none());

    let _ = cmd(&mut app, "picker.buffers");
    assert!(app.picker().is_some());
    let _ = cmd(&mut app, "picker.confirm");
    assert!(app.picker().is_none());
}

#[test]
fn stale_tile_rasters_never_reach_the_gpu() {
    let tmp = TempDir::new().unwrap();
    let (mut app, _rx) = make_app(&tmp);
    let pdf = tmp.path().join("tiles.pdf");
    write_text_pdf(&pdf, &["page one", "page two"]);
    app.open_path_in_slot(&pdf, SplitSlot::Primary).unwrap();

    let buffer_id = app.active_pane().buffer_id.unwrap();
    let epoch = app.buffers().get(buffer_id).unwrap().reload_epoch;
    let pane_id = app.active_pane().id;
    let stale = TileId {
        buffer_id,
        reload_epoch: ReloadEpoch(epoch.0 + 1),
        page_idx: 0,
        zoom_bucket: 100,
    };
    let live = TileId {
        buffer_id,
        reload_epoch: epoch,
        page_idx: 0,
        zoom_bucket: 100,
    };
    let rgba: Arc<[u8]> = Arc::from(vec![255u8; 4]);

    app.handle_worker_event(WorkerEvent::TileRendered {
        pane_id,
        tile_id: stale,
        width: 1,
        height: 1,
        rgba: Arc::clone(&rgba),
    });
    let effects = app.drain_pending_effects();
    assert!(
        !effects
            .iter()
            .any(|e| matches!(e, EngineEffect::UploadTile { .. }))
    );
    assert!(app.tiles().get_cached(&stale).is_none());

    app.handle_worker_event(WorkerEvent::TileRendered {
        pane_id,
        tile_id: live,
        width: 1,
        height: 1,
        rgba,
    });
    let effects = app.drain_pending_effects();
    assert!(effects.iter().any(|e| matches!(
        e,
        EngineEffect::UploadTile { tile_id, .. } if *tile_id == live
    )));
    assert!(app.tiles().get_cached(&live).is_some());
}

#[test]
fn with_parts_records_tile_requests_and_uses_the_injected_clock() {
    let tmp = TempDir::new().unwrap();
    let xdg = XdgDirs::from_root(tmp.path());
    let (tx, _rx) = channel(64);
    let (clock, clock_handle) = leaf_core::clock::test_clock();
    let recording = Arc::new(RecordingMailbox::new());
    let tile_requests: Arc<dyn TileRequests> = recording.clone();
    let mut app = AppState::with_parts(
        xdg,
        Config::default(),
        tx,
        clock_handle,
        tile_requests,
        None,
    );

    let pdf = tmp.path().join("seams.pdf");
    write_text_pdf(&pdf, &["page one", "page two"]);
    app.open_path_in_slot(&pdf, SplitSlot::Primary).unwrap();

    let visible = recording
        .take_requests()
        .into_iter()
        .find_map(|request| match request {
            TileRequest::SetPane { visible, .. } if !visible.is_empty() => Some(visible),
            _ => None,
        })
        .expect("opening a document schedules visible tiles");
    let pane_id = visible[0].pane_id;
    let tile_id = visible[0].tile_id;

    app.handle_worker_event(WorkerEvent::RenderFailed {
        pane_id,
        tile_id,
        error: "boom".to_owned(),
    });
    let _ = recording.take_requests();
    app.schedule_renders_for_pane_id(pane_id);
    let requests = recording.take_requests();
    let retried = requests.iter().any(|request| match request {
        TileRequest::SetPane { visible, .. } => visible.iter().any(|job| job.tile_id == tile_id),
        _ => false,
    });
    assert!(!retried, "failed tile must be suppressed before backoff");

    clock.advance(Duration::from_secs(6));
    let _ = recording.take_requests();
    app.schedule_renders_for_pane_id(pane_id);
    let requests = recording.take_requests();
    let retried = requests.iter().any(|request| match request {
        TileRequest::SetPane { visible, .. } => visible.iter().any(|job| job.tile_id == tile_id),
        _ => false,
    });
    assert!(
        retried,
        "failed tile retries once the injected clock passes backoff"
    );
}

#[test]
fn gpu_residency_tracks_uploads_and_emits_clear_all() {
    let tmp = TempDir::new().unwrap();
    let (mut app, _rx) = make_app(&tmp);
    let pdf = tmp.path().join("residency.pdf");
    write_text_pdf(&pdf, &["page one", "page two"]);
    app.open_path_in_slot(&pdf, SplitSlot::Primary).unwrap();
    let pane_id = app.active_pane().id;
    let buffer_id = app.active_pane().buffer_id.unwrap();
    let epoch = app.buffers().get(buffer_id).unwrap().reload_epoch;
    app.set_pane_viewport_deferring_rerender(pane_id, 800.0, 600.0, false);
    let live = TileId {
        buffer_id,
        reload_epoch: epoch,
        page_idx: 0,
        zoom_bucket: 100,
    };
    let rgba: Arc<[u8]> = Arc::from(vec![255u8; 4]);

    app.handle_worker_event(WorkerEvent::TileRendered {
        pane_id,
        tile_id: live,
        width: 1,
        height: 1,
        rgba,
    });
    let effects = app.drain_pending_effects();
    assert!(effects.iter().any(|e| matches!(
        e,
        EngineEffect::UploadTile { tile_id, .. } if *tile_id == live
    )));

    // Staging with no new tiles must not re-upload already resident tiles.
    app.stage_visible_gpu_tiles(false);
    assert!(
        !app.drain_pending_effects()
            .iter()
            .any(|e| matches!(e, EngineEffect::UploadTile { .. }))
    );

    // Changing scale factor empties the CPU cache and emits ClearAllTiles + TileEvicted.
    app.set_scale_factor(2.0);
    let effects = app.drain_pending_effects();
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, EngineEffect::ClearAllTiles))
    );
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, EngineEffect::TileEvicted(ids) if ids.contains(&live)))
    );
}

#[test]
fn sync_pane_viewports_and_global_pointer_release_handle_dual_panes() {
    let tmp = TempDir::new().unwrap();
    let (mut app, _rx) = make_app(&tmp);
    let pdf = tmp.path().join("dual.pdf");
    write_text_pdf(&pdf, &["alpha bravo charlie"]);
    app.open_path_in_slot(&pdf, SplitSlot::Primary).unwrap();
    app.split_active();
    app.open_path_in_slot(&pdf, SplitSlot::Secondary).unwrap();

    let _ = app.sync_pane_viewports([0.0, 0.0, 1000.0, 600.0], 4.0, false);
    let (pw, ph) = app.layout().active_pane(SplitSlot::Primary).last_viewport;
    let (sw, sh) = app.layout().active_pane(SplitSlot::Secondary).last_viewport;
    assert!(
        (pw + sw - 1000.0).abs() <= 4.0,
        "widths sum near bounds: {pw} + {sw}"
    );
    assert!((ph - 596.0).abs() < 0.01);
    assert!((sh - 596.0).abs() < 0.01);

    // Visual drag released outside the window terminates the drag origin.
    let _ = cmd(&mut app, "visual.enter");
    let pane_id = app.active_pane().id;
    app.on_pane_pointer_down(pane_id, (20.0, 20.0));
    assert!(app.has_pointer_drag_origin());
    app.on_global_pointer_release((5000.0, 5000.0), [0.0, 0.0, 1000.0, 600.0], 4.0);
    assert!(!app.has_pointer_drag_origin());
}

#[test]
fn handle_key_press_and_wheel_route_picker_and_library_filter_in_core() {
    use leaf_core::keymap::{LogicalKey, ModifiersState, NamedKey, RawKeyInput};

    let key = |k: LogicalKey, modifiers: ModifiersState| RawKeyInput {
        physical_code: None,
        key: k,
        modifiers,
        is_repeat: false,
    };
    let plain = ModifiersState::default();
    let ctrl = ModifiersState {
        control: true,
        ..Default::default()
    };

    let tmp = TempDir::new().unwrap();
    let (mut app, _rx) = make_app(&tmp);
    let pdf = tmp.path().join("input.pdf");
    write_text_pdf(&pdf, &["alpha bravo"]);
    app.open_path_in_slot(&pdf, SplitSlot::Primary).unwrap();
    let pane_id = app.active_pane().id;

    // Picker wheel accumulation: fractional deltas wait until |accum| >= 1.0.
    let _ = cmd(&mut app, "picker.commands");
    assert!(app.picker().is_some());
    let before = app.picker().unwrap().selected;
    app.handle_wheel_scroll(pane_id, 0.0, 0.4);
    assert_eq!(app.picker().unwrap().selected, before);
    app.handle_wheel_scroll(pane_id, 0.0, 0.7);
    assert_ne!(app.picker().unwrap().selected, before);
    assert!(app.handle_key_press(&key(LogicalKey::Named(NamedKey::Escape), plain)));
    assert!(app.picker().is_none());

    // Library filter key editing via handle_key_press.
    let _ = cmd(&mut app, "library.open");
    assert!(app.active_pane().is_library());
    let _ = cmd(&mut app, "library.filter");
    assert!(app.is_library_filter_editing());
    app.handle_key_press(&key(LogicalKey::Character("a".to_owned()), plain));
    app.handle_key_press(&key(LogicalKey::Character("b".to_owned()), plain));
    app.handle_key_press(&key(LogicalKey::Named(NamedKey::Backspace), plain));
    app.handle_key_press(&key(LogicalKey::Character("w".to_owned()), ctrl));
    assert!(app.handle_key_press(&key(LogicalKey::Named(NamedKey::Escape), plain)));
    assert!(!app.is_library_filter_editing());
}

#[test]
fn open_library_clears_stale_pane_tile_requests() {
    let tmp = TempDir::new().unwrap();
    let xdg = XdgDirs::from_root(tmp.path());
    let (tx, _rx) = channel(64);
    let (_clock, clock_handle) = leaf_core::clock::test_clock();
    let recording = Arc::new(RecordingMailbox::new());
    let tile_requests: Arc<dyn TileRequests> = recording.clone();
    let mut app = AppState::with_parts(
        xdg,
        Config::default(),
        tx,
        clock_handle,
        tile_requests,
        None,
    );

    let pdf = tmp.path().join("lib-replace.pdf");
    write_text_pdf(&pdf, &["page one"]);
    app.open_path_in_slot(&pdf, SplitSlot::Primary).unwrap();
    let pane_id = app.active_pane().id;
    let _ = recording.take_requests();

    app.open_library_in_active_pane();
    let requests = recording.take_requests();
    assert!(
        requests
            .iter()
            .any(|req| matches!(req, TileRequest::ClearPane(id) if *id == pane_id)),
        "expected ClearPane({pane_id:?}) in {requests:?}"
    );
}

#[test]
fn start_search_without_open_buffer_keeps_query_clean() {
    let tmp = TempDir::new().unwrap();
    let (mut app, _rx) = make_app(&tmp);
    assert!(app.active_pane().buffer_id.is_none());

    app.start_search_with_options("needle".to_owned(), false, false);
    assert!(app.search().query.is_empty());
    assert!(app.search().buffer_id.is_none());
}

#[test]
fn config_source_persists_across_reload_and_cli_page_jump() {
    let tmp = TempDir::new().unwrap();
    let alt_cfg_path = tmp.path().join("alt.toml");
    std::fs::write(
        &alt_cfg_path,
        "[view]\nzen_mode = false\n[render]\nprefetch_pages = 7\n",
    )
    .unwrap();
    let alt_cfg = Config::load_from_path(&alt_cfg_path).unwrap();
    let (mut app, _rx) = make_app_with_config(&tmp, alt_cfg);
    app.set_config_source(leaf_core::ConfigSource::File(alt_cfg_path.clone()));
    assert_eq!(app.config().raw.render.prefetch_pages, 7);

    std::fs::write(&alt_cfg_path, "[render]\nprefetch_pages = 9\n").unwrap();
    app.reload_config().unwrap();
    assert_eq!(app.config().raw.render.prefetch_pages, 9);

    app.set_config_source(leaf_core::ConfigSource::NoConfig);
    app.reload_config().unwrap();
    assert_eq!(
        app.config().raw.render.prefetch_pages,
        Config::default().raw.render.prefetch_pages
    );

    let pdf = tmp.path().join("pages.pdf");
    write_text_pdf(&pdf, &["one", "two", "three"]);
    app.open_path_in_slot(&pdf, SplitSlot::Primary).unwrap();
    assert!(app.jump_to_page_spec("2"));
    assert_eq!(app.active_pane().active_page, 1);
    assert!(!app.jump_to_page_spec("99"));

    app.set_zen_mode(true);
    assert!(app.zen_mode());
}

#[test]
fn tts_lifecycle_advances_sentences_pages_and_stops_on_close() {
    use leaf_core::tts::{RecordedTtsCall, RecordingTtsBackend, TtsEvent, TtsPlaybackState};

    let tmp = TempDir::new().unwrap();
    let (mut app, _rx) = make_app(&tmp);
    let backend = Arc::new(RecordingTtsBackend::new());
    app.set_tts_backend(backend.clone());

    let pdf = tmp.path().join("tts.pdf");
    write_text_pdf(
        &pdf,
        &["First sentence. Second sentence.", "Next page here."],
    );
    app.open_path_in_slot(&pdf, SplitSlot::Primary).unwrap();
    let pane_id = app.active_pane().id;
    let buffer_id = app.active_pane().buffer_id.unwrap();
    let _ = pane_id;

    // Start TTS on page 0.
    let _ = cmd(&mut app, "tts.toggle");
    assert_eq!(app.tts_playback_state(), TtsPlaybackState::Playing);
    assert_eq!(app.tts_status_label().as_deref(), Some("TTS 1.0x"));
    let calls = backend.take_calls();
    let seq1 = calls
        .iter()
        .find_map(|c| match c {
            RecordedTtsCall::Start { seq, text, .. } => {
                assert!(text.contains("First sentence."));
                Some(*seq)
            }
            _ => None,
        })
        .expect("expected Start call");
    assert!(
        calls
            .iter()
            .any(|c| matches!(c, RecordedTtsCall::Prefetch { text, .. } if text.contains("Second sentence."))),
        "expected Prefetch for second sentence in {calls:?}"
    );

    // Highlight rects exist for the spoken sentence on page 0.
    let key0 = app.buffers().get(buffer_id).unwrap().page_key(0);
    assert!(!app.tts_highlight_rects(&key0).is_empty());

    // Pause and resume.
    let _ = cmd(&mut app, "tts.toggle");
    assert_eq!(app.tts_playback_state(), TtsPlaybackState::Paused);
    assert_eq!(app.tts_status_label().as_deref(), Some("TTS PAUSED"));
    let _ = cmd(&mut app, "tts.toggle");
    assert_eq!(app.tts_playback_state(), TtsPlaybackState::Playing);
    let _ = backend.take_calls();

    // Advance sentence on finish, then across to page 1.
    app.handle_worker_event(WorkerEvent::Tts(TtsEvent::SentenceFinished { seq: seq1 }));
    let calls = backend.take_calls();
    let seq2 = calls
        .iter()
        .find_map(|c| match c {
            RecordedTtsCall::Start { seq, text, .. } => {
                assert!(text.contains("Second sentence."));
                Some(*seq)
            }
            _ => None,
        })
        .expect("expected Start call");
    app.handle_worker_event(WorkerEvent::Tts(TtsEvent::SentenceFinished { seq: seq2 }));
    assert_eq!(app.active_pane().active_page, 1);

    // Speed adjustment clamps cleanly to 0.5..=2.0.
    for _ in 0..20 {
        let _ = cmd(&mut app, "tts.speed_up");
    }
    assert_eq!(app.config().raw.tts.speed, 2.0);
    for _ in 0..30 {
        let _ = cmd(&mut app, "tts.speed_down");
    }
    assert_eq!(app.config().raw.tts.speed, 0.5);

    // Volume adjustment clamps cleanly to 0.0..=2.0.
    for _ in 0..20 {
        let _ = cmd(&mut app, "tts.volume_up");
    }
    assert_eq!(app.config().raw.tts.volume, 2.0);
    for _ in 0..30 {
        let _ = cmd(&mut app, "tts.volume_down");
    }
    assert_eq!(app.config().raw.tts.volume, 0.0);

    // Closing the spoken buffer stops TTS.
    let _ = cmd(&mut app, "pane.close");
    assert_eq!(app.tts_playback_state(), TtsPlaybackState::Stopped);
    assert!(app.tts_status_label().is_none());
}

#[test]
fn library_double_click_uses_clock_and_wheel_zoom_respects_picker() {
    let tmp = TempDir::new().unwrap();
    let xdg = XdgDirs::from_root(tmp.path());
    let (tx, _rx) = channel(64);
    let (clock, clock_handle) = leaf_core::clock::test_clock();
    let tile_requests: Arc<dyn TileRequests> = Arc::new(RecordingMailbox::new());
    let mut app = AppState::with_parts(
        xdg,
        Config::default(),
        tx,
        clock_handle,
        tile_requests,
        None,
    );

    let pdf = tmp.path().join("dblclick.pdf");
    write_text_pdf(&pdf, &["hello world"]);
    app.open_path_in_slot(&pdf, SplitSlot::Primary).unwrap();
    let key = leaf_core::library::local_book_key(&pdf);
    let pane_id = app.active_pane().id;

    // Wheel zoom while picker is open is a no-op.
    let _ = cmd(&mut app, "picker.commands");
    assert!(app.picker().is_some());
    let zoom_before = app.active_pane().effective_view().zoom_mode;
    app.handle_wheel_zoom(pane_id, 2.0, (100.0, 100.0));
    assert_eq!(app.active_pane().effective_view().zoom_mode, zoom_before);
    let _ = cmd(&mut app, "picker.cancel");

    // Library double-click within 380ms opens the book; spaced clicks do not.
    app.open_library_in_active_pane();
    assert!(app.active_pane().is_library());
    app.on_library_item_click(pane_id, &key);
    assert!(app.active_pane().is_library());
    clock.advance(std::time::Duration::from_millis(500));
    app.on_library_item_click(pane_id, &key);
    assert!(app.active_pane().is_library());
    clock.advance(std::time::Duration::from_millis(200));
    app.on_library_item_click(pane_id, &key);
    assert!(!app.active_pane().is_library());
}

#[test]
fn background_cli_buffer_and_session_restore() {
    let tmp = TempDir::new().unwrap();
    let pdf1 = tmp.path().join("one.pdf");
    let pdf2 = tmp.path().join("two.pdf");
    let pdf3 = tmp.path().join("three.pdf");
    write_text_pdf(&pdf1, &["one"]);
    write_text_pdf(&pdf2, &["two"]);
    write_text_pdf(&pdf3, &["three"]);

    let mut cfg = Config::default();
    cfg.raw.general.restore_session = true;

    let xdg = XdgDirs::from_root(tmp.path());
    let (store, _init) = StoreHandle::open_and_load(&xdg.state_db()).expect("open store");
    let (tx, _rx) = channel(64);
    let (_clock, clock_handle) = leaf_core::clock::test_clock();
    let mut app = AppState::with_parts(
        xdg.clone(),
        cfg.clone(),
        tx,
        clock_handle,
        Arc::new(RecordingMailbox::new()),
        Some(store),
    );
    app.open_path_in_slot(&pdf1, SplitSlot::Primary).unwrap();
    app.split_active();
    app.open_path_in_slot(&pdf2, SplitSlot::Secondary).unwrap();
    let bg_id = app.open_background_buffer(&pdf3).unwrap();
    assert!(app.buffers().get(bg_id).is_some());
    assert_eq!(
        app.buffers()
            .get(app.active_pane().buffer_id.unwrap())
            .unwrap()
            .path,
        std::fs::canonicalize(&pdf2).unwrap()
    );
    app.shutdown_flush();

    let (tx2, _rx2) = channel(64);
    let mut restored = AppState::new(xdg, cfg, tx2);
    restored.restore_last_session();
    assert!(restored.layout().is_dual());
    assert_eq!(
        restored
            .buffers()
            .get(restored.active_pane().buffer_id.unwrap())
            .unwrap()
            .path,
        std::fs::canonicalize(&pdf2).unwrap()
    );
}

#[test]
fn crop_margins_and_sync_scroll_contracts() {
    let tmp = TempDir::new().unwrap();
    let (mut app, _rx) = make_app(&tmp);
    let pdf = tmp.path().join("crop-sync.pdf");
    write_text_pdf(&pdf, &["page one text", "page two text", "page three text"]);
    let bid = app.open_path_in_slot(&pdf, SplitSlot::Primary).unwrap();
    let key0 = app.buffers().get(bid).unwrap().page_key(0);

    // Margin crop starts off and returns full page UV.
    assert!(!app.crop_margins());
    assert_eq!(app.page_crop_uv(&key0), [0.0, 0.0, 1.0, 1.0]);
    let _ = cmd(&mut app, "view.toggle_crop");
    assert!(app.crop_margins());
    let _ = cmd(&mut app, "view.toggle_crop");
    assert!(!app.crop_margins());
    assert_eq!(app.page_crop_uv(&key0), [0.0, 0.0, 1.0, 1.0]);

    // Sync scroll mirrors turn_row across both panes in Dual layout.
    app.split_active();
    app.set_active_slot(SplitSlot::Primary);
    assert!(!app.sync_scroll());
    let _ = cmd(&mut app, "pane.toggle_sync_scroll");
    assert!(app.sync_scroll());
    app.turn_row(SplitSlot::Primary, 1);
    assert_eq!(app.layout().active_pane(SplitSlot::Primary).active_page, 1);
    assert_eq!(
        app.layout().active_pane(SplitSlot::Secondary).active_page,
        1
    );
}

#[test]
fn highlights_add_persist_and_export_markdown() {
    let tmp = TempDir::new().unwrap();
    let (mut app, _rx) = make_app(&tmp);
    let pdf = tmp.path().join("hl.pdf");
    write_text_pdf(&pdf, &["Highlight this sentence."]);
    let bid = app.open_path_in_slot(&pdf, SplitSlot::Primary).unwrap();
    let _ = app.ensure_page_text(bid, 0);

    // Enter visual mode, select the line, and save highlight with a note.
    let _ = cmd(&mut app, "visual.enter");
    app.on_visual_key("v");
    app.on_visual_key("$");
    app.highlight_add("Key takeaway".to_owned());
    assert!(!app.highlight_rects_for_page(bid, 0).is_empty());

    // Export emits CopyToClipboard containing the quote and note.
    let effects = cmd(&mut app, "highlight.export");
    assert!(
        effects.iter().any(|e| matches!(
            e,
            EngineEffect::CopyToClipboard(md)
                if md.contains("Highlight") && md.contains("Key takeaway")
        )),
        "expected CopyToClipboard markdown in {effects:?}"
    );

    // Highlighting cleared the selection and exited visual mode.
    assert_eq!(app.mode(), InputMode::Normal);

    // Visual `H` highlights a new selection and exits visual mode.
    let _ = cmd(&mut app, "visual.enter_line");
    app.on_visual_key("H");
    assert_eq!(app.mode(), InputMode::Normal);
    assert_eq!(app.highlight_rects_for_page(bid, 0).len(), 2);

    // `highlight.remove` drops the most recent highlight on the current page.
    let _ = cmd(&mut app, "highlight.remove");
    assert_eq!(app.highlight_rects_for_page(bid, 0).len(), 1);
    let _ = cmd(&mut app, "highlight.remove");
    assert!(app.highlight_rects_for_page(bid, 0).is_empty());
}

#[test]
fn closed_split_discards_late_document_opened() {
    use leaf_core::buffer::{DocFormat, DocumentMetadataSnapshot, PageSizePt};

    let tmp = TempDir::new().unwrap();
    let (mut app, _rx) = make_app(&tmp);
    let pdf1 = tmp.path().join("primary.pdf");
    write_text_pdf(&pdf1, &["Primary page."]);
    let primary_bid = app.open_path_in_slot(&pdf1, SplitSlot::Primary).unwrap();

    // Open a split and start an async open in the secondary pane.
    app.split_active();
    let secondary_id = app.layout().active_pane(SplitSlot::Secondary).id;
    let fake_epub = tmp.path().join("late.epub");
    std::fs::write(&fake_epub, b"placeholder").unwrap();
    app.open_path_on_worker_in_slot(&fake_epub, SplitSlot::Secondary)
        .unwrap();

    // Close the secondary split before the async open completes.
    app.set_active_slot(SplitSlot::Secondary);
    let _ = cmd(&mut app, "pane.close");
    assert!(!app.layout().is_dual());
    assert_eq!(
        app.layout().active_pane(SplitSlot::Primary).buffer_id,
        Some(primary_bid)
    );

    // Late completion for the closed pane must be discarded, not overwrite primary.
    let snapshot = DocumentMetadataSnapshot {
        format: DocFormat::Epub,
        title: "Late".to_owned(),
        page_sizes: vec![PageSizePt {
            width: 480.0,
            height: 680.0,
            measured: true,
        }],
        page_labels: vec![None],
        toc: Vec::new(),
        cbz_remap: None,
    };
    app.handle_worker_event(WorkerEvent::DocumentOpened {
        slot: SplitSlot::Secondary,
        pane_id: secondary_id,
        path: fake_epub,
        request_seq: 1,
        result: Ok(snapshot),
    });

    assert_eq!(
        app.layout().active_pane(SplitSlot::Primary).buffer_id,
        Some(primary_bid)
    );
}

#[test]
fn legacy_removed_config_keys_are_ignored_cleanly() {
    let legacy = r#"
[floats]
version_width = 500.0
pipe_height = 400.0

[keymap.filter]
"ESC" = "cancel"

[view]
edge_scroll_px = 40.0
min_zoom = 0.08
shader = "sepia"
preserve_images = true

[theme.font_sizes]
header_title = 20.0
chrome = 19.0
"#;
    let cfg = Config::from_toml_str(Some(legacy), None).expect("legacy keys ignored cleanly");
    assert_eq!(cfg.raw.view.shader, leaf_core::pane::ShaderMode::Sepia);
    assert!(cfg.raw.view.preserve_images);
    assert_eq!(cfg.raw.theme.font_sizes.chrome, 19.0);
}

#[test]
fn chapter_jumps_visual_paragraph_tts_resume_and_unified_pickers() {
    use leaf_core::buffer::TocEntry;
    use leaf_core::tts::{RecordedTtsCall, RecordingTtsBackend};

    let tmp = TempDir::new().unwrap();
    let (mut app, _rx) = make_app(&tmp);
    let backend = Arc::new(RecordingTtsBackend::new());
    app.set_tts_backend(backend.clone());

    let pdf = tmp.path().join("chapters.pdf");
    write_text_pdf(
        &pdf,
        &[
            "First sentence. Second sentence.",
            "Chapter two body.",
            "Chapter three body.",
        ],
    );
    let bid = app.open_path_in_slot(&pdf, SplitSlot::Primary).unwrap();
    app.buffers_mut().get_mut(bid).unwrap().toc = vec![
        TocEntry {
            title: "Ch 1".to_owned(),
            page_idx: 0,
            norm_y: 0.0,
            depth: 0,
        },
        TocEntry {
            title: "Ch 2".to_owned(),
            page_idx: 1,
            norm_y: 0.0,
            depth: 0,
        },
        TocEntry {
            title: "Ch 3".to_owned(),
            page_idx: 2,
            norm_y: 0.0,
            depth: 0,
        },
    ];

    // Chapter jumps (`]]` / `[[`).
    let _ = cmd(&mut app, "nav.next_chapter");
    assert_eq!(app.active_pane().active_page, 1);
    let _ = cmd(&mut app, "nav.next_chapter");
    assert_eq!(app.active_pane().active_page, 2);
    let _ = cmd(&mut app, "nav.prev_chapter");
    assert_eq!(app.active_pane().active_page, 1);
    let _ = cmd(&mut app, "nav.prev_chapter");
    assert_eq!(app.active_pane().active_page, 0);

    // Visual paragraph text object (`ip`) selects the full block and highlights/yanks it.
    let _ = cmd(&mut app, "visual.enter");
    app.on_visual_key("i");
    app.on_visual_key("p");
    app.highlight_add("note".to_owned());
    assert_eq!(app.highlight_rects_for_page(bid, 0).len(), 1);
    app.escape();

    // Unified Annotations picker lists both bookmarks and highlights.
    app.enqueue_command(CommandInvocation::new("mark.set").with_args(vec!["a".to_owned()]));
    app.process_commands();
    let _ = app.drain_pending_effects();
    let _ = cmd(&mut app, "picker.annotations");
    let picker = app.picker().expect("annotations picker open");
    assert!(
        picker
            .candidates
            .iter()
            .any(|c| matches!(c.payload, PickerPayload::Bookmark(_)))
    );
    assert!(
        picker
            .candidates
            .iter()
            .any(|c| matches!(c.payload, PickerPayload::Highlight(_)))
    );
    let _ = cmd(&mut app, "picker.cancel");

    // TTS resume: advance to sentence 1, stop, toggle again -> resumes at sentence 1.
    let _ = cmd(&mut app, "tts.toggle");
    let _ = backend.take_calls();
    let _ = cmd(&mut app, "tts.next");
    let _ = backend.take_calls();
    let _ = cmd(&mut app, "tts.stop");
    let _ = backend.take_calls();
    let _ = cmd(&mut app, "tts.toggle");
    let calls = backend.take_calls();
    assert!(
        calls
            .iter()
            .any(|c| matches!(c, RecordedTtsCall::Start { text, .. } if text.contains("Second sentence."))),
        "expected TTS to resume at Second sentence, got {calls:?}"
    );
    let _ = cmd(&mut app, "tts.stop");

    // Shader cycles through Sepia cleanly and preserve_images toggles.
    app.enqueue_command(
        CommandInvocation::new("view.set").with_args(vec!["shader".to_owned(), "sepia".to_owned()]),
    );
    app.process_commands();
    let _ = app.drain_pending_effects();
    assert_eq!(
        app.active_pane().effective_view().shader,
        leaf_core::pane::ShaderMode::Sepia
    );
    let initial_preserve = app.active_pane().effective_view().preserve_images;
    let _ = cmd(&mut app, "view.toggle_preserve_images");
    assert_eq!(
        app.active_pane().effective_view().preserve_images,
        !initial_preserve
    );
    let _ = cmd(&mut app, "view.toggle_preserve_images");
    // Enabling preserve_images under Dark/Sepia populates cached_page_images without pressing `f`.
    let page_key = app.buffers().get(bid).unwrap().page_key(0);
    assert!(app.cached_page_images(&page_key).is_some());
}

#[test]
fn sessions_workspaces_diff_highlight_colors_tts_and_visual_objects() {
    use leaf_core::highlights::HighlightColor;
    use leaf_core::tts::{RecordedTtsCall, RecordingTtsBackend};

    let tmp = TempDir::new().unwrap();
    let (mut app, _rx) = make_app(&tmp);
    let backend = Arc::new(RecordingTtsBackend::new());
    app.set_tts_backend(backend.clone());

    let pdf_a = tmp.path().join("doc_a.pdf");
    write_text_pdf(
        &pdf_a,
        &[
            "Alpha (quoted text) here. Second sentence.",
            "Page two alpha unique line.",
            "Page three content.",
            "Page four content.",
        ],
    );
    let pdf_b = tmp.path().join("doc_b.pdf");
    write_text_pdf(
        &pdf_b,
        &[
            "Alpha (quoted text) here. Different ending.",
            "Page two beta changed line.",
        ],
    );

    let bid_a = app.open_path_in_slot(&pdf_a, SplitSlot::Primary).unwrap();

    // Reading sessions: auto-start by default, then toggle/pause/stats.
    assert!(app.session_status_label().is_some());
    let _ = cmd(&mut app, "session.toggle");
    assert!(app.session_status_label().is_none());
    app.enqueue_command(CommandInvocation::new("session.toggle").with_args(vec!["25".to_owned()]));
    app.process_commands();
    let _ = app.drain_pending_effects();
    assert!(
        app.session_status_label()
            .is_some_and(|l| l.starts_with("SESS "))
    );
    let _ = cmd(&mut app, "session.pause");
    assert_eq!(app.session_status_label().as_deref(), Some("SESS PAUSED"));
    let _ = cmd(&mut app, "session.pause");
    assert!(
        app.session_status_label()
            .is_some_and(|l| l.starts_with("SESS ") && l != "SESS PAUSED")
    );
    let _ = cmd(&mut app, "session.stats");
    assert!(app.float().is_some());
    app.escape();
    let _ = cmd(&mut app, "session.toggle");
    assert!(app.session_status_label().is_none());

    // Quick Settings h/l adjusts TTS speed/volume without closing the menu.
    use leaf_core::float::FloatPayload;
    use leaf_core::keymap::{LogicalKey, ModifiersState, RawKeyInput};
    let _ = cmd(&mut app, "view.settings_menu");
    assert!(matches!(
        app.float().map(|f| &f.payload),
        Some(FloatPayload::SettingsMenu { .. })
    ));
    let key = |k: &str| RawKeyInput {
        physical_code: None,
        key: LogicalKey::Character(k.to_owned()),
        modifiers: ModifiersState::default(),
        is_repeat: false,
    };
    let rows_len = match app.float().map(|f| &f.payload) {
        Some(FloatPayload::SettingsMenu { rows, .. }) => rows.len(),
        _ => panic!("expected SettingsMenu"),
    };
    for _ in 0..(rows_len + 2) {
        let _ = app.handle_key_press(&key("j"));
    }
    let vol_before = app.config().raw.tts.volume;
    let _ = app.handle_key_press(&key("l"));
    assert!(matches!(
        app.float().map(|f| &f.payload),
        Some(FloatPayload::SettingsMenu { .. })
    ));
    assert!(app.config().raw.tts.volume > vol_before);
    let _ = app.handle_key_press(&key("h"));
    assert!((app.config().raw.tts.volume - vol_before).abs() < 1e-4);
    app.escape();

    // Navigation % jump and search toggles (case + whole-word).
    app.enqueue_command(
        CommandInvocation::new("nav.goto_percent").with_args(vec!["50".to_owned()]),
    );
    app.process_commands();
    let _ = app.drain_pending_effects();
    assert!(app.active_pane().active_page >= 1);
    app.jump_to_page(SplitSlot::Primary, 0, 0.0, false);

    let _ = cmd(&mut app, "search.toggle_whole_word");
    let _ = cmd(&mut app, "search.toggle_case");

    // Visual text objects (`i(` / `is`) + marks (`m<a-z>` / `'<a-z>`) + multi-color highlights.
    let _ = cmd(&mut app, "visual.enter");
    app.on_visual_key("m");
    app.on_visual_key("a");
    app.on_visual_key("i");
    app.on_visual_key("s");
    app.highlight_add_colored(HighlightColor::Blue, "key sentence".to_owned());
    let colored = app.colored_highlight_rects_for_page(bid_a, 0);
    assert_eq!(colored.len(), 1);
    assert_eq!(colored[0].1, HighlightColor::Blue);
    app.on_visual_key("'");
    app.on_visual_key("a");
    app.escape();

    // Persistent workspaces + Workspaces picker + Smart Document Diff.
    app.split_active();
    let _bid_b = app.open_path_in_slot(&pdf_b, SplitSlot::Secondary).unwrap();
    app.enqueue_command(
        CommandInvocation::new("workspace.save").with_args(vec!["review".to_owned()]),
    );
    app.process_commands();
    let _ = app.drain_pending_effects();
    assert!(app.workspaces().contains_key("review"));

    let _ = cmd(&mut app, "picker.workspaces");
    assert!(app.picker().is_some());
    let _ = cmd(&mut app, "picker.cancel");

    // TTS prefetch & paragraph skip.
    app.focus_pane(app.layout().active_pane(SplitSlot::Primary).id);
    let _ = cmd(&mut app, "tts.toggle");
    let calls = backend.take_calls();
    assert!(
        calls
            .iter()
            .any(|c| matches!(c, RecordedTtsCall::Start { .. })),
        "expected TTS start call, got {calls:?}"
    );
    let _ = cmd(&mut app, "tts.next_paragraph");
    let _ = cmd(&mut app, "tts.stop");

    // UX commands and config tunables: session, highlight color, pickers, chrome, :set.
    let _ = cmd(&mut app, "session.toggle");
    assert!(app.session_status_label().is_some());
    let _ = cmd(&mut app, "session.toggle");
    assert!(app.session_status_label().is_none());

    let _ = cmd(&mut app, "highlight.set_color");
    assert_eq!(
        app.colored_highlight_rects_for_page(bid_a, 0)[0].1,
        HighlightColor::Red
    );

    let hdr_before = app.config().raw.view.show_header;
    let _ = cmd(&mut app, "view.toggle_header");
    assert_eq!(app.config().raw.view.show_header, !hdr_before);
    let _ = cmd(&mut app, "view.toggle_header");

    let st_before = app.config().raw.view.show_statusline;
    let _ = cmd(&mut app, "view.toggle_statusline");
    assert_eq!(app.config().raw.view.show_statusline, !st_before);
    let _ = cmd(&mut app, "view.toggle_statusline");

    let pb_before = app.config().raw.view.show_progress_bar;
    let _ = cmd(&mut app, "view.toggle_progress_bar");
    assert_eq!(app.config().raw.view.show_progress_bar, !pb_before);
    let _ = cmd(&mut app, "view.toggle_progress_bar");

    let _ = cmd(&mut app, "file.copy_path");

    for (k, v) in [
        ("search.whole_word", "true"),
        ("highlight_color", "green"),
        ("dict.ocr_pipe", "ocr_ja"),
    ] {
        app.enqueue_command(
            CommandInvocation::new("view.set").with_args(vec![k.to_owned(), v.to_owned()]),
        );
    }
    app.process_commands();
    let _ = app.drain_pending_effects();
    assert!(app.config().raw.search.whole_word);
    assert_eq!(app.config().raw.view.highlight_color, HighlightColor::Green);
    assert_eq!(app.config().raw.dict.ocr_pipe, "ocr_ja");

    // Distinct base0E purple, filtered export, session history, theme switcher,
    // rules crop/sync, and --print-default-config.
    let cfg = Config::default();
    assert_ne!(cfg.palette.base0e, cfg.palette.base04);
    assert!(matches!(
        leaf_core::cli::parse_args(["--print-default-config"]),
        Ok(leaf_core::cli::CliAction::PrintDefaultConfig(_))
    ));
    let _ = cmd(&mut app, "picker.themes");
    assert!(app.picker().is_some());
    let _ = cmd(&mut app, "picker.cancel");

    let _ = cmd(&mut app, "session.toggle");
    let _ = cmd(&mut app, "session.toggle");
    let _ = cmd(&mut app, "session.stats");
    assert!(app.float().is_some());
    app.escape();

    let rule_toml = "[[rules]]\npattern = \"*.pdf\"\ncrop_margins = true\nsync_scroll = true\n";
    let rule_cfg = Config::from_toml_str(Some(rule_toml), None).unwrap();
    assert_eq!(
        rule_cfg.crop_margins_override_for_path(Some(std::path::Path::new("book.pdf"))),
        Some(true)
    );
    assert_eq!(
        rule_cfg.sync_scroll_override_for_path(Some(std::path::Path::new("book.pdf"))),
        Some(true)
    );
}

/// RC4-40 (`/R 2`) encrypted PDF with user password "secret" and one page.
const ENCRYPTED_PDF_B64: &str = concat!(
    "JVBERi0xLjQKMSAwIG9iago8PCAvVHlwZSAvQ2F0YWxvZyAvUGFnZXMgMiAwIFIgPj4KZW5kb2JqCjIg",
    "MCBvYmoKPDwgL1R5cGUgL1BhZ2VzIC9LaWRzIFs0IDAgUl0gL0NvdW50IDEgPj4KZW5kb2JqCjMgMCBv",
    "YmoKPDwgL1R5cGUgL0ZvbnQgL1N1YnR5cGUgL1R5cGUxIC9CYXNlRm9udCAvSGVsdmV0aWNhID4+CmVu",
    "ZG9iago0IDAgb2JqCjw8IC9UeXBlIC9QYWdlIC9QYXJlbnQgMiAwIFIgL01lZGlhQm94IFswIDAgNTk1",
    "IDg0Ml0gL1Jlc291cmNlcyA8PCAvRm9udCA8PCAvRjEgMyAwIFIgPj4gPj4gL0NvbnRlbnRzIDUgMCBS",
    "ID4+CmVuZG9iago1IDAgb2JqCjw8IC9MZW5ndGggNDIgPj4Kc3RyZWFtCga4lyIJhfj5p6zv5pHeQpg9",
    "fMK8MdTquVKpxIxqS/ev9FuGei1lYBbD0GVuZHN0cmVhbQplbmRvYmoKNiAwIG9iago8PCAvRmlsdGVy",
    "IC9TdGFuZGFyZCAvViAxIC9SIDIgL08gPDkyZmUwZjQ0NTRhZDRjOTY0NDY5M2YzM2MwN2NiNTRmNTg3",
    "ZGNlMWUyNjgyZmU5ZWNlYTYxMDdhMWVmNjMwZGQ+IC9VIDw5MDJkNmMwZDZiNzdhZGVmOTdjYTFjNzFl",
    "NDkzMDhjNjEzYjkxN2IyYWQ2ZWY3MTFhMGNiNDEwNzM3OTk0MzYwPiAvUCAtNCA+PgplbmRvYmoKeHJl",
    "ZgowIDcKMDAwMDAwMDAwMCA2NTUzNSBmIAowMDAwMDAwMDA5IDAwMDAwIG4gCjAwMDAwMDAwNTggMDAw",
    "MDAgbiAKMDAwMDAwMDExNSAwMDAwMCBuIAowMDAwMDAwMTg1IDAwMDAwIG4gCjAwMDAwMDAzMTEgMDAw",
    "MDAgbiAKMDAwMDAwMDQwMiAwMDAwMCBuIAp0cmFpbGVyCjw8IC9TaXplIDcgL1Jvb3QgMSAwIFIgL0Vu",
    "Y3J5cHQgNiAwIFIgL0lEIFs8MzAzMTMyMzMzNDM1MzYzNzM4Mzk2MTYyNjM2NDY1NjY+IDwzMDMxMzIz",
    "MzM0MzUzNjM3MzgzOTYxNjI2MzY0NjU2Nj5dID4+CnN0YXJ0eHJlZgo1OTcKJSVFT0YK",
);

fn write_encrypted_pdf(path: &Path) {
    std::fs::write(
        path,
        base64::engine::general_purpose::STANDARD
            .decode(ENCRYPTED_PDF_B64)
            .unwrap(),
    )
    .unwrap();
}

#[test]
fn encrypted_pdf_prompts_for_password_and_unlocks_after_a_wrong_attempt() {
    let tmp = TempDir::new().unwrap();
    let (mut app, _rx) = make_app(&tmp);
    let pdf = tmp.path().join("locked.pdf");
    write_encrypted_pdf(&pdf);

    app.open_path_in_slot_auto(&pdf, SplitSlot::Primary)
        .unwrap();
    let picker = app.picker().expect("password picker should open");
    assert_eq!(picker.source, PickerSource::Password);
    assert!(picker.source.masks_query());
    assert!(app.active_pane().buffer_id.is_none());

    app.edit_picker_query(PickerEdit::Insert("wrong".to_owned()));
    let wrong_effects = cmd(&mut app, "picker.confirm");
    assert_eq!(app.picker().unwrap().source, PickerSource::Password);
    assert!(app.picker().unwrap().query.is_empty());
    assert!(app.active_pane().buffer_id.is_none());
    assert!(
        wrong_effects
            .iter()
            .any(|e| matches!(e, EngineEffect::Toast(t) if t.severity == NotifySeverity::Error))
    );

    app.edit_picker_query(PickerEdit::Insert("secret".to_owned()));
    let unlock_effects = cmd(&mut app, "picker.confirm");
    assert!(app.picker().is_none());
    let buffer_id = app
        .active_pane()
        .buffer_id
        .expect("buffer should attach after unlock");
    assert_eq!(app.buffers().get(buffer_id).unwrap().page_count(), 1);
    assert!(
        !unlock_effects
            .iter()
            .any(|e| matches!(e, EngineEffect::Toast(t) if t.severity == NotifySeverity::Error))
    );
}

#[test]
fn canceling_the_password_prompt_leaves_no_buffer() {
    let tmp = TempDir::new().unwrap();
    let (mut app, _rx) = make_app(&tmp);
    let pdf = tmp.path().join("locked.pdf");
    write_encrypted_pdf(&pdf);

    app.open_path_in_slot_auto(&pdf, SplitSlot::Primary)
        .unwrap();
    assert!(matches!(
        app.picker().map(|p| p.source),
        Some(PickerSource::Password)
    ));
    let _ = cmd(&mut app, "picker.cancel");
    assert!(app.picker().is_none());
    assert!(app.active_pane().buffer_id.is_none());
}

#[test]
fn worker_open_password_required_prompts_and_unlocks() {
    let tmp = TempDir::new().unwrap();
    let (mut app, mut rx) = make_app(&tmp);
    let pdf = tmp.path().join("locked.pdf");
    write_encrypted_pdf(&pdf);

    app.open_path_on_worker_in_slot(&pdf, SplitSlot::Primary)
        .unwrap();
    pump_until(&mut app, &mut rx, |app| app.picker().is_some());
    assert_eq!(app.picker().unwrap().source, PickerSource::Password);

    app.edit_picker_query(PickerEdit::Insert("secret".to_owned()));
    let _ = cmd(&mut app, "picker.confirm");
    assert!(app.picker().is_none());
    let buffer_id = app.active_pane().buffer_id.unwrap();
    assert_eq!(app.buffers().get(buffer_id).unwrap().page_count(), 1);
}
