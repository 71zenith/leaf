use super::*;

impl AppState {
    pub fn open_path_in_active_pane(&mut self, raw_path: &Path) -> Result<BufferId> {
        self.open_path_in_slot(raw_path, self.active_slot)
    }

    /// Open `raw_path` in `slot`: HTTP/HTTPS URLs download into the cache dir
    /// first, EPUBs go through the worker pool, and fixed-layout formats open
    /// synchronously.
    pub fn open_path_in_slot_auto(&mut self, raw_path: &Path, slot: SplitSlot) -> Result<()> {
        if let Some(raw_str) = raw_path.to_str()
            && crate::engine::downloads::is_remote_url(raw_str)
        {
            self.open_remote_url(raw_str.to_owned(), slot);
            return Ok(());
        }
        if DocFormat::detect(raw_path).ok() == Some(DocFormat::Epub) {
            tracing::debug!(path = %raw_path.display(), ?slot, "opening EPUB asynchronously");
            self.open_path_on_worker_in_slot(raw_path, slot).map(|_| ())
        } else {
            tracing::debug!(path = %raw_path.display(), ?slot, "opening fixed-layout document synchronously");
            self.open_path_in_slot_with_prompt(raw_path, slot, None)
                .map(|_| ())
        }
    }

    /// Open `raw_path` into the buffer pool without attaching it to a pane
    /// (used for 3rd+ CLI positional files so they show up in `SPC ,`).
    pub fn open_background_buffer(&mut self, raw_path: &Path) -> Result<BufferId> {
        let canonical = Self::canonicalize_open_path(raw_path)?;
        if let Some(existing_id) = self.buffers.find_by_canonical_path(&canonical) {
            return Ok(existing_id);
        }
        let (doc, snapshot) =
            open_mupdf_document(&canonical, &self.config.raw.epub, &self.passwords.store)?;
        let id = self.buffers.insert_or_replace(canonical, snapshot);
        if let Some(buffer) = self.buffers.get(id) {
            let epoch = buffer.reload_epoch;
            self.caches.main_docs.insert(buffer.version(), doc);
            if let Some(mailbox) = self.worker_mailbox() {
                mailbox.set_buffer_epoch(id, epoch);
            }
        }
        Ok(id)
    }

    /// Open a drag-dropped file in `target_slot`, restoring the previous
    /// active slot and toasting if opening fails.
    pub fn open_dropped_file(&mut self, raw_path: &Path, target_slot: SplitSlot) {
        let prev_slot = self.active_slot;
        self.set_active_slot(target_slot);
        self.after_pane_switch();
        match self.open_path_on_worker_in_slot(raw_path, target_slot) {
            Ok(Some(_)) => {
                self.stage_visible_gpu_tiles(false);
            }
            Ok(None) => {}
            Err(err) => {
                tracing::error!(path = %raw_path.display(), ?target_slot, %err, "failed to open dropped file");
                self.set_active_slot(prev_slot);
                self.after_pane_switch();
                self.toast_error("Drop failed", err.to_string());
            }
        }
    }

