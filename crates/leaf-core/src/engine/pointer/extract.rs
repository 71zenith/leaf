use super::super::*;

impl AppState {
    /// Run `extract` against the cached main-thread document for
    /// `version`, opening and caching one on a miss. A freshly
    /// opened doc is cached even when `extract` fails, matching
    /// the previous inline branches shared by text/link lookup.
    fn with_main_doc<T>(
        &mut self,
        path: &std::path::Path,
        format: DocFormat,
        version: crate::buffer::BufferVersion,
        extract: impl FnOnce(&mupdf::Document) -> Option<T>,
    ) -> Option<T> {
        if let Some(doc) = self.main_docs.get(&version) {
            extract(doc)
        } else if let Ok(doc) =
            crate::buffer::open_doc_with_epub_cfg(path, format, &self.config.raw.epub)
        {
            let res = extract(&doc);
            self.main_docs.insert(version, doc);
            res
        } else {
            None
        }
    }

    pub fn ensure_page_text(
        &mut self,
        buffer_id: BufferId,
        page_idx: u32,
    ) -> Option<&PageTextData> {
        let (path, format, version, mu_idx) = {
            let buf = self.buffers.get(buffer_id)?;
            if page_idx as usize >= buf.page_count() {
                return None;
            }
            (
                buf.path.clone(),
                buf.format,
                buf.version(),
                buf.mupdf_page_index(page_idx as usize),
            )
        };
        let key = crate::buffer::PageKey::new(version, page_idx);
        if !self.text_cache.contains_key(&key) {
            // Only Ok results are cached: an extraction failure must
            // not poison the page until reload (empty-but-Ok pages
            // are cached as before).
            let extracted = self.with_main_doc(&path, format, version, |doc| {
                extract_page_text_from_doc(doc, mu_idx).ok()
            });
            if let Some(data) = extracted {
                self.text_cache.insert(key, data);
            }
        }
        self.text_cache.get(&key)
    }

    pub fn ensure_page_links(&mut self, buffer_id: BufferId, page_idx: u32) -> &[PageLink] {
        let maybe_meta = self.buffers.get(buffer_id).and_then(|buf| {
            (page_idx as usize).lt(&buf.page_count()).then(|| {
                (
                    buf.path.clone(),
                    buf.format,
                    buf.version(),
                    buf.mupdf_page_index(page_idx as usize),
                )
            })
        });
        let Some((path, format, version, mu_idx)) = maybe_meta else {
            return &[];
        };
        let key = crate::buffer::PageKey::new(version, page_idx);
        if !self.link_cache.contains_key(&key) {
            let extracted = self.with_main_doc(&path, format, version, |doc| {
                extract_page_links_from_doc(doc, page_idx, mu_idx).ok()
            });
            if let Some(links) = extracted {
                self.link_cache.insert(key, links);
            }
        }
        self.link_cache
            .get(&key)
            .map(|v| v.as_slice())
            .unwrap_or(&[])
    }

    /// Images on a page (normalized rects), extracted on demand
    /// from the main-thread document handle and LRU-cached. Pages
    /// without a main doc (async-opened) yield no images.
    pub fn ensure_page_images(
        &mut self,
        buffer_id: BufferId,
        page_idx: u32,
    ) -> Option<std::sync::Arc<Vec<[f32; 4]>>> {
        let (version, mu_idx) = {
            let buf = self.buffers.get(buffer_id)?;
            if page_idx as usize >= buf.page_count() {
                return None;
            }
            (buf.version(), buf.mupdf_page_index(page_idx as usize))
        };
        let key = crate::buffer::PageKey::new(version, page_idx);
        if let Some(hit) = self.image_cache.get(&key) {
            return Some(std::sync::Arc::clone(hit));
        }
        let doc = match self.main_docs.get(&version) {
            Some(doc) => doc.clone(),
            None => {
                let buf = self.buffers.get(version.buffer_id)?;
                let doc = crate::buffer::open_doc_with_epub_cfg(
                    &buf.path.clone(),
                    buf.format,
                    &self.config.raw.epub,
                )
                .ok()?;
                self.main_docs.insert(version, doc.clone());
                doc
            }
        };
        let rects = crate::text::extract_page_images_from_doc(
            &doc,
            mu_idx,
            self.config.raw.general.min_hint_image_pt,
        )
        .ok()?;
        let arc = std::sync::Arc::new(rects);
        self.image_cache.insert(key, std::sync::Arc::clone(&arc));
        Some(arc)
    }

    pub(in crate::engine) fn prune_inactive_main_docs(&mut self) {
        let mut active: SmallVec<[crate::buffer::BufferVersion; 2]> = SmallVec::new();
        for pane in self.layout.iter() {
            if let Some(bid) = pane.buffer_id
                && let Some(buf) = self.buffers.get(bid)
            {
                let key = buf.version();
                if !active.contains(&key) {
                    active.push(key);
                }
            }
        }
        self.main_docs.retain(|k, _| active.contains(k));
    }
}
