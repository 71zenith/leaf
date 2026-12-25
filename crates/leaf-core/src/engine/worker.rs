use super::*;

impl AppState {
    /// Apply one worker event; its effects join the pending queue. Tile evictions
    /// and toasts both land there, so the UI never polls for worker notifications.
    pub fn handle_worker_event(&mut self, event: WorkerEvent) {
        self.handle_worker_event_inner(event);
        self.flush_tile_evictions();
    }

    fn handle_worker_event_inner(&mut self, event: WorkerEvent) {
        match event {
            WorkerEvent::TileRendered {
                pane_id: _,
                tile_id,
                width,
                height,
                rgba,
            } => {
                // A stale slotmap id yields None, so generation needs no separate check.
                let current_epoch = self.buffers.get(tile_id.buffer_id).map(|b| b.reload_epoch);
                if current_epoch != Some(tile_id.reload_epoch) {
                    tracing::trace!(
                        ?tile_id,
                        ?current_epoch,
                        "dropping rendered tile with stale epoch"
                    );
                    return;
                }
                // Drop rasters rendered against a stale page aspect: the same
                // TileId would keep the distortion; 5% + 32px tolerates quantization.
                let aspect_stale = width.min(height) >= 32
                    && self
                        .buffers
                        .get(tile_id.buffer_id)
                        .and_then(|b| b.page_sizes.get(tile_id.page_idx as usize))
                        .is_some_and(|sz| {
                            let page_aspect = sz.width / sz.height.max(1.0);
                            let tile_aspect = width as f32 / (height as f32).max(1.0);
                            page_aspect > 0.0
                                && (tile_aspect - page_aspect).abs() / page_aspect > 0.05
                        });
                if aspect_stale {
                    tracing::debug!(
                        ?tile_id,
                        width,
                        height,
                        "dropping rendered tile with stale aspect ratio"
                    );
                    // Suppress the failed tile only while unmeasured (PageMeasured
                    // clears it); after measurement, suppressing would strand a blank page.
                    let unmeasured = self
                        .buffers
                        .get(tile_id.buffer_id)
                        .and_then(|b| b.page_sizes.get(tile_id.page_idx as usize))
                        .is_some_and(|sz| !sz.measured);
                    if unmeasured {
                        self.render_tracker
                            .record_tile_failure(tile_id, self.clock.now());
                    }
                    for pane in self.layout.iter() {
                        if pane.buffer_id == Some(tile_id.buffer_id) {
                            self.schedule_renders_for_pane(pane);
                        }
                    }
                    return;
                }
                let upload_rgba = Arc::clone(&rgba);
                if self
                    .tiles
                    .accept(tile_id, width, height, rgba, current_epoch)
                    == TileAcceptance::Rejected
                {
                    tracing::trace!(?tile_id, "tile cache rejected rendered tile");
                    return;
                }
                self.render_tracker.clear_tile_failure(&tile_id);
                self.tiles.evict_older_epochs_for_page(
                    tile_id.buffer_id,
                    tile_id.page_idx,
                    tile_id.reload_epoch,
                );
                self.gpu_resident_tiles.insert(tile_id);
                self.pending_effects.push(EngineEffect::UploadTile {
                    tile_id,
                    width,
                    height,
                    rgba: upload_rgba,
                });
            }
            WorkerEvent::PageMeasured {
                buffer_id,
                generation,
                reload_epoch,
                page_idx,
                size,
            } => {
                // A failed probe reports the unmeasured default: never overwrite the
                // seed with it, but clear the requested key so a later render retries.
                let page_key = crate::buffer::PageKey::new(
                    crate::buffer::BufferVersion::new(buffer_id, reload_epoch),
                    page_idx as u32,
                );
                self.render_tracker
                    .finish_measure(page_key, size.measured, self.clock.now());
                if !size.measured {
                    tracing::debug!(
                        ?buffer_id,
                        page_idx,
                        "page measure probe returned unmeasured"
                    );
                    return;
                }
                let mut size_changed = false;
                let mut aspect_changed = false;
                if let Some(buffer) = self.buffers.get_mut(buffer_id)
                    && buffer_generation(buffer.id) == generation
                    && buffer.reload_epoch == reload_epoch
                    && let Some(slot) = buffer.page_sizes.get_mut(page_idx)
                {
                    size_changed = slot.width != size.width || slot.height != size.height;
                    let old_aspect = slot.width / slot.height.max(1.0);
                    let new_aspect = size.width / size.height.max(1.0);
                    aspect_changed =
                        old_aspect > 0.0 && (new_aspect - old_aspect).abs() / old_aspect > 0.02;
                    *slot = size;
                    if size_changed {
                        buffer.sizes_version = crate::buffer::next_sizes_version();
                    }
                }
                if aspect_changed {
                    tracing::debug!(
                        ?buffer_id,
                        page_idx,
                        "page aspect changed after measure; evicting tiles"
                    );
                    // Cached rasters were resampled to the old aspect; the same TileId would keep the distortion.
                    self.tiles.evict_page(buffer_id, page_idx as u32);
                }
                if size_changed {
                    // Only panes showing this buffer need re-render; a buffer in no pane needs nothing.
                    for pane in self.layout.iter() {
                        if pane.buffer_id == Some(buffer_id) {
                            self.schedule_renders_for_pane(pane);
                        }
                    }
                }
            }
            WorkerEvent::RenderFailed {
                pane_id: _,
                tile_id,
                error,
            } => {
                tracing::warn!(?tile_id, %error, "worker failed to rasterize page");
                self.render_tracker
                    .record_tile_failure(tile_id, self.clock.now());
            }
            WorkerEvent::SearchProgress {
                buffer_id,
                search_gen,
                reload_epoch,
                scanned_pages,
                total_pages,
                new_hits,
                done,
            } => {
                if search_gen != self.search.generation {
                    tracing::trace!(
                        ?buffer_id,
                        search_gen,
                        current_gen = self.search.generation,
                        "dropping stale search progress"
                    );
                    return;
                }
                // A pre-reload scan's hits must never mix into post-reload results (old positions).
                if self
                    .buffers
                    .get(buffer_id)
                    .is_some_and(|b| b.reload_epoch != reload_epoch)
                {
                    tracing::trace!(
                        ?buffer_id,
                        ?reload_epoch,
                        "dropping pre-reload search progress"
                    );
                    return;
                }
                if self.search.buffer_id != Some(buffer_id) {
                    tracing::trace!(?buffer_id, active_search = ?self.search.buffer_id, "dropping search progress for inactive search buffer");
                    return;
                }
                // Monotonic within a generation: the panic-path event reports 0 and must not regress M/N.
                self.search.scanned_pages = scanned_pages.max(self.search.scanned_pages);
                self.search.total_pages = total_pages;
                self.search.done = done;
                let had_new_hits = !new_hits.is_empty();
                let hits_before = self.search.hits.len();
                self.search.append_streamed_hits(new_hits, done);
                if self.active_pane().buffer_id == Some(buffer_id) {
                    let (cur_p, cur_y, cur_x) = {
                        let pane = self.active_pane();
                        let (px, py) = self.page_norm_for_anchor(self.active_slot);
                        (pane.anchor.anchor_page, py, px)
                    };
                    if self.search.pending_jump {
                        let forward = !self.search.backward;
                        const EPS: f32 = 2e-3;
                        let ready = if forward {
                            done || self.search.hits.iter().any(|h| {
                                h.page_idx > cur_p
                                    || (h.page_idx == cur_p
                                        && (h.norm_y > cur_y + EPS
                                            || ((h.norm_y - cur_y).abs() <= EPS
                                                && h.norm_x > cur_x + EPS)))
                            })
                        } else {
                            // Scans run `start_page..total` then `0..start_page`, so `cur_p` is scanned
                            // first; only jump early when `cur_p` has a hit strictly before the anchor.
                            done || self.search.hits.iter().any(|h| {
                                h.page_idx == cur_p
                                    && (h.norm_y < cur_y - EPS
                                        || ((h.norm_y - cur_y).abs() <= EPS
                                            && h.norm_x < cur_x - EPS))
                            })
                        };
                        if ready {
                            let wrap = self.config.raw.search.wrap;
                            if let Some((idx, _wrapped)) = self
                                .search
                                .step_relative_with_wrap(cur_p, cur_y, cur_x, forward, wrap)
                                && let Some(hit) = self.search.hits.get(idx).cloned()
                            {
                                self.jump_to_page_xy(
                                    self.active_slot,
                                    hit.page_idx,
                                    hit.norm_x,
                                    hit.norm_y,
                                    true,
                                );
                                self.search.pending_jump = false;
                            } else if done {
                                self.search.pending_jump = false;
                            }
                        }
                    } else if had_new_hits && self.search.active_hit.is_none() {
                        let _ = self.search.step_relative_with_wrap(
                            cur_p,
                            cur_y,
                            cur_x,
                            !self.search.backward,
                            self.config.raw.search.wrap,
                        );
                    }
                }
                // Clone the hits snapshot only for an open Search picker, and only on
                // `done` or when the hit count crosses a 256-hit boundary.
                let refresh_picker = done || hits_before / 256 != self.search.hits.len() / 256;
                if refresh_picker && self.picker.as_ref().is_some_and(|p| p.source.is_search()) {
                    let header_note = self.search_picker_header_note();
                    let hits_snapshot = self.search.hits.clone();
                    if let Some(picker) = &mut self.picker {
                        picker.refresh_search_results(&hits_snapshot, header_note);
                    }
                }
            }
            WorkerEvent::SignalQuit => {
                tracing::debug!("worker signaled quit");
            }
            WorkerEvent::FileChangedOnDisk(path) => {
                tracing::debug!(path = %path.display(), "file changed on disk");
                if let Some(buffer_id) = self.buffers.find_by_canonical_path(&path)
                    && let Some(buffer) = self.buffers.get(buffer_id)
                    && let Some(mailbox) = self.worker_mailbox()
                {
                    mailbox.enqueue_verify_reload(VerifyReloadJob {
                        buffer_id,
                        generation: buffer_generation(buffer_id),
                        expected_epoch: buffer.reload_epoch,
                        seq: 0, // assigned by the mailbox at enqueue
                        path: buffer.path.clone(),
                        format: buffer.format,
                    });
                }
            }
            WorkerEvent::ReloadVerified {
                buffer_id,
                generation,
                expected_epoch,
                seq,
                snapshot,
            } => {
                // A newer verify supersedes this snapshot: applying ours first would bump
                // the epoch and get the newer one rejected as stale, sticking old content.
                if let Some(mailbox) = self.worker_mailbox() {
                    let newer_pending = mailbox.has_newer_reload(buffer_id, seq);
                    mailbox.finish_reload(buffer_id, seq);
                    if newer_pending {
                        tracing::debug!(?buffer_id, seq, "dropping superseded reload verification");
                        return;
                    }
                }
                let matches = self.buffers.get(buffer_id).is_some_and(|b| {
                    buffer_generation(b.id) == generation && b.reload_epoch == expected_epoch
                });
                if !matches {
                    tracing::debug!(
                        ?buffer_id,
                        ?expected_epoch,
                        seq,
                        "dropping stale reload verification"
                    );
                    return;
                }
                let reload_path = self.buffers.get(buffer_id).map(|b| b.path.clone());
                if let Some(p) = reload_path {
                    self.record_epub_layout_cache(&p, &snapshot);
                }
                let pages = snapshot.page_sizes.len();
                if let Some(new_epoch) = self.buffers.apply_reload_snapshot(buffer_id, snapshot) {
                    tracing::info!(
                        ?buffer_id,
                        ?new_epoch,
                        pages,
                        "applied verified buffer reload"
                    );
                    self.finish_buffer_reload(buffer_id, new_epoch, 0);
                }
            }
            WorkerEvent::DocumentOpened {
                slot: _,
                pane_id,
                path,
                request_seq,
                result,
            } => {
                let matches = self
                    .pending_open_by_pane
                    .get(&pane_id)
                    .is_some_and(|(seq, _, _)| *seq == request_seq);
                if !matches {
                    tracing::debug!(?pane_id, path = %path.display(), request_seq, "dropping stale DocumentOpened event");
                    return;
                }
                let (_, _, jump_origin) = self
                    .pending_open_by_pane
                    .remove(&pane_id)
                    .expect("checked pending open");
                let pending_page_spec = self.pending_page_spec_by_pane.remove(&pane_id);
                let Some(target_slot) = self.slot_for_pane_id(pane_id) else {
                    tracing::debug!(?pane_id, path = %path.display(), "dropping DocumentOpened for closed pane");
                    return;
                };
                match result {
                    Ok(snapshot) => {
                        tracing::info!(path = %path.display(), ?target_slot, pages = snapshot.page_sizes.len(), "async document opened");
                        self.record_epub_layout_cache(&path, &snapshot);
                        self.attach_snapshot_in_slot(path, snapshot, None, target_slot);
                        if let Some(origin) = jump_origin {
                            self.layout
                                .active_pane_mut(target_slot)
                                .jumplist
                                .push(origin);
                        }
                        if let Some(spec) = pending_page_spec {
                            let prev_slot = self.active_slot;
                            self.active_slot = target_slot;
                            let jumped = self.jump_to_page_spec(&spec);
                            self.active_slot = prev_slot;
                            if !jumped {
                                self.push_toast(
                                    NotifySeverity::Warn,
                                    "Page not found",
                                    format!("Could not jump to '{spec}'"),
                                );
                            }
                        }
                    }
                    Err(OpenFailure::PasswordRequired) => {
                        tracing::info!(path = %path.display(), ?target_slot, "async open requires password");
                        self.open_password_picker(
                            path,
                            target_slot,
                            jump_origin,
                            pending_page_spec,
                        );
                    }
                    Err(OpenFailure::Other(err)) => {
                        tracing::error!(path = %path.display(), ?target_slot, %err, "async document open failed");
                        self.push_toast(NotifySeverity::Error, "Open failed", err);
                    }
                }
            }
            WorkerEvent::PipeFinished {
                seq,
                name,
                title,
                output_mode,
                source_page: _,
                stdout_text,
                error_msg,
                temp_crop: _,
            } => {
                // Out-of-order completions: an older pipe finishing after a newer one
                // must not clear the newer pipe's status or overwrite its result card.
                if seq != 0 && seq <= self.pipe_finished_seq {
                    tracing::debug!(pipe = %name, seq, finished_seq = self.pipe_finished_seq, "dropping out-of-order PipeFinished event");
                    return;
                }
                if seq != 0 {
                    self.pipe_finished_seq = self.pipe_finished_seq.max(seq);
                }
                if self
                    .active_pipe
                    .as_ref()
                    .is_some_and(|(an, aseq)| *aseq == seq && *an == name)
                {
                    self.active_pipe = None;
                }
                if self
                    .active_pipe
                    .as_ref()
                    .is_some_and(|(_, aseq)| seq < *aseq)
                {
                    tracing::debug!(pipe = %name, seq, "dropping superseded PipeFinished event");
                    return;
                }
                if let Some(err) = error_msg {
                    tracing::error!(pipe = %name, seq, %err, "pipe command failed");
                    self.push_toast(NotifySeverity::Error, title, err);
                } else if let Some(stdout) = stdout_text {
                    tracing::debug!(pipe = %name, seq, output_mode = %output_mode, stdout_len = stdout.len(), "pipe command finished");
                    match output_mode.as_str() {
                        "toast" => {
                            let summary: String =
                                stdout.lines().take(3).collect::<Vec<_>>().join(" ");
                            self.push_toast(NotifySeverity::Ok, title, summary);
                        }
                        "clipboard" | "replace" => {
                            self.record_yank(stdout.clone());
                            self.push_toast(
                                NotifySeverity::Ok,
                                title,
                                "Output copied to Yank Ring",
                            );
                        }
                        "dict" => {
                            self.lookup_text_in_dict(&stdout);
                        }
                        _ => {
                            self.open_centered_text_card(
                                title,
                                stdout,
                                crate::config::constants::FLOAT_PIPE_WIDTH,
                                crate::config::constants::FLOAT_PIPE_HEIGHT,
                            );
                        }
                    }
                }
            }
            WorkerEvent::LibraryLoaded {
                pane_id,
                seq,
                calibre_books,
                error,
            } => {
                // Concurrent reloads may finish out of order: only the newest snapshot applies.
                if seq < self.library_applied_seq {
                    tracing::debug!(
                        ?pane_id,
                        seq,
                        applied_seq = self.library_applied_seq,
                        "dropping out-of-order LibraryLoaded event"
                    );
                    return;
                }
                self.library_applied_seq = seq;
                if let Some(err) = error {
                    tracing::warn!(?pane_id, seq, %err, "calibre library query failed");
                    // Transient query failure (locked db, flaky fs): keep the loaded books
                    // instead of wiping every Calibre section for the session.
                    self.push_toast(NotifySeverity::Warn, "Calibre query warning", err);
                    for pane in self.layout.iter_mut() {
                        if let Some(lib) = pane.library_mut() {
                            lib.loading = false;
                        }
                    }
                    for state in self.parked_libraries.values_mut() {
                        state.loading = false;
                    }
                    return;
                }
                let calibre_count = calibre_books.len();
                self.last_calibre_books = calibre_books;
                // Reload invalidates covers + failures so a replaced cover.jpg cannot serve a stale raster.
                self.invalidate_covers();
                let (items, sections) = build_library_items_and_sections(
                    self.last_calibre_books.clone(),
                    &self.saved_docs,
                    &self.analytics,
                );
                tracing::info!(
                    ?pane_id,
                    seq,
                    calibre_count,
                    items = items.len(),
                    "library loaded"
                );
                for pane in self.layout.iter_mut() {
                    if let Some(lib) = pane.library_mut() {
                        lib.set_data(items.clone(), sections.clone());
                    }
                }
                for state in self.parked_libraries.values_mut() {
                    state.set_data(items.clone(), sections.clone());
                }
                self.request_visible_covers_for_pane_id(pane_id);
            }
            WorkerEvent::CoverReady {
                generation,
                item_key,
                width,
                height,
                rgba,
            } => {
                if generation != self.cover_gen {
                    tracing::trace!(
                        generation,
                        current_gen = self.cover_gen,
                        "dropping stale CoverReady event"
                    );
                    return;
                }
                let _evicted = self.cover_cache.insert(
                    item_key,
                    CachedCover {
                        width,
                        height,
                        rgba,
                    },
                );
            }
            WorkerEvent::CoverFailed {
                generation,
                item_key,
            } => {
                if generation == self.cover_gen {
                    self.cover_cache.mark_failed(&item_key);
                }
            }
            WorkerEvent::ImageCopied {
                pane_id,
                version,
                result,
            } => {
                let current_version = self
                    .layout
                    .pane_by_id(pane_id)
                    .and_then(|p| p.buffer_id)
                    .and_then(|buffer_id| self.buffers.get(buffer_id))
                    .map(|b| b.version());
                if current_version != Some(version) {
                    self.push_toast(
                        NotifySeverity::Warn,
                        "Image copy failed",
                        "Document changed since the hint was shown",
                    );
                    return;
                }
                match result {
                    Ok((rgba, width, height)) => {
                        self.push_toast(
                            NotifySeverity::Ok,
                            "Image copied",
                            "PNG image on clipboard",
                        );
                        self.pending_effects
                            .push(EngineEffect::CopyImageToClipboard {
                                rgba,
                                width,
                                height,
                            });
                    }
                    Err(err) => {
                        tracing::error!(?pane_id, %err, "image copy worker failed");
                        self.push_toast(NotifySeverity::Warn, "Image copy failed", err);
                    }
                }
            }
            WorkerEvent::Tts(ev) => {
                self.handle_tts_event(ev);
            }
            WorkerEvent::TaskFinished {
                label,
                dict_zip,
                error,
            } => {
                if let Some(err) = error {
                    tracing::error!(label = %label, %err, "background task failed");
                    self.push_toast(NotifySeverity::Error, format!("{label} failed"), err);
                } else if let Some(zip_path) = dict_zip {
                    tracing::info!(label = %label, path = %zip_path.display(), "dictionary archive downloaded; starting import");
                    self.push_toast(
                        NotifySeverity::Ok,
                        format!("{label} downloaded"),
                        "Importing dictionary...",
                    );
                    self.import_dict_async(&zip_path.to_string_lossy());
                } else {
                    self.push_toast(NotifySeverity::Ok, format!("{label} ready"), "");
                    self.refresh_settings_menu();
                }
            }
            WorkerEvent::RemoteDocumentReady {
                url,
                path,
                slot,
                error,
            } => {
                if let Some(err) = error {
                    tracing::error!(url = %url, ?slot, %err, "remote document download failed");
                    self.push_toast(NotifySeverity::Error, "Remote open failed", err);
                } else if let Err(err) = self.open_path_in_slot_auto(&path, slot) {
                    tracing::error!(url = %url, path = %path.display(), ?slot, %err, "failed to open downloaded remote document");
                    self.push_toast(
                        NotifySeverity::Error,
                        format!("Failed to open {url}"),
                        err.to_string(),
                    );
                } else {
                    self.stage_visible_gpu_tiles(false);
                }
            }
            WorkerEvent::DictImportFinished { results } => {
                self.reopen_dict_reader();
                for res in results {
                    match res {
                        Ok(summary) => {
                            tracing::info!(title = %summary.title, entries = summary.entry_count, "dictionary imported");
                            self.push_toast(
                                NotifySeverity::Ok,
                                "Dictionary imported",
                                format!(
                                    "Imported \"{}\" ({} entries)",
                                    summary.title, summary.entry_count
                                ),
                            );
                        }
                        Err(err) => {
                            tracing::error!(%err, "dictionary import failed");
                            self.push_toast(NotifySeverity::Error, "Dict import failed", err);
                        }
                    }
                }
            }
            WorkerEvent::PageMetadataReady {
                version,
                page_idx,
                text,
                links,
                images,
            } => {
                let is_current = self
                    .buffers
                    .get(version.buffer_id)
                    .is_some_and(|b| b.reload_epoch == version.epoch);
                if !is_current {
                    tracing::trace!(?version, page_idx, "dropping stale PageMetadataReady event");
                    return;
                }
                let key = crate::buffer::PageKey::new(version, page_idx);
                if let Some(data) = text {
                    self.text_cache.insert(key, Arc::new(data));
                }
                if let Some(page_links) = links {
                    self.link_cache.insert(key, page_links);
                }
                if let Some(page_images) = images {
                    self.image_cache.insert(key, Arc::new(page_images));
                }
            }
        }
    }
}
