use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use image::{DynamicImage, ImageFormat, imageops::FilterType};

use crate::buffer::{
    DocFormat, build_cbz_page_remap, open_doc_with_epub_config, rasterize_mupdf_page,
};
use crate::config::EpubConfig;

const COVER_MAX_W: u32 = 240;
const COVER_MAX_H: u32 = 360;
const COVER_LRU_CAP: usize = 250;

#[derive(Debug, Clone)]
pub struct CachedCover {
    pub width: u32,
    pub height: u32,
    pub rgba: Arc<[u8]>,
}

#[derive(Debug, Default)]
pub struct CoverCache {
    entries: HashMap<String, CachedCover>,
    lru: VecDeque<String>,
    in_flight: HashSet<String>,
    failed: HashSet<String>,
}

impl CoverCache {
    pub fn get(&mut self, key: &str) -> Option<&CachedCover> {
        self.touch(key);
        self.entries.get(key)
    }

    pub fn touch(&mut self, key: &str) {
        if self.entries.contains_key(key) {
            self.lru.retain(|k| k != key);
            self.lru.push_back(key.to_owned());
        }
    }

    pub fn contains(&self, key: &str) -> bool {
        self.entries.contains_key(key)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&String, &CachedCover)> {
        self.entries.iter()
    }

    pub fn is_in_flight_or_failed(&self, key: &str) -> bool {
        self.in_flight.contains(key) || self.failed.contains(key)
    }

    pub fn mark_in_flight(&mut self, key: String) {
        self.in_flight.insert(key);
    }

    pub fn unmark_in_flight(&mut self, key: &str) {
        self.in_flight.remove(key);
    }

    pub fn mark_failed(&mut self, key: &str) {
        self.in_flight.remove(key);
        self.failed.insert(key.to_owned());
    }

    pub fn insert(&mut self, key: String, cover: CachedCover) -> Vec<String> {
        self.in_flight.remove(&key);
        self.failed.remove(&key);
        self.lru.retain(|k| k != &key);
        self.lru.push_back(key.clone());
        self.entries.insert(key, cover);

        let mut evicted = Vec::new();
        while self.entries.len() > COVER_LRU_CAP {
            if let Some(oldest) = self.lru.pop_front() {
                if self.entries.remove(&oldest).is_some() {
                    evicted.push(oldest);
                }
            } else {
                break;
            }
        }
        evicted
    }

    pub fn remove(&mut self, key: &str) {
        self.entries.remove(key);
        self.lru.retain(|k| k != key);
        self.failed.remove(key);
        self.in_flight.remove(key);
    }

    /// Drop cached covers + failure marks (in-flight jobs keep their
    /// slots and reinsert fresh results). Used on library reload so a
    /// replaced cover file / transient failure cannot serve forever.
    pub fn clear_all(&mut self) {
        self.entries.clear();
        self.lru.clear();
        self.failed.clear();
    }
}

fn leaf_cover_cache_path(covers_dir: &Path, doc_path: &Path) -> PathBuf {
    // Raw path bytes so distinct non-UTF8 paths cannot collide via lossy
    // conversion; nanosecond mtime so same-second replacements differ.
    // (Linux-only project: OsStrExt is always available.)
    let path_bytes = std::os::unix::ffi::OsStrExt::as_bytes(doc_path.as_os_str());
    let mut hash_input = path_bytes.to_vec();
    if let Ok(metadata) = std::fs::metadata(doc_path) {
        let mtime_nanos = metadata
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        hash_input.extend_from_slice(&mtime_nanos.to_be_bytes());
        hash_input.extend_from_slice(&metadata.len().to_be_bytes());
    }
    let hash = blake3::hash(&hash_input).to_hex();
    covers_dir.join(format!("{hash}.jpg"))
}

fn resize_dyn_image_rgba(img: DynamicImage) -> (u32, u32, Arc<[u8]>) {
    let (w, h) = (img.width(), img.height());
    let resized = if w > COVER_MAX_W || h > COVER_MAX_H {
        img.resize(COVER_MAX_W, COVER_MAX_H, FilterType::Triangle)
    } else {
        img
    };
    let rgba = resized.to_rgba8();
    let rw = rgba.width();
    let rh = rgba.height();
    (rw, rh, Arc::from(rgba.into_raw()))
}

