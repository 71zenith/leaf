use std::io::{Read, Write};
use std::net::{IpAddr, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use super::*;
use crate::render::WorkerEvent;

const MAX_DOWNLOAD_BYTES: u64 = 512 * 1024 * 1024;
const MAX_REDIRECTS: usize = 5;
static DOWNLOAD_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn is_global_unicast_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, _, _] = v4.octets();
            let is_cgnat = a == 100 && (64..=127).contains(&b);
            !v4.is_loopback()
                && !v4.is_private()
                && !v4.is_link_local()
                && !v4.is_unspecified()
                && !v4.is_multicast()
                && !v4.is_broadcast()
                && !v4.is_documentation()
                && !is_cgnat
                && a != 0
        }
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_global_unicast_ip(IpAddr::V4(mapped));
            }
            let seg0 = v6.segments()[0];
            let is_ula = (seg0 & 0xfe00) == 0xfc00;
            let is_link_local = (seg0 & 0xffc0) == 0xfe80;
            !v6.is_loopback()
                && !v6.is_unspecified()
                && !v6.is_multicast()
                && !is_ula
                && !is_link_local
        }
    }
}

fn extract_https_host_port(url: &str) -> crate::Result<(&str, u16)> {
    let rest = url
        .strip_prefix("https://")
        .ok_or_else(|| crate::LeafError::Http("only https:// URLs are allowed".to_owned()))?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    if authority.is_empty() || authority.contains('@') {
        return Err(crate::LeafError::Http(
            "invalid URL authority (empty or contains userinfo)".to_owned(),
        ));
    }
    if let Some(after_bracket) = authority.strip_prefix('[') {
        let (host, tail) = after_bracket
            .split_once(']')
            .ok_or_else(|| crate::LeafError::Http("unclosed IPv6 host literal".to_owned()))?;
        let port = if tail.is_empty() {
            443
        } else if let Some(p) = tail.strip_prefix(':') {
            p.parse::<u16>()
                .map_err(|_| crate::LeafError::Http("invalid URL port".to_owned()))?
        } else {
            return Err(crate::LeafError::Http("invalid IPv6 authority".to_owned()));
        };
        Ok((host, port))
    } else if let Some((host, p)) = authority.rsplit_once(':') {
        let port = p
            .parse::<u16>()
            .map_err(|_| crate::LeafError::Http("invalid URL port".to_owned()))?;
        Ok((host, port))
    } else {
        Ok((authority, 443))
    }
}

fn validate_https_public_url(url: &str) -> crate::Result<()> {
    let (host, port) = extract_https_host_port(url)?;
    if let Ok(ip) = host.parse::<IpAddr>() {
        if !is_global_unicast_ip(ip) {
            return Err(crate::LeafError::Http(format!(
                "blocked non-public IP address: {ip}"
            )));
        }
        return Ok(());
    }
    let addrs = (host, port)
        .to_socket_addrs()
        .map_err(|e| crate::LeafError::Http(format!("DNS resolution failed for {host}: {e}")))?;
    let mut saw_any = false;
    for sock in addrs {
        saw_any = true;
        if !is_global_unicast_ip(sock.ip()) {
            return Err(crate::LeafError::Http(format!(
                "blocked download target resolving to non-public IP: {}",
                sock.ip()
            )));
        }
    }
    if !saw_any {
        return Err(crate::LeafError::Http(format!(
            "no addresses resolved for {host}"
        )));
    }
    Ok(())
}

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

