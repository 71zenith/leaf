use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use leaf_core::command::CommandInvocation;
use leaf_core::config::{Config, SearchCaseMode, XdgDirs};
use leaf_core::dict::{DictReader, ScanWindow, import_yomitan_zip};
use leaf_core::engine::AppState;
use leaf_core::picker::PickerSource;
use leaf_core::search::{
    SearchHit, SearchState, is_query_case_sensitive, normalize_search_query_with_case,
    search_page_with_case,
};
use leaf_core::text::{PageTextData, TextCharBox};
use serde_json::json;
use zip::write::SimpleFileOptions;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        let id = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "leaf_audit_test_{prefix}_{}_{id}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&path);
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn new_xdg(root: &Path) -> XdgDirs {
    let xdg = XdgDirs::for_temp_root(root);
    let _ = std::fs::create_dir_all(&xdg.config_dir);
    let _ = std::fs::create_dir_all(&xdg.data_dir);
    let _ = std::fs::create_dir_all(&xdg.state_dir);
    let _ = std::fs::create_dir_all(&xdg.cache_dir);
    xdg
}

fn write_blank_pdf(path: &Path, pages: usize) {
    let mut doc = mupdf::pdf::PdfDocument::new();
    for _ in 0..pages {
        let _page = doc.new_page(mupdf::Size::A4).unwrap();
    }
    doc.save(path.to_str().unwrap()).unwrap();
}

fn build_yomitan_zip(
    dir: &Path,
    name: &str,
    index_json: &serde_json::Value,
    term_banks: &[(&str, &serde_json::Value)],
) -> PathBuf {
    let zip_path = dir.join(name);
    let file = std::fs::File::create(&zip_path).expect("create test zip");
    let mut writer = zip::ZipWriter::new(file);
    let opts = SimpleFileOptions::default();

    writer.start_file("index.json", opts).unwrap();
    writer
        .write_all(serde_json::to_string(index_json).unwrap().as_bytes())
        .unwrap();

    for (entry_name, val) in term_banks {
        writer.start_file(*entry_name, opts).unwrap();
        writer
            .write_all(serde_json::to_string(val).unwrap().as_bytes())
            .unwrap();
    }

    writer.finish().unwrap();
    zip_path
}

fn make_page_text(s: &str) -> PageTextData {
    let mut chars = Vec::with_capacity(s.chars().count());
    let mut x = 0.05_f32;
    for ch in s.chars() {
        chars.push(TextCharBox {
            ch,
            rect_norm: [x, 0.2, x + 0.02, 0.22],
            block_idx: 0,
            line_idx: 0,
        });
        x += 0.025;
    }
    PageTextData { chars }
}

#[test]
fn search_smart_case_sensitive_and_insensitive() {
    assert!(!is_query_case_sensitive("rust", SearchCaseMode::Smart));
    assert!(is_query_case_sensitive("Rust", SearchCaseMode::Smart));
    assert!(!is_query_case_sensitive(
        "Rust",
        SearchCaseMode::Insensitive
    ));
    assert!(is_query_case_sensitive("rust", SearchCaseMode::Sensitive));

    let page = make_page_text("Rustacean and rustacean");

    let q_smart_lower = normalize_search_query_with_case("rustacean", false);
    let hits_ci = search_page_with_case(0, &page, &q_smart_lower, false);
    assert_eq!(hits_ci.len(), 2, "lowercase smart-case matches both");

    let q_smart_upper = normalize_search_query_with_case("Rustacean", true);
    let hits_cs = search_page_with_case(0, &page, &q_smart_upper, true);
    assert_eq!(
        hits_cs.len(),
        1,
        "uppercase smart-case matches exact case only"
    );
    assert_eq!(hits_cs[0].norm_x, 0.05);

    let q_insens_upper = normalize_search_query_with_case("RUSTACEAN", false);
    let hits_ins = search_page_with_case(0, &page, &q_insens_upper, false);
    assert_eq!(hits_ins.len(), 2, "explicit case_insensitive matches both");
}

