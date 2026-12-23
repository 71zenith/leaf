use std::path::PathBuf;

use super::*;

const POCKET_TTS_MODEL_URL: &str =
    "https://huggingface.co/kyutai/pocket-tts-onnx/resolve/main/model_int8.onnx";
const POCKET_TTS_ASSETS_URL: &str =
    "https://huggingface.co/kyutai/pocket-tts-onnx/resolve/main/assets.json";
const DICT_EN_URL: &str =
    "https://github.com/MarvNC/kaikki-to-yomitan/releases/latest/download/kty-en-en.zip";
const DICT_JP_URL: &str =
    "https://github.com/themoeway/jmdict-yomitan/releases/latest/download/JMdict_english.zip";

fn run_curl_download(url: &str, dest: &std::path::Path) -> std::result::Result<(), String> {
    let status = std::process::Command::new("curl")
        .args(["-fSL", "--retry", "2", "-o"])
        .arg(dest)
        .arg(url)
        .status()
        .map_err(|e| format!("failed to launch curl: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        let _ = std::fs::remove_file(dest);
        Err(format!("curl exited with {status} for {url}"))
    }
}

impl AppState {
    /// Explicitly download Pocket TTS INT8 model files into `[tts] model_dir`
    /// (or `$XDG_DATA_HOME/leaf/tts`). Never runs silently at startup.
    pub fn download_tts_model(&mut self) {
        let configured = self.config.raw.tts.model_dir.trim();
        let target_dir = if configured.is_empty() {
            self.xdg.data_dir.join("tts")
        } else {
            crate::config::expand_tilde(std::path::Path::new(configured))
        };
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
        let dir_display = target_dir.display().to_string();
        let _ = std::thread::Builder::new()
            .name("leaf-tts-download".to_owned())
            .spawn(move || {
                let res = run_curl_download(POCKET_TTS_MODEL_URL, &model_path)
                    .and_then(|()| run_curl_download(POCKET_TTS_ASSETS_URL, &assets_path));
                match res {
                    Ok(()) => {
                        tracing::info!(dir = %dir_display, "Pocket TTS model download complete")
                    }
                    Err(err) => tracing::warn!(%err, "Pocket TTS download failed"),
                }
            });
    }

    /// Explicitly download and import an open-license Yomitan v3 dictionary (`en` or `jp`).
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
        let dict_db_dir = self.xdg.data_dir.join("dicts");
        self.push_toast(
            NotifySeverity::Info,
            format!("Downloading {label}..."),
            format!("Will import into {}", dict_db_dir.display()),
        );
        let _ = std::thread::Builder::new()
            .name("leaf-dict-download".to_owned())
            .spawn(move || {
                if let Err(err) = run_curl_download(url, &zip_path) {
                    tracing::warn!(%err, %label, "dictionary download failed");
                    return;
                }
                tracing::info!(
                    %label,
                    path = %zip_path.display(),
                    "dictionary downloaded; run :dict.import <path> to import"
                );
            });
    }
}