fn download_url_to_file(url: &str, dest: &Path) -> crate::Result<()> {
    #[expect(deprecated, reason = "ring TLS provider chosen over aws-lc-rs")]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .max_redirects(0)
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_recv_body(Some(Duration::from_secs(60)))
        .timeout_global(Some(Duration::from_secs(180)))
        .build()
        .into();
    let mut current_url = url.to_owned();
    let mut hops = 0usize;
    let mut resp = loop {
        validate_https_public_url(&current_url)?;
        let r = agent.get(&current_url).call().map_err(|e| {
            crate::LeafError::Http(format!("HTTP request failed for {current_url}: {e}"))
        })?;
        let status = r.status().as_u16();
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            if hops >= MAX_REDIRECTS {
                return Err(crate::LeafError::Http(format!(
                    "too many redirects downloading {url}"
                )));
            }
            let loc = r
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| {
                    crate::LeafError::Http("redirect response missing Location header".to_owned())
                })?;
            if loc.starts_with("https://") {
                current_url = loc.to_owned();
            } else if loc.starts_with('/') {
                let (host, port) = extract_https_host_port(&current_url)?;
                if port == 443 {
                    current_url = format!("https://{host}{loc}");
                } else {
                    current_url = format!("https://{host}:{port}{loc}");
                }
            } else {
                return Err(crate::LeafError::Http(format!(
                    "blocked redirect to disallowed URL: {loc}"
                )));
            }
            hops += 1;
            continue;
        }
        break r;
    };
    let mut reader = resp.body_mut().as_reader().take(MAX_DOWNLOAD_BYTES + 1);
    let seq = DOWNLOAD_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!(
        ".{}.{}.{seq}.part",
        dest.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("download"),
        std::process::id(),
    );
    let tmp = dest.with_file_name(tmp_name);
    let res = (|| -> std::io::Result<()> {
        let mut file = std::fs::File::create(&tmp)?;
        let copied = std::io::copy(&mut reader, &mut file)?;
        if copied > MAX_DOWNLOAD_BYTES {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("download exceeds {MAX_DOWNLOAD_BYTES} byte cap"),
            ));
        }
        file.flush()?;
        file.sync_all()?;
        std::fs::rename(&tmp, dest)?;
        Ok(())
    })();
    if res.is_err() {
        tracing::warn!(url, dest = %dest.display(), "download failed; removing partial file");
        let _ = std::fs::remove_file(&tmp);
    }
    res.map_err(|e| crate::LeafError::Http(format!("failed to write {}: {e}", dest.display())))
}