#[test]
fn search_backward_and_no_wrap_behavior() {
    let mut st = SearchState {
        hits: vec![
            SearchHit {
                hit_idx: 0,
                page_idx: 1,
                norm_x: 0.1,
                norm_y: 0.2,
                line_rects: Vec::new(),
                snippet: "one".into(),
            },
            SearchHit {
                hit_idx: 1,
                page_idx: 5,
                norm_x: 0.1,
                norm_y: 0.2,
                line_rects: Vec::new(),
                snippet: "two".into(),
            },
            SearchHit {
                hit_idx: 2,
                page_idx: 9,
                norm_x: 0.1,
                norm_y: 0.2,
                line_rects: Vec::new(),
                snippet: "three".into(),
            },
        ],
        ..Default::default()
    };

    // Forward without wrap from after last hit stops instead of wrapping.
    assert_eq!(st.step_relative_with_wrap(10, 0.0, true, false), None);
    // Forward with wrap from after last hit wraps to hit 0.
    assert_eq!(
        st.step_relative_with_wrap(10, 0.0, true, true),
        Some((0, true))
    );
    // Backward without wrap from before first hit stops instead of wrapping.
    assert_eq!(st.step_relative_with_wrap(0, 0.0, false, false), None);
    // Backward with wrap from before first hit wraps to last hit.
    assert_eq!(
        st.step_relative_with_wrap(0, 0.0, false, true),
        Some((2, true))
    );
    // Backward step from page 6 picks hit 1 (page 5).
    assert_eq!(
        st.step_relative_with_wrap(6, 0.0, false, false),
        Some((1, false))
    );

    // Engine integration: `?` opens SearchBackward and flips `n` / `N`.
    let temp = TempDir::new("search_back");
    let xdg = new_xdg(temp.path());
    std::fs::write(xdg.config_file(), "[search]\nwrap = false\n").unwrap();
    let cfg = Config::load_from_xdg(&xdg).unwrap();
    let (tx, _rx) = futures::channel::mpsc::unbounded();
    let mut app = AppState::new(xdg, cfg, tx);

    let pdf = temp.path().join("book.pdf");
    write_blank_pdf(&pdf, 12);
    app.open_path_in_active_pane(&pdf).unwrap();
    app.jump_to_page(app.active_slot, 6, 0.0, false);

    app.enqueue_command(CommandInvocation::new("picker.search_backward"));
    app.process_commands();
    let picker = app.picker.as_ref().expect("search picker open");
    assert_eq!(picker.source, PickerSource::SearchBackward);
    assert!(app.search.backward);

    app.close_picker_and_restore();
    // Seed search hits on active buffer and test `n` goes backward (`page 5`),
    // then `n` goes to `page 1`, then `n` at boundary stops (no wrap toast).
    app.search.buffer_id = app.active_pane().buffer_id;
    app.search.backward = true;
    app.search.query = "two".into();
    app.search.hits = st.hits;
    app.search.done = true;

    app.enqueue_command(CommandInvocation::new("search.next"));
    let effects1 = app.process_commands();
    assert_eq!(app.active_pane().active_page, 5);
    assert!(effects1.is_empty());

    app.enqueue_command(CommandInvocation::new("search.next"));
    app.process_commands();
    assert_eq!(app.active_pane().active_page, 1);

    app.enqueue_command(CommandInvocation::new("search.next"));
    let effects3 = app.process_commands();
    assert_eq!(
        app.active_pane().active_page,
        1,
        "wrap = false stops at first hit"
    );
    assert!(
        !effects3.is_empty(),
        "expected info toast on boundary without wrap"
    );

    // `N` moves forward when backward search is active.
    app.enqueue_command(CommandInvocation::new("search.prev"));
    app.process_commands();
    assert_eq!(app.active_pane().active_page, 5);
}

