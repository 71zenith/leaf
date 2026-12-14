use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use leaf_core::command::CommandInvocation;
use leaf_core::config::{Config, XdgDirs};
use leaf_core::dict::{
    DictReader, ScanWindow, deinflect_word, flatten_structured_content, import_yomitan_zip,
    list_dictionaries, remove_dictionary, set_dictionary_priority, toggle_dictionary,
};
use leaf_core::engine::{AppState, InputMode};
use leaf_core::keymap::{KeyResolution, KeyResolver};
use leaf_core::pipe::{PipeTokens, build_pipe_argv, default_tesseract_ocr_pipe};
use serde_json::json;
use zip::write::SimpleFileOptions;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        let id = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("leaf_test_{prefix}_{}_{id}", std::process::id()));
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

fn build_yomitan_zip(
    dir: &Path,
    name: &str,
    index_json: &serde_json::Value,
    term_banks: &[(&str, &serde_json::Value)],
    meta_banks: &[(&str, &serde_json::Value)],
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

    for (entry_name, val) in meta_banks {
        writer.start_file(*entry_name, opts).unwrap();
        writer
            .write_all(serde_json::to_string(val).unwrap().as_bytes())
            .unwrap();
    }

    writer.finish().unwrap();
    zip_path
}

fn new_test_app(temp: &TempDir) -> AppState {
    let xdg = XdgDirs::for_temp_root(temp.path());
    let _ = std::fs::create_dir_all(&xdg.config_dir);
    let _ = std::fs::create_dir_all(&xdg.data_dir);
    let _ = std::fs::create_dir_all(&xdg.state_dir);
    let _ = std::fs::create_dir_all(&xdg.cache_dir);
    let cfg = Config::load_from_xdg(&xdg).expect("load default config");
    let (tx, _rx) = futures::channel::mpsc::unbounded();
    AppState::new(xdg, cfg, tx)
}

#[test]
fn welcome_mode_startup_which_key_and_doc_guards() {
    let temp = TempDir::new("modes");
    let mut app = new_test_app(&temp);

    // Starts in Welcome mode when initial pane is Empty.
    assert_eq!(app.mode, InputMode::Welcome);
    assert_eq!(app.mode.status_label(), "WELCOME");

    // Pressing SPC resolves into which-key entries for Welcome mode.
    let mut resolver = KeyResolver::default();
    match resolver.feed("SPC", &app.trie, app.mode) {
        KeyResolution::Pending {
            start_which_key_seq: Some(seq),
        } => {
            assert!(resolver.on_which_key_timer(seq));
            let (_tokens, entries) = resolver.active_which_key().expect("welcome which-key");
            assert!(!entries.is_empty(), "SPC should show welcome which-key");
        }
        other => panic!("expected Pending with which-key seq in Welcome, got {other:?}"),
    }
    resolver.clear();

    // Document-only submodes & commands must be blocked when no doc is open.
    for cmd_name in [
        "mode.magnify",
        "mode.region_select",
        "pipe.ocr",
        "mode.link_hints",
        "dict.lookup_selection",
    ] {
        app.enqueue_command(CommandInvocation::new(cmd_name));
        let _ = app.process_commands();
        assert_eq!(
            app.mode,
            InputMode::Welcome,
            "{cmd_name} must not change mode when Empty"
        );
        assert!(
            app.float.is_none(),
            "{cmd_name} must not open float on Empty"
        );
    }

    // Switching into Library transitions base mode to Library and exposes library which-key.
    app.enqueue_command(CommandInvocation::new("library.open"));
    let _ = app.process_commands();
    assert_eq!(app.mode, InputMode::Library);
    match resolver.feed("SPC", &app.trie, app.mode) {
        KeyResolution::Pending {
            start_which_key_seq: Some(seq),
        } => {
            assert!(resolver.on_which_key_timer(seq));
            let (_tokens, entries) = resolver.active_which_key().expect("library which-key");
            assert!(!entries.is_empty(), "SPC should show library which-key");
        }
        other => panic!("expected Pending with which-key seq in Library, got {other:?}"),
    }

    // Doc-only commands stay blocked in Library too.
    app.enqueue_command(CommandInvocation::new("pipe.ocr"));
    let _ = app.process_commands();
    assert_eq!(app.mode, InputMode::Library);
}

