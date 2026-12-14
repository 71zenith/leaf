use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn write_minimal_pdf(path: &Path) {
    let mut doc = mupdf::pdf::PdfDocument::new();
    for _ in 0..3 {
        let _page = doc.new_page(mupdf::Size::A4).unwrap();
    }
    doc.save(path.to_str().unwrap()).unwrap();
}

fn write_minimal_cbz(path: &Path) {
    let png_path = path.with_extension("png");
    let cs = mupdf::Colorspace::device_rgb();
    let mut pm = mupdf::Pixmap::new_with_w_h(&cs, 120, 180, true).unwrap();
    for px in pm.samples_mut().as_chunks_mut::<4>().0 {
        px[0] = 180;
        px[1] = 120;
        px[2] = 60;
        px[3] = 255;
    }
    pm.save_as(png_path.to_str().unwrap(), mupdf::ImageFormat::PNG)
        .unwrap();
    let png = std::fs::read(&png_path).unwrap();

    let file = std::fs::File::create(path).unwrap();
    let mut zw = zip::ZipWriter::new(file);
    zw.start_file("001.png", zip::write::SimpleFileOptions::default())
        .unwrap();
    zw.write_all(&png).unwrap();
    zw.finish().unwrap();
}

use futures::channel::mpsc::unbounded;
use leaf_core::analytics::{
    AnalyticsEngine, FormatDwellPolicy, PACE_CONFIDENCE_MIN_SAMPLES, PACE_RING_CAP,
    trimmed_median_pace,
};
use leaf_core::buffer::DocFormat;
use leaf_core::command::CommandInvocation;
use leaf_core::config::{Config, DiscordConfig, LibraryViewMode, XdgDirs};
use leaf_core::discord::{PresenceSnapshot, format_presence_payload};
use leaf_core::library::{
    COVER_LRU_CAP, CachedCover, CoverCache, LibraryFormat, LibraryState, SectionKind,
    build_library_items_and_sections, leaf_cover_cache_path, load_or_generate_cover,
    query_calibre_library,
};
use leaf_core::pane::PaneIdAllocator;
use leaf_core::store::{SavedDocState, StoreHandle};
use leaf_core::{AppState, InputMode};
use rusqlite::Connection;
use smallvec::smallvec;
use tempfile::TempDir;

#[test]
fn phase1_analytics_alt_tab_pause_and_idle_cap() {
    let mut alloc = PaneIdAllocator::default();
    let pane_id = alloc.alloc();
    let path = PathBuf::from("/tmp/book.pdf");
    let t0 = Instant::now();
    let ts0 = 1_700_000_000i64;

    let mut eng = AnalyticsEngine::default();
    eng.on_page_or_buffer_change_at(
        pane_id,
        path.clone(),
        DocFormat::Pdf,
        smallvec![0],
        false,
        true,
        false,
        t0,
        ts0,
        None,
    );

    // Read for 20s, then Alt-Tab away for 500s, then refocus, then read 10s more, then turn page.
    eng.on_focus_change_at(false, t0 + Duration::from_secs(20), ts0 + 20, None);
    eng.on_focus_change_at(true, t0 + Duration::from_secs(520), ts0 + 520, None);
    eng.on_page_or_buffer_change_at(
        pane_id,
        path.clone(),
        DocFormat::Pdf,
        smallvec![1],
        true,
        true,
        false,
        t0 + Duration::from_secs(530),
        ts0 + 530,
        None,
    );

    let dwell = eng.get_page_dwell(&path, 0).expect("page 0 dwell recorded");
    assert!(
        (dwell.total_secs - 30.0).abs() < 0.01,
        "got {}",
        dwell.total_secs
    );

    // Now test idle gap > PDF idle_cap (180s) -> tail_grace (30s) only.
    eng.on_input_at(t0 + Duration::from_secs(900), ts0 + 900, None);
    let p1 = eng
        .get_page_dwell(&path, 1)
        .expect("page 1 committed on idle cap break");
    let policy = FormatDwellPolicy::for_format(DocFormat::Pdf);
    assert!((p1.total_secs - policy.tail_grace).abs() < 0.01);
}