#[test]
fn search_non_incremental_waits_for_enter() {
    let temp = TempDir::new("search_non_inc");
    let xdg = new_xdg(temp.path());
    std::fs::write(xdg.config_file(), "[search]\nincremental = false\n").unwrap();
    let cfg = Config::load_from_xdg(&xdg).unwrap();
    assert!(!cfg.raw.search.incremental);
    let (tx, _rx) = futures::channel::mpsc::unbounded();
    let mut app = AppState::new(xdg, cfg, tx);

    let pdf = temp.path().join("book.pdf");
    write_blank_pdf(&pdf, 3);
    app.open_path_in_active_pane(&pdf).unwrap();

    app.open_picker(PickerSource::Search);
    app.update_picker_query("alpha".to_owned());

    // Incremental = false: typing must NOT schedule debounce or start scan yet.
    assert!(app.search.query.is_empty());
    assert!(app.drain_pending_effects().is_empty());

    // Pressing Enter starts the search and arms pending_jump.
    let _ = app.commit_picker(false);
    assert!(app.picker.is_none());
    assert_eq!(app.search.query, "alpha");
    assert!(app.search.pending_jump);
    assert!(!app.search.done);
}

#[test]
fn config_theme_palette_override_over_custom_theme_and_sepia() {
    let temp = TempDir::new("theme_override");
    let xdg = new_xdg(temp.path());
    let themes_dir = xdg.config_dir.join("themes");
    std::fs::create_dir_all(&themes_dir).unwrap();
    std::fs::write(
        themes_dir.join("custom.toml"),
        r##"
name = "custom"
base00 = "#112233"
base01 = "#1a2b3c"
base02 = "#223344"
base03 = "#334455"
base04 = "#778899"
base05 = "#aabbcc"
base06 = "#ddeeff"
base07 = "#ffffff"
base08 = "#cc5555"
base09 = "#ccaa55"
base0A = "#ccaa55"
base0B = "#55aa77"
base0C = "#5588bb"
base0D = "#5588bb"
base0E = "#888888"
base0F = "#445566"
border_strong = "#2e2e2e"
page_frame = "#1e1e1e"
dark_paper = "#0f0f0f"
"##,
    )
    .unwrap();

    // Override base00 explicitly to `#0c0c0c` (identical to base16_mono default!)
    // and set custom sepia colors. Without raw-table override tracking, the
    // custom theme's `#112233` would overwrite `#0c0c0c`.
    std::fs::write(
        xdg.config_file(),
        r##"
[theme]
name = "custom"

[theme.palette]
base00 = "#0c0c0c"
sepia_paper = "#f5eedc"
sepia_ink = "#302820"
"##,
    )
    .unwrap();

    let cfg = Config::load_from_xdg(&xdg).unwrap();
    assert_eq!(cfg.raw.theme.name, "custom");
    assert_eq!(cfg.raw.theme.palette.base00, "#0c0c0c");
    assert_eq!(cfg.raw.theme.palette.base05, "#aabbcc");
    assert_eq!(cfg.raw.theme.palette.sepia_paper, "#f5eedc");
    assert_eq!(cfg.raw.theme.palette.sepia_ink, "#302820");
}