#[test]
fn tesseract_ocr_pipe_config_and_argv_substitution() {
    let ocr = default_tesseract_ocr_pipe();
    assert_eq!(ocr.program, "tesseract");
    assert_eq!(ocr.args, vec!["{region_png}", "stdout"]);
    assert_eq!(ocr.output.as_deref(), Some("float"));
    assert!(ocr.region);

    let tokens = PipeTokens {
        file: "/tmp/my book.pdf".to_owned(),
        page_1based: "7".to_owned(),
        region_png: "/tmp/region capture.png".to_owned(),
        ..Default::default()
    };
    let argv = build_pipe_argv(&ocr, &tokens);
    assert_eq!(argv, vec!["/tmp/region capture.png", "stdout"]);
}

#[test]
fn yomitan_importer_flattening_freq_upgrade_and_management() {
    let temp = TempDir::new("dict_import");
    let db_path = temp.path().join("dicts.db");

    // Check recursive structured-content flattener directly.
    let sc = json!({
        "type": "structured-content",
        "content": [
            {"tag": "div", "content": "First line."},
            {"tag": "img", "path": "ignored.png"},
            {"type": "image", "path": "also_ignored.png"},
            {"tag": "ul", "content": [
                {"tag": "li", "content": ["item ", {"type": "text", "text": "one"}]},
                {"tag": "li", "content": ["item two", {"tag": "br"}, "cont"]}
            ]}
        ]
    });
    let flattened = flatten_structured_content(&sc);
    assert!(flattened.contains("First line."));
    assert!(flattened.contains("· item one"));
    assert!(flattened.contains("· item two\ncont"));
    assert!(!flattened.contains("ignored.png"));

    // Invalid format (!= 3) must be rejected.
    let bad_zip = build_yomitan_zip(
        temp.path(),
        "bad.zip",
        &json!({"title": "BadDict", "revision": "v1", "format": 2}),
        &[],
        &[],
    );
    assert!(import_yomitan_zip(&db_path, &bad_zip).is_err());

    // Valid Yomitan v3 archive with mixed glossaries & 3 freq shapes.
    let v1_zip = build_yomitan_zip(
        temp.path(),
        "en_v1.zip",
        &json!({"title": "TestEN", "revision": "r1", "format": 3}),
        &[(
            "term_bank_1.json",
            &json!([
                ["alpha", "ˈælfə", "n", "", 100, ["first letter"], 1, ""],
                ["beta", "", "n", "", 90, [sc], 2, ""]
            ]),
        )],
        &[(
            "term_meta_bank_1.json",
            &json!([
                ["alpha", "freq", 142],
                ["beta", "freq", {"value": 500, "displayValue": "top 500"}],
                ["gamma", "freq", {"reading": "x", "frequency": {"value": 88, "displayValue": "#88"}}]
            ]),
        )],
    );

    let sum1 = import_yomitan_zip(&db_path, &v1_zip).expect("import v1");
    assert_eq!(sum1.title, "TestEN");
    assert_eq!(sum1.entry_count, 2);
    assert_eq!(sum1.meta_count, 3);

    // Re-importing same title replaces cleanly instead of duplicating rows.
    let v2_zip = build_yomitan_zip(
        temp.path(),
        "en_v2.zip",
        &json!({"title": "TestEN", "revision": "r2", "format": 3}),
        &[(
            "term_bank_1.json",
            &json!([["alpha", "", "n", "", 200, ["updated gloss"], 1, ""]]),
        )],
        &[],
    );
    let sum2 = import_yomitan_zip(&db_path, &v2_zip).expect("upgrade v2");
    assert_eq!(sum2.revision, "r2");
    assert_eq!(sum2.entry_count, 1);

    let dicts = list_dictionaries(&db_path).expect("list");
    assert_eq!(dicts.len(), 1);
    assert_eq!(dicts[0].revision, "r2");
    assert!(dicts[0].enabled);

    assert!(!toggle_dictionary(&db_path, "TestEN").expect("toggle off"));
    set_dictionary_priority(&db_path, "TestEN", 10).expect("priority");
    let dicts = list_dictionaries(&db_path).expect("list after updates");
    assert!(!dicts[0].enabled);
    assert_eq!(dicts[0].priority, 10);

    remove_dictionary(&db_path, "TestEN").expect("remove");
    assert!(list_dictionaries(&db_path).expect("empty").is_empty());
}

