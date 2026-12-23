use std::io::Write;
use std::path::{Path, PathBuf};

use super::*;
use crate::render::WorkerEvent;

const POCKET_TTS_MODEL_URL: &str =
    "https://huggingface.co/kyutai/pocket-tts-onnx/resolve/main/model_int8.onnx";
const POCKET_TTS_ASSETS_URL: &str =
    "https://huggingface.co/kyutai/pocket-tts-onnx/resolve/main/assets.json";
const DICT_EN_URL: &str =
    "https://github.com/MarvNC/kaikki-to-yomitan/releases/latest/download/kty-en-en.zip";
const DICT_JP_URL: &str =
    "https://github.com/themoeway/jmdict-yomitan/releases/latest/download/JMdict_english.zip";

fn download_url_to_file(url: &str, dest: &Path) -> std::result::Result<(), String> {
    #[expect(deprecated, reason = "ring TLS provider chosen over aws-lc-rs")]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let mut resp = ureq::get(url)
        .call()
        .map_err(|e| format!("HTTP request failed for {url}: {e}"))?;
    let mut reader = resp.body_mut().as_reader();
    let tmp = dest.with_extension("part");
    let res = (|| -> std::io::Result<()> {
        let mut file = std::fs::File::create(&tmp)?;
        std::io::copy(&mut reader, &mut file)?;
        file.flush()?;
        std::fs::rename(&tmp, dest)?;
        Ok(())
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res.map_err(|e| format!("failed to write {}: {e}", dest.display()))
}

impl AppState {
    /// Explicitly download Pocket TTS INT8 model files into `[tts] model_dir`
    /// (or `$XDG_DATA_HOME/leaf/tts`). Never runs silently at startup.
    pub fn download_tts_model(&mut self) {
        let target_dir = self.tts_model_dir();
        if let Err(err) = std::fs::create_dir_all(&target_dir) {
            self.push_toast(
                NotifySeverity::Error,
                "TTS download failed",
                err.to_string(),
            );
            return;
        }
        let model_path = target_dir.join("model.onnx");
        let assets_path = target_dir.join("assets.json");
        self.push_toast(
            NotifySeverity::Info,
            "Downloading Pocket TTS...",
            format!("Target: {}", target_dir.display()),
        );
        let mut tx = self.worker_events_tx.clone();
        let _ = std::thread::Builder::new()
            .name("leaf-tts-download".to_owned())
            .spawn(move || {
                let res = download_url_to_file(POCKET_TTS_MODEL_URL, &model_path)
                    .and_then(|()| download_url_to_file(POCKET_TTS_ASSETS_URL, &assets_path));
                let _ = tx.try_send(WorkerEvent::DownloadFinished {
                    label: "Pocket TTS model".to_owned(),
                    dict_zip: None,
                    error: res.err(),
                });
            });
    }

    /// Explicitly download and auto-import an open-license Yomitan v3 dictionary (`en` or `jp`).
    pub fn download_dict(&mut self, raw_lang: &str) {
        let lang = raw_lang.trim().to_ascii_lowercase();
        let (label, url, filename) = match lang.as_str() {
            "en" | "english" => ("English (Kaikki)", DICT_EN_URL, "kty-en-en.zip"),
            "jp" | "ja" | "japanese" => ("Japanese (JMdict)", DICT_JP_URL, "JMdict_english.zip"),
            _ => {
                self.push_toast(
                    NotifySeverity::Warn,
                    "Usage: :dict.download <en|jp>",
                    format!("Unknown language '{raw_lang}'"),
                );
                return;
            }
        };
        let cache_dir = self.xdg.cache_dir.join("downloads");
        if let Err(err) = std::fs::create_dir_all(&cache_dir) {
            self.push_toast(
                NotifySeverity::Error,
                "Dictionary download failed",
                err.to_string(),
            );
            return;
        }
        let zip_path: PathBuf = cache_dir.join(filename);
        self.push_toast(
            NotifySeverity::Info,
            format!("Downloading {label}..."),
            "Will auto-import when finished",
        );
        let label_owned = label.to_owned();
        let mut tx = self.worker_events_tx.clone();
        let _ = std::thread::Builder::new()
            .name("leaf-dict-download".to_owned())
            .spawn(move || {
                let err = download_url_to_file(url, &zip_path).err();
                let dict_zip = if err.is_none() { Some(zip_path) } else { None };
                let _ = tx.try_send(WorkerEvent::DownloadFinished {
                    label: label_owned,
                    dict_zip,
                    error: err,
                });
            });
    }
}
