use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

fn write_minimal_pdf(path: &Path) {
    let mut doc = mupdf::pdf::PdfDocument::new();
    for _ in 0..3 {
        let _page = doc.new_page(mupdf::Size::A4).unwrap();
    }
    doc.save(path.to_str().unwrap()).unwrap();
}

use futures::channel::mpsc::channel;
use leaf_core::AppState;
use leaf_core::analytics::AnalyticsEngine;
use leaf_core::buffer::DocFormat;
use leaf_core::config::{Config, DiscordConfig, LibraryViewMode, XdgDirs};
use leaf_core::discord::{PresenceSnapshot, format_presence_payload};
use leaf_core::library::{
    LibraryFormat, LibraryState, SectionKind, build_library_items_and_sections,
    query_calibre_library,
};
use leaf_core::pane::PaneIdAllocator;
use leaf_core::store::{SavedDocState, StoreHandle};
use rusqlite::Connection;
use smallvec::smallvec;
use tempfile::TempDir;

#[test]
fn phase1_analytics_sqlite_persistence_roundtrip_and_ignore_rules() {
    let cfg = Config::from_toml_str(
        Some(
            r#"
[analytics]
enabled = true
statusline_eta = true
ignore_paths = ["**/private/**"]

[[rules]]
pattern = "**/secret.pdf"
analytics_ignore = true
"#,
        ),
        None,
    )
    .expect("valid config");
    assert!(cfg.is_analytics_ignored(std::path::Path::new("/docs/private/tax.pdf")));
    assert!(cfg.is_analytics_ignored(std::path::Path::new("/docs/secret.pdf")));
    assert!(!cfg.is_analytics_ignored(std::path::Path::new("/docs/public/novel.epub")));

    let dir = TempDir::new().expect("tempdir");
    let db_path = dir.path().join("state.db");
    let doc_path = dir.path().join("persisted.pdf");
    let mut alloc = PaneIdAllocator::default();
    let pane_id = alloc.alloc();
    let t0 = Instant::now();
    let ts0 = 1_700_004_000i64;

    {
        let (store, _) = StoreHandle::open_and_load(&db_path).expect("open store");
        store.save_doc_debounced(leaf_core::store::SavedDocState {
            canonical_path: doc_path.clone(),
            title: "Persisted".to_owned(),
            format: "PDF".to_owned(),
            page: 0,
            norm_y: 0.0,
            norm_x: 0.0,
            zoom_mode: leaf_core::pane::ZoomMode::FitWidth,
            overrides: Default::default(),
            last_opened: ts0,
            total_pages: 42,
            pace_samples: vec![],
        });
        store.flush_sync();

        let mut eng = AnalyticsEngine::default();
        for p in 0..6 {
            eng.on_page_or_buffer_change_at(
                pane_id,
                doc_path.clone(),
                DocFormat::Pdf,
                smallvec![p],
                p > 0,
                true,
                false,
                t0 + Duration::from_secs((p as u64) * 10),
                ts0 + (p as i64) * 10,
                Some(&store),
            );
        }
        eng.flush_on_shutdown_at(t0 + Duration::from_secs(60), ts0 + 60, Some(&store));
        store.flush_sync();
    }

    let (_store2, reloaded) = StoreHandle::open_and_load(&db_path).expect("reopen store");
    let doc_row = reloaded.docs.get(&doc_path).expect("saved doc present");
    assert_eq!(doc_row.total_pages, 42);
    // 4 pace samples: p0's dwell was stored non-sequential (opening arrival)
    // and is excluded; p1-p4 departures were sequential; p5 at shutdown is not paced.
    assert_eq!(doc_row.pace_samples.len(), 4);
    assert!(!reloaded.page_dwell.is_empty());
}