#[test]
fn config_deep_defaults_and_sanitization() {
    let temp = TempDir::new("deep_cfg");
    let xdg = new_xdg(temp.path());
    std::fs::write(
        xdg.config_file(),
        r##"
[window]
width = 100.0
height = 50.0

[general]
toast_duration_ms = 100
toast_error_duration_ms = 999999

[search]
case_mode = "sensitive"
incremental = false
wrap = false
debounce_ms = 5
max_hits = 999999

[magnify]
default_zoom = 10.0
zoom_step = 0.01
width = 50.0
height = 5000.0
nudge_px = 500.0

[picker]
visible_rows = 2
max_width = 120.0

[view]
wheel_scroll_px = 5000.0
half_page_ratio = 2.0
zoom_step = 5.0
min_zoom = 0.001
max_zoom = 999.0
show_header = false
show_statusline = false
show_progress_bar = false

[render]
worker_threads = 99
max_texture_edge = 9000

[[rules]]
pattern = "*.pdf"
zen_mode = true
scroll_step_px = 96.0
"##,
    )
    .unwrap();

    let cfg = Config::load_from_xdg(&xdg).unwrap();
    assert_eq!(cfg.raw.window.width, 320.0);
    assert_eq!(cfg.raw.window.height, 240.0);
    assert_eq!(cfg.raw.general.toast_duration_ms, 250);
    assert_eq!(cfg.raw.general.toast_error_duration_ms, 60_000);
    assert_eq!(cfg.raw.search.case_mode, SearchCaseMode::Sensitive);
    assert!(!cfg.raw.search.incremental);
    assert!(!cfg.raw.search.wrap);
    assert_eq!(cfg.raw.search.debounce_ms, 5);
    assert_eq!(cfg.raw.search.max_hits, 20_000);
    assert_eq!(cfg.raw.magnify.default_zoom, 6.0);
    assert_eq!(cfg.raw.magnify.zoom_step, 0.1);
    assert_eq!(cfg.raw.magnify.width, 120.0);
    assert_eq!(cfg.raw.magnify.height, 700.0);
    assert_eq!(cfg.raw.magnify.nudge_px, 200.0);
    assert_eq!(cfg.raw.picker.visible_rows, 4);
    assert_eq!(cfg.raw.picker.max_width, 320.0);
    assert_eq!(cfg.raw.view.wheel_scroll_px, 2000.0);
    assert_eq!(cfg.raw.view.half_page_ratio, 1.0);
    assert_eq!(cfg.raw.view.zoom_step, 3.0);
    assert_eq!(cfg.raw.view.min_zoom, 0.05);
    assert_eq!(cfg.raw.view.max_zoom, 16.0);
    assert!(!cfg.raw.view.show_header);
    assert!(!cfg.raw.view.show_statusline);
    assert!(!cfg.raw.view.show_progress_bar);
    assert_eq!(cfg.raw.render.worker_threads, 4);
    assert_eq!(cfg.raw.render.max_texture_edge, 3072);
    assert_eq!(
        cfg.zen_override_for_path(Some(Path::new("/tmp/a.pdf"))),
        Some(true)
    );
    let view = cfg.view_settings_for_path(Some(Path::new("/tmp/a.pdf")));
    assert_eq!(view.scroll_step_px, 96.0);
    // FontSizes default consistency.
    assert_eq!(cfg.raw.theme.font_sizes.picker_prompt, 17.5);
}

#[test]
fn dict_phrase_scan_stops_at_sentence_punctuation() {
    let temp = TempDir::new("dict_punct");
    let xdg = new_xdg(temp.path());
    let zip = build_yomitan_zip(
        temp.path(),
        "test.zip",
        &json!({ "title": "Mini", "revision": "1", "format": 3 }),
        &[(
            "term_bank_1.json",
            &json!([
                ["run", "", "v", "", 10, ["to move swiftly"], 1, ""],
                ["run away", "", "v", "", 100, ["to flee"], 2, ""]
            ]),
        )],
    );
    let db_path = xdg.dicts_db();
    import_yomitan_zip(&db_path, &zip).unwrap();

    let reader = DictReader::open_readonly(&db_path).unwrap();
    let res = reader
        .lookup_scan(
            &ScanWindow {
                text: "run. away from here".to_owned(),
                target_char_idx: 0,
            },
            4,
        )
        .unwrap();

    assert_eq!(res.entries[0].expression, "run");
    assert!(
        res.entries.iter().all(|g| g.expression != "run away"),
        "phrase scan must not cross sentence terminator '.'"
    );
}
