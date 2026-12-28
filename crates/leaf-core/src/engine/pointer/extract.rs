use super::super::*;

impl AppState {
    /// Run `extract` against the cached main-thread document for `version`,
    /// opening and caching one on a miss. A freshly opened doc is cached even
    /// when `extract` fails.
    fn with_main_doc<T>(
        &mut self,
        path: &std::path::Path,
        format: DocFormat,
        version: crate::buffer::BufferVersion,
        extract: impl FnOnce(&mupdf::Document) -> Option<T>,
    ) -> Option<T> {
        if let Some(doc) = self.caches.main_docs.get(&version) {
            extract(doc)
        } else {
            match crate::buffer::open_doc_with_epub_config(
                path,
                format,
                &self.config.raw.epub,
                &self.passwords.store,
            ) {
                Ok(doc) => {
                    let res = extract(&doc);
                    self.caches.main_docs.insert(version, doc);
                    res
                }
                Err(err) => {
                    tracing::warn!(path = %path.display(), ?format, ?version, %err, "failed to open main-thread document for extraction");
                    None
                }
            }
        }
    }

    /// (path, format, version, MuPDF page index) for extraction on
    /// `page_idx`, or `None` when the buffer/page is out of range.
    fn page_extract_meta(
        &self,
        buffer_id: BufferId,
        page_idx: u32,
    ) -> Option<(
        std::path::PathBuf,
        DocFormat,
        crate::buffer::BufferVersion,
        usize,
    )> {
        let buffer = self.buffers.get(buffer_id)?;
        if page_idx as usize >= buffer.page_count() {
            return None;
        }
        Some((
            buffer.path.clone(),
            buffer.format,
            buffer.version(),
            buffer.mupdf_page_index(page_idx as usize),
        ))
    }

    pub(in crate::engine) fn ensure_page_text_arc(
        &mut self,
        buffer_id: BufferId,
        page_idx: u32,
    ) -> Option<Arc<PageTextData>> {
        let (path, format, version, mu_idx) = self.page_extract_meta(buffer_id, page_idx)?;
        let key = crate::buffer::PageKey::new(version, page_idx);
        if !self.caches.text_cache.contains_key(&key) {
            // Cache only successful extractions so a failure cannot poison
            // the page until reload; empty-but-Ok pages are cached.
            let extracted = self.with_main_doc(&path, format, version, |doc| {
                match extract_page_text_from_doc(doc, mu_idx) {
                    Ok(data) => Some(data),
                    Err(err) => {
                        tracing::warn!(path = %path.display(), page_idx, %err, "failed to extract page text");
                        None
                    }
                }
            });
            if let Some(data) = extracted {
                self.caches.text_cache.insert(key, Arc::new(data));
            }
        }
        self.caches.text_cache.get(&key).map(Arc::clone)
    }

    pub fn ensure_page_text(
        &mut self,
        buffer_id: BufferId,
        page_idx: u32,
    ) -> Option<&PageTextData> {
        let (path, format, version, mu_idx) = self.page_extract_meta(buffer_id, page_idx)?;
        let key = crate::buffer::PageKey::new(version, page_idx);
        if !self.caches.text_cache.contains_key(&key) {
            let extracted = self.with_main_doc(&path, format, version, |doc| {
                match extract_page_text_from_doc(doc, mu_idx) {
                    Ok(data) => Some(data),
                    Err(err) => {
                        tracing::warn!(path = %path.display(), page_idx, %err, "failed to extract page text");
                        None
                    }
                }
            });
            if let Some(data) = extracted {
                self.caches.text_cache.insert(key, Arc::new(data));
            }
        }
        self.caches.text_cache.get(&key).map(|arc| arc.as_ref())
    }