#[test]
fn phase1_analytics_skim_burst_and_footnote_exclusion() {
    let mut alloc = PaneIdAllocator::default();
    let pane_id = alloc.alloc();
    let path = PathBuf::from("/tmp/paper.pdf");
    let t0 = Instant::now();
    let ts0 = 1_700_001_000i64;

    let mut eng = AnalyticsEngine::default();
    // Skim p0..p4 for 1.0s each (< 3.0s min_dwell for PDF): should all be discarded.
    let mut now = t0;
    let mut ts = ts0;
    for p in 0..=4 {
        eng.on_page_or_buffer_change_at(
            pane_id,
            path.clone(),
            DocFormat::Pdf,
            smallvec![p],
            p > 0,
            true,
            false,
            now,
            ts,
            None,
        );
        now += Duration::from_secs(1);
        ts += 1;
    }
    assert_eq!(eng.true_coverage_pages(&path, DocFormat::Pdf), 0);
    assert!(eng.pace_samples_for(&path).is_empty());

    // Now jump via footnote to page 400 (non-sequential) for 15s, then back to page 5 (non-sequential).
    eng.on_page_or_buffer_change_at(
        pane_id,
        path.clone(),
        DocFormat::Pdf,
        smallvec![400],
        false,
        true,
        false,
        now,
        ts,
        None,
    );
    now += Duration::from_secs(15);
    ts += 15;
    eng.on_page_or_buffer_change_at(
        pane_id,
        path.clone(),
        DocFormat::Pdf,
        smallvec![5],
        false,
        true,
        false,
        now,
        ts,
        None,
    );

    assert_eq!(eng.true_coverage_pages(&path, DocFormat::Pdf), 1);
    assert!(
        eng.pace_samples_for(&path).is_empty(),
        "non-sequential footnote jump must not enter pace samples"
    );
}

#[test]
fn phase1_analytics_dual_spread_split_and_cbz_gate() {
    let mut alloc = PaneIdAllocator::default();
    let pane_id = alloc.alloc();
    let path = PathBuf::from("/tmp/manga.cbz");
    let t0 = Instant::now();
    let ts0 = 1_700_002_000i64;

    let mut eng = AnalyticsEngine::default();
    eng.on_page_or_buffer_change_at(
        pane_id,
        path.clone(),
        DocFormat::Cbz,
        smallvec![2, 3],
        false,
        true,
        false,
        t0,
        ts0,
        None,
    );
    // 12s on dual spread splits 6s to page 2 and 6s to page 3.
    eng.on_page_or_buffer_change_at(
        pane_id,
        path.clone(),
        DocFormat::Cbz,
        smallvec![4, 5],
        true,
        true,
        false,
        t0 + Duration::from_secs(12),
        ts0 + 12,
        None,
    );

    let d2 = eng.get_page_dwell(&path, 2).expect("page 2");
    let d3 = eng.get_page_dwell(&path, 3).expect("page 3");
    assert!((d2.total_secs - 6.0).abs() < 0.01);
    assert!((d3.total_secs - 6.0).abs() < 0.01);
    assert_eq!(eng.true_coverage_pages(&path, DocFormat::Cbz), 2);
}