#[test]
fn english_deinflector_and_lookup_scan_features() {
    // Unit-check deinflector directly for irregulars, doubled consonants, silent-e.
    let has_lemma =
        |word: &str, target: &str| deinflect_word(word).iter().any(|(l, _)| l == target);
    assert!(has_lemma("went", "go"));
    assert!(has_lemma("better", "good"));
    assert!(has_lemma("stopped", "stop"));
    assert!(has_lemma("running", "run"));
    assert!(has_lemma("baked", "bake"));
    assert!(has_lemma("making", "make"));
    assert!(has_lemma("king's", "king"));

    let temp = TempDir::new("dict_lookup");
    let db_path = temp.path().join("dicts.db");
    let zip_path = build_yomitan_zip(
        temp.path(),
        "english.zip",
        &json!({"title": "English Core", "revision": "1.0", "format": 3}),
        &[(
            "term_bank_1.json",
            &json!([
                [
                    "unforgivable",
                    "",
                    "adj",
                    "",
                    50,
                    ["not able to be forgiven"],
                    1,
                    ""
                ],
                [
                    "go",
                    "",
                    "v",
                    "",
                    100,
                    ["move from one place to another"],
                    2,
                    ""
                ],
                ["stop", "", "v", "", 90, ["cease moving"], 3, ""],
                ["give", "", "v", "", 60, ["hand over"], 4, ""],
                [
                    "give up",
                    "",
                    "v phrasal",
                    "",
                    200,
                    ["surrender or quit"],
                    5,
                    ""
                ],
                ["impossible", "", "adj", "", 80, ["not possible"], 6, ""]
            ]),
        )],
        &[("term_meta_bank_1.json", &json!([["give up", "freq", 842]]))],
    );
    import_yomitan_zip(&db_path, &zip_path).expect("import english");

    let reader = DictReader::open_readonly(&db_path).expect("open reader");

    // 1. ALL-CAPS normalization ("UNFORGIVABLE!")
    let caps_res = reader
        .lookup_scan(
            &ScanWindow {
                text: "That act is UNFORGIVABLE!".to_owned(),
                target_char_idx: 15,
            },
            4,
        )
        .expect("caps lookup");
    assert_eq!(caps_res.entries[0].expression, "unforgivable");

    // 2. Irregular ("went" -> "go") & doubled consonant ("stopped" -> "stop")
    let went_res = reader
        .lookup_scan(
            &ScanWindow {
                text: "She went home".to_owned(),
                target_char_idx: 5,
            },
            4,
        )
        .expect("irregular lookup");
    assert_eq!(went_res.entries[0].expression, "go");

    let stop_res = reader
        .lookup_scan(
            &ScanWindow {
                text: "They stopped abruptly".to_owned(),
                target_char_idx: 7,
            },
            4,
        )
        .expect("doubled consonant lookup");
    assert_eq!(stop_res.entries[0].expression, "stop");

    // 3. Phrasal verb ("gave up" -> "give up") outranks single word ("give") and carries freq
    let phrasal_res = reader
        .lookup_scan(
            &ScanWindow {
                text: "He gave up quickly".to_owned(),
                target_char_idx: 4,
            },
            4,
        )
        .expect("phrasal lookup");
    assert_eq!(phrasal_res.entries[0].expression, "give up");
    assert_eq!(phrasal_res.entries[0].freq_badge.as_deref(), Some("842"));

    // 4. Hyphenated line-break stitch ("impos-\nsible") yields both char ranges
    let wrap_text = "It seemed impos-\nsible today.";
    let wrap_idx = wrap_text.find("impos").unwrap() + 2;
    let wrap_res = reader
        .lookup_scan(
            &ScanWindow {
                text: wrap_text.to_owned(),
                target_char_idx: wrap_idx,
            },
            4,
        )
        .expect("hyphen wrap lookup");
    assert_eq!(wrap_res.entries[0].expression, "impossible");
    assert_eq!(
        wrap_res.matched_char_ranges.len(),
        2,
        "hyphen wrap should highlight both fragments"
    );
}
