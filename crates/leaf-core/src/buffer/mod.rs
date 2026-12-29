//! Opened `Buffer` management, `ReloadEpoch` / `BufferVersion` tracking, and MRU ordering.

pub mod backend;
pub mod cbz;
mod fonts;
pub mod passwords;
pub mod watcher;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use slotmap::{Key, SlotMap};

static NEXT_SIZES_VERSION: AtomicU64 = AtomicU64::new(1);

pub fn next_sizes_version() -> u64 {
    NEXT_SIZES_VERSION.fetch_add(1, Ordering::Relaxed)
}

pub(crate) use backend::open_mupdf_document_with_password;
pub use backend::{
    CookieAbortHandle, DocFormat, DocumentMetadataSnapshot, LinkTarget, PageLink, PageSizePt,
    TocEntry, chapter_for_page, extract_page_links_from_doc, measure_page_size,
    open_doc_with_epub_config, open_mupdf_document, rasterize_mupdf_page, save_rgba_png,
};
pub(crate) use backend::{
    RasterHooks, RasterRequest, open_mupdf_document_with_format, rasterize_mupdf_page_for_format,
};
pub use cbz::build_cbz_page_remap;
pub(crate) use fonts::prewarm_font_source;
pub use fonts::{font_family_from_bytes, resolve_system_monospace_font, set_epub_font_family};
pub use passwords::PasswordStore;
pub use watcher::DocumentWatcher;

slotmap::new_key_type! {
    pub struct BufferId;
}

/// Extract the 32-bit slotmap generation for `TileId`.
pub fn buffer_generation(id: BufferId) -> u32 {
    (id.data().as_ffi() >> 32) as u32
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ReloadEpoch(pub u64);

impl Default for ReloadEpoch {
    fn default() -> Self {
        Self(1)
    }
}

impl ReloadEpoch {
    /// Next revision of the same buffer (reload/reflow completion).
    pub fn bump(&mut self) {
        self.0 += 1;
    }
}

/// Identity of one buffer revision: slotmap id (already carrying the slot generation)
/// plus reload epoch. Cache keys use this, never a bare `(BufferId, u64)` tuple.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BufferVersion {
    pub buffer_id: BufferId,
    pub epoch: ReloadEpoch,
}

impl BufferVersion {
    pub fn new(buffer_id: BufferId, epoch: ReloadEpoch) -> Self {
        Self { buffer_id, epoch }
    }
}

/// One page of one buffer revision — the canonical cache key for
/// per-page data (text, links, images, measure state).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PageKey {
    pub version: BufferVersion,
    pub page: u32,
}

impl PageKey {
    pub fn new(version: BufferVersion, page: u32) -> Self {
        Self { version, page }
    }
}

impl Buffer {
    /// This buffer's current revision identity.
    pub fn version(&self) -> BufferVersion {
        BufferVersion {
            buffer_id: self.id,
            epoch: self.reload_epoch,
        }
    }