#[test]
fn phase1_analytics_trimmed_median_and_confidence_gate() {
    // Below confidence threshold (< 5): silence over bogus constants.
    assert!(trimmed_median_pace(&[10.0, 20.0, 30.0, 40.0]).is_none());
    assert_eq!(PACE_CONFIDENCE_MIN_SAMPLES, 5);

    // 10 samples: floor(10 * 0.15) = 1 trimmed from each end -> middle 8 [20..=90] -> median 55.0.
    let samples = vec![1.0, 20.0, 30.0, 40.0, 50.0, 60.0, 70.0, 80.0, 90.0, 9999.0];
    let med = trimmed_median_pace(&samples).expect("confident pace");
    assert!((med - 55.0).abs() < 0.01, "got {med}");

    // Sequential ring caps cleanly at 30 samples.
    let mut alloc = PaneIdAllocator::default();
    let pane_id = alloc.alloc();
    let path = PathBuf::from("/tmp/long.epub");
    let t0 = Instant::now();
    let mut ts = 1_700_003_000i64;
    let mut eng = AnalyticsEngine::default();

    for i in 0..40 {
        eng.on_page_or_buffer_change_at(
            pane_id,
            path.clone(),
            DocFormat::Epub,
            smallvec![i],
            i > 0,
            true,
            false,
            t0 + Duration::from_secs((i as u64) * 10),
            ts,
            None,
        );
        ts += 10;
    }
    assert_eq!(eng.pace_samples_for(&path).len(), PACE_RING_CAP);
}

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
    assert_eq!(reloaded.reading_sessions.len(), 1);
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
fn phase3_library_jumplist_return_and_dd_prune_without_touching_disk() {
    let tmp = TempDir::new().unwrap();
    let xdg = XdgDirs::for_temp_root(tmp.path());
    std::fs::create_dir_all(&xdg.data_dir).unwrap();
    std::fs::create_dir_all(xdg.covers_cache_dir()).unwrap();

    let doc_path = tmp.path().join("test_book.pdf");
    write_minimal_pdf(&doc_path);
    let canon = std::fs::canonicalize(&doc_path).unwrap();

    let db_path = xdg.state_db();
    {
        let (store, _) = StoreHandle::open_and_load(&db_path).unwrap();
        store.save_doc_debounced(SavedDocState {
            canonical_path: canon.clone(),
            title: "Test Book".to_owned(),
            format: "PDF".to_owned(),
            page: 0,
            norm_y: 0.0,
            zoom_mode: leaf_core::pane::ZoomMode::FitWidth,
            overrides: Default::default(),
            last_opened: 500,
            total_pages: 5,
            pace_samples: vec![],
        });
        store.flush_sync();
    }

    let (tx, _rx) = unbounded();
    let mut app = AppState::new(xdg, Config::default(), tx);
    app.open_library_in_active_pane();
    assert_eq!(app.mode, InputMode::Library);
    assert!(app.active_pane().is_library());

    // Enter selected book -> switches pane to Document and pushes JumpTarget::Library
    app.enqueue_command(CommandInvocation::new("library.open_selected"));
    let _ = app.process_commands();
    assert_eq!(app.mode, InputMode::Normal);
    assert!(app.active_pane().buffer_id.is_some());

    // C-o jumps straight back to the exact Library card
    app.enqueue_command(CommandInvocation::new("nav.jump_back"));
    let _ = app.process_commands();
    assert_eq!(app.mode, InputMode::Library);
    let expected_key = format!("local:{}", canon.to_string_lossy());
    assert_eq!(
        app.active_pane()
            .library()
            .and_then(|l| l.selected_key.as_deref()),
        Some(expected_key.as_str())
    );

    // dd removes row from state.db without deleting file on disk
    app.enqueue_command(CommandInvocation::new("library.delete_local"));
    let _ = app.process_commands();
    assert!(canon.exists(), "dd must never delete book file from disk");
    assert!(!app.saved_docs.contains_key(&canon));
    app.shutdown_flush();

    let (_store2, after) = StoreHandle::open_and_load(&db_path).unwrap();
    assert!(!after.docs.contains_key(&canon));
}

#[test]
fn phase3_cover_cache_calibre_resize_mupdf_page0_and_lru() {
    let tmp = TempDir::new().unwrap();
    let covers_dir = tmp.path().join("covers");
    std::fs::create_dir_all(&covers_dir).unwrap();
    let calibre_root = tmp.path().join("Calibre");
    let _ = create_synthetic_calibre_db(&calibre_root);

    // 1. Calibre cover.jpg resized within 240x360
    let cover_jpg = calibre_root.join("Author/Beta1 (1)/cover.jpg");
    let cal_cov = load_or_generate_cover(
        "calibre:1",
        Some(&cover_jpg),
        None,
        &covers_dir,
        &Default::default(),
    )
    .expect("calibre cover ok")
    .expect("some calibre cover");
    assert!(cal_cov.width <= 240 && cal_cov.height <= 360);

    // 2. Leaf Library MuPDF page-0 render cached to covers/{blake3}.jpg
    let sample_cbz = tmp.path().join("sample.cbz");
    write_minimal_cbz(&sample_cbz);
    let cbz_cov = load_or_generate_cover(
        "local:cbz",
        None,
        Some((DocFormat::Cbz, &sample_cbz)),
        &covers_dir,
        &Default::default(),
    )
    .expect("cbz cover ok")
    .expect("some cbz cover");
    assert!(cbz_cov.width <= 240 && cbz_cov.height <= 360 && !cbz_cov.rgba.is_empty());
    let expected_jpg = leaf_cover_cache_path(&covers_dir, &sample_cbz);
    assert!(
        expected_jpg.exists(),
        "JPEG thumbnail must be cached at blake3 path"
    );

    // 3. CoverCache LRU evicts cleanly above 250 entries
    let mut cache = CoverCache::default();
    let empty_px: Arc<[u8]> = Arc::from(vec![0u8; 4]);
    for i in 0..=COVER_LRU_CAP {
        cache.insert(
            format!("k{i}"),
            CachedCover {
                width: 1,
                height: 1,
                rgba: Arc::clone(&empty_px),
            },
        );
    }
    assert!(!cache.contains("k0"));
    assert!(cache.contains(&format!("k{COVER_LRU_CAP}")));
}

