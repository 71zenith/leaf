use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use leaf_core::dict::{
    flatten_structured_content, import_yomitan_zip, list_dictionaries, remove_dictionary,
    set_dictionary_priority, toggle_dictionary,
};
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