pub fn load_or_generate_cover(
    item_key: &str,
    calibre_cover: Option<&Path>,
    doc_fallback: Option<(DocFormat, &Path)>,
    covers_dir: &Path,
    epub_cfg: &EpubConfig,
) -> Result<Option<CachedCover>, String> {
    let _ = item_key;
    // Disk thumbnail first, keyed by the actual cover source so a replaced
    // `cover.jpg` changes the key instead of serving the stale thumbnail.
    let cache_key_path = calibre_cover
        .filter(|p| p.exists())
        .or_else(|| doc_fallback.map(|(_, p)| p).filter(|p| p.exists()));
    if let Some(key_path) = cache_key_path
        && let Ok(img) = image::open(leaf_cover_cache_path(covers_dir, key_path))
    {
        let (width, height, rgba) = resize_dyn_image_rgba(img);
        return Ok(Some(CachedCover {
            width,
            height,
            rgba,
        }));
    }

    // 1. Direct Calibre `cover.jpg` path
    if let Some(cpath) = calibre_cover
        && cpath.exists()
        && let Ok(img) = image::open(cpath)
    {
        let (width, height, rgba) = resize_dyn_image_rgba(img);
        if let Some(rgba_img) = image::RgbaImage::from_raw(width, height, rgba.to_vec()) {
            if let Err(e) = std::fs::create_dir_all(covers_dir) {
                tracing::warn!(%e, "cover cache dir creation failed; cover will not persist");
            }
            let rgb = DynamicImage::ImageRgba8(rgba_img).to_rgb8();
            if let Err(e) =
                rgb.save_with_format(&leaf_cover_cache_path(covers_dir, cpath), ImageFormat::Jpeg)
            {
                tracing::warn!(%e, "cover cache save failed");
            }
        }
        return Ok(Some(CachedCover {
            width,
            height,
            rgba,
        }));
    }

    let Some((format, doc_path)) = doc_fallback else {
        return Ok(None);
    };
    if !doc_path.exists() {
        return Ok(None);
    }

    let cache_path = leaf_cover_cache_path(covers_dir, doc_path);
    if cache_path.exists()
        && let Ok(img) = image::open(&cache_path)
    {
        let (width, height, rgba) = resize_dyn_image_rgba(img);
        return Ok(Some(CachedCover {
            width,
            height,
            rgba,
        }));
    }

    // Cache miss: MuPDF render page 0 (respecting `.cbz` natural-sort `page_remap`)
    let mupdf_page_idx = if format == DocFormat::Cbz {
        build_cbz_page_remap(doc_path)
            .ok()
            .and_then(|idx| idx.page_remap.first().copied())
            .unwrap_or(0)
    } else {
        0
    };
    let document =
        open_doc_with_epub_config(doc_path, format, epub_cfg).map_err(|e| e.to_string())?;
    let page = document
        .load_page(mupdf_page_idx as i32)
        .map_err(|e| e.to_string())?;
    let bounds = page.bounds().map_err(|e| e.to_string())?;
    let page_width = bounds.width().max(1.0);
    let page_height = bounds.height().max(1.0);
    let scale = (COVER_MAX_W as f32 / page_width)
        .min(COVER_MAX_H as f32 / page_height)
        .min(4.0);
    let tw = ((page_width * scale).round() as u32).clamp(1, COVER_MAX_W);
    let th = ((page_height * scale).round() as u32).clamp(1, COVER_MAX_H);

    let Some(rgba) = rasterize_mupdf_page(
        &document,
        mupdf_page_idx,
        tw,
        th,
        &|| false,
        &mut None,
        &|_| {},
    )
    .map_err(|e| e.to_string())?
    else {
        return Ok(None);
    };

    if let Some(rgba_img) = image::RgbaImage::from_raw(tw, th, rgba.clone()) {
        if let Err(e) = std::fs::create_dir_all(covers_dir) {
            tracing::warn!(%e, "cover cache dir creation failed; cover will not persist");
        }
        let rgb = DynamicImage::ImageRgba8(rgba_img).to_rgb8();
        if let Err(e) = rgb.save_with_format(&cache_path, ImageFormat::Jpeg) {
            tracing::warn!(%e, "cover cache save failed");
        }
    }

    Ok(Some(CachedCover {
        width: tw,
        height: th,
        rgba: Arc::from(rgba),
    }))
}