#[test]
fn store_pace_samples_update_on_conflict() {
    // Regression: the document_state upsert omitted pace_samples_json from
    // its ON CONFLICT SET list, freezing the first saved value forever.
    let tmp = TempDir::new().unwrap();
    let xdg = XdgDirs::for_temp_root(tmp.path());
    std::fs::create_dir_all(&xdg.data_dir).unwrap();
    let db_path = xdg.state_db();
    let doc_path = tmp.path().join("book.pdf");
    let make_state = |pace: Vec<f32>| SavedDocState {
        canonical_path: doc_path.clone(),
        title: "Book".to_owned(),
        format: "PDF".to_owned(),
        page: 0,
        norm_y: 0.0,
        zoom_mode: leaf_core::pane::ZoomMode::FitWidth,
        overrides: Default::default(),
        last_opened: 1000,
        total_pages: 10,
        pace_samples: pace,
    };
    {
        let (store, _) = StoreHandle::open_and_load(&db_path).unwrap();
        store.save_doc_debounced(make_state(vec![1.0]));
        store.flush_sync();
        store.save_doc_debounced(make_state(vec![2.0, 3.0]));
        store.flush_sync();
    }
    let (_store2, reloaded) = StoreHandle::open_and_load(&db_path).unwrap();
    let row = reloaded.docs.get(&doc_path).expect("doc row present");
    assert_eq!(row.pace_samples, vec![2.0, 3.0]);
}

#[test]
fn report_p0_config_sanitization_and_tile_budget_bounds() {
    let cfg = Config::from_toml_str(
        Some(
            r#"
[general]
which_key_delay_ms = 999999999
search_debounce_ms = 999999999

[view]
scroll_step_px = nan

[epub]
page_width = nan
page_height = -10.0
font_size = 0.0
line_height = inf

[render]
prefetch_pages = 999999

[discord]
debounce_secs = 999999

[theme.font_sizes]
statusline = nan
header_title = 500.0
"#,
        ),
        None,
    )
    .expect("sanitized config parses");

    assert!(cfg.raw.view.scroll_step_px.is_finite());
    assert!(cfg.raw.view.scroll_step_px >= 1.0);
    assert!(cfg.raw.epub.page_width.is_finite() && cfg.raw.epub.page_width >= 100.0);
    assert!(cfg.raw.epub.page_height >= 100.0);
    assert!(cfg.raw.epub.font_size >= 4.0);
    assert!(cfg.raw.epub.line_height.is_finite() && cfg.raw.epub.line_height <= 4.0);
    assert_eq!(cfg.raw.general.which_key_delay_ms, 10_000);
    assert_eq!(cfg.raw.discord.debounce_secs, 300);
    assert_eq!(cfg.raw.render.prefetch_pages, 64);
    assert!(cfg.raw.theme.font_sizes.statusline.is_finite());
    assert_eq!(cfg.raw.theme.font_sizes.header_title, 64.0);

    // N13: saturating/clamped tile budget must never overflow
    let cache = leaf_core::render::TileCache::new(usize::MAX, usize::MAX);
    assert!(cache.is_empty());
}