#[test]
fn delete_doc_state_persists_across_reopen() {
    // Regression: the v3 migration dropped reading_sessions; a stale
    // DELETE against it rolled back the whole delete transaction, so
    // deleted docs resurrected on restart.
    let dir = TempDir::new().expect("tempdir");
    let db_path = dir.path().join("state.db");
    let doc_path = dir.path().join("deleted.pdf");
    {
        let (store, _) = StoreHandle::open_and_load(&db_path).expect("open store");
        store.save_doc_debounced(leaf_core::store::SavedDocState {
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
fn phase2_discord_payload_formatting_hide_title_library_and_privacy() {
    let mut cfg = DiscordConfig {
        enabled: true,
        client_id: "12345".to_owned(),
        hide_title: false,
        show_library: false,
        debounce_secs: 15,
        ignore_paths: vec![],
    };

    let snap_with_ch = PresenceSnapshot::Document {
        file_path: PathBuf::from("/books/dune.epub"),
        title: "Dune".to_owned(),
        format: DocFormat::Epub,
        chapter: Some("Book II: Muad'Dib".to_owned()),
        page_1based: 120,
        total_pages: 600,
        pct: 20,
        session_start_ts: 1_700_000_000,
    };
    let p1 = format_presence_payload(&snap_with_ch, &cfg).expect("payload");
    assert_eq!(p1.details, "Dune");
    assert_eq!(
        p1.state.as_deref(),
        Some("Book II: Muad'Dib · p. 120/600 (20%)")
    );
    assert_eq!(p1.start_timestamp, Some(1_700_000_000));

    cfg.hide_title = true;
    let snap_no_ch = PresenceSnapshot::Document {
        file_path: PathBuf::from("/comics/akira.cbz"),
        title: "Akira".to_owned(),
        format: DocFormat::Cbz,
        chapter: None,
        page_1based: 12,
        total_pages: 40,
        pct: 30,
        session_start_ts: 1_700_000_500,
    };
    let p2 = format_presence_payload(&snap_no_ch, &cfg).expect("payload");
    assert_eq!(p2.details, "Reading a CBZ");
    assert_eq!(p2.state.as_deref(), Some("p. 12/40 (30%)"));

    assert!(format_presence_payload(&PresenceSnapshot::Library, &cfg).is_none());
    cfg.show_library = true;
    let lib_p = format_presence_payload(&PresenceSnapshot::Library, &cfg).expect("library payload");
    assert_eq!(lib_p.details, "Browsing Library");
    assert_eq!(lib_p.state, None);

    let full_cfg = Config::from_toml_str(
        Some(
            r#"
[discord]
enabled = true
ignore_paths = ["**/nsfw/**"]

[[rules]]
pattern = "**/diary.pdf"
discord_private = true
"#,
        ),
        None,
    )
    .expect("valid discord config");
    assert!(full_cfg.is_discord_private(std::path::Path::new("/home/user/nsfw/vol1.cbz")));
    assert!(full_cfg.is_discord_private(std::path::Path::new("/home/user/diary.pdf")));
    assert!(!full_cfg.is_discord_private(std::path::Path::new("/home/user/books/sicp.pdf")));
}

fn create_synthetic_calibre_db(root: &std::path::Path) -> (PathBuf, PathBuf, PathBuf) {
    std::fs::create_dir_all(root.join("Author/Beta1 (1)")).unwrap();
    std::fs::create_dir_all(root.join("Author/Beta2 (2)")).unwrap();
    std::fs::create_dir_all(root.join("Author/Alpha1 (3)")).unwrap();
    std::fs::create_dir_all(root.join("Author/SoloZ (4)")).unwrap();
    std::fs::create_dir_all(root.join("Author/SoloA (5)")).unwrap();

    let p_beta1 = root.join("Author/Beta1 (1)/beta1.epub");
    let p_beta2 = root.join("Author/Beta2 (2)/beta2.pdf");
    let p_alpha1 = root.join("Author/Alpha1 (3)/alpha1.cbz");
    std::fs::write(&p_beta1, b"epub").unwrap();
    std::fs::write(&p_beta2, b"%PDF-1.4").unwrap();
    std::fs::write(&p_alpha1, b"PK").unwrap();
    std::fs::write(root.join("Author/SoloZ (4)/soloz.pdf"), b"%PDF-1.4").unwrap();
    std::fs::write(root.join("Author/SoloA (5)/soloa.pdf"), b"%PDF-1.4").unwrap();

    // Minimal 400x600 cover.jpg for resize verification
    let img = image::RgbImage::from_fn(400, 600, |x, y| {
        image::Rgb([(x % 255) as u8, (y % 255) as u8, 128])
    });
    img.save(root.join("Author/Beta1 (1)/cover.jpg")).unwrap();

    let conn = Connection::open(root.join("metadata.db")).unwrap();
    conn.execute_batch(
        "
        CREATE TABLE books (id INTEGER PRIMARY KEY, title TEXT, path TEXT, series_index REAL);
        CREATE TABLE authors (id INTEGER PRIMARY KEY, name TEXT);
        CREATE TABLE series (id INTEGER PRIMARY KEY, name TEXT);
        CREATE TABLE books_authors_link (id INTEGER PRIMARY KEY, book INTEGER, author INTEGER);
        CREATE TABLE books_series_link (id INTEGER PRIMARY KEY, book INTEGER, series INTEGER);
        CREATE TABLE data (id INTEGER PRIMARY KEY, book INTEGER, format TEXT, name TEXT);

        INSERT INTO authors (id, name) VALUES (1, 'Ursula Le Guin'), (2, 'Gene Wolfe');
        INSERT INTO series (id, name) VALUES (10, 'beta saga'), (20, 'Alpha Chronicles');

        INSERT INTO books (id, title, path, series_index) VALUES
            (1, 'Second Volume', 'Author/Beta1 (1)', 2.0),
            (2, 'First Volume',  'Author/Beta2 (2)', 1.0),
            (3, 'Dawn Book',     'Author/Alpha1 (3)', 1.0),
            (4, 'Zeta Essay',    'Author/SoloZ (4)',  1.0),
            (5, 'Alpha Essay',   'Author/SoloA (5)',  1.0);

        INSERT INTO books_authors_link (id, book, author) VALUES
            (1, 1, 1), (2, 2, 1), (3, 3, 2), (4, 4, 2), (5, 5, 1);

        INSERT INTO books_series_link (id, book, series) VALUES
            (1, 1, 10), (2, 2, 10), (3, 3, 20);

        INSERT INTO data (id, book, format, name) VALUES
            (1, 1, 'EPUB', 'beta1'),
            (2, 2, 'PDF',  'beta2'),
            (3, 2, 'MOBI', 'beta2_ignored'),
            (4, 3, 'CBZ',  'alpha1'),
            (5, 4, 'PDF',  'soloz'),
            (6, 5, 'PDF',  'soloa');
        ",
    )
    .unwrap();

    (p_beta1, p_beta2, p_alpha1)
}

#[test]
fn phase3_library_calibre_merge_section_order_and_true_coverage() {
    let tmp = TempDir::new().unwrap();
    let calibre_root = tmp.path().join("Calibre");
    let (p_beta1, _p_beta2, _p_alpha1) = create_synthetic_calibre_db(&calibre_root);

    let calibre_books = query_calibre_library(&calibre_root).expect("query calibre");
    assert_eq!(calibre_books.len(), 5);

    // Local docs: one overlapping Calibre path (must NOT duplicate into Leaf Library),
    // one existing local file, one missing local file.
    let local_ok = tmp.path().join("local_paper.pdf");
    std::fs::write(&local_ok, b"%PDF-1.4").unwrap();
    let local_missing = tmp.path().join("gone_book.epub");
    let canon_beta1 = std::fs::canonicalize(&p_beta1).unwrap();

    let mut saved_docs = HashMap::new();
    saved_docs.insert(
        canon_beta1.clone(),
        SavedDocState {
            canonical_path: canon_beta1.clone(),
            title: "Second Volume".to_owned(),
            format: "EPUB".to_owned(),
            page: 2,
            norm_y: 0.0,
            norm_x: 0.0,
            zoom_mode: leaf_core::pane::ZoomMode::FitWidth,
            overrides: Default::default(),
            last_opened: 200,
            total_pages: 10,
            pace_samples: vec![],
        },
    );
    saved_docs.insert(
        local_ok.clone(),
        SavedDocState {
            canonical_path: local_ok.clone(),
            title: "Local Paper".to_owned(),
            format: "PDF".to_owned(),
            page: 4,
            norm_y: 0.0,
            norm_x: 0.0,
            zoom_mode: leaf_core::pane::ZoomMode::FitWidth,
            overrides: Default::default(),
            last_opened: 300,
            total_pages: 10,
            pace_samples: vec![],
        },
    );
    saved_docs.insert(
        local_missing.clone(),
        SavedDocState {
            canonical_path: local_missing.clone(),
            title: "Gone Book".to_owned(),
            format: "EPUB".to_owned(),
            page: 5,
            norm_y: 0.0,
            norm_x: 0.0,
            zoom_mode: leaf_core::pane::ZoomMode::FitWidth,
            overrides: Default::default(),
            last_opened: 150,
            total_pages: 10,
            pace_samples: vec![],
        },
    );

    // Give analytics true coverage of 6/10 pages on canon_beta1 (overrides page/total 2/10).
    let mut alloc = PaneIdAllocator::default();
    let pid = alloc.alloc();
    let mut analytics = AnalyticsEngine::default();
    let t0 = Instant::now();
    for p in 0..=6 {
        analytics.on_page_or_buffer_change_at(
            pid,
            canon_beta1.clone(),
            DocFormat::Epub,
            smallvec![p],
            p > 0,
            true,
            false,
            t0 + Duration::from_secs((p as u64) * 5),
            1000 + p as i64 * 5,
            None,
        );
    }

    let (items, sections) =
        build_library_items_and_sections(calibre_books, &saved_docs, &analytics);
    assert_eq!(sections.len(), 4);
    assert_eq!(sections[0].name, "Alpha Chronicles");
    assert_eq!(sections[0].kind, SectionKind::NamedSeries);
    assert_eq!(sections[1].name, "beta saga");
    assert_eq!(sections[1].kind, SectionKind::NamedSeries);
    assert_eq!(sections[2].name, "Standalone");
    assert_eq!(sections[2].kind, SectionKind::Standalone);
    assert_eq!(sections[3].name, "Leaf Library");
    assert_eq!(sections[3].kind, SectionKind::LeafLibrary);

    // Within beta saga: First Volume (idx 1.0) before Second Volume (idx 2.0)
    assert_eq!(items[sections[1].items[0]].title(), "First Volume");
    assert_eq!(items[sections[1].items[1]].title(), "Second Volume");
    // Analytics true coverage 6/10 = 0.6 overrides saved page/total 2/10 = 0.2
    assert!((items[sections[1].items[1]].progress - 0.6).abs() < 0.01);

    // Within Standalone: alphabetical by title
    assert_eq!(items[sections[2].items[0]].title(), "Alpha Essay");
    assert_eq!(items[sections[2].items[1]].title(), "Zeta Essay");

    // Within Leaf Library: last_opened DESC, Calibre overlap deduplicated, missing flagged
    assert_eq!(sections[3].items.len(), 2);
    assert_eq!(items[sections[3].items[0]].title(), "Local Paper");
    assert!(!items[sections[3].items[0]].is_missing());
    assert!((items[sections[3].items[0]].progress - 0.4).abs() < 0.01);
    assert_eq!(items[sections[3].items[1]].title(), "Gone Book");
    assert!(items[sections[3].items[1]].is_missing());
}

#[test]
fn phase3_library_ragged_2d_cursor_filter_and_motions() {
    let cfg = leaf_core::config::CalibreConfig {
        card_width: 160.0,
        ..Default::default()
    };
    // Pane width 540 => floor((540 - 24) / 172) = 3 cols
    let pane_w = 540.0;
    let pane_h = 700.0;

    let dummy_item = |id: usize, title: &str, series: Option<&str>| {
        leaf_core::library::LibraryItem::new(
            format!("calibre:{id}"),
            leaf_core::library::LibraryItemKind::Calibre {
                id: id as i64,
                title: title.to_owned(),
                authors: vec!["Author".to_owned()],
                series_name: series.map(str::to_owned),
                series_index: Some(id as f64),
                cover_path: None,
                formats: vec![LibraryFormat {
                    format: DocFormat::Pdf,
                    path: PathBuf::from(format!("/tmp/{id}.pdf")),
                }],
            },
            0.0,
            0,
        )
    };

    // Section 0: 5 items -> rows: [0, 1, 2], [3, 4] (ragged row 1 has 2 items!)
    // Section 1: 4 items -> rows: [5, 6, 7], [8]
    let items: Vec<_> = (0..5)
        .map(|i| dummy_item(i, &format!("S0 Book {i}"), Some("Series Zero")))
        .chain((5..9).map(|i| dummy_item(i, &format!("S1 Book {i}"), Some("Series One"))))
        .collect();
    let sections = vec![
        leaf_core::library::LibrarySection {
            name: "Series Zero".to_owned(),
            kind: SectionKind::NamedSeries,
            items: vec![0, 1, 2, 3, 4],
        },
        leaf_core::library::LibrarySection {
            name: "Series One".to_owned(),
            kind: SectionKind::NamedSeries,
            items: vec![5, 6, 7, 8],
        },
    ];

    let mut lib = LibraryState::from_config(&cfg);
    lib.set_data(items, sections);
    assert_eq!(lib.cols_for_width(pane_w), 3);
    assert_eq!(lib.selected_key.as_deref(), Some("calibre:0"));

    // Move right twice to col 2 (item 2).
    assert!(!lib.move_right(pane_w, pane_h));
    assert!(!lib.move_right(pane_w, pane_h));
    assert_eq!(lib.selected_key.as_deref(), Some("calibre:2"));
    assert_eq!(lib.preferred_col, 2);

    // Move down into ragged row [3, 4]: clamps visually to item 4, keeps preferred_col = 2!
    lib.move_down(1, pane_w, pane_h);
    assert_eq!(lib.selected_key.as_deref(), Some("calibre:4"));
    assert_eq!(lib.preferred_col, 2);

    // Move down across series boundary into Series One row 0 [5, 6, 7]: restores col 2 -> item 7!
    lib.move_down(1, pane_w, pane_h);
    assert_eq!(lib.selected_key.as_deref(), Some("calibre:7"));

    // Move up back across series boundary into Series Zero ragged row -> item 4!
    lib.move_up(1, pane_w, pane_h);
    assert_eq!(lib.selected_key.as_deref(), Some("calibre:4"));

    // Section jumps { / } and gg / G
    lib.next_section(1, pane_w, pane_h);
    assert_eq!(lib.selected_key.as_deref(), Some("calibre:5"));
    lib.prev_section(1, pane_w, pane_h);
    assert_eq!(lib.selected_key.as_deref(), Some("calibre:0"));
    lib.goto_last(None, pane_w, pane_h);
    assert_eq!(lib.selected_key.as_deref(), Some("calibre:8"));
    lib.goto_first(Some(3), pane_w, pane_h);
    assert_eq!(lib.selected_key.as_deref(), Some("calibre:2"));

    // Filter with nucleo-matcher
    lib.filter_query = "Series One".to_owned();
    lib.filter_locked = true;
    lib.apply_filter();
    assert_eq!(lib.total_visible_items(), 4);
    assert_eq!(
        lib.status_filter_badge().as_deref(),
        Some("FILTER: \"Series One\" (4)")
    );
    lib.toggle_view_mode(pane_w, pane_h);
    assert_eq!(lib.view_mode, LibraryViewMode::List);
    // In List mode, `l` returns true to open selected book
    assert!(lib.move_right(pane_w, pane_h));
    lib.clear_filter();
    assert_eq!(lib.total_visible_items(), 9);
}

#[test]
fn epub_css_is_minimal_baseline_only() {
    let cfg = leaf_core::config::EpubConfig::default();
    let css = cfg.build_user_css();
    assert!(css.contains("@page"), "fixed-page margin required: {css}");
    assert!(
        css.contains("#ffffff"),
        "white-paper baseline required: {css}"
    );
    assert!(
        !css.contains("line-height") && !css.contains("margin-bottom"),
        "publisher typography must not be overridden: {css}"
    );

    // Legacy keys in existing user configs are ignored, but
    // `enabled = false` now has real semantics: publisher CSS wins
    // entirely (no injected user CSS, no font override downstream).
    let toml_cfg = Config::from_toml_str(
        Some("[epub]\nenabled = false\nline_height = 2.0\nparagraph_spacing = 1.0\n"),
        None,
    )
    .unwrap();
    assert!(
        toml_cfg.raw.epub.build_user_css().is_empty(),
        "disabled epub overrides must emit no user CSS"
    );
    let enabled_cfg = Config::from_toml_str(Some("[epub]\nenabled = true\n"), None).unwrap();
    assert!(enabled_cfg.raw.epub.build_user_css().contains("@page"));
}

#[test]
fn p1_search_query_and_hit_caps_enforced() {
    let long_query = "a".repeat(leaf_core::search::MAX_SEARCH_QUERY_CHARS + 250);
    let clamped = leaf_core::search::clamp_search_query(&format!("  {long_query}  "));
    assert_eq!(
        clamped.chars().count(),
        leaf_core::search::MAX_SEARCH_QUERY_CHARS
    );

    let mut state = leaf_core::search::SearchState::default();
    let batch: Vec<leaf_core::search::SearchHit> = (0..(leaf_core::search::MAX_SEARCH_HITS + 500))
        .map(|i| leaf_core::search::SearchHit {
            hit_idx: i,
            page_idx: (i / 10) as u32,
            norm_x: 0.1,
            norm_y: 0.1,
            line_rects: vec![],
            snippet: "hit".to_owned(),
        })
        .collect();
    state.append_streamed_hits(batch, false);
    assert_eq!(state.hits.len(), leaf_core::search::MAX_SEARCH_HITS);

    state.append_streamed_hits(
        vec![leaf_core::search::SearchHit {
            hit_idx: 0,
            page_idx: 999,
            norm_x: 0.2,
            norm_y: 0.2,
            line_rects: vec![],
            snippet: "extra".to_owned(),
        }],
        true,
    );
    assert_eq!(state.hits.len(), leaf_core::search::MAX_SEARCH_HITS);
}

#[test]
fn p2_prune_old_logs_keeps_newest_n() {
    let dir = TempDir::new().unwrap();
    for day in 1..=15 {
        let p = dir.path().join(format!("leaf.log.2026-01-{day:02}"));
        std::fs::write(p, b"log").unwrap();
    }
    let active = dir.path().join("leaf.log");
    std::fs::write(&active, b"active").unwrap();

    leaf_core::config::prune_old_logs(dir.path(), 10);

    assert!(active.exists(), "active leaf.log must always be kept");
    let remaining: Vec<String> = std::fs::read_dir(dir.path())
        .unwrap()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    assert_eq!(remaining.len(), 10);
    for day in 1..=6 {
        assert!(
            !dir.path()
                .join(format!("leaf.log.2026-01-{day:02}"))
                .exists(),
            "old log day {day} should be pruned"
        );
    }
    for day in 7..=15 {
        assert!(
            dir.path()
                .join(format!("leaf.log.2026-01-{day:02}"))
                .exists(),
            "recent log day {day} should be kept"
        );
    }
}

#[test]
fn bugfix_mailbox_cancelled_tile_requeues_if_still_wanted() {
    let mailbox = leaf_core::render::RenderMailbox::new();
    let mut panes = leaf_core::pane::PaneIdAllocator::default();
    let pane_id = panes.alloc();
    let mut bids: slotmap::SlotMap<leaf_core::buffer::BufferId, ()> = slotmap::SlotMap::with_key();
    let buffer_id = bids.insert(());
    let tile_id = leaf_core::render::TileId {
        buffer_id,
        reload_epoch: 0,
        page_idx: 3,
        zoom_bucket: 100,
    };
    let job = leaf_core::render::RenderPageJob {
        pane_id,
        tile_id,
        path: PathBuf::from("/tmp/dummy.pdf"),
        format: DocFormat::Pdf,
        mupdf_page_idx: 3,
        target_w: 800,
        target_h: 1000,
    };

    mailbox.set_pane_requests(pane_id, vec![job.clone()], vec![]);
    let popped = mailbox.pop_blocking_for_worker().expect("first pop");
    let leaf_core::render::WorkerJob::RenderPage { job: in_flight, .. } = popped else {
        panic!("expected RenderPage job");
    };
    assert_eq!(in_flight.tile_id, tile_id);

    // Tile is still in wanted_by_pane (e.g., scrolled back after abort):
    // finish_in_flight_cancelled must re-queue it cleanly.
    mailbox.finish_in_flight_cancelled(in_flight);
    let repopped = mailbox.pop_blocking_for_worker().expect("re-queued pop");
    let leaf_core::render::WorkerJob::RenderPage { job: second, .. } = repopped else {
        panic!("expected re-queued RenderPage job");
    };
    assert_eq!(second.tile_id, tile_id);

    mailbox.shutdown();
}

#[test]
fn bugfix_epub_pinned_to_worker_0_and_async_open_completes() {
    let mailbox = leaf_core::render::RenderMailbox::new();
    let mut panes = leaf_core::pane::PaneIdAllocator::default();
    let p_epub = panes.alloc();
    let p_pdf = panes.alloc();
    let mut bids: slotmap::SlotMap<leaf_core::buffer::BufferId, ()> = slotmap::SlotMap::with_key();
    let b1 = bids.insert(());
    let b2 = bids.insert(());

    let epub_job = leaf_core::render::RenderPageJob {
        pane_id: p_epub,
        tile_id: leaf_core::render::TileId {
            buffer_id: b1,
            reload_epoch: 0,
            page_idx: 0,
            zoom_bucket: 100,
        },
        path: PathBuf::from("/tmp/book.epub"),
        format: DocFormat::Epub,
        mupdf_page_idx: 0,
        target_w: 480,
        target_h: 680,
    };
    let pdf_job = leaf_core::render::RenderPageJob {
        pane_id: p_pdf,
        tile_id: leaf_core::render::TileId {
            buffer_id: b2,
            reload_epoch: 0,
            page_idx: 0,
            zoom_bucket: 100,
        },
        path: PathBuf::from("/tmp/doc.pdf"),
        format: DocFormat::Pdf,
        mupdf_page_idx: 0,
        target_w: 595,
        target_h: 842,
    };

    mailbox.set_pane_requests(p_pdf, vec![pdf_job.clone()], vec![]);
    mailbox.set_pane_requests(p_epub, vec![epub_job.clone()], vec![]);

    // EPUB jobs are no longer pinned to worker 0 (a long EPUB search
    // there starved visible tiles); any worker may pop any job, most
    // recently requested pane first.
    let w1_job = mailbox.pop_blocking_for_worker().expect("worker 1 job");
    let leaf_core::render::WorkerJob::RenderPage { job: j1, .. } = w1_job else {
        panic!("expected RenderPage");
    };
    assert_eq!(j1.format, DocFormat::Epub);
    let w0_job = mailbox.pop_blocking_for_worker().expect("worker 0 job");
    let leaf_core::render::WorkerJob::RenderPage { job: j0, .. } = w0_job else {
        panic!("expected RenderPage");
    };
    assert_eq!(j0.format, DocFormat::Pdf);
    mailbox.shutdown();

    // End-to-end async document open completes via WorkerPool -> handle_worker_event.
    let tmp = TempDir::new().unwrap();
    let pdf = tmp.path().join("async_open.pdf");
    write_minimal_pdf(&pdf);
    let xdg = XdgDirs::from_root(tmp.path());
    std::fs::create_dir_all(&xdg.data_dir).unwrap();
    let (tx, mut rx) = channel(64);
    let mut app = AppState::new(xdg, Config::default(), tx);

    let sync_bid = app
        .open_path_async_in_slot(&pdf, leaf_core::pane::SplitSlot::Primary)
        .expect("async open enqueues");
    assert!(
        sync_bid.is_none(),
        "unloaded doc should open asynchronously"
    );

    let mut attached = false;
    futures::executor::block_on(async {
        use futures::StreamExt;
        while let Some(ev) = rx.next().await {
            let is_doc_open = matches!(&ev, leaf_core::render::WorkerEvent::DocumentOpened { .. });
            let _ = app.handle_worker_event(ev);
            if is_doc_open {
                attached = true;
                break;
            }
        }
    });
    assert!(attached, "WorkerEvent::DocumentOpened must arrive");
    assert!(
        app.active_pane().buffer_id.is_some(),
        "pane must attach opened buffer"
    );
}
