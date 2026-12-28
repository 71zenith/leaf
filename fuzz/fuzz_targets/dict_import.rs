#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(dir) = tempfile::tempdir() else {
        return;
    };
    let zip_path = dir.path().join("fuzz.zip");
    let db_path = dir.path().join("dicts.db");
    if std::fs::write(&zip_path, data).is_ok() {
        let _ = leaf_core::dict::import::import_yomitan_zip(&db_path, &zip_path);
    }
});