impl AppState {
    /// Download and open an HTTP/HTTPS document into the cache directory.
    pub fn open_remote_url(&mut self, url: String, slot: SplitSlot) {
        if self.ipc_block_unsafe {
            tracing::warn!(url = %url, "blocked remote URL open over IPC");
            self.toast_warn(
                "Blocked over IPC",
                "remote URL open requires --ipc-allow-unsafe",
            );
            return;
        }
        let cache_dir = self.xdg.cache_dir.join("remote");
        if let Err(err) = std::fs::create_dir_all(&cache_dir) {
            tracing::error!(dir = %cache_dir.display(), %err, "failed to create remote cache directory");
            self.toast_error("Remote open failed", err.to_string());
            return;
        }
        let dest = cache_dir.join(remote_cache_filename(&url));
        if dest.metadata().is_ok_and(|m| m.is_file() && m.len() > 0) {
            tracing::debug!(url = %url, path = %dest.display(), "remote document cache hit");
            if let Err(err) = self.open_path_in_slot_auto(&dest, slot) {
                tracing::error!(path = %dest.display(), %err, "failed to open cached remote document");
                self.toast_error("Remote open failed", err.to_string());
            }
            return;
        }
        tracing::info!(url = %url, dest = %dest.display(), ?slot, "starting remote document download");
        self.toast_info("Downloading remote document...", url.clone());
        let tx = self.worker_events_tx.clone();
        self.spawn_background("leaf-remote-open", move || {
            let err = download_url_to_file(&url, &dest)
                .err()
                .map(|e| e.to_string());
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
            self.toast_error("TTS download failed", err.to_string());
            return;
        }
        let model_path = target_dir.join("model.onnx");
        let assets_path = target_dir.join("assets.json");
        tracing::info!(dir = %target_dir.display(), "starting Pocket TTS model download");
        self.toast_info(
            "Downloading Pocket TTS...",
            format!("Target: {}", target_dir.display()),
        );
        let tx = self.worker_events_tx.clone();
        self.spawn_background("leaf-tts-download", move || {
            let res = download_url_to_file(POCKET_TTS_MODEL_URL, &model_path)
                .and_then(|()| download_url_to_file(POCKET_TTS_ASSETS_URL, &assets_path));
            crate::render::pool::send_event(
                &tx,
                WorkerEvent::TaskFinished {
                    label: "Pocket TTS model".to_owned(),
                    dict_zip: None,
                    clipboard_text: None,
                    error: res.err().map(|e| e.to_string()),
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
                self.toast_warn(
                    "Usage: :dict.download <en|jp>",
                    format!("Unknown language '{raw_lang}'"),
                );
                return;
            }
        };
        let cache_dir = self.xdg.cache_dir.join("downloads");
        if let Err(err) = std::fs::create_dir_all(&cache_dir) {
            tracing::error!(dir = %cache_dir.display(), %err, "failed to create dictionary download cache directory");
            self.toast_error("Dictionary download failed", err.to_string());
            return;
        }
        let zip_path: PathBuf = cache_dir.join(filename);
        tracing::info!(label, url, dest = %zip_path.display(), "starting dictionary download");
        self.toast_info(
            format!("Downloading {label}..."),
            "Will auto-import when finished",
        );
        let label_owned = label.to_owned();
        let tx = self.worker_events_tx.clone();
        self.spawn_background("leaf-dict-download", move || {
            let err = download_url_to_file(url, &zip_path)
                .err()
                .map(|e| e.to_string());
            let dict_zip = if err.is_none() { Some(zip_path) } else { None };
            crate::render::pool::send_event(
                &tx,
                WorkerEvent::TaskFinished {
                    label: label_owned,
                    dict_zip,
                    clipboard_text: None,
                    error: err,
                },
            );
        });
    }
}

/// Verify a downloaded file against a pinned lowercase hex BLAKE3 digest.
#[allow(dead_code)]
pub(crate) fn verify_file_blake3(path: &Path, expected_hex: &str) -> crate::Result<()> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = blake3::Hasher::new();
    std::io::copy(&mut file, &mut hasher)?;
    let actual = hasher.finalize().to_hex();
    if actual.as_str() != expected_hex.trim().to_ascii_lowercase() {
        return Err(crate::LeafError::Http(format!(
            "checksum mismatch for {}: expected {expected_hex}, got {actual}",
            path.display()
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_non_https_and_non_public_ips() {
        assert!(validate_https_public_url("http://example.com/a.pdf").is_err());
        assert!(validate_https_public_url("https://127.0.0.1/a.pdf").is_err());
        assert!(validate_https_public_url("https://169.254.169.254/latest").is_err());
        assert!(validate_https_public_url("https://10.0.0.1/a.pdf").is_err());
        assert!(validate_https_public_url("https://[::1]/a.pdf").is_err());
        assert!(validate_https_public_url("https://[::ffff:127.0.0.1]/a.pdf").is_err());
        assert!(validate_https_public_url("https://user:pass@example.com/a.pdf").is_err());
        assert!(is_global_unicast_ip("93.184.216.34".parse().expect("ip")));
        assert!(!is_global_unicast_ip("100.64.0.1".parse().expect("ip")));
        assert!(!is_global_unicast_ip("192.168.1.1".parse().expect("ip")));
    }

    #[test]
    fn verify_file_blake3_accepts_match_and_rejects_mismatch() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("asset.bin");
        let payload = b"leaf-pinned-asset";
        std::fs::write(&file, payload).expect("write");
        let digest = blake3::hash(payload).to_hex().to_string();
        assert!(verify_file_blake3(&file, &digest).is_ok());
        assert!(verify_file_blake3(&file, "0000").is_err());
    }
}