    fn canonicalize_open_path(raw_path: &Path) -> Result<PathBuf> {
        let expanded = expand_tilde(raw_path);
        let abs = if expanded.is_absolute() {
            expanded
        } else {
            std::env::current_dir()?.join(expanded)
        };
        std::fs::canonicalize(&abs).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                LeafError::FileNotFound(abs.clone())
            } else {
                LeafError::Io(e)
            }
        })
    }

    pub fn open_path_in_slot(&mut self, raw_path: &Path, slot: SplitSlot) -> Result<BufferId> {
        let canonical = Self::canonicalize_open_path(raw_path)?;
        let pane_id = self.layout.active_pane(slot).id;
        self.pending_open.by_pane.remove(&pane_id);
        self.pending_open.page_spec_by_pane.remove(&pane_id);

        if let Some(existing_id) = self.buffers.find_by_canonical_path(&canonical) {
            return Ok(self.attach_existing_buffer_in_slot(&canonical, existing_id, slot));
        }
        let (doc, snapshot) =
            open_mupdf_document(&canonical, &self.config.raw.epub, &self.passwords.store)?;
        self.record_epub_layout_cache(&canonical, &snapshot);
        Ok(self.attach_snapshot_in_slot(canonical, snapshot, Some(doc), slot))
    }

    /// Open `raw_path` in `slot`, opening a masked password picker when the
    /// document is encrypted. Returns `Ok(None)` while awaiting the password.
    pub(in crate::engine) fn open_path_in_slot_with_prompt(
        &mut self,
        raw_path: &Path,
        slot: SplitSlot,
        jump_origin: Option<JumpTarget>,
    ) -> Result<Option<BufferId>> {
        let canonical = Self::canonicalize_open_path(raw_path)?;
        let pane_id = self.layout.active_pane(slot).id;
        self.pending_open.by_pane.remove(&pane_id);

        if let Some(existing_id) = self.buffers.find_by_canonical_path(&canonical) {
            self.pending_open.page_spec_by_pane.remove(&pane_id);
            let id = self.attach_existing_buffer_in_slot(&canonical, existing_id, slot);
            if let Some(origin) = jump_origin {
                self.layout.active_pane_mut(slot).jumplist.push(origin);
            }
            return Ok(Some(id));
        }
        match open_mupdf_document(&canonical, &self.config.raw.epub, &self.passwords.store) {
            Ok((doc, snapshot)) => Ok(Some(self.complete_document_open(
                canonical,
                snapshot,
                Some(doc),
                slot,
                jump_origin,
            ))),
            Err(LeafError::PasswordRequired | LeafError::IncorrectPassword) => {
                tracing::info!(path = %canonical.display(), ?slot, "document requires password; opening prompt");
                self.open_password_picker(canonical, slot, jump_origin);
                Ok(None)
            }
            Err(err) => {
                self.pending_open.page_spec_by_pane.remove(&pane_id);
                tracing::error!(path = %canonical.display(), ?slot, %err, "failed to open document");
                Err(err)
            }
        }
    }

    /// Single completion ritual for sync, async, and password-unlocked opens:
    /// caches EPUB layout, attaches the snapshot, records jump origin, and
    /// consumes any pending page spec for the target pane.
    pub(super) fn complete_document_open(
        &mut self,
        path: PathBuf,
        snapshot: DocumentMetadataSnapshot,
        doc: Option<mupdf::Document>,
        slot: SplitSlot,
        jump_origin: Option<JumpTarget>,
    ) -> BufferId {
        self.record_epub_layout_cache(&path, &snapshot);
        let buffer_id = self.attach_snapshot_in_slot(path, snapshot, doc, slot);
        if let Some(origin) = jump_origin {
            self.layout.active_pane_mut(slot).jumplist.push(origin);
        }
        let pane_id = self.layout.active_pane(slot).id;
        if let Some(spec) = self.pending_open.page_spec_by_pane.remove(&pane_id) {
            let prev_slot = self.active_slot;
            self.active_slot = slot;
            let jumped = self.jump_to_page_spec(&spec);
            self.active_slot = prev_slot;
            if !jumped {
                self.toast_warn("Page not found", format!("Could not jump to '{spec}'"));
            }
        }
        buffer_id
    }

    pub(in crate::engine) fn epub_layout_stamp(
        path: &Path,
        cfg: &crate::config::EpubConfig,
    ) -> Option<(u64, String, String)> {
        let meta = std::fs::metadata(path).ok()?;
        let mtime_nanos = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_nanos().to_string())
            .unwrap_or_default();
        let config_key = format!(
            "{}:{:x}:{:x}:{:x}:{:x}:{}:{}",
            cfg.enabled as u8,
            cfg.page_width.to_bits(),
            cfg.page_height.to_bits(),
            cfg.font_size.to_bits(),
            cfg.margin.to_bits(),
            cfg.font_family,
            cfg.user_css,
        );
        Some((meta.len(), mtime_nanos, config_key))
    }

    fn cached_epub_snapshot(&self, canonical: &Path) -> Option<DocumentMetadataSnapshot> {
        let cached = self.caches.epub_layout_cache.get(canonical)?;
        if cached.page_count == 0 {
            return None;
        }
        let (file_len, mtime_nanos, config_key) =
            Self::epub_layout_stamp(canonical, &self.config.raw.epub)?;
        if cached.file_len != file_len
            || cached.mtime_nanos != mtime_nanos
            || cached.config_key != config_key
        {
            return None;
        }
        let page_count = cached.page_count as usize;
        let fixed = crate::buffer::PageSizePt {
            width: self.config.raw.epub.page_width.max(100.0),
            height: self.config.raw.epub.page_height.max(100.0),
            measured: true,
        };
        Some(DocumentMetadataSnapshot {
            format: DocFormat::Epub,
            title: cached.title.clone(),
            page_sizes: vec![fixed; page_count],
            page_labels: vec![None; page_count],
            toc: cached.toc.clone(),
            cbz_remap: None,
        })
    }

    pub(in crate::engine) fn record_epub_layout_cache(
        &mut self,
        canonical: &Path,
        snapshot: &DocumentMetadataSnapshot,
    ) {
        if snapshot.format != DocFormat::Epub || snapshot.page_sizes.is_empty() {
            return;
        }
        let Some((file_len, mtime_nanos, config_key)) =
            Self::epub_layout_stamp(canonical, &self.config.raw.epub)
        else {
            return;
        };
        let entry = crate::store::CachedEpubLayout {
            canonical_path: canonical.to_path_buf(),
            file_len,
            mtime_nanos,
            config_key,
            title: snapshot.title.clone(),
            page_count: snapshot.page_sizes.len() as u32,
            toc: snapshot.toc.clone(),
        };
        self.caches
            .epub_layout_cache
            .insert(canonical.to_path_buf(), entry.clone());
        if let Some(store) = &self.store {
            store.save_epub_layout(entry);
        }
    }

    /// Open a document asynchronously on the worker pool: `Ok(Some(id))` if already
    /// loaded, `Ok(None)` when queued. EPUBs run on Worker 0 and reuse the pre-laid-out
    /// handle, so layout runs once.
    pub fn open_path_on_worker_in_slot(
        &mut self,
        raw_path: &Path,
        slot: SplitSlot,
    ) -> Result<Option<BufferId>> {
        self.open_path_on_worker_in_slot_with_jump(raw_path, slot, None)
    }

    pub(in crate::engine) fn open_path_on_worker_in_slot_with_jump(
        &mut self,
        raw_path: &Path,
        slot: SplitSlot,
        jump_origin: Option<JumpTarget>,
    ) -> Result<Option<BufferId>> {
        let canonical = Self::canonicalize_open_path(raw_path)?;
        let pane_id = self.layout.active_pane(slot).id;
        if let Some(existing_id) = self.buffers.find_by_canonical_path(&canonical) {
            self.pending_open.by_pane.remove(&pane_id);
            self.pending_open.page_spec_by_pane.remove(&pane_id);
            let buffer_id = self.attach_existing_buffer_in_slot(&canonical, existing_id, slot);
            if let Some(origin) = jump_origin {
                self.layout.active_pane_mut(slot).jumplist.push(origin);
            }
            return Ok(Some(buffer_id));
        }

        let format = DocFormat::detect(&canonical)?;
        if format == DocFormat::Epub
            && let Some(snapshot) = self.cached_epub_snapshot(&canonical)
        {
            tracing::debug!(path = %canonical.display(), pages = snapshot.page_sizes.len(), "epub layout cache hit");
            self.pending_open.by_pane.remove(&pane_id);
            self.pending_open.page_spec_by_pane.remove(&pane_id);
            let buffer_id = self.attach_snapshot_in_slot(canonical, snapshot, None, slot);
            if let Some(origin) = jump_origin {
                self.layout.active_pane_mut(slot).jumplist.push(origin);
            }
            return Ok(Some(buffer_id));
        }
        if format == DocFormat::Epub {
            tracing::debug!(path = %canonical.display(), "epub layout cache miss");
        }
        self.pending_open.seq = self.pending_open.seq.wrapping_add(1);
        let req_seq = self.pending_open.seq;
        self.pending_open
            .by_pane
            .insert(pane_id, (req_seq, canonical.clone(), jump_origin));
        if let Some(mailbox) = self.worker_mailbox() {
            tracing::debug!(path = %canonical.display(), ?format, ?slot, ?pane_id, req_seq, "enqueued async document open");
            mailbox.enqueue_open_document(OpenDocumentJob {
                slot,
                pane_id,
                path: canonical,
                format,
                request_seq: req_seq,
            });
        } else {
            tracing::warn!(path = %canonical.display(), ?slot, ?pane_id, "no worker mailbox available for async open");
        }
        Ok(None)
    }

    pub(in crate::engine) fn attach_existing_buffer_in_slot(
        &mut self,
        canonical: &Path,
        existing_id: BufferId,
        slot: SplitSlot,
    ) -> BufferId {
        let pid = self.layout.active_pane(slot).id;
        self.pending_open.by_pane.remove(&pid);
        self.buffers.touch_mru(existing_id);
        let sibling_state = self
            .layout
            .iter()
            .into_iter()
            .find(|p| p.buffer_id == Some(existing_id))
            .map(|p| (p.anchor, p.active_page, p.overrides));
        self.finish_attach_buffer_in_slot(canonical, existing_id, sibling_state, slot)
    }

    pub(in crate::engine) fn attach_snapshot_in_slot(
        &mut self,
        canonical: PathBuf,
        snapshot: DocumentMetadataSnapshot,
        main_doc: Option<mupdf::Document>,
        slot: SplitSlot,
    ) -> BufferId {
        let id = self.buffers.insert_or_replace(canonical.clone(), snapshot);
        if let Some(buffer) = self.buffers.get(id) {
            let epoch = buffer.reload_epoch;
            let version = buffer.version();
            if let Some(doc) = main_doc {
                self.caches.main_docs.insert(version, doc);
            }
            self.caches
                .main_docs
                .retain(|v, _| version_survives_reload(v, id, epoch));
            if let Some(mailbox) = self.worker_mailbox() {
                mailbox.set_buffer_epoch(id, epoch);
            }
            let unmeasured_pages: Vec<usize> = buffer
                .page_sizes
                .iter()
                .enumerate()
                .filter(|(_, sz)| !sz.measured)
                .map(|(lp, _)| lp)
                .collect();
            let measure_jobs: Vec<MeasurePageJob> = self
                .capped_measure_pages(id, &unmeasured_pages)
                .into_iter()
                .map(|logical_page| Self::make_measure_job(buffer, epoch, logical_page))
                .collect();
            // enqueue_measure_jobs marks the requested set so the following
            // render scheduling won't duplicate jobs.
            self.enqueue_measure_jobs(measure_jobs);
        }
        self.finish_attach_buffer_in_slot(&canonical, id, None, slot)
    }

    /// Switch the slot pane to the welcome screen, parking library state and
    /// dropping document transient state.
    pub fn show_welcome_in_slot(&mut self, slot: SplitSlot) {
        self.persist_pane_doc_state(slot);
        self.park_pane_library(slot);
        // Cancel in-flight async opens so a late completion can't overwrite the
        // welcome screen.
        let pid = self.layout.active_pane(slot).id;
        self.pending_open.by_pane.remove(&pid);
        self.clear_pointer_drag_state();
        {
            let pane = self.layout.active_pane_mut(slot);
            pane.set_empty();
            pane.anchor = ScrollAnchor::default();
            pane.active_page = 0;
            pane.overrides = Default::default();
            pane.just_jumped = true;
        }
        if slot == self.active_slot {
            self.clear_search();
            self.sel_vis.selection = None;
            self.sel_vis.visual = None;
            self.overlays.float = None;
            self.pointer.hovered_link = None;
            self.sync_mode_for_active_pane();
            self.sync_discord_immediate();
        }
        self.schedule_renders_for_slot(slot);
    }

    /// Park the slot pane's library state before its content is replaced by a document.
    pub(in crate::engine) fn park_pane_library(&mut self, slot: SplitSlot) {
        let pane_id = self.layout.active_pane(slot).id;
        if let Some(state) = self.layout.active_pane_mut(slot).take_library() {
            self.library.parked_libraries.insert(pane_id, state);
        }
    }

    fn finish_attach_buffer_in_slot(
        &mut self,
        canonical: &Path,
        buffer_id: BufferId,
        cloned_state: Option<(ScrollAnchor, u32, WindowOverrides)>,
        slot: SplitSlot,
    ) -> BufferId {
        let restored_state = if cloned_state.is_none() {
            self.user.saved_docs.get(canonical).map(|saved| {
                let mut overrides = saved.overrides;
                overrides.zoom_mode = Some(saved.zoom_mode);
                let max_p = self
                    .buffers
                    .get(buffer_id)
                    .map(last_page_index)
                    .unwrap_or(0);
                let pg = saved.page.min(max_p);
                (
                    ScrollAnchor {
                        anchor_page: pg,
                        norm_y: saved.norm_y.clamp(0.0, 1.0),
                        norm_x: saved.norm_x.clamp(0.0, 1.0),
                    },
                    pg,
                    overrides,
                )
            })
        } else {
            None
        };

        let base_view = self.config.view_settings_for_path(Some(canonical));
        let previous_buffer_id = self.layout.active_pane(slot).buffer_id;
        self.park_pane_library(slot);
        let pane = self.layout.active_pane_mut(slot);
        pane.set_document(buffer_id);
        pane.base_view = base_view;
        if let Some((anchor, active_page, overrides)) = cloned_state.or(restored_state) {
            pane.anchor = anchor;
            pane.active_page = active_page;
            pane.overrides = overrides;
        } else {
            pane.anchor = ScrollAnchor::default();
            pane.active_page = 0;
            // Fresh attach from Welcome/Library keeps overrides: pseudo-buffer toggles
            // apply to the document about to open. A doc->doc switch resets them.
            if previous_buffer_id.is_some() {
                pane.overrides = Default::default();
            }
        }
        pane.just_jumped = true;
        pane.stop_smooth_scroll();
        let recorded_page = pane.active_page;
        if slot == self.active_slot && previous_buffer_id != Some(buffer_id) {
            // Hits belong to the previous buffer: clearing bumps the search generation
            // to drop in-flight batches. Selection goes too (it would yank invisible text).
            self.clear_search();
            self.sel_vis.selection = None;
            self.pointer.hovered_link = None;
        }
        if slot == self.active_slot
            && let Some(z) = self.config.zen_override_for_path(Some(canonical))
        {
            self.flags.zen_mode = z;
        }
        if slot == self.active_slot
            && let Some(sync) = self.config.sync_scroll_override_for_path(Some(canonical))
        {
            self.flags.sync_scroll = sync;
        }

        if let Some(buffer) = self.buffers.get(buffer_id) {
            tracing::info!(path = %canonical.display(), ?buffer_id, ?slot, page = recorded_page + 1, total_pages = buffer.page_count(), format = buffer.format.as_str(), "attached buffer to pane");
            if let Some(w) = &self.watcher {
                w.watch(&buffer.path);
            }
            let entry = RecentFileEntry {
                path: buffer.path.clone(),
                title: buffer.title.clone(),
                page: recorded_page,
                format: buffer.format.as_str().to_owned(),
            };
            self.record_recent_entry(entry);
        }

        self.persist_pane_doc_state(slot);
        if slot == self.active_slot {
            self.after_pane_switch();
        }
        self.prune_inactive_main_docs();
        self.schedule_all_pane_renders();
        buffer_id
    }

    fn record_recent_entry(&mut self, entry: RecentFileEntry) {
        self.user.recent_files.retain(|r| r.path != entry.path);
        self.user.recent_files.insert(0, entry);
        if self.user.recent_files.len() > 100 {
            self.user.recent_files.truncate(100);
        }
    }

    pub fn pane_has_pending_open(&self, pane_id: PaneId) -> bool {
        self.pending_open.by_pane.contains_key(&pane_id)
            || self
                .passwords
                .request
                .as_ref()
                .is_some_and(|req| self.layout.active_pane(req.slot).id == pane_id)
    }

    pub fn set_pending_page_spec(&mut self, slot: SplitSlot, spec: String) {
        let pane_id = self.layout.active_pane(slot).id;
        self.pending_open.page_spec_by_pane.insert(pane_id, spec);
    }

    /// Cap attach/reload measurement fan-out: the first `measure_max_pages` unmeasured
    /// pages plus a `measure_anchor_window` around each pane anchor showing the buffer.
    /// The rest measure when approached, so a 100k-page PDF doesn't enqueue a job per page.
    pub(in crate::engine) fn capped_measure_pages(
        &self,
        buffer_id: BufferId,
        pages: &[usize],
    ) -> Vec<usize> {
        let anchors: Vec<u32> = self
            .layout
            .iter()
            .iter()
            .filter(|p| p.buffer_id == Some(buffer_id))
            .map(|p| p.anchor.anchor_page)
            .collect();
        let measure_max_pages = crate::config::constants::MEASURE_MAX_PAGES;
        let measure_anchor_window = crate::config::constants::MEASURE_ANCHOR_WINDOW as i64;
        let selected: Vec<usize> = pages
            .iter()
            .enumerate()
            .filter(|(i, p)| {
                *i < measure_max_pages
                    || anchors
                        .iter()
                        .any(|a| (**p as i64 - *a as i64).abs() <= measure_anchor_window)
            })
            .map(|(_, p)| *p)
            .collect();
        if selected.len() < pages.len() {
            tracing::debug!(
                ?buffer_id,
                total_unmeasured = pages.len(),
                enqueued = selected.len(),
                "capped initial measure fan-out"
            );
        }
        selected
    }
}
