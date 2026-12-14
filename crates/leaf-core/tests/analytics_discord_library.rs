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

    let dwell = eng
        .page_dwell
        .get(&(path.clone(), 0))
        .expect("page 0 dwell recorded");
    assert!(
        (dwell.total_secs - 30.0).abs() < 0.01,
        "got {}",
        dwell.total_secs
    );

    // Now test idle gap > PDF idle_cap (180s) -> tail_grace (30s) only.
    eng.on_input_at(t0 + Duration::from_secs(900), ts0 + 900, None);
    let p1 = eng
        .page_dwell
        .get(&(path, 1))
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

    let d2 = eng.page_dwell.get(&(path.clone(), 2)).expect("page 2");
    let d3 = eng.page_dwell.get(&(path.clone(), 3)).expect("page 3");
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

    let dummy_item =
        |id: usize, title: &str, series: Option<&str>| leaf_core::library::LibraryItem {
            key: format!("calibre:{id}"),
            kind: leaf_core::library::LibraryItemKind::Calibre {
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
            progress: 0.0,
            last_opened: 0,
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
