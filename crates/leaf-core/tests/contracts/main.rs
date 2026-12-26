//! Contract suite pinning intended public behavior: config layering, keymap, EPUB
//! overrides, navigation/search/visual/picker/library/store. Pure logic is unit-tested in `src/`.

mod helpers;
mod password;
mod session;

use std::sync::Arc;
use std::time::Duration;

use futures::channel::mpsc::channel;
use tempfile::TempDir;

use crate::helpers::*;
use leaf_core::buffer::ReloadEpoch;
use leaf_core::config::{Config, XdgDirs};
use leaf_core::keymap::KeyTrie;
use leaf_core::pane::SplitSlot;
use leaf_core::picker::PickerPayload;
use leaf_core::render::{RecordingMailbox, TileId, TileRequest, TileRequests, WorkerEvent};
use leaf_core::store::{SavedDocState, StoreHandle};
use leaf_core::{AppState, EngineEffect, InputMode, NotifySeverity};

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

    // Library filter opens the unified Library search picker modal.
    let _ = cmd(&mut app, "library.open");
    assert!(app.active_pane().is_library());
    let _ = cmd(&mut app, "library.filter");
    assert_eq!(
        app.picker().as_ref().map(|p| p.source),
        Some(leaf_core::picker::PickerSource::Library)
    );
    app.handle_key_press(&key(LogicalKey::Character("a".to_owned()), plain));
    app.handle_key_press(&key(LogicalKey::Character("b".to_owned()), plain));
    app.handle_key_press(&key(LogicalKey::Named(NamedKey::Backspace), plain));
    app.handle_key_press(&key(LogicalKey::Character("w".to_owned()), ctrl));
    assert!(app.handle_key_press(&key(LogicalKey::Named(NamedKey::Escape), plain)));
    assert!(app.picker().is_none());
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
fn auto_scroll_toggles_steps_and_stops_on_manual_scroll_or_escape() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _rx) = make_app(&tmp);
    let pdf = tmp.path().join("autoscroll.pdf");
    write_text_pdf(&pdf, &["one", "two", "three", "four", "five"]);
    app.open_path_in_slot(&pdf, SplitSlot::Primary).unwrap();
    let _ = app.sync_pane_viewports([0.0, 0.0, 600.0, 400.0], 0.0, false);

    assert!(!app.is_auto_scrolling());
    assert!(!app.needs_frame_tick());

    app.toggle_auto_scroll();
    assert!(app.is_auto_scrolling());
    assert!(app.needs_frame_tick());

    let before_y = app.active_pane().anchor.norm_y;
    assert!(app.step_auto_scroll(0.05));
    let after_y = app.active_pane().anchor.norm_y;
    assert!(after_y > before_y);

    app.adjust_auto_scroll_speed(1.0);
    assert_eq!(app.config().raw.view.auto_scroll_speed_px, 60.0);
    app.adjust_auto_scroll_speed(-1.0);
    assert_eq!(app.config().raw.view.auto_scroll_speed_px, 45.0);

    // Manual scroll stops auto-scroll so it doesn't fight the user.
    app.scroll_pane_by(SplitSlot::Primary, 0.0, 20.0);
    assert!(!app.is_auto_scrolling());

    // Escape stops auto-scroll when no higher surface owns input.
    app.toggle_auto_scroll();
    assert!(app.is_auto_scrolling());
    app.escape();
    assert!(!app.is_auto_scrolling());

    // Repeated ticks advance smoothly across multiple page boundaries.
    app.toggle_auto_scroll();
    app.adjust_auto_scroll_speed(10.0); // 195 px/s
    let start_page = app.active_pane().active_page;
    let mut still = true;
    for _ in 0..400 {
        if !app.step_auto_scroll(0.05) {
            still = false;
            break;
        }
    }
    assert!(
        app.active_pane().active_page > start_page + 1,
        "auto-scroll should advance across multiple pages (start={start_page}, end={}, still={still})",
        app.active_pane().active_page
    );
}
