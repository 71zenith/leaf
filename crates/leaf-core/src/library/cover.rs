use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use image::{DynamicImage, ImageFormat, imageops::FilterType};

use crate::buffer::{
    DocFormat, PasswordStore, RasterHooks, RasterRequest, build_cbz_page_remap,
    open_doc_with_epub_config,
};
use crate::config::EpubConfig;
use crate::render::LruCache;

const COVER_MAX_W: u32 = 240;
const COVER_MAX_H: u32 = 360;
const COVER_LRU_CAP: usize = 250;

#[derive(Debug, Clone)]
pub struct CachedCover {
    pub width: u32,
    pub height: u32,
    pub rgba: Arc<[u8]>,
}

#[derive(Debug)]
pub struct CoverCache {
    entries: LruCache<String, CachedCover>,
    in_flight: HashSet<String>,
    failed: HashSet<String>,
}

impl Default for CoverCache {
    fn default() -> Self {
        Self {
            entries: LruCache::new(COVER_LRU_CAP),
            in_flight: HashSet::new(),
            failed: HashSet::new(),
        }
    }
}

impl CoverCache {
    pub fn get(&mut self, key: &str) -> Option<&CachedCover> {
        self.entries.get(&key.to_owned())
    }

    pub fn touch(&mut self, key: &str) {
        self.entries.touch(&key.to_owned());
    }

    pub fn contains(&self, key: &str) -> bool {
        self.entries.contains_key(&key.to_owned())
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
        self.entries.insert_evicting(key, cover)
    }

    pub fn remove(&mut self, key: &str) {
        self.entries.remove(&key.to_owned());
        self.failed.remove(key);
        self.in_flight.remove(key);
    }

    /// Drop cached covers and failure marks on library reload so a replaced cover
    /// or transient failure cannot serve forever; in-flight jobs reinsert fresh results.
    pub fn clear_all(&mut self) {
        self.entries.clear();
        self.failed.clear();
    }
}

fn leaf_cover_cache_path(covers_dir: &Path, doc_path: &Path) -> PathBuf {
    // Hash raw path bytes (non-UTF-8 paths cannot collide via lossy conversion)
    // plus nanosecond mtime and length so same-second replacements differ.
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
    passwords: &PasswordStore,
) -> Result<Option<CachedCover>, String> {
    // Disk thumbnail first, keyed by the cover source so a replaced `cover.jpg` misses.
    let cache_key_path = calibre_cover
        .filter(|p| p.exists())
        .or_else(|| doc_fallback.map(|(_, p)| p).filter(|p| p.exists()));
    if let Some(key_path) = cache_key_path {
        let cached_path = leaf_cover_cache_path(covers_dir, key_path);
        if cached_path.exists() {
            match image::open(&cached_path) {
                Ok(img) => {
                    tracing::debug!(key = item_key, path = %cached_path.display(), "cover disk cache hit");
                    let (width, height, rgba) = resize_dyn_image_rgba(img);
                    return Ok(Some(CachedCover {
                        width,
                        height,
                        rgba,
                    }));
                }
                Err(e) => {
                    tracing::warn!(key = item_key, path = %cached_path.display(), %e, "corrupt cover cache entry; regenerating");
                }
            }
        }
    }

    if let Some(cpath) = calibre_cover
        && cpath.exists()
    {
        match image::open(cpath) {
            Ok(img) => {
                let (width, height, rgba) = resize_dyn_image_rgba(img);
                if let Some(rgba_img) = image::RgbaImage::from_raw(width, height, rgba.to_vec()) {
                    if let Err(e) = std::fs::create_dir_all(covers_dir) {
                        tracing::warn!(%e, "cover cache dir creation failed; cover will not persist");
                    }
                    let rgb = DynamicImage::ImageRgba8(rgba_img).to_rgb8();
                    if let Err(e) = rgb.save_with_format(
                        &leaf_cover_cache_path(covers_dir, cpath),
                        ImageFormat::Jpeg,
                    ) {
                        tracing::warn!(%e, "cover cache save failed");
                    }
                }
                return Ok(Some(CachedCover {
                    width,
                    height,
                    rgba,
                }));
            }
            Err(e) => {
                tracing::warn!(key = item_key, path = %cpath.display(), %e, "failed to load calibre cover.jpg; falling back");
            }
        }
    }

    let Some((format, doc_path)) = doc_fallback else {
        return Ok(None);
    };
    if !doc_path.exists() {
        return Ok(None);
    }

    let cache_path = leaf_cover_cache_path(covers_dir, doc_path);
    if cache_path.exists() {
        match image::open(&cache_path) {
            Ok(img) => {
                tracing::debug!(key = item_key, path = %cache_path.display(), "cover disk cache hit (doc fallback)");
                let (width, height, rgba) = resize_dyn_image_rgba(img);
                return Ok(Some(CachedCover {
                    width,
                    height,
                    rgba,
                }));
            }
            Err(e) => {
                tracing::warn!(key = item_key, path = %cache_path.display(), %e, "corrupt doc cover cache entry; regenerating");
            }
        }
    }

    // Cache miss: render page 0, honoring `.cbz` natural-sort `page_remap`.
    let mupdf_page_idx = if format == DocFormat::Cbz {
        match build_cbz_page_remap(doc_path) {
            Ok(idx) => idx.page_remap.first().copied().unwrap_or(0),
            Err(e) => {
                tracing::warn!(path = %doc_path.display(), %e, "CBZ page remap failed for cover; falling back to page 0");
                0
            }
        }
    } else {
        0
    };
    let document = open_doc_with_epub_config(doc_path, format, epub_cfg, passwords)
        .map_err(|e| e.to_string())?;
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

    let Some(rgba) = crate::buffer::rasterize_mupdf_page_for_format(
        &document,
        RasterRequest {
            mupdf_page_idx,
            target_w: tw,
            target_h: th,
            format,
            record_display_list: false,
        },
        RasterHooks::NEVER_ABORT,
        &mut None,
    )
    .map_err(|e| e.to_string())?
    else {
        return Ok(None);
    };

    if let Some(rgba_img) = image::RgbaImage::from_raw(tw, th, rgba.to_vec()) {
        if let Err(e) = std::fs::create_dir_all(covers_dir) {
            tracing::warn!(%e, "cover cache dir creation failed; cover will not persist");
        }
        let rgb = DynamicImage::ImageRgba8(rgba_img).to_rgb8();
        if let Err(e) = rgb.save_with_format(&cache_path, ImageFormat::Jpeg) {
            tracing::warn!(%e, "cover cache save failed");
        }
    }

    tracing::debug!(
        key = item_key,
        path = %doc_path.display(),
        ?format,
        page = mupdf_page_idx,
        width = tw,
        height = th,
        "rendered document cover thumbnail"
    );
    Ok(Some(CachedCover {
        width: tw,
        height: th,
        rgba,
    }))
}