#[test]
fn report_p0_search_ownership_empty_picker_restore_and_shutdown_active_slot() {
    let tmp = TempDir::new().unwrap();
    let xdg = XdgDirs::for_temp_root(tmp.path());
    std::fs::create_dir_all(&xdg.data_dir).unwrap();
    let pdf1 = tmp.path().join("doc1.pdf");
    let pdf2 = tmp.path().join("doc2.pdf");
    write_minimal_pdf(&pdf1);
    write_minimal_pdf(&pdf2);
    let canon1 = std::fs::canonicalize(&pdf1).unwrap();

    let (tx, _rx) = unbounded();
    let mut app = AppState::new(xdg.clone(), Config::default(), tx);
    let bid1 = app.open_path_in_active_pane(&pdf1).unwrap();
    app.split_active();
    // Same-buffer dual split: read in Secondary to page 2 while Primary stays page 0.
    app.active_slot = leaf_core::pane::SplitSlot::Secondary;
    app.jump_to_page(leaf_core::pane::SplitSlot::Secondary, 2, 0.25, false);
    assert_eq!(app.active_pane().active_page, 2);

    // N5: shutdown_flush must persist the active slot (Secondary page 2), not Primary page 0.
    app.shutdown_flush();
    let (_s2, reloaded) = StoreHandle::open_and_load(&xdg.state_db()).unwrap();
    assert_eq!(reloaded.docs.get(&canon1).unwrap().page, 2);

    // N1/N2: SearchProgress accepted by search.buffer_id even when focus switches to another
    // split pane (`pdf2` in Primary while `pdf1` stays searched in Secondary).
    app.open_path_in_slot(&pdf2, leaf_core::pane::SplitSlot::Primary)
        .unwrap();
    app.active_slot = leaf_core::pane::SplitSlot::Secondary;
    app.start_search("query".to_owned());
    let sgen = app.search.generation;
    assert_eq!(app.search.buffer_id, Some(bid1));
    app.enqueue_command(CommandInvocation::new("pane.focus_left"));
    let _ = app.process_commands();
    assert_ne!(app.active_pane().buffer_id, Some(bid1));

    let _ = app.handle_worker_event(leaf_core::render::WorkerEvent::SearchProgress {
        buffer_id: bid1,
        search_gen: sgen,
        scanned_pages: 3,
        total_pages: 3,
        new_hits: vec![leaf_core::search::SearchHit {
            hit_idx: 0,
            page_idx: 1,
            norm_x: 0.1,
            norm_y: 0.4,
            line_rects: vec![[0.1, 0.1, 0.2, 0.05]],
            snippet: "query match".to_owned(),
        }],
        done: true,
    });
    assert_eq!(app.search.hits.len(), 1);
    assert!(app.search.done);

    // N10: Empty picker Enter still restores pre-preview position.
    app.active_slot = leaf_core::pane::SplitSlot::Primary;
    app.jump_to_page(leaf_core::pane::SplitSlot::Primary, 0, 0.0, false);
    app.enqueue_command(CommandInvocation::new("picker.toc"));
    let _ = app.process_commands();
    if let Some(p) = &mut app.picker {
        p.preview_moved = true;
    }
    app.layout
        .active_pane_mut(leaf_core::pane::SplitSlot::Primary)
        .active_page = 2;
    app.update_picker_query("zzznomatchzzz".to_owned());
    let _ = app.commit_picker(false);
    assert_eq!(app.active_pane().active_page, 0);

    // SEC-4: Block file:// URLs
    let url_effs = app.launch_external_url("file:///etc/passwd");
    assert!(
        url_effs
            .iter()
            .any(|e| matches!(e, leaf_core::EngineEffect::Toast(_)))
    );

    // P-E2: Mailbox tracks removed buffers for worker doc_cache eviction
    let mut seen = 0u64;
    app.pool.mailbox().remove_buffer(bid1);
    let evicted = app.pool.mailbox().removed_buffers_since(&mut seen);
    assert!(evicted.contains(&bid1));
    assert!(
        app.pool
            .mailbox()
            .removed_buffers_since(&mut seen)
            .is_empty()
    );
}

