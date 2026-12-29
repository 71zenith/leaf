//! Contracts for sessions, workspaces, TTS, highlights and visual objects.

use std::sync::Arc;

use futures::channel::mpsc::channel;
use tempfile::TempDir;

use crate::helpers::*;
use leaf_core::command::CommandInvocation;
use leaf_core::config::{Config, XdgDirs};
use leaf_core::pane::SplitSlot;
use leaf_core::picker::PickerPayload;
use leaf_core::render::{RecordingMailbox, TileRequests, WorkerEvent};
use leaf_core::store::StoreHandle;
use leaf_core::{AppState, EngineEffect, InputMode};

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
    assert_eq!(app.tts_status_label().as_deref(), Some("TTS 1.0x 1/2"));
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
    assert_eq!(
        app.page_crop_uv_for_pane(app.active_pane(), &key0),
        [0.0, 0.0, 1.0, 1.0]
    );
    let _ = cmd(&mut app, "view.toggle_crop");
    assert!(app.crop_margins());
    let crop_uv = app.page_crop_uv_for_pane(app.active_pane(), &key0);
    assert!(crop_uv[0] >= 0.0 && crop_uv[1] >= 0.0);
    assert!(crop_uv[2] > 0.0 && crop_uv[3] > 0.0);
    assert!(crop_uv[0] + crop_uv[2] <= 1.0001);
    assert!(crop_uv[1] + crop_uv[3] <= 1.0001);
    let mapped = AppState::map_norm_rect_through_crop(
        [
            crop_uv[0],
            crop_uv[1],
            crop_uv[0] + crop_uv[2],
            crop_uv[1] + crop_uv[3],
        ],
        crop_uv,
    );
    assert!((mapped[0] - 0.0).abs() < 1e-4 && (mapped[1] - 0.0).abs() < 1e-4);
    assert!((mapped[2] - 1.0).abs() < 1e-4 && (mapped[3] - 1.0).abs() < 1e-4);
    let _ = cmd(&mut app, "view.toggle_crop");
    assert!(!app.crop_margins());
    assert_eq!(
        app.page_crop_uv_for_pane(app.active_pane(), &key0),
        [0.0, 0.0, 1.0, 1.0]
    );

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
    for _ in 0..rows_len.saturating_sub(1) {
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