    /// Cache key for one page of this revision.
    pub fn page_key(&self, page: u32) -> PageKey {
        PageKey {
            version: self.version(),
            page,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Buffer {
    pub id: BufferId,
    pub path: PathBuf,
    pub format: DocFormat,
    pub title: String,
    pub reload_epoch: ReloadEpoch,
    pub sizes_version: u64,
    pub page_sizes: Vec<PageSizePt>,
    pub page_labels: Vec<Option<String>>,
    pub toc: Vec<TocEntry>,
    pub cbz_remap: Option<Vec<usize>>,
    pub(crate) chapter_ticks: Vec<f32>,
}

impl Buffer {
    pub fn page_count(&self) -> usize {
        self.page_sizes.len()
    }

    pub fn mupdf_page_index(&self, logical_page: usize) -> usize {
        cbz::remap_page_index(self.cbz_remap.as_deref(), logical_page)
    }

    pub fn chapter_title(&self, page_idx: u32) -> Option<&str> {
        chapter_for_page(&self.toc, page_idx).map(|t| t.title.as_str())
    }

    pub fn page_label(&self, page_idx: usize) -> Option<&str> {
        self.page_labels
            .get(page_idx)
            .and_then(|opt| opt.as_deref())
    }

    /// Normalized `(0.0..1.0)` chapter boundary tick positions for progress bar rendering.
    pub fn chapter_ticks(&self) -> &[f32] {
        &self.chapter_ticks
    }
}

fn compute_chapter_ticks(toc: &[TocEntry], page_count: usize) -> Vec<f32> {
    let total = page_count.max(1) as f32;
    let mut ticks: Vec<f32> = Vec::new();
    for entry in toc {
        let t = (entry.page_idx as f32 / total).clamp(0.0, 1.0);
        if t <= 0.005 || t >= 0.995 {
            continue;
        }
        if ticks.last().is_some_and(|prev| (t - prev).abs() < 0.004) {
            continue;
        }
        ticks.push(t);
    }
    ticks
}

/// Copy the snapshot fields shared by insert-replace and reload-apply,
/// returning the snapshot page sizes (callers assign or merge them).
fn apply_snapshot_metadata(
    buffer: &mut Buffer,
    snapshot: DocumentMetadataSnapshot,
) -> Vec<PageSizePt> {
    let DocumentMetadataSnapshot {
        format,
        title,
        page_sizes,
        page_labels,
        toc,
        cbz_remap,
    } = snapshot;
    buffer.format = format;
    buffer.title = title;
    buffer.page_labels = page_labels;
    buffer.chapter_ticks = compute_chapter_ticks(&toc, page_sizes.len());
    buffer.toc = toc;
    buffer.cbz_remap = cbz_remap;
    buffer.sizes_version = next_sizes_version();
    page_sizes
}

#[derive(Debug, Default)]
pub struct BufferManager {
    buffers: SlotMap<BufferId, Buffer>,
    by_path: HashMap<PathBuf, BufferId>,
    mru: Vec<BufferId>,
}

impl BufferManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn find_by_canonical_path(&self, canonical_path: &Path) -> Option<BufferId> {
        self.by_path.get(canonical_path).copied()
    }

    /// True iff `version.buffer_id` is still open and at `version.epoch`.
    pub fn is_current(&self, version: BufferVersion) -> bool {
        self.get(version.buffer_id)
            .is_some_and(|b| b.reload_epoch == version.epoch)
    }

    pub fn insert_or_replace(
        &mut self,
        canonical_path: PathBuf,
        snapshot: DocumentMetadataSnapshot,
    ) -> BufferId {
        if let Some(&existing) = self.by_path.get(&canonical_path) {
            if let Some(buffer) = self.buffers.get_mut(existing) {
                // Bump the epoch only when content actually changed: a racing duplicate
                // open re-inserting an identical snapshot must not invalidate sibling
                // caches, while stale content under the same epoch would. Only pages
                // measured on both sides count: seed sizes are guesses, so treating them
                // as change would bump spuriously and lose lazy measurements.
                let measured_changed =
                    buffer
                        .page_sizes
                        .iter()
                        .zip(&snapshot.page_sizes)
                        .any(|(a, b)| {
                            a.measured && b.measured && (a.width != b.width || a.height != b.height)
                        });
                let sizes_changed =
                    measured_changed || buffer.page_sizes.len() != snapshot.page_sizes.len();
                let changed = sizes_changed
                    || buffer.format != snapshot.format
                    || buffer.title != snapshot.title
                    || buffer.toc != snapshot.toc
                    || buffer.cbz_remap != snapshot.cbz_remap
                    || buffer.page_labels != snapshot.page_labels;
                if !changed {
                    tracing::trace!(
                        buffer_id = ?existing,
                        path = %canonical_path.display(),
                        "reusing unchanged buffer on insert_or_replace"
                    );
                    self.touch_mru(existing);
                    return existing;
                }
                buffer.reload_epoch.bump();
                let new_epoch = buffer.reload_epoch;
                let snapshot_sizes = apply_snapshot_metadata(buffer, snapshot);
                // Merge seed sizes with resident measurements only when the measured
                // pages agree (same file); otherwise the file changed, so take the
                // snapshot sizes wholesale and let stale measurements go.
                let merged_sizes =
                    buffer.page_sizes.len() == snapshot_sizes.len() && !measured_changed;
                if merged_sizes {
                    let mut merged = snapshot_sizes;
                    for (seed, measured) in merged.iter_mut().zip(buffer.page_sizes.iter()) {
                        if !seed.measured && measured.measured {
                            *seed = *measured;
                        }
                    }
                    buffer.page_sizes = merged;
                } else {
                    buffer.page_sizes = snapshot_sizes;
                }
                tracing::info!(
                    buffer_id = ?existing,
                    path = %canonical_path.display(),
                    reload_epoch = new_epoch.0,
                    pages = buffer.page_sizes.len(),
                    merged_sizes,
                    "replaced buffer metadata and bumped reload_epoch"
                );
            }
            self.touch_mru(existing);
            return existing;
        }

        let pages = snapshot.page_sizes.len();
        let format = snapshot.format;
        let chapter_ticks = compute_chapter_ticks(&snapshot.toc, pages);
        let id = self.buffers.insert_with_key(|id| Buffer {
            id,
            path: canonical_path.clone(),
            format: snapshot.format,
            title: snapshot.title,
            reload_epoch: ReloadEpoch::default(),
            sizes_version: next_sizes_version(),
            page_sizes: snapshot.page_sizes,
            page_labels: snapshot.page_labels,
            toc: snapshot.toc,
            cbz_remap: snapshot.cbz_remap,
            chapter_ticks,
        });
        tracing::info!(
            buffer_id = ?id,
            path = %canonical_path.display(),
            format = format.as_str(),
            pages,
            "inserted new buffer"
        );
        self.by_path.insert(canonical_path, id);
        self.touch_mru(id);
        id
    }

    pub fn apply_reload_snapshot(
        &mut self,
        id: BufferId,
        snapshot: DocumentMetadataSnapshot,
    ) -> Option<ReloadEpoch> {
        let Some(buffer) = self.buffers.get_mut(id) else {
            tracing::warn!(buffer_id = ?id, "apply_reload_snapshot called for missing buffer");
            return None;
        };
        buffer.reload_epoch.bump();
        buffer.page_sizes = apply_snapshot_metadata(buffer, snapshot);
        tracing::info!(
            buffer_id = ?id,
            path = %buffer.path.display(),
            reload_epoch = buffer.reload_epoch.0,
            pages = buffer.page_sizes.len(),
            "applied reload snapshot"
        );
        Some(buffer.reload_epoch)
    }

    pub fn get(&self, id: BufferId) -> Option<&Buffer> {
        self.buffers.get(id)
    }

    pub fn get_mut(&mut self, id: BufferId) -> Option<&mut Buffer> {
        self.buffers.get_mut(id)
    }

    pub fn remove(&mut self, id: BufferId) -> Option<Buffer> {
        let removed = self.buffers.remove(id)?;
        self.by_path.remove(&removed.path);
        self.mru.retain(|&b| b != id);
        tracing::info!(
            buffer_id = ?id,
            path = %removed.path.display(),
            "removed buffer"
        );
        Some(removed)
    }

    pub fn touch_mru(&mut self, id: BufferId) {
        if !self.buffers.contains_key(id) {
            return;
        }
        self.mru.retain(|&b| b != id);
        self.mru.insert(0, id);
    }

    pub fn mru_ids(&self) -> &[BufferId] {
        &self.mru
    }
}