    pub fn ensure_page_links(&mut self, buffer_id: BufferId, page_idx: u32) -> &[PageLink] {
        let Some((path, format, version, mu_idx)) = self.page_extract_meta(buffer_id, page_idx)
        else {
            return &[];
        };
        let key = crate::buffer::PageKey::new(version, page_idx);
        if !self.caches.link_cache.contains_key(&key) {
            let extracted = self.with_main_doc(&path, format, version, |doc| {
                match extract_page_links_from_doc(doc, page_idx, mu_idx) {
                    Ok(links) => Some(links),
                    Err(err) => {
                        tracing::warn!(path = %path.display(), page_idx, %err, "failed to extract page links");
                        None
                    }
                }
            });
            if let Some(links) = extracted {
                self.caches.link_cache.insert(key, links);
            }
        }
        self.caches
            .link_cache
            .get(&key)
            .map(|v| v.as_slice())
            .unwrap_or(&[])
    }

    /// Read-only peek of cached page image rects (for render-time image
    /// preservation in Dark/Sepia shader modes without triggering sync I/O).
    pub fn cached_page_images(&self, key: &crate::buffer::PageKey) -> Option<&Vec<[f32; 4]>> {
        self.caches.image_cache.peek(key).map(|arc| arc.as_ref())
    }

    /// Images on a page (normalized rects), extracted on demand
    /// from the main-thread document handle and LRU-cached.
    pub fn ensure_page_images(
        &mut self,
        buffer_id: BufferId,
        page_idx: u32,
    ) -> Option<std::sync::Arc<Vec<[f32; 4]>>> {
        let (path, format, version, mu_idx) = self.page_extract_meta(buffer_id, page_idx)?;
        let key = crate::buffer::PageKey::new(version, page_idx);
        if let Some(hit) = self.caches.image_cache.get(&key) {
            return Some(std::sync::Arc::clone(hit));
        }
        let min_hint_image_pt = crate::config::constants::MIN_HINT_IMAGE_PT;
        let rects = self.with_main_doc(&path, format, version, |doc| {
            match crate::text::extract_page_images_from_doc(doc, mu_idx, min_hint_image_pt) {
                Ok(rects) => Some(rects),
                Err(err) => {
                    tracing::warn!(path = %path.display(), page_idx, %err, "failed to extract page images");
                    None
                }
            }
        })?;
        let arc = std::sync::Arc::new(rects);
        self.caches
            .image_cache
            .insert(key, std::sync::Arc::clone(&arc));
        Some(arc)
    }

    /// Pre-cache image rects for visible pages when Dark/Sepia `preserve_images`
    /// is active, so images never render inverted while waiting for a user
    /// action like link hints (`f`).
    pub(in crate::engine) fn ensure_visible_page_images(&mut self, slot: SplitSlot) {
        let pane = self.layout.active_pane(slot);
        let view = pane.effective_view();
        if view.shader == ShaderMode::None || !view.preserve_images {
            return;
        }
        let Some(buffer_id) = pane.buffer_id else {
            return;
        };
        let Some(buffer) = self.buffers.get(buffer_id) else {
            return;
        };
        if buffer.format == DocFormat::Cbz {
            return;
        }
        let version = buffer.version();
        let active_page = pane.active_page;
        let pages: Vec<u32> = self
            .try_layout_for(slot)
            .map(|l| l.visible_page_indices())
            .unwrap_or_else(|| vec![active_page]);
        for page_idx in pages {
            let key = crate::buffer::PageKey::new(version, page_idx);
            if self.caches.image_cache.peek(&key).is_none() {
                let _ = self.ensure_page_images(buffer_id, page_idx);
            }
        }
    }

    pub(in crate::engine) fn prune_inactive_main_docs(&mut self) {
        let mut active: SmallVec<[crate::buffer::BufferVersion; 2]> = SmallVec::new();
        for pane in self.layout.iter() {
            if let Some(buffer_id) = pane.buffer_id
                && let Some(buffer) = self.buffers.get(buffer_id)
            {
                let key = buffer.version();
                if !active.contains(&key) {
                    active.push(key);
                }
            }
        }
        self.caches.main_docs.retain(|k, _| active.contains(k));
    }
}