#[test]
fn report_sec3_calibre_traversal_store_version_and_iterative_footnote() {
    let tmp = TempDir::new().unwrap();
    let calibre_root = tmp.path().join("Calibre");
    std::fs::create_dir_all(&calibre_root).unwrap();
    let outside = tmp.path().join("outside.pdf");
    write_minimal_pdf(&outside);

    let conn = Connection::open(calibre_root.join("metadata.db")).unwrap();
    conn.execute_batch(
        "
        CREATE TABLE books (id INTEGER PRIMARY KEY, title TEXT, path TEXT, series_index REAL);
        CREATE TABLE authors (id INTEGER PRIMARY KEY, name TEXT);
        CREATE TABLE series (id INTEGER PRIMARY KEY, name TEXT);
        CREATE TABLE books_authors_link (id INTEGER PRIMARY KEY, book INTEGER, author INTEGER);
        CREATE TABLE books_series_link (id INTEGER PRIMARY KEY, book INTEGER, series INTEGER);
        CREATE TABLE data (id INTEGER PRIMARY KEY, book INTEGER, format TEXT, name TEXT);
        INSERT INTO books VALUES (1, 'Escape', '..', 1.0);
        INSERT INTO data VALUES (1, 1, 'PDF', 'outside');
        ",
    )
    .unwrap();

    let books = query_calibre_library(&calibre_root).expect("query succeeds");
    assert!(books.is_empty(), "traversal path '..' must be rejected");

    // Store L1/L5: user_version == 1 and delete_doc_state removes row + dwell + sessions
    let db_path = tmp.path().join("state.db");
    {
        let (store, _) = StoreHandle::open_and_load(&db_path).unwrap();
        store.save_doc_debounced(SavedDocState {
            canonical_path: outside.clone(),
            title: "Out".to_owned(),
            format: "PDF".to_owned(),
            page: 0,
            norm_y: 0.0,
            zoom_mode: leaf_core::pane::ZoomMode::FitWidth,
            overrides: Default::default(),
            last_opened: 100,
            total_pages: 3,
            pace_samples: vec![],
        });
        store.record_page_dwell(outside.clone(), 0, 10.0, 1, 100);
        store.flush_sync();
        store.delete_doc_state(outside.clone());
        store.flush_sync();
    }
    let check_conn = Connection::open(&db_path).unwrap();
    let uv: i64 = check_conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(uv, 1);
    let (_s, after) = StoreHandle::open_and_load(&db_path).unwrap();
    assert!(!after.docs.contains_key(&outside));
    assert!(after.page_dwell.is_empty());

    // N16: deeply nested footnote XHTML extracts cleanly without stack overflow
    let epub_path = tmp.path().join("deep_note.epub");
    {
        let file = std::fs::File::create(&epub_path).unwrap();
        let mut zw = zip::ZipWriter::new(file);
        zw.start_file("notes.xhtml", zip::write::SimpleFileOptions::default())
            .unwrap();
        let mut html = String::from("<html><body><aside id=\"fn1\">");
        for _ in 0..1200 {
            html.push_str("<div>");
        }
        html.push_str("Deep footnote body");
        for _ in 0..1200 {
            html.push_str("</div>");
        }
        html.push_str("</aside></body></html>");
        zw.write_all(html.as_bytes()).unwrap();
        zw.finish().unwrap();
    }
    let extracted = leaf_core::float::extract_epub_footnote(&epub_path, "notes.xhtml#fn1")
        .expect("deeply nested footnote extracted iteratively");
    assert!(extracted.contains("Deep footnote body"));
}

#[test]
fn epub_css_enabled_guard_and_set_view_toggle() {
    let mut cfg = leaf_core::config::EpubConfig::default();
    assert!(cfg.enabled);
    assert!(!cfg.build_user_css().is_empty());

    cfg.enabled = false;
    assert!(
        cfg.build_user_css().is_empty(),
        "disabled epub config must emit empty user CSS so publisher CSS wins"
    );

    let toml_cfg = Config::from_toml_str(Some("[epub]\nenabled = false\n"), None).unwrap();
    assert!(!toml_cfg.raw.epub.enabled);
    assert!(toml_cfg.raw.epub.build_user_css().is_empty());

    let tmp = TempDir::new().unwrap();
    let xdg = XdgDirs::for_temp_root(tmp.path());
    std::fs::create_dir_all(&xdg.data_dir).unwrap();
    let (tx, _rx) = unbounded();
    let mut app = AppState::new(xdg, Config::default(), tx);
    assert!(app.config.raw.epub.enabled);

    let mut inv_off = CommandInvocation::new("view.set");
    inv_off.args = vec!["epub.enabled".to_owned(), "false".to_owned()];
    app.enqueue_command(inv_off);
    let _ = app.process_commands();
    assert!(!app.config.raw.epub.enabled);

    let mut inv_on = CommandInvocation::new("view.set");
    inv_on.args = vec!["epub.enabled".to_owned(), "true".to_owned()];
    app.enqueue_command(inv_on);
    let _ = app.process_commands();
    assert!(app.config.raw.epub.enabled);
}

