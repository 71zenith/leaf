use std::io::Write;
use std::path::{Path, PathBuf};

use super::*;
use crate::render::WorkerEvent;

const POCKET_TTS_MODEL_URL: &str =
    "https://huggingface.co/thewh1teagle/pocket-tts-onnx/resolve/main/en/model.onnx";
const POCKET_TTS_ASSETS_URL: &str =
    "https://huggingface.co/thewh1teagle/pocket-tts-onnx/resolve/main/en/assets.json";
const DICT_EN_URL: &str =
    "https://github.com/Ajatt-Tools/kaikki-to-rikaitan/releases/latest/download/kty-en-en.zip";
const DICT_JP_URL: &str =
    "https://github.com/themoeway/jmdict-yomitan/releases/latest/download/JMdict_english.zip";

pub(in crate::engine) fn is_remote_url(s: &str) -> bool {
    let trimmed = s.trim();
    trimmed.starts_with("http://") || trimmed.starts_with("https://")
}

fn remote_cache_filename(url: &str) -> String {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    url.hash(&mut hasher);
    let hash = hasher.finish();
    let without_query = url.split(['?', '#']).next().unwrap_or(url);
    let ext = without_query
        .rsplit('/')
        .next()
        .and_then(|seg| seg.rsplit_once('.'))
        .map(|(_, e)| e.to_ascii_lowercase())
        .filter(|e| matches!(e.as_str(), "pdf" | "epub" | "cbz"))
        .unwrap_or_else(|| "pdf".to_owned());
    let raw_stem = without_query
        .rsplit('/')
        .next()
        .and_then(|seg| seg.rsplit_once('.').map(|(s, _)| s).or(Some(seg)))
        .unwrap_or("document");
    let stem = crate::config::xdg::sanitize_filename_stem(raw_stem, 40);
    format!("{stem}_{hash:016x}.{ext}")
}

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
        tracing::warn!(url, dest = %dest.display(), "download failed; removing partial file");
        let _ = std::fs::remove_file(&tmp);
    }
    res.map_err(|e| format!("failed to write {}: {e}", dest.display()))
}

impl AppState {
    /// Download and open an HTTP/HTTPS document into the cache directory.
    pub fn open_remote_url(&mut self, url: String, slot: SplitSlot) {
        let cache_dir = self.xdg.cache_dir.join("remote");
        if let Err(err) = std::fs::create_dir_all(&cache_dir) {
            tracing::error!(dir = %cache_dir.display(), %err, "failed to create remote cache directory");
            self.push_toast(NotifySeverity::Error, "Remote open failed", err.to_string());
            return;
        }
        let dest = cache_dir.join(remote_cache_filename(&url));
        if dest.metadata().is_ok_and(|m| m.is_file() && m.len() > 0) {
            tracing::debug!(url = %url, path = %dest.display(), "remote document cache hit");
            if let Err(err) = self.open_path_in_slot_auto(&dest, slot) {
                tracing::error!(path = %dest.display(), %err, "failed to open cached remote document");
                self.push_toast(NotifySeverity::Error, "Remote open failed", err.to_string());
            }
            return;
        }
        tracing::info!(url = %url, dest = %dest.display(), ?slot, "starting remote document download");
        self.push_toast(
            NotifySeverity::Info,
            "Downloading remote document...",
            url.clone(),
        );
        let tx = self.worker_events_tx.clone();
        crate::render::pool::spawn_named("leaf-remote-open", move || {
            let err = download_url_to_file(&url, &dest).err();
            crate::render::pool::send_event(
                &tx,
                WorkerEvent::RemoteDocumentReady {
                    url,
                    path: dest,
                    slot,
                    error: err,
                },
            );
        });
    }

    /// Download Pocket TTS INT8 model files into `[tts] model_dir` (or
    /// `$XDG_DATA_HOME/leaf/tts`). Never runs silently at startup.
    pub fn download_tts_model(&mut self) {
        let target_dir = self.tts_model_dir();
        if let Err(err) = std::fs::create_dir_all(&target_dir) {
            tracing::error!(dir = %target_dir.display(), %err, "failed to create TTS model directory");
            self.push_toast(
                NotifySeverity::Error,
                "TTS download failed",
                err.to_string(),
            );
            return;
        }
        let model_path = target_dir.join("model.onnx");
        let assets_path = target_dir.join("assets.json");
        tracing::info!(dir = %target_dir.display(), "starting Pocket TTS model download");
        self.push_toast(
            NotifySeverity::Info,
            "Downloading Pocket TTS...",
            format!("Target: {}", target_dir.display()),
        );
        let tx = self.worker_events_tx.clone();
        crate::render::pool::spawn_named("leaf-tts-download", move || {
            let res = download_url_to_file(POCKET_TTS_MODEL_URL, &model_path)
                .and_then(|()| download_url_to_file(POCKET_TTS_ASSETS_URL, &assets_path));
            crate::render::pool::send_event(
                &tx,
                WorkerEvent::TaskFinished {
                    label: "Pocket TTS model".to_owned(),
                    dict_zip: None,
                    error: res.err(),
                },
            );
        });
    }

    /// Download and auto-import an open-license Yomitan v3 dictionary (`en` or `jp`).
    pub fn download_dict(&mut self, raw_lang: &str) {
        let lang = raw_lang.trim().to_ascii_lowercase();
        let (label, url, filename) = match lang.as_str() {
            "en" | "english" => ("English (Kaikki)", DICT_EN_URL, "kty-en-en.zip"),
            "jp" | "ja" | "japanese" => ("Japanese (JMdict)", DICT_JP_URL, "JMdict_english.zip"),
            _ => {
                tracing::warn!(
                    lang = raw_lang,
                    "dict.download called with unknown language"
                );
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
            tracing::error!(dir = %cache_dir.display(), %err, "failed to create dictionary download cache directory");
            self.push_toast(
                NotifySeverity::Error,
                "Dictionary download failed",
                err.to_string(),
            );
            return;
        }
        let zip_path: PathBuf = cache_dir.join(filename);
        tracing::info!(label, url, dest = %zip_path.display(), "starting dictionary download");
        self.push_toast(
            NotifySeverity::Info,
            format!("Downloading {label}..."),
            "Will auto-import when finished",
        );
        let label_owned = label.to_owned();
        let tx = self.worker_events_tx.clone();
        crate::render::pool::spawn_named("leaf-dict-download", move || {
            let err = download_url_to_file(url, &zip_path).err();
            let dict_zip = if err.is_none() { Some(zip_path) } else { None };
            crate::render::pool::send_event(
                &tx,
                WorkerEvent::TaskFinished {
                    label: label_owned,
                    dict_zip,
                    error: err,
                },
            );
        });
    }
}