#[test]
fn p1_analytics_covered_pages_by_path_matches_true_coverage() {
    let mut engine = AnalyticsEngine::default();
    let p1 = PathBuf::from("/tmp/book1.pdf");
    let p2 = PathBuf::from("/tmp/book2.cbz");

    let pd1 = FormatDwellPolicy::for_format(DocFormat::Pdf).min_dwell;
    let pd_cbz = FormatDwellPolicy::for_format(DocFormat::Cbz).min_dwell;

    engine.hydrate(
        vec![
            leaf_core::store::PageDwellRecord {
                file_path: p1.clone(),
                page: 0,
                total_secs: pd1 + 1.0,
                visits: 1,
                last_ts: 10,
            },
            leaf_core::store::PageDwellRecord {
                file_path: p1.clone(),
                page: 1,
                total_secs: 0.2,
                visits: 1,
                last_ts: 11,
            },
            leaf_core::store::PageDwellRecord {
                file_path: p2.clone(),
                page: 0,
                total_secs: pd_cbz + 0.5,
                visits: 2,
                last_ts: 12,
            },
            leaf_core::store::PageDwellRecord {
                file_path: p2.clone(),
                page: 1,
                total_secs: pd_cbz + 1.0,
                visits: 1,
                last_ts: 13,
            },
        ],
        Vec::new(),
        Vec::new(),
    );

    let map = engine.covered_pages_by_path();
    assert_eq!(map[&p1][0], engine.true_coverage_pages(&p1, DocFormat::Pdf));
    assert_eq!(map[&p1][0], 1);
    assert_eq!(map[&p2][2], engine.true_coverage_pages(&p2, DocFormat::Cbz));
    assert_eq!(map[&p2][2], 2);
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
fn p1_store_skips_analytics_load_when_disabled_and_prunes_inactive_main_docs() {
    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("state.db");
    let doc1 = tmp.path().join("d1.pdf");
    let doc2 = tmp.path().join("d2.pdf");
    write_minimal_pdf(&doc1);
    write_minimal_pdf(&doc2);

    {
        let (store, _) = StoreHandle::open_and_load(&db_path).unwrap();
        store.record_page_dwell(doc1.clone(), 0, 12.0, 1, 100);
        store.record_session(leaf_core::store::ReadingSessionRecord {
            file_path: doc1.clone(),
            format: "PDF".to_owned(),
            start_ts: 90,
            end_ts: 102,
            active_secs: 12,
            unique_pages_added: 1,
        });
        store.flush_sync();
    }

    let (_s_skip, skipped) = StoreHandle::open_and_load_with_options(&db_path, false).unwrap();
    assert!(skipped.page_dwell.is_empty());
    assert!(skipped.reading_sessions.is_empty());

    let (_s_full, loaded) = StoreHandle::open_and_load_with_options(&db_path, true).unwrap();
    assert_eq!(loaded.page_dwell.len(), 1);
    assert_eq!(loaded.reading_sessions.len(), 1);

    let xdg = XdgDirs::for_temp_root(tmp.path());
    std::fs::create_dir_all(&xdg.data_dir).unwrap();
    let (tx, _rx) = unbounded();
    let mut app = AppState::new(xdg, Config::default(), tx);
    let b1 = app.open_path_in_active_pane(&doc1).unwrap();
    let _ = app.ensure_page_text(b1, 0);
    assert_eq!(app.main_docs_len(), 1);

    // Opening doc2 in single pane replaces doc1, pruning doc1's main-thread Document handle.
    let b2 = app.open_path_in_active_pane(&doc2).unwrap();
    let _ = app.ensure_page_text(b2, 0);
    assert_eq!(
        app.main_docs_len(),
        1,
        "inactive main_docs handles must be pruned to visible panes"
    );
}

#[test]
fn p2_tile_cache_protects_visible_pane_tiles_from_prefetch_eviction() {
    let mut panes = leaf_core::pane::PaneIdAllocator::default();
    let p1 = panes.alloc();
    let mut bids: slotmap::SlotMap<leaf_core::buffer::BufferId, ()> = slotmap::SlotMap::with_key();
    let bid = bids.insert(());

    let mk = |page_idx: u32| leaf_core::render::TileId {
        buffer_id: bid,
        generation: 1,
        reload_epoch: 0,
        page_idx,
        zoom_bucket: 100,
    };

    // 32 MiB budget floor; 3 * 12 MiB = 36 MiB forces 1 eviction.
    let mut cache = leaf_core::render::TileCache::new(32, 32);
    let chunk: std::sync::Arc<[u8]> = std::sync::Arc::from(vec![0u8; 12 * 1024 * 1024]);
    let t_vis = mk(0);
    let t_pf1 = mk(1);
    let t_pf2 = mk(2);

    // Protect `t_vis` as a visible pane tile even though it is oldest in LRU order.
    let mut protected = std::collections::HashSet::new();
    protected.insert(t_vis);
    cache.set_pane_protected(p1, protected);

    cache.insert(t_vis, 10, 10, std::sync::Arc::clone(&chunk));
    cache.insert(t_pf1, 10, 10, std::sync::Arc::clone(&chunk));
    cache.insert(t_pf2, 10, 10, std::sync::Arc::clone(&chunk));

    assert_eq!(cache.take_evictions(), vec![t_pf1]);
    assert!(
        cache.contains(&t_vis),
        "visible protected tile must stay cached"
    );
    assert!(cache.contains(&t_pf2));
}

#[test]
fn p2_mailbox_replace_cover_jobs_prunes_stale_and_unmarks_in_flight() {
    let mailbox = leaf_core::render::RenderMailbox::new();
    let mut cache = CoverCache::default();
    let dir = TempDir::new().unwrap();

    let mk_job = |k: &str| leaf_core::render::RenderCoverJob {
        item_key: k.to_owned(),
        calibre_cover: None,
        doc_fallback: None,
        covers_dir: dir.path().to_path_buf(),
    };

    for k in ["a", "b", "c"] {
        cache.mark_in_flight(k.to_owned());
    }
    mailbox.enqueue_cover_jobs(vec![mk_job("a"), mk_job("b"), mk_job("c")]);

    let keep: std::collections::HashSet<String> =
        ["c".to_owned(), "d".to_owned()].into_iter().collect();
    cache.mark_in_flight("d".to_owned());
    let dropped = mailbox.replace_cover_jobs(&keep, vec![mk_job("d")]);
    for k in &dropped {
        cache.unmark_in_flight(k);
    }

    assert_eq!(dropped, vec!["a".to_owned(), "b".to_owned()]);
    assert!(!cache.is_in_flight_or_failed("a"));
    assert!(!cache.is_in_flight_or_failed("b"));
    assert!(cache.is_in_flight_or_failed("c"));
    assert!(cache.is_in_flight_or_failed("d"));

    mailbox.shutdown();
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
        generation: 1,
        reload_epoch: 0,
        page_idx: 3,
        zoom_bucket: 100,
    };
    let job = leaf_core::render::RenderPageJob {
        pane_id,
        pane_seq: 1,
        tile_id,
        path: PathBuf::from("/tmp/dummy.pdf"),
        format: DocFormat::Pdf,
        mupdf_page_idx: 3,
        target_w: 800,
        target_h: 1000,
    };

    mailbox.set_pane_requests(pane_id, vec![job.clone()], vec![]);
    let popped = mailbox.pop_blocking_for_worker(0).expect("first pop");
    let leaf_core::render::WorkerJob::RenderPage { job: in_flight, .. } = popped else {
        panic!("expected RenderPage job");
    };
    assert_eq!(in_flight.tile_id, tile_id);

    // Tile is still in wanted_by_pane (e.g., scrolled back after abort):
    // finish_in_flight_cancelled must re-queue it cleanly.
    mailbox.finish_in_flight_cancelled(in_flight);
    let repopped = mailbox.pop_blocking_for_worker(0).expect("re-queued pop");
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
        pane_seq: 1,
        tile_id: leaf_core::render::TileId {
            buffer_id: b1,
            generation: 1,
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
        pane_seq: 1,
        tile_id: leaf_core::render::TileId {
            buffer_id: b2,
            generation: 1,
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

    // Worker 1 must skip EPUB jobs and take the PDF job instead.
    let w1_job = mailbox.pop_blocking_for_worker(1).expect("worker 1 job");
    let leaf_core::render::WorkerJob::RenderPage { job: j1, .. } = w1_job else {
        panic!("expected RenderPage");
    };
    assert_eq!(j1.format, DocFormat::Pdf);

    // Worker 0 handles EPUB jobs cleanly.
    let w0_job = mailbox.pop_blocking_for_worker(0).expect("worker 0 job");
    let leaf_core::render::WorkerJob::RenderPage { job: j0, .. } = w0_job else {
        panic!("expected RenderPage");
    };
    assert_eq!(j0.format, DocFormat::Epub);
    mailbox.shutdown();

    // End-to-end async document open completes via WorkerPool -> handle_worker_event.
    let tmp = TempDir::new().unwrap();
    let pdf = tmp.path().join("async_open.pdf");
    write_minimal_pdf(&pdf);
    let xdg = XdgDirs::for_temp_root(tmp.path());
    std::fs::create_dir_all(&xdg.data_dir).unwrap();
    let (tx, mut rx) = unbounded();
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
